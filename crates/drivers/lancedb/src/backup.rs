//! Native backups (docs/backups.md): LanceDB keeps every change of a table
//! as a version, so its history is the table's versions and its tags. The
//! tab lists them per table (an entry's id is `<table>@<version>` or
//! `<table>#<tag>`: LanceDB allows neither `@` nor `#` in a table name);
//! "backing up" names a version with a tag, which the cleanup of old
//! versions never removes; restoring makes a new version equal to the old
//! one (`RESTORE TABLE`), or a shallow clone of it in another table
//! (`CREATE TABLE … CLONE … AT …`); a tag can be deleted, a version alone
//! can't (old versions go with `OPTIMIZE … PRUNE`).

use crate::facts::operation_text;
use crate::maint::lit;
use crate::query::lance_err;
use crate::LanceSession;
use dbine_driver::{BackupAction, BackupEntry, BackupSpec, Error, Field, FieldKind, Result};
use std::collections::BTreeMap;

/// Versions listed per table, newest first (tags are always listed).
pub const MAX_VERSIONS: usize = 50;

pub fn spec() -> BackupSpec {
    BackupSpec {
        backup_options: vec![
            Field::new("table", "Tabla", FieldKind::Text)
                .required()
                .help("La tabla cuya versión se etiqueta."),
            Field::new("tag", "Etiqueta", FieldKind::Text)
                .required()
                .placeholder("antes-de-la-carga")
                .help("El nombre de la versión. La limpieza de versiones viejas nunca borra una versión con etiqueta."),
            Field::new("version", "Versión", FieldKind::Text)
                .placeholder("vacía = la actual")
                .help("El número de la versión a etiquetar; vacía, la actual."),
        ],
        restore: true,
        restore_options: vec![Field::new("target", "Restaurar en una tabla nueva", FieldKind::Text)
            .placeholder("vacío = la misma tabla")
            .help("Vacío: la tabla queda como estaba, en una versión nueva (las de después siguen en su historia). Un nombre: una copia superficial de esa versión en una tabla nueva, que lee los archivos de la original.")],
        delete: true,
        history: true,
        server_wide: false,
        script_database: "",
        note: "LanceDB guarda cada cambio de una tabla como una versión: acá están las versiones de cada tabla y sus etiquetas. Un backup es una etiqueta, un nombre para una versión que la limpieza de versiones viejas no borra. Restaurar deja la tabla como estaba, en una versión nueva, o hace una copia superficial en otra tabla. Las versiones viejas sin etiqueta se borran con la limpieza (OPTIMIZE … PRUNE), no de a una.",
    }
}

fn q(name: &str) -> String {
    dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, name)
}

fn opt<'a>(options: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    options.get(key).map(|v| v.trim()).unwrap_or_default()
}

/// Where an entry points.
#[derive(Debug, Clone, PartialEq)]
enum Source<'a> {
    Version(&'a str, u64),
    Tag(&'a str, &'a str),
}

fn parse(id: &str) -> Result<Source<'_>> {
    let bad = || {
        Error::Query(format!(
            "«{id}» no es una versión ni una etiqueta: <tabla>@<versión> o <tabla>#<etiqueta>"
        ))
    };
    let id = id.trim();
    if let Some((t, tag)) = id.split_once('#') {
        if t.is_empty() || tag.is_empty() || t.contains('@') {
            return Err(bad());
        }
        return Ok(Source::Tag(t, tag));
    }
    let (t, v) = id.split_once('@').ok_or_else(bad)?;
    let v: u64 = v.parse().map_err(|_| bad())?;
    if t.is_empty() {
        return Err(bad());
    }
    Ok(Source::Version(t, v))
}

