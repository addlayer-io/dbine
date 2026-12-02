//! Native backups (docs/backups.md): Weaviate's backup modules
//! (`backup-filesystem`, `backup-s3`, `backup-gcs`, `backup-azure`), each a
//! backend of `/v1/backups/<backend>`. A backup holds every collection, or
//! those it includes (`include`) or leaves out (`exclude`), with their
//! objects, vectors and tenants.
//!
//! - Making one is `POST /v1/backups/<backend>` with its id; Weaviate makes it
//!   in the background, so the script asks for its status right after
//!   (`GET /v1/backups/<backend>/<id>`).
//! - Restoring is `POST /v1/backups/<backend>/<id>/restore`, into
//!   collections that don't exist (Weaviate restores each with its own
//!   name), then its status.
//! - "Borrar" cancels a backup that is still running (`DELETE
//!   /v1/backups/<backend>/<id>`): Weaviate has no call that deletes a
//!   finished one, whose files stay in the backend.
//!
//! The server has one database, so the tab opens from the connection
//! (`server_wide`). An entry's id is `<backend>/<id>`.

use crate::WeaviateSession;
use dbine_driver::{BackupAction, BackupEntry, BackupSpec, Error, Field, FieldKind, Result};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// Weaviate's backends, as `/v1/backups/<backend>` names them.
pub const BACKENDS: [&str; 4] = ["filesystem", "s3", "gcs", "azure"];

pub fn spec() -> BackupSpec {
    let backend = || {
        Field::new(
            "backend",
            "Destino",
            FieldKind::Select(vec![
                ("filesystem", "Disco del servidor (backup-filesystem)"),
                ("s3", "Amazon S3 (backup-s3)"),
                ("gcs", "Google Cloud Storage (backup-gcs)"),
                ("azure", "Azure Blob Storage (backup-azure)"),
            ]),
        )
        .default_value("filesystem")
        .help("El módulo de backups que tiene activo el servidor (ENABLE_MODULES); Propiedades lista los suyos.")
    };
    BackupSpec {
        backup_options: vec![
            backend(),
            Field::new("id", "Nombre del backup", FieldKind::Text)
                .placeholder("vacío = dbine-<fecha y hora>")
                .help("Letras minúsculas, números, - y _; no puede repetir el de otro backup del mismo destino."),
            Field::new("include", "Colecciones", FieldKind::Text)
                .placeholder("vacío = todas")
                .help("Las colecciones del backup, separadas por comas."),
            Field::new("exclude", "Colecciones excluidas", FieldKind::Text)
                .help("Las que quedan afuera, separadas por comas (no se combina con «Colecciones»)."),
        ],
        restore: true,
        restore_options: vec![
            backend(),
            Field::new("include", "Colecciones", FieldKind::Text)
                .placeholder("vacío = todas las del backup")
                .help("Las colecciones a restaurar, separadas por comas. Ninguna puede existir en el servidor."),
            Field::new("exclude", "Colecciones excluidas", FieldKind::Text)
                .help("Las del backup que no se restauran, separadas por comas."),
        ],
        delete: true,
        history: true,
        server_wide: true,
        script_database: "",
        note: "Weaviate hace cada backup en segundo plano, con sus módulos de backups (backup-filesystem guarda en BACKUP_FILESYSTEM_PATH del servidor). Restaura cada colección con su nombre, y solo si no existe: borrala antes o excluila. «Borrar» cancela un backup que todavía corre; uno terminado queda en el destino, y se borra ahí.",
    }
}

fn opt<'a>(options: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    options.get(key).map(|v| v.trim()).unwrap_or_default()
}

fn backend_of(options: &BTreeMap<String, String>) -> Result<&str> {
    match opt(options, "backend") {
        "" => Ok("filesystem"),
        b if BACKENDS.contains(&b) => Ok(b),
        b => Err(Error::Query(format!(
            "«{b}» no es un destino de backups de Weaviate: filesystem, s3, gcs o azure."
        ))),
    }
}

/// A backup id as Weaviate takes it.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The collections of a comma-separated option.
fn names(options: &BTreeMap<String, String>, key: &str) -> Result<Vec<String>> {
    opt(options, key)
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(crate::ddl::class_name)
        .collect()
}

/// `{"id"?, "include"?, "exclude"?}`.
fn body(id: Option<&str>, include: Vec<String>, exclude: Vec<String>) -> Result<String> {
    if !include.is_empty() && !exclude.is_empty() {
        return Err(Error::Query(
            "Weaviate toma «Colecciones» o «Colecciones excluidas», no las dos.".into(),
        ));
    }
    let list = |v: Vec<String>| J::Arr(v.into_iter().map(J::Str).collect());
    let mut o = Vec::new();
    if let Some(id) = id {
        o.push(("id".to_string(), J::Str(id.to_string())));
    }
    if !include.is_empty() {
        o.push(("include".into(), list(include)));
    }
    if !exclude.is_empty() {
        o.push(("exclude".into(), list(exclude)));
    }
    Ok(J::Obj(o).pretty())
}

