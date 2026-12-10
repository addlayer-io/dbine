//! Chroma, the vector database: its REST API v2, written in the console as
//! `METHOD /path` and a JSON body, parsed by the Elasticsearch crate's
//! console as Qdrant and Solr do.
//!
//! The tree: the connection is one tenant (a field, or the key's own on
//! Chroma Cloud); its databases are DBine's database level, and each
//! holds collections. Chroma has no request that lists tenants, a Cloud key
//! belongs to one tenant, and databases are listed, made and dropped like
//! any engine's, so the database level is Chroma's database.
//!
//! A record is a row: its id, the distance when a query ranks, its
//! document, its metadata keys and its embedding (see `rows`).

use dbine_driver::{
    kinds, Capabilities, ColumnInfo, ConnectionConfig, DbObject, Driver, DriverInfo, Error, Family,
    Field, FieldKind, Language, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ScriptError,
    ScriptStatement, Session, TlsLevel, TlsSupport,
};
use dbine_driver_elasticsearch::console::{self, Command, Request};
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use dbine_driver_elasticsearch::steps::Step;
use dbine_driver_elasticsearch::tls::HttpTls;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

mod browse;
mod collection;
mod ddl;
mod delta;
mod deps;
mod drop_guard;
mod edit;
mod functions;
mod health;
mod index_usage;
mod monitor;
mod objects_page;
mod paths;
mod permissions;
mod properties;
mod readonly;
mod rename;
mod rows;
mod schema;
mod server;
mod settings;
mod sync;
mod transfer;
mod unsupported;
mod value_search;
mod vsearch;

pub use collection::Info;

pub const DEFAULT_PORT: u16 = 8000;

/// Records the sample of a collection reads to know its metadata keys.
const SAMPLE: u32 = 100;

/// Collections and databases read per request when listing them.
const PAGE: usize = 1000;

pub const DEFAULT_TENANT: &str = "default_tenant";
pub const DEFAULT_DATABASE: &str = "default_database";

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(Chroma)]
}

struct Chroma;

/// TLS as Chroma's clients name it: `ssl` and `ssl_verify`
/// (`chroma_server_ssl_verify`), plus a CA file.
fn tls_fields() -> Vec<Field> {
    vec![
        Field::tls_switch(
            "ssl",
            "ssl",
            TlsLevel::VerifyFull,
            TlsLevel::Off,
            true,
            ["false", "false", "true", "true"],
        )
        .help("Una URL escrita en el servidor usa su propio esquema (http:// o https://)."),
        Field::tls_skip_verify(
            "ssl_verify",
            "ssl_verify",
            true,
            ["true", "false", "true", "false"],
        ),
        Field::tls_cacert(),
    ]
}

fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "chroma",
        name: "Chroma",
        family: Family::Vector,
        language: Language::Json,
        dialect: "",
        default_port: DEFAULT_PORT,
        fields: vec![
            Field::host()
                .placeholder("localhost o https://api.trychroma.com")
                .help("Nombre del servidor o URL completa. Si la URL no trae puerto, se usa el del campo Puerto."),
            Field::port().default_value("8000"),
            Field::new("api_key", "Clave de API", FieldKind::Password)
                .secret()
                .help("La de Chroma Cloud, o el token que pide el servidor. Vacía si el servidor no pide."),
            Field::new(
                "auth_header",
                "Encabezado de la clave",
                FieldKind::Select(vec![
                    ("x-chroma-token", "X-Chroma-Token"),
                    ("authorization", "Authorization: Bearer"),
                ]),
            )
            .default_value("x-chroma-token")
            .help("Chroma Cloud la lee de X-Chroma-Token; un servidor con token propio o un proxy suele leerla de Authorization: Bearer."),
            Field::new("tenant", "Tenant", FieldKind::Text)
                .placeholder("default_tenant")
                .help("Vacío: el de la clave (Chroma Cloud) o default_tenant."),
            Field::database()
                .placeholder("default_database")
                .help("La que se abre primero; el árbol muestra todas las del tenant."),
        ]
        .into_iter()
        .chain(tls_fields())
        .chain([Field::read_only()])
        .collect(),
        databases_label: "Bases de datos",
        has_schemas: false,
        object_kinds: vec![ObjectKindInfo::new(
            kinds::COLLECTION,
            "Colecciones",
            true,
            true,
            true,
        )],
    })
}

