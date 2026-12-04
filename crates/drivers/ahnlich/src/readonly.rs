//! Read-only connections: the commands that only read. An allowlist of the
//! service's read calls, never a list of what writes: a command not named
//! here is refused. It's checked on the parsed command, the very request
//! sent, not on its text.

use crate::dsl::Command;

/// Whether `c` only reads.
pub fn allows(c: &Command) -> bool {
    matches!(
        c,
        Command::Ping
            | Command::InfoServer
            | Command::ListClients
            | Command::ListStores(_)
            | Command::ListStoreEntries(_)
            | Command::GetStore(_)
            | Command::GetKey(_)
            | Command::GetPred(_)
            | Command::GetSimN(_)
    )
}

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each statement [`allows`] refuses, and one that
/// doesn't parse (running it fails, but it can't be told a read).
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    Some(
        crate::dsl::statements(text)
            .into_iter()
            .filter_map(|p| {
                let stmt = &text[p.start..p.end];
                let writes = crate::dsl::parse(stmt).map_or(true, |c| !allows(&c));
                writes.then(|| dbine_driver::Change {
                    keyword: first_word(stmt),
                    start: p.start,
                    end: p.end,
                    line: p.line,
                })
            })
            .collect(),
    )
}

/// A statement's first word in uppercase (at most 24 characters).
pub(crate) fn first_word(stmt: &str) -> String {
    let w = stmt.split_whitespace().next().unwrap_or("…");
    w.chars().take(24).collect::<String>().to_uppercase()
}

/// The commands a read-only connection runs, for its message.
pub const READS: &str = "PING, INFOSERVER, LISTCLIENTS, LISTSTORES, LISTSTOREENTRIES, GETSTORE, GETKEY, GETPRED y GETSIMN";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::parse;

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        let s = "PING\nGETSTORE s\nDROPSTORE s\nGETSIMN 2 WITH [1, 2] USING cosinesimilarity IN s\nSET (([1, 2], {a: b})) IN s\nNOTACOMMAND x";
        assert_eq!(change_lines(changes(s)), [3, 5, 6]);
        assert_eq!(changes(s).unwrap()[0].keyword, "DROPSTORE");
        assert_eq!(change_lines(changes("PING; LISTSTORES")), Vec::<u32>::new());
    }

    #[test]
    fn reads_pass() {
        for c in [
            "PING",
            "INFOSERVER",
            "LISTCLIENTS",
            "LISTSTORES",
            "LISTSTORES SCHEMA a",
            "LISTSTOREENTRIES s LIMIT 5",
            "GETSTORE s",
            "GETKEY ([1, 2]) IN s",
            "GETPRED (a = b) IN s",
            "GETSIMN 2 WITH [1, 2] USING cosinesimilarity IN s",
        ] {
            assert!(allows(&parse(c).unwrap()), "{c}");
        }
    }

    #[test]
    fn writes_are_refused() {
        for c in [
            "CREATESTORE s DIMENSION 2",
            "SET (([1, 2], {a: b})) IN s",
            "UPSERT (NONE, {a: c}) WHERE (a = b) IN s",
            "DELKEY ([1, 2]) IN s",
            "DELPRED (a = b) IN s",
            "DROPSTORE s",
            "CLEARSTORE s",
            "DROPSCHEMA a",
            "CREATEPREDINDEX (a) IN s",
            "DROPPREDINDEX (a) IN s",
            "CREATENONLINEARALGORITHMINDEX (kdtree) IN s",
            "DROPNONLINEARALGORITHMINDEX (kdtree) IN s",
        ] {
            assert!(!allows(&parse(c).unwrap()), "{c}");
        }
    }
}
