//! A Pinecone index as DBine reads it: its description (`GET
//! /indexes/<name>`, API 2026-04), the host its data plane answers on, its
//! columns and its definition (the console request that creates it again).
//!
//! A record is a row: its `id`, its metadata's keys and its vectors, the
//! dense one as `values` and the sparse one as `sparse_values` (the names
//! Pinecone's clients use). A metadata key named like one of those, or
//! `score`, shows as `metadata.<key>`.

use dbine_driver::ColumnInfo;
use dbine_driver_elasticsearch::json::{Obj, J};

/// DBine's name for the namespace Pinecone uses when a request names none
/// (`""`), the one Pinecone's own API calls `__default__`.
pub const DEFAULT_NAMESPACE: &str = "__default__";

/// The columns every record has, besides its metadata.
pub const ID: &str = "id";
pub const VALUES: &str = "values";
pub const SPARSE: &str = "sparse_values";
pub const SCORE: &str = "score";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorType {
    Dense,
    Sparse,
}

/// Where the index runs (its `spec`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deployment {
    Serverless,
    Pod,
    Byoc,
    Unknown,
}

impl Deployment {
    /// The `spec` key.
    pub fn key(self) -> &'static str {
        match self {
            Deployment::Serverless => "serverless",
            Deployment::Pod => "pod",
            Deployment::Byoc => "byoc",
            Deployment::Unknown => "",
        }
    }
}

/// What a description says.
#[derive(Debug, Clone)]
pub struct IndexInfo {
    pub name: String,
    /// The data plane's host, without a scheme (as Pinecone gives it).
    pub host: String,
    pub private_host: Option<String>,
    /// Dense indexes only.
    pub dimension: Option<u32>,
    /// `cosine`, `euclidean` or `dotproduct` (empty when not said).
    pub metric: String,
    pub vector_type: VectorType,
    pub deployment: Deployment,
    pub ready: bool,
    pub state: String,
    /// Pinecone embeds text with a hosted model (`embed`).
    pub integrated: bool,
    /// A document index (API 2026-07): its records are documents of the
    /// fields its schema declares, read and written with the Documents API.
    pub document: bool,
    /// The description as it came.
    pub raw: J,
}

/// The id and the score of a document, as the Documents API names them.
pub const DOC_ID: &str = "_id";
pub const DOC_SCORE: &str = "_score";

/// Whether a description in API 2026-07's shape is a document index's: a
/// top-level schema whose fields aren't the reserved `_values` /
/// `_sparse_values` of a legacy vector index, nor a legacy integrated
/// index's `semantic_text`.
pub fn is_document(j: &J) -> bool {
    let Some(fields) = j.at(&["schema", "fields"]).and_then(J::as_obj) else {
        return false;
    };
    j.get("dimension").is_none()
        && j.get("spec").is_none()
        && !fields.is_empty()
        && fields.iter().all(|(k, v)| {
            k != "_values"
                && k != "_sparse_values"
                && v.get("type").and_then(J::as_str) != Some("semantic_text")
        })
}

/// A document field's column type.
pub fn field_type(field: &J) -> String {
    match field.get("type").and_then(J::as_str).unwrap_or_default() {
        "dense_vector" => match field.get("dimension").and_then(J::as_u64) {
            Some(d) => format!("vector({d})"),
            None => "vector".into(),
        },
        "sparse_vector" => "sparse_vector".into(),
        "string_list" => "list".into(),
        "float" => "number".into(),
        "integer" => "integer".into(),
        "boolean" => "boolean".into(),
        _ => "string".into(),
    }
}

