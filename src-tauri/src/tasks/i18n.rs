//! Backend messages in the UI language, for what a task sends out of DBine
//! (a message's `{results}` and `{alerts}`), which runs with DBine closed and
//! so can't go through the UI's translation (web/src/i18n/backend.ts).
//!
//! Same catalogs and rules as the UI: `web/src/locales/<lang>/backend.json`
//! maps a Spanish message to its translation; a message made with `format!`
//! is a pattern whose values (`{0}`, `{1}`…) are translated again; a message
//! of several lines is translated line by line; what isn't in the catalog
//! stays as it came. The catalogs are decoded only when a message is
//! translated to that language, once per run of DBine.
//!
//! The binary carries the catalogs packed (build.rs, `mod catalogs`), and
//! the UI gets its language's from here (`catalog_json`, the
//! `backend_catalog` command): one copy for both.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::state::AppState;

/// The synced preference the UI writes (Configuración › General › Idioma).
const SETTING_KEY: &str = "ui.language";

/// The catalogs, packed by build.rs (`mod catalogs`): `LANGUAGES` (the UI
/// languages other than Spanish, the source, as in
/// scripts/i18n/languages.json), `KEYS` (the Spanish messages once, sorted)
/// and `VALUES` (per language, its translations in the messages' order),
/// each a zstd frame decoded only when it's used.
mod packed {
    include!(concat!(env!("OUT_DIR"), "/catalogs.rs"));
}

/// The Spanish messages, decoded once per run, when the first catalog is
/// used. They live as long as the process (the catalogs do too).
fn keys() -> Option<&'static [&'static str]> {
    static KEYS: OnceLock<Option<Vec<&'static str>>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let text = String::from_utf8(zstd::decode_all(packed::KEYS).ok()?).ok()?;
        let text: &'static str = Box::leak(text.into_boxed_str());
        Some(text.split_terminator('\0').collect())
    })
    .as_deref()
}

/// Every message of `lang`'s catalog with its translation, exactly as
/// `web/src/locales/<lang>/backend.json` has them: `f(message, translation)`.
/// None for Spanish or a language without a catalog.
fn each_entry(lang: &str, mut f: impl FnMut(&'static str, &str)) -> Option<()> {
    let i = packed::LANGUAGES.iter().position(|c| *c == lang)?;
    let keys = keys()?;
    let values = String::from_utf8(zstd::decode_all(packed::VALUES[i]).ok()?).ok()?;
    let mut values = values.split_terminator('\0');
    for &key in keys {
        // As build.rs writes them: empty is the message itself, U+0001 no
        // entry, U+0002 an empty translation.
        match values.next()? {
            "" => f(key, key),
            "\u{1}" => {}
            "\u{2}" => f(key, ""),
            to => f(key, to),
        }
    }
    values.next().is_none().then_some(())
}

/// `lang`'s catalog as a JSON object (what `backend.json` maps), for the UI
/// (web/src/i18n/backend.ts), which no longer bundles the files. None for
/// Spanish or a language without a catalog.
pub fn catalog_json(lang: &str) -> Option<String> {
    let mut out = Vec::with_capacity(4 << 20);
    out.push(b'{');
    each_entry(lang, |from, to| {
        if out.len() > 1 {
            out.push(b',');
        }
        // Writing a str into a Vec can't fail.
        let _ = serde_json::to_writer(&mut out, from);
        out.push(b':');
        let _ = serde_json::to_writer(&mut out, to);
    })?;
    out.push(b'}');
    String::from_utf8(out).ok()
}

/// The UI language: the one picked in Settings, else the system's when it's
/// one of DBine's, else English (as the UI does).
pub fn ui_language(state: &AppState) -> String {
    let picked = state.store.get_setting(SETTING_KEY).ok().flatten();
    if let Some(code) = picked
        .as_ref()
        .and_then(|v| v.as_str())
        .and_then(lang_of_tag)
    {
        return code.to_string();
    }
    system_language()
}

/// The system's language when it's one of DBine's, else English: the UI
/// language before any state is open (the command line's usage errors).
pub fn system_language() -> String {
    sys_locale::get_locales()
        .find_map(|t| lang_of_tag(&t))
        .unwrap_or("en")
        .to_string()
}

/// Ours for a BCP 47 tag (`pt-BR`, `zh-Hant-TW`, `de_AT`): its primary subtag.
fn lang_of_tag(tag: &str) -> Option<&'static str> {
    let primary = tag.split(['-', '_']).next()?.to_ascii_lowercase();
    if primary == "es" {
        return Some("es");
    }
    packed::LANGUAGES.into_iter().find(|c| *c == primary)
}

