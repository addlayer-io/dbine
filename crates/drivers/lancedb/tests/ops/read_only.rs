//! The MCP and assistant read path (`Session::run_read_only`): every
//! statement goes to DataFusion's planner with DDL, DML and statements
//! (`SET`, transactions, `PREPARE`) refused (`SQLOptions`), which checks
//! the whole plan, subqueries and `EXPLAIN`'s inner plan included. The
//! planner refuses before anything runs, so the path can't write; no text
//! is matched to decide it. Each test works in its own temp dir.

use dbine_driver::{ConnectionConfig, Error, QueryOutcome, Session};
use serde_json::Value;

fn cfg(dir: &std::path::Path) -> ConnectionConfig {
    ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

async fn session(dir: &std::path::Path) -> Box<dyn Session> {
    dbine_driver_lancedb::drivers()[0]
        .connect(&cfg(dir), None)
        .await
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.unwrap();
    out
}

async fn read(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.run_read_only(text, 1000, &mut out).await.map(|_| out)
}

async fn count(s: &mut Box<dyn Session>) -> Value {
    run(s, "SELECT count(*) FROM docs").await.results[0].rows[0][0].clone()
}

async fn setup(s: &mut Box<dyn Session>) {
    run(
        s,
        "CREATE TABLE docs (id BIGINT NOT NULL, title VARCHAR, vec FLOAT[3], PRIMARY KEY (id))",
    )
    .await;
    run(
        s,
        "INSERT INTO docs VALUES (1, 'a cat', [1.0, 0.0, 0.0]), (2, 'a dog', [0.0, 1.0, 0.0]), (3, 'a bird', [0.0, 0.0, 1.0])",
    )
    .await;
    run(s, "CREATE INDEX title_idx ON docs (title) USING FTS").await;
}

/// Every write a statement can carry, in every form the console or
/// DataFusion knows. `{out}` is a path in the test's dir.
const WRITES: &[&str] = &[
    "INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0])",
    "insert into docs select * from docs",
    "/* a comment */ INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0])",
    "UPDATE docs SET title = 'x'",
    "DELETE FROM docs",
    "DELETE FROM docs WHERE id IN (SELECT id FROM docs)",
    "CREATE TABLE t2 (id BIGINT)",
    "CREATE TABLE t3 AS SELECT * FROM docs",
    "CREATE TABLE t4 CLONE docs",
    "CREATE VIEW v AS SELECT * FROM docs",
    "CREATE INDEX i ON docs (id) USING BTREE",
    "DROP INDEX title_idx ON docs",
    "DROP TABLE docs",
    "DROP TABLE IF EXISTS docs",
    "ALTER TABLE docs ADD COLUMN c INT",
    "COPY (SELECT * FROM docs) TO '{out}/copy.csv'",
    "COPY docs TO '{out}/copy2.parquet'",
    "CREATE EXTERNAL TABLE ext STORED AS CSV LOCATION '{out}/ext.csv'",
    "SET datafusion.execution.batch_size = 1",
    "SET TIME ZONE 'UTC'",
    "BEGIN",
    "PREPARE p AS INSERT INTO docs VALUES ($1, 'x', [1.0, 1.0, 1.0])",
    "EXPLAIN INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0])",
    "EXPLAIN ANALYZE INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0])",
    "WITH w AS (INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0]) RETURNING id) SELECT * FROM w",
    "SELECT * FROM (INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0]))",
    "SELECT * FROM docs WHERE id IN (DELETE FROM docs RETURNING id)",
    "WITH a AS (SELECT 1) INSERT INTO docs SELECT * FROM docs",
];

#[tokio::test]
async fn every_write_is_refused_on_the_read_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path()).await;
    setup(&mut s).await;
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    for w in WRITES {
        let text = w.replace("{out}", &out_dir.to_string_lossy());
        let e = read(&mut s, &text).await;
        let Err(e) = e else {
            panic!("ran on the read path: {text}");
        };
        // The refusal says why, whatever DataFusion's own words were.
        let e = e.to_string();
        assert!(e.contains("solo lectura"), "{text}: {e}");
    }
    // Nothing changed: rows, tables, indexes, files.
    assert_eq!(count(&mut s).await, Value::from(3));
    let names: Vec<String> = s
        .list_objects()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.name)
        .collect();
    assert_eq!(names, ["docs"]);
    let def = s
        .definition(&dbine_driver::ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "docs".into(),
        })
        .await
        .unwrap()
        .unwrap();
    assert!(def.contains("title_idx"), "{def}");
    assert!(!def.contains(" c "), "{def}");
    assert_eq!(std::fs::read_dir(&out_dir).unwrap().count(), 0);
}

