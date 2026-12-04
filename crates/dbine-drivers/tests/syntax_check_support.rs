//! The syntax check (docs/code-quality.md#syntax-errors): every SQL engine
//! is in docs/engine-support.md § "Syntax check", once for the local parser
//! (underlined while typing, or why not) and once for "Check syntax"
//! (what its server does, or why it has none).

/// The text of engine-support.md under `## Syntax check`, up to the next
/// `## ` heading, whitespace joined (names wrap across lines in the doc);
/// with `sub`, only the `### ` subsections whose title starts with it.
fn section(sub: Option<&str>) -> String {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap();
    let section = doc
        .split("\n## Syntax check\n")
        .nth(1)
        .expect("section \"## Syntax check\" in engine-support.md");
    let section = section.split("\n## ").next().unwrap_or(section);
    let text = match sub {
        None => section.to_string(),
        Some(sub) => section
            .split("\n### ")
            .skip(1)
            .filter(|s| s.starts_with(sub))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The SQL engines whose name isn't in `text`.
fn missing(text: &str) -> Vec<&'static str> {
    dbine_drivers::all()
        .iter()
        .filter(|d| d.info().language == dbine_driver::Language::Sql)
        .map(|d| d.info().name)
        .filter(|name| !text.contains(name))
        .collect()
}

#[test]
fn sql_engines_are_in_the_syntax_check_section() {
    let missing_anywhere = missing(&section(None));
    assert!(
        missing_anywhere.is_empty(),
        "SQL engine not in the syntax check section: {missing_anywhere:?}"
    );
    // Each half: underlined while typing or not; checked on the server or not.
    let local = missing(&section(Some("Underlined while typing")))
        .into_iter()
        .filter(|n| !section(Some("Not underlined while typing")).contains(n))
        .collect::<Vec<_>>();
    assert!(
        local.is_empty(),
        "SQL engine without its local parser line: {local:?}"
    );
    let server = missing(&section(Some("Check syntax on the server")))
        .into_iter()
        .filter(|n| !section(Some("Without the server check")).contains(n))
        .collect::<Vec<_>>();
    assert!(
        server.is_empty(),
        "SQL engine without its server check line: {server:?}"
    );
}
