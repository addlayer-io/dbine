//! Bytes loaded into a binary column ("Cargar desde archivo…" puts a whole
//! `0x…` in the cell): the typed update and insert scripts write them as
//! each variant writes bytes, and, against real servers, they read back as
//! those bytes.
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//! DBINE_TEST_COCKROACH_URL=postgres://root@localhost:26014/defaultdb \
//! DBINE_TEST_H2_URL=postgres://sa:sa@localhost:25025/test \
//!   cargo test -p dbine-driver-postgres --test binary_load -- --ignored --nocapture
//! ```

use dbine_driver::{
    ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap_or_else(|| panic!("no driver {id}"))
}

fn table() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: "dbine_cv".into(),
    }
}

fn load(hex: &str) -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(1))],
        set: vec![("b".into(), json!(format!("0x{hex}")))],
        ..Default::default()
    }
}

fn types(binary: &str) -> [ResultColumn; 2] {
    [
        ResultColumn::new("id", "int4"),
        ResultColumn::new("b", binary),
    ]
}

#[test]
fn whole_hex_writes_a_binary_column() {
    for (id, binary, literal) in [
        ("postgres", "bytea", r"E'\\x00ff'"),
        ("cockroachdb", "BYTES", r"E'\\x00ff'"),
        ("materialize", "bytea", r"'\x00ff'"),
        ("risingwave", "bytea", r"'\x00ff'"),
        ("redshift", "varbyte(16)", "FROM_HEX('00ff')"),
        ("h2", "BINARY VARYING", "X'00FF'"),
    ] {
        let d = driver(id);
        assert!(d.writes_binary_hex(), "{id}");
        let up = d
            .update_script_typed(&table(), &[load("00FF")], &types(binary))
            .unwrap();
        assert!(
            up.contains(&format!("\"b\" = {literal}")) && !up.contains("0x00FF"),
            "{id}: {up}"
        );
        let ins = d
            .insert_script_typed(&table(), &types(binary), &[vec![json!(1), json!("0x00FF")]])
            .unwrap();
        assert!(
            ins.contains(literal) && !ins.contains("0x00FF"),
            "{id}: {ins}"
        );
        // A value cut at 1 KiB is never written as bytes.
        let up = d
            .update_script_typed(&table(), &[load("00…")], &types(binary))
            .unwrap();
        assert!(up.contains("0x00…"), "{id}: {up}");
    }
    for id in ["cratedb", "denodo", "yellowbrick"] {
        assert!(!driver(id).writes_binary_hex(), "{id}");
    }
}

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &sql[..sql.len().min(300)]));
    assert!(
        out.error.is_none(),
        "{:?}\n---\n{}",
        out.error,
        &sql[..sql.len().min(300)]
    );
    out
}

/// The bytes a cell holds, as lowercase hex, whether the grid gives them as
/// bytea's hex output (`\x…`), as `0x…`, or in bytea's escape output (H2's
/// server: printable bytes as themselves, the rest as `\ooo`).
fn hex_of(v: &Value) -> String {
    let s = v.as_str().unwrap_or_else(|| panic!("not bytes: {v}"));
    if let Some(h) = s.strip_prefix("\\x").or_else(|| s.strip_prefix("0x")) {
        return h.to_ascii_lowercase();
    }
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && b.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
        } else if b[i] == b'\\' && i + 4 <= b.len() {
            let oct = std::str::from_utf8(&b[i + 1..i + 4]).unwrap();
            out.push(u8::from_str_radix(oct, 8).unwrap());
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out.iter().map(|x| format!("{x:02x}")).collect()
}

async fn round_trip(id: &str, env: &str, binary: &str) {
    let Some(cfg) = cfg(id, env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let d = driver(id);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    run(&mut s, "DROP TABLE IF EXISTS dbine_cv").await;
    run(
        &mut s,
        &format!("CREATE TABLE dbine_cv (id int PRIMARY KEY, b {binary}); INSERT INTO dbine_cv (id) VALUES (1)"),
    )
    .await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    for h in ["00FF", hex.as_str()] {
        let up = d
            .update_script_typed(&table(), &[load(h)], &types(binary))
            .unwrap();
        run(&mut s, &up).await;
        let out = run(&mut s, "SELECT b FROM dbine_cv WHERE id = 1").await;
        assert_eq!(
            hex_of(&out.results[0].rows[0][0]),
            h.to_ascii_lowercase(),
            "{id}"
        );
    }
    // An INSERT writes them the same way.
    let ins = d
        .insert_script_typed(&table(), &types(binary), &[vec![json!(2), json!("0x0A0B")]])
        .unwrap();
    run(&mut s, &ins).await;
    let out = run(&mut s, "SELECT b FROM dbine_cv WHERE id = 2").await;
    assert_eq!(hex_of(&out.results[0].rows[0][0]), "0a0b", "{id}");
    run(&mut s, "DROP TABLE IF EXISTS dbine_cv").await;
}

#[tokio::test]
#[ignore]
async fn binary_load_round_trips_on_postgres() {
    round_trip("postgres", "DBINE_TEST_POSTGRES_URL", "bytea").await;
}

#[tokio::test]
#[ignore]
async fn binary_load_round_trips_on_cockroachdb() {
    round_trip("cockroachdb", "DBINE_TEST_COCKROACH_URL", "BYTES").await;
}

#[tokio::test]
#[ignore]
async fn binary_load_round_trips_on_h2() {
    round_trip("h2", "DBINE_TEST_H2_URL", "BINARY VARYING").await;
}