/// An entry's id → `(backend, id)`.
fn parse_source(source: &str) -> Result<(&str, &str)> {
    let s = source.trim();
    match s.split_once('/') {
        Some((b, id)) if BACKENDS.contains(&b) && valid_id(id) => Ok((b, id)),
        _ => Err(Error::Query(format!(
            "«{source}» no es un backup de Weaviate: tiene que ser <destino>/<nombre>, por ejemplo filesystem/dbine-20261129-101500."
        ))),
    }
}

/// The script of `action`; `now` names a backup without a name.
pub fn script(action: &BackupAction, now: chrono::DateTime<chrono::Utc>) -> Result<String> {
    match action {
        BackupAction::Backup { options, .. } => {
            let backend = backend_of(options)?;
            let id = match opt(options, "id") {
                "" => format!("dbine-{}", now.format("%Y%m%d-%H%M%S")),
                id if valid_id(id) => id.to_string(),
                id => {
                    return Err(Error::Query(format!(
                        "«{id}» no es un nombre de backup válido: Weaviate acepta letras minúsculas, números, - y _."
                    )))
                }
            };
            let body = body(
                Some(&id),
                names(options, "include")?,
                names(options, "exclude")?,
            )?;
            Ok(format!(
                "POST /v1/backups/{backend}\n{body}\n\nGET /v1/backups/{backend}/{id}\n"
            ))
        }
        BackupAction::Restore {
            source,
            database,
            options,
        } => {
            let (backend, id) = parse_source(source)?;
            if let Some(d) = database
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty() && *d != "default")
            {
                return Err(Error::Unsupported(format!(
                    "Weaviate restaura cada colección con el nombre que tenía, no en «{d}»: elegí las colecciones en «Colecciones»."
                )));
            }
            let body = body(None, names(options, "include")?, names(options, "exclude")?)?;
            Ok(format!(
                "POST /v1/backups/{backend}/{id}/restore\n{body}\n\nGET /v1/backups/{backend}/{id}/restore\n"
            ))
        }
        BackupAction::Delete { source } => {
            let (backend, id) = parse_source(source)?;
            Ok(format!("DELETE /v1/backups/{backend}/{id}\n"))
        }
    }
}

/// GiB, as Weaviate reports a backup's size, in bytes.
fn bytes(v: Option<&J>) -> Option<u64> {
    let gib = match v? {
        J::Num(n) => n.as_f64()?,
        _ => return None,
    };
    (gib.is_finite() && gib >= 0.0).then(|| (gib * 1024.0 * 1024.0 * 1024.0).round() as u64)
}

/// The entries of `GET /v1/backups/<backend>`; `folder`: where a
/// filesystem backend keeps them.
pub fn entries(backend: &str, folder: Option<&str>, list: &J) -> Vec<BackupEntry> {
    let mut out = Vec::new();
    for b in list.as_arr().unwrap_or_default() {
        let Some(id) = b.get("id").and_then(J::as_str) else {
            continue;
        };
        let classes: Vec<String> = b
            .get("classes")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(J::text)
            .collect();
        let mut details = vec![("Destino".to_string(), backend.to_string())];
        if !classes.is_empty() {
            details.push(("Colecciones".into(), classes.join(", ")));
        }
        if let Some(e) = b.get("error").and_then(J::as_str).filter(|e| !e.is_empty()) {
            details.push(("Error".into(), e.to_string()));
        }
        let status = b.get("status").and_then(J::as_str).map(str::to_string);
        out.push(BackupEntry {
            id: format!("{backend}/{id}"),
            database: None,
            kind: Some(
                if classes.len() == 1 {
                    "backup de una colección"
                } else {
                    "backup"
                }
                .into(),
            ),
            started: b.get("startedAt").and_then(J::as_str).map(str::to_string),
            finished: b.get("completedAt").and_then(J::as_str).map(str::to_string),
            size: bytes(b.get("size")),
            location: Some(match (backend, folder) {
                ("filesystem", Some(f)) => format!("{}/{id}", f.trim_end_matches('/')),
                _ => format!("{backend}: {id}"),
            }),
            restorable: status.as_deref() == Some("SUCCESS"),
            status,
            details,
        });
    }
    out
}

