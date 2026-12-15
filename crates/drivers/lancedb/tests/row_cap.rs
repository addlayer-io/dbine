//! The display cap on a real LanceDB database (a temp directory, removed
//! at the end): a read past the cap stops once the next batch shows more
//! rows exist, with the cap's rows (the same an unarmed run gives first)
//! and a total marked as not exact ("5.000+"); the count on click is the
//! app's `count(*)` wrap through DataFusion, or the statement run with
//! `max_rows` 0, which counts batches without converting a row. The 1M-row
//! timing is `--ignored`.

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::time::Instant;

const CAP: usize = 5_000;

async fn session(dir: &std::path::Path) -> Box<dyn Session> {
    let cfg = ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let d = dbine_driver_lancedb::drivers().remove(0);
    d.connect(&cfg, None).await.unwrap()
}

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out).await.expect(text);
    out
}

async fn fixture(s: &mut Box<dyn Session>, rows: u64) {
    run(
        s,
        "CREATE TABLE rowcap_nonsql_lancedb (id BIGINT NOT NULL, g BIGINT, s VARCHAR, PRIMARY KEY (id))",
        1,
    )
    .await;
    let mut from = 0;
    while from < rows {
        let to = (from + 200_000).min(rows);
        run(
            s,
            &format!(
                "INSERT INTO rowcap_nonsql_lancedb SELECT value, value % 10, 'row ' || CAST(value AS VARCHAR) FROM generate_series({from}, {})",
                to - 1
            ),
            1,
        )
        .await;
        from = to;
    }
}

async fn check(rows: u64) {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path()).await;
    let started = Instant::now();
    fixture(&mut s, rows).await;
    eprintln!("fixture: {rows} rows in {:?}", started.elapsed());

    let sql = "SELECT * FROM rowcap_nonsql_lancedb ORDER BY id";
    let t = Instant::now();
    let capped = run(&mut s, sql, CAP).await;
    let to_grid = t.elapsed();
    let r = &capped.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    let wider = run(&mut s, sql, CAP + 10).await;
    assert_eq!(r.rows[..], wider.results[0].rows[..CAP]);
    // Within the cap, and just past it with nothing after the batch: exact.
    let small = run(
        &mut s,
        "SELECT id FROM rowcap_nonsql_lancedb WHERE id < 10",
        CAP,
    )
    .await;
    assert_eq!(
        (small.results[0].total_rows, small.results[0].total_exact),
        (10, true)
    );
    let past = run(
        &mut s,
        &format!(
            "SELECT id FROM rowcap_nonsql_lancedb WHERE id < {}",
            CAP + 3
        ),
        CAP,
    )
    .await;
    let p = &past.results[0];
    assert_eq!(
        (p.rows.len(), p.total_rows, p.truncated, p.total_exact),
        (CAP, CAP as u64 + 3, true, true)
    );

    // The count on click: the wrap, and the statement counted.
    for (text, real) in [
        (format!("SELECT count(*) FROM (\n{sql}\n) dbine_count"), rows),
        (
            "SELECT count(*) FROM (\nSELECT id FROM rowcap_nonsql_lancedb WHERE g = 3\n) dbine_count".into(),
            rows / 10,
        ),
    ] {
        let t = Instant::now();
        let out = run(&mut s, &text, 1).await;
        eprintln!("count(*) wrap: {:?} in {:?}", out.results[0].rows[0][0], t.elapsed());
        assert_eq!(out.results[0].rows[0][0].as_u64(), Some(real), "{text}");
    }
    let t = Instant::now();
    let out = run(&mut s, sql, 0).await;
    eprintln!(
        "count by reading (max_rows 0): {} in {:?}",
        out.results[0].total_rows,
        t.elapsed()
    );
    let r = &out.results[0];
    assert!(r.rows.is_empty() && r.total_exact);
    assert_eq!(r.total_rows, rows);
    eprintln!("time to grid (cap {CAP}): {to_grid:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_stop_at_the_cap_and_count_on_click() {
    check(60_000).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_million_rows() {
    check(1_000_000).await;
}
