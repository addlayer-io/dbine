//! "Consultas costosas" of OpenSearch's Query Insights, against a real
//! server:
//!
//! ```sh
//! DBINE_TEST_OPENSEARCH_URL=http://localhost:25521 \
//!   cargo test -p dbine-driver-elasticsearch --test top_statements -- --ignored
//! ```
//!
//! The test turns Query Insights on while it runs, then resets its settings
//! and drops its index.

use dbine_driver::{
    ConnectionConfig, QueryOutcome, Session, TopStatementsOptions, TopStatementsOrder,
};
use std::time::Duration;

const INDEX: &str = "dbine_t_top";
const RUNS: u64 = 6;

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<(), String> {
    let mut out = QueryOutcome::default();
    s.execute(text, 100, &mut out)
        .await
        .map_err(|e| format!("{text}: {e}"))?;
    out.error.map_or(Ok(()), |e| Err(format!("{text}: {e}")))
}

fn check(ok: bool, what: impl Into<String>) -> Result<(), String> {
    ok.then_some(()).ok_or_else(|| what.into())
}

async fn insights(s: &mut Box<dyn Session>, on: bool) -> Result<(), String> {
    let v = |v: &'static str| if on { v } else { "null" };
    run(
        s,
        &format!(
            "PUT /_cluster/settings\n{{\"transient\":{{\"search.insights.top_queries.latency.enabled\":{},\"search.insights.top_queries.cpu.enabled\":{},\"search.insights.top_queries.latency.window_size\":{},\"search.insights.top_queries.group_by\":{}}}}}",
            v("true"),
            v("true"),
            v("\"1m\""),
            v("\"similarity\"")
        ),
    )
    .await
}

async fn body(s: &mut Box<dyn Session>) -> Result<(), String> {
    run(
        s,
        &format!("PUT /{INDEX}/_doc/1?refresh=true\n{{\"k\":\"ana\",\"n\":1}}"),
    )
    .await?;
    let mut opts = TopStatementsOptions::default();
    let off = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
    check(
        off.statements.is_empty() && off.notes.iter().any(|n| n.contains("latency.enabled")),
        format!("{off:?}"),
    )?;
    insights(s, true).await?;
    // The window is a whole minute and OpenSearch loses the searches it hasn't
    // drained when it closes: not at the end of one.
    let second = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        % 60;
    if second > 40 {
        tokio::time::sleep(Duration::from_secs(61 - second)).await;
    }
    for i in 0..RUNS {
        run(
            s,
            &format!("GET /{INDEX}/_search\n{{\"size\":3,\"query\":{{\"bool\":{{\"filter\":[{{\"term\":{{\"k.keyword\":\"ana{i}\"}}}},{{\"range\":{{\"n\":{{\"gte\":{i}}}}}}}]}}}}}}"),
        )
        .await?;
    }
    // The records are drained every few seconds; the window may close on
    // some of them, which the last one still holds.
    let mut last = String::new();
    for _ in 0..15 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        opts.order_by = TopStatementsOrder::Cpu;
        let top = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
        last = format!("{top:?}");
        let Some(t) = top.statements.iter().find(|t| t.text.contains("k.keyword")) else {
            continue;
        };
        if t.runs < RUNS {
            continue;
        }
        check(
            t.runs == RUNS && t.cpu_ms.unwrap_or(0.0) > 0.0,
            last.clone(),
        )?;
        check(
            t.text.starts_with(&format!("GET /{INDEX}/_search\n")) && !t.text.contains("ana"),
            t.text.clone(),
        )?;
        let at = t.last_run.unwrap();
        opts.to = Some(at - 86_400_000);
        let old = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
        return check(
            !old.statements.iter().any(|t| t.text.contains("k.keyword")),
            "the period isn't honoured",
        );
    }
    Err(last)
}

#[tokio::test]
#[ignore]
async fn a_search_with_its_runs() {
    let Ok(url) = std::env::var("DBINE_TEST_OPENSEARCH_URL") else {
        eprintln!("DBINE_TEST_OPENSEARCH_URL not set; skipping");
        return;
    };
    let d = dbine_driver_elasticsearch::drivers()
        .into_iter()
        .find(|d| d.info().id == "opensearch")
        .unwrap();
    let cfg = ConnectionConfig {
        driver: "opensearch".into(),
        host: url,
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let _ = run(&mut s, &format!("DELETE /{INDEX}")).await;
    let done = body(&mut s).await;
    insights(&mut s, false).await.unwrap();
    run(&mut s, &format!("DELETE /{INDEX}")).await.unwrap();
    done.unwrap();
}
