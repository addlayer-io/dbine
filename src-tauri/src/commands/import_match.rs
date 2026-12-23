//! The data import into an existing table matching rows by key: what to do
//! with the rows whose key the table already has (docs/api-commands.md ›
//! Rows that already exist).
//!
//! - **Insert** (the default): every row is inserted; a key that exists
//!   fails the import, as before. Not handled here.
//! - **Update**: the rows whose key exists are updated; the others are
//!   skipped.
//! - **Upsert**: the rows whose key exists are updated, the others inserted.
//! - **InsertNew**: the rows whose key doesn't exist are inserted; the
//!   others are skipped, the table's rows left as they are.
//!
//! Two ways to write, chosen per engine:
//!
//! 1. **The engine's own write by mode** ([`dbine_driver::Session::write_rows`])
//!    when the driver lists the mode in `write_modes`: the SQL engines load
//!    the file into a staging table and apply set-based statements in one
//!    transaction (`dbine_driver::write`), MongoDB sends `update` commands
//!    with `upsert`. The counts are the engine's.
//! 2. **Looked up by DBine** elsewhere: each batch's keys are looked up with
//!    the driver's own `IN` filter (`Driver::filtered_browse`), then the
//!    existing rows go to its update script and the new ones to its insert
//!    script, inside one transaction per batch where the engine has them.
//!    The counts come from the lookup.
//!
//! Before writing anything the file is read once to check the keys: a row
//! without a key, or a key two rows share, stops the import (the result
//! would depend on the order rows reach the engine).

use crate::error::{CommandError, CommandResult};
use crate::state::SessionEntry;
use dbine_driver::{ColumnFilter, Driver, FilterOp, ObjectRef, QueryOutcome, Session, WriteMode};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// The most rows one lookup reads (the browse query's limit). A lookup of
/// up to [`LOOKUP_CHUNK`] keys reaching it can't tell which keys exist,
/// and stops the import rather than guess. 10,000 is the most a search
/// engine returns at once by default (Elasticsearch's and OpenSearch's
/// `index.max_result_window`).
const LOOKUP_LIMIT: u32 = 10_000;
/// Keys per lookup.
const LOOKUP_CHUNK: usize = 500;
/// The columns a looked-up document carries that its engine's update
/// script finds it by (see [`row_change`]).
const ROW_IDS: [&str; 3] = ["_id", "meta_id", "_routing"];

/// The import's key: its columns among the import's target columns, and
/// how the file's values compare with the table's.
#[derive(Debug, Clone)]
pub(crate) struct KeyCols {
    /// The key columns, named as the import maps them.
    pub names: Vec<String>,
    /// Their positions among the import's target columns.
    pub at: Vec<usize>,
    /// The column holds text: a file value that looked like a number or a
    /// boolean is its text again (`7` for a code column is `"7"`).
    textual: Vec<bool>,
    /// The column holds numbers: `5`, `5.0` and `"5.00"` are the same key.
    numeric: Vec<bool>,
}

