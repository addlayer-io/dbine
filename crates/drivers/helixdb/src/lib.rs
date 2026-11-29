//! HelixDB, the graph-vector database: its v2 HTTP API.
//!
//! The console takes HelixDB's three languages in one script (see
//! `console`): Cypher statements (`POST /v2/cypher`), SQL statements
//! (`POST /v2/sql`) and native queries, the v2 operation tree
//! (`POST /v2/query`), the only one with vector search and index
//! management. The tree lists the node labels and the edge labels; a node
//! or an edge is a row (see `rows`).

use api::Api;
use catalog::{Index, VectorSpec};
use console::Unit;
use dbine_driver::{
    ColumnInfo, ConnectionConfig, DbObject, Driver, DriverInfo, Error, Family, Field, FieldKind,
    Language, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ScriptError, ScriptStatement,
    Session, TlsLevel, TlsSupport,
};
use dbine_driver_elasticsearch::console::Request;
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use dbine_driver_elasticsearch::steps::Step;
use native::Entity;
use rows::Specs;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

mod api;
mod browse;
mod catalog;
mod console;
mod ddl;
mod delta;
mod edit;
mod native;
mod readonly;
mod rows;
mod schema;
mod sync;
mod transfer;
mod unsupported;
mod value;

/// Node labels, in the tree.
pub const LABEL: &str = "label";
/// Edge labels, in the tree.
pub const EDGE: &str = "edge";

pub const DEFAULT_PORT: u16 = 6969;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(HelixDb)]
}

struct HelixDb;

/// TLS as the vector engines name it: `https` and `verify`, plus a CA file.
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
        .help("Una URL escrita en el servidor usa su propio esquema (http:// o https://). Un servidor local de HelixDB atiende en http."),
        Field::tls_skip_verify("verify", "verify", true, ["true", "false", "true", "false"]),
        Field::tls_cacert(),
    ]
}

fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| {
        let mut nodes = ObjectKindInfo::new(LABEL, "Nodos", true, true, true);
        nodes.generated_definition = true;
        let mut edges = ObjectKindInfo::new(EDGE, "Aristas", true, true, true);
        edges.generated_definition = true;
        DriverInfo {
            tls: TlsSupport::Configurable,
            tls_port: None,
            id: "helixdb",
            name: "HelixDB",
            family: Family::Graph,
            language: Language::Cypher,
            dialect: "helixdb",
            default_port: DEFAULT_PORT,
            fields: vec![
                Field::host()
                    .placeholder("localhost o https://<gateway de Helix Cloud>")
                    .help("Nombre del servidor o URL completa. Si la URL no trae puerto, se usa el del campo Puerto."),
                Field::port().default_value("6969"),
                Field::new("api_key", "Clave de API", FieldKind::Password)
                    .secret()
                    .help("La clave del clúster de Helix Cloud. Vacía para un servidor local, que no pide autenticación."),
                Field::new("database_id", "ID de la base", FieldKind::Text).help(
                    "El ID de la base en Helix Cloud, para un gateway compartido (X-Helix-Database-Id). Vacío para un servidor local o el gateway propio de un clúster.",
                ),
            ]
            .into_iter()
            .chain(tls_fields())
            .chain([Field::read_only()])
            .collect(),
            databases_label: "",
            has_schemas: false,
            object_kinds: vec![nodes, edges],
        }
    })
}

pub const QUERY_HELP: &str = "Consola de HelixDB: Cypher, SQL, consultas nativas y peticiones HTTP, una tras otra.\n\
  MATCH (d:Doc)-[:CITA]->(e:Doc) RETURN d, e LIMIT 25;   Cypher (POST /v2/cypher), hasta el «;» o una línea en blanco\n\
  SELECT title FROM Doc WHERE year > 2020;   SQL, que HelixDB traduce a Cypher (POST /v2/sql)\n\
  {\"request_type\": \"read\", \"query\": {\"read\": {\"entries\": […], \"returns\": [\"hits\"]}}}   un objeto JSON solo es una consulta nativa (POST /v2/query)\n\
  POST /v2/query   + un cuerpo JSON: la consulta nativa, la única con búsqueda vectorial (vector_search_nodes) e índices (create_index)\n\
  GET /v2/diagnostics · GET /healthz · POST /v2/cypher/explain + {\"query\": \"…\"}\n\
Cada nodo o arista es una fila: $id, $from y $to en las aristas, $distance en una búsqueda, sus propiedades y los vectores al final.";

