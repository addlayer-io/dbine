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

/// The commands a read-only connection runs, for its message.
pub const READS: &str = "PING, INFOSERVER, LISTCLIENTS, LISTSTORES, LISTSTOREENTRIES, GETSTORE, GETKEY, GETPRED y GETSIMN";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::parse;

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
