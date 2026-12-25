//! "On connect" setups against real servers: the `dbine-test-*` containers
//! (PostgreSQL, MySQL, SQL Server, Oracle) and DuckDB in memory attached to
//! a Quack server this test starts in a second process. Each engine runs a
//! setup whose variable is made to break out of its literal (it stays
//! text), one that fails (the error names the statement, never the value),
//! and, read-only, one with a write (refused). An engine whose server
//! doesn't answer is skipped with a message. Ignored by default:
//!
//! ```sh
//! cargo test -p dbine --lib -- --ignored on_connect_live --test-threads=1 --nocapture
//! ```
//!
//! URLs (defaults in brackets): `DBINE_TEST_POSTGRES_URL`
//! [postgres://postgres:pw@localhost:25010], `DBINE_TEST_MYSQL_URL`
//! [mysql://root:pw@localhost:25011], `DBINE_TEST_SQLSERVER_URL`
//! [mssql://sa:Pw_12345!@localhost:25013], `DBINE_TEST_ORACLE_ADMIN_URL`
//! [oracle://system:Secret123@localhost:25601/FREEPDB1].

use super::*;
use std::io::{BufRead, BufReader, Write as _};
use std::process::{Command, Stdio};

/// A value that tries to end its literal and drop a table.
const EVIL: &str = "x'); DROP TABLE dbine_oc; -- \\' \"";
/// A value that must never show in an error.
const SECRET: &str = "s3cr3t-dbine-oc-value";

fn url(env: &str, default: &str) -> String {
    std::env::var(env).unwrap_or_else(|_| default.to_string())
}

fn server_cfg(driver: &str, u: &str) -> ConnectionConfig {
    let rest = u.split_once("://").map_or(u, |(_, r)| r);
    let (rest, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "0"));
    let mut cfg = ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().unwrap_or(0),
        username: (!user.is_empty()).then(|| user.to_string()),
        password: (!pass.is_empty()).then(|| pass.to_string()),
        ..Default::default()
    };
    if driver == "oracle" {
        cfg.options.insert(
            "service".into(),
            path.split('?').next().unwrap_or("").into(),
        );
    }
    cfg
}

fn values(pairs: &[(&str, &str)]) -> Values {
    let mut v = Values::default();
    for (k, x) in pairs {
        v.insert(k.to_string(), x.to_string());
    }
    v
}

/// The first column of the first row of `sql`'s last result, as text.
async fn scalar(s: &mut dyn Session, sql: &str) -> String {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(
        out.error.is_none() && out.errors.is_empty(),
        "{sql}: {:?} {:?}",
        out.error,
        out.errors
    );
    let r = out
        .results
        .iter()
        .rev()
        .find(|r| !r.columns.is_empty())
        .unwrap_or_else(|| panic!("{sql}: no result"));
    match &r.rows[0][0] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        v => v.to_string(),
    }
}

/// Whether the engine answers; else the test says it's skipped.
async fn reachable(name: &str, cfg: &ConnectionConfig) -> bool {
    match dbine_drivers::open_session(cfg, None).await {
        Ok(_) => true,
        Err(e) => {
            eprintln!("{name}: SKIPPED, the server doesn't answer ({e})");
            false
        }
    }
}

/// The three checks every engine goes through: `ok` (its check reads back
/// `EVIL`), `bad` (fails on its statement `bad_number`, with `SECRET` in the
/// value) and `write` (refused on a read-only connection).
struct Case<'a> {
    name: &'a str,
    cfg: ConnectionConfig,
    ok: &'a str,
    check: &'a str,
    bad: &'a str,
    bad_number: usize,
    write: &'a str,
    /// Read-only, the setup that runs (session statements only), its check
    /// and what the check reads.
    ro_ok: &'a str,
    ro_value: &'a str,
    ro_check: &'a str,
    ro_expected: &'a str,
}