pub const QUERY_HELP: &str = "Sintaxis de consola de Chroma (API v2): una petición por bloque, `MÉTODO /ruta` y un cuerpo JSON opcional; \
los bloques se separan con una línea en blanco. Las rutas /collections… van a la base y el tenant de la conexión, /databases… a su tenant, \
y las demás a /api/v2 (también se aceptan las rutas completas /api/v2/…). Una colección se nombra por su nombre o por su id.\n\
  GET /collections\n\
  GET /collections/<colección>\n\
  POST /collections/<colección>/get     + {\"limit\": 10, \"include\": [\"documents\", \"metadatas\", \"embeddings\"]}\n\
  POST /collections/<colección>/query   + {\"query_embeddings\": [[0.1, 0.2, …]], \"n_results\": 5, \"where\": {\"genero\": \"ensayo\"}}\n\
  GET /collections/<colección>/count\n\
  POST /collections/<colección>/upsert  + {\"ids\": [\"a\"], \"embeddings\": [[…]], \"documents\": [\"…\"], \"metadatas\": [{…}]}\n\
Cada registro es una fila: su id, la distancia si la consulta la da, el documento, las claves de los metadatos y el embedding.\n\
Cuidado con DELETE /collections/<colección> en el servidor propio de Chroma (visto en la 1.4.4): deja en su SQLite las listas de los metadatos de la colección, \
y los registros nuevos de otras colecciones las muestran como suyas; para evitarlo, borrá antes sus registros (POST /collections/<colección>/delete con sus ids). \
Los borrados de DBine lo hacen solos: su DELETE lleva ?dbine_records_first=true y borra antes los registros que tienen listas.";

/// The key's header: `X-Chroma-Token` (Chroma Cloud) or `Authorization:
/// Bearer`.
fn auth_header(cfg: &ConnectionConfig) -> Option<(&'static str, String)> {
    let key = cfg
        .option("api_key")
        .map(str::trim)
        .filter(|k| !k.is_empty())?;
    Some(match cfg.option("auth_header") {
        Some("authorization") => ("authorization", format!("Bearer {key}")),
        _ => ("x-chroma-token", key.to_string()),
    })
}

/// A client that sends the key on every request, with the connection's TLS
/// settings.
fn client(tls: &HttpTls, cfg: &ConnectionConfig) -> Result<reqwest::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some((name, value)) = auth_header(cfg) {
        let mut hv = reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| Error::Connect("La clave de API tiene caracteres inválidos.".into()))?;
        hv.set_sensitive(true);
        headers.insert(name, hv);
    }
    tls.builder(
        reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(http::CONNECT_TIMEOUT),
    )?
    .build()
    .map_err(|e| Error::Connect(format!("No se pudo crear el cliente HTTP: {e}")))
}

/// Chroma's own server keeps its catalog in SQLite, which refuses a write
/// while another holds the lock ("database is locked"): worth a retry.
pub fn busy(status: u16, body: &str) -> bool {
    status == 500 && body.contains("database is locked")
}

/// What a read-only connection answers, each a whole sentence.
pub const READ_ONLY_CREATE_DATABASE: &str =
    "Conexión de solo lectura: no se puede crear una base de datos.";
pub const READ_ONLY_DROP_DATABASE: &str =
    "Conexión de solo lectura: no se puede borrar una base de datos.";
pub const READ_ONLY_WRITE_RECORDS: &str =
    "Conexión de solo lectura: no se pueden escribir registros.";

/// Tries a request again this many times while the server is [`busy`].
const BUSY_RETRIES: u32 = 4;

/// `POST /databases` with the new database's name.
fn database_request(name: &str) -> String {
    let body = J::Obj(vec![("name".into(), J::Str(name.to_string()))]);
    format!("POST /databases\n{}", body.pretty())
}

/// Chroma's error text: `{"error": "…", "message": "…"}`, else the body.
pub fn error_text(status: u16, body: &str) -> String {
    let parsed = J::parse(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|j| j.get("message"))
        .map(J::text)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| http::clip(body.trim(), 300));
    match (message.is_empty(), status) {
        // Chroma answers an unknown route with an empty 404.
        (true, 404) => "La API de Chroma no tiene esa ruta (HTTP 404)".into(),
        (true, _) => format!("HTTP {status}"),
        // What the server doesn't implement: a 501, or the 500 of
        // indexing_status on Chroma's own server.
        (false, 501) | (false, 500) if status == 501 || message.ends_with("is not implemented") => {
            format!("Este servidor de Chroma no implementa ese pedido. Lo que dijo el servidor: {message} (HTTP {status})")
        }
        (false, _) => format!("{message} (HTTP {status})"),
    }
}

/// The server answered that it doesn't implement the request: Chroma's own
/// server, for what only Chroma Cloud had (see [`error_text`]).
pub fn local_only(e: &Error) -> bool {
    matches!(e, Error::Query(m)
        if m.ends_with("(HTTP 501)") || m.ends_with("is not implemented (HTTP 500)"))
}

