//! Native backups (docs/backups.md): Qdrant's snapshots. A snapshot is a
//! file in the server's snapshots folder (`storage.snapshots_path`,
//! `/qdrant/snapshots` in the Docker image), of one collection (`POST
//! /collections/<c>/snapshots`) or of the whole storage (`POST /snapshots`).
//!
//! The server has one database, so the tab opens from the connection
//! (`server_wide`). An entry's id is `<collection>/<snapshot>` (Qdrant
//! allows no `/` in either name), or the snapshot's name alone for a full
//! one. A collection snapshot is restored with `PUT
//! /collections/<c>/snapshots/recover` from its file in the snapshots
//! folder, into the same collection or a new one; a typed `file://`,
//! `http://` or `https://` location is passed as it is. A full snapshot
//! can only be restored when the server starts (`--storage-snapshot`), so
//! it's listed but not restorable. Downloading is a `GET` of the snapshot
//! (its URL is the entry's location); the Backups tab has no download.

use crate::collection::seg;
use crate::QdrantSession;
use dbine_driver::{BackupAction, BackupEntry, BackupSpec, Error, Field, FieldKind, Result};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// Where the Docker image keeps its snapshots.
pub const DOCKER_SNAPSHOTS: &str = "/qdrant/snapshots";

pub fn spec() -> BackupSpec {
    BackupSpec {
        backup_options: vec![
            Field::new("collection", "Colección", FieldKind::Text)
                .placeholder("vacío = todo el almacenamiento")
                .help("El snapshot de una colección se restaura desde DBine; el de todo el almacenamiento (todas las colecciones y alias), solo al arrancar el servidor."),
            Field::new("wait", "Esperar a que termine", FieldKind::Bool).default_value("true"),
        ],
        restore: true,
        restore_options: vec![
            Field::new("snapshots_path", "Carpeta de snapshots del servidor", FieldKind::Text)
                .default_value(DOCKER_SNAPSHOTS)
                .help("storage.snapshots_path de la configuración de Qdrant; en la imagen de Docker es /qdrant/snapshots. Qdrant lee el archivo del snapshot de ahí."),
            Field::new(
                "priority",
                "Fuente de verdad en un cluster",
                FieldKind::Select(vec![
                    ("snapshot", "El snapshot"),
                    ("replica", "Las otras réplicas"),
                    ("no_sync", "Sin sincronizar"),
                ]),
            )
            .default_value("snapshot")
            .help("Con varias réplicas: qué datos quedan después de restaurar. En un solo nodo da lo mismo."),
            Field::new("wait", "Esperar a que termine", FieldKind::Bool).default_value("true"),
        ],
        delete: true,
        history: true,
        server_wide: true,
        script_database: "",
        note: "Los snapshots quedan en la carpeta de snapshots del servidor (storage.snapshots_path; /qdrant/snapshots en la imagen de Docker). El de una colección se restaura en esa colección o en una nueva; el de todo el almacenamiento, solo al arrancar Qdrant con --storage-snapshot. Para descargar uno, pedí la URL que figura como ubicación con la clave de API.",
    }
}

fn opt<'a>(options: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    options.get(key).map(|v| v.trim()).unwrap_or_default()
}

fn wait(options: &BTreeMap<String, String>) -> &'static str {
    match opt(options, "wait") {
        "false" => "?wait=false",
        _ => "?wait=true",
    }
}

/// A collection or snapshot name Qdrant could have made.
fn valid(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.chars().any(char::is_control)
}

/// A typed location the server fetches the snapshot from.
fn is_location(source: &str) -> bool {
    ["file://", "http://", "https://"]
        .iter()
        .any(|p| source.starts_with(p))
}

