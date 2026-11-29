//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! Ahnlich stores.
//!
//! Ahnlich can't sum or hash entries on the server, nor filter them by a
//! hash of their key, so DBine does both while it pages the store:
//!
//! - **Buckets.** By a hash of the key ([`Buckets::Hash`]): the FNV-1a of
//!   its numbers' float32 bits, modulo `n`, so two keys are the same entry
//!   exactly when Ahnlich says so. [`Buckets::Range`] isn't offered: a
//!   vector has no smaller or larger (`key_range` says so, and the sync
//!   then groups by hash).
//! - **Summary.** Each entry's row (the compared columns, as the read hands
//!   them over) hashed with FNV-1a, summed per bucket. `Keys` hashes the
//!   key only. Each side pages its store once (only reads).
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […]}}`, which the read applies to the
//!   entries it pages ([`read_filter`]).
//! - **Apply.** The target's entries of those buckets (all of them for an
//!   empty list) are hashed the same way; each source row is then set
//!   (new key, or another hash: `SET` replaces the value whole) or left
//!   alone, and the target keys the source doesn't have are deleted
//!   (`DELKEY`). Ahnlich has no transactions: what was applied before a
//!   failure stays, and running the sync again finishes it.

use crate::edit::Slot;
use crate::proto::db::query as q;
use crate::proto::keyval::{DbStoreEntry, StoreKey};
use crate::proto::predicates::PredicateCondition;
use crate::transfer::{bits, entry_of, layout, load_slots, row_of, PAGE};
use crate::{dsl, rows, AhnlichSession};
use dbine_driver::transfer::{
    BatchSource, BucketSum, Buckets, Cell, DeltaDepth, DeltaResult, DeltaSpec, Progress,
    TransferColumn,
};
use dbine_driver::{Error, Result};
use serde_json::{json, Value};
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

/// The bucket of a key: its float32 bits, hashed.
pub fn bucket_of(key: &[f32], n: u64) -> i64 {
    let bytes: Vec<u8> = key.iter().flat_map(|x| x.to_le_bytes()).collect();
    (fnv(&bytes) % n.max(1)) as i64
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "Ahnlich agrupa las entradas por un hash de su vector, no por rangos".into(),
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
    /// Entry `e` falls in one of the buckets.
    pub fn holds(&self, e: &DbStoreEntry) -> bool {
        e.key
            .as_ref()
            .is_some_and(|k| self.keep.binary_search(&bucket_of(&k.key, self.n)).is_ok())
    }
}

/// A read's filter: a condition, or a sync's buckets.
#[derive(Debug, Default)]
pub struct ReadFilter {
    pub condition: Option<PredicateCondition>,
    pub buckets: Option<BucketFilter>,
}

/// The filter text of the changed buckets (see [`read_filter`]).
pub fn filter_text(spec: &DeltaSpec, buckets: &[i64]) -> Result<String> {
    let n = hash_buckets(&spec.buckets)?;
    let mut keep = buckets.to_vec();
    keep.sort_unstable();
    keep.dedup();
    Ok(json!({ MARKER: { "n": n, "in": keep } }).to_string())
}

/// A read's filter: a condition (`(lang = es)`) or a sync's buckets.
pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(ReadFilter::default());
    };
    if t.starts_with('{') {
        let v: Value = serde_json::from_str(t)
            .map_err(|_| Error::Query("filtro de sincronización no válido".into()))?;
        let inner = v.get(MARKER);
        let n = inner.and_then(|i| i.get("n")).and_then(Value::as_u64);
        let keep: Option<Vec<i64>> = inner
            .and_then(|i| i.get("in"))
            .and_then(Value::as_array)
            .and_then(|a| a.iter().map(Value::as_i64).collect());
        return match (n, keep) {
            (Some(n), Some(mut keep)) => {
                keep.sort_unstable();
                Ok(ReadFilter {
                    condition: None,
                    buckets: Some(BucketFilter { n, keep }),
                })
            }
            _ => Err(Error::Query("filtro de sincronización no válido".into())),
        };
    }
    let condition = dsl::parse_condition(t).map_err(|e| {
        Error::Query(format!(
            "el filtro de la lectura es una condición de Ahnlich, por ejemplo (idioma = es): {}",
            e.message
        ))
    })?;
    Ok(ReadFilter {
        condition: Some(condition),
        buckets: None,
    })
}

/// A cell as the row hash sees it.
fn cell_bytes(c: &Cell) -> Vec<u8> {
    serde_json::to_vec(c).unwrap_or_default()
}

/// The hash of a row's compared cells.
pub fn row_hash(cells: &[&Cell]) -> u64 {
    let mut bytes = Vec::new();
    for c in cells {
        bytes.extend(cell_bytes(c));
        bytes.push(0x1f);
    }
    fnv(&bytes)
}

fn check_key(spec: &DeltaSpec) -> Result<()> {
    if spec.key.len() == 1 && spec.key[0] == rows::KEY {
        Ok(())
    } else {
        Err(Error::Unsupported(
            "Ahnlich sincroniza por el vector de cada entrada: la clave tiene que ser «key»".into(),
        ))
    }
}

/// The columns a hash compares: `key`, then the spec's (only `key` for
/// `Keys`).
fn compared(spec: &DeltaSpec) -> Vec<String> {
    let mut names = vec![rows::KEY.to_string()];
    if spec.depth != DeltaDepth::Keys {
        names.extend(spec.columns.iter().filter(|c| *c != rows::KEY).cloned());
    }
    names
}

impl AhnlichSession {
    /// Each entry of `spec.table` in `keep` (all when `None`): its key and
    /// the hash of its compared row.
    async fn entry_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(StoreKey, i64, u64),
    ) -> Result<()> {
        let cols = layout(&[], Some(&compared(spec)));
        self.each_page(&spec.table, None, PAGE, |entries| {
            for e in entries {
                let Some(key) = e.key.clone() else { continue };
                let bucket = bucket_of(&key.key, n);
                if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                    continue;
                }
                let row = row_of(&e, &cols);
                let cells: Vec<&Cell> = row.iter().collect();
                each(key, bucket, row_hash(&cells));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.entry_hashes(spec, n, None, |_, bucket, h| {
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
                "Conexión de solo lectura: no se pueden escribir entradas.".into(),
            ));
        }
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        // The target's entries of those buckets.
        let mut target: HashMap<Vec<u32>, (StoreKey, u64)> = HashMap::new();
        self.entry_hashes(spec, n, keep.as_deref(), |key, _, h| {
            target.insert(bits(&key), (key, h));
        })
        .await?;
        // The source rows, as the target loads them, hashed in the order
        // the summary hashes them.
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let slots = load_slots(&names, columns);
        if !slots.contains(&Slot::Key) {
            return Err(Error::Query(
                "para sincronizar entradas hace falta la columna «key»".into(),
            ));
        }
        let hash_cols = layout(&[], Some(&compared(spec)));
        let mut out = DeltaResult {
            notes: vec![
                "Ahnlich no tiene transacciones: los cambios se aplican a medida que se leen; si la sincronización se corta, lo aplicado queda y volver a correrla la termina."
                    .into(),
            ],
            ..Default::default()
        };
        let (mut reviewed, mut pending) = (0u64, Vec::new());
        while let Some(batch) = source.next().await {
            for row in &batch.rows {
                reviewed += 1;
                let (key, value) = entry_of(row, &names, &slots)
                    .map_err(|e| Error::Query(format!("Fila {reviewed}: {e}")))?;
                let Some(key) = key else {
                    return Err(Error::Query(format!(
                        "Fila {reviewed}: una entrada sin vector no se puede sincronizar"
                    )));
                };
                // The hash of the row as the target would read it back.
                let entry = DbStoreEntry {
                    key: Some(key.clone()),
                    value: Some(value),
                };
                let again = row_of(&entry, &hash_cols);
                let cells: Vec<&Cell> = again.iter().collect();
                let h = row_hash(&cells);
                match target.remove(&bits(&key)) {
                    Some((_, t)) if t == h => continue,
                    Some(_) => out.updated += 1,
                    None => out.inserted += 1,
                }
                pending.push(entry);
                if pending.len() >= crate::transfer::LOAD_ENTRIES {
                    self.set_entries(&spec.table, std::mem::take(&mut pending))
                        .await?;
                }
            }
            progress(reviewed);
        }
        self.set_entries(&spec.table, pending).await?;
        // What the target has and the source doesn't.
        let gone: Vec<StoreKey> = target.into_values().map(|(k, _)| k).collect();
        let (store, schema) = crate::target(&spec.table);
        for chunk in gone.chunks(crate::edit::DELETE_BATCH) {
            let del = self
                .client
                .del_key(q::DelKey {
                    store: store.to_string(),
                    keys: chunk.to_vec(),
                    schema: schema.map(str::to_string),
                })
                .await?;
            out.deleted += del.deleted_count;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{kinds, ObjectRef};

    fn spec(depth: DeltaDepth) -> DeltaSpec {
        DeltaSpec {
            table: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: "docs".into(),
            },
            key: vec!["key".into()],
            columns: vec!["key".into(), "lang".into()],
            buckets: Buckets::Hash { n: 7 },
            depth,
            max_cores: 0,
        }
    }

    #[test]
    fn buckets_by_the_key_s_bits() {
        let a = bucket_of(&[0.1, 0.2], 7);
        assert_eq!(a, bucket_of(&[0.1, 0.2], 7));
        assert!((0..7).contains(&a));
        // -0.0 and 0.0 are different keys for Ahnlich (other bits).
        let neg = bucket_of(&[-0.0], 1_000_003);
        let pos = bucket_of(&[0.0], 1_000_003);
        assert_ne!(neg, pos);
        let text = filter_text(&spec(DeltaDepth::Full), &[3, 1, 3]).unwrap();
        // Compared as JSON: the keys' order depends on serde_json's features
        // (the workspace turns `preserve_order` on).
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            serde_json::json!({"dbine_delta": {"in": [1, 3], "n": 7}})
        );
        let f = read_filter(Some(&text)).unwrap();
        assert_eq!(
            f.buckets,
            Some(BucketFilter {
                n: 7,
                keep: vec![1, 3]
            })
        );
        let e = DbStoreEntry {
            key: Some(StoreKey {
                key: vec![0.1, 0.2],
            }),
            value: None,
        };
        assert_eq!(f.buckets.as_ref().unwrap().holds(&e), [1, 3].contains(&a));
        // A condition, or nothing.
        assert!(read_filter(Some("(lang = es)"))
            .unwrap()
            .condition
            .is_some());
        assert!(read_filter(None).unwrap().condition.is_none());
        assert!(read_filter(Some("lang = es")).is_err());
        let range = DeltaSpec {
            buckets: Buckets::Range {
                column: "key".into(),
                lo: 0,
                hi: 1,
                width: 1,
                n: 1,
            },
            ..spec(DeltaDepth::Full)
        };
        assert!(matches!(
            filter_text(&range, &[]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn the_key_is_the_vector_and_keys_compare_it_alone() {
        assert_eq!(compared(&spec(DeltaDepth::Full)), ["key", "lang"]);
        assert_eq!(compared(&spec(DeltaDepth::Keys)), ["key"]);
        assert!(check_key(&spec(DeltaDepth::Full)).is_ok());
        let other = DeltaSpec {
            key: vec!["lang".into()],
            ..spec(DeltaDepth::Full)
        };
        assert!(matches!(check_key(&other), Err(Error::Unsupported(_))));
        let a = Cell::Text("x".into());
        let b = Cell::Text("y".into());
        assert_ne!(row_hash(&[&a, &b]), row_hash(&[&b, &a]));
    }
}
