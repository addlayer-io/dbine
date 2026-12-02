//! Backups as file copies: Faiss has no backup of its own, and an index is
//! a file. `backup` copies each index file (and its sidecar) into
//! `.faiss-backups/` inside the folder, named `<index>.<date-time>.<ext>`;
//! `restore` copies one back over the index; `delete_backup` removes it.

use crate::console::quote;
use crate::format::io::{clone_over, replace_file, write_err};
use crate::FaissSession;
use dbine_driver::{
    BackupAction, BackupEntry, BackupSpec, Error, Field, FieldKind, QueryOutcome, Result,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const DIR: &str = ".faiss-backups";
const INDEX: &str = "index";

pub fn spec() -> BackupSpec {
    BackupSpec {
        backup_options: vec![Field::new(INDEX, "Índice", FieldKind::Text)
            .placeholder("docs")
            .help("Vacío: todos los índices de la carpeta.")],
        restore: true,
        restore_options: Vec::new(),
        delete: true,
        history: true,
        server_wide: false,
        script_database: "",
        note: "Una copia de cada archivo de índice (y su archivo de campos) en la carpeta .faiss-backups, al lado de los índices. Restaurar reemplaza el índice actual por la copia.",
    }
}

pub fn script(action: &BackupAction) -> Result<String> {
    Ok(match action {
        BackupAction::Backup { options, .. } => match options
            .get(INDEX)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            Some(i) => format!("backup {}", quote(i)),
            None => "backup".into(),
        },
        BackupAction::Restore { source, .. } => {
            format!("restore {}", serde_json::json!({ "backup": source }))
        }
        BackupAction::Delete { source } => {
            format!("delete_backup {}", serde_json::json!({ "backup": source }))
        }
    })
}

/// `YYYYMMDD-HHMMSS` in UTC, from the clock.
fn stamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// Days since 1970-01-01 as a date (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `docs.20261129-103000.faiss` → ("docs", "2026-11-29 10:30:00 UTC", "faiss").
fn parse_name(file: &str) -> Option<(String, String, String)> {
    let (rest, ext) = file.rsplit_once('.')?;
    let (name, st) = rest.rsplit_once('.')?;
    let (date, time) = st.split_once('-')?;
    if date.len() != 8
        || time.len() != 6
        || !date.chars().chain(time.chars()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let when = format!(
        "{}-{}-{} {}:{}:{} UTC",
        &date[..4],
        &date[4..6],
        &date[6..],
        &time[..2],
        &time[2..4],
        &time[4..]
    );
    Some((name.to_string(), when, ext.to_string()))
}

/// A file copied whole beside its target, then renamed over it (see
/// [`replace_file`]), with the source's permissions, as `std::fs::copy`
/// gives them. On APFS the copy is a clone (see [`clone_over`]): instant,
/// and without taking the space twice.
pub fn copy(from: &Path, to: &Path) -> Result<()> {
    let mut src = std::fs::File::open(from).map_err(write_err)?;
    if clone_over(&src, to)? {
        return Ok(());
    }
    let perms = src.metadata().map_err(write_err)?.permissions();
    replace_file(to, |f| {
        std::io::copy(&mut src, f).map_err(write_err)?;
        f.set_permissions(perms).map_err(write_err)
    })
}

fn backup_id(body: &Value) -> Result<String> {
    let id = body
        .get("backup")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Query("Falta «backup», el nombre de la copia.".into()))?;
    // A name inside the backups folder, never a path.
    if id.contains('/') || id.contains('\\') || id.starts_with('.') || parse_name(id).is_none() {
        return Err(Error::Query(format!(
            "«{id}» no es una copia de este índice."
        )));
    }
    Ok(id.to_string())
}

impl FaissSession {
    fn backup_dir(&self) -> PathBuf {
        self.store.root.join(DIR)
    }

