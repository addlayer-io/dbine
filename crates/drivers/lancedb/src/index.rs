//! A table's indexes as LanceDB describes them, and as the console builds
//! them: `CREATE INDEX name ON table (column) USING <type> WITH (…)`.
//!
//! The types are LanceDB's (`IVF_PQ`, `IVF_HNSW_SQ`, `BTREE`, `BITMAP`,
//! `LABEL_LIST`, `FTS`…); the parameters are its builders' (`metric`,
//! `num_partitions`, `num_sub_vectors`, `num_bits`, `m`, `ef_construction`,
//! `sample_rate`, `max_iterations`, `target_partition_size`; for FTS
//! `with_position`, `base_tokenizer`, `language`, `lower_case`, `stem`,
//! `remove_stop_words`, `ascii_folding`, `max_token_length`,
//! `ngram_min_length`, `ngram_max_length`, `prefix_only`).

use dbine_driver::{vector, Error, IndexDef, Result, VectorIndex};
use lancedb::index::scalar::{
    BTreeIndexBuilder, BitmapIndexBuilder, BloomFilterIndexBuilder, FmIndexBuilder,
    FtsIndexBuilder, LabelListIndexBuilder, NGramIndexBuilder, ZoneMapIndexBuilder,
};
use lancedb::index::vector::{
    IvfFlatIndexBuilder, IvfHnswFlatIndexBuilder, IvfHnswPqIndexBuilder, IvfHnswSqIndexBuilder,
    IvfPqIndexBuilder, IvfRqIndexBuilder, IvfSqIndexBuilder,
};
use lancedb::index::{Index, IndexType};
use lancedb::DistanceType;
use std::collections::BTreeMap;

/// The vector index types, as `USING` names them.
pub const VECTOR_TYPES: &[&str] = &[
    "IVF_HNSW_SQ",
    "IVF_PQ",
    "IVF_HNSW_PQ",
    "IVF_HNSW_FLAT",
    "IVF_FLAT",
    "IVF_SQ",
    "IVF_RQ",
];

/// The other index types.
pub const SCALAR_TYPES: &[&str] = &[
    "BTREE",
    "BITMAP",
    "LABEL_LIST",
    "FTS",
    "NGRAM",
    "ZONEMAP",
    "BLOOM_FILTER",
    "FM",
];

/// One index of a table, as read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub kind: String,
    /// Its parameters as `WITH` writes them (metric, partitions, HNSW…).
    pub params: BTreeMap<String, String>,
    pub indexed_rows: Option<u64>,
    pub unindexed_rows: Option<u64>,
    /// Its files' bytes, where the manifest records them (a local table).
    pub size_bytes: Option<u64>,
    /// The pieces it's in: the first build and each update that added rows
    /// (`OPTIMIZE … INDEX` merges them).
    pub segments: Option<u64>,
}

impl IndexInfo {
    pub fn is_vector(&self) -> bool {
        VECTOR_TYPES.contains(&self.kind.as_str())
    }

    /// As the contract's index: a vector one carries its algorithm, metric
    /// and build parameters.
    pub fn def(&self) -> IndexDef {
        let mut options = BTreeMap::new();
        let vector = if self.is_vector() {
            let mut params = self.params.clone();
            let metric = params.remove("metric").map(|m| std_metric(&m));
            Some(VectorIndex {
                algorithm: Some(self.kind.to_ascii_lowercase()),
                metric,
                params: params
                    .into_iter()
                    .map(|(k, v)| {
                        let k = match k.as_str() {
                            "num_partitions" => vector::param::LISTS.to_string(),
                            _ => k,
                        };
                        (k, v)
                    })
                    .collect(),
            })
        } else {
            options = self.params.clone();
            None
        };
        IndexDef {
            name: self.name.clone(),
            columns: self.columns.clone(),
            unique: false,
            kind: Some(self.kind.to_ascii_lowercase()),
            filter: None,
            include: Vec::new(),
            options,
            vector,
        }
    }
}

/// LanceDB's metric as the standard name (`dot` is the inner product).
pub fn std_metric(m: &str) -> String {
    match m.to_ascii_lowercase().as_str() {
        "l2" | "euclidean" => vector::metric::L2.into(),
        "cosine" => vector::metric::COSINE.into(),
        "dot" => vector::metric::IP.into(),
        "hamming" => vector::metric::HAMMING.into(),
        other => other.into(),
    }
}

