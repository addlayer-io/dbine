//! The vector search (`Driver::vector_search`, docs/vectors.md) as the
//! shell's aggregation, per server:
//!
//! - **MongoDB with Atlas Vector Search / mongot:** `$vectorSearch` over the
//!   field's `vectorSearch` index (the stage needs its name), scored with
//!   `{ $meta: "vectorSearchScore" }`: 0 to 1, higher is closer, the index's
//!   similarity normalized. The grid's filters go in its `filter`, a
//!   pre-filter that takes only the fields the index declares as `filter`
//!   and the comparison operators (no regular expressions, no nulls):
//!   anything else is refused with the reason, never applied after the
//!   search.
//! - **FerretDB 2 and Azure Cosmos DB for MongoDB vCore:** `$search` with
//!   `cosmosSearch`, scored with `{ $meta: "searchScore" }`: the similarity
//!   for `COS` and `IP`, the distance for `L2`. Its `filter` is a pre-filter
//!   on fields that have an ordinary index (the server names a field
//!   without one).
//! - **Amazon DocumentDB:** `$search` with `vectorSearch`, which names the
//!   similarity (an index of that similarity serves it, otherwise the search
//!   is exact) and returns no score: the score is computed with the same
//!   similarity (`$reduce` over the vector). It takes no filter.
//!
//! The query names the index (Atlas), and the index's similarity decides how
//! a `cosmosSearch` score reads, but a search request carries neither: both
//! come from the vector indexes the sessions read last ([`note`]), by
//! collection name. A result with a vector field, the schema of the
//! collections and the describe of one note them.

use crate::ddl::q;
use crate::vector::{COSMOS, DOCDB, FTS, SEARCH};
use crate::Flavor;
use dbine_driver::vector::metric;
use dbine_driver::{
    ColumnFilter, Error, FilterOp, IndexDef, ObjectRef, Result, VectorElement, VectorQuery,
    VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The score's field in each result document. Not `score`, which a
/// collection's own documents may have (the stage would overwrite it).
pub(crate) const SCORE: &str = "_score";

/// Atlas: `numCandidates` goes up to 10,000 and `limit` can't pass it.
const ATLAS_MAX: u32 = 10_000;
/// `cosmosSearch`'s `efSearch` / `lSearch` and DocumentDB's `efSearch` go
/// up to 1,000, and `k` can't pass them.
const LIST_MAX: u32 = 1_000;
/// Their default.
const LIST_DEFAULT: u32 = 40;

/// What the search does on each server. Atlas and `cosmosSearch` search
/// with the index's similarity (no metric to choose); DocumentDB's query
/// names it (the index of that similarity serves it).
pub(crate) fn spec(flavor: Flavor) -> VectorSearchSpec {
    match flavor {
        Flavor::Mongo => VectorSearchSpec {
            threshold: true,
            filters: true,
            max_k: ATLAS_MAX,
            ..Default::default()
        },
        Flavor::Ferret => VectorSearchSpec {
            threshold: true,
            filters: true,
            max_k: LIST_MAX,
            ..Default::default()
        },
        Flavor::DocumentDb => VectorSearchSpec {
            metrics: [metric::COSINE, metric::L2, metric::IP]
                .iter()
                .map(|m| m.to_string())
                .collect(),
            threshold: true,
            max_k: LIST_MAX,
            ..Default::default()
        },
    }
}

// ---------------------------------------------------------------- the indexes

/// A vector field an index searches, and what the query needs of it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Searchable {
    name: String,
    /// [`SEARCH`], [`FTS`], [`DOCDB`] or [`COSMOS`].
    kind: &'static str,
    path: String,
    /// A standard metric (`cosine`, `l2`, `ip`).
    metric: Option<String>,
    /// `hnsw`, `ivf`/`ivfflat`, `diskann`.
    algorithm: Option<String>,
    /// Atlas: the fields declared `filter`.
    filters: Vec<String>,
}