#[dbine_driver::async_trait]
impl Driver for Chroma {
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

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            vectors: true,
            // The tenant's databases (`POST` and `DELETE /databases…`).
            create_database: true,
            drop_database: true,
            // The heartbeat, healthcheck, counts and, on Chroma Cloud, what
            // is left to index (see `monitor`).
            monitor: true,
            // Read-only facts of a database and the key (see `properties`).
            database_properties: true,
            // The API's version and the server's limits (see `settings`).
            server_settings: true,
            ..Capabilities::default()
        }
    }

    /// Nothing in Chroma's API changes its configuration (see `settings`).
    fn settings_script(
        &self,
        _changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        Err(Error::Unsupported(settings::NO_SCRIPT.into()))
    }

    /// The record id, the document's full-text index, each metadata key's
    /// inverted index and the embedding's (see `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// A field's index; on Chroma Cloud, the attached function that writes
    /// a collection (see `deps`).
    fn supports_dependencies(&self) -> bool {
        true
    }

    /// Collections, with `PUT … new_name` (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        let _ = (database, changes);
        unsupported::err(unsupported::ALTER_DATABASE)
    }

    fn rename_database_script(
        &self,
        database: &str,
        new_name: &str,
        objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<dbine_driver::SyncScript> {
        let _ = (database, new_name, objects);
        unsupported::err(unsupported::RENAME_DATABASE)
    }

    /// The embedding's index, metadata keys and the collection's settings
    /// (see [`ddl`]).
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

    /// `PUT` what Chroma changes in place, a warning for what needs the
    /// collection made again (see [`sync`]).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    /// `add` requests (see [`edit`]).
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

    /// One `update` per record (see [`edit`]).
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

    /// Every mode, by record id (see [`transfer`]); Chroma has no
    /// transactions, so a failed write keeps what it wrote.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::ALL.to_vec()
    }

    /// Hash buckets by record id, summed and filtered while paging (see
    /// [`delta`]).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    /// The grid's filters as the `get`'s `ids`, `where` and
    /// `where_document` (see [`browse`]).
    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        browse::filtered_browse(browse, filters)
    }

    /// Chroma's `get` has no order: the grid sorts (see [`browse`]).
    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        browse::sorted_browse(query, sort)
    }

    /// `query` with the collection's embedding (see [`vsearch`]).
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

    /// The console request [`Session::create_database`] sends.
    fn create_database_script(
        &self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        let _ = options;
        Ok(database_request(name))
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let tls = http::tls_for(cfg, &tls_fields())?;
        let base = http::base_url(cfg, DEFAULT_PORT, &tls);
        let client = client(&tls, cfg)?;
        let get = |path: &str| {
            let rb = client
                .get(format!("{base}{}{path}", paths::API))
                .timeout(Duration::from_secs(20));
            async { http::send(rb).await.map_err(|e| tls.explain(e)) }
        };
        let (status, body) = get("/heartbeat").await?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        if status >= 400 || !body.contains("heartbeat") {
            return Err(Error::Connect(format!(
                "El servidor no respondió como Chroma (API v2, /api/v2/heartbeat): {}",
                http::clip(&error_text(status, &body), 200)
            )));
        }
        let (_, body) = get("/version").await?;
        let version = format!(
            "Chroma {}",
            J::parse(&body).map(|v| v.text()).unwrap_or(body)
        );
        // Who the key is: its tenant and databases (Chroma Cloud).
        let (status, body) = get("/auth/identity").await?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        let identity = J::parse(&body).ok().filter(|_| status < 400);
        let tenant = cfg
            .option("tenant")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| {
                identity
                    .as_ref()
                    .and_then(|i| i.get("tenant"))
                    .map(J::text)
                    .filter(|t| !t.is_empty())
            })
            .unwrap_or_else(|| DEFAULT_TENANT.into());
        let database = database
            .map(str::to_string)
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .or_else(|| Some(cfg.database.trim().to_string()).filter(|d| !d.is_empty()))
            .or_else(|| {
                identity
                    .as_ref()
                    .and_then(|i| i.get("databases"))
                    .and_then(J::as_arr)
                    .and_then(|d| d.iter().map(J::text).find(|d| !d.is_empty() && d != "*"))
            })
            .unwrap_or_else(|| DEFAULT_DATABASE.into());
        // Chroma lists nothing for a tenant or database that isn't there:
        // say so instead of showing an empty tree.
        let (status, body) = get(&format!(
            "/tenants/{}/databases/{}",
            paths::seg(&tenant),
            paths::seg(&database)
        ))
        .await?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        if status >= 400 {
            return Err(Error::Connect(error_text(status, &body)));
        }
        Ok(Box::new(ChromaSession {
            tls_pin: tls.pin_seen(),
            has_key: auth_header(cfg).is_some(),
            client,
            base,
            tenant,
            database,
            read_only: cfg.read_only,
            version,
            infos: Mutex::new(HashMap::new()),
        }))
    }
}

pub struct ChromaSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    /// The connection sends an API key.
    pub(crate) has_key: bool,
    pub(crate) client: reqwest::Client,
    /// `http(s)://host:port`.
    pub(crate) base: String,
    pub(crate) tenant: String,
    pub(crate) database: String,
    read_only: bool,
    version: String,
    /// Each collection's info (id, dimension, configuration), by its
    /// collections path and name; forgotten by any request that may change
    /// one.
    infos: Mutex<HashMap<String, Arc<Info>>>,
}

