//! Weaviate, the vector database: its GraphQL (`Get`, `Aggregate`,
//! `Explore`) and its REST API (`/v1/schema`, `/v1/objects`, `/v1/batch`…)
//! in one console (see `console`).
//!
//! There is no database level: the tree lists the collections and, for a
//! collection with multi-tenancy, its tenants (`Collection/tenant`). An
//! object is a row: its id, its properties and one column per vector (see
//! `rows`).

use class::Class;
use console::Unit;
use dbine_driver::{
    kinds, Capabilities, ColumnInfo, ConnectionConfig, DbObject, Driver, DriverInfo, Error, Family,
    Field, FieldKind, Language, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ScriptError,
    ScriptStatement, Session, TlsLevel, TlsSupport,
};
use dbine_driver_elasticsearch::console::Request;
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use dbine_driver_elasticsearch::steps::{offset_of, Step};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

mod backup;
mod browse;
mod class;
mod collection;
mod console;
mod ddl;
mod delta;
mod deps;
mod edit;
mod filtered;
mod functions;
mod gql;
mod grpc;
mod health;
mod index_usage;
mod monitor;
mod objects_page;
mod permissions;
mod prom;
mod properties;
mod readonly;
mod rename;
mod rows;
mod schema;
mod search;
mod settings;
mod sync;
mod transfer;
mod unsupported;
mod value_search;
mod vsearch;

/// A tenant of a collection with multi-tenancy, in the tree.
pub const TENANT: &str = "tenant";

/// An alias of a collection, in the tree.
pub const ALIAS: &str = "alias";

pub const DEFAULT_PORT: u16 = 8080;

/// The connection's option with the Prometheus port (see `monitor`).
pub const METRICS_PORT: &str = "metrics_port";

/// The metrics port of `cfg`: empty is none, anything else must be a port.
fn metrics_port(cfg: &ConnectionConfig) -> Result<Option<u16>> {
    match cfg.option(METRICS_PORT).map(str::trim).filter(|p| !p.is_empty()) {
        None => Ok(None),
        Some(p) => p.parse::<u16>().ok().filter(|p| *p > 0).map(Some).ok_or_else(|| {
            Error::Connect(format!(
                "«{p}» no es un puerto: el puerto de métricas es un número entre 1 y 65535, o vacío."
            ))
        }),
    }
}

/// Objects the sample of a collection reads to learn its vectors' sizes.
const SAMPLE: u32 = 20;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(Weaviate)]
}

struct Weaviate;

/// TLS as Weaviate's clients name it: `https` and `verify`, plus a CA file.
fn tls_fields() -> Vec<Field> {
    vec![
        Field::tls_switch(
            "https",
            "https",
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
        id: "weaviate",
        name: "Weaviate",
        family: Family::Vector,
        language: Language::Graphql,
        dialect: "",
        default_port: DEFAULT_PORT,
        fields: vec![
            Field::host()
                .placeholder("localhost o https://xyz.weaviate.cloud")
                .help("Nombre del servidor o URL completa. Si la URL no trae puerto, se usa el del campo Puerto (443 para Weaviate Cloud)."),
            Field::port().default_value("8080"),
            Field::new("api_key", "Clave de API", FieldKind::Password)
                .secret()
                .help("La de Weaviate Cloud o una de AUTHENTICATION_APIKEY_ALLOWED_KEYS del servidor, o un token de OIDC. Vacía si el servidor permite el acceso anónimo."),
        ]
        .into_iter()
        .chain(tls_fields())
        .chain([
            Field::new(grpc::GRPC_PORT, "Puerto gRPC", FieldKind::Number)
                .placeholder("50051")
                .help("El puerto de la API gRPC de Weaviate, por donde DBine lee los objetos y busca (su API GraphQL está en desuso). Vacío: 50051, o 443 en Weaviate Cloud. Si no responde, DBine usa gRPC-Web en el puerto REST (Weaviate 1.38.3 o posterior)."),
            Field::new(grpc::GRPC_HOST, "Servidor gRPC", FieldKind::Text)
                .placeholder("el mismo servidor")
                .advanced()
                .help("Solo si la API gRPC está en otro nombre que la REST (otro balanceador, otro dominio). Vacío: el mismo servidor; en Weaviate Cloud, grpc-<servidor>. Usa el mismo TLS, la misma CA y la misma clave que REST."),
            Field::new(METRICS_PORT, "Puerto de métricas", FieldKind::Number)
                .placeholder("2112")
                .advanced()
                .help("El puerto donde Weaviate sirve sus métricas de Prometheus (PROMETHEUS_MONITORING_ENABLED=true, 2112 por omisión), en el mismo servidor y sin la clave. Vacío: el Monitor muestra los nodos y el cluster, pero no la memoria, la CPU ni los tiempos de las consultas."),
            Field::read_only(),
        ])
        .collect(),
        databases_label: "",
        has_schemas: false,
        object_kinds: vec![
            ObjectKindInfo::new(kinds::COLLECTION, "Colecciones", true, true, true),
            ObjectKindInfo::new(TENANT, "Tenants", true, true, true),
            ObjectKindInfo::new(ALIAS, "Alias", true, true, true),
        ],
    })
}

