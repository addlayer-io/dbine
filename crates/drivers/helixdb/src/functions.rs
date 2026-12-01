//! The editor's completion for HelixDB: the Cypher profile's functions and
//! the keys of a native query, as a static catalog (HelixDB lists none and
//! reports no version).

use dbine_driver::functions::{parse_catalog, FunctionInfo};

const HELIXDB: &str = include_str!("functions/helixdb.txt");

pub fn catalog() -> Vec<FunctionInfo> {
    parse_catalog(HELIXDB, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::FunctionKind;

    #[test]
    fn the_catalog_parses_line_by_line() {
        for line in HELIXDB.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        let all = catalog();
        let kind = |n: &str| all.iter().find(|f| f.name == n).map(|f| f.kind);
        assert_eq!(kind("toUpper"), Some(FunctionKind::Scalar));
        assert_eq!(kind("collect"), Some(FunctionKind::Aggregate));
        assert_eq!(kind("vector_search_nodes"), Some(FunctionKind::Operator));
        assert!(all.len() > 150);
    }
}
