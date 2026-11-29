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
//! a `cosmosSearch` score reads. Both come from the vector indexes the
//! sessions read last ([`note`]), by collection name: a result with a
//! vector field, the schema of the collections and the describe of one note
//! them, and the one the request names (`index`, the app's describe) is
//! preferred among them. With none noted, the request's index is searched
//! as the server's kind (Atlas on MongoDB, unless its algorithm is vCore's
//! `ivf` / `diskann` or DocumentDB's `ivfflat`).
//!
//! # Hybrid search (MongoDB 8.0+ with Atlas Search / mongot)
//!
//! Keywords search the request's text field (`keywords_column`) with
//! `$search`'s `text` operator over an Atlas Search (`search`) index that
//! indexes it as a string (by its mapping, or a dynamic one; noted with the
//! vector ones, [`note_text`]), next to the `$vectorSearch`:
//!
//! - [`Fusion::Rrf`]: `$rankFusion` (MongoDB 8.0+; introduced in 8.1 and
//!   backported to 8.0) of the two pipelines;
//! - [`Fusion::Weighted`]: `$scoreFusion` (MongoDB 8.3+), the scores
//!   normalized with `minMaxScaler` and weighted `alpha` (vector) and
//!   `1 - alpha` (keywords).
//!
//! Either fusion's `{ $meta: "score" }` is the score (higher is closer).
//! Each pipeline returns `k`; the grid's filters are the `$vectorSearch`'s
//! pre-filter (the index's filter fields) and a `$match` after `$search`.
//! The request's `server_version` refuses an older server with the version
//! needed (unknown: the query is written). No threshold: the fused score
//! isn't a similarity. FerretDB, vCore (`cosmosSearch`) and DocumentDB have
//! no fusion stage: refused with the reason.

use crate::ddl::q;
use crate::vector::{COSMOS, DOCDB, FTS, SEARCH};
use crate::Flavor;
use dbine_driver::vector::metric;
use dbine_driver::{
    ColumnFilter, Error, FilterOp, Fusion, IndexDef, ObjectRef, Result, VectorElement, VectorQuery,
    VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use mongodb::bson::Document;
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
            fusions: vec![Fusion::Rrf, Fusion::Weighted],
            keyword_field: true,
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

/// The request's own index (`index`, the app's describe) as a vector
/// field to search, for a collection with none noted: of the server's kind
/// (see the module). Its filter fields aren't known: the request's are
/// taken, and the server refuses one the index doesn't filter by.
fn from_request(flavor: Flavor, req: &VectorSearch) -> Option<Searchable> {
    let i = req.index.as_ref()?;
    let name = i.name.clone().filter(|n| !n.trim().is_empty())?;
    let algorithm = i.algorithm.as_deref().map(str::to_ascii_lowercase);
    let kind = match flavor {
        Flavor::DocumentDb => DOCDB,
        Flavor::Ferret => COSMOS,
        Flavor::Mongo => match algorithm.as_deref() {
            Some("ivf" | "diskann") => COSMOS,
            Some("ivfflat") => DOCDB,
            _ => SEARCH,
        },
    };
    Some(Searchable {
        name,
        kind,
        path: req.column.clone(),
        metric: i.metric.as_deref().map(crate::vector::std_metric),
        algorithm,
        filters: req.filters.iter().map(|f| f.column.clone()).collect(),
    })
}

// ---------------------------------------------------------------- text indexes

/// An Atlas Search (`search`) index's text fields, which `$search`'s `text`
/// operator searches: the fields its mapping declares `string`, and every
/// string field under a dynamic mapping.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TextIndex {
    name: String,
    /// The paths whose documents are mapped dynamically (`""`: the root).
    dynamic: Vec<String>,
    /// The fields mapped as `string`.
    fields: Vec<String>,
}

impl TextIndex {
    fn covers(&self, path: &str) -> bool {
        self.fields.iter().any(|f| f == path)
            || self.dynamic.iter().any(|p| {
                p.is_empty()
                    || path
                        .strip_prefix(p.as_str())
                        .is_some_and(|rest| rest.starts_with('.'))
            })
    }
}