pub const QUERY_HELP: &str = "Consola de Weaviate: búsquedas por su API gRPC (SEARCH y AGGREGATE), consultas GraphQL y peticiones REST, separadas por una línea en blanco. \
SEARCH y AGGREGATE llevan el pedido de gRPC de Weaviate (SearchRequest o AggregateRequest) en JSON, en la misma línea o en las de abajo, y funcionan aunque el servidor no tenga GraphQL, que Weaviate dejó en desuso y Weaviate Cloud apaga. \
Una consulta GraphQL empieza en una línea con { o con query; una petición REST es `MÉTODO /v1/ruta` con un cuerpo JSON opcional en las líneas de abajo.\n\
  SEARCH {\"collection\": \"<Colección>\", \"limit\": 10, \"metadata\": {\"vector\": true}}\n\
  SEARCH {\"collection\": \"<Colección>\", \"limit\": 5, \"nearVector\": {\"vector\": [0.1, 0.2, …]}, \"metadata\": {\"distance\": true}}\n\
  SEARCH {\"collection\": \"<Colección>\", \"filters\": {\"operator\": \"OPERATOR_EQUAL\", \"target\": {\"property\": \"<propiedad>\"}, \"valueText\": \"x\"}, \"sortBy\": [{\"path\": [\"<propiedad>\"], \"ascending\": true}], \"limit\": 10}\n\
  SEARCH {\"collection\": \"<Colección>\", \"limit\": 5, \"hybridSearch\": {\"query\": \"texto\", \"alphaParam\": 0.5, \"useAlphaParam\": true}}\n\
  AGGREGATE {\"collection\": \"<Colección>\", \"objectsCount\": true}\n\
  POST /v1/search/<Colección>/near-vector   + {\"vector\": [0.1, 0.2, …], \"limit\": 5}   (API REST de búsqueda, Weaviate 1.39.8 o posterior)\n\
  { Get { <Colección>(limit: 10) { <propiedad> _additional { id vector } } } }\n\
  GET /v1/schema\n\
  GET /v1/objects?class=<Colección>&limit=10&include=vector\n\
  POST /v1/objects   + {\"class\": \"<Colección>\", \"properties\": {…}, \"vector\": […]}\n\
En una colección con tenants, la búsqueda lleva \"tenant\": \"<nombre>\" (tenant: \"<nombre>\" en GraphQL, &tenant=<nombre> en REST). \
Cada objeto es una fila: su id, distance, certainty o score si la búsqueda los da, sus propiedades y una columna por vector.";

fn auth(cfg: &ConnectionConfig) -> http::Auth<'_> {
    match cfg.option("api_key").filter(|k| !k.is_empty()) {
        // Weaviate takes an API key or an OIDC token as a bearer token.
        Some(key) => http::Auth::Token("Bearer", key),
        None => http::Auth::None,
    }
}

/// Weaviate's error text: `{"error": [{"message": …}]}`, `{"message": …}`
/// or GraphQL's `{"errors": [{"message": …}]}`, else the body.
pub fn error_text(status: u16, body: &str) -> String {
    let parsed = J::parse(body).ok();
    let from_list = |key: &str| {
        parsed
            .as_ref()
            .and_then(|j| j.get(key))
            .and_then(J::as_arr)
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.get("message").map(J::text))
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .filter(|m| !m.is_empty())
    };
    let message = from_list("error")
        .or_else(|| from_list("errors"))
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|j| j.get("message"))
                .map(J::text)
                .filter(|m| !m.is_empty())
        })
        .unwrap_or_else(|| http::clip(body.trim(), 300));
    if message.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("{message} (HTTP {status})")
    }
}

#[dbine_driver::async_trait]
impl Driver for Weaviate {
    fn info(&self) -> &DriverInfo {
        info()
    }

