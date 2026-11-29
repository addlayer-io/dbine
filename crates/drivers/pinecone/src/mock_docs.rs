//! A Pinecone of document indexes for the unit tests (API 2026-07), with
//! state: indexes are made, described and deleted on the control plane,
//! and each one's documents are upserted, listed, fetched (by ids or by a
//! filter of `$eq` / `$in` / `$ne`), updated and deleted on its host. Two
//! indexes can live at once: the first answers on `127.0.0.1:<port>`, the
//! second on `localhost:<port>` (the same server, told apart by `Host`).
//! It also answers a vector index's stats and the conversion of an index.

use crate::mock::{self, Mock};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

type Docs = BTreeMap<String, BTreeMap<String, J>>;

#[derive(Default)]
pub struct Store {
    /// name → (description, namespace → id → document).
    pub indexes: BTreeMap<String, (J, Docs)>,
    /// The conversion jobs started.
    pub conversions: Vec<J>,
}

fn j(s: &str) -> J {
    J::parse(s).unwrap()
}

fn get<'a>(o: &'a J, k: &str) -> Option<&'a J> {
    o.get(k)
}

fn description(name: &str, host: &str, schema: &J) -> J {
    j(&format!(
        r#"{{"name":"{name}","host":"{host}","status":{{"ready":true,"state":"Ready"}},"deployment":{{"deployment_type":"managed","cloud":"aws","region":"us-east-1"}},"schema":{},"deletion_protection":"disabled"}}"#,
        schema.compact()
    ))
}

/// A document's match of a filter (`{"f": v}`, `$eq`, `$ne`, `$in`).
fn matches(doc: &J, filter: &J) -> bool {
    filter.as_obj().is_some_and(|o| {
        o.iter().all(|(k, cond)| {
            let v = doc.get(k);
            match cond {
                J::Obj(ops) => ops.iter().all(|(op, x)| match op.as_str() {
                    "$eq" => v == Some(x),
                    "$ne" => v != Some(x),
                    "$in" => x.as_arr().is_some_and(|a| v.is_some_and(|v| a.contains(v))),
                    _ => false,
                }),
                other => v == Some(other),
            }
        })
    })
}

/// One page of `items` from `token` (an offset), and the next token.
fn page<T: Clone>(items: &[T], token: Option<&J>, limit: usize) -> (Vec<T>, Option<String>) {
    let from: usize = token.map(J::text).and_then(|t| t.parse().ok()).unwrap_or(0);
    let to = (from + limit).min(items.len());
    let next = (to < items.len()).then(|| to.to_string());
    (items[from.min(to)..to].to_vec(), next)
}

fn with_next(mut o: Obj, next: Option<String>) -> String {
    if let Some(n) = next {
        o.push((
            "pagination".into(),
            J::Obj(vec![("next".into(), J::Str(n))]),
        ));
    }
    J::Obj(o).compact()
}

/// Starts it with `indexes`: `(name, its schema)`.
pub async fn serve(indexes: &[(&str, &str)]) -> (Mock, Arc<Mutex<Store>>) {
    let store: Arc<Mutex<Store>> = Arc::default();
    let s = store.clone();
    let m = mock::serve(move |host, r| answer(&s, host, r)).await;
    let port = m.url.rsplit(':').next().unwrap().to_string();
    {
        let mut st = store.lock().unwrap();
        for (i, (name, schema)) in indexes.iter().enumerate() {
            let h = host_of(i, &port);
            st.indexes.insert(
                name.to_string(),
                (description(name, &h, &j(schema)), Docs::new()),
            );
        }
    }
    (m, store)
}

fn host_of(i: usize, port: &str) -> String {
    if i == 0 {
        format!("127.0.0.1:{port}")
    } else {
        format!("localhost:{port}")
    }
}

fn answer(store: &Arc<Mutex<Store>>, host: &str, r: &mock::Seen) -> (u16, String) {
    let mut st = store.lock().unwrap();
    let port = host.rsplit(':').next().unwrap_or_default().to_string();
    let body = J::parse(&r.body).unwrap_or(J::Obj(Vec::new()));
    let path = r.path.split('?').next().unwrap_or_default().to_string();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let not_found = (
        404,
        r#"{"error":{"code":"NOT_FOUND","message":"not found"},"status":404}"#.to_string(),
    );
    match (r.method.as_str(), segs.as_slice()) {
        ("GET", ["indexes"]) => {
            let list: Vec<J> = st.indexes.values().map(|(d, _)| d.clone()).collect();
            (
                200,
                J::Obj(vec![("indexes".into(), J::Arr(list))]).compact(),
            )
        }
        ("GET", ["indexes", n]) => match st.indexes.get(*n) {
            Some((d, _)) => (200, d.compact()),
            None => not_found,
        },
        ("POST", ["indexes"]) => {
            let name = get(&body, "name").map(J::text).unwrap_or_default();
            let h = host_of(st.indexes.len(), &port);
            let d = description(&name, &h, get(&body, "schema").unwrap_or(&J::Null));
            st.indexes.insert(name, (d.clone(), Docs::new()));
            (201, d.compact())
        }
        ("POST", ["indexes", n, "convert"]) => {
            let job = j(&format!(
                r#"{{"conversion_job_id":"cj-{}","source_index_name":"{n}","source_index_id":"s","target_index_name":"{}","target_index_id":"t","status":"Pending","created_at":"2026-11-29T10:00:00Z"}}"#,
                st.conversions.len() + 1,
                get(&body, "name").map(J::text).unwrap_or_default()
            ));
            st.conversions.push(job.clone());
            (
                202,
                format!(
                    r#"{{"conversion_job_id":"{}","index_id":"t"}}"#,
                    job.get("conversion_job_id").unwrap().text()
                ),
            )
        }
        ("GET", ["conversion-jobs"]) => (
            200,
            J::Obj(vec![("data".into(), J::Arr(st.conversions.clone()))]).compact(),
        ),
        ("DELETE", ["indexes", n]) => match st.indexes.remove(*n) {
            Some(_) => (202, String::new()),
            None => not_found,
        },
        _ => {
            // The data plane: the index whose host was asked.
            let Some((_, docs)) = st
                .indexes
                .values_mut()
                .find(|(d, _)| d.get("host").map(J::text).as_deref() == Some(r.host.as_str()))
            else {
                return not_found;
            };
            data(docs, r.method.as_str(), &segs, &body).unwrap_or(not_found)
        }
    }
}

