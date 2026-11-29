//! Sync by rows (see `dbine_driver::transfer::DeltaSpec`) between two
//! LanceDB tables.
//!
//! LanceDB is embedded: DBine's process is the engine, so the summary is
//! computed while LanceDB scans the table (only the key and the compared
//! columns are read):
//!
//! - **Buckets.** By a hash of the key ([`Buckets::Hash`]): the FNV-1a of
//!   the key's cells modulo `n`. [`Buckets::Range`] isn't offered: LanceDB
//!   gives no key range without scanning the column (`key_range` says so,
//!   and the sync then groups by hash).
//! - **Summary.** Each row's compared cells (as the read hands them over)
//!   hashed with FNV-1a, summed per bucket. `Keys` hashes the key only;
//!   `Sizes` takes vectors by their length.
//! - **Filter.** The changed buckets travel in the read's filter as
//!   `{"dbine_delta": {"n": …, "in": […], "key": […]}}`, kept while reading
//!   ([`read_filter`]); any other filter is LanceDB SQL.
//! - **Apply.** The target's rows of those buckets are hashed the same way;
//!   each source row is then inserted (new key) or updated (another hash)
//!   in one `merge_insert` (one commit), and the target's keys the source
//!   doesn't have are deleted (another commit).

use crate::arrow_cells::batch_rows;
use crate::edit;
use crate::query::{lance_err, resolve_field};
use crate::transfer::{fields_of, to_batch};
use crate::types;
use crate::LanceSession;
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::transfer::{
    BatchSource, BucketSum, Buckets, Cell, DeltaDepth, DeltaResult, DeltaSpec, Progress, RowBatch,
    TransferColumn,
};
use dbine_driver::{Error, Result};
use futures::TryStreamExt;
use lancedb::arrow::arrow_array::{RecordBatchIterator, RecordBatchReader};
use lancedb::query::{ExecutableQuery, QueryBase, Select};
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

/// A cell as the hashes see it; `Sizes` takes a vector by its length.
fn cell_bytes(c: &Cell, vector: bool, depth: DeltaDepth) -> Vec<u8> {
    if vector && depth == DeltaDepth::Sizes {
        let len = match c {
            Cell::Text(s) | Cell::Json(s) => {
                dbine_driver::vector::parse(s).map_or(s.len(), |v| v.len())
            }
            _ => 0,
        };
        return format!("len:{len}").into_bytes();
    }
    serde_json::to_vec(c).unwrap_or_default()
}

/// The hash of some cells (a key, or a row's compared columns).
pub fn hash(cells: &[&Cell], vectors: &[bool], depth: DeltaDepth) -> u64 {
    let mut bytes = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        bytes.extend(cell_bytes(
            c,
            vectors.get(i).copied().unwrap_or(false),
            depth,
        ));
        bytes.push(0x1f);
    }
    fnv(&bytes)
}

/// The bucket of a key.
pub fn bucket_of(key: &[&Cell], n: u64) -> i64 {
    (hash(key, &[], DeltaDepth::Full) % n.max(1)) as i64
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "LanceDB agrupa las filas por un hash de la clave, no por rangos".into(),
        )),
    }
}

/// The buckets a read keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct BucketFilter {
    pub n: u64,
    /// Sorted.
    pub keep: Vec<i64>,
    pub key: Vec<String>,
}

impl BucketFilter {
    pub fn holds(&self, key: &[&Cell]) -> bool {
        self.keep.binary_search(&bucket_of(key, self.n)).is_ok()
    }
}

/// A read's filter: LanceDB SQL, or a sync's buckets.
#[derive(Debug, Default, PartialEq)]
pub struct ReadFilter {
    pub sql: Option<String>,
    pub buckets: Option<BucketFilter>,
}

/// The filter text of the changed buckets (see [`read_filter`]).
pub fn filter_text(spec: &DeltaSpec, buckets: &[i64]) -> Result<String> {
    let n = hash_buckets(&spec.buckets)?;
    let mut keep = buckets.to_vec();
    keep.sort_unstable();
    keep.dedup();
    Ok(serde_json::json!({ MARKER: { "n": n, "in": keep, "key": spec.key } }).to_string())
}