impl ChromaSession {
    /// Sends a request to an [`paths::absolute`] path; an answer of 400 and
    /// up is the server's error.
    pub(crate) async fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<J> {
        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| Error::Query(format!("Método HTTP no válido: {method}")))?;
        let mut attempt = 0;
        let (status, text) = loop {
            let mut rb = self
                .client
                .request(m.clone(), format!("{}{path}", self.base));
            if let Some(b) = body {
                rb = rb
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(b.to_string());
            }
            let (status, text) = http::send(rb).await?;
            // A write refused while SQLite was locked didn't happen: again.
            if busy(status, &text) && attempt < BUSY_RETRIES {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(50 << attempt)).await;
                continue;
            }
            break (status, text);
        };
        if status >= 400 {
            return Err(Error::Query(error_text(status, &text)));
        }
        if text.trim().is_empty() {
            return Ok(J::Null);
        }
        Ok(J::parse(&text).unwrap_or(J::Str(text)))
    }

    /// The connection's database's collections path.
    pub(crate) fn collections(&self) -> String {
        paths::collections(&self.tenant, &self.database)
    }

    /// A collection's info, read once until a request may change it.
    pub(crate) async fn info_at(&self, collections: &str, name: &str) -> Result<Arc<Info>> {
        let key = format!("{collections}/{name}");
        if let Some(i) = self
            .infos
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return Ok(i.clone());
        }
        let raw = self
            .call("GET", &format!("{collections}/{}", paths::seg(name)), None)
            .await?;
        let info = Arc::new(Info::from_json(&raw).ok_or_else(|| {
            Error::Query(format!(
                "Chroma no devolvió la colección «{name}»: {}",
                http::clip(&raw.compact(), 200)
            ))
        })?);
        self.infos
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, info.clone());
        Ok(info)
    }

    /// A collection of the connection's database.
    pub(crate) async fn info(&self, name: &str) -> Result<Arc<Info>> {
        self.info_at(&self.collections(), name).await
    }

    /// A collection's info read again, for what must not be stale (the
    /// schema).
    pub(crate) async fn fresh_info(&self, name: &str) -> Result<Arc<Info>> {
        let key = format!("{}/{name}", self.collections());
        self.infos
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        self.info(name).await
    }

    fn forget(&self) {
        self.infos.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// A read-only connection refuses a change with `refusal`, one of the
    /// `READ_ONLY_*` sentences.
    pub(crate) fn writable(&self, refusal: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(refusal.into()));
        }
        Ok(())
    }

    /// The first records of a collection: metadata and uris.
    pub(crate) async fn sample(&self, info: &Info) -> Result<J> {
        let body = format!(r#"{{"limit":{SAMPLE},"include":["metadatas","uris"]}}"#);
        self.call(
            "POST",
            &format!("{}/{}/get", self.collections(), info.id),
            Some(&body),
        )
        .await
    }

    /// The tenant's databases, by name.
    pub(crate) async fn list_databases_of_tenant(&self) -> Result<Vec<String>> {
        let list = self
            .list_all(&format!(
                "{}/tenants/{}/databases",
                paths::API,
                paths::seg(&self.tenant)
            ))
            .await?;
        let mut names: Vec<String> = list
            .iter()
            .filter_map(|d| d.get("name").map(J::text))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        Ok(names)
    }

    /// Every page of a listing (`limit` and `offset`).
    pub(crate) async fn list_all(&self, path: &str) -> Result<Vec<J>> {
        let mut out = Vec::new();
        loop {
            let page = self
                .call(
                    "GET",
                    &format!("{path}?limit={PAGE}&offset={}", out.len()),
                    None,
                )
                .await?;
            let items = page.as_arr().map(<[J]>::to_vec).unwrap_or_default();
            let n = items.len();
            out.extend(items);
            if n < PAGE {
                return Ok(out);
            }
        }
    }

    /// Before a marked `DELETE` of a collection itself (an [`paths::absolute`]
    /// path): the records with a list go first, and the run says how many.
    async fn records_before_drop_at(&self, path: &str, out: &mut QueryOutcome) -> Result<()> {
        let path_only = path.split('?').next().unwrap_or_default();
        let Some((collections, name)) = paths::collection_of(path)
            .filter(|(c, n)| path_only.trim_end_matches('/') == format!("{c}/{n}"))
        else {
            return Ok(());
        };
        let info = self.info_at(&collections, &name).await?;
        // The drop follows: what was just read of it is not to be kept.
        self.forget();
        let n = self
            .records_before_drop(&collections, &info, &mut None)
            .await?;
        if n > 0 {
            out.info(drop_guard::deleted_first(&info.name, n));
        }
        Ok(())
    }

    async fn run_request(
        &self,
        req: &Request,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let method = req.method.to_ascii_uppercase();
        let mut path = paths::absolute(&req.path, &self.tenant, &self.database);
        // DBine's own drop of a collection: its records with a list go
        // first (see `drop_guard`).
        let records_first = match drop_guard::take_marker(&path) {
            Some(p) => {
                path = p;
                true
            }
            None => false,
        };
        if self.read_only && !readonly::allows(&method, &path) {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {} {}. Solo se permiten GET y las lecturas y búsquedas de registros (get, query, search).",
                req.method,
                req.path_only()
            )));
        }
        // The collection named where Chroma wants its id.
        let mut dims = None;
        if let Some(by) = paths::needs_id(&method, &path) {
            let info = self.info_at(&by.collections, &by.name).await?;
            dims = info.dimension;
            path = format!("{}/{}{}", by.collections, info.id, by.rest);
        }
        let reads = readonly::allows(&method, &path);
        if !reads {
            // It may create, change or drop a collection.
            self.forget();
        }
        if records_first && method == "DELETE" {
            self.records_before_drop_at(&path, out).await?;
        }
        let answer = self.call(&method, &path, req.body.as_deref()).await?;
        let path_only = path.split('?').next().unwrap_or_default();
        let last = path_only.rsplit('/').next().unwrap_or_default();
        // A write's empty answer: the records it sent.
        if matches!(&answer, J::Obj(o) if o.is_empty())
            && method == "POST"
            && matches!(last, "add" | "upsert" | "update")
        {
            let sent = req
                .body
                .as_deref()
                .and_then(|b| J::parse(b).ok())
                .and_then(|b| b.get("ids").and_then(J::as_arr).map(<[J]>::len))
                .unwrap_or(0);
            out.push_affected(sent as u64);
            return Ok(());
        }
        let scalar = match last {
            "count" | "collections_count" | "fork_count" => "count",
            "" => "value",
            other => other,
        };
        rows::push_answer(out, &answer, dims, scalar, max_rows);
        Ok(())
    }
}

