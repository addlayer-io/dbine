//! Milvus, the vector database: its RESTful API v2 (`POST
//! /v2/vectordb/<category>/<action>` with a JSON body, the requests its
//! docs and its curl examples show), parsed by the Elasticsearch crate's
//! console as Qdrant and Solr do. Milvus standalone, a cluster and Zilliz
//! Cloud (an https endpoint and an API key) answer the same API.
//!
//! The REST API rather than gRPC: it's Milvus's own, maintained alongside
//! the server (Zilliz Cloud's console and docs use it), it takes and gives
//! JSON in the same shape as the requests the console shows, and there's
//! no maintained Rust gRPC client (`milvus-sdk-rust` hasn't kept up with
//! the server's API). Only the version comes over gRPC (see [`grpc`]): the
//! REST API has no request for it.
//!
//! The tree: databases, then each database's collections, aliases and the
//! partitions a user made. An entity is a row: its fields, the dynamic
//! field's keys and its vectors (see [`rows`]).

use dbine_driver::{
    kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject, DdlParts,
    DesignerSpec, Driver, DriverInfo, Error, Family, Field, FieldKind, Language, ObjectKindInfo,
    ObjectRef, QueryOutcome, Result, ResultColumn, RowChange, ScriptError, ScriptStatement,
    Session, TableSchema, TlsLevel, TlsSupport,
};
use dbine_driver_elasticsearch::console::{self, Command, Request};
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::{Obj, J};
use dbine_driver_elasticsearch::steps::Step;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

mod admin;
mod backup;
pub mod browse;
pub mod collection;
pub mod ddl;
mod delta;
mod deps;
pub mod edit;
mod functions;
mod grpc;
mod health;
mod index_usage;
mod jobs;
mod monitor;
mod objects_page;
mod processes;
mod profiler;
mod prom;
mod properties;
pub mod readonly;
mod rename;
pub mod rows;
pub mod schema;
mod security;
mod settings;
mod sync;
mod transfer;
mod unsupported;
mod value_search;
pub mod values;
mod vsearch;

use collection::Collection;

/// An alias of a collection, in the tree.
pub const ALIAS: &str = "alias";
/// A partition a user made, in the tree (its collection is its parent).
pub const PARTITION: &str = "partition";

pub const DEFAULT_PORT: u16 = 19530;

/// Where the REST API v2 lives.
pub const PREFIX: &str = "/v2/vectordb";

/// Entities a sample reads to know the dynamic field's keys.
const SAMPLE: u32 = 100;

/// The most entities one query returns (Milvus's
/// `quotaAndLimits.limits.maxQueryResultWindow` default).
pub const MAX_WINDOW: u32 = 16_384;

/// The code Milvus answers when the credentials are missing or wrong.
const NOT_AUTHENTICATED: i64 = 1800;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(Milvus)]
}

struct Milvus;

/// TLS as pymilvus names it (`secure`), plus the certificate check and a
/// CA file.
fn tls_fields() -> Vec<Field> {
    vec![
        Field::tls_switch(
            "secure",
            "secure",
            TlsLevel::VerifyFull,
            TlsLevel::Off,
            true,
            ["false", "false", "true", "true"],
        )
        .help("Una URL escrita en el servidor usa su propio esquema (http:// o https://)."),
        Field::tls_skip_verify("verify", "verify", true, ["true", "false", "true", "false"]),
        Field::tls_cacert(),
    ]
}

fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "milvus",
        name: "Milvus",
        family: Family::Vector,
        language: Language::Json,
        dialect: "",
        default_port: DEFAULT_PORT,
        fields: vec![
            Field::host()
                .placeholder("localhost o https://in03-xxxx.serverless.gcp-us-west1.cloud.zilliz.com:443")
                .help("Nombre del servidor o URL completa. Si la URL no trae puerto, se usa el del campo Puerto."),
            Field::port().default_value("19530"),
            Field::database()
                .placeholder("default")
                .help("La base de datos de Milvus; vacía: default."),
            Field::username().help("Con la autenticación de Milvus activada (por ejemplo root). Vacío si el servidor no la pide."),
            Field::password(),
            Field::new("api_key", "Clave de API o token", FieldKind::Password)
                .secret()
                .help("La clave de API de Zilliz Cloud, o un token usuario:contraseña. Si está, se usa en lugar del usuario y la contraseña."),
        ]
        .into_iter()
        .chain(tls_fields())
        .chain([
            Field::new(admin::FIELD, "Puerto de administración (métricas)", FieldKind::Text)
                .placeholder("9091 o http://servidor:9091")
                .help("El puerto de administración de Milvus (9091 en una instalación estándar) o su URL: de ahí salen el Monitor, los procesos, el profiler y las tareas de índices. Vacío, esas partes lo piden. Zilliz Cloud no lo expone.")
                .advanced(),
            Field::read_only(),
        ])
        .collect(),
        databases_label: "Bases de datos",
        has_schemas: false,
        object_kinds: vec![
            ObjectKindInfo::new(kinds::COLLECTION, "Colecciones", true, true, true),
            ObjectKindInfo::new(ALIAS, "Alias", true, true, true),
            ObjectKindInfo::new(PARTITION, "Particiones", false, false, false),
        ],
    })
}