fn auth(cfg: &ConnectionConfig) -> http::Auth<'_> {
    match cfg.option("api_key").filter(|k| !k.is_empty()) {
        Some(key) => http::Auth::Token("Bearer", key),
        None => http::Auth::None,
    }
}

#[dbine_driver::async_trait]
impl Driver for HelixDb {
    fn info(&self) -> &DriverInfo {
        info()
    }

    fn query_help(&self) -> &'static str {
        QUERY_HELP
    }

    /// One unit per statement, native query or request, numbered as
    /// `execute` numbers them.
    fn split_script(&self, text: &str) -> Vec<ScriptStatement> {
        console::split(text)
    }

    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        browse::filtered_browse(browse, filters)
    }

    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        browse::sorted_browse(query, sort)
    }

    /// `add_n` / `add_e`, HelixDB numbering the new elements (see `edit`).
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

    /// `set_property` and `remove_property` by `$id`.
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

    /// `drop` by `$id`: a node takes its edges along.
    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        edit::delete_script(target, keys)
    }

    /// A label's indexes: vector (HNSW with HelixDB's fixed settings),
    /// equality, range and text (see `ddl`).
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

    /// Indexes created, dropped, and dropped and made again when their
    /// settings change (see `sync`).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    /// Batched adds, each request one transaction (see `transfer`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Every mode, by `$id` or by key properties (see `transfer`).
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::ALL.to_vec()
    }

    /// Hash buckets of a key of properties, summed while paging (see
    /// `delta`).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    fn capabilities(&self) -> dbine_driver::Capabilities {
        dbine_driver::Capabilities {
            vectors: true,
            // An edge label that always joins the same two labels: `$from`
            // and `$to` point at their `$id` (see `schema::table_schema`).
            foreign_keys: true,
            ..dbine_driver::Capabilities::default()
        }
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let tls = http::tls_for(cfg, &tls_fields())?;
        let base = http::base_url(cfg, DEFAULT_PORT, &tls);
        let client = http::client(&tls, auth(cfg))?;
        let database = cfg
            .option("database_id")
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string);
        let api = Api {
            client,
            base,
            database,
        };
        let timeout = Duration::from_secs(20);
        // Readiness: local servers and Helix Cloud gateways both serve it.
        let (status, body) = tokio::time::timeout(timeout, api.send("GET", "/readyz", None))
            .await
            .map_err(|_| Error::Connect("HelixDB no respondió en 20 segundos.".into()))?
            .map_err(|e| tls.explain(e))?;
        match status {
            200 => {}
            401 | 403 => return Err(Error::AuthFailed(api::error_text(status, &body))),
            503 => {
                return Err(Error::Connect(format!(
                    "HelixDB todavía no está listo para recibir consultas: {}",
                    api::error_text(status, &body)
                )))
            }
            _ => {
                return Err(Error::Connect(format!(
                    "El servidor no respondió como HelixDB: {}",
                    api::error_text(status, &body)
                )))
            }
        }
        // A local server reports its state; a Helix Cloud gateway doesn't
        // serve /healthz.
        let (hs, hbody) = api
            .send("GET", "/healthz", None)
            .await
            .map_err(|e| tls.explain(e))?;
        let health = (hs < 400).then(|| J::parse(&hbody).ok()).flatten();
        let mode = health.as_ref().and_then(|h| h.get("mode")).map(J::text);
        let version = match mode.as_deref() {
            Some(m) => format!("HelixDB (API v2, {m})"),
            None => "Helix Cloud (API v2)".to_string(),
        };
        // The key: a read that touches nothing.
        let probe = native::request(
            false,
            "dbine_connect",
            vec![(
                "n",
                native::obj([(
                    "count",
                    native::obj([("input", native::by_ids(Entity::Node, &[]))]),
                )]),
            )],
        );
        let (status, body) = api
            .send("POST", "/v2/query", Some(&probe.compact()))
            .await
            .map_err(|e| tls.explain(e))?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(api::error_text(status, &body)));
        }
        if status >= 400 {
            return Err(Error::Connect(api::error_text(status, &body)));
        }
        // Cypher and SQL: images from v0.0.13 on.
        let (cs, _) = api
            .send(
                "POST",
                "/v2/cypher/explain",
                Some(r#"{"query":"RETURN 1"}"#),
            )
            .await
            .map_err(|e| tls.explain(e))?;
        Ok(Box::new(HelixSession {
            tls_pin: tls.pin_seen(),
            api,
            read_only: cfg.read_only,
            version,
            local: mode.is_some(),
            cypher: cs < 400,
            indexes: Mutex::new(HashMap::new()),
            vectors: Mutex::new(HashMap::new()),
        }))
    }
}