impl IndexInfo {
    pub fn parse(j: &J) -> IndexInfo {
        let text = |k: &str| j.get(k).and_then(J::as_str).unwrap_or_default().to_string();
        // The 2026-07 shape describes the vectors as fields of a schema.
        let field = |kind: &str| {
            j.at(&["schema", "fields"])
                .and_then(J::as_obj)
                .and_then(|f| {
                    f.iter()
                        .map(|(_, v)| v)
                        .find(|v| v.get("type").and_then(J::as_str) == Some(kind))
                })
        };
        let dense_field = field("dense_vector");
        let dimension = j
            .get("dimension")
            .or_else(|| dense_field.and_then(|f| f.get("dimension")))
            .and_then(J::as_u64)
            .filter(|d| *d > 0)
            .and_then(|d| u32::try_from(d).ok());
        let mut metric = text("metric");
        if metric.is_empty() {
            metric = dense_field
                .or_else(|| field("sparse_vector"))
                .and_then(|f| f.get("metric"))
                .map(J::text)
                .unwrap_or_default();
        }
        let vector_type = match j.get("vector_type").and_then(J::as_str) {
            Some("sparse") => VectorType::Sparse,
            Some(_) => VectorType::Dense,
            None if dimension.is_none() && field("sparse_vector").is_some() => VectorType::Sparse,
            None => VectorType::Dense,
        };
        let deployment = match j.get("spec").and_then(J::as_obj).and_then(|s| s.first()) {
            Some((k, _)) if k == "serverless" => Deployment::Serverless,
            Some((k, _)) if k == "pod" => Deployment::Pod,
            Some((k, _)) if k == "byoc" => Deployment::Byoc,
            _ => match j.at(&["deployment", "deployment_type"]).and_then(J::as_str) {
                Some("managed") => Deployment::Serverless,
                Some("pod") => Deployment::Pod,
                Some("byoc") => Deployment::Byoc,
                _ => Deployment::Unknown,
            },
        };
        IndexInfo {
            name: text("name"),
            host: text("host"),
            private_host: j
                .get("private_host")
                .and_then(J::as_str)
                .filter(|h| !h.is_empty())
                .map(str::to_string),
            dimension,
            metric,
            vector_type,
            deployment,
            ready: j
                .at(&["status", "ready"])
                .and_then(J::as_bool)
                .unwrap_or(false),
            state: j.at(&["status", "state"]).map(J::text).unwrap_or_default(),
            integrated: j.get("embed").is_some_and(|e| e.as_obj().is_some()),
            document: is_document(j),
            raw: j.clone(),
        }
    }

    /// A document index's fields, in the schema's order.
    pub fn fields(&self) -> Vec<(&str, &J)> {
        if !self.document {
            return Vec::new();
        }
        self.raw
            .at(&["schema", "fields"])
            .and_then(J::as_obj)
            .map(|f| f.iter().map(|(k, v)| (k.as_str(), v)).collect())
            .unwrap_or_default()
    }

    /// Dense and by dot product: its records may carry sparse values too
    /// (hybrid search).
    pub fn hybrid(&self) -> bool {
        self.vector_type == VectorType::Dense && self.metric == "dotproduct"
    }

    /// Its records carry sparse values (a sparse index, or a hybrid one).
    pub fn has_sparse(&self) -> bool {
        self.vector_type == VectorType::Sparse || self.hybrid()
    }

    /// Pinecone lists record ids only on serverless (and BYOC) indexes.
    pub fn lists(&self) -> bool {
        self.deployment != Deployment::Pod
    }

    /// The deployment's own settings (`spec.serverless`, `spec.pod`…).
    pub fn spec(&self) -> Option<&J> {
        self.raw
            .get("spec")
            .and_then(J::as_obj)
            .and_then(|s| s.first())
            .map(|(_, v)| v)
            .or_else(|| self.raw.get("deployment"))
    }