    fn query_help(&self) -> &'static str {
        QUERY_HELP
    }

    /// One unit per GraphQL query or REST request, numbered as `execute`
    /// numbers them.
    fn split_script(&self, text: &str) -> Vec<ScriptStatement> {
        console::split(text)
    }

    /// The backup modules' backups, per collection or all (see `backup`).
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action, chrono::Utc::now())
    }

    /// Cross-references, aliases and each property's inverted indexes (see
    /// `deps`).
    fn supports_dependencies(&self) -> bool {
        true
    }

    /// Aliases only (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    /// Roles and users with RBAC: roles get permissions, users get roles
    /// (see `permissions`).
    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(permissions::spec())
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        permissions::script(action)
    }

    /// Each property's inverted indexes and each vector's index, with the
    /// shards' state; no counters (see `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            vectors: true,
            // The nodes, the cluster and, with its port, Prometheus (see
            // `monitor`).
            monitor: true,
            // What /v1/meta says, read-only (see `properties`).
            database_properties: true,
            // Cross-references, to the referenced collection's id (see
            // `deps`).
            foreign_keys: true,
            // What /v1/meta and /v1/nodes report (see `settings`).
            server_settings: true,
            ..Capabilities::default()
        }
    }

    /// Nothing in Weaviate's API changes its configuration (see
    /// `settings`).
    fn settings_script(
        &self,
        _changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        Err(Error::Unsupported(settings::NO_SCRIPT.into()))
    }

    /// The grid's filters as the browse's `where` (see [`browse`]).
    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        browse::filtered_browse(browse, filters)
    }

    /// The browse's `sort` (see [`browse`]).
    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        browse::sorted_browse(query, sort)
    }

    /// `nearVector`, `nearText` and `hybridSearch` as a `SEARCH` (see
    /// [`vsearch`]).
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

    /// Properties, vectors with their indexes, and the collection's
    /// settings (see [`ddl`]).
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

    /// New properties, indexes turned off and `PUT` of the class in place;
    /// what Weaviate can't change, made again with a warning (see [`sync`]).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    /// Batches by id (see [`edit`]).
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

    /// `PATCH` of each object (see [`edit`]).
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

    /// Batches of objects (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Every mode, by object id (see [`transfer`]); Weaviate has no
    /// transactions, so a failed write keeps what it wrote.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::ALL.to_vec()
    }

    /// Hash buckets by object id, summed and filtered while reading by the
    /// cursor (see [`delta`]).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let tls = http::tls_for(cfg, &tls_fields())?;
        let base = http::base_url(cfg, DEFAULT_PORT, &tls);
        let metrics_url = metrics_port(cfg)?.and_then(|p| monitor::metrics_url(&base, p));
        let client = http::client(&tls, auth(cfg))?;
        let get = |path: &str| {
            client
                .get(format!("{base}{path}"))
                .timeout(Duration::from_secs(20))
        };
        let (status, body) = http::send(get("/v1/meta"))
            .await
            .map_err(|e| tls.explain(e))?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        if status >= 400 {
            return Err(Error::Connect(error_text(status, &body)));
        }
        let meta = J::parse(&body)
            .ok()
            .filter(|m| m.get("version").is_some() && m.get("hostname").is_some());
        let Some(meta) = meta else {
            return Err(Error::Connect(format!(
                "El servidor no respondió como Weaviate: {}",
                http::clip(&body, 200)
            )));
        };
        let version = format!(
            "Weaviate {}",
            meta.get("version").map(J::text).unwrap_or_default()
        );
        // The schema (the tree, and the browse of each collection), the
        // aliases (Weaviate 1.32 on: none on an older server) and the gRPC
        // API (the reads), at once.
        let fields = &info().fields;
        let (schema, aliases, grpc) = tokio::join!(
            http::send(get("/v1/schema")),
            http::send(get("/v1/aliases")),
            grpc::Grpc::connect(cfg, fields, &tls, &client, &base)
        );
        let (status, body) = schema.map_err(|e| tls.explain(e))?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        if status >= 400 {
            return Err(Error::Connect(error_text(status, &body)));
        }
        let aliases = match aliases {
            Ok((200, body)) => J::parse(&body)
                .map(|a| class::aliases(&a))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let grpc = grpc?;
        let classes = J::parse(&body)
            .map(|s| class::classes(&s))
            .unwrap_or_default();
        Ok(Box::new(WeaviateSession {
            tls_pin: tls.pin_seen(),
            client,
            base,
            grpc,
            read_only: cfg.read_only,
            has_key: cfg.option("api_key").is_some_and(|k| !k.is_empty()),
            version,
            metrics_url,
            classes: Mutex::new(Arc::new(classes)),
            aliases: Mutex::new(Arc::new(aliases)),
            schema_dirty: AtomicBool::new(false),
        }))
    }
}

pub struct WeaviateSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    pub(crate) client: reqwest::Client,
    pub(crate) base: String,
    /// The reads: Weaviate's gRPC API (see `grpc`).
    pub(crate) grpc: grpc::Grpc,
    read_only: bool,
    /// The connection sends an API key or a token (see `health`).
    has_key: bool,
    version: String,
    /// Where the Prometheus metrics are, when the connection names their
    /// port (see `monitor`).
    metrics_url: Option<String>,
    /// The schema as last read: the tree, the browse queries (which name
    /// every property) and the types of results.
    classes: Mutex<Arc<Vec<Class>>>,
    /// The aliases as last read: `(alias, collection)`.
    aliases: Mutex<Arc<Vec<(String, String)>>>,
    /// A request may have changed the schema (Weaviate adds the properties
    /// an object brings): read again when the script ends.
    schema_dirty: AtomicBool,
}

/// A request's answer: its status and body (`Null` when empty).
pub(crate) struct Answer {
    pub status: u16,
    pub body: J,
}

