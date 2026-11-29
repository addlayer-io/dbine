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

mod browse;
mod ddl;
mod delta;
mod edit;
mod index;
mod objects_page;
mod readonly;
mod records;
mod route;
mod rows;
mod schema;
mod sync;
mod transfer;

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
        family: Family::Search,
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
Cada registro es una fila: su id, el puntaje si la búsqueda lo da, los campos de la metadata, values (el vector denso) y sparse_values.";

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
            ..dbine_driver::Capabilities::default()
        }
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
        edit::insert_script(target, columns, &[], rows)
    }

    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        edit::insert_script(target, &names, columns, rows)
    }

    /// Updates by id, or the record written whole (see [`edit`]).
    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        edit::update_script(target, changes, &[])
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        edit::update_script(target, changes, types)
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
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

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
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
        let server = match said {
            Some(v) => format!("Pinecone (API {v})"),
            None => format!("Pinecone (API {version} pedida; el servidor no dice la suya)"),
        };
        Ok(Box::new(PineconeSession {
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
            indexes: Mutex::new(HashMap::new()),
        }))
    }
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
    version: String,
    /// Each index's description, read once until a request may change it.
    indexes: Mutex<HashMap<String, Arc<IndexInfo>>>,
}

impl PineconeSession {
    /// Sends a request to `url`; an answer of 400 and up is the server's
    /// error.
    pub(crate) async fn send(&self, method: &str, url: &str, body: Option<&str>) -> Result<J> {
        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| Error::Query(format!("Método HTTP no válido: {method}")))?;
        let mut rb = self.client.request(m, url);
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
        self.send(method, &url, body).await
    }

    /// Every index's description (`GET /indexes`), kept for the requests
    /// that follow.
    pub(crate) async fn list_indexes(&self) -> Result<Vec<Arc<IndexInfo>>> {
        let answer = self.control_call("GET", "/indexes", None).await?;
        let list: Vec<Arc<IndexInfo>> = answer
            .get("indexes")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(|i| Arc::new(IndexInfo::parse(i)))
            .filter(|i| !i.name.is_empty())
            .collect();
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
        loop {
            let answer = self
                .control_call("GET", &format!("/indexes/{}", index::seg(name)), None)
                .await?;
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
                let answer = self
                    .control_call(&routed.method, &routed.path, routed.body.as_deref())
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
        let found: Vec<Vec<(String, u64)>> = futures::stream::iter(indexes)
            .map(|i| async move {
                match this.namespaces(&i).await {
                    Ok(ns) => ns,
                    Err(e) => {
                        tracing::warn!("pinecone: namespaces of {}: {e}", i.name);
                        Vec::new()
                    }
                }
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
        let sample = if info.ready {
            self.sample(&info).await?
        } else {
            Vec::new()
        };
        Ok(index::columns(&info, &sample))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let info = self.index(&obj.name, false).await?;
        Ok(Some(index::definition(&info)))
    }

    /// DBine's read of records: list the ids (in order) and fetch them.
    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        records::browse_query(&obj.name, &self.namespace, limit)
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