pub const QUERY_HELP: &str = "Sintaxis de consola de Milvus: los pedidos de su API REST v2, uno por bloque, `POST /v2/vectordb/<categoría>/<acción>` y un cuerpo JSON; \
los bloques se separan con una línea en blanco. La base de datos es la de la pestaña (o la que diga \"dbName\").\n\
  POST /v2/vectordb/collections/list\n\
  POST /v2/vectordb/collections/describe   + {\"collectionName\": \"<colección>\"}\n\
  POST /v2/vectordb/entities/query         + {\"collectionName\": \"<colección>\", \"filter\": \"id > 0\", \"outputFields\": [\"*\"], \"limit\": 10}\n\
  POST /v2/vectordb/entities/search        + {\"collectionName\": \"<colección>\", \"data\": [[0.1, 0.2, …]], \"annsField\": \"<vector>\", \"limit\": 5, \"outputFields\": [\"*\"]}\n\
  POST /v2/vectordb/entities/insert        + {\"collectionName\": \"<colección>\", \"data\": [{\"id\": 1, \"vector\": […]}]}\n\
  POST /v2/vectordb/collections/load       + {\"collectionName\": \"<colección>\"}\n\
Milvus consulta y busca solo en colecciones cargadas en memoria. Cada entidad es una fila: su clave primaria, la distancia si la búsqueda la da, sus campos, las claves del campo dinámico y una columna por vector.";

/// The credentials as Milvus takes them: the API key or token, else
/// `user:password`.
fn token(cfg: &ConnectionConfig) -> Option<String> {
    if let Some(k) = cfg.option("api_key").filter(|k| !k.trim().is_empty()) {
        return Some(k.trim().to_string());
    }
    cfg.username
        .as_deref()
        .filter(|u| !u.is_empty())
        .map(|u| format!("{u}:{}", cfg.password_or_empty()))
}

/// The user the connection signs in as: the user field, or the user of a
/// `user:password` token; `None` with an API key or no credentials.
fn user_of(cfg: &ConnectionConfig) -> Option<String> {
    if let Some(k) = cfg
        .option("api_key")
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        return k
            .split_once(':')
            .map(|(u, _)| u.to_string())
            .filter(|u| !u.is_empty());
    }
    cfg.username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

/// Milvus's error code in a message this driver wrote (`… [1800]`).
pub fn code_of(e: &Error) -> Option<i64> {
    let text = match e {
        Error::Query(m) | Error::Connect(m) | Error::AuthFailed(m) => m,
        _ => return None,
    };
    let rest = text.strip_suffix(']')?;
    rest.rsplit_once('[')?.1.parse().ok()
}

/// An answer: its JSON when `code` is 0, else the server's message and
/// code. A status of 400 and up (a path Milvus doesn't have) is an error
/// with the body's text.
pub fn answer(status: u16, body: &str) -> Result<J> {
    if status >= 400 {
        let text = http::clip(body.trim(), 300);
        return Err(Error::Query(if text.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("{text} (HTTP {status})")
        }));
    }
    let j = J::parse(body).map_err(|_| {
        Error::Query(format!(
            "El servidor no respondió como Milvus: {}",
            http::clip(body.trim(), 200)
        ))
    })?;
    let code = match j.get("code") {
        Some(J::Num(n)) => n.as_i64().unwrap_or(-1),
        _ => 0,
    };
    if code != 0 {
        let message = j.get("message").map(J::text).unwrap_or_default();
        return Err(Error::Query(format!("{message} [{code}]")));
    }
    Ok(j)
}

