//! The vector search: "Buscar similares" on a row and the search panel
//! (docs/vectors.md). What a driver can search ([`VectorSearchSpec`]), what
//! the user asks ([`VectorSearch`]) and the native query the driver writes
//! for it ([`VectorSearchScript`], [`crate::Driver::vector_search`]).
//!
//! The driver only writes the query; the app runs it like any other read,
//! so the read-only rules and the approvals of the connection apply to it
//! unchanged, and the user sees (and can copy) what ran.

use crate::filter::ColumnFilter;
use serde::{Deserialize, Serialize};

/// How the keyword ranking and the vector ranking of a hybrid search merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fusion {
    /// Reciprocal rank fusion: by rank, whatever the scores.
    Rrf,
    /// By score, weighted with [`VectorSearch::alpha`] (1: vector only, 0:
    /// keywords only).
    Weighted,
}

/// What the driver's vector search can do ([`crate::Driver::vector_search_spec`]).
/// A driver that returns one searches dense vectors at least.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VectorSearchSpec {
    /// Sparse query vectors, for sparse vector columns.
    #[serde(default)]
    pub sparse: bool,
    /// The engine turns text into the query vector itself (a collection's
    /// vectorizer), [`VectorQuery::Text`].
    #[serde(default)]
    pub server_text: bool,
    /// Keywords together with the vector (hybrid search) and the fusions the
    /// engine offers; empty: no hybrid search.
    #[serde(default)]
    pub fusions: Vec<Fusion>,
    /// The metrics a query can choose ([`crate::vector::metric`] names, or
    /// the engine's own); empty: the one the column's index or definition
    /// fixes.
    #[serde(default)]
    pub metrics: Vec<String>,
    /// [`VectorSearch::threshold`] is applied.
    #[serde(default)]
    pub threshold: bool,
    /// Column filters narrow the search on the server.
    #[serde(default)]
    pub filters: bool,
    /// The largest `k` the engine takes (0: no limit of its own).
    #[serde(default)]
    pub max_k: u32,
    /// The hybrid search names what the keywords search
    /// ([`VectorSearch::keywords_column`]): the UI offers the table's text
    /// fields (and sparse vectors) for it.
    #[serde(default)]
    pub keyword_field: bool,
}

/// The vector to search with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VectorQuery {
    Dense {
        values: Vec<f64>,
    },
    /// Zero-based `indices` and their `values`, with the column's
    /// dimensions when known (pgvector's `{1:0.5}/5` needs them).
    Sparse {
        indices: Vec<u32>,
        values: Vec<f64>,
        #[serde(default)]
        dims: Option<u32>,
    },
    /// Text the engine's own vectorizer turns into the vector
    /// ([`VectorSearchSpec::server_text`]). Text the app turns into a vector
    /// with an AI provider arrives as `Dense`.
    Text {
        text: String,
    },
}

/// A vector search over one table, collection or index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorSearch {
    /// The vector column (field, named vector) searched.
    pub column: String,
    pub query: VectorQuery,
    /// How many nearest results.
    pub k: u32,
    /// The metric, one of [`VectorSearchSpec::metrics`] (none when that is
    /// empty); `None`: the one the index or the column's definition fixes,
    /// else the engine's default.
    #[serde(default)]
    pub metric: Option<String>,
    /// Keep only results this close: a distance at most this, or a score at
    /// least this ([`VectorSearchScript::higher_is_closer`]).
    #[serde(default)]
    pub threshold: Option<f64>,
    /// The grid's column filters, applied by the server with the search.
    #[serde(default)]
    pub filters: Vec<ColumnFilter>,
    /// Keywords for a hybrid search ([`VectorSearchSpec::fusions`]).
    #[serde(default)]
    pub keywords: Option<String>,
    #[serde(default)]
    pub fusion: Option<Fusion>,
    /// [`Fusion::Weighted`]'s weight of the vector side, 0 to 1.
    #[serde(default)]
    pub alpha: Option<f64>,
    /// The vector column's type as the result or the describe marks it
    /// (element, dimensions, sparse): engines that want the query vector in
    /// the column's own element (float16, int8, binary…) write it so.
    /// `None`: unknown; the driver writes its default (float32).
    #[serde(default)]
    pub column_type: Option<crate::VectorMeta>,
    /// The column's vector index as the app read it (the describe): which
    /// index serves the search and how it measures, for engines that name
    /// the index in the query or whose score's direction depends on it.
    /// Informative: the metric asked for is [`VectorSearch::metric`].
    #[serde(default)]
    pub index: Option<SearchIndex>,
    /// The table's columns in order, when known: for engines that can't
    /// select every column next to the score.
    #[serde(default)]
    pub columns: Vec<String>,
    /// Each of [`VectorSearch::columns`]' declared types, in the same order
    /// (empty: unknown): for engines whose filters are typed by the field.
    #[serde(default)]
    pub column_types: Vec<String>,
    /// What [`VectorSearch::keywords`] search, for engines whose hybrid
    /// search names it ([`VectorSearchSpec::keyword_field`]): a text field,
    /// a sparse vector, a function's output. `None`: the engine's default.
    #[serde(default)]
    pub keywords_column: Option<String>,
    /// The server's version as the session reported it: engines whose
    /// syntax changed between versions write the form it takes, or refuse
    /// with the version needed.
    #[serde(default)]
    pub server_version: Option<String>,
}

