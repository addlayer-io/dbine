//! Ahnlich, the in-memory vector key-value store (github.com/deven96/ahnlich):
//! its DB server, `ahnlich-db`, through its gRPC service, with the command
//! language of its own CLI (`ahnlich-cli`) as the console (see [`dsl`]).
//!
//! A store holds vectors of one dimension; each vector is the key of an
//! entry, and its value a map of text (or image, or audio) fields. Stores
//! live in schemas (`public` when a command names none); Ahnlich can't list
//! its schemas, so the tree shows `public` and the ones the connection
//! names. An entry is a row: its key, the similarity when the command
//! ranks, and its value's fields (see [`rows`]).
//!
//! The AI proxy (`ahnlich-ai`, which embeds text and images with a model
//! before storing them) is another server with its own service and
//! language: a second engine of this crate, `ahnlich-ai` (see [`ai`]).

use client::Client;
use dbine_driver::{
    kinds, Capabilities, ColumnInfo, ConnectionConfig, DbObject, Driver, DriverInfo, Error, Family,
    Field, FieldKind, Language, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ScriptError,
    ScriptStatement, Session, TlsLevel, TlsSupport,
};
use dsl::{Command, PUBLIC};
use proto::db::{query as q, server as s};
use rows::Entry;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use steps::Step;

mod ai;
mod browse;
mod client;
mod ddl;
mod delta;
mod dsl;
mod edit;
mod functions;
mod health;
mod index_usage;
mod monitor;
mod objects_page;
mod properties;
mod proto;
mod readonly;
mod rows;
mod schema;
mod settings;
mod steps;
mod store;
mod sync;
mod transfer;
mod unsupported;
mod vsearch;

pub const DEFAULT_PORT: u16 = 1369;

/// What connecting to the AI proxy as its DB answers.
const AI_NOT_DB: &str = "este es el proxy de IA de Ahnlich (ahnlich-ai), no su base: conectate a él como Ahnlich AI, o a la base (ahnlich-db), por defecto en el puerto 1369";

/// Entries the sample of a store reads to know its value keys.
const SAMPLE: u32 = 100;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(Ahnlich), ai::arc()]
}

struct Ahnlich;

/// TLS as Ahnlich's clients name it: on or off, and the CA (`caCert`).
fn tls_fields() -> Vec<Field> {
    vec![
        Field::tls_switch(
            "tls",
            "TLS",
            TlsLevel::VerifyFull,
            TlsLevel::Off,
            true,
            ["false", "false", "true", "true"],
        )
        .help("Ahnlich usa TLS cuando el servidor pide autenticación (--enable-auth). Un servidor sin ella habla sin cifrar: desmarcalo."),
        Field::tls_ca_file("ca_cert", "caCert")
            .help("Opcional: la CA que firmó el certificado del servidor (su --tls-cert si es autofirmado), en PEM."),
    ]
}

fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "ahnlich",
        name: "Ahnlich",
        // Stores of entries with fields, as Qdrant's collections: not a
        // key-value engine's loose keys (they clone, browse and transfer).
        family: Family::Vector,
        language: Language::Redis,
        dialect: "ahnlich",
        default_port: DEFAULT_PORT,
        fields: [
            Field::host().placeholder("localhost"),
            Field::port().default_value("1369"),
            Field::username()
                .help("Solo si el servidor pide autenticación (--enable-auth): un usuario de su archivo --auth-config."),
            Field {
                label: "Clave de API",
                ..Field::password()
            }
            .help("La clave de ese usuario. Vacía si el servidor no pide autenticación."),
        ]
        .into_iter()
        .chain(tls_fields())
        .chain([
            Field::new("schemas", "Esquemas", FieldKind::Text)
                .placeholder("analytics, tenant_1")
                .help("Los esquemas que muestra el árbol además de public, separados por comas: Ahnlich no los lista.")
                .advanced(),
            Field::read_only(),
        ])
        .collect(),
        databases_label: "",
        has_schemas: true,
        object_kinds: vec![ObjectKindInfo::new(
            kinds::COLLECTION,
            "Almacenes",
            true,
            true,
            true,
        )],
    })
}

