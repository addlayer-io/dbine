//! The editor's completion (#97) for Weaviate: its GraphQL arguments,
//! operators and fields from a static catalog filtered by the server's
//! version (Weaviate types them per collection in its schema), plus what the
//! server's modules add (`GET /v1/meta`): each module's name, as a
//! collection's `vectorizer` or `moduleConfig` names it, and the search
//! arguments and `_additional` fields it brings (`nearText` with a
//! vectorizer, `generate` with a generative module, `rerank` with a
//! reranker…).

use dbine_driver::functions::{parse_catalog, FunctionInfo};
use dbine_driver::FunctionKind;
use dbine_driver_elasticsearch::json::J;

const WEAVIATE: &str = include_str!("functions/weaviate.txt");

/// What a module of each prefix brings to GraphQL.
const BY_MODULE: &[(&str, &[&str])] = &[
    (
        "text2vec-",
        &["nearText", "concepts", "moveTo", "moveAwayFrom", "objects"],
    ),
    (
        "text2multivec-",
        &["nearText", "concepts", "moveTo", "moveAwayFrom", "objects"],
    ),
    (
        "multi2vec-",
        &[
            "nearText",
            "concepts",
            "moveTo",
            "moveAwayFrom",
            "objects",
            "nearImage",
            "image",
        ],
    ),
    (
        "multi2multivec-",
        &[
            "nearText",
            "concepts",
            "moveTo",
            "moveAwayFrom",
            "objects",
            "nearImage",
            "image",
        ],
    ),
    (
        "multi2vec-bind",
        &[
            "nearAudio",
            "nearVideo",
            "nearThermal",
            "nearDepth",
            "nearIMU",
        ],
    ),
    ("multi2vec-google", &["nearVideo"]),
    ("multi2vec-twelvelabs", &["nearVideo", "nearAudio"]),
    ("img2vec-", &["nearImage", "image"]),
    ("ref2vec-", &[]),
    ("qna-", &["ask", "question", "answer", "rerank"]),
    (
        "generative-",
        &[
            "generate",
            "singleResult",
            "groupedResult",
            "prompt",
            "task",
            "singlePrompt",
            "groupedTask",
            "error",
        ],
    ),
    ("reranker-", &["rerank", "property"]),
    ("sum-", &["summary"]),
    ("ner-", &["tokens"]),
    ("text-spellcheck", &["spellCheck"]),
];

/// The modules of a `/v1/meta` answer, with their display name.
pub fn modules(meta: &J) -> Vec<(String, String)> {
    match meta.get("modules") {
        Some(J::Obj(m)) => m
            .iter()
            .map(|(id, v)| (id.clone(), v.get("name").map(J::text).unwrap_or_default()))
            .collect(),
        _ => Vec::new(),
    }
}

/// The catalog for a server of `version` with `modules`.
pub fn catalog(version: Option<&str>, modules: &[(String, String)]) -> Vec<FunctionInfo> {
    let mut out = parse_catalog(WEAVIATE, version);
    let mut add = |name: &str, description: &str| {
        if !out.iter().any(|f| f.name == name) {
            out.push(FunctionInfo::new(name, FunctionKind::Operator).description(description));
        }
    };
    for (id, name) in modules {
        add(id, name);
    }
    for (prefix, names) in BY_MODULE {
        if modules.iter().any(|(id, _)| id.starts_with(prefix)) {
            for n in *names {
                add(n, "");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_parses_line_by_line() {
        for line in WEAVIATE.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        let all = catalog(None, &[]);
        assert!(all.len() > 80, "{}", all.len());
        assert!(all.iter().all(|f| f.kind == FunctionKind::Operator));
        for n in [
            "Get",
            "nearVector",
            "hybrid",
            "ContainsAny",
            "valueText",
            "_additional",
            "topOccurrences",
        ] {
            assert!(all.iter().any(|f| f.name == n), "{n}");
        }
        // Each name once.
        let mut names: Vec<&str> = all.iter().map(|f| f.name.as_str()).collect();
        names.sort_unstable();
        let len = names.len();
        names.dedup();
        assert_eq!(names.len(), len);
    }

    #[test]
    fn the_servers_version_filters_them() {
        let has = |v: &str, n: &str| catalog(Some(v), &[]).iter().any(|f| f.name == n);
        assert!(has("Weaviate 1.41.0", "hybrid") && has("Weaviate 1.41.0", "bm25SearchOperator"));
        assert!(!has("Weaviate 1.16.9", "hybrid") && has("Weaviate 1.17.0", "hybrid"));
        assert!(!has("Weaviate 1.20.5", "ContainsAny") && has("Weaviate 1.21.0", "ContainsAny"));
        assert!(
            !has("Weaviate 1.23.0", "targetVectors") && has("Weaviate 1.24.0", "targetVectors")
        );
        assert!(has("Weaviate 1.10.0", "nearVector") && has("Weaviate 1.10.0", "where"));
    }

    #[test]
    fn the_modules_add_their_names_and_their_searches() {
        let meta = J::parse(
            r#"{"version":"1.41.0","modules":{
                "backup-filesystem":{"backupsPath":"/tmp/backups"},
                "generative-openai":{"documentationHref":"https://x","name":"Generative Search - OpenAI"},
                "text2vec-openai":{"name":"OpenAI Module"},
                "reranker-cohere":{"name":"Reranker - Cohere"}}}"#,
        )
        .unwrap();
        let m = modules(&meta);
        assert_eq!(m.len(), 4);
        assert_eq!(
            m[1],
            (
                "generative-openai".to_string(),
                "Generative Search - OpenAI".to_string()
            )
        );
        let all = catalog(Some("Weaviate 1.41.0"), &m);
        let one = |n: &str| all.iter().find(|f| f.name == n);
        assert_eq!(one("text2vec-openai").unwrap().description, "OpenAI Module");
        assert_eq!(one("backup-filesystem").unwrap().description, "");
        for n in ["nearText", "moveTo", "generate", "singlePrompt", "rerank"] {
            assert!(one(n).is_some(), "{n}");
        }
        // Without those modules, none of their searches.
        let bare = catalog(Some("Weaviate 1.41.0"), &m[..1]);
        for n in ["nearText", "generate", "rerank", "ask", "nearImage"] {
            assert!(!bare.iter().any(|f| f.name == n), "{n}");
        }
        assert!(modules(&J::parse("{}").unwrap()).is_empty());
    }
}
