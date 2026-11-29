//! Native backups (docs/backups.md): Milvus 3.0's snapshots. A snapshot is
//! of one collection (`snapshots/create` with a name), kept in the
//! server's object storage until it's dropped (`snapshots/drop`), and
//! restored into a new collection (`snapshots/restore`, a job:
//! `jobs/snapshot/list`). An entry's id is `<collection>/<snapshot>`.
//!
//! Before 3.0 there are no snapshots: a collection is backed up with the
//! separate milvus-backup tool, and the requests are refused with that
//! reason (see [`crate::too_old`]).

use crate::{MilvusSession, PREFIX};
use dbine_driver::{BackupAction, BackupEntry, BackupSpec, Error, Field, FieldKind, Result};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

pub fn spec() -> BackupSpec {
    BackupSpec {
        backup_options: vec![
            Field::new("collection", "Colección", FieldKind::Text)
                .required()
                .help("Milvus hace el snapshot de una colección por vez."),
            Field::new("name", "Nombre del snapshot", FieldKind::Text)
                .placeholder("vacío = <colección>_<fecha y hora>")
                .help("Único en la colección: letras, dígitos y _."),
            Field::new("description", "Descripción", FieldKind::Text),
        ],
        restore: true,
        restore_options: vec![Field::new("target", "Colección nueva", FieldKind::Text)
            .placeholder("vacío = <colección>_<snapshot>")
            .help("Milvus restaura un snapshot en una colección nueva, que no tiene que existir; la original queda como está.")],
        delete: true,
        history: true,
        server_wide: false,
        script_database: "",
        note: "Los snapshots son de Milvus 3.0 en adelante: quedan en el almacenamiento de objetos del servidor hasta que se borran, y se restauran en una colección nueva. En Milvus 2.x no existen; una colección se respalda con la herramienta aparte milvus-backup.",
    }
}

fn opt<'a>(options: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    options.get(key).map(|v| v.trim()).unwrap_or_default()
}

/// A name Milvus takes: letters, digits and `_`, not starting with a
/// digit.
fn valid(name: &str) -> bool {
    let mut c = name.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// A collection's name, checked.
fn collection_name(name: &str) -> Result<&str> {
    if valid(name) {
        return Ok(name);
    }
    Err(Error::Query(format!(
        "«{name}» no es un nombre válido de colección en Milvus: letras, dígitos y _, sin empezar con un dígito."
    )))
}

/// A snapshot's name, checked.
fn snapshot_name(name: &str) -> Result<&str> {
    if valid(name) {
        return Ok(name);
    }
    Err(Error::Query(format!(
        "«{name}» no es un nombre válido de snapshot en Milvus: letras, dígitos y _, sin empezar con un dígito."
    )))
}

/// An entry's id → `(collection, snapshot)`.
fn parse_source(source: &str) -> Result<(&str, &str)> {
    match source.trim().split_once('/') {
        Some((c, s)) if valid(c) && valid(s) => Ok((c, s)),
        _ => Err(Error::Query(format!(
            "«{source}» no es un snapshot de Milvus: tiene que ser <colección>/<snapshot>."
        ))),
    }
}

fn request(endpoint: &str, body: Obj) -> String {
    format!("POST {PREFIX}/{endpoint}\n{}", J::Obj(body).pretty())
}

fn s(v: &str) -> J {
    J::Str(v.into())
}

/// The requests for `action`; `now`: the time a snapshot without a name
/// is named after (`YYYYMMDD_HHMMSS`).
pub fn script_at(action: &BackupAction, now: &str) -> Result<String> {
    match action {
        BackupAction::Backup { database, options } => {
            let c = opt(options, "collection");
            if c.is_empty() {
                return Err(Error::Query(
                    "Milvus hace el snapshot de una colección: elegí cuál.".into(),
                ));
            }
            let c = collection_name(c)?;
            let name = match opt(options, "name") {
                "" => format!("{c}_{now}"),
                n => snapshot_name(n)?.to_string(),
            };
            let mut body: Obj = Vec::new();
            if let Some(db) = database.as_deref().filter(|d| !d.is_empty()) {
                body.push(("dbName".into(), s(db)));
            }
            body.push(("collectionName".into(), s(c)));
            body.push(("snapshotName".into(), s(&name)));
            let d = opt(options, "description");
            if !d.is_empty() {
                body.push(("description".into(), s(d)));
            }
            Ok(request("snapshots/create", body))
        }
        BackupAction::Restore {
            source,
            database,
            options,
        } => {
            let (c, snap) = parse_source(source)?;
            let target = match opt(options, "target") {
                "" => format!("{c}_{snap}"),
                t => collection_name(t)?.to_string(),
            };
            let mut body: Obj = Vec::new();
            if let Some(db) = database.as_deref().filter(|d| !d.is_empty()) {
                body.push(("dbName".into(), s(db)));
            }
            body.push(("snapshotName".into(), s(snap)));
            body.push(("sourceCollectionName".into(), s(c)));
            body.push(("targetCollectionName".into(), s(&target)));
            Ok(request("snapshots/restore", body))
        }
        BackupAction::Delete { source } => {
            let (c, snap) = parse_source(source)?;
            Ok(request(
                "snapshots/drop",
                vec![
                    ("collectionName".into(), s(c)),
                    ("snapshotName".into(), s(snap)),
                ],
            ))
        }
    }
}

pub fn script(action: &BackupAction) -> Result<String> {
    script_at(
        action,
        &chrono::Utc::now().format("%Y%m%d_%H%M%S").to_string(),
    )
}

/// Unix milliseconds → ISO 8601 (UTC).
fn iso(ms: Option<i64>) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms?).map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// The entries of collection `c` in database `db`: `list`, its
/// `snapshots/list` answer (the names and their summaries).
pub fn entries(db: &str, c: &str, list: &J) -> Vec<BackupEntry> {
    list.get("snapshotSummaries")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|x| {
            let name = x.get("name")?.text();
            let mut details = vec![("Colección".to_string(), c.to_string())];
            if let Some(d) = x.get("description").map(J::text).filter(|d| !d.is_empty()) {
                details.push(("Descripción".into(), d));
            }
            Some(BackupEntry {
                id: format!("{c}/{name}"),
                database: Some(db.to_string()),
                kind: Some("snapshot".into()),
                started: iso(crate::monitor::num(x.get("createUtcTs")).map(|v| v as i64)),
                status: Some("completo".into()),
                details,
                restorable: true,
                ..Default::default()
            })
        })
        .collect()
}