pub fn read_filter(text: Option<&str>) -> Result<ReadFilter> {
    let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(ReadFilter::default());
    };
    let marked = t
        .starts_with('{')
        .then(|| serde_json::from_str::<serde_json::Value>(t).ok())
        .flatten()
        .and_then(|v| v.get(MARKER).cloned());
    let Some(m) = marked else {
        return Ok(ReadFilter {
            sql: Some(t.to_string()),
            buckets: None,
        });
    };
    let n = m.get("n").and_then(|v| v.as_u64());
    let keep: Option<Vec<i64>> = m
        .get("in")
        .and_then(|v| v.as_array())
        .and_then(|a| a.iter().map(|x| x.as_i64()).collect());
    let key: Option<Vec<String>> = m
        .get("key")
        .and_then(|v| v.as_array())
        .and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect());
    match (n, keep, key) {
        (Some(n), Some(mut keep), Some(key)) if !key.is_empty() => {
            keep.sort_unstable();
            Ok(ReadFilter {
                sql: None,
                buckets: Some(BucketFilter { n, keep, key }),
            })
        }
        _ => Err(Error::Query("filtro de sincronización no válido".into())),
    }
}

/// The columns a summary reads: the key first, then the compared ones
/// (none for `Keys`), with which of them are vectors.
fn layout(
    spec: &DeltaSpec,
    schema: &lancedb::arrow::arrow_schema::Schema,
) -> Result<(Vec<String>, Vec<bool>, usize)> {
    let key = fields_of(schema, &spec.key)?;
    let mut names: Vec<String> = key.iter().map(|f| f.name().clone()).collect();
    let mut vectors: Vec<bool> = key.iter().map(|_| false).collect();
    if spec.depth != DeltaDepth::Keys {
        for f in fields_of(schema, &spec.columns)? {
            if !names.contains(f.name()) {
                vectors.push(types::vector_meta(f.data_type()).is_some());
                names.push(f.name().clone());
            }
        }
    }
    Ok((names, vectors, key.len()))
}

impl LanceSession {
    /// Each row of the table in `keep` (all when `None`): its key text, its
    /// key cells and the hash of its compared row.
    async fn row_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(Vec<Cell>, i64, u64),
    ) -> Result<()> {
        let t = self.open(&spec.table.name).await?;
        let schema = t.schema().await.map_err(lance_err)?;
        let (names, vectors, nkey) = layout(spec, &schema)?;
        let mut stream = t
            .query()
            .select(Select::columns(&names))
            .execute()
            .await
            .map_err(lance_err)?;
        while let Some(batch) = stream.try_next().await.map_err(lance_err)? {
            for row in batch_rows(&batch)? {
                let key: Vec<&Cell> = row[..nkey].iter().collect();
                let bucket = bucket_of(&key, n);
                if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                    continue;
                }
                let all: Vec<&Cell> = row.iter().collect();
                let h = hash(&all, &vectors, spec.depth);
                each(row[..nkey].to_vec(), bucket, h);
            }
        }
        Ok(())
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.row_hashes(spec, n, None, |_, bucket, h| {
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
                "Conexión de solo lectura: no se pueden escribir filas.".into(),
            ));
        }
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        let t = self.open(&spec.table.name).await?;
        let schema = t.schema().await.map_err(lance_err)?;
        let (names, vectors, nkey) = layout(spec, &schema)?;
        // The target's rows of those buckets: key → (key cells, hash).
        let mut target: HashMap<Vec<u8>, (Vec<Cell>, u64)> = HashMap::new();
        self.row_hashes(spec, n, keep.as_deref(), |key, _, h| {
            let id = serde_json::to_vec(&key).unwrap_or_default();
            target.insert(id, (key, h));
        })
        .await?;
        // The source's rows, in the columns they come in.
        let given: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let fields = fields_of(&schema, &given)?;
        let pos: Vec<usize> = names
            .iter()
            .map(|nm| {
                fields
                    .iter()
                    .position(|f| f.name() == nm)
                    .ok_or_else(|| Error::Query(format!("La lectura no trae la columna «{nm}».")))
            })
            .collect::<Result<_>>()?;
        let mut changed = RowBatch::default();
        let mut result = DeltaResult::default();
        let mut seen = 0u64;
        while let Some(b) = source.next().await {
            for row in b.rows {
                seen += 1;
                let picked: Vec<&Cell> = pos.iter().map(|i| &row[*i]).collect();
                let key: Vec<Cell> = picked[..nkey].iter().map(|c| (*c).clone()).collect();
                let id = serde_json::to_vec(&key).unwrap_or_default();
                let h = hash(&picked, &vectors, spec.depth);
                match target.remove(&id) {
                    Some((_, th)) if th == h => {}
                    Some(_) => {
                        result.updated += 1;
                        changed.rows.push(row);
                    }
                    None => {
                        result.inserted += 1;
                        changed.rows.push(row);
                    }
                }
            }
            progress(seen);
        }
        let key_names: Vec<String> = names[..nkey].to_vec();
        if !changed.rows.is_empty() {
            let batch = to_batch(&schema, &fields, &changed, true)?;
            let reader: Box<dyn RecordBatchReader + Send> = Box::new(RecordBatchIterator::new(
                vec![Ok(batch)].into_iter(),
                schema.clone(),
            ));
            let refs: Vec<&str> = key_names.iter().map(String::as_str).collect();
            let mut m = t.merge_insert(&refs);
            m.when_matched_update_all(None)
                .when_not_matched_insert_all();
            m.execute(reader).await.map_err(lance_err)?;
        }
        // The target's keys the source doesn't have.
        let gone: Vec<Vec<Cell>> = target.into_values().map(|(k, _)| k).collect();
        result.deleted = gone.len() as u64;
        for chunk in gone.chunks(500) {
            let cond = delete_filter(&schema, &key_names, chunk);
            t.delete(&cond).await.map_err(lance_err)?;
        }
        Ok(result)
    }
}

