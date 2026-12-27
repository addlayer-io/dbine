use super::*;
use dbine_driver::sql::{name_tokens, TokenKind};
use dbine_session_setup::{cause, verb, Form};

fn drv(id: &str) -> &'static dyn Driver {
    dbine_drivers::find(id)
        .unwrap_or_else(|| panic!("no driver {id}"))
        .as_ref()
}

fn names(text: &str, id: &str) -> Result<Vec<String>, String> {
    used_names(text, &dialect(drv(id)))
}

#[test]
fn placeholders_are_found_with_their_form() {
    let d = dialect(drv("postgres"));
    let p = placeholders("SET search_path TO ${raw:SCHEMA}; SET x = ${V}", &d).unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].name.as_str(), p[0].form), ("SCHEMA", Form::Raw));
    assert_eq!((p[1].name.as_str(), p[1].form), ("V", Form::Literal));
    let text = "SET x = ${V}";
    let q = &placeholders(text, &d).unwrap()[0];
    assert_eq!(&text[q.start..q.end], "${V}");
}

#[test]
fn names_are_listed_once_in_order() {
    assert_eq!(
        names("SET a = ${B}; SET c = ${A}; SET d = ${B}", "postgres").unwrap(),
        ["B", "A"]
    );
    assert!(names("SET a = 1", "postgres").unwrap().is_empty());
}

#[test]
fn placeholders_in_comments_are_left_alone() {
    for text in [
        "-- ${NOT_ME}\nSET a = ${ME}",
        "/* ${NOT_ME} */ SET a = ${ME}",
        "SET a = ${ME} -- ${NOT_ME}",
    ] {
        assert_eq!(names(text, "postgres").unwrap(), ["ME"], "{text}");
    }
}

#[test]
fn placeholders_inside_quotes_are_refused() {
    for (id, text) in [
        ("postgres", "SET a = '${X}'"),
        ("postgres", "SET a = 'x ${X} y'"),
        ("postgres", "SET a = \"${X}\""),
        ("postgres", "DO $$ BEGIN PERFORM ${X}; END $$"),
        ("postgres", "SET a = $tag$${X}$tag$"),
        ("mysql", "SET @a = `${X}`"),
        ("mysql", "SET @a = \"${X}\""),
        ("sqlserver", "SET LANGUAGE [${X}]"),
        ("oracle", "ALTER SESSION SET x = q'[${X}]'"),
    ] {
        let e = names(text, id).unwrap_err();
        assert!(e.contains("entre comillas"), "{id} {text}: {e}");
    }
}

#[test]
fn bad_placeholders_are_refused() {
    for text in [
        "SET a = ${X",
        "SET a = ${}",
        "SET a = ${1X}",
        "SET a = ${A-B}",
        "SET a = ${A B}",
        "SET a = ${raw:}",
        "SET a = ${A;DROP}",
    ] {
        assert!(names(text, "postgres").is_err(), "{text}");
    }
    let long = format!("SET a = ${{{}}}", "A".repeat(65));
    assert!(names(&long, "postgres").is_err());
    assert!(names(&format!("SET a = ${{{}}}", "A".repeat(64)), "postgres").is_ok());
}

#[test]
fn the_lenient_scan_lists_what_it_can() {
    assert_eq!(
        placeholders_lenient("SET a = '${A}'; SET b = ${raw:B} ${C ${bad-} ${A}"),
        ["A", "B"]
    );
}

#[test]
fn units_split_in_the_engine_s_language_and_skip_empty_ones() {
    let u = units(drv("postgres"), "SET a = 1;\n-- nothing\n;\nSET b = 2;").unwrap();
    assert_eq!(u.len(), 2);
    assert_eq!((u[0].number, u[1].number), (1, 2));
    assert!(u[1].text.contains("SET b"));
    let t = units(drv("sqlserver"), "USE master\nGO\nSET LOCK_TIMEOUT 5\nGO\n").unwrap();
    assert_eq!(t.len(), 2);
    let r = units(drv("redis"), "SELECT 2\nCLIENT SETNAME dbine\n").unwrap();
    assert_eq!(r.len(), 2);
}

