//! The editor's display cap against real servers: a read armed with
//! `stop_at_cap` runs as a cursor and stops at the first row past the cap.
//! Each test reads `DBINE_TEST_<ENGINE>_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//! DBINE_TEST_COCKROACH_URL=postgres://root@localhost:26014/defaultdb \
//! DBINE_TEST_YUGABYTE_URL=postgres://yugabyte@localhost:25016/yugabyte \
//! DBINE_TEST_TIMESCALE_URL=postgres://postgres:pw@localhost:25015/postgres \
//! DBINE_TEST_GREENGAGE_URL=postgres://gpadmin:pw@localhost:25018/postgres \
//! DBINE_TEST_GREENPLUM_URL=postgres://gpadmin:pw@localhost:25019/postgres \
//! DBINE_TEST_OPENGAUSS_URL='postgres://gaussdb:Dbine@1234@localhost:25020/postgres' \
//! DBINE_TEST_CRATEDB_URL=postgres://crate@localhost:25021/doc \
//! DBINE_TEST_RISINGWAVE_URL=postgres://root@localhost:25023/dev \
//! DBINE_TEST_MATERIALIZE_URL=postgres://materialize@localhost:25024/materialize \
//!   cargo test -p dbine-driver-postgres --test row_cap -- --ignored --test-threads 1
//! ```
//!
//! `time_to_grid` (also `--ignored`) loads 2M rows × 10 columns
//! (`DBINE_TEST_ROWCAP_ROWS` to change it) and prints the time a capped
//! read takes, whole and stopped at the cap.

use dbine_driver::{ConnectionConfig, Driver, Error, QueryOutcome, Session, TxState};
use std::sync::Arc;
use std::time::Instant;

const CAP: usize = 5_000;
const ROWS: u64 = 12_345;

fn parse_url(driver: &str, url: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport
        .rsplit_once(':')
        .map_or((hostport, 0), |(h, p)| (h, p.parse().unwrap()));
    let mut cfg = ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    };
    cfg.options.insert("sslmode".into(), "disable".into());
    cfg
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn connect(id: &str, env: &str) -> Option<Box<dyn Session>> {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return None;
    };
    let d = driver(id);
    assert!(d.stops_at_cap(), "{id} declares the stop");
    Some(
        d.connect(&parse_url(id, &url), None)
            .await
            .expect("connect"),
    )
}

/// An editor run: `armed` as the app arms a read.
async fn exec(
    s: &mut Box<dyn Session>,
    sql: &str,
    max_rows: usize,
    armed: bool,
) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome {
        stop_at_cap: armed,
        ..Default::default()
    };
    s.execute(sql, max_rows, &mut out).await.map(|_| out)
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    if let Err(e) = exec(s, sql, 10, false).await {
        panic!("{sql}: {e}");
    }
}

/// How each engine makes, fills and drops a table of `n` rows: `(id, v)`,
/// or ten columns with `wide`.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Pg,
    Crate,
    RisingWave,
    Materialize,
}

fn kind(id: &str) -> Kind {
    match id {
        "cratedb" => Kind::Crate,
        "risingwave" => Kind::RisingWave,
        "materialize" => Kind::Materialize,
        _ => Kind::Pg,
    }
}

async fn fixture(s: &mut Box<dyn Session>, k: Kind, t: &str, n: u64, wide: bool) {
    run(s, &format!("DROP TABLE IF EXISTS {t}")).await;
    let (cols, values) = if wide {
        (
            "id bigint, a int, b bigint, c text, d text, e double precision, f text, g int, h text, i text",
            "g, g % 1000, g * 7, 'c' || g, 'name ' || g, g / 3.0, 'f' || (g % 97), g % 13, 'h' || g, 'some longer text ' || g",
        )
    } else {
        ("id bigint, v text", "g, 'v' || g")
    };
    run(s, &format!("CREATE TABLE {t} ({cols})")).await;
    // In batches: CockroachDB and Yugabyte take big inserts better so.
    let step = 250_000u64;
    let mut from = 1u64;
    while from <= n {
        let to = (from + step - 1).min(n);
        run(
            s,
            &format!("INSERT INTO {t} SELECT {values} FROM generate_series({from}, {to}) AS s(g)"),
        )
        .await;
        from = to + 1;
    }
    match k {
        Kind::Crate => run(s, &format!("REFRESH TABLE {t}")).await,
        Kind::RisingWave => run(s, "FLUSH").await,
        _ => {}
    }
}

