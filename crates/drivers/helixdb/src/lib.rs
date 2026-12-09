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
mod deps;
mod edit;
mod functions;
mod index_usage;
mod native;
mod ops;
mod plan;
mod readonly;
mod rows;
mod schema;
mod settings;
mod sync;
mod transfer;
mod unsupported;
mod value;
mod vsearch;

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

    /// A native read of the vector index's hits, prefiltered by the grid's
    /// filters (see [`vsearch`]).
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(vsearch::spec())
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        vsearch::script(target, req)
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

    /// Cypher and SQL statements, planned by the server (see `plan`).
    fn supports_explain(&self) -> bool {
        true
    }

    /// Edge labels use the node labels at their ends; a property is used
    /// by its indexes (see `deps`).
    fn supports_dependencies(&self) -> bool {
        true
    }

    /// A label's indexes as the server answers for them, and the
    /// diagnostics' indexes recent queries miss (see `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// Charts group the loaded rows: a query can't be wrapped.
    fn aggregate_query(
        &self,
        _query: &str,
        _spec: &dbine_driver::aggregate::AggregateSpec,
    ) -> Result<String> {
        unsupported::err(unsupported::AGGREGATE)
    }

    fn index_toggle_script(
        &self,
        _table: &ObjectRef,
        _index: &dbine_driver::IndexUsage,
        _enable: bool,
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::INDEX_TOGGLE)
    }

    fn rename_script(
        &self,
        _req: &dbine_driver::RenameRequest,
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::RENAME)
    }

    fn rename_database_script(
        &self,
        _database: &str,
        _new_name: &str,
        _objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    fn map_login_script(&self, _login: &str, _user: &str, _schema: Option<&str>) -> Result<String> {
        unsupported::err(unsupported::USERS)
    }

    fn security_script(&self, _action: &dbine_driver::security::SecurityAction) -> Result<String> {
        unsupported::err(unsupported::USERS)
    }

    fn create_database_script(
        &self,
        _name: &str,
        _options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    fn alter_database_script(
        &self,
        _database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        unsupported::err(unsupported::ALTER_DATABASE)
    }

    fn create_schema_script(
        &self,
        _db: Option<&str>,
        _name: &str,
        _owner: Option<&str>,
    ) -> Result<String> {
        unsupported::err(unsupported::SCHEMAS)
    }

    fn schema_owner_script(
        &self,
        _db: Option<&str>,
        _name: &str,
        _owner: &str,
    ) -> Result<Option<String>> {
        unsupported::err(unsupported::SCHEMAS)
    }

    fn schema_grant_script(
        &self,
        _db: Option<&str>,
        _name: &str,
        _privileges: &[String],
        _to: &str,
        _grantable: bool,
    ) -> Result<String> {
        unsupported::err(unsupported::SCHEMAS)
    }

    fn drop_schema_script(&self, _db: Option<&str>, _name: &str, _cascade: bool) -> Result<String> {
        unsupported::err(unsupported::SCHEMAS)
    }

    fn backup_script(&self, _action: &dbine_driver::BackupAction) -> Result<String> {
        unsupported::err(unsupported::BACKUPS)
    }

    fn settings_script(
        &self,
        _changes: &dbine_driver::settings::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::ALTER_DATABASE)
    }

    fn capabilities(&self) -> dbine_driver::Capabilities {
        dbine_driver::Capabilities {
            vectors: true,
            // /healthz, /v2/diagnostics and the label counts (see `ops`).
            monitor: true,
            // The server's facts, read-only (see `ops`).
            database_properties: true,
            // What /healthz and /v2/diagnostics tell of its setup (see
            // `settings`); no script: it's configured at startup.
            server_settings: true,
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

    /// `/healthz` and `/v2/diagnostics`; both `None` on a Helix Cloud
    /// gateway, which serves neither.
    pub(crate) async fn server_state(&self) -> (Option<J>, Option<J>) {
        if !self.local {
            return (None, None);
        }
        let get = |path: &'static str| async move {
            match self.api.send("GET", path, None).await {
                Ok((status, text)) if status < 400 => J::parse(&text).ok(),
                _ => None,
            }
        };
        (get("/healthz").await, get("/v2/diagnostics").await)
    }

    /// One Cypher or SQL statement with its values apart.
    async fn run_bound(
        &self,
        statement: &dbine_driver::BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let plain = statement.render(|i| format!("$p{}", i + 1));
        let units = console::parse_located(&plain).map_err(|e| Error::Unsupported(e.message))?;
        let [one] = units.as_slice() else {
            return unsupported::err(unsupported::BOUND_REQUEST);
        };
        let sql = match &one.unit {
            Unit::Cypher(_) => false,
            Unit::Sql(_) => true,
            Unit::Rest(_) => return unsupported::err(unsupported::BOUND_REQUEST),
        };
        if !self.cypher {
            return unsupported::err(unsupported::NO_CYPHER);
        }
        let params: Vec<(String, J)> = statement
            .values
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("p{}", i + 1), param_json(v)))
            .collect();
        let text = match &one.unit {
            Unit::Cypher(t) | Unit::Sql(t) => t.clone(),
            Unit::Rest(_) => unreachable!("refused above"),
        };
        let body = J::Obj(vec![
            ("query".into(), J::Str(text.clone())),
            ("parameters".into(), J::Obj(params.clone())),
        ]);
        self.guard(
            if self.read_only {
                readonly::Verdict::Explain(
                    if sql {
                        "/v2/sql/explain"
                    } else {
                        "/v2/cypher/explain"
                    },
                    body.compact(),
                )
            } else {
                readonly::Verdict::Read
            },
            None,
        )
        .await?;
        let path = if sql { "/v2/sql" } else { "/v2/cypher" };
        let (status, answer) = self.api.send("POST", path, Some(&body.compact())).await?;
        if status >= 400 {
            return Err(place(api::error_of(status, &answer), &text));
        }
        let answer = J::parse(&answer).unwrap_or(J::Null);
        let specs = self.specs_for(rows::cypher_candidates(&answer)).await;
        rows::push_cypher(out, &answer, &specs, max_rows);
        Ok(())
    }

    /// A read the server enforces (see `Session::run_read_only`).
    async fn enforced_read(
        &self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let units = console::parse_located(statement).map_err(|e| Error::Query(e.message))?;
        let [one] = units.as_slice() else {
            return Err(Error::Query(
                "Una lectura que el servidor asegura es una sola consulta.".into(),
            ));
        };
        match &one.unit {
            Unit::Rest(req) => match readonly::request(req) {
                // A native read goes as one the server enforces, whatever else its text holds.
                readonly::Verdict::Read if req.path_only().starts_with("/v2/query") => {
                    match readonly::enforced(req) {
                        Some(read) => self.run_request(&read, max_rows, out).await,
                        None => unsupported::err(unsupported::READ_ONLY_QUERY_STRING),
                    }
                }
                readonly::Verdict::Read => self.run_request(req, max_rows, out).await,
                readonly::Verdict::Explain(..) => {
                    unsupported::err(unsupported::READ_ONLY_STATEMENT)
                }
                readonly::Verdict::Refused => Err(Error::Query(format!(
                    "HelixDB no corre {} {} como una lectura: escribe o no es una consulta.",
                    req.method,
                    req.path_only()
                ))),
            },
            Unit::Cypher(_) | Unit::Sql(_) => unsupported::err(unsupported::READ_ONLY_STATEMENT),
        }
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
    /// a Cypher or SQL statement its explain. `request` names the native
    /// request (`POST /v2/query`); `None` is a Cypher or SQL statement.
    pub(crate) async fn guard(
        &self,
        verdict: readonly::Verdict,
        request: Option<&str>,
    ) -> Result<()> {
        if !self.read_only {
            return Ok(());
        }
        match verdict {
            readonly::Verdict::Read => Ok(()),
            readonly::Verdict::Refused => Err(Error::Query(match request {
                Some(req) => format!(
                    "Conexión de solo lectura: se bloqueó {req}. Solo corren las consultas nativas de lectura (request_type read), las sentencias que HelixDB planifica como lectura, los explain y los GET de estado."
                ),
                None => "Conexión de solo lectura: se bloqueó la sentencia. Solo corren las consultas nativas de lectura (request_type read), las sentencias que HelixDB planifica como lectura, los explain y los GET de estado.".to_string(),
            })),
            readonly::Verdict::Explain(path, body) => {
                let plan = self.api.call("POST", path, Some(&body)).await?;
                if readonly::reads(&plan) {
                    Ok(())
                } else {
                    Err(Error::Query(match request {
                        Some(req) => format!(
                            "Conexión de solo lectura: HelixDB planifica {req} como una escritura, y no se ejecutó."
                        ),
                        None => "Conexión de solo lectura: HelixDB planifica la sentencia como una escritura, y no se ejecutó.".to_string(),
                    }))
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
        self.run_request_timed(req, max_rows, out).await.map(|_| ())
    }

    /// [`Self::run_request`], with the server's time for it.
    pub(crate) async fn run_request_timed(
        &self,
        req: &Request,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<Option<f64>> {
        let what = format!("{} {}", req.method, req.path_only());
        self.guard(readonly::request(req), Some(&what)).await?;
        let path = req.path_only().to_string();
        let body = req.body.as_deref();
        let parsed = body.and_then(|b| J::parse(b).ok());
        let native_write = path == "/v2/query"
            && parsed
                .as_ref()
                .is_some_and(|b| b.get("request_type").and_then(J::as_str) != Some("read"));
        let (status, text, timing) = self.api.send_timed(&req.method, &req.path, body).await?;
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
            return Ok(timing);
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
        Ok(timing)
    }

    /// A Cypher (`sql`: false) or SQL statement.
    async fn run_statement(
        &self,
        text: &str,
        sql: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.run_statement_timed(text, sql, max_rows, out)
            .await
            .map(|_| ())
    }

    /// [`Self::run_statement`], with the server's time for it.
    pub(crate) async fn run_statement_timed(
        &self,
        text: &str,
        sql: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<Option<f64>> {
        if !self.cypher {
            return Err(Error::Query(
                "Este servidor de HelixDB no tiene Cypher ni SQL (llegaron con la imagen v0.0.13): escribí una consulta nativa, POST /v2/query y su cuerpo JSON."
                    .into(),
            ));
        }
        self.guard(readonly::statement(text, sql), None).await?;
        let path = if sql { "/v2/sql" } else { "/v2/cypher" };
        let body = J::Obj(vec![("query".into(), J::Str(text.to_string()))]).compact();
        let (status, answer, timing) = self.api.send_timed("POST", path, Some(&body)).await?;
        if status >= 400 {
            return Err(place(api::error_of(status, &answer), text));
        }
        let answer = J::parse(&answer).unwrap_or(J::Null);
        let specs = self.specs_for(rows::cypher_candidates(&answer)).await;
        rows::push_cypher(out, &answer, &specs, max_rows);
        Ok(timing)
    }
}

/// A notebook parameter's value as HelixDB takes it in `parameters`.
fn param_json(v: &dbine_driver::ParamValue) -> J {
    use dbine_driver::ParamValue as P;
    match v {
        P::Null => J::Null,
        P::Bool(b) => J::Bool(*b),
        P::Number(n) => n
            .parse::<i64>()
            .map(|i| J::Num(i.into()))
            .ok()
            .or_else(|| {
                n.parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(J::Num)
            })
            .unwrap_or_else(|| J::Str(n.clone())),
        P::Text(t) | P::Date(t) | P::DateTime(t) => J::Str(t.clone()),
    }
}

/// A statement error's line, from its byte offset in the statement.
pub(crate) fn place(e: Error, text: &str) -> Error {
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
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(readonly::changes(text))
    }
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

    /// A label no element has and no index names doesn't exist: no
    /// columns.
    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let entity = Entity::of_kind(&obj.kind);
        let (sample, indexes) = self.shape(entity, &obj.name).await?;
        if sample.is_empty() && indexes.is_empty() {
            return Ok(Vec::new());
        }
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

    /// The cell editor's foreign-key list: an edge's end label, by `$id`
    /// ([`browse::lookup_query`]).
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<dbine_driver::LookupRow>> {
        use dbine_driver::lookup::{rows_by_name, LOOKUP_MAX};
        if key_columns.is_empty() {
            return Err(Error::Query(
                "la búsqueda de filas necesita las columnas de la clave".into(),
            ));
        }
        let q = browse::lookup_query(table, key_columns, label_column, search, limit)?;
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

    async fn create_database_with(
        &mut self,
        _name: &str,
        _options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if on {
            return Ok(());
        }
        unsupported::err(unsupported::TRANSACTIONS)
    }

    async fn commit(&mut self) -> Result<()> {
        unsupported::err(unsupported::TRANSACTIONS)
    }

    async fn rollback(&mut self) -> Result<()> {
        unsupported::err(unsupported::TRANSACTIONS)
    }

    /// One Cypher or SQL statement with its values apart (`$p1`, `$p2`…).
    async fn execute_bound(
        &mut self,
        statement: &dbine_driver::BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.run_bound(statement, max_rows, out).await
    }

    /// What the server runs as a read it enforces: a native read (it
    /// refuses a mutation in a read batch), an explain or a status `GET`.
    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.enforced_read(statement, max_rows, out).await
    }

    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.explain_script(text, analyze, max_rows, out).await
    }

    async fn database_properties(
        &mut self,
        _database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        let (health, diagnostics) = self.server_state().await;
        let counts = schema::label_counts(&self.api).await?;
        Ok(ops::properties(
            health.as_ref(),
            diagnostics.as_ref(),
            &counts,
            self.cypher,
        ))
    }

    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        let (health, diagnostics) = self.server_state().await;
        if self.local && health.is_none() {
            // A lost connection is an error; an answer that isn't JSON, a note.
            self.api.send("GET", "/healthz", None).await?;
        }
        Ok(settings::read(
            self.local,
            health.as_ref(),
            diagnostics.as_ref(),
            self.cypher,
        ))
    }

    async fn alter_database(
        &mut self,
        _database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        unsupported::err(unsupported::ALTER_DATABASE)
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        let (health, diagnostics) = self.server_state().await;
        let request = native::request(
            false,
            "dbine_labels",
            [Entity::Node, Entity::Edge]
                .iter()
                .map(|e| (e.plural(), schema::group_by_label(*e)))
                .collect(),
        );
        let (status, text, ms) = self
            .api
            .send_timed("POST", "/v2/query", Some(&request.compact()))
            .await?;
        if status >= 400 {
            return Err(api::error_of(status, &text));
        }
        let counts = schema::counts_of(&J::parse(&text).unwrap_or(J::Null));
        Ok(ops::snapshot(
            health.as_ref(),
            diagnostics.as_ref(),
            &counts,
            ms,
        ))
    }

    /// The server's readiness and held-back index work, then each check of
    /// its diagnostics (see `ops`); the server has one database.
    async fn health_checks(
        &mut self,
        _database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        let (health, diagnostics) = self.server_state().await;
        Ok(ops::checks(health.as_ref(), diagnostics.as_ref()))
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn kill_session(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        unsupported::err(unsupported::USERS)
    }

    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        unsupported::err(unsupported::USERS)
    }

    async fn grants(&mut self, _principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        unsupported::err(unsupported::USERS)
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        unsupported::err(unsupported::USERS)
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        unsupported::err(unsupported::PROCESSES)
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::CANCEL)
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

    /// HelixDB has no jobs: nothing of theirs depends on an object.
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

    /// The Cypher profile's functions and the native query's keys.
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog())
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

    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::monitor::MonitorTable>> {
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

    async fn profiler_start(
        &mut self,
        _opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        unsupported::err(unsupported::PROFILER)
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        unsupported::err(unsupported::PROFILER)
    }

    async fn scan_keys(&mut self, _scan: &dbine_driver::KeyScan) -> Result<dbine_driver::KeyPage> {
        unsupported::err(unsupported::KEYS)
    }

    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        unsupported::err(unsupported::BACKUPS)
    }

    /// HelixDB has no privileges to check: a local server takes every
    /// request, and a Helix Cloud key reads or reads and writes. None of
    /// the actions this covers exists in HelixDB.
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        Ok(dbine_driver::Permissions::default())
    }

    /// The edge labels that join a node label's nodes; a property's
    /// indexes (see `deps`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.what_depends(target).await
    }

    /// An edge label's ends.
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

    /// HelixDB keeps no comments on labels.
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        self.index_report(table).await.map(Some)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connection_form() {
        let i = info();
        assert_eq!(i.id, "helixdb");
        assert_eq!(i.language, Language::Cypher);
        assert_eq!(i.default_port, 6969);
        let keys: Vec<&str> = i.fields.iter().map(|f| f.key).collect();
        for k in [
            "host",
            "port",
            "api_key",
            "database_id",
            "https",
            "verify",
            "cacert",
        ] {
            assert!(keys.contains(&k), "{k}: {keys:?}");
        }
        let key = i.fields.iter().find(|f| f.key == "api_key").unwrap();
        assert!(key.secret);
        // TLS on and verified for a new connection.
        let https = i.fields.iter().find(|f| f.key == "https").unwrap();
        assert_eq!(https.default, "true");
        let kinds: Vec<&str> = i.object_kinds.iter().map(|k| k.id).collect();
        assert_eq!(kinds, [LABEL, EDGE]);
        assert!(i.databases_label.is_empty());
    }

    #[test]
    fn what_the_driver_refuses_says_why() {
        let d = HelixDb;
        let obj = ObjectRef {
            kind: LABEL.into(),
            schema: None,
            name: "Doc".into(),
        };
        let reasons = [
            d.create_schema_script(None, "x", None).err(),
            d.alter_database_script("default", &Default::default())
                .err(),
            d.create_database_script("x", &Default::default()).err(),
            d.map_login_script("a", "b", None).err(),
            d.index_toggle_script(&obj, &dbine_driver::IndexUsage::default(), false)
                .err(),
        ];
        for r in reasons {
            assert!(
                matches!(&r, Some(Error::Unsupported(m)) if m.contains("HelixDB")),
                "{r:?}"
            );
        }
        let c = d.capabilities();
        assert!(c.vectors && c.foreign_keys && c.monitor && c.database_properties);
        assert!(d.supports_explain() && d.supports_dependencies() && d.supports_index_usage());
    }
}
