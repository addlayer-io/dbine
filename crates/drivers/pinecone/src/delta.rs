//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! Pinecone indexes (each in its tab's namespace).
//!
//! Pinecone can't sum or hash records on the server, nor filter them by a
//! hash or a range of their id, so DBine does both while it reads:
//!
//! - **Buckets.** By a hash of the record id ([`Buckets::Hash`]): the
//!   FNV-1a of its text modulo `n`. [`Buckets::Range`] isn't offered:
//!   Pinecone's ids are text, with no range (`key_range` says so, and the
//!   sync then groups by hash).
//! - **Summary.** Each record's row (the compared columns, as the read
//!   hands them over: JSON with its keys sorted) hashed with FNV-1a, summed
//!   per bucket. `Keys` hashes the id only; `Sizes` takes the vectors by
//!   their length. Each side reads its namespace once (only reads).
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […]}}`, which the read applies to the
//!   records it reads ([`read_filter`]).
//! - **Apply.** The target's records of those buckets (all of them for an
//!   empty list) are hashed the same way; each source row is then inserted
//!   (new id), upserted whole (another hash) or left alone, and the target
//!   ids the source doesn't have are deleted. Pinecone has no transactions:
//!   what was applied before a failure stays, and running the sync again
//!   finishes it.

use crate::transfer::{layout, row_of, Col};
use crate::PineconeSession;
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

/// The buckets a read keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct BucketFilter {
    pub n: u64,
    /// Sorted.
    pub keep: Vec<i64>,
}

impl BucketFilter {
    /// Record `r` (with its id) falls in one of the buckets.
    pub fn holds(&self, r: &J) -> bool {
        r.get("id")
            .and_then(J::as_str)
            .is_some_and(|k| self.keep.binary_search(&bucket_of(k, self.n)).is_ok())
    }
}

/// A read's filter: Pinecone's own, and the buckets of a sync.
#[derive(Debug, Default)]
pub struct ReadFilter {
    pub pinecone: Option<J>,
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

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "Pinecone agrupa los registros por un hash de su id (un texto), no por rangos".into(),
        )),
    }
}

/// A read's filter: a Pinecone filter (JSON) or a sync's buckets.
pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(j) = crate::transfer::read_filter(text)? else {
        return Ok(ReadFilter::default());
    };
    let Some(inner) = j.get(MARKER) else {
        return Ok(ReadFilter {
            pinecone: Some(j),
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
                pinecone: None,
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

/// A cell as the row hash sees it: JSON with sorted keys; `Sizes` takes
/// vectors by their length.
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

/// The columns the hashes compare, and which are vectors. `Keys`: the id
/// alone.
fn compared(spec: &DeltaSpec, cols: &[(String, Col)]) -> Vec<(usize, bool)> {
    cols.iter()
        .enumerate()
        .filter(|(_, (n, c))| match spec.depth {
            DeltaDepth::Keys => matches!(c, Col::Id),
            _ => spec.columns.iter().any(|x| x == n) || matches!(c, Col::Id),
        })
        .map(|(i, (_, c))| {
            (
                i,
                matches!(
                    c,
                    Col::Values | Col::Sparse | Col::DenseField(_) | Col::SparseField(_)
                ),
            )
        })
        .collect()
}

fn check_key(spec: &DeltaSpec) -> Result<()> {
    // `id` for a vector index, `_id` for a document index.
    if spec.key.len() == 1
        && (spec.key[0].eq_ignore_ascii_case("id") || spec.key[0] == crate::index::DOC_ID)
    {
        Ok(())
    } else {
        Err(Error::Unsupported(
            "Pinecone sincroniza por el id de cada registro: la clave tiene que ser «id»".into(),
        ))
    }
}

impl PineconeSession {
    /// Each record of `spec.table` in `keep` (all when `None`): its id and
    /// the hash of its compared row.
    async fn record_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(String, i64, u64),
    ) -> Result<()> {
        let info = self.index(&spec.table.name, true).await?;
        let id_name = crate::documents::id_name(&info);
        let mut names = vec![id_name.to_string()];
        names.extend(spec.columns.iter().filter(|c| *c != id_name).cloned());
        let cols = layout(&info, &[], Some(&names));
        let picked = compared(spec, &cols);
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        self.scan(&info, None, |records| {
            for r in records {
                let Some(id) = r.get("id").and_then(J::as_str).map(str::to_string) else {
                    continue;
                };
                let bucket = bucket_of(&id, n);
                if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                    continue;
                }
                let row = row_of(&r, &cols);
                let cells: Vec<&Cell> = picked.iter().map(|(i, _)| &row[*i]).collect();
                each(id, bucket, row_hash(&cells, &vectors, spec.depth));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.record_hashes(spec, n, None, |_, bucket, h| {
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
        self.refuse_writes()?;
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        let info = self.index(&spec.table.name, true).await?;
        let id_name = crate::documents::id_name(&info);
        // The target's records of those buckets.
        let mut target: HashMap<String, u64> = HashMap::new();
        self.record_hashes(spec, n, keep.as_deref(), |id, _, h| {
            target.insert(id, h);
        })
        .await?;
        // The source rows, as the target loads them.
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let cols = layout(&info, &[], Some(&names));
        let Some(id_at) = cols.iter().position(|(_, c)| matches!(c, Col::Id)) else {
            return Err(Error::Query(format!(
                "para sincronizar registros hace falta la columna «{id_name}»"
            )));
        };
        // Hashed in the order the summary hashes them.
        let mut order = vec![id_name.to_string()];
        order.extend(spec.columns.iter().filter(|c| *c != id_name).cloned());
        let hash_cols = layout(&info, &[], Some(&order));
        let picked = compared(spec, &hash_cols);
        let at: Vec<Option<usize>> = picked
            .iter()
            .map(|(i, _)| names.iter().position(|x| *x == hash_cols[*i].0))
            .collect();
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        let mut out = DeltaResult {
            notes: vec![
                "Pinecone no tiene transacciones: los cambios se aplican a medida que se leen; si la sincronización se corta, lo aplicado queda y volver a correrla la termina."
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
                let id = match row.get(id_at) {
                    Some(Cell::Null) | None => {
                        return Err(Error::Query(format!(
                            "Fila {reviewed}: un registro sin id no se puede sincronizar"
                        )))
                    }
                    Some(c) => crate::edit::record_id(&c.to_json())?.text(),
                };
                let cells: Vec<&Cell> = at
                    .iter()
                    .map(|i| i.and_then(|i| row.get(i)).unwrap_or(&null))
                    .collect();
                let h = row_hash(&cells, &vectors, spec.depth);
                match target.remove(&id) {
                    Some(t) if t == h => continue,
                    Some(_) => out.updated += 1,
                    None => out.inserted += 1,
                }
                let p = crate::transfer::parts_of(row, &cols)
                    .map_err(|e| Error::Query(format!("Fila {reviewed}: {e}")))?;
                pending.push(crate::transfer::new_record(p));
                if pending.len() >= crate::transfer::LOAD_RECORDS {
                    self.upsert_all(&info, std::mem::take(&mut pending), |_| {})
                        .await?;
                }
            }
            progress(reviewed);
        }
        self.upsert_all(&info, pending, |_| {}).await?;
        // What the target has and the source doesn't.
        let gone: Vec<J> = target.into_keys().map(J::Str).collect();
        for chunk in gone.chunks(crate::edit::DELETE_BATCH) {
            let mut body: Obj = vec![("ids".into(), J::Arr(chunk.to_vec()))];
            let path = if info.document {
                format!(
                    "{}/documents/delete",
                    crate::documents::ns_prefix(&self.namespace)
                )
            } else {
                if !self.namespace.is_empty() {
                    body.push(("namespace".into(), J::Str(self.namespace.clone())));
                }
                "/vectors/delete".to_string()
            };
            self.data_call(&info, "POST", &path, Some(&J::Obj(body).compact()))
                .await?;
            out.deleted += chunk.len() as u64;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ObjectRef;

    fn spec(buckets: Buckets) -> DeltaSpec {
        DeltaSpec {
            table: ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: "m".into(),
            },
            key: vec!["id".into()],
            columns: vec!["id".into(), "genre".into(), "values".into()],
            buckets,
            depth: DeltaDepth::Full,
            max_cores: 0,
        }
    }

    #[test]
    fn buckets_travel_in_the_reads_filter() {
        let text = filter_text(&spec(Buckets::Hash { n: 7 }), &[5, 1, 5]).unwrap();
        assert_eq!(text, r#"{"dbine_delta":{"n":7,"in":[1,5]}}"#);
        let f = read_filter(Some(&text)).unwrap();
        assert!(f.pinecone.is_none());
        let b = f.buckets.unwrap();
        let id = (0..100)
            .map(|i| format!("r{i}"))
            .find(|k| bucket_of(k, 7) == 5)
            .unwrap();
        assert!(b.holds(&J::parse(&format!(r#"{{"id":"{id}"}}"#)).unwrap()));
        let other = (0..100)
            .map(|i| format!("r{i}"))
            .find(|k| bucket_of(k, 7) == 3)
            .unwrap();
        assert!(!b.holds(&J::parse(&format!(r#"{{"id":"{other}"}}"#)).unwrap()));
        // Pinecone's own filter passes through; ranges aren't offered.
        assert!(read_filter(Some(r#"{"genre":{"$eq":"x"}}"#))
            .unwrap()
            .pinecone
            .is_some());
        assert!(read_filter(Some(r#"{"dbine_delta":{"n":"x"}}"#)).is_err());
        let range = Buckets::Range {
            column: "id".into(),
            lo: 0,
            hi: 10,
            width: 1,
            n: 10,
        };
        assert!(matches!(
            filter_text(&spec(range), &[1]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn rows_hash_by_value() {
        let a = [
            Cell::Text("x".into()),
            Cell::Json(r#"{"b":1,"a":2}"#.into()),
            Cell::Text("[1,2,3]".into()),
        ];
        let b = [
            Cell::Text("x".into()),
            Cell::Json(r#"{"a":2,"b":1}"#.into()),
            Cell::Text("[1,2,3]".into()),
        ];
        fn refs(c: &[Cell; 3]) -> Vec<&Cell> {
            c.iter().collect()
        }
        let v = [false, false, true];
        assert_eq!(
            row_hash(&refs(&a), &v, DeltaDepth::Full),
            row_hash(&refs(&b), &v, DeltaDepth::Full)
        );
        let c = [
            Cell::Text("x".into()),
            Cell::Json(r#"{"a":2,"b":1}"#.into()),
            Cell::Text("[1,2,4]".into()),
        ];
        assert_ne!(
            row_hash(&refs(&a), &v, DeltaDepth::Full),
            row_hash(&refs(&c), &v, DeltaDepth::Full)
        );
        // By size, vectors of the same length are the same.
        assert_eq!(
            row_hash(&refs(&a), &v, DeltaDepth::Sizes),
            row_hash(&refs(&c), &v, DeltaDepth::Sizes)
        );
    }
}