/// Values that try to end the literal and add a statement or a comment.
const HOSTILE: &[&str] = &[
    "'; DROP TABLE t; --",
    "\\'; DROP TABLE t; --",
    "\\\\'; DROP TABLE t; --",
    "\"; DROP TABLE t; --",
    "$$; DROP TABLE t; $$",
    "]; DROP TABLE t; --",
    "x\nGO\nDROP TABLE t",
    "*/ DROP TABLE t /*",
    "' OR '1'='1",
    "日本語 'ñ' \u{2019}",
    "a\r\nb",
];

/// With every hostile value, `SET x = ${V}` (or the engine's form) stays one
/// statement whose value is one string literal, and no word of the value
/// reads as a name.
#[test]
fn values_are_written_as_one_literal_on_every_dialect() {
    for (id, text) in [
        ("postgres", "SET application_name = ${V}"),
        ("mysql", "SET @x = ${V}"),
        ("sqlserver", "SET CONTEXT_INFO ${V}"),
        ("oracle", "ALTER SESSION SET NLS_DATE_FORMAT = ${V}"),
        ("sqlite", "SELECT ${V}"),
        ("duckdb", "SET VARIABLE x = ${V}"),
        ("clickhouse", "SET log_comment = ${V}"),
        ("snowflake", "ALTER SESSION SET QUERY_TAG = ${V}"),
    ] {
        let d = drv(id);
        let dl = dialect(d);
        let all = placeholders(text, &dl).unwrap();
        let u = &units(d, text).unwrap()[0];
        for v in HOSTILE {
            let stmt = expand(d, u, &all, |_| Some(*v)).unwrap();
            let split = units(d, &stmt).unwrap();
            assert_eq!(split.len(), 1, "{id}: {v:?} split {stmt}");
            let toks = name_tokens(&stmt, &dl);
            let strings: Vec<_> = toks
                .iter()
                .filter(|t| t.kind == TokenKind::String)
                .collect();
            assert_eq!(strings.len(), 1, "{id}: {v:?} -> {stmt}");
            assert!(
                !toks
                    .iter()
                    .any(|t| t.kind == TokenKind::Name && t.text.eq_ignore_ascii_case("drop")),
                "{id}: {v:?} -> {stmt}"
            );
        }
    }
}

#[test]
fn non_sql_values_stay_one_argument() {
    let d = drv("redis");
    let text = "CLIENT SETNAME ${V}";
    let all = placeholders(text, &dialect(d)).unwrap();
    let u = &units(d, text).unwrap()[0];
    for v in ["a b", "x\nFLUSHALL", "\" FLUSHALL \""] {
        let stmt = expand(d, u, &all, |_| Some(v)).unwrap();
        assert_eq!(units(d, &stmt).unwrap().len(), 1, "{v:?} -> {stmt}");
    }
}

#[test]
fn raw_values_take_only_plain_names() {
    let d = drv("postgres");
    let text = "SET search_path TO ${raw:S}";
    let all = placeholders(text, &dialect(d)).unwrap();
    let u = &units(d, text).unwrap()[0];
    assert_eq!(
        expand(d, u, &all, |_| Some("app_1.x")).unwrap(),
        "SET search_path TO app_1.x"
    );
    for v in ["a;b", "a b", "a'b", "a--", "a/*", "", "a\nb", "\"a\""] {
        let e = expand(d, u, &all, |_| Some(v)).unwrap_err();
        assert!(e.contains("raw:S"), "{v:?}: {e}");
    }
}

#[test]
fn a_nul_or_a_missing_value_is_refused() {
    let d = drv("postgres");
    let text = "SET a = ${V}";
    let all = placeholders(text, &dialect(d)).unwrap();
    let u = &units(d, text).unwrap()[0];
    assert!(expand(d, u, &all, |_| Some("a\0b")).is_err());
    assert!(expand(d, u, &all, |_| None).unwrap_err().contains("${V}"));
}

#[test]
fn errors_show_the_variable_never_the_value() {
    let d = drv("postgres");
    let msg = "ERROR: role \"s3cr'et\" does not exist near 's3cr''et' (s3cr''et)";
    let out = redact(d, msg, &[("PW", "s3cr'et")]);
    assert!(!out.contains("s3cr"), "{out}");
    assert!(out.contains("${PW}"));
    // A short value only where it's a word of its own.
    let out = redact(d, "user ab failed; abc", &[("U", "ab")]);
    assert_eq!(out, "user ${U} failed; abc");
    // The longest form first: one value inside another stays whole.
    let out = redact(d, "token abcdef", &[("A", "abcd"), ("B", "abcdef")]);
    assert_eq!(out, "token ${B}");
}