/// Why a 2.x server can't run `endpoint`, which Milvus 3.0 brought (a 2.x
/// server answers a bare 404); `None` when it can, or the version isn't
/// known.
pub fn too_old(version: &str, major: Option<u32>, endpoint: &str) -> Option<String> {
    if major? >= 3 {
        return None;
    }
    if endpoint == "collections/fields/drop" {
        return Some(format!(
            "{version} no borra campos de una colección existente: collections/fields/drop llegó en Milvus 3.0. Para quitar el campo, creá la colección de nuevo sin él y copiá sus entidades."
        ));
    }
    if endpoint.starts_with("snapshots/") || endpoint.starts_with("jobs/snapshot/") {
        return Some(format!(
            "{version} no tiene snapshots: llegaron en Milvus 3.0. En 2.x una colección se respalda con la herramienta aparte milvus-backup."
        ));
    }
    None
}

/// A grant or revoke without `dbName` goes to the tab's database: Milvus
/// takes `default` for it, not the request's database.
fn with_grant_database(endpoint: &str, body: J, db: &str) -> J {
    match body {
        J::Obj(mut o)
            if matches!(
                endpoint,
                "roles/grant_privilege_v2" | "roles/revoke_privilege_v2"
            ) && !o.iter().any(|(k, _)| k == "dbName") =>
        {
            o.push(("dbName".into(), J::Str(db.to_string())));
            J::Obj(o)
        }
        other => other,
    }
}

/// The server's refusal to read a collection that isn't loaded, said in
/// Spanish with what to do (a read-only connection never loads it).
pub(crate) fn explain_not_loaded(e: Error, collection: Option<&str>, read_only: bool) -> Error {
    let text = e.to_string();
    if code_of(&e) != Some(101) || !text.contains("not loaded") {
        return e;
    }
    let name = collection.unwrap_or("<colección>");
    // Each case a whole message, translated as is.
    Error::Query(if read_only {
        format!("La colección «{name}» no está cargada: Milvus consulta y busca solo en colecciones cargadas en memoria. Esta conexión es de solo lectura y DBine no la carga: cargala desde una conexión con escritura o pedíselo a quien administra el servidor (POST /v2/vectordb/collections/load con {{\"collectionName\": \"{name}\"}}).")
    } else {
        format!("La colección «{name}» no está cargada: Milvus consulta y busca solo en colecciones cargadas en memoria. Para cargarla, corré POST /v2/vectordb/collections/load con {{\"collectionName\": \"{name}\"}} (ocupa memoria del servidor hasta que se libere con collections/release).")
    })
}