pub const QUERY_HELP: &str = "Lenguaje de comandos de Ahnlich (el de ahnlich-cli): un comando por línea o separados por «;»; uno que abre paréntesis sigue hasta cerrarlos.\n\
  LISTSTORES\n\
  GETSTORE <almacén>\n\
  CREATESTORE <almacén> DIMENSION 3 PREDICATES (autor) NONLINEARALGORITHMINDEX (kdtree)\n\
  SET (([0.1, 0.2, 0.3], {autor: ana, tema: rust})) IN <almacén>\n\
  GETSIMN 5 WITH [0.1, 0.2, 0.3] USING cosinesimilarity IN <almacén> WHERE (autor = ana)\n\
  GETKEY ([0.1, 0.2, 0.3]) IN <almacén>      GETPRED (autor IN (ana, luis)) IN <almacén>\n\
  LISTSTOREENTRIES <almacén> LIMIT 100        DELKEY ([0.1, 0.2, 0.3]) IN <almacén>\n\
Los algoritmos: cosinesimilarity, euclideandistance, dotproductsimilarity, kdtree y hnsw (con su índice). Un almacén de otro esquema lleva SCHEMA <esquema> al final. \
Un valor con comas, paréntesis o espacios en los extremos va entre comillas dobles. \
Cada entrada es una fila: su vector (la clave), la similitud si el comando la da y los campos de su valor.";

/// A store's place: its name and its schema (`None`: `public`).
fn target(obj: &ObjectRef) -> (&str, Option<&str>) {
    let schema = obj
        .schema
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != PUBLIC);
    (obj.name.as_str(), schema)
}

/// The schemas the connection names, after `public`.
fn schemas_of(cfg: &ConnectionConfig) -> Vec<String> {
    let mut out = vec![PUBLIC.to_string()];
    for s in cfg.option("schemas").unwrap_or_default().split([',', '\n']) {
        let s = s.trim();
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out
}

#[dbine_driver::async_trait]
impl Driver for Ahnlich {
    fn info(&self) -> &DriverInfo {
        info()
    }

    fn query_help(&self) -> &'static str {
        QUERY_HELP
    }

    /// One unit per command, numbered as `execute` numbers them.
    fn split_script(&self, text: &str) -> Vec<ScriptStatement> {
        dsl::split(text)
    }

    /// As `ahnlich-cli`: a failed command doesn't stop the script (the
    /// tab's toggle overrides it).
    fn script_defaults(&self) -> dbine_driver::ScriptDefaults {
        dbine_driver::ScriptDefaults {
            continue_on_error: true,
            ..dbine_driver::ScriptDefaults::for_language(self.info().language)
        }
    }

    /// The store's dimension (its key vector), predicate and non-linear
    /// indexes (see [`ddl`]).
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

    /// Predicate and non-linear indexes change in place; the dimension is a
    /// warning (see [`sync`]).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    /// `SET` by vector (see [`edit`]).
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

    /// The entry written again whole, its old key dropped when the vector
    /// changed (see [`edit`]).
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

    /// `DELKEY` by vector.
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
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        edit::delete_script(target, keys, types)
    }

    /// The grid's filters as the browse's `WHERE` (see [`browse`]).
    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        browse::filtered_browse(browse, filters)
    }

    /// Ahnlich's own order only (see [`browse`]).
    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        browse::sorted_browse(query, sort)
    }

    /// `GETSIMN` with the vector and the query's algorithm (see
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

    /// Batched `SET`s (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Every mode, by vector (see [`transfer`]); Ahnlich has no
    /// transactions, so a failed write keeps what it wrote.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
    }

    /// Hash buckets by the key's bits, summed and filtered while paging
    /// (see [`delta`]).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            vectors: true,
            // INFOSERVER, LISTCLIENTS, the stores and the cluster (see `monitor`).
            monitor: true,
            // The connected clients; none can be disconnected.
            processes: true,
            // What the server says about itself, read-only (see `properties`).
            database_properties: true,
            // Its version, address, memory limit and cluster (see `settings`).
            server_settings: true,
            ..Capabilities::default()
        }
    }

    /// An image or audio metadata value the grid cut at 1 KiB, read whole
    /// by its entry's vector (`GETKEY`).
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` goes into an `image` or `audio` field as its bytes
    /// (`/x…`, `/a…`: see [`edit::value_of`]).
    fn writes_binary_hex(&self) -> bool {
        true
    }

    /// The key, the predicate indexes and the algorithm indexes, without
    /// counters (see `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    // What Ahnlich doesn't have, with its reason (see `unsupported`).

    fn rename_script(&self, _: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::RENAME)
    }

    fn backup_script(&self, _: &dbine_driver::BackupAction) -> Result<String> {
        unsupported::err(unsupported::BACKUPS)
    }

    fn alter_database_script(
        &self,
        _: &str,
        _: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        unsupported::err(unsupported::ALTER)
    }

    fn security_script(&self, _: &dbine_driver::SecurityAction) -> Result<String> {
        unsupported::err(unsupported::USERS)
    }

    fn settings_script(
        &self,
        _: &dbine_driver::settings::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::SETTINGS)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let client = Client::connect(cfg, &tls_fields(), DEFAULT_PORT).await?;
        let info = match client.info_server().await {
            Ok(i) => i,
            // The AI proxy answers its own service only: said as such.
            Err(e) => match client.clone().for_ai().info_server().await {
                Ok(_) => return Err(Error::Connect(AI_NOT_DB.into())),
                Err(_) => return Err(e),
            },
        };
        let info = info.info.ok_or_else(|| {
            Error::Connect("el servidor no dijo qué es (INFOSERVER vacío)".into())
        })?;
        if rows::server_type(&info) == "AI" {
            return Err(Error::Connect(AI_NOT_DB.into()));
        }
        Ok(Box::new(AhnlichSession {
            client,
            read_only: cfg.read_only,
            user: cfg
                .username
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty()),
            version: format!("Ahnlich DB {}", info.version),
            schemas: schemas_of(cfg),
            dims: Mutex::new(HashMap::new()),
        }))
    }
}