/// A `$listSearchIndexes` entry's text fields; `None` for an index that
/// isn't an Atlas Search one (a `vectorSearch` index).
fn text_index(spec: &Document) -> Option<TextIndex> {
    if crate::vector::search_type(spec) != FTS {
        return None;
    }
    fn walk(mapping: &Value, prefix: &str, ix: &mut TextIndex) {
        // `dynamic: true`, or `{ typeSet: … }` (its types: the server
        // says when a string isn't among them).
        if matches!(mapping["dynamic"], Value::Bool(true) | Value::Object(_)) {
            ix.dynamic.push(prefix.to_string());
        }
        for (k, spec) in mapping["fields"].as_object().into_iter().flatten() {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            // A field maps to one type or a list of them.
            let specs: Vec<&Value> = match spec {
                Value::Array(a) => a.iter().collect(),
                other => vec![other],
            };
            for s in specs {
                match s["type"].as_str() {
                    Some("string") => ix.fields.push(path.clone()),
                    Some("document") => walk(s, &path, ix),
                    _ => {}
                }
            }
        }
    }
    let mut ix = TextIndex {
        name: spec.get_str("name").ok()?.to_string(),
        dynamic: Vec::new(),
        fields: Vec::new(),
    };
    walk(
        &crate::vector::definition_of(spec)?["mappings"],
        "",
        &mut ix,
    );
    Some(ix)
}

type TextNotes = HashMap<String, (Instant, Vec<TextIndex>)>;

fn text_notes() -> &'static Mutex<TextNotes> {
    static NOTES: OnceLock<Mutex<TextNotes>> = OnceLock::new();
    NOTES.get_or_init(Default::default)
}

/// Notes the Atlas Search indexes a session read for `coll`
/// (`$listSearchIndexes`, all of them), for the hybrid search's `$search`;
/// like [`note`], the last read wins.
pub(crate) fn note_text(coll: &str, search: &[Document]) {
    let found: Vec<TextIndex> = search.iter().filter_map(text_index).collect();
    if let Ok(mut m) = text_notes().lock() {
        m.retain(|_, (at, _)| at.elapsed() < NOTE_TTL);
        m.insert(coll.to_string(), (Instant::now(), found));
    }
}

/// `coll`'s noted Atlas Search indexes; `None` when none were read.
fn noted_text(coll: &str) -> Option<Vec<TextIndex>> {
    text_notes().lock().ok().and_then(|m| {
        m.get(coll)
            .filter(|(at, _)| at.elapsed() < NOTE_TTL)
            .map(|(_, f)| f.clone())
    })
}