/// An entry's id → `(collection, snapshot)`; `None` for a full snapshot.
fn parse_source(source: &str) -> Result<(Option<&str>, &str)> {
    let s = source.trim();
    let bad = || {
        Error::Query(format!(
            "'{source}' no es un snapshot: tiene que ser <colección>/<snapshot>, o el nombre de un snapshot de todo el almacenamiento"
        ))
    };
    if is_location(s) {
        return Err(bad());
    }
    match s.split_once('/') {
        Some((c, snap)) if valid(c) && valid(snap) => Ok((Some(c), snap)),
        Some(_) => Err(bad()),
        None if valid(s) => Ok((None, s)),
        None => Err(bad()),
    }
}

/// `{"location": …, "priority": …}`.
fn recover_body(location: &str, priority: &str) -> String {
    J::Obj(vec![
        ("location".into(), J::Str(location.to_string())),
        ("priority".into(), J::Str(priority.to_string())),
    ])
    .pretty()
}

pub fn script(action: &BackupAction) -> Result<String> {
    match action {
        BackupAction::Backup { options, .. } => match opt(options, "collection") {
            "" => Ok(format!("POST /snapshots{}\n", wait(options))),
            c if valid(c) => Ok(format!(
                "POST /collections/{}/snapshots{}\n",
                seg(c),
                wait(options)
            )),
            c => Err(Error::Query(format!(
                "'{c}' no es un nombre de colección válido"
            ))),
        },
        BackupAction::Restore {
            source,
            database,
            options,
        } => {
            let priority = match opt(options, "priority") {
                "" => "snapshot",
                p @ ("snapshot" | "replica" | "no_sync") => p,
                p => {
                    return Err(Error::Query(format!(
                        "'{p}' no es una prioridad de Qdrant: snapshot, replica o no_sync"
                    )))
                }
            };
            // The tab's only database means "the snapshot's own collection".
            let target = database
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty() && *d != "default");
            let source = source.trim();
            let (into, location) = if is_location(source) {
                let into = target.ok_or_else(|| {
                    Error::Query("Elegí la colección en la que restaurar el snapshot".into())
                })?;
                (into.to_string(), source.to_string())
            } else {
                let (collection, snapshot) = parse_source(source)?;
                let Some(collection) = collection else {
                    return Err(Error::Unsupported(
                        "Qdrant restaura un snapshot de todo el almacenamiento solo al arrancar el servidor (qdrant --storage-snapshot <archivo>), no desde la API".into(),
                    ));
                };
                let folder = match opt(options, "snapshots_path") {
                    "" => DOCKER_SNAPSHOTS,
                    f => f,
                }
                .trim_end_matches('/');
                let folder = if folder.starts_with('/') {
                    folder.to_string()
                } else {
                    format!("/{folder}")
                };
                (
                    target.unwrap_or(collection).to_string(),
                    format!("file://{folder}/{}/{}", seg(collection), seg(snapshot)),
                )
            };
            if !valid(&into) {
                return Err(Error::Query(format!(
                    "'{into}' no es un nombre de colección válido"
                )));
            }
            Ok(format!(
                "PUT /collections/{}/snapshots/recover{}\n{}\n",
                seg(&into),
                wait(options),
                recover_body(&location, priority)
            ))
        }
        BackupAction::Delete { source } => match parse_source(source)? {
            (Some(c), snap) => Ok(format!(
                "DELETE /collections/{}/snapshots/{}?wait=true\n",
                seg(c),
                seg(snap)
            )),
            (None, snap) => Ok(format!("DELETE /snapshots/{}?wait=true\n", seg(snap))),
        },
    }
}

