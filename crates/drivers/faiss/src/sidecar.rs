//! The optional file of fields beside an index: Faiss keeps only vectors
//! and their int64 ids, so the rest of each record (title, text, source…)
//! is usually kept apart, keyed by the Faiss id. DBine reads and writes one
//! next to the index with the same name:
//!
//! - `<name>.jsonl`: a JSON object per line, with its `id`;
//! - `<name>.json`: an object keyed by id (`{"7": {…}}`) or an array of
//!   objects with their `id`.
//!
//! A new one is written as JSON Lines. Pickles (LangChain's `index.pkl`)
//! are never read: unpickling runs code.

use crate::format::io::write_err;
use dbine_driver::{Error, Result};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jsonl,
    Object,
    Array,
}

#[derive(Debug, Clone)]
pub struct Sidecar {
    pub path: PathBuf,
    pub format: Format,
    pub rows: HashMap<i64, Map<String, Value>>,
    /// Each field once, in the order the file first shows it.
    pub keys: Vec<String>,
    /// Entries without an id DBine can read, written back as they were.
    pub other: Vec<Value>,
}

/// `<dir>/<stem>.jsonl` and `.json` for an index file.
pub fn candidates(index: &Path) -> [(PathBuf, Format); 2] {
    let stem = index
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = index.parent().unwrap_or_else(|| Path::new("."));
    [
        (dir.join(format!("{stem}.jsonl")), Format::Jsonl),
        (dir.join(format!("{stem}.json")), Format::Object),
    ]
}

/// A pickle beside the index (LangChain's docstore), which DBine doesn't
/// open.
pub fn pickle(index: &Path) -> Option<PathBuf> {
    let p = index.with_extension("pkl");
    p.exists().then_some(p)
}

/// Take `key` out of `m`, the other keys keeping their order (with
/// serde_json's `preserve_order`, `Map::remove` swaps the last key in).
pub fn take_key(m: &mut Map<String, Value>, key: &str) -> Option<Value> {
    let mut found = None;
    let kept: Map<String, Value> = std::mem::take(m)
        .into_iter()
        .filter_map(|(k, v)| {
            if k == key && found.is_none() {
                found = Some(v);
                None
            } else {
                Some((k, v))
            }
        })
        .collect();
    *m = kept;
    found
}

