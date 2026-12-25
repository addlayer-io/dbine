use super::*;
use crate::secret_sources::tests::temp_dir;
use dbine_core::SavedConnection;

fn def(text: &str) -> Definition {
    Definition {
        text: text.into(),
        vars: VarDefs::new(),
    }
}

fn saved(id: &str, d: Option<&Definition>) -> SavedConnection {
    let mut config = ConnectionConfig {
        driver: "postgres".into(),
        ..Default::default()
    };
    if let Some(d) = d {
        write(&mut config, d);
    }
    SavedConnection {
        id: id.into(),
        name: id.into(),
        color: None,
        config,
        save_password: false,
        folder_id: None,
        tags: Vec::new(),
        mcp_level: None,
        updated_at: String::new(),
    }
}

#[test]
fn the_setup_is_taken_out_of_the_config() {
    let mut d = def("SET search_path TO ${raw:S}");
    d.vars.insert(
        "S".into(),
        VarSource::Env {
            name: "APP_SCHEMA".into(),
        },
    );
    let mut cfg = ConnectionConfig::default();
    write(&mut cfg, &d);
    cfg.options.insert(field_of("S"), "typed".into());
    assert_eq!(read(&cfg).unwrap().unwrap(), d);
    let typed = take_typed(&mut cfg);
    assert_eq!(typed.get("S").map(String::as_str), Some("typed"));
    assert_eq!(take(&mut cfg).unwrap().unwrap(), d);
    assert!(cfg.options.is_empty(), "{:?}", cfg.options);
    // An empty text is no setup; variables that don't read are an error.
    cfg.options.insert(TEXT.into(), "  \n".into());
    assert!(take(&mut cfg).is_none());
    cfg.options.insert(TEXT.into(), "SET a = 1".into());
    cfg.options.insert(VARS.into(), "not json".into());
    assert!(take(&mut cfg).unwrap().is_err());
}

#[test]
fn a_confirmation_is_bound_to_the_connection_the_text_and_the_variables() {
    let a = def("SET a = ${X}");
    let base = digest("c1", &a);
    assert_ne!(base, digest("c2", &a));
    assert_ne!(base, digest("c1", &def("SET a = ${X} ")));
    let mut env = a.clone();
    env.vars.insert(
        "X".into(),
        VarSource::Env {
            name: "HOME".into(),
        },
    );
    let mut other_env = a.clone();
    other_env.vars.insert(
        "X".into(),
        VarSource::Env {
            name: "PATH".into(),
        },
    );
    assert_ne!(base, digest("c1", &env));
    assert_ne!(digest("c1", &env), digest("c1", &other_env));
    assert_eq!(base, digest("c1", &a.clone()));
}

#[test]
fn a_setup_from_outside_needs_confirming_one_typed_here_doesn_t() {
    let id = format!("oc-{}", uuid::Uuid::new_v4());
    let synced = def(&format!("SET application_name = 'synced {id}'"));
    let list = vec![saved(&id, Some(&synced))];
    // Typed in a new form: no one has it.
    let fresh = def(&format!("SET application_name = 'new {id}'"));
    assert!(!needs_confirmation(&list, None, None, &fresh));
    // The same text another connection has unconfirmed: it came from outside.
    assert!(needs_confirmation(&list, None, None, &synced));
    // Editing (or copying) a connection whose setup isn't confirmed: whatever the form sends.
    assert!(needs_confirmation(&list, Some(&id), None, &fresh));
    assert!(needs_confirmation(&list, None, Some(&id), &fresh));
    // Confirmed there, neither.
    defs::approve(&digest(&id, &synced)).unwrap();
    assert!(!needs_confirmation(&list, Some(&id), None, &fresh));
    assert!(!needs_confirmation(&list, None, None, &synced));
    // A changed text asks again.
    let changed = def(&format!("SET application_name = 'synced {id}' "));
    assert!(!is_confirmed(&id, &changed));
    defs::forget(&[digest(&id, &synced)]).unwrap();
}

fn store() -> dbine_core::StateStore {
    dbine_core::StateStore::open_in_memory().unwrap()
}

