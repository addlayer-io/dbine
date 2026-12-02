//! A table's upkeep, as the console runs it (see `stmt`): `OPTIMIZE` is
//! LanceDB's optimize (compaction, pruning of old versions, index updates);
//! tags name versions; `RESTORE TABLE` makes a new version equal to an old
//! one; a table's configuration (Lance's key-value config, where the auto
//! cleanup lives) and its schema's metadata are changed by key.
//!
//! What only a table in a folder or a bucket has (its manifest's config, the
//! schema metadata) answers `Unsupported` on LanceDB Cloud and Enterprise.

use crate::query::lance_err;
use crate::stmt::{CloneAt, MapChange, Optimize};
use dbine_driver::{Error, Result};
use lancedb::table::{NativeTable, OptimizeAction, OptimizeOptions};
use lancedb::Table;
use std::collections::HashMap;

/// Lance's auto cleanup: every `interval` commits, the versions older than
/// `older_than` go (what the prune job's schedule is).
pub const AUTO_INTERVAL: &str = "lance.auto_cleanup.interval";
pub const AUTO_OLDER_THAN: &str = "lance.auto_cleanup.older_than";
/// Lance's own defaults for it.
pub const AUTO_DEFAULT_INTERVAL: &str = "20";
pub const AUTO_DEFAULT_OLDER_THAN: &str = "14days";

/// The table's own Lance dataset, where it is local or in a bucket.
/// `refusal` is the whole sentence for LanceDB Cloud and Enterprise, so each
/// one is translated as is.
pub fn native<'a>(t: &'a Table, refusal: &str) -> Result<&'a NativeTable> {
    t.as_native()
        .ok_or_else(|| Error::Unsupported(refusal.to_string()))
}

/// Runs `OPTIMIZE`, and says what it did.
pub async fn optimize(t: &Table, what: &Optimize) -> Result<String> {
    let action = match what {
        Optimize::All => OptimizeAction::All,
        Optimize::Compact => OptimizeAction::Compact {
            options: Default::default(),
            remap_options: None,
        },
        Optimize::Prune { older_than_secs } => OptimizeAction::Prune {
            older_than: Some(lancedb::table::Duration::seconds(*older_than_secs as i64)),
            delete_unverified: None,
            error_if_tagged_old_versions: Some(false),
        },
        Optimize::Index { name, retrain } => {
            let mut o = if *retrain {
                OptimizeOptions::retrain()
            } else {
                OptimizeOptions::new()
            };
            if let Some(n) = name {
                o = o.index_names(vec![n.clone()]);
            }
            OptimizeAction::Index(o)
        }
    };
    if let Optimize::Index { name: Some(n), .. } = what {
        let all = t.list_indices().await.map_err(lance_err)?;
        if !all.iter().any(|i| &i.name == n) {
            return Err(Error::Query(format!(
                "La tabla «{}» no tiene el índice «{n}».",
                t.name()
            )));
        }
    }
    let stats = t.optimize(action).await.map_err(lance_err)?;
    let mut parts = Vec::new();
    if let Some(c) = stats.compaction {
        parts.push(format!(
            "Compactación: fragmentos {} → {}, archivos {} → {}.",
            c.fragments_removed, c.fragments_added, c.files_removed, c.files_added,
        ));
    }
    if let Some(p) = stats.prune {
        parts.push(format!(
            "Limpieza: se borraron versiones viejas: {}; bytes: {}.",
            p.old_versions, p.bytes_removed
        ));
    }
    if matches!(what, Optimize::All | Optimize::Index { .. }) {
        parts.push(match what {
            Optimize::Index { retrain: true, .. } => {
                "Índices armados de nuevo con todas las filas.".to_string()
            }
            _ => "Índices al día con las filas nuevas.".to_string(),
        });
    }
    // One line per sentence: the UI translates a message line by line.
    Ok(format!("«{}»:\n{}", t.name(), parts.join("\n")))
}