pub fn script(action: &BackupAction) -> Result<String> {
    match action {
        BackupAction::Backup { options, .. } => {
            let table = opt(options, "table");
            let tag = opt(options, "tag");
            if table.is_empty() {
                return Err(Error::Query("Falta la tabla.".into()));
            }
            if tag.is_empty() {
                return Err(Error::Query("Falta la etiqueta.".into()));
            }
            let at = match opt(options, "version") {
                "" => String::new(),
                v => {
                    let n: u64 = v.parse().map_err(|_| {
                        Error::Query(format!("«{v}» no es un número de versión."))
                    })?;
                    format!(" AT VERSION {n}")
                }
            };
            Ok(format!("CREATE TAG {} ON {}{at};\n", lit(tag), q(table)))
        }
        BackupAction::Restore {
            source, options, ..
        } => {
            let src = parse(source)?;
            let (table, at) = match &src {
                Source::Version(t, v) => (*t, format!("VERSION {v}")),
                Source::Tag(t, tag) => (*t, format!("TAG {}", lit(tag))),
            };
            Ok(match opt(options, "target") {
                "" => format!("RESTORE TABLE {} TO {at};\n", q(table)),
                target => format!("CREATE TABLE {} CLONE {} AT {at};\n", q(target), q(table)),
            })
        }
        BackupAction::Delete { source } => match parse(source)? {
            Source::Tag(t, tag) => Ok(format!("DROP TAG {} ON {};\n", lit(tag), q(t))),
            Source::Version(t, _) => Err(Error::Unsupported(format!(
                "LanceDB no borra una versión suelta: las viejas sin etiqueta se borran juntas, con OPTIMIZE {} PRUNE OLDER THAN <n> DAYS.",
                q(t)
            ))),
        },
    }
}

/// A count from a version's summary.
fn summary<'a>(m: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key).map(String::as_str)
}

impl LanceSession {
    /// Every table's tags and newest versions, newest first.
    pub(crate) async fn version_list(&self) -> Result<Vec<BackupEntry>> {
        let mut names = self.table_names().await?;
        names.sort_by_key(|n| n.to_lowercase());
        names.truncate(crate::facts::MAX_TABLES);
        let mut all = Vec::new();
        for name in names {
            let t = self.open(&name).await?;
            let uri = t.uri().await.ok();
            let mut versions = t.list_versions().await.map_err(lance_err)?;
            versions.sort_by_key(|v| std::cmp::Reverse(v.version));
            let latest = versions.first().map(|v| v.version);
            let ops: BTreeMap<u64, String> = self
                .history(&t, MAX_VERSIONS)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|(v, _, op)| (v, op))
                .collect();
            for v in versions.iter().take(MAX_VERSIONS) {
                let mut details = Vec::new();
                for (key, label) in [("total_rows", "Filas"), ("total_fragments", "Fragmentos")] {
                    if let Some(x) = summary(&v.metadata, key) {
                        details.push((label.to_string(), x.to_string()));
                    }
                }
                if let Some(op) = ops.get(&v.version).filter(|o| !o.is_empty()) {
                    details.push(("Operación".to_string(), operation_text(op)));
                }
                all.push(BackupEntry {
                    id: format!("{name}@{}", v.version),
                    database: Some(name.clone()),
                    kind: Some("versión".into()),
                    started: Some(v.timestamp.to_rfc3339()),
                    finished: None,
                    size: summary(&v.metadata, "total_files_size").and_then(|s| s.parse().ok()),
                    location: uri.clone(),
                    status: (Some(v.version) == latest).then(|| "actual".to_string()),
                    details,
                    restorable: true,
                });
            }
            let tag_list = match t.tags().await {
                Ok(tags) => tags.list().await.map_err(lance_err)?,
                Err(_) => Default::default(),
            };
            {
                for (tag, c) in tag_list {
                    let mut details = vec![("Versión".to_string(), c.version.to_string())];
                    if let Some(u) = c.updated_at.filter(|u| Some(*u) != c.created_at) {
                        details.push(("Cambiada".to_string(), u.to_rfc3339()));
                    }
                    all.push(BackupEntry {
                        id: format!("{name}#{tag}"),
                        database: Some(name.clone()),
                        kind: Some("etiqueta".into()),
                        started: c.created_at.map(|d| d.to_rfc3339()),
                        finished: None,
                        size: None,
                        location: uri.clone(),
                        status: None,
                        details,
                        restorable: true,
                    });
                }
            }
        }
        all.sort_by(|a, b| b.started.cmp(&a.started));
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_name_a_version_or_a_tag() {
        assert_eq!(parse("docs@12").unwrap(), Source::Version("docs", 12));
        assert_eq!(parse(" docs#v1.2 ").unwrap(), Source::Tag("docs", "v1.2"));
        for bad in ["docs", "@1", "docs@", "docs@x", "#t", "docs#", "a@1#t"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
