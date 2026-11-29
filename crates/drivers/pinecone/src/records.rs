//! Reading an index's records whole. Pinecone has no request that returns
//! records in order: `list` gives the ids of a namespace (sorted, 100 per
//! page, on serverless and BYOC indexes) and `fetch` the records of some
//! ids. DBine joins them: `GET /indexes/<index>/vectors/list?fetch=true`
//! (`fetch` is DBine's, taken off before the request goes) lists the ids,
//! following the pages up to `limit`, and fetches their records. The
//! table's browse, the sample of its metadata and the transfers read this
//! way.
//!
//! A pod index can't list its ids: there DBine queries a fixed vector
//! (the first axis) for the `limit` nearest records, at most
//! [`QUERY_TOP`], and says that it isn't every record.

use crate::index::{seg, IndexInfo, VectorType};
use crate::route::{add_param, param, Routed};
use crate::rows::{push_records, record};
use crate::PineconeSession;
use dbine_driver::{Error, QueryOutcome, Result};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Ids per `list` request (Pinecone's page).
pub const LIST_PAGE: usize = 100;
/// Ids per `fetch` request (they go in the URL).
pub const FETCH_IDS: usize = 100;
/// A query's `topK` with values and metadata (Pinecone's limit for them).
pub const QUERY_TOP: usize = 1_000;

/// The browse of an index: its first `limit` records, by id.
pub fn browse_query(index: &str, namespace: &str, limit: u32) -> String {
    let mut path = format!("/indexes/{}/vectors/list", seg(index));
    if !namespace.is_empty() {
        path = add_param(&path, "namespace", namespace);
    }
    path = add_param(&path, "limit", &limit.to_string());
    format!("GET {}", add_param(&path, "fetch", "true"))
}

/// The query by a fixed vector a pod index is read with.
pub fn fixed_query(
    info: &IndexInfo,
    namespace: &str,
    top_k: usize,
    filter: Option<&J>,
) -> Result<J> {
    let Some(dims) = info
        .dimension
        .filter(|_| info.vector_type == VectorType::Dense)
    else {
        return Err(Error::Unsupported(format!(
            "el índice «{}» no lista sus ids y no tiene un vector denso con el que buscar",
            info.name
        )));
    };
    let mut v = vec![J::Num(0.into()); dims as usize];
    if let Some(first) = v.first_mut() {
        *first = J::Num(1.into());
    }
    let mut body: Obj = vec![
        ("vector".into(), J::Arr(v)),
        ("topK".into(), J::Num(top_k.clamp(1, QUERY_TOP).into())),
        ("includeValues".into(), J::Bool(true)),
        ("includeMetadata".into(), J::Bool(true)),
    ];
    if let Some(f) = filter {
        body.push(("filter".into(), f.clone()));
    }
    if !namespace.is_empty() {
        body.push(("namespace".into(), J::Str(namespace.to_string())));
    }
    Ok(J::Obj(body))
}

/// The note a pod index's read leaves.
pub fn pod_note(info: &IndexInfo, n: usize) -> String {
    format!(
        "Pinecone no lista los ids de un índice pod: se muestran los {n} registros de «{}» más cercanos a un vector fijo, no necesariamente todos.",
        info.name
    )
}

impl PineconeSession {
    /// One page of ids of namespace `ns` (`""`: the default one), and the
    /// next page's token.
    pub(crate) async fn list_page(
        &self,
        info: &IndexInfo,
        ns: &str,
        prefix: Option<&str>,
        limit: usize,
        token: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>)> {
        let mut path = add_param(
            "/vectors/list",
            "limit",
            &limit.clamp(1, LIST_PAGE).to_string(),
        );
        if !ns.is_empty() {
            path = add_param(&path, "namespace", ns);
        }
        if let Some(p) = prefix.filter(|p| !p.is_empty()) {
            path = add_param(&path, "prefix", p);
        }
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            path = add_param(&path, "paginationToken", t);
        }
        let answer = self.data_call(info, "GET", &path, None).await?;
        let ids = answer
            .get("vectors")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.get("id").and_then(J::as_str).map(str::to_string))
            .collect();
        let next = answer
            .at(&["pagination", "next"])
            .and_then(J::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        Ok((ids, next))
    }

    /// The records of `ids`, in that order (an id Pinecone doesn't have is
    /// left out).
    pub(crate) async fn fetch(&self, info: &IndexInfo, ns: &str, ids: &[String]) -> Result<Vec<J>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(FETCH_IDS) {
            let mut path = "/vectors/fetch".to_string();
            for id in chunk {
                path = add_param(&path, "ids", id);
            }
            if !ns.is_empty() {
                path = add_param(&path, "namespace", ns);
            }
            let answer = self.data_call(info, "GET", &path, None).await?;
            let found = answer.get("vectors").and_then(J::as_obj);
            for id in chunk {
                if let Some(r) = found.and_then(|m| m.iter().find(|(k, _)| k == id)) {
                    out.push(r.1.clone());
                }
            }
        }
        Ok(out)
    }

    /// The query by a fixed vector of a pod index: its records.
    pub(crate) async fn query_fixed(
        &self,
        info: &IndexInfo,
        ns: &str,
        top_k: usize,
        filter: Option<&J>,
    ) -> Result<Vec<J>> {
        let body = fixed_query(info, ns, top_k, filter)?;
        let answer = self
            .data_call(info, "POST", "/query", Some(&body.compact()))
            .await?;
        Ok(answer
            .get("matches")
            .and_then(J::as_arr)
            .map(|m| {
                m.iter()
                    .map(|r| match r {
                        // A match's score isn't the record's.
                        J::Obj(o) => {
                            J::Obj(o.iter().filter(|(k, _)| k != "score").cloned().collect())
                        }
                        other => other.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Up to `limit` records of namespace `ns`, by id from `token` on (the
    /// list's own token), and the next page's token. A pod index: the
    /// nearest records to a fixed vector, and a note.
    pub(crate) async fn read_records(
        &self,
        info: &IndexInfo,
        ns: &str,
        prefix: Option<&str>,
        limit: usize,
        token: Option<String>,
    ) -> Result<(Vec<J>, Option<String>, Option<String>)> {
        if !info.lists() {
            if prefix.is_some_and(|p| !p.is_empty()) || token.is_some() {
                return Err(Error::Unsupported(
                    "Pinecone no lista ni pagina los ids de un índice pod (solo los de serverless)"
                        .into(),
                ));
            }
            let records = self.query_fixed(info, ns, limit, None).await?;
            let note = pod_note(info, records.len());
            return Ok((records, None, Some(note)));
        }
        let (mut records, mut next) = (Vec::new(), token);
        loop {
            let want = limit.saturating_sub(records.len());
            if want == 0 {
                break;
            }
            let (ids, more) = self
                .list_page(info, ns, prefix, want.min(LIST_PAGE), next.as_deref())
                .await?;
            records.extend(self.fetch(info, ns, &ids).await?);
            next = more;
            if next.is_none() || ids.is_empty() {
                break;
            }
        }
        Ok((records, next, None))
    }

    /// The first records of the tab's namespace, for the index's columns.
    pub(crate) async fn sample(&self, info: &IndexInfo) -> Result<Vec<J>> {
        Ok(self
            .read_records(info, &self.namespace, None, crate::SAMPLE, None)
            .await?
            .0)
    }

    /// `POST …/vectors/fetch_by_metadata` where the server has none (a pod
    /// index, Pinecone Local): the records nearest to a fixed vector that
    /// pass the filter, up to its `limit` (every one when fewer match).
    pub(crate) async fn metadata_by_query(
        &self,
        info: &IndexInfo,
        routed: &Routed,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let body = J::parse(routed.body.as_deref().unwrap_or("{}"))
            .map_err(|e| Error::Query(format!("El cuerpo no es JSON: {e}")))?;
        if body.get("paginationToken").is_some() {
            return Err(Error::Unsupported(
                "este servidor de Pinecone no tiene fetch_by_metadata, y una búsqueda no pagina"
                    .into(),
            ));
        }
        let limit = body
            .get("limit")
            .and_then(J::as_u64)
            .map_or(LIST_PAGE, |l| l as usize);
        let ns = body
            .get("namespace")
            .map(J::text)
            .filter(|n| n != crate::index::DEFAULT_NAMESPACE)
            .unwrap_or_default();
        let records = self
            .query_fixed(info, &ns, limit, body.get("filter"))
            .await?;
        let recs: Vec<_> = records.iter().map(record).collect();
        push_records(out, &recs, Some(info), max_rows);
        out.warning(format!(
            "Este servidor de Pinecone (o un índice pod) no tiene fetch_by_metadata: se muestran los registros de «{}» que cumplen el filtro más cercanos a un vector fijo, hasta {} (todos, si son menos).",
            info.name,
            limit.min(QUERY_TOP)
        ));
        Ok(())
    }

    /// `GET …/vectors/list?fetch=true`: the listed ids' records as rows.
    pub(crate) async fn list_and_fetch(
        &self,
        info: &IndexInfo,
        routed: &Routed,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let limit = match param(&routed.path, "limit") {
            Some(l) => l.trim().parse::<usize>().map_err(|_| {
                Error::Query(format!("«limit» tiene que ser un número entero: «{l}»."))
            })?,
            None => LIST_PAGE,
        };
        let ns = param(&routed.path, "namespace").unwrap_or_default();
        let ns = if ns == crate::index::DEFAULT_NAMESPACE {
            String::new()
        } else {
            ns
        };
        let prefix = param(&routed.path, "prefix");
        let token = param(&routed.path, "paginationToken");
        let (records, next, note) = self
            .read_records(info, &ns, prefix.as_deref(), limit, token)
            .await?;
        let recs: Vec<_> = records.iter().map(record).collect();
        push_records(out, &recs, Some(info), max_rows);
        if let Some(n) = note {
            out.warning(n);
        }
        if let Some(t) = next {
            out.info(format!("Hay más: seguí con paginationToken={}", seg(&t)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browse_lists_and_fetches() {
        assert_eq!(
            browse_query("movies", "", 100),
            "GET /indexes/movies/vectors/list?limit=100&fetch=true"
        );
        assert_eq!(
            browse_query("movies", "tenant a", 50),
            "GET /indexes/movies/vectors/list?namespace=tenant%20a&limit=50&fetch=true"
        );
    }

    #[test]
    fn a_pod_index_is_read_by_a_fixed_vector() {
        let info = IndexInfo::parse(
            &J::parse(r#"{"name":"p","dimension":3,"metric":"cosine","host":"h","spec":{"pod":{}},"status":{"ready":true}}"#)
                .unwrap(),
        );
        assert!(!info.lists());
        assert_eq!(
            fixed_query(&info, "en", 5000, None).unwrap().compact(),
            r#"{"vector":[1,0,0],"topK":1000,"includeValues":true,"includeMetadata":true,"namespace":"en"}"#
        );
        let f = J::parse(r#"{"genre":{"$eq":"x"}}"#).unwrap();
        assert!(fixed_query(&info, "", 3, Some(&f))
            .unwrap()
            .compact()
            .contains(r#""topK":3,"includeValues":true,"includeMetadata":true,"filter":{"genre":{"$eq":"x"}}"#));
        assert!(pod_note(&info, 3).contains("pod"));
    }
}