impl WeaviateSession {
    /// Sends a request; an answer of 400 and up is the server's error.
    pub(crate) async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<Answer> {
        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| Error::Query(format!("Método HTTP no válido: {method}")))?;
        let mut rb = self.client.request(m, format!("{}{path}", self.base));
        if let Some(b) = body {
            rb = rb
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(b.to_string());
        }
        let (status, text) = http::send(rb).await?;
        if status >= 400 {
            return Err(Error::Query(explain(&error_text(status, &text))));
        }
        let body = if text.trim().is_empty() {
            J::Null
        } else {
            J::parse(&text).unwrap_or(J::Str(text))
        };
        Ok(Answer { status, body })
    }

    pub(crate) async fn get(&self, path: &str) -> Result<J> {
        Ok(self.call("GET", path, None).await?.body)
    }

    /// Runs a GraphQL query: its `data` and its `errors`, as the server
    /// answered them.
    pub(crate) async fn graphql(&self, text: &str) -> Result<(J, Vec<J>)> {
        let body = J::Obj(vec![("query".into(), J::Str(text.to_string()))]).compact();
        let answer = self.call("POST", "/v1/graphql", Some(&body)).await?.body;
        let errors = answer
            .get("errors")
            .and_then(J::as_arr)
            .map(<[J]>::to_vec)
            .unwrap_or_default();
        Ok((answer.get("data").cloned().unwrap_or(J::Null), errors))
    }

    /// The schema as last read.
    pub(crate) fn classes(&self) -> Arc<Vec<Class>> {
        self.classes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The schema read again.
    pub(crate) async fn refresh_classes(&self) -> Result<Arc<Vec<Class>>> {
        let schema = self.get("/v1/schema").await?;
        let classes = Arc::new(class::classes(&schema));
        *self.classes.lock().unwrap_or_else(|e| e.into_inner()) = classes.clone();
        self.schema_dirty.store(false, Ordering::Relaxed);
        Ok(classes)
    }

    /// The aliases as last read.
    pub(crate) fn aliases(&self) -> Arc<Vec<(String, String)>> {
        self.aliases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The aliases read again (none on a server without them).
    pub(crate) async fn refresh_aliases(&self) -> Arc<Vec<(String, String)>> {
        let Ok(list) = self.get("/v1/aliases").await else {
            return self.aliases();
        };
        let aliases = Arc::new(class::aliases(&list));
        *self.aliases.lock().unwrap_or_else(|e| e.into_inner()) = aliases.clone();
        aliases
    }

    /// One collection as the server has it now; an alias names its
    /// collection.
    pub(crate) async fn class_of(&self, name: &str) -> Result<Class> {
        let classes = self.refresh_classes().await?;
        if let Some(c) = classes.iter().find(|c| c.name == name) {
            return Ok(c.clone());
        }
        let aliases = self.refresh_aliases().await;
        aliases
            .iter()
            .find(|(a, _)| a == name)
            .and_then(|(_, c)| classes.iter().find(|x| x.name == *c))
            .cloned()
            .ok_or_else(|| Error::Query(format!("No existe la colección «{name}».")))
    }

    pub(crate) async fn tenants_of(&self, class: &str) -> Result<Vec<J>> {
        let list = self.get(&format!("/v1/schema/{class}/tenants")).await?;
        Ok(list.as_arr().map(<[J]>::to_vec).unwrap_or_default())
    }

    /// Each vector's size, from the first objects that have it.
    pub(crate) async fn vector_dims(
        &self,
        class: &Class,
        tenant: Option<&str>,
    ) -> Vec<(String, u32)> {
        if class.vectors.is_empty() || (class.multi_tenancy && tenant.is_none()) {
            return Vec::new();
        }
        let mut req = search::request(&class.name, tenant);
        req.limit = SAMPLE;
        req.properties = search::ids_only().0;
        req.metadata = Some(search::metadata_request(class, true));
        let Ok(reply) = self.grpc.search(req).await else {
            return Vec::new();
        };
        let items: Vec<J> = reply.results.iter().map(search::rest_object).collect();
        let mut out = Vec::new();
        for v in &class.vectors {
            let found = items.iter().find_map(|i| {
                let x = if v.name.is_empty() {
                    i.get("vector")
                } else {
                    i.at(&["vectors", &v.name])
                }?;
                let a = x.as_arr()?;
                let a = if v.multi { a.first()?.as_arr()? } else { a };
                (!a.is_empty()).then_some(a.len() as u32)
            });
            if let Some(d) = found {
                out.push((v.name.clone(), d));
            }
        }
        out
    }

    /// The collection and tenant an object of the tree names.
    pub(crate) fn target(obj: &ObjectRef) -> (String, Option<String>) {
        if obj.kind == TENANT {
            let (c, t) = class::split_tenant(&obj.name);
            (c.to_string(), t.map(str::to_string))
        } else {
            (obj.name.clone(), None)
        }
    }

    async fn run_rest(&self, req: &Request, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let reads = readonly::rest_reads(req);
        if self.read_only && !reads {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {} {}. Solo se permiten las consultas GraphQL, GET y las validaciones.",
                req.method,
                req.path_only()
            )));
        }
        // GraphQL sent as REST: answered as the console's GraphQL.
        if req.method.eq_ignore_ascii_case("POST")
            && req.path_only().trim_end_matches('/') == "/v1/graphql"
        {
            let query = req
                .body
                .as_deref()
                .and_then(|b| J::parse(b).ok())
                .and_then(|b| b.get("query").and_then(J::as_str).map(str::to_string));
            if let Some(q) = query {
                return self.run_graphql(&q, max_rows, out).await;
            }
        }
        if !reads {
            self.schema_dirty.store(true, Ordering::Relaxed);
        }
        let answer = self
            .call(&req.method, &req.path, req.body.as_deref())
            .await?;
        if req.path_only().starts_with("/v1/batch/") {
            return batch_outcome(&answer.body, out);
        }
        match &answer.body {
            J::Null => out.info(format!("Listo (HTTP {}).", answer.status)),
            body => rows::push_rest(out, body, &self.classes(), max_rows),
        }
        Ok(())
    }

    /// The collection a search names, an alias's own too.
    fn class_named(&self, name: &str) -> Option<Class> {
        let classes = self.classes();
        if let Some(c) = classes.iter().find(|c| c.name == name) {
            return Some(c.clone());
        }
        let aliases = self.aliases();
        let target = aliases.iter().find(|(a, _)| a == name).map(|(_, c)| c)?;
        classes.iter().find(|c| c.name == *target).cloned()
    }

    /// A `SEARCH`: its request read and sent to gRPC's `Search` (the id
    /// always asked for: the rows go by it).
    async fn run_search(
        &self,
        req: grpc::proto::SearchRequest,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let mut req = req;
        req.metadata.get_or_insert_with(Default::default).uuid = true;
        let reply = self.grpc.search(req.clone()).await?;
        let class = self.class_named(&req.collection);
        rows::push_search(out, &reply, &req, class.as_ref(), max_rows);
        Ok(())
    }

    /// An `AGGREGATE`: its request sent to gRPC's `Aggregate`.
    async fn run_aggregate(
        &self,
        req: grpc::proto::AggregateRequest,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let reply = self.grpc.aggregate(req).await?;
        rows::push_aggregate(out, &reply, max_rows);
        Ok(())
    }

    async fn run_graphql(&self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        if self.read_only && !readonly::graphql_reads(text) {
            return Err(Error::Query(
                "Conexión de solo lectura: solo se permiten consultas GraphQL (query), no mutaciones."
                    .into(),
            ));
        }
        let defs = gql::parse(text).ok();
        let (data, errors) = self.graphql(text).await?;
        rows::push_graphql(out, &data, defs.as_deref(), &self.classes(), max_rows);
        match errors.first() {
            None => Ok(()),
            Some(first) => Err(graphql_error(text, first, errors.len())),
        }
    }
}

