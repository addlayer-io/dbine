fn main() {
    catalogs::emit();
    tauri_build::build()
}

/// The translation catalogs the binary carries, packed once at build time
/// instead of embedded raw (`include_str!` of every language's file was
/// ~42 MB of the binary).
///
/// - `backend.zst` and `backend-<lang>.zst`: the backend messages
///   (`web/src/locales/<lang>/backend.json`, read by src/tasks/i18n.rs and
///   served to the UI). One table of the Spanish messages, sorted, and per
///   language one list of translations in that order. The messages are
///   written once, not once per language; each part is its own zstd frame,
///   so a language is decoded only when it's used.
/// - `labels.zst`: the sections of the UI's locale files the command line
///   uses (`dbDocs.json` › `doc`, `compare.json` › `report`, see
///   src/cli/labels.rs).
/// - `catalogs.rs`: the languages and the `include_bytes!` of the backend
///   parts (src/cli/labels.rs includes `labels.zst` itself).
mod catalogs {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    /// zstd's strongest level before `--ultra`: the frames are written once
    /// per build and read at most once per language and run.
    const LEVEL: i32 = 19;

    /// The source language: its messages are the keys, it has no catalog.
    const SOURCE: &str = "es";

    // How a translation is written in a language's list: the text and a NUL.
    // No text in the catalogs has a NUL, U+0001 or U+0002 (checked below),
    // so those mark the three cases a text can't say.
    /// The translation is the message itself (a product name, a pattern such
    /// as `Basic {0}` whose values are still translated).
    const SAME: &str = "";
    /// The language has no entry for the message.
    const ABSENT: &str = "\u{1}";
    /// The translation is empty (taken as untranslated, as before).
    const EMPTY: &str = "\u{2}";

    pub fn emit() {
        let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let root = manifest.parent().unwrap();
        let locales = root.join("web/src/locales");
        let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let languages = languages(&root.join("scripts/i18n/languages.json"));

        let translated: Vec<&str> = languages
            .iter()
            .map(String::as_str)
            .filter(|l| *l != SOURCE)
            .collect();
        let catalogs: Vec<BTreeMap<String, String>> = translated
            .iter()
            .map(|l| {
                let path = locales.join(l).join("backend.json");
                serde_json::from_value(read_json(&path))
                    .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            })
            .collect();
        let keys: BTreeSet<&String> = catalogs.iter().flat_map(|c| c.keys()).collect();
        for (lang, cat) in translated.iter().zip(&catalogs) {
            for (k, v) in cat {
                for s in [k, v] {
                    assert!(
                        !s.contains(['\0', '\u{1}', '\u{2}']),
                        "{lang}/backend.json: a control character in {k:?}"
                    );
                }
            }
        }

        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        let mut table = String::new();
        for k in &keys {
            table.push_str(k);
            table.push('\0');
        }
        parts.push(("backend.zst".into(), table.into_bytes()));
        for (lang, cat) in translated.iter().zip(&catalogs) {
            let mut list = String::new();
            for k in &keys {
                list.push_str(match cat.get(*k) {
                    None => ABSENT,
                    Some(v) if v == *k => SAME,
                    Some(v) if v.is_empty() => EMPTY,
                    Some(v) => v,
                });
                list.push('\0');
            }
            parts.push((format!("backend-{lang}.zst"), list.into_bytes()));
        }

        let mut labels = serde_json::Map::new();
        for lang in &translated {
            let docs = read_json(&locales.join(lang).join("dbDocs.json"));
            let compare = read_json(&locales.join(lang).join("compare.json"));
            labels.insert(
                (*lang).to_string(),
                serde_json::json!({ "doc": docs["doc"], "report": compare["report"] }),
            );
        }
        parts.push(("labels.zst".into(), serde_json::to_vec(&labels).unwrap()));

        // In parallel: level 19 takes seconds per part, and more in a build
        // script, which is compiled without optimizations.
        std::thread::scope(|s| {
            for (name, data) in &parts {
                let path = out.join(name);
                s.spawn(move || {
                    let packed = zstd::bulk::compress(data, LEVEL).unwrap();
                    std::fs::write(&path, packed).unwrap();
                });
            }
        });

        let include =
            |name: &str| format!("include_bytes!({:?})", out.join(name).display().to_string());
        let mut rs = String::from("// Generated by build.rs (mod catalogs).\n");
        rs.push_str(&format!(
            "/// The languages with a backend catalog, as in scripts/i18n/languages.json.\n\
             pub(crate) const LANGUAGES: [&str; {n}] = {translated:?};\n\
             /// The Spanish messages, sorted, each followed by a NUL.\n\
             pub(crate) const KEYS: &[u8] = {keys};\n\
             /// Per language (same order), the translations in the messages' order.\n\
             pub(crate) const VALUES: [&[u8]; {n}] = [\n",
            n = translated.len(),
            keys = include("backend.zst"),
        ));
        for lang in &translated {
            rs.push_str(&format!(
                "    {},\n",
                include(&format!("backend-{lang}.zst"))
            ));
        }
        rs.push_str("];\n");
        std::fs::write(out.join("catalogs.rs"), rs).unwrap();
    }

    fn languages(path: &Path) -> Vec<String> {
        let list = read_json(path);
        list["languages"]
            .as_array()
            .expect("scripts/i18n/languages.json: languages")
            .iter()
            .map(|l| l["code"].as_str().expect("a language's code").to_string())
            .collect()
    }

    fn read_json(path: &Path) -> serde_json::Value {
        println!("cargo:rerun-if-changed={}", path.display());
        let text =
            std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
}
