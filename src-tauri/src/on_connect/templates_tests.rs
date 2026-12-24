use super::*;
use crate::on_connect::{commands, supported};
use dbine_driver::read_only::first_write_for;

/// A template's form filled in: the defaults, and a plain value where the
/// default is empty.
fn filled(t: &TemplateInfo) -> BTreeMap<String, String> {
    t.inputs
        .iter()
        .map(|i| {
            let v = match (i.default, i.kind) {
                ("", InputKind::Variable) => "VALUE",
                ("", InputKind::Number) => "1",
                ("", InputKind::Text) => "app.db",
                ("", _) => "app_1",
                (d, _) => d,
            };
            (i.key.to_string(), v.to_string())
        })
        .collect()
}

/// Every template of every engine renders, with its defaults, a text the
/// setup takes (its placeholders well written, its statements split), and
/// on a read-only connection one made only of session statements.
#[test]
fn every_template_renders_a_setup_that_reads() {
    let mut seen = 0;
    for d in dbine_drivers::all() {
        let info = d.info();
        let list = for_driver(info);
        if !supported(info.id) {
            assert!(list.is_empty(), "{}", info.id);
            continue;
        }
        for t in list {
            for read_only in [false, true] {
                let text = render(d.as_ref(), t.id, &filled(&t), read_only)
                    .unwrap_or_else(|e| panic!("{} {}: {e}", info.id, t.id));
                commands::validate(d.as_ref(), &text)
                    .unwrap_or_else(|e| panic!("{} {}: {e}\n{text}", info.id, t.id));
                let units = text::units(d.as_ref(), &text).unwrap();
                assert!(!units.is_empty(), "{} {}", info.id, t.id);
                if read_only && info.language == Language::Sql {
                    for u in &units {
                        assert_eq!(
                            text::read_only_refusal(d.as_ref(), &u.text),
                            None,
                            "{} {}: {}",
                            info.id,
                            t.id,
                            u.text
                        );
                    }
                }
            }
            seen += 1;
        }
    }
    assert!(seen > 40, "{seen}");
}

/// The engines the brief names each have their templates.
#[test]
fn the_main_engines_have_their_templates() {
    let ids = |id: &str| -> Vec<&'static str> {
        for_driver(dbine_drivers::find(id).unwrap().info())
            .iter()
            .map(|t| t.id)
            .collect()
    };
    let duck = ids("duckdb");
    for t in [
        "duckdb_quack",
        "duckdb_postgres",
        "duckdb_mysql",
        "duckdb_sqlite",
        "duckdb_extension",
        "duckdb_s3",
    ] {
        assert!(duck.contains(&t), "{t}");
    }
    let pg = ids("postgres");
    for t in [
        "pg_search_path",
        "pg_statement_timeout",
        "pg_role",
        "pg_time_zone",
    ] {
        assert!(pg.contains(&t), "{t}");
    }
    assert!(ids("oracle").contains(&"oracle_schema"));
    assert!(ids("sqlserver").contains(&"use_database"));
    assert!(ids("mysql").contains(&"mysql_sql_mode"));
    assert!(ids("redis").contains(&"redis_select"));
    assert!(ids("mongodb").contains(&"mongo_use"));
    assert!(ids("athena").is_empty());
}

#[test]
fn the_quack_template_attaches_and_lands_on_the_remote() {
    let d = dbine_drivers::find("duckdb").unwrap();
    let mut inputs = BTreeMap::new();
    inputs.insert("server".to_string(), "localhost:9494".to_string());
    inputs.insert("alias".to_string(), "remote".to_string());
    inputs.insert("token".to_string(), "QUACK_TOKEN".to_string());
    inputs.insert("use".to_string(), "true".to_string());
    let rw = render(d.as_ref(), "duckdb_quack", &inputs, false).unwrap();
    assert_eq!(
        rw,
        "INSTALL quack;\nLOAD quack;\nATTACH IF NOT EXISTS 'quack:localhost:9494' AS remote (TOKEN ${QUACK_TOKEN});\nUSE remote;\n"
    );
    let ro = render(d.as_ref(), "duckdb_quack", &inputs, true).unwrap();
    assert!(ro.contains("(TOKEN ${QUACK_TOKEN}, READ_ONLY)"), "{ro}");
    inputs.insert("use".to_string(), "false".to_string());
    let stay = render(d.as_ref(), "duckdb_quack", &inputs, false).unwrap();
    assert!(!stay.contains("USE"), "{stay}");
}

#[test]
fn form_inputs_cannot_add_statements() {
    let pg = dbine_drivers::find("postgres").unwrap();
    let mut inputs = BTreeMap::new();
    inputs.insert("zone".to_string(), "UTC'; DROP TABLE t; --".to_string());
    let text = render(pg.as_ref(), "pg_time_zone", &inputs, false).unwrap();
    assert_eq!(text::units(pg.as_ref(), &text).unwrap().len(), 1, "{text}");
    let d = text::dialect(pg.as_ref());
    assert!(
        first_write_for(&text, &d).is_none_or(|w| w == "SET"),
        "{text}"
    );

    for (id, key, bad) in [
        ("pg_role", "role", "x; DROP TABLE t"),
        ("pg_role", "role", "x--"),
        ("pg_search_path", "schemas", "a, b; DROP TABLE t"),
        ("pg_statement_timeout", "ms", "1; DROP TABLE t"),
        ("pg_statement_timeout", "ms", "-1"),
    ] {
        let mut inputs = BTreeMap::new();
        inputs.insert(key.to_string(), bad.to_string());
        assert!(
            render(pg.as_ref(), id, &inputs, false).is_err(),
            "{id} {bad}"
        );
    }
    let duck = dbine_drivers::find("duckdb").unwrap();
    let mut inputs = BTreeMap::new();
    inputs.insert("token".to_string(), "x} ; DROP".to_string());
    assert!(render(duck.as_ref(), "duckdb_quack", &inputs, false).is_err());
    inputs.insert("token".to_string(), "T".to_string());
    inputs.insert(
        "server".to_string(),
        "h:1' AS x; DROP TABLE t; --".to_string(),
    );
    let text = render(duck.as_ref(), "duckdb_quack", &inputs, false).unwrap();
    assert_eq!(
        text::units(duck.as_ref(), &text).unwrap().len(),
        4,
        "{text}"
    );
}

#[test]
fn an_unknown_or_foreign_template_is_refused() {
    let pg = dbine_drivers::find("postgres").unwrap();
    assert!(render(pg.as_ref(), "duckdb_quack", &BTreeMap::new(), false).is_err());
    assert!(render(pg.as_ref(), "nope", &BTreeMap::new(), false).is_err());
    // A required input left empty says which.
    let e = render(pg.as_ref(), "pg_role", &BTreeMap::new(), false).unwrap_err();
    assert!(e.contains("role"), "{e}");
}
