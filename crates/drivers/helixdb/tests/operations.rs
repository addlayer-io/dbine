//! The operations features against a real HelixDB: Monitor, health,
//! properties, plans, bound statements, enforced reads, dependencies and
//! lineage, index usage, the function catalog, and what the API doesn't
//! offer. Reads `DBINE_TEST_HELIXDB_URL` (see `integration.rs`).

mod common;

use common::*;
use dbine_driver::dependencies::LineageScope;
use dbine_driver::health::Severity;
use dbine_driver::{
    BoundPart, BoundStatement, DependencyScan, DependencyTarget, Error, ParamValue, Relation,
};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

const DOC: &str = "dbine_op_doc";
const USER: &str = "dbine_op_user";
const CITES: &str = "dbine_op_cites";
const WROTE: &str = "dbine_op_wrote";
/// What a mutation inside a read batch would make: never there.
const PROBE: &str = "dbine_op_probe";

fn vspec() -> String {
    format!(
        r#"{{"node_vector":{{"label":"{DOC}","property":"emb","dimension":2,"metric":"euclidean"}}}}"#
    )
}

fn target(kind: &str, name: &str, column: Option<&str>) -> DependencyTarget {
    DependencyTarget {
        object: object(kind, name),
        column: column.map(str::to_string),
    }
}

