//! The requests DBine writes, checked against Pinecone's own OpenAPI
//! specifications (github.com/pinecone-io/pinecone-api) of API 2026-04, the
//! vector indexes', and of API 2026-07, the document indexes' and the
//! namespace aliases', served by Prism, the mock Pinecone's docs recommend.
//! Pinecone Local speaks an older shape and none of the operations
//! (backups, schedules, imports, namespaces) nor document indexes, so this
//! is what checks the requests against the versions the driver sends.
//! Prism refuses a request that breaks the spec (422, with the violations)
//! and answers the rest with the spec's example. The session's own
//! control-plane work (backups, jobs, dependencies) runs against the
//! control mock too; nothing here reaches the example hosts the mock gives.
//!
//! ```sh
//! git clone --depth 1 https://github.com/pinecone-io/pinecone-api.git /tmp/pinecone-api
//! for x in "25088 2026-04/db_control_2026-04" "25089 2026-04/db_data_2026-04" \
//!          "25090 2026-07/db_control_2026-07" "25091 2026-07/db_data_2026-07"; do
//!   set -- $x
//!   docker run -d --name dbine-test-pinecone-prism-$1 -p 127.0.0.1:$1:4010 -v /tmp/pinecone-api:/specs:ro \
//!     stoplight/prism:5.14.3 mock -h 0.0.0.0 -p 4010 /specs/$2.oas.yaml
//! done   # or, without Docker: npx @stoplight/prism-cli@5.14.2 mock -p <port> /tmp/pinecone-api/<spec>
//! DBINE_TEST_PINECONE_SPEC_CONTROL=http://127.0.0.1:25088 DBINE_TEST_PINECONE_SPEC_DATA=http://127.0.0.1:25089 \
//! DBINE_TEST_PINECONE_SPEC07_CONTROL=http://127.0.0.1:25090 DBINE_TEST_PINECONE_SPEC07_DATA=http://127.0.0.1:25091 \
//!   cargo test -p dbine-driver-pinecone --test spec -- --ignored
//! ```

use dbine_driver::{
    ColumnDef, ColumnFilter, DdlParts, Driver, FilterOp, IndexDef, ObjectRef, RowChange,
    TableChange, TableSchema, VectorIndex,
};
use dbine_driver_elasticsearch::console::{self, Command};
use serde_json::json;
use std::sync::Arc;

const DATA_OPS: &[&str] = &[
    "query",
    "vectors",
    "describe_index_stats",
    "namespaces",
    "bulk",
    "records",
    "namespace-aliases",
];

fn driver() -> Arc<dyn Driver> {
    dbine_driver_pinecone::drivers().remove(0)
}

fn index() -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: "movies".into(),
    }
}

fn table(
    columns: &[(&str, &str)],
    vector: Option<(&str, &str)>,
    filterable: &[&str],
    options: &[(&str, &str)],
) -> TableSchema {
    let mut indexes: Vec<IndexDef> = vector
        .iter()
        .map(|(c, m)| IndexDef {
            name: c.to_string(),
            columns: vec![c.to_string()],
            vector: Some(VectorIndex {
                algorithm: None,
                metric: Some(m.to_string()),
                params: Default::default(),
            }),
            ..Default::default()
        })
        .collect();
    indexes.extend(filterable.iter().map(|f| IndexDef {
        name: f.to_string(),
        columns: vec![f.to_string()],
        ..Default::default()
    }));
    TableSchema {
        kind: "collection".into(),
        name: "movies".into(),
        columns: columns
            .iter()
            .map(|(n, t)| ColumnDef {
                name: n.to_string(),
                data_type: t.to_string(),
                ..Default::default()
            })
            .collect(),
        indexes,
        options: options
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Default::default()
    }
}

/// Sends `script`'s requests to the mocks; the violations Prism reports.
async fn check(
    client: &reqwest::Client,
    control: &str,
    data: &str,
    script: &str,
    ns: Option<&str>,
) -> Vec<String> {
    check_as(client, control, data, script, ns, "2026-04").await
}