/// The vector fields `ix` searches: each vector field of an Atlas
/// definition (with the definition's filter fields), else its first column.
fn searchables(ix: &IndexDef) -> Vec<Searchable> {
    let kind = match ix.kind.as_deref().map(str::trim) {
        Some(k) if k.eq_ignore_ascii_case(SEARCH) => SEARCH,
        Some(k) if k.eq_ignore_ascii_case(FTS) => FTS,
        Some(k) if k.eq_ignore_ascii_case(DOCDB) => DOCDB,
        Some(k) if k.eq_ignore_ascii_case(COSMOS) => COSMOS,
        _ => return Vec::new(),
    };
    let vi = ix.vector.as_ref();
    let one = |path: &str, metric: Option<String>, filters: Vec<String>| Searchable {
        name: ix.name.clone(),
        kind,
        path: path.to_string(),
        metric,
        algorithm: vi.and_then(|v| v.algorithm.clone()),
        filters,
    };
    let def = ix
        .options
        .get("definition")
        .and_then(|d| serde_json::from_str::<Value>(d).ok());
    match (kind, def) {
        (SEARCH, Some(d)) => {
            let fields = d["fields"].as_array().cloned().unwrap_or_default();
            let filters: Vec<String> = fields
                .iter()
                .filter(|f| f["type"] == "filter")
                .filter_map(|f| f["path"].as_str().map(str::to_string))
                .collect();
            fields
                .iter()
                .filter(|f| f["type"] == "vector")
                .filter_map(|f| {
                    Some(one(
                        f["path"].as_str()?,
                        f["similarity"].as_str().map(crate::vector::std_metric),
                        filters.clone(),
                    ))
                })
                .collect()
        }
        (SEARCH, None) => ix
            .columns
            .first()
            .map(|p| {
                one(
                    p,
                    vi.and_then(|v| v.metric.clone()),
                    ix.columns[1..].to_vec(),
                )
            })
            .into_iter()
            .collect(),
        _ => ix
            .columns
            .first()
            .map(|p| one(p, vi.and_then(|v| v.metric.clone()), Vec::new()))
            .into_iter()
            .collect(),
    }
}

type Notes = HashMap<String, (Instant, Vec<Searchable>)>;

fn notes() -> &'static Mutex<Notes> {
    static NOTES: OnceLock<Mutex<Notes>> = OnceLock::new();
    NOTES.get_or_init(Default::default)
}

/// How long a collection's noted indexes are used: a search opened from a
/// result read a while ago still finds them; any later read of the
/// collection's indexes replaces them.
const NOTE_TTL: Duration = Duration::from_secs(12 * 60 * 60);

/// Notes the vector indexes a session read for `coll` (all of its indexes:
/// none noted means none to search, so a dropped one isn't searched).
/// Process-wide by collection name, like the BinData forms
/// ([`crate::vector::note_binary_fields`]): the last read wins.
pub(crate) fn note(coll: &str, indexes: &[IndexDef]) {
    let found: Vec<Searchable> = indexes.iter().flat_map(searchables).collect();
    if let Ok(mut m) = notes().lock() {
        m.retain(|_, (at, _)| at.elapsed() < NOTE_TTL);
        m.insert(coll.to_string(), (Instant::now(), found));
    }
}

/// The vector fields of `coll`'s noted indexes; `None` when none were read.
fn noted(coll: &str) -> Option<Vec<Searchable>> {
    notes().lock().ok().and_then(|m| {
        m.get(coll)
            .filter(|(at, _)| at.elapsed() < NOTE_TTL)
            .map(|(_, f)| f.clone())
    })
}

// ---------------------------------------------------------------- the query