#[dbine_driver::async_trait]
impl Driver for Milvus {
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
            // The REST API's quota center and collections, plus the
            // management port's metrics (see `monitor`).
            monitor: true,
            // `databases/create`, `databases/drop` and their properties
            // (see `properties`).
            create_database: true,
            drop_database: true,
            database_properties: true,
            // Each collection's load, compaction, flush and index builds,
            // and the imports (see `jobs`).
            jobs: true,
            // Loads, index builds, imports, compactions and the connected
            // clients; nothing can be cancelled (see `processes`).
            processes: true,
            // The management port's parameters and the database's
            // properties (see `settings`).
            server_settings: true,
            ..Capabilities::default()
        }
    }

    /// The database's properties; the server's parameters only warn (see
    /// `settings`).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(changes)
    }

    /// A database's properties (see `properties`).
    fn create_database_fields(&self) -> Vec<Field> {
        properties::fields()
    }

    fn create_database_script(
        &self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::create_script(name, options)
    }

    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::alter_script(database, changes)
    }

    /// Collections, also into another database, and aliases (see
    /// `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    fn rename_database_script(
        &self,
        _database: &str,
        _new_name: &str,
        _objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(rename::NO_DATABASE)
    }

    /// Aliases, indexes and functions (see `deps`).
    fn supports_dependencies(&self) -> bool {
        true
    }

    /// Milvus 3.0's snapshots of a collection (see `backup`).
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action)
    }

    /// From the slow-query log of the management port (see `profiler`).
    fn supports_profiler(&self) -> bool {
        true
    }

    /// Every index with its build; Milvus counts no use (see
    /// `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// Users, roles, privileges and privilege groups (see `security`).
    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(security::spec())
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        security::script(action)
    }

    /// Fields, vector and scalar indexes and the collection's settings
    /// (see [`ddl`]).
    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer())
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        ddl::templates()
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        ddl::table_ddl(table, parts)
    }

    /// Fields added, dropped and widened, indexes and properties, and a
    /// warning for what needs the collection made again (see [`sync`]).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    /// Inserts (see [`edit`]).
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
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        edit::insert_script(target, &names, columns, rows)
    }

    /// Partial upserts by primary key (see [`edit`]).
    fn update_script(&self, target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
        edit::update_script(target, changes, &[])
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[RowChange],
        types: &[ResultColumn],
    ) -> Result<String> {
        edit::update_script(target, changes, types)
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        edit::delete_script(target, keys, &[])
    }

    fn delete_script_typed(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
        types: &[ResultColumn],
    ) -> Result<String> {
        edit::delete_script(target, keys, types)
    }

    /// The grid's filters as the query's boolean expression (see [`browse`]).
    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        browse::filtered_browse(browse, filters)
    }

    /// `orderByFields`, Milvus 3.0 and later (see [`browse`]).
    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        browse::sorted_browse(query, sort)
    }

    /// `entities/search` with one vector or text (see [`vsearch`]).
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

    /// Batched inserts (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Every mode, by primary key (see [`transfer`]); Milvus has no
    /// transactions, so a failed write keeps what it wrote.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::ALL.to_vec()
    }

    /// Hash buckets by primary key, summed and filtered while paging (see
    /// [`delta`]).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let tls = http::tls_for(cfg, &tls_fields())?;
        let base = http::base_url(cfg, DEFAULT_PORT, &tls);
        let token = token(cfg);
        let auth = match token.as_deref() {
            Some(t) => http::Auth::Token("Bearer", t),
            None => http::Auth::None,
        };
        let client = http::client(&tls, auth)?;
        let database = database
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .or(Some(cfg.database.trim()).filter(|d| !d.is_empty()))
            .unwrap_or("default")
            .to_string();
        let (status, body) = http::send(
            client
                .post(format!("{base}{PREFIX}/collections/list"))
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header("DB-Name", &database)
                .body("{}")
                .timeout(Duration::from_secs(20)),
        )
        .await
        .map_err(|e| tls.explain(e))?;
        if status == 404 {
            return Err(Error::Connect(
                "El servidor no tiene la API REST v2 de Milvus (/v2/vectordb), que llegó en Milvus 2.4."
                    .into(),
            ));
        }
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(format!(
                "{} (HTTP {status})",
                http::clip(body.trim(), 300)
            )));
        }
        if let Err(e) = answer(status, &body) {
            return Err(match code_of(&e) {
                Some(NOT_AUTHENTICATED) => Error::AuthFailed(e.to_string()),
                _ => Error::Connect(e.to_string()),
            });
        }
        let version = grpc::version(&tls, &base, token.as_deref()).await;
        let admin = admin::Port::new(cfg.option(admin::FIELD), &base, &tls, &client)?;
        Ok(Box::new(MilvusSession {
            tls_pin: tls.pin_seen(),
            admin,
            user: user_of(cfg),
            authenticated: token.is_some(),
            factory_root: token.as_deref() == Some("root:Milvus"),
            profiler: None,
            client,
            base,
            database,
            read_only: cfg.read_only,
            major: version.as_deref().and_then(grpc::major),
            version: match version {
                Some(v) => format!("Milvus {v}"),
                None => "Milvus".into(),
            },
            specs: Mutex::new(HashMap::new()),
        }))
    }
}

pub struct MilvusSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    /// The management port (see [`admin`]), when the connection has one.
    pub(crate) admin: Option<admin::Port>,
    /// The user the connection signs in as (`None` with an API key or no
    /// credentials).
    pub(crate) user: Option<String>,
    /// The connection sends credentials (a user or a key).
    pub(crate) authenticated: bool,
    /// It signs in as root with the factory password.
    pub(crate) factory_root: bool,
    /// The profiler's look at the slow-query log, while it's on.
    pub(crate) profiler: Option<profiler::Watch>,
    pub(crate) client: reqwest::Client,
    pub(crate) base: String,
    /// The database every request goes to (the `DB-Name` header), unless
    /// its body names another (`dbName`).
    pub(crate) database: String,
    pub(crate) read_only: bool,
    version: String,
    /// The server's major version, when known.
    pub(crate) major: Option<u32>,
    /// Each collection's schema, by database and name, read to type the
    /// columns of its entities; forgotten by any request that may change
    /// one.
    specs: Mutex<HashMap<(String, String), Arc<Collection>>>,
}

