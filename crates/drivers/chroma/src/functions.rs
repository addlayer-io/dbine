//! The editor's completion (#97) for Chroma: the keys of its request JSON
//! (the where and where_document operators, the include values, the
//! collection settings), as `Operator` entries. Chroma doesn't list them, so
//! the catalog is static; its `/version` is the API's (1.0.0 on every 1.x
//! server), so nothing is filtered by it. What only Chroma Cloud had isn't
//! offered (see the catalog's header).

use dbine_driver::functions::{parse_catalog, FunctionInfo};

const CHROMA: &str = include_str!("functions/chroma.txt");

pub fn catalog() -> Vec<FunctionInfo> {
    parse_catalog(CHROMA, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::FunctionKind;

    #[test]
    fn the_catalog_parses_line_by_line() {
        for line in CHROMA.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        let all = catalog();
        assert!(all.len() > 50, "{}", all.len());
        assert!(all.iter().all(|f| f.kind == FunctionKind::Operator));
        let has = |n: &str| all.iter().any(|f| f.name == n);
        for n in [
            "$eq",
            "$regex",
            "$not_contains",
            "where_document",
            "n_results",
            "distances",
            "max_neighbors",
            "fts_index",
        ] {
            assert!(has(n), "{n}");
        }
        // Chroma Cloud is shutting down: nothing only it had is offered.
        for n in [
            "spann",
            "search_nprobe",
            "write_nprobe",
            "sparse_vector_index",
            "bm25",
            "searches",
            "rank",
            "$knn",
            "#score",
            "function_id",
            "output_collection",
        ] {
            assert!(!has(n), "{n}");
        }
        // Each key once.
        let mut names: Vec<&str> = all.iter().map(|f| f.name.as_str()).collect();
        names.sort_unstable();
        let n = names.len();
        names.dedup();
        assert_eq!(names.len(), n);
    }
}
