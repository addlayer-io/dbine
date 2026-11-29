//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! Qdrant collections.
//!
//! Qdrant can't sum or hash points on the server, nor filter them by a
//! hash or a range of their id, so DBine does both while it scrolls:
//!
//! - **Buckets.** By a hash of the point id ([`Buckets::Hash`]): the
//!   FNV-1a of its text (the integer in decimal, the UUID as Qdrant writes
//!   it) modulo `n`. [`Buckets::Range`] isn't offered: Qdrant can't give an
//!   id range without reading every point (`key_range` says so, and the
//!   sync then groups by hash).
//! - **Summary.** Each point's row (the compared columns, as the read hands
//!   them over: nested JSON with its keys sorted) hashed with FNV-1a, summed
//!   per bucket. `Keys` hashes the id only; `Sizes` takes the vectors by
//!   their length. Each side scrolls its collection once (only reads).
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […]}}`, which the read applies to the
//!   points it scrolls ([`read_filter`]).
//! - **Apply.** The target's points of those buckets (all of them for an
//!   empty list) are hashed the same way; each source row is then inserted
//!   (new id), upserted whole (another hash) or left alone, and the target
//!   ids the source doesn't have are deleted. Qdrant has no transactions:
//!   what was applied before a failure stays, and running the sync again
//!   finishes it.

use crate::collection::seg;
use crate::rows::vector_specs;
use crate::transfer::{layout, row_of, upsert_point, Col, LOAD_POINTS};
use crate::QdrantSession;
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

/// A point id as the hashes see it.
pub fn id_key(id: &J) -> Option<String> {
    match id {
        J::Num(n) => n.as_u64().map(|u| u.to_string()),
        J::Str(s) => Some(uuid_key(s)),
        _ => None,
    }
}

/// A UUID as Qdrant writes it (lower case, with dashes); other text as is,
/// in lower case.
fn uuid_key(s: &str) -> String {
    uuid::Uuid::try_parse(s.trim())
        .map(|u| u.hyphenated().to_string())
        .unwrap_or_else(|_| s.to_ascii_lowercase())
}

/// The id of a row's id cell, as [`id_key`] gives it.
pub fn cell_key(c: &Cell) -> Option<String> {
    match c {
        Cell::UInt(u) => Some(u.to_string()),
        Cell::Int(i) if *i >= 0 => Some(i.to_string()),
        Cell::Uuid(s) | Cell::Text(s) => Some(uuid_key(s)),
        _ => None,
    }
}

/// The hash bucket of an id.
pub fn bucket_of(key: &str, n: u64) -> i64 {
    (fnv(key.as_bytes()) % n.max(1)) as i64
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "Qdrant agrupa los puntos por un hash de su id, no por rangos".into(),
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
    /// Point `p` (with its id) falls in one of the buckets.
    pub fn holds(&self, p: &J) -> bool {
        p.get("id")
            .and_then(id_key)
            .is_some_and(|k| self.keep.binary_search(&bucket_of(&k, self.n)).is_ok())
    }
}

/// A read's filter: Qdrant's own, and the buckets of a sync.
#[derive(Debug, Default)]
pub struct ReadFilter {
    pub qdrant: Option<J>,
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

/// A read's filter: a Qdrant filter (JSON) or a sync's buckets.
pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(j) = crate::transfer::read_filter(text)? else {
        return Ok(ReadFilter::default());
    };
    let Some(inner) = j.get(MARKER) else {
        return Ok(ReadFilter {
            qdrant: Some(j),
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
                qdrant: None,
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
        .map(|(i, (_, c))| (i, matches!(c, Col::Vector(_))))
        .collect()
}

fn check_key(spec: &DeltaSpec) -> Result<()> {
    if spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id") {
        Ok(())
    } else {
        Err(Error::Unsupported(
            "Qdrant sincroniza por el id de cada punto: la clave tiene que ser «id»".into(),
        ))
    }
}

impl QdrantSession {
    /// Each point of `spec.table` in `keep` (all when `None`): its id and
    /// the hash of its compared row.
    async fn point_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(String, i64, u64),
    ) -> Result<()> {
        let name = spec.table.name.as_str();
        let info = self.collection_info(name).await?;
        let specs = vector_specs(&info);
        let mut names = vec!["id".to_string()];
        names.extend(spec.columns.iter().filter(|c| *c != "id").cloned());
        let cols = layout(&specs, &[], Some(&names));
        let picked = compared(spec, &cols);
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        let keys_only = spec.depth == DeltaDepth::Keys;
        let wants_vectors = !keys_only && vectors.iter().any(|v| *v);
        self.scroll_all(
            name,
            None,
            crate::transfer::PAGE,
            J::Bool(!keys_only),
            J::Bool(wants_vectors),
            |points| {
                for p in points {
                    let Some(key) = p.get("id").and_then(id_key) else {
                        continue;
                    };
                    let bucket = bucket_of(&key, n);
                    if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                        continue;
                    }
                    let row = row_of(&p, &cols);
                    let cells: Vec<&Cell> = picked.iter().map(|(i, _)| &row[*i]).collect();
                    each(key, bucket, row_hash(&cells, &vectors, spec.depth));
                }
                Ok(())
            },
        )
        .await
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.point_hashes(spec, n, None, |_, bucket, h| {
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
                "Conexión de solo lectura: no se pueden escribir puntos.".into(),
            ));
        }
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        let collection = spec.table.name.as_str();
        // The target's points of those buckets.
        let mut target: HashMap<String, u64> = HashMap::new();
        self.point_hashes(spec, n, keep.as_deref(), |key, _, h| {
            target.insert(key, h);
        })
        .await?;
        // The source rows, as the target loads them.
        let info = self.collection_info(collection).await?;
        let specs = vector_specs(&info);
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let cols = layout(&specs, &[], Some(&names));
        let Some(id_at) = cols.iter().position(|(_, c)| matches!(c, Col::Id)) else {
            return Err(Error::Query(
                "para sincronizar puntos hace falta la columna «id»".into(),
            ));
        };
        // Hashed in the order the summary hashes them.
        let mut order = vec!["id".to_string()];
        order.extend(spec.columns.iter().filter(|c| *c != "id").cloned());
        let hash_cols = layout(&specs, &[], Some(&order));
        let picked = compared(spec, &hash_cols);
        let at: Vec<Option<usize>> = picked
            .iter()
            .map(|(i, _)| names.iter().position(|x| *x == hash_cols[*i].0))
            .collect();
        let vectors: Vec<bool> = picked.iter().map(|(_, v)| *v).collect();
        let mut out = DeltaResult {
            notes: vec![
                "Qdrant no tiene transacciones: los cambios se aplican a medida que se leen; si la sincronización se corta, lo aplicado queda y volver a correrla la termina."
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
                let Some(key) = row.get(id_at).and_then(cell_key) else {
                    return Err(Error::Query(format!(
                        "Fila {reviewed}: un punto sin id no se puede sincronizar"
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
                let (id, payload, vecs) = crate::transfer::point_of(row, &cols)
                    .map_err(|e| Error::Query(format!("Fila {reviewed}: {e}")))?;
                pending.push(upsert_point(id, payload, vecs));
                if pending.len() >= LOAD_POINTS {
                    self.upsert_points(collection, std::mem::take(&mut pending))
                        .await?;
                }
            }
            progress(reviewed);
        }
        self.upsert_points(collection, pending).await?;
        // What the target has and the source doesn't.
        let gone: Vec<J> = target
            .into_keys()
            .map(|k| match k.parse::<u64>() {
                Ok(u) => J::Num(u.into()),
                Err(_) => J::Str(k),
            })
            .collect();
        for chunk in gone.chunks(crate::edit::DELETE_BATCH) {
            let body = J::Obj(vec![("points".into(), J::Arr(chunk.to_vec()))]);
            self.call(
                "POST",
                &format!("/collections/{}/points/delete?wait=true", seg(collection)),
                Some(&body.compact()),
            )
            .await?;
            out.deleted += chunk.len() as u64;
        }
        Ok(out)
    }

    async fn upsert_points(&self, collection: &str, points: Vec<J>) -> Result<()> {
        if points.is_empty() {
            return Ok(());
        }
        let body = J::Obj(vec![("points".into(), J::Arr(points))]).compact();
        self.call(
            "PUT",
            &format!("/collections/{}/points?wait=true", seg(collection)),
            Some(&body),
        )
        .await?;
        Ok(())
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
                name: "c".into(),
            },
            key: vec!["id".into()],
            columns: vec!["id".into(), "title".into(), "text".into()],
            buckets: Buckets::Hash { n: 17 },
            depth,
            max_cores: 0,
        }
    }

    #[test]
    fn ids_hash_into_buckets_the_same_on_both_sides() {
        let n = 17;
        let p = |s: &str| J::parse(s).unwrap();
        let int = p(r#"{"id":42}"#);
        let uuid = p(r#"{"id":"5C56C793-69F3-4FBF-87E6-C4BF54C28C26"}"#);
        assert_eq!(id_key(int.get("id").unwrap()).as_deref(), Some("42"));
        assert_eq!(
            id_key(uuid.get("id").unwrap()).as_deref(),
            Some("5c56c793-69f3-4fbf-87e6-c4bf54c28c26")
        );
        // A row's id cell lands where the point does.
        assert_eq!(cell_key(&Cell::UInt(42)).as_deref(), Some("42"));
        assert_eq!(
            cell_key(&Cell::Uuid("5c56c793-69f3-4fbf-87e6-c4bf54c28c26".into())),
            id_key(uuid.get("id").unwrap())
        );
        assert_eq!(
            cell_key(&Cell::Text("5C56C79369F34FBF87E6C4BF54C28C26".into())),
            id_key(uuid.get("id").unwrap())
        );
        let b = bucket_of("42", n);
        assert!((0..n as i64).contains(&b));
        assert_eq!(fnv(b"a"), 0xaf63_dc4c_8601_ec8c);
        // The filter of some buckets keeps their points only.
        let text = filter_text(&spec(DeltaDepth::Full), &[b, b]).unwrap();
        assert_eq!(text, format!(r#"{{"dbine_delta":{{"n":17,"in":[{b}]}}}}"#));
        let f = read_filter(Some(&text)).unwrap();
        assert!(f.qdrant.is_none());
        let bf = f.buckets.unwrap();
        assert!(bf.holds(&int));
        assert!(!bf.holds(&p(r#"{"id":43}"#)) || bucket_of("43", n) == b);
        // A Qdrant filter stays one.
        let f = read_filter(Some(r#"{"must":[]}"#)).unwrap();
        assert!(f.qdrant.is_some() && f.buckets.is_none());
        // Range buckets aren't Qdrant's.
        let mut s = spec(DeltaDepth::Full);
        s.buckets = Buckets::Range {
            column: "id".into(),
            lo: 0,
            hi: 10,
            width: 1,
            n: 11,
        };
        assert!(matches!(filter_text(&s, &[1]), Err(Error::Unsupported(_))));
    }

    #[test]
    fn row_hashes_see_values_not_key_order() {
        let full = DeltaDepth::Full;
        let a = Cell::Json(r#"{"x":1,"y":[1,{"b":2,"a":1}]}"#.into());
        let b = Cell::Json(r#"{"y":[1,{"a":1,"b":2}],"x":1}"#.into());
        assert_eq!(
            row_hash(&[&Cell::UInt(1), &a], &[false, false], full),
            row_hash(&[&Cell::UInt(1), &b], &[false, false], full)
        );
        // A missing key and an explicit null differ; so do other values.
        assert_ne!(
            row_hash(&[&Cell::Null], &[false], full),
            row_hash(&[&Cell::Json("null".into())], &[false], full)
        );
        let v1 = Cell::Text("[1,2,3]".into());
        let v2 = Cell::Text("[1,2,4]".into());
        assert_ne!(
            row_hash(&[&v1], &[true], full),
            row_hash(&[&v2], &[true], full)
        );
        // Sizes: vectors by their length only.
        assert_eq!(
            row_hash(&[&v1], &[true], DeltaDepth::Sizes),
            row_hash(&[&v2], &[true], DeltaDepth::Sizes)
        );
    }

    #[test]
    fn keys_depth_compares_the_id_alone() {
        let specs = vec![crate::rows::VectorSpec {
            name: "text".into(),
            dims: Some(3),
            elem: dbine_driver::VectorElement::F32,
            sparse: false,
            multi: false,
            distance: None,
        }];
        let names = vec!["id".to_string(), "title".to_string(), "text".to_string()];
        let cols = layout(&specs, &[], Some(&names));
        assert_eq!(compared(&spec(DeltaDepth::Keys), &cols), [(0, false)]);
        assert_eq!(
            compared(&spec(DeltaDepth::Full), &cols),
            [(0, false), (1, false), (2, true)]
        );
        let mut other = spec(DeltaDepth::Full);
        other.key = vec!["title".into()];
        assert!(matches!(check_key(&other), Err(Error::Unsupported(_))));
    }
}