/// A vector index as the request carries it ([`VectorSearch::index`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchIndex {
    #[serde(default)]
    pub name: Option<String>,
    /// A [`crate::vector::metric`] name, or the engine's own.
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default)]
    pub algorithm: Option<String>,
}

/// Whether an engine that reports the metric's own value as the score (a
/// similarity for cosine and inner product, a distance for the others)
/// scores closer results higher; `None` for a metric not named here.
pub fn similarity_metric(metric: &str) -> Option<bool> {
    use crate::vector::metric::*;
    match metric {
        COSINE | IP => Some(true),
        L2 | L1 | HAMMING | JACCARD => Some(false),
        _ => None,
    }
}

impl VectorSearch {
    /// The metric the search measures with: the one asked for, else the
    /// column's index's.
    pub fn effective_metric(&self) -> Option<&str> {
        self.metric
            .as_deref()
            .or_else(|| self.index.as_ref().and_then(|i| i.metric.as_deref()))
    }
}

/// The native query of a search, in the driver's language, and how to read
/// its result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorSearchScript {
    pub text: String,
    /// The result column with each row's score or distance.
    pub score_column: String,
    /// A higher score is closer (a similarity); false: a distance, lower is
    /// closer.
    pub higher_is_closer: bool,
}

impl VectorSearch {
    /// The checks every driver needs before writing the query: a vector
    /// with numbers, a positive `k` within the engine's limit, and only what
    /// the spec offers.
    pub fn check(&self, spec: &VectorSearchSpec) -> crate::Result<()> {
        use crate::Error;
        if self.column.trim().is_empty() {
            return Err(Error::Query("elegí la columna de vectores".into()));
        }
        if self.k == 0 {
            return Err(Error::Query(
                "la cantidad de resultados tiene que ser al menos 1".into(),
            ));
        }
        if spec.max_k > 0 && self.k > spec.max_k {
            return Err(Error::Query(format!(
                "este motor devuelve hasta {} resultados por búsqueda",
                spec.max_k
            )));
        }
        match &self.query {
            VectorQuery::Dense { values } => {
                if values.is_empty() || values.iter().any(|v| !v.is_finite()) {
                    return Err(Error::Query(
                        "el vector de búsqueda tiene que tener números".into(),
                    ));
                }
            }
            VectorQuery::Sparse {
                indices, values, ..
            } => {
                if !spec.sparse {
                    return Err(Error::Unsupported(
                        "este motor no busca con vectores dispersos".into(),
                    ));
                }
                if indices.is_empty()
                    || indices.len() != values.len()
                    || values.iter().any(|v| !v.is_finite())
                {
                    return Err(Error::Query(
                        "el vector disperso necesita la misma cantidad de índices y valores".into(),
                    ));
                }
            }
            VectorQuery::Text { text } => {
                if !spec.server_text {
                    return Err(Error::Unsupported(
                        "este motor no convierte texto en vector: generalo con un modelo de IA"
                            .into(),
                    ));
                }
                if text.trim().is_empty() {
                    return Err(Error::Query("escribí el texto a buscar".into()));
                }
            }
        }
        if let Some(m) = &self.metric {
            if spec.metrics.is_empty() {
                return Err(Error::Unsupported(
                    "este motor busca con la métrica que fija la columna o su índice".into(),
                ));
            }
            if !spec.metrics.iter().any(|x| x == m) {
                return Err(Error::Unsupported(format!(
                    "este motor no busca con la métrica {m}"
                )));
            }
        }
        if self.threshold.is_some_and(|t| !t.is_finite()) {
            return Err(Error::Query("el umbral tiene que ser un número".into()));
        }
        if self.threshold.is_some() && !spec.threshold {
            return Err(Error::Unsupported(
                "este motor no aplica un umbral a la búsqueda".into(),
            ));
        }
        if !self.filters.is_empty() && !spec.filters {
            return Err(Error::Unsupported(
                "este motor no filtra la búsqueda vectorial en el servidor".into(),
            ));
        }
        let keywords = self
            .keywords
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty());
        if keywords {
            let fusion = self.fusion.unwrap_or(Fusion::Rrf);
            if !spec.fusions.contains(&fusion) {
                return Err(Error::Unsupported(
                    "este motor no combina palabras clave con la búsqueda vectorial de esa forma"
                        .into(),
                ));
            }
        }
        if self.alpha.is_some_and(|a| !(0.0..=1.0).contains(&a)) {
            return Err(Error::Query("el peso tiene que estar entre 0 y 1".into()));
        }
        Ok(())
    }

    /// The query vector as a JSON array (`[0.1,0.2]`), for engines that take
    /// that text; `None` for sparse and text queries.
    pub fn dense_literal(&self) -> Option<String> {
        match &self.query {
            VectorQuery::Dense { values } => Some(crate::vector::text(values.iter().copied())),
            _ => None,
        }
    }

    /// Keywords given, trimmed.
    pub fn keywords(&self) -> Option<&str> {
        self.keywords
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::FilterOp;

    fn dense(v: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "embedding".into(),
            query: VectorQuery::Dense { values: v.to_vec() },
            k: 10,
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

    fn full() -> VectorSearchSpec {
        VectorSearchSpec {
            sparse: true,
            server_text: true,
            fusions: vec![Fusion::Rrf, Fusion::Weighted],
            metrics: vec!["cosine".into(), "l2".into()],
            threshold: true,
            filters: true,
            max_k: 100,
            keyword_field: false,
        }
    }

    #[test]
    fn a_plain_dense_search_passes_the_least_spec() {
        dense(&[0.1, 0.2])
            .check(&VectorSearchSpec::default())
            .unwrap();
        assert_eq!(
            dense(&[0.1, -2.0, 3.0]).dense_literal().unwrap(),
            "[0.1,-2,3]"
        );
    }

    #[test]
    fn what_the_spec_lacks_is_refused_with_the_reason() {
        let least = VectorSearchSpec::default();
        let mut s = dense(&[1.0]);
        s.threshold = Some(0.5);
        assert!(matches!(s.check(&least), Err(crate::Error::Unsupported(_))));
        s.check(&full()).unwrap();

        let mut s = dense(&[1.0]);
        s.filters = vec![ColumnFilter {
            column: "a".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        assert!(s.check(&least).is_err());
        s.check(&full()).unwrap();

        let mut s = dense(&[1.0]);
        s.keywords = Some("red shoes".into());
        assert!(s.check(&least).is_err());
        s.check(&full()).unwrap();
        // Blank keywords are no hybrid search.
        s.keywords = Some("  ".into());
        s.check(&least).unwrap();

        let mut s = dense(&[1.0]);
        s.metric = Some("hamming".into());
        assert!(s.check(&full()).is_err());
        // Where the index fixes the metric, none can be asked for.
        assert!(s.check(&least).is_err());
        s.metric = Some("cosine".into());
        s.check(&full()).unwrap();

        let mut s = dense(&[1.0]);
        s.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(s.check(&least).is_err());
        s.check(&full()).unwrap();
    }

    #[test]
    fn bad_vectors_and_sizes_are_refused() {
        let spec = full();
        assert!(dense(&[]).check(&spec).is_err());
        assert!(dense(&[f64::NAN]).check(&spec).is_err());
        let mut s = dense(&[1.0]);
        s.k = 0;
        assert!(s.check(&spec).is_err());
        s.k = 101;
        assert!(s.check(&spec).is_err());
        let mut s = dense(&[1.0]);
        s.query = VectorQuery::Sparse {
            indices: vec![1, 2],
            values: vec![0.5],
            dims: None,
        };
        assert!(s.check(&spec).is_err());
        let mut s = dense(&[1.0]);
        s.alpha = Some(1.5);
        assert!(s.check(&spec).is_err());
    }

    #[test]
    fn the_request_reads_as_the_app_sends_it() {
        let s: VectorSearch = serde_json::from_value(serde_json::json!({
            "column": "embedding",
            "query": { "kind": "sparse", "indices": [1, 4], "values": [0.5, 2] },
            "k": 5,
            "keywords": "shoes",
            "fusion": "rrf"
        }))
        .unwrap();
        assert_eq!(s.fusion, Some(Fusion::Rrf));
        assert!(matches!(s.query, VectorQuery::Sparse { .. }));
        assert_eq!(s.keywords(), Some("shoes"));
    }
}