impl KeyCols {
    /// The key `key` (target column names) among `columns` (the import's
    /// target columns), typed by `types` (name, native type) when the
    /// target describes them. A key column the file doesn't fill is an
    /// error naming it.
    pub(crate) fn new(
        key: &[String],
        columns: &[String],
        types: &[(String, String)],
    ) -> Result<KeyCols, String> {
        if key.is_empty() {
            return Err("elegí la clave para buscar las filas que ya existen".into());
        }
        let mut k = KeyCols {
            names: Vec::new(),
            at: Vec::new(),
            textual: Vec::new(),
            numeric: Vec::new(),
        };
        let mut missing = Vec::new();
        for name in key {
            let Some(i) = columns
                .iter()
                .position(|c| c == name)
                .or_else(|| columns.iter().position(|c| c.eq_ignore_ascii_case(name)))
            else {
                missing.push(name.as_str());
                continue;
            };
            if k.at.contains(&i) {
                continue;
            }
            let ty = types
                .iter()
                .find(|(n, _)| n == &columns[i])
                .or_else(|| {
                    types
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case(&columns[i]))
                })
                .map(|(_, t)| t.as_str())
                .unwrap_or("");
            let family = if ty.trim().is_empty() {
                ""
            } else {
                crate::notebook::write::family(ty)
            };
            k.names.push(columns[i].clone());
            k.at.push(i);
            k.textual.push(matches!(family, "text" | "uuid"));
            k.numeric
                .push(matches!(family, "integer" | "decimal" | "float"));
        }
        if !missing.is_empty() {
            return Err(format!(
                "la clave usa columnas que el archivo no llena: {}. Asigná una columna del archivo a cada una",
                missing.join(", ")
            ));
        }
        Ok(k)
    }

    /// A file value as the key column takes it: text again for a text
    /// column.
    pub(crate) fn coerce(&self, i: usize, v: Value) -> Value {
        match v {
            Value::Number(n) if self.textual[i] => Value::String(n.to_string()),
            Value::Bool(b) if self.textual[i] => Value::String(b.to_string()),
            other => other,
        }
    }

    /// The key's values in a row of the import's target columns, as the
    /// key columns take them.
    pub(crate) fn values(&self, row: &[Value]) -> Vec<Value> {
        self.at
            .iter()
            .enumerate()
            .map(|(i, &at)| self.coerce(i, row.get(at).cloned().unwrap_or(Value::Null)))
            .collect()
    }

    /// The row with its key values as the key columns take them.
    pub(crate) fn coerce_row(&self, mut row: Vec<Value>) -> Vec<Value> {
        for (i, &at) in self.at.iter().enumerate() {
            if let Some(v) = row.get_mut(at) {
                *v = self.coerce(i, std::mem::take(v));
            }
        }
        row
    }

    /// One text per key, equal for values the engine would find equal
    /// exactly (numbers by value).
    pub(crate) fn canonical(&self, tuple: &[Value]) -> String {
        tuple
            .iter()
            .enumerate()
            .map(|(i, v)| canon(v, self.numeric.get(i).copied().unwrap_or(false)))
            .collect::<Vec<_>>()
            .join("\u{1}")
    }

    /// [`Self::canonical`] ignoring case and trailing spaces: how a
    /// case-insensitive collation or a padded `CHAR` compares. Only used for
    /// rows the engine returned for a key that none matched exactly.
    fn loose(&self, tuple: &[Value]) -> String {
        self.canonical(tuple)
            .to_lowercase()
            .split('\u{1}')
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\u{1}")
    }
}