/// The standard metric name as LanceDB's.
pub fn lance_metric(m: &str) -> Result<&'static str> {
    Ok(match m.trim().to_ascii_lowercase().as_str() {
        "l2" | "euclidean" | "" => "l2",
        "cosine" => "cosine",
        "ip" | "dot" => "dot",
        "hamming" => "hamming",
        other => {
            return Err(Error::Query(format!(
                "LanceDB no tiene la distancia «{other}»: l2, cosine, dot o hamming"
            )))
        }
    })
}

fn distance_type(m: &str) -> Result<DistanceType> {
    Ok(match lance_metric(m)? {
        "cosine" => DistanceType::Cosine,
        "dot" => DistanceType::Dot,
        "hamming" => DistanceType::Hamming,
        _ => DistanceType::L2,
    })
}

/// The `WITH (…)` parameters of a read index from LanceDB's details: the
/// manifest's JSON of a vector index (metric, target partition size, HNSW,
/// quantization) or of a full-text index (its tokenizer settings).
pub fn params_from_details(kind: &str, details: &serde_json::Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let text = |v: &serde_json::Value| -> Option<String> {
        match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            serde_json::Value::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    };
    // Zero (or empty) is "unset" in the manifest's protobuf.
    let set = |v: &serde_json::Value| text(v).filter(|s| !s.is_empty() && s != "0");
    let Some(obj) = details.as_object() else {
        return out;
    };
    if VECTOR_TYPES.contains(&kind) {
        if let Some(m) = obj
            .get("metric_type")
            .or_else(|| obj.get("metricType"))
            .and_then(text)
        {
            out.insert("metric".into(), m.to_ascii_lowercase());
        }
        if let Some(v) = obj
            .get("target_partition_size")
            .or_else(|| obj.get("targetPartitionSize"))
            .and_then(set)
        {
            out.insert("target_partition_size".into(), v);
        }
        if let Some(h) = obj
            .get("hnsw")
            .or_else(|| obj.get("hnsw_index_config"))
            .or_else(|| obj.get("hnswIndexConfig"))
        {
            if let Some(v) = h
                .get("max_connections")
                .or_else(|| h.get("maxConnections"))
                .and_then(set)
            {
                out.insert(vector::param::M.into(), v);
            }
            if let Some(v) = h
                .get("construction_ef")
                .or_else(|| h.get("constructionEf"))
                .and_then(set)
            {
                out.insert(vector::param::EF_CONSTRUCTION.into(), v);
            }
        }
        // The build's sampling, when it isn't LanceDB's default.
        if let Some(h) = obj.get("runtime_hints") {
            for (hint, key, default) in [
                ("lance.ivf.sample_rate", "sample_rate", "256"),
                ("lance.ivf.max_iters", "max_iterations", "50"),
            ] {
                if let Some(v) = h.get(hint).and_then(set).filter(|v| v != default) {
                    out.insert(key.into(), v);
                }
            }
        }
        // Only what the type's builder takes: SQ's bits are fixed.
        let takes: &[(&str, &str)] = match kind {
            "IVF_PQ" | "IVF_HNSW_PQ" => &[
                ("num_bits", "numBits"),
                ("num_sub_vectors", "numSubVectors"),
            ],
            "IVF_RQ" => &[("num_bits", "numBits")],
            _ => &[],
        };
        for q in ["compression", "pq", "sq", "rq"] {
            if let Some(c) = obj.get(q) {
                for &(k, alt) in takes {
                    if let Some(v) = c.get(k).or_else(|| c.get(alt)).and_then(set) {
                        out.insert(k.into(), v);
                    }
                }
            }
        }
    } else if kind == "FTS" {
        for k in FTS_PARAMS {
            if let Some(v) = obj.get(*k).and_then(text) {
                out.insert(k.to_string(), v);
            }
        }
    }
    out
}

const FTS_PARAMS: &[&str] = &[
    "base_tokenizer",
    "language",
    "with_position",
    "max_token_length",
    "lower_case",
    "stem",
    "remove_stop_words",
    "ascii_folding",
    "ngram_min_length",
    "ngram_max_length",
    "prefix_only",
];

fn parse_num<T: std::str::FromStr>(k: &str, v: &str) -> Result<T> {
    v.trim()
        .parse()
        .map_err(|_| Error::Query(format!("{k} tiene que ser un número, no «{v}»")))
}

fn parse_bool(k: &str, v: &str) -> Result<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(Error::Query(format!("{k} es true o false, no «{v}»"))),
    }
}