/// Longer lines aren't matched against the patterns (only looked up whole):
/// a summary can be a server's error echoing data, and matching is costly.
const MAX_PATTERN_LINE: usize = 600;

/// The most matching steps one message may take, whatever its shape, so text
/// crafted to make the matcher backtrack can't stall a task.
const MAX_STEPS: usize = 200_000;

struct Pattern {
    /// Literal text and placeholder numbers, in order.
    parts: Vec<Part>,
    to: String,
    literal: usize,
}

enum Part {
    Text(String),
    Value(String),
}

struct Catalog {
    exact: HashMap<String, String>,
    patterns: Vec<Pattern>,
}

fn catalog(lang: &str) -> Option<&'static Catalog> {
    // Only the languages asked for are parsed: a OnceLock per language.
    static SLOTS: [OnceLock<Option<Catalog>>; packed::LANGUAGES.len()] =
        [const { OnceLock::new() }; packed::LANGUAGES.len()];
    let i = packed::LANGUAGES.iter().position(|c| *c == lang)?;
    SLOTS[i].get_or_init(|| compile(lang)).as_ref()
}

fn compile(lang: &str) -> Option<Catalog> {
    let mut exact = HashMap::new();
    let mut patterns = Vec::new();
    each_entry(lang, |from, to| {
        if to.is_empty() {
            return;
        }
        let parts = split_placeholders(from);
        if !parts.iter().any(|p| matches!(p, Part::Value(_))) {
            exact.insert(from.to_string(), to.to_string());
            return;
        }
        let literal = parts
            .iter()
            .map(|p| {
                if let Part::Text(t) = p {
                    t.chars().count()
                } else {
                    0
                }
            })
            .sum();
        patterns.push(Pattern {
            parts,
            to: to.to_string(),
            literal,
        });
    })?;
    // The most specific first (more fixed text wins over a looser pattern).
    patterns.sort_by_key(|p| std::cmp::Reverse(p.literal));
    Some(Catalog { exact, patterns })
}

/// `"no existe la base {0}"` → [Text("no existe la base "), Value("0")].
fn split_placeholders(s: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut rest = s;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with('}') {
            text.push_str(&rest[..open]);
            if !text.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut text)));
            }
            parts.push(Part::Value(digits.clone()));
            rest = &after[digits.len() + 1..];
        } else {
            text.push_str(&rest[..open + 1]);
            rest = after;
        }
    }
    text.push_str(rest);
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    parts
}

/// Matches `msg` against a pattern, each value as short as possible (like
/// the UI's lazy `[\s\S]*?` groups, anchored at both ends). A value ends
/// only where the text after it starts. `budget` counts the steps; when it
/// runs out the match fails (the message stays untranslated).
fn capture<'a>(
    parts: &[Part],
    msg: &'a str,
    out: &mut Vec<(String, &'a str)>,
    budget: &mut usize,
) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    match parts.split_first() {
        None => msg.is_empty(),
        Some((Part::Text(t), rest)) => msg
            .strip_prefix(t.as_str())
            .is_some_and(|m| capture(rest, m, out, budget)),
        Some((Part::Value(n), rest)) => {
            let ends: Vec<usize> = match rest.first() {
                // The last value takes the rest.
                None => vec![msg.len()],
                Some(Part::Text(next)) => {
                    msg.match_indices(next.as_str()).map(|(i, _)| i).collect()
                }
                // Two values in a row: any boundary.
                Some(Part::Value(_)) => msg
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain(std::iter::once(msg.len()))
                    .collect(),
            };
            for end in ends {
                out.push((n.clone(), &msg[..end]));
                if capture(rest, &msg[end..], out, budget) {
                    return true;
                }
                out.pop();
                if *budget == 0 {
                    return false;
                }
            }
            false
        }
    }
}

