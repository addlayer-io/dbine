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

/// Review of #310: a name was found as a substring, so "Oracle" counted
/// where only "Oracle NetSuite (SuiteAnalytics Connect)" was listed, and
/// "Ahnlich" inside "Ahnlich AI". A name counts only as a whole word, and
/// not inside a longer engine name (`names`) that contains it.
#[test]
fn names_count_whole() {
    let names = [
        "Oracle",
        "Oracle NetSuite (SuiteAnalytics Connect)",
        "Ahnlich",
        "Ahnlich AI",
        "MySQL",
        "Amazon Aurora MySQL",
        "Neo4j",
    ];
    let list =
        "Oracle NetSuite (SuiteAnalytics Connect) and Ahnlich AI; Amazon Aurora MySQL, Neo4jX";
    for name in ["Oracle", "Ahnlich", "MySQL", "Neo4j"] {
        assert!(!mentions(list, name, &names), "{name}");
    }
    for name in [
        "Oracle NetSuite (SuiteAnalytics Connect)",
        "Ahnlich AI",
        "Amazon Aurora MySQL",
    ] {
        assert!(mentions(list, name, &names), "{name}");
    }
    let list = "| Oracle, Oracle Autonomous Database | Ahnlich, Ahnlich AI | MySQL |";
    for name in ["Oracle", "Ahnlich", "Ahnlich AI", "MySQL"] {
        assert!(mentions(list, name, &names), "{name}");
    }
}

/// `list` names `name` as a whole: bounded by no letter or digit on either
/// side, and not as part of a longer name of `names` at that place.
fn mentions(list: &str, name: &str, names: &[&str]) -> bool {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let longer: Vec<(usize, usize)> = names
        .iter()
        .filter(|m| m.len() > name.len() && m.contains(name))
        .flat_map(|m| list.match_indices(*m).map(move |(i, _)| (i, i + m.len())))
        .collect();
    list.match_indices(name).any(|(i, _)| {
        let end = i + name.len();
        !word(list[..i].chars().next_back())
            && !word(list[end..].chars().next())
            && !longer.iter().any(|&(s, e)| s <= i && end <= e)
    })
}

#[test]
fn every_engine_is_in_the_value_viewer_section() {
    let doc = doc();
    let whole = subsection(&doc, "Whole values");
    let not_whole = subsection(&doc, "Engines without whole-value reads");
    let loads = subsection(&doc, "Loading a file into a binary column");
    let no_loads = subsection(&doc, "Engines that don't load binaries yet");
    let drivers = dbine_drivers::all();
    let names: Vec<&str> = drivers.iter().map(|d| d.info().name).collect();
    let mut missing = Vec::new();
    for d in drivers.iter() {
        let name = d.info().name;
        let (list, title) = if d.supports_cell_value() {
            (&whole, "Whole values")
        } else {
            (&not_whole, "Engines without whole-value reads")
        };
        if !mentions(list, name, &names) {
            missing.push(format!("{name}: not under {title}"));
        }
        let (list, title) = if d.writes_binary_hex() {
            (&loads, "Loading a file into a binary column")
        } else {
            (&no_loads, "Engines that don't load binaries yet")
        };
        if !mentions(list, name, &names) {
            missing.push(format!("{name}: not under {title}"));
        }
    }
    assert!(
        missing.is_empty(),
        "not in the value viewer section:\n{}",
        missing.join("\n")
    );
}
