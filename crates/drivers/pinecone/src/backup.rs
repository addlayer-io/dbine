//! Native backups (docs/backups.md): Pinecone's two kinds.
//!
//! - A serverless index's **backup** (`POST /indexes/<index>/backups`), kept
//!   by the project until it's deleted (`DELETE /backups/<id>`), listed for
//!   the whole project (`GET /backups`). Restoring makes a new index from it
//!   (`POST /backups/<id>/create-index`), through a restore job that
//!   Pinecone runs on its own (see `jobs`).
//! - A pod index's **collection** (`POST /collections`), the pods' static
//!   copy: a new pod index is created from it (`source_collection`).
//!
//! Both are of an index, never of a namespace, so the tab opens from the
//! connection (`server_wide`). An entry's id says which it is:
//! `backup:<backup id>`, or `collection:<name>:<environment>:<dimension>`
//! (what creating a pod index from it takes; Pinecone allows no `:` in
//! either). Backups can't be downloaded: Pinecone keeps them.

use crate::index::seg;
use crate::PineconeSession;
use dbine_driver::{BackupAction, BackupEntry, BackupSpec, Error, Field, FieldKind, Result};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// Pages of a list read at most.
pub const MAX_PAGES: usize = 20;

const BACKUP: &str = "backup:";
const COLLECTION: &str = "collection:";

pub fn spec() -> BackupSpec {
    BackupSpec {
        backup_options: vec![
            Field::new("index", "Índice", FieldKind::Text)
                .required()
                .help("El índice del que se hace la copia."),
            Field::new(
                "kind",
                "Tipo",
                FieldKind::Select(vec![
                    ("backup", "Backup (índices serverless)"),
                    ("collection", "Colección (índices de pods)"),
                ]),
            )
            .default_value("backup")
            .help("Pinecone hace backups de los índices serverless y colecciones de los de pods."),
            Field::new("name", "Nombre", FieldKind::Text)
                .help("Opcional en un backup (Pinecone le pone uno); obligatorio en una colección."),
            Field::new("description", "Descripción", FieldKind::Text)
                .help("Solo en un backup."),
        ],
        restore: true,
        restore_options: vec![
            Field::new("index_name", "Índice nuevo", FieldKind::Text)
                .required()
                .help("Pinecone restaura en un índice nuevo, con este nombre, que no puede existir."),
            Field::new(
                "deletion_protection",
                "Protección contra borrado",
                FieldKind::Select(vec![
                    ("disabled", "Desactivada"),
                    ("enabled", "Activada"),
                ]),
            )
            .default_value("disabled"),
            Field::new("tags", "Etiquetas", FieldKind::Text)
                .placeholder("{\"equipo\": \"búsqueda\"}")
                .help("Opcional: un objeto JSON de textos."),
            Field::new(
                "metric",
                "Métrica",
                FieldKind::Select(vec![
                    ("cosine", "cosine"),
                    ("euclidean", "euclidean"),
                    ("dotproduct", "dotproduct"),
                ]),
            )
            .default_value("cosine")
            .help("Solo al restaurar una colección: la colección no guarda la métrica del índice."),
            Field::new("pod_type", "Tipo de pod", FieldKind::Text)
                .default_value("p1.x1")
                .help("Solo al restaurar una colección."),
            Field::new("environment", "Entorno", FieldKind::Text)
                .help("Solo al restaurar una colección: vacío, el de la colección.")
                .advanced(),
            Field::new("dimension", "Dimensión", FieldKind::Text)
                .help("Solo al restaurar una colección: vacío, la de la colección.")
                .advanced(),
        ],
        delete: true,
        history: true,
        server_wide: true,
        script_database: "",
        note: "Pinecone guarda los backups (de los índices serverless) y las colecciones (de los de pods) en el proyecto, no en archivos: no se descargan. Restaurar crea un índice nuevo; el de un backup lo arma un job de restauración que se ve en Programadas.",
    }
}

fn opt<'a>(options: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    options.get(key).map(|v| v.trim()).unwrap_or_default()
}

/// A backup id or a collection name as Pinecone makes them.
pub(crate) fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What an entry's id names.
enum Source<'a> {
    Backup(&'a str),
    Collection {
        name: &'a str,
        environment: Option<&'a str>,
        dimension: Option<&'a str>,
    },
}

