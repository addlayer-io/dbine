//! A table as the explorer, the definition and schema compare see it:
//! its Arrow schema's columns, its unenforced primary key and its indexes.

use crate::index::{self, IndexInfo};
use crate::query::lance_err;
use crate::types;
use dbine_driver::{ColumnDef, ColumnInfo, KeyDef, Result, TableSchema};
use lancedb::arrow::arrow_schema::{Field, Schema};
use lancedb::Table;
use std::collections::BTreeMap;

/// The field metadata Lance keeps an unenforced primary key in.
const PK: &str = "lance-schema:unenforced-primary-key";
const PK_POSITION: &str = "lance-schema:unenforced-primary-key:position";

/// The columns of the unenforced primary key, in order.
pub fn primary_key(schema: &Schema) -> Vec<String> {
    let mut keyed: Vec<(u32, String)> = schema
        .fields()
        .iter()
        .filter_map(|f| {
            let m = f.metadata();
            let pos = m
                .get(PK_POSITION)
                .and_then(|p| p.parse::<u32>().ok())
                .filter(|p| *p > 0);
            let legacy = m.get(PK).is_some_and(|v| v.eq_ignore_ascii_case("true"));
            match pos {
                Some(p) => Some((p, f.name().clone())),
                None if legacy => Some((0, f.name().clone())),
                None => None,
            }
        })
        .collect();
    keyed.sort();
    keyed.into_iter().map(|(_, n)| n).collect()
}

pub fn columns(schema: &Schema) -> Vec<ColumnInfo> {
    let pk = primary_key(schema);
    schema
        .fields()
        .iter()
        .map(|f| ColumnInfo {
            name: f.name().clone(),
            data_type: types::type_text(f.data_type()),
            nullable: f.is_nullable(),
            primary_key: pk.contains(f.name()),
            auto_increment: false,
            default_value: None,
        })
        .collect()
}

fn q(name: &str) -> String {
    dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, name)
}

fn column_line(f: &Field) -> String {
    let mut s = format!("{} {}", q(f.name()), types::type_text(f.data_type()));
    if !f.is_nullable() {
        s.push_str(" NOT NULL");
    }
    s
}

/// `CREATE TABLE` with every column and the primary key, then a
/// `CREATE INDEX` per index: the console text that makes the table again.
pub fn definition(name: &str, schema: &Schema, indexes: &[IndexInfo]) -> String {
    let mut lines: Vec<String> = schema
        .fields()
        .iter()
        .map(|f| format!("    {}", column_line(f)))
        .collect();
    let pk = primary_key(schema);
    if !pk.is_empty() {
        let cols: Vec<String> = pk.iter().map(|c| q(c)).collect();
        lines.push(format!("    PRIMARY KEY ({})", cols.join(", ")));
    }
    let mut out = format!("CREATE TABLE {} (\n{}\n);", q(name), lines.join(",\n"));
    for ix in indexes {
        out.push('\n');
        out.push_str(&index::create_text(name, ix));
    }
    out
}

/// A table's indexes: LanceDB's list, with each one's parameters from the
/// manifest (no index file is read) where the table is local.
pub async fn indexes(t: &Table) -> Result<Vec<IndexInfo>> {
    let list = t.list_indices().await.map_err(lance_err)?;
    let mut details: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let mut sizes: BTreeMap<String, (Option<u64>, u64)> = BTreeMap::new();
    if let Some(ds) = t.dataset() {
        use lance::index::DatasetIndexExt;
        let ds = ds.get().await.map_err(lance_err)?;
        if let Ok(descs) = ds.describe_indices(None).await {
            for d in descs {
                sizes.insert(
                    d.name().to_string(),
                    (d.total_size_bytes(), d.segments().len() as u64),
                );
                if let Ok(json) = d.details() {
                    if let Ok(v) = serde_json::from_str(&json) {
                        details.insert(d.name().to_string(), v);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    for c in list {
        let kind = index::kind_text(&c.index_type);
        let mut params = details
            .get(&c.name)
            .map(|d| index::params_from_details(&kind, d))
            .unwrap_or_default();
        if index::VECTOR_TYPES.contains(&kind.as_str()) && !params.contains_key("metric") {
            // A remote table, or an older index: LanceDB's statistics say it.
            if let Ok(Some(s)) = t.index_stats(&c.name).await {
                if let Some(d) = s.distance_type {
                    params.insert("metric".into(), format!("{d:?}").to_ascii_lowercase());
                }
            }
        }
        let (size_bytes, segments) = match sizes.get(&c.name) {
            Some((size, n)) => (*size, Some(*n)),
            None => (None, None),
        };
        out.push(IndexInfo {
            name: c.name,
            columns: c.columns,
            kind,
            params,
            indexed_rows: c.num_indexed_rows,
            unindexed_rows: c.num_unindexed_rows,
            size_bytes,
            segments,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The table as schema compare and the designer read it.
pub fn table_schema(name: &str, schema: &Schema, indexes: &[IndexInfo]) -> TableSchema {
    let pk = primary_key(schema);
    TableSchema {
        kind: dbine_driver::kinds::TABLE.into(),
        schema: None,
        name: name.to_string(),
        columns: schema
            .fields()
            .iter()
            .map(|f| ColumnDef {
                name: f.name().clone(),
                data_type: types::type_text(f.data_type()),
                nullable: f.is_nullable(),
                default_value: None,
                auto_increment: false,
                comment: None,
                options: BTreeMap::new(),
                enum_values: None,
            })
            .collect(),
        primary_key: (!pk.is_empty()).then_some(KeyDef {
            name: None,
            columns: pk,
        }),
        foreign_keys: Vec::new(),
        indexes: indexes.iter().map(IndexInfo::def).collect(),
        checks: Vec::new(),
        comment: None,
        options: BTreeMap::new(),
        warnings: Vec::new(),
    }
}
