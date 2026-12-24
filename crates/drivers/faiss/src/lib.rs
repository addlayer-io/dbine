//! Faiss, Meta's vector similarity library: not a server, but index files
//! that `faiss.write_index` writes (`.faiss`, `.index`). A connection is
//! one index file or a folder of them; each index is a collection of the
//! tree, and a record is a row: `id`, `vector` and the fields of the
//! sidecar file beside it (see `sidecar`).
//!
//! DBine reads and writes Faiss's file format itself (`format`) and runs
//! Faiss's own algorithms on it (`algo`, `engine`): no native library is
//! downloaded or bundled. The console has Faiss's methods as commands
//! (see `console`).

use dbine_driver::{
    kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject, DdlParts,
    DesignerSpec, Driver, DriverInfo, Error, Family, Language, ObjectKindInfo, ObjectRef,
    QueryOutcome, Result, RowChange, ScriptDefaults, ScriptError, ScriptMode, ScriptStatement,
    Session, TableSchema, TlsSupport,
};
use std::sync::{Arc, OnceLock};

pub mod algo;
pub mod backup;
pub mod config;
pub mod console;
pub mod ddl;
pub mod describe;
pub mod edit;
pub mod engine;
mod exec;
pub mod factory;
pub mod format;
pub mod ops;
pub mod rows;
pub mod sidecar;
mod steps;
pub mod store;
mod transfer;
mod unsupported;
pub mod vsearch;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(Faiss)]
}

struct Faiss;

fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| DriverInfo {
        // Files on this computer: nothing travels over a network.
        tls: TlsSupport::NotApplicable,
        tls_port: None,
        id: "faiss",
        name: "Faiss",
        family: Family::Vector,
        language: Language::Json,
        dialect: "",
        default_port: 0,
        fields: config::fields(),
        databases_label: "",
        has_schemas: false,
        object_kinds: vec![ObjectKindInfo::new(
            kinds::COLLECTION,
            "Índices",
            true,
            true,
            true,
        )],
    })
}

pub const QUERY_HELP: &str = "Consola de Faiss: un comando por bloque, con los métodos de Faiss: el comando, el índice y un cuerpo JSON; los bloques se separan con una línea en blanco.\n\
  search docs {\"vector\": [0.1, 0.2, 0.3], \"k\": 5}   (o \"vectors\": [[…], […]], o \"id\": 7 para buscar como un vector guardado; \"nprobe\", \"efSearch\", \"exact\": true)\n\
  range_search docs {\"vector\": [0.1, 0.2, 0.3], \"radius\": 0.5}   (lo que queda dentro del radio: una distancia menor o, con ip y jaccard, un puntaje mayor; con \"k\", solo los k más cercanos)\n\
  reconstruct docs {\"ids\": [7, 8]}   |   reconstruct_n docs {\"start\": 0, \"n\": 100}\n\
  add docs {\"ids\": [7], \"vectors\": [[0.1, 0.2, 0.3]], \"fields\": [{\"titulo\": \"a\"}]}   (sin \"ids\", Faiss da las posiciones; los ids propios piden un IDMap o un IVF)\n\
  update docs {\"ids\": [7], \"vectors\": [[…]], \"fields\": [{…}]}   |   remove_ids docs {\"ids\": [7]}   |   drop_field docs {\"field\": \"titulo\"}\n\
  train docs {\"vectors\": [[…], …]}   (IVF, PQ y SQ8 se entrenan antes de recibir vectores)\n\
  create docs {\"factory\": \"IDMap2,HNSW32,Flat\", \"d\": 768, \"metric\": \"l2\"}   |   set docs {\"nprobe\": 16, \"efSearch\": 64}   |   rename docs {\"to\": \"nuevo\"}   |   drop docs\n\
  info docs   |   list   |   backup docs   |   restore {\"backup\": \"…\"}   |   delete_backup {\"backup\": \"…\"}\n\
Cada registro es una fila: id, la distancia (distance) o el puntaje (score) si la búsqueda los da, el vector y los campos del archivo .jsonl o .json con el nombre del índice.\n\
Distancias: l2 (al cuadrado, como Faiss), ip (producto interno; para coseno, vectores normalizados), l1, linf, lp, canberra, braycurtis, jensenshannon, jaccard, naneuclidean; los índices binarios, hamming. Un vector binario es una lista de 0 y 1.";