fn parse_source(source: &str) -> Result<Source<'_>> {
    let s = source.trim();
    let bad = || {
        Error::Query(format!(
            "«{source}» no es un backup ni una colección de Pinecone: tiene que ser backup:<id> o collection:<nombre>."
        ))
    };
    if let Some(id) = s.strip_prefix(BACKUP) {
        return if plain(id) {
            Ok(Source::Backup(id))
        } else {
            Err(bad())
        };
    }
    let rest = s.strip_prefix(COLLECTION).ok_or_else(bad)?;
    let mut parts = rest.splitn(3, ':');
    let name = parts.next().unwrap_or_default();
    if !plain(name) {
        return Err(bad());
    }
    Ok(Source::Collection {
        name,
        environment: nonempty(parts.next()),
        dimension: nonempty(parts.next()),
    })
}

fn nonempty(p: Option<&str>) -> Option<&str> {
    p.map(str::trim).filter(|p| !p.is_empty())
}

fn request(line: String, body: Obj) -> String {
    format!("{line}\n{}\n", J::Obj(body).pretty())
}

fn tags(options: &BTreeMap<String, String>) -> Result<Option<J>> {
    match opt(options, "tags") {
        "" => Ok(None),
        t => match J::parse(t) {
            Ok(j @ J::Obj(_)) => Ok(Some(j)),
            _ => Err(Error::Query(
                "Las etiquetas tienen que ser un objeto JSON, por ejemplo {\"equipo\": \"búsqueda\"}."
                    .into(),
            )),
        },
    }
}

pub fn script(action: &BackupAction) -> Result<String> {
    match action {
        BackupAction::Backup { options, .. } => {
            let index = opt(options, "index");
            if index.is_empty() {
                return Err(Error::Query(
                    "Elegí el índice del que hacer la copia.".into(),
                ));
            }
            crate::ddl::check_name(index)?;
            let name = opt(options, "name");
            match opt(options, "kind") {
                "" | "backup" => {
                    let mut body: Obj = Vec::new();
                    if !name.is_empty() {
                        body.push(("name".into(), J::Str(name.into())));
                    }
                    let description = opt(options, "description");
                    if !description.is_empty() {
                        body.push(("description".into(), J::Str(description.into())));
                    }
                    Ok(request(
                        format!("POST /indexes/{}/backups", seg(index)),
                        body,
                    ))
                }
                "collection" => {
                    if name.is_empty() {
                        return Err(Error::Query(
                            "Una colección de Pinecone necesita un nombre.".into(),
                        ));
                    }
                    crate::ddl::check_name(name)?;
                    Ok(request(
                        "POST /collections".into(),
                        vec![
                            ("name".into(), J::Str(name.into())),
                            ("source".into(), J::Str(index.into())),
                        ],
                    ))
                }
                k => Err(Error::Query(format!(
                    "«{k}» no es un tipo de copia de Pinecone: backup o collection."
                ))),
            }
        }
        BackupAction::Restore {
            source, options, ..
        } => {
            let into = opt(options, "index_name");
            if into.is_empty() {
                return Err(Error::Query(
                    "Escribí el nombre del índice nuevo: Pinecone restaura siempre en un índice nuevo."
                        .into(),
                ));
            }
            crate::ddl::check_name(into)?;
            let mut body: Obj = vec![("name".into(), J::Str(into.into()))];
            let mut tail: Obj = Vec::new();
            match opt(options, "deletion_protection") {
                "" => {}
                p @ ("enabled" | "disabled") => {
                    tail.push(("deletion_protection".into(), J::Str(p.into())))
                }
                p => {
                    return Err(Error::Query(format!(
                        "«{p}» no es una protección contra borrado de Pinecone: enabled o disabled."
                    )))
                }
            }
            if let Some(t) = tags(options)? {
                tail.push(("tags".into(), t));
            }
            match parse_source(source)? {
                Source::Backup(id) => {
                    body.extend(tail);
                    Ok(request(
                        format!("POST /backups/{}/create-index", seg(id)),
                        body,
                    ))
                }
                Source::Collection {
                    name,
                    environment,
                    dimension,
                } => {
                    let environment = match opt(options, "environment") {
                        "" => environment,
                        e => Some(e),
                    }
                    .ok_or_else(|| {
                        Error::Query(format!(
                            "Falta el entorno de la colección «{name}»: escribilo en las opciones."
                        ))
                    })?;
                    let dimension = match opt(options, "dimension") {
                        "" => dimension,
                        d => Some(d),
                    }
                    .ok_or_else(|| {
                        Error::Query(format!(
                            "Falta la dimensión de la colección «{name}»: escribila en las opciones."
                        ))
                    })?;
                    let dimension: u32 = dimension.parse().ok().filter(|d| *d > 0).ok_or_else(|| {
                        Error::Query(format!(
                            "La dimensión «{dimension}» no es válida: tiene que ser un entero positivo."
                        ))
                    })?;
                    let metric = match opt(options, "metric") {
                        "" => "cosine",
                        m => crate::ddl::metric_of(m)?,
                    };
                    let pod_type = match opt(options, "pod_type") {
                        "" => "p1.x1",
                        p => p,
                    };
                    let pod: Obj = vec![
                        ("environment".into(), J::Str(environment.into())),
                        ("pod_type".into(), J::Str(pod_type.into())),
                        ("source_collection".into(), J::Str(name.into())),
                    ];
                    body.push(("dimension".into(), J::Num(dimension.into())));
                    body.push(("metric".into(), J::Str(metric.into())));
                    body.push(("spec".into(), J::Obj(vec![("pod".into(), J::Obj(pod))])));
                    body.extend(tail);
                    Ok(request("POST /indexes".into(), body))
                }
            }
        }
        BackupAction::Delete { source } => match parse_source(source)? {
            Source::Backup(id) => Ok(format!("DELETE /backups/{}\n", seg(id))),
            Source::Collection { name, .. } => Ok(format!("DELETE /collections/{}\n", seg(name))),
        },
    }
}