impl WeaviateSession {
    /// Every backup of every backend the server has, newest first.
    pub(crate) async fn backup_list(&self) -> Result<Vec<BackupEntry>> {
        let meta = self.get("/v1/meta").await?;
        let mut all = Vec::new();
        for backend in BACKENDS {
            let Some(module) = meta.at(&["modules", &format!("backup-{backend}")]) else {
                continue;
            };
            let list = self.get(&format!("/v1/backups/{backend}")).await?;
            let folder = module.get("backupsPath").and_then(J::as_str);
            all.extend(entries(backend, folder, &list));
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

    fn now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-11-29T10:15:00Z")
            .unwrap()
            .into()
    }

    fn compact(script: &str, i: usize) -> (String, String) {
        let unit = script.split("\n\n").nth(i).unwrap();
        let (line, body) = unit.split_once('\n').unwrap_or((unit, ""));
        let body = match body.trim() {
            "" => String::new(),
            b => J::parse(b).unwrap().compact(),
        };
        (line.to_string(), body)
    }

    #[test]
    fn a_backup_and_its_status() {
        let s = script(
            &BackupAction::Backup {
                database: None,
                options: opts(&[("include", "Article, Book")]),
            },
            now(),
        )
        .unwrap();
        assert_eq!(
            compact(&s, 0),
            (
                "POST /v1/backups/filesystem".into(),
                r#"{"id":"dbine-20261129-101500","include":["Article","Book"]}"#.into()
            )
        );
        assert_eq!(
            compact(&s, 1).0,
            "GET /v1/backups/filesystem/dbine-20261129-101500"
        );
        let s = script(
            &BackupAction::Backup {
                database: None,
                options: opts(&[("backend", "s3"), ("id", "nightly_1"), ("exclude", "Tmp")]),
            },
            now(),
        )
        .unwrap();
        assert_eq!(
            compact(&s, 0),
            (
                "POST /v1/backups/s3".into(),
                r#"{"id":"nightly_1","exclude":["Tmp"]}"#.into()
            )
        );
        for bad in [
            opts(&[("id", "Nightly")]),
            opts(&[("id", "a b")]),
            opts(&[("backend", "ftp")]),
            opts(&[("include", "A"), ("exclude", "B")]),
            opts(&[("include", "no-dashes")]),
        ] {
            assert!(
                script(
                    &BackupAction::Backup {
                        database: None,
                        options: bad.clone()
                    },
                    now()
                )
                .is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn restore_and_cancel() {
        let s = script(
            &BackupAction::Restore {
                source: "filesystem/b1".into(),
                database: Some("default".into()),
                options: opts(&[("include", "Article")]),
            },
            now(),
        )
        .unwrap();
        assert_eq!(
            compact(&s, 0),
            (
                "POST /v1/backups/filesystem/b1/restore".into(),
                r#"{"include":["Article"]}"#.into()
            )
        );
        assert_eq!(compact(&s, 1).0, "GET /v1/backups/filesystem/b1/restore");
        // Weaviate restores into the collections' own names.
        let e = script(
            &BackupAction::Restore {
                source: "filesystem/b1".into(),
                database: Some("Other".into()),
                options: opts(&[]),
            },
            now(),
        )
        .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        assert_eq!(
            script(
                &BackupAction::Delete {
                    source: "gcs/b2".into()
                },
                now()
            )
            .unwrap(),
            "DELETE /v1/backups/gcs/b2\n"
        );
        for bad in ["b1", "ftp/b1", "filesystem/", "filesystem/../x"] {
            assert!(
                script(&BackupAction::Delete { source: bad.into() }, now()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_history() {
        let list = J::parse(
            r#"[{"classes":["Article"],"completedAt":"2026-11-29T06:21:44.530Z","id":"b1","size":0.5,"startedAt":"2026-11-29T06:21:44.425Z","status":"SUCCESS"},
                {"classes":["Article","Book"],"completedAt":"2026-11-29T06:21:54.763Z","error":"context canceled","id":"b2","startedAt":"2026-11-29T06:21:54.658Z","status":"CANCELED"}]"#,
        )
        .unwrap();
        let e = entries("filesystem", Some("/tmp/backups/"), &list);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].id, "filesystem/b1");
        assert_eq!(e[0].size, Some(536_870_912));
        assert_eq!(e[0].location.as_deref(), Some("/tmp/backups/b1"));
        assert_eq!(e[0].kind.as_deref(), Some("backup de una colección"));
        assert!(e[0].restorable);
        assert_eq!(e[1].status.as_deref(), Some("CANCELED"));
        assert!(!e[1].restorable);
        assert!(e[1]
            .details
            .contains(&("Error".to_string(), "context canceled".to_string())));
        assert!(e[1]
            .details
            .contains(&("Colecciones".to_string(), "Article, Book".to_string())));
        assert_eq!(
            entries("s3", None, &list)[0].location.as_deref(),
            Some("s3: b1")
        );
    }
}