#[dbine_driver::async_trait]
impl Driver for Faiss {
    fn info(&self) -> &DriverInfo {
        info()
    }

    fn query_help(&self) -> &'static str {
        QUERY_HELP
    }

    fn split_script(&self, text: &str) -> Vec<ScriptStatement> {
        console::split(text)
    }

    /// The driver splits the console itself (`console`) and runs each
    /// command in order, reporting each one.
    fn script_mode(&self) -> ScriptMode {
        ScriptMode::Whole
    }

    /// No transactions: each command writes its file; a script stops at the
    /// first error.
    fn script_defaults(&self) -> ScriptDefaults {
        ScriptDefaults::for_language(Language::Json)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            vectors: true,
            // The indexes' settings and files (see `ops`).
            database_properties: true,
            ..Capabilities::default()
        }
    }

    /// The console's `search`, or `range_search` with a threshold (see
    /// [`vsearch`]).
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

    /// Faiss's plain search has no plan to show.
    fn supports_explain(&self) -> bool {
        false
    }

    fn supports_dependencies(&self) -> bool {
        false
    }

    /// The index's own figures: vectors, lists, graph (see `ops`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// Copies of the index files (see `backup`).
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action)
    }

    /// An index (its file and its sidecar); nothing names it (see `ops`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(ops::rename_spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        ops::rename_script(req)
    }

    /// `nprobe` and `efSearch` of each index (see `ops`).
    fn alter_database_script(
        &self,
        _database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        ops::alter_script(changes)
    }

    fn settings_script(
        &self,
        _: &dbine_driver::settings::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        unsupported::err(unsupported::SETTINGS)
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer())
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        vec![CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Nuevo índice (script)",
            template: "# Un índice HNSW con ids propios (IDMap2); \"metric\": l2 o ip.\ncreate {name}\n{\"factory\": \"IDMap2,HNSW32,Flat\", \"d\": 768, \"metric\": \"l2\"}\n".into(),
        }]
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        ddl::table_ddl(table, parts)
    }

    /// `set` for the search settings, `drop_field` for fields; the rest
    /// needs the index made again (see [`ddl::sync_script`]).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        ddl::sync_script(changes)
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        edit::insert_script(target, columns, rows)
    }

    fn update_script(&self, target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
        edit::update_script(target, changes)
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        edit::delete_script(target, keys)
    }

    /// Faiss has no filters: a search ranks vectors, a read takes ids.
    fn filtered_browse(
        &self,
        _browse: &str,
        _filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        unsupported::err(unsupported::FILTERS)
    }

    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        if sort.is_empty() {
            return Ok(query.to_string());
        }
        unsupported::err(unsupported::SORT)
    }

    fn aggregate_query(
        &self,
        _query: &str,
        _spec: &dbine_driver::aggregate::AggregateSpec,
    ) -> Result<String> {
        unsupported::err(unsupported::AGGREGATE)
    }

    /// `add`, after training the index on the rows when it needs it (see
    /// `transfer`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
    }

    /// The index file is written whole once the rows are in: a failure
    /// leaves it as it was.
    fn atomic_writes(&self) -> bool {
        true
    }

    /// Between two Faiss connections, a byte-for-byte copy of the file and
    /// its sidecar: the graph, the lists and the training stay as they are.
    fn supports_native_copy(&self, target: &str) -> bool {
        target == "faiss"
    }

    async fn copy_native(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        spec: &dbine_driver::transfer::CopySpec,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::copy_native(source, target, spec, progress)
    }

    fn supports_delta(&self) -> bool {
        true
    }

    /// A same-engine migration leaves the target identical: each index is
    /// created with its own factory string and settings, then copied byte
    /// for byte (see `transfer::copy_native`).
    fn supports_clone(&self) -> bool {
        true
    }

    async fn clone_script(
        &self,
        source: &mut dyn Session,
        _target: &mut dyn Session,
        tables: &[ObjectRef],
    ) -> Result<dbine_driver::transfer::CloneScript> {
        transfer::clone_script(source, tables)
    }

    /// Faiss has no query log to profile.
    fn supports_profiler(&self) -> bool {
        false
    }

    /// A Faiss index is the table itself: it can't be switched off.
    fn supports_index_toggle(&self) -> bool {
        false
    }

    /// One folder per connection: nothing names another.
    fn cross_database(&self) -> bool {
        false
    }

    /// No transactions: each command writes its file whole.
    fn supports_manual_transactions(&self) -> bool {
        false
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        transfer::delta_filter(spec, buckets)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        if let Some(db) = database.filter(|d| !d.is_empty() && *d != "default") {
            return Err(Error::Connect(format!(
                "Faiss no tiene bases de datos: la conexión es una carpeta (o un índice), y «{db}» no es «default»."
            )));
        }
        let store = store::Store::open(config::path(cfg)?)?;
        // Reading the folder (or the file's header) proves it can be read.
        for e in store.entries()? {
            if store.single.is_some() {
                store
                    .peek(&e.path)
                    .map_err(|err| Error::Connect(err.to_string()))?;
            }
        }
        Ok(Box::new(FaissSession {
            store,
            read_only: cfg.read_only,
            rng: algo::hnsw::Rng::new(12345),
        }))
    }
}