async fn drop_table(s: &mut Box<dyn Session>, t: &str) {
    run(s, &format!("DROP TABLE IF EXISTS {t}")).await;
}

/// The checks every engine with a cursor passes:
/// - the capped read keeps exactly the cap's rows, identical to a whole
///   read's first ones, its total not exact;
/// - the count (the app's `count(*)` wrap, and reading again with nothing
///   kept) gives the real total;
/// - a result within the cap stays exact; an error is placed in the
///   user's text; the session goes on;
/// - DML … RETURNING never stops, even armed.
async fn stops_at_the_cap(id: &str, env: &str) {
    let Some(mut s) = connect(id, env).await else {
        return;
    };
    let k = kind(id);
    let t = format!("rowcap_pg_{}", id.replace('-', "_"));
    fixture(&mut s, k, &t, ROWS, false).await;
    let q = format!("SELECT id, v FROM {t} ORDER BY id;");

    let whole = exec(&mut s, &q, CAP, false).await.unwrap();
    let w = &whole.results[0];
    assert_eq!(
        (w.total_rows, w.total_exact, w.truncated),
        (ROWS, true, true)
    );

    let capped = exec(&mut s, &q, CAP, true).await.unwrap();
    assert_eq!(capped.results.len(), 1, "{id}: one result");
    let c = &capped.results[0];
    assert_eq!(
        (c.rows.len(), c.total_rows, c.truncated, c.total_exact),
        (CAP, CAP as u64, true, false),
        "{id}"
    );
    assert_eq!(c.rows, w.rows, "{id}: the first rows are a whole read's");
    assert_eq!(
        c.columns.iter().map(|c| &c.name).collect::<Vec<_>>(),
        w.columns.iter().map(|c| &c.name).collect::<Vec<_>>()
    );
    assert_eq!(
        c.columns.iter().map(|c| &c.type_name).collect::<Vec<_>>(),
        w.columns.iter().map(|c| &c.type_name).collect::<Vec<_>>(),
        "{id}: typed as a whole read"
    );

    // The count on click: the wrap, else a read with nothing kept.
    let n = exec(
        &mut s,
        &format!("SELECT count(*) FROM (\nSELECT id, v FROM {t} ORDER BY id\n) dbine_count"),
        1,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        n.results[0].rows[0][0].to_string().trim_matches('"'),
        ROWS.to_string()
    );
    let n = exec(&mut s, &q, 0, false).await.unwrap();
    let r = &n.results[0];
    assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (0, ROWS, true));

    // Within the cap: exact, tagged as a whole read.
    let small = format!("SELECT id FROM {t} WHERE id <= 10 ORDER BY id");
    let r = exec(&mut s, &small, CAP, true).await.unwrap();
    let r = &r.results[0];
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (10, false, true)
    );
    // Exactly the cap, and one more.
    let r = exec(&mut s, &small, 10, true).await.unwrap();
    assert!(r.results[0].total_exact && !r.results[0].truncated, "{id}");
    let r = exec(&mut s, &small, 9, true).await.unwrap();
    let r = &r.results[0];
    assert_eq!((r.rows.len(), r.total_exact), (9, false), "{id}");

    // The statement's own error, where it is in the user's text.
    let bad = format!("-- a comment\nSELECT id,\n  nosuchcolumn FROM {t}");
    // The statement's own error, as a whole read reports it.
    let (Err(Error::Statement(plain)), Err(Error::Statement(se))) = (
        exec(&mut s, &bad, CAP, false).await,
        exec(&mut s, &bad, CAP, true).await,
    ) else {
        panic!("{id}: both fail");
    };
    assert_eq!(
        (&se.message, se.offset, se.line),
        (&plain.message, plain.offset, plain.line),
        "{id}"
    );
    if id == "postgres" {
        let at = bad.find("nosuchcolumn").unwrap();
        assert_eq!((se.offset, se.line), (Some(at), Some(3)), "{id}: {se:?}");
    }
    // The session goes on, out of any transaction.
    let r = exec(&mut s, "SELECT 1", CAP, true).await.unwrap();
    assert_eq!(r.results[0].total_rows, 1);
    if driver(id).info().id != "cratedb" {
        assert_ne!(
            s.transaction_state().await.unwrap(),
            Some(TxState::Open),
            "{id}: no transaction left open"
        );
    }

    // DML … RETURNING reads whole, even armed (the app never arms it).
    if !matches!(k, Kind::Materialize | Kind::RisingWave | Kind::Crate) {
        let r = exec(
            &mut s,
            &format!("UPDATE {t} SET v = v WHERE id <= 20 RETURNING id"),
            3,
            true,
        )
        .await
        .unwrap();
        let r = &r.results[0];
        assert_eq!(
            (r.rows.len(), r.total_rows, r.total_exact),
            (3, 20, true),
            "{id}"
        );
    }

    drop_table(&mut s, &t).await;
}