/// A `SEARCH`'s or `AGGREGATE`'s JSON (`body`, of unit `u` of the script
/// `text`) as the request `name`; what isn't one, placed where it is.
fn grpc_request<T: prost::Message + Default>(
    text: &str,
    u: &console::Located,
    body: &str,
    name: &str,
) -> Result<T> {
    grpc::json::parse::<T>(name, body).map_err(|e| {
        let what = name.rsplit('.').next().unwrap_or(name);
        let mut se = ScriptError::new(format!(
            "No es un {what} de Weaviate en JSON: {}",
            e.message
        ));
        // Where the JSON starts in the script, and the error in it.
        let unit = &text[u.offset..u.end.max(u.offset)];
        if let Some(start) = unit.find(body.lines().next().unwrap_or_default()) {
            let json_at = u.offset + start;
            if e.line > 0 {
                let local = &text[json_at..];
                let line = u32::try_from(e.line).unwrap_or(1);
                let column = u32::try_from(e.column).unwrap_or(1);
                let before = text[..json_at].matches('\n').count() as u32;
                se = se
                    .at_offset(json_at + offset_of(local, line, column))
                    .at_line(before + line);
            } else {
                se = se.at_offset(json_at).at_line(u.line);
            }
        }
        Error::from(se)
    })
}

/// A GraphQL error, placed where the server says it is in `text`.
fn graphql_error(text: &str, e: &J, count: usize) -> Error {
    let mut message = explain(&e.get("message").map(J::text).unwrap_or_default());
    // How many more there are, a sentence on its own line.
    let more = match count {
        0 | 1 => None,
        2 => Some("Hay un error más.".to_string()),
        n => Some(format!("Hay {} errores más.", n - 1)),
    };
    if let Some(more) = more {
        message = format!("{message}\n{more}");
    }
    let at = e
        .get("locations")
        .and_then(J::as_arr)
        .and_then(|l| l.first())
        .and_then(|l| Some((l.get("line")?.as_u64()?, l.get("column")?.as_u64()?)));
    let mut se = ScriptError::new(message);
    if let Some((line, column)) = at {
        let line = u32::try_from(line).unwrap_or(1);
        se = se
            .at_offset(offset_of(text, line, u32::try_from(column).unwrap_or(1)))
            .at_line(line);
    }
    Error::from(se)
}

/// The server's message, with what to do in Spanish when DBine knows.
pub fn explain(message: &str) -> String {
    if message.contains("graphql api is disabled") {
        return format!(
            "Este servidor tiene apagada la API GraphQL de Weaviate, que Weaviate dejó en desuso y Weaviate Cloud apaga. Escribí la búsqueda como SEARCH con el pedido de gRPC en JSON, por ejemplo SEARCH {{\"collection\": \"<Colección>\", \"limit\": 10}}, y los conteos como AGGREGATE {{\"collection\": \"<Colección>\", \"objectsCount\": true}}. ({message})"
        );
    }
    if let Some(i) = message.find("has multi-tenancy enabled, but request was without tenant") {
        let class = message[..i]
            .trim_end()
            .rsplit(' ')
            .next()
            .unwrap_or_default();
        return format!(
            "La colección «{class}» tiene tenants: abrí uno desde la carpeta Tenants o agregá tenant: \"<nombre>\" a la consulta. ({message})"
        );
    }
    if message.contains("Nullstate must be indexed to be filterable") {
        return format!(
            "Weaviate filtra por nulo solo si la colección indexa los nulos (invertedIndexConfig.indexNullState: true). ({message})"
        );
    }
    message.to_string()
}

/// What a `/v1/batch/…` request answered: the objects it wrote, or the
/// first errors of those it couldn't (the rest were written: Weaviate has
/// no transactions).
fn batch_outcome(body: &J, out: &mut QueryOutcome) -> Result<()> {
    let Some(items) = body.as_arr() else {
        // A batch delete answers with its counts.
        if let Some(r) = body.get("results") {
            let ok = r.get("successful").and_then(J::as_u64).unwrap_or(0);
            let failed = r.get("failed").and_then(J::as_u64).unwrap_or(0);
            out.push_affected(ok);
            if failed > 0 {
                return Err(Error::Query(format!(
                    "No se pudieron borrar {failed} objetos (se borraron {ok})."
                )));
            }
            return Ok(());
        }
        out.info(body.text());
        return Ok(());
    };
    let mut errors = Vec::new();
    let mut ok = 0u64;
    for i in items {
        let failed = i
            .at(&["result", "errors", "error"])
            .and_then(J::as_arr)
            .filter(|e| !e.is_empty());
        match failed {
            Some(es) => errors.extend(es.iter().filter_map(|e| e.get("message").map(J::text))),
            None => ok += 1,
        }
    }
    out.push_affected(ok);
    if errors.is_empty() {
        return Ok(());
    }
    let shown: Vec<&str> = errors.iter().take(3).map(String::as_str).collect();
    Err(Error::Query(format!(
        "Weaviate no escribió {} de {} (los demás se escribieron): {}",
        errors.len(),
        items.len(),
        shown.join("; ")
    )))
}