/// A label: nodes' or edges'.
type LabelKey = (Entity, String);
/// A label's property.
type PropertyKey = (Entity, String, String);

pub struct HelixSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    pub(crate) api: Api,
    read_only: bool,
    version: String,
    /// A local server (it serves /healthz and /v2/diagnostics), not a Helix
    /// Cloud gateway.
    #[allow(dead_code)]
    local: bool,
    /// The server takes Cypher and SQL.
    cypher: bool,
    /// Each label's indexes, found by probing; forgotten by any native
    /// write (it may create or drop one).
    indexes: Mutex<HashMap<LabelKey, Arc<Vec<Index>>>>,
    /// Whether a property has a vector index, and its dimension.
    vectors: Mutex<HashMap<PropertyKey, Option<VectorSpec>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl HelixSession {
    /// The vector specs of these properties, probing the ones not known yet.
    pub(crate) async fn specs_for(&self, candidates: Vec<(Entity, String, String)>) -> Specs {
        let unknown: Vec<(Entity, String, String)> = {
            let known = lock(&self.vectors);
            candidates
                .iter()
                .filter(|c| !known.contains_key(*c))
                .cloned()
                .collect()
        };
        for (entity, label, property) in unknown {
            let found = schema::probe_vector(&self.api, entity, &label, &property)
                .await
                .ok()
                .flatten();
            let spec = match found {
                Some(catalog::IndexKind::Vector { dims, metric, .. }) => Some(VectorSpec {
                    property: property.clone(),
                    dims,
                    metric,
                }),
                _ => None,
            };
            lock(&self.vectors).insert((entity, label, property), spec);
        }
        let known = lock(&self.vectors);
        let mut specs = Specs::new();
        for c in candidates {
            if let Some(Some(spec)) = known.get(&c) {
                specs
                    .entry((c.0, c.1.clone()))
                    .or_default()
                    .push(spec.clone());
            }
        }
        specs
    }

    /// A label's sample and indexes (the indexes cached until a native
    /// write).
    pub(crate) async fn shape(
        &self,
        entity: Entity,
        label: &str,
    ) -> Result<(Vec<J>, Arc<Vec<Index>>)> {
        let sample = schema::sample(&self.api, entity, label, schema::SAMPLE).await?;
        let key = (entity, label.to_string());
        if let Some(i) = lock(&self.indexes).get(&key) {
            return Ok((sample, i.clone()));
        }
        let found =
            Arc::new(schema::indexes(&self.api, entity, label, &sample, self.cypher).await?);
        {
            let mut vectors = lock(&self.vectors);
            for i in found.iter() {
                if let catalog::IndexKind::Vector { dims, metric, .. } = &i.kind {
                    vectors.insert(
                        (entity, label.to_string(), i.property.clone()),
                        Some(VectorSpec {
                            property: i.property.clone(),
                            dims: *dims,
                            metric: *metric,
                        }),
                    );
                }
            }
        }
        lock(&self.indexes).insert(key, found.clone());
        Ok((sample, found))
    }

    /// A label as a table (see `schema::table_schema`).
    pub(crate) async fn table_schema(
        &self,
        entity: Entity,
        label: &str,
    ) -> Result<dbine_driver::TableSchema> {
        let (sample, indexes) = self.shape(entity, label).await?;
        let ends = match entity {
            Entity::Edge => Some(schema::edge_ends(&self.api, label).await?),
            Entity::Node => None,
        };
        Ok(schema::table_schema(
            entity,
            label,
            &sample,
            &indexes,
            ends.as_ref(),
        ))
    }

    pub(crate) fn read_only(&self) -> bool {
        self.read_only
    }

    /// Forget what a write may have changed: the indexes.
    pub(crate) fn forget(&self) {
        lock(&self.indexes).clear();
        lock(&self.vectors).clear();
    }

    /// Refuse what a read-only connection can't run: the verdict, and for
    /// a Cypher or SQL statement its explain.
    async fn guard(&self, verdict: readonly::Verdict, what: &str) -> Result<()> {
        if !self.read_only {
            return Ok(());
        }
        match verdict {
            readonly::Verdict::Read => Ok(()),
            readonly::Verdict::Refused => Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {what}. Solo corren las consultas nativas de lectura (request_type read), las sentencias que HelixDB planifica como lectura, los explain y los GET de estado."
            ))),
            readonly::Verdict::Explain(path, body) => {
                let plan = self.api.call("POST", path, Some(&body)).await?;
                if readonly::reads(&plan) {
                    Ok(())
                } else {
                    Err(Error::Query(format!(
                        "Conexión de solo lectura: HelixDB planifica {what} como una escritura, y no se ejecutó."
                    )))
                }
            }
        }
    }

    async fn run_request(
        &self,
        req: &Request,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let what = format!("{} {}", req.method, req.path_only());
        self.guard(readonly::request(req), &what).await?;
        let path = req.path_only().to_string();
        let body = req.body.as_deref();
        let parsed = body.and_then(|b| J::parse(b).ok());
        let native_write = path == "/v2/query"
            && parsed
                .as_ref()
                .is_some_and(|b| b.get("request_type").and_then(J::as_str) != Some("read"));
        let (status, text) = self.api.send(&req.method, &req.path, body).await?;
        if native_write {
            self.forget();
        }
        if status >= 400 {
            // A Cypher error's place is in the JSON string, not the script.
            return Err(match api::error_of(status, &text) {
                Error::Statement(mut se) => {
                    se.offset = None;
                    Error::Statement(se)
                }
                e => e,
            });
        }
        if text.trim().is_empty() {
            out.info(format!("HelixDB respondió {status} sin contenido."));
            return Ok(());
        }
        let answer = J::parse(&text).unwrap_or(J::Str(text));
        match path.as_str() {
            "/v2/query" => {
                let specs = self
                    .specs_for(rows::native_candidates(&answer, parsed.as_ref()))
                    .await;
                rows::push_native(out, &answer, parsed.as_ref(), &specs, max_rows);
            }
            "/v2/cypher" | "/v2/sql" => {
                let specs = self.specs_for(rows::cypher_candidates(&answer)).await;
                rows::push_cypher(out, &answer, &specs, max_rows);
            }
            _ => rows::push_plain(out, &answer, max_rows),
        }
        Ok(())
    }

    /// A Cypher (`sql`: false) or SQL statement.
    async fn run_statement(
        &self,
        text: &str,
        sql: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if !self.cypher {
            return Err(Error::Query(
                "Este servidor de HelixDB no tiene Cypher ni SQL (llegaron con la imagen v0.0.13): escribí una consulta nativa, POST /v2/query y su cuerpo JSON."
                    .into(),
            ));
        }
        self.guard(readonly::statement(text, sql), "la sentencia")
            .await?;
        let path = if sql { "/v2/sql" } else { "/v2/cypher" };
        let body = J::Obj(vec![("query".into(), J::Str(text.to_string()))]).compact();
        let (status, answer) = self.api.send("POST", path, Some(&body)).await?;
        if status >= 400 {
            return Err(place(api::error_of(status, &answer), text));
        }
        let answer = J::parse(&answer).unwrap_or(J::Null);
        let specs = self.specs_for(rows::cypher_candidates(&answer)).await;
        rows::push_cypher(out, &answer, &specs, max_rows);
        Ok(())
    }
}

