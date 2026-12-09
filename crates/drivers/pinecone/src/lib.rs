//! Pinecone, the vector database service: its REST API, version 2026-04
//! (the last stable version of the vector-index model: `dimension`,
//! `metric`, `spec`; 2026-07 describes indexes by a schema of fields).
//!
//! The console takes Pinecone's REST requests, `METHOD /path` plus a JSON
//! body, parsed by the Elasticsearch crate's console as Qdrant does. Each
//! index answers its records' requests on its own host: a data-plane
//! request is written under its index (`POST /indexes/<index>/query`) and
//! goes to that host (see `route`).
//!
//! The tree: the connection's databases are the namespaces (every index's,
//! `__default__` first) and the objects are the indexes, the same in every
//! namespace. A record is a row (see `rows`): its id, its metadata's keys,
//! `values` and `sparse_values`.

use dbine_driver::{
    kinds, ColumnInfo, ConnectionConfig, DbObject, Driver, DriverInfo, Error, Family, Field,
    FieldKind, Language, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ScriptError,
    ScriptStatement, Session, TlsLevel, TlsSupport,
};
use dbine_driver_elasticsearch::console::{self, Command, Request};
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use dbine_driver_elasticsearch::steps::Step;
use dbine_driver_elasticsearch::tls::HttpTls;
use futures::StreamExt;
use index::{IndexInfo, DEFAULT_NAMESPACE};
use reqwest::header::{HeaderMap, HeaderValue};
use route::Plane;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

mod backup;
mod browse;
mod ddl;
mod delta;
mod deps;
#[cfg(test)]
mod doc_tests;
mod documents;
mod edit;
mod functions;
mod health;
mod index;
mod jobs;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod mock_docs;
mod monitor;
mod namespaces;
mod objects_page;
mod processes;
mod readonly;
mod records;
mod rename;
mod route;
mod rows;
mod schema;
mod sync;
mod transfer;
mod unsupported;
mod value_search;
mod vsearch;

/// The API version DBine speaks (`X-Pinecone-API-Version`).
pub const API_VERSION: &str = "2026-04";

/// The control plane when the connection names none.
pub const DEFAULT_HOST: &str = "https://api.pinecone.io";

pub const DEFAULT_PORT: u16 = 443;

/// Records the sample of an index reads to know its metadata keys.
const SAMPLE: usize = 100;

/// How long a request waits for an index that isn't ready yet (one just
/// created, or scaling).
const READY_WAIT: Duration = Duration::from_secs(300);

/// Indexes whose stats are read at once (the namespaces' list).
const PARALLEL: usize = 8;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(Pinecone)]
}

struct Pinecone;

/// TLS as Pinecone's clients name it: `ssl_verify` and `ssl_ca_certs`
/// (the Python client's), plus the scheme of the control plane.
fn tls_fields() -> Vec<Field> {
    vec![
        Field::tls_switch(
            "https",
            "https",
            TlsLevel::VerifyFull,
            TlsLevel::Off,
            true,
            ["true", "true", "true", "true"],
        )
        .help("Una URL escrita en el plano de control usa su propio esquema (http:// para Pinecone Local)."),
        Field::tls_skip_verify("ssl_verify", "ssl_verify", true, ["true", "false", "true", "false"]),
        Field::tls_ca_file("ssl_ca_certs", "ssl_ca_certs"),
    ]
}

fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "pinecone",
        name: "Pinecone",
        family: Family::Vector,
        language: Language::Json,
        dialect: "",
        default_port: DEFAULT_PORT,
        fields: vec![
            Field::new("api_key", "Clave de API", FieldKind::Password)
                .secret()
                .required()
                .help("La de la consola de Pinecone (API keys). Cada clave es de un proyecto: la conexión ve los índices de ese proyecto."),
            Field::new("host", "Plano de control", FieldKind::Text)
                .placeholder("api.pinecone.io")
                .help("Vacío: api.pinecone.io. Para Pinecone Local o un endpoint privado, su URL (por ejemplo http://localhost:5080)."),
            Field::new("private_endpoints", "Endpoints privados", FieldKind::Bool)
                .default_value("false")
                .help("Usa el host privado de cada índice (private_host, por AWS PrivateLink o Private Service Connect): DBine tiene que estar en esa red.")
                .advanced(),
            Field::new(
                "api_version",
                "Versión de la API",
                FieldKind::Select(vec![
                    (API_VERSION, "2026-04 (la que usa DBine)"),
                    ("2025-01", "2025-01 (Pinecone Local)"),
                ]),
            )
            .default_value(API_VERSION)
            .help("La que DBine manda en X-Pinecone-API-Version. Pinecone Local entiende hasta 2025-01.")
            .advanced(),
            Field::new("project_id", "ID del proyecto", FieldKind::Text)
                .placeholder("0ce9acea-7e07-4eb3-aa61-3a24f11e29aa")
                .help("Opcional: el ID del proyecto de la clave (en la consola de Pinecone, Settings). Con él, el Monitor muestra dónde leer las métricas de Prometheus del proyecto.")
                .advanced(),
        ]
        .into_iter()
        .chain(tls_fields())
        .chain([Field::read_only()])
        .collect(),
        databases_label: "Namespaces",
        has_schemas: false,
        object_kinds: vec![ObjectKindInfo::new(kinds::COLLECTION, "Índices", true, true, true)],
    })
}

