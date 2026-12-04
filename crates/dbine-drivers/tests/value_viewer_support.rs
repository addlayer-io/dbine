//! The value viewer (docs/query-editor.md#value-viewer) reads a value the
//! grid cut whole on every engine whose sessions implement
//! `Session::cell_value`, and "Load from file…" writes a file's bytes into a
//! binary column where the update code writes a whole `0x…` as those bytes
//! (`Driver::writes_binary_hex`). Every engine is listed in
//! docs/engine-support.md § Value viewer: the ones without either, with the
//! reason.

fn doc() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/engine-support.md"
    ))
    .unwrap()
}

/// The text of `### title` inside `## Value viewer`, up to the next heading,
/// whitespace joined (names wrap across lines in the doc).
fn subsection(doc: &str, title: &str) -> String {
    let section = doc
        .split("\n## Value viewer\n")
        .nth(1)
        .expect("section \"## Value viewer\" in engine-support.md");
    let section = section.split("\n## ").next().unwrap_or(section);
    let sub = section
        .split(&format!("\n### {title}\n"))
        .nth(1)
        .unwrap_or_else(|| panic!("\"### {title}\" in the value viewer section"));
    let sub = sub.split("\n### ").next().unwrap_or(sub);
    sub.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn every_engine_is_in_the_value_viewer_section() {
    let doc = doc();
    let whole = subsection(&doc, "Whole values");
    let not_whole = subsection(&doc, "Engines without whole-value reads");
    let loads = subsection(&doc, "Loading a file into a binary column");
    let no_loads = subsection(&doc, "Engines that don't load binaries yet");
    let mut missing = Vec::new();
    for d in dbine_drivers::all() {
        let name = d.info().name;
        let (list, title) = if d.supports_cell_value() {
            (&whole, "Whole values")
        } else {
            (&not_whole, "Engines without whole-value reads")
        };
        if !list.contains(name) {
            missing.push(format!("{name}: not under {title}"));
        }
        let (list, title) = if d.writes_binary_hex() {
            (&loads, "Loading a file into a binary column")
        } else {
            (&no_loads, "Engines that don't load binaries yet")
        };
        if !list.contains(name) {
            missing.push(format!("{name}: not under {title}"));
        }
    }
    assert!(
        missing.is_empty(),
        "not in the value viewer section:\n{}",
        missing.join("\n")
    );
}
