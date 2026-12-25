//! The grid's delete preview (docs/delete-preview.md) is offered where the
//! engine enforces the foreign keys it reports
//! (`Capabilities::enforced_foreign_keys`). An engine that reports foreign
//! keys but doesn't enforce them is listed in docs/engine-support.md
//! ("Delete preview") with the reason; those without foreign keys are the
//! jump's list (`fk_jump_support.rs`).

#[test]
fn engines_with_unenforced_foreign_keys_are_documented() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap();
    let section = doc
        .split("## Delete preview")
        .nth(1)
        .expect("section in engine-support.md");
    let section = section.split("\n## ").next().unwrap_or(section);
    let section = section.split_whitespace().collect::<Vec<_>>().join(" ");
    let missing: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| {
            let c = d.capabilities();
            c.foreign_keys && !c.enforced_foreign_keys && !section.contains(d.info().name)
        })
        .map(|d| d.info().name)
        .collect();
    assert!(
        missing.is_empty(),
        "foreign keys not enforced and not in the doc: {missing:?}"
    );
}

#[test]
fn enforced_foreign_keys_are_reported_foreign_keys() {
    let wrong: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| {
            let c = d.capabilities();
            c.enforced_foreign_keys && !c.foreign_keys
        })
        .map(|d| d.info().name)
        .collect();
    assert!(wrong.is_empty(), "enforced but not reported: {wrong:?}");
}

/// Managed MySQL and PostgreSQL products run the engine they're named
/// after, so they enforce its foreign keys: the jump and the delete
/// preview are offered on them as on the engine itself.
#[test]
fn managed_mysql_and_postgres_enforce_foreign_keys() {
    let ids = [
        "aurora-mysql",
        "cloudsql-mysql",
        "aurora_postgres",
        "cloudsql_postgres",
        "alloydb",
        "edb",
        "fujitsu",
        "timescaledb",
        "yugabytedb",
    ];
    let wrong: Vec<&str> = ids
        .into_iter()
        .filter(|id| {
            let d = dbine_drivers::find(id).unwrap_or_else(|| panic!("{id} not built in"));
            let c = d.capabilities();
            !(c.foreign_keys && c.enforced_foreign_keys)
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "managed engines without enforced keys: {wrong:?}"
    );
}