/// The search as the shell's aggregation (see the module).
pub(crate) fn search(
    flavor: Flavor,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Result<VectorSearchScript> {
    req.check(&spec(flavor))?;
    let VectorQuery::Dense { values } = &req.query else {
        // `check` refuses sparse and text queries here.
        return Err(Error::Unsupported(
            "este motor busca solo con vectores de números".into(),
        ));
    };
    let coll = format!("db.getCollection({})", q(&target.name));
    let indexes = noted(&target.name);
    let on_path: Vec<&Searchable> = indexes
        .iter()
        .flatten()
        .filter(|s| s.path == req.column)
        .collect();
    if flavor == Flavor::DocumentDb {
        let ix = on_path.iter().find(|s| s.kind == DOCDB).copied();
        return docdb(&coll, req, values, ix);
    }
    let pick = |kind: &'static str| on_path.iter().filter(move |s| s.kind == kind).copied();
    if let Some(ix) = pick(COSMOS).next() {
        return cosmos(&coll, req, values, ix);
    }
    if pick(SEARCH).next().is_some() {
        return atlas(&coll, &target.name, req, values, pick(SEARCH).collect());
    }
    if let Some(ix) = pick(DOCDB).next() {
        // A DocumentDB server reached through the MongoDB driver.
        return docdb(&coll, req, values, Some(ix));
    }
    if let Some(ix) = pick(FTS).next() {
        return Err(Error::Unsupported(format!(
            "el índice «{}» es de Atlas Search (knnVector): la búsqueda vectorial usa un índice de tipo vectorSearch",
            ix.name
        )));
    }
    Err(Error::Query(format!(
        "DBine no conoce un índice vectorial sobre «{}» en «{}»: abrí la colección para que lea sus índices (o creá uno) y volvé a buscar",
        req.column, target.name
    )))
}

/// The threshold as a `$match` on the score.
fn threshold_stage(req: &VectorSearch, higher_is_closer: bool) -> Option<String> {
    req.threshold.map(|t| {
        let op = if higher_is_closer { "$gte" } else { "$lte" };
        format!("{{ $match: {{ {SCORE}: {{ {op}: {t} }} }} }}")
    })
}

fn pipeline(coll: &str, stages: &[String]) -> String {
    format!("{coll}.aggregate([\n  {}\n])", stages.join(",\n  "))
}

fn script(text: String, higher_is_closer: bool) -> VectorSearchScript {
    VectorSearchScript {
        text,
        score_column: SCORE.into(),
        higher_is_closer,
    }
}

/// Atlas `$vectorSearch` with the index whose filter fields cover the
/// request's filters.
fn atlas(
    coll: &str,
    name: &str,
    req: &VectorSearch,
    values: &[f64],
    indexes: Vec<&Searchable>,
) -> Result<VectorSearchScript> {
    let ix = if req.filters.is_empty() {
        indexes[0]
    } else {
        atlas_filters(&req.filters)?;
        indexes
            .iter()
            .copied()
            .find(|ix| req.filters.iter().all(|f| ix.filters.contains(&f.column)))
            .ok_or_else(|| {
                let missing = req
                    .filters
                    .iter()
                    .find(|f| !indexes[0].filters.contains(&f.column))
                    .map_or("", |f| f.column.as_str());
                Error::Unsupported(format!(
                    "«{missing}» no es un campo de filtro del índice vectorial «{}»: agregalo al índice como campo filter para filtrar la búsqueda",
                    indexes[0].name
                ))
            })?
    };
    // A BinData int8 or bit field is searched with a vector of its type:
    // the column's, else what recent results of the collection showed.
    let element = req
        .column_type
        .as_ref()
        .map(|m| m.element)
        .or_else(|| crate::vector::binary_fields(name).get(&req.column).copied());
    let query = match element {
        Some(el @ (VectorElement::I8 | VectorElement::Bit)) => {
            crate::vector::binary_literal(values, el)
        }
        _ => dbine_driver::vector::text(values.iter().copied()),
    };
    // Atlas suggests 10 to 20 candidates per result.
    let candidates = (req.k.saturating_mul(20)).clamp(100, ATLAS_MAX);
    let filter = if req.filters.is_empty() {
        String::new()
    } else {
        format!(", filter: {}", crate::ddl::filter_doc(&req.filters)?)
    };
    let mut stages = vec![
        format!(
            "{{ $vectorSearch: {{ index: {}, path: {}, queryVector: {query}, numCandidates: {candidates}, limit: {}{filter} }} }}",
            q(&ix.name),
            q(&req.column),
            req.k
        ),
        format!("{{ $addFields: {{ {SCORE}: {{ $meta: \"vectorSearchScore\" }} }} }}"),
    ];
    stages.extend(threshold_stage(req, true));
    Ok(script(pipeline(coll, &stages), true))
}

/// The grid filters Atlas's pre-filter takes: comparisons and lists of
/// values (`$eq`, `$ne`, `$gt`…, `$in`, `$nin`), no regular expression and
/// no null.
fn atlas_filters(filters: &[ColumnFilter]) -> Result<()> {
    for f in filters {
        let ok = matches!(
            f.op,
            FilterOp::Eq
                | FilterOp::Ne
                | FilterOp::Gt
                | FilterOp::Ge
                | FilterOp::Lt
                | FilterOp::Le
                | FilterOp::In
                | FilterOp::NotIn
                | FilterOp::IsTrue
                | FilterOp::IsFalse
                | FilterOp::IsEmpty
        ) && !f.values.iter().any(Value::is_null);
        if !ok {
            return Err(Error::Unsupported(format!(
                "la búsqueda vectorial de MongoDB filtra «{}» solo por igualdad, rango o lista de valores (sin texto parcial ni nulos)",
                f.column
            )));
        }
    }
    Ok(())
}

/// FerretDB / vCore `cosmosSearch`. Its candidate list (`efSearch` for
/// HNSW, `lSearch` for DiskANN, 40 by default) grows to `k`.
fn cosmos(
    coll: &str,
    req: &VectorSearch,
    values: &[f64],
    ix: &Searchable,
) -> Result<VectorSearchScript> {
    if req.k > LIST_MAX {
        return Err(Error::Query(format!(
            "este motor devuelve hasta {LIST_MAX} resultados por búsqueda"
        )));
    }
    let mut opts = format!(
        "vector: {}, path: {}, k: {}",
        dbine_driver::vector::text(values.iter().copied()),
        q(&req.column),
        req.k
    );
    if req.k > LIST_DEFAULT {
        match ix.algorithm.as_deref() {
            Some("hnsw") => opts.push_str(&format!(", efSearch: {}", req.k)),
            Some("diskann") => opts.push_str(&format!(", lSearch: {}", req.k)),
            _ => {}
        }
    }
    if !req.filters.is_empty() {
        opts.push_str(&format!(
            ", filter: {}",
            crate::ddl::filter_doc(&req.filters)?
        ));
    }
    // L2 scores are distances; COS and IP, similarities.
    let higher = ix.metric.as_deref() != Some(metric::L2);
    let mut stages = vec![
        format!("{{ $search: {{ cosmosSearch: {{ {opts} }} }} }}"),
        format!("{{ $addFields: {{ {SCORE}: {{ $meta: \"searchScore\" }} }} }}"),
        // The engine's own copy of the score, left in each document.
        "{ $project: { __cosmos_meta__: 0 } }".to_string(),
    ];
    stages.extend(threshold_stage(req, higher));
    Ok(script(pipeline(coll, &stages), higher))
}

/// DocumentDB's `$search` / `vectorSearch` with the request's similarity,
/// else its index's, else cosine; the score computed with it.
fn docdb(
    coll: &str,
    req: &VectorSearch,
    values: &[f64],
    ix: Option<&Searchable>,
) -> Result<VectorSearchScript> {
    if req.k > LIST_MAX {
        return Err(Error::Query(format!(
            "este motor devuelve hasta {LIST_MAX} resultados por búsqueda"
        )));
    }
    let m = req
        .metric
        .clone()
        .or_else(|| ix.and_then(|i| i.metric.clone()))
        .unwrap_or_else(|| metric::COSINE.into());
    let similarity = match m.as_str() {
        metric::COSINE => "cosine",
        metric::L2 => "euclidean",
        metric::IP => "dotProduct",
        other => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {other}"
            )))
        }
    };
    let mut opts = format!(
        "vector: {}, path: {}, similarity: \"{similarity}\", k: {}",
        dbine_driver::vector::text(values.iter().copied()),
        q(&req.column),
        req.k
    );
    if req.k > LIST_DEFAULT && ix.and_then(|i| i.algorithm.as_deref()) == Some("hnsw") {
        opts.push_str(&format!(", efSearch: {}", req.k));
    }
    let higher = m != metric::L2;
    // `$addFields`: DocumentDB 5.0 has no `$set` stage.
    let mut stages = vec![
        format!("{{ $search: {{ vectorSearch: {{ {opts} }} }} }}"),
        format!(
            "{{ $addFields: {{ {SCORE}: {} }} }}",
            score_expr(&req.column, values, &m)?
        ),
    ];
    stages.extend(threshold_stage(req, higher));
    Ok(script(pipeline(coll, &stages), higher))
}