#[dbine_driver::async_trait]
impl Session for WeaviateSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(readonly::changes(text))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    /// Weaviate has no level between the server and its collections.
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let classes = self.refresh_classes().await?;
        let tenants = self.all_tenants(&classes).await?;
        let aliases = self.refresh_aliases().await;
        let mut all = objects_page::objects(&classes, true, &tenants, &aliases);
        all.sort_by_key(|o| o.name.to_lowercase());
        Ok(all)
    }

    /// A folder reads only its own list (see `objects_page`).
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(query).await
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let (name, tenant) = Self::target(obj);
        let class = self.class_of(&name).await?;
        let dims = self.vector_dims(&class, tenant.as_deref()).await;
        Ok(collection::columns(&class, &|v| {
            dims.iter().find(|(n, _)| n == v).map(|(_, d)| *d)
        }))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        if obj.kind == ALIAS {
            let aliases = self.refresh_aliases().await;
            return Ok(aliases
                .iter()
                .find(|(a, _)| *a == obj.name)
                .map(|(a, c)| collection::alias_definition(a, c)));
        }
        let (name, tenant) = Self::target(obj);
        match tenant {
            Some(t) => {
                let one = self.get(&format!("/v1/schema/{name}/tenants/{t}")).await?;
                Ok(Some(collection::tenant_definition(&name, &one)))
            }
            None => Ok(Some(collection::definition(&self.class_of(&name).await?))),
        }
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        let (mut name, tenant) = Self::target(obj);
        // An alias browses its collection, which says its properties.
        if obj.kind == ALIAS {
            if let Some((_, c)) = self.aliases().iter().find(|(a, _)| *a == obj.name) {
                name = c.clone();
            }
        }
        let classes = self.classes();
        match classes.iter().find(|c| c.name == name) {
            Some(c) => collection::browse(c, tenant.as_deref(), limit),
            None => collection::browse_rest(&name, tenant.as_deref(), limit),
        }
    }

    /// One `SEARCH` per collection whose filters OR a condition per
    /// property (see [`value_search`]); `None` for the whole database.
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
        let units = console::parse_located(text).map_err(|e| {
            Error::from(
                ScriptError::new(e.message)
                    .at_offset(e.offset)
                    .at_line(e.line),
            )
        })?;
        if units.is_empty() {
            return Err(Error::Query(
                "No hay ninguna consulta ni petición para ejecutar.".into(),
            ));
        }
        let own = out.current_statement.is_none();
        let mut result = Ok(());
        for (i, u) in units.iter().enumerate() {
            let step = Step::start(out, own, i, u.offset, u.line);
            let r = match &u.unit {
                Unit::Rest(req) => self.run_rest(req, max_rows, out).await,
                Unit::Graphql(q) => self.run_graphql(q, max_rows, out).await,
                Unit::Search(body) => match grpc_request(text, u, body, grpc::json::SEARCH_REQUEST) {
                    Ok(req) => self.run_search(req, max_rows, out).await,
                    Err(e) => Err(e),
                },
                Unit::Aggregate(body) => {
                    match grpc_request(text, u, body, grpc::json::AGGREGATE_REQUEST) {
                        Ok(req) => self.run_aggregate(req, max_rows, out).await,
                        Err(e) => Err(e),
                    }
                }
                Unit::Sql(_) => Err(Error::Query(
                    "Weaviate no tiene SQL: escribí una búsqueda, por ejemplo SEARCH {\"collection\": \"<Colección>\", \"limit\": 10}, una consulta GraphQL o una petición REST como GET /v1/schema."
                        .into(),
                )),
            };
            if let Err(e) = step.end(out, r) {
                result = Err(e);
                break;
            }
        }
        if self.schema_dirty.load(Ordering::Relaxed) {
            let _ = self.refresh_classes().await;
        }
        result
    }

    /// The cell editor's foreign-key list: a reference's target collection,
    /// by `id`, through the browse ([`browse::lookup_query`]).
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<dbine_driver::LookupRow>> {
        use dbine_driver::lookup::{clamp_limit, rows_by_name, LOOKUP_MAX};
        if key_columns.is_empty() {
            return Err(Error::Query(
                "la búsqueda de filas necesita las columnas de la clave".into(),
            ));
        }
        let browse = self.browse_query(table, clamp_limit(limit));
        let q = browse::lookup_query(&browse, key_columns, label_column, search)?;
        let mut out = QueryOutcome::default();
        self.execute(&q, LOOKUP_MAX as usize, &mut out).await?;
        if let Some(e) = out.error {
            return Err(Error::Query(e));
        }
        // An answer without rows may not name every column (it can't
        // know them): nothing to read.
        match out.results.iter().find(|r| !r.columns.is_empty()) {
            Some(r) if !r.rows.is_empty() => rows_by_name(r, key_columns, label_column),
            _ => Ok(Vec::new()),
        }
    }

    /// Every collection with its properties, vectors, indexes and settings
    /// (see [`ddl`] and [`schema`]).
    async fn database_schema(&mut self) -> Result<Vec<dbine_driver::TableSchema>> {
        self.database_schema_of().await
    }

    /// One `Aggregate` for the collections, the shards for those with
    /// tenants (see [`schema`]).
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.row_estimates_of().await
    }

    /// Read by the cursor, typed cells (see [`transfer`]).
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

    /// Ids are UUIDs: the sync groups by hash.
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        let _ = (table, column);
        Err(Error::Unsupported(
            "Weaviate identifica sus objetos con UUID, que no tienen un rango de enteros".into(),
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

    /// What the key may do (see `permissions`); Weaviate has no databases.
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        self.key_permissions().await
    }

    /// With RBAC: the roles and the users (see `permissions`).
    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        self.principal_list().await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        self.grant_list(principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        self.privilege_list().await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        self.index_report(table).await
    }

    /// Every backup of the server's backup modules; the server has one
    /// database.
    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        self.backup_list().await
    }

    /// Readiness, nodes, read-only shards with their fix, the indexing
    /// queue, replicas and the key (see `health`); the server has one
    /// database.
    async fn health_checks(
        &mut self,
        _database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health().await
    }

    /// What `/v1/meta` says (see `properties`); the server has one database.
    /// The server's only: Weaviate has no databases (see `settings`).
    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        self.settings().await
    }

    async fn database_properties(
        &mut self,
        _database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        let mut p = properties::properties(&self.get("/v1/meta").await?);
        p.info.push(dbine_driver::PropertyInfo {
            group: "Servidor".into(),
            label: "Lecturas y búsquedas".into(),
            value: self.grpc.describe(),
        });
        Ok(p)
    }

    async fn alter_database(
        &mut self,
        _database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        unsupported::err(unsupported::ALTER_DATABASE)
    }

    /// The GraphQL catalog and the server's modules (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        let meta = self.get("/v1/meta").await?;
        Ok(functions::catalog(
            Some(&self.version),
            &functions::modules(&meta),
        ))
    }

    // What there is nothing of in Weaviate, said rather than left to the
    // trait's defaults.

    /// No schemas: the collections live right under the server.
    async fn list_schemas(&mut self) -> Result<Option<Vec<dbine_driver::SchemaInfo>>> {
        Ok(None)
    }

    /// No transactions to report.
    async fn transaction_state(&mut self) -> Result<Option<dbine_driver::TxState>> {
        Ok(None)
    }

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

    /// A `SEARCH`, sent to gRPC's `Search` and nowhere else, or a GraphQL
    /// query, sent to `/v1/graphql`: neither can write, whatever the text
    /// says (see `readonly::enforced_search` and `enforced_graphql`). A
    /// search that would call a model, `AGGREGATE` and REST are
    /// `Unsupported`: approved first.
    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if readonly::search_body(statement).is_some() {
            let req = readonly::enforced_search(statement)?;
            return self.run_search(req, max_rows, out).await;
        }
        let q = readonly::enforced_graphql(statement)?;
        let defs = gql::parse(&q).ok();
        let (data, errors) = self.graphql(&q).await?;
        rows::push_graphql(out, &data, defs.as_deref(), &self.classes(), max_rows);
        match errors.first() {
            None => Ok(()),
            Some(first) => Err(graphql_error(&q, first, errors.len())),
        }
    }

    async fn execute_bound(
        &mut self,
        _: &dbine_driver::BoundStatement,
        _: usize,
        _: &mut QueryOutcome,
    ) -> Result<()> {
        unsupported::err(unsupported::BOUND)
    }

    async fn explain(&mut self, _: &str, _: bool, _: usize, _: &mut QueryOutcome) -> Result<()> {
        unsupported::err(unsupported::EXPLAIN)
    }

    async fn create_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn create_database_with(
        &mut self,
        _name: &str,
        _options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn drop_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::DROP_DATABASE)
    }

    /// No databases to create, so nothing to suggest for one.
    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn kill_session(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        unsupported::err(unsupported::PROCESSES)
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::PROCESSES)
    }

    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        unsupported::err(unsupported::LOGINS)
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

    /// The aliases of a collection, the collections that reference it and
    /// a property's inverted indexes (see `deps`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_depends(target).await
    }

    /// The collections a collection references; an alias's collection.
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

    /// No jobs, so none uses an object.
    async fn job_dependents(
        &mut self,
        _database: &str,
        _target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        Ok(dbine_driver::DependencyReport::default())
    }

    async fn job_references(
        &mut self,
        _database: &str,
        _job_id: &str,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        unsupported::err(unsupported::JOBS)
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_items(&mut self, _kind: &str) -> Result<dbine_driver::SchedulerList> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_form(
        &mut self,
        _kind: &str,
        _id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_script(
        &mut self,
        _kind: &str,
        _id: Option<&str>,
        _values: &dbine_driver::FormValues,
    ) -> Result<String> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_save(
        &mut self,
        _kind: &str,
        _id: Option<&str>,
        _values: &dbine_driver::FormValues,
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
    ) -> Result<dbine_driver::ObjectForm> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_action_script(
        &mut self,
        _kind: &str,
        _id: &str,
        _action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<String> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_action(
        &mut self,
        _kind: &str,
        _id: &str,
        _action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<()> {
        unsupported::err(unsupported::SCHEDULER)
    }

    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        unsupported::err(unsupported::SCHEDULER)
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

    /// Nothing to stop: the profiler never starts.
    async fn profiler_stop(&mut self) -> Result<()> {
        Ok(())
    }

    /// Weaviate keeps no comments besides the collections' and properties'
    /// descriptions, which come with `database_schema`.
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    /// No code lives in the server (no views, routines or triggers): the
    /// app's own search reads each collection's definition.
    async fn search_code(
        &mut self,
        _query: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn affected(out: &QueryOutcome) -> Option<u64> {
        out.results.last().and_then(|r| r.rows_affected)
    }

    #[test]
    fn the_console_is_graphql_and_its_literals_fit_both_halves() {
        use dbine_driver::ParamValue;
        assert_eq!(info().language, Language::Graphql);
        let d = Weaviate;
        assert_eq!(
            d.param_literal(&ParamValue::Text("a \"b\"".into()))
                .unwrap(),
            r#""a \"b\"""#
        );
        assert_eq!(
            d.param_literal(&ParamValue::Date("2026-11-29".into()))
                .unwrap(),
            r#""2026-11-29T00:00:00Z""#
        );
    }

    #[test]
    fn errors_say_the_servers_message() {
        assert_eq!(
            error_text(
                422,
                r#"{"error":[{"message":"bad class"},{"message":"and more"}]}"#
            ),
            "bad class; and more (HTTP 422)"
        );
        assert_eq!(
            error_text(
                401,
                r#"{"code":401,"message":"anonymous access not enabled"}"#
            ),
            "anonymous access not enabled (HTTP 401)"
        );
        assert_eq!(error_text(404, ""), "HTTP 404");
        assert_eq!(error_text(500, "boom"), "boom (HTTP 500)");
    }

    #[test]
    fn graphql_errors_are_placed_in_the_query() {
        let text = "{\n  Get {\n    A(x: 1) { y }\n  }\n}";
        let e = graphql_error(
            text,
            &J::parse(
                r#"{"message":"Unknown argument \"x\"","locations":[{"line":3,"column":7}]}"#,
            )
            .unwrap(),
            2,
        );
        let Error::Statement(se) = e else {
            panic!("{e:?}")
        };
        assert_eq!(se.line, Some(3));
        assert_eq!(se.offset, Some(text.find("x: 1").unwrap()));
        assert!(
            se.message.ends_with("\nHay un error más."),
            "{}",
            se.message
        );
    }

    #[test]
    fn a_server_without_graphql_says_what_to_write() {
        let m = explain(&error_text(
            422,
            r#"{"error":[{"message":"graphql api is disabled"}]}"#,
        ));
        assert!(m.contains("SEARCH {\"collection\""), "{m}");
        assert!(m.contains("AGGREGATE"), "{m}");
        assert!(m.ends_with("(graphql api is disabled (HTTP 422))"), "{m}");
    }

    #[test]
    fn a_search_that_isnt_one_is_placed_in_its_json() {
        let text = "GET /v1/meta\n\nSEARCH\n{\n  \"collection\": \"A\",\n  \"nearVectr\": {}\n}";
        let units = console::parse_located(text).unwrap();
        let console::Unit::Search(body) = &units[1].unit else {
            panic!("{units:?}")
        };
        let e = grpc_request::<grpc::proto::SearchRequest>(
            text,
            &units[1],
            body,
            grpc::json::SEARCH_REQUEST,
        )
        .unwrap_err();
        let Error::Statement(se) = e else {
            panic!("{e:?}")
        };
        assert!(
            se.message.contains("SearchRequest") && se.message.contains("nearVectr"),
            "{}",
            se.message
        );
        assert_eq!(se.line, Some(6));
        let at = se.offset.unwrap();
        // On the field's line, at the field.
        let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        assert!(
            text[line_start..at].contains("nearVectr"),
            "{:?}",
            &text[..at]
        );
    }

    #[test]
    fn a_collection_with_tenants_says_what_to_do() {
        let m = explain("explorer: list class: search: object search at index x: class Books has multi-tenancy enabled, but request was without tenant");
        assert!(m.starts_with("La colección «Books» tiene tenants"), "{m}");
        assert_eq!(explain("other"), "other");
    }

    #[test]
    fn batches_say_what_they_wrote_and_what_they_couldnt() {
        let mut out = QueryOutcome::default();
        batch_outcome(
            &J::parse(r#"[{"id":"1","result":{"status":"SUCCESS"}},{"id":"2","result":{}}]"#)
                .unwrap(),
            &mut out,
        )
        .unwrap();
        assert_eq!(affected(&out), Some(2));
        let mut out = QueryOutcome::default();
        let e = batch_outcome(
            &J::parse(r#"[{"id":"1","result":{}},{"id":"2","result":{"errors":{"error":[{"message":"invalid integer property 'n'"}]},"status":"FAILED"}}]"#).unwrap(),
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("1 de 2") && e.contains("invalid integer"), "{e}");
        assert_eq!(affected(&out), Some(1));
        let mut out = QueryOutcome::default();
        batch_outcome(
            &J::parse(r#"{"results":{"failed":0,"matches":3,"successful":3}}"#).unwrap(),
            &mut out,
        )
        .unwrap();
        assert_eq!(affected(&out), Some(3));
    }
}