pub const QUERY_HELP: &str = "Sintaxis de consola de Pinecone (API 2026-04): una petición por bloque, `MÉTODO /ruta` y un cuerpo JSON opcional; \
los bloques se separan con una línea en blanco. /indexes, /collections, /backups y /restore-jobs van al plano de control. \
Las peticiones de registros van bajo su índice, /indexes/<índice>/<operación> (query, vectors/…, describe_index_stats, namespaces, bulk/imports, records/…), \
y DBine las manda al host de ese índice. Sin \"namespace\", van al namespace de la pestaña.\n\
  GET /indexes\n\
  GET /indexes/<índice>\n\
  POST /indexes/<índice>/query   + {\"vector\": [0.1, 0.2, …], \"topK\": 5, \"includeMetadata\": true, \"filter\": {\"genre\": {\"$eq\": \"drama\"}}}\n\
  GET /indexes/<índice>/vectors/fetch?ids=a&ids=b\n\
  GET /indexes/<índice>/vectors/list?limit=100&fetch=true   (fetch=true es de DBine: trae también los registros listados)\n\
  POST /indexes/<índice>/vectors/upsert   + {\"vectors\": [{\"id\": \"a\", \"values\": […], \"metadata\": {…}}]}\n\
  POST /indexes/<índice>/describe_index_stats\n\
Cada registro es una fila: su id, el puntaje si la búsqueda lo da, los campos de la metadata, values (el vector denso) y sparse_values.\n\
Índices de documentos (API 2026-07): POST /indexes/<índice>/namespaces/<namespace>/documents/search (o fetch, list, upsert, update, delete); \
sin /namespaces/<namespace> van al namespace de la pestaña. Cada documento es una fila: _id, _score si la búsqueda lo da y sus campos. \
DBine manda esos pedidos, y los alias de namespace (/indexes/<índice>/namespace-aliases), con la versión 2026-07.\n\
  POST /indexes/<índice>/documents/search   + {\"score_by\": [{\"type\": \"dense_vector\", \"field\": \"embedding\", \"values\": [0.1, 0.2, …]}], \"top_k\": 5, \"include_fields\": [\"*\"]}";

/// Pinecone's error text: the control plane's `{"error": {"message": …}}`,
/// the data plane's `{"message": …}`, else the body.
pub fn error_text(status: u16, body: &str) -> String {
    let parsed = J::parse(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|j| j.at(&["error", "message"]).or_else(|| j.get("message")))
        .map(J::text)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| http::clip(body.trim(), 300));
    if message.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("{message} (HTTP {status})")
    }
}

/// How many times a request Pinecone turned away for its rate limits
/// (429) or as unavailable (503) is sent again.
const RETRIES: u32 = 4;

/// Sends `rb`; a 429 or 503 is sent again, after the `Retry-After` the
/// server asks for (else 1, 2, 4… seconds, at most 30). Pinecone refuses
/// such a request whole, so sending it again writes nothing twice.
async fn send_with_retry(rb: reqwest::RequestBuilder) -> Result<(u16, String)> {
    let mut attempt = 0u32;
    loop {
        // A body that streams can't be sent twice: once, as it is.
        let Some(this) = rb.try_clone() else {
            return http::send(rb).await;
        };
        let resp = this.send().await.map_err(http::net_err)?;
        let status = resp.status().as_u16();
        let wait = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1 << attempt)
            .min(30);
        let body = resp.text().await.map_err(http::net_err)?;
        if !matches!(status, 429 | 503) || attempt >= RETRIES {
            return Ok((status, body));
        }
        attempt += 1;
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// The namespace a database of the tree is (`""`: the default one).
pub fn namespace_of(database: Option<&str>) -> String {
    match database.map(str::trim) {
        None | Some("") => String::new(),
        Some(d) if d == DEFAULT_NAMESPACE => String::new(),
        Some(d) => d.to_string(),
    }
}

/// The control plane's URL.
fn control_url(cfg: &ConnectionConfig, tls: &HttpTls) -> String {
    if cfg.host.trim().is_empty() {
        return DEFAULT_HOST.to_string();
    }
    http::base_url(cfg, DEFAULT_PORT, tls)
        .trim_end_matches('/')
        .to_string()
}

#[dbine_driver::async_trait]
impl Driver for Pinecone {
    fn info(&self) -> &DriverInfo {
        info()
    }

    fn query_help(&self) -> &'static str {
        QUERY_HELP
    }

    /// One unit per request, numbered as `execute` numbers them.
    fn split_script(&self, text: &str) -> Vec<ScriptStatement> {
        console::split(text)
    }

    fn capabilities(&self) -> dbine_driver::Capabilities {
        dbine_driver::Capabilities {
            vectors: true,
            // A namespace in every index (see `namespaces`).
            create_database: true,
            drop_database: true,
            // The indexes' state and stats (see `monitor`).
            monitor: true,
            // Imports, restores, indexes and collections in the making; only
            // an import is canceled (see `processes`).
            processes: true,
            cancel_query: true,
            // Backup schedules, imports and restore jobs (see `jobs`).
            jobs: true,
            // A namespace's records and fields in each index.
            database_properties: true,
            ..dbine_driver::Capabilities::default()
        }
    }

    /// Namespaces only, by an alias (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    fn rename_database_script(
        &self,
        database: &str,
        new_name: &str,
        objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<dbine_driver::SyncScript> {
        rename::database_script(database, new_name, objects)
    }

    /// Indexes and the backups and collections they came from (see `deps`).
    fn supports_dependencies(&self) -> bool {
        true
    }

    /// Backups of serverless indexes and collections of pod ones (see
    /// `backup`).
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action)
    }

    /// One request per index, so no script without the session.
    fn create_database_script(
        &self,
        _name: &str,
        _options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        unsupported::err(unsupported::CREATE_DATABASE_SCRIPT)
    }

    fn alter_database_script(
        &self,
        _database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        unsupported::err(unsupported::ALTER_DATABASE)
    }

    /// No project configuration to set (see `unsupported::SETTINGS`).
    fn settings_script(
        &self,
        _changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::SETTINGS)
    }

    /// The vector, the metric, where it runs and the metadata indexed for
    /// filtering (see [`ddl`]).
    fn designer(&self) -> Option<dbine_driver::DesignerSpec> {
        Some(ddl::designer())
    }

    fn create_templates(&self) -> Vec<dbine_driver::CreateTemplate> {
        ddl::templates()
    }

    fn table_ddl(
        &self,
        table: &dbine_driver::TableSchema,
        parts: dbine_driver::DdlParts,
    ) -> Result<String> {
        ddl::table_ddl(table, parts)
    }

    /// One `PATCH` for what Pinecone changes in place, a warning for what
    /// needs the index made again (see [`sync`]).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    /// Upserts by id (see [`edit`]).
    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        if documents::keyed_by_doc_id(columns) {
            return documents::insert_script(target, columns, &[], rows);
        }
        edit::insert_script(target, columns, &[], rows)
    }

    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        if documents::keyed_by_doc_id(&names) {
            return documents::insert_script(target, &names, columns, rows);
        }
        edit::insert_script(target, &names, columns, rows)
    }

    /// Updates by id, or the record written whole (see [`edit`]).
    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        if documents::changes_by_doc_id(changes) {
            return documents::update_script(target, changes, &[]);
        }
        edit::update_script(target, changes, &[])
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        if documents::changes_by_doc_id(changes) {
            return documents::update_script(target, changes, types);
        }
        edit::update_script(target, changes, types)
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        if keys
            .first()
            .is_some_and(|k| k.iter().any(|(c, _)| c == index::DOC_ID))
        {
            return documents::delete_script(target, keys);
        }
        edit::delete_script(target, keys)
    }

    /// Batched upserts (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Every mode, by record id (see [`transfer`]); Pinecone has no
    /// transactions, so a failed write keeps what it wrote.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::ALL.to_vec()
    }

    /// Hash buckets by record id, summed and filtered while reading (see
    /// [`delta`]).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    /// The grid's filters as Pinecone's metadata filter (see [`browse`]).
    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        browse::filtered_browse(browse, filters)
    }

    /// By id ascending only: the list's own order (see [`browse`]).
    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        browse::sorted_browse(query, sort)
    }

    /// A vector index's `query`, dense or sparse (see [`vsearch`]).
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(vsearch::spec())
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        vsearch::search(target, req)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        Ok(Box::new(Pinecone::session(cfg, database).await?))
    }
}