/// `(k1 = a AND k2 = b) OR …` for these keys, each value as its column's
/// literal.
pub fn delete_filter(
    schema: &lancedb::arrow::arrow_schema::Schema,
    key: &[String],
    rows: &[Vec<Cell>],
) -> String {
    let types: Vec<Option<lancedb::arrow::arrow_schema::DataType>> = key
        .iter()
        .map(|k| resolve_field(schema, k).map(|f| f.data_type().clone()))
        .collect();
    rows.iter()
        .map(|r| {
            let parts: Vec<String> = key
                .iter()
                .zip(r)
                .zip(&types)
                .map(|((k, c), t)| {
                    let col = quote_ident(Quote::Double, k);
                    match c {
                        Cell::Null => format!("{col} IS NULL"),
                        c => format!("{col} = {}", edit::literal(&c.to_json(), t.as_ref())),
                    }
                })
                .collect();
            format!("({})", parts.join(" AND "))
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ObjectRef;

    fn spec() -> DeltaSpec {
        DeltaSpec {
            table: ObjectRef {
                kind: "table".into(),
                schema: None,
                name: "t".into(),
            },
            key: vec!["id".into()],
            columns: vec!["id".into(), "v".into()],
            buckets: Buckets::Hash { n: 7 },
            depth: DeltaDepth::Full,
            max_cores: 0,
        }
    }

    #[test]
    fn the_filter_carries_the_buckets_and_the_key() {
        let text = filter_text(&spec(), &[3, 1, 3]).unwrap();
        let f = read_filter(Some(&text)).unwrap();
        assert_eq!(
            f.buckets,
            Some(BucketFilter {
                n: 7,
                keep: vec![1, 3],
                key: vec!["id".into()]
            })
        );
        assert_eq!(f.sql, None);
        let plain = read_filter(Some("n > 3")).unwrap();
        assert_eq!(plain.sql.as_deref(), Some("n > 3"));
        assert_eq!(read_filter(None).unwrap(), ReadFilter::default());
        let mut s = spec();
        s.buckets = Buckets::Range {
            column: "id".into(),
            lo: 0,
            hi: 9,
            width: 1,
            n: 10,
        };
        assert!(matches!(filter_text(&s, &[1]), Err(Error::Unsupported(_))));
    }

    #[test]
    fn hashes_are_stable_and_sizes_take_vector_lengths() {
        let a = Cell::Int(1);
        let v1 = Cell::Json("[1,2]".into());
        let v2 = Cell::Json("[1,3]".into());
        assert_eq!(bucket_of(&[&a], 7), bucket_of(&[&Cell::Int(1)], 7));
        assert_ne!(
            hash(&[&a, &v1], &[false, true], DeltaDepth::Full),
            hash(&[&a, &v2], &[false, true], DeltaDepth::Full)
        );
        assert_eq!(
            hash(&[&a, &v1], &[false, true], DeltaDepth::Sizes),
            hash(&[&a, &v2], &[false, true], DeltaDepth::Sizes)
        );
    }

    #[test]
    fn deletes_name_each_key() {
        use lancedb::arrow::arrow_schema::{DataType, Field, Schema};
        let schema = Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
        ]);
        assert_eq!(
            delete_filter(
                &schema,
                &["id".into(), "k".into()],
                &[
                    vec![Cell::Int(1), Cell::Text("a'b".into())],
                    vec![Cell::Int(2), Cell::Null]
                ]
            ),
            "(\"id\" = 1 AND \"k\" = 'a''b') OR (\"id\" = 2 AND \"k\" IS NULL)"
        );
    }
}