/// The entries of a collection's snapshots (`GET /collections/<c>/snapshots`)
/// or, with `collection` `None`, of the full ones (`GET /snapshots`).
pub fn entries(base: &str, collection: Option<&str>, list: &J) -> Vec<BackupEntry> {
    let mut out = Vec::new();
    for s in list.as_arr().unwrap_or_default() {
        let Some(name) = s.get("name").and_then(J::as_str) else {
            continue;
        };
        let mut details = Vec::new();
        if let Some(sum) = s.get("checksum").and_then(J::as_str) {
            details.push(("Checksum (SHA-256)".to_string(), sum.to_string()));
        }
        let (id, path) = match collection {
            Some(c) => (
                format!("{c}/{name}"),
                format!("/collections/{}/snapshots/{}", seg(c), seg(name)),
            ),
            None => (name.to_string(), format!("/snapshots/{}", seg(name))),
        };
        out.push(BackupEntry {
            id,
            database: collection.map(str::to_string),
            kind: Some(
                if collection.is_some() {
                    "snapshot"
                } else {
                    "snapshot completo"
                }
                .into(),
            ),
            started: s
                .get("creation_time")
                .and_then(J::as_str)
                .map(str::to_string),
            finished: None,
            size: s.get("size").and_then(J::as_u64),
            location: Some(format!("{base}{path}")),
            status: None,
            details,
            restorable: collection.is_some(),
        });
    }
    out
}

impl QdrantSession {
    /// Every snapshot: the full ones and each collection's, newest first.
    pub(crate) async fn snapshot_list(&self) -> Result<Vec<BackupEntry>> {
        let mut all = Vec::new();
        // A key scoped to some collections can't list the full ones.
        if let Ok(list) = self.get("/snapshots").await {
            all.extend(entries(&self.base, None, &list));
        }
        let collections = self.get("/collections").await?;
        for c in collections
            .get("collections")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|c| c.get("name").and_then(J::as_str))
        {
            let list = self
                .get(&format!("/collections/{}/snapshots", seg(c)))
                .await?;
            all.extend(entries(&self.base, Some(c), &list));
        }
        all.sort_by(|a, b| b.started.cmp(&a.started));
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_spec() {
        let s = spec();
        assert!(s.restore && s.delete && s.history && s.server_wide);
        let keys: Vec<&str> = s.backup_options.iter().map(|f| f.key).collect();
        assert_eq!(keys, ["collection", "wait"]);
        let keys: Vec<&str> = s.restore_options.iter().map(|f| f.key).collect();
        assert_eq!(keys, ["snapshots_path", "priority", "wait"]);
        assert!(!s.note.is_empty());
    }

    #[test]
    fn backup_scripts() {
        let s = script(&BackupAction::Backup {
            database: None,
            options: opts(&[("collection", "my docs"), ("wait", "true")]),
        })
        .unwrap();
        assert_eq!(s, "POST /collections/my%20docs/snapshots?wait=true\n");
        let s = script(&BackupAction::Backup {
            database: None,
            options: opts(&[("wait", "false")]),
        })
        .unwrap();
        assert_eq!(s, "POST /snapshots?wait=false\n");
        assert!(script(&BackupAction::Backup {
            database: None,
            options: opts(&[("collection", "a/b")]),
        })
        .is_err());
    }

