//! Qdrant, the vector database: its REST API, with the console syntax of
//! its own web UI (`POST /collections/<c>/points/query` and a JSON body),
//! parsed by the Elasticsearch crate's console as Solr does.
//!
//! There is no database level: the tree lists the collections and their
//! aliases. A point is a row: its id, its payload's fields and one column
//! per vector (see `rows`).

use dbine_driver::{
    kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject, DdlParts,
    DesignerSpec, Driver, DriverInfo, Error, Family, Field, FieldKind, Language, ObjectKindInfo,
    ObjectRef, QueryOutcome, Result, ResultColumn, RowChange, ScriptError, ScriptStatement,
    Session, TableSchema, TlsLevel, TlsSupport,
};
use dbine_driver_elasticsearch::console::{self, Command, Request};
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use dbine_driver_elasticsearch::steps::Step;
use rows::VectorSpec;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

mod backup;
mod browse;
mod collection;
mod config;
mod ddl;
mod delta;
mod deps;
mod edit;
mod functions;
mod health;
mod index_usage;
mod jobs;
mod monitor;
mod objects_page;
mod permissions;
mod processes;
mod profiler;
mod prom;
mod properties;
mod readonly;
mod rename;
mod rows;
mod schema;
mod settings;
mod sync;
mod transfer;
mod unsupported;
mod value_search;
mod vsearch;

/// An alias of a collection, in the tree.
pub const ALIAS: &str = "alias";

pub const DEFAULT_PORT: u16 = 6333;

/// Rows the sample of a collection reads to know its payload fields.
const SAMPLE: u32 = 100;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(Qdrant)]
}

struct Qdrant;

/// TLS as Qdrant's clients name it: `https` and `verify`, plus a CA file.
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
        id: "qdrant",
        name: "Qdrant",
        family: Family::Vector,
        language: Language::Json,
        dialect: "",
        default_port: DEFAULT_PORT,
        fields: vec![
            Field::host()
                .placeholder("localhost o https://xyz.cloud.qdrant.io")
                .help("Nombre del servidor o URL completa. Si la URL no trae puerto, se usa el del campo Puerto."),
            Field::port().default_value("6333"),
            Field::new("api_key", "Clave de API", FieldKind::Password)
                .secret()
                .help("La de Qdrant Cloud o la de la configuración del servidor (service.api_key). Vacía si el servidor no pide."),
        ]
        .into_iter()
        .chain(tls_fields())
        .chain([Field::read_only()])
        .collect(),
        databases_label: "",
        has_schemas: false,
        object_kinds: vec![
            ObjectKindInfo::new(kinds::COLLECTION, "Colecciones", true, true, true),
            ObjectKindInfo::new(ALIAS, "Alias", true, true, true),
        ],
    })
}

pub const QUERY_HELP: &str = "Sintaxis de consola de Qdrant: una petición por bloque, `MÉTODO /ruta` y un cuerpo JSON opcional; \
los bloques se separan con una línea en blanco.\n\
  GET /collections\n\
  GET /collections/<colección>\n\
  POST /collections/<colección>/points/scroll   + {\"limit\": 10, \"with_payload\": true, \"with_vector\": true}\n\
  POST /collections/<colección>/points/query    + {\"query\": [0.1, 0.2, …], \"using\": \"<vector>\", \"limit\": 5, \"with_payload\": true}\n\
  POST /collections/<colección>/points/count    + {\"exact\": true}\n\
  PUT /collections/<colección>/points?wait=true  + {\"points\": [{\"id\": 1, \"vector\": […], \"payload\": {…}}]}\n\
Cada punto es una fila: su id, el puntaje si la búsqueda lo da, los campos del payload y una columna por vector.";

fn auth(cfg: &ConnectionConfig) -> http::Auth<'_> {
    match cfg.option("api_key").filter(|k| !k.is_empty()) {
        // Qdrant takes an API key or a JWT as a bearer token.
        Some(key) => http::Auth::Token("Bearer", key),
        None => http::Auth::None,
    }
}

/// Qdrant's error text: `{"status": {"error": "…"}}`, else the body.
pub fn error_text(status: u16, body: &str) -> String {
    let parsed = J::parse(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|j| j.at(&["status", "error"]))
        .map(J::text)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| http::clip(body.trim(), 300));
    if message.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("{message} (HTTP {status})")
    }
}

