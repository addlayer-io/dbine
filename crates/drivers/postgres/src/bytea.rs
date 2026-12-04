//! Bytes written into a `bytea` column: a whole `0x…` (a file loaded into
//! the cell with "Cargar desde archivo…", or bytes the results gave as
//! `json_bytes`) becomes bytea's hex input, `\x…`, which every string
//! literal of the family writes into the column as those bytes. Shared by
//! the PostgreSQL driver and Aurora DSQL (`#[path]`).

use dbine_driver::ResultColumn;
use serde_json::Value;

/// A column type that holds bytes as `bytea` does: `bytea` (PostgreSQL and
/// the engines built on it) or CockroachDB's `bytes`; not an array of them.
pub fn is_bytea(type_name: &str) -> bool {
    let t = type_name.trim().to_ascii_lowercase();
    matches!(t.as_str(), "bytea" | "bytes")
}

/// `v` as bytea's hex input when it's a whole `0x…` for a `bytea` column;
/// `None` for any other column or value (a value cut at 1 KiB, `0x……`,
/// included: it isn't bytes to write).
pub fn bytea_value(type_name: &str, v: &Value) -> Option<Value> {
    let hex = dbine_driver::json_bytes_hex(v)?;
    is_bytea(type_name).then(|| Value::String(format!("\\x{}", hex.to_ascii_lowercase())))
}

/// `(column, value)` pairs (an update's `SET` or a key) with
/// [`bytea_value`] applied by the column's name (the same spelling first,
/// then any case); a column `types` doesn't list stays as it is.
pub fn bytea_pairs(types: &[ResultColumn], pairs: &mut [(String, Value)]) {
    for (name, value) in pairs.iter_mut() {
        let col = types
            .iter()
            .find(|c| &c.name == name)
            .or_else(|| types.iter().find(|c| c.name.eq_ignore_ascii_case(name)));
        if let Some(new) = col.and_then(|c| bytea_value(&c.type_name, value)) {
            *value = new;
        }
    }
}

/// Rows of an INSERT (in `columns`' order) with [`bytea_value`] applied.
pub fn bytea_rows(columns: &[ResultColumn], rows: &[Vec<Value>]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|r| {
            r.iter()
                .enumerate()
                .map(|(i, v)| {
                    columns
                        .get(i)
                        .and_then(|c| bytea_value(&c.type_name, v))
                        .unwrap_or_else(|| v.clone())
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn whole_hex_becomes_bytea_text() {
        let types = [
            ResultColumn::new("b", "bytea"),
            ResultColumn::new("c", "BYTES"),
            ResultColumn::new("t", "text"),
        ];
        let mut pairs = vec![
            ("b".to_string(), json!("0x00FF")),
            ("C".to_string(), json!("0xAB")),
            ("t".to_string(), json!("0x00FF")),
        ];
        bytea_pairs(&types, &mut pairs);
        assert_eq!(pairs[0].1, json!("\\x00ff"));
        assert_eq!(pairs[1].1, json!("\\xab"));
        assert_eq!(pairs[2].1, json!("0x00FF"));
        // A cut value, a NULL, a bytea array and an unlisted column stay.
        let mut pairs = vec![
            ("b".to_string(), json!("0x00…")),
            ("b".to_string(), Value::Null),
            ("x".to_string(), json!("0x00FF")),
        ];
        let before = pairs.clone();
        bytea_pairs(&types, &mut pairs);
        assert_eq!(pairs, before);
        assert!(!is_bytea("bytea[]") && !is_bytea("_bytea"));
        assert_eq!(
            bytea_rows(&types, &[vec![json!(1), json!("0x0A"), json!("x")]]),
            vec![vec![json!(1), json!("\\x0a"), json!("x")]]
        );
    }
}