pub async fn create_tag(t: &Table, tag: &str, version: Option<u64>) -> Result<u64> {
    let v = match version {
        Some(v) => v,
        None => t.version().await.map_err(lance_err)?,
    };
    let mut tags = t.tags().await.map_err(lance_err)?;
    tags.create(tag, v).await.map_err(lance_err)?;
    Ok(v)
}

pub async fn drop_tag(t: &Table, tag: &str) -> Result<()> {
    let mut tags = t.tags().await.map_err(lance_err)?;
    if !tags.list().await.map_err(lance_err)?.contains_key(tag) {
        return Err(Error::Query(format!(
            "La tabla «{}» no tiene la etiqueta «{tag}».",
            t.name()
        )));
    }
    tags.delete(tag).await.map_err(lance_err)
}

/// A new version with the table as it was at `to`; returns it.
pub async fn restore(t: &Table, to: &CloneAt) -> Result<u64> {
    match to {
        CloneAt::Version(v) => t.checkout(*v).await,
        CloneAt::Tag(tag) => t.checkout_tag(tag).await,
    }
    .map_err(lance_err)?;
    t.restore().await.map_err(lance_err)?;
    t.version().await.map_err(lance_err)
}

/// The table's configuration (Lance's manifest config).
pub async fn config(t: &Table) -> Result<HashMap<String, String>> {
    Ok(native(
        t,
        "LanceDB Cloud y Enterprise no dejan leer la configuración de una tabla desde el cliente: lo hace el servicio.",
    )?
        .manifest()
        .await
        .map_err(lance_err)?
        .config)
}

pub async fn change_config(t: &Table, change: &MapChange) -> Result<()> {
    let n = native(
        t,
        "LanceDB Cloud y Enterprise no dejan cambiar la configuración de una tabla desde el cliente: lo hace el servicio.",
    )?;
    let current = n.manifest().await.map_err(lance_err)?.config;
    let (set, unset): (Vec<(String, String)>, Vec<String>) = match change {
        MapChange::Set(p) => (p.clone(), Vec::new()),
        MapChange::Unset(k) => (Vec::new(), k.clone()),
        MapChange::Replace(p) => (
            p.clone(),
            current
                .keys()
                .filter(|k| !p.iter().any(|(n, _)| n == *k))
                .cloned()
                .collect(),
        ),
    };
    let unset: Vec<&str> = unset
        .iter()
        .map(String::as_str)
        .filter(|k| current.contains_key(*k))
        .collect();
    if !unset.is_empty() {
        n.delete_config_keys(&unset).await.map_err(lance_err)?;
    }
    if !set.is_empty() {
        n.update_config(set).await.map_err(lance_err)?;
    }
    Ok(())
}

pub async fn change_metadata(t: &Table, change: &MapChange) -> Result<()> {
    let n = native(
        t,
        "LanceDB Cloud y Enterprise no dejan cambiar los metadatos de una tabla desde el cliente: lo hace el servicio.",
    )?;
    let mut md: HashMap<String, String> = t.schema().await.map_err(lance_err)?.metadata().clone();
    match change {
        MapChange::Set(p) => md.extend(p.iter().cloned()),
        MapChange::Unset(keys) => {
            for k in keys {
                md.remove(k);
            }
        }
        MapChange::Replace(p) => md = p.iter().cloned().collect(),
    }
    n.replace_schema_metadata(md).await.map_err(lance_err)
}

/// `'text'` as the console reads a string.
pub fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `(k = v, …)` of a SET / REPLACE, in key order.
pub fn pairs_text(pairs: &[(String, String)]) -> String {
    let mut p: Vec<&(String, String)> = pairs.iter().collect();
    p.sort();
    let items: Vec<String> = p
        .iter()
        .map(|(k, v)| format!("{} = {}", lit(k), lit(v)))
        .collect();
    format!("({})", items.join(", "))
}