fn data(docs: &mut Docs, method: &str, segs: &[&str], body: &J) -> Option<(u16, String)> {
    let ok = |s: String| Some((200, s));
    match (method, segs) {
        ("POST", ["describe_index_stats"]) => {
            let ns: Obj = docs
                .iter()
                .map(|(n, d)| {
                    (
                        if n == "__default__" {
                            String::new()
                        } else {
                            n.clone()
                        },
                        J::Obj(vec![("vectorCount".into(), J::Num(d.len().into()))]),
                    )
                })
                .collect();
            let total: usize = docs.values().map(BTreeMap::len).sum();
            ok(J::Obj(vec![
                ("namespaces".into(), J::Obj(ns)),
                ("totalVectorCount".into(), J::Num(total.into())),
            ])
            .compact())
        }
        ("POST", ["namespaces", ns, "documents", op]) => {
            let space = docs.entry(ns.to_string()).or_default();
            match *op {
                "upsert" => {
                    let list = body
                        .get("documents")
                        .and_then(J::as_arr)
                        .unwrap_or_default();
                    for d in list {
                        space.insert(d.get("_id")?.text(), d.clone());
                    }
                    ok(format!(r#"{{"upserted_count":{}}}"#, list.len()))
                }
                "list" => {
                    let ids: Vec<String> = space.keys().cloned().collect();
                    let limit = body.get("limit").and_then(J::as_u64).unwrap_or(100) as usize;
                    let (p, next) = page(&ids, body.get("pagination_token"), limit);
                    let docs: Vec<J> = p
                        .into_iter()
                        .map(|i| J::Obj(vec![("_id".into(), J::Str(i))]))
                        .collect();
                    ok(with_next(vec![("documents".into(), J::Arr(docs))], next))
                }
                "fetch" => {
                    let (found, next): (Vec<J>, Option<String>) = match body.get("ids") {
                        Some(ids) => (
                            ids.as_arr()?
                                .iter()
                                .filter_map(|i| space.get(&i.text()).cloned())
                                .collect(),
                            None,
                        ),
                        None => {
                            let f = body.get("filter")?;
                            let all: Vec<J> =
                                space.values().filter(|d| matches(d, f)).cloned().collect();
                            let limit =
                                body.get("limit").and_then(J::as_u64).unwrap_or(100) as usize;
                            page(&all, body.get("pagination_token"), limit)
                        }
                    };
                    let map: Obj = found
                        .into_iter()
                        .map(|d| (d.get("_id").map(J::text).unwrap_or_default(), d))
                        .collect();
                    ok(with_next(vec![("documents".into(), J::Obj(map))], next))
                }
                "update" => {
                    let mut n = 0;
                    for u in body
                        .get("documents")
                        .and_then(J::as_arr)
                        .unwrap_or_default()
                    {
                        let id = u.get("_id")?.text();
                        let Some(J::Obj(d)) = space.get_mut(&id) else {
                            continue;
                        };
                        n += 1;
                        for (k, v) in u.as_obj()? {
                            match k.as_str() {
                                "_id" => {}
                                "_remove_fields" => {
                                    let gone: Vec<String> =
                                        v.as_arr()?.iter().map(J::text).collect();
                                    d.retain(|(f, _)| !gone.contains(f));
                                }
                                _ => match d.iter_mut().find(|(f, _)| f == k) {
                                    Some(slot) => slot.1 = v.clone(),
                                    None => d.push((k.clone(), v.clone())),
                                },
                            }
                        }
                    }
                    ok(format!(r#"{{"matched_records":{n}}}"#))
                }
                "delete" => {
                    let before = space.len();
                    if body.get("delete_all").and_then(J::as_bool) == Some(true) {
                        space.clear();
                    } else if let Some(ids) = body.get("ids").and_then(J::as_arr) {
                        for i in ids {
                            space.remove(&i.text());
                        }
                    } else if let Some(f) = body.get("filter") {
                        space.retain(|_, d| !matches(d, f));
                    }
                    ok(format!(r#"{{"matched_records":{}}}"#, before - space.len()))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// The documents of `index` in `ns`, by id.
pub fn docs_of(store: &Arc<Mutex<Store>>, index: &str, ns: &str) -> BTreeMap<String, J> {
    store
        .lock()
        .unwrap()
        .indexes
        .get(index)
        .and_then(|(_, d)| d.get(ns).cloned())
        .unwrap_or_default()
}
