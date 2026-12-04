//! "Buscar en la base" › Datos finds a value in the data of every table. The
//! engines the generic SQL statement serves (`value_search::sql::supports`)
//! need nothing of their own; every other engine searches its data its own
//! way (`Session::search_values`), through the grid's server-side filters
//! (`value_search::by_filter`), or not at all. docs/engine-support.md names
//! each of those engines, with how it searches or why it can't.

use dbine_driver::value_search::sql;

#[test]
fn every_engine_off_the_generic_sql_path_is_documented() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap();
    let section = doc
        .split("## Find a value in the data")
        .nth(1)
        .expect("section in engine-support.md");
    let section = section.split("\n## ").next().unwrap_or(section);
    // Names wrap across lines in the doc.
    let section = section.split_whitespace().collect::<Vec<_>>().join(" ");
    let missing: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| !sql::supports(d.info()) && !section.contains(d.info().name))
        .map(|d| d.info().name)
        .collect();
    assert!(
        missing.is_empty(),
        "off the generic SQL path and not in the doc: {missing:?}"
    );
}
