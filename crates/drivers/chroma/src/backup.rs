//! Native backups (docs/backups.md): Chroma Cloud's forks. A fork copies a
//! collection at once (copy-on-write) into a new collection of the same
//! database (`POST /collections/<c>/fork` with its `new_name`); Chroma's
//! docs offer it for data versioning and checkpoints. Chroma's own server
//! doesn't fork: the request answers 501, which the console shows with what
//! only Chroma Cloud has.
//!
//! A fork is a collection like any other, and nothing says which one it
//! came from (only how many forks a collection has, `fork_count`): there's
//! no history to list. Restoring forks the fork back under the name given
//! (Chroma replaces no collection: the original is dropped or renamed
//! first, by hand). Deleting drops the fork's collection.

use crate::ddl::check_name;
use crate::paths::seg;
use dbine_driver::{BackupAction, BackupSpec, Error, Field, FieldKind, Result};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

pub fn spec() -> BackupSpec {
    BackupSpec {
        backup_options: vec![
            Field::new("collection", "Colección", FieldKind::Text)
                .required()
                .help("La colección de la que se hace el fork: Chroma Cloud la copia entera al instante, como una colección nueva de la misma base."),
            Field::new("name", "Nombre del fork", FieldKind::Text)
                .placeholder("vacío = <colección>_fork_<fecha y hora>")
                .help("El nombre de la colección nueva, único en la base."),
        ],
        restore: true,
        restore_options: vec![Field::new("into", "Colección de destino", FieldKind::Text)
            .placeholder("vacío = <fork>_restore_<fecha y hora>")
            .help("La colección que se crea con lo que tiene el fork. Chroma no reemplaza una colección: para volver al nombre original, borrá o renombrá antes la que lo tiene.")],
        delete: true,
        history: false,
        server_wide: false,
        script_database: "",
        note: "Los backups de Chroma son forks de Chroma Cloud: copias instantáneas de una colección que quedan como colecciones nuevas de la misma base (Chroma Cloud cobra cada fork y permite 256 por árbol). Para restaurar, se hace un fork del fork con el nombre que elijas; un fork se borra como cualquier colección. Un fork no dice de qué colección salió, así que no hay historial que listar. El servidor propio de Chroma no hace forks.",
    }
}

fn opt<'a>(options: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    options.get(key).map(|v| v.trim()).unwrap_or_default()
}

/// `base` and a suffix, within Chroma's 512 characters (and still a name it
/// takes: ending in a letter or digit).
fn suffixed(base: &str, suffix: &str) -> String {
    let room = 512usize.saturating_sub(suffix.len());
    let mut head: String = base.chars().take(room).collect();
    while head.len() > room || head.ends_with(['.', '_', '-']) {
        head.pop();
    }
    format!("{head}{suffix}")
}

/// `POST /collections/<from>/fork` with its new name.
fn fork(from: &str, new_name: &str) -> Result<String> {
    check_name(new_name)?;
    let body = J::Obj(vec![("new_name".into(), J::Str(new_name.to_string()))]);
    Ok(format!(
        "POST /collections/{}/fork\n{}",
        seg(from),
        body.pretty()
    ))
}

/// The code of a backup action; `now` (`yyyymmdd_hhmmss`, UTC) names a
/// fork without a name.
pub fn script_at(action: &BackupAction, now: &str) -> Result<String> {
    match action {
        BackupAction::Backup { options, .. } => {
            let c = opt(options, "collection");
            if c.is_empty() {
                return Err(Error::Query(
                    "Elegí la colección de la que hacer el fork.".into(),
                ));
            }
            check_name(c)?;
            let name = match opt(options, "name") {
                "" => suffixed(c, &format!("_fork_{now}")),
                n => n.to_string(),
            };
            fork(c, &name)
        }
        BackupAction::Restore {
            source, options, ..
        } => {
            let source = source.trim();
            if source.is_empty() {
                return Err(Error::Query(
                    "Escribí el nombre del fork que querés restaurar.".into(),
                ));
            }
            check_name(source)?;
            let into = match opt(options, "into") {
                "" => suffixed(source, &format!("_restore_{now}")),
                n => n.to_string(),
            };
            fork(source, &into)
        }
        BackupAction::Delete { source } => {
            let source = source.trim();
            if source.is_empty() {
                return Err(Error::Query(
                    "Escribí el nombre del fork que querés borrar.".into(),
                ));
            }
            check_name(source)?;
            Ok(crate::drop_guard::request(source))
        }
    }
}

