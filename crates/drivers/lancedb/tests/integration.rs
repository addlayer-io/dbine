//! Against real LanceDB databases: each test makes its own directory under
//! the system's temp dir and removes it at the end (tempfile), so they run
//! everywhere, no server needed.

use dbine_driver::{
    ConnectionConfig, Error, ObjectRef, QueryOutcome, Session, VectorElement, VectorMeta,
};
use serde_json::Value;

fn cfg(dir: &std::path::Path, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.to_string_lossy().into_owned(),
        read_only,
        ..Default::default()
    }
}

async fn connect(c: &ConnectionConfig) -> Result<Box<dyn Session>, Error> {
    dbine_driver_lancedb::drivers()[0].connect(c, None).await
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: name.into(),
    }
}

/// A table of three documents with 3-dimensional vectors.
async fn docs(s: &mut Box<dyn Session>) {
    run(
        s,
        "CREATE TABLE docs (id BIGINT NOT NULL, title VARCHAR, vec FLOAT[3], PRIMARY KEY (id))",
    )
    .await
    .unwrap();
    let out = run(
        s,
        "INSERT INTO docs VALUES (1, 'a cat', [1.0, 0.0, 0.0]), (2, 'a dog', [0.0, 1.0, 0.0]), (3, 'a cat and a dog', [0.0, 0.0, 1.0])",
    )
    .await
    .unwrap();
    assert_eq!(out.results[0].rows_affected, Some(3));
}

fn col<'a>(out: &'a QueryOutcome, name: &str) -> Vec<&'a Value> {
    let r = &out.results[0];
    let i = r
        .columns
        .iter()
        .position(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}: {:?}", r.columns));
    r.rows.iter().map(|row| &row[i]).collect()
}

#[tokio::test]
async fn connects_lists_and_describes() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    let v = s.server_version().await.unwrap();
    assert!(v.starts_with("LanceDB 0."), "{v}");
    assert_eq!(s.list_databases().await.unwrap(), ["default"]);
    assert!(s.list_objects().await.unwrap().is_empty());
    docs(&mut s).await;
    let objs = s.list_objects().await.unwrap();
    assert_eq!(objs.len(), 1);
    assert_eq!(
        (objs[0].kind.as_str(), objs[0].name.as_str()),
        ("table", "docs")
    );
    let cols = s.columns(&table("docs")).await.unwrap();
    let shown: Vec<(&str, &str, bool, bool)> = cols
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.data_type.as_str(),
                c.nullable,
                c.primary_key,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("id", "BIGINT", false, true),
            ("title", "VARCHAR", true, false),
            ("vec", "FLOAT[3]", true, false)
        ]
    );
}

#[tokio::test]
async fn browse_marks_vectors() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    docs(&mut s).await;
    let q = s.browse_query(&table("docs"), 100);
    assert_eq!(q, "SELECT * FROM \"docs\" LIMIT 100");
    let out = run(&mut s, &format!("{q};")).await.unwrap();
    let r = &out.results[0];
    assert_eq!(r.rows.len(), 3);
    let vec_col = r.columns.iter().find(|c| c.name == "vec").unwrap();
    assert_eq!(vec_col.type_name, "FLOAT[3]");
    assert_eq!(
        vec_col.vector,
        Some(VectorMeta::dense(Some(3), VectorElement::F32))
    );
    let mut vecs: Vec<String> = col(&out, "vec")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    vecs.sort();
    assert_eq!(vecs, ["[0,0,1]", "[0,1,0]", "[1,0,0]"]);
    // More rows than the limit: kept to the limit, marked as cut.
    let mut out = QueryOutcome::default();
    s.execute("SELECT * FROM docs", 2, &mut out).await.unwrap();
    assert_eq!(out.results[0].rows.len(), 2);
    assert!(out.results[0].truncated);
}