    #[test]
    fn restore_scripts() {
        // Into the same collection, from its file in the snapshots folder.
        let s = script(&BackupAction::Restore {
            source: "demo/demo-1-2026-11-28-22-10-09.snapshot".into(),
            database: Some("demo".into()),
            options: opts(&[]),
        })
        .unwrap();
        assert_eq!(
            s,
            "PUT /collections/demo/snapshots/recover?wait=true\n{\n  \"location\": \"file:///qdrant/snapshots/demo/demo-1-2026-11-28-22-10-09.snapshot\",\n  \"priority\": \"snapshot\"\n}\n"
        );
        // Into a new one, with another folder and priority; the tab's
        // "default" database means the snapshot's own collection.
        let s = script(&BackupAction::Restore {
            source: "demo/s.snapshot".into(),
            database: Some("demo copy".into()),
            options: opts(&[
                ("snapshots_path", "/data/snaps/"),
                ("priority", "replica"),
                ("wait", "false"),
            ]),
        })
        .unwrap();
        assert!(
            s.starts_with("PUT /collections/demo%20copy/snapshots/recover?wait=false\n"),
            "{s}"
        );
        assert!(s.contains("\"file:///data/snaps/demo/s.snapshot\""), "{s}");
        assert!(s.contains("\"priority\": \"replica\""), "{s}");
        let s = script(&BackupAction::Restore {
            source: "demo/s.snapshot".into(),
            database: Some("default".into()),
            options: opts(&[]),
        })
        .unwrap();
        assert!(
            s.starts_with("PUT /collections/demo/snapshots/recover"),
            "{s}"
        );
        // A typed location, into the collection the tab says.
        let s = script(&BackupAction::Restore {
            source: "https://backups.example.com/demo.snapshot".into(),
            database: Some("restored".into()),
            options: opts(&[]),
        })
        .unwrap();
        assert!(
            s.starts_with("PUT /collections/restored/snapshots/recover?wait=true\n"),
            "{s}"
        );
        assert!(
            s.contains("\"location\": \"https://backups.example.com/demo.snapshot\""),
            "{s}"
        );
        assert!(script(&BackupAction::Restore {
            source: "file:///x.snapshot".into(),
            database: None,
            options: opts(&[]),
        })
        .is_err());
        // A full snapshot only restores when the server starts.
        let e = script(&BackupAction::Restore {
            source: "full-snapshot-2026-11-28.snapshot".into(),
            database: None,
            options: opts(&[]),
        })
        .unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.contains("--storage-snapshot")),
            "{e:?}"
        );
        // A priority that isn't Qdrant's is refused.
        assert!(script(&BackupAction::Restore {
            source: "demo/s.snapshot".into(),
            database: None,
            options: opts(&[("priority", "x\"y")]),
        })
        .is_err());
    }

    #[test]
    fn delete_scripts() {
        assert_eq!(
            script(&BackupAction::Delete {
                source: "demo/s 1.snapshot".into()
            })
            .unwrap(),
            "DELETE /collections/demo/snapshots/s%201.snapshot?wait=true\n"
        );
        assert_eq!(
            script(&BackupAction::Delete {
                source: "full-1.snapshot".into()
            })
            .unwrap(),
            "DELETE /snapshots/full-1.snapshot?wait=true\n"
        );
        for bad in ["", "a/", "/b", "a/b/c", "http://x/y"] {
            assert!(
                script(&BackupAction::Delete { source: bad.into() }).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn history_entries() {
        let list = J::parse(r#"[{"name":"demo-1.snapshot","creation_time":"2026-11-28T22:10:09","size":147456,"checksum":"11f4"}]"#).unwrap();
        let e = entries("http://127.0.0.1:6333", Some("demo"), &list);
        assert_eq!(e.len(), 1);
        let e = &e[0];
        assert_eq!(e.id, "demo/demo-1.snapshot");
        assert_eq!(e.database.as_deref(), Some("demo"));
        assert_eq!(e.kind.as_deref(), Some("snapshot"));
        assert_eq!(e.started.as_deref(), Some("2026-11-28T22:10:09"));
        assert_eq!(e.size, Some(147_456));
        assert_eq!(
            e.location.as_deref(),
            Some("http://127.0.0.1:6333/collections/demo/snapshots/demo-1.snapshot")
        );
        assert!(e.restorable);
        assert!(e
            .details
            .iter()
            .any(|(k, v)| k == "Checksum (SHA-256)" && v == "11f4"));
        let full = entries(
            "http://h:6333",
            None,
            &J::parse(r#"[{"name":"full-1.snapshot","size":10}]"#).unwrap(),
        );
        assert_eq!(full[0].id, "full-1.snapshot");
        assert_eq!(full[0].database, None);
        assert!(!full[0].restorable);
        assert_eq!(
            full[0].location.as_deref(),
            Some("http://h:6333/snapshots/full-1.snapshot")
        );
    }
}