#[dbine_driver::async_trait]
impl Driver for Qdrant {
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

    /// The resource quotas (see `properties`).
    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::alter_script(database, changes)
    }

    /// From the log of slow requests (see `profiler`).
    fn supports_profiler(&self) -> bool {
        true
    }

    /// Aliases and payload indexes (see `deps`).
    fn supports_dependencies(&self) -> bool {
        true
    }

    /// Snapshots of a collection or of the whole storage (see `backup`).
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action)
    }

    /// Payload indexes and each vector's index (see `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// Aliases only (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    /// `PUT /quotas`, and a warning for what only the configuration file
    /// sets (see `settings`).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(changes)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            vectors: true,
            // /telemetry, /metrics and the running optimizations (see `monitor`).
            monitor: true,
            // Optimizations, snapshots and shard transfers; only a transfer
            // can be aborted (see `processes`).
            processes: true,
            cancel_query: true,
            // Each collection's optimizer (see `jobs`).
            jobs: true,
            // The server's facts and its resource quotas (see `properties`).
            database_properties: true,
            // The telemetry's configuration and the quotas (see `settings`).
            server_settings: true,
            ..Capabilities::default()
        }
    }

    /// Vectors, sparse vectors, payload indexes and the collection's
    /// settings (see [`ddl`]).
    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer())
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        ddl::templates()
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        ddl::table_ddl(table, parts)
    }

    /// `PATCH` where Qdrant changes a collection in place, payload index
    /// requests, and a warning for what needs it made again (see [`sync`]).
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
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        edit::insert_script(target, &names, columns, rows)
    }

    /// `set_payload` and `update_vectors` by id (see [`edit`]).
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
        edit::delete_script(target, keys)
    }

    /// Batched upserts that wait (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Every mode, by point id (see [`transfer`]); Qdrant has no
    /// transactions, so a failed write keeps what it wrote.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::ALL.to_vec()
    }

    /// Hash buckets by point id, summed and filtered while scrolling (see
    /// [`delta`]).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    /// The grid's filters as the scroll's `filter` (see [`browse`]).
    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        browse::filtered_browse(browse, filters)
    }

    /// `order_by` on one payload key with a range index (see [`browse`]).
    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        browse::sorted_browse(query, sort)
    }

    /// Dense and sparse vectors through the Query API (see [`vsearch`]).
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
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let tls = http::tls_for(cfg, &tls_fields())?;
        let base = http::base_url(cfg, DEFAULT_PORT, &tls);
        let client = http::client(&tls, auth(cfg))?;
        let (status, body) = http::send(
            client
                .get(format!("{base}/"))
                .timeout(Duration::from_secs(20)),
        )
        .await
        .map_err(|e| tls.explain(e))?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        if status >= 400 {
            return Err(Error::Connect(error_text(status, &body)));
        }
        let root = J::parse(&body)
            .ok()
            .filter(|r| r.get("title").is_some_and(|t| t.text().contains("qdrant")));
        let Some(root) = root else {
            return Err(Error::Connect(format!(
                "El servidor no respondió como Qdrant: {}",
                http::clip(&body, 200)
            )));
        };
        let version = format!(
            "Qdrant {}",
            root.get("version").map(J::text).unwrap_or_default()
        );
        // The root answers without the key: a request that needs it says
        // whether it's right.
        let (status, body) = http::send(
            client
                .get(format!("{base}/collections"))
                .timeout(Duration::from_secs(20)),
        )
        .await
        .map_err(|e| tls.explain(e))?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(error_text(status, &body)));
        }
        Ok(Box::new(QdrantSession {
            tls_pin: tls.pin_seen(),
            client,
            base,
            credential: permissions::credential(cfg.option("api_key")),
            profiler: None,
            read_only: cfg.read_only,
            version,
            specs: Mutex::new(HashMap::new()),
        }))
    }
}