#[tokio::test]
async fn vector_search_is_lancedbs_and_brings_the_distance() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    docs(&mut s).await;
    let out = run(
        &mut s,
        "SELECT id, title, _distance FROM docs ORDER BY distance(vec, [0.9, 0.1, 0.0], 'metric=cosine') LIMIT 2",
    )
    .await
    .unwrap();
    assert_eq!(col(&out, "id"), [&Value::from(1), &Value::from(2)]);
    let d = col(&out, "_distance")[0].as_f64().unwrap();
    assert!(d < 0.01, "{d}");
    // With a filter, applied before the search.
    let out = run(
        &mut s,
        "SELECT id FROM docs WHERE title LIKE '%dog%' ORDER BY distance(vec, [1, 0, 0]) LIMIT 5",
    )
    .await
    .unwrap();
    let mut ids: Vec<i64> = col(&out, "id")
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids, [2, 3]);
    // A per-row distance anywhere else, L2 squared as LanceDB's.
    let out = run(
        &mut s,
        "SELECT id, distance(vec, [1, 0, 0]) AS d FROM docs WHERE id = 2",
    )
    .await
    .unwrap();
    assert_eq!(col(&out, "d")[0].as_f64(), Some(2.0));
}

#[tokio::test]
async fn edits_and_full_text_search() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    docs(&mut s).await;
    let out = run(
        &mut s,
        "UPDATE docs SET title = 'a bird', vec = [0.5, 0.5, 0.0] WHERE id = 2",
    )
    .await
    .unwrap();
    assert_eq!(out.results[0].rows_affected, Some(1));
    let out = run(&mut s, "SELECT title, vec FROM docs WHERE id = 2")
        .await
        .unwrap();
    assert_eq!(col(&out, "title"), [&Value::from("a bird")]);
    assert_eq!(col(&out, "vec"), [&Value::from("[0.5,0.5,0]")]);
    let out = run(&mut s, "DELETE FROM docs WHERE id = 3").await.unwrap();
    assert_eq!(out.results[0].rows_affected, Some(1));
    run(&mut s, "CREATE INDEX title_idx ON docs (title) USING FTS")
        .await
        .unwrap();
    let out = run(
        &mut s,
        r#"SELECT id, _score FROM fts('docs', '{"match": {"column": "title", "terms": "bird"}}')"#,
    )
    .await
    .unwrap();
    assert_eq!(col(&out, "id"), [&Value::from(2)]);
}

#[tokio::test]
async fn definition_recreates_the_table_and_its_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    docs(&mut s).await;
    run(&mut s, "CREATE INDEX id_idx ON docs (id) USING BTREE")
        .await
        .unwrap();
    // 256 rows so IVF can train its partitions.
    run(
        &mut s,
        "INSERT INTO docs SELECT value + 10, 'n', [random(), random(), random()] FROM generate_series(1, 256)",
    )
    .await
    .unwrap();
    run(
        &mut s,
        "CREATE INDEX vec_idx ON docs (vec) USING IVF_HNSW_SQ WITH (metric = 'cosine', num_partitions = 2, m = 12, ef_construction = 120)",
    )
    .await
    .unwrap();
    let def = s.definition(&table("docs")).await.unwrap().unwrap();
    assert!(
        def.starts_with("CREATE TABLE \"docs\" (\n    \"id\" BIGINT NOT NULL,"),
        "{def}"
    );
    assert!(def.contains("PRIMARY KEY (\"id\")"), "{def}");
    assert!(
        def.contains("CREATE INDEX \"id_idx\" ON \"docs\" (\"id\") USING BTREE;"),
        "{def}"
    );
    assert!(
        def.contains("CREATE INDEX \"vec_idx\" ON \"docs\" (\"vec\") USING IVF_HNSW_SQ WITH (metric = 'cosine'"),
        "{def}"
    );
    assert!(def.contains("m = 12"), "{def}");
    assert!(def.contains("ef_construction = 120"), "{def}");
    // The text runs: another database gets the same table.
    let other = tempfile::tempdir().unwrap();
    let mut t = connect(&cfg(other.path(), false)).await.unwrap();
    run(&mut t, &def).await.unwrap();
    assert_eq!(
        t.columns(&table("docs")).await.unwrap().len(),
        3,
        "the definition made the table"
    );
}

#[tokio::test]
async fn alter_table_changes_columns() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    docs(&mut s).await;
    run(
        &mut s,
        "ALTER TABLE docs ADD COLUMN n INT, ADD COLUMN twice AS id * 2",
    )
    .await
    .unwrap();
    run(
        &mut s,
        "ALTER TABLE docs RENAME COLUMN title TO name, ALTER COLUMN n TYPE BIGINT",
    )
    .await
    .unwrap();
    run(&mut s, "ALTER TABLE docs DROP COLUMN n").await.unwrap();
    let cols: Vec<String> = s
        .columns(&table("docs"))
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(cols, ["id", "name", "vec", "twice"]);
    let out = run(&mut s, "SELECT twice FROM docs WHERE id = 3")
        .await
        .unwrap();
    assert_eq!(col(&out, "twice"), [&Value::from(6)]);
}