/// The browse of a collection: its first entities with every field (`*`:
/// the dynamic keys too), read as of the latest write (`Strong`), so what
/// the grid just saved shows.
pub fn browse_text(name: &str, limit: u32) -> String {
    let body = J::Obj(vec![
        ("collectionName".into(), J::Str(name.to_string())),
        ("filter".into(), J::Str(String::new())),
        ("outputFields".into(), J::Arr(vec![J::Str("*".into())])),
        ("limit".into(), J::Num(limit.clamp(1, MAX_WINDOW).into())),
        ("consistencyLevel".into(), J::Str("Strong".into())),
    ]);
    format!("POST {PREFIX}/entities/query\n{}", body.pretty())
}

/// `{"collectionName": name}`.
pub(crate) fn named(name: &str) -> J {
    J::Obj(vec![("collectionName".into(), J::Str(name.into()))])
}

impl MilvusSession {
    /// Sends `body` to `path` (from `/`), in database `db`.
    pub(crate) async fn send(&self, path: &str, body: &str, db: &str) -> Result<J> {
        let (status, text) = http::send(
            self.client
                .post(format!("{}{path}", self.base))
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header("DB-Name", db)
                .body(body.to_string()),
        )
        .await?;
        answer(status, &text)
    }

    /// A request to `endpoint` (`collections/describe`) in the session's
    /// database: the whole answer.
    pub(crate) async fn post(&self, endpoint: &str, body: &J) -> Result<J> {
        self.send(
            &format!("{PREFIX}/{endpoint}"),
            &body.compact(),
            &self.database,
        )
        .await
    }

    /// The `data` of a request.
    pub(crate) async fn data(&self, endpoint: &str, body: &J) -> Result<J> {
        let mut a = self.post(endpoint, body).await?;
        Ok(match &mut a {
            J::Obj(o) => o
                .iter()
                .position(|(k, _)| k == "data")
                .map(|i| o.remove(i).1)
                .unwrap_or(J::Null),
            _ => J::Null,
        })
    }

    /// The names a list request gives.
    pub(crate) async fn names(&self, endpoint: &str, body: &J) -> Result<Vec<String>> {
        Ok(self
            .data(endpoint, body)
            .await?
            .as_arr()
            .unwrap_or_default()
            .iter()
            .map(J::text)
            .collect())
    }

    pub(crate) async fn describe(&self, name: &str) -> Result<Collection> {
        let data = self.data("collections/describe", &named(name)).await?;
        Ok(Collection::parse(name, &data))
    }

    /// The collection's indexes, each described.
    pub(crate) async fn indexes(&self, name: &str) -> Result<Vec<collection::Index>> {
        let mut out = Vec::new();
        for ix in self.names("indexes/list", &named(name)).await? {
            let body = J::Obj(vec![
                ("collectionName".into(), J::Str(name.into())),
                ("indexName".into(), J::Str(ix)),
            ]);
            out.extend(collection::parse_indexes(
                &self.data("indexes/describe", &body).await?,
            ));
        }
        Ok(out)
    }

    /// The partitions a user made in a collection (none with a partition
    /// key: Milvus makes those).
    pub(crate) async fn user_partitions(&self, c: &Collection) -> Result<Vec<String>> {
        if c.has_partition_key() {
            return Ok(Vec::new());
        }
        Ok(self
            .names("partitions/list", &named(&c.name))
            .await?
            .into_iter()
            .filter(|p| collection::user_partition(p))
            .collect())
    }