    /// The metadata fields indexed for filtering when the index indexes
    /// only some (`schema.fields` with `filterable`, or a pod's
    /// `metadata_config.indexed`); empty: every field is.
    pub fn filterable(&self) -> Vec<String> {
        let spec = self.spec();
        if let Some(list) = spec
            .and_then(|s| s.at(&["metadata_config", "indexed"]))
            .and_then(J::as_arr)
        {
            return list.iter().map(J::text).collect();
        }
        let fields = spec
            .and_then(|s| s.at(&["schema", "fields"]))
            .or_else(|| self.raw.at(&["schema", "fields"]))
            .and_then(J::as_obj);
        fields
            .map(|f| {
                f.iter()
                    .filter(|(_, v)| {
                        v.get("filterable").and_then(J::as_bool) == Some(true)
                            && !matches!(
                                v.get("type").and_then(J::as_str),
                                Some("dense_vector" | "sparse_vector" | "semantic_text")
                            )
                    })
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The URL of a host Pinecone gives without a scheme: the control plane's
/// scheme (`http` for Pinecone Local), unless it has its own.
pub fn host_url(host: &str, scheme: &str) -> String {
    let h = host.trim().trim_end_matches('/');
    if h.contains("://") {
        h.to_string()
    } else {
        format!("{scheme}://{h}")
    }
}

/// A path segment, percent-encoded.
pub fn seg(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The column a metadata key shows as.
pub fn metadata_column(key: &str) -> String {
    if matches!(key, ID | VALUES | SPARSE | SCORE) {
        format!("metadata.{key}")
    } else {
        key.to_string()
    }
}

/// A metadata value's type as seen: Pinecone keeps strings, numbers,
/// booleans and lists of strings.
pub fn observed_type(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "boolean",
        J::Num(_) => "number",
        J::Str(_) => "string",
        J::Arr(_) => "list",
        J::Obj(_) => "object",
    }
}

/// The columns of an index: `id`, its metadata keys (the indexed ones first,
/// then the others as `sample` shows them), `values` and `sparse_values`.
pub fn columns(info: &IndexInfo, sample: &[J]) -> Vec<ColumnInfo> {
    let column = |name: String, data_type: &str, nullable: bool, primary_key: bool| ColumnInfo {
        name,
        data_type: data_type.to_string(),
        nullable,
        primary_key,
        auto_increment: false,
        default_value: None,
    };
    let mut out = vec![column(ID.into(), "string", false, true)];
    let mut keys: Vec<(String, &'static str)> =
        info.filterable().into_iter().map(|k| (k, "")).collect();
    for r in sample {
        if let Some(J::Obj(m)) = r.get("metadata") {
            for (k, v) in m {
                match keys.iter_mut().find(|(n, _)| n == k) {
                    Some((_, t)) if t.is_empty() => *t = observed_type(v),
                    Some(_) => {}
                    None => keys.push((k.clone(), observed_type(v))),
                }
            }
        }
    }
    for (k, t) in keys {
        let everywhere = !sample.is_empty()
            && sample.iter().all(|r| {
                r.at(&["metadata", &k])
                    .is_some_and(|v| !matches!(v, J::Null))
            });
        let t = if t.is_empty() { "string" } else { t };
        out.push(column(metadata_column(&k), t, !everywhere, false));
    }
    if info.vector_type == VectorType::Dense {
        let t = match info.dimension {
            Some(d) => format!("vector({d})"),
            None => "vector".into(),
        };
        out.push(column(VALUES.into(), &t, false, false));
    }
    if info.has_sparse() {
        out.push(column(SPARSE.into(), "sparse_vector", info.hybrid(), false));
    }
    out
}

/// `v` without the keys whose value is null, at any depth.
pub fn without_nulls(v: &J) -> J {
    match v {
        J::Obj(o) => J::Obj(
            o.iter()
                .filter(|(_, x)| !matches!(x, J::Null))
                .map(|(k, x)| (k.clone(), without_nulls(x)))
                .collect(),
        ),
        J::Arr(a) => J::Arr(a.iter().map(without_nulls).collect()),
        other => other.clone(),
    }
}

/// The read capacity as creating it takes it: dedicated nodes with their
/// settings, nothing for on demand (the default).
pub fn read_capacity(rc: Option<&J>) -> Option<J> {
    let rc = rc?;
    if rc.get("mode").and_then(J::as_str) != Some("Dedicated") {
        return None;
    }
    let mut o: Obj = vec![("mode".into(), J::Str("Dedicated".into()))];
    if let Some(d) = rc.get("dedicated").filter(|d| d.as_obj().is_some()) {
        o.push(("dedicated".into(), without_nulls(d)));
    }
    Some(J::Obj(o))
}

/// The console request that creates the index again: `POST /indexes`, or
/// `POST /indexes/create-for-model` for one that embeds with a hosted
/// model.
pub fn definition(info: &IndexInfo) -> String {
    let raw = &info.raw;
    let spec = info.spec();
    let mut tail: Obj = Vec::new();
    if let Some(dp) = raw
        .get("deletion_protection")
        .filter(|v| !matches!(v, J::Null))
    {
        tail.push(("deletion_protection".into(), dp.clone()));
    }
    if let Some(t) = raw
        .get("tags")
        .filter(|t| t.as_obj().is_some_and(|o| !o.is_empty()))
    {
        tail.push(("tags".into(), t.clone()));
    }
    if info.integrated {
        let mut body: Obj = vec![("name".into(), J::Str(info.name.clone()))];
        for k in ["cloud", "region"] {
            if let Some(v) = spec.and_then(|s| s.get(k)) {
                body.push((k.to_string(), v.clone()));
            }
        }
        let embed = raw
            .get("embed")
            .and_then(J::as_obj)
            .cloned()
            .unwrap_or_default();
        let e: Obj = embed
            .into_iter()
            .filter(|(k, v)| k != "vector_type" && !matches!(v, J::Null))
            .collect();
        body.push(("embed".into(), J::Obj(e)));
        if let Some(rc) = read_capacity(spec.and_then(|s| s.get("read_capacity"))) {
            body.push(("read_capacity".into(), rc));
        }
        if let Some(s) = spec
            .and_then(|s| s.get("schema"))
            .filter(|s| s.as_obj().is_some())
        {
            body.push(("schema".into(), s.clone()));
        }
        body.extend(tail);
        return format!("POST /indexes/create-for-model\n{}", J::Obj(body).pretty());
    }
    let mut body: Obj = vec![("name".into(), J::Str(info.name.clone()))];
    if info.vector_type == VectorType::Dense {
        if let Some(d) = info.dimension {
            body.push(("dimension".into(), J::Num(d.into())));
        }
    }
    if !info.metric.is_empty() {
        body.push(("metric".into(), J::Str(info.metric.clone())));
    }
    body.push((
        "vector_type".into(),
        J::Str(
            match info.vector_type {
                VectorType::Dense => "dense",
                VectorType::Sparse => "sparse",
            }
            .into(),
        ),
    ));
    let own: Obj = spec.and_then(J::as_obj).cloned().unwrap_or_default();
    let pick = |keys: &[&str]| -> Obj {
        keys.iter()
            .filter_map(|k| {
                get(&own, k)
                    .filter(|v| !matches!(v, J::Null))
                    .map(|v| (k.to_string(), without_nulls(v)))
            })
            .collect()
    };
    let inner = match info.deployment {
        Deployment::Serverless | Deployment::Byoc => {
            let mut s = pick(if info.deployment == Deployment::Byoc {
                &["environment"]
            } else {
                &["cloud", "region"]
            });
            if let Some(rc) = read_capacity(get(&own, "read_capacity")) {
                s.push(("read_capacity".into(), rc));
            }
            s.extend(pick(&["schema"]));
            s
        }
        Deployment::Pod => pick(&[
            "environment",
            "pod_type",
            "pods",
            "replicas",
            "shards",
            "metadata_config",
        ]),
        Deployment::Unknown => own.clone(),
    };
    let key = match info.deployment {
        Deployment::Unknown => raw
            .get("spec")
            .and_then(J::as_obj)
            .and_then(|s| s.first())
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| "serverless".into()),
        d => d.key().to_string(),
    };
    body.push(("spec".into(), obj(vec![(key.as_str(), J::Obj(inner))])));
    body.extend(tail);
    format!("POST /indexes\n{}", J::Obj(body).pretty())
}

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn get<'a>(o: &'a Obj, key: &str) -> Option<&'a J> {
    o.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    const SERVERLESS: &str = r#"{"dimension":1536,"host":"movies-c01b5b5.svc.us-east1-gcp.pinecone.io","metric":"cosine","name":"movies",
      "spec":{"serverless":{"cloud":"aws","read_capacity":{"mode":"OnDemand","status":{"state":"Ready"}},"region":"us-east-1",
              "schema":{"fields":{"genre":{"filterable":true},"title":{"filterable":true}}}}},
      "status":{"ready":true,"state":"Ready"},"vector_type":"dense","deletion_protection":"enabled","tags":{"env":"prod"}}"#;

    const POD: &str = r#"{"dimension":4,"host":"pods-1.svc.us-east-1-aws.pinecone.io","metric":"dotproduct","name":"pods",
      "spec":{"pod":{"environment":"us-east-1-aws","metadata_config":{"indexed":["genre"]},"pod_type":"p1.x1","pods":2,"replicas":2,"shards":1}},
      "status":{"ready":false,"state":"Initializing"},"vector_type":"dense","deletion_protection":"disabled"}"#;

