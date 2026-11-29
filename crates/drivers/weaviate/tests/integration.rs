//! Against a real Weaviate. Reads `DBINE_TEST_WEAVIATE_URL`, and for the
//! API keys `DBINE_TEST_WEAVIATE_KEY_URL` (a server with anonymous access
//! off, `AUTHENTICATION_APIKEY_ALLOWED_KEYS=admin-key-123,read-key-456`,
//! `AUTHENTICATION_APIKEY_USERS=admin,reader` and RBAC with `admin` as root,
//! `AUTHORIZATION_RBAC_ROOT_USERS=admin`; the test gives `reader` the viewer
//! role itself). Each test makes its own collections (`DbineIt*`)
//! and drops them at the end, even when a check fails. The reads go
//! through Weaviate's gRPC API: `DBINE_TEST_WEAVIATE_GRPC_PORT` and
//! `DBINE_TEST_WEAVIATE_KEY_GRPC_PORT` name the servers' gRPC ports
//! (without them the driver tries 50051, then gRPC-Web on the REST port).
//!
//! ```sh
//! docker run -d --name dbine-test-weaviate -p 127.0.0.1:25067:8080 -p 127.0.0.1:25068:50051 \
//!   -e AUTHENTICATION_ANONYMOUS_ACCESS_ENABLED=true -e DEFAULT_VECTORIZER_MODULE=none \
//!   -e PERSISTENCE_DATA_PATH=/var/lib/weaviate -e ENABLE_MODULES=backup-filesystem \
//!   -e BACKUP_FILESYSTEM_PATH=/tmp/backups -e CLUSTER_HOSTNAME=node1 \
//!   cr.weaviate.io/semitechnologies/weaviate:latest
//! docker run -d --name dbine-test-weaviate-key -p 127.0.0.1:25074:8080 -p 127.0.0.1:25092:50051 \
//!   -e AUTHENTICATION_ANONYMOUS_ACCESS_ENABLED=false -e AUTHENTICATION_APIKEY_ENABLED=true \
//!   -e AUTHENTICATION_APIKEY_ALLOWED_KEYS=admin-key-123,read-key-456 \
//!   -e AUTHENTICATION_APIKEY_USERS=admin,reader -e AUTHORIZATION_RBAC_ENABLED=true \
//!   -e AUTHORIZATION_RBAC_ROOT_USERS=admin -e DEFAULT_VECTORIZER_MODULE=none \
//!   -e PERSISTENCE_DATA_PATH=/var/lib/weaviate -e CLUSTER_HOSTNAME=node1 \
//!   cr.weaviate.io/semitechnologies/weaviate:latest
//! DBINE_TEST_WEAVIATE_URL=http://127.0.0.1:25067 DBINE_TEST_WEAVIATE_GRPC_PORT=25068 \
//! DBINE_TEST_WEAVIATE_KEY_URL=http://127.0.0.1:25074 DBINE_TEST_WEAVIATE_KEY_GRPC_PORT=25092 \
//!   cargo test -p dbine-driver-weaviate --test integration -- --ignored
//! ```

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Error, FilterOp, ObjectRef, QueryOutcome, Session, SortKey,
    VectorElement, VectorMeta,
};
use futures::FutureExt;
use serde_json::json;
use std::panic::AssertUnwindSafe;

fn cfg(url: &str, key: Option<&str>, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "weaviate".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    if let Some(k) = key {
        c.options.insert("api_key".into(), k.into());
    }
    if let Some(p) = grpc_port(url) {
        c.options.insert("grpc_port".into(), p);
    }
    c
}

/// The gRPC port of the server at `url`, when the environment names it
/// (`DBINE_TEST_WEAVIATE_GRPC_PORT`, `DBINE_TEST_WEAVIATE_KEY_GRPC_PORT`):
/// without it the driver tries 50051 and then gRPC-Web on the REST port.
fn grpc_port(url: &str) -> Option<String> {
    let of = |u: &str, p: &str| {
        (std::env::var(u).ok().as_deref() == Some(url))
            .then(|| std::env::var(p).ok())
            .flatten()
    };
    of("DBINE_TEST_WEAVIATE_URL", "DBINE_TEST_WEAVIATE_GRPC_PORT").or_else(|| {
        of(
            "DBINE_TEST_WEAVIATE_KEY_URL",
            "DBINE_TEST_WEAVIATE_KEY_GRPC_PORT",
        )
    })
}