fn scan() -> DependencyScan {
    let d = &dbine_driver_helixdb::drivers()[0];
    DependencyScan::new(d.info(), d.script_dialect(), true)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn operations() {
    let Some(url) = url() else { return };
    let specs = [vspec()];
    let specs_ref: Vec<&str> = specs.iter().map(String::as_str).collect();
    clean(&url, &[DOC, USER, PROBE], &[CITES, WROTE], &specs_ref).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false)).await.expect("connect");
        run(
            &mut s,
            &format!(
                "CREATE (a:{DOC} {{title: 'a', emb: [1.0, 0.0]}}), (b:{DOC} {{title: 'b', emb: [0.0, 1.0]}}), (u:{USER} {{name: 'ana'}}), (a)-[:{CITES}]->(b), (u)-[:{WROTE}]->(a)"
            ),
        )
        .await
        .expect("seed");
        run(&mut s, &create_index(&vspec())).await.expect("index");

        // Monitor, health and properties.
        let m = s.monitor().await.expect("monitor");
        let value = |k: &str| m.metrics.iter().find(|x| x.key == k).and_then(|x| x.value);
        assert!(value("nodes").unwrap() >= 3.0);
        assert!(value("uptime").is_some());
        assert!(m.tables.iter().any(|t| t.key == "diagnostics"));
        let checks = s.health_checks("default").await.expect("health");
        assert_eq!(checks.iter().find(|c| c.id == "ready").map(|c| c.severity), Some(Severity::Ok));
        // The test server keeps its data in memory: the diagnostics say so.
        assert!(checks.iter().any(|c| c.id == "storage.durability" && c.severity == Severity::Warning));
        let p = s.database_properties("default").await.expect("properties");
        assert!(p.info.iter().any(|i| i.label == "Modo" && i.value == "writer"), "{:?}", p.info);
        assert!(matches!(
            s.alter_database("default", &Default::default()).await,
            Err(Error::Unsupported(_))
        ));

        // Plans: estimated, then with the server's time.
        let mut out = dbine_driver::QueryOutcome::default();
        s.explain(&format!("MATCH (d:{DOC}) WHERE d.title = 'a' RETURN d.title"), false, 100, &mut out)
            .await
            .expect("explain");
        assert_eq!(out.plans.len(), 1);
        assert_eq!(out.plans[0].root.op, "Project");
        assert_eq!(out.plans[0].root.children[0].op, "Match");
        assert!(out.plans[0].root.children[0].detail.contains(DOC));
        assert!(out.results.is_empty());
        let mut out = dbine_driver::QueryOutcome::default();
        s.explain(&format!("SELECT title FROM {DOC}"), true, 100, &mut out)
            .await
            .expect("explain analyze");
        assert!(out.plans[0].actual && out.plans[0].root.actual_ms.is_some());
        assert_eq!(out.results[0].rows.len(), 2);
        let mut out = dbine_driver::QueryOutcome::default();
        let e = s.explain("GET /healthz", false, 100, &mut out).await.unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");

        // Bound values.
        let bound = BoundStatement {
            parts: vec![
                BoundPart::Text(format!("MATCH (d:{DOC}) WHERE d.title = ")),
                BoundPart::Param(0),
                BoundPart::Text(" RETURN d.title AS t".into()),
            ],
            values: vec![ParamValue::Text("b".into())],
        };
        let mut out = dbine_driver::QueryOutcome::default();
        s.execute_bound(&bound, 100, &mut out).await.expect("bound");
        assert_eq!(out.results[0].rows, vec![vec![serde_json::json!("b")]]);

        // Reads the server enforces: native reads only.
        let mut ro = connect(&cfg(&url, true)).await.unwrap();
        let mut out = dbine_driver::QueryOutcome::default();
        ro.run_read_only(&ro.browse_query(&object("label", DOC), 10), 10, &mut out)
            .await
            .expect("native read");
        assert_eq!(out.results[0].rows.len(), 2);
        let mut out = dbine_driver::QueryOutcome::default();
        let e = ro
            .run_read_only(&format!("MATCH (d:{DOC}) RETURN d"), 10, &mut out)
            .await
            .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        // A mutation inside a read batch: the server refuses it (on a session that isn't
        // read-only, which the driver doesn't check, too) and nothing is written, however the
        // text spells the batch; an index build inside one, the same.
        let add = format!(
            r#"{{"query":{{"name":"w","root":{{"add_n":{{"label":"{PROBE}","properties":[["p",{{"value":{{"i64":1}}}}]]}}}}}}}}"#
        );
        let index = format!(
            r#"{{"query":{{"name":"w","root":{{"create_index":{{"spec":{{"node_equality":{{"label":"{PROBE}","property":"p","unique":false}}}},"if_not_exists":true}}}}}}}}"#
        );
        let batch = |entry: &str| {
            format!(r#"{{"request_type":"read","query":{{"read":{{"entries":[{entry}],"returns":["w"]}}}}}}"#)
        };
        for text in [
            batch(&add),
            format!("POST /v2/query\n{}", batch(&add)),
            // `request_type` twice, the read's last (serde_json's reading): it goes once, read.
            format!(
                r#"{{"request_type":"write","query":{{"read":{{"entries":[{add}],"returns":["w"]}}}},"request_type":"read"}}"#
            ),
            batch(&index),
        ] {
            for session in [&mut s, &mut ro] {
                let mut out = dbine_driver::QueryOutcome::default();
                let r = session.run_read_only(&text, 10, &mut out).await;
                assert!(r.is_err() || out.error.is_some(), "ran: {text}");
            }
        }
        // A write batch isn't a read the server enforces: not run.
        let write = format!(
            r#"{{"request_type":"write","query":{{"write":{{"entries":[{add}],"returns":["w"]}}}}}}"#
        );
        let mut out = dbine_driver::QueryOutcome::default();
        assert!(s.run_read_only(&write, 10, &mut out).await.is_err());
        let count = run(&mut s, &format!("MATCH (n:{PROBE}) RETURN count(n) AS c"))
            .await
            .expect("count");
        assert_eq!(count.results[0].rows, vec![vec![serde_json::json!(0)]]);
        // No element and no index: the label isn't there.
        let made = s.columns(&object("label", PROBE)).await.expect("columns");
        assert!(made.is_empty(), "{made:?}");

        // Dependencies: edges use the labels at their ends.
        let deps = s.dependents(&target("label", DOC, None), &scan()).await.unwrap();
        let names: Vec<&str> = deps.items.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, [CITES, WROTE]);
        assert!(deps.items.iter().all(|d| d.relation == Relation::ForeignKey));
        let uses = s.references(&target("edge", WROTE, None), &scan()).await.unwrap();
        let names: Vec<&str> = uses.items.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, [USER, DOC]);
        eventually("the vector index", || async {
            let mut s = connect(&cfg(&url, false)).await.unwrap();
            !s.dependents(&target("label", DOC, Some("emb")), &scan())
                .await
                .unwrap()
                .items
                .is_empty()
        })
        .await;
        let g = s
            .lineage_graph("default", &LineageScope::default(), &scan())
            .await
            .unwrap();
        let has = |from: &str, to: &str| g.edges.iter().any(|e| e.from.name == from && e.to.name == to);
        assert!(has(DOC, CITES) && has(USER, WROTE) && has(DOC, WROTE));

        // Index usage: the label's indexes, without numbers.
        let r = s.index_usage(&object("label", DOC)).await.unwrap().unwrap();
        assert!(!r.stats_available);
        assert!(r.indexes.iter().any(|i| i.kind == "vector" && i.key_columns == ["emb"]));

        // The function catalog.
        let f = s.function_catalog().await.unwrap();
        assert!(f.iter().any(|x| x.name == "vector_search_nodes"));
        assert!(f.iter().any(|x| x.name == "toUpper"));

        // What HelixDB's API doesn't offer, each with its reason.
        let refused = [
            s.processes().await.err(),
            s.jobs().await.err(),
            s.backups(None).await.err(),
            s.principals().await.err(),
            s.blocking().await.err(),
            s.scheduler_info().await.err(),
            s.commit().await.err(),
            s.create_database("x").await.err(),
            s.profiler_poll().await.err(),
        ];
        for e in refused {
            assert!(matches!(e, Some(Error::Unsupported(ref m)) if m.contains("HelixDB")), "{e:?}");
        }
    })
    .catch_unwind()
    .await;
    clean(&url, &[DOC, USER, PROBE], &[CITES, WROTE], &specs_ref).await;
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}