pub struct QdrantSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    pub(crate) client: reqwest::Client,
    pub(crate) base: String,
    /// What the key is (none, a key, a JWT), for permissions and health.
    credential: permissions::Credential,
    /// The profiler's last look at the slow-requests log, while it's on.
    profiler: Option<profiler::Watch>,
    read_only: bool,
    version: String,
    /// Each collection's vectors, read to mark the vector columns of its
    /// points; forgotten by any request that may change it.
    specs: Mutex<HashMap<String, Arc<Vec<VectorSpec>>>>,
}

impl QdrantSession {
    /// Sends a request; an answer of 400 and up is the server's error.
    pub(crate) async fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<J> {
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
            return Err(Error::Query(error_text(status, &text)));
        }
        Ok(J::parse(&text).unwrap_or(J::Str(text)))
    }

    /// The `result` of a `GET`.
    pub(crate) async fn get(&self, path: &str) -> Result<J> {
        let answer = self.call("GET", path, None).await?;
        Ok(answer.get("result").cloned().unwrap_or(answer))
    }

    async fn collection_info(&self, name: &str) -> Result<J> {
        self.get(&format!("/collections/{}", collection::seg(name)))
            .await
    }

    /// A collection's vectors, read once until a request may change them.
    async fn specs_of(&self, name: &str) -> Arc<Vec<VectorSpec>> {
        if let Some(s) = self
            .specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return s.clone();
        }
        let specs = Arc::new(
            self.collection_info(name)
                .await
                .map(|i| rows::vector_specs(&i))
                .unwrap_or_default(),
        );
        self.specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_string(), specs.clone());
        specs
    }

    fn forget_specs(&self) {
        self.specs.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// The collection an alias points at.
    async fn alias_target(&self, alias: &str) -> Result<Option<String>> {
        let list = self.get("/aliases").await?;
        Ok(list
            .get("aliases")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .find(|a| a.get("alias_name").and_then(J::as_str) == Some(alias))
            .and_then(|a| a.get("collection_name").map(J::text)))
    }

    /// The first points of a collection, payload only.
    async fn sample(&self, name: &str) -> Result<Vec<J>> {
        let body = format!(r#"{{"limit":{SAMPLE},"with_payload":true,"with_vector":false}}"#);
        let answer = self
            .call(
                "POST",
                &format!("/collections/{}/points/scroll", collection::seg(name)),
                Some(&body),
            )
            .await?;
        Ok(answer
            .at(&["result", "points"])
            .and_then(J::as_arr)
            .map(<[J]>::to_vec)
            .unwrap_or_default())
    }

    async fn run_request(
        &self,
        req: &Request,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if self.read_only && !readonly::allows(req) {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {} {}. Solo se permiten GET y las búsquedas, conteos y lecturas de puntos.",
                req.method,
                req.path_only()
            )));
        }
        let segments = req.segments();
        let named = (segments.first() == Some(&"collections"))
            .then(|| segments.get(1).copied())
            .flatten()
            .filter(|c| *c != "aliases");
        let reads = req.method.eq_ignore_ascii_case("GET") || readonly::allows(req);
        // The `vector` column's vector is named by the collection (see
        // `edit::resolve_default_vector`).
        let mut body = req.body.clone();
        if let (Some(c), Some(b)) = (named.filter(|_| !reads), req.body.as_deref()) {
            if b.contains("\"\"") {
                let specs = self.specs_of(c).await;
                body = edit::resolve_default_vector(&req.path, b, &specs).or(body);
            }
        }
        // A vector search of the `vector` column (see `vsearch`).
        if let (Some(c), Some(b)) = (named.filter(|_| reads), req.body.as_deref()) {
            if req.path.contains("/points/query")
                && (!b.contains("\"using\"") || b.contains("\"prefetch\""))
            {
                let specs = self.specs_of(c).await;
                body = vsearch::resolve_default_using(&req.path, b, &specs).or(body);
            }
        }
        if !reads {
            // It may create, change or drop a collection's vectors.
            self.forget_specs();
        }
        let answer = self
            .call(&req.method, &req.path, body.as_deref())
            .await
            .map_err(browse::explain)?;
        let specs = match named {
            Some(c) if reads => self.specs_of(c).await,
            _ => Arc::new(Vec::new()),
        };
        match answer.get("result") {
            Some(result) => rows::push_result(out, result, &specs, max_rows),
            // `/metrics`, `/healthz`: plain text, a row per line.
            None => match answer {
                J::Str(text) => {
                    out.begin_result(vec![dbine_driver::ResultColumn {
                        name: "line".into(),
                        type_name: "string".into(),
                        vector: None,
                    }]);
                    for line in text.lines() {
                        out.push_row(vec![serde_json::Value::String(line.to_string())], max_rows);
                    }
                }
                other => rows::push_result(out, &other, &specs, max_rows),
            },
        }
        Ok(())
    }
}

