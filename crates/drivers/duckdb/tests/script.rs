//! Tables written out the way a database script (a DBine copy) writes them
//! and run on another DuckDB file: a UNIQUE column that another table's
//! foreign key references stays a UNIQUE constraint, or the referencing
//! table can't be created (issue #240). DuckDB is embedded, so this needs
//! no server.

use dbine_driver::{ConnectionConfig, DdlParts, QueryOutcome, Session};

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
}

async fn rows_of(s: &mut Box<dyn Session>, sql: &str) -> Vec<Vec<serde_json::Value>> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    out.results[0].rows.clone()
}

#[tokio::test]
async fn a_unique_column_a_key_references_stays_a_constraint() {
    let dir = std::env::temp_dir();
    let (pa, pb) = (
        dir.join(format!("dbine-script-a-{}.duckdb", std::process::id())),
        dir.join(format!("dbine-script-b-{}.duckdb", std::process::id())),
    );
    for p in [&pa, &pb] {
        let _ = std::fs::remove_file(p);
    }
    let d = dbine_driver_duckdb::drivers().remove(0);
    let cfg = |p: &std::path::Path| ConnectionConfig {
        driver: "duckdb".into(),
        host: p.to_string_lossy().into(),
        ..Default::default()
    };
    let mut a = d.connect(&cfg(&pa), None).await.unwrap();
    run(
        &mut a,
        "CREATE TABLE tag (id INTEGER PRIMARY KEY, label VARCHAR UNIQUE, note VARCHAR);
         CREATE UNIQUE INDEX tag_note ON tag (note);
         CREATE TABLE person_tag (person INTEGER, label VARCHAR REFERENCES tag (label));",
    )
    .await;
    let tables = a.database_schema().await.unwrap();
    let ddl = |name: &str| {
        let t = tables.iter().find(|t| t.name == name).unwrap();
        d.table_ddl(
            t,
            DdlParts {
                create: true,
                indexes: true,
                foreign_keys: true,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let tag = ddl("tag");
    assert!(tag.contains("UNIQUE (\"label\")"), "{tag}");
    // The index made by CREATE UNIQUE INDEX stays one.
    assert!(tag.contains("CREATE UNIQUE INDEX \"tag_note\""), "{tag}");

    let mut b = d.connect(&cfg(&pb), None).await.unwrap();
    run(&mut b, &tag).await;
    run(&mut b, &ddl("person_tag")).await;
    run(
        &mut b,
        "INSERT INTO tag VALUES (1, 'a', NULL); INSERT INTO person_tag VALUES (7, 'a');",
    )
    .await;
    let again = b.database_schema().await.unwrap();
    let copy = again.iter().find(|t| t.name == "tag").unwrap();
    let original = tables.iter().find(|t| t.name == "tag").unwrap();
    let ix = |t: &dbine_driver::TableSchema| {
        let mut v: Vec<_> = t
            .indexes
            .iter()
            .map(|i| (i.columns.clone(), i.unique, i.options.clone()))
            .collect();
        v.sort();
        v
    };
    assert_eq!(ix(copy), ix(original));

    drop((a, b));
    for p in [&pa, &pb] {
        let _ = std::fs::remove_file(p);
        let _ = std::fs::remove_file(p.with_extension("duckdb.wal"));
    }
}

/// A table's rows written the way a data script writes them (the results'
/// cells, through `insert_script_typed` with the catalog's types) and run
/// on another file: MAPs (they came as JSON text, which can't be cast to a
/// MAP), STRUCTs and ±infinity dates and timestamps (they came as raw
/// numbers) are the same afterwards (issue #240).
#[tokio::test]
async fn maps_structs_and_infinities_survive_a_data_script() {
    let dir = std::env::temp_dir();
    let (pa, pb) = (
        dir.join(format!("dbine-data-a-{}.duckdb", std::process::id())),
        dir.join(format!("dbine-data-b-{}.duckdb", std::process::id())),
    );
    for p in [&pa, &pb] {
        let _ = std::fs::remove_file(p);
    }
    let d = dbine_driver_duckdb::drivers().remove(0);
    let cfg = |p: &std::path::Path| ConnectionConfig {
        driver: "duckdb".into(),
        host: p.to_string_lossy().into(),
        ..Default::default()
    };
    let mut a = d.connect(&cfg(&pa), None).await.unwrap();
    run(
        &mut a,
        "CREATE TABLE t (id INTEGER, m MAP(VARCHAR, INTEGER), mi MAP(INTEGER, VARCHAR),
                         st STRUCT(a INTEGER, b VARCHAR), ts TIMESTAMP, tz TIMESTAMPTZ, d DATE);
         INSERT INTO t VALUES
           (1, MAP {'k': 1, 'x''y': 2}, MAP {1: 'a'}, {'a': 1, 'b': 'x''y'}, 'infinity', '-infinity', 'infinity'),
           (2, NULL, NULL, NULL, '-infinity', 'infinity', '-infinity'),
           (3, MAP {}, MAP {}, {'a': NULL, 'b': NULL}, '2024-01-02 03:04:05', '2024-01-02 03:04:05+00', '2024-01-02');",
    )
    .await;
    let tables = a.database_schema().await.unwrap();
    let t = tables.iter().find(|t| t.name == "t").unwrap();
    let mut out = QueryOutcome::default();
    a.execute("SELECT * FROM t ORDER BY id", 100, &mut out)
        .await
        .unwrap();
    let rows = out.results[0].rows.clone();
    let types: Vec<dbine_driver::ResultColumn> = t
        .columns
        .iter()
        .map(|c| dbine_driver::ResultColumn::new(c.name.clone(), c.data_type.clone()))
        .collect();
    let target = dbine_driver::ObjectRef {
        kind: "table".into(),
        schema: t.schema.clone(),
        name: t.name.clone(),
    };
    let script = d.insert_script_typed(&target, &types, &rows).unwrap();

    let mut b = d.connect(&cfg(&pb), None).await.unwrap();
    let create = d
        .table_ddl(
            t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
    run(&mut b, &create).await;
    run(&mut b, &script).await;
    let sql = "SELECT id, m::VARCHAR, mi::VARCHAR, st::VARCHAR, ts::VARCHAR, tz::VARCHAR, d::VARCHAR FROM t ORDER BY id";
    let (before, after) = (rows_of(&mut a, sql).await, rows_of(&mut b, sql).await);
    assert_eq!(after, before, "{script}");

    drop((a, b));
    for p in [&pa, &pb] {
        let _ = std::fs::remove_file(p);
        let _ = std::fs::remove_file(p.with_extension("duckdb.wal"));
    }
}