pub struct FaissSession {
    pub(crate) store: store::Store,
    pub(crate) read_only: bool,
    pub(crate) rng: algo::hnsw::Rng,
}

pub const VERSION: &str = "Faiss (formato de índices de faiss 1.x, leído y escrito por DBine; comprobado con faiss-cpu 1.16.0)";

impl FaissSession {
    async fn run_script(
        &mut self,
        text: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
        reads_only: bool,
    ) -> Result<()> {
        let cmds = console::parse(text).map_err(|e| {
            Error::from(
                ScriptError::new(e.message)
                    .at_offset(e.offset)
                    .at_line(e.line),
            )
        })?;
        if cmds.is_empty() {
            return Err(Error::Query("No hay ningún comando para ejecutar.".into()));
        }
        if reads_only {
            if let Some(c) = cmds.iter().find(|c| !c.command.verb.reads()) {
                return Err(Error::from(
                    ScriptError::new(exec::read_only_refusal(c.command.verb).to_string())
                        .at_offset(c.offset)
                        .at_line(c.line),
                ));
            }
        }
        let own = out.current_statement.is_none();
        for (i, c) in cmds.iter().enumerate() {
            let step = steps::Step::start(out, own, i, c.offset, c.line);
            let r = blocking(|| self.run_command(&c.command, max_rows, out));
            step.end(out, r)?;
        }
        Ok(())
    }
}

/// Run CPU and file work off the async workers when the runtime allows it.
pub(crate) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