#[dbine_driver::async_trait]
impl Session for QdrantSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(readonly::changes(text))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    /// Qdrant has no level between the server and its collections.
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let collections = self.get("/collections").await?;
        let mut out: Vec<DbObject> = collections
            .get("collections")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|c| c.get("name").map(J::text))
            .map(|name| DbObject {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name,
                parent: None,
            })
            .collect();
        let aliases = self.get("/aliases").await?;
        out.extend(
            aliases
                .get("aliases")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(|a| a.get("alias_name").map(J::text))
                .map(|name| DbObject {
                    kind: ALIAS.into(),
                    schema: None,
                    name,
                    parent: None,
                }),
        );
        out.sort_by_key(|o| o.name.to_lowercase());
        Ok(out)
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        // An alias answers for its collection in every endpoint.
        let info = self.collection_info(&obj.name).await?;
        let sample = self.sample(&obj.name).await?;
        Ok(collection::columns(&info, &sample))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        if obj.kind == ALIAS {
            return Ok(self
                .alias_target(&obj.name)
                .await?
                .map(|c| collection::alias_definition(&obj.name, &c)));
        }
        let info = self.collection_info(&obj.name).await?;
        Ok(Some(collection::definition(&obj.name, &info)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        format!(
            "POST /collections/{}/points/scroll\n{{\n  \"limit\": {limit},\n  \"with_payload\": true,\n  \"with_vector\": true\n}}",
            collection::seg(&obj.name)
        )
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
                    "Qdrant no tiene SQL: escribí una petición de su API, por ejemplo POST /collections/<colección>/points/query con un cuerpo JSON."
                        .into(),
                )),
            };
            step.end(out, r)?;
        }
        Ok(())
    }

    /// Every collection with its vectors, vector and payload indexes and
    /// settings (see [`schema`]).
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        schema::database_schema(self).await
    }

    /// Each collection's `points_count`.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        schema::row_estimates(self).await
    }

    /// Scrolled by `next_page_offset`, typed cells (see [`transfer`]).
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

    /// Qdrant has no cheap smallest and largest id: the sync groups by hash.
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        let _ = (table, column);
        Err(Error::Unsupported(
            "Qdrant no da el menor ni el mayor id de una colección sin leer todos sus puntos"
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

    /// A folder reads only its own list (see `objects_page`).
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(query).await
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

    /// Qdrant's own findings and the collections' (see `health`); the
    /// server has one database.
    async fn health_checks(
        &mut self,
        _database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health().await
    }

    /// A collection's aliases, a field's payload index (see `deps`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_depends(target).await
    }

    /// An alias's collection.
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

    /// A collection's optimizer.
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
        jobs::references(job_id)
    }

    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        self.job_list().await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        self.optimizer_detail(id).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        self.optimizer_runs(id, limit).await
    }

    async fn run_job(&mut self, id: &str) -> Result<()> {
        self.optimizer_run(id).await
    }

    async fn stop_job(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::STOP_JOB)
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.optimizer_enable(id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        self.optimizer_script(id).await
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.server_properties(database).await
    }

    /// The server's only: Qdrant has no databases (see `settings`).
    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        self.settings().await
    }

    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.alter_server(database, changes).await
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

    /// Every snapshot; the server has one database.
    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        self.snapshot_list().await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        self.index_report(table).await
    }

    /// The key's access (see `permissions`); Qdrant has no databases.
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        self.key_permissions().await
    }

    /// The keys of the query JSON (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog(Some(&self.version)))
    }

    // What the API doesn't offer (see `unsupported`).

    async fn create_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn drop_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::DROP_DATABASE)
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

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        unsupported::err(unsupported::USERS)
    }

    async fn grants(&mut self, _principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        unsupported::err(unsupported::USERS)
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        unsupported::err(unsupported::USERS)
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
