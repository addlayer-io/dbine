//! Queries: LanceDB SQL on DataFusion, over LanceDB's own table provider.
//!
//! LanceDB Enterprise plans SQL with DataFusion; on an embedded database
//! LanceDB has no SQL engine, so DBine runs the same dialect locally: every
//! table of the connection is a DataFusion table through LanceDB's
//! `BaseTableAdapter`, `fts('table', '{…}')` is LanceDB's own full-text
//! table function, and `distance()`, `exact_distance()`, `cosine_distance()`
//! and `inner_product()` compute per row with Lance's distance functions.
//!
//! A query of one table ordered by `distance(column, [vector] [, 'options'])`
//! with a LIMIT is LanceDB's vector search, as LanceDB Enterprise rewrites
//! it: the hits come from LanceDB's `nearest_to` (its vector index when
//! there is one, `use_index=false` for a flat scan), filtered by the
//! query's WHERE before the search, and the query then runs over those
//! hits, which carry LanceDB's `_distance`.

use crate::vsearch::{self, Search};
use dbine_driver::{Error, Result};
use futures::TryStreamExt;
use lancedb::arrow::arrow_array::{Array, ArrayRef, FixedSizeListArray, Float32Array, RecordBatch};
use lancedb::arrow::arrow_schema::{DataType, Field};
use lancedb::datafusion::catalog::{SchemaProvider, TableProvider};
use lancedb::datafusion::common::{DataFusionError, ScalarValue};
use lancedb::datafusion::datasource::MemTable;
use lancedb::datafusion::execution::context::{SQLOptions, SessionConfig, SessionContext};
use lancedb::datafusion::logical_expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
};
use lancedb::datafusion::physical_plan::SendableRecordBatchStream;
use lancedb::index::scalar::FullTextSearchQuery;
use lancedb::query::{ExecutableQuery, QueryBase};
use lancedb::table::datafusion::udtf::fts::{FtsTableFunction, TableResolver};
use lancedb::table::datafusion::BaseTableAdapter;
use lancedb::Connection;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub fn df_err(e: DataFusionError) -> Error {
    // DataFusion wraps LanceDB's errors as external ones; show the inner one.
    match e {
        DataFusionError::External(inner) => Error::Query(inner.to_string()),
        DataFusionError::Context(_, inner) => df_err(*inner),
        other => Error::Query(other.to_string()),
    }
}

pub fn lance_err(e: lancedb::Error) -> Error {
    match e {
        lancedb::Error::TableNotFound { name, .. } => {
            Error::Query(format!("No existe la tabla «{name}»."))
        }
        lancedb::Error::TableAlreadyExists { name } => {
            Error::Query(format!("Ya existe la tabla «{name}»."))
        }
        lancedb::Error::NotSupported { message } => Error::Unsupported(message),
        other => Error::Query(other.to_string()),
    }
}

/// The name LanceDB has for `name`: the same, else the one table that
/// matches it ignoring case (unquoted SQL names come in lower case).
pub fn resolve_name(names: &[String], name: &str) -> Option<String> {
    if let Some(n) = names.iter().find(|n| *n == name) {
        return Some(n.clone());
    }
    let mut hits = names.iter().filter(|n| n.eq_ignore_ascii_case(name));
    match (hits.next(), hits.next()) {
        (Some(n), None) => Some(n.clone()),
        _ => None,
    }
}

/// The connection's tables, opened as DataFusion tables when a query names
/// them; `overrides` stand for a table in one query (a vector search's hits).
struct LanceSchema {
    db: Connection,
    ns: Vec<String>,
    names: Vec<String>,
    overrides: Mutex<HashMap<String, Arc<dyn TableProvider>>>,
}

impl std::fmt::Debug for LanceSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanceSchema")
            .field("names", &self.names)
            .finish()
    }
}

#[dbine_driver::async_trait]
impl SchemaProvider for LanceSchema {
    fn table_names(&self) -> Vec<String> {
        self.names.clone()
    }