#[dbine_driver::async_trait]
impl Session for FaissSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(console::changes(text))
    }
    /// Each command runs in the session's own task, on files: dropping
    /// the run stops it before the next command, and a write is a rename
    /// that happens whole or not at all.
    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        None
    }

    /// Files on this computer: no certificate to pin.
    fn tls_pin_seen(&self) -> Option<String> {
        None
    }

    async fn server_version(&mut self) -> Result<String> {
        Ok(VERSION.into())
    }

    /// A folder has no level below it: one database, «default».
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        Ok(self
            .store
            .entries()?
            .into_iter()
            .map(|e| DbObject {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: e.name,
                parent: None,
            })
            .collect())
    }

    /// The folder's listing, paged here: reading it is cheap.
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        let all = self.list_objects().await?;
        Ok(dbine_driver::objects::page_of(&all, query))
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let e = self.entry(&obj.name)?;
        let idx = self.store.peek(&e.path)?;
        let sc = self.fields(&e);
        Ok(describe::columns(&idx, sc.as_deref()))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let e = self.entry(&obj.name)?;
        let idx = self.store.peek(&e.path)?;
        Ok(Some(describe::definition(&e.name, &idx)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        format!(
            "reconstruct_n {} {{\"start\": 0, \"n\": {limit}}}",
            console::quote(&obj.name)
        )
    }

    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        self.run_script(text, max_rows, out, false).await
    }

    /// Only the console's reading commands run; the writing ones aren't
    /// reached from here (each command is DBine's own code, with no other
    /// way to write the file).
    async fn run_read_only(
        &mut self,
        text: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.run_script(text, max_rows, out, true).await
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let mut out = Vec::new();
        for e in self.store.entries()? {
            // An index DBine can't read is left out of the schema.
            if let Ok(idx) = self.store.peek(&e.path) {
                let sc = self.fields(&e);
                out.push(describe::schema(&e.name, &idx, sc.as_deref()));
            }
        }
        Ok(out)
    }

    /// `ntotal` from each header, without reading the vectors.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        let mut out = Vec::new();
        for e in self.store.entries()? {
            if let Ok(idx) = self.store.peek(&e.path) {
                out.push(dbine_driver::stats::RowEstimate {
                    object: ObjectRef {
                        kind: kinds::COLLECTION.into(),
                        schema: None,
                        name: e.name,
                    },
                    rows: idx.ntotal().max(0) as u64,
                });
            }
        }
        Ok(out)
    }

    /// Faiss keeps no comments on an index.
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    /// No code: an index's definition is generated, and the generic search
    /// leaves generated definitions out.
    async fn search_code(
        &mut self,
        _query: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        Ok(None)
    }

    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        blocking(|| self.transfer_read(spec, sink))
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        let rows = transfer::collect(source).await;
        blocking(|| self.transfer_load(spec, columns, rows, progress))
    }

    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        let rows = transfer::collect(source).await;
        blocking(|| self.transfer_write(spec, columns, rows, progress))
    }

    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        Some(self)
    }

    /// The ids' range from the ID map or the lists, without the vectors.
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        blocking(|| self.id_range(table, column))
    }

    async fn delta_summary(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
    ) -> Result<Vec<dbine_driver::BucketSum>> {
        blocking(|| self.delta_sums(spec))
    }

    async fn delta_apply(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
        buckets: &[i64],
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::DeltaResult> {
        let rows = transfer::collect(source).await;
        blocking(|| self.delta_merge(spec, buckets, columns, rows, progress))
    }

    // Operations (see `ops` and `backup`).

    async fn database_properties(
        &mut self,
        _database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        blocking(|| self.properties())
    }

    async fn alter_database(
        &mut self,
        _database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let script = ops::alter_script(changes)?;
        let mut out = QueryOutcome::default();
        self.run_script(&script, 0, &mut out, false).await
    }

    async fn health_checks(
        &mut self,
        _database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        blocking(|| self.health())
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        blocking(|| self.index_report(table)).map(Some)
    }

    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        blocking(|| self.backup_list())
    }

    /// No logins: what a connection may do is whether it writes (and the
    /// files' own permissions).
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        use dbine_driver::Access;
        let writes = Access::check(!self.read_only, "una conexión que no sea de solo lectura");
        Ok(dbine_driver::Permissions {
            backup: writes.clone(),
            restore: writes,
            ..Default::default()
        })
    }

    /// The console's commands, for completion and the help (see `ops`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(ops::function_catalog())
    }

    // What Faiss doesn't have (see `unsupported`).

    async fn create_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::DATABASES)
    }

    async fn create_database_with(
        &mut self,
        _name: &str,
        _options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        unsupported::err(unsupported::DATABASES)
    }

    async fn drop_database(&mut self, _name: &str) -> Result<()> {
        unsupported::err(unsupported::DATABASES)
    }

    async fn explain(&mut self, _: &str, _: bool, _: usize, _: &mut QueryOutcome) -> Result<()> {
        unsupported::err(unsupported::EXPLAIN)
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        unsupported::err(unsupported::MONITOR)
    }

    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::settings::ServerSettings> {
        unsupported::err(unsupported::SETTINGS)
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

    async fn profiler_stop(&mut self) -> Result<()> {
        unsupported::err(unsupported::PROFILER)
    }

    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if on {
            Ok(())
        } else {
            unsupported::err(unsupported::TRANSACTIONS)
        }
    }

    /// No transactions: each command writes its file whole.
    async fn transaction_state(&mut self) -> Result<Option<dbine_driver::TxState>> {
        Ok(None)
    }

    async fn commit(&mut self) -> Result<()> {
        unsupported::err(unsupported::TRANSACTIONS)
    }

    async fn rollback(&mut self) -> Result<()> {
        unsupported::err(unsupported::TRANSACTIONS)
    }

    async fn execute_bound(
        &mut self,
        _: &dbine_driver::BoundStatement,
        _: usize,
        _: &mut QueryOutcome,
    ) -> Result<()> {
        unsupported::err(unsupported::BOUND)
    }

    async fn scan_keys(&mut self, _scan: &dbine_driver::KeyScan) -> Result<dbine_driver::KeyPage> {
        unsupported::err(unsupported::KEYS)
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

    /// No schemas: the folder holds the indexes directly.
    async fn list_schemas(&mut self) -> Result<Option<Vec<dbine_driver::SchemaInfo>>> {
        Ok(None)
    }

    /// Nothing to suggest: there are no databases to create.
    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        unsupported::err(unsupported::DATABASES)
    }
}
