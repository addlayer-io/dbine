//! The editor's completion (#97) for Ahnlich: the commands of its language
//! with their syntax (`Command` entries), and the words they take:
//! `GETSIMN`'s algorithms, an HNSW index's settings and the clauses
//! (`Operator` entries). Ahnlich doesn't list them, so the catalog is
//! static.

use dbine_driver::functions::{parse_catalog, FunctionInfo};

const AHNLICH: &str = include_str!("functions/ahnlich.txt");

pub fn catalog() -> Vec<FunctionInfo> {
    parse_catalog(AHNLICH, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl;
    use dbine_driver::FunctionKind;

    #[test]
    fn the_catalog_parses_line_by_line() {
        for line in AHNLICH.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        let all = catalog();
        let commands: Vec<&str> = all
            .iter()
            .filter(|f| f.kind == FunctionKind::Command)
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(commands.len(), 21);
        assert!(all
            .iter()
            .any(|f| f.name == "hnsw" && f.kind == FunctionKind::Operator));
    }

    /// Every command the language reads is in the catalog, and nothing else.
    #[test]
    fn the_catalog_has_every_command_of_the_language() {
        let all = catalog();
        for c in [
            "PING",
            "INFOSERVER",
            "LISTCLIENTS",
            "LISTSTORES",
            "LISTSTOREENTRIES s",
            "GETSTORE s",
            "CREATESTORE s DIMENSION 2",
            "DROPSTORE s",
            "CLEARSTORE s",
            "DROPSCHEMA a",
            "SET (([1, 2], {a: b})) IN s",
            "UPSERT (NONE, {a: c}) WHERE (a = b) IN s",
            "GETKEY ([1, 2]) IN s",
            "GETPRED (a = b) IN s",
            "GETSIMN 2 WITH [1, 2] USING cosinesimilarity IN s",
            "DELKEY ([1, 2]) IN s",
            "DELPRED (a = b) IN s",
            "CREATEPREDINDEX (a) IN s",
            "DROPPREDINDEX (a) IN s",
            "CREATENONLINEARALGORITHMINDEX (kdtree) IN s",
            "DROPNONLINEARALGORITHMINDEX (kdtree) IN s",
        ] {
            let keyword = dsl::parse(c).unwrap().keyword();
            assert!(
                all.iter()
                    .any(|f| f.name == keyword && f.kind == FunctionKind::Command),
                "{keyword}"
            );
        }
    }
}