    const SPARSE_IX: &str = r#"{"host":"sparse-1.svc.pinecone.io","metric":"dotproduct","name":"sparse",
      "spec":{"serverless":{"cloud":"aws","read_capacity":{"mode":"Dedicated","dedicated":{"node_type":"b1","scaling":"Manual","manual":{"replicas":1,"shards":1}},"status":{"state":"Ready","current_replicas":1}},"region":"us-east-1"}},
      "status":{"ready":true,"state":"Ready"},"vector_type":"sparse"}"#;

    const INTEGRATED: &str = r#"{"dimension":1024,"host":"docs-1.svc.pinecone.io","metric":"cosine","name":"docs",
      "embed":{"model":"llama-text-embed-v2","metric":"cosine","dimension":1024,"vector_type":"dense","field_map":{"text":"chunk_text"},"read_parameters":{"input_type":"query"},"write_parameters":{"input_type":"passage"}},
      "spec":{"serverless":{"cloud":"aws","region":"us-east-1","read_capacity":{"mode":"OnDemand","status":{"state":"Ready"}}}},
      "status":{"ready":true,"state":"Ready"},"vector_type":"dense","deletion_protection":"disabled","tags":{"team":"search"}}"#;

    /// Pinecone Local answers an older version's shape: no `vector_type`.
    const LOCAL: &str = r#"{"name":"dbine-it-a","dimension":3,"metric":"cosine","host":"127.0.0.1:25077",
      "spec":{"serverless":{"cloud":"aws","region":"us-east-1"}},"status":{"ready":true,"state":"Ready"}}"#;

    /// The 2026-07 shape (a document index): a schema of fields and a deployment.
    const V2026_07: &str = r#"{"name":"docs2","host":"docs2-1.svc.pinecone.io","status":{"ready":true,"state":"Ready"},
      "deployment":{"deployment_type":"managed","cloud":"aws","region":"us-east-1"},
      "schema":{"fields":{"embedding":{"type":"dense_vector","dimension":768,"metric":"euclidean"},"title":{"type":"string","filterable":true}}},
      "deletion_protection":"disabled"}"#;

    #[test]
    fn a_description_says_what_the_index_is() {
        let s = IndexInfo::parse(&j(SERVERLESS));
        assert_eq!(s.name, "movies");
        assert_eq!(s.host, "movies-c01b5b5.svc.us-east1-gcp.pinecone.io");
        assert_eq!(s.dimension, Some(1536));
        assert_eq!(s.metric, "cosine");
        assert_eq!(s.vector_type, VectorType::Dense);
        assert_eq!(s.deployment, Deployment::Serverless);
        assert!(s.ready && !s.hybrid() && !s.has_sparse() && s.lists() && !s.integrated);
        assert_eq!(s.filterable(), ["genre", "title"]);
        assert_eq!(
            s.spec().and_then(|x| x.get("cloud")).and_then(J::as_str),
            Some("aws")
        );

        let p = IndexInfo::parse(&j(POD));
        assert_eq!(p.deployment, Deployment::Pod);
        assert!(!p.ready && p.hybrid() && p.has_sparse() && !p.lists());
        assert_eq!(p.state, "Initializing");
        assert_eq!(p.filterable(), ["genre"]);

        let sp = IndexInfo::parse(&j(SPARSE_IX));
        assert_eq!(sp.vector_type, VectorType::Sparse);
        assert_eq!(sp.dimension, None);
        assert!(sp.has_sparse() && !sp.hybrid());
        assert!(sp.filterable().is_empty());

        assert!(IndexInfo::parse(&j(INTEGRATED)).integrated);

        let l = IndexInfo::parse(&j(LOCAL));
        assert_eq!(l.vector_type, VectorType::Dense);
        assert_eq!(l.dimension, Some(3));
        // Pinecone Local describes a sparse index as `dimension: 0` in the
        // shape of an API version it doesn't know.
        let zero = IndexInfo::parse(&j(
            r#"{"name":"s","dimension":0,"metric":"dotproduct","host":"h","spec":{"serverless":{}},"status":{"ready":true}}"#,
        ));
        assert_eq!(zero.dimension, None);

        let n = IndexInfo::parse(&j(V2026_07));
        assert_eq!(n.dimension, Some(768));
        assert_eq!(n.metric, "euclidean");
        assert_eq!(n.deployment, Deployment::Serverless);
        assert_eq!(n.filterable(), ["title"]);
    }

    #[test]
    fn hosts_take_the_control_planes_scheme() {
        assert_eq!(
            host_url("movies-c01b5b5.svc.pinecone.io", "https"),
            "https://movies-c01b5b5.svc.pinecone.io"
        );
        assert_eq!(
            host_url("127.0.0.1:25077", "http"),
            "http://127.0.0.1:25077"
        );
        assert_eq!(
            host_url("https://x.example.com/", "http"),
            "https://x.example.com"
        );
        assert_eq!(seg("my index/ü"), "my%20index%2F%C3%BC");
        assert_eq!(seg("dbine-it-a"), "dbine-it-a");
    }

    #[test]
    fn columns_are_the_id_the_metadata_and_the_vectors() {
        let info = IndexInfo::parse(&j(POD));
        let cols = columns(
            &info,
            &[
                j(
                    r#"{"id":"a","values":[1,0,0,0],"metadata":{"genre":"drama","year":2020,"tags":["x"],"values":"v"}}"#,
                ),
                j(
                    r#"{"id":"b","values":[0,1,0,0],"metadata":{"genre":"comedy","year":2.5,"seen":true}}"#,
                ),
            ],
        );
        let got: Vec<(&str, &str, bool, bool)> = cols
            .iter()
            .map(|c| {
                (
                    c.name.as_str(),
                    c.data_type.as_str(),
                    c.nullable,
                    c.primary_key,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("id", "string", false, true),
                ("genre", "string", false, false),
                ("year", "number", false, false),
                ("tags", "list", true, false),
                ("metadata.values", "string", true, false),
                ("seen", "boolean", true, false),
                ("values", "vector(4)", false, false),
                ("sparse_values", "sparse_vector", true, false),
            ]
        );
        let sparse = columns(&IndexInfo::parse(&j(SPARSE_IX)), &[]);
        let names: Vec<(&str, bool)> = sparse
            .iter()
            .map(|c| (c.name.as_str(), c.nullable))
            .collect();
        assert_eq!(names, [("id", false), ("sparse_values", false)]);
        // An indexed field the sample doesn't show is still a column.
        let s = columns(&IndexInfo::parse(&j(SERVERLESS)), &[]);
        let names: Vec<&str> = s.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "genre", "title", "values"]);
    }

    #[test]
    fn the_definition_creates_the_index_again() {
        let text = definition(&IndexInfo::parse(&j(SERVERLESS)));
        let (line, body) = text.split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes");
        assert_eq!(
            j(body).compact(),
            r#"{"name":"movies","dimension":1536,"metric":"cosine","vector_type":"dense","spec":{"serverless":{"cloud":"aws","region":"us-east-1","schema":{"fields":{"genre":{"filterable":true},"title":{"filterable":true}}}}},"deletion_protection":"enabled","tags":{"env":"prod"}}"#
        );
        let pod = definition(&IndexInfo::parse(&j(POD)));
        assert_eq!(
            j(pod.split_once('\n').unwrap().1).compact(),
            r#"{"name":"pods","dimension":4,"metric":"dotproduct","vector_type":"dense","spec":{"pod":{"environment":"us-east-1-aws","pod_type":"p1.x1","pods":2,"replicas":2,"shards":1,"metadata_config":{"indexed":["genre"]}}},"deletion_protection":"disabled"}"#
        );
        // A sparse index has no dimension; dedicated read nodes keep their settings.
        let sparse = definition(&IndexInfo::parse(&j(SPARSE_IX)));
        assert_eq!(
            j(sparse.split_once('\n').unwrap().1).compact(),
            r#"{"name":"sparse","metric":"dotproduct","vector_type":"sparse","spec":{"serverless":{"cloud":"aws","region":"us-east-1","read_capacity":{"mode":"Dedicated","dedicated":{"node_type":"b1","scaling":"Manual","manual":{"replicas":1,"shards":1}}}}}}"#
        );
        // One that embeds with a hosted model.
        let integrated = definition(&IndexInfo::parse(&j(INTEGRATED)));
        let (line, body) = integrated.split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/create-for-model");
        assert_eq!(
            j(body).compact(),
            r#"{"name":"docs","cloud":"aws","region":"us-east-1","embed":{"model":"llama-text-embed-v2","metric":"cosine","dimension":1024,"field_map":{"text":"chunk_text"},"read_parameters":{"input_type":"query"},"write_parameters":{"input_type":"passage"}},"deletion_protection":"disabled","tags":{"team":"search"}}"#
        );
        assert_eq!(read_capacity(None), None);
    }
}