pub struct AhnlichSession {
    pub(crate) client: Client,
    read_only: bool,
    /// The connection has a user: the server asks for authentication.
    user: bool,
    version: String,
    /// `public` and the schemas the connection names.
    schemas: Vec<String>,
    /// Each store's dimension (by schema and name), read once until a
    /// command may change it.
    dims: Mutex<HashMap<(String, String), u32>>,
}

impl AhnlichSession {
    /// A store's dimension, read once.
    pub(crate) async fn dims_of(&self, store: &str, schema: Option<&str>) -> Option<u32> {
        let k = (schema.unwrap_or(PUBLIC).to_string(), store.to_string());
        if let Some(d) = self.dims.lock().unwrap_or_else(|e| e.into_inner()).get(&k) {
            return Some(*d);
        }
        let d = self.client.get_store(store, schema).await.ok()?.dimension;
        self.dims
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(k, d);
        Some(d)
    }

    fn forget_dims(&self) {
        self.dims.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// The first entries of a store.
    async fn sample(
        &self,
        store: &str,
        schema: Option<&str>,
    ) -> Result<Vec<crate::proto::keyval::DbStoreEntry>> {
        Ok(self
            .client
            .list_entries(q::ListStoreEntries {
                store: store.to_string(),
                limit: Some(SAMPLE),
                schema: schema.map(str::to_string),
                ..Default::default()
            })
            .await?
            .entries)
    }

    /// Every store of `schema`, by name.
    pub(crate) async fn stores_of(&self, schema: &str) -> Result<Vec<s::StoreInfo>> {
        let schema = (schema != PUBLIC).then_some(schema);
        let mut stores = self.client.list_stores(schema).await?.stores;
        stores.sort_by_key(|s| s.name.to_lowercase());
        Ok(stores)
    }

    async fn run(&self, cmd: Command, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        if self.read_only && !readonly::allows(&cmd) {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {}. Solo se permiten los comandos que leen: {}.",
                cmd.keyword(),
                readonly::READS
            )));
        }
        if !readonly::allows(&cmd) {
            // It may create or drop a store.
            self.forget_dims();
        }
        let dims = match cmd.store() {
            Some((store, schema)) if readonly::allows(&cmd) => self.dims_of(store, schema).await,
            _ => None,
        };
        let c = &self.client;
        match cmd {
            Command::Ping => {
                let _: s::Pong = c.call("Ping", q::Ping {}).await?;
                out.info("PONG");
            }
            Command::InfoServer => {
                let info = c.info_server().await?.info.unwrap_or_default();
                rows::push_server(out, &info);
            }
            Command::ListClients => {
                let list: s::ClientList = c.call("ListClients", q::ListClients {}).await?;
                rows::push_clients(out, &list.clients, max_rows);
            }
            Command::ListStores(r) => {
                let mut stores = c.list_stores(r.schema.as_deref()).await?.stores;
                stores.sort_by_key(|s| s.name.to_lowercase());
                rows::push_stores(out, &stores, max_rows);
            }
            Command::GetStore(r) => {
                let info = c.get_store(&r.store, r.schema.as_deref()).await?;
                rows::push_stores(out, &[info], max_rows);
            }
            Command::ListStoreEntries(r) => {
                let page = c.list_entries(r).await?;
                push_db_entries(out, &page.entries, dims, max_rows);
                if let Some(next) = page.next_cursor {
                    out.info(format!(
                        "Hay más entradas: la página siguiente se pide con CURSOR {next}."
                    ));
                }
            }
            Command::GetKey(r) => {
                let got = c.get_key(r).await?;
                push_db_entries(out, &got.entries, dims, max_rows);
            }
            Command::GetPred(r) => {
                let got: s::Get = c.call("GetPred", r).await?;
                push_db_entries(out, &got.entries, dims, max_rows);
            }
            Command::GetSimN(r) => {
                let got: s::GetSimN = c.call("GetSimN", r).await?;
                let entries: Vec<Entry<'_>> = got
                    .entries
                    .iter()
                    .map(|e| Entry {
                        key: e.key.as_ref().map_or(&[][..], |k| k.key.as_slice()),
                        value: e.value.as_ref(),
                        similarity: e.similarity.as_ref().map(|x| x.value),
                    })
                    .collect();
                rows::push_entries(out, &entries, dims, true, max_rows);
            }
            Command::CreateStore(r) => {
                let _: s::Unit = c.call("CreateStore", r).await?;
                out.info("Almacén creado.");
            }
            Command::Set(r) => {
                let set = c.set(r).await?;
                upserted(out, set);
            }
            Command::Upsert(r) => {
                let set: s::Set = c.call("Upsert", r).await?;
                upserted(out, set);
            }
            Command::DelKey(r) => {
                let del = c.del_key(r).await?;
                out.push_affected(del.deleted_count);
            }
            Command::DelPred(r) => {
                let del: s::Del = c.call("DelPred", r).await?;
                out.push_affected(del.deleted_count);
            }
            Command::ClearStore(r) => {
                let del = c.clear_store(r).await?;
                out.push_affected(del.deleted_count);
            }
            Command::DropStore(r) => {
                let del: s::Del = c.call("DropStore", r).await?;
                out.info(dropped_stores(del.deleted_count));
            }
            Command::DropSchema(r) => {
                let del: s::Del = c.call("DropSchema", r).await?;
                out.info(dropped_stores(del.deleted_count));
            }
            Command::DropPredIndex(r) => {
                let del: s::Del = c.call("DropPredIndex", r).await?;
                out.info(dropped_indexes(del.deleted_count));
            }
            Command::DropNonLinearAlgorithmIndex(r) => {
                let del: s::Del = c.call("DropNonLinearAlgorithmIndex", r).await?;
                out.info(dropped_indexes(del.deleted_count));
            }
            Command::CreatePredIndex(r) => {
                let made: s::CreateIndex = c.call("CreatePredIndex", r).await?;
                out.info(format!("Índices creados: {}.", made.created_indexes));
            }
            Command::CreateNonLinearAlgorithmIndex(r) => {
                let made: s::CreateIndex = c.call("CreateNonLinearAlgorithmIndex", r).await?;
                out.info(format!("Índices creados: {}.", made.created_indexes));
            }
        }
        Ok(())
    }
}