pub fn script(action: &BackupAction) -> Result<String> {
    script_at(action, &crate::server::utc_stamp())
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

    fn parts(script: &str) -> (&str, J) {
        let (line, body) = script.split_once('\n').unwrap();
        (line, J::parse(body).unwrap())
    }

    #[test]
    fn a_collection_with_its_forks() {
        let s = spec();
        assert!(s.restore && s.delete && !s.history && !s.server_wide);
        assert_eq!(
            s.backup_options.iter().map(|f| f.key).collect::<Vec<_>>(),
            ["collection", "name"]
        );
        assert_eq!(
            s.restore_options.iter().map(|f| f.key).collect::<Vec<_>>(),
            ["into"]
        );
        assert!(s.note.contains("Chroma Cloud"));
    }

    #[test]
    fn a_backup_is_a_fork() {
        let backup = |o: &[(&str, &str)]| {
            script_at(
                &BackupAction::Backup {
                    database: Some("default_database".into()),
                    options: opts(o),
                },
                "20261129_101500",
            )
        };
        let s = backup(&[("collection", "docs.v1"), ("name", "docs.snap")]).unwrap();
        let (line, body) = parts(&s);
        assert_eq!(line, "POST /collections/docs.v1/fork");
        assert_eq!(body.compact(), r#"{"new_name":"docs.snap"}"#);
        // Without a name: the collection's and the time.
        let s = backup(&[("collection", "docs")]).unwrap();
        assert_eq!(
            parts(&s).1.compact(),
            r#"{"new_name":"docs_fork_20261129_101500"}"#
        );
        // A collection is needed, and names Chroma takes.
        assert!(backup(&[]).is_err());
        assert!(backup(&[("collection", "docs"), ("name", "a..b")]).is_err());
        // A long name keeps within Chroma's 512 characters.
        let long = "x".repeat(510);
        let s = backup(&[("collection", &long)]).unwrap();
        let new = parts(&s).1.get("new_name").unwrap().text();
        assert!(
            new.len() <= 512 && check_name(&new).is_ok(),
            "{}",
            new.len()
        );
    }

    #[test]
    fn a_restore_forks_the_fork_and_a_delete_drops_it() {
        let restore = |source: &str, o: &[(&str, &str)]| {
            script_at(
                &BackupAction::Restore {
                    source: source.into(),
                    database: Some("default_database".into()),
                    options: opts(o),
                },
                "20261129_101500",
            )
        };
        let s = restore("docs_fork_1", &[("into", "docs")]).unwrap();
        let (line, body) = parts(&s);
        assert_eq!(line, "POST /collections/docs_fork_1/fork");
        assert_eq!(body.compact(), r#"{"new_name":"docs"}"#);
        let s = restore("docs_fork_1", &[]).unwrap();
        assert_eq!(
            parts(&s).1.compact(),
            r#"{"new_name":"docs_fork_1_restore_20261129_101500"}"#
        );
        assert!(restore("", &[]).is_err());
        assert!(restore("docs_fork_1", &[("into", "no válido")]).is_err());
        let d = script_at(
            &BackupAction::Delete {
                source: "docs_fork_1".into(),
            },
            "x",
        )
        .unwrap();
        assert_eq!(
            d,
            "DELETE /collections/docs_fork_1?dbine_records_first=true"
        );
        assert!(script_at(&BackupAction::Delete { source: " ".into() }, "x").is_err());
    }
}
