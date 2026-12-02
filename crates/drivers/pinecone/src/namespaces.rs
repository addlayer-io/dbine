//! A database of the tree is a namespace, in every index. This module is
//! what the database-level calls do with one:
//!
//! - its properties: its records in each index (the stats), and where the
//!   server describes namespaces (API 2025-10 and later, serverless), its
//!   size and its indexed fields (`GET /namespaces/<namespace>`);
//! - creating it: `POST /namespaces` in every serverless index (API 2025-10
//!   and later; a pod index makes a namespace when its first record is
//!   written);
//! - dropping it: `DELETE /namespaces/<namespace>` in every index that has
//!   it, or, where the server has no such call (pod indexes, Pinecone
//!   Local), deleting all its records, which is the same in Pinecone.
//!
//! A namespace has no settings to change after it's made.

use crate::index::{seg, Deployment, IndexInfo, DEFAULT_NAMESPACE};
use crate::monitor::namespaces;
use crate::PineconeSession;
use dbine_driver::{DatabaseProperties, Error, PropertyInfo, Result};
use dbine_driver_elasticsearch::json::J;
use std::sync::Arc;

/// What one index says about the namespace.
pub struct InIndex {
    pub index: String,
    /// Its records, from the stats.
    pub records: u64,
    /// `GET /namespaces/<namespace>`, where the server has it.
    pub described: Option<J>,
}

fn info(group: &str, label: &str, value: String) -> PropertyInfo {
    PropertyInfo {
        group: group.into(),
        label: label.into(),
        value,
    }
}

pub fn properties(namespace: &str, found: &[InIndex]) -> DatabaseProperties {
    let mut p = DatabaseProperties::default();
    p.info
        .push(info("", "Namespace", api_name(namespace).to_string()));
    p.info.push(info("", "Índices", found.len().to_string()));
    p.info.push(info(
        "",
        "Registros",
        found.iter().map(|f| f.records).sum::<u64>().to_string(),
    ));
    for f in found {
        let group = format!("Índice «{}»", f.index);
        p.info
            .push(info(&group, "Registros", f.records.to_string()));
        let Some(d) = &f.described else {
            continue;
        };
        if let Some(b) = d.get("size_bytes").and_then(J::as_u64) {
            p.info.push(info(&group, "Tamaño", format!("{b} bytes")));
        }
        if let Some(fields) = d.at(&["indexed_fields", "fields"]).and_then(J::as_arr) {
            let names: Vec<String> = fields.iter().map(J::text).collect();
            p.info
                .push(info(&group, "Campos indexados", names.join(", ")));
        }
        if let Some(s) = d.get("schema").filter(|s| s.as_obj().is_some()) {
            p.info.push(info(&group, "Esquema", s.compact()));
        }
    }
    p
}

/// The namespace's name as Pinecone's paths take it (`__default__` for the
/// default one).
pub fn api_name(namespace: &str) -> &str {
    if namespace.is_empty() {
        DEFAULT_NAMESPACE
    } else {
        namespace
    }
}

/// Pinecone's namespaces API is serverless's (and BYOC's).
fn has_namespaces_api(i: &IndexInfo) -> bool {
    i.deployment != Deployment::Pod
}