/// The first entries of a store, in Ahnlich's own order (its paging).
fn browse_text(obj: &ObjectRef, limit: u32) -> String {
    let (name, schema) = target(obj);
    format!(
        "LISTSTOREENTRIES {} LIMIT {}{}",
        dsl::name(name),
        limit.max(1),
        dsl::schema_clause(schema)
    )
}

fn push_db_entries(
    out: &mut QueryOutcome,
    entries: &[crate::proto::keyval::DbStoreEntry],
    dims: Option<u32>,
    max_rows: usize,
) {
    let rows: Vec<Entry<'_>> = entries
        .iter()
        .map(|e| Entry {
            key: e.key.as_ref().map_or(&[][..], |k| k.key.as_slice()),
            value: e.value.as_ref(),
            similarity: None,
        })
        .collect();
    rows::push_entries(out, &rows, dims, false, max_rows);
}

/// What a `SET` or an `UPSERT` did.
fn upserted(out: &mut QueryOutcome, set: s::Set) {
    let u = set.upsert.unwrap_or_default();
    out.push_affected(u.inserted + u.updated);
    out.info(format!(
        "Entradas nuevas: {}; actualizadas: {}.",
        u.inserted, u.updated
    ));
}

/// What a drop of stores did, one whole sentence per case.
fn dropped_stores(n: u64) -> String {
    if n == 1 {
        "Se borró 1 almacén.".to_string()
    } else {
        format!("Se borraron {n} almacenes.")
    }
}