/// [`check`], with the API version `version`.
async fn check_as(
    client: &reqwest::Client,
    control: &str,
    data: &str,
    script: &str,
    ns: Option<&str>,
    version: &str,
) -> Vec<String> {
    let mut bad = Vec::new();
    for c in console::parse(script).unwrap_or_else(|e| panic!("{e}: {script}")) {
        let Command::Http(req) = c else { continue };
        let segments: Vec<&str> = req
            .path_only()
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let (url, mut body) = match segments.as_slice() {
            ["indexes", _, op, ..] if DATA_OPS.contains(op) => {
                let rest = req.path.splitn(4, '/').nth(3).unwrap_or_default();
                (format!("{data}/{rest}"), req.body.clone())
            }
            _ => (format!("{control}{}", req.path), req.body.clone()),
        };
        // The tab's namespace, as the session adds it.
        if let (Some(n), Some(b)) = (ns, body.as_mut()) {
            if let Ok(serde_json::Value::Object(mut o)) =
                serde_json::from_str::<serde_json::Value>(b)
            {
                o.entry("namespace").or_insert(json!(n));
                *b = serde_json::Value::Object(o).to_string();
            }
        }
        let mut rb = client
            .request(
                reqwest::Method::from_bytes(req.method.as_bytes()).unwrap(),
                &url,
            )
            .header("Api-Key", "test-key")
            .header("X-Pinecone-Api-Version", version);
        if let Some(b) = body {
            rb = rb.header("Content-Type", "application/json").body(b);
        }
        let resp = rb.send().await.expect("the mock answers");
        let status = resp.status().as_u16();
        if status == 422 || status == 400 || status == 405 || status == 404 {
            bad.push(format!(
                "{} {} -> {status}: {}",
                req.method,
                req.path,
                resp.text().await.unwrap_or_default()
            ));
        }
    }
    bad
}

