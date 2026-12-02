//! The editor's completion (#97) for Milvus: the functions and operators
//! of its boolean expressions (the `filter` of queries and searches), the
//! `count(*)` aggregate and the keys of its search requests. Milvus doesn't
//! list them, so the catalog is static, filtered by the server's version.

use dbine_driver::functions::{parse_catalog, FunctionInfo};

const MILVUS: &str = include_str!("functions/milvus.txt");

pub fn catalog(version: Option<&str>) -> Vec<FunctionInfo> {
    parse_catalog(MILVUS, version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::FunctionKind;

    #[test]
    fn the_catalog_parses_line_by_line() {
        for line in MILVUS.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        let all = catalog(None);
        assert!(all.len() > 60, "{}", all.len());
        let f = all.iter().find(|f| f.name == "json_contains").unwrap();
        assert_eq!(f.kind, FunctionKind::Scalar);
        assert_eq!(f.args, "(field, value)");
        assert_eq!(f.returns, "bool");
        assert_eq!(
            all.iter().find(|f| f.name == "count").unwrap().kind,
            FunctionKind::Aggregate
        );
        // Operators of more than one word keep their name.
        assert!(all.iter().any(|f| f.name == "not" && f.args == "in"));
    }

    #[test]
    fn the_servers_version_filters_them() {
        let has = |v: &str, n: &str| catalog(Some(v)).iter().any(|f| f.name == n);
        // As Milvus reports itself.
        assert!(has("Milvus 2.6-20261106-72b062dd99", "ST_DWITHIN"));
        assert!(has("Milvus 2.6-20261106-72b062dd99", "TEXT_MATCH"));
        assert!(!has("Milvus 2.6-20261106-72b062dd99", "orderByFields"));
        assert!(has("Milvus 3.0.6", "orderByFields"));
        assert!(!has("Milvus 2.4.9", "TEXT_MATCH") && has("Milvus 2.4.9", "array_length"));
        assert!(has("Milvus", "random_sample"));
    }
}