fn origin() -> crate::secret_sources::Origin<'static> {
    crate::secret_sources::Origin::Saved {
        id: "oc-test",
        name: "test",
    }
}

#[tokio::test]
async fn values_come_from_where_each_variable_says() {
    let store = store();
    let driver = dbine_drivers::find("postgres").unwrap();
    let env = format!("DBINE_TEST_OC_{}", std::process::id());
    std::env::set_var(&env, "from-env");
    let mut d = def("SET a = ${K}; SET b = ${A}; SET c = ${E}; SET d = ${U}");
    d.vars.insert("K".into(), VarSource::Keychain);
    d.vars.insert("A".into(), VarSource::Ask);
    d.vars
        .insert("E".into(), VarSource::Env { name: env.clone() });
    let keychain = || {
        Ok(Secrets::from([
            ("K".into(), "kept".into()),
            ("U".into(), "undeclared".into()),
        ]))
    };
    let asked = |n: &str| (n == "A").then(|| "typed".to_string());
    let v = resolve(
        &store,
        driver.as_ref(),
        &d,
        origin(),
        &SecretSources::new(),
        &Secrets::new(),
        keychain,
        asked,
    )
    .await
    .unwrap_or_else(|_| panic!("resolves"));
    assert_eq!(v.get("K"), Some("kept"));
    assert_eq!(v.get("A"), Some("typed"));
    assert_eq!(v.get("E"), Some("from-env"));
    // Not declared: kept in the keychain.
    assert_eq!(v.get("U"), Some("undeclared"));

    // An "ask" variable without a value yet: the UI asks.
    let none = |_: &str| None;
    match resolve(
        &store,
        driver.as_ref(),
        &d,
        origin(),
        &SecretSources::new(),
        &Secrets::new(),
        keychain,
        none,
    )
    .await
    {
        Err(Resolve::Ask(names)) => assert_eq!(names, ["A"]),
        _ => panic!("asks"),
    }
    // A missing environment variable or keychain value names the variable.
    std::env::remove_var(&env);
    let e = match resolve(
        &store,
        driver.as_ref(),
        &d,
        origin(),
        &SecretSources::new(),
        &Secrets::new(),
        keychain,
        asked,
    )
    .await
    {
        Err(Resolve::Failed(e)) => e.to_string(),
        _ => panic!("fails"),
    };
    assert!(e.contains("${E}") && e.contains(&env), "{e}");
    let empty = || Ok(Secrets::new());
    let e = match resolve(
        &store,
        driver.as_ref(),
        &def("SET a = ${K}"),
        origin(),
        &SecretSources::new(),
        &Secrets::new(),
        empty,
        asked,
    )
    .await
    {
        Err(Resolve::Failed(e)) => e.to_string(),
        _ => panic!("fails"),
    };
    assert!(e.contains("${K}"), "{e}");
    // A source variable without its definition.
    let mut s = def("SET a = ${S}");
    s.vars.insert("S".into(), VarSource::Source);
    assert!(matches!(
        resolve(
            &store,
            driver.as_ref(),
            &s,
            origin(),
            &SecretSources::new(),
            &Secrets::new(),
            empty,
            asked
        )
        .await,
        Err(Resolve::Failed(_))
    ));
}