/// The index a `CREATE INDEX … USING kind WITH (params)` builds. No type:
/// LanceDB picks one for the column's type (`Index::Auto`).
pub fn builder(kind: Option<&str>, params: &[(String, String)]) -> Result<Index> {
    let kind = kind.map(|k| k.trim().to_ascii_uppercase());
    let get = |k: &str| {
        params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    };
    let allowed = |names: &[&str]| -> Result<()> {
        for (k, _) in params {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(k)) {
                return Err(Error::Query(format!(
                    "{} no lleva el parámetro «{k}»{}",
                    kind.as_deref().unwrap_or("Este índice"),
                    if names.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", names.join(", "))
                    }
                )));
            }
        }
        Ok(())
    };
    const IVF: &[&str] = &[
        "metric",
        "distance_type",
        "num_partitions",
        "lists",
        "sample_rate",
        "max_iterations",
        "target_partition_size",
    ];
    const PQ: &[&str] = &["num_sub_vectors", "num_bits"];
    const HNSW: &[&str] = &["m", "ef_construction"];
    fn with(extra: &[&[&'static str]]) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = IVF.to_vec();
        for e in extra {
            v.extend_from_slice(e);
        }
        v
    }
    let metric = || distance_type(get("metric").or(get("distance_type")).unwrap_or("l2"));
    macro_rules! ivf {
        ($b:expr) => {{
            let mut b = $b.distance_type(metric()?);
            if let Some(v) = get("num_partitions").or(get("lists")) {
                b = b.num_partitions(parse_num("num_partitions", v)?);
            }
            if let Some(v) = get("sample_rate") {
                b = b.sample_rate(parse_num("sample_rate", v)?);
            }
            if let Some(v) = get("max_iterations") {
                b = b.max_iterations(parse_num("max_iterations", v)?);
            }
            if let Some(v) = get("target_partition_size") {
                b = b.target_partition_size(parse_num("target_partition_size", v)?);
            }
            b
        }};
    }
    macro_rules! pq {
        ($b:expr) => {{
            let mut b = $b;
            if let Some(v) = get("num_sub_vectors") {
                b = b.num_sub_vectors(parse_num("num_sub_vectors", v)?);
            }
            if let Some(v) = get("num_bits") {
                b = b.num_bits(parse_num("num_bits", v)?);
            }
            b
        }};
    }
    macro_rules! hnsw {
        ($b:expr) => {{
            let mut b = $b;
            if let Some(v) = get("m") {
                b = b.num_edges(parse_num("m", v)?);
            }
            if let Some(v) = get("ef_construction") {
                b = b.ef_construction(parse_num("ef_construction", v)?);
            }
            b
        }};
    }
    Ok(match kind.as_deref() {
        None | Some("AUTO") => {
            allowed(&[])?;
            Index::Auto
        }
        Some("IVF_FLAT") => {
            allowed(&with(&[]))?;
            Index::IvfFlat(ivf!(IvfFlatIndexBuilder::default()))
        }
        Some("IVF_SQ") => {
            allowed(&with(&[]))?;
            Index::IvfSq(ivf!(IvfSqIndexBuilder::default()))
        }
        Some("IVF_PQ") => {
            allowed(&with(&[PQ]))?;
            Index::IvfPq(pq!(ivf!(IvfPqIndexBuilder::default())))
        }
        Some("IVF_RQ") => {
            allowed(&with(&[&["num_bits"]]))?;
            let mut b = ivf!(IvfRqIndexBuilder::default());
            if let Some(v) = get("num_bits") {
                b = b.num_bits(parse_num("num_bits", v)?);
            }
            Index::IvfRq(b)
        }
        Some("IVF_HNSW_PQ") => {
            allowed(&with(&[PQ, HNSW]))?;
            Index::IvfHnswPq(pq!(hnsw!(ivf!(IvfHnswPqIndexBuilder::default()))))
        }
        Some("IVF_HNSW_SQ") => {
            allowed(&with(&[HNSW]))?;
            Index::IvfHnswSq(hnsw!(ivf!(IvfHnswSqIndexBuilder::default())))
        }
        Some("IVF_HNSW_FLAT") => {
            allowed(&with(&[HNSW]))?;
            Index::IvfHnswFlat(hnsw!(ivf!(IvfHnswFlatIndexBuilder::default())))
        }
        Some("BTREE") => {
            allowed(&[])?;
            Index::BTree(BTreeIndexBuilder::default())
        }
        Some("BITMAP") => {
            allowed(&[])?;
            Index::Bitmap(BitmapIndexBuilder::default())
        }
        Some("LABEL_LIST") | Some("LABELLIST") => {
            allowed(&[])?;
            Index::LabelList(LabelListIndexBuilder::default())
        }
        Some("NGRAM") => {
            allowed(&[])?;
            Index::NGram(NGramIndexBuilder::default())
        }
        Some("ZONEMAP") | Some("ZONE_MAP") => {
            allowed(&[])?;
            Index::ZoneMap(ZoneMapIndexBuilder::default())
        }
        Some("FM") => {
            allowed(&[])?;
            Index::Fm(FmIndexBuilder::default())
        }
        Some("BLOOM_FILTER") | Some("BLOOMFILTER") => {
            allowed(&["number_of_items", "probability"])?;
            let mut b = BloomFilterIndexBuilder::default();
            if let Some(v) = get("number_of_items") {
                b = b
                    .number_of_items(parse_num("number_of_items", v)?)
                    .map_err(|e| Error::Query(e.to_string()))?;
            }
            if let Some(v) = get("probability") {
                b = b
                    .probability(parse_num("probability", v)?)
                    .map_err(|e| Error::Query(e.to_string()))?;
            }
            Index::BloomFilter(b)
        }
        Some("FTS") | Some("INVERTED") => {
            allowed(FTS_PARAMS)?;
            let mut b = FtsIndexBuilder::default();
            for (k, v) in params {
                let k = k.to_ascii_lowercase();
                b = match k.as_str() {
                    "base_tokenizer" => b.base_tokenizer(v.clone()),
                    "language" => b.language(v).map_err(|e| Error::Query(e.to_string()))?,
                    "with_position" => b.with_position(parse_bool(&k, v)?),
                    "max_token_length" => b.max_token_length(Some(parse_num(&k, v)?)),
                    "lower_case" => b.lower_case(parse_bool(&k, v)?),
                    "stem" => b.stem(parse_bool(&k, v)?),
                    "remove_stop_words" => b.remove_stop_words(parse_bool(&k, v)?),
                    "ascii_folding" => b.ascii_folding(parse_bool(&k, v)?),
                    "ngram_min_length" => b.ngram_min_length(parse_num(&k, v)?),
                    "ngram_max_length" => b.ngram_max_length(parse_num(&k, v)?),
                    "prefix_only" => b.ngram_prefix_only(parse_bool(&k, v)?),
                    _ => b,
                };
            }
            Index::FTS(b)
        }
        Some(other) => {
            return Err(Error::Query(format!(
                "LanceDB no tiene el índice «{other}»: {} (vectoriales) o {}",
                VECTOR_TYPES.join(", "),
                SCALAR_TYPES.join(", ")
            )))
        }
    })
}

/// The type a read index has, as `USING` writes it.
pub fn kind_text(t: &IndexType) -> String {
    t.to_string()
}

fn q(name: &str) -> String {
    dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, name)
}