#[tokio::test]
async fn read_only_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
        docs(&mut s).await;
    }
    let mut ro = connect(&cfg(dir.path(), true)).await.unwrap();
    assert_eq!(
        run(&mut ro, "SELECT count(*) AS n FROM docs")
            .await
            .unwrap()
            .results[0]
            .rows[0][0],
        Value::from(3)
    );
    for w in [
        "INSERT INTO docs VALUES (9, 'x', [1, 1, 1])",
        "DELETE FROM docs",
        "DROP TABLE docs",
        "CREATE INDEX i ON docs (id) USING BTREE",
    ] {
        let e = run(&mut ro, w).await.unwrap_err().to_string();
        assert!(e.contains("solo lectura"), "{w}: {e}");
    }
    // The MCP read path: queries only, whatever the connection allows.
    let mut rw = connect(&cfg(dir.path(), false)).await.unwrap();
    let mut out = QueryOutcome::default();
    rw.run_read_only("SELECT id FROM docs ORDER BY id", 10, &mut out)
        .await
        .unwrap();
    assert_eq!(out.results[0].rows.len(), 3);
    let mut out = QueryOutcome::default();
    assert!(rw
        .run_read_only("DELETE FROM docs", 10, &mut out)
        .await
        .is_err());
    // DataFusion's own statements that write files are never run.
    assert!(
        run(&mut rw, "COPY (SELECT 1) TO '/tmp/dbine-lancedb-x.csv'")
            .await
            .is_err()
    );
    assert_eq!(
        run(&mut rw, "SELECT count(*) FROM docs")
            .await
            .unwrap()
            .results[0]
            .rows[0][0],
        Value::from(3)
    );
}

#[tokio::test]
async fn scripts_run_statement_by_statement() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    let out = run(
        &mut s,
        "CREATE TABLE t (id INT);\nINSERT INTO t VALUES (1), (2);\nSELECT count(*) AS n FROM t;",
    )
    .await
    .unwrap();
    assert_eq!(out.results.len(), 3);
    assert_eq!(out.results[2].rows[0][0], Value::from(2));
    let e = run(&mut s, "SELECT 1;\nSELECT * FROM nope;")
        .await
        .unwrap_err();
    match e {
        Error::Statement(se) => assert_eq!(se.line, Some(2)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_local_table_is_not_renamed() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    docs(&mut s).await;
    let e = run(&mut s, "ALTER TABLE docs RENAME TO papers")
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    assert!(e.to_string().contains("LanceDB Cloud"), "{e}");
    assert_eq!(s.list_objects().await.unwrap()[0].name, "docs");
}

/// LanceDB SQL reads strings the standard way: a backslash is itself,
/// `chr(92)` is one, and `||` joins (what an SQL export's literals need).
#[tokio::test]
async fn strings_are_standard() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    let out = run(
        &mut s,
        r"SELECT 'a\b' AS s, chr(92) AS c, 'x' || chr(92) || 'y' AS d, 'it''s' AS q",
    )
    .await
    .unwrap();
    assert_eq!(
        out.results[0].rows[0],
        [
            Value::from(r"a\b"),
            Value::from(r"\"),
            Value::from(r"x\y"),
            Value::from("it's")
        ]
    );
}

#[tokio::test]
async fn catalog_reads_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(&cfg(dir.path(), false)).await.unwrap();
    docs(&mut s).await;
    let out = run(&mut s, "SHOW TABLES").await.unwrap();
    assert!(
        col(&out, "table_name").contains(&&Value::from("docs")),
        "{:?}",
        out.results[0].rows
    );
    let out = run(&mut s, "DESCRIBE docs").await.unwrap();
    assert_eq!(out.results[0].rows.len(), 3);
    let out = run(&mut s, "EXPLAIN SELECT * FROM docs WHERE id = 1")
        .await
        .unwrap();
    assert!(!out.results[0].rows.is_empty());
}