/// What a drop of indexes did, one whole sentence per case.
fn dropped_indexes(n: u64) -> String {
    if n == 1 {
        "Se borró 1 índice.".to_string()
    } else {
        format!("Se borraron {n} índices.")
    }
}

#[dbine_driver::async_trait]
impl Session for AhnlichSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(readonly::changes(text))
    }

    /// One entry's value by its vector ([`edit::cell_command`]), converted
    /// up to the viewer's limit.
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        let text = edit::cell_command(&req.table, &req.key, &req.types)?;
        dbine_driver::cell::read_cell(self, &text, &req.column, req.max_bytes).await
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    /// Ahnlich has no databases: its schemas are right under the server.
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

    /// `public` and the schemas the connection names (Ahnlich can't list
    /// them).
    async fn list_schemas(&mut self) -> Result<Option<Vec<dbine_driver::SchemaInfo>>> {
        Ok(Some(
            self.schemas
                .iter()
                .map(|name| dbine_driver::SchemaInfo {
                    name: name.clone(),
                    system: false,
                })
                .collect(),
        ))
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let mut out = Vec::new();
        for schema in &self.schemas {
            for st in self.stores_of(schema).await? {
                out.push(objects_page::object(schema, st.name));
            }
        }
        Ok(out)
    }

    /// A folder reads only its schema's stores (see `objects_page`).
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(query).await
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let (name, schema) = target(obj);
        let info = self.client.get_store(name, schema).await?;
        let sample = self.sample(name, schema).await?;
        Ok(store::columns(&info, &sample))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let (name, schema) = target(obj);
        let info = self.client.get_store(name, schema).await?;
        Ok(Some(store::definition(name, schema, &info)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        browse_text(obj, limit)
    }

    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let statements = dsl::statements(text);
        if statements.is_empty() {
            return Err(Error::Query("No hay ningún comando para ejecutar.".into()));
        }
        let own = out.current_statement.is_none();
        for (i, p) in statements.iter().enumerate() {
            let step = Step::start(out, own, i, p.start, p.line);
            let stmt = &text[p.start..p.end];
            let r = match dsl::parse(stmt) {
                Ok(cmd) => self.run(cmd, max_rows, out).await,
                Err(e) => Err(Error::from(
                    ScriptError::new(e.message)
                        .at_offset(e.at)
                        .at_line(steps::line_at(stmt, e.at)),
                )),
            };
            step.end(out, r)?;
        }
        Ok(())
    }

    /// Every store of the tree's schemas (see [`schema`]).
    async fn database_schema(&mut self) -> Result<Vec<dbine_driver::TableSchema>> {
        self.all_tables().await
    }

    /// Each store's `len`.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.store_counts().await
    }

    /// Paged by the store's cursor (see [`transfer`]).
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

    /// A vector has no smallest or largest: the sync groups by hash.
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

    /// INFOSERVER, LISTCLIENTS, the stores and the cluster (see `monitor`).
    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        self.monitor_snapshot().await
    }

    /// The connected clients.
    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        self.process_list().await
    }

    /// PING, the memory, authentication, big stores searched without an
    /// index and the cluster (see `health`); the server has one database.
    async fn health_checks(
        &mut self,
        _database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health().await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        self.index_report(table).await
    }

    /// Read-only facts (see `properties`).
    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.server_properties(database).await
    }

    async fn alter_database(
        &mut self,
        database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        properties::alter(database)
    }

    /// What `INFOSERVER` and `ClusterInfo` report (see `settings`): the
    /// server is its one database, so `_database` changes nothing.
    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::settings::ServerSettings> {
        settings::settings(&self.client, true).await
    }

    /// The commands of its language and the words they take (see
    /// `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog())
    }

    /// Ahnlich has no roles: a user of its `--auth-config` (or anyone,
    /// without authentication) may do everything its protocol offers, so a
    /// schema is made with its first store. What it lacks stays unknown.
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        Ok(dbine_driver::Permissions {
            create_schema: dbine_driver::Access::Allowed,
            ..Default::default()
        })
    }

    /// Ahnlich has no transactions: each command applies as it runs.
    async fn transaction_state(&mut self) -> Result<Option<dbine_driver::TxState>> {
        Ok(None)
    }

    /// Dropping a gRPC call cancels it on the server: nothing else to stop.
    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        None
    }

    /// TLS is always verified (tonic can't skip it): nothing to pin.
    fn tls_pin_seen(&self) -> Option<String> {
        None
    }

    /// Ahnlich keeps no comments on its stores.
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    /// Ahnlich has no code: the app searches the stores' definitions.
    async fn search_code(
        &mut self,
        _query: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        Ok(None)
    }

    /// Nothing was started (see `profiler_start`).
    async fn profiler_stop(&mut self) -> Result<()> {
        Ok(())
    }

    // What the protocol doesn't offer (see `unsupported`).

    async fn create_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        unsupported::err(unsupported::CREATE_DATABASE)
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn kill_session(&mut self, _id: &str) -> Result<()> {
        unsupported::err(unsupported::SESSIONS)
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        unsupported::err(unsupported::BLOCKING)
    }

    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        unsupported::err(unsupported::BACKUPS)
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

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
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

    async fn dependents(
        &mut self,
        _target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        unsupported::err(unsupported::DEPENDENCIES)
    }

    async fn references(
        &mut self,
        _target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        unsupported::err(unsupported::DEPENDENCIES)
    }

    async fn job_dependents(
        &mut self,
        _database: &str,
        _target: &dbine_driver::DependencyTarget,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        unsupported::err(unsupported::JOBS)
    }

    async fn job_references(
        &mut self,
        _database: &str,
        _job_id: &str,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        unsupported::err(unsupported::JOBS)
    }

    async fn lineage_graph(
        &mut self,
        _database: &str,
        _scope: &dbine_driver::dependencies::LineageScope,
        _scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        unsupported::err(unsupported::DEPENDENCIES)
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a drop says is one whole sentence per case (the UI translates
    /// whole messages; a plural put into a frame is never extracted).
    #[test]
    fn drops_say_whole_sentences() {
        assert_eq!(dropped_stores(1), "Se borró 1 almacén.");
        assert_eq!(dropped_stores(3), "Se borraron 3 almacenes.");
        assert_eq!(dropped_indexes(1), "Se borró 1 índice.");
        assert_eq!(dropped_indexes(0), "Se borraron 0 índices.");
    }

    #[test]
    fn the_connection_form() {
        let i = info();
        assert_eq!(i.id, "ahnlich");
        assert_eq!(i.default_port, 1369);
        let keys: Vec<&str> = i.fields.iter().map(|f| f.key).collect();
        assert_eq!(
            keys,
            [
                "host",
                "port",
                "username",
                "password",
                "tls",
                "ca_cert",
                "schemas",
                "read_only"
            ]
        );
        // A new connection is TLS, verified.
        let cfg = ConnectionConfig {
            driver: "ahnlich".into(),
            ..Default::default()
        };
        let mut cfg = cfg;
        for f in &i.fields {
            if !f.default.is_empty() {
                cfg.options.insert(f.key.into(), f.default.into());
            }
        }
        assert_eq!(cfg.tls_level(&i.fields), Some(TlsLevel::VerifyFull));
        cfg.options.insert("tls".into(), "false".into());
        assert_eq!(cfg.tls_level(&i.fields), Some(TlsLevel::Off));
    }

    #[test]
    fn the_schemas_of_the_tree() {
        let mut cfg = ConnectionConfig::default();
        assert_eq!(schemas_of(&cfg), ["public"]);
        cfg.options.insert(
            "schemas".into(),
            " analytics, tenant_1,,public, analytics".into(),
        );
        assert_eq!(schemas_of(&cfg), ["public", "analytics", "tenant_1"]);
        let obj = |schema: Option<&str>| ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: schema.map(str::to_string),
            name: "docs".into(),
        };
        assert_eq!(target(&obj(Some("public"))), ("docs", None));
        assert_eq!(target(&obj(None)), ("docs", None));
        assert_eq!(target(&obj(Some("a"))), ("docs", Some("a")));
    }

    #[test]
    fn browsing_is_the_store_s_entries() {
        let obj = |schema: Option<&str>, name: &str| ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: schema.map(str::to_string),
            name: name.into(),
        };
        assert_eq!(
            browse_text(&obj(Some("public"), "docs"), 200),
            "LISTSTOREENTRIES docs LIMIT 200"
        );
        assert_eq!(
            browse_text(&obj(Some("tenant_1"), "my docs"), 50),
            "LISTSTOREENTRIES \"my docs\" LIMIT 50 SCHEMA tenant_1"
        );
        assert!(matches!(
            dsl::parse(&browse_text(&obj(None, "x"), 10)).unwrap(),
            Command::ListStoreEntries(_)
        ));
    }
}
