//! The explorer's cache (`cache.db`, apart from the state store): the last
//! databases, objects and columns each connection showed, so reopening one
//! shows its tree at once while the server is asked again. The server's
//! answer always replaces what's here. Only names and structure: no rows,
//! no secrets. Losing the file loses nothing: it fills again.

use crate::{Error, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

/// What a cached entry holds.
pub mod kinds {
    /// The connection's databases (`database` is "").
    pub const DATABASES: &str = "databases";
    /// A database's objects.
    pub const OBJECTS: &str = "objects";
    /// One object's columns (`item` names the object).
    pub const COLUMNS: &str = "columns";
    /// A database's lineage graph for a scope (`item` is the scope's canonical key).
    pub const LINEAGE: &str = "lineage";
    /// A Power BI model's external sources (`database` is "", `item` names the model).
    pub const LINEAGE_SOURCES: &str = "lineage_sources";
    /// What a Power BI tenant's admin scan says about where each model reads from: server and database,
    /// no tables (`database` is "", `item` is "tenant"). It narrows which models are read one by one.
    pub const LINEAGE_SCAN: &str = "lineage_scan";
}

/// Lineage stored before version 1 may hold credentials written in server
/// code (it is redacted since): it goes, once, out of the file and its WAL
/// too. It fills again.
fn redact_upgrade(conn: &Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version >= 1 {
        return Ok(());
    }
    conn.execute_batch("PRAGMA secure_delete = ON")?;
    conn.execute(
        "DELETE FROM explorer WHERE kind IN (?1, ?2, ?3)",
        params![kinds::LINEAGE, kinds::LINEAGE_SOURCES, kinds::LINEAGE_SCAN],
    )?;
    conn.execute_batch(
        "PRAGMA user_version = 1;
         PRAGMA wal_checkpoint(TRUNCATE);",
    )
}

pub struct ExplorerCache {
    conn: Mutex<Connection>,
}

fn db_err(e: rusqlite::Error) -> Error {
    Error::State(e.to_string())
}

impl ExplorerCache {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path).map_err(db_err)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory().map_err(db_err)?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS explorer (
               connection_id TEXT NOT NULL,
               database TEXT NOT NULL,
               kind TEXT NOT NULL,
               item TEXT NOT NULL,
               payload TEXT NOT NULL,
               updated_at TEXT NOT NULL,
               PRIMARY KEY (connection_id, database, kind, item)
             );",
        )
        .map_err(db_err)?;
        redact_upgrade(&conn).map_err(db_err)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// The last answer stored for this entry (JSON), if any.
    pub fn get(
        &self,
        connection_id: &str,
        database: &str,
        kind: &str,
        item: &str,
    ) -> Result<Option<String>> {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT payload FROM explorer WHERE connection_id = ?1 AND database = ?2 AND kind = ?3 AND item = ?4",
                params![connection_id, database, kind, item],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)
    }

    /// The last answer stored for this entry (JSON) with the moment it was stored (RFC 3339).
    pub fn get_with_time(
        &self,
        connection_id: &str,
        database: &str,
        kind: &str,
        item: &str,
    ) -> Result<Option<(String, String)>> {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT payload, updated_at FROM explorer WHERE connection_id = ?1 AND database = ?2 AND kind = ?3 AND item = ?4",
                params![connection_id, database, kind, item],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)
    }

    /// Every entry of these kinds stored for a database (JSON), newest
    /// first: the explorer's filter searches them by name.
    pub fn payloads(
        &self,
        connection_id: &str,
        database: &str,
        kinds: &[&str],
    ) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM explorer WHERE connection_id = ?1 AND database = ?2 AND kind = ?3
                 ORDER BY updated_at DESC",
            )
            .map_err(db_err)?;
        for kind in kinds {
            let rows = stmt
                .query_map(params![connection_id, database, kind], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(db_err)?;
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
        }
        Ok(out)
    }

    /// Store the server's answer, replacing the previous one.
    pub fn put(
        &self,
        connection_id: &str,
        database: &str,
        kind: &str,
        item: &str,
        payload: &str,
    ) -> Result<()> {
        self.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO explorer (connection_id, database, kind, item, payload, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (connection_id, database, kind, item)
                 DO UPDATE SET payload = excluded.payload, updated_at = excluded.updated_at",
                params![
                    connection_id,
                    database,
                    kind,
                    item,
                    payload,
                    chrono::Utc::now().to_rfc3339()
                ],
            )
            .map(|_| ())
            .map_err(db_err)
    }

    /// Forget one entry (an object that no longer exists).
    pub fn remove(
        &self,
        connection_id: &str,
        database: &str,
        kind: &str,
        item: &str,
    ) -> Result<()> {
        self.conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM explorer WHERE connection_id = ?1 AND database = ?2 AND kind = ?3 AND item = ?4",
                params![connection_id, database, kind, item],
            )
            .map(|_| ())
            .map_err(db_err)
    }

    /// Forget the entries of these kinds only (the explorer's own entries stay): of one connection
    /// (`None`: every connection) and, when given, of one database.
    pub fn remove_kinds(
        &self,
        connection_id: Option<&str>,
        database: Option<&str>,
        kinds: &[&str],
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        for kind in kinds {
            conn.execute(
                "DELETE FROM explorer WHERE kind = ?1
                 AND (?2 IS NULL OR connection_id = ?2) AND (?3 IS NULL OR database = ?3)",
                params![kind, connection_id, database],
            )
            .map_err(db_err)?;
        }
        Ok(())
    }

    /// Forget everything about a connection (deleted, or pointed elsewhere).
    pub fn forget_connection(&self, connection_id: &str) -> Result<()> {
        self.conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM explorer WHERE connection_id = ?1",
                params![connection_id],
            )
            .map(|_| ())
            .map_err(db_err)
    }

    /// Forget what is cached about some databases of one connection, and its
    /// own entries (the list of databases and the rest not tied to one: they
    /// can name what is gone). `keep`: forget every named database *except*
    /// these (access went from "all" to a list); otherwise exactly `named`.
    pub fn forget_databases(
        &self,
        connection_id: &str,
        named: &[String],
        keep: Option<&[String]>,
    ) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let rows: Vec<String> = {
            let mut st = conn
                .prepare("SELECT DISTINCT database FROM explorer WHERE connection_id = ?1")
                .map_err(db_err)?;
            let rows = st
                .query_map(params![connection_id], |r| r.get::<_, String>(0))
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)?
        };
        let mut n = 0;
        for d in rows {
            let gone = d.is_empty() || named.contains(&d) || keep.is_some_and(|k| !k.contains(&d));
            if gone {
                n += conn
                    .execute(
                        "DELETE FROM explorer WHERE connection_id = ?1 AND database = ?2",
                        params![connection_id, d],
                    )
                    .map_err(db_err)?;
            }
        }
        Ok(n)
    }

    /// Forget every connection whose id starts with `prefix`, whatever the
    /// kind (databases, objects, columns, lineage…): the company's data when
    /// its access ends, including entries of connections already gone.
    pub fn forget_prefix(&self, prefix: &str) -> Result<usize> {
        let like = format!(
            "{}%",
            prefix
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        self.conn
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM explorer WHERE connection_id LIKE ?1 ESCAPE '\\'",
                params![like],
            )
            .map_err(db_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lineage_cached_before_redaction_goes_once_from_the_file() {
        let dir = std::env::temp_dir().join(format!("dbine-cache-redact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cache.db");
        {
            let c = ExplorerCache::open(&path).unwrap();
            for kind in [kinds::LINEAGE, kinds::LINEAGE_SOURCES, kinds::LINEAGE_SCAN] {
                c.put("c1", "db", kind, "k", "PWD=old-secret").unwrap();
            }
            c.put("c1", "db", kinds::OBJECTS, "", "[]").unwrap();
            c.conn
                .lock()
                .unwrap()
                .execute_batch("PRAGMA user_version = 0")
                .unwrap();
        }
        let c = ExplorerCache::open(&path).unwrap();
        for kind in [kinds::LINEAGE, kinds::LINEAGE_SOURCES, kinds::LINEAGE_SCAN] {
            assert_eq!(c.get("c1", "db", kind, "k").unwrap(), None);
        }
        assert!(c.get("c1", "db", kinds::OBJECTS, "").unwrap().is_some());
        for file in std::fs::read_dir(&dir).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            assert!(!bytes.windows(10).any(|w| w == b"old-secret"));
        }
        // Once only: what is cached from now on stays.
        c.put("c1", "db", kinds::LINEAGE, "k", "{}").unwrap();
        drop(c);
        let c = ExplorerCache::open(&path).unwrap();
        assert!(c.get("c1", "db", kinds::LINEAGE, "k").unwrap().is_some());
        drop(c);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeps_the_last_answer_per_entry() {
        let c = ExplorerCache::open_in_memory().unwrap();
        assert_eq!(c.get("c1", "", kinds::DATABASES, "").unwrap(), None);
        c.put("c1", "", kinds::DATABASES, "", r#"["a"]"#).unwrap();
        c.put("c1", "", kinds::DATABASES, "", r#"["a","b"]"#)
            .unwrap();
        c.put("c1", "a", kinds::OBJECTS, "", "[]").unwrap();
        c.put("c2", "", kinds::DATABASES, "", r#"["x"]"#).unwrap();
        assert_eq!(
            c.get("c1", "", kinds::DATABASES, "").unwrap().as_deref(),
            Some(r#"["a","b"]"#)
        );
        c.remove("c1", "a", kinds::OBJECTS, "").unwrap();
        assert_eq!(c.get("c1", "a", kinds::OBJECTS, "").unwrap(), None);
        c.forget_connection("c1").unwrap();
        assert_eq!(c.get("c1", "", kinds::DATABASES, "").unwrap(), None);
        assert_eq!(
            c.get("c2", "", kinds::DATABASES, "").unwrap().as_deref(),
            Some(r#"["x"]"#)
        );
    }

    #[test]
    fn reads_an_entry_with_its_time() {
        let c = ExplorerCache::open_in_memory().unwrap();
        assert_eq!(
            c.get_with_time("c1", "a", kinds::LINEAGE, "k").unwrap(),
            None
        );
        c.put("c1", "a", kinds::LINEAGE, "k", "{}").unwrap();
        let (payload, at) = c
            .get_with_time("c1", "a", kinds::LINEAGE, "k")
            .unwrap()
            .unwrap();
        assert_eq!(payload, "{}");
        assert!(chrono::DateTime::parse_from_rfc3339(&at).is_ok());
    }

    #[test]
    fn clears_lineage_kinds_without_touching_the_explorer() {
        let c = ExplorerCache::open_in_memory().unwrap();
        for conn in ["c1", "c2"] {
            c.put(conn, "a", kinds::OBJECTS, "", "[1]").unwrap();
            c.put(conn, "a", kinds::LINEAGE, "k", "{}").unwrap();
            c.put(conn, "b", kinds::LINEAGE, "k", "{}").unwrap();
            c.put(conn, "", kinds::LINEAGE_SOURCES, "m", "[]").unwrap();
            c.put(conn, "", kinds::LINEAGE_SCAN, "tenant", "{}")
                .unwrap();
        }
        let both = [kinds::LINEAGE, kinds::LINEAGE_SOURCES, kinds::LINEAGE_SCAN];
        // One database of one connection.
        c.remove_kinds(Some("c1"), Some("a"), &[kinds::LINEAGE])
            .unwrap();
        assert_eq!(c.get("c1", "a", kinds::LINEAGE, "k").unwrap(), None);
        assert!(c.get("c1", "b", kinds::LINEAGE, "k").unwrap().is_some());
        // One connection.
        c.remove_kinds(Some("c1"), None, &both).unwrap();
        assert_eq!(c.get("c1", "b", kinds::LINEAGE, "k").unwrap(), None);
        assert_eq!(c.get("c1", "", kinds::LINEAGE_SOURCES, "m").unwrap(), None);
        assert_eq!(
            c.get("c1", "", kinds::LINEAGE_SCAN, "tenant").unwrap(),
            None
        );
        assert!(c.get("c2", "a", kinds::LINEAGE, "k").unwrap().is_some());
        // Every connection.
        c.remove_kinds(None, None, &both).unwrap();
        assert_eq!(c.get("c2", "a", kinds::LINEAGE, "k").unwrap(), None);
        // The explorer's own entries survive all of it.
        assert!(c.get("c1", "a", kinds::OBJECTS, "").unwrap().is_some());
        assert!(c.get("c2", "a", kinds::OBJECTS, "").unwrap().is_some());
    }

    #[test]
    fn lists_a_databases_entries_of_some_kinds() {
        let c = ExplorerCache::open_in_memory().unwrap();
        c.put("c1", "a", "page", "tables", "[1]").unwrap();
        c.put("c1", "a", "page", "views", "[2]").unwrap();
        c.put("c1", "a", kinds::OBJECTS, "", "[3]").unwrap();
        c.put("c1", "a", kinds::COLUMNS, "t", "[4]").unwrap();
        c.put("c1", "b", "page", "tables", "[5]").unwrap();
        let mut got = c.payloads("c1", "a", &["page", kinds::OBJECTS]).unwrap();
        got.sort();
        assert_eq!(got, ["[1]", "[2]", "[3]"]);
        assert!(c.payloads("c2", "a", &["page"]).unwrap().is_empty());
    }

    #[test]
    fn forgetting_a_prefix_takes_every_kind_of_the_company_and_only_it() {
        let c = ExplorerCache::open_in_memory().unwrap();
        for conn in ["c1", "ent-x", "ent-y", "entx"] {
            for kind in [
                kinds::DATABASES,
                kinds::OBJECTS,
                kinds::COLUMNS,
                "lineage",
                "lineage_sources",
            ] {
                c.put(conn, "db", kind, "i", "{}").unwrap();
            }
        }
        assert_eq!(c.forget_prefix("ent-").unwrap(), 10);
        assert_eq!(c.forget_prefix("ent-").unwrap(), 0);
        assert!(c.get("ent-x", "db", "lineage", "i").unwrap().is_none());
        assert!(c.get("c1", "db", "lineage_sources", "i").unwrap().is_some());
        assert!(c.get("entx", "db", kinds::OBJECTS, "i").unwrap().is_some());
    }

    #[test]
    fn forgetting_databases_leaves_the_others_and_other_connections() {
        let c = ExplorerCache::open_in_memory().unwrap();
        for conn in ["ent-a", "ent-b"] {
            c.put(conn, "", kinds::DATABASES, "", r#"["d1","d2"]"#)
                .unwrap();
            for d in ["d1", "d2", "d3"] {
                c.put(conn, d, kinds::OBJECTS, "", "[]").unwrap();
            }
        }
        let d1 = vec!["d1".to_string()];
        c.forget_databases("ent-a", &d1, None).unwrap();
        assert_eq!(c.get("ent-a", "d1", kinds::OBJECTS, "").unwrap(), None);
        assert_eq!(c.get("ent-a", "", kinds::DATABASES, "").unwrap(), None);
        assert!(c.get("ent-a", "d2", kinds::OBJECTS, "").unwrap().is_some());
        for d in ["d1", "d2", "d3"] {
            assert!(c.get("ent-b", d, kinds::OBJECTS, "").unwrap().is_some());
        }
        assert!(c.get("ent-b", "", kinds::DATABASES, "").unwrap().is_some());
        // Access went to [d2]: everything else of ent-b goes.
        c.forget_databases("ent-b", &[], Some(&["d2".to_string()]))
            .unwrap();
        assert!(c.get("ent-b", "d2", kinds::OBJECTS, "").unwrap().is_some());
        assert_eq!(c.get("ent-b", "d3", kinds::OBJECTS, "").unwrap(), None);
        assert_eq!(c.get("ent-b", "d1", kinds::OBJECTS, "").unwrap(), None);
    }
}