/// A parameter's value as `WITH` writes it: numbers and booleans bare,
/// anything else quoted.
fn param_value(v: &str) -> String {
    let bare = v.parse::<f64>().is_ok() || v == "true" || v == "false";
    if bare {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\'', "''"))
    }
}

/// `CREATE INDEX` for a read index, as the definition and the DDL write it.
pub fn create_text(table: &str, ix: &IndexInfo) -> String {
    let cols: Vec<String> = ix.columns.iter().map(|c| q(c)).collect();
    let mut s = format!(
        "CREATE INDEX {} ON {} ({}) USING {}",
        q(&ix.name),
        q(table),
        cols.join(", "),
        ix.kind
    );
    if !ix.params.is_empty() {
        // The metric first, as LanceDB's docs write it.
        let mut params: Vec<(&String, &String)> = ix.params.iter().collect();
        params.sort_by_key(|(k, _)| (k.as_str() != "metric", (*k).clone()));
        let with: Vec<String> = params
            .iter()
            .map(|(k, v)| format!("{k} = {}", param_value(v)))
            .collect();
        s.push_str(&format!(" WITH ({})", with.join(", ")));
    }
    s.push(';');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vector_index_details_become_its_parameters() {
        let d = json!({
            "metric_type": "COSINE",
            "target_partition_size": "0",
            "hnsw_index_config": {"max_connections": 20, "construction_ef": 150, "max_level": 7},
            "sq": {"num_bits": 8}
        });
        let p = params_from_details("IVF_HNSW_SQ", &d);
        assert_eq!(p.get("metric").map(String::as_str), Some("cosine"));
        assert_eq!(p.get("m").map(String::as_str), Some("20"));
        assert_eq!(p.get("ef_construction").map(String::as_str), Some("150"));
        // SQ always takes 8 bits: its builder has no setting for them.
        assert!(!p.contains_key("num_bits"));
        assert!(!p.contains_key("target_partition_size"), "0 means unset");
        let d = json!({"metric_type": "L2", "pq": {"num_bits": 8, "num_sub_vectors": 16}});
        let p = params_from_details("IVF_PQ", &d);
        assert_eq!(p.get("num_sub_vectors").map(String::as_str), Some("16"));
        assert_eq!(p.get("metric").map(String::as_str), Some("l2"));
        // As Lance 14 writes it (read from a real index).
        let d = json!({
            "metric_type": "COSINE",
            "hnsw": {"max_connections": 12, "construction_ef": 120, "max_level": 7},
            "compression": {"type": "pq", "num_bits": 8, "num_sub_vectors": 4},
            "runtime_hints": {"lance.ivf.sample_rate": "256", "lance.ivf.max_iters": "80"}
        });
        let p = params_from_details("IVF_HNSW_PQ", &d);
        assert_eq!(p.get("m").map(String::as_str), Some("12"));
        assert_eq!(p.get("ef_construction").map(String::as_str), Some("120"));
        assert_eq!(p.get("num_sub_vectors").map(String::as_str), Some("4"));
        assert_eq!(p.get("max_iterations").map(String::as_str), Some("80"));
        assert!(!p.contains_key("sample_rate"), "the default stays out");
        assert!(!p.contains_key("type"));
    }

    #[test]
    fn create_index_text_reads_back() {
        let ix = IndexInfo {
            name: "vec_idx".into(),
            columns: vec!["Vec".into()],
            kind: "IVF_PQ".into(),
            params: [("metric", "cosine"), ("num_sub_vectors", "2")]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        };
        let text = create_text("Docs", &ix);
        assert_eq!(
            text,
            "CREATE INDEX \"vec_idx\" ON \"Docs\" (\"Vec\") USING IVF_PQ WITH (metric = 'cosine', num_sub_vectors = 2);"
        );
        match crate::stmt::parse(&text).unwrap() {
            crate::stmt::Stmt::CreateIndex {
                name,
                table,
                columns,
                using,
                with,
                ..
            } => {
                assert_eq!(name.as_deref(), Some("vec_idx"));
                assert_eq!(table, "Docs");
                assert_eq!(columns, ["Vec"]);
                assert_eq!(using.as_deref(), Some("IVF_PQ"));
                assert_eq!(with.len(), 2);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn builders_take_lancedbs_parameters() {
        let p = |kv: &[(&str, &str)]| -> Vec<(String, String)> {
            kv.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert!(matches!(
            builder(
                Some("ivf_hnsw_sq"),
                &p(&[("metric", "cosine"), ("m", "16")])
            )
            .unwrap(),
            Index::IvfHnswSq(_)
        ));
        assert!(matches!(
            builder(Some("BTREE"), &[]).unwrap(),
            Index::BTree(_)
        ));
        assert!(matches!(
            builder(Some("fts"), &p(&[("with_position", "true")])).unwrap(),
            Index::FTS(_)
        ));
        assert!(matches!(builder(None, &[]).unwrap(), Index::Auto));
        assert!(builder(Some("HNSW"), &[]).is_err());
        assert!(builder(Some("IVF_PQ"), &p(&[("metric", "manhattan")])).is_err());
        assert!(builder(Some("IVF_PQ"), &p(&[("num_partitions", "x")])).is_err());
        assert!(builder(Some("BTREE"), &p(&[("metric", "l2")])).is_err());
        let def = IndexInfo {
            name: "i".into(),
            columns: vec!["v".into()],
            kind: "IVF_HNSW_SQ".into(),
            params: [("metric", "dot"), ("m", "16"), ("num_partitions", "4")]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
        .def();
        let v = def.vector.unwrap();
        assert_eq!(v.algorithm.as_deref(), Some("ivf_hnsw_sq"));
        assert_eq!(v.metric.as_deref(), Some("ip"));
        assert_eq!(v.params.get("lists").map(String::as_str), Some("4"));
    }
}