/// Inside the user's open transaction: the stop leaves it open and
/// usable, a failing read doesn't abort it, a cancel neither, and the
/// planner setting is as the user left it.
async fn keeps_the_transaction(id: &str, env: &str, fraction: bool) {
    let Some(mut s) = connect(id, env).await else {
        return;
    };
    let t = format!("rowcap_pg_{}_tx", id.replace('-', "_"));
    fixture(&mut s, Kind::Pg, &t, ROWS, false).await;
    let q = format!("SELECT id, v FROM {t} ORDER BY id");
    let whole = exec(&mut s, &q, CAP, false).await.unwrap();

    run(&mut s, "BEGIN").await;
    if fraction {
        run(&mut s, "SET LOCAL cursor_tuple_fraction = 0.3").await;
    }
    run(&mut s, &format!("INSERT INTO {t} VALUES (0, 'mine')")).await;
    let r = exec(&mut s, &q, CAP, true).await.unwrap();
    let r = &r.results[0];
    assert_eq!((r.rows.len(), r.total_exact), (CAP, false), "{id}");
    assert_eq!(
        r.rows[0][1],
        serde_json::json!("mine"),
        "{id}: sees the transaction's rows"
    );
    assert_eq!(r.rows[1..], whole.results[0].rows[..CAP - 1], "{id}");
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let one = exec(&mut s, "SELECT 1", CAP, false).await.unwrap();
    assert_eq!(
        one.results[0].total_rows, 1,
        "{id}: SELECT 1 after the stop"
    );

    // A read that fails: reported, the transaction still open and usable.
    let e = exec(&mut s, &format!("SELECT 1 / (id - id) FROM {t}"), CAP, true).await;
    assert!(matches!(e, Err(Error::Statement(_))), "{id}: {e:?}");
    assert_eq!(
        s.transaction_state().await.unwrap(),
        Some(TxState::Open),
        "{id}"
    );
    let mine = exec(
        &mut s,
        &format!("SELECT v FROM {t} WHERE id = 0"),
        CAP,
        false,
    )
    .await
    .unwrap();
    assert_eq!(mine.results[0].rows, [[serde_json::json!("mine")]], "{id}");

    if fraction {
        let f = exec(&mut s, "SHOW cursor_tuple_fraction", 1, false)
            .await
            .unwrap();
        assert_eq!(f.results[0].rows[0][0], serde_json::json!("0.3"), "{id}");
    }
    run(&mut s, "ROLLBACK").await;
    let gone = exec(
        &mut s,
        &format!("SELECT v FROM {t} WHERE id = 0"),
        CAP,
        false,
    )
    .await
    .unwrap();
    assert_eq!(gone.results[0].total_rows, 0, "{id}: rolled back");

    // Autocommit off: the first read opens the user's transaction (BEGIN)
    // and the cursor runs inside it.
    s.set_autocommit(false).await.unwrap();
    let r = exec(&mut s, &q, CAP, true).await.unwrap();
    assert!(!r.results[0].total_exact);
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    s.rollback().await.unwrap();
    s.set_autocommit(true).await.unwrap();

    drop_table(&mut s, &t).await;
}

