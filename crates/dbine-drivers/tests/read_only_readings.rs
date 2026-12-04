//! The read-only check against every SQL and CQL driver's own reading of a
//! script. `read_only::first_write_for` with the driver's dialect is what
//! every caller that knows the driver runs; `read_only::first_write` is the
//! fallback for an unknown engine. Whenever a driver's splitter cuts a
//! write out of a text, the check must refuse the text. The texts hide a
//! write behind a quote, an escape or a comment that only some engines read
//! that way. An extra refusal is fine; a missed write is not.

use dbine_driver::read_only::{
    fallback_form, fallback_readings, first_write, first_write_for, first_write_for_driver,
    first_write_in,
};
use dbine_driver::sql::split_script;
use dbine_driver::{Language, ScriptDialect, StatementKind};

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
        // `/*` inside a comment that doesn't nest: the `*/` overlapping it
        // ends the comment (Oracle, BigQuery, DynamoDB, Cassandra, Cosmos DB).
        format!("SELECT 1 FROM dual /* x /*/; {w}"),
        format!("SELECT 1 /* x /*/; {w}; -- */"),
        // Backslash escapes and nested comments, without backtick names
        // (Cosmos DB) or with them (ClickHouse, Timeplus).
        format!("USE 'a\\'' /* /* */ ` */ ; {cosmos} -- ` '"),
        format!("SELECT 'a\\'' /* /* */ ` */ ; {w}; -- ` '"),
        // GoogleSQL's triple-quoted, raw and bytes strings (BigQuery,
        // Spanner).
        format!("SELECT '''it's'''; {w}; -- '"),
        format!("SELECT \"\"\"it\"s\"\"\"; {w}; -- \""),
        format!("SELECT r'a\\'; {w}; -- '"),
        format!("SELECT rb'a\\'; {w}; -- '"),
        format!("SELECT b'''a''' ; {w}; -- '"),
        // MySQL with NO_BACKSLASH_ESCAPES, and with ANSI_QUOTES.
        format!("SELECT 'a\\' --1 ; {w} # '"),
        format!("SELECT \"a\\\"; {w}; -- \""),
    ]
}

/// A write in one of the units `dialect` splits `text` into (what a
/// session splits with in that mode).
fn mode_write(text: &str, dialect: &ScriptDialect) -> Option<String> {
    split_script(text, dialect)
        .iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
        .filter_map(|u| first_write_in(&u.text, dialect))
        .find(|w| dialect.tsql_blocks || w.chars().any(char::is_alphanumeric))
}

/// Every dialect a session of a SQL or CQL driver can read with (runtime
/// modes included), each once, with a driver that has it.
fn mode_variants() -> Vec<(&'static str, ScriptDialect)> {
    let mut out: Vec<(&'static str, ScriptDialect)> = Vec::new();
    for d in sql_drivers() {
        for v in d.script_dialects() {
            if !out.iter().any(|(_, x)| *x == v) {
                out.push((d.info().id, v));
            }
        }
    }
    out
}

/// The engine-blind fallback (`first_write`, what Bastion runs today) reads
/// with every dialect any driver's session can read with, runtime modes
/// included (PostgreSQL's `standard_conforming_strings`, MySQL's
/// `NO_BACKSLASH_ESCAPES` and `ANSI_QUOTES`…), in its own form
/// (`fallback_form`): a text one of them splits into a write can't pass.
#[test]
fn the_fallback_reads_with_every_drivers_dialects() {
    let mut missing: Vec<String> = Vec::new();
    for (id, v) in mode_variants() {
        let f = fallback_form(v);
        if !fallback_readings().contains(&f) {
            missing.push(format!("{id}: {f:?}"));
        }
    }
    assert!(
        missing.is_empty(),
        "not in the fallback's readings:\n{}",
        missing.join("\n")
    );
}

/// A write in one of the units the driver's own splitter cuts `text` into,
/// each read with its dialect. A unit that starts with no word at all (a
/// stray quote or bracket) is a syntax error for the server, not a write,
/// except in T-SQL, where `[p]` or `"p"` alone runs a procedure.
fn unit_write(d: &dyn dbine_driver::Driver, text: &str) -> Option<String> {
    let dialect = d.script_dialect();
    d.split_script(text)
        .iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
        .filter_map(|u| first_write_in(&u.text, &dialect))
        .find(|w| dialect.tsql_blocks || w.chars().any(char::is_alphanumeric))
}

fn sql_drivers() -> impl Iterator<Item = &'static std::sync::Arc<dyn dbine_driver::Driver>> {
    dbine_drivers::all()
        .iter()
        .filter(|d| matches!(d.info().language, Language::Sql | Language::Cql))
}

/// Every write a driver's own splitter cuts out of a hostile text is
/// refused by the check with that driver's dialect, and by the
/// engine-blind fallback.
#[test]
fn every_write_a_drivers_splitter_cuts_out_is_refused() {
    let mut missed = Vec::new();
    for d in sql_drivers() {
        let dialect = d.script_dialect();
        for p in payloads() {
            let Some(w) = unit_write(d.as_ref(), &p) else {
                continue;
            };
            if first_write_for(&p, &dialect).is_none() {
                missed.push(format!("{}: {w} in {p:?} (its dialect)", d.info().id));
            }
            if first_write(&p).is_none() {
                missed.push(format!("{}: {w} in {p:?} (the fallback)", d.info().id));
            }
        }
    }
    for (id, v) in mode_variants() {
        for p in payloads() {
            let Some(w) = mode_write(&p, &v) else {
                continue;
            };
            if first_write_for(&p, &v).is_none() {
                missed.push(format!("{id} (a mode): {w} in {p:?}"));
            }
            if first_write(&p).is_none() {
                missed.push(format!("{id} (a mode): {w} in {p:?} (the fallback)"));
            }
        }
    }
    assert!(missed.is_empty(), "missed writes:\n{}", missed.join("\n"));
}

