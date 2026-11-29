//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! Milvus collections.
//!
//! Milvus can't sum or hash entities on the server, so DBine does it while
//! it pages through them by primary key:
//!
//! - **Buckets.** By a hash of the primary key ([`Buckets::Hash`]): the
//!   FNV-1a of its text modulo `n`. [`Buckets::Range`] isn't offered:
//!   Milvus can't give a key range without reading every entity
//!   (`key_range` says so, and the sync then groups by hash).
//! - **Summary.** Each entity's row (the compared columns, as the read hands
//!   them over: nested JSON with its keys sorted) hashed with FNV-1a, summed
//!   per bucket. `Keys` hashes the key only; `Sizes` takes the vectors by
//!   their length. Each side reads its collection once (only reads).
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […]}}`, which the read applies to the
//!   entities it pages through ([`read_filter`]); any other filter is a
//!   Milvus boolean expression.
//! - **Apply.** The target's entities of those buckets (all of them for an
//!   empty list) are hashed the same way; each source row is then inserted
//!   (a new key), upserted whole (another hash) or left alone, and the
//!   target keys the source doesn't have are deleted. Milvus has no
//!   transactions: what was applied before a failure stays, and running the
//!   sync again finishes it.

use crate::transfer::{entity_of, layout, pk_literal, row_of, Col, LOAD_ROWS, PAGE};
use crate::MilvusSession;
use dbine_driver::transfer::{
    BatchSource, BucketSum, Buckets, Cell, DeltaDepth, DeltaResult, DeltaSpec, Progress,
    TransferColumn,
};
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::{BTreeMap, HashMap};

/// The marker of a bucket filter in a read's filter.
const MARKER: &str = "dbine_delta";

/// FNV-1a, 64 bits.
pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A key as the hashes see it: an integer in decimal, text as it is.
pub fn key_text(v: &J) -> Option<String> {
    match v {
        J::Num(n) => Some(n.to_string()),
        J::Str(s) => Some(s.clone()),
        _ => None,
    }
}

/// A row's key cell, as [`key_text`] gives it.
pub fn cell_key(c: &Cell) -> Option<String> {
    match c {
        Cell::Int(i) => Some(i.to_string()),
        Cell::UInt(u) => Some(u.to_string()),
        Cell::Text(s) => Some(s.clone()),
        _ => None,
    }
}

/// The hash bucket of a key.
pub fn bucket_of(key: &str, n: u64) -> i64 {
    (fnv(key.as_bytes()) % n.max(1)) as i64
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "Milvus agrupa las entidades por un hash de su clave, no por rangos".into(),
        )),
    }
}

/// The buckets a read keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct BucketFilter {
    pub n: u64,
    /// Sorted.
    pub keep: Vec<i64>,
}

impl BucketFilter {
    /// Entity `e` (with its key `pk`) falls in one of the buckets.
    pub fn holds(&self, e: &J, pk: &str) -> bool {
        e.get(pk)
            .and_then(key_text)
            .is_some_and(|k| self.keep.binary_search(&bucket_of(&k, self.n)).is_ok())
    }
}

/// A read's filter: a Milvus expression, and the buckets of a sync.
#[derive(Debug, Default)]
pub struct ReadFilter {
    pub expr: Option<String>,
    pub buckets: Option<BucketFilter>,
}

/// The filter text of the changed buckets (see [`read_filter`]).
pub fn filter_text(spec: &DeltaSpec, buckets: &[i64]) -> Result<String> {
    let n = hash_buckets(&spec.buckets)?;
    let mut keep = buckets.to_vec();
    keep.sort_unstable();
    keep.dedup();
    let inner = J::Obj(vec![
        ("n".into(), J::Num(n.into())),
        (
            "in".into(),
            J::Arr(keep.into_iter().map(|b| J::Num(b.into())).collect()),
        ),
    ]);
    Ok(J::Obj(vec![(MARKER.into(), inner)]).compact())
}

/// A read's filter: a sync's buckets, or a Milvus boolean expression.
pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(ReadFilter::default());
    };
    let marker = J::parse(t).ok().and_then(|j| j.get(MARKER).cloned());
    let Some(inner) = marker else {
        return Ok(ReadFilter {
            expr: Some(t.to_string()),
            buckets: None,
        });
    };
    let n = inner.get("n").and_then(J::as_u64);
    let keep: Option<Vec<i64>> = inner.get("in").and_then(J::as_arr).and_then(|a| {
        a.iter()
            .map(|x| match x {
                J::Num(n) => n.as_i64(),
                _ => None,
            })
            .collect()
    });
    match (n, keep) {
        (Some(n), Some(mut keep)) => {
            keep.sort_unstable();
            Ok(ReadFilter {
                expr: None,
                buckets: Some(BucketFilter { n, keep }),
            })
        }
        _ => Err(Error::Query("filtro de sincronización no válido".into())),
    }
}

/// `j` with every object's keys sorted.
fn canonical(j: &J) -> J {
    match j {
        J::Obj(o) => {
            let mut o: Obj = o.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
            o.sort_by(|a, b| a.0.cmp(&b.0));
            J::Obj(o)
        }
        J::Arr(a) => J::Arr(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// A cell as the row hash sees it: nested JSON with sorted keys; `Sizes`
/// takes vectors (`vector`) by their length.
fn cell_bytes(c: &Cell, vector: bool, depth: DeltaDepth) -> Vec<u8> {
    if vector && depth == DeltaDepth::Sizes {
        let len = match c {
            Cell::Text(s) | Cell::Json(s) => J::parse(s)
                .ok()
                .map(|j| match &j {
                    J::Arr(a) => a.len(),
                    J::Obj(o) => o.len(),
                    _ => 0,
                })
                .unwrap_or(s.len()),
            _ => 0,
        };
        return format!("len:{len}").into_bytes();
    }
    let c = match c {
        Cell::Json(s) => match J::parse(s) {
            Ok(j) => Cell::Json(canonical(&j).compact()),
            Err(_) => c.clone(),
        },
        other => other.clone(),
    };
    serde_json::to_vec(&c).unwrap_or_default()
}

/// The hash of a row's compared cells (`vectors`: which are vectors).
pub fn row_hash(cells: &[&Cell], vectors: &[bool], depth: DeltaDepth) -> u64 {
    let mut bytes = Vec::new();
    for (c, v) in cells.iter().zip(vectors) {
        bytes.extend(cell_bytes(c, *v, depth));
        bytes.push(0x1f);
    }
    fnv(&bytes)
}

fn is_vector(c: &Col) -> bool {
    matches!(c, Col::Field(f) if f.is_vector())
}

/// The columns the hashes compare (the key first), and which are vectors.
/// `Keys`: the key alone.
fn compared(spec: &DeltaSpec, pk: &str) -> Vec<String> {
    let mut names = vec![pk.to_string()];
    if spec.depth != DeltaDepth::Keys {
        names.extend(spec.columns.iter().filter(|c| *c != pk).cloned());
    }
    names
}

fn check_key(spec: &DeltaSpec, pk: &str) -> Result<()> {
    if spec.key.len() == 1 && spec.key[0] == pk {
        Ok(())
    } else {
        Err(Error::Unsupported(format!(
            "Milvus sincroniza por la clave primaria de cada entidad: la clave tiene que ser «{pk}»"
        )))
    }
}

impl MilvusSession {
    /// Each entity of `spec.table` in `keep` (all when `None`): its key and
    /// the hash of its compared row.
    async fn entity_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(String, i64, u64),
    ) -> Result<()> {
        let c = self.describe(&spec.table.name).await?;
        let pk = c.pk().map(|f| f.name.clone()).unwrap_or_default();
        check_key(spec, &pk)?;
        let names = compared(spec, &pk);
        let cols = layout(&c, &[], Some(&names));
        let vectors: Vec<bool> = cols.iter().map(|(_, c)| is_vector(c)).collect();
        let mut output: Vec<J> = vec![J::Str(pk.clone())];
        let mut meta = false;
        for (_, col) in &cols {
            match col {
                Col::Field(f) if f.name != pk => output.push(J::Str(f.name.clone())),
                Col::Key(_) => meta = true,
                _ => {}
            }
        }
        if meta {
            output.push(J::Str("$meta".into()));
        }
        self.scan(&c, None, &output, PAGE, |rows| {
            for r in rows {
                let Some(key) = r.get(&pk).and_then(key_text) else {
                    continue;
                };
                let bucket = bucket_of(&key, n);
                if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                    continue;
                }
                let row = row_of(r, &cols);
                let cells: Vec<&Cell> = row.iter().collect();
                each(key, bucket, row_hash(&cells, &vectors, spec.depth));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.entity_hashes(spec, n, None, |_, bucket, h| {
            let e = sums.entry(bucket).or_default();
            e.0 += 1;
            e.1 += h as u128;
        })
        .await?;
        Ok(sums
            .into_iter()
            .map(|(bucket, (rows, sum))| BucketSum {
                bucket,
                rows,
                sum: sum.to_string(),
            })
            .collect())
    }

    pub(crate) async fn delta_apply_to(
        &self,
        spec: &DeltaSpec,
        buckets: &[i64],
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<DeltaResult> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir entidades.".into(),
            ));
        }
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        // The target's entities of those buckets.
        let mut target: HashMap<String, u64> = HashMap::new();
        self.entity_hashes(spec, n, keep.as_deref(), |key, _, h| {
            target.insert(key, h);
        })
        .await?;
        let c = self.describe(&spec.table.name).await?;
        let pk = c
            .pk()
            .cloned()
            .ok_or_else(|| Error::Query("la colección no tiene clave primaria".into()))?;
        // The source rows, as the target loads them.
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let Some(key_at) = names.iter().position(|n| *n == pk.name) else {
            return Err(Error::Query(format!(
                "para sincronizar entidades hace falta la columna «{}»",
                pk.name
            )));
        };
        let cols = self.load_columns(&c, &names, true)?;
        // Hashed in the order the summary hashes them.
        let order = compared(spec, &pk.name);
        let hash_cols = layout(&c, &[], Some(&order));
        let at: Vec<Option<usize>> = hash_cols
            .iter()
            .map(|(n, _)| names.iter().position(|x| x == n))
            .collect();
        let vectors: Vec<bool> = hash_cols.iter().map(|(_, c)| is_vector(c)).collect();
        let mut out = DeltaResult {
            notes: vec![
                "Milvus no tiene transacciones: los cambios se aplican a medida que se leen; si la sincronización se corta, lo aplicado queda y volver a correrla la termina."
                    .into(),
            ],
            ..Default::default()
        };
        let mut reviewed = 0u64;
        let mut pending: Vec<J> = Vec::new();
        let null = Cell::Null;
        while let Some(batch) = source.next().await {
            for row in &batch.rows {
                reviewed += 1;
                let Some(key) = row.get(key_at).and_then(cell_key) else {
                    return Err(Error::Query(format!(
                        "Fila {reviewed}: una entidad sin clave no se puede sincronizar"
                    )));
                };
                let cells: Vec<&Cell> = at
                    .iter()
                    .map(|i| i.and_then(|i| row.get(i)).unwrap_or(&null))
                    .collect();
                let h = row_hash(&cells, &vectors, spec.depth);
                match target.remove(&key) {
                    Some(t) if t == h => continue,
                    Some(_) => out.updated += 1,
                    None => out.inserted += 1,
                }
                let e = entity_of(row, &cols)
                    .map_err(|e| Error::Query(format!("Fila {reviewed}: {e}")))?;
                pending.push(J::Obj(e));
                if pending.len() >= LOAD_ROWS {
                    self.upsert(&c.name, std::mem::take(&mut pending), false)
                        .await?;
                }
            }
            progress(reviewed);
        }
        self.upsert(&c.name, pending, false).await?;
        // What the target has and the source doesn't.
        let gone: Vec<String> = target
            .into_keys()
            .map(|k| {
                let v = match pk.ty.as_str() {
                    "VarChar" => J::Str(k),
                    _ => J::parse(&k).unwrap_or(J::Str(k)),
                };
                pk_literal(&pk, &v)
            })
            .collect();
        self.delete_keys(&c, &gone).await?;
        out.deleted = gone.len() as u64;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::tests::j;
    use dbine_driver::ObjectRef;

    fn spec(depth: DeltaDepth) -> DeltaSpec {
        DeltaSpec {
            table: ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: "docs".into(),
            },
            key: vec!["id".into()],
            columns: vec!["id".into(), "title".into(), "emb".into()],
            buckets: Buckets::Hash { n: 16 },
            depth,
            max_cores: 1,
        }
    }

    #[test]
    fn bucket_filters_travel_in_the_read_filter() {
        let text = filter_text(&spec(DeltaDepth::Full), &[3, 1, 3]).unwrap();
        assert_eq!(text, r#"{"dbine_delta":{"n":16,"in":[1,3]}}"#);
        let f = read_filter(Some(&text)).unwrap();
        let b = f.buckets.unwrap();
        assert_eq!(b.keep, [1, 3]);
        assert!(f.expr.is_none());
        let key = (0..1000)
            .map(|i| i.to_string())
            .find(|k| bucket_of(k, 16) == 3)
            .unwrap();
        assert!(b.holds(&j(&format!(r#"{{"id":{key}}}"#)), "id"));
        let plain = read_filter(Some("price > 3")).unwrap();
        assert_eq!(plain.expr.as_deref(), Some("price > 3"));
        assert!(read_filter(Some(r#"{"dbine_delta":{"n":"x"}}"#)).is_err());
        assert!(read_filter(None).unwrap().expr.is_none());
        let mut r = spec(DeltaDepth::Full);
        r.buckets = Buckets::Range {
            column: "id".into(),
            lo: 0,
            hi: 10,
            width: 5,
            n: 2,
        };
        assert!(filter_text(&r, &[0]).is_err());
    }

    #[test]
    fn hashes_by_value_and_by_size() {
        let a = Cell::Json(r#"{"b":1,"a":2}"#.into());
        let b = Cell::Json(r#"{"a":2,"b":1}"#.into());
        assert_eq!(
            row_hash(&[&a], &[false], DeltaDepth::Full),
            row_hash(&[&b], &[false], DeltaDepth::Full)
        );
        let v1 = Cell::Text("[1,2]".into());
        let v2 = Cell::Text("[3,4]".into());
        assert_ne!(
            row_hash(&[&v1], &[true], DeltaDepth::Full),
            row_hash(&[&v2], &[true], DeltaDepth::Full)
        );
        assert_eq!(
            row_hash(&[&v1], &[true], DeltaDepth::Sizes),
            row_hash(&[&v2], &[true], DeltaDepth::Sizes)
        );
        assert_eq!(compared(&spec(DeltaDepth::Keys), "id"), ["id"]);
        assert_eq!(
            compared(&spec(DeltaDepth::Full), "id"),
            ["id", "title", "emb"]
        );
        assert!(check_key(&spec(DeltaDepth::Full), "pk").is_err());
        assert_eq!(cell_key(&Cell::Int(5)).as_deref(), Some("5"));
        assert_eq!(
            key_text(&j("9007199254740993")).as_deref(),
            Some("9007199254740993")
        );
    }
}
