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

/// `dbDocs.json` of every UI language, as in scripts/i18n/languages.json.
const DB_DOCS: [(&str, &str); 13] = [
    (
        "es",
        include_str!("../../../web/src/locales/es/dbDocs.json"),
    ),
    (
        "en",
        include_str!("../../../web/src/locales/en/dbDocs.json"),
    ),
    (
        "pt",
        include_str!("../../../web/src/locales/pt/dbDocs.json"),
    ),
    (
        "fr",
        include_str!("../../../web/src/locales/fr/dbDocs.json"),
    ),
    (
        "it",
        include_str!("../../../web/src/locales/it/dbDocs.json"),
    ),
    (
        "de",
        include_str!("../../../web/src/locales/de/dbDocs.json"),
    ),
    (
        "ru",
        include_str!("../../../web/src/locales/ru/dbDocs.json"),
    ),
    (
        "zh",
        include_str!("../../../web/src/locales/zh/dbDocs.json"),
    ),
    (
        "ja",
        include_str!("../../../web/src/locales/ja/dbDocs.json"),
    ),
    (
        "ko",
        include_str!("../../../web/src/locales/ko/dbDocs.json"),
    ),
    (
        "uk",
        include_str!("../../../web/src/locales/uk/dbDocs.json"),
    ),
    (
        "pl",
        include_str!("../../../web/src/locales/pl/dbDocs.json"),
    ),
    (
        "id",
        include_str!("../../../web/src/locales/id/dbDocs.json"),
    ),
];

/// `compare.json` of every UI language.
const COMPARE: [(&str, &str); 13] = [
    (
        "es",
        include_str!("../../../web/src/locales/es/compare.json"),
    ),
    (
        "en",
        include_str!("../../../web/src/locales/en/compare.json"),
    ),
    (
        "pt",
        include_str!("../../../web/src/locales/pt/compare.json"),
    ),
    (
        "fr",
        include_str!("../../../web/src/locales/fr/compare.json"),
    ),
    (
        "it",
        include_str!("../../../web/src/locales/it/compare.json"),
    ),
    (
        "de",
        include_str!("../../../web/src/locales/de/compare.json"),
    ),
    (
        "ru",
        include_str!("../../../web/src/locales/ru/compare.json"),
    ),
    (
        "zh",
        include_str!("../../../web/src/locales/zh/compare.json"),
    ),
    (
        "ja",
        include_str!("../../../web/src/locales/ja/compare.json"),
    ),
    (
        "ko",
        include_str!("../../../web/src/locales/ko/compare.json"),
    ),
    (
        "uk",
        include_str!("../../../web/src/locales/uk/compare.json"),
    ),
    (
        "pl",
        include_str!("../../../web/src/locales/pl/compare.json"),
    ),
    (
        "id",
        include_str!("../../../web/src/locales/id/compare.json"),
    ),
];

/// That section of `web/src/locales/<lang>/<file>.json`, flattened
/// (`kinds.view`). Spanish or an unknown language gives none: the Spanish
/// defaults apply.
pub(crate) fn labels(lang: &str, section: Section) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if lang == "es" {
        return out;
    }
    let (files, key) = match section {
        Section::DbDocs => (&DB_DOCS, "doc"),
        Section::CompareReport => (&COMPARE, "report"),
    };
    let Some((_, text)) = files.iter().find(|(code, _)| *code == lang) else {
        return out;
    };
    let all: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    crate::dbdocs::flatten(&all[key], "", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_cover_every_ui_language() {
        let list: serde_json::Value =
            serde_json::from_str(include_str!("../../../scripts/i18n/languages.json")).unwrap();
        let mut want: Vec<&str> = list["languages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["code"].as_str().unwrap())
            .collect();
        want.sort_unstable();
        for (files, section) in [(&DB_DOCS, "doc"), (&COMPARE, "report")] {
            let mut have: Vec<&str> = files.iter().map(|(c, _)| *c).collect();
            have.sort_unstable();
            assert_eq!(have, want, "{section}");
            for (code, text) in files {
                let v: serde_json::Value = serde_json::from_str(text).unwrap();
                assert!(v[section]["title"].is_string(), "{code} {section}");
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
