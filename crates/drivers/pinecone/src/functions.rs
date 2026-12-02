//! The editor's completion (#97) for Pinecone: its metadata filter
//! operators and the keys of its requests' JSON, as `Operator` entries.
//! Pinecone doesn't list them, so the catalog is static.

use dbine_driver::functions::{parse_catalog, FunctionInfo};

const PINECONE: &str = include_str!("functions/pinecone.txt");

pub fn catalog() -> Vec<FunctionInfo> {
    parse_catalog(PINECONE, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::FunctionKind;

    #[test]
    fn the_catalog_parses_line_by_line() {
        for line in PINECONE.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        let all = catalog();
        assert!(all.len() > 40, "{}", all.len());
        assert!(all.iter().all(|f| f.kind == FunctionKind::Operator));
        for name in ["$eq", "$in", "$exists", "$or", "topK", "score_by"] {
            assert!(all.iter().any(|f| f.name == name), "{name}");
        }
    }
}