/// A variable read from a command (a secret source), and confirmed: its
/// output is the value.
#[cfg(unix)]
#[tokio::test]
async fn a_source_variable_runs_its_definition() {
    let store = store();
    let driver = dbine_drivers::find("postgres").unwrap();
    let mut d = def("SET a = ${S}");
    d.vars.insert("S".into(), VarSource::Source);
    let id = format!("oc-src-{}", uuid::Uuid::new_v4());
    let src = defs::SecretSource::Command {
        command: "printf from-command".into(),
        json_key: String::new(),
    };
    let sources = SecretSources::from([(field_of("S"), src.clone())]);
    let o = crate::secret_sources::Origin::Saved { id: &id, name: "t" };
    let empty = || Ok(Secrets::new());
    let none = |_: &str| None;
    // Unconfirmed: the approval names the variable's field.
    match resolve(
        &store,
        driver.as_ref(),
        &d,
        o,
        &sources,
        &Secrets::new(),
        empty,
        none,
    )
    .await
    {
        Err(Resolve::Failed(CommandError::SecretSourceApproval(a))) => {
            assert_eq!(a.field, field_of("S"));
            assert!(a.field_label.contains("${S}"), "{}", a.field_label);
        }
        _ => panic!("asks to confirm"),
    }
    defs::approve(&defs::digest(&id, &field_of("S"), &src)).unwrap();
    let v = resolve(
        &store,
        driver.as_ref(),
        &d,
        o,
        &sources,
        &Secrets::new(),
        empty,
        none,
    )
    .await
    .unwrap_or_else(|_| panic!("resolves"));
    assert_eq!(v.get("S"), Some("from-command"));
    defs::forget(&[defs::digest(&id, &field_of("S"), &src)]).unwrap();
}

fn values(pairs: &[(&str, &str)]) -> Values {
    let mut v = Values::default();
    for (k, x) in pairs {
        v.insert(k.to_string(), x.to_string());
    }
    v
}

/// A DuckDB in memory of its own.
fn duck_cfg() -> ConnectionConfig {
    crate::local_duckdb::config()
}