    async fn table(
        &self,
        name: &str,
    ) -> std::result::Result<Option<Arc<dyn TableProvider>>, DataFusionError> {
        if let Some(t) = self
            .overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return Ok(Some(t.clone()));
        }
        let Some(real) = resolve_name(&self.names, name) else {
            return Ok(None);
        };
        let table = self
            .db
            .open_table(&real)
            .namespace(self.ns.clone())
            .execute()
            .await
            .map_err(|e| DataFusionError::External(Box::new(e)))?;
        let adapter = BaseTableAdapter::try_new(table.base_table().clone())
            .await
            .map_err(|e| DataFusionError::External(Box::new(e)))?;
        Ok(Some(Arc::new(adapter)))
    }

    fn register_table(
        &self,
        name: String,
        table: Arc<dyn TableProvider>,
    ) -> std::result::Result<Option<Arc<dyn TableProvider>>, DataFusionError> {
        Ok(self
            .overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name, table))
    }

    fn table_exist(&self, name: &str) -> bool {
        resolve_name(&self.names, name).is_some()
    }
}

/// `fts()`'s tables: the ones a query names in it, opened before planning.
#[derive(Debug)]
struct FtsTables(HashMap<String, Arc<BaseTableAdapter>>);

impl TableResolver for FtsTables {
    fn resolve_table(
        &self,
        name: &str,
        fts_query: Option<FullTextSearchQuery>,
    ) -> std::result::Result<Arc<dyn TableProvider>, DataFusionError> {
        let names: Vec<String> = self.0.keys().cloned().collect();
        let t = resolve_name(&names, name)
            .and_then(|n| self.0.get(&n))
            .ok_or_else(|| DataFusionError::Plan(format!("No existe la tabla «{name}».")))?;
        Ok(match fts_query {
            Some(q) => Arc::new(t.with_fts_query(q)),
            None => t.clone(),
        })
    }
}