#[test]
fn landing_statements_are_told_apart() {
    assert!(is_landing(drv("mysql"), "USE shop"));
    assert!(is_landing(drv("duckdb"), "use remote"));
    assert!(is_landing(drv("sqlserver"), "  USE [master]"));
    assert!(!is_landing(drv("snowflake"), "USE ROLE analyst"));
    assert!(!is_landing(drv("snowflake"), "USE WAREHOUSE wh"));
    assert!(!is_landing(drv("postgres"), "SET search_path TO a"));
    assert!(is_landing(drv("redis"), "SELECT 3"));
    assert!(!is_landing(drv("redis"), "CLIENT SETNAME x"));
    assert!(is_landing(drv("mongodb"), "use shop"));
    assert!(is_landing(drv("neo4j"), ":use movies"));
    assert!(!is_landing(drv("neo4j"), ":param x => 1"));
}

#[test]
fn read_only_connections_take_only_session_statements() {
    let ok = [
        ("postgres", "SET search_path TO app, public"),
        ("postgres", "SET TIME ZONE 'UTC'"),
        ("postgres", "SET ROLE reporting"),
        ("postgres", "RESET ROLE"),
        ("mysql", "SET SESSION sql_mode = 'ANSI'"),
        ("mysql", "USE shop"),
        ("sqlserver", "SET LOCK_TIMEOUT 5000"),
        ("sqlserver", "SET DATEFORMAT ymd"),
        ("oracle", "ALTER SESSION SET CURRENT_SCHEMA = hr"),
        ("duckdb", "INSTALL quack"),
        ("duckdb", "INSTALL quack FROM community"),
        ("duckdb", "FORCE INSTALL httpfs"),
        ("duckdb", "LOAD quack"),
        (
            "duckdb",
            "ATTACH 'quack:localhost:9494' AS remote (TOKEN 'x', READ_ONLY)",
        ),
        ("duckdb", "ATTACH IF NOT EXISTS 'f.db' AS f (READ_ONLY)"),
        (
            "duckdb",
            "CREATE OR REPLACE SECRET s (TYPE s3, KEY_ID 'a', SECRET 'b')",
        ),
        ("duckdb", "CREATE TEMP SECRET s (TYPE s3)"),
        ("duckdb", "USE remote"),
        ("sqlite", "PRAGMA foreign_keys = ON"),
        ("sqlite", "PRAGMA main.busy_timeout = 100"),
        ("sqlite", "ATTACH DATABASE 'other.db' AS other"),
        ("postgres", "SELECT 1"),
    ];
    for (id, stmt) in ok {
        assert_eq!(read_only_refusal(drv(id), stmt), None, "{id}: {stmt}");
    }
    let refused = [
        ("postgres", "INSERT INTO t VALUES (1)"),
        ("postgres", "CREATE TABLE t (a int)"),
        ("postgres", "SET default_transaction_read_only = off"),
        (
            "postgres",
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
        ),
        ("postgres", "SET TRANSACTION READ WRITE"),
        ("postgres", "SET session_replication_role = replica"),
        ("postgres", "SELECT set_config('a', 'b', false)"),
        ("postgres", "DO $$ BEGIN DELETE FROM t; END $$"),
        ("postgres", "SET search_path TO a; DROP TABLE t"),
        ("mysql", "SET GLOBAL max_connections = 1"),
        ("mysql", "SET PERSIST sql_mode = ''"),
        ("mysql", "SET SESSION transaction_read_only = 0"),
        ("mysql", "LOAD DATA INFILE 'x' INTO TABLE t"),
        ("mysql", "SET @a = (SELECT 1); DELETE FROM t"),
        ("sqlserver", "SET LOCK_TIMEOUT 5 DELETE FROM t"),
        ("sqlserver", "USE master EXEC sp_who"),
        ("oracle", "ALTER SYSTEM SET x = 1"),
        ("oracle", "ALTER SESSION SET x = 1 DROP TABLE t"),
        ("duckdb", "ATTACH 'f.db' AS f"),
        ("duckdb", "ATTACH 'f.db' AS f (READ_ONLY false)"),
        ("duckdb", "ATTACH 'f.db' AS f (READ_ONLY 0)"),
        ("duckdb", "CREATE PERSISTENT SECRET s (TYPE s3)"),
        ("duckdb", "CREATE TABLE remote.t AS SELECT 1"),
        ("duckdb", "DETACH remote"),
        ("duckdb", "CALL quack_serve('quack:localhost:1')"),
        ("sqlite", "PRAGMA journal_mode = WAL"),
        ("sqlite", "PRAGMA user_version = 3"),
        ("sqlite", "PRAGMA query_only = 0"),
    ];
    for (id, stmt) in refused {
        assert!(read_only_refusal(drv(id), stmt).is_some(), "{id}: {stmt}");
    }
}