async fn scalar(s: &mut dyn Session, sql: &str) -> String {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out).await.unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    let r = out.results.last().expect("a result");
    match &r.rows[0][0] {
        serde_json::Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// The statements run in order with the values as literals: a value that
/// tries to end the literal is just text.
#[tokio::test]
async fn the_setup_runs_with_its_values_as_literals() {
    let driver = dbine_drivers::find("duckdb").unwrap();
    let hostile = "x'; CREATE TABLE pwned AS SELECT 1; --";
    let setup = Setup::new(
        "",
        "SET VARIABLE a = ${V};\n-- ${NOT_A_VARIABLE}\nSET VARIABLE b = 'plain';",
        values(&[("V", hostile)]),
    );
    let mut s = driver.connect(&duck_cfg(), None).await.unwrap();
    run(s.as_mut(), driver.as_ref(), &setup, false, false)
        .await
        .unwrap();
    assert_eq!(scalar(s.as_mut(), "SELECT getvariable('a')").await, hostile);
    assert_eq!(scalar(s.as_mut(), "SELECT getvariable('b')").await, "plain");
    assert_eq!(
        scalar(
            s.as_mut(),
            "SELECT count(*) FROM duckdb_tables() WHERE table_name = 'pwned'"
        )
        .await,
        "0"
    );
}

/// A failed statement is the error: it names the statement as written,
/// and the value never shows, even when the server quotes it.
#[tokio::test]
async fn a_failure_names_the_statement_never_the_value() {
    let driver = dbine_drivers::find("duckdb").unwrap();
    let secret = "s3cr3t-value-XYZ";
    let setup = Setup::new(
        "oc-fail",
        "SET VARIABLE ok = 1;\nSELECT error('bad token ' || ${TOKEN});",
        values(&[("TOKEN", secret)]),
    );
    remember_asked(
        "oc-fail",
        BTreeMap::from([("X".to_string(), "y".to_string())]),
    );
    let mut s = driver.connect(&duck_cfg(), None).await.unwrap();
    let e = run(s.as_mut(), driver.as_ref(), &setup, false, false)
        .await
        .unwrap_err()
        .to_string();
    assert!(!e.contains(secret), "{e}");
    assert!(e.contains("sentencia 2"), "{e}");
    assert!(e.contains("${TOKEN}"), "{e}");
    // Values asked for the run are asked again after a failure.
    assert!(ASKED.lock().unwrap().get("oc-fail").is_none());
}

/// A read-only connection runs only session statements of its setup, and
/// its sessions keep refusing writes after it.
#[tokio::test]
async fn read_only_connections_run_only_session_statements() {
    let driver = dbine_drivers::find("duckdb").unwrap();
    let mut cfg = duck_cfg();
    cfg.read_only = true;
    let bad = Setup::new(
        "",
        "SET VARIABLE a = 1;\nCREATE TABLE t (a INT);",
        Values::default(),
    );
    let e = open(&cfg, None, Some(&bad))
        .await
        .err()
        .expect("refused")
        .to_string();
    assert!(
        e.contains("solo lectura") && e.contains("sentencia 2"),
        "{e}"
    );
    let good = Setup::new("", "SET VARIABLE a = 'ok';", Values::default());
    let mut s = open(&cfg, None, Some(&good)).await.unwrap();
    assert_eq!(scalar(s.as_mut(), "SELECT getvariable('a')").await, "ok");
    let mut out = QueryOutcome::default();
    let r = s.execute("CREATE TABLE t (a INT)", 10, &mut out).await;
    assert!(
        r.is_err() || out.error.is_some(),
        "a write on a read-only session"
    );
    let _ = driver;
}

/// The setup's `USE` lands a session opened without a database (and says
/// where); a session opened for a database stays there.
#[tokio::test]
async fn landing_statements_run_only_without_a_database() {
    let driver = dbine_drivers::find("duckdb").unwrap();
    let dir = temp_dir("on-connect-land");
    let mut cfg = duck_cfg();
    cfg.options.remove("isolated");
    cfg.host = dir.join("base.duckdb").to_string_lossy().into_owned();
    let other = dir
        .join("other.duckdb")
        .to_string_lossy()
        .replace('\'', "''");
    let text = format!("ATTACH IF NOT EXISTS '{other}' AS other;\nUSE other;");
    let setup = Setup::new("oc-land", &text, Values::default());
    {
        let mut s = driver.connect(&cfg, None).await.unwrap();
        let at = run(s.as_mut(), driver.as_ref(), &setup, false, false)
            .await
            .unwrap();
        assert_eq!(at.as_deref(), Some("other"));
        assert_eq!(
            scalar(s.as_mut(), "SELECT current_database()").await,
            "other"
        );
        // In a session opened for `base`, the `USE` is left out.
        let mut m = driver.connect(&cfg, Some("base")).await.unwrap();
        let at = run(m.as_mut(), driver.as_ref(), &setup, true, false)
            .await
            .unwrap();
        assert_eq!(at, None);
        assert_eq!(
            scalar(m.as_mut(), "SELECT current_database()").await,
            "base"
        );
    }
    // Through `open`: where it landed is kept for the connect command.
    let s = open(&cfg, None, Some(&setup)).await.unwrap();
    assert_eq!(landed("oc-land").as_deref(), Some("other"));
    drop(s);
    forget_run("oc-land");
    assert_eq!(landed("oc-land"), None);
}

/// The connection's extension repository is set before the setup runs: the
/// setup's INSTALL reads from it, and when it can't, the message leads with
/// the cause and points at the option.
#[tokio::test]
async fn the_setup_installs_from_the_connection_repository() {
    let repo = std::env::temp_dir().join(format!("dbine-oc-repo-{}", std::process::id()));
    std::fs::create_dir_all(&repo).unwrap();
    let path = repo.to_string_lossy().to_string();
    let mut cfg = duck_cfg();
    cfg.options
        .insert("extension_repository".into(), path.clone());
    let setup = Setup::new(
        "",
        "SET VARIABLE repo = current_setting('custom_extension_repository');",
        Values::default(),
    );
    let mut s = open(&cfg, None, Some(&setup)).await.unwrap();
    assert_eq!(scalar(s.as_mut(), "SELECT getvariable('repo')").await, path);
    drop(s);
    let setup = Setup::new("", "SET VARIABLE a = 1;\nINSTALL tpcds;", Values::default());
    let e = open(&cfg, None, Some(&setup))
        .await
        .err()
        .expect("an empty repository")
        .to_string();
    let first = e.lines().next().unwrap();
    assert!(
        first.starts_with("No se pudo descargar la extensión tpcds de DuckDB")
            && first.contains("Repositorio de extensiones")
            && first.ends_with("(sentencia 2, INSTALL)"),
        "{e}"
    );
    std::fs::remove_dir_all(&repo).unwrap();
}
