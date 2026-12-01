//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! HelixDB labels.
//!
//! HelixDB numbers each element when it's created, so a copied element
//! never keeps its `$id`: the rows are matched by a key of properties (one
//! the user picks, like a property with a unique index), never by `$id`.
//! HelixDB can't hash or sum elements on the server, so DBine does both
//! while it pages the label:
//!
//! - **Buckets.** By a hash of the key ([`Buckets::Hash`]): the FNV-1a of
//!   its cells, modulo `n`. [`Buckets::Range`] isn't offered.
//! - **Summary.** Each element's compared cells, as the read hands them
//!   over, hashed with FNV-1a and summed per bucket. `Keys` hashes the key
//!   alone; `Sizes` takes the vectors by their length.
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […], "key": […]}}`, which the read
//!   applies to the elements it pages ([`read_filter`]).
//! - **Apply.** The target's elements of those buckets are hashed the same
//!   way; each source row is then added, its properties set on the
//!   element with its key (another hash), or left alone, and the target's
//!   elements whose key the source doesn't have are dropped. Each request
//!   is one transaction; running the sync again finishes one that was cut.

use crate::native::{self, obj, s, Entity};
use crate::transfer::{add_of, cell_of, col_of, is_helix_date, tagged_of, Col, LOAD_ROWS};
use crate::HelixSession;
use dbine_driver::transfer::{
    BatchSource, BucketSum, Buckets, Cell, DeltaDepth, DeltaResult, DeltaSpec, Progress,
    TransferColumn,
};
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::J;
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

/// The buckets a read keeps, and the key they're computed from.
#[derive(Debug, Clone, PartialEq)]
pub struct BucketFilter {
    pub n: u64,
    /// Sorted.
    pub keep: Vec<i64>,
    pub key: Vec<String>,
}

impl BucketFilter {
    /// Element `row` (a page's row) falls in one of the buckets.
    pub fn holds(&self, row: &J) -> bool {
        let cells: Vec<Cell> = self
            .key
            .iter()
            .map(|k| cell_of(row.get(k), &Col::Prop(None), false))
            .collect();
        key_text(&cells).is_some_and(|k| self.keep.binary_search(&bucket_of(&k, self.n)).is_ok())
    }
}

/// A read's filter: a native predicate, and the buckets of a sync.
#[derive(Debug, Default)]
pub struct ReadFilter {
    pub predicate: Option<J>,
    pub buckets: Option<BucketFilter>,
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "HelixDB agrupa los elementos por un hash de su clave, no por rangos.".into(),
        )),
    }
}

/// The filter text of the changed buckets (see [`read_filter`]).
pub fn filter_text(spec: &DeltaSpec, buckets: &[i64]) -> Result<String> {
    let n = hash_buckets(&spec.buckets)?;
    let mut keep = buckets.to_vec();
    keep.sort_unstable();
    keep.dedup();
    let inner = obj([
        ("n", J::Num(n.into())),
        (
            "in",
            J::Arr(keep.into_iter().map(|b| J::Num(b.into())).collect()),
        ),
        ("key", J::Arr(spec.key.iter().map(|k| s(k)).collect())),
    ]);
    Ok(obj([(MARKER, inner)]).compact())
}

/// A read's filter: a native predicate (JSON) or a sync's buckets.
pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(j) = crate::transfer::read_filter(text)? else {
        return Ok(ReadFilter::default());
    };
    let Some(inner) = j.get(MARKER) else {
        return Ok(ReadFilter {
            predicate: Some(j),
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
    let key: Option<Vec<String>> = inner
        .get("key")
        .and_then(J::as_arr)
        .map(|a| a.iter().map(J::text).collect());
    match (n, keep, key) {
        (Some(n), Some(mut keep), Some(key)) if !key.is_empty() => {
            keep.sort_unstable();
            Ok(ReadFilter {
                predicate: None,
                buckets: Some(BucketFilter { n, keep, key }),
            })
        }
        _ => Err(Error::Query(
            "El filtro de sincronización no es válido.".into(),
        )),
    }
}

fn sorted(j: &J) -> J {
    match j {
        J::Obj(o) => {
            let mut o: Vec<(String, J)> = o.iter().map(|(k, v)| (k.clone(), sorted(v))).collect();
            o.sort_by(|a, b| a.0.cmp(&b.0));
            J::Obj(o)
        }
        J::Arr(a) => J::Arr(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// A cell as the hashes see it: a HelixDB date-time the same whether it
/// came as text or as a date-time, JSON with its keys sorted.
pub fn canonical(c: &Cell) -> Cell {
    match c {
        Cell::Text(t) if is_helix_date(t) => {
            Cell::DateTimeTz(format!("{} {}+00:00", &t[..10], &t[11..23]))
        }
        Cell::Json(t) => match J::parse(t) {
            Ok(j) => Cell::Json(sorted(&j).compact()),
            Err(_) => c.clone(),
        },
        other => other.clone(),
    }
}

/// The text of a key's cells; `None` when one is null.
pub fn key_text(cells: &[Cell]) -> Option<String> {
    let mut out = String::new();
    for c in cells {
        if matches!(c, Cell::Null) {
            return None;
        }
        out.push_str(&serde_json::to_string(&canonical(c)).ok()?);
        out.push('\u{1f}');
    }
    Some(out)
}

pub fn bucket_of(key: &str, n: u64) -> i64 {
    (fnv(key.as_bytes()) % n.max(1)) as i64
}

/// The hash of a row's compared cells (`vectors`: which are vectors).
pub fn row_hash(cells: &[&Cell], vectors: &[bool], depth: DeltaDepth) -> u64 {
    let mut bytes = Vec::new();
    for (c, v) in cells.iter().zip(vectors) {
        if *v && depth == DeltaDepth::Sizes {
            let len = match c {
                Cell::Text(t) | Cell::Json(t) => J::parse(t)
                    .ok()
                    .and_then(|j| j.as_arr().map(<[J]>::len))
                    .unwrap_or(t.len()),
                _ => 0,
            };
            bytes.extend(format!("len:{len}").into_bytes());
        } else {
            bytes.extend(serde_json::to_vec(&canonical(c)).unwrap_or_default());
        }
        bytes.push(0x1f);
    }
    fnv(&bytes)
}

/// The key must be properties: HelixDB numbers new elements, so `$id`
/// (and an edge's ends) don't survive a copy.
fn check_key(spec: &DeltaSpec) -> Result<()> {
    if spec.key.is_empty() || spec.key.iter().any(|k| k.starts_with('$')) {
        return Err(Error::Unsupported(
            "HelixDB numera cada elemento al crearlo, así que uno copiado no conserva su $id: la sincronización necesita una propiedad que identifique cada elemento, por ejemplo una con índice único."
                .into(),
        ));
    }
    Ok(())
}

impl HelixSession {
    /// Each element of `spec.table` in `keep` (all when `None`): its key,
    /// bucket, `$id` and the hash of its compared row.
    async fn element_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(String, i64, u64, u64),
    ) -> Result<()> {
        let entity = Entity::of_kind(&spec.table.kind);
        let label = spec.table.name.as_str();
        let specs = self.vector_specs_of(entity, label).await?;
        let compared: Vec<String> = match spec.depth {
            DeltaDepth::Keys => spec.key.clone(),
            _ => {
                let mut c = spec.key.clone();
                c.extend(
                    spec.columns
                        .iter()
                        .filter(|x| !spec.key.contains(x))
                        .cloned(),
                );
                c
            }
        };
        let cols: Vec<Col> = compared.iter().map(|c| col_of(c, &specs)).collect();
        let vectors: Vec<bool> = cols
            .iter()
            .map(|c| matches!(c, Col::Prop(Some(_))))
            .collect();
        let mut missing: Option<String> = None;
        self.scan(entity, label, None, |rows| {
            for r in rows {
                let id = r.get("$id").and_then(J::as_u64).unwrap_or(0);
                let key_cells: Vec<Cell> = spec
                    .key
                    .iter()
                    .map(|k| cell_of(r.get(k), &col_of(k, &specs), false))
                    .collect();
                let Some(key) = key_text(&key_cells) else {
                    missing.get_or_insert_with(|| {
                        format!(
                            "El elemento {id} no tiene la clave de la sincronización: cada elemento tiene que tener todas sus propiedades clave."
                        )
                    });
                    continue;
                };
                let bucket = bucket_of(&key, n);
                if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                    continue;
                }
                let cells: Vec<Cell> = compared
                    .iter()
                    .zip(&cols)
                    .map(|(name, col)| cell_of(r.get(name), col, false))
                    .collect();
                let refs: Vec<&Cell> = cells.iter().collect();
                each(key, bucket, id, row_hash(&refs, &vectors, spec.depth));
            }
            Ok(())
        })
        .await?;
        match missing {
            Some(m) => Err(Error::Query(m)),
            None => Ok(()),
        }
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.element_hashes(spec, n, None, |_, bucket, _, h| {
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
        if self.read_only() {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir nodos ni aristas.".into(),
            ));
        }
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        let entity = Entity::of_kind(&spec.table.kind);
        let label = spec.table.name.clone();
        // The target's elements of those buckets: key → (id, hash).
        let mut target: HashMap<String, (u64, u64)> = HashMap::new();
        self.element_hashes(spec, n, keep.as_deref(), |key, _, id, h| {
            target.insert(key, (id, h));
        })
        .await?;
        let specs = self.vector_specs_of(entity, &label).await?;
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let types: Vec<String> = columns.iter().map(|c| c.type_name.clone()).collect();
        let cols: Vec<(String, Col)> = names
            .iter()
            .zip(&types)
            .map(|(n, t)| {
                let c = match col_of(n, &specs) {
                    Col::Prop(None) => Col::Prop(crate::ddl::vector_dims(t)),
                    other => other,
                };
                (n.clone(), c)
            })
            .collect();
        let key_at: Vec<usize> = spec
            .key
            .iter()
            .map(|k| {
                names.iter().position(|n| n == k).ok_or_else(|| {
                    Error::Query(format!(
                        "La columna clave {k} no está entre las que se copian."
                    ))
                })
            })
            .collect::<Result<_>>()?;
        // Hashed in the order the summary hashes them.
        let compared: Vec<String> = match spec.depth {
            DeltaDepth::Keys => spec.key.clone(),
            _ => {
                let mut c = spec.key.clone();
                c.extend(
                    spec.columns
                        .iter()
                        .filter(|x| !spec.key.contains(x))
                        .cloned(),
                );
                c
            }
        };
        let at: Vec<Option<usize>> = compared
            .iter()
            .map(|c| names.iter().position(|n| n == c))
            .collect();
        let vectors: Vec<bool> = compared
            .iter()
            .map(|c| matches!(col_of(c, &specs), Col::Prop(Some(_))))
            .collect();
        let mut out = DeltaResult {
            notes: vec![
                "HelixDB escribe cada lote en una transacción: si la sincronización se corta, lo aplicado queda y volver a correrla la termina."
                    .into(),
            ],
            ..Default::default()
        };
        let null = Cell::Null;
        let mut reviewed = 0u64;
        let mut pending: Vec<(String, J)> = Vec::new();
        while let Some(batch) = source.next().await {
            for row in &batch.rows {
                reviewed += 1;
                let key_cells: Vec<Cell> = key_at.iter().map(|&i| row[i].clone()).collect();
                let Some(key) = key_text(&key_cells) else {
                    return Err(Error::Query(format!(
                        "Fila {reviewed}: la clave es nula, y la sincronización no puede ubicar el elemento."
                    )));
                };
                let cells: Vec<&Cell> = at
                    .iter()
                    .map(|i| i.and_then(|i| row.get(i)).unwrap_or(&null))
                    .collect();
                let h = row_hash(&cells, &vectors, spec.depth);
                let root = match target.remove(&key) {
                    Some((_, t)) if t == h => continue,
                    Some((id, _)) => {
                        out.updated += 1;
                        let mut node = native::by_ids(entity, &[id]);
                        for (k, ((name, col), c)) in cols.iter().zip(row).enumerate() {
                            if key_at.contains(&k) || !matches!(col, Col::Prop(_)) {
                                continue;
                            }
                            node = match tagged_of(c, col, &types[k])? {
                                None => {
                                    native::step("remove_property", node, vec![("name", s(name))])
                                }
                                Some(v) => native::step(
                                    "set_property",
                                    node,
                                    vec![("name", s(name)), ("value", obj([("value", v)]))],
                                ),
                            };
                        }
                        node
                    }
                    None => {
                        out.inserted += 1;
                        add_of(entity, &label, &cols, &types, row, reviewed)?
                    }
                };
                pending.push((format!("w{}", pending.len() + 1), root));
                if pending.len() >= LOAD_ROWS {
                    self.flush(std::mem::take(&mut pending)).await?;
                }
            }
            progress(reviewed);
        }
        self.flush(pending).await?;
        // What the target has and the source doesn't.
        let gone: Vec<u64> = target.into_values().map(|(id, _)| id).collect();
        for chunk in gone.chunks(crate::edit::DELETE_BATCH) {
            let req = native::request(
                true,
                "dbine_delta_delete",
                vec![(
                    "d",
                    obj([("drop", obj([("input", native::by_ids(entity, chunk))]))]),
                )],
            );
            self.api.query(&req).await?;
            out.deleted += chunk.len() as u64;
        }
        Ok(out)
    }

    async fn flush(&self, entries: Vec<(String, J)>) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let req = native::request(
            true,
            "dbine_delta",
            entries
                .iter()
                .map(|(n, j)| (n.as_str(), j.clone()))
                .collect(),
        );
        self.api.query(&req).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(key: &[&str]) -> DeltaSpec {
        DeltaSpec {
            table: dbine_driver::ObjectRef {
                kind: crate::LABEL.into(),
                schema: None,
                name: "Doc".into(),
            },
            key: key.iter().map(|k| k.to_string()).collect(),
            columns: vec!["code".into(), "title".into(), "emb".into()],
            buckets: Buckets::Hash { n: 7 },
            depth: DeltaDepth::Full,
            max_cores: 0,
        }
    }

    #[test]
    fn the_filter_travels_as_json() {
        let text = filter_text(&spec(&["code"]), &[3, 1, 3]).unwrap();
        assert_eq!(text, r#"{"dbine_delta":{"n":7,"in":[1,3],"key":["code"]}}"#);
        let f = read_filter(Some(&text)).unwrap();
        assert_eq!(
            f.buckets,
            Some(BucketFilter {
                n: 7,
                keep: vec![1, 3],
                key: vec!["code".into()]
            })
        );
        assert!(f.predicate.is_none());
        let f = read_filter(Some(
            r#"{"eq":{"left":{"property":"a"},"right":{"constant":{"i64":1}}}}"#,
        ))
        .unwrap();
        assert!(f.predicate.is_some() && f.buckets.is_none());
        assert!(read_filter(Some("not json")).is_err());
        assert!(read_filter(None).unwrap().predicate.is_none());
        // Ranges aren't offered.
        let mut ranged = spec(&["code"]);
        ranged.buckets = Buckets::Range {
            column: "code".into(),
            lo: 0,
            hi: 9,
            width: 1,
            n: 10,
        };
        assert!(matches!(
            filter_text(&ranged, &[1]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn keys_and_buckets() {
        let a = key_text(&[Cell::Text("x".into()), Cell::Int(1)]).unwrap();
        assert_ne!(a, key_text(&[Cell::Text("x1".into())]).unwrap());
        assert_eq!(key_text(&[Cell::Null]), None);
        let b = bucket_of(&a, 7);
        assert!((0..7).contains(&b));
        assert_eq!(b, bucket_of(&a, 7));
        let row = J::parse(r#"{"$id":3,"code":"x","n":1}"#).unwrap();
        let f = BucketFilter {
            n: 7,
            keep: vec![bucket_of(&key_text(&[Cell::Text("x".into())]).unwrap(), 7)],
            key: vec!["code".into()],
        };
        assert!(f.holds(&row));
    }

    #[test]
    fn hashes_see_values_not_their_form() {
        let date_text = Cell::Text("2023-11-14T22:13:20.000Z".into());
        let date = Cell::DateTimeTz("2023-11-14 22:13:20.000+00:00".into());
        assert_eq!(canonical(&date_text), canonical(&date));
        let j1 = Cell::Json(r#"{"b":1,"a":2}"#.into());
        let j2 = Cell::Json(r#"{"a":2,"b":1}"#.into());
        assert_eq!(
            row_hash(&[&j1], &[false], DeltaDepth::Full),
            row_hash(&[&j2], &[false], DeltaDepth::Full)
        );
        let v1 = Cell::Text("[0.1,0.2]".into());
        let v2 = Cell::Text("[0.3,0.4]".into());
        assert_ne!(
            row_hash(&[&v1], &[true], DeltaDepth::Full),
            row_hash(&[&v2], &[true], DeltaDepth::Full)
        );
        assert_eq!(
            row_hash(&[&v1], &[true], DeltaDepth::Sizes),
            row_hash(&[&v2], &[true], DeltaDepth::Sizes)
        );
    }
}