    /// A collection's schema, read once until a request may change it.
    async fn collection_in(&self, db: &str, name: &str) -> Option<Arc<Collection>> {
        let key = (db.to_string(), name.to_string());
        if let Some(c) = self
            .specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return Some(c.clone());
        }
        let data = self
            .send(
                &format!("{PREFIX}/collections/describe"),
                &named(name).compact(),
                db,
            )
            .await
            .ok()?;
        let c = Arc::new(Collection::parse(name, data.get("data")?));
        self.specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, c.clone());
        Some(c)
    }

    pub(crate) fn forget_specs(&self) {
        self.specs.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// The first entities of a collection, without their vectors (for the
    /// dynamic field's keys). Empty when the collection isn't loaded.
    async fn sample(&self, c: &Collection) -> Result<Vec<J>> {
        if !c.dynamic {
            return Ok(Vec::new());
        }
        let body = J::Obj(vec![
            ("collectionName".into(), J::Str(c.name.clone())),
            ("filter".into(), J::Str(String::new())),
            ("outputFields".into(), J::Arr(vec![J::Str("$meta".into())])),
            ("limit".into(), J::Num(SAMPLE.into())),
        ]);
        match self.data("entities/query", &body).await {
            Ok(d) => Ok(d.as_arr().map(<[J]>::to_vec).unwrap_or_default()),
            Err(e) if code_of(&e) == Some(101) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    async fn run_request(
        &self,
        req: &Request,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if !req.method.eq_ignore_ascii_case("POST") {
            return Err(Error::Query(format!(
                "La API REST v2 de Milvus recibe todo con POST, por ejemplo POST {PREFIX}/collections/list (no {} {}).",
                req.method,
                req.path_only()
            )));
        }
        let Some(endpoint) = readonly::endpoint(&req.path) else {
            return Err(Error::Query(format!(
                "«{}» no es un pedido de la API REST v2 de Milvus: se escribe {PREFIX}/<categoría>/<acción>, por ejemplo {PREFIX}/entities/query.",
                req.path
            )));
        };
        if let Some(why) = too_old(&self.version, self.major, &endpoint) {
            return Err(Error::Query(why));
        }
        let reads = readonly::READS.contains(&endpoint.as_str());
        if self.read_only && !reads {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {PREFIX}/{endpoint}. Solo se permiten las consultas, búsquedas, listas y descripciones."
            )));
        }
        let body = match req.body.as_deref().map(str::trim) {
            None | Some("") => J::Obj(Obj::new()),
            Some(b) => match J::parse(b) {
                Ok(j @ J::Obj(_)) => j,
                _ => {
                    return Err(Error::Query(
                        "El cuerpo de un pedido de Milvus es un objeto JSON, por ejemplo {\"collectionName\": \"mi_coleccion\"}.".into(),
                    ))
                }
            },
        };
        let db = body
            .get("dbName")
            .map(J::text)
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| self.database.clone());
        let body = with_grant_database(&endpoint, body, &db);
        let name = body.get("collectionName").map(J::text);
        if !reads {
            // It may create, change or drop a collection.
            self.forget_specs();
        }
        let sorts = body
            .get("orderByFields")
            .and_then(J::as_arr)
            .is_some_and(|a| !a.is_empty());
        if sorts && self.major.is_some_and(|m| m < 3) {
            return Err(Error::Query(format!(
                "{} no ordena consultas en el servidor: orderByFields llegó en Milvus 3.0. Se ordenan las filas cargadas.",
                self.version
            )));
        }
        let answer = self
            .send(&format!("{PREFIX}/{endpoint}"), &body.compact(), &db)
            .await
            .map_err(|e| explain_not_loaded(e, name.as_deref(), self.read_only))?;
        let coll = match name.as_deref() {
            Some(n) if rows::ENTITY_READS.contains(&endpoint.as_str()) => {
                self.collection_in(&db, n).await
            }
            _ => None,
        };
        rows::push_answer(out, &endpoint, &answer, coll.as_deref(), max_rows);
        Ok(())
    }
}