impl Pinecone {
    async fn session(cfg: &ConnectionConfig, database: Option<&str>) -> Result<PineconeSession> {
        let key = cfg
            .option("api_key")
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Error::AuthFailed("Falta la clave de API de Pinecone.".into()))?;
        // The default control plane is always https.
        let tls = if cfg.host.trim().is_empty() {
            HttpTls::new(cfg, &tls_fields(), Some(true))?
        } else {
            http::tls_for(cfg, &tls_fields())?
        };
        let control = control_url(cfg, &tls);
        let version = cfg
            .option("api_version")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(API_VERSION)
            .to_string();
        let mut headers = HeaderMap::new();
        let mut hv = HeaderValue::from_str(key)
            .map_err(|_| Error::Connect("La clave de API tiene caracteres inválidos.".into()))?;
        hv.set_sensitive(true);
        headers.insert("Api-Key", hv);
        headers.insert(
            "X-Pinecone-API-Version",
            HeaderValue::from_str(&version)
                .map_err(|_| Error::Connect("Versión de la API no válida.".into()))?,
        );
        let client = tls
            .builder(
                reqwest::Client::builder()
                    .default_headers(headers)
                    .connect_timeout(http::CONNECT_TIMEOUT),
            )?
            .build()
            .map_err(|e| Error::Connect(format!("No se pudo crear el cliente HTTP: {e}")))?;
        let resp = client
            .get(format!("{control}/indexes"))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| tls.explain(http::net_err(e)))?;
        let status = resp.status().as_u16();
        let said = resp
            .headers()
            .get("x-pinecone-api-version")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.map_err(http::net_err)?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        if status >= 400 {
            return Err(Error::Connect(error_text(status, &body)));
        }
        if !J::parse(&body)
            .ok()
            .is_some_and(|j| j.get("indexes").is_some())
        {
            return Err(Error::Connect(format!(
                "El servidor no respondió como el plano de control de Pinecone: {}",
                http::clip(&body, 200)
            )));
        }
        let server = version_text(said.as_deref(), &version);
        Ok(PineconeSession {
            tls_pin: tls.pin_seen(),
            scheme: if control.starts_with("http://") {
                "http"
            } else {
                "https"
            },
            client,
            control,
            private: cfg.option("private_endpoints") == Some("true"),
            namespace: namespace_of(database),
            read_only: cfg.read_only,
            version: server,
            api_version: version,
            project_id: cfg
                .option("project_id")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
            indexes: Mutex::new(HashMap::new()),
        })
    }
}