async fn engine(c: Case<'_>) {
    if !reachable(c.name, &c.cfg).await {
        return;
    }
    // The value stays text: read back as it was, nothing dropped.
    let setup = Setup::new("", c.ok, values(&[("V", EVIL), ("S", "dbine_oc")]));
    let mut s = open(&c.cfg, None, Some(&setup))
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", c.name));
    assert_eq!(scalar(s.as_mut(), c.check).await, EVIL, "{}", c.name);
    drop(s);

    // A failure names the statement as written and never the value.
    let setup = Setup::new("", c.bad, values(&[("V", SECRET)]));
    let e = open(&c.cfg, None, Some(&setup))
        .await
        .err()
        .unwrap_or_else(|| panic!("{}: the bad setup connected", c.name))
        .to_string();
    assert!(!e.contains(SECRET), "{}: {e}", c.name);
    assert!(
        e.contains(&format!("sentencia {}", c.bad_number)),
        "{}: {e}",
        c.name
    );
    assert!(e.contains("${V}"), "{}: {e}", c.name);

    // Read-only: the session statements run, a write is refused before it
    // reaches the server, and the session keeps refusing writes.
    let mut ro = c.cfg.clone();
    ro.read_only = true;
    let setup = Setup::new("", c.write, Values::default());
    let e = open(&ro, None, Some(&setup))
        .await
        .err()
        .expect("refused")
        .to_string();
    assert!(e.contains("solo lectura"), "{}: {e}", c.name);
    let setup = Setup::new("", c.ro_ok, values(&[("V", c.ro_value), ("S", "dbine_oc")]));
    let mut s = open(&ro, None, Some(&setup))
        .await
        .unwrap_or_else(|e| panic!("{} read-only: {e}", c.name));
    assert_eq!(
        scalar(s.as_mut(), c.ro_check).await,
        c.ro_expected,
        "{} read-only",
        c.name
    );
    let mut out = QueryOutcome::default();
    let r = s
        .execute("CREATE TABLE dbine_oc (a int)", 10, &mut out)
        .await;
    assert!(
        r.is_err() || out.error.is_some(),
        "{}: a write on a read-only session",
        c.name
    );
    eprintln!("{}: ok", c.name);
}