/// The server's version from the request (`MongoDB 8.2.1` → `(8, 2)`);
/// `None` when it doesn't say or can't be read.
fn version(req: &VectorSearch) -> Option<(u32, u32)> {
    let text = req.server_version.as_deref()?;
    // FerretDB and DocumentDB say "compatible con MongoDB x.y": that one.
    let text = text.rsplit("MongoDB").next().unwrap_or(text);
    let token = text
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some((major, minor))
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
    // The noted indexes; with none read, the request's own.
    let indexes = noted(&target.name).or_else(|| from_request(flavor, req).map(|s| vec![s]));
    let mut on_path: Vec<&Searchable> = indexes
        .iter()
        .flatten()
        .filter(|s| s.path == req.column)
        .collect();
    // The index the request names first (a stable sort keeps the rest).
    if let Some(name) = req.index.as_ref().and_then(|i| i.name.as_deref()) {
        on_path.sort_by_key(|s| s.name != name);
    }
    if flavor == Flavor::DocumentDb {
        let ix = on_path.iter().find(|s| s.kind == DOCDB).copied();
        return docdb(&coll, req, values, ix);
    }
    let pick = |kind: &'static str| on_path.iter().filter(move |s| s.kind == kind).copied();
    let hybrid_on = |what: &str| {
        Error::Unsupported(format!(
            "la búsqueda híbrida de DBine en MongoDB combina $vectorSearch con Atlas Search ($rankFusion): este servidor busca vectores con {what}"
        ))
    };
    if let Some(ix) = pick(COSMOS).next() {
        if req.keywords().is_some() {
            return Err(hybrid_on("cosmosSearch (Azure DocumentDB / vCore)"));
        }
        return cosmos(&coll, req, values, ix);
    }
    if pick(SEARCH).next().is_some() {
        return atlas(&coll, &target.name, req, values, pick(SEARCH).collect());
    }
    if let Some(ix) = pick(DOCDB).next() {
        if req.keywords().is_some() {
            return Err(hybrid_on("el vectorSearch de Amazon DocumentDB"));
        }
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
    // What a hybrid search needs before the indexes: the server, the text
    // field and no threshold.
    let hybrid = match req.keywords() {
        None => None,
        Some(words) => Some((words, hybrid_column(req)?)),
    };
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
    let vector = format!(
        "{{ $vectorSearch: {{ index: {}, path: {}, queryVector: {query}, numCandidates: {candidates}, limit: {}{filter} }} }}",
        q(&ix.name),
        q(&req.column),
        req.k
    );
    if let Some((words, column)) = hybrid {
        return fused(coll, name, req, vector, words, column);
    }
    let mut stages = vec![
        vector,
        format!("{{ $addFields: {{ {SCORE}: {{ $meta: \"vectorSearchScore\" }} }} }}"),
    ];
    stages.extend(threshold_stage(req, true));
    Ok(script(pipeline(coll, &stages), true))
}

/// `$rankFusion` / `$scoreFusion`'s minimum server version.
const RANK_FUSION: (u32, u32) = (8, 0);
const SCORE_FUSION: (u32, u32) = (8, 3);

/// The checks of a hybrid search that come before its indexes: a server
/// with the fusion stage (when the request says which), no threshold, and
/// the text field the keywords search, which it returns.
fn hybrid_column(req: &VectorSearch) -> Result<&str> {
    let (needed, stage) = match req.fusion.unwrap_or(Fusion::Rrf) {
        Fusion::Rrf => (RANK_FUSION, "la búsqueda híbrida ($rankFusion)"),
        Fusion::Weighted => (
            SCORE_FUSION,
            "la combinación ponderada por puntaje ($scoreFusion)",
        ),
    };
    if let Some(v) = version(req).filter(|v| *v < needed) {
        let rrf = if needed == SCORE_FUSION && v >= RANK_FUSION {
            ": esta versión combina por posición (RRF)"
        } else {
            ""
        };
        return Err(Error::Unsupported(format!(
            "{stage} necesita MongoDB {}.{} o posterior; este servidor es {}.{}{rrf}",
            needed.0, needed.1, v.0, v.1
        )));
    }
    if req.threshold.is_some() {
        return Err(Error::Unsupported(
            "la búsqueda híbrida no aplica un umbral: su puntaje combina las dos búsquedas y no es una similitud"
                .into(),
        ));
    }
    req.keywords_column
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            Error::Query(
                "elegí el campo de texto donde buscar las palabras clave (uno de un índice de Atlas Search)"
                    .into(),
            )
        })
}

