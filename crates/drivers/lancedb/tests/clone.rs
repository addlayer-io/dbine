//! "Clonar tabla" end to end against a real LanceDB database, through the
//! app's own clone (`dbine_transfer::clone_table`): the generic path (the
//! table's schema, `table_ddl`, the typed read and the bulk load), with no
//! `clone_script` or `copy_native` of the driver's. A temp directory,
//! removed at the end.

use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use dbine_transfer::clone_table::{
    clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
};
use serde_json::Value;
use std::sync::Arc;

fn cfg(dir: &std::path::Path) -> ConnectionConfig {
    ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_lancedb::drivers().remove(0)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.expect(text);
    out
}

async fn sorted_rows(s: &mut Box<dyn Session>, name: &str) -> Vec<Vec<Value>> {
    let mut rows = run(s, &format!("SELECT * FROM \"{name}\""))
        .await
        .results
        .remove(0)
        .rows;
    rows.sort_by_key(|r| r.iter().map(Value::to_string).collect::<Vec<_>>().join("|"));
    rows
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clone_table_copies_a_table_whole() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = driver().connect(&cfg(dir.path()), None).await.unwrap();
    run(
        &mut s,
        "CREATE TABLE docs (id BIGINT NOT NULL, body VARCHAR, tags VARCHAR[], meta STRUCT(a INT, b VARCHAR), emb FLOAT[4], bits UTINYINT[2], PRIMARY KEY (id))",
    )
    .await;
    run(
        &mut s,
        "INSERT INTO docs VALUES (1, 'hola mundo', ['x', 'y'], named_struct('a', 1, 'b', 'q'), [0.1, 0.2, 0.3, 0.4], [1, 255]), (2, NULL, NULL, NULL, NULL, NULL)",
    )
    .await;
    run(
        &mut s,
        "INSERT INTO docs SELECT value + 10, 'w', NULL AS t, NULL AS m, [random(), random(), random(), random()], [0, 1] FROM generate_series(1, 300)",
    )
    .await;
    run(
        &mut s,
        "CREATE INDEX body_fts ON docs (body) USING FTS WITH (with_position = true)",
    )
    .await;
    run(
        &mut s,
        "CREATE INDEX emb_idx ON docs (emb) USING IVF_HNSW_SQ WITH (metric = 'cosine', num_partitions = 2, m = 10, ef_construction = 64)",
    )
    .await;
    let endpoints = Arc::new(ConfigEndpoints {
        driver: driver(),
        config: cfg(dir.path()),
        database: None,
    });
    let req = CloneRequest {
        source: ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "docs".into(),
        },
        new_name: "docs_copia".into(),
        options: CloneOptions::default(),
    };
    let report = clone_table(endpoints, req, &CloneControl::default(), |_| {})
        .await
        .expect("the clone");
    assert_eq!(report.rows, 302);
    assert_eq!(
        sorted_rows(&mut s, "docs_copia").await,
        sorted_rows(&mut s, "docs").await,
        "the same rows"
    );
    let a = s
        .definition(&ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "docs".into(),
        })
        .await
        .unwrap()
        .unwrap();
    let b = s
        .definition(&ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "docs_copia".into(),
        })
        .await
        .unwrap()
        .unwrap();
    // The app's clone names each index after the new table.
    assert_eq!(
        b.replace("\"docs_copia_", "\"")
            .replace("docs_copia", "docs"),
        a,
        "the same columns, key and indexes"
    );
}
