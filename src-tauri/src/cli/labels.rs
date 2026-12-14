//! Texts the command line takes from the UI's locale files (a document's
//! labels), in the UI language: the same words the app's dialog sends.

use std::collections::BTreeMap;

/// A section of a locale file.
pub(crate) enum Section {
    /// `dbDocs.json` › `doc`: the data dictionary's labels.
    DbDocs,
    /// `compare.json` › `report`: the schema comparison report's labels.
    CompareReport,
}

/// `{"<lang>": {"doc": …, "report": …}}`: `dbDocs.json` › `doc` and
/// `compare.json` › `report` of every UI language but Spanish, packed by
/// build.rs (`mod catalogs`) as one zstd frame.
const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/labels.zst"));

/// That section of `web/src/locales/<lang>/<file>.json`, flattened
/// (`kinds.view`). Spanish or an unknown language gives none: the Spanish
/// defaults apply.
pub(crate) fn labels(lang: &str, section: Section) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if lang == "es" {
        return out;
    }
    let key = match section {
        Section::DbDocs => "doc",
        Section::CompareReport => "report",
    };
    let Some(all) = zstd::decode_all(PACKED)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    else {
        return out;
    };
    crate::dbdocs::flatten(&all[lang][key], "", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every UI language but Spanish (whose defaults are the labels) has
    /// both sections, exactly as its locale files say.
    #[test]
    fn labels_round_trip_every_ui_language() {
        let list: serde_json::Value =
            serde_json::from_str(include_str!("../../../scripts/i18n/languages.json")).unwrap();
        // Only each language's dbDocs.json and compare.json are read (both
        // in scripts/ci/changes.py's RUST paths).
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("web/src/locales");
        for lang in list["languages"].as_array().unwrap() {
            let lang = lang["code"].as_str().unwrap();
            if lang == "es" {
                continue;
            }
            for (file, section, key) in [
                ("dbDocs.json", Section::DbDocs, "doc"),
                ("compare.json", Section::CompareReport, "report"),
            ] {
                let text = std::fs::read_to_string(dir.join(lang).join(file)).unwrap();
                let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                let mut want = BTreeMap::new();
                crate::dbdocs::flatten(&v[key], "", &mut want);
                assert!(want.contains_key("title"), "{lang} {file}");
                assert_eq!(labels(lang, section), want, "{lang} {file}");
            }
        }
    }

    #[test]
    fn compare_labels_in_english() {
        let en: serde_json::Value =
            serde_json::from_str(include_str!("../../../web/src/locales/en/compare.json")).unwrap();
        assert_eq!(
            labels("en", Section::CompareReport)["title"],
            en["report"]["title"].as_str().unwrap()
        );
        assert!(labels("es", Section::CompareReport).is_empty());
    }

    #[test]
    fn docs_labels_in_english() {
        assert_eq!(labels("en", Section::DbDocs)["title"], "Data dictionary");
        assert!(labels("es", Section::DbDocs).is_empty());
        assert!(labels("xx", Section::DbDocs).is_empty());
    }
}
