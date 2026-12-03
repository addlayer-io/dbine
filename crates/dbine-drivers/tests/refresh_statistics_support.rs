//! The plan's "Actualizar estadísticas…" shows where the engine can refresh
//! the optimizer's statistics of a table (`Driver::supports_refresh_statistics`).
//! Every engine with execution plans that can't is listed, with its reason,
//! in docs/engine-support.md.

#[test]
fn engines_with_plans_but_no_statistics_refresh_are_documented() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap();
    let section = doc
        .split("### Engines without refreshing statistics from the plan")
        .nth(1)
        .expect("section in engine-support.md");
    let section = section.split("\n## ").next().unwrap_or(section);
    let section = section.split("\n### ").next().unwrap_or(section);
    // Names wrap across lines in the doc.
    let section = section.split_whitespace().collect::<Vec<_>>().join(" ");
    let missing: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| {
            d.supports_explain()
                && !d.supports_refresh_statistics()
                && !section.contains(d.info().name)
        })
        .map(|d| d.info().name)
        .collect();
    assert!(
        missing.is_empty(),
        "has plans, can't refresh statistics, and isn't in the doc: {missing:?}"
    );
}

#[test]
fn engines_that_refresh_statistics_write_a_statement() {
    for d in dbine_drivers::all()
        .iter()
        .filter(|d| d.supports_refresh_statistics())
    {
        let s = d
            .refresh_statistics_script(&["ventas.clientes".to_string()])
            .unwrap_or_else(|e| panic!("{}: {e}", d.info().name));
        assert!(
            s.statements.iter().any(|x| !x.trim().is_empty()),
            "{}: no statement for a plain table",
            d.info().name
        );
    }
}
