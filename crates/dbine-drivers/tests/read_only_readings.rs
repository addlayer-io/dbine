//! The read-only check against every SQL and CQL driver's own reading of a
//! script. `read_only::first_write_for` with the driver's dialect is what
//! every caller that knows the driver runs; `read_only::first_write` is the
//! fallback for an unknown engine. Whenever a driver's splitter cuts a
//! write out of a text, the check must refuse the text. The texts hide a
//! write behind a quote, an escape or a comment that only some engines read
//! that way. An extra refusal is fine; a missed write is not.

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
    ]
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
    assert!(missed.is_empty(), "missed writes:\n{}", missed.join("\n"));
}

/// The texts above, each a write for at least one engine.
#[test]
fn each_payload_is_a_write_somewhere() {
    for p in payloads() {
        assert!(
            sql_drivers().any(|d| unit_write(d.as_ref(), &p).is_some()
                || first_write_in(&p, &d.script_dialect()).is_some()),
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
    let mut missed = Vec::new();
    for _ in 0..20_000 {
        let n = 3 + (next() % 10) as usize;
        let mut text = String::from("SELECT 1 ");
        for _ in 0..n {
            text.push_str(PARTS[(next() % PARTS.len() as u64) as usize]);
        }
        for d in &drivers {
            // The writes the texts are built with; a unit led by another
            // word (`b'…'`, `E'…'`, `GO`) is a syntax error, not a write.
            if let Some(w) = unit_write(d.as_ref(), &text).filter(|w| w == "DELETE" || w == "DROP")
            {
                if first_write_for(&text, &d.script_dialect()).is_none() && missed.len() < 40 {
                    missed.push(format!("{}: {w} in {text:?}", d.info().id));
                }
            }
        }
    }
    assert!(missed.is_empty(), "missed writes:\n{}", missed.join("\n"));
}