    pub(crate) fn backup_cmd(
        &mut self,
        index: Option<&str>,
        _body: &Value,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let entries = match index {
            Some(n) => vec![self.entry(n)?],
            None => self.store.entries()?,
        };
        let dir = self.backup_dir();
        // A link there would take the copies wherever it points.
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(Error::Query(format!(
                "La carpeta de copias «{DIR}» es un enlace a otro lugar: DBine no escribe copias a través de enlaces. Reemplazala por una carpeta."
            )));
        }
        std::fs::create_dir_all(&dir).map_err(write_err)?;
        let st = stamp_now();
        for e in &entries {
            let ext = e
                .path
                .extension()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_else(|| "faiss".into());
            let base = crate::store::stem(&e.path);
            copy(&e.path, &dir.join(format!("{base}.{st}.{ext}")))?;
            for (p, _) in crate::sidecar::candidates(&e.path) {
                if p.is_file() {
                    let sext = p
                        .extension()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    copy(&p, &dir.join(format!("{base}.{st}.{ext}.{sext}")))?;
                }
            }
        }
        out.push_affected(entries.len() as u64);
        Ok(())
    }

    pub(crate) fn restore_cmd(&mut self, body: &Value, _out: &mut QueryOutcome) -> Result<()> {
        let id = backup_id(body)?;
        let (name, _, ext) = parse_name(&id)
            .ok_or_else(|| Error::Query(format!("«{id}» no es una copia de este índice.")))?;
        let src = self.backup_dir().join(&id);
        if !src.is_file() {
            return Err(Error::Query(format!("No existe la copia «{id}».")));
        }
        // The copy must be an index DBine reads, before it replaces one.
        crate::format::read::read_file(&src, true)?;
        let target = match &self.store.single {
            Some(f) if crate::store::stem(f) == name => f.clone(),
            Some(_) => {
                return Err(Error::Query(format!(
                    "«{id}» no es una copia de este índice."
                )))
            }
            None => self.store.root.join(format!("{name}.{ext}")),
        };
        copy(&src, &target)?;
        for (p, _) in crate::sidecar::candidates(&target) {
            let sext = p
                .extension()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_default();
            let saved = self.backup_dir().join(format!("{id}.{sext}"));
            if saved.is_file() {
                copy(&saved, &p)?;
            } else if p.is_file() {
                std::fs::remove_file(&p).map_err(write_err)?;
            }
        }
        self.store.forget(&target);
        Ok(())
    }

    pub(crate) fn delete_backup_cmd(
        &mut self,
        body: &Value,
        _out: &mut QueryOutcome,
    ) -> Result<()> {
        let id = backup_id(body)?;
        let p = self.backup_dir().join(&id);
        if !p.is_file() {
            return Err(Error::Query(format!("No existe la copia «{id}».")));
        }
        std::fs::remove_file(&p).map_err(write_err)?;
        for sext in ["jsonl", "json"] {
            let s = self.backup_dir().join(format!("{id}.{sext}"));
            if s.is_file() {
                std::fs::remove_file(&s).map_err(write_err)?;
            }
        }
        Ok(())
    }

    pub(crate) fn backup_list(&mut self) -> Result<Vec<BackupEntry>> {
        let dir = self.backup_dir();
        let Ok(read) = std::fs::read_dir(&dir) else {
            return Ok(Vec::new());
        };
        let only = self.store.single.as_ref().map(|f| crate::store::stem(f));
        let mut out = Vec::new();
        for f in read.filter_map(|e| e.ok()).map(|e| e.path()) {
            let file = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Some((name, when, ext)) = parse_name(&file) else {
                continue;
            };
            if ext == "jsonl" || ext == "json" {
                continue;
            }
            if only.as_ref().is_some_and(|o| *o != name) {
                continue;
            }
            let size = std::fs::metadata(&f).map(|m| m.len()).ok();
            let mut details = vec![("índice".to_string(), name.clone())];
            if let Ok(idx) = crate::format::read::read_file(&f, true) {
                details.push(("ntotal".into(), idx.ntotal().to_string()));
                details.push(("factory".into(), crate::factory::describe(&idx)));
            }
            out.push(BackupEntry {
                id: file,
                database: Some("default".into()),
                kind: Some("copy".into()),
                started: Some(when.clone()),
                finished: Some(when),
                size,
                location: Some(f.display().to_string()),
                status: Some("ok".into()),
                details,
                restorable: true,
            });
        }
        out.sort_by(|a, b| b.started.cmp(&a.started).then(a.id.cmp(&b.id)));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_dates_of_copies() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_786), (2026, 11, 29));
        let (n, w, e) = parse_name("mis.docs.20261129-103000.index").unwrap();
        assert_eq!(
            (n.as_str(), w.as_str(), e.as_str()),
            ("mis.docs", "2026-11-29 10:30:00 UTC", "index")
        );
        assert!(parse_name("docs.faiss").is_none());
        assert!(backup_id(&serde_json::json!({"backup": "../x.20261129-103000.faiss"})).is_err());
    }
}