/// A cancel of a capped read (the editor's Cancel, a PostgreSQL cancel
/// request): the read-only transaction ends, the session goes on.
async fn cancel_ends_cleanly(id: &str, env: &str, in_tx: bool) {
    let Some(mut s) = connect(id, env).await else {
        return;
    };
    let Some(interrupt) = s.interrupter() else {
        return;
    };
    if in_tx {
        run(&mut s, "BEGIN").await;
    }
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        interrupt();
    });
    let r = exec(
        &mut s,
        "SELECT pg_sleep(5), g FROM generate_series(1, 3) AS s(g)",
        CAP,
        true,
    )
    .await;
    canceller.await.unwrap();
    assert!(matches!(r, Err(Error::Cancelled)), "{id}: {r:?}");
    let one = exec(&mut s, "SELECT 1", CAP, true).await.unwrap();
    assert_eq!(one.results[0].total_rows, 1, "{id}");
    let state = s.transaction_state().await.unwrap();
    if in_tx {
        assert_eq!(state, Some(TxState::Open), "{id}: the transaction survives");
        run(&mut s, "ROLLBACK").await;
    } else {
        assert_eq!(state, Some(TxState::Idle), "{id}");
    }
}

/// A read that writes after all (a sequence) meets the cursor's `READ
/// ONLY`: it runs again the plain way and works, as it always did.
async fn reads_that_write_run_plain(id: &str, env: &str) {
    let Some(mut s) = connect(id, env).await else {
        return;
    };
    let sq = format!("rowcap_pg_{}_seq", id.replace('-', "_"));
    run(&mut s, &format!("DROP SEQUENCE IF EXISTS {sq}")).await;
    run(&mut s, &format!("CREATE SEQUENCE {sq}")).await;
    let r = exec(&mut s, &format!("SELECT nextval('{sq}')"), CAP, true)
        .await
        .unwrap();
    assert_eq!(
        r.results[0].rows[0][0].to_string().trim_matches('"'),
        "1",
        "{id}"
    );
    assert!(r.results[0].total_exact);
    run(&mut s, &format!("DROP SEQUENCE {sq}")).await;
}

macro_rules! engine {
    ($name:ident, $id:literal, $env:literal) => {
        #[tokio::test]
        #[ignore]
        async fn $name() {
            stops_at_the_cap($id, $env).await;
        }
    };
}

engine!(postgres, "postgres", "DBINE_TEST_POSTGRES_URL");
engine!(cockroach, "cockroachdb", "DBINE_TEST_COCKROACH_URL");
engine!(yugabyte, "yugabytedb", "DBINE_TEST_YUGABYTE_URL");
engine!(timescale, "timescaledb", "DBINE_TEST_TIMESCALE_URL");
engine!(greengage, "greengage", "DBINE_TEST_GREENGAGE_URL");
engine!(greenplum, "greenplum", "DBINE_TEST_GREENPLUM_URL");
engine!(opengauss, "opengauss", "DBINE_TEST_OPENGAUSS_URL");
engine!(cratedb, "cratedb", "DBINE_TEST_CRATEDB_URL");
engine!(risingwave, "risingwave", "DBINE_TEST_RISINGWAVE_URL");
engine!(materialize, "materialize", "DBINE_TEST_MATERIALIZE_URL");

/// The managed services and distributions on PostgreSQL's own server, as
/// `integration.rs` checks them (`DBINE_TEST_POSTGRES_URL`).
#[tokio::test]
#[ignore]
async fn postgres_distributions() {
    for id in [
        "alloydb",
        "cloudsql_postgres",
        "aurora_postgres",
        "edb",
        "fujitsu",
    ] {
        stops_at_the_cap(id, "DBINE_TEST_POSTGRES_URL").await;
    }
}

#[tokio::test]
#[ignore]
async fn transactions() {
    for (id, env, fraction) in [
        ("postgres", "DBINE_TEST_POSTGRES_URL", true),
        ("cockroachdb", "DBINE_TEST_COCKROACH_URL", false),
        ("yugabytedb", "DBINE_TEST_YUGABYTE_URL", true),
        ("timescaledb", "DBINE_TEST_TIMESCALE_URL", true),
        ("greengage", "DBINE_TEST_GREENGAGE_URL", true),
        ("greenplum", "DBINE_TEST_GREENPLUM_URL", true),
        ("opengauss", "DBINE_TEST_OPENGAUSS_URL", true),
    ] {
        keeps_the_transaction(id, env, fraction).await;
    }
}

