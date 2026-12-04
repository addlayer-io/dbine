//! The smarter SQL completion (`*` expansion, JOIN conditions from foreign
//! keys, aliases, column lists, signature help) runs in the editor for every
//! SQL and CQL engine; the parts that need the engine (foreign keys and
//! `Session::routine_parameters`) are per engine. docs/engine-support.md
//! says, for each of those engines, where its routine parameters come from
//! or why it has none.

use dbine_driver::Language;

#[test]
fn sql_engines_are_in_the_smarter_completion_section() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap();
    let section = doc
        .split("## Smarter SQL completion")
        .nth(1)
        .expect("section in engine-support.md");
    let section = section.split("\n## ").next().unwrap_or(section);
    // Names wrap across lines in the doc.
    let section = section.split_whitespace().collect::<Vec<_>>().join(" ");
    let missing: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| matches!(d.info().language, Language::Sql | Language::Cql))
        .filter(|d| !section.contains(d.info().name))
        .map(|d| d.info().name)
        .collect();
    assert!(
        missing.is_empty(),
        "SQL engine not in the smarter completion section: {missing:?}"
    );
}