#[dbine_driver::async_trait]
impl Session for ChromaSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(readonly::changes(text, &self.tenant, &self.database))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    /// The tenant's databases.
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        self.list_databases_of_tenant().await
    }

    /// A database of the connection's tenant.
    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.writable(READ_ONLY_CREATE_DATABASE)?;
        let mut out = QueryOutcome::default();
        self.execute(&database_request(name), 1, &mut out).await
    }

    /// Its collections' records with a list first: Chroma's own server
    /// leaves them behind too (see `drop_guard`).
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        self.writable(READ_ONLY_DROP_DATABASE)?;
        self.records_before_database_drop(name).await?;
        self.forget();
        self.call("DELETE", &paths::database_path(&self.tenant, name), None)
            .await
            .map(|_| ())
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let list = self.list_all(&self.collections()).await?;
        let mut out: Vec<DbObject> = list
            .iter()
            .filter_map(|c| c.get("name").map(J::text))
            .map(|name| DbObject {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name,
                parent: None,
            })
            .collect();
        out.sort_by_key(|o| o.name.to_lowercase());
        Ok(out)
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let info = self.info(&obj.name).await?;
        let sample = self.sample(&info).await?;
        Ok(collection::columns(&info.raw, &sample))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let info = self.info(&obj.name).await?;
        Ok(Some(collection::definition(&info.raw)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        format!(
            "POST /collections/{}/get\n{{\n  \"limit\": {limit},\n  \"include\": [\"documents\", \"metadatas\", \"embeddings\", \"uris\"]\n}}",
            paths::seg(&obj.name)
        )
    }

    /// The browse's `get`, by document and (exact) by metadata, merged
    /// (see [`value_search`]); `None` for the whole database.
    async fn search_values(
        &mut self,
        search: &dbine_driver::value_search::ValueSearch,
    ) -> Result<Option<dbine_driver::value_search::ValueSearchReport>> {
        let Some(table) = &search.table else {
            return Ok(None);
        };
        let mut report = dbine_driver::value_search::ValueSearchReport::default();
        for (text, columns) in value_search::requests(table, search) {
            let mut out = QueryOutcome::default();
            self.execute(&text, search.row_limit() as usize, &mut out)
                .await?;
            let r = value_search::report(search, &columns, &out);
            value_search::merge(&mut report, r, search.row_limit() as usize);
        }
        Ok(Some(report))
    }

    /// Every collection with its index, metadata keys and settings (see
    /// [`schema`]).
    async fn database_schema(&mut self) -> Result<Vec<dbine_driver::TableSchema>> {
        schema::database_schema(self).await
    }

    /// Each collection's count.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        schema::row_estimates(self).await
    }

    /// Paged by `limit` and `offset`, typed cells (see [`transfer`]).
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

    /// Chroma's ids are text, with no smallest or largest one it can give:
    /// the sync groups by hash.
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        let _ = (table, column);
        unsupported::err(unsupported::KEY_RANGE)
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

    /// A folder reads the database's list once; a lookup asks for the
    /// collection alone (see `objects_page`).
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(query).await
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        self.monitor_snapshot().await
    }

    /// The server's healthcheck, the key and the database's collections
    /// (see `health`).
    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health(database).await
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.database_props(database).await
    }

    /// The server's limits; a database has no settings (see `settings`).
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        self.settings(database).await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        self.index_report(table).await
    }

    /// The keys of the request JSON (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog())
    }

    /// A field's index; the database's collections written by Chroma
    /// Cloud's attached functions (see `deps`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_depends(target).await
    }

    /// The attached function that writes a collection (Chroma Cloud).
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_it_uses(target).await
    }

    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        self.lineage(database, scope).await
    }

    /// No job runs on a collection: Chroma has none (see `unsupported`).
    async fn job_dependents(
        &mut self,
        _database: &str,
        _target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        Ok(dbine_driver::DependencyReport {
            job_notes: vec![unsupported::JOBS.into()],
            ..Default::default()
        })
    }

    async fn job_references(
        &mut self,
        _database: &str,
        _job_id: &str,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        unsupported::err(unsupported::JOBS)
    }

    /// What a probe that writes nothing tells (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        self.key_permissions(database).await
    }

    // What the API doesn't offer (see `unsupported`).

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

    /// Chroma applies each request at once: autocommit is all there is.
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if on {
            Ok(())
        } else {
            unsupported::err(unsupported::TRANSACTIONS)
        }
    }

    async fn commit(&mut self) -> Result<()> {
        unsupported::err(unsupported::TRANSACTIONS)
    }

    async fn rollback(&mut self) -> Result<()> {
        unsupported::err(unsupported::TRANSACTIONS)
    }

    async fn alter_database(
        &mut self,
        _database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        unsupported::err(unsupported::ALTER_DATABASE)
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

    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        unsupported::err(unsupported::USERS)
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        unsupported::err(unsupported::PROCESSES)
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::CANCEL)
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

    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        unsupported::err(unsupported::JOBS)
    }

    async fn job_detail(&mut self, _id: &str) -> Result<dbine_driver::JobDetail> {
        unsupported::err(unsupported::JOBS)
    }

    async fn job_runs(&mut self, _id: &str, _limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        unsupported::err(unsupported::JOBS)
    }

    async fn run_job(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::JOBS)
    }

    async fn stop_job(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::JOBS)
    }

    async fn set_job_enabled(&mut self, _id: &str, _enabled: bool) -> Result<()> {
        unsupported::err(unsupported::JOBS)
    }

    async fn job_script(&mut self, _id: &str) -> Result<String> {
        unsupported::err(unsupported::JOBS)
    }

    async fn run_job_from(&mut self, _id: &str, _step: &str) -> Result<()> {
        unsupported::err(unsupported::JOBS)
    }

    async fn clear_job_history(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::JOBS)
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_items(
        &mut self,
        _kind: &str,
    ) -> Result<dbine_driver::scheduler::SchedulerList> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_form(
        &mut self,
        _kind: &str,
        _id: Option<&str>,
    ) -> Result<dbine_driver::scheduler::ObjectForm> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_script(
        &mut self,
        _kind: &str,
        _id: Option<&str>,
        _values: &dbine_driver::scheduler::FormValues,
    ) -> Result<String> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_save(
        &mut self,
        _kind: &str,
        _id: Option<&str>,
        _values: &dbine_driver::scheduler::FormValues,
    ) -> Result<Option<String>> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_delete_script(&mut self, _kind: &str, _id: &str) -> Result<String> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_delete(&mut self, _kind: &str, _id: &str) -> Result<()> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_action_form(
        &mut self,
        _kind: &str,
        _id: &str,
        _action: &str,
    ) -> Result<dbine_driver::scheduler::ObjectForm> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_action_script(
        &mut self,
        _kind: &str,
        _id: &str,
        _action: &str,
        _values: &dbine_driver::scheduler::FormValues,
    ) -> Result<String> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_action(
        &mut self,
        _kind: &str,
        _id: &str,
        _action: &str,
        _values: &dbine_driver::scheduler::FormValues,
    ) -> Result<()> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        unsupported::err(unsupported::SCHEDULER)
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
                    "Chroma no tiene SQL: escribí una petición de su API, por ejemplo POST /collections/<colección>/query con un cuerpo JSON."
                        .into(),
                )),
            };
            step.end(out, r)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_and_tls_defaults() {
        let i = info();
        let keys: Vec<&str> = i.fields.iter().map(|f| f.key).collect();
        assert_eq!(
            keys,
            [
                "host",
                "port",
                "api_key",
                "auth_header",
                "tenant",
                "database",
                "ssl",
                "ssl_verify",
                "cacert",
                "read_only"
            ]
        );
        let field = |k: &str| i.fields.iter().find(|f| f.key == k).unwrap();
        assert!(field("api_key").secret);
        assert_eq!(field("port").default, "8000");
        // A new connection: TLS on and verified.
        assert_eq!(field("ssl").default, "true");
        assert_eq!(field("ssl_verify").default, "true");
        assert_eq!(i.databases_label, "Bases de datos");
        assert_eq!(i.object_kinds.len(), 1);
    }

    #[test]
    fn the_key_goes_in_the_header_chosen() {
        let mut cfg = ConnectionConfig::default();
        assert_eq!(auth_header(&cfg), None);
        cfg.options.insert("api_key".into(), "ck-123".into());
        assert_eq!(
            auth_header(&cfg),
            Some(("x-chroma-token", "ck-123".to_string()))
        );
        cfg.options
            .insert("auth_header".into(), "authorization".into());
        assert_eq!(
            auth_header(&cfg),
            Some(("authorization", "Bearer ck-123".to_string()))
        );
        cfg.options.insert("api_key".into(), "  ".into());
        assert_eq!(auth_header(&cfg), None);
    }

    #[test]
    fn the_request_that_makes_a_database() {
        let script = Chroma
            .create_database_script("docs", &std::collections::BTreeMap::new())
            .unwrap();
        assert_eq!(script, "POST /databases\n{\n  \"name\": \"docs\"\n}");
    }

    #[test]
    fn a_locked_sqlite_is_tried_again() {
        let locked = r#"{"error":"ChromaError","message":"Database error: error returned from database: (code: 5) database is locked"}"#;
        assert!(busy(500, locked));
        assert!(!busy(400, locked));
        assert!(!busy(500, r#"{"error":"ChromaError","message":"boom"}"#));
    }

    /// A session that reaches no server: for what answers without one.
    pub(crate) fn offline(read_only: bool) -> ChromaSession {
        ChromaSession {
            tls_pin: None,
            has_key: false,
            client: reqwest::Client::new(),
            base: "http://127.0.0.1:9".into(),
            tenant: DEFAULT_TENANT.into(),
            database: DEFAULT_DATABASE.into(),
            read_only,
            version: "Chroma 1.0.0".into(),
            infos: Mutex::new(HashMap::new()),
        }
    }

    fn reason<T: std::fmt::Debug>(r: Result<T>) -> String {
        match r {
            Err(Error::Unsupported(m)) => m,
            other => panic!("not Unsupported: {other:?}"),
        }
    }

    #[test]
    fn databases_are_made_and_dropped_from_the_tree() {
        let c = Chroma.capabilities();
        assert!(c.create_database && c.drop_database && c.vectors);
    }

    /// Chroma Cloud's forks were the only native backups, and Chroma Cloud
    /// is shutting down: the Backups tab offers none (DBine's own copies
    /// only), and no backup script is written.
    #[test]
    fn no_native_backups() {
        assert!(Chroma.backup().is_none());
        let action = dbine_driver::BackupAction::Backup {
            database: Some(DEFAULT_DATABASE.into()),
            options: [("collection".to_string(), "docs".to_string())].into(),
        };
        assert!(matches!(
            Chroma.backup_script(&action),
            Err(Error::Unsupported(_))
        ));
    }

    /// The search panel offers what Chroma's own server runs: a dense
    /// vector with the grid's filters, never the hybrid (vectors and
    /// keywords) or sparse search only Chroma Cloud's `search` had.
    #[test]
    fn the_search_panel_offers_no_hybrid_search() {
        let spec = Chroma.vector_search_spec().expect("vector search");
        assert!(spec.fusions.is_empty(), "{:?}", spec.fusions);
        assert!(!spec.keyword_field && !spec.sparse && !spec.server_text);
        assert!(!spec.threshold && spec.metrics.is_empty());
        assert!(spec.filters);
    }

    #[tokio::test]
    async fn a_read_only_connection_refuses_with_a_whole_sentence() {
        let mut s = offline(true);
        let e = s.create_database("x").await.unwrap_err();
        assert!(
            matches!(&e, Error::Query(m) if m == READ_ONLY_CREATE_DATABASE),
            "{e:?}"
        );
        let e = s.drop_database("x").await.unwrap_err();
        assert!(
            matches!(&e, Error::Query(m) if m == READ_ONLY_DROP_DATABASE),
            "{e:?}"
        );
        for m in [
            READ_ONLY_CREATE_DATABASE,
            READ_ONLY_DROP_DATABASE,
            READ_ONLY_WRITE_RECORDS,
        ] {
            assert!(m.starts_with("Conexión de solo lectura: ") && m.ends_with('.'));
        }
    }

    #[tokio::test]
    async fn dbines_own_drop_is_still_refused_on_a_read_only_connection() {
        let mut s = offline(true);
        let mut out = QueryOutcome::default();
        let e = s
            .execute(&drop_guard::request("docs"), 1, &mut out)
            .await
            .unwrap_err();
        // Refused before any request, without the marker in the reason.
        assert!(
            e.to_string()
                .starts_with("Conexión de solo lectura: se bloqueó DELETE /collections/docs."),
            "{e:?}"
        );
    }

    /// Every contract method Chroma has nothing for says why, in Chroma's
    /// terms: none falls to the contract's generic "este motor…".
    #[tokio::test]
    async fn every_method_without_an_api_says_why() {
        use dbine_driver::scheduler::FormValues;
        let mut s = offline(false);
        let values = FormValues::default();
        let scan = dbine_driver::DependencyScan::new(info(), Chroma.script_dialect(), false);
        let obj = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "docs".into(),
        };
        let mut out = QueryOutcome::default();
        let reasons = vec![
            reason(s.explain("x", false, 1, &mut out).await),
            reason(s.run_read_only("x", 1, &mut out).await),
            reason(s.blocking().await),
            reason(s.kill_session("1").await),
            reason(s.commit().await),
            reason(s.rollback().await),
            reason(s.set_autocommit(false).await),
            reason(s.principals().await),
            reason(s.grants("x").await),
            reason(s.privileges().await),
            reason(s.unmapped_logins().await),
            reason(s.processes().await),
            reason(s.cancel_query("1").await),
            reason(
                s.profiler_start(&dbine_driver::ProfilerOptions::default())
                    .await,
            ),
            reason(s.profiler_poll().await),
            reason(s.jobs().await),
            reason(s.job_detail("x").await),
            reason(s.job_runs("x", 5).await),
            reason(s.run_job("x").await),
            reason(s.stop_job("x").await),
            reason(s.set_job_enabled("x", true).await),
            reason(s.job_script("x").await),
            reason(s.run_job_from("x", "1").await),
            reason(s.clear_job_history("x").await),
            reason(s.scheduler_info().await),
            reason(s.scheduler_items("job").await),
            reason(s.scheduler_form("job", None).await),
            reason(s.scheduler_script("job", None, &values).await),
            reason(s.scheduler_save("job", None, &values).await),
            reason(s.scheduler_delete_script("job", "x").await),
            reason(s.scheduler_delete("job", "x").await),
            reason(s.scheduler_action_form("job", "x", "run").await),
            reason(s.scheduler_action_script("job", "x", "run", &values).await),
            reason(s.scheduler_action("job", "x", "run", &values).await),
            reason(s.scheduler_logs().await),
            reason(
                s.alter_database("default_database", &Default::default())
                    .await,
            ),
            reason(s.key_range(&obj, "id").await),
            reason(Chroma.rename_database_script("a", "b", &[])),
            reason(Chroma.alter_database_script("a", &Default::default())),
            reason(s.job_references("x", "j", &scan).await),
        ];
        for r in reasons {
            assert!(r.starts_with("Chroma "), "{r}");
            assert!(!r.contains("este motor"), "{r}");
        }
        // Autocommit on is what Chroma always does.
        assert!(s.set_autocommit(true).await.is_ok());
        // No job runs on a collection, and the report says why.
        let target = dbine_driver::DependencyTarget {
            object: obj.clone(),
            column: None,
        };
        let r = s.job_dependents("x", &target, &scan).await.unwrap();
        assert!(r.jobs.is_empty() && r.job_notes == [unsupported::JOBS]);
    }

    #[test]
    fn chromas_errors() {
        assert_eq!(
            error_text(
                404,
                r#"{"error":"NotFoundError","message":"Collection [x] does not exist"}"#
            ),
            "Collection [x] does not exist (HTTP 404)"
        );
        assert_eq!(error_text(500, "boom"), "boom (HTTP 500)");
        assert_eq!(
            error_text(404, ""),
            "La API de Chroma no tiene esa ruta (HTTP 404)"
        );
        assert_eq!(error_text(502, "  "), "HTTP 502");
    }

    #[test]
    fn what_the_server_doesnt_implement_says_so_without_naming_chroma_cloud() {
        let fork = error_text(
            501,
            r#"{"error":"ChromaError","message":"Collection forking is unsupported for local chroma"}"#,
        );
        assert_eq!(
            fork,
            "Este servidor de Chroma no implementa ese pedido. Lo que dijo el servidor: Collection forking is unsupported for local chroma (HTTP 501)"
        );
        assert!(!fork.contains("Chroma Cloud"), "{fork}");
        assert!(local_only(&Error::Query(fork)));
        // The local server's indexing_status: a 500 that says it isn't there.
        let status = error_text(
            500,
            r#"{"error":"InternalError","message":"Method scout_logs is not implemented"}"#,
        );
        assert!(local_only(&Error::Query(status)));
        assert!(!local_only(&Error::Query("boom (HTTP 500)".into())));
        assert!(!local_only(&Error::Connect("x".into())));
    }
}