fn id_of(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

impl Sidecar {
    pub fn new(index: &Path) -> Sidecar {
        let [(path, format), _] = candidates(index);
        Sidecar {
            path,
            format,
            rows: HashMap::new(),
            keys: Vec::new(),
            other: Vec::new(),
        }
    }

    /// The sidecar of `index`, if it has one.
    pub fn load(index: &Path) -> Result<Option<Sidecar>> {
        for (path, format) in candidates(index) {
            if !path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(|e| {
                Error::Query(format!(
                    "No se pudo leer el archivo de campos «{}»: {e}",
                    path.display()
                ))
            })?;
            return Self::parse(path, format, &text).map(Some);
        }
        Ok(None)
    }

    fn bad(path: &Path, e: impl std::fmt::Display) -> Error {
        Error::Query(format!(
            "El archivo de campos «{}» no es JSON válido: {e}",
            path.display()
        ))
    }

    pub fn parse(path: PathBuf, format: Format, text: &str) -> Result<Sidecar> {
        let mut s = Sidecar {
            path,
            format,
            rows: HashMap::new(),
            keys: Vec::new(),
            other: Vec::new(),
        };
        match format {
            Format::Jsonl => {
                for line in text.lines() {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let v: Value = serde_json::from_str(line).map_err(|e| Self::bad(&s.path, e))?;
                    s.take(v);
                }
            }
            _ => {
                let v: Value = serde_json::from_str(text).map_err(|e| Self::bad(&s.path, e))?;
                match v {
                    Value::Object(obj) => {
                        s.format = Format::Object;
                        for (k, v) in obj {
                            match (k.trim().parse::<i64>(), v) {
                                (Ok(id), Value::Object(m)) => s.put(id, m),
                                (_, v) => {
                                    let mut m = Map::new();
                                    m.insert(k, v);
                                    s.other.push(Value::Object(m));
                                }
                            }
                        }
                    }
                    Value::Array(items) => {
                        s.format = Format::Array;
                        for v in items {
                            s.take(v);
                        }
                    }
                    _ => return Err(Self::bad(&s.path, "")),
                }
            }
        }
        Ok(s)
    }

    /// An entry with its `id`.
    fn take(&mut self, v: Value) {
        match v {
            Value::Object(mut m) => match m.get("id").and_then(id_of) {
                Some(id) => {
                    take_key(&mut m, "id");
                    self.put(id, m);
                }
                None => self.other.push(Value::Object(m)),
            },
            other => self.other.push(other),
        }
    }

    fn note_keys(&mut self, m: &Map<String, Value>) {
        for k in m.keys() {
            if !self.keys.iter().any(|x| x == k) {
                self.keys.push(k.clone());
            }
        }
    }

    pub fn put(&mut self, id: i64, m: Map<String, Value>) {
        self.note_keys(&m);
        self.rows.insert(id, m);
    }

    /// Set the given fields of `id` (a null removes the field).
    pub fn merge(&mut self, id: i64, m: &Map<String, Value>) {
        let row = self.rows.entry(id).or_default();
        for (k, v) in m {
            if v.is_null() {
                take_key(row, k);
            } else {
                row.insert(k.clone(), v.clone());
            }
        }
        let snapshot = row.clone();
        self.note_keys(&snapshot);
    }

    pub fn remove(&mut self, id: i64) {
        self.rows.remove(&id);
    }

    /// After a flat index without ids loses vectors, the ones after them
    /// move down a position: their fields follow.
    pub fn renumber_after_removal(&mut self, removed: &[i64]) {
        let mut removed = removed.to_vec();
        removed.sort_unstable();
        let old = std::mem::take(&mut self.rows);
        for (id, m) in old {
            if removed.binary_search(&id).is_ok() {
                continue;
            }
            let shift = removed.partition_point(|&r| r < id) as i64;
            self.rows.insert(id - shift, m);
        }
    }

    pub fn text(&self) -> Result<String> {
        let mut ids: Vec<&i64> = self.rows.keys().collect();
        ids.sort_unstable();
        let with_id = |id: i64, m: &Map<String, Value>| {
            let mut o = Map::new();
            o.insert("id".into(), Value::from(id));
            for (k, v) in m {
                o.insert(k.clone(), v.clone());
            }
            Value::Object(o)
        };
        Ok(match self.format {
            Format::Jsonl => {
                let mut out = String::new();
                for &id in &ids {
                    out.push_str(&with_id(*id, &self.rows[id]).to_string());
                    out.push('\n');
                }
                for o in &self.other {
                    out.push_str(&o.to_string());
                    out.push('\n');
                }
                out
            }
            Format::Array => {
                let mut items: Vec<Value> = ids
                    .iter()
                    .map(|&&id| with_id(id, &self.rows[&id]))
                    .collect();
                items.extend(self.other.iter().cloned());
                serde_json::to_string_pretty(&Value::Array(items))
                    .map_err(|e| Error::Query(e.to_string()))?
            }
            Format::Object => {
                let mut o = Map::new();
                for &id in &ids {
                    o.insert(id.to_string(), Value::Object(self.rows[id].clone()));
                }
                for extra in &self.other {
                    if let Value::Object(m) = extra {
                        for (k, v) in m {
                            o.insert(k.clone(), v.clone());
                        }
                    }
                }
                serde_json::to_string_pretty(&Value::Object(o))
                    .map_err(|e| Error::Query(e.to_string()))?
            }
        })
    }

    /// Written whole beside the old one, then renamed over it.
    pub fn save(&self) -> Result<()> {
        let text = self.text()?;
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = dir.join(format!(".{name}.dbine-{}.tmp", std::process::id()));
        std::fs::write(&tmp, text).map_err(write_err)?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            write_err(e)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_layouts_read_and_write_back() {
        let p = PathBuf::from("/x/docs.jsonl");
        let s = Sidecar::parse(
            p.clone(),
            Format::Jsonl,
            "{\"id\": 2, \"t\": \"b\"}\n{\"id\": 1, \"t\": \"a\", \"n\": 3}\n",
        )
        .unwrap();
        assert_eq!(s.keys, vec!["t", "n"]);
        let text = s.text().unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines,
            vec![
                serde_json::json!({"id": 1, "t": "a", "n": 3}),
                serde_json::json!({"id": 2, "t": "b"})
            ]
        );
        let o = Sidecar::parse(p.clone(), Format::Object, "{\"7\": {\"t\": \"x\"}}").unwrap();
        assert_eq!(o.format, Format::Object);
        assert_eq!(o.rows[&7]["t"], "x");
        let a = Sidecar::parse(
            p,
            Format::Object,
            "[{\"id\": \"9\", \"t\": \"y\"}, {\"sin\": 1}]",
        )
        .unwrap();
        assert_eq!(a.format, Format::Array);
        assert_eq!(a.rows[&9]["t"], "y");
        assert_eq!(a.other.len(), 1);
        assert!(a.text().unwrap().contains("\"sin\""));
    }

    #[test]
    fn fields_follow_their_vector_when_positions_move_down() {
        let mut s = Sidecar::parse(
            PathBuf::from("/x/a.jsonl"),
            Format::Jsonl,
            "{\"id\":0,\"t\":0}\n{\"id\":1,\"t\":1}\n{\"id\":2,\"t\":2}\n{\"id\":3,\"t\":3}\n",
        )
        .unwrap();
        s.renumber_after_removal(&[1]);
        assert_eq!(s.rows[&0]["t"], 0);
        assert_eq!(s.rows[&1]["t"], 2);
        assert_eq!(s.rows[&2]["t"], 3);
        assert!(!s.rows.contains_key(&3));
    }
}
