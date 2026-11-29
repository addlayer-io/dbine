//! The requests DBine writes, checked against Pinecone's own OpenAPI
//! specification of API 2026-04 (github.com/pinecone-io/pinecone-api),
//! served by Prism, the mock Pinecone's docs recommend. Pinecone Local
//! speaks an older shape, so this is what checks the requests against the
//! version the driver sends. Prism refuses a request that breaks the spec
//! (422, with the violations) and answers the rest with the spec's example.
//!
//! ```sh
//! git clone --depth 1 https://github.com/pinecone-io/pinecone-api.git /tmp/pinecone-api
//! docker run -d --name dbine-test-pinecone-prism-control --platform linux/amd64 -p 127.0.0.1:25078:4010 \
//!   -v /tmp/pinecone-api:/specs:ro stoplight/prism:5.14.3 mock -h 0.0.0.0 -p 4010 /specs/2026-04/db_control_2026-04.oas.yaml
//! docker run -d --name dbine-test-pinecone-prism-data --platform linux/amd64 -p 127.0.0.1:25079:4010 \
//!   -v /tmp/pinecone-api:/specs:ro stoplight/prism:5.14.3 mock -h 0.0.0.0 -p 4010 /specs/2026-04/db_data_2026-04.oas.yaml
//! DBINE_TEST_PINECONE_SPEC_CONTROL=http://127.0.0.1:25078 DBINE_TEST_PINECONE_SPEC_DATA=http://127.0.0.1:25079 \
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
            .header("X-Pinecone-Api-Version", "2026-04");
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