#[test]
fn messages_show_a_statement_on_one_short_line() {
    assert_eq!(shown("SET  a\n  = 1"), "SET a = 1");
    let long = shown(&"x ".repeat(200));
    assert!(long.ends_with('…'));
    assert_eq!(long.chars().count(), 161);
}

#[test]
fn a_statement_is_named_by_its_kind() {
    assert_eq!(
        verb("ATTACH IF NOT EXISTS 'quack:h:1' AS r (TOKEN ${T})"),
        "ATTACH"
    );
    assert_eq!(verb("-- comment\n  set search_path TO x;"), "SET");
    assert_eq!(
        verb("CREATE OR REPLACE TEMP SECRET s (TYPE s3)"),
        "CREATE SECRET"
    );
    assert_eq!(
        verb("alter session set NLS_DATE_FORMAT = 'x'"),
        "ALTER SESSION"
    );
    assert_eq!(verb("FORCE INSTALL quack"), "FORCE INSTALL");
    assert_eq!(verb(":use movies"), ":use");
    assert_eq!(verb(""), "");
}

/// The engine messages DuckDB and Quack really give (DuckDB 2.0.0).
#[test]
fn known_causes_read_in_plain_words() {
    assert_eq!(
        cause("IO Error: Failed to send message: IO Error: Could not connect to server error for HTTP POST to 'http://localhost:9494/quack'"),
        "No responde el servidor localhost:9494"
    );
    assert_eq!(
        cause("IO Error: Failed to send message: IO Error: Could not resolve hostname error for HTTP POST to 'https://nowhere.invalid:9494/quack'"),
        "No se encuentra el servidor nowhere.invalid:9494"
    );
    assert_eq!(
        cause("Invalid Input Error: Authentication failed"),
        "El servidor rechazó el token o la contraseña"
    );
    let ext = cause("IO Error: Failed to download extension \"tpcds\" at URL \"http://127.0.0.1:1/v2.0.0/osx_arm64/tpcds.duckdb_extension.gz\"\nExtension \"tpcds\" is an existing extension.\n\n(ERROR Could not establish connection)");
    assert!(
        ext.starts_with("No se pudo descargar la extensión tpcds de DuckDB"),
        "{ext}"
    );
    assert!(ext.contains("Repositorio de extensiones"), "{ext}");
    let local = cause("IO Error: Failed to install local extension \"tpcds\", no access to the file at PATH \"/r/v2.0.0/osx_arm64/tpcds.duckdb_extension\"\n");
    assert!(
        local.starts_with("No se pudo descargar la extensión tpcds"),
        "{local}"
    );
    // A setting named like a timeout isn't a server that doesn't answer.
    assert_eq!(
        cause("invalid value for parameter \"statement_timeout\": \"x\""),
        "invalid value for parameter \"statement_timeout\": \"x\""
    );
    // Anything else: the first line, without DuckDB's class prefix, cut.
    assert_eq!(
        cause("Catalog Error: Table with name nope does not exist!\nDid you mean x?"),
        "Table with name nope does not exist!"
    );
    let long = cause(&"x".repeat(500));
    assert_eq!(long.chars().count(), 141, "{long}");
}

/// The bar's line leads with the cause and the statement; the statement as
/// written and the engine's message follow, and no value is added.
#[test]
fn a_failure_leads_with_its_cause() {
    let shown = "ATTACH IF NOT EXISTS 'quack:localhost:9494' AS r (TOKEN ${TOKEN})";
    let m = failure(3, shown, "Invalid Input Error: Authentication failed");
    let (first, rest) = m.split_once('\n').unwrap();
    assert_eq!(
        first,
        "El servidor rechazó el token o la contraseña (sentencia 3, ATTACH)"
    );
    assert!(
        rest.contains(shown) && rest.contains("Authentication failed"),
        "{rest}"
    );
}
