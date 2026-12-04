//! Editing a foreign-key cell lists the referenced table's rows
//! (`Session::lookup_rows`) on every engine that reports foreign keys
//! (`Capabilities::foreign_keys`) and edits cells. An engine that reports
//! foreign keys but generates no update code has no cell editor to offer
//! the list in, and is listed in docs/engine-support.md with the reason.

use dbine_driver::{Error, ObjectRef};

#[test]
fn engines_with_foreign_keys_but_no_cell_editing_are_documented() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap();
    let section = doc
        .split("## Foreign-key lookup and enum values")
        .nth(1)
        .expect("section in engine-support.md");
    let section = section.split("\n## ").next().unwrap_or(section);
    // Names wrap across lines in the doc.
    let section = section.split_whitespace().collect::<Vec<_>>().join(" ");
    let table = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: "t".into(),
    };
    let missing: Vec<&str> = dbine_drivers::all()
        .iter()
        .filter(|d| d.capabilities().foreign_keys)
        .filter(|d| matches!(d.update_script(&table, &[]), Err(Error::Unsupported(_))))
        .filter(|d| !section.contains(d.info().name))
        .map(|d| d.info().name)
        .collect();
    assert!(
        missing.is_empty(),
        "reports foreign keys, edits no cells, not documented: {missing:?}"
    );
}