#[dbine_driver::async_trait]
impl Session for MilvusSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(readonly::changes(text))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        match self.names("databases/list", &J::Obj(Obj::new())).await {
            Ok(mut dbs) => {
                if !dbs.contains(&self.database) {
                    dbs.push(self.database.clone());
                }
                dbs.sort_by_key(|d| d.to_lowercase());
                Ok(dbs)
            }
            // A user without the privilege to list them (or a key scoped
            // to one database) still has the connection's.
            Err(e) if matches!(e, Error::Query(_)) && code_of(&e) != Some(NOT_AUTHENTICATED) => {
                Ok(vec![self.database.clone()])
            }
            Err(e) => Err(e),
        }
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        self.all_objects().await
    }

    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(query).await
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        // An alias answers for its collection.
        let c = self.describe(&obj.name).await?;
        let sample = self.sample(&c).await?;
        Ok(collection::columns(&c, &sample))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        if obj.kind == ALIAS {
            let data = self
                .data(
                    "aliases/describe",
                    &J::Obj(vec![("aliasName".into(), J::Str(obj.name.clone()))]),
                )
                .await?;
            return Ok(data
                .get("collectionName")
                .map(J::text)
                .map(|c| collection::alias_definition(&obj.name, &c)));
        }
        let c = self.describe(&obj.name).await?;
        let indexes = self.indexes(&obj.name).await?;
        let partitions = self.user_partitions(&c).await?;
        Ok(Some(collection::definition(&c, &indexes, &partitions)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        browse_text(&obj.name, limit)
    }

    /// One request per collection whose filter ORs a condition per field
    /// (see [`value_search`]); `None` for the whole database.
    async fn search_values(
        &mut self,
        search: &dbine_driver::value_search::ValueSearch,
    ) -> Result<Option<dbine_driver::value_search::ValueSearchReport>> {
        let Some(table) = &search.table else {
            return Ok(None);
        };
        let Some(text) = value_search::request(table, search) else {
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
            return Err(Error::Query("No hay ningún pedido para ejecutar.".into()));
        }
        let own = out.current_statement.is_none();
        for (i, c) in cmds.iter().enumerate() {
            let step = Step::start(out, own, i, c.offset, c.line);
            let r = match &c.command {
                Command::Http(req) => self.run_request(req, max_rows, out).await,
                Command::Sql(_) => Err(Error::Query(
                    "Milvus no tiene SQL: escribí un pedido de su API REST v2, por ejemplo POST /v2/vectordb/entities/query con {\"collectionName\": \"…\", \"filter\": \"id > 0\"}."
                        .into(),
                )),
            };
            step.end(out, r)?;
        }
        Ok(())
    }

    /// Every collection with its fields, indexes and settings (see
    /// [`schema`]).
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        self.all_tables().await
    }

    /// Each collection's `rowCount`.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.estimates().await
    }

    /// Paged by primary key, typed cells (see [`transfer`]).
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

    /// Milvus has no cheap smallest and largest key: the sync groups by hash.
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

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        self.monitor_snapshot().await
    }

    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.database_create(name, &std::collections::BTreeMap::new())
            .await
    }

    async fn create_database_with(
        &mut self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.database_create(name, options).await
    }

    /// Milvus drops only an empty database (and never `default`): its
    /// refusal says so.
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        self.database_drop(name).await
    }

    /// Loading, indexes, denials, the machine, security and the components
    /// (see `health`).
    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health(database).await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        self.index_report(table).await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        self.process_list().await
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        unsupported::err(processes::NO_CANCEL)
    }

    async fn kill_session(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn profiler_start(
        &mut self,
        _opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        self.profiler_begin().await
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        self.profiler_next().await
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        self.profiler = None;
        Ok(())
    }

    /// The expressions' functions and operators and the search keys (see
    /// `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog(Some(&self.version)))
    }

    /// The snapshots of the database's collections (Milvus 3.0).
    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        self.snapshot_list(database).await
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
        self.run_job_of(id).await
    }

    async fn stop_job(&mut self, id: &str) -> Result<()> {
        jobs::Id::parse(id)?;
        unsupported::err(jobs::NO_STOP)
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.enable_job_of(id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        self.job_script_of(id).await
    }

    /// A collection's aliases; a field's index and the functions that
    /// read it (see `deps`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_depends(target).await
    }

    /// An alias's collection; a function output's input fields.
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

    /// A collection's load, compaction, flush and index builds.
    async fn job_dependents(
        &mut self,
        _database: &str,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        Ok(jobs::dependents(target))
    }

    async fn job_references(
        &mut self,
        _database: &str,
        job_id: &str,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        let import = self.import_collection(job_id).await;
        jobs::references(job_id, import)
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        self.principal_list().await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        self.grant_list(principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        self.privilege_list().await
    }

    /// From the user's roles (see `security`); Milvus's users and roles are
    /// the server's, not a database's.
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        self.connection_permissions().await
    }

    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        unsupported::err(unsupported::LOGINS)
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.database_properties_of(database).await
    }

    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        self.settings(database).await
    }

    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.alter_database_of(database, changes).await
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_and_their_codes() {
        let ok = answer(200, r#"{"code":0,"data":["a"]}"#).unwrap();
        assert_eq!(ok.get("data").unwrap().compact(), r#"["a"]"#);
        let e = answer(
            200,
            r#"{"code":1800,"message":"user hasn't authenticated"}"#,
        )
        .unwrap_err();
        assert_eq!(e.to_string(), "user hasn't authenticated [1800]");
        assert_eq!(code_of(&e), Some(1800));
        let e = answer(404, "404 page not found").unwrap_err();
        assert_eq!(e.to_string(), "404 page not found (HTTP 404)");
        assert_eq!(code_of(&e), None);
        assert!(answer(200, "<html>").is_err());
    }

    #[test]
    fn a_collection_that_isnt_loaded_says_what_to_do() {
        let e =
            || Error::Query("failed to query: collection not loaded[collection=4707] [101]".into());
        let ro = explain_not_loaded(e(), Some("docs"), true).to_string();
        assert!(
            ro.contains("«docs» no está cargada") && ro.contains("solo lectura"),
            "{ro}"
        );
        let rw = explain_not_loaded(e(), Some("docs"), false).to_string();
        assert!(
            rw.contains("collections/load") && !rw.contains("solo lectura"),
            "{rw}"
        );
        let other = Error::Query("can't find collection [100]".into());
        assert_eq!(
            explain_not_loaded(other, Some("docs"), true).to_string(),
            "can't find collection [100]"
        );
    }

    #[test]
    fn what_came_in_3_0_is_refused_on_2_x_with_the_version() {
        let drop = too_old("Milvus 2.6.27", Some(2), "collections/fields/drop").unwrap();
        assert!(
            drop.starts_with("Milvus 2.6.27 no borra campos") && drop.contains("Milvus 3.0"),
            "{drop}"
        );
        assert!(too_old("Milvus 2.6.27", Some(2), "jobs/snapshot/list").is_some());
        let snap = too_old("Milvus 2.6.27", Some(2), "snapshots/create").unwrap();
        assert!(
            snap.contains("snapshots") && snap.contains("milvus-backup"),
            "{snap}"
        );
        assert_eq!(too_old("Milvus 3.0.6", Some(3), "snapshots/create"), None);
        // Unknown version: the server answers.
        assert_eq!(too_old("Milvus", None, "collections/fields/drop"), None);
        assert_eq!(too_old("Milvus 2.6.27", Some(2), "collections/list"), None);
    }

    #[test]
    fn a_grant_goes_to_the_tabs_database() {
        let b = |t: &str| J::parse(t).unwrap();
        assert_eq!(
            with_grant_database(
                "roles/grant_privilege_v2",
                b(r#"{"roleName":"r","privilege":"Query","collectionName":"docs"}"#),
                "ventas"
            )
            .compact(),
            r#"{"roleName":"r","privilege":"Query","collectionName":"docs","dbName":"ventas"}"#
        );
        assert_eq!(
            with_grant_database(
                "roles/revoke_privilege_v2",
                b(r#"{"dbName":"*"}"#),
                "ventas"
            )
            .compact(),
            r#"{"dbName":"*"}"#
        );
        assert_eq!(
            with_grant_database("collections/list", b("{}"), "ventas").compact(),
            "{}"
        );
    }

    #[test]
    fn credentials_as_milvus_takes_them() {
        let mut cfg = ConnectionConfig::default();
        assert_eq!(token(&cfg), None);
        cfg.username = Some("root".into());
        cfg.password = Some("Milvus".into());
        assert_eq!(token(&cfg).as_deref(), Some("root:Milvus"));
        assert_eq!(user_of(&cfg).as_deref(), Some("root"));
        cfg.options.insert("api_key".into(), " key-123 ".into());
        assert_eq!(token(&cfg).as_deref(), Some("key-123"));
        // An API key names no user; a user:password token does.
        assert_eq!(user_of(&cfg), None);
        cfg.options.insert("api_key".into(), "ana:secreto".into());
        assert_eq!(user_of(&cfg).as_deref(), Some("ana"));
    }

    #[test]
    fn the_browse_reads_every_field_strongly() {
        let q = browse_text("docs", 50_000);
        let (line, body) = q.split_once('\n').unwrap();
        assert_eq!(line, "POST /v2/vectordb/entities/query");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"collectionName":"docs","filter":"","outputFields":["*"],"limit":16384,"consistencyLevel":"Strong"}"#
        );
    }
}