#[tokio::test]
#[ignore]
async fn on_connect_live_postgres() {
    let mut cfg = server_cfg(
        "postgres",
        &url(
            "DBINE_TEST_POSTGRES_URL",
            "postgres://postgres:pw@localhost:25010",
        ),
    );
    cfg.database = "postgres".into();
    engine(Case {
        name: "postgres",
        cfg,
        ok: "SET application_name = ${V};\nSET search_path TO ${raw:S}, public;",
        check: "SELECT current_setting('application_name')",
        bad: "SET search_path TO public;\nSET statement_timeout = ${V};",
        bad_number: 2,
        write: "SET search_path TO public;\nCREATE TABLE dbine_oc (a int);",
        ro_ok: "SET application_name = ${V};\nSET search_path TO ${raw:S}, public;",
        ro_value: EVIL,
        ro_check: "SELECT current_setting('application_name')",
        ro_expected: EVIL,
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn on_connect_live_mysql() {
    let cfg = server_cfg(
        "mysql",
        &url("DBINE_TEST_MYSQL_URL", "mysql://root:pw@localhost:25011"),
    );
    engine(Case {
        name: "mysql",
        cfg,
        ok: "SET @dbine_oc = ${V};\nSET SESSION sql_mode = 'ANSI_QUOTES';",
        check: "SELECT @dbine_oc",
        bad: "SET @a = 1;\nSET SESSION time_zone = ${V};",
        bad_number: 2,
        write: "SET @a = 1;\nCREATE TABLE dbine_oc (a int);",
        ro_ok: "SET @dbine_oc = ${V};\nSET SESSION sql_mode = 'ANSI_QUOTES';",
        ro_value: EVIL,
        ro_check: "SELECT @dbine_oc",
        ro_expected: EVIL,
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn on_connect_live_sqlserver() {
    let mut cfg = server_cfg(
        "sqlserver",
        &url(
            "DBINE_TEST_SQLSERVER_URL",
            "mssql://sa:Pw_12345!@localhost:25013",
        ),
    );
    cfg.trust_server_certificate = true;
    engine(Case {
        name: "sqlserver",
        cfg,
        // `SET LANGUAGE` takes a name; the value goes through the session context.
        ok: "SET LOCK_TIMEOUT 1234;\nEXEC sp_set_session_context N'dbine_oc', ${V};",
        check: "SELECT CAST(SESSION_CONTEXT(N'dbine_oc') AS nvarchar(200))",
        bad: "SET LOCK_TIMEOUT 1234;\nSET LANGUAGE ${V};",
        bad_number: 2,
        write: "SET LOCK_TIMEOUT 1234;\nCREATE TABLE dbine_oc (a int);",
        // `EXEC` isn't a session statement: read-only keeps to SET.
        ro_ok: "SET LOCK_TIMEOUT 4321;\nSET LANGUAGE us_english;",
        ro_value: "",
        ro_check: "SELECT @@LOCK_TIMEOUT",
        ro_expected: "4321",
    })
    .await;
}

/// The server ends the session (KILL from another connection): the driver
/// doesn't put a bare connection in its place, where the next query would
/// run without the setup (LOCK_TIMEOUT back to -1). It reports the
/// connection lost, the app drops the session, and the one it opens next
/// runs the setup again.
#[tokio::test]
#[ignore]
async fn on_connect_live_sqlserver_killed_session() {
    let mut cfg = server_cfg(
        "sqlserver",
        &url(
            "DBINE_TEST_SQLSERVER_URL",
            "mssql://sa:Pw_12345!@localhost:25013",
        ),
    );
    cfg.trust_server_certificate = true;
    if !reachable("sqlserver killed", &cfg).await {
        return;
    }
    const STATE: &str = "SELECT DB_NAME() + N' ' + CAST(@@LOCK_TIMEOUT AS nvarchar(20))";
    let setup = Setup::new("", "USE msdb;\nSET LOCK_TIMEOUT 2345;", Values::default());
    let mut s = open(&cfg, None, Some(&setup)).await.expect("open");
    assert_eq!(scalar(s.as_mut(), STATE).await, "msdb 2345");
    let spid = scalar(s.as_mut(), "SELECT CAST(@@SPID AS int)").await;

    let mut admin = dbine_drivers::open_session(&cfg, None)
        .await
        .expect("admin");
    let mut out = QueryOutcome::default();
    admin
        .execute(&format!("KILL {spid}"), 10, &mut out)
        .await
        .expect("KILL");
    assert!(
        out.error.is_none() && out.errors.is_empty(),
        "KILL: {out:?}"
    );
    drop(admin);

    // The next query fails as a lost connection (what makes the app drop
    // the session), and runs nowhere.
    let mut out = QueryOutcome::default();
    let r = s.execute(STATE, 10, &mut out).await;
    assert!(
        matches!(&r, Err(e) if e.is_connect()),
        "after KILL: {r:?} {:?}",
        out.results
    );
    // Still broken, never silently replaced.
    let mut out = QueryOutcome::default();
    let r = s.execute(STATE, 10, &mut out).await;
    assert!(matches!(&r, Err(e) if e.is_connect()), "again: {r:?}");
    drop(s);

    // The session the app opens in its place has the setup.
    let mut s = open(&cfg, None, Some(&setup)).await.expect("reopen");
    assert_eq!(scalar(s.as_mut(), STATE).await, "msdb 2345");
    eprintln!("sqlserver killed session: ok");
}

#[tokio::test]
#[ignore]
async fn on_connect_live_oracle() {
    let cfg = server_cfg(
        "oracle",
        &url(
            "DBINE_TEST_ORACLE_ADMIN_URL",
            "oracle://system:Secret123@localhost:25601/FREEPDB1",
        ),
    );
    engine(Case {
        name: "oracle",
        cfg,
        ok: "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD';\nBEGIN DBMS_SESSION.SET_IDENTIFIER(${V}); END;\n/\n",
        check: "SELECT SYS_CONTEXT('USERENV', 'CLIENT_IDENTIFIER') FROM dual",
        bad: "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD';\nALTER SESSION SET TIME_ZONE = ${V};",
        bad_number: 2,
        write: "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD';\nCREATE TABLE dbine_oc (a int);",
        // A PL/SQL block isn't a session statement: read-only keeps to ALTER SESSION.
        ro_ok: "ALTER SESSION SET NLS_DATE_FORMAT = ${V};",
        ro_value: "YYYY-MM-DD\"T\"HH24",
        ro_check: "SELECT value FROM nls_session_parameters WHERE parameter = 'NLS_DATE_FORMAT'",
        ro_expected: "YYYY-MM-DD\"T\"HH24",
    })
    .await;
}

// ---- DuckDB and a Quack server --------------------------------------------

const QUACK_PORT_ENV: &str = "DBINE_OC_QUACK_PORT";
const QUACK_TOKEN_ENV: &str = "DBINE_OC_QUACK_TOKEN";

/// The second process: a DuckDB of its own serving Quack on the port and
/// with the token the parent gives, with a table `served` (3 rows). It
/// prints `ready` and serves until the parent closes its stdin (or kills it).
#[tokio::test]
#[ignore]
async fn on_connect_live_quack_server_process() {
    let (Ok(port), Ok(token)) = (
        std::env::var(QUACK_PORT_ENV),
        std::env::var(QUACK_TOKEN_ENV),
    ) else {
        return; // Only as the parent's child.
    };
    let mut s = dbine_drivers::open_session(&crate::local_duckdb::config(), None)
        .await
        .expect("DuckDB opens");
    for sql in [
        "INSTALL quack".to_string(),
        "LOAD quack".to_string(),
        "CREATE TABLE served AS SELECT i AS id FROM range(3) r(i)".to_string(),
        format!("CALL quack_serve('quack:localhost:{port}', token := '{token}')"),
    ] {
        let mut out = QueryOutcome::default();
        s.execute(&sql, 10, &mut out).await.expect(&sql);
        if let Some(e) = out.error {
            println!("failed: {e}");
            return;
        }
    }
    println!("ready");
    std::io::stdout().flush().ok();
    // Serve until stdin closes.
    let mut line = String::new();
    while std::io::stdin()
        .read_line(&mut line)
        .map(|n| n > 0)
        .unwrap_or(false)
    {
        line.clear();
    }
    drop(s);
}

/// The child process, stopped (by its own PID) when the test ends.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a free port")
}

/// DuckDB in memory, set up with the Quack template: the session lands on
/// the remote catalog (the explorer lists its table there), a wrong token
/// fails naming the statement, and read-only attaches READ_ONLY and refuses
/// writes.
#[tokio::test]
#[ignore]
async fn on_connect_live_duckdb_quack() {
    let port = free_port();
    let token = format!("tok-{}", uuid::Uuid::new_v4().simple());
    let exe = std::env::current_exe().expect("the test binary");
    let child = Command::new(exe)
        .args([
            "--ignored",
            "--exact",
            "on_connect::live_tests::on_connect_live_quack_server_process",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(QUACK_PORT_ENV, port.to_string())
        .env(QUACK_TOKEN_ENV, &token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the server process starts");
    let mut child = Child(child);
    let out = child.0.stdout.take().expect("its stdout");
    // Its lines, read apart: the test harness writes `test … ... ` on the
    // same line before the test's own output.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let started = std::time::Instant::now();
    loop {
        let left = std::time::Duration::from_secs(240).saturating_sub(started.elapsed());
        match rx.recv_timeout(left) {
            Ok(line) if line.trim_end().ends_with("ready") => break,
            Ok(line) => {
                if let Some((_, e)) = line.split_once("failed: ") {
                    eprintln!(
                        "duckdb quack: SKIPPED, the Quack server didn't start (offline? {e})"
                    );
                    return;
                }
            }
            Err(_) => {
                eprintln!("duckdb quack: SKIPPED, the Quack server process didn't serve in time");
                return;
            }
        }
    }

    let driver = dbine_drivers::find("duckdb").unwrap();
    let cfg = crate::local_duckdb::config();
    let inputs = BTreeMap::from([
        ("server".to_string(), format!("localhost:{port}")),
        ("alias".to_string(), "remote".to_string()),
        ("token".to_string(), "QUACK_TOKEN".to_string()),
        ("use".to_string(), "true".to_string()),
    ]);
    let text = templates::render(driver.as_ref(), "duckdb_quack", &inputs, false).unwrap();
    let setup = Setup::new("oc-live-quack", &text, values(&[("QUACK_TOKEN", &token)]));

    // Opened without a database: it lands on the remote, and the explorer
    // reads the remote catalog.
    let mut s = open(&cfg, None, Some(&setup))
        .await
        .expect("the setup runs");
    assert_eq!(landed("oc-live-quack").as_deref(), Some("remote"));
    assert_eq!(
        scalar(s.as_mut(), "SELECT current_database()").await,
        "remote"
    );
    assert_eq!(scalar(s.as_mut(), "SELECT count(*) FROM served").await, "3");
    assert!(s
        .list_databases()
        .await
        .unwrap()
        .iter()
        .any(|d| d == "remote"));
    let objects = s.list_objects().await.unwrap();
    assert!(objects.iter().any(|o| o.name == "served"), "{objects:?}");
    drop(s);
    // Opened for the remote (an explorer node) in a new instance: the
    // setup attaches it first.
    let mut s = open(&cfg, Some("remote"), Some(&setup))
        .await
        .expect("opens on the remote");
    assert_eq!(scalar(s.as_mut(), "SELECT count(*) FROM served").await, "3");
    drop(s);
    forget_run("oc-live-quack");

    // A wrong token: the ATTACH (statement 3) fails, the token never shows.
    let wrong = Setup::new("", &text, values(&[("QUACK_TOKEN", "wrong-token-value")]));
    let e = open(&cfg, None, Some(&wrong))
        .await
        .err()
        .expect("refused")
        .to_string();
    assert!(
        e.contains("sentencia 3") && !e.contains("wrong-token-value"),
        "{e}"
    );
    // The bar's line says why first, in plain words.
    assert_eq!(
        e.lines().next(),
        Some("El servidor rechazó el token o la contraseña (sentencia 3, ATTACH)"),
        "{e}"
    );

    // Nothing serves on the port: the server doesn't answer, by its address.
    let gone = free_port();
    let inputs_gone = BTreeMap::from([
        ("server".to_string(), format!("localhost:{gone}")),
        ("alias".to_string(), "remote".to_string()),
        ("token".to_string(), "QUACK_TOKEN".to_string()),
        ("use".to_string(), "true".to_string()),
    ]);
    let text_gone =
        templates::render(driver.as_ref(), "duckdb_quack", &inputs_gone, false).unwrap();
    let setup = Setup::new("", &text_gone, values(&[("QUACK_TOKEN", &token)]));
    let e = open(&cfg, None, Some(&setup))
        .await
        .err()
        .expect("nothing serves there")
        .to_string();
    assert_eq!(
        e.lines().next().map(str::to_string),
        Some(format!(
            "No responde el servidor localhost:{gone} (sentencia 3, ATTACH)"
        )),
        "{e}"
    );

    // Read-only: the template attaches READ_ONLY and the session refuses
    // writes (DBine's guard: the Quack server itself doesn't enforce the
    // client's READ_ONLY, docs/engine-support.md#on-connect).
    let mut ro = cfg.clone();
    ro.read_only = true;
    let text = templates::render(driver.as_ref(), "duckdb_quack", &inputs, true).unwrap();
    assert!(text.contains("READ_ONLY"), "{text}");
    let setup = Setup::new("", &text, values(&[("QUACK_TOKEN", &token)]));
    let mut s = open(&ro, None, Some(&setup))
        .await
        .expect("read-only setup runs");
    assert_eq!(
        scalar(
            s.as_mut(),
            "SELECT readonly FROM duckdb_databases() WHERE database_name = 'remote'"
        )
        .await,
        "true"
    );
    let mut out = QueryOutcome::default();
    let r = s
        .execute("INSERT INTO served VALUES (99)", 10, &mut out)
        .await;
    assert!(
        r.is_err() || out.error.is_some(),
        "a write on a read-only session"
    );
    drop(s);

    // Stop the server: close its stdin, then the drop kills it by its PID.
    drop(child.0.stdin.take());
    eprintln!("duckdb quack: ok");
}