/// The planner itself refuses them, the console's own classification
/// aside: the same writes through `query::run` with the read options.
#[tokio::test]
async fn the_planner_is_what_refuses_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path()).await;
    setup(&mut s).await;
    let db = lancedb::connect(&dir.path().to_string_lossy())
        .execute()
        .await
        .unwrap();
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    for w in [
        "INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0])",
        "UPDATE docs SET title = 'x'",
        "DELETE FROM docs",
        "CREATE TABLE t2 (id BIGINT)",
        "CREATE TABLE t3 AS SELECT * FROM docs",
        "CREATE VIEW v AS SELECT * FROM docs",
        "DROP TABLE docs",
        "COPY (SELECT * FROM docs) TO '{out}/copy.csv'",
        "CREATE EXTERNAL TABLE ext STORED AS CSV LOCATION '{out}/ext.csv'",
        "SET datafusion.execution.batch_size = 1",
        "BEGIN",
        "EXPLAIN ANALYZE INSERT INTO docs VALUES (9, 'x', [1.0, 1.0, 1.0])",
        "WITH a AS (SELECT 1) INSERT INTO docs SELECT * FROM docs",
    ] {
        let text = w.replace("{out}", &out_dir.to_string_lossy());
        let r = dbine_driver_lancedb::query::run(
            &db,
            &[],
            &text,
            dbine_driver_lancedb::query::read_options(),
        )
        .await;
        // Refused (DDL, DML, COPY or a statement) or not plannable at all
        // (a write inside a CTE): either way nothing ran.
        assert!(r.is_err(), "the planner let it through: {text}");
    }
    assert_eq!(count(&mut s).await, Value::from(3));
    assert_eq!(std::fs::read_dir(&out_dir).unwrap().count(), 0);
}

#[tokio::test]
async fn reads_run_on_the_read_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path()).await;
    setup(&mut s).await;
    for q in [
        "SELECT id, title FROM docs ORDER BY id",
        "  select * from docs where id > 1",
        "WITH x AS (SELECT id FROM docs) SELECT count(*) FROM x",
        "VALUES (1), (2)",
        "(SELECT 1)",
        "SELECT * FROM docs WHERE id IN (SELECT id FROM docs WHERE id < 3)",
        "EXPLAIN SELECT * FROM docs",
        "EXPLAIN ANALYZE SELECT * FROM docs",
        "SHOW TABLES",
        "DESCRIBE docs",
        "SELECT id, _distance FROM docs ORDER BY distance(vec, [1.0, 0.0, 0.0]) LIMIT 2",
        "SELECT id, cosine_distance(vec, [1.0, 0.0, 0.0]) AS d FROM docs",
        r#"SELECT id FROM fts('docs', '{"match": {"column": "title", "terms": "cat"}}')"#,
    ] {
        let out = read(&mut s, q).await.unwrap_or_else(|e| panic!("{q}: {e}"));
        assert!(!out.results.is_empty(), "{q}");
    }
    // A write's refusal says it's the read path, in Spanish.
    let e = read(&mut s, "DELETE FROM docs")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("solo lectura"), "{e}");
}
