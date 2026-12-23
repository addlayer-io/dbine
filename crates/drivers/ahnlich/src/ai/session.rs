//! The AI proxy as a [`Driver`] and its [`Session`]: what it does like the
//! DB (the tree, browsing, filters, the operations) and what it doesn't
//! (each with its reason).

use super::{edit, not_here, ops, store, AhnlichAi, AiSession};
use crate::unsupported as u;
use crate::{browse, dsl, objects_page};
use dbine_driver::{
    Capabilities, ColumnInfo, ConnectionConfig, DbObject, Driver, DriverInfo, ObjectRef,
    QueryOutcome, Result, ScriptStatement, Session,
};
use std::sync::Arc;

/// Why the sync doesn't group by ranges.
const KEY_RANGE: &str = "las claves del proxy de IA son textos o imágenes que su modelo convierte en vectores: la sincronización agrupa las entradas por un hash de su clave";

#[dbine_driver::async_trait]
impl Driver for AhnlichAi {
    fn info(&self) -> &DriverInfo {
        super::info()
    }

    fn query_help(&self) -> &'static str {
        super::QUERY_HELP
    }

    fn split_script(&self, text: &str) -> Vec<ScriptStatement> {
        dsl::split(text)
    }

    fn script_defaults(&self) -> dbine_driver::ScriptDefaults {
        dbine_driver::ScriptDefaults {
            continue_on_error: true,
            ..dbine_driver::ScriptDefaults::for_language(self.info().language)
        }
    }

    /// The key's input, the fields, the predicate indexes and the models.
    fn designer(&self) -> Option<dbine_driver::DesignerSpec> {
        Some(edit::designer())
    }

    fn create_templates(&self) -> Vec<dbine_driver::CreateTemplate> {
        edit::templates()
    }

    /// Predicate and algorithm indexes change in place; the models and
    /// keeping the inputs are a warning (see `sync`).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        super::sync::sync_script(changes)
    }

    fn table_ddl(
        &self,
        t: &dbine_driver::TableSchema,
        parts: dbine_driver::DdlParts,
    ) -> Result<String> {
        edit::table_ddl(t, parts)
    }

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

    /// The grid's filters as the browse's `WHERE`, as the DB's.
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

    /// `GETSIMN` with a text the store's query model embeds (see
    /// `crate::vsearch`).
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(crate::vsearch::ai_spec())
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        crate::vsearch::ai_search(target, req)
    }

    /// An image or audio metadata value the grid cut at 1 KiB, read whole
    /// by its entry's original input (`GETKEY`).
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` goes into an `image` or `audio` field as its bytes
    /// (`/x…`, `/a…`), as in the DB store.
    fn writes_binary_hex(&self) -> bool {
        true
    }

    fn supports_index_usage(&self) -> bool {
        true
    }

    fn capabilities(&self) -> Capabilities {
        // No vectors of its own to show or write: its keys are what the
        // models embed.
        Capabilities {
            monitor: true,
            processes: true,
            database_properties: true,
            server_settings: true,
            ..Capabilities::default()
        }
    }

    fn rename_script(&self, _: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        not_here(u::RENAME)
    }

    fn backup_script(&self, _: &dbine_driver::BackupAction) -> Result<String> {
        not_here(u::BACKUPS)
    }

    fn alter_database_script(
        &self,
        _: &str,
        _: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        not_here(u::ALTER)
    }

    fn security_script(&self, _: &dbine_driver::SecurityAction) -> Result<String> {
        not_here(u::USERS)
    }

    fn settings_script(
        &self,
        _: &dbine_driver::settings::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        not_here(u::SETTINGS)
    }

    /// Batched `SET`s of raw inputs, embedded by the store's model (see
    /// `transfer`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Every mode, by the input (see `transfer`).
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
    }

    /// Hash buckets by the input, summed while paging (see `transfer`).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        crate::delta::filter_text(spec, buckets)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        super::connect(cfg).await
    }
}

#[dbine_driver::async_trait]
impl Session for AiSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(super::changes(text))
    }

    /// One entry's value by its original input ([`edit::cell_command`]),
    /// converted up to the viewer's limit.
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

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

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

    async fn list_objects_page(
        &mut self,
        q: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        let mut all = Vec::new();
        for schema in &objects_page::schemas_for(q, &self.schemas) {
            for st in self.stores_of(schema).await? {
                all.push(objects_page::object(schema, st.name));
            }
        }
        Ok(dbine_driver::objects::page_of(&all, q))
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let (name, schema) = crate::target(obj);
        let info = self.get_store(name, schema).await?;
        Ok(store::columns(&info, &self.sample(name, schema).await?))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let (name, schema) = crate::target(obj);
        let info = self.get_store(name, schema).await?;
        let sample = self.sample(name, schema).await?;
        Ok(Some(store::definition(name, schema, &info, &sample)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        crate::browse_text(obj, limit)
    }

    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        self.execute_all(text, max_rows, out).await
    }

    /// Every store of the tree's schemas, with its models (see `transfer`).
    async fn database_schema(&mut self) -> Result<Vec<dbine_driver::TableSchema>> {
        self.all_tables().await
    }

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

    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        let f = self.facts().await?;
        Ok(f.stores
            .into_iter()
            .map(|(schema, s)| dbine_driver::stats::RowEstimate {
                object: ObjectRef {
                    kind: dbine_driver::kinds::COLLECTION.into(),
                    schema: Some(schema),
                    name: s.name,
                },
                rows: s.len,
            })
            .collect())
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        self.monitor_snapshot().await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        self.process_list().await
    }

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

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.server_properties(database).await
    }

    async fn alter_database(
        &mut self,
        database: &str,
        _: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        crate::properties::alter(database)
    }

    /// Its version, address and memory limit (see `crate::settings`).
    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::settings::ServerSettings> {
        crate::settings::settings(&self.client, false).await
    }

    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(ops::catalog())
    }

    /// No roles, as the DB (see `AhnlichSession::permissions`).
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        Ok(dbine_driver::Permissions {
            create_schema: dbine_driver::Access::Allowed,
            ..Default::default()
        })
    }

    async fn transaction_state(&mut self) -> Result<Option<dbine_driver::TxState>> {
        Ok(None)
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        None
    }

    fn tls_pin_seen(&self) -> Option<String> {
        None
    }

    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    async fn search_code(
        &mut self,
        _: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        Ok(None)
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        Ok(())
    }

    // What the proxy doesn't offer.

    async fn create_database(&mut self, _: &str) -> Result<()> {
        not_here(u::CREATE_DATABASE)
    }
    async fn drop_database(&mut self, _: &str) -> Result<()> {
        not_here(u::DROP_DATABASE)
    }
    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        not_here(u::CREATE_DATABASE)
    }
    async fn explain(&mut self, _: &str, _: bool, _: usize, _: &mut QueryOutcome) -> Result<()> {
        not_here(u::EXPLAIN)
    }
    async fn execute_bound(
        &mut self,
        _: &dbine_driver::BoundStatement,
        _: usize,
        _: &mut QueryOutcome,
    ) -> Result<()> {
        not_here(u::BOUND)
    }
    async fn run_read_only(&mut self, _: &str, _: usize, _: &mut QueryOutcome) -> Result<()> {
        not_here(u::READ_ONLY)
    }
    async fn cancel_query(&mut self, _: &str) -> Result<()> {
        not_here(u::SESSIONS)
    }
    async fn kill_session(&mut self, _: &str) -> Result<()> {
        not_here(u::SESSIONS)
    }
    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        not_here(u::BLOCKING)
    }
    async fn backups(&mut self, _: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        not_here(u::BACKUPS)
    }
    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        not_here(u::JOBS)
    }
    async fn job_detail(&mut self, _: &str) -> Result<dbine_driver::JobDetail> {
        not_here(u::JOBS)
    }
    async fn job_runs(&mut self, _: &str, _: u32) -> Result<Vec<dbine_driver::JobRun>> {
        not_here(u::JOBS)
    }
    async fn run_job(&mut self, _: &str) -> Result<()> {
        not_here(u::JOBS)
    }
    async fn stop_job(&mut self, _: &str) -> Result<()> {
        not_here(u::JOBS)
    }
    async fn set_job_enabled(&mut self, _: &str, _: bool) -> Result<()> {
        not_here(u::JOBS)
    }
    async fn job_script(&mut self, _: &str) -> Result<String> {
        not_here(u::JOBS)
    }
    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        not_here(u::SCHEDULER)
    }
    async fn profiler_start(
        &mut self,
        _: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        not_here(u::PROFILER)
    }
    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        not_here(u::PROFILER)
    }
    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        not_here(u::USERS)
    }
    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        not_here(u::USERS)
    }
    async fn grants(&mut self, _: &str) -> Result<Vec<dbine_driver::Grant>> {
        not_here(u::USERS)
    }
    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        not_here(u::USERS)
    }
    async fn dependents(
        &mut self,
        _: &dbine_driver::DependencyTarget,
        _: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        not_here(u::DEPENDENCIES)
    }
    async fn references(
        &mut self,
        _: &dbine_driver::DependencyTarget,
        _: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        not_here(u::DEPENDENCIES)
    }
    async fn job_dependents(
        &mut self,
        _: &str,
        _: &dbine_driver::DependencyTarget,
        _: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        not_here(u::JOBS)
    }
    async fn job_references(
        &mut self,
        _: &str,
        _: &str,
        _: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        not_here(u::JOBS)
    }
    async fn lineage_graph(
        &mut self,
        _: &str,
        _: &dbine_driver::dependencies::LineageScope,
        _: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        not_here(u::DEPENDENCIES)
    }
    async fn key_range(&mut self, _: &ObjectRef, _: &str) -> Result<Option<(i64, i64, u64)>> {
        not_here(KEY_RANGE)
    }
}

impl AiSession {
    /// The first entries of a store.
    pub(super) async fn sample(
        &self,
        store: &str,
        schema: Option<&str>,
    ) -> Result<Vec<crate::proto::ai::server::Entry>> {
        let page: crate::proto::ai::server::Entries = self
            .client
            .call(
                "ListStoreEntries",
                crate::proto::db::query::ListStoreEntries {
                    store: store.to_string(),
                    limit: Some(crate::SAMPLE),
                    schema: schema.map(str::to_string),
                    ..Default::default()
                },
            )
            .await?;
        Ok(page.entries)
    }
}
