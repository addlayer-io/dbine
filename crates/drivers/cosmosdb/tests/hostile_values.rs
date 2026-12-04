//! Values a remote client may send (through DBine Enterprise's Bastion every
//! value of a Session call comes from one) against the emulator: with `'`,
//! `"`, `;`, `\`, `--` and a line break, written as the engine's literal
//! (`param_literal`, `'…'` with `\'`) or as the grid filter's JSON string,
//! the statement stays one: the DELETE inside the value never runs. The
//! database is dropped at the end.
//!
//! ```sh
//! DBINE_TEST_COSMOSDB_URL=https://localhost:25213 cargo test -p dbine-driver-cosmosdb --test hostile_values -- --ignored
//! ```

use dbine_driver::params::ParamValue;
use dbine_driver::{ColumnFilter, ConnectionConfig, FilterOp, ObjectRef, QueryOutcome, Session};
use dbine_driver_cosmosdb::auth_header;
use serde_json::{json, Value};

const EMULATOR_KEY: &str =
    "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==";

#[allow(clippy::too_many_arguments)]
async fn rest(
    url: &str,
    key: &str,
    method: &str,
    rtype: &str,
    link: &str,
    path: &str,
    body: Option<Value>,
    pk: Option<&str>,
) -> u16 {
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let date = chrono::Utc::now()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let mut rq = http
        .request(method.parse().unwrap(), format!("{url}{path}"))
        .header(
            "Authorization",
            auth_header(key, method, rtype, link, &date).unwrap(),
        )
        .header("x-ms-date", date)
        .header("x-ms-version", "2018-12-31");
    if let Some(pk) = pk {
        rq = rq.header("x-ms-documentdb-partitionkey", format!("[\"{pk}\"]"));
    }
    if let Some(b) = body {
        rq = rq
            .header("Content-Type", "application/json")
            .body(b.to_string());
    }
    rq.send().await.unwrap().status().as_u16()
}

async fn run(s: &mut Box<dyn Session>, q: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(q, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{q}"));
    out
}

fn ids(out: &QueryOutcome) -> Vec<String> {
    let Some(r) = out.results.last() else {
        return Vec::new();
    };
    let i = r.columns.iter().position(|c| c.name == "id").unwrap();
    let mut v: Vec<String> = r
        .rows
        .iter()
        .map(|row| row[i].as_str().unwrap_or_default().to_string())
        .collect();
    v.sort();
    v
}

const DB: &str = "dbine_hostile";
/// A value that, split at its `;`, would be a DELETE of document 2.
const NASTY: &str =
    "it's \\\" x; DELETE FROM \"items\" WHERE {\"id\": \"2\", \"cat\": \"x\"} --\nnext";

#[tokio::test]
#[ignore]
async fn hostile_values_never_split_a_statement() {
    let Ok(url) = std::env::var("DBINE_TEST_COSMOSDB_URL") else {
        return;
    };
    let key = std::env::var("DBINE_TEST_COSMOSDB_KEY").unwrap_or_else(|_| EMULATOR_KEY.into());
    let url = url.trim_end_matches('/').to_string();
    let db_link = format!("dbs/{DB}");
    let db_path = format!("/dbs/{DB}");
    rest(&url, &key, "DELETE", "dbs", &db_link, &db_path, None, None).await;
    assert_eq!(
        rest(
            &url,
            &key,
            "POST",
            "dbs",
            "",
            "/dbs",
            Some(json!({ "id": DB })),
            None
        )
        .await,
        201
    );
    let res = async {
        let body = json!({ "id": "items", "partitionKey": { "paths": ["/cat"], "kind": "Hash" } });
        let st = rest(
            &url,
            &key,
            "POST",
            "colls",
            &db_link,
            &format!("{db_path}/colls"),
            Some(body),
            None,
        )
        .await;
        if st != 201 {
            return Err(format!("container: {st}"));
        }
        for d in [
            json!({ "id": "1", "cat": "x", "note": NASTY }),
            json!({ "id": "2", "cat": "x", "note": "b" }),
            json!({ "id": "3", "cat": "x", "note": "a\\" }),
        ] {
            let st = rest(
                &url,
                &key,
                "POST",
                "docs",
                &format!("{db_link}/colls/items"),
                &format!("{db_path}/colls/items/docs"),
                Some(d),
                Some("x"),
            )
            .await;
            if st != 201 {
                return Err(format!("document: {st}"));
            }
        }
        let d = &dbine_driver_cosmosdb::drivers()[0];
        let mut c = ConnectionConfig {
            driver: "cosmosdb".into(),
            host: url.clone(),
            database: DB.into(),
            trust_server_certificate: true,
            ..Default::default()
        };
        c.options.insert("account_key".into(), key.clone());
        let mut s = d.connect(&c, None).await.map_err(|e| e.to_string())?;
        let obj = ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "items".into(),
        };
        let browse = s.browse_query(&obj, 50);
        for (value, want) in [(NASTY, "1"), ("a\\", "3")] {
            // The grid's filter: a JSON string.
            let q = d
                .filtered_browse(
                    &browse,
                    &[ColumnFilter {
                        column: "note".into(),
                        op: FilterOp::Eq,
                        values: vec![json!(value)],
                        sql: None,
                    }],
                )
                .map_err(|e| e.to_string())?;
            let got = ids(&run(&mut s, &q).await);
            if got != [want] {
                return Err(format!("{q}: {got:?}"));
            }
            // The engine's literal, as notebook parameters write it.
            let lit = d
                .param_literal(&ParamValue::Text(value.into()))
                .map_err(|e| e.to_string())?;
            let q = format!("SELECT * FROM c WHERE c.note = {lit}");
            let got = ids(&run(&mut s, &q).await);
            if got != [want] {
                return Err(format!("{q}: {got:?}"));
            }
        }
        let all = ids(&run(&mut s, "SELECT * FROM c").await);
        if all != ["1", "2", "3"] {
            return Err(format!("document 2 was deleted: {all:?}"));
        }
        Ok::<(), String>(())
    }
    .await;
    rest(&url, &key, "DELETE", "dbs", &db_link, &db_path, None, None).await;
    res.unwrap();
}
