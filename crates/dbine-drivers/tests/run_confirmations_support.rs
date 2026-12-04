//! The editor's run confirmations (docs/script-execution.md#confirmations):
//! DROP and TRUNCATE ask on SQL and CQL engines; every other engine is
//! listed, with its reason, in docs/engine-support.md.

fn section(title: &str) -> String {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap();
    let section = doc
        .split(title)
        .nth(1)
        .unwrap_or_else(|| panic!("section {title:?} in engine-support.md"));
    let section = section.split("\n## ").next().unwrap_or(section);
    let section = section.split("\n### ").next().unwrap_or(section);
    // Names wrap across lines in the doc.
    section.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn engines_without_the_drop_check_are_documented() {
    use dbine_driver::Language;
    let section = section("### Engines where DROP and TRUNCATE don't ask");
    let missing: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| {
            !matches!(d.info().language, Language::Sql | Language::Cql)
                && !section.contains(d.info().name)
        })
        .map(|d| d.info().name)
        .collect();
    assert!(
        missing.is_empty(),
        "not SQL or CQL, and not in the doc: {missing:?}"
    );
}

#[test]
fn engines_outside_sql_say_what_runs_without_asking() {
    use dbine_driver::Language;
    let section = section("### Production confirmation by engine");
    let missing: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| d.info().language != Language::Sql && !section.contains(d.info().name))
        .map(|d| d.info().name)
        .collect();
    assert!(
        missing.is_empty(),
        "not SQL, and what runs unasked on production isn't in the doc: {missing:?}"
    );
}