/// A statement error's line, from its byte offset in the statement.
fn place(e: Error, text: &str) -> Error {
    match e {
        Error::Statement(mut se) => {
            if let Some(offset) = se.offset {
                let offset = offset.min(text.len());
                se.line = Some(dbine_driver_elasticsearch::steps::line_at(text, offset));
            }
            Error::Statement(se)
        }
        other => other,
    }
}

#[dbine_driver::async_trait]
impl Session for HelixSession {
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    /// HelixDB has one graph per server (or per Helix Cloud database).
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

    /// Every node label and edge label: one read grouping by `$label`.
    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        Ok(schema::label_counts(&self.api)
            .await?
            .into_iter()
            .map(|(entity, name, _)| DbObject {
                kind: entity.kind().into(),
                schema: None,
                name,
                parent: None,
            })
            .collect())
    }

    /// A folder reads only its own labels (nodes' or edges'): one group
    /// by `$label`, cut in the tree's order.
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        let wants = |kind: &str| {
            query.kind.as_deref().is_none_or(|k| k == kind)
                && !query.not_kinds.iter().any(|k| k == kind)
        };
        let entities: Vec<Entity> = [Entity::Node, Entity::Edge]
            .into_iter()
            .filter(|e| wants(e.kind()))
            .collect();
        let all: Vec<DbObject> = schema::labels_of(&self.api, &entities)
            .await?
            .into_iter()
            .map(|(entity, name, _)| DbObject {
                kind: entity.kind().into(),
                schema: None,
                name,
                parent: None,
            })
            .collect();
        Ok(dbine_driver::objects::page_of(&all, query))
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let entity = Entity::of_kind(&obj.kind);
        let (sample, indexes) = self.shape(entity, &obj.name).await?;
        Ok(schema::columns(entity, &sample, &indexes))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let entity = Entity::of_kind(&obj.kind);
        let count = schema::count(&self.api, entity, &obj.name).await?;
        let (sample, indexes) = self.shape(entity, &obj.name).await?;
        Ok(Some(schema::definition(
            entity, &obj.name, count, &sample, &indexes,
        )))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        browse::browse_query(obj, limit)
    }

    /// Every label as a table: its sample's properties, its vectors, the
    /// indexes the server answers for, and an edge label's ends (see
    /// `schema`).
    async fn database_schema(&mut self) -> Result<Vec<dbine_driver::TableSchema>> {
        let mut out = Vec::new();
        for (entity, label, _) in schema::label_counts(&self.api).await? {
            out.push(self.table_schema(entity, &label).await?);
        }
        Ok(out)
    }

    /// Each label's count, from one read grouping by `$label`.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        Ok(schema::label_counts(&self.api)
            .await?
            .into_iter()
            .map(|(entity, name, rows)| dbine_driver::stats::RowEstimate {
                object: ObjectRef {
                    kind: entity.kind().into(),
                    schema: None,
                    name,
                },
                rows,
            })
            .collect())
    }

    /// Paged by `$id`, typed cells (see `transfer`).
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

    /// The sync groups by a hash of the key instead.
    async fn key_range(
        &mut self,
        _table: &ObjectRef,
        _column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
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

    async fn create_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn drop_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::DROP_DATABASE)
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
            if text.trim().is_empty() {
                return Err(Error::Query(
                    "No hay ninguna sentencia ni petición para ejecutar.".into(),
                ));
            }
            // Only comments: a label's script without indexes to create.
            out.info("El script solo tiene comentarios: no hay nada que ejecutar.");
            return Ok(());
        }
        let own = out.current_statement.is_none();
        for (i, u) in units.iter().enumerate() {
            let step = Step::start(out, own, i, u.offset, u.line);
            let r = match &u.unit {
                Unit::Rest(req) => self.run_request(req, max_rows, out).await,
                Unit::Cypher(s) => self.run_statement(s, false, max_rows, out).await,
                Unit::Sql(s) => self.run_statement(s, true, max_rows, out).await,
            };
            step.end(out, r)?;
        }
        Ok(())
    }
}