/// What `server_version` says: the API version the server answers with
/// (`said`), or the one the connection asks for when it says none (Pinecone
/// Local).
fn version_text(said: Option<&str>, asked: &str) -> String {
    let v = said
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(asked);
    format!("Pinecone (API {v})")
}

pub struct PineconeSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    pub(crate) client: reqwest::Client,
    /// The control plane's URL.
    pub(crate) control: String,
    /// The scheme of the indexes' hosts: the control plane's.
    scheme: &'static str,
    /// Use each index's `private_host`.
    private: bool,
    /// The tab's namespace (`""`: the default one).
    pub(crate) namespace: String,
    pub(crate) read_only: bool,
    /// What `server_version` says.
    pub(crate) version: String,
    /// The API version the connection sends (`X-Pinecone-API-Version`).
    pub(crate) api_version: String,
    /// The project's id, when the connection gives it (Prometheus).
    pub(crate) project_id: Option<String>,
    /// Each index's description, read once until a request may change it.
    indexes: Mutex<HashMap<String, Arc<IndexInfo>>>,
}

impl PineconeSession {
    /// Sends a request to `url`; an answer of 400 and up is the server's
    /// error.
    pub(crate) async fn send(&self, method: &str, url: &str, body: Option<&str>) -> Result<J> {
        self.send_as(method, url, body, None).await
    }