fn translate_with(msg: &str, c: &Catalog, depth: u8, budget: &mut usize) -> String {
    if let Some(hit) = c.exact.get(msg) {
        return hit.clone();
    }
    if depth > 3 {
        return msg.to_string();
    }
    if msg.contains('\n') {
        return msg
            .split('\n')
            .map(|l| translate_with(l, c, depth + 1, budget))
            .collect::<Vec<_>>()
            .join("\n");
    }
    if msg.len() > MAX_PATTERN_LINE {
        return msg.to_string();
    }
    for p in &c.patterns {
        let mut values = Vec::new();
        if *budget == 0 {
            break;
        }
        if !capture(&p.parts, msg, &mut values, budget) {
            continue;
        }
        let mut out = p.to.clone();
        for (n, v) in values {
            let v = if v.is_empty() {
                String::new()
            } else {
                translate_with(v, c, depth + 1, budget)
            };
            out = out.replace(&format!("{{{n}}}"), &v);
        }
        return out;
    }
    msg.to_string()
}

/// A backend message in `lang` (as it came when unknown or Spanish).
pub fn translate(lang: &str, msg: &str) -> String {
    match catalog(lang) {
        Some(c) if !msg.is_empty() => translate_with(msg, c, 0, &mut MAX_STEPS.clone()),
        _ => msg.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_patterns_and_lines() {
        assert_eq!(
            translate("en", "No se ejecutó: ningún paso anterior falló."),
            "Not run: no previous step failed."
        );
        assert_eq!(
            translate("en", "Mensaje enviado a Slack"),
            "Message sent to Slack"
        );
        // Line by line, and what isn't in the catalog stays as it came.
        assert_eq!(
            translate("en", "No se ejecutó: ningún paso anterior falló.\nERROR 42P01: relation \"x\" does not exist"),
            "Not run: no previous step failed.\nERROR 42P01: relation \"x\" does not exist"
        );
        assert_eq!(
            translate("es", "Mensaje enviado a Slack"),
            "Mensaje enviado a Slack"
        );
        assert_eq!(
            translate("xx", "Mensaje enviado a Slack"),
            "Mensaje enviado a Slack"
        );
    }

    #[test]
    fn every_language_loads() {
        for code in packed::LANGUAGES {
            assert!(catalog(code).is_some_and(|c| !c.exact.is_empty()), "{code}");
        }
    }

    fn source(lang: &str) -> HashMap<String, String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../web/src/locales/{lang}/backend.json"));
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    }

    /// The packed catalogs say exactly what the files say: every message and
    /// translation of every language, identity entries included (a pattern
    /// such as `Basic {0}` kept as itself still translates its values), both
    /// as the tasks read them and as the UI gets them.
    #[test]
    fn packed_catalogs_round_trip() {
        let list: serde_json::Value =
            serde_json::from_str(include_str!("../../../scripts/i18n/languages.json")).unwrap();
        let want: Vec<&str> = list["languages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["code"].as_str().unwrap())
            .filter(|c| *c != "es")
            .collect();
        assert_eq!(packed::LANGUAGES.to_vec(), want);
        for lang in packed::LANGUAGES {
            let want = source(lang);
            let mut got = HashMap::new();
            each_entry(lang, |from, to| {
                got.insert(from.to_string(), to.to_string());
            })
            .expect(lang);
            assert!(
                got == want,
                "{lang}: the packed catalog differs from backend.json"
            );
            let ui: HashMap<String, String> =
                serde_json::from_str(&catalog_json(lang).expect(lang)).unwrap();
            assert!(
                ui == want,
                "{lang}: the UI's catalog differs from backend.json"
            );
        }
    }

    /// Spanish and a language without a catalog give none, as before: the
    /// UI keeps the messages as they came, and so does `translate`.
    #[test]
    fn missing_language_falls_back() {
        assert!(catalog_json("es").is_none());
        assert!(catalog_json("xx").is_none());
        assert!(catalog("xx").is_none());
        assert_eq!(
            translate("xx", "No se ejecutó: ningún paso anterior falló."),
            "No se ejecutó: ningún paso anterior falló."
        );
    }

    /// An identity entry with values (`Basic {0}` in English) still
    /// translates its values: packing must not drop it as "untranslated".
    #[test]
    fn identity_patterns_translate_their_values() {
        let inner = "No se ejecutó: ningún paso anterior falló.";
        for lang in packed::LANGUAGES {
            let inner_to = translate(lang, inner);
            assert_ne!(inner_to, inner, "{lang}");
            let src = source(lang);
            let mut identity: Vec<&String> = src
                .iter()
                .filter(|(k, v)| k == v && k.matches("{0}").count() == 1 && !k.contains("{1}"))
                .map(|(k, _)| k)
                .collect();
            identity.sort();
            assert!(!identity.is_empty(), "{lang}: no identity pattern");
            let checked = identity
                .iter()
                .filter(|k| {
                    let msg = k.replace("{0}", inner);
                    translate(lang, &msg).contains(&inner_to)
                })
                .count();
            // A more specific pattern may win for a few; most must match.
            assert!(
                checked * 2 > identity.len(),
                "{lang}: {checked} of {} identity patterns translated their value",
                identity.len()
            );
        }
    }

    #[test]
    fn tags_map_to_ui_languages() {
        assert_eq!(lang_of_tag("pt-BR"), Some("pt"));
        assert_eq!(lang_of_tag("zh-Hant-TW"), Some("zh"));
        assert_eq!(lang_of_tag("es_AR"), Some("es"));
        assert_eq!(lang_of_tag("nl-NL"), None);
    }

    #[test]
    fn crafted_text_cannot_stall_the_matcher() {
        // Separators repeated to make a three-value pattern backtrack: it
        // returns quickly, the text as it came.
        let evil = format!(
            "ERROR: invalid input syntax for type integer: \"{}\"",
            " de (".repeat(2000)
        );
        let start = std::time::Instant::now();
        assert_eq!(translate("en", &evil), evil);
        let short = " de (".repeat(110);
        let _ = translate("en", &short);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn placeholders_split_and_match_lazily() {
        let parts = split_placeholders("de {0} a {1}.");
        let mut v = Vec::new();
        assert!(capture(
            &parts,
            "de a a b a c.",
            &mut v,
            &mut MAX_STEPS.clone()
        ));
        assert_eq!(
            v.iter().map(|(_, s)| *s).collect::<Vec<_>>(),
            ["a", "b a c"]
        );
        assert!(
            matches!(split_placeholders("{x} {12}")[..], [Part::Text(_), Part::Value(ref n)] if n == "12")
        );
    }

    /// Every text a driver puts on screen (the connection form's labels,
    /// help, placeholders and options, the explorer's folders, the create
    /// menu, the designer, and each line of the console help with Spanish
    /// words in it) is in every UI language's catalog, which the UI
    /// translates them with (tb()). Otherwise it shows in Spanish: Power BI's
    /// "DBine (predeterminada)" or SQL Server's "Microsoft Entra ID:
    /// interactivo (MFA)" did in 1.6.3, and the console help of 21 engines
    /// in 1.8.0, because extract_backend.py's Spanish heuristic can't find
    /// texts like these (short, built with concat!(), without a
    /// Spanish-looking word, or one line of a long help).
    ///
    /// The texts are read from the drivers' real manifests into
    /// web/src/locales/driver.msgids.json, which extract_backend.py merges
    /// into backend.msgids.json; `DBINE_WRITE_DRIVER_TEXTS=1` rewrites it.
    /// Product names and examples, shown as written in every language, are
    /// listed in scripts/i18n/driver_texts_as_is.txt.
    #[test]
    fn every_driver_text_is_in_every_catalog() {
        use dbine_driver::{Driver, FieldKind};
        use std::collections::{BTreeMap, BTreeSet, HashSet};

        let as_is: HashSet<&str> = include_str!("../../../scripts/i18n/driver_texts_as_is.txt")
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        // A lone host, path, id or number stays as written; a single word
        // with a capital ("Tablas") is a label.
        let code_like = |s: &str| {
            let spanish = s.chars().any(|c| "áéíóúñÁÉÍÓÚÑ¿¡".contains(c));
            let mut chars = s.chars();
            let label = chars.next().is_some_and(char::is_uppercase)
                && s.chars().count() >= 3
                && chars.all(char::is_lowercase);
            // A word in parentheses ("(ninguno)", a placeholder) is a text.
            let aside = s
                .strip_prefix('(')
                .and_then(|w| w.strip_suffix(')'))
                .is_some_and(|w| w.chars().count() >= 2 && w.chars().all(char::is_alphabetic));
            // A PEM header or a JSON example (BigQuery's key file) is code
            // too: not listed as is, where secret scanners take them for a
            // real key.
            let snippet = (s.starts_with("-----") && s.ends_with("-----")) || s.starts_with('{');
            snippet || (!s.contains(char::is_whitespace) && !spanish && !label && !aside)
        };
        // A line of the console help with Spanish words or marks in it
        // ("Cypher, con las sentencias separadas por «;»:"), not a line of
        // code ("SELECT * FROM t;"), which stays as written.
        const SPANISH: &[&str] = &[
            "de", "del", "la", "las", "el", "los", "una", "unos", "por", "con", "para", "que",
            "sin", "sobre", "cada", "hasta", "entre", "desde", "sus", "como", "solo", "también",
        ];
        let spanish_words = |s: &str| {
            s.chars().any(|c| "áéíóúñÁÉÍÓÚÑ¿¡«»".contains(c))
                || s.split(|c: char| !c.is_alphabetic())
                    .any(|w| SPANISH.contains(&w))
        };
        let mut texts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for d in dbine_drivers::all() {
            let info = d.info();
            let mut shown = vec![info.databases_label];
            for f in &info.fields {
                shown.extend([f.label, f.help, f.placeholder]);
                if let FieldKind::Select(options) = &f.kind {
                    shown.extend(options.iter().map(|(_, label)| *label));
                }
            }
            shown.extend(info.object_kinds.iter().map(|k| k.label));
            shown.extend(Driver::create_templates(d.as_ref()).iter().map(|t| t.label));
            shown.extend(Driver::designer(d.as_ref()).map(|s| s.label));
            for s in shown {
                // A line break is written `\n` in the list.
                if s.chars().any(char::is_alphabetic)
                    && !code_like(s)
                    && !as_is.contains(s.replace('\n', "\\n").as_str())
                {
                    texts
                        .entry(s.to_string())
                        .or_default()
                        .insert(info.id.to_string());
                }
            }
            // The console help (the editor's Syntax panel): without an entry
            // for the whole text, the app translates it line by line. A line
            // with Spanish words is a text even when it starts as code
            // (`{ Get { <Colección>(limit: 10) … } }`).
            for line in Driver::query_help(d.as_ref())
                .split('\n')
                .filter(|l| spanish_words(l))
            {
                texts
                    .entry(line.to_string())
                    .or_default()
                    .insert(info.id.to_string());
            }
        }
        assert!(
            texts.len() > 300,
            "the drivers' texts weren't read: {}",
            texts.len()
        );

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../web/src/locales/driver.msgids.json");
        if std::env::var_os("DBINE_WRITE_DRIVER_TEXTS").is_some() {
            std::fs::write(&path, serde_json::to_string_pretty(&texts).unwrap() + "\n").unwrap();
        }
        let listed: BTreeMap<String, BTreeSet<String>> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            listed == texts,
            "web/src/locales/driver.msgids.json is out of date: rewrite it with \
             DBINE_WRITE_DRIVER_TEXTS=1 cargo test -p dbine --lib every_driver_text, then run \
             scripts/i18n/extract_backend.py and translate what's new"
        );

        let mut missing = Vec::new();
        for lang in packed::LANGUAGES {
            let c = catalog(lang).expect(lang);
            for (text, ids) in &texts {
                if !c.exact.contains_key(text) {
                    let ids: Vec<_> = ids.iter().map(String::as_str).collect();
                    missing.push(format!("{lang}: {text:?} ({})", ids.join(", ")));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "{} driver texts without a translation: translate them in web/src/locales/<lang>/backend.json \
             (python3 scripts/i18n/check.py lists them), or list a product name or an example in \
             scripts/i18n/driver_texts_as_is.txt:\n{}",
            missing.len(),
            missing.join("\n")
        );
    }
}