/// The hybrid search: the `$vectorSearch` and a `$search` of `words` over
/// `column`, fused (see the module).
fn fused(
    coll: &str,
    name: &str,
    req: &VectorSearch,
    vector: String,
    words: &str,
    column: &str,
) -> Result<VectorSearchScript> {
    let text = noted_text(name).ok_or_else(|| {
        Error::Query(format!(
            "DBine no conoce los índices de Atlas Search de «{name}»: abrí la colección para que lea sus índices y volvé a buscar"
        ))
    })?;
    let ix = text.iter().find(|ix| ix.covers(column)).ok_or_else(|| {
        let known = if text.is_empty() {
            String::new()
        } else {
            format!(
                " (sus índices: {})",
                text.iter()
                    .map(|i| format!("«{}»", i.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        Error::Unsupported(format!(
            "ningún índice de Atlas Search de «{name}» indexa «{column}» como texto{known}: creá uno de tipo search que lo mapee como string (o con mapeo dinámico) para buscar palabras clave"
        ))
    })?;
    let mut keywords = vec![format!(
        "{{ $search: {{ index: {}, text: {{ query: {}, path: {} }} }} }}",
        q(&ix.name),
        q(words),
        q(column)
    )];
    if !req.filters.is_empty() {
        keywords.push(format!(
            "{{ $match: {} }}",
            crate::ddl::filter_doc(&req.filters)?
        ));
    }
    keywords.push(format!("{{ $limit: {} }}", req.k));
    let pipelines = format!(
        "pipelines: {{\n    vector: [{vector}],\n    keywords: [{}]\n  }}",
        keywords.join(", ")
    );
    let fusion = match req.fusion.unwrap_or(Fusion::Rrf) {
        Fusion::Rrf => format!("{{ $rankFusion: {{ input: {{ {pipelines} }} }} }}"),
        Fusion::Weighted => {
            let w = |x: f64| ((x * 1e6).round() / 1e6).to_string();
            let a = req.alpha.unwrap_or(0.5);
            format!(
                "{{ $scoreFusion: {{ input: {{ {pipelines}, normalization: \"minMaxScaler\" }}, combination: {{ weights: {{ vector: {}, keywords: {} }} }} }} }}",
                w(a),
                w(1.0 - a)
            )
        }
    };
    let stages = [
        fusion,
        format!("{{ $limit: {} }}", req.k),
        format!("{{ $addFields: {{ {SCORE}: {{ $meta: \"score\" }} }} }}"),
    ];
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

    // ------------------------------------------------------------ hybrid

    /// An Atlas Search index entry as `$listSearchIndexes` returns it.
    fn fts(name: &str, mappings: Value) -> Document {
        let def = mongodb::bson::to_document(&json!({ "mappings": mappings })).unwrap();
        mongodb::bson::doc! { "name": name, "type": "search", "status": "READY", "latestDefinition": def }
    }

    /// A collection with a `vectorSearch` index on `emb` (filter `cat`) and
    /// an Atlas Search index `text` mapping `desc` as a string.
    fn hybrid_on(coll: &str) -> ObjectRef {
        note(
            coll,
            &[ix("vix", SEARCH, &["emb", "cat"], "cosine", "hnsw")],
        );
        note_text(
            coll,
            &[fts(
                "text",
                json!({ "dynamic": false, "fields": { "desc": { "type": "string" } } }),
            )],
        );
        on(coll)
    }

    fn keywords(words: &str, column: &str) -> VectorSearch {
        let mut r = req(&[1.0, 0.0]);
        r.keywords = Some(words.into());
        r.keywords_column = Some(column.into());
        r
    }

    #[test]
    fn the_text_fields_of_an_atlas_search_mapping() {
        let ix = text_index(&fts(
            "t",
            json!({ "dynamic": false, "fields": {
                "title": [{ "type": "token" }, { "type": "string" }],
                "code": { "type": "token" },
                "info": { "type": "document", "fields": { "notes": { "type": "string" } } },
                "extra": { "type": "document", "dynamic": true },
                "kids": { "type": "embeddedDocuments", "dynamic": true }
            }}),
        ))
        .unwrap();
        for (path, covered) in [
            ("title", true),
            ("code", false),
            ("info.notes", true),
            ("info", false),
            ("extra.anything", true),
            ("extras", false),
            ("kids.name", false),
        ] {
            assert_eq!(ix.covers(path), covered, "{path}");
        }
        let dynamic = text_index(&fts("d", json!({ "dynamic": true }))).unwrap();
        assert!(dynamic.covers("whatever.nested"));
        let typed = text_index(&fts("d", json!({ "dynamic": { "typeSet": "s" } }))).unwrap();
        assert!(typed.covers("desc"));
        // A vectorSearch index isn't a text one.
        let vs = mongodb::bson::doc! { "name": "v", "type": "vectorSearch", "latestDefinition": { "fields": [] } };
        assert_eq!(text_index(&vs), None);
    }

    #[test]
    fn rrf_fuses_the_vector_search_with_atlas_search() {
        let t = hybrid_on("vs_h_rrf");
        let mut r = keywords("red shoes", "desc");
        let s = search(Flavor::Mongo, &t, &r).unwrap();
        assert_eq!(
            s.text,
            "db.getCollection(\"vs_h_rrf\").aggregate([\n  { $rankFusion: { input: { pipelines: {\n    vector: [{ $vectorSearch: { index: \"vix\", path: \"emb\", queryVector: [1,0], numCandidates: 100, limit: 5 } }],\n    keywords: [{ $search: { index: \"text\", text: { query: \"red shoes\", path: \"desc\" } } }, { $limit: 5 }]\n  } } } },\n  { $limit: 5 },\n  { $addFields: { _score: { $meta: \"score\" } } }\n])"
        );
        assert_eq!(s.score_column, "_score");
        assert!(s.higher_is_closer);
        reads(&s.text);
        // The filters: the vector side's pre-filter, a $match on the
        // keywords side.
        r.filters = only("cat", FilterOp::Eq, vec![json!("b")]);
        let s = search(Flavor::Mongo, &t, &r).unwrap();
        assert!(
            s.text
                .contains("limit: 5, filter: { \"cat\": \"b\" } } }],")
                && s.text.contains(
                    "path: \"desc\" } } }, { $match: { \"cat\": \"b\" } }, { $limit: 5 }]"
                ),
            "{}",
            s.text
        );
        reads(&s.text);
    }

    #[test]
    fn weighted_is_score_fusion_with_alpha() {
        let t = hybrid_on("vs_h_w");
        let mut r = keywords("red", "desc");
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(0.7);
        let s = search(Flavor::Mongo, &t, &r).unwrap();
        assert_eq!(
            s.text,
            "db.getCollection(\"vs_h_w\").aggregate([\n  { $scoreFusion: { input: { pipelines: {\n    vector: [{ $vectorSearch: { index: \"vix\", path: \"emb\", queryVector: [1,0], numCandidates: 100, limit: 5 } }],\n    keywords: [{ $search: { index: \"text\", text: { query: \"red\", path: \"desc\" } } }, { $limit: 5 }]\n  }, normalization: \"minMaxScaler\" }, combination: { weights: { vector: 0.7, keywords: 0.3 } } } },\n  { $limit: 5 },\n  { $addFields: { _score: { $meta: \"score\" } } }\n])"
        );
        reads(&s.text);
        r.alpha = None;
        let s = search(Flavor::Mongo, &t, &r).unwrap();
        assert!(
            s.text.contains("weights: { vector: 0.5, keywords: 0.5 }"),
            "{}",
            s.text
        );
    }

    #[test]
    fn the_servers_version_says_which_fusion_it_has() {
        let t = hybrid_on("vs_h_ver");
        let mut r = keywords("red", "desc");
        for (v, rrf, weighted) in [
            (None, true, true),
            (Some("MongoDB 7.0.14"), false, false),
            (Some("MongoDB 8.0.4"), true, false),
            (Some("MongoDB 8.2.1"), true, false),
            (Some("MongoDB 8.3.0"), true, true),
            (Some("MongoDB 9.0.0-rc1"), true, true),
            (Some("algo sin versión"), true, true),
        ] {
            r.server_version = v.map(str::to_string);
            r.fusion = Some(Fusion::Rrf);
            assert_eq!(search(Flavor::Mongo, &t, &r).is_ok(), rrf, "{v:?}");
            r.fusion = Some(Fusion::Weighted);
            assert_eq!(search(Flavor::Mongo, &t, &r).is_ok(), weighted, "{v:?}");
        }
        r.server_version = Some("MongoDB 7.0.14".into());
        r.fusion = None;
        let e = search(Flavor::Mongo, &t, &r).unwrap_err().to_string();
        assert!(
            e.contains("MongoDB 8.0 o posterior") && e.contains("7.0"),
            "{e}"
        );
        r.server_version = Some("MongoDB 8.2.1".into());
        r.fusion = Some(Fusion::Weighted);
        let e = search(Flavor::Mongo, &t, &r).unwrap_err().to_string();
        assert!(
            e.contains("MongoDB 8.3 o posterior") && e.contains("RRF"),
            "{e}"
        );
        // A plain vector search doesn't depend on it.
        let mut plain = req(&[1.0, 0.0]);
        plain.server_version = Some("MongoDB 7.0.14".into());
        assert!(search(Flavor::Mongo, &t, &plain).is_ok());
    }

    #[test]
    fn what_a_hybrid_search_lacks_is_said() {
        let t = hybrid_on("vs_h_lack");
        // No text field chosen.
        let mut r = keywords("red", " ");
        let e = search(Flavor::Mongo, &t, &r).unwrap_err().to_string();
        assert!(e.contains("campo de texto"), "{e}");
        // A field no Atlas Search index maps as text: its indexes are named.
        r.keywords_column = Some("title".into());
        let e = search(Flavor::Mongo, &t, &r).unwrap_err().to_string();
        assert!(e.contains("«title»") && e.contains("«text»"), "{e}");
        // No threshold on the fused score.
        let mut r = keywords("red", "desc");
        r.threshold = Some(0.5);
        assert!(search(Flavor::Mongo, &t, &r).is_err());
        // Atlas Search indexes never read for the collection.
        note(
            "vs_h_unread",
            &[ix("vix", SEARCH, &["emb"], "cosine", "hnsw")],
        );
        let e = search(Flavor::Mongo, &on("vs_h_unread"), &keywords("red", "desc"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("abrí la colección"), "{e}");
        // vCore / FerretDB's cosmosSearch, DocumentDB: no fusion stage.
        note("vs_h_cos", &[ix("vix", COSMOS, &["emb"], "cosine", "hnsw")]);
        let e = search(Flavor::Mongo, &on("vs_h_cos"), &keywords("red", "desc"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("cosmosSearch"), "{e}");
        note("vs_h_doc", &[ix("vix", DOCDB, &["emb"], "cosine", "hnsw")]);
        let e = search(Flavor::Mongo, &on("vs_h_doc"), &keywords("red", "desc"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("DocumentDB"), "{e}");
        for f in [Flavor::Ferret, Flavor::DocumentDb] {
            assert!(search(f, &on("vs_h_cos"), &keywords("red", "desc")).is_err());
        }
    }

    #[test]
    fn the_requests_index_is_preferred_and_stands_in_for_unread_ones() {
        note(
            "vs_pref",
            &[
                ix("first", SEARCH, &["emb"], "cosine", "hnsw"),
                ix("second", SEARCH, &["emb"], "cosine", "hnsw"),
            ],
        );
        let mut r = req(&[1.0]);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("second".into()),
            metric: Some("cosine".into()),
            algorithm: Some("hnsw".into()),
        });
        let s = search(Flavor::Mongo, &on("vs_pref"), &r).unwrap();
        assert!(s.text.contains("index: \"second\""), "{}", s.text);
        // Never read: the request's index, as the server's kind.
        let s = search(Flavor::Mongo, &on("vs_pref_unread"), &r).unwrap();
        assert!(
            s.text.contains("$vectorSearch: { index: \"second\""),
            "{}",
            s.text
        );
        r.index.as_mut().unwrap().algorithm = Some("diskann".into());
        r.index.as_mut().unwrap().metric = Some("l2".into());
        let s = search(Flavor::Mongo, &on("vs_pref_unread"), &r).unwrap();
        assert!(s.text.contains("cosmosSearch") && !s.higher_is_closer);
        let s = search(Flavor::Ferret, &on("vs_pref_unread"), &r).unwrap();
        assert!(s.text.contains("cosmosSearch"), "{}", s.text);
        r.index.as_mut().unwrap().algorithm = Some("ivfflat".into());
        let s = search(Flavor::Mongo, &on("vs_pref_unread"), &r).unwrap();
        assert!(s.text.contains("vectorSearch: { vector:") && s.text.contains("euclidean"));
    }

    use serde_json::json;
}
