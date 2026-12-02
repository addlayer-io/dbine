//! Dropping a collection without leaving its lists behind.
//!
//! Chroma's own server (seen on 1.4.4; Chroma Cloud isn't known to) keeps
//! list-valued metadata in a table of its SQLite of its own
//! (`embedding_metadata_array`), and dropping a collection leaves its rows
//! there: the next records of any collection take the same internal ids and
//! show those lists as theirs. Deleting the records first leaves nothing
//! behind, and only a record that holds a list has rows there.
//!
//! So DBine's own drops of a collection (`table_ddl`, which the tree, the
//! designer and a clone that replaces use; schema sync; a fork's delete; the
//! health checks' fix) write [`request`], `DELETE /collections/<c>` with
//! [`MARKER`]. The session takes the marker off and first deletes the
//! records that hold a list ([`ChromaSession::records_before_drop`]). A
//! `DELETE` without it, as someone writes it in the console, goes as it is.
//! Dropping a database does the same for each of its collections.
//!
//! Which drops need that pass ([`needs_record_pass`]): the schema can't
//! tell a list from a value, since Chroma records a list under its
//! elements' type (`tags: ["a"]` is a `string` key), but it does say whether
//! a collection has any metadata key at all that could hold one
//! ([`may_hold_lists`]). A collection without one, or on Chroma Cloud, is
//! dropped at once, as before. The pass reads the records' metadata only (no
//! documents or embeddings), page by page, then deletes those holding a list
//! in batches; a delete that fails stops the drop.

use crate::collection::Info;
use crate::edit::DELETE_BATCH;
use crate::paths::seg;
use crate::transfer::KEY_PAGE;
use crate::{local_only, ChromaSession};
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::J;

/// The query parameter of DBine's own drop of a collection. Chroma never
/// sees it.
pub const MARKER: &str = "dbine_records_first";

/// DBine's drop of collection `name`.
pub fn request(name: &str) -> String {
    format!("DELETE /collections/{}?{MARKER}=true", seg(name))
}

/// `path` without [`MARKER`], when it has it.
pub fn take_marker(path: &str) -> Option<String> {
    let (head, query) = path.split_once('?')?;
    let is_marker = |kv: &&str| kv.split('=').next() == Some(MARKER);
    if !query.split('&').any(|kv| is_marker(&kv)) {
        return None;
    }
    let rest: Vec<&str> = query
        .split('&')
        .filter(|kv| !kv.is_empty() && !is_marker(kv))
        .collect();
    Some(if rest.is_empty() {
        head.to_string()
    } else {
        format!("{head}?{}", rest.join("&"))
    })
}

/// Which Chroma a collection is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    /// Chroma's own server: it answers that it doesn't implement what only
    /// Chroma Cloud has.
    Own,
    Cloud,
    /// The probe failed otherwise: it may be Chroma's own.
    Unknown,
}

/// The value types a metadata list can have: Chroma records a list under
/// its elements' type.
const LIST_ELEMENTS: &[&str] = &["string", "int", "float", "bool"];

/// Whether the collection of `info` may have records with a list: a
/// metadata key in its schema with a type a list's elements can have. With
/// no schema to read (a Chroma before 1.x), it may.
pub fn may_hold_lists(info: &J) -> bool {
    let Some(J::Obj(keys)) = info.at(&["schema", "keys"]) else {
        return true;
    };
    keys.iter().any(|(k, types)| {
        !k.starts_with('#')
            && LIST_ELEMENTS
                .iter()
                .any(|t| types.get(t).is_some_and(|v| !matches!(v, J::Null)))
    })
}

/// Whether DBine's drop of the collection of `info`, on `server`, deletes
/// the records that hold a list first.
pub fn needs_record_pass(info: &J, server: Server) -> bool {
    server != Server::Cloud && may_hold_lists(info)
}

/// Whether a record's metadata holds a list.
pub fn holds_list(metadata: &J) -> bool {
    metadata
        .as_obj()
        .is_some_and(|m| m.iter().any(|(_, v)| matches!(v, J::Arr(_))))
}

/// The ids of the records of a `get` page whose metadata holds a list.
pub fn ids_with_lists(page: &J) -> Vec<J> {
    let ids = page.get("ids").and_then(J::as_arr).unwrap_or_default();
    let metadatas = page
        .get("metadatas")
        .and_then(J::as_arr)
        .unwrap_or_default();
    ids.iter()
        .zip(metadatas)
        .filter(|(_, m)| holds_list(m))
        .map(|(id, _)| id.clone())
        .collect()
}

/// The server's own words of an error.
fn said(e: &Error) -> String {
    match e {
        Error::Query(m) => m.clone(),
        other => other.to_string(),
    }
}

/// Why the drop of collection `name` didn't happen: its records couldn't be
/// read.
pub fn unread(name: &str, e: &Error) -> String {
    format!(
        "No se borró la colección «{name}»: no se pudieron leer sus registros para borrar antes los que tienen listas en los metadatos. Sin ese paso, el servidor propio de Chroma deja esas listas huérfanas y aparecen en registros de otras colecciones. Lo que dijo el servidor: {}",
        said(e)
    )
}