/// The similarity of the field `path` to `values` as an aggregation
/// expression: the inner product, the Euclidean distance, or the cosine
/// similarity (null for a zero vector). Only operators DocumentDB 5.0 has
/// (`$reduce`, `$range`, `$arrayElemAt`, `$let`, `$sqrt`; no `$pow`).
fn score_expr(path: &str, values: &[f64], m: &str) -> Result<String> {
    let n = values.len();
    let at = "{ $arrayElemAt: [\"$$v\", \"$$this\"] }, { $arrayElemAt: [\"$$q\", \"$$this\"] }";
    let sum = |term: &str| {
        format!(
            "{{ $reduce: {{ input: {{ $range: [0, {n}] }}, initialValue: 0, in: {{ $add: [\"$$value\", {term}] }} }} }}"
        )
    };
    let dot = sum(&format!("{{ $multiply: [{at}] }}"));
    let body = match m {
        metric::IP => dot,
        metric::L2 => format!(
            "{{ $sqrt: {} }}",
            sum(&format!(
                "{{ $let: {{ vars: {{ d: {{ $subtract: [{at}] }} }}, in: {{ $multiply: [\"$$d\", \"$$d\"] }} }} }}"
            ))
        ),
        _ => {
            let norm = values.iter().map(|x| x * x).sum::<f64>().sqrt();
            if norm == 0.0 {
                return Err(Error::Query(
                    "el vector de búsqueda es todo ceros: no tiene dirección para la similitud coseno"
                        .into(),
                ));
            }
            format!(
                "{{ $let: {{ vars: {{ dot: {dot}, vv: {{ $reduce: {{ input: \"$$v\", initialValue: 0, in: {{ $add: [\"$$value\", {{ $multiply: [\"$$this\", \"$$this\"] }}] }} }} }} }}, in: {{ $cond: [{{ $eq: [\"$$vv\", 0] }}, null, {{ $divide: [\"$$dot\", {{ $multiply: [{{ $sqrt: \"$$vv\" }}, {norm}] }}] }}] }} }} }}"
            )
        }
    };
    Ok(format!(
        "{{ $let: {{ vars: {{ q: {}, v: {} }}, in: {body} }} }}",
        dbine_driver::vector::text(values.iter().copied()),
        q(&format!("${path}"))
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::VectorIndex;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "vs_items".into(),
        }
    }

    fn req(v: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "emb".into(),
            query: VectorQuery::Dense { values: v.to_vec() },
            k: 5,
            metric: None,
            threshold: None,
            filters: vec![],
            keywords: None,
            fusion: None,
            alpha: None,
            column_type: None,
            index: None,
            columns: vec![],
            column_types: vec![],
            keywords_column: None,
            server_version: None,
        }
    }

    fn only(column: &str, op: FilterOp, values: Vec<Value>) -> Vec<ColumnFilter> {
        vec![ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }]
    }

    fn ix(name: &str, kind: &str, cols: &[&str], m: &str, alg: &str) -> IndexDef {
        IndexDef {
            name: name.into(),
            columns: cols.iter().map(|c| c.to_string()).collect(),
            kind: Some(kind.into()),
            vector: Some(VectorIndex {
                algorithm: Some(alg.into()),
                metric: Some(m.into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// The shell parses the query and finds no write in it (the app runs it
    /// as a read).
    fn reads(text: &str) {
        let st = crate::shell::parse_script(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        for s in st {
            assert_eq!(crate::shell::write_reason(&s.cmd), None, "{text}");
        }
    }

    /// Each test notes its own collection name (the notes are process-wide).
    fn on(name: &str) -> ObjectRef {
        ObjectRef {
            name: name.into(),
            ..target()
        }
    }

    #[test]
    fn atlas_searches_the_fields_index_with_its_score() {
        note(
            "vs_atlas",
            &[ix("vix", SEARCH, &["emb", "cat"], "cosine", "hnsw")],
        );
        let mut r = req(&[1.0, 0.0, 0.5]);
        let s = search(Flavor::Mongo, &on("vs_atlas"), &r).unwrap();
        assert_eq!(
            s.text,
            "db.getCollection(\"vs_atlas\").aggregate([\n  { $vectorSearch: { index: \"vix\", path: \"emb\", queryVector: [1,0,0.5], numCandidates: 100, limit: 5 } },\n  { $addFields: { _score: { $meta: \"vectorSearchScore\" } } }\n])"
        );
        assert_eq!(s.score_column, "_score");
        assert!(s.higher_is_closer);
        r.k = 2000;
        r.threshold = Some(0.9);
        r.filters = only("cat", FilterOp::In, vec![json!("a"), json!("b")]);
        let s = search(Flavor::Mongo, &on("vs_atlas"), &r).unwrap();
        assert_eq!(
            s.text,
            "db.getCollection(\"vs_atlas\").aggregate([\n  { $vectorSearch: { index: \"vix\", path: \"emb\", queryVector: [1,0,0.5], numCandidates: 10000, limit: 2000, filter: { \"cat\": { $in: [\"a\", \"b\"] } } } },\n  { $addFields: { _score: { $meta: \"vectorSearchScore\" } } },\n  { $match: { _score: { $gte: 0.9 } } }\n])"
        );
        r.k = 10_001;
        assert!(search(Flavor::Mongo, &on("vs_atlas"), &r).is_err());
    }

    #[test]
    fn atlas_filters_only_the_indexs_filter_fields_with_comparisons() {
        note(
            "vs_atlas_f",
            &[
                ix("plain", SEARCH, &["emb"], "cosine", "hnsw"),
                ix("by_cat", SEARCH, &["emb", "cat"], "cosine", "hnsw"),
            ],
        );
        let t = on("vs_atlas_f");
        let mut r = req(&[1.0]);
        // The index whose filter fields cover the filter.
        r.filters = only("cat", FilterOp::Eq, vec![json!("b")]);
        let s = search(Flavor::Mongo, &t, &r).unwrap();
        assert!(
            s.text.contains("index: \"by_cat\"") && s.text.contains("filter: { \"cat\": \"b\" }"),
            "{}",
            s.text
        );
        // Without one, or with an operator the pre-filter lacks: refused.
        r.filters = only("year", FilterOp::Gt, vec![json!(2000)]);
        let e = search(Flavor::Mongo, &t, &r).unwrap_err().to_string();
        assert!(e.contains("«year»") && e.contains("«plain»"), "{e}");
        for (op, v) in [
            (FilterOp::Contains, vec![json!("x")]),
            (FilterOp::IsNull, vec![]),
            (FilterOp::Eq, vec![Value::Null]),
            (FilterOp::Sql, vec![]),
        ] {
            r.filters = only("cat", op, v);
            assert!(search(Flavor::Mongo, &t, &r).is_err(), "{op:?}");
        }
    }

    #[test]
    fn atlas_definitions_with_several_vector_fields() {
        let def = json!({ "fields": [
            { "type": "vector", "path": "a", "numDimensions": 3, "similarity": "euclidean" },
            { "type": "vector", "path": "emb", "numDimensions": 3, "similarity": "dotProduct" },
            { "type": "filter", "path": "cat" },
            { "type": "autoEmbed", "path": "text" }
        ]});
        let mut i = ix("multi", SEARCH, &["a", "cat"], "l2", "hnsw");
        i.options.insert("definition".into(), def.to_string());
        let found = searchables(&i);
        assert_eq!(
            found
                .iter()
                .map(|s| (s.path.as_str(), s.metric.as_deref()))
                .collect::<Vec<_>>(),
            [("a", Some("l2")), ("emb", Some("ip"))]
        );
        assert_eq!(found[1].filters, ["cat"]);
        note("vs_multi", &[i]);
        let s = search(Flavor::Mongo, &on("vs_multi"), &req(&[1.0])).unwrap();
        assert!(
            s.text.contains("index: \"multi\", path: \"emb\""),
            "{}",
            s.text
        );
    }

    #[test]
    fn binary_int8_and_bit_fields_get_a_query_of_their_type() {
        note("vs_bits", &[ix("vix", SEARCH, &["emb"], "l2", "hnsw")]);
        crate::vector::note_binary_fields("vs_bits", &[("emb".into(), VectorElement::Bit)]);
        let s = search(Flavor::Mongo, &on("vs_bits"), &req(&[1.0, 0.0, 1.0])).unwrap();
        assert!(s.text.contains("queryVector: BinData(9, \""), "{}", s.text);
    }

    #[test]
    fn an_unknown_index_or_a_knn_one_is_said() {
        let e = search(Flavor::Mongo, &on("vs_never_read"), &req(&[1.0]))
            .unwrap_err()
            .to_string();
        assert!(e.contains("«emb»") && e.contains("«vs_never_read»"), "{e}");
        note("vs_knn", &[ix("old", FTS, &["emb"], "cosine", "hnsw")]);
        let e = search(Flavor::Mongo, &on("vs_knn"), &req(&[1.0]))
            .unwrap_err()
            .to_string();
        assert!(e.contains("knnVector"), "{e}");
        // Read again without it: no longer searched.
        note("vs_knn", &[]);
        assert!(search(Flavor::Mongo, &on("vs_knn"), &req(&[1.0])).is_err());
    }

    #[test]
    fn cosmos_search_reads_the_score_by_the_indexs_similarity() {
        note("vs_cos", &[ix("vix", COSMOS, &["emb"], "cosine", "hnsw")]);
        let mut r = req(&[1.0, 0.0]);
        let s = search(Flavor::Ferret, &on("vs_cos"), &r).unwrap();
        assert_eq!(
            s.text,
            "db.getCollection(\"vs_cos\").aggregate([\n  { $search: { cosmosSearch: { vector: [1,0], path: \"emb\", k: 5 } } },\n  { $addFields: { _score: { $meta: \"searchScore\" } } },\n  { $project: { __cosmos_meta__: 0 } }\n])"
        );
        assert!(s.higher_is_closer);
        // Filters (on indexed fields, which the server checks), a larger
        // candidate list, and the distance of L2.
        note("vs_l2", &[ix("vix", COSMOS, &["emb"], "l2", "diskann")]);
        r.k = 50;
        r.threshold = Some(0.5);
        r.filters = only("cat", FilterOp::StartsWith, vec![json!("a")]);
        let s = search(Flavor::Ferret, &on("vs_l2"), &r).unwrap();
        assert_eq!(
            s.text,
            "db.getCollection(\"vs_l2\").aggregate([\n  { $search: { cosmosSearch: { vector: [1,0], path: \"emb\", k: 50, lSearch: 50, filter: { \"cat\": { $regex: \"^a\", $options: \"i\" } } } } },\n  { $addFields: { _score: { $meta: \"searchScore\" } } },\n  { $project: { __cosmos_meta__: 0 } },\n  { $match: { _score: { $lte: 0.5 } } }\n])"
        );
        assert!(!s.higher_is_closer);
        // vCore through the MongoDB driver: the same query, up to 1,000.
        r.k = 1001;
        assert!(search(Flavor::Mongo, &on("vs_l2"), &r).is_err());
        r.k = 60;
        r.filters.clear();
        r.threshold = None;
        note("vs_hnsw", &[ix("vix", COSMOS, &["emb"], "ip", "hnsw")]);
        let s = search(Flavor::Mongo, &on("vs_hnsw"), &r).unwrap();
        assert!(s.text.contains("k: 60, efSearch: 60 }"), "{}", s.text);
    }

    #[test]
    fn documentdb_names_the_similarity_and_computes_the_score() {
        let mut r = req(&[3.0, 4.0]);
        let s = search(Flavor::DocumentDb, &on("vs_docdb"), &r).unwrap();
        assert_eq!(
            s.text,
            "db.getCollection(\"vs_docdb\").aggregate([\n  { $search: { vectorSearch: { vector: [3,4], path: \"emb\", similarity: \"cosine\", k: 5 } } },\n  { $addFields: { _score: { $let: { vars: { q: [3,4], v: \"$emb\" }, in: { $let: { vars: { dot: { $reduce: { input: { $range: [0, 2] }, initialValue: 0, in: { $add: [\"$$value\", { $multiply: [{ $arrayElemAt: [\"$$v\", \"$$this\"] }, { $arrayElemAt: [\"$$q\", \"$$this\"] }] }] } } }, vv: { $reduce: { input: \"$$v\", initialValue: 0, in: { $add: [\"$$value\", { $multiply: [\"$$this\", \"$$this\"] }] } } } }, in: { $cond: [{ $eq: [\"$$vv\", 0] }, null, { $divide: [\"$$dot\", { $multiply: [{ $sqrt: \"$$vv\" }, 5] }] }] } } } } } } }\n])"
        );
        assert!(s.higher_is_closer);
        // The index's similarity when the request has none; its efSearch.
        note("vs_docdb", &[ix("vix", DOCDB, &["emb"], "l2", "hnsw")]);
        r.k = 41;
        r.threshold = Some(0.2);
        let s = search(Flavor::DocumentDb, &on("vs_docdb"), &r).unwrap();
        assert!(
            s.text
                .contains("similarity: \"euclidean\", k: 41, efSearch: 41 }")
                && s.text.contains("{ $sqrt: { $reduce:")
                && s.text
                    .ends_with("{ $match: { _score: { $lte: 0.2 } } }\n])"),
            "{}",
            s.text
        );
        assert!(!s.higher_is_closer);
        r.metric = Some("ip".into());
        let s = search(Flavor::DocumentDb, &on("vs_docdb"), &r).unwrap();
        assert!(s.text.contains("\"dotProduct\"") && s.higher_is_closer);
        // No filters here, and no zero vector for cosine.
        r.metric = None;
        r.filters = only("cat", FilterOp::Eq, vec![json!("a")]);
        assert!(search(Flavor::DocumentDb, &on("vs_docdb"), &r).is_err());
        let mut z = req(&[0.0, 0.0]);
        z.metric = Some("cosine".into());
        assert!(search(Flavor::DocumentDb, &on("vs_docdb"), &z).is_err());
    }

    #[test]
    fn every_query_parses_as_a_read() {
        note(
            "vs_reads",
            &[ix("vix", SEARCH, &["emb", "cat"], "cosine", "hnsw")],
        );
        note("vs_reads_c", &[ix("vix", COSMOS, &["emb"], "l2", "hnsw")]);
        let mut r = req(&[1.0, 0.0, 0.5]);
        r.threshold = Some(0.5);
        r.filters = only("cat", FilterOp::Eq, vec![json!("b")]);
        reads(&search(Flavor::Mongo, &on("vs_reads"), &r).unwrap().text);
        r.filters = only("cat", FilterOp::Contains, vec![json!("b")]);
        reads(&search(Flavor::Ferret, &on("vs_reads_c"), &r).unwrap().text);
        r.filters.clear();
        for m in ["cosine", "l2", "ip"] {
            r.metric = Some(m.into());
            reads(
                &search(Flavor::DocumentDb, &on("vs_reads_d"), &r)
                    .unwrap()
                    .text,
            );
        }
    }

    #[test]
    fn the_columns_type_says_the_query_vectors_form() {
        note("vs_i8", &[ix("vix", SEARCH, &["emb"], "cosine", "hnsw")]);
        let mut r = req(&[1.0, -2.0, 3.0]);
        let s = search(Flavor::Mongo, &on("vs_i8"), &r).unwrap();
        assert!(s.text.contains("queryVector: [1,-2,3]"), "{}", s.text);
        r.column_type = Some(dbine_driver::VectorMeta::dense(Some(3), VectorElement::I8));
        let s = search(Flavor::Mongo, &on("vs_i8"), &r).unwrap();
        assert!(s.text.contains("queryVector: BinData(9, \""), "{}", s.text);
        reads(&s.text);
    }

    #[test]
    fn what_none_of_them_take_is_refused() {
        for f in [Flavor::Mongo, Flavor::Ferret, Flavor::DocumentDb] {
            let mut r = req(&[1.0]);
            r.query = VectorQuery::Text { text: "x".into() };
            assert!(search(f, &target(), &r).is_err());
            let mut r = req(&[1.0]);
            r.keywords = Some("red".into());
            assert!(search(f, &target(), &r).is_err());
        }
        let mut r = req(&[1.0]);
        r.metric = Some("cosine".into());
        assert!(search(Flavor::Mongo, &target(), &r).is_err());
    }

    use serde_json::json;
}