fn text(j: &J, key: &str) -> Option<String> {
    j.get(key)
        .filter(|v| !matches!(v, J::Null))
        .map(J::text)
        .filter(|t| !t.is_empty())
}

/// The entries of `GET /backups`' `data`.
pub fn backup_entries(list: &J) -> Vec<BackupEntry> {
    let mut out = Vec::new();
    for b in list.get("data").and_then(J::as_arr).unwrap_or_default() {
        let Some(id) = text(b, "backup_id") else {
            continue;
        };
        let mut details = Vec::new();
        for (key, label) in [
            ("name", "Nombre"),
            ("description", "Descripción"),
            ("record_count", "Registros"),
            ("namespace_count", "Namespaces"),
            ("dimension", "Dimensión"),
            ("metric", "Métrica"),
            ("source_index_deleted_at", "Índice de origen borrado"),
        ] {
            if let Some(v) = text(b, key) {
                details.push((label.to_string(), v));
            }
        }
        if let Some(t) = b
            .get("tags")
            .filter(|t| t.as_obj().is_some_and(|o| !o.is_empty()))
        {
            details.push(("Etiquetas".into(), t.compact()));
        }
        let status = text(b, "status");
        let location = [text(b, "cloud"), text(b, "region")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        out.push(BackupEntry {
            id: format!("{BACKUP}{id}"),
            database: text(b, "source_index_name"),
            kind: Some("backup".into()),
            started: text(b, "created_at"),
            finished: None,
            size: b.get("size_bytes").and_then(J::as_u64),
            location: (!location.is_empty()).then_some(location),
            restorable: status.as_deref() == Some("Ready"),
            status,
            details,
        });
    }
    out
}

/// The entries of `GET /collections`' `collections`.
pub fn collection_entries(list: &J) -> Vec<BackupEntry> {
    let mut out = Vec::new();
    for c in list
        .get("collections")
        .and_then(J::as_arr)
        .unwrap_or_default()
    {
        let Some(name) = text(c, "name") else {
            continue;
        };
        let environment = text(c, "environment");
        let dimension = text(c, "dimension");
        let mut id = format!("{COLLECTION}{name}");
        if let Some(e) = &environment {
            id.push(':');
            id.push_str(e);
            if let Some(d) = &dimension {
                id.push(':');
                id.push_str(d);
            }
        }
        let mut details = Vec::new();
        for (key, label) in [("vector_count", "Registros"), ("dimension", "Dimensión")] {
            if let Some(v) = text(c, key) {
                details.push((label.to_string(), v));
            }
        }
        let status = text(c, "status");
        out.push(BackupEntry {
            id,
            database: None,
            kind: Some("colección".into()),
            started: None,
            finished: None,
            size: c.get("size").and_then(J::as_u64),
            location: environment,
            restorable: status.as_deref() == Some("Ready"),
            status,
            details,
        });
    }
    out
}

/// `path` with Pinecone's paging: `limit`, then each page's
/// `paginationToken`.
pub fn page_path(path: &str, token: Option<&str>) -> String {
    let mut p = crate::route::add_param(path, "limit", "100");
    if let Some(t) = token {
        p = crate::route::add_param(&p, "paginationToken", t);
    }
    p
}

/// The next page's token of a paged answer.
pub fn next_token(answer: &J) -> Option<String> {
    answer
        .at(&["pagination", "next"])
        .and_then(J::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

impl PineconeSession {
    /// Every page of a control-plane list (`GET <path>`), up to
    /// [`MAX_PAGES`].
    pub(crate) async fn control_pages(&self, path: &str) -> Result<Vec<J>> {
        self.control_pages_as(path, None).await
    }

    /// [`Self::control_pages`] with another API version than the
    /// connection's.
    pub(crate) async fn control_pages_as(
        &self,
        path: &str,
        version: Option<&str>,
    ) -> Result<Vec<J>> {
        let mut pages = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let url = format!("{}{}", self.control, page_path(path, token.as_deref()));
            let answer = self.send_as("GET", &url, None, version).await?;
            token = next_token(&answer);
            pages.push(answer);
            if token.is_none() {
                break;
            }
        }
        Ok(pages)
    }

    /// Every backup of the project and every collection, newest first. A
    /// server that has neither (Pinecone Local, a BYOC project) says so.
    pub(crate) async fn backup_list(&self) -> Result<Vec<BackupEntry>> {
        let backups = self.control_pages("/backups").await;
        let collections = self.control_call("GET", "/collections", None).await;
        let mut all = Vec::new();
        match (&backups, &collections) {
            (Err(b), Err(c)) => {
                return Err(Error::Unsupported(format!(
                    "Este servidor no lista backups ni colecciones (Pinecone Local no los tiene): {b}; {c}"
                )))
            }
            _ => {
                if let Ok(pages) = backups {
                    for p in &pages {
                        all.extend(backup_entries(p));
                    }
                }
                if let Ok(c) = collections {
                    all.extend(collection_entries(&c));
                }
            }
        }
        all.sort_by(|a, b| b.started.cmp(&a.started));
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock;

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn the_spec() {
        let s = spec();
        assert!(s.restore && s.delete && s.history && s.server_wide);
        let keys: Vec<&str> = s.backup_options.iter().map(|f| f.key).collect();
        assert_eq!(keys, ["index", "kind", "name", "description"]);
        let keys: Vec<&str> = s.restore_options.iter().map(|f| f.key).collect();
        assert_eq!(
            keys,
            [
                "index_name",
                "deletion_protection",
                "tags",
                "metric",
                "pod_type",
                "environment",
                "dimension"
            ]
        );
        assert!(!s.note.is_empty());
    }

    #[test]
    fn backup_scripts() {
        // A serverless index's backup, with a name and a description.
        let s = script(&BackupAction::Backup {
            database: None,
            options: opts(&[
                ("index", "movies"),
                ("name", "before \"v2\""),
                ("description", "nightly"),
            ]),
        })
        .unwrap();
        let (line, body) = s.trim_end().split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/movies/backups");
        assert_eq!(
            j(body).compact(),
            r#"{"name":"before \"v2\"","description":"nightly"}"#
        );
        // Without them, an empty body: Pinecone names it.
        let s = script(&BackupAction::Backup {
            database: None,
            options: opts(&[("index", "movies")]),
        })
        .unwrap();
        assert_eq!(s, "POST /indexes/movies/backups\n{}\n");
        // A pod index's collection takes a name.
        let s = script(&BackupAction::Backup {
            database: None,
            options: opts(&[
                ("index", "films"),
                ("kind", "collection"),
                ("name", "films-2026"),
            ]),
        })
        .unwrap();
        let (line, body) = s.trim_end().split_once('\n').unwrap();
        assert_eq!(line, "POST /collections");
        assert_eq!(
            j(body).compact(),
            r#"{"name":"films-2026","source":"films"}"#
        );
        for bad in [
            opts(&[]),
            opts(&[("index", "a/b")]),
            opts(&[("index", "films"), ("kind", "collection")]),
            opts(&[("index", "films"), ("kind", "snapshot")]),
        ] {
            assert!(
                script(&BackupAction::Backup {
                    database: None,
                    options: bad.clone()
                })
                .is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn restore_scripts() {
        // A backup becomes a new index, with its settings.
        let s = script(&BackupAction::Restore {
            source: "backup:670e8400-e29b-41d4-a716-446655440001".into(),
            database: Some("__default__".into()),
            options: opts(&[
                ("index_name", "movies-restored"),
                ("deletion_protection", "enabled"),
                ("tags", r#"{"from":"backup"}"#),
            ]),
        })
        .unwrap();
        let (line, body) = s.trim_end().split_once('\n').unwrap();
        assert_eq!(
            line,
            "POST /backups/670e8400-e29b-41d4-a716-446655440001/create-index"
        );
        assert_eq!(
            j(body).compact(),
            r#"{"name":"movies-restored","deletion_protection":"enabled","tags":{"from":"backup"}}"#
        );
        // A collection becomes a pod index, in its environment, of its dimension.
        let s = script(&BackupAction::Restore {
            source: "collection:films-2026:us-east-1-aws:1536".into(),
            database: None,
            options: opts(&[("index_name", "films-2"), ("metric", "dotproduct")]),
        })
        .unwrap();
        let (line, body) = s.trim_end().split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes");
        assert_eq!(
            j(body).compact(),
            r#"{"name":"films-2","dimension":1536,"metric":"dotproduct","spec":{"pod":{"environment":"us-east-1-aws","pod_type":"p1.x1","source_collection":"films-2026"}}}"#
        );
        // The options say what a collection's id doesn't.
        let s = script(&BackupAction::Restore {
            source: "collection:films-2026".into(),
            database: None,
            options: opts(&[
                ("index_name", "films-3"),
                ("environment", "eu-west1-gcp"),
                ("dimension", "8"),
                ("pod_type", "s1.x2"),
            ]),
        })
        .unwrap();
        assert!(s.contains(r#""environment": "eu-west1-gcp""#), "{s}");
        assert!(
            s.contains(r#""dimension": 8"#) && s.contains("s1.x2"),
            "{s}"
        );
        // A new index's name is needed and checked; so is what the rest takes.
        for (source, o) in [
            ("backup:b1", opts(&[])),
            ("backup:b1", opts(&[("index_name", "Bad_Name")])),
            ("backup:b1", opts(&[("index_name", "ok"), ("tags", "[1]")])),
            ("collection:films", opts(&[("index_name", "ok")])),
            (
                "collection:films:e:x",
                opts(&[("index_name", "ok"), ("metric", "manhattan")]),
            ),
            ("snapshot:x", opts(&[("index_name", "ok")])),
            ("backup:a/b", opts(&[("index_name", "ok")])),
        ] {
            assert!(
                script(&BackupAction::Restore {
                    source: source.into(),
                    database: None,
                    options: o.clone(),
                })
                .is_err(),
                "{source} {o:?}"
            );
        }
    }

    #[test]
    fn delete_scripts() {
        assert_eq!(
            script(&BackupAction::Delete {
                source: "backup:670e8400-e29b".into()
            })
            .unwrap(),
            "DELETE /backups/670e8400-e29b\n"
        );
        assert_eq!(
            script(&BackupAction::Delete {
                source: "collection:films-2026:us-east-1-aws:1536".into()
            })
            .unwrap(),
            "DELETE /collections/films-2026\n"
        );
        for bad in ["", "backup:", "films", "collection:", "backup:a b"] {
            assert!(
                script(&BackupAction::Delete { source: bad.into() }).is_err(),
                "{bad}"
            );
        }
    }

    const BACKUPS: &str = r#"{"data":[
      {"backup_id":"670e8400-e29b-41d4-a716-446655440001","source_index_name":"movies","source_index_id":"i1","name":"nightly","description":"before v2","status":"Ready","cloud":"aws","region":"us-east-1","dimension":1536,"metric":"cosine","record_count":120000,"namespace_count":3,"size_bytes":10000000,"tags":{"env":"prod"},"created_at":"2026-11-20T03:00:00Z"},
      {"backup_id":"b2","source_index_name":"gone","source_index_id":"i2","source_index_deleted_at":"2026-11-21T00:00:00Z","status":"Pending","cloud":"gcp","region":"us-central1","created_at":"2026-11-22T03:00:00Z"}
    ],"pagination":null}"#;

    #[test]
    fn backups_in_the_history() {
        let e = backup_entries(&j(BACKUPS));
        assert_eq!(e.len(), 2);
        let b = &e[0];
        assert_eq!(b.id, "backup:670e8400-e29b-41d4-a716-446655440001");
        assert_eq!(b.database.as_deref(), Some("movies"));
        assert_eq!(b.kind.as_deref(), Some("backup"));
        assert_eq!(b.started.as_deref(), Some("2026-11-20T03:00:00Z"));
        assert_eq!(b.size, Some(10_000_000));
        assert_eq!(b.status.as_deref(), Some("Ready"));
        assert_eq!(b.location.as_deref(), Some("aws us-east-1"));
        assert!(b.restorable);
        let has =
            |e: &BackupEntry, k: &str, v: &str| e.details.iter().any(|(a, b)| a == k && b == v);
        assert!(has(b, "Nombre", "nightly"), "{:?}", b.details);
        assert!(has(b, "Descripción", "before v2"));
        assert!(has(b, "Registros", "120000"));
        assert!(has(b, "Namespaces", "3"));
        assert!(has(b, "Dimensión", "1536") && has(b, "Métrica", "cosine"));
        // Not ready yet: listed, not restorable; its index was deleted.
        let p = &e[1];
        assert!(!p.restorable);
        assert!(has(p, "Índice de origen borrado", "2026-11-21T00:00:00Z"));
    }

    #[test]
    fn collections_in_the_history() {
        let e = collection_entries(&j(
            r#"{"collections":[{"name":"films-2026","size":3126700,"status":"Ready","dimension":1536,"vector_count":120000,"environment":"us-east-1-aws"},{"name":"tmp","status":"Initializing","environment":"us-east-1-aws"}]}"#,
        ));
        assert_eq!(e.len(), 2);
        let c = &e[0];
        assert_eq!(c.id, "collection:films-2026:us-east-1-aws:1536");
        assert_eq!(c.database, None);
        assert_eq!(c.kind.as_deref(), Some("colección"));
        assert_eq!(c.size, Some(3_126_700));
        assert_eq!(c.location.as_deref(), Some("us-east-1-aws"));
        assert!(c.restorable);
        assert!(c
            .details
            .iter()
            .any(|(k, v)| k == "Registros" && v == "120000"));
        assert_eq!(e[1].id, "collection:tmp:us-east-1-aws");
        assert!(!e[1].restorable);
    }

    #[tokio::test]
    async fn the_history_reads_every_page_of_backups_and_the_collections() {
        let m = mock::serve(|host, r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/indexes") => (200, format!(r#"{{"indexes":[{}]}}"#, mock::serverless("movies", host))),
            ("GET", "/backups?limit=100") => (
                200,
                r#"{"data":[{"backup_id":"b1","source_index_name":"movies","source_index_id":"i","status":"Ready","cloud":"aws","region":"us-east-1","created_at":"2026-11-20T03:00:00Z"}],"pagination":{"next":"p2"}}"#.into(),
            ),
            ("GET", "/backups?limit=100&paginationToken=p2") => (
                200,
                r#"{"data":[{"backup_id":"b2","source_index_name":"movies","source_index_id":"i","status":"Ready","cloud":"aws","region":"us-east-1","created_at":"2026-11-25T03:00:00Z"}]}"#.into(),
            ),
            ("GET", "/collections") => (200, r#"{"collections":[{"name":"c1","status":"Ready","environment":"e","dimension":3}]}"#.into()),
            _ => (404, r#"{"error":{"code":"NOT_FOUND","message":"no"},"status":404}"#.into()),
        })
        .await;
        let s = m.session(false, None).await;
        let ids: Vec<String> = s
            .backup_list()
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        // Newest first; collections have no date and go last.
        assert_eq!(ids, ["backup:b2", "backup:b1", "collection:c1:e:3"]);
    }

    #[tokio::test]
    async fn a_server_without_backups_or_collections_says_so() {
        let m = mock::serve(|_, r| match r.path.as_str() {
            "/indexes" => (200, r#"{"indexes":[]}"#.into()),
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        let e = s.backup_list().await.unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.contains("backups")),
            "{e:?}"
        );
        // One of the two is enough.
        let m = mock::serve(|_, r| match r.path.as_str() {
            "/indexes" => (200, r#"{"indexes":[]}"#.into()),
            "/collections" => (200, r#"{"collections":[]}"#.into()),
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        assert!(s.backup_list().await.unwrap().is_empty());
    }
}