/// Why the drop of collection `name` didn't happen: deleting its records
/// with a list failed after `deleted` of `total`.
pub fn half_deleted(name: &str, deleted: u64, total: usize, e: &Error) -> String {
    format!(
        "No se borró la colección «{name}»: falló el borrado de sus registros con listas en los metadatos, que van antes para que el servidor propio de Chroma no deje esas listas huérfanas. Se borraron {deleted} de {total}, y esos no vuelven: Chroma no tiene transacciones. Lo que dijo el servidor: {}",
        said(e)
    )
}

/// What the run says when the records of collection `name` with a list
/// went first.
pub fn deleted_first(name: &str, n: u64) -> String {
    let what = if n == 1 {
        "se borró su registro con listas".to_string()
    } else {
        format!("se borraron sus {n} registros con listas")
    };
    format!(
        "Antes de borrar la colección «{name}» {what} en los metadatos: si no, el servidor propio de Chroma deja esas listas huérfanas y aparecen en registros de otras colecciones."
    )
}

impl ChromaSession {
    /// Chroma's own server or Chroma Cloud, by what collection `id` (under
    /// `collections`) answers to what only Chroma Cloud has, as the
    /// monitor's reads tell them apart.
    async fn server_of(&self, collections: &str, id: &str) -> Server {
        match self
            .call("GET", &format!("{collections}/{id}/indexing_status"), None)
            .await
        {
            Ok(_) => Server::Cloud,
            Err(e) if local_only(&e) => Server::Own,
            Err(_) => Server::Unknown,
        }
    }