#[tokio::test]
#[ignore]
async fn the_requests_follow_the_2026_04_spec() {
    let (Ok(control), Ok(data)) = (
        std::env::var("DBINE_TEST_PINECONE_SPEC_CONTROL"),
        std::env::var("DBINE_TEST_PINECONE_SPEC_DATA"),
    ) else {
        eprintln!("DBINE_TEST_PINECONE_SPEC_CONTROL / _DATA not set; skipping");
        return;
    };
    let d = driver();
    let client = reqwest::Client::new();
    let mut scripts: Vec<(String, Option<&str>)> = Vec::new();
    let all = DdlParts {
        drop: true,
        create: true,
        indexes: true,
        ..Default::default()
    };
    let rc = r#"{"mode":"Dedicated","dedicated":{"node_type":"b1","scaling":"Manual","manual":{"replicas":1,"shards":1}}}"#;
    // The designer's indexes: serverless, sparse, hybrid, pod, BYOC, a hosted model.
    for t in [
        table(
            &[("values", "vector(1536)"), ("genre", "string")],
            Some(("values", "cosine")),
            &["genre"],
            &[
                ("deletion_protection", "enabled"),
                ("tags", r#"{"team":"search"}"#),
                ("read_capacity", rc),
            ],
        ),
        table(&[("sparse_values", "sparse_vector")], None, &[], &[]),
        table(
            &[("values", "vector(8)"), ("sparse_values", "sparse_vector")],
            Some(("values", "ip")),
            &[],
            &[],
        ),
        table(
            &[("values", "vector(8)")],
            Some(("values", "l2")),
            &["genre"],
            &[
                ("spec", "pod"),
                ("environment", "us-east-1-aws"),
                ("pod_type", "p1.x1"),
                ("pods", "1"),
                ("replicas", "1"),
                ("shards", "1"),
            ],
        ),
        table(
            &[("values", "vector(8)")],
            None,
            &["genre"],
            &[
                ("spec", "byoc"),
                ("environment", "my-env"),
                ("read_capacity", rc),
            ],
        ),
        table(
            &[("chunk_text", "string")],
            None,
            &["category"],
            &[
                (
                    "embed",
                    r#"{"model":"llama-text-embed-v2","field_map":{"text":"chunk_text"},"read_parameters":{"input_type":"query"},"write_parameters":{"input_type":"passage"}}"#,
                ),
                ("tags", r#"{"a":"b"}"#),
            ],
        ),
    ] {
        scripts.push((d.table_ddl(&t, all).unwrap(), None));
    }
    // Schema sync's PATCHes.
    let base = |o: &[(&str, &str)]| {
        table(
            &[("values", "vector(8)")],
            Some(("values", "cosine")),
            &[],
            o,
        )
    };
    let pod = |o: &[(&str, &str)]| {
        let mut all = vec![("spec", "pod"), ("environment", "e")];
        all.extend_from_slice(o);
        table(
            &[("values", "vector(8)")],
            Some(("values", "cosine")),
            &[],
            &all,
        )
    };
    let model = |m: &str| table(&[("chunk_text", "string")], None, &[], &[("embed", m)]);
    for (old, new) in [
        (
            base(&[
                ("deletion_protection", "disabled"),
                ("tags", r#"{"a":"1"}"#),
            ]),
            base(&[("deletion_protection", "enabled"), ("tags", r#"{"b":"2"}"#)]),
        ),
        (base(&[]), base(&[("read_capacity", rc)])),
        (base(&[("read_capacity", rc)]), base(&[])),
        (
            pod(&[("replicas", "1"), ("pod_type", "p1.x1")]),
            pod(&[("replicas", "2"), ("pod_type", "p1.x2")]),
        ),
        (
            model(r#"{"model":"llama-text-embed-v2","field_map":{"text":"a"}}"#),
            model(
                r#"{"model":"llama-text-embed-v2","field_map":{"text":"b"},"read_parameters":{"input_type":"query"}}"#,
            ),
        ),
    ] {
        let s = d.sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert!(!s.statements.is_empty());
        scripts.extend(s.statements.into_iter().map(|st| (st, None)));
    }
    // The grid's scripts, in a namespace.
    scripts.push((
        d.insert_script(
            &index(),
            &[
                "id".into(),
                "genre".into(),
                "tags".into(),
                "values".into(),
                "sparse_values".into(),
            ],
            &[vec![
                json!("a"),
                json!("drama"),
                json!("[\"x\"]"),
                json!([0.1, 0.2]),
                json!("{\"indices\":[1],\"values\":[0.5]}"),
            ]],
        )
        .unwrap(),
        Some("en"),
    ));
    scripts.push((
        d.update_script(
            &index(),
            &[RowChange {
                key: vec![("id".into(), json!("a"))],
                set: vec![
                    ("genre".into(), json!("x")),
                    ("values".into(), json!([1, 2])),
                    (
                        "sparse_values".into(),
                        json!("{\"indices\":[2],\"values\":[1]}"),
                    ),
                ],
                row: vec![],
                ..Default::default()
            }],
        )
        .unwrap(),
        Some("en"),
    ));
    scripts.push((
        d.delete_script(&index(), &[vec![("id".into(), json!("a"))]])
            .unwrap(),
        Some("en"),
    ));
    // The browse's filtered requests.
    let browse = "GET /indexes/movies/vectors/list?namespace=en&limit=100&fetch=true";
    let f = |c: &str, op: FilterOp, v: Vec<serde_json::Value>| ColumnFilter {
        column: c.into(),
        op,
        values: v,
        sql: None,
    };
    scripts.push((
        d.filtered_browse(
            browse,
            &[
                f("genre", FilterOp::In, vec![json!("a"), json!("b")]),
                f("year", FilterOp::Ge, vec![json!(2000)]),
                f("seen", FilterOp::IsNull, vec![]),
            ],
        )
        .unwrap(),
        None,
    ));
    scripts.push((
        d.filtered_browse(
            browse,
            &[f("id", FilterOp::In, vec![json!("a"), json!("b c")])],
        )
        .unwrap(),
        None,
    ));
    // What the session sends on its own: the browse's list and fetch, a
    // fetch by metadata's next page, the stats, the fixed query of a pod
    // index, emptying a namespace, and the console's index requests.
    scripts.push((
        r#"GET /indexes/movies/vectors/list?limit=100&namespace=en&prefix=doc&paginationToken=abc

GET /indexes/movies/vectors/fetch?ids=a&ids=b%20c&namespace=en

POST /indexes/movies/vectors/fetch_by_metadata
{"filter":{"genre":{"$eq":"x"}},"limit":1000,"namespace":"en","paginationToken":"abc"}

POST /indexes/movies/describe_index_stats
{}

POST /indexes/movies/query
{"vector":[1,0,0],"topK":10000,"includeValues":false,"includeMetadata":false,"filter":{"genre":{"$eq":"x"}},"namespace":"en"}

POST /indexes/movies/vectors/delete
{"deleteAll":true,"namespace":"en"}

POST /indexes/movies/vectors/upsert
{"vectors":[{"id":"a","values":[1,2],"metadata":{"t":"x"}}],"namespace":"en"}

GET /indexes

GET /indexes/movies

DELETE /indexes/movies"#
            .to_string(),
        None,
    ));
    let mut bad = Vec::new();
    for (s, ns) in &scripts {
        bad.extend(check(&client, &control, &data, s, *ns).await);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

fn options(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A session of a connection to the control plane's mock.
async fn session(control: &str) -> Box<dyn dbine_driver::Session> {
    let mut cfg = dbine_driver::ConnectionConfig {
        driver: "pinecone".into(),
        host: control.into(),
        ..Default::default()
    };
    cfg.options.insert("api_key".into(), "test-key".into());
    driver()
        .connect(&cfg, None)
        .await
        .expect("connect to the mock")
}

#[tokio::test]
#[ignore]
async fn the_operations_requests_follow_the_2026_04_spec() {
    use dbine_driver::{BackupAction, DependencyScan, DependencyTarget};
    let (Ok(control), Ok(data)) = (
        std::env::var("DBINE_TEST_PINECONE_SPEC_CONTROL"),
        std::env::var("DBINE_TEST_PINECONE_SPEC_DATA"),
    ) else {
        eprintln!("DBINE_TEST_PINECONE_SPEC_CONTROL / _DATA not set; skipping");
        return;
    };
    let d = driver();
    let client = reqwest::Client::new();
    let backup = "backup:670e8400-e29b-41d4-a716-446655440001";
    let collection = "collection:films-2026:us-east-1-aws:1536";
    let mut scripts: Vec<String> = Vec::new();
    // The Backups tab's scripts.
    for action in [
        BackupAction::Backup {
            database: None,
            options: options(&[
                ("index", "movies"),
                ("name", "nightly"),
                ("description", "before v2"),
            ]),
        },
        BackupAction::Backup {
            database: None,
            options: options(&[("index", "movies")]),
        },
        BackupAction::Backup {
            database: None,
            options: options(&[
                ("index", "films"),
                ("kind", "collection"),
                ("name", "films-2026"),
            ]),
        },
        BackupAction::Restore {
            source: backup.into(),
            database: None,
            options: options(&[
                ("index_name", "movies-restored"),
                ("deletion_protection", "enabled"),
                ("tags", r#"{"from":"backup"}"#),
            ]),
        },
        BackupAction::Restore {
            source: collection.into(),
            database: None,
            options: options(&[("index_name", "films-2"), ("metric", "dotproduct")]),
        },
        BackupAction::Delete {
            source: backup.into(),
        },
        BackupAction::Delete {
            source: collection.into(),
        },
    ] {
        scripts.push(d.backup_script(&action).unwrap());
    }
    // What the session sends on its own: the imports, the namespaces, a
    // namespace dropped by its records, the health checks' fixes.
    scripts.push(
        r#"GET /indexes/movies/bulk/imports?limit=100

GET /indexes/movies/bulk/imports?limit=100&paginationToken=abc

GET /indexes/movies/bulk/imports/101

DELETE /indexes/movies/bulk/imports/101

POST /indexes/movies/bulk/imports
{"uri":"s3://bucket/movies/"}

POST /indexes/movies/namespaces
{"name":"fr"}

GET /indexes/movies/namespaces/en

DELETE /indexes/movies/namespaces/en

POST /indexes/movies/vectors/delete
{"deleteAll":true,"namespace":"en"}

PATCH /indexes/movies
{"deletion_protection":"enabled"}

PATCH /indexes/films
{"spec":{"pod":{"pod_type":"p1.x2"}}}

POST /indexes/movies/backup-schedules
{"name":"movies-weekly","schedule":{"type":"time-based","frequency":"weekly"},"retention":{"expire_after_days":30}}

GET /backups?limit=100&paginationToken=abc

GET /restore-jobs/670e8400-e29b-41d4-a716-446655440002"#
            .into(),
    );
    // The session against the control plane's mock: the backups' history,
    // a schedule's detail, runs, switch and script, a restore job, the
    // dependencies and the lineage with its jobs. A request the spec
    // refuses fails the call.
    let mut s = session(&control).await;
    assert!(!s.backups(None).await.unwrap().is_empty());
    let sid = "schedule:semantic-search/e88f7273-42aa-47e9-af73-593827136867";
    let detail = s.job_detail(sid).await.unwrap();
    assert!(!detail.properties.is_empty());
    assert!(!s.job_runs(sid, 10).await.unwrap().is_empty());
    s.set_job_enabled(sid, false).await.unwrap();
    scripts.push(s.job_script(sid).await.unwrap());
    let restore = "restore:670e8400-e29b-41d4-a716-446655440002";
    s.job_detail(restore).await.unwrap();
    scripts.push(s.job_script(restore).await.unwrap());
    let target = DependencyTarget {
        object: index(),
        column: None,
    };
    let scan = DependencyScan::new(d.info(), d.script_dialect(), false);
    // The 2026-04 mock has no conversion jobs (API 2026-07's): only that note.
    let only_conversions = |n: &Option<String>| {
        n.as_deref().is_none_or(|n| {
            n.starts_with("No se pudieron leer las conversiones") && !n.contains(" No se pudieron")
        })
    };
    let r = s.references(&target, &scan).await.unwrap();
    assert!(only_conversions(&r.note), "{:?}", r.note);
    let r = s.dependents(&target, &scan).await.unwrap();
    assert!(only_conversions(&r.note), "{:?}", r.note);
    let g = s
        .lineage_graph(
            "",
            &dbine_driver::dependencies::LineageScope {
                jobs: true,
                ..Default::default()
            },
            &scan,
        )
        .await
        .unwrap();
    // The 2026-04 mock has no conversion jobs (API 2026-07's): only that note.
    assert!(
        g.notes.iter().all(|n| n.contains("conversiones")),
        "{:?}",
        g.notes
    );
    assert!(!g.jobs.is_empty());
    let mut bad = Vec::new();
    for script in &scripts {
        bad.extend(check(&client, &control, &data, script, None).await);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[tokio::test]
#[ignore]
async fn the_document_indexes_requests_follow_the_2026_07_spec() {
    use dbine_driver::rename::DatabaseObject;
    let (Ok(control), Ok(data)) = (
        std::env::var("DBINE_TEST_PINECONE_SPEC07_CONTROL"),
        std::env::var("DBINE_TEST_PINECONE_SPEC07_DATA"),
    ) else {
        eprintln!("DBINE_TEST_PINECONE_SPEC07_CONTROL / _DATA not set; skipping");
        return;
    };
    let d = driver();
    let client = reqwest::Client::new();
    // The spec's example index is a document index: its definition is
    // API 2026-07's create request.
    let mut s = session(&control).await;
    let names: Vec<String> = s
        .list_objects()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.name)
        .collect();
    let doc = ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: names[0].clone(),
    };
    let def = s.definition(&doc).await.unwrap().unwrap();
    assert!(def.contains("\"schema\""), "{def}");
    let browse = s.browse_query(&doc, 10);
    assert!(browse.contains("/documents/list"), "{browse}");
    let mut scripts = vec![def];
    // The grid's scripts, written with DBine's shorthand: the session puts
    // the tab's namespace in the path, as here.
    let cols = ["_id".to_string(), "title".into(), "your_vector".into()];
    for script in [
        d.insert_script(
            &doc,
            &cols,
            &[vec![json!("a"), json!("x"), json!([0.1, 0.2])]],
        )
        .unwrap(),
        d.update_script(
            &doc,
            &[RowChange {
                key: vec![("_id".into(), json!("a"))],
                set: vec![
                    ("title".into(), json!("y")),
                    ("genre".into(), serde_json::Value::Null),
                ],
                row: vec![],
                ..Default::default()
            }],
        )
        .unwrap(),
        d.delete_script(&doc, &[vec![("_id".into(), json!("a"))]])
            .unwrap(),
    ] {
        scripts.push(script.replace("/documents/", "/namespaces/en/documents/"));
    }
    // What the session sends on its own: the browse's list and fetch, a
    // search, the aliases (listed, made by a rename, dropped).
    let rename = d
        .rename_database_script(
            "en",
            "english",
            &[DatabaseObject {
                kind: "collection".into(),
                name: doc.name.clone(),
                ..Default::default()
            }],
        )
        .unwrap();
    scripts.extend(rename.statements);
    scripts.push(format!(
        r#"POST /indexes/{i}/namespaces/en/documents/list
{{"limit":100}}

POST /indexes/{i}/namespaces/en/documents/list
{{"limit":100,"pagination_token":"abc"}}

POST /indexes/{i}/namespaces/en/documents/fetch
{{"ids":["a","b"]}}

POST /indexes/{i}/namespaces/en/documents/search
{{"score_by":[{{"type":"dense_vector","field":"your_vector","values":[0.1,0.2]}}],"top_k":5,"include_fields":["*"]}}

GET /indexes/{i}/namespace-aliases?limit=100

DELETE /indexes/{i}/namespace-aliases/english

GET /indexes/{i}"#,
        i = doc.name
    ));
    // The designer's document index, schema sync's PATCH, and what the
    // transfers, the sync by rows and a conversion send.
    let col = |n: &str, t: &str, o: &[(&str, &str)]| dbine_driver::ColumnDef {
        name: n.into(),
        data_type: t.into(),
        options: o
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Default::default()
    };
    let designed = TableSchema {
        kind: "collection".into(),
        name: "docs".into(),
        columns: vec![
            col("_id", "string", &[]),
            col("embedding", "vector(8)", &[]),
            col("keywords", "sparse_vector", &[]),
            col(
                "title",
                "string",
                &[
                    ("full_text_search", r#"{"language":"es"}"#),
                    ("store_text", "true"),
                ],
            ),
            col("genre", "string", &[]),
        ],
        options: [
            ("api", "documents"),
            ("cloud", "aws"),
            ("region", "us-east-1"),
            ("deletion_protection", "enabled"),
            ("tags", r#"{"team":"search"}"#),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect(),
        ..Default::default()
    };
    scripts.push(
        d.table_ddl(
            &designed,
            DdlParts {
                drop: true,
                create: true,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let mut changed = designed.clone();
    changed
        .options
        .insert("deletion_protection".into(), "disabled".into());
    changed
        .options
        .insert("tags".into(), r#"{"owner":"ana"}"#.into());
    // Not a dedicated read capacity here: the spec's `ReadCapacityPatch` is
    // a `oneOf` whose on-demand branch takes any `mode`, so Prism finds a
    // dedicated body matches both and refuses it (Pinecone goes by the
    // discriminator, `mode`).
    let sync = d
        .sync_script(&[TableChange::Alter {
            old: designed.clone(),
            new: changed,
        }])
        .unwrap();
    assert_eq!(sync.statements.len(), 1);
    scripts.extend(sync.statements);
    scripts.push(format!(
        r#"POST /indexes/{i}/namespaces/en/documents/upsert
{{"documents":[{{"_id":"a","your_vector":[0.1,0.2],"title":"x","year":2020}},{{"_id":"b","your_vector":[0.3,0.4]}}]}}

POST /indexes/{i}/namespaces/en/documents/fetch
{{"filter":{{"title":{{"$eq":"x"}}}},"limit":1000}}

POST /indexes/{i}/namespaces/en/documents/fetch
{{"filter":{{"title":{{"$eq":"x"}}}},"limit":1000,"pagination_token":"abc"}}

POST /indexes/{i}/namespaces/en/documents/delete
{{"delete_all":true}}

POST /indexes/{i}/namespaces/en/documents/delete
{{"ids":["a","b"]}}

POST /indexes/{i}/describe_index_stats
{{}}

POST /indexes/movies/convert
{{"name":"movies-docs","schema":{{"fields":{{"values":{{"type":"dense_vector","dimension":1536,"metric":"cosine"}},"sparse_values":{{"type":"sparse_vector"}}}}}},"error_mode":{{"on_error":"abort"}}}}

GET /conversion-jobs?limit=100

GET /conversion-jobs/670e8400-e29b-41d4-a716-446655440001

POST /conversion-jobs/670e8400-e29b-41d4-a716-446655440001/cancel"#,
        i = doc.name
    ));
    let mut bad = Vec::new();
    for script in &scripts {
        bad.extend(check_as(&client, &control, &data, script, None, "2026-07").await);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}