/// How the session reads: the server's properties say it.
async fn transport(s: &mut Box<dyn Session>) -> String {
    s.database_properties("default")
        .await
        .unwrap()
        .info
        .into_iter()
        .find(|p| p.label == "Lecturas y búsquedas")
        .map(|p| p.value)
        .unwrap_or_default()
}

/// Whether the server at `url` has its GraphQL API (`DISABLE_GRAPHQL`
/// off): without it, it answers 422 "graphql api is disabled".
async fn graphql_on(url: &str) -> bool {
    let body = reqwest::Client::new()
        .post(format!("{url}/v1/graphql"))
        .json(&json!({"query": "{ __typename }"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // (A server with no collection yet has no GraphQL schema: another error.)
    !body.contains("graphql api is disabled")
}

fn driver() -> std::sync::Arc<dyn dbine_driver::Driver> {
    dbine_driver_weaviate::drivers().remove(0)
}

async fn connect(c: &ConnectionConfig) -> Result<Box<dyn Session>, Error> {
    driver().connect(c, None).await
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn names(out: &QueryOutcome, i: usize) -> Vec<String> {
    out.results[i]
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

fn object(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

/// Makes `name` with two named vectors and typed properties, and three
/// objects.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /v1/schema
{{"class":"{name}","properties":[
  {{"name":"title","dataType":["text"]}},
  {{"name":"n","dataType":["int"]}},
  {{"name":"price","dataType":["number"]}},
  {{"name":"tags","dataType":["text[]"],"tokenization":"field"}},
  {{"name":"when","dataType":["date"]}}],
 "vectorConfig":{{
  "text":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw","vectorIndexConfig":{{"distance":"cosine"}}}},
  "image":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"flat","vectorIndexConfig":{{"distance":"dot"}}}}}}}}

POST /v1/batch/objects
{{"objects":[
 {{"class":"{name}","id":"00000000-0000-0000-0000-000000000001","properties":{{"title":"uno","n":1,"price":3.5,"tags":["x","y"],"when":"2024-01-31T10:00:00Z"}},"vectors":{{"text":[0.1,0.2,0.3,0.4],"image":[1,0,0]}}}},
 {{"class":"{name}","id":"00000000-0000-0000-0000-000000000002","properties":{{"title":"dos","n":2,"price":7}},"vectors":{{"text":[0.4,0.3,0.2,0.1],"image":[0,1,0]}}}},
 {{"class":"{name}","id":"00000000-0000-0000-0000-000000000003","properties":{{"title":"tres","n":3}},"vectors":{{"text":[0.2,0.2,0.2,0.2]}}}}]}}"#
        ),
    )
    .await
    .expect("seed");
}

async fn drop_all(url: &str, names: &[&str]) {
    if let Ok(mut s) = connect(&cfg(url, None, false)).await {
        for n in names {
            let _ = run(&mut s, &format!("DELETE /v1/schema/{n}")).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_tree_the_columns_the_console_and_read_only() {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let (a, copy, mt) = ("DbineItCore", "DbineItCoreCopy", "DbineItCoreMt");
    drop_all(&url, &[a, copy, mt]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, None, false)).await.expect("connect");
        assert!(s.server_version().await.unwrap().starts_with("Weaviate 1."));
        assert_eq!(s.list_databases().await.unwrap(), ["default"]);
        seed(&mut s, a).await;
        run(
            &mut s,
            &format!(
                r#"POST /v1/schema
{{"class":"{mt}","multiTenancyConfig":{{"enabled":true}},"properties":[{{"name":"title","dataType":["text"]}}],"vectorizer":"none"}}

POST /v1/schema/{mt}/tenants
[{{"name":"t1"}},{{"name":"t2"}}]

POST /v1/objects
{{"class":"{mt}","tenant":"t1","properties":{{"title":"hola"}},"vector":[1,2]}}"#
            ),
        )
        .await
        .expect("tenants");

        // The tree: the collections and the tenants.
        let objects = s.list_objects().await.unwrap();
        assert!(
            objects.iter().any(|o| o.name == a && o.kind == "collection"),
            "{objects:?}"
        );
        assert!(
            objects
                .iter()
                .any(|o| o.name == format!("{mt}/t1") && o.kind == "tenant"),
            "{objects:?}"
        );
        let page = s
            .list_objects_page(&dbine_driver::ObjectQuery {
                kind: Some("tenant".into()),
                pattern: Some(format!("{mt}/")),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.objects.len(), 2);

        // Columns: id, the properties with their types, the vectors' sizes.
        let cols = s.columns(&object("collection", a)).await.unwrap();
        let got: Vec<(&str, &str)> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "uuid"),
                ("title", "text"),
                ("n", "int"),
                ("price", "number"),
                ("tags", "text[]"),
                ("when", "date"),
                ("image", "vector(3)"),
                ("text", "vector(4)"),
            ]
        );
        let tcols = s
            .columns(&object("tenant", &format!("{mt}/t1")))
            .await
            .unwrap();
        assert_eq!(tcols.last().unwrap().data_type, "vector(2)");

        // The definition makes the same collection again.
        let def = s
            .definition(&object("collection", a))
            .await
            .unwrap()
            .unwrap();
        assert!(def.starts_with("POST /v1/schema\n"), "{def}");
        let again = def.replacen(&format!("\"{a}\""), &format!("\"{copy}\""), 1);
        run(&mut s, &again).await.expect("the definition runs");
        let copied = s.columns(&object("collection", copy)).await.unwrap();
        assert_eq!(copied.len(), cols.len());
        let tdef = s
            .definition(&object("tenant", &format!("{mt}/t2")))
            .await
            .unwrap()
            .unwrap();
        assert!(
            tdef.starts_with(&format!("POST /v1/schema/{mt}/tenants\n")),
            "{tdef}"
        );
        // The collection with tenants recreates too (without sharding).
        let mdef = s
            .definition(&object("collection", mt))
            .await
            .unwrap()
            .unwrap();
        run(&mut s, &format!("DELETE /v1/schema/{mt}\n\n{mdef}"))
            .await
            .expect("the collection with tenants is made again");
        run(
            &mut s,
            &format!(
                "{tdef}\n\nPOST /v1/objects\n{{\"class\":\"{mt}\",\"tenant\":\"t2\",\"properties\":{{\"title\":\"chau\"}},\"vector\":[3,4]}}"
            ),
        )
        .await
        .expect("its tenant back");

        // Browsing: one row per object, the vectors marked, over gRPC.
        let browse = s.browse_query(&object("collection", a), 50);
        assert!(browse.contains("SEARCH\n{"), "{browse}");
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(
            names(&out, 0),
            ["id", "title", "n", "price", "tags", "when", "image", "text"]
        );
        assert_eq!(out.results[0].rows.len(), 3);
        let cols = &out.results[0].columns;
        let text = cols.iter().find(|c| c.name == "text").unwrap();
        assert_eq!(
            text.vector,
            Some(VectorMeta::dense(Some(4), VectorElement::F32))
        );
        let row = out.results[0]
            .rows
            .iter()
            .find(|r| r[0] == json!("00000000-0000-0000-0000-000000000001"))
            .unwrap();
        assert_eq!(row[1], json!("uno"));
        assert_eq!(row[4], json!("[\"x\",\"y\"]"));
        assert_eq!(row[7], json!("[0.1,0.2,0.3,0.4]"));
        // A tenant.
        let tb = s.browse_query(&object("tenant", &format!("{mt}/t2")), 50);
        let out = run(&mut s, &tb).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        assert_eq!(names(&out, 0), ["id", "title", "vector"]);

        // The grid's filters and sort, on the server.
        let d = driver();
        let f = |column: &str, op: FilterOp, values: Vec<serde_json::Value>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        let filtered = d
            .filtered_browse(
                &browse,
                &[
                    f("n", FilterOp::Ge, vec![json!(2)]),
                    f("title", FilterOp::Contains, vec![json!("o")]),
                    f("price", FilterOp::NotNull, vec![]),
                ],
            )
            .unwrap();
        let sorted = d
            .sorted_browse(
                &filtered,
                &[SortKey {
                    column: "n".into(),
                    descending: true,
                }],
            )
            .unwrap();
        let out = run(&mut s, &sorted).await;
        // `price` has no null index: Weaviate says so, in Spanish.
        let e = out.unwrap_err().to_string();
        assert!(e.contains("indexNullState"), "{e}");
        let filtered = d
            .filtered_browse(
                &browse,
                &[
                    f("n", FilterOp::In, vec![json!(1), json!(3)]),
                    f("tags", FilterOp::StartsWith, vec![json!("x")]),
                ],
            )
            .unwrap();
        let out = run(&mut s, &filtered).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        let filtered = d
            .filtered_browse(
                &browse,
                &[
                    f("title", FilterOp::Contains, vec![json!("O")]),
                    f("when", FilterOp::Lt, vec![json!("2025-01-01")]),
                    f("id", FilterOp::Ne, vec![json!("00000000-0000-0000-0000-000000000002")]),
                ],
            )
            .unwrap();
        let out = run(&mut s, &filtered).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1, "{filtered}");
        let by_n = d
            .sorted_browse(
                &browse,
                &[SortKey {
                    column: "n".into(),
                    descending: true,
                }],
            )
            .unwrap();
        let out = run(&mut s, &by_n).await.unwrap();
        let ns: Vec<_> = out.results[0].rows.iter().map(|r| r[2].clone()).collect();
        assert_eq!(ns, [json!(3), json!(2), json!(1)]);

        // A similarity search over gRPC: ranked, with the distance.
        let out = run(
            &mut s,
            &format!(
                "SEARCH\n{{\"collection\": \"{a}\", \"limit\": 2, \"nearVector\": {{\"vector\": [0.1, 0.2, 0.3, 0.4], \"targets\": {{\"targetVectors\": [\"text\"]}}}},\n \"properties\": {{\"nonRefProperties\": [\"title\"]}}, \"metadata\": {{\"distance\": true}}}}"
            ),
        )
        .await
        .unwrap();
        assert_eq!(names(&out, 0), ["id", "distance", "title"]);
        assert_eq!(
            out.results[0].rows[0][0],
            json!("00000000-0000-0000-0000-000000000001")
        );
        assert!(out.results[0].rows[0][1].is_number(), "{:?}", out.results[0].rows);
        // bm25: the score, as a number; filters, sort and groups.
        let out = run(
            &mut s,
            &format!("SEARCH {{\"collection\": \"{a}\", \"bm25Search\": {{\"query\": \"dos\"}}, \"properties\": {{\"nonRefProperties\": [\"title\"]}}, \"metadata\": {{\"score\": true}}}}"),
        )
        .await
        .unwrap();
        assert_eq!(names(&out, 0), ["id", "score", "title"]);
        assert!(out.results[0].rows[0][1].is_number(), "{:?}", out.results[0].rows);
        let out = run(
            &mut s,
            &format!("SEARCH {{\"collection\": \"{a}\", \"filters\": {{\"operator\": \"OPERATOR_GREATER_THAN\", \"target\": {{\"property\": \"n\"}}, \"valueInt\": 1}},\n \"sortBy\": [{{\"path\": [\"n\"], \"ascending\": false}}], \"properties\": {{\"nonRefProperties\": [\"n\"]}}}}"),
        )
        .await
        .unwrap();
        let ns: Vec<_> = out.results[0].rows.iter().map(|r| r[1].clone()).collect();
        assert_eq!(ns, [json!(3), json!(2)]);
        let out = run(
            &mut s,
            &format!("SEARCH {{\"collection\": \"{a}\", \"nearVector\": {{\"vector\": [0.1, 0.2, 0.3, 0.4], \"targets\": {{\"targetVectors\": [\"text\"]}}}}, \"groupBy\": {{\"path\": [\"title\"], \"numberOfGroups\": 2, \"objectsPerGroup\": 1}}, \"properties\": {{\"nonRefProperties\": [\"title\"]}}}}"),
        )
        .await
        .unwrap();
        assert_eq!(names(&out, 0), ["id", "title", "_additional.group"]);
        assert_eq!(out.results[0].rows.len(), 2);

        // Two units: two results, each in its place; an aggregate over gRPC,
        // counted and grouped, with each property's statistics.
        let out = run(
            &mut s,
            &format!("AGGREGATE {{\"collection\": \"{a}\", \"objectsCount\": true}}\n\nGET /v1/schema/{a}"),
        )
        .await
        .unwrap();
        assert_eq!(out.results.len(), 2);
        assert_eq!(names(&out, 0), ["meta.count"]);
        assert_eq!(out.results[0].rows[0][0], json!(3));
        let out = run(
            &mut s,
            &format!("AGGREGATE\n{{\"collection\": \"{a}\", \"objectsCount\": true, \"aggregations\": [{{\"property\": \"n\", \"int\": {{\"mean\": true, \"maximum\": true}}}}],\n \"groupBy\": {{\"collection\": \"{a}\", \"property\": \"title\"}}}}"),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows.len(), 3);
        assert_eq!(
            names(&out, 0),
            ["groupedBy.path", "groupedBy.value", "meta.count", "n.type", "n.mean", "n.maximum"]
        );
        // What isn't a request, placed in its JSON; the server's errors.
        let e = run(&mut s, &format!("SEARCH\n{{\"collection\": \"{a}\",\n \"limitt\": 2}}"))
            .await
            .unwrap_err();
        let Error::Statement(se) = &e else {
            panic!("{e:?}")
        };
        assert!(se.message.contains("limitt"), "{}", se.message);
        assert_eq!(se.line, Some(3));
        let e = run(&mut s, &format!("SEARCH {{\"collection\": \"{mt}\", \"limit\": 1}}"))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("tiene tenants"), "{e}");
        let out = run(
            &mut s,
            &format!("SEARCH {{\"collection\": \"{mt}\", \"tenant\": \"t2\"}}"),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows.len(), 1);

        if graphql_on(&url).await {
            // GraphQL, where the server has it.
            let out = run(
                &mut s,
                &format!(
                    "{{ Get {{ {a}(nearVector: {{vector: [0.1, 0.2, 0.3, 0.4], targetVectors: [\"text\"]}}, limit: 2) {{ title _additional {{ id distance }} }} }} }}"
                ),
            )
            .await
            .unwrap();
            assert_eq!(names(&out, 0), ["id", "distance", "title"]);
            let out = run(
                &mut s,
                &format!("{{ Get {{ {a}(bm25: {{query: \"dos\"}}) {{ title _additional {{ id score }} }} }} }}"),
            )
            .await
            .unwrap();
            assert!(out.results[0].rows[0][1].is_number(), "{:?}", out.results[0].rows);
            let out = run(
                &mut s,
                &format!("{{ Aggregate {{ {a} {{ meta {{ count }} }} }} }}\n\nGET /v1/schema/{a}"),
            )
            .await
            .unwrap();
            assert_eq!(out.results.len(), 2);
            assert_eq!(out.results[0].rows[0][0], json!(3));
            let e = run(&mut s, &format!("{{ Get {{ {a}(nope: 1) {{ title }} }} }}"))
                .await
                .unwrap_err();
            let Error::Statement(se) = &e else {
                panic!("{e:?}")
            };
            assert!(se.message.contains("nope"), "{}", se.message);
            assert_eq!(se.line, Some(1));
            let e = run(&mut s, &format!("{{ Get {{ {mt} {{ title }} }} }}"))
                .await
                .unwrap_err()
                .to_string();
            assert!(e.contains("tiene tenants"), "{e}");
        } else {
            // Without GraphQL: what to write instead.
            let e = run(&mut s, &format!("{{ Get {{ {a}(limit: 1) {{ title }} }} }}"))
                .await
                .unwrap_err()
                .to_string();
            assert!(e.contains("SEARCH {") && e.contains("422"), "{e}");
        }
        // SQL is refused; REST's errors.
        let e = run(&mut s, "SELECT * FROM x").await.unwrap_err().to_string();
        assert!(e.contains("no tiene SQL"), "{e}");
        let e = run(&mut s, "GET /v1/schema/DbineItMissing")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("404"), "{e}");

        // Read-only: searches, GraphQL and GET read; writes are refused
        // before they're sent.
        let mut ro = connect(&cfg(&url, None, true)).await.unwrap();
        run(&mut ro, &browse).await.expect("reads");
        run(&mut ro, &format!("GET /v1/objects?class={a}"))
            .await
            .expect("REST reads");
        run(
            &mut ro,
            &format!("AGGREGATE {{\"collection\": \"{a}\", \"objectsCount\": true}}"),
        )
        .await
        .expect("an aggregate reads");
        for w in [
            format!("DELETE /v1/schema/{a}"),
            format!("POST /v1/objects\n{{\"class\":\"{a}\"}}"),
            "POST /v1/objects/validate/../../batch/objects\n{\"objects\":[]}".to_string(),
            "mutation { x }".to_string(),
            "POST /v1/graphql\n{\"query\": \"mutation { x }\"}".to_string(),
        ] {
            let e = run(&mut ro, &w).await.unwrap_err().to_string();
            assert!(e.contains("solo lectura"), "{w}: {e}");
        }
        let out = run(
            &mut s,
            &format!("AGGREGATE {{\"collection\": \"{a}\", \"objectsCount\": true}}"),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows[0][0], json!(3));

        // How the reads travel: gRPC on its port when the test names it…
        let how = transport(&mut s).await;
        match grpc_port(&url) {
            Some(p) => assert!(how.starts_with("gRPC en") && how.ends_with(&p), "{how}"),
            None => assert!(how.starts_with("gRPC"), "{how}"),
        }
        // …else gRPC-Web on the REST port (a closed gRPC port, a tunnel),
        // with the same rows.
        let mut closed = cfg(&url, None, false);
        closed.options.insert("grpc_port".into(), "1".into());
        let mut tunnelled = cfg(&url, None, false);
        tunnelled
            .options
            .insert(dbine_driver::TUNNEL_ORIGIN_HOST.into(), "127.0.0.1".into());
        let want = run(&mut s, &browse).await.unwrap();
        for c in [closed, tunnelled] {
            let mut web = connect(&c).await.expect("connects anyway");
            let how = transport(&mut web).await;
            assert!(how.starts_with("gRPC-Web"), "{how}");
            let got = run(&mut web, &browse).await.unwrap();
            let cols = |o: &QueryOutcome| {
                o.results[0]
                    .columns
                    .iter()
                    .map(|c| (c.name.clone(), c.type_name.clone(), c.vector.clone()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(cols(&got), cols(&want));
            assert_eq!(got.results[0].rows, want.results[0].rows);
        }
    })
    .catch_unwind()
    .await;
    drop_all(&url, &[a, copy, mt]).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_api_keys() {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_KEY_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_KEY_URL not set; skipping");
        return;
    };
    let e = connect(&cfg(&url, None, false))
        .await
        .err()
        .expect("refused without a key");
    assert!(matches!(e, Error::AuthFailed(_)), "{e:?}");
    let e = connect(&cfg(&url, Some("wrong"), false))
        .await
        .err()
        .expect("refused with a wrong key");
    assert!(matches!(e, Error::AuthFailed(_)), "{e:?}");
    let name = "DbineItKey";
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, Some("admin-key-123"), false))
            .await
            .expect("the admin key");
        let _ = run(&mut s, &format!("DELETE /v1/schema/{name}")).await;
        run(
            &mut s,
            &format!("POST /v1/schema\n{{\"class\":\"{name}\",\"vectorizer\":\"none\"}}"),
        )
        .await
        .expect("the admin writes");
        // `reader` gets the built-in viewer role (taken back at the end).
        run(
            &mut s,
            "POST /v1/authz/users/reader/assign\n{\"roles\":[\"viewer\"],\"userType\":\"db\"}",
        )
        .await
        .expect("the viewer role");
        // A viewer reads and can't write, whatever DBine allows.
        let mut ro = connect(&cfg(&url, Some("read-key-456"), false))
            .await
            .expect("the viewer's key");
        assert!(ro
            .list_objects()
            .await
            .unwrap()
            .iter()
            .any(|o| o.name == name));
        let e = run(&mut ro, &format!("DELETE /v1/schema/{name}"))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("403"), "{e}");
        // The searches carry the key: over gRPC when the test names its
        // port, else over gRPC-Web on the REST port.
        run(
            &mut s,
            &format!("POST /v1/objects\n{{\"class\":\"{name}\",\"id\":\"00000000-0000-0000-0000-000000000001\",\"vector\":[1,2]}}"),
        )
        .await
        .expect("an object");
        let browse = ro.browse_query(&object("collection", name), 10);
        let out = run(&mut ro, &browse).await.expect("the viewer searches");
        assert_eq!(out.results[0].rows.len(), 1);
        assert_eq!(names(&out, 0), ["id", "vector"]);
        let how = transport(&mut ro).await;
        match grpc_port(&url) {
            Some(p) => assert!(how.starts_with("gRPC en") && how.ends_with(&p), "{how}"),
            None => assert!(how.starts_with("gRPC-Web"), "{how}"),
        }
        let _ = run(&mut s, &format!("DELETE /v1/schema/{name}")).await;
    })
    .catch_unwind()
    .await;
    if let Ok(mut s) = connect(&cfg(&url, Some("admin-key-123"), false)).await {
        let _ = run(&mut s, &format!("DELETE /v1/schema/{name}")).await;
        let _ = run(
            &mut s,
            "POST /v1/authz/users/reader/revoke\n{\"roles\":[\"viewer\"],\"userType\":\"db\"}",
        )
        .await;
    }
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
