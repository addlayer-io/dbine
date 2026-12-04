//! The engine-blind read-only check (`read_only::first_write`, what DBine
//! Enterprise's Bastion and the MCP pre-check run) against every SQL and CQL
//! driver's own reading of a script: whenever a driver's splitter (or its
//! dialect) finds a write in a text, the check must find one too. The texts
//! hide a write behind a quote, an escape or a comment that only some
//! engines read that way. An extra refusal is fine; a missed write is not.

use dbine_driver::read_only::{first_write, first_write_for, first_write_in};
use dbine_driver::{Language, StatementKind};

const WRITE: &str = "DELETE FROM t WHERE TRUE";

fn payloads() -> Vec<String> {
    let w = WRITE;
    let cosmos = "DELETE FROM \"c\" WHERE {\"id\": \"1\"}";
    vec![
        // Backslash escapes in '…', "…" and `…`.
        format!("SELECT 'a\\''; {w}; -- '"),
        format!("SELECT \"a\\\"\"; {w}; -- \""),
        format!("SELECT 1 AS `a\\``; {w}; -- `"),
        format!("SELECT VALUE 'a\\'' FROM c; {cosmos} -- '"),
        format!("SELECT * FROM c WHERE c.a = \"a\\\"\"; {cosmos} -- \""),
        format!("SELECT '\\\\'; {w}; -- '"),
        format!("SELECT E'a\\''; {w}; -- '"),
        // Doubled quotes.
        format!("SELECT 'a''; {w}; --'"),
        format!("SELECT 1 AS `a``; {w}; --`"),
        // Dollar quotes.
        format!("SELECT $$'$$; {w}; -- '"),
        format!("SELECT $a$'$a$; {w}; -- '"),
        format!("SELECT $$\"$$; {w}; -- \""),
        format!("SELECT $$`$$; {w}; -- `"),
        // Line comments: `#`, `//`, `--` with and without a space.
        format!("SELECT 1 # '\n; {w}; -- '"),
        format!("SELECT 1 # \"\n; {w}; -- \""),
        format!("SELECT 1 // '\n; {w}; -- '"),
        format!("SELECT 1--1; {w}"),
        format!("SELECT 1 --'\n; {w}; -- '"),
        // Block comments, nested or not.
        format!("SELECT 1 /* /* */ '; */ ; {w}; -- '"),
        format!("SELECT 1 /* ' */ ; {w}; -- '"),
        format!("SELECT '/*'; {w}; -- */"),
        // Brackets and q-quotes.
        format!("SELECT [a']; {w}; --']"),
        format!("SELECT q'[']' FROM dual; {w}; -- ']'"),
        // Line breaks.
        format!("SELECT 'a\n'; {w}; -- '"),
        format!("SELECT 1\nGO\n{w}"),
    ]
}

/// A write the driver itself reads in `text`: one of the units its splitter
/// cuts (read with its dialect), or the text read whole with its dialect.
fn driver_write(d: &dyn dbine_driver::Driver, text: &str) -> Option<String> {
    let dialect = d.script_dialect();
    d.split_script(text)
        .iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
        .find_map(|u| first_write_in(&u.text, &dialect))
        .or_else(|| first_write_in(text, &dialect))
}

#[test]
fn every_write_a_driver_reads_is_refused_by_the_engine_blind_check() {
    let mut missed = Vec::new();
    for d in dbine_drivers::all() {
        if !matches!(d.info().language, Language::Sql | Language::Cql) {
            continue;
        }
        for p in payloads() {
            let Some(w) = driver_write(d.as_ref(), &p) else {
                continue;
            };
            if first_write(&p).is_none() {
                missed.push(format!("{} reads {w} in {p:?}", d.info().id));
            }
            assert!(
                first_write_for(&p, &d.script_dialect()).is_some(),
                "{}: {p:?}",
                d.info().id
            );
        }
    }
    assert!(missed.is_empty(), "missed writes:\n{}", missed.join("\n"));
}

/// The texts above, each a write for at least one engine.
#[test]
fn each_payload_is_a_write_somewhere() {
    for p in payloads() {
        assert!(
            dbine_drivers::all()
                .iter()
                .any(|d| driver_write(d.as_ref(), &p).is_some()),
            "{p:?}"
        );
    }
}