/// A value as comparable text: numbers by value (`5`, `5.0`, `"5.00"` in a
/// numeric column are `5`), text as it is.
fn canon(v: &Value, numeric: bool) -> String {
    fn number(f: f64) -> String {
        if f.fract() == 0.0 && f.abs() < 1e15 {
            format!("{}", f as i64)
        } else {
            format!("{f}")
        }
    }
    match v {
        Value::Null => "\u{0}".into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i.to_string(),
            (_, Some(u)) => u.to_string(),
            _ => n.as_f64().map(number).unwrap_or_else(|| n.to_string()),
        },
        Value::String(s) if numeric => {
            let t = s.trim();
            match (t.parse::<i64>(), t.parse::<f64>()) {
                (Ok(i), _) => i.to_string(),
                (_, Ok(f)) if f.is_finite() => number(f),
                _ => s.clone(),
            }
        }
        Value::String(s) => s.clone(),
        Value::Bool(b) if numeric => (if *b { "1" } else { "0" }).into(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// Every row's key, checked before anything is written: none empty, none
/// repeated. `rows` yields the import's target columns; returns how many
/// rows there are.
pub(crate) fn check_keys(
    key: &KeyCols,
    rows: impl Iterator<Item = std::io::Result<Vec<Value>>>,
) -> CommandResult<u64> {
    let mut seen: HashMap<String, u64> = HashMap::new();
    let mut n = 0u64;
    for row in rows {
        n += 1;
        let row = row.map_err(|e| {
            CommandError::BadRequest(format!("error leyendo el archivo (fila {n}): {e}"))
        })?;
        let tuple = key.values(&row);
        if let Some(i) = tuple.iter().position(|v| v.is_null()) {
            return Err(CommandError::BadRequest(format!(
                "la fila {n} no tiene valor en «{}», que es parte de la clave: no se puede buscar en la tabla",
                key.names[i]
            )));
        }
        if let Some(first) = seen.insert(key.canonical(&tuple), n) {
            let shown = tuple
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Err(CommandError::BadRequest(format!(
                "las filas {first} y {n} tienen la misma clave ({}: {shown}): cada clave tiene que estar una sola vez en el archivo",
                key.names.join(", ")
            )));
        }
    }
    Ok(n)
}

/// What the import did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub inserted: u64,
    pub updated: u64,
    pub skipped: u64,
}

/// One statement on the import's session, stopping on `cancel_query`; an
/// error the outcome records is an error too.
async fn run(
    s: &mut Box<dyn Session>,
    entry: &SessionEntry,
    sql: &str,
    max_rows: usize,
) -> CommandResult<QueryOutcome> {
    let mut out = QueryOutcome::default();
    tokio::select! {
        r = s.execute(sql, max_rows, &mut out) => r.map_err(CommandError::from)?,
        _ = entry.cancel.notified() => return Err(CommandError::Cancelled),
    }
    if let Some(e) = out
        .error
        .take()
        .or_else(|| out.errors.first().map(|e| e.message.clone()))
    {
        return Err(CommandError::Sql(e));
    }
    Ok(out)
}

/// Which of `tuples` (key values, as [`KeyCols::values`] gives them) the
/// table has: for each, the row it has (every column the lookup read), or
/// `None`. Looked up with the driver's `IN` filter on each key column, in
/// chunks; a composite key's rows are matched here, exactly.
pub(crate) async fn lookup(
    s: &mut Box<dyn Session>,
    entry: &SessionEntry,
    driver: &dyn Driver,
    target: &ObjectRef,
    key: &KeyCols,
    tuples: &[Vec<Value>],
) -> CommandResult<Vec<Option<FoundRow>>> {
    let mut found: Vec<Option<FoundRow>> = vec![None; tuples.len()];
    let browse = s.browse_query(target, LOOKUP_LIMIT);
    for (c, chunk) in tuples.chunks(LOOKUP_CHUNK).enumerate() {
        let base = c * LOOKUP_CHUNK;
        let filters: Vec<ColumnFilter> = key
            .names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let mut seen = HashSet::new();
                ColumnFilter {
                    column: name.clone(),
                    op: FilterOp::In,
                    values: chunk
                        .iter()
                        .map(|t| t[i].clone())
                        .filter(|v| seen.insert(canon(v, key.numeric[i])))
                        .collect(),
                    sql: None,
                }
            })
            .collect();
        let sql = driver.filtered_browse(&browse, &filters).map_err(|e| match e {
            dbine_driver::Error::Unsupported(why) => CommandError::BadRequest(format!(
                "{} no puede buscar filas por clave ({why}): importá con «insertar todas las filas»",
                driver.info().name
            )),
            other => CommandError::from(other),
        })?;
        let out = run(s, entry, &sql, LOOKUP_LIMIT as usize).await?;
        let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
            continue;
        };
        if r.truncated || r.rows.len() >= LOOKUP_LIMIT as usize {
            return Err(CommandError::Sql(format!(
                "la búsqueda de {} claves en la tabla devolvió más de {LOOKUP_LIMIT} filas: no se puede saber cuáles existen",
                chunk.len()
            )));
        }
        let at: Vec<usize> = key
            .names
            .iter()
            .map(|n| {
                r.columns
                    .iter()
                    .position(|c| c.name == *n)
                    .or_else(|| {
                        r.columns
                            .iter()
                            .position(|c| c.name.eq_ignore_ascii_case(n))
                    })
                    .ok_or_else(|| {
                        CommandError::Sql(format!(
                            "la búsqueda por clave no devolvió la columna «{n}»"
                        ))
                    })
            })
            .collect::<CommandResult<_>>()?;
        let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
        let row_of = |row: &[Value]| -> Vec<(String, Value)> {
            names.iter().cloned().zip(row.iter().cloned()).collect()
        };
        let tuple_of = |row: &[Value]| -> Vec<Value> {
            at.iter()
                .map(|&i| row.get(i).cloned().unwrap_or(Value::Null))
                .collect()
        };
        // Exactly first; a row no key matched exactly is one the engine
        // found equal by its own rules (a case-insensitive collation, a
        // padded CHAR): then by case and trailing spaces.
        let mut exact: HashMap<String, usize> = HashMap::new();
        for (j, t) in chunk.iter().enumerate() {
            exact.entry(key.canonical(t)).or_insert(j);
        }
        let mut unmatched = Vec::new();
        for row in &r.rows {
            match exact.get(&key.canonical(&tuple_of(row))) {
                Some(&j) => found[base + j] = Some(row_of(row)),
                None => unmatched.push(row),
            }
        }
        if !unmatched.is_empty() {
            let mut loose: HashMap<String, Vec<usize>> = HashMap::new();
            for (j, t) in chunk.iter().enumerate() {
                if found[base + j].is_none() {
                    loose.entry(key.loose(t)).or_default().push(j);
                }
            }
            for row in unmatched {
                if let Some(js) = loose.get(&key.loose(&tuple_of(row))) {
                    for &j in js {
                        found[base + j].get_or_insert_with(|| row_of(row));
                    }
                }
            }
        }
    }
    Ok(found)
}

