//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! Weaviate collections (or tenants).
//!
//! Weaviate can't sum or hash objects on the server, nor filter them by a
//! hash of their id, so DBine does both while it reads them by the cursor:
//!
//! - **Buckets.** By a hash of the object's id ([`Buckets::Hash`]): the
//!   FNV-1a of the UUID as Weaviate writes it, modulo `n`.
//!   [`Buckets::Range`] isn't offered: ids are UUIDs, not integers
//!   (`key_range` says so, and the sync then groups by hash).
//! - **Summary.** Each object's row (the compared columns, as the read
//!   hands them over: nested JSON with its keys sorted) hashed with FNV-1a,
//!   summed per bucket. `Keys` hashes the id only; `Sizes` takes the vectors
//!   by their length. Each side reads its collection once.
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […]}}`, which the read applies to the
//!   objects it pages ([`read_filter`]).
//! - **Apply.** The target's objects of those buckets (all of them for an
//!   empty list) are hashed the same way; each source row is then written
//!   whole in a batch (a new id, or another hash) or left alone, and the
//!   target ids the source doesn't have are deleted. Weaviate has no
//!   transactions: what was applied before a failure stays, and running the
//!   sync again finishes it.

use crate::transfer::{batch_object, layout, parts_of, row_of, Col, LOAD_OBJECTS};
use crate::WeaviateSession;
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

/// An id as the hashes see it: the UUID as Weaviate writes it (lower case,
/// with dashes).
pub fn id_key(s: &str) -> String {
    uuid::Uuid::try_parse(s.trim())
        .map(|u| u.hyphenated().to_string())
        .unwrap_or_else(|_| s.to_ascii_lowercase())
}

/// The hash bucket of an id.
pub fn bucket_of(key: &str, n: u64) -> i64 {
    (fnv(key.as_bytes()) % n.max(1)) as i64
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "Weaviate agrupa los objetos por un hash de su id (un UUID), no por rangos".into(),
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
    /// Object `o` (with its id) falls in one of the buckets.
    pub fn holds(&self, o: &J) -> bool {
        o.get("id").and_then(J::as_str).is_some_and(|id| {
            self.keep
                .binary_search(&bucket_of(&id_key(id), self.n))
                .is_ok()
        })
    }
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

/// What a read's filter asks for.
pub enum ReadFilter {
    All,
    /// A sync's buckets, filtered while reading by the cursor.
    Buckets(BucketFilter),
    /// The user's filter, checked, as gRPC takes it: read by keyset (see
    /// `filtered`).
    Where(crate::grpc::proto::Filters),
}

/// A read's filter: a sync's buckets, or the user's `where`.
pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(ReadFilter::All);
    };
    let inner = J::parse(t).ok().and_then(|j| j.get(MARKER).cloned());
    let Some(inner) = inner else {
        return crate::filtered::where_of(t).map(ReadFilter::Where);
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
            Ok(ReadFilter::Buckets(BucketFilter { n, keep }))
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
                .and_then(|j| j.as_arr().map(<[J]>::len))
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
        Cell::Uuid(s) => Cell::Uuid(id_key(s)),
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
        .map(|(i, (_, c))| (i, matches!(c, Col::Vector { .. })))
        .collect()
}

fn check_key(spec: &DeltaSpec) -> Result<()> {
    if spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id") {
        Ok(())
    } else {
        Err(Error::Unsupported(
            "Weaviate sincroniza por el id de cada objeto: la clave tiene que ser «id»".into(),
        ))
    }
}

/// The columns in the order the hashes take them: `id`, then the
/// compared ones.
fn hash_order(spec: &DeltaSpec) -> Vec<String> {
    let mut names = vec!["id".to_string()];
    names.extend(spec.columns.iter().filter(|c| *c != "id").cloned());
    names
}

impl WeaviateSession {
    /// Each object of `spec.table` in `keep` (all when `None`): its id and
    /// the hash of its compared row.
    async fn object_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(String, i64, u64),
    ) -> Result<()> {
        let (class, tenant) = self.transfer_class(&spec.table).await?;
        let cols = layout(&class, Some(&hash_order(spec)));
        let picked = compared(spec, &cols);
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        let wants_vectors = spec.depth != DeltaDepth::Keys && vectors.iter().any(|v| *v);
        self.pages(&class, tenant.as_deref(), wants_vectors, |objects| {
            for o in objects {
                let Some(id) = o.get("id").and_then(J::as_str) else {
                    continue;
                };
                let key = id_key(id);
                let bucket = bucket_of(&key, n);
                if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                    continue;
                }
                let row = row_of(o, &cols);
                let cells: Vec<&Cell> = picked.iter().map(|(i, _)| &row[*i]).collect();
                each(key, bucket, row_hash(&cells, &vectors, spec.depth));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.object_hashes(spec, n, None, |_, bucket, h| {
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
        // The target's objects of those buckets.
        let mut target: HashMap<String, u64> = HashMap::new();
        self.object_hashes(spec, n, keep.as_deref(), |key, _, h| {
            target.insert(key, h);
        })
        .await?;
        // The source rows, as the target loads them.
        let (class, tenant) = self.transfer_class(&spec.table).await?;
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let cols = layout(&class, Some(&names));
        let Some(id_at) = cols.iter().position(|(_, c)| matches!(c, Col::Id)) else {
            return Err(Error::Query(
                "para sincronizar objetos hace falta la columna «id»".into(),
            ));
        };
        // Hashed in the order the summary hashes them.
        let hash_cols = layout(&class, Some(&hash_order(spec)));
        let picked = compared(spec, &hash_cols);
        let at: Vec<Option<usize>> = picked
            .iter()
            .map(|(i, _)| names.iter().position(|x| *x == hash_cols[*i].0))
            .collect();
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        let mut out = DeltaResult {
            notes: vec![
                "Weaviate no tiene transacciones: los cambios se aplican a medida que se leen; si la sincronización se corta, lo aplicado queda y volver a correrla la termina."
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
                let key = match row.get(id_at) {
                    Some(Cell::Uuid(s) | Cell::Text(s)) => id_key(s),
                    _ => {
                        return Err(Error::Query(format!(
                            "Fila {reviewed}: un objeto sin id no se puede sincronizar"
                        )))
                    }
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
                let (id, props, vecs, default) = parts_of(row, &cols, false)
                    .map_err(|e| Error::Query(format!("Fila {reviewed}: {e}")))?;
                pending.push(batch_object(
                    &class.name,
                    tenant.as_deref(),
                    id,
                    props,
                    vecs,
                    default,
                ));
                if pending.len() >= LOAD_OBJECTS {
                    self.batch(std::mem::take(&mut pending)).await?;
                }
            }
            progress(reviewed);
        }
        self.batch(pending).await?;
        // What the target has and the source doesn't.
        let gone: Vec<String> = target.into_keys().collect();
        let tref = spec.table.clone();
        for chunk in gone.chunks(crate::edit::DELETE_BATCH) {
            let keys: Vec<Vec<(String, serde_json::Value)>> = chunk
                .iter()
                .map(|k| vec![("id".to_string(), serde_json::Value::String(k.clone()))])
                .collect();
            let script = crate::edit::delete_script(&tref, &keys)?;
            let (head, body) = script.split_once('\n').unwrap_or((&script, ""));
            let path = head.trim_start_matches("DELETE ").trim();
            self.call("DELETE", path, Some(body)).await?;
            out.deleted += chunk.len() as u64;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ObjectRef;

    fn spec(depth: DeltaDepth) -> DeltaSpec {
        DeltaSpec {
            table: ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: "A".into(),
            },
            key: vec!["id".into()],
            columns: vec!["id".into(), "title".into(), "text".into()],
            buckets: Buckets::Hash { n: 7 },
            depth,
            max_cores: 0,
        }
    }

    #[test]
    fn buckets_by_the_id_and_the_filter_that_carries_them() {
        let u = "5C56C79369F34FBF87E6C4BF54C28C26";
        assert_eq!(id_key(u), "5c56c793-69f3-4fbf-87e6-c4bf54c28c26");
        let b = bucket_of(&id_key(u), 7);
        assert!((0..7).contains(&b));
        let text = filter_text(&spec(DeltaDepth::Full), &[b, 3, b]).unwrap();
        let ReadFilter::Buckets(f) = read_filter(Some(&text)).unwrap() else {
            panic!("not buckets")
        };
        assert_eq!(f.n, 7);
        let o = J::parse(&format!(r#"{{"id":"{u}"}}"#)).unwrap();
        assert!(f.holds(&o));
        assert!(matches!(read_filter(None).unwrap(), ReadFilter::All));
        // A where is read by keyset (see `filtered`).
        match read_filter(Some(r#"{"path":["n"],"operator":"Equal","valueInt":1}"#)).unwrap() {
            ReadFilter::Where(w) => assert_eq!(
                w,
                crate::filtered::where_of(r#"{path: ["n"], operator: Equal, valueInt: 1}"#)
                    .unwrap()
            ),
            _ => panic!("not a where"),
        }
        assert!(matches!(read_filter(Some("n = 1")), Err(Error::Query(_))));
        let mut ranged = spec(DeltaDepth::Full);
        ranged.buckets = Buckets::Range {
            column: "id".into(),
            lo: 0,
            hi: 10,
            width: 1,
            n: 10,
        };
        assert!(matches!(
            filter_text(&ranged, &[]),
            Err(Error::Unsupported(_))
        ));
        let mut other_key = spec(DeltaDepth::Full);
        other_key.key = vec!["title".into()];
        assert!(check_key(&other_key).is_err());
    }

    #[test]
    fn rows_hash_by_content() {
        let a = [
            Cell::Uuid("5C56C793-69F3-4FBF-87E6-C4BF54C28C26".into()),
            Cell::Json(r#"{"b":1,"a":2}"#.into()),
            Cell::Text("[1,2,3]".into()),
        ];
        let b = [
            Cell::Uuid("5c56c793-69f3-4fbf-87e6-c4bf54c28c26".into()),
            Cell::Json(r#"{"a":2,"b":1}"#.into()),
            Cell::Text("[1,2,4]".into()),
        ];
        let (ra, rb): (Vec<&Cell>, Vec<&Cell>) = (a.iter().collect(), b.iter().collect());
        let v = [false, false, true];
        assert_ne!(
            row_hash(&ra, &v, DeltaDepth::Full),
            row_hash(&rb, &v, DeltaDepth::Full)
        );
        // By size, the vectors are the same.
        assert_eq!(
            row_hash(&ra, &v, DeltaDepth::Sizes),
            row_hash(&rb, &v, DeltaDepth::Sizes)
        );
    }
}
