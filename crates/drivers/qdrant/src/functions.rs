//! The editor's completion (#97) for Qdrant: the keys of its query JSON
//! (filter clauses and conditions, the Query API, recommendations, score
//! formulas), as `Operator` entries. Qdrant doesn't list them, so the
//! catalog is static, filtered by the server's version.

use dbine_driver::functions::{parse_catalog, FunctionInfo};

const QDRANT: &str = include_str!("functions/qdrant.txt");

pub fn catalog(version: Option<&str>) -> Vec<FunctionInfo> {
    parse_catalog(QDRANT, version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::FunctionKind;

    #[test]
    fn the_catalog_parses_line_by_line() {
        for line in QDRANT.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        let all = catalog(None);
        assert!(all.len() > 60);
        assert!(all.iter().all(|f| f.kind == FunctionKind::Operator));
    }

    #[test]
    fn the_servers_version_filters_them() {
        let has = |v: &str, n: &str| catalog(Some(v)).iter().any(|f| f.name == n);
        assert!(has("Qdrant 1.20.2", "prefix") && has("Qdrant 1.20.2", "formula"));
        assert!(!has("Qdrant 1.18.0", "prefix"));
        assert!(has("Qdrant 1.14.0", "gauss_decay") && !has("Qdrant 1.13.4", "gauss_decay"));
        assert!(has("Qdrant 1.13.0", "has_vector") && !has("Qdrant 1.12.6", "has_vector"));
        assert!(!has("Qdrant 1.9.0", "prefetch") && has("Qdrant 1.9.0", "must"));
    }
}
