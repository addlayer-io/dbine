//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! Chroma collections.
//!
//! Chroma can't sum or hash records on the server, nor filter them by a
//! hash or a range of their id, so DBine does both while it pages:
//!
//! - **Buckets.** By a hash of the record id ([`Buckets::Hash`]): the FNV-1a
//!   of its text modulo `n`. [`Buckets::Range`] isn't offered: Chroma's ids
//!   are text, and it has no smallest or largest one without reading every
//!   record (`key_range` says so, and the sync then groups by hash).
//! - **Summary.** Each record's row (the compared columns, as the read
//!   hands them over: nested JSON with its keys sorted, the embedding's
//!   numbers at six significant digits) hashed with FNV-1a, summed per
//!   bucket. A cosine collection keeps its embeddings normalized and gives
//!   them back with float32 rounding (`2` reads as `1.9999999`), so a copy
//!   never matches its source to the last digit. `Keys` hashes the id only;
//!   `Sizes` takes the embedding and sparse vectors by their length. Each
//!   side pages its collection once (only reads).
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […]}}`, which the read applies to the
//!   records it pages ([`read_filter`]).
//! - **Apply.** The target's records of those buckets (all of them for an
//!   empty list) are hashed the same way; each source row is then added
//!   (new id), written again whole (another hash: deleted and added, so
//!   metadata keys the source doesn't have go too) or left alone, and the
//!   target ids the source doesn't have are deleted. Chroma has no
//!   transactions: what was applied before a failure stays, and running the
//!   sync again finishes it.

use crate::edit::Slot;
use crate::transfer::{chroma_filter, ready, record_of, rows_of, ChromaFilter, Record};
use crate::ChromaSession;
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

/// The hash bucket of an id.
pub fn bucket_of(id: &str, n: u64) -> i64 {
    (fnv(id.as_bytes()) % n.max(1)) as i64
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "Chroma agrupa los registros por un hash de su id, no por rangos".into(),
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
    /// The record with this id falls in one of the buckets.
    pub fn holds(&self, id: &J) -> bool {
        self.keep
            .binary_search(&bucket_of(&id.text(), self.n))
            .is_ok()
    }
}

/// A read's filter: Chroma's own, and the buckets of a sync.
#[derive(Debug, Default)]
pub struct ReadFilter {
    pub chroma: ChromaFilter,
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

/// A read's filter: Chroma's (JSON) or a sync's buckets.
pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(ReadFilter::default());
    };
    let j = J::parse(t).map_err(|_| crate::transfer::bad_filter())?;
    let Some(inner) = j.get(MARKER) else {
        return Ok(ReadFilter {
            chroma: chroma_filter(j)?,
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
                chroma: ChromaFilter::default(),
                buckets: Some(BucketFilter { n, keep }),
            })
        }
        _ => Err(Error::Query("filtro de sincronización no válido".into())),
    }
}

/// `j` with every object's keys sorted.
fn canonical(j: &J) -> J {
    crate::collection::sorted(j)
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
                    J::Obj(_) => j.get("indices").and_then(J::as_arr).map_or(0, <[J]>::len),
                    _ => 0,
                })
                .unwrap_or(s.len()),
            _ => 0,
        };
        return format!("len:{len}").into_bytes();
    }
    let c = match c {
        Cell::Text(s) if vector => match dbine_driver::vector::parse(s) {
            Some(nums) => Cell::Text(rounded(&nums)),
            None => c.clone(),
        },
        Cell::Json(s) => match J::parse(s) {
            Ok(j) => Cell::Json(canonical(&j).compact()),
            Err(_) => c.clone(),
        },
        other => other.clone(),
    };
    serde_json::to_vec(&c).unwrap_or_default()
}

/// A dense vector's numbers at six significant digits.
fn rounded(nums: &[f64]) -> String {
    let parts: Vec<String> = nums
        .iter()
        .map(|x| {
            let s = format!("{x:.5e}");
            // `-0` and `0` are the same number.
            if *x == 0.0 {
                "0".into()
            } else {
                s
            }
        })
        .collect();
    format!("[{}]", parts.join(","))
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

fn is_vector(s: &Slot) -> bool {
    matches!(s, Slot::Embedding | Slot::Metadata { sparse: true, .. })
}

/// The columns the hashes compare, and which are vectors. `Keys`: the id
/// alone.
fn compared(spec: &DeltaSpec, cols: &[(String, Slot)]) -> Vec<(usize, bool)> {
    cols.iter()
        .enumerate()
        .filter(|(_, (n, s))| match spec.depth {
            DeltaDepth::Keys => *s == Slot::Id,
            _ => spec.columns.iter().any(|x| x == n) || *s == Slot::Id,
        })
        .map(|(i, (_, s))| (i, is_vector(s)))
        .collect()
}

fn check_key(spec: &DeltaSpec) -> Result<()> {
    if spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id") {
        Ok(())
    } else {
        Err(Error::Unsupported(
            "Chroma sincroniza por el id de cada registro: la clave tiene que ser «id»".into(),
        ))
    }
}

/// The hashed columns, in the order both sides hash them: `id`, then the
/// compared ones. `types`: the columns' types, to know the sparse vectors.
fn hash_layout(spec: &DeltaSpec, types: &[TransferColumn]) -> Vec<(String, Slot)> {
    let mut names = vec!["id".to_string()];
    names.extend(spec.columns.iter().filter(|c| *c != "id").cloned());
    ChromaSession::load_columns(&names, types)
}

impl ChromaSession {
    /// The sparse vector columns of `spec.table`, as transfer columns (the
    /// rest need no type to be hashed).
    async fn sparse_types(&self, spec: &DeltaSpec) -> Result<Vec<TransferColumn>> {
        let info = self.info(&spec.table.name).await?;
        Ok(crate::collection::metadata_keys(&info.raw, &J::Null)
            .into_iter()
            .filter(|(_, t)| t == "sparse_vector")
            .map(|(k, t)| TransferColumn {
                name: crate::rows::metadata_column(&k),
                type_name: t,
                nullable: true,
            })
            .collect())
    }

    /// Each record of `spec.table` in `keep` (all when `None`): its id and
    /// the hash of its compared row.
    async fn record_hashes(
        &self,
        spec: &DeltaSpec,
        types: &[TransferColumn],
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(String, i64, u64),
    ) -> Result<()> {
        let info = self.info(&spec.table.name).await?;
        let cols = hash_layout(spec, types);
        let picked = compared(spec, &cols);
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        let used: Vec<(String, Slot)> = picked.iter().map(|(i, _)| cols[*i].clone()).collect();
        let include = crate::transfer::include(&used);
        self.get_all(
            &info,
            &Obj::new(),
            &include,
            crate::transfer::PAGE,
            |page| {
                let ids = page.get("ids").and_then(J::as_arr).unwrap_or_default();
                for (i, row) in rows_of(page, &cols).into_iter().enumerate() {
                    let Some(id) = ids.get(i).map(J::text) else {
                        continue;
                    };
                    let bucket = bucket_of(&id, n);
                    if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                        continue;
                    }
                    let cells: Vec<&Cell> = picked.iter().map(|(i, _)| &row[*i]).collect();
                    each(id, bucket, row_hash(&cells, &vectors, spec.depth));
                }
                Ok(())
            },
        )
        .await
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let types = self.sparse_types(spec).await?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.record_hashes(spec, &types, n, None, |_, bucket, h| {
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
        self.writable(crate::READ_ONLY_WRITE_RECORDS)?;
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        let info = self.info(&spec.table.name).await?;
        let mut types = self.sparse_types(spec).await?;
        types.extend(columns.iter().cloned());
        // The target's records of those buckets.
        let mut target: HashMap<String, u64> = HashMap::new();
        self.record_hashes(spec, &types, n, keep.as_deref(), |id, _, h| {
            target.insert(id, h);
        })
        .await?;
        // The source rows, as the target loads them.
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let cols = Self::load_columns(&names, &types);
        let Some(id_at) = cols.iter().position(|(_, s)| *s == Slot::Id) else {
            return Err(Error::Query(
                "para sincronizar registros hace falta la columna «id»".into(),
            ));
        };
        // Hashed in the order the summary hashes them.
        let hash_cols = hash_layout(spec, &types);
        let picked = compared(spec, &hash_cols);
        let at: Vec<Option<usize>> = picked
            .iter()
            .map(|(i, _)| names.iter().position(|x| *x == hash_cols[*i].0))
            .collect();
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        let mut out = DeltaResult {
            notes: vec![
                "Chroma no tiene transacciones: los cambios se aplican a medida que se leen; si la sincronización se corta, lo aplicado queda y volver a correrla la termina."
                    .into(),
            ],
            ..Default::default()
        };
        let limit = self.batch_limit().await;
        let mut reviewed = 0u64;
        let (mut adds, mut stale): (Vec<Record>, Vec<J>) = (Vec::new(), Vec::new());
        let null = Cell::Null;
        while let Some(batch) = source.next().await {
            for row in &batch.rows {
                reviewed += 1;
                let Some(id) = row.get(id_at).filter(|c| !matches!(c, Cell::Null)) else {
                    return Err(Error::Query(format!(
                        "Fila {reviewed}: un registro sin id no se puede sincronizar"
                    )));
                };
                let id = crate::edit::record_id(&id.to_json())?.text();
                let cells: Vec<&Cell> = at
                    .iter()
                    .map(|i| i.and_then(|i| row.get(i)).unwrap_or(&null))
                    .collect();
                let h = row_hash(&cells, &vectors, spec.depth);
                match target.remove(&id) {
                    Some(t) if t == h => continue,
                    Some(_) => {
                        out.updated += 1;
                        stale.push(J::Str(id.clone()));
                    }
                    None => out.inserted += 1,
                }
                let r = record_of(row, &cols)
                    .map_err(|e| Error::Query(format!("Fila {reviewed}: {e}")))?;
                adds.push(ready(r, reviewed)?);
                if adds.len() >= limit {
                    self.delete_ids(&info, &std::mem::take(&mut stale)).await?;
                    self.send_records(&info, "add", std::mem::take(&mut adds), limit)
                        .await?;
                }
            }
            progress(reviewed);
        }
        self.delete_ids(&info, &stale).await?;
        self.send_records(&info, "add", adds, limit).await?;
        // What the target has and the source doesn't.
        let gone: Vec<J> = target.into_keys().map(J::Str).collect();
        out.deleted = self.delete_ids(&info, &gone).await?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(depth: DeltaDepth, columns: &[&str]) -> DeltaSpec {
        DeltaSpec {
            table: dbine_driver::ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: "docs".into(),
            },
            key: vec!["id".into()],
            columns: columns.iter().map(|c| c.to_string()).collect(),
            buckets: Buckets::Hash { n: 16 },
            depth,
            max_cores: 0,
        }
    }

    #[test]
    fn the_buckets_travel_in_the_read_filter() {
        let s = spec(DeltaDepth::Full, &["id", "n"]);
        let text = filter_text(&s, &[5, 2, 5]).unwrap();
        assert_eq!(text, r#"{"dbine_delta":{"n":16,"in":[2,5]}}"#);
        let f = read_filter(Some(&text)).unwrap();
        let b = f.buckets.unwrap();
        assert_eq!(b.keep, [2, 5]);
        let id = J::Str("abc".into());
        assert_eq!(b.holds(&id), [2, 5].contains(&bucket_of("abc", 16)));
        // Chroma's own filter, or nothing.
        let f = read_filter(Some(r#"{"n":{"$gt":1}}"#)).unwrap();
        assert!(f.buckets.is_none());
        assert_eq!(f.chroma.fields[0].0, "where");
        assert!(read_filter(None).unwrap().buckets.is_none());
        assert!(read_filter(Some("n > 1")).is_err());
        assert!(read_filter(Some(r#"{"dbine_delta":{"n":"x"}}"#)).is_err());
        // Ranges aren't Chroma's.
        let mut r = spec(DeltaDepth::Full, &[]);
        r.buckets = Buckets::Range {
            column: "id".into(),
            lo: 0,
            hi: 10,
            width: 5,
            n: 2,
        };
        assert!(matches!(filter_text(&r, &[1]), Err(Error::Unsupported(_))));
    }

    #[test]
    fn rows_hash_alike_whatever_their_key_order_and_sizes_go_by_length() {
        let a = Cell::Json(r#"{"x":1,"y":2}"#.into());
        let b = Cell::Json(r#"{"y":2,"x":1}"#.into());
        assert_eq!(
            row_hash(&[&a], &[false], DeltaDepth::Full),
            row_hash(&[&b], &[false], DeltaDepth::Full)
        );
        let v1 = Cell::Text("[1,2,3]".into());
        let v2 = Cell::Text("[3,2,1]".into());
        assert_ne!(
            row_hash(&[&v1], &[true], DeltaDepth::Full),
            row_hash(&[&v2], &[true], DeltaDepth::Full)
        );
        assert_eq!(
            row_hash(&[&v1], &[true], DeltaDepth::Sizes),
            row_hash(&[&v2], &[true], DeltaDepth::Sizes)
        );
        // A cosine collection's float32 rounding is the same embedding.
        let back = Cell::Text("[1.9999999,0.49999997,0]".into());
        let orig = Cell::Text("[2,0.5,-0]".into());
        assert_eq!(
            row_hash(&[&back], &[true], DeltaDepth::Full),
            row_hash(&[&orig], &[true], DeltaDepth::Full)
        );
        assert_ne!(
            row_hash(&[&Cell::Text("[2.001]".into())], &[true], DeltaDepth::Full),
            row_hash(&[&Cell::Text("[2]".into())], &[true], DeltaDepth::Full)
        );
    }

    #[test]
    fn keys_compare_the_id_only() {
        let cols = hash_layout(&spec(DeltaDepth::Keys, &["id", "n", "embedding"]), &[]);
        assert_eq!(
            compared(&spec(DeltaDepth::Keys, &["n"]), &cols),
            [(0, false)]
        );
        let full = compared(&spec(DeltaDepth::Full, &["id", "n", "embedding"]), &cols);
        assert_eq!(full, [(0, false), (1, false), (2, true)]);
        assert!(check_key(&DeltaSpec {
            key: vec!["n".into()],
            ..spec(DeltaDepth::Full, &[])
        })
        .is_err());
    }
}