/// Without a session to say its mode (`first_write_for_driver`), every mode
/// of the driver is read: a write any of them splits out is refused.
#[test]
fn without_a_session_every_mode_of_the_driver_is_read() {
    let mut missed = Vec::new();
    for d in sql_drivers() {
        for v in d.script_dialects() {
            for p in payloads() {
                let Some(w) = mode_write(&p, &v) else {
                    continue;
                };
                if first_write_for_driver(d.as_ref(), &p).is_none() {
                    missed.push(format!("{}: {w} in {p:?}", d.info().id));
                }
            }
        }
    }
    assert!(missed.is_empty(), "missed writes:\n{}", missed.join("\n"));
    // PostgreSQL with standard_conforming_strings off, MySQL with
    // NO_BACKSLASH_ESCAPES: a write only that mode sees.
    let pg = dbine_drivers::find("postgres").unwrap();
    let hidden = "SELECT '\\''; DELETE FROM t; -- '";
    assert_eq!(first_write_for(hidden, &pg.script_dialect()), None);
    assert_eq!(
        first_write_for_driver(pg.as_ref(), hidden).as_deref(),
        Some("DELETE")
    );
    let my = dbine_drivers::find("mysql").unwrap();
    let hidden = "SELECT 'a\\' ; DELETE FROM t; # '";
    assert_eq!(first_write_for(hidden, &my.script_dialect()), None);
    assert_eq!(
        first_write_for_driver(my.as_ref(), hidden).as_deref(),
        Some("DELETE")
    );
}

/// The texts above, each a write for at least one engine or mode.
#[test]
fn each_payload_is_a_write_somewhere() {
    let modes = mode_variants();
    for p in payloads() {
        assert!(
            sql_drivers().any(|d| unit_write(d.as_ref(), &p).is_some())
                || modes.iter().any(|(_, v)| mode_write(&p, v).is_some()),
            "{p:?}"
        );
    }
}

/// Texts built at random (a fixed seed) from quotes, escapes, comment
/// marks, `;` and writes: whenever a driver's splitter cuts a write unit
/// out of one, the check with that driver's dialect refuses it. This keeps
/// every driver's `script_dialect` in step with its splitter.
#[test]
fn random_texts_never_hide_a_split_out_write() {
    const PARTS: &[&str] = &[
        "'",
        "\"",
        "`",
        "\\",
        "''",
        "\\'",
        "\\\"",
        "\\`",
        "'''",
        "\"\"\"",
        "/*",
        "*/",
        "/*/",
        "--",
        "-- ",
        "#",
        "//",
        "$$",
        "$a$",
        "q'[",
        "]'",
        "[",
        "]",
        "{",
        "}",
        "(",
        ")",
        ";",
        ";",
        "\n",
        "\r\n",
        " ",
        "x",
        "r'",
        "b'",
        "E'",
        "N'",
        "SELECT 1",
        "GO\n",
        "$b$",
        "\n/\n",
        "\n-- container: c\n",
        "\nDELIMITER //\n",
        "\nDELIMITER ;\n",
        "\nSET TERM ^ ;\n",
        "^",
        "\n--#SET TERMINATOR @\n",
        "@",
        "\n\\x\n",
        "DELETE FROM t WHERE 1=1",
        "DROP TABLE t",
    ];
    // The seed is fixed; another can be tried with DBINE_READINGS_SEED.
    let mut seed: u64 = std::env::var("DBINE_READINGS_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed_0fd8_1e00_0001);
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let drivers: Vec<_> = sql_drivers().collect();
    let modes = mode_variants();
    // The writes the texts are built with; a unit led by another word
    // (`b'…'`, `E'…'`, `GO`) is a syntax error, not a write.
    let built = |w: &String| w == "DELETE" || w == "DROP";
    let mut missed = Vec::new();
    for _ in 0..20_000 {
        let n = 3 + (next() % 10) as usize;
        let mut text = String::from("SELECT 1 ");
        for _ in 0..n {
            text.push_str(PARTS[(next() % PARTS.len() as u64) as usize]);
        }
        let mut miss = |what: String| {
            if missed.len() < 40 {
                missed.push(what);
            }
        };
        for d in &drivers {
            if let Some(w) = unit_write(d.as_ref(), &text).filter(built) {
                if first_write_for(&text, &d.script_dialect()).is_none() {
                    miss(format!("{}: {w} in {text:?}", d.info().id));
                }
                if first_write(&text).is_none() {
                    miss(format!("{} (fallback): {w} in {text:?}", d.info().id));
                }
            }
        }
        // Each mode a session can read with, split as it splits then.
        for (id, v) in &modes {
            if let Some(w) = mode_write(&text, v).filter(built) {
                if first_write_for(&text, v).is_none() {
                    miss(format!("{id} (a mode): {w} in {text:?}"));
                }
                if first_write(&text).is_none() {
                    miss(format!("{id} (a mode, fallback): {w} in {text:?}"));
                }
            }
        }
    }
    assert!(missed.is_empty(), "missed writes:\n{}", missed.join("\n"));
}
