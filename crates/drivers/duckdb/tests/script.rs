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