impl MilvusSession {
    pub(crate) async fn snapshot_list(&self, database: Option<&str>) -> Result<Vec<BackupEntry>> {
        if let Some(why) = crate::too_old(&self.version, self.major, "snapshots/list") {
            return Err(Error::Unsupported(why));
        }
        let db = database
            .filter(|d| !d.is_empty())
            .unwrap_or(&self.database)
            .to_string();
        let names = {
            let list = self
                .send(&format!("{PREFIX}/collections/list"), "{}", &db)
                .await?;
            list.get("data")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .map(J::text)
                .collect::<Vec<_>>()
        };
        let mut out = Vec::new();
        for c in names {
            let body = crate::named(&c).compact();
            if let Ok(list) = self
                .send(&format!("{PREFIX}/snapshots/list"), &body, &db)
                .await
            {
                out.extend(entries(&db, &c, &list));
            }
        }
        out.sort_by(|a, b| b.started.cmp(&a.started));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn body(script: &str) -> (String, String) {
        let (l, b) = script.split_once('\n').unwrap();
        (l.to_string(), J::parse(b).unwrap().compact())
    }

    #[test]
    fn backup_restore_and_delete() {
        let now = "20261129_071000";
        let b = script_at(
            &BackupAction::Backup {
                database: Some("ventas".into()),
                options: map(&[("collection", "docs"), ("description", "antes")]),
            },
            now,
        )
        .unwrap();
        assert_eq!(
            body(&b),
            (
                "POST /v2/vectordb/snapshots/create".into(),
                r#"{"dbName":"ventas","collectionName":"docs","snapshotName":"docs_20261129_071000","description":"antes"}"#.into()
            )
        );
        assert!(script_at(
            &BackupAction::Backup {
                database: None,
                options: map(&[])
            },
            now
        )
        .is_err());
        assert!(script_at(
            &BackupAction::Backup {
                database: None,
                options: map(&[("collection", "docs"), ("name", "1bad")])
            },
            now
        )
        .is_err());
        let r = script_at(
            &BackupAction::Restore {
                source: "docs/s1".into(),
                database: None,
                options: map(&[]),
            },
            now,
        )
        .unwrap();
        assert_eq!(
            body(&r).1,
            r#"{"snapshotName":"s1","sourceCollectionName":"docs","targetCollectionName":"docs_s1"}"#
        );
        let r = script_at(
            &BackupAction::Restore {
                source: "docs/s1".into(),
                database: Some("ventas".into()),
                options: map(&[("target", "docs_copia")]),
            },
            now,
        )
        .unwrap();
        assert!(body(&r)
            .1
            .contains(r#""targetCollectionName":"docs_copia""#));
        let d = script_at(
            &BackupAction::Delete {
                source: "docs/s1".into(),
            },
            now,
        )
        .unwrap();
        assert_eq!(
            body(&d),
            (
                "POST /v2/vectordb/snapshots/drop".into(),
                r#"{"collectionName":"docs","snapshotName":"s1"}"#.into()
            )
        );
        assert!(script_at(
            &BackupAction::Delete {
                source: "s1".into()
            },
            now
        )
        .is_err());
    }

    #[test]
    fn a_collections_snapshots() {
        let list = J::parse(r#"{"code":0,"data":["s1"],"snapshotSummaries":[{"createTs":4707,"createUtcTs":1795936589323,"description":"prueba","name":"s1"}]}"#).unwrap();
        let e = entries("default", "docs", &list);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].id, "docs/s1");
        assert_eq!(e[0].started.as_deref(), Some("2026-11-29T07:16:29Z"));
        assert!(e[0].restorable);
        assert!(e[0]
            .details
            .contains(&("Descripción".into(), "prueba".into())));
    }
}