/// The tables named as the first argument of `fts(…)`.
pub fn fts_tables(sql: &str) -> Vec<String> {
    let lower = sql.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find("fts") {
        let at = from + i;
        from = at + 3;
        let before_ok = at == 0
            || !lower[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let rest = sql[at + 3..].trim_start();
        let Some(rest) = rest.strip_prefix('(').map(str::trim_start) else {
            continue;
        };
        let Some(rest) = rest.strip_prefix('\'') else {
            continue;
        };
        if let Some(end) = rest.find('\'') {
            if before_ok {
                out.push(rest[..end].to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Reads only, as LanceDB SQL's read statements: no DDL, DML or `SET`.
pub fn read_options() -> SQLOptions {
    SQLOptions::new()
        .with_allow_ddl(false)
        .with_allow_dml(false)
        .with_allow_statements(false)
}

/// An `INSERT`: DML through the table provider, nothing else.
pub fn insert_options() -> SQLOptions {
    SQLOptions::new()
        .with_allow_ddl(false)
        .with_allow_dml(true)
        .with_allow_statements(false)
}

/// A DataFusion context over the connection's tables, with LanceDB's
/// functions.
async fn context(
    db: &Connection,
    ns: &[String],
    sql: &str,
) -> Result<(SessionContext, Arc<LanceSchema>)> {
    let names = db
        .table_names()
        .namespace(ns.to_vec())
        .execute()
        .await
        .map_err(lance_err)?;
    let ctx = SessionContext::new_with_config(SessionConfig::new().with_information_schema(true));
    let schema = Arc::new(LanceSchema {
        db: db.clone(),
        ns: ns.to_vec(),
        names: names.clone(),
        overrides: Mutex::new(HashMap::new()),
    });
    let catalog = ctx
        .catalog("datafusion")
        .ok_or_else(|| Error::Query("DataFusion sin catálogo".into()))?;
    catalog
        .register_schema("public", schema.clone())
        .map_err(df_err)?;
    for f in [
        Distance::new("distance", true),
        Distance::new("exact_distance", true),
        Distance::new("cosine_distance", false),
        Distance::new("inner_product", false),
    ] {
        ctx.register_udf(ScalarUDF::from(f));
    }
    let mut fts = HashMap::new();
    for name in fts_tables(sql) {
        let Some(real) = resolve_name(&names, &name) else {
            continue;
        };
        let table = db
            .open_table(&real)
            .namespace(ns.to_vec())
            .execute()
            .await
            .map_err(lance_err)?;
        let adapter = BaseTableAdapter::try_new(table.base_table().clone())
            .await
            .map_err(lance_err)?;
        fts.insert(real, Arc::new(adapter));
    }
    ctx.register_udtf(
        "fts",
        Arc::new(FtsTableFunction::new(Arc::new(FtsTables(fts)))),
    );
    Ok((ctx, schema))
}

/// Runs a query (or an INSERT, with `insert_options`) and streams its
/// batches. A vector search (see the module) gets its hits from LanceDB
/// first.
pub async fn run(
    db: &Connection,
    ns: &[String],
    sql: &str,
    opts: SQLOptions,
) -> Result<SendableRecordBatchStream> {
    let (ctx, schema) = context(db, ns, sql).await?;
    if let Some(search) = vsearch::detect(sql) {
        if let Some(real) = resolve_name(&schema.names, &search.table) {
            let hits = nearest(db, ns, &real, &search).await?;
            let mem = MemTable::try_new(hits.0, vec![hits.1]).map_err(df_err)?;
            schema
                .register_table(search.table.clone(), Arc::new(mem))
                .map_err(df_err)?;
        }
    }
    let df = ctx.sql_with_options(sql, opts).await.map_err(df_err)?;
    df.execute_stream().await.map_err(df_err)
}

/// LanceDB's vector search for `search`: its hits, with `_distance`.
async fn nearest(
    db: &Connection,
    ns: &[String],
    table: &str,
    search: &Search,
) -> Result<(lancedb::arrow::arrow_schema::SchemaRef, Vec<RecordBatch>)> {
    let q = nearest_query(db, ns, table, search).await?;
    let stream = q.execute().await.map_err(lance_err)?;
    let out_schema = stream.schema();
    let batches: Vec<RecordBatch> = stream.try_collect().await.map_err(lance_err)?;
    Ok((out_schema, batches))
}

/// The LanceDB query of a vector search, not run: `nearest` runs it, the
/// plans explain it.
pub async fn nearest_query(
    db: &Connection,
    ns: &[String],
    table: &str,
    search: &Search,
) -> Result<lancedb::query::VectorQuery> {
    let t = db
        .open_table(table)
        .namespace(ns.to_vec())
        .execute()
        .await
        .map_err(lance_err)?;
    let schema = t.schema().await.map_err(lance_err)?;
    let field = crate::query::resolve_field(&schema, &search.column)
        .ok_or_else(|| Error::Query(format!("No existe la columna «{}».", search.column)))?;
    let element = match field.data_type() {
        DataType::FixedSizeList(f, _) => f.data_type().clone(),
        other => {
            return Err(Error::Query(format!(
                "La columna «{}» no es un vector ({other}).",
                field.name()
            )))
        }
    };
    let values: ArrayRef = Arc::new(lancedb::arrow::arrow_array::Float64Array::from(
        search.vector.clone(),
    ));
    let values = lancedb::arrow::arrow_cast::cast(&values, &element)
        .map_err(|e| Error::Query(e.to_string()))?;
    let mut q = t
        .query()
        .nearest_to(values)
        .map_err(lance_err)?
        .column(field.name())
        .distance_type(search.metric)
        .limit(search.limit + search.offset);
    if let Some(n) = search.nprobes {
        q = q.nprobes(n).map_err(lance_err)?;
    }
    if let Some(r) = search.refine_factor {
        q = q.refine_factor(r);
    }
    if let Some(ef) = search.ef {
        q = q.ef(ef);
    }
    if !search.use_index {
        q = q.bypass_vector_index();
    }
    if search.lower_bound.is_some() || search.upper_bound.is_some() {
        q = q.distance_range(search.lower_bound, search.upper_bound);
    }
    if let Some(f) = &search.filter {
        q = q.only_if(f);
    }
    Ok(q)
}

/// A field by name, exactly or ignoring case when that's unique.
pub fn resolve_field<'a>(
    schema: &'a lancedb::arrow::arrow_schema::Schema,
    name: &str,
) -> Option<&'a Field> {
    let names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    let real = resolve_name(&names, name)?;
    schema
        .fields()
        .iter()
        .find(|f| f.name() == &real)
        .map(|f| f.as_ref())
}

/// `distance(a, b [, 'metric=cosine,…'])` and friends, per row, with
/// Lance's own distance functions: L2 is squared, as LanceDB's `_distance`.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Distance {
    name: &'static str,
    options: bool,
    signature: Signature,
}

impl Distance {
    fn new(name: &'static str, options: bool) -> Self {
        Distance {
            name,
            options,
            signature: Signature::variadic_any(Volatility::Immutable),
        }
    }
}

impl ScalarUDFImpl for Distance {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> std::result::Result<DataType, DataFusionError> {
        let max = if self.options { 3 } else { 2 };
        if args.len() < 2 || args.len() > max {
            return Err(DataFusionError::Plan(format!(
                "{}() lleva {} argumentos: el vector de la columna, el de la consulta{}",
                self.name,
                if self.options { "2 o 3" } else { "2" },
                if self.options {
                    " y, opcional, 'metric=l2|cosine|dot|hamming'"
                } else {
                    ""
                }
            )));
        }
        Ok(DataType::Float32)
    }

    fn invoke_with_args(
        &self,
        args: ScalarFunctionArgs,
    ) -> std::result::Result<ColumnarValue, DataFusionError> {
        let rows = args.number_rows;
        let metric =
            match self.name {
                "cosine_distance" => lancedb::DistanceType::Cosine,
                "inner_product" => lancedb::DistanceType::Dot,
                _ => match args.args.get(2) {
                    Some(ColumnarValue::Scalar(
                        ScalarValue::Utf8(Some(o)) | ScalarValue::LargeUtf8(Some(o)),
                    )) => vsearch::options(o).map_err(DataFusionError::Plan)?.metric,
                    Some(_) => return Err(DataFusionError::Plan(
                        "Las opciones de distance() van en un texto: 'metric=cosine,nprobes=20'"
                            .into(),
                    )),
                    None => lancedb::DistanceType::L2,
                },
            };
        let left = args.args[0].clone().into_array(rows)?;
        let right = args.args[1].clone().into_array(rows)?;
        let out = distances(left.as_ref(), right.as_ref(), metric)?;
        let out: ArrayRef = if self.name == "inner_product" {
            // Lance's dot distance is 1 - a·b.
            Arc::new(Float32Array::from_iter(
                out.iter().map(|d| d.map(|d| 1.0 - d)),
            ))
        } else {
            Arc::new(out)
        };
        Ok(ColumnarValue::Array(out))
    }
}

/// The vectors of a list array as a fixed-size list of `dims` `element`s.
fn as_fixed(
    a: &dyn Array,
    element: &DataType,
    dims: i32,
) -> std::result::Result<FixedSizeListArray, DataFusionError> {
    let target = DataType::FixedSizeList(Arc::new(Field::new("item", element.clone(), true)), dims);
    let cast = lancedb::arrow::arrow_cast::cast(
        &lancedb::arrow::arrow_array::make_array(a.to_data()),
        &target,
    )?;
    cast.as_any()
        .downcast_ref::<FixedSizeListArray>()
        .cloned()
        .ok_or_else(|| DataFusionError::Plan("no es un vector".into()))
}

/// Row by row, the distance between the vectors of `left` and `right`.
pub fn distances(
    left: &dyn Array,
    right: &dyn Array,
    metric: lancedb::DistanceType,
) -> std::result::Result<Float32Array, DataFusionError> {
    let dims_of = |a: &dyn Array| -> Option<(DataType, i32)> {
        match a.data_type() {
            DataType::FixedSizeList(f, n) => Some((f.data_type().clone(), *n)),
            _ => None,
        }
    };
    let list_len = |a: &dyn Array| -> Option<i32> {
        use lancedb::arrow::arrow_array::cast::AsArray;
        match a.data_type() {
            DataType::List(_) => (0..a.len())
                .find(|i| !a.is_null(*i))
                .map(|i| a.as_list::<i32>().value(i).len() as i32),
            DataType::LargeList(_) => (0..a.len())
                .find(|i| !a.is_null(*i))
                .map(|i| a.as_list::<i64>().value(i).len() as i32),
            _ => None,
        }
    };
    let (element, dims) = dims_of(left)
        .or_else(|| dims_of(right))
        .or_else(|| list_len(left).map(|n| (DataType::Float32, n)))
        .or_else(|| list_len(right).map(|n| (DataType::Float32, n)))
        .ok_or_else(|| {
            DataFusionError::Plan("distance() compara vectores (listas de números)".into())
        })?;
    let element = match element {
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => DataType::Float32,
        e => e,
    };
    let l = as_fixed(left, &element, dims)?;
    let r = as_fixed(right, &element, dims)?;
    let f = lance_linalg::distance::DistanceType::from(metric).arrow_batch_func();
    let mut out = Vec::with_capacity(l.len());
    for i in 0..l.len() {
        if l.is_null(i) || r.is_null(i) {
            out.push(None);
            continue;
        }
        let one = l.slice(i, 1);
        let d = f(r.value(i).as_ref(), &one).map_err(|e| DataFusionError::External(Box::new(e)))?;
        out.push(if d.is_null(0) { None } else { Some(d.value(0)) });
    }
    Ok(Float32Array::from(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_resolve_exactly_then_ignoring_case() {
        let names = vec![
            "Docs".to_string(),
            "docs2".to_string(),
            "A".into(),
            "a".into(),
        ];
        assert_eq!(resolve_name(&names, "Docs").as_deref(), Some("Docs"));
        assert_eq!(resolve_name(&names, "docs").as_deref(), Some("Docs"));
        assert_eq!(resolve_name(&names, "a").as_deref(), Some("a"));
        // Two that differ only in case: only the exact one.
        assert_eq!(resolve_name(&names, "A").as_deref(), Some("A"));
        assert_eq!(resolve_name(&names, "nope"), None);
    }

    #[test]
    fn fts_tables_are_found_before_planning() {
        assert_eq!(
            fts_tables(
                r#"SELECT * FROM fts('docs', '{"match": {"column": "t", "terms": "a"}}') JOIN FTS ( 'Other', '{}') x"#
            ),
            ["Other", "docs"]
        );
        assert!(fts_tables("SELECT shifts FROM t WHERE gifts('x')").is_empty());
    }

    #[test]
    fn distances_are_lances() {
        use lancedb::arrow::arrow_array::builder::{FixedSizeListBuilder, Float32Builder};
        let mut b = FixedSizeListBuilder::new(Float32Builder::new(), 2);
        for v in [[0.0f32, 0.0], [3.0, 4.0]] {
            b.values().append_slice(&v);
            b.append(true);
        }
        let left = b.finish();
        let mut q = FixedSizeListBuilder::new(Float32Builder::new(), 2);
        for _ in 0..2 {
            q.values().append_slice(&[0.0, 0.0]);
            q.append(true);
        }
        let right = q.finish();
        // L2 is squared, as LanceDB's `_distance`.
        let d = distances(&left, &right, lancedb::DistanceType::L2).unwrap();
        assert_eq!(d.values().to_vec(), [0.0, 25.0]);
        let mut q = FixedSizeListBuilder::new(Float32Builder::new(), 2);
        for _ in 0..2 {
            q.values().append_slice(&[3.0, 4.0]);
            q.append(true);
        }
        let right = q.finish();
        let d = distances(&left, &right, lancedb::DistanceType::Cosine).unwrap();
        assert!(d.value(1).abs() < 1e-6);
    }
}