impl PineconeSession {
    /// An index's namespace aliases, `(alias, namespace)` (API 2026-07,
    /// paged).
    pub(crate) async fn aliases_of(&self, info: &IndexInfo) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..crate::backup::MAX_PAGES {
            let answer = self
                .data_call(
                    info,
                    "GET",
                    &crate::backup::page_path("/namespace-aliases", token.as_deref()),
                    None,
                )
                .await?;
            for a in answer
                .get("namespace_aliases")
                .and_then(J::as_arr)
                .unwrap_or_default()
            {
                if let (Some(n), Some(t)) = (a.get("name"), a.get("target_namespace")) {
                    out.push((n.text(), t.text()));
                }
            }
            token = crate::backup::next_token(&answer);
            if token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    fn may_write(&self, refusal: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(refusal.into()));
        }
        Ok(())
    }

    /// The ready indexes whose stats list `ns` (`""`: the default one),
    /// with its records there.
    async fn holding(&self, ns: &str) -> Result<Vec<(Arc<IndexInfo>, u64)>> {
        let indexes = self.list_indexes().await?;
        let (stats, _) = self.all_stats(&indexes).await;
        let wanted = api_name(ns);
        Ok(indexes
            .iter()
            .filter_map(|i| {
                let (_, st) = stats.iter().find(|(n, _)| *n == i.name)?;
                let (_, n) = namespaces(st).into_iter().find(|(n, _)| n == wanted)?;
                Some((i.clone(), n))
            })
            .collect())
    }

    pub(crate) async fn namespace_properties(&self, database: &str) -> Result<DatabaseProperties> {
        let ns = crate::namespace_of(Some(database));
        let mut found = Vec::new();
        for (i, records) in self.holding(&ns).await? {
            let described = if has_namespaces_api(&i) {
                self.data_call(
                    &i,
                    "GET",
                    &format!("/namespaces/{}", seg(api_name(&ns))),
                    None,
                )
                .await
                .ok()
            } else {
                None
            };
            found.push(InIndex {
                index: i.name.clone(),
                records,
                described,
            });
        }
        Ok(properties(&ns, &found))
    }

    /// `POST /namespaces` in every serverless index.
    pub(crate) async fn create_namespace(&self, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name == DEFAULT_NAMESPACE || name.chars().any(char::is_control) {
            return Err(Error::Query(format!(
                "«{name}» no es un nombre de namespace nuevo: no puede estar vacío ni ser __default__, que ya existe en cada índice."
            )));
        }
        self.may_write("Conexión de solo lectura: no se puede crear el namespace.")?;
        let indexes = self.list_indexes().await?;
        let targets: Vec<&Arc<IndexInfo>> = indexes
            .iter()
            .filter(|i| i.ready && has_namespaces_api(i))
            .collect();
        if targets.is_empty() {
            return Err(Error::Query(
                "No hay índices serverless listos en el proyecto: Pinecone crea un namespace al escribir su primer registro."
                    .into(),
            ));
        }
        let body = J::Obj(vec![("name".into(), J::Str(name.into()))]).compact();
        let (mut made, mut missing, mut failed) = (0, 0, Vec::new());
        for i in targets {
            match self.data_call(i, "POST", "/namespaces", Some(&body)).await {
                Ok(_) => made += 1,
                Err(e) if crate::transfer::no_endpoint(&e) => missing += 1,
                Err(e) => failed.push(format!("{}: {e}", i.name)),
            }
        }
        if made == 0 && failed.is_empty() && missing > 0 {
            return Err(Error::Unsupported(
                "Este servidor no crea namespaces vacíos (lo hace la API 2025-10 y posteriores, en índices serverless; Pinecone Local no): Pinecone crea uno al escribir su primer registro."
                    .into(),
            ));
        }
        if !failed.is_empty() {
            return Err(Error::Query(format!(
                "No se pudo crear el namespace en {}",
                failed.join("; ")
            )));
        }
        Ok(())
    }

    /// `DELETE /namespaces/<ns>` where the index has the call, else all its
    /// records, in every index that has it.
    pub(crate) async fn drop_namespace(&self, name: &str) -> Result<()> {
        let ns = crate::namespace_of(Some(name));
        if ns.is_empty() {
            return Err(Error::Query(
                "El namespace por defecto no se borra: es de cada índice. Sus registros se borran con POST /indexes/<índice>/vectors/delete y {\"deleteAll\": true}."
                    .into(),
            ));
        }
        self.may_write("Conexión de solo lectura: no se puede borrar el namespace.")?;
        let holding = self.holding(&ns).await?;
        if holding.is_empty() {
            // An alias (API 2026-07) is dropped as an alias: its namespace stays.
            let mut dropped = false;
            if self.speaks_documents() {
                for i in self.list_indexes().await?.iter().filter(|i| i.ready) {
                    let has = self
                        .aliases_of(i)
                        .await
                        .is_ok_and(|a| a.iter().any(|(n, _)| *n == ns));
                    if has {
                        self.data_call(
                            i,
                            "DELETE",
                            &format!("/namespace-aliases/{}", seg(&ns)),
                            None,
                        )
                        .await?;
                        dropped = true;
                    }
                }
            }
            if dropped {
                return Ok(());
            }
            return Err(Error::Query(format!(
                "Ningún índice tiene el namespace «{ns}»."
            )));
        }
        let all = J::Obj(vec![
            ("deleteAll".into(), J::Bool(true)),
            ("namespace".into(), J::Str(ns.clone())),
        ])
        .compact();
        let mut failed = Vec::new();
        for (i, _) in &holding {
            let by_api = if has_namespaces_api(i) {
                self.data_call(i, "DELETE", &format!("/namespaces/{}", seg(&ns)), None)
                    .await
            } else {
                Err(Error::Query("HTTP 404".into()))
            };
            let r = match by_api {
                Err(e) if crate::transfer::no_endpoint(&e) => self
                    .data_call(i, "POST", "/vectors/delete", Some(&all))
                    .await
                    .map(|_| ()),
                r => r.map(|_| ()),
            };
            if let Err(e) = r {
                failed.push(format!("{}: {e}", i.name));
            }
        }
        if !failed.is_empty() {
            return Err(Error::Query(format!(
                "No se pudo borrar el namespace en {}",
                failed.join("; ")
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{self, Mock};
    use dbine_driver::Error;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn the_properties_of_a_namespace() {
        let p = properties(
            "en",
            &[
                InIndex {
                    index: "movies".into(),
                    records: 20000,
                    described: Some(j(
                        r#"{"name":"en","record_count":20000,"size_bytes":4096,"indexed_fields":{"fields":["genre","year"]},"schema":{"fields":{"genre":{"filterable":true},"year":{"filterable":true}}}}"#,
                    )),
                },
                InIndex {
                    index: "films".into(),
                    records: 5,
                    described: None,
                },
            ],
        );
        assert!(p.fields.is_empty());
        let has = |g: &str, l: &str, v: &str| {
            p.info
                .iter()
                .any(|i| i.group == g && i.label == l && i.value == v)
        };
        assert!(has("", "Namespace", "en"), "{:?}", p.info);
        assert!(has("", "Índices", "2"));
        assert!(has("", "Registros", "20005"));
        assert!(has("Índice «movies»", "Registros", "20000"));
        assert!(has("Índice «movies»", "Tamaño", "4096 bytes"));
        assert!(has("Índice «movies»", "Campos indexados", "genre, year"));
        assert!(has("Índice «films»", "Registros", "5"));
        assert_eq!(api_name(""), "__default__");
        assert_eq!(api_name("en"), "en");
    }

    /// Two serverless indexes that both have `en`, and a pod one that has it too.
    async fn stand_in(namespaces_api: bool) -> Mock {
        mock::serve(move |host, r| {
            let ok = |b: &str| (200, b.to_string());
            match (r.method.as_str(), r.path.as_str()) {
                ("GET", "/indexes") => ok(&format!(
                    r#"{{"indexes":[{},{},{}]}}"#,
                    mock::serverless("movies", host),
                    mock::serverless("books", host),
                    mock::pod("films", host)
                )),
                ("POST", "/describe_index_stats") => ok(
                    r#"{"namespaces":{"":{"vectorCount":1},"en":{"vectorCount":3}},"totalVectorCount":4}"#,
                ),
                ("POST", "/namespaces") if namespaces_api => ok(r#"{"name":"fr","record_count":0}"#),
                ("GET", "/namespaces/en") if namespaces_api => {
                    ok(r#"{"name":"en","record_count":3,"size_bytes":10}"#)
                }
                ("DELETE", "/namespaces/en") if namespaces_api => ok("{}"),
                ("POST", "/vectors/delete") => ok("{}"),
                _ => (404, r#"{"code":5,"message":"Not Found"}"#.into()),
            }
        })
        .await
    }

    #[tokio::test]
    async fn a_namespace_is_made_in_every_serverless_index() {
        let m = stand_in(true).await;
        let s = m.session(false, None).await;
        s.create_namespace("fr").await.unwrap();
        let made = m.sent("POST", "/namespaces");
        assert_eq!(made.len(), 2, "{:?}", m.seen());
        assert!(made.iter().all(|r| r.body == r#"{"name":"fr"}"#));
        // The default one, an empty name, and a read-only connection are refused.
        for bad in ["", "__default__", " "] {
            assert!(s.create_namespace(bad).await.is_err(), "{bad:?}");
        }
        let ro = m.session(true, None).await;
        assert!(ro.create_namespace("de").await.is_err());
        assert_eq!(m.sent("POST", "/namespaces").len(), 2);
    }

    #[tokio::test]
    async fn without_the_namespaces_api_it_says_how_pinecone_makes_one() {
        let m = stand_in(false).await;
        let s = m.session(false, None).await;
        let e = s.create_namespace("fr").await.unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.contains("primer registro")),
            "{e:?}"
        );
    }

    #[tokio::test]
    async fn a_namespace_is_dropped_where_it_is() {
        let m = stand_in(true).await;
        let s = m.session(false, None).await;
        s.drop_namespace("en").await.unwrap();
        // The serverless ones by the namespaces API; the pod one by deleting its records.
        assert_eq!(m.sent("DELETE", "/namespaces/en").len(), 2);
        let deletes = m.sent("POST", "/vectors/delete");
        assert_eq!(deletes.len(), 1, "{:?}", m.seen());
        assert_eq!(deletes[0].body, r#"{"deleteAll":true,"namespace":"en"}"#);
        // A server without the namespaces API: every one by its records.
        let m = stand_in(false).await;
        let s = m.session(false, None).await;
        s.drop_namespace("en").await.unwrap();
        assert_eq!(m.sent("POST", "/vectors/delete").len(), 3);
        // Nobody has it; the default one isn't dropped; read-only refuses.
        assert!(s.drop_namespace("nope").await.is_err());
        assert!(s.drop_namespace("__default__").await.is_err());
        let ro = m.session(true, None).await;
        assert!(ro.drop_namespace("en").await.is_err());
        assert_eq!(m.sent("POST", "/vectors/delete").len(), 3);
    }

    #[tokio::test]
    async fn the_session_reads_each_index_about_the_namespace() {
        let m = stand_in(true).await;
        let s = m.session(false, None).await;
        let p = s.namespace_properties("en").await.unwrap();
        assert!(p
            .info
            .iter()
            .any(|i| i.label == "Registros" && i.value == "9" && i.group.is_empty()));
        assert!(p
            .info
            .iter()
            .any(|i| i.group == "Índice «movies»" && i.label == "Tamaño"));
        assert_eq!(m.sent("GET", "/namespaces/en").len(), 2);
    }

    #[tokio::test]
    async fn an_alias_is_a_database_too_and_is_dropped_as_one() {
        use dbine_driver::Session;
        let m = mock::serve(|host, r| {
            let ok = |b: &str| (200, b.to_string());
            match (r.method.as_str(), r.path.split('?').next().unwrap_or_default(), r.version.as_str()) {
                ("GET", "/indexes", _) => ok(&format!(r#"{{"indexes":[{}]}}"#, mock::serverless("movies", host))),
                ("POST", "/describe_index_stats", _) => ok(r#"{"namespaces":{"en":{"vectorCount":3}},"totalVectorCount":3}"#),
                ("GET", "/namespace-aliases", "2026-07") => ok(
                    r#"{"namespace_aliases":[{"name":"english","target_namespace":"en","created_at":"x","updated_at":"x"}],"total_count":1}"#,
                ),
                ("DELETE", "/namespace-aliases/english", "2026-07") => ok("{}"),
                _ => (404, "Not Found".into()),
            }
        })
        .await;
        let mut s: Box<dyn Session> = Box::new(m.session(false, None).await);
        assert_eq!(
            s.list_databases().await.unwrap(),
            ["__default__", "en", "english"]
        );
        s.drop_database("english").await.unwrap();
        assert_eq!(m.sent("DELETE", "/namespace-aliases/english").len(), 1);
        assert!(
            m.sent("DELETE", "/namespaces").is_empty()
                && m.sent("POST", "/vectors/delete").is_empty()
        );
    }
}