#[tokio::test]
#[ignore]
async fn cancels() {
    for (id, env) in [
        // CockroachDB ignores PostgreSQL's cancel request (it cancels with
        // `CANCEL QUERY`), capped or not.
        ("postgres", "DBINE_TEST_POSTGRES_URL"),
        ("yugabytedb", "DBINE_TEST_YUGABYTE_URL"),
        ("timescaledb", "DBINE_TEST_TIMESCALE_URL"),
        ("greengage", "DBINE_TEST_GREENGAGE_URL"),
        ("greenplum", "DBINE_TEST_GREENPLUM_URL"),
        ("opengauss", "DBINE_TEST_OPENGAUSS_URL"),
    ] {
        cancel_ends_cleanly(id, env, false).await;
        cancel_ends_cleanly(id, env, true).await;
    }
}

#[tokio::test]
#[ignore]
async fn reads_that_write() {
    for (id, env) in [
        ("postgres", "DBINE_TEST_POSTGRES_URL"),
        ("cockroachdb", "DBINE_TEST_COCKROACH_URL"),
        ("yugabytedb", "DBINE_TEST_YUGABYTE_URL"),
        ("timescaledb", "DBINE_TEST_TIMESCALE_URL"),
        ("greengage", "DBINE_TEST_GREENGAGE_URL"),
        ("greenplum", "DBINE_TEST_GREENPLUM_URL"),
        ("opengauss", "DBINE_TEST_OPENGAUSS_URL"),
    ] {
        reads_that_write_run_plain(id, env).await;
    }
}

/// Time to the grid on a big table: the capped read against today's
/// whole read (both keep the cap's rows). Prints, per engine, the rows,
/// both times and the speed-up.
#[tokio::test]
#[ignore]
async fn time_to_grid() {
    let n: u64 = std::env::var("DBINE_TEST_ROWCAP_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000_000);
    let only = std::env::var("DBINE_TEST_ROWCAP_ONLY").ok();
    for (id, env) in [
        ("postgres", "DBINE_TEST_POSTGRES_URL"),
        ("timescaledb", "DBINE_TEST_TIMESCALE_URL"),
        ("greengage", "DBINE_TEST_GREENGAGE_URL"),
        ("greenplum", "DBINE_TEST_GREENPLUM_URL"),
        ("opengauss", "DBINE_TEST_OPENGAUSS_URL"),
        ("cockroachdb", "DBINE_TEST_COCKROACH_URL"),
        ("yugabytedb", "DBINE_TEST_YUGABYTE_URL"),
        ("cratedb", "DBINE_TEST_CRATEDB_URL"),
        ("risingwave", "DBINE_TEST_RISINGWAVE_URL"),
        ("materialize", "DBINE_TEST_MATERIALIZE_URL"),
    ] {
        if only
            .as_deref()
            .is_some_and(|o| !o.split(',').any(|x| x == id))
        {
            continue;
        }
        let Some(mut s) = connect(id, env).await else {
            continue;
        };
        let t = format!("rowcap_pg_{id}_big");
        let started = Instant::now();
        fixture(&mut s, kind(id), &t, n, true).await;
        let load = started.elapsed();
        let q = format!("SELECT * FROM {t}");
        // Warm both the same way.
        exec(&mut s, &q, CAP, true).await.unwrap();
        let started = Instant::now();
        let whole = exec(&mut s, &q, CAP, false).await.unwrap();
        let before = started.elapsed();
        let started = Instant::now();
        let capped = exec(&mut s, &q, CAP, true).await.unwrap();
        let after = started.elapsed();
        assert_eq!(whole.results[0].total_rows, n, "{id}");
        assert!(!capped.results[0].total_exact, "{id}");
        eprintln!(
            "ROWCAP {id}: {n} rows x 10 (loaded in {:.1?}): whole read {} ms, capped {} ms ({:.0}x)",
            load,
            before.as_millis(),
            after.as_millis(),
            before.as_secs_f64() / after.as_secs_f64().max(1e-6)
        );
        drop_table(&mut s, &t).await;
    }
}