    /// [`Self::send`] with another API version than the connection's.
    pub(crate) async fn send_as(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        version: Option<&str>,
    ) -> Result<J> {
        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| Error::Query(format!("Método HTTP no válido: {method}")))?;
        let mut rb = self.client.request(m, url);
        if let Some(v) = version {
            rb = rb.header("X-Pinecone-API-Version", v);
        }
        if let Some(b) = body {
            let ndjson = b.trim_start().starts_with('{')
                && serde_json::Deserializer::from_str(b)
                    .into_iter::<serde_json::Value>()
                    .count()
                    > 1;
            rb = rb
                .header(
                    reqwest::header::CONTENT_TYPE,
                    if ndjson {
                        "application/x-ndjson"
                    } else {
                        "application/json"
                    },
                )
                .body(b.to_string());
        }
        let (status, text) = send_with_retry(rb).await?;
        if status >= 400 {
            return Err(Error::Query(error_text(status, &text)));
        }
        Ok(J::parse(&text).unwrap_or(J::Str(text)))
    }

    /// A control-plane request.
    pub(crate) async fn control_call(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<J> {
        self.send(method, &format!("{}{path}", self.control), body)
            .await
    }

    /// The connection asks for API 2026-04 or later, so it can also speak
    /// 2026-07 to the document indexes (Pinecone Local, on 2025-01, has none).
    pub(crate) fn speaks_documents(&self) -> bool {
        self.api_version.as_str() >= API_VERSION
    }

    /// Whether `name` is a document index the session knows of.
    pub(crate) fn is_document(&self, name: &str) -> bool {
        self.indexes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .is_some_and(|i| i.document)
    }

    /// The API version a control-plane request needs when it isn't the
    /// connection's: 2026-07 to create a document index (a body with a
    /// `schema` and neither `dimension` nor `spec`), for the requests about
    /// one, to convert an index and for the conversion jobs.
    pub(crate) fn control_version(&self, r: &route::Routed) -> Option<&'static str> {
        if !self.speaks_documents() {
            return None;
        }
        let only = r.path_only().trim_end_matches('/');
        let segments: Vec<&str> = only.split('/').filter(|s| !s.is_empty()).collect();
        let documents = match segments.as_slice() {
            ["indexes"] if r.method == "POST" => r
                .body
                .as_deref()
                .and_then(|b| J::parse(b).ok())
                .is_some_and(|b| {
                    b.get("schema").is_some()
                        && b.get("dimension").is_none()
                        && b.get("spec").is_none()
                }),
            ["indexes", _, "convert"] | ["conversion-jobs", ..] => true,
            ["indexes", name, ..] => self.is_document(name),
            _ => false,
        };
        documents.then_some(route::DOCUMENTS_VERSION)
    }

    /// A data-plane request to `info`'s host.
    pub(crate) async fn data_call(
        &self,
        info: &IndexInfo,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<J> {
        let host = match (&info.private_host, self.private) {
            (Some(p), true) => p.as_str(),
            _ => info.host.as_str(),
        };
        if host.is_empty() {
            return Err(Error::Query(format!(
                "Pinecone no dio el host del índice «{}».",
                info.name
            )));
        }
        let url = format!("{}{path}", index::host_url(host, self.scheme));
        // A document index answers API 2026-07 on its host, whatever the
        // request; a legacy one, the connection's version, but for 2026-07's
        // own paths.
        let version = if info.document {
            Some(route::DOCUMENTS_VERSION)
        } else {
            route::version_for(path)
        };
        self.send_as(method, &url, body, version).await
    }

    /// Every index's description (`GET /indexes`), kept for the requests
    /// that follow.
    pub(crate) async fn list_indexes(&self) -> Result<Vec<Arc<IndexInfo>>> {
        let answer = self.control_call("GET", "/indexes", None).await?;
        let parse = |answer: &J| -> Vec<Arc<IndexInfo>> {
            answer
                .get("indexes")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .map(|i| Arc::new(IndexInfo::parse(i)))
                .filter(|i| !i.name.is_empty())
                .collect()
        };
        let mut list = parse(&answer);
        // API 2026-07 tells the document indexes apart: theirs is the
        // description DBine keeps; the legacy ones keep the 2026-04 one.
        if self.speaks_documents() {
            let url = format!("{}/indexes", self.control);
            if let Ok(newer) = self
                .send_as("GET", &url, None, Some(route::DOCUMENTS_VERSION))
                .await
            {
                for d in parse(&newer).into_iter().filter(|i| i.document) {
                    match list.iter_mut().find(|i| i.name == d.name) {
                        Some(slot) => *slot = d,
                        None => list.push(d),
                    }
                }
            }
        }
        let mut cache = self.indexes.lock().unwrap_or_else(|e| e.into_inner());
        for i in &list {
            cache.insert(i.name.clone(), i.clone());
        }
        Ok(list)
    }

    /// An index's description: the one kept, or `GET /indexes/<name>`.
    /// `wait`: an index that isn't ready (just created, scaling) is asked
    /// again until it is, for [`READY_WAIT`].
    pub(crate) async fn index(&self, name: &str, wait: bool) -> Result<Arc<IndexInfo>> {
        if let Some(i) = self
            .indexes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .filter(|i| i.ready || !wait)
        {
            return Ok(i.clone());
        }
        let started = std::time::Instant::now();
        let path = format!("/indexes/{}", index::seg(name));
        loop {
            // A document index describes itself with 2026-07; a legacy one,
            // with the connection's version.
            let newer = if self.speaks_documents() {
                self.send_as(
                    "GET",
                    &format!("{}{path}", self.control),
                    None,
                    Some(route::DOCUMENTS_VERSION),
                )
                .await
                .ok()
                .filter(index::is_document)
            } else {
                None
            };
            let answer = match newer {
                Some(n) => n,
                None => self.control_call("GET", &path, None).await?,
            };
            let info = Arc::new(IndexInfo::parse(&answer));
            if info.ready || !wait {
                self.indexes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(name.to_string(), info.clone());
                return Ok(info);
            }
            if matches!(
                info.state.as_str(),
                "Terminating" | "InitializationFailed" | "Failed"
            ) || started.elapsed() > READY_WAIT
            {
                return Err(Error::Query(format!(
                    "El índice «{name}» no está listo (estado {}): Pinecone todavía no atiende sus registros.",
                    info.state
                )));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    pub(crate) fn forget_indexes(&self) {
        self.indexes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// The namespaces of an index, as its stats give them (`""`: the default
    /// one), with their record counts.
    pub(crate) async fn namespaces(&self, info: &IndexInfo) -> Result<Vec<(String, u64)>> {
        let stats = self
            .data_call(info, "POST", "/describe_index_stats", Some("{}"))
            .await?;
        Ok(stats
            .get("namespaces")
            .and_then(J::as_obj)
            .map(|o| {
                o.iter()
                    .map(|(n, v)| {
                        (
                            n.clone(),
                            v.get("vectorCount").and_then(J::as_u64).unwrap_or(0),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn run_request(
        &self,
        req: &Request,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let mut routed = route::route(req)?;
        if self.read_only && !readonly::allows(req) {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {} {}. Solo se permiten los GET y las búsquedas, estadísticas y lecturas de registros.",
                req.method,
                req.path_only()
            )));
        }
        match routed.plane.clone() {
            Plane::Control => {
                // A request about an index the session hasn't described yet:
                // whether it's a document index decides the version.
                if let ["indexes", name, ..] = routed
                    .path_only()
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    let known = self
                        .indexes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains_key(*name);
                    if !known && self.speaks_documents() && *name != "create-for-model" {
                        let _ = self.index(name, false).await;
                    }
                }
                let url = format!("{}{}", self.control, routed.path);
                let answer = self
                    .send_as(
                        &routed.method,
                        &url,
                        routed.body.as_deref(),
                        self.control_version(&routed),
                    )
                    .await?;
                if routed.method != "GET" {
                    // It may create, change or delete an index.
                    self.forget_indexes();
                }
                rows::push_answer(out, &answer, None, max_rows);
            }
            Plane::Data(name) => {
                let info = self.index(&name, true).await?;
                route::with_namespace(&mut routed, &self.namespace);
                if let Some(limit) = route::take_documents_fetch(&mut routed) {
                    return self
                        .list_and_fetch_documents(&info, &routed, limit, max_rows, out)
                        .await;
                }
                if route::take_fetch_flag(&mut routed) {
                    return self.list_and_fetch(&info, &routed, max_rows, out).await;
                }
                let by_metadata = routed.method == "POST"
                    && routed.path_only().trim_end_matches('/') == "/vectors/fetch_by_metadata";
                if by_metadata && !info.lists() {
                    return self.metadata_by_query(&info, &routed, max_rows, out).await;
                }
                let answer = match self
                    .data_call(&info, &routed.method, &routed.path, routed.body.as_deref())
                    .await
                {
                    // A server without it (Pinecone Local): the query's way.
                    Err(e) if by_metadata && transfer::no_endpoint(&e) => {
                        return self.metadata_by_query(&info, &routed, max_rows, out).await;
                    }
                    r => r?,
                };
                rows::push_answer(out, &answer, Some(&info), max_rows);
            }
        }
        Ok(())
    }
}

#[dbine_driver::async_trait]
impl Session for PineconeSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(readonly::changes(text))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    /// The namespaces of every index (each one's stats), `__default__`
    /// first: a namespace is a database, and holds every index.
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let indexes = self.list_indexes().await?;
        let this: &PineconeSession = self;
        let aliases = self.speaks_documents();
        let found: Vec<Vec<(String, u64)>> = futures::stream::iter(indexes)
            .map(|i| async move {
                let mut ns = match this.namespaces(&i).await {
                    Ok(ns) => ns,
                    Err(e) => {
                        tracing::warn!("pinecone: namespaces of {}: {e}", i.name);
                        Vec::new()
                    }
                };
                // A namespace alias (API 2026-07) is a database of its own:
                // a tab on it reaches its namespace.
                if aliases && i.ready {
                    if let Ok(a) = this.aliases_of(&i).await {
                        ns.extend(a.into_iter().map(|(n, _)| (n, 0)));
                    }
                }
                ns
            })
            .buffer_unordered(PARALLEL)
            .collect()
            .await;
        let mut names: Vec<String> = found
            .into_iter()
            .flatten()
            .map(|(n, _)| n)
            .filter(|n| !n.is_empty() && n != DEFAULT_NAMESPACE)
            .collect();
        names.sort();
        names.dedup();
        names.insert(0, DEFAULT_NAMESPACE.to_string());
        Ok(names)
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let mut out: Vec<DbObject> = self
            .list_indexes()
            .await?
            .iter()
            .map(|i| objects_page::object(&i.name))
            .collect();
        out.sort_by_key(|o| o.name.to_lowercase());
        Ok(out)
    }

    /// A folder of the tree (see `objects_page`).
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(query).await
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let info = self.index(&obj.name, false).await?;
        if info.document {
            let sample = if info.ready {
                self.document_sample(&info).await?
            } else {
                Vec::new()
            };
            return Ok(documents::columns(&info, &sample));
        }
        let sample = if info.ready {
            self.sample(&info).await?
        } else {
            Vec::new()
        };
        Ok(index::columns(&info, &sample))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let info = self.index(&obj.name, false).await?;
        if info.document {
            return Ok(Some(documents::definition(&info)));
        }
        Ok(Some(index::definition(&info)))
    }

    /// DBine's read of records: list the ids (in order) and fetch them.
    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        if self.is_document(&obj.name) {
            return documents::browse_query(&obj.name, &self.namespace, limit);
        }
        records::browse_query(&obj.name, &self.namespace, limit)
    }

    /// One read by metadata per index whose filter ORs an `$eq` per key
    /// (see [`value_search`]); exact only. `None` for the whole database.
    async fn search_values(
        &mut self,
        search: &dbine_driver::value_search::ValueSearch,
    ) -> Result<Option<dbine_driver::value_search::ValueSearchReport>> {
        let Some(table) = &search.table else {
            return Ok(None);
        };
        let browse = self.browse_query(table, search.row_limit());
        let Some(text) = value_search::request(&browse, search)? else {
            return Ok(Some(Default::default()));
        };
        let mut out = QueryOutcome::default();
        self.execute(&text, search.row_limit() as usize, &mut out)
            .await?;
        Ok(Some(value_search::report(search, &out)))
    }

    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let cmds = console::parse_located(text).map_err(|e| {
            Error::from(
                ScriptError::new(e.message)
                    .at_offset(e.offset)
                    .at_line(e.line),
            )
        })?;
        if cmds.is_empty() {
            return Err(Error::Query(
                "No hay ninguna petición para ejecutar.".into(),
            ));
        }
        let own = out.current_statement.is_none();
        for (i, c) in cmds.iter().enumerate() {
            let step = Step::start(out, own, i, c.offset, c.line);
            let r = match &c.command {
                Command::Http(req) => self.run_request(req, max_rows, out).await,
                Command::Sql(_) => Err(Error::Query(
                    "Pinecone no tiene SQL: escribí una petición de su API, por ejemplo POST /indexes/<índice>/query con un cuerpo JSON."
                        .into(),
                )),
            };
            step.end(out, r)?;
        }
        Ok(())
    }

    /// Every index with its settings and a sample of the tab's namespace
    /// (see [`schema`]).
    async fn database_schema(&mut self) -> Result<Vec<dbine_driver::TableSchema>> {
        schema::database_schema(self).await
    }

    /// Each index's records in the tab's namespace.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        schema::row_estimates(self).await
    }

    /// Listed and fetched, typed cells (see [`transfer`]).
    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        self.transfer_read(spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        self.transfer_load(spec, columns, source, progress).await
    }

    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        self.transfer_write(spec, columns, source, progress).await
    }

    /// Pinecone's ids are text: the sync groups by hash.
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        let _ = (table, column);
        Err(Error::Unsupported(
            "los ids de Pinecone son texto: no tienen un menor y un mayor por los que dividir"
                .into(),
        ))
    }

    async fn delta_summary(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
    ) -> Result<Vec<dbine_driver::BucketSum>> {
        self.delta_summary_of(spec).await
    }

    async fn delta_apply(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
        buckets: &[i64],
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::DeltaResult> {
        self.delta_apply_to(spec, buckets, columns, source, progress)
            .await
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        self.monitor_snapshot().await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        self.process_list().await
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        self.cancel_process(id).await
    }

    /// The project's indexes (see `health`): every namespace shares them.
    async fn health_checks(
        &mut self,
        _database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health().await
    }

    /// An index's backups and what was restored from them (see `deps`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_depends(target).await
    }

    /// The backup or collection an index came from.
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_it_uses(target).await
    }

    async fn lineage_graph(
        &mut self,
        _database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        self.lineage(scope).await
    }

    /// An index's backup schedules and imports.
    async fn job_dependents(
        &mut self,
        _database: &str,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.job_dependents_of(target).await
    }

    async fn job_references(
        &mut self,
        _database: &str,
        job_id: &str,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.job_references_of(job_id).await
    }

    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        self.job_list().await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        self.job_detail_of(id).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        self.job_runs_of(id, limit).await
    }

    async fn run_job(&mut self, id: &str) -> Result<()> {
        self.job_run(id).await
    }

    async fn stop_job(&mut self, id: &str) -> Result<()> {
        self.job_stop(id).await
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.job_enable(id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        self.job_script_of(id).await
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.namespace_properties(database).await
    }

    async fn alter_database(
        &mut self,
        _database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        unsupported::err(unsupported::ALTER_DATABASE)
    }

    /// A namespace in every serverless index (see `namespaces`).
    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.create_namespace(name).await
    }

    async fn drop_database(&mut self, name: &str) -> Result<()> {
        self.drop_namespace(name).await
    }

    /// Every backup and collection of the project; a namespace has none of
    /// its own.
    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        self.backup_list().await
    }

    /// No project configuration to read (see `unsupported::SETTINGS`).
    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        unsupported::err(unsupported::SETTINGS)
    }

    /// The filter operators and the requests' keys (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog())
    }

    // What the API doesn't offer (see `unsupported`).

    async fn index_usage(
        &mut self,
        _table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        unsupported::err(unsupported::INDEX_USAGE)
    }

    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        unsupported::err(unsupported::USERS)
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        unsupported::err(unsupported::USERS)
    }

    async fn grants(&mut self, _principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        unsupported::err(unsupported::USERS)
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        unsupported::err(unsupported::USERS)
    }

    async fn profiler_start(
        &mut self,
        _opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        unsupported::err(unsupported::PROFILER)
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        unsupported::err(unsupported::PROFILER)
    }

    async fn explain(&mut self, _: &str, _: bool, _: usize, _: &mut QueryOutcome) -> Result<()> {
        unsupported::err(unsupported::EXPLAIN)
    }

    async fn execute_bound(
        &mut self,
        _: &dbine_driver::BoundStatement,
        _: usize,
        _: &mut QueryOutcome,
    ) -> Result<()> {
        unsupported::err(unsupported::BOUND)
    }

    async fn run_read_only(&mut self, _: &str, _: usize, _: &mut QueryOutcome) -> Result<()> {
        unsupported::err(unsupported::READ_ONLY)
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn kill_session(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        unsupported::err(unsupported::SCHEDULER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_document_indexs_records_and_the_aliases_go_with_api_2026_07() {
        let m = mock::serve(|host, r| match r.path.as_str() {
            "/indexes" => (
                200,
                format!(r#"{{"indexes":[{}]}}"#, mock::serverless("docs", host)),
            ),
            "/indexes/docs" => (200, mock::serverless("docs", host)),
            _ => (200, "{}".into()),
        })
        .await;
        let mut s: Box<dyn Session> = Box::new(m.session(false, None).await);
        let mut out = QueryOutcome::default();
        s.execute(
            "POST /indexes/docs/namespaces/en/documents/search\n{\"top_k\": 1}\n\nGET /indexes/docs/namespace-aliases\n\nPOST /indexes/docs/query\n{\"topK\": 1}\n\nGET /indexes/docs",
            10,
            &mut out,
        )
        .await
        .unwrap();
        let versions: Vec<(String, String)> = m
            .seen()
            .into_iter()
            .map(|r| (r.path.split('?').next().unwrap().to_string(), r.version))
            .collect();
        let of = |p: &str| {
            versions
                .iter()
                .find(|(x, _)| x == p)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(of("/namespaces/en/documents/search"), Some("2026-07"));
        assert_eq!(of("/namespace-aliases"), Some("2026-07"));
        assert_eq!(of("/query"), Some(API_VERSION));
        // A legacy index is described with the connection's version (after
        // 2026-07 says it isn't a document index).
        assert!(versions
            .iter()
            .any(|(p, v)| p == "/indexes/docs" && v == API_VERSION));
    }

    #[tokio::test]
    async fn the_version_is_the_servers_or_else_the_one_asked_for() {
        assert_eq!(
            version_text(Some("2025-10"), API_VERSION),
            "Pinecone (API 2025-10)"
        );
        assert_eq!(version_text(Some(" "), "2026-04"), "Pinecone (API 2026-04)");
        // A server that says none (Pinecone Local, as this stand-in).
        let m = mock::serve(|_, r| match r.path.as_str() {
            "/indexes" => (200, r#"{"indexes":[]}"#.into()),
            _ => (404, "{}".into()),
        })
        .await;
        let mut s = m.session(false, None).await;
        assert_eq!(s.server_version().await.unwrap(), "Pinecone (API 2026-04)");
    }

    #[test]
    fn every_operation_is_offered_or_refused_with_its_reason() {
        let d = Pinecone;
        let c = d.capabilities();
        assert!(c.vectors && c.create_database && c.drop_database && c.monitor);
        assert!(c.processes && c.cancel_query && c.jobs && c.database_properties);
        assert!(!c.blocking && !c.kill_session && !c.scheduler && !c.foreign_keys);
        assert!(d.supports_dependencies() && d.backup().is_some());
        assert!(!d.supports_profiler() && !d.supports_explain() && !d.supports_index_usage());
        assert!(!c.server_settings && !d.supports_settings_script());
        for e in [
            d.create_database_script("x", &Default::default())
                .unwrap_err(),
            d.alter_database_script("x", &Default::default())
                .unwrap_err(),
            d.settings_script(&Default::default()).unwrap_err(),
        ] {
            assert!(
                matches!(e, Error::Unsupported(ref m) if m.contains("Pinecone") || m.contains("namespace")),
                "{e:?}"
            );
        }
    }

    #[tokio::test]
    async fn what_pinecone_has_not_says_why() {
        let m = mock::serve(|_, r| match r.path.as_str() {
            "/indexes" => (200, r#"{"indexes":[]}"#.into()),
            _ => (404, "Not Found".into()),
        })
        .await;
        let mut s: Box<dyn Session> = Box::new(m.session(false, None).await);
        let mut out = QueryOutcome::default();
        let obj = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "x".into(),
        };
        let reasons = [
            s.index_usage(&obj).await.map(|_| ()).unwrap_err(),
            s.permissions(None).await.map(|_| ()).unwrap_err(),
            s.principals().await.map(|_| ()).unwrap_err(),
            s.grants("k").await.map(|_| ()).unwrap_err(),
            s.privileges().await.map(|_| ()).unwrap_err(),
            s.profiler_start(&Default::default())
                .await
                .map(|_| ())
                .unwrap_err(),
            s.profiler_poll().await.map(|_| ()).unwrap_err(),
            s.explain("GET /indexes", false, 10, &mut out)
                .await
                .unwrap_err(),
            s.run_read_only("GET /indexes", 10, &mut out)
                .await
                .unwrap_err(),
            s.blocking().await.map(|_| ()).unwrap_err(),
            s.kill_session("1").await.unwrap_err(),
            s.scheduler_info().await.map(|_| ()).unwrap_err(),
            s.alter_database("en", &Default::default())
                .await
                .unwrap_err(),
            s.server_settings(None).await.map(|_| ()).unwrap_err(),
        ];
        for e in reasons {
            assert!(
                matches!(e, Error::Unsupported(ref m) if m.starts_with("Pinecone")),
                "{e:?}"
            );
        }
        assert!(!s.function_catalog().await.unwrap().is_empty());
    }

    #[test]
    fn the_form_asks_for_the_key_and_an_optional_control_plane() {
        let i = info();
        assert_eq!(
            (i.id, i.name, i.databases_label),
            ("pinecone", "Pinecone", "Namespaces")
        );
        let key = i.fields.iter().find(|f| f.key == "api_key").unwrap();
        assert!(key.secret && key.required);
        assert!(i.fields.iter().any(|f| f.key == "host" && !f.required));
        assert!(i.fields.iter().any(|f| f.key == "read_only"));
        // TLS: on and verified for a new connection.
        let https = i.fields.iter().find(|f| f.key == "https").unwrap();
        assert_eq!(https.default, "true");
        let verify = i.fields.iter().find(|f| f.key == "ssl_verify").unwrap();
        assert_eq!(verify.default, "true");
        assert!(i.fields.iter().any(|f| f.key == "ssl_ca_certs"));
        assert_eq!(i.object_kinds.len(), 1);
        assert_eq!(i.object_kinds[0].id, kinds::COLLECTION);
    }

    /// A local server that answers 429 `times` times, then 200.
    async fn busy_server(times: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for i in 0.. {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let reply = if i < times {
                    "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}".to_string()
                };
                let _ = s.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://{addr}/x")
    }

    #[tokio::test]
    async fn a_request_turned_away_for_the_rate_limit_is_sent_again() {
        let client = reqwest::Client::new();
        let url = busy_server(2).await;
        let (status, body) = send_with_retry(client.post(&url).body("{}")).await.unwrap();
        assert_eq!((status, body.as_str()), (200, "{\"ok\":true}"));
        // Past the retries, the server's answer.
        let url = busy_server(10).await;
        let (status, _) = send_with_retry(client.get(&url)).await.unwrap();
        assert_eq!(status, 429);
    }

    #[test]
    fn errors_say_the_servers_message() {
        assert_eq!(
            error_text(
                404,
                r#"{"error":{"code":"NOT_FOUND","message":"Resource x not found"},"status":404}"#
            ),
            "Resource x not found (HTTP 404)"
        );
        assert_eq!(
            error_text(
                400,
                r#"{"code":3,"message":"Vector dimension 2 does not match the dimension of the index 3","details":[]}"#
            ),
            "Vector dimension 2 does not match the dimension of the index 3 (HTTP 400)"
        );
        assert_eq!(
            error_text(422, "Failed to deserialize"),
            "Failed to deserialize (HTTP 422)"
        );
        assert_eq!(error_text(400, ""), "HTTP 400");
    }

    #[test]
    fn a_database_is_a_namespace() {
        assert_eq!(namespace_of(None), "");
        assert_eq!(namespace_of(Some("")), "");
        assert_eq!(namespace_of(Some("__default__")), "");
        assert_eq!(namespace_of(Some("tenant-a")), "tenant-a");
    }

    #[test]
    fn the_control_plane_is_api_pinecone_io_unless_named() {
        let fields = tls_fields();
        let url = |host: &str| {
            let cfg = ConnectionConfig {
                host: host.into(),
                ..Default::default()
            };
            let tls = if host.is_empty() {
                HttpTls::new(&cfg, &fields, Some(true)).unwrap()
            } else {
                http::tls_for(&cfg, &fields).unwrap()
            };
            control_url(&cfg, &tls)
        };
        assert_eq!(url(""), "https://api.pinecone.io");
        assert_eq!(url("http://localhost:5080/"), "http://localhost:5080");
        assert_eq!(
            url("https://pinecone.internal.example.com"),
            "https://pinecone.internal.example.com"
        );
    }
}