    /// Before DBine drops the collection of `info` (under `collections`):
    /// deletes its records that hold a list, when [`needs_record_pass`].
    /// `server`: what an earlier collection of the same drop found, or
    /// `None`. How many it deleted; an error is a whole sentence that says
    /// the collection wasn't dropped.
    pub(crate) async fn records_before_drop(
        &self,
        collections: &str,
        info: &Info,
        server: &mut Option<Server>,
    ) -> Result<u64> {
        // No key to hold a list: no probe either.
        if !may_hold_lists(&info.raw) {
            return Ok(0);
        }
        let on = match *server {
            Some(s) => s,
            None => *server.insert(self.server_of(collections, &info.id).await),
        };
        if !needs_record_pass(&info.raw, on) {
            return Ok(0);
        }
        let base = format!("{collections}/{}", info.id);
        let mut ids = Vec::new();
        let mut offset = 0usize;
        loop {
            let body =
                format!(r#"{{"include":["metadatas"],"limit":{KEY_PAGE},"offset":{offset}}}"#);
            let page = self
                .call("POST", &format!("{base}/get"), Some(&body))
                .await
                .map_err(|e| Error::Query(unread(&info.name, &e)))?;
            let n = page.get("ids").and_then(J::as_arr).map_or(0, <[J]>::len);
            ids.extend(ids_with_lists(&page));
            if n < KEY_PAGE {
                break;
            }
            offset += n;
        }
        let mut deleted = 0u64;
        for chunk in ids.chunks(DELETE_BATCH) {
            let body = J::Obj(vec![("ids".into(), J::Arr(chunk.to_vec()))]).compact();
            self.call("POST", &format!("{base}/delete"), Some(&body))
                .await
                .map_err(|e| Error::Query(half_deleted(&info.name, deleted, ids.len(), &e)))?;
            deleted += chunk.len() as u64;
        }
        Ok(deleted)
    }

    /// Before DBine drops `database`: the same pass for each of its
    /// collections.
    pub(crate) async fn records_before_database_drop(&self, database: &str) -> Result<()> {
        let collections = self.collections_in(database);
        let mut server = None;
        for c in self.listed(database).await? {
            let Some(info) = Info::from_json(&c.info) else {
                continue;
            };
            self.records_before_drop(&collections, &info, &mut server)
                .await
                .map_err(|e| {
                    Error::Query(format!(
                        "No se borró la base de datos «{database}». {}",
                        said(&e)
                    ))
                })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    /// A collection's info with these schema keys.
    fn with_keys(keys: &str) -> J {
        j(&format!(
            r#"{{"id":"x","name":"docs","schema":{{"defaults":{{}},"keys":{keys}}}}}"#
        ))
    }

    const OWN_KEYS: &str = r##"{"#document":{"string":{"fts_index":{"enabled":true,"config":{}}}},
        "#embedding":{"float_list":{"vector_index":{"enabled":true,"config":{}}}}}"##;

    #[test]
    fn dbines_drop_carries_the_marker_and_the_session_takes_it_off() {
        assert_eq!(
            request("docs"),
            "DELETE /collections/docs?dbine_records_first=true"
        );
        let path = "/api/v2/tenants/t/databases/d/collections/docs";
        assert_eq!(
            take_marker(&format!("{path}?dbine_records_first=true")).as_deref(),
            Some(path)
        );
        // Other parameters stay.
        assert_eq!(
            take_marker(&format!("{path}?a=1&dbine_records_first=true&b=2")).as_deref(),
            Some(format!("{path}?a=1&b=2").as_str())
        );
        // What someone writes by hand goes as it is.
        assert_eq!(take_marker(path), None);
        assert_eq!(take_marker(&format!("{path}?a=1")), None);
        assert_eq!(take_marker(&format!("{path}?dbine_records=1")), None);
        // A name Chroma takes as it is goes so.
        assert_eq!(
            request("my-docs.v2"),
            "DELETE /collections/my-docs.v2?dbine_records_first=true"
        );
    }

    #[test]
    fn which_collections_need_the_record_pass() {
        // The schema records a list under its elements' type: any metadata
        // key of those types may hold one.
        for t in ["string", "int", "float", "bool"] {
            let info = with_keys(&format!(
                r#"{{"k":{{"{t}":{{"x_inverted_index":{{"enabled":true,"config":{{}}}}}}}}}}"#
            ));
            assert!(needs_record_pass(&info, Server::Own), "{t}");
            assert!(needs_record_pass(&info, Server::Unknown), "{t}");
            // Chroma Cloud: dropped at once.
            assert!(!needs_record_pass(&info, Server::Cloud), "{t}");
        }
        // Only the record's own keys (the document, the embedding): no
        // metadata, nothing to delete first, on any server.
        let info = with_keys(OWN_KEYS);
        for s in [Server::Own, Server::Unknown, Server::Cloud] {
            assert!(!needs_record_pass(&info, s), "{s:?}");
        }
        // A sparse vector isn't a list.
        let info = with_keys(
            r#"{"sv":{"sparse_vector":{"sparse_vector_index":{"enabled":true,"config":{}}}}}"#,
        );
        assert!(!needs_record_pass(&info, Server::Own));
        // A type left null doesn't count.
        let info = with_keys(r#"{"k":{"string":null}}"#);
        assert!(!needs_record_pass(&info, Server::Own));
        // No schema to read: it may.
        let info = j(r#"{"id":"x","name":"docs","metadata":null}"#);
        assert!(needs_record_pass(&info, Server::Own));
        assert!(!needs_record_pass(&info, Server::Cloud));
    }

    #[test]
    fn the_records_that_go_first_are_those_with_a_list() {
        let page = j(r#"{"ids":["a","b","c","d","e"],"metadatas":[
            {"tags":["x","y"],"n":1},
            {"n":2,"t":"z"},
            null,
            {"flags":[true],"nums":[]},
            {"o":{"not":"a list"}}]}"#);
        assert_eq!(
            ids_with_lists(&page),
            vec![J::Str("a".into()), J::Str("d".into())]
        );
        assert!(ids_with_lists(&j(r#"{"ids":[],"metadatas":[]}"#)).is_empty());
        assert!(ids_with_lists(&j(r#"{"ids":["a"],"metadatas":null}"#)).is_empty());
    }

    #[test]
    fn what_the_drop_says_in_whole_sentences() {
        let e = Error::Query("boom (HTTP 500)".into());
        let texts = [
            unread("docs", &e),
            half_deleted("docs", 1000, 2500, &e),
            deleted_first("docs", 3),
            deleted_first("docs", 1),
        ];
        for t in &texts {
            assert!(t.ends_with('.') || t.ends_with(')'), "{t}");
            assert!(t.contains("«docs»"), "{t}");
        }
        assert!(texts[0].starts_with("No se borró la colección «docs»: "));
        assert!(
            texts[1].contains("Se borraron 1000 de 2500"),
            "{}",
            texts[1]
        );
        assert!(texts[1].ends_with("boom (HTTP 500)"), "{}", texts[1]);
        assert!(texts[2].contains("sus 3 registros"), "{}", texts[2]);
        assert!(texts[3].contains("su registro con listas"), "{}", texts[3]);
    }

    #[tokio::test]
    async fn the_pass_asks_the_server_only_when_a_list_may_be_there() {
        // The offline session reaches no server: a request would fail.
        let s = crate::tests::offline(false);
        let info = Info::from_json(&with_keys(OWN_KEYS)).unwrap();
        let mut server = None;
        let n = s
            .records_before_drop(&s.collections(), &info, &mut server)
            .await
            .unwrap();
        assert_eq!((n, server), (0, None));
        // Chroma Cloud, known from an earlier collection: no request either.
        let info = Info::from_json(&with_keys(
            r#"{"tags":{"string":{"string_inverted_index":{"enabled":true,"config":{}}}}}"#,
        ))
        .unwrap();
        let mut server = Some(Server::Cloud);
        let n = s
            .records_before_drop(&s.collections(), &info, &mut server)
            .await
            .unwrap();
        assert_eq!(n, 0);
        // Chroma's own: the pass reads the records, and a failed read stops
        // the drop with the reason.
        let mut server = Some(Server::Own);
        let e = s
            .records_before_drop(&s.collections(), &info, &mut server)
            .await
            .unwrap_err();
        assert!(
            matches!(&e, Error::Query(m) if m.starts_with("No se borró la colección «docs»: ")),
            "{e:?}"
        );
    }
}
