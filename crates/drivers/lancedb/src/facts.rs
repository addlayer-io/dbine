//! What a table's manifest says about it, read without touching its data:
//! rows, deleted rows, bytes, fragments (and the small ones a compaction
//! would merge), its indexes with their indexed and unindexed rows, its
//! version and history. The monitor, the health checks, the properties,
//! the jobs and the backups read the same facts.

use crate::index::IndexInfo;
use crate::query::lance_err;
use crate::LanceSession;
use dbine_driver::Result;
use lancedb::Table;

/// Tables a whole-namespace read covers, at most (the rest is left out,
/// and the reader says so).
pub const MAX_TABLES: usize = 500;

#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub name: String,
    pub rows: u64,
    /// `None`: the backend doesn't count them.
    pub deleted: Option<u64>,
    pub bytes: u64,
    pub fragments: u64,
    pub small_fragments: u64,
    pub indexes: Vec<IndexInfo>,
    pub version: u64,
}

impl Facts {
    pub fn unindexed(&self) -> u64 {
        self.indexes.iter().filter_map(|i| i.unindexed_rows).sum()
    }
}

pub async fn of(t: &Table) -> Result<Facts> {
    let s = t.stats().await.map_err(lance_err)?;
    Ok(Facts {
        name: t.name().to_string(),
        rows: s.num_rows as u64,
        deleted: s.num_deleted_rows.map(|n| n as u64),
        bytes: s.total_bytes as u64,
        fragments: s.fragment_stats.num_fragments as u64,
        small_fragments: s.fragment_stats.num_small_fragments as u64,
        indexes: crate::table::indexes(t).await?,
        version: t.version().await.map_err(lance_err)?,
    })
}

/// A Lance operation as the user knows it.
pub fn operation_text(op: &str) -> String {
    let what = match op {
        "Append" => "filas agregadas",
        "Delete" => "filas borradas",
        "Overwrite" => "tabla creada o reescrita",
        "CreateIndex" => "índice creado o actualizado",
        "Rewrite" => "compactación",
        "Merge" => "columnas agregadas",
        "Restore" => "restauración",
        "Update" => "filas cambiadas",
        "Project" => "columnas quitadas o cambiadas",
        "UpdateConfig" => "configuración o metadatos",
        "DataReplacement" | "DataOverlay" => "datos reemplazados",
        "Clone" => "clon",
        "UpdateBases" => "rutas base",
        _ => return op.to_string(),
    };
    format!("{what} ({op})")
}

impl LanceSession {
    /// Every table's facts, by name ignoring case, at most [`MAX_TABLES`];
    /// `true` when some were left out. A table that can't be read is
    /// skipped.
    pub(crate) async fn all_facts(&self) -> Result<(Vec<Facts>, bool)> {
        let mut names = self.table_names().await?;
        names.sort_by_key(|n| n.to_lowercase());
        let cut = names.len() > MAX_TABLES;
        names.truncate(MAX_TABLES);
        let mut out = Vec::new();
        for n in names {
            if let Ok(t) = self.open(&n).await {
                if let Ok(f) = of(&t).await {
                    out.push(f);
                }
            }
        }
        Ok((out, cut))
    }

    /// The Lance operation each of the table's newest versions made
    /// (`(version, timestamp, operation)`, newest first), at most `limit`.
    pub(crate) async fn history(
        &self,
        t: &Table,
        limit: usize,
    ) -> Result<Vec<(u64, String, String)>> {
        let mut versions = t.list_versions().await.map_err(lance_err)?;
        versions.sort_by_key(|v| std::cmp::Reverse(v.version));
        versions.truncate(limit);
        let ds = match t.dataset() {
            Some(d) => Some(d.get().await.map_err(lance_err)?),
            None => None,
        };
        let mut out = Vec::new();
        for v in versions {
            let op = match &ds {
                Some(ds) => ds
                    .read_transaction_by_version(v.version)
                    .await
                    .ok()
                    .flatten()
                    .map(|tx| tx.operation.name().to_string())
                    .unwrap_or_default(),
                None => String::new(),
            };
            out.push((v.version, v.timestamp.to_rfc3339(), op));
        }
        Ok(out)
    }
}