/// A row the lookup found in the table, column by column.
pub(crate) type FoundRow = Vec<(String, Value)>;

/// How one batch splits by the lookup: the rows to update (with the row
/// the table has), the rows to insert, and how many are skipped.
pub(crate) struct Split {
    pub update: Vec<(Vec<Value>, FoundRow)>,
    pub insert: Vec<Vec<Value>>,
    pub skipped: u64,
}

/// `rows` split by `found` (the lookup's answer for each) as `mode` says.
pub(crate) fn split(mode: WriteMode, rows: Vec<Vec<Value>>, found: Vec<Option<FoundRow>>) -> Split {
    let mut out = Split {
        update: Vec::new(),
        insert: Vec::new(),
        skipped: 0,
    };
    for (row, had) in rows.into_iter().zip(found) {
        match (mode, had) {
            (WriteMode::Update | WriteMode::Upsert, Some(old)) => out.update.push((row, old)),
            (WriteMode::Upsert | WriteMode::InsertNew, None) => out.insert.push(row),
            (WriteMode::Insert | WriteMode::Replace, _) => out.insert.push(row),
            (WriteMode::Update, None) | (WriteMode::InsertNew, Some(_)) => out.skipped += 1,
        }
    }
    out
}

/// The update of one existing row: its key as the filter, every other
/// imported column set; `old` is the row as the table has it (for engines
/// that rewrite a row whole).
pub(crate) fn row_change(
    columns: &[String],
    key: &KeyCols,
    row: &[Value],
    old: FoundRow,
) -> dbine_driver::RowChange {
    let mut by: Vec<(String, Value)> = key.names.iter().cloned().zip(key.values(row)).collect();
    // A document is written by its own id, as the grid edits it: the found
    // row's `_id` (Couchbase's `meta_id`, with Elasticsearch's `_routing`)
    // joins the key. Its value is the found row's, so it can't widen the
    // match.
    for id in ROW_IDS {
        if by.iter().any(|(n, _)| n == id) {
            continue;
        }
        if let Some((n, v)) = old.iter().find(|(n, v)| n == id && !v.is_null()) {
            by.push((n.clone(), v.clone()));
        }
    }
    dbine_driver::RowChange {
        key: by,
        set: columns
            .iter()
            .enumerate()
            .filter(|(i, _)| !key.at.contains(i))
            .map(|(i, c)| (c.clone(), row.get(i).cloned().unwrap_or(Value::Null)))
            .collect(),
        row: old,
        binary: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cols(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    fn types() -> Vec<(String, String)> {
        vec![
            ("id".into(), "integer".into()),
            ("code".into(), "varchar(10)".into()),
            ("price".into(), "numeric(10,2)".into()),
        ]
    }

    #[test]
    fn every_key_column_must_be_filled_by_the_file() {
        let e =
            KeyCols::new(&cols(&["id", "code"]), &cols(&["id", "price"]), &types()).unwrap_err();
        assert!(e.contains("code"), "{e}");
        assert!(KeyCols::new(&[], &cols(&["id"]), &types()).is_err());
        // Names match ignoring case, as the mapping wrote them.
        let k = KeyCols::new(&cols(&["ID"]), &cols(&["price", "id"]), &types()).unwrap();
        assert_eq!(k.at, [1]);
        assert_eq!(k.names, ["id"]);
    }

    #[test]
    fn a_text_key_takes_the_files_numbers_as_text_and_numbers_compare_by_value() {
        let k = KeyCols::new(
            &cols(&["code", "price"]),
            &cols(&["code", "price"]),
            &types(),
        )
        .unwrap();
        assert_eq!(k.values(&[json!(7), json!(5)]), [json!("7"), json!(5)]);
        assert_eq!(
            k.canonical(&[json!("7"), json!(5)]),
            k.canonical(&[json!("7"), json!("5.00")])
        );
        assert_eq!(
            k.canonical(&[json!("7"), json!(5.5)]),
            k.canonical(&[json!("7"), json!("5.50")])
        );
        assert_ne!(
            k.canonical(&[json!("7"), json!(5)]),
            k.canonical(&[json!("07"), json!(5)])
        );
        // Untyped (a target that describes nothing): values as they are.
        let k = KeyCols::new(&cols(&["code"]), &cols(&["code"]), &[]).unwrap();
        assert_eq!(k.values(&[json!(7)]), [json!(7)]);
    }

    #[test]
    fn keys_are_checked_before_writing() {
        let k = KeyCols::new(&cols(&["id"]), &cols(&["id", "code"]), &types()).unwrap();
        let rows = |v: Vec<Vec<Value>>| v.into_iter().map(Ok);
        assert_eq!(
            check_keys(
                &k,
                rows(vec![vec![json!(1), json!("a")], vec![json!(2), json!("b")]])
            )
            .unwrap(),
            2
        );
        let e = check_keys(
            &k,
            rows(vec![
                vec![json!(1), json!("a")],
                vec![json!(2), json!("b")],
                vec![json!("1"), json!("c")],
            ]),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("filas 1 y 3"), "{e}");
        let e = check_keys(&k, rows(vec![vec![json!(null), json!("a")]]))
            .unwrap_err()
            .to_string();
        assert!(e.contains("fila 1") && e.contains("«id»"), "{e}");
    }

    #[test]
    fn a_batch_splits_by_mode() {
        let rows = vec![vec![json!(1)], vec![json!(2)], vec![json!(3)]];
        let found = || {
            vec![
                Some(vec![("id".to_string(), json!(1))]),
                None,
                Some(vec![("id".to_string(), json!(3))]),
            ]
        };
        let s = split(WriteMode::Update, rows.clone(), found());
        assert_eq!((s.update.len(), s.insert.len(), s.skipped), (2, 0, 1));
        let s = split(WriteMode::Upsert, rows.clone(), found());
        assert_eq!((s.update.len(), s.insert.len(), s.skipped), (2, 1, 0));
        assert_eq!(s.insert, [vec![json!(2)]]);
        let s = split(WriteMode::InsertNew, rows, found());
        assert_eq!((s.update.len(), s.insert.len(), s.skipped), (0, 1, 2));
    }

    #[test]
    fn an_update_filters_by_the_key_and_sets_the_rest() {
        let k = KeyCols::new(&cols(&["code"]), &cols(&["id", "code"]), &types()).unwrap();
        let ch = row_change(
            &cols(&["id", "code"]),
            &k,
            &[json!(10), json!(7)],
            vec![("code".into(), json!("7")), ("id".into(), json!(1))],
        );
        assert_eq!(ch.key, [("code".to_string(), json!("7"))]);
        assert_eq!(ch.set, [("id".to_string(), json!(10))]);
        assert_eq!(ch.row.len(), 2);

        // A document found by another field is written by its own `_id`.
        let k = KeyCols::new(&cols(&["id"]), &cols(&["id", "code"]), &types()).unwrap();
        let ch = row_change(
            &cols(&["id", "code"]),
            &k,
            &[json!(1), json!("x")],
            vec![
                ("_id".into(), json!("AbC")),
                ("_routing".into(), Value::Null),
                ("id".into(), json!(1)),
            ],
        );
        assert_eq!(
            ch.key,
            [
                ("id".to_string(), json!(1)),
                ("_id".to_string(), json!("AbC"))
            ]
        );
    }

    #[test]
    fn loose_matching_ignores_case_and_padding_only() {
        let k = KeyCols::new(&cols(&["code"]), &cols(&["code"]), &types()).unwrap();
        assert_eq!(k.loose(&[json!("AbC  ")]), k.loose(&[json!("abc")]));
        assert_ne!(k.loose(&[json!("abc")]), k.loose(&[json!("abd")]));
    }
}
