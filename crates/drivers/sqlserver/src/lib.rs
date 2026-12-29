//! SQL Server over TDS (tiberius).

mod agent;
mod babelfish;
mod backup;
mod clone;
mod create_db;
mod delta;
mod dependencies;
mod entra;
mod eta;
mod functions;
mod health;
mod index_usage;
mod jobs;
mod legacy_probe;
mod lineage;
mod monitor;
mod objects_page;
mod permissions;
mod plan;
mod processes;
mod profiler;
mod properties;
mod references;
mod rename;
mod schema;
mod script;
mod search;
mod security;
mod settings;
mod stats;
mod structure;
mod syntax;
mod top_history;
mod top_statements;
mod transfer;
mod variant;
mod vector;
mod vector_search;

use dbine_driver::sql::{qualified_name, select_top, Limit, Quote};
use dbine_driver::{
    async_trait, json_bytes, json_f64, json_i64, json_spatial_bytes, kinds, Capabilities,
    ColumnDef, ColumnInfo, ConnectFailure, ConnectFailureKind, ConnectionConfig, CreateTemplate,
    DbObject, DdlParts, DesignerSpec, Driver, DriverInfo, Error, ObjectRef, QueryOutcome, Result,
    ResultColumn, Session, TableSchema,
};
#[cfg(test)]
use futures::TryStreamExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(test)]
use tiberius::QueryItem;
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSql, Row, SqlBrowser};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use variant::{Login, Variant, DEFAULT_PORT};

/// This driver's version (the `sqlserver_legacy` host tracks it).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the `sqlserver_legacy` host serves: SQL Server alone (the only
/// variant with `LegacyTls`).
pub fn legacy_tls_drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(SqlServerDriver {
        info: variant::info(Variant::SqlServer),
        variant: Variant::SqlServer,
    })]
}

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    Variant::ALL
        .iter()
        .map(|v| {
            Arc::new(SqlServerDriver {
                info: variant::info(*v),
                variant: *v,
            }) as Arc<dyn Driver>
        })
        .collect()
}

pub struct SqlServerDriver {
    info: DriverInfo,
    variant: Variant,
}

pub struct SqlServerSession {
    client: Client<Compat<TcpStream>>,
    /// The config the session logged in with (after any Azure redirect),
    /// for reconnecting.
    config: Config,
    spid: i32,
    variant: Variant,
    /// Set by the interrupter so the error of the stopped batch reads as a
    /// cancellation.
    cancelled: Arc<AtomicBool>,
    /// What the interrupter stops: the CURRENT connection, replaced on
    /// reconnect, so the interrupter (taken once per tab) never aims at an
    /// old one.
    cancel: Arc<std::sync::Mutex<CancelTarget>>,
    /// The running profiler, if any.
    profiler: Option<profiler::State>,
    /// The database a script switched to (`USE`), restored on reconnect.
    database: Option<String>,
    /// Off: `SET IMPLICIT_TRANSACTIONS ON` (manual transactions), restored
    /// on reconnect.
    autocommit: bool,
    /// Whether `sys.columns` describes vector columns (SQL Server 2025,
    /// Azure SQL): asked once ([`SqlServerSession::vector_shape`]).
    vector_catalog: Option<bool>,
    /// The float16 vector columns (name, dimensions) of the table the
    /// running query browses ([`SqlServerSession::browsed_float16`]).
    browse_f16: Vec<(String, u32)>,
    /// The SET option a syntax check or a plan turned on (`PARSEONLY`,
    /// `SHOWPLAN_XML`, `STATISTICS XML`, Babelfish's) whose reset isn't
    /// confirmed yet: it failed, or the call was dropped half-way. The
    /// connection may only parse or only plan, so the next call switches it
    /// off and checks, or replaces the connection first
    /// ([`SqlServerSession::settle`]).
    mode_pending: Option<&'static str>,
    /// The app ran statements of its own when it opened the session (its
    /// "on connect" setup: USE, SET…). A new connection wouldn't have them,
    /// so a broken one fails the session instead of being replaced here:
    /// the app opens the next one and runs the setup there.
    setup: bool,
}

/// The connection option the app sets on a session it runs an "on connect"
/// setup in ([`SqlServerSession::setup`]).
const SESSION_SETUP: &str = "session_setup";

/// What a broken connection of a session with an "on connect" setup returns.
const SETUP_LOST: &str = "Se cortó la conexión con el servidor. La sesión tenía una configuración al conectar: se abre una nueva que la vuelve a aplicar. Volvé a ejecutar.";

/// How to stop what runs on the session's current connection.
struct CancelTarget {
    /// A TDS attention on the connection itself.
    attention: tiberius::CancelHandle,
    /// Babelfish: its `@@SPID` and login time. Babelfish reads the attention
    /// only once the batch is over (and refuses `pg_cancel_backend` from
    /// T-SQL), so the session is ended with KILL from a second connection,
    /// after checking on the server that the session with that id is still
    /// this one (same login time).
    backend: Option<(i32, String)>,
}

#[async_trait]
impl Driver for SqlServerDriver {
    /// Other databases as `db.table` / `db.schema.table` in one query.
    fn cross_database(&self) -> bool {
        matches!(self.info.id, "sqlserver" | "fabric")
    }

    /// Explicit identity values need IDENTITY_INSERT (one table at a time).
    fn data_load_wrap(&self, table: &dbine_driver::TableSchema) -> (String, String) {
        if !table.columns.iter().any(|c| c.auto_increment) {
            return (String::new(), String::new());
        }
        let name = qualified_name(
            Quote::Bracket,
            table.schema.as_deref().filter(|s| !s.is_empty()),
            &table.name,
        );
        (
            format!("SET IDENTITY_INSERT {name} ON;"),
            format!("SET IDENTITY_INSERT {name} OFF;"),
        )
    }

    fn supports_explain(&self) -> bool {
        true
    }

    /// See [`Variant::stops_at_cap`].
    fn stops_at_cap(&self) -> bool {
        self.variant.stops_at_cap()
    }

    /// A `varbinary(max)` the grid cut at 1 KiB, read whole by its row's
    /// key (`Session::cell_value`).
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` is T-SQL's own binary literal (see
    /// [`schema::typed_literal`]).
    fn writes_binary_hex(&self) -> bool {
        true
    }

    /// A Fabric warehouse has no indexes.
    fn supports_index_usage(&self) -> bool {
        self.variant != Variant::Fabric
    }

    /// Fabric has no indexes; Babelfish doesn't take `ALTER INDEX … DISABLE`.
    fn supports_index_toggle(&self) -> bool {
        !matches!(self.variant, Variant::Fabric | Variant::Babelfish)
    }

    fn index_toggle_script(
        &self,
        table: &ObjectRef,
        index: &dbine_driver::IndexUsage,
        enable: bool,
    ) -> Result<dbine_driver::SyncScript> {
        if !self.supports_index_toggle() {
            return Err(dbine_driver::Error::Unsupported(
                "este motor no deshabilita índices".into(),
            ));
        }
        index_usage::refuse_vector_toggle(index)?;
        Ok(index_usage::toggle_script(table, index, enable))
    }

    /// `sp_rename`; modules are written again with `CREATE OR ALTER`
    /// (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec(self.variant))
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(self.variant, req)
    }

    /// `ALTER DATABASE … MODIFY NAME` from `master`, between SINGLE_USER and
    /// MULTI_USER on SQL Server (see `rename::database_script`).
    fn rename_database_script(
        &self,
        database: &str,
        new_name: &str,
        _objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<dbine_driver::SyncScript> {
        rename::database_script(self.variant, database, new_name)
    }

    /// `UPDATE STATISTICS` per table: SQL Server and Azure SQL. Not Fabric
    /// (it keeps its statistics itself, and its `UPDATE STATISTICS` only
    /// takes one named single-column statistic) nor Babelfish (it refuses
    /// `UPDATE STATISTICS`, and the query tab speaks T-SQL, not
    /// PostgreSQL's `ANALYZE`).
    fn supports_refresh_statistics(&self) -> bool {
        matches!(self.variant, Variant::SqlServer | Variant::AzureSql)
    }

    fn refresh_statistics_script(&self, objects: &[String]) -> Result<dbine_driver::SyncScript> {
        if !self.supports_refresh_statistics() {
            return Err(Error::Unsupported(
                "este motor no actualiza estadísticas desde el plan".into(),
            ));
        }
        Ok(plan::refresh_statistics_script(objects))
    }

    fn supports_profiler(&self) -> bool {
        true
    }

    /// `INSERT BULK` (TDS bulk load): SQL Server and Azure SQL. Fabric and
    /// Babelfish keep the generic `INSERT` script: neither is known to take
    /// `INSERT BULK` with the hints (`TABLOCK`, `KEEP_NULLS`), identity values
    /// and `SELECT TOP 0` wire declarations this path relies on, and there is
    /// no server to verify it against.
    fn supports_bulk_load(&self) -> bool {
        self.variant.bulk_load()
    }

    /// Sync by rows (see `delta`): SQL Server and Azure SQL, which take the
    /// staging bulk load it needs.
    fn supports_delta(&self) -> bool {
        self.variant.bulk_load()
    }

    /// Notebook writes stage through `INSERT BULK` into a `#temp` table:
    /// only where the bulk load is.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        if self.variant.bulk_load() {
            dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
        } else {
            Vec::new()
        }
    }

    fn delta_filter(
        &self,
        spec: &dbine_driver::transfer::DeltaSpec,
        buckets: &[i64],
    ) -> Result<String> {
        if !self.variant.bulk_load() {
            return Err(Error::Unsupported(
                "este motor no sincroniza por filas".into(),
            ));
        }
        delta::filter(spec, buckets)
    }

    fn supports_native_copy(&self, target: &str) -> bool {
        self.variant.bulk_load()
            && Variant::ALL
                .iter()
                .any(|v| v.bulk_load() && variant::info(*v).id == target)
    }

    /// Raw TDS rows from a `SELECT` straight into `INSERT BULK` when both
    /// sides describe the columns the same way; decoded rows otherwise.
    async fn copy_native(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        spec: &dbine_driver::transfer::CopySpec,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        fn own(s: &mut dyn Session) -> Option<&mut SqlServerSession> {
            s.as_any()?.downcast_mut::<SqlServerSession>()
        }
        let (Some(src), Some(dst)) = (own(source), own(target)) else {
            return Err(Error::Unsupported(
                "la copia directa necesita dos sesiones de SQL Server".into(),
            ));
        };
        if !src.variant.bulk_load() || !dst.variant.bulk_load() {
            return Err(Error::Unsupported(
                "este motor no copia tablas directamente entre bases".into(),
            ));
        }
        transfer::copy(src, dst, spec, progress).await
    }

    /// SQL Server and Azure SQL (see `clone` for why not Fabric nor
    /// Babelfish).
    fn supports_clone(&self) -> bool {
        matches!(self.variant, Variant::SqlServer | Variant::AzureSql)
    }

    async fn clone_script(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        tables: &[ObjectRef],
    ) -> Result<dbine_driver::transfer::CloneScript> {
        clone::clone_script(self.variant, source, target, tables).await
    }

    fn info(&self) -> &DriverInfo {
        &self.info
    }

    /// "Nueva base de datos"'s options (see [`create_db`]).
    fn create_database_fields(&self) -> Vec<dbine_driver::Field> {
        create_db::fields(self.variant)
    }

    fn create_database_script(
        &self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        create_db::script(self.variant, name, options)
    }

    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::script(self.variant, database, changes)
    }

    /// Azure SQL Database creates and drops databases from `master` with
    /// plain T-SQL; a Fabric warehouse is created in the Fabric portal.
    fn capabilities(&self) -> Capabilities {
        let db = self.variant != Variant::Fabric;
        Capabilities {
            create_database: db,
            drop_database: db,
            foreign_keys: true,
            // A Fabric warehouse only has NOT ENFORCED keys.
            enforced_foreign_keys: db,
            monitor: true,
            // SQL Server's DMVs (not Fabric's warehouse nor Babelfish).
            blocking: matches!(self.variant, Variant::SqlServer | Variant::AzureSql),
            // KILL ends a session everywhere; nothing stops another
            // session's statement and keeps it (see `processes`).
            kill_session: true,
            processes: true,
            cancel_query: false,
            database_properties: matches!(self.variant, Variant::SqlServer | Variant::AzureSql),
            // SQL Server Agent (and Managed Instance's); Azure SQL Database
            // answers with a note. Not Fabric nor Babelfish (see `jobs`).
            jobs: jobs::supported(self.variant),
            // SQL Server Agent managed whole (see `agent`): the same
            // servers as `jobs`; Azure SQL Database answers with no kinds
            // and a note.
            scheduler: jobs::supported(self.variant),
            // `vector(n)` (SQL Server 2025, Azure SQL): results, describes,
            // scripts, transfers and DiskANN vector indexes.
            vectors: vectors(self.variant),
            // sys.dm_exec_requests and sys.dm_exec_query_stats (see `eta`).
            statement_progress: eta::supported(self.variant),
            statement_stats: eta::supported(self.variant),
            top_statements: top_statements::support(self.variant),
            // sp_configure, trace flags and SERVERPROPERTY; the database's
            // scoped configurations and options; Babelfish's pg_settings
            // (see `settings`).
            server_settings: true,
            billed_metadata: false,
        }
    }

    /// `VECTOR_DISTANCE` (SQL Server 2025, Azure SQL); Fabric and Babelfish
    /// have no vectors.
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        vectors(self.variant).then(vector_search::spec)
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        if !vectors(self.variant) {
            return Err(Error::Unsupported(
                "este motor no ofrece búsqueda vectorial".into(),
            ));
        }
        vector_search::script(self.variant, target, req, &|q| {
            self.filtered_browse(q, &req.filters)
        })
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(if self.variant == Variant::Fabric {
            schema::fabric_designer()
        } else {
            let mut d = schema::designer();
            // Babelfish has no vector type.
            if !vectors(self.variant) {
                d.data_types.retain(|t| !t.starts_with("vector"));
                d.vector_indexes = None;
            }
            d
        })
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        let mut t = schema::create_templates();
        if self.variant == Variant::Fabric {
            // No triggers in a Fabric warehouse.
            t.retain(|t| t.kind != kinds::TRIGGER);
        }
        t
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        Ok(if self.variant == Variant::Fabric {
            schema::fabric_table_ddl(table, parts)
        } else {
            schema::table_ddl(table, parts)
        })
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    /// `ALTER COLUMN` with the default constraints and indexes moved out of
    /// the way; Fabric only adds and drops columns.
    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        use dbine_driver::alter::{AlterStyle, ColumnAlter, DropIndex};
        let fabric = self.variant == Variant::Fabric;
        let cd = |t: &TableSchema, c: &dbine_driver::ColumnDef| {
            dbine_driver::ddl::column_def(&schema::FLAVOR, t, c)
        };
        let dd = |t: &TableSchema, p: DdlParts| self.table_ddl(t, p);
        let mut st = AlterStyle::from_flavor(
            &schema::FLAVOR,
            if fabric {
                ColumnAlter::None
            } else {
                ColumnAlter::SqlServer
            },
            &cd,
            &dd,
        );
        st.add_column = "ADD";
        st.drop_index = DropIndex::OnTable;
        // The primary key is planned as an index (a change of clustered
        // index remakes it); indexes that depend on a remade one are remade
        // too; UNIQUE constraints, the key and memory-optimized indexes drop
        // their own way; foreign keys on a remade key step aside meanwhile.
        let changes = structure::prepare_changes(changes, self.variant);
        // Comments are MS_Description extended properties (Fabric has none).
        let comments = |t: &TableSchema, c: Option<&dbine_driver::ColumnDef>, v: Option<&str>| {
            Some(schema::comment_change(t, c, v))
        };
        let mut script = dbine_driver::alter::sync_script_with_comments(
            &st,
            (!fabric).then_some(&comments as dbine_driver::alter::CommentSql),
            &changes,
        )?;
        structure::fix_drops(&mut script.statements, &changes);
        if !fabric {
            structure::keep_referencing_fks(&mut script.statements, &mut script.warnings, &changes);
            script
                .warnings
                .extend(structure::clustering_warnings(&changes));
        }
        Ok(script)
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        Ok(schema::insert_script(
            target.schema(),
            &target.name,
            columns,
            rows,
        ))
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        Ok(schema::update_script(
            target.schema(),
            &target.name,
            changes,
        ))
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        Ok(schema::delete_script(target.schema(), &target.name, keys))
    }

    /// Each value written for its column's type ([`schema::typed_literal`]):
    /// a vector column's value as its JSON text, a character column's
    /// string never taken for a binary.
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        Ok(schema::insert_script_typed(
            target.schema(),
            &target.name,
            columns,
            rows,
        ))
    }

    /// A file loaded as bytes into a new row's cell is a binary literal
    /// whatever the column's type says, an empty one too.
    fn insert_script_binary(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
        binary: &[Vec<String>],
    ) -> Result<String> {
        Ok(schema::insert_script_binary(
            target.schema(),
            &target.name,
            columns,
            rows,
            binary,
        ))
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[ResultColumn],
    ) -> Result<String> {
        Ok(schema::update_script_typed(
            target.schema(),
            &target.name,
            changes,
            types,
        ))
    }

    fn delete_script_typed(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
        types: &[ResultColumn],
    ) -> Result<String> {
        Ok(schema::delete_script_typed(
            target.schema(),
            &target.name,
            keys,
            types,
        ))
    }

    /// T-SQL: `GO` batches (`GO N`), not split inside comments or strings.
    fn script_dialect(&self) -> dbine_driver::ScriptDialect {
        dbine_driver::ScriptDialect::tsql()
    }

    /// The editor sends one `GO` batch per call, as SSMS does.
    fn script_mode(&self) -> dbine_driver::ScriptMode {
        dbine_driver::ScriptMode::Batches
    }

    /// SSMS goes on with the next batch after an error.
    fn script_defaults(&self) -> dbine_driver::ScriptDefaults {
        dbine_driver::ScriptDefaults {
            continue_on_error: true,
            confirm_unsafe_dml: true,
        }
    }

    /// `SET IMPLICIT_TRANSACTIONS ON`, `@@TRANCOUNT` / `XACT_STATE()`.
    fn supports_manual_transactions(&self) -> bool {
        true
    }

    fn script_separator(&self) -> &'static str {
        "GO"
    }

    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(security::spec(self.variant))
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        security::script(self.variant, action)
    }
    fn supports_map_login(&self) -> bool {
        security::supports_map_login(self.variant)
    }

    /// sp_configure, trace flags, ALTER DATABASE (SCOPED CONFIGURATION);
    /// Babelfish's own options (see `settings`).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(self.variant, changes)
    }
    fn map_login_script(
        &self,
        login: &str,
        user: &str,
        default_schema: Option<&str>,
    ) -> Result<String> {
        security::map_login(self.variant, login, user, default_schema)
    }

    fn schema_spec(&self) -> Option<dbine_driver::SchemaSpec> {
        Some(security::schema_spec(self.variant))
    }

    fn create_schema_script(
        &self,
        _database: Option<&str>,
        name: &str,
        owner: Option<&str>,
    ) -> Result<String> {
        security::create_schema(self.variant, name, owner)
    }

    fn drop_schema_script(
        &self,
        _database: Option<&str>,
        name: &str,
        cascade: bool,
    ) -> Result<String> {
        security::drop_schema(self.variant, name, cascade)
    }

    /// SQL Server (and Managed Instance) only: Azure SQL Database's backups
    /// are the service's, and Fabric and Babelfish have no BACKUP.
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        (self.variant == Variant::SqlServer).then(backup::spec)
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        match self.variant {
            Variant::SqlServer => backup::script(action),
            Variant::AzureSql => Err(Error::Unsupported(
                "Azure SQL Database hace sus propios backups: se restauran a un momento dado desde el portal o la API de Azure".into(),
            )),
            _ => Err(Error::Unsupported("este motor no tiene backups propios".into())),
        }
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        Ok(Box::new(self.open(cfg, database).await?))
    }
}

impl SqlServerDriver {
    async fn open(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<SqlServerSession> {
        let login = variant::login(cfg, self.variant).await?;
        let config = build_config(cfg, database, self.variant, login)?;
        let named = cfg.option(variant::HOST_NAME_IN_CERTIFICATE).is_some();
        let probe = (self.variant == Variant::SqlServer && !legacy_tls_on(cfg, self.variant))
            .then(|| config.clone());
        let pin = config.get_legacy_tls_pin().cloned();
        let (client, config) = match connect_routed(config, named).await {
            Ok(c) => c,
            Err(e) => {
                return Err(pin_error(
                    pin.as_ref(),
                    explain_connect_error(e, probe.as_ref()).await,
                ))
            }
        };
        let cancel = Arc::new(std::sync::Mutex::new(CancelTarget {
            attention: client.cancel_handle(),
            backend: None,
        }));
        let mut s = SqlServerSession {
            client,
            config,
            spid: 0,
            variant: self.variant,
            cancelled: Arc::default(),
            cancel,
            profiler: None,
            database: None,
            autocommit: true,
            vector_catalog: None,
            browse_f16: Vec::new(),
            mode_pending: None,
            setup: cfg.option(SESSION_SETUP) == Some("true"),
        };
        let rows = s.rows("SELECT CAST(@@SPID AS int)", &[]).await?;
        s.spid = rows.first().and_then(|r| r.get::<i32, _>(0)).unwrap_or(0);
        s.arm_cancel().await.map_err(err)?;
        Ok(s)
    }
}

/// Connect, following an Azure SQL redirect to another node. The node is
/// dialed directly and its certificate names it, so the name checked becomes
/// the node's, unless the user set `HostNameInCertificate` (`named`).
async fn connect_routed(
    config: Config,
    named: bool,
) -> tiberius::Result<(Client<Compat<TcpStream>>, Config)> {
    match connect_once(config.clone()).await {
        Err(tiberius::error::Error::Routing { host, port }) => {
            let mut c = config;
            c.host(&host);
            c.port(port);
            if !named {
                c.hostname_in_certificate(&host);
            }
            Ok((connect_once(c.clone()).await?, c))
        }
        other => Ok((other?, config)),
    }
}

/// How long the server has to accept the TCP connection, per attempt.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
/// Attempts when the server doesn't answer at all (a dropped packet, a slow
/// name lookup): a transient blip shouldn't fail the connection.
const CONNECT_ATTEMPTS: u32 = 2;

async fn connect_once(config: Config) -> tiberius::Result<Client<Compat<TcpStream>>> {
    let mut attempt = 1;
    let tcp = loop {
        // `connect_named` asks the SQL Browser for the port when the host
        // names an instance (host\INSTANCE); otherwise it connects straight
        // away, to every address of the host at once (`multi_subnet_failover`).
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect_named(&config)).await {
            Ok(Ok(tcp)) => break tcp,
            Ok(Err(e)) => return Err(unreachable(&config, e)),
            Err(_) if attempt < CONNECT_ATTEMPTS => attempt += 1,
            Err(_) => {
                return Err(tiberius::error::Error::Io {
                    kind: std::io::ErrorKind::TimedOut,
                    message: no_answer(&config),
                })
            }
        }
    };
    tcp.set_nodelay(true)?;
    Client::connect(config, tcp.compat_write()).await
}

/// The OS's reason for not reaching the server, in Spanish and naming it.
/// The kind says what happened (`connect_error` classifies by it): refused
/// and unreachable keep theirs, a name that doesn't resolve is `NotFound`.
fn unreachable(config: &Config, e: tiberius::error::Error) -> tiberius::error::Error {
    use std::io::ErrorKind as K;
    let addr = config.get_addr();
    let (kind, message) = match &e {
        tiberius::error::Error::Io { kind: K::ConnectionRefused, .. } => (
            K::ConnectionRefused,
            format!("el servidor {addr} rechazó la conexión: no hay un SQL Server escuchando en ese puerto (revisá el puerto y que el servicio esté iniciado)"),
        ),
        // A name that doesn't resolve: NotFound from tiberius, or the
        // resolver's own error (its kind varies by OS).
        tiberius::error::Error::Io { kind, message } if *kind == K::NotFound || message.contains("failed to lookup address") => {
            (K::NotFound, format!("no se encontró el servidor {addr}: revisá el nombre del host"))
        }
        tiberius::error::Error::Io { kind: k @ (K::HostUnreachable | K::NetworkUnreachable), .. } => {
            (*k, format!("no hay ruta hasta el servidor {addr}: revisá la red o la VPN"))
        }
        _ => return e,
    };
    tiberius::error::Error::Io { kind, message }
}

fn no_answer(config: &Config) -> String {
    format!(
        "el servidor {} no respondió ({} intentos de {} s). Revisá que esté encendido y que la red, el firewall o la VPN permitan llegar a ese puerto",
        config.get_addr(),
        CONNECT_ATTEMPTS,
        CONNECT_TIMEOUT.as_secs()
    )
}

fn connect_error(e: tiberius::error::Error) -> Error {
    match &e {
        // 18456: login failed.
        tiberius::error::Error::Server(t) if t.code() == 18456 => Error::AuthFailed(t.message().to_string()),
        // 18452: a Windows login from a domain the server doesn't trust.
        tiberius::error::Error::Server(t) if t.code() == 18452 => Error::AuthFailed(format!(
            "{} El servidor no reconoce la cuenta de Windows: revisá que la computadora o el usuario sean del dominio \
             (o de uno de confianza) y que el host sea el nombre del servidor en el dominio.",
            t.message()
        )),
        // Kerberos on macOS and Linux: no ticket, an expired one, or no KDC.
        #[cfg(unix)]
        tiberius::error::Error::Gssapi(m) => Error::AuthFailed(kerberos_hint(m)),
        tiberius::error::Error::Server(t) => Error::connect_failed(server_refusal(t.code(), t.message())),
        // The network's own message (or ours, for a timeout), without
        // tiberius' English prefix.
        tiberius::error::Error::Io { kind, message } => {
            let kind = match *kind {
                std::io::ErrorKind::NotFound => ConnectFailureKind::Dns,
                k => match dbine_driver::error::classify_io_kind(k) {
                    ConnectFailureKind::Unknown => dbine_driver::error::classify_message(message),
                    known => known,
                },
            };
            Error::connect_failed(ConnectFailure::new(kind, message.clone()))
        }
        // The server answered with TLS 1.0/1.1: never retried on its own
        // (a man in the middle could make TLS 1.2 fail on purpose); the app
        // asks and stores the user's yes on the connection.
        tiberius::error::Error::TlsVersion {
            server_version,
            message,
        } => legacy_only(*server_version, message),
        tiberius::error::Error::Tls(m) => {
            let kind = match dbine_driver::error::classify_message(m) {
                ConnectFailureKind::TlsUntrusted => ConnectFailureKind::TlsUntrusted,
                _ => ConnectFailureKind::Tls,
            };
            let message = if kind == ConnectFailureKind::TlsUntrusted {
                format!(
                    "{e}. No se pudo verificar el certificado del servidor: indicá su CA en ServerCertificate, \
                     revisá HostNameInCertificate o, si confiás en la red, marcá TrustServerCertificate."
                )
            } else {
                e.to_string()
            };
            Error::connect_failed(ConnectFailure::new(kind, message))
        }
        _ => Error::connect_failed(ConnectFailure::from_message(e.to_string())),
    }
}

/// A connect that failed on the legacy TLS path's certificate pin: the
/// TlsPinChanged failure (both fingerprints, the presented one as data).
fn pin_error(pin: Option<&tiberius::CertPin>, e: Error) -> Error {
    match pin.and_then(tiberius::CertPin::mismatch) {
        Some((pinned, presented)) => dbine_tls::pin_changed(&pinned, &presented),
        None => e,
    }
}

/// A server that only speaks TLS 1.0/1.1, with the code the app asks on.
fn legacy_only(server_version: Option<u32>, detail: &str) -> Error {
    Error::connect_failed(
        ConnectFailure::new(
            ConnectFailureKind::Tls,
            format!(
                "Este servidor ({}) solo acepta TLS 1.0 o 1.1, versiones inseguras que DBine no usa sin tu permiso. \
                 Para conectar igual, activá «Permitir TLS antiguo (1.0/1.1) para servidores viejos» en la conexión; \
                 mejor aún, actualizá el servidor a TLS 1.2 (SQL Server 2012 SP4 o KB3135244). Detalle: {detail}",
                server_label(server_version)
            ),
        )
        .with_code(LEGACY_TLS_ONLY),
    )
}

/// A TLS handshake that failed without saying why: a dropped connection,
/// a `handshake_failure` alert. An old server's usual answer to rustls'
/// TLS 1.2-only suites, and also many other things.
fn unexplained_tls_failure(e: &tiberius::error::Error) -> bool {
    use std::io::ErrorKind as K;
    match e {
        tiberius::error::Error::Tls(m) => {
            dbine_driver::error::classify_message(m) != ConnectFailureKind::TlsUntrusted
        }
        tiberius::error::Error::Io { kind, .. } => matches!(
            kind,
            K::UnexpectedEof | K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe
        ),
        _ => false,
    }
}

/// [`connect_error`], and for a SQL Server connection without legacy TLS
/// whose handshake failed unexplained (`probe`: its config), whether the
/// server only speaks TLS 1.0/1.1 (`legacy_probe`): then the failure says
/// so, for the app to ask. It never connects with TLS 1.0 by itself.
async fn explain_connect_error(e: tiberius::error::Error, probe: Option<&Config>) -> Error {
    if let Some(config) = probe.filter(|_| unexplained_tls_failure(&e)) {
        if let Some(version) = legacy_probe::old_tls_only(config).await {
            return legacy_only(Some(version), &e.to_string());
        }
    }
    connect_error(e)
}

/// A server's refusal to log in, classified by its error number.
fn server_refusal(code: u32, message: &str) -> ConnectFailure {
    let kind = match code {
        // Azure SQL: "Client with IP address '…' is not allowed to access
        // the server" (its firewall).
        40615 => ConnectFailureKind::Firewall,
        // Azure SQL: "Cannot open server '…' requested by the login": the
        // login names another server (user@server) or doesn't exist there.
        40532 => ConnectFailureKind::Auth,
        // 40613 (database unavailable, Azure moving it) and the rest: the
        // number tells the app, the kind doesn't.
        _ => dbine_driver::error::classify_message(message),
    };
    let mut f = ConnectFailure::new(kind, message).with_code(code);
    f.client_ip = dbine_driver::error::client_ip_in(message);
    f
}

/// A GSSAPI failure, explained: what usually fixes it comes first, the
/// library's own text after.
#[cfg(unix)]
fn kerberos_hint(gss: &str) -> String {
    let lower = gss.to_ascii_lowercase();
    let what = if lower.contains("no kerberos credentials")
        || lower.contains("no credentials")
        || lower.contains("credentials cache")
        || lower.contains("expired")
    {
        "no hay un ticket de Kerberos vigente"
    } else if lower.contains("server not found")
        || lower.contains("unknown server")
        || lower.contains("not found in kerberos database")
    {
        "el dominio no conoce el servicio MSSQLSvc de ese servidor (usá el nombre completo del host, no la IP ni un alias)"
    } else if lower.contains("realm") || lower.contains("kdc") {
        "no se pudo llegar al controlador de dominio (KDC)"
    } else {
        "falló Kerberos"
    };
    let fix = if cfg!(target_os = "macos") {
        "Pedí un ticket con «kinit usuario@DOMINIO» en la Terminal o con la app Ticket Viewer, y revisá que el Mac vea la red del dominio."
    } else {
        "Pedí un ticket con «kinit usuario@DOMINIO» (klist muestra el actual) y revisá /etc/krb5.conf y que la red llegue al dominio."
    };
    format!("Windows (Kerberos): {what}. {fix} Detalle: {gss}")
}

/// A statement's failure: the server's own message when there is one. A
/// connection tiberius won't use anymore is a connection error, so the app
/// drops the session and the next call opens a new one.
fn err(e: tiberius::error::Error) -> Error {
    match &e {
        tiberius::error::Error::Server(t) => Error::Query(t.message().to_string()),
        // The server acknowledged the interrupter's attention.
        tiberius::error::Error::Cancelled => Error::Cancelled,
        _ if is_desync(&e) => Error::Connect(format!("se perdió la conexión con el servidor: {e}")),
        _ => Error::Query(e.to_string()),
    }
}

/// tiberius refuses every command on a connection it can't trust anymore:
/// one a command timeout left half-read ("out of sync"), or one a cancelled
/// multi-packet write left with half a message on the wire ("cancelled
/// write"). The refusal comes before anything is sent, so the command can
/// go again on a new connection.
fn is_desync(e: &tiberius::error::Error) -> bool {
    matches!(e, tiberius::error::Error::Protocol(m) if m.contains("can no longer be used"))
}

fn build_config(
    cfg: &ConnectionConfig,
    database: Option<&str>,
    variant: Variant,
    login: Login,
) -> Result<Config> {
    let mut c = Config::new();
    let (host, instance, port) = parse_host(&cfg.host, cfg.port_or(DEFAULT_PORT));
    c.host(host);
    c.port(port);
    if let Some(i) = instance {
        c.instance_name(i);
    }
    let db = database.filter(|d| !d.is_empty()).unwrap_or(&cfg.database);
    if !db.is_empty() {
        c.database(db);
    }
    c.application_name("DBine");
    // Every address of the host at once: one that doesn't answer (an IPv6
    // route that goes nowhere, a stale record) doesn't use up the timeout.
    c.multi_subnet_failover(true);
    // Bigger packets for bulk loads; the server may answer with less.
    c.packet_size(transfer::PACKET_SIZE);
    // tiberius 0.13 cuts commands at 30 s and the connection is unusable
    // afterwards. Long queries are the user's to cancel.
    c.command_timeout(None);
    let tls = tls_settings(cfg, variant, matches!(login, Login::Token(_)))?;
    c.encryption(tls.level);
    // tiberius panics when a CA is given with `trust_cert`: the skip wins.
    if tls.trust {
        c.trust_cert();
    } else if let Some(ca) = &tls.ca {
        c.trust_cert_ca(ca);
    }
    if let Some(name) = &tls.server_name {
        c.hostname_in_certificate(name);
    }
    if legacy_tls_on(cfg, variant) {
        if !LEGACY_TLS_BUILT_IN {
            return Err(Error::Connect(
                "Esta conexión usa TLS antiguo (1.0/1.1) y este componente de SQL Server no lo incluye: \
                 actualizá DBine para que descargue el que lo permite, o desactivá la opción."
                    .into(),
            ));
        }
        c.legacy_tls(true);
        // Trusted without validation (Mandatory + TrustServerCertificate):
        // pinned on first use, as the rustls-based drivers do.
        if tls.trust && tls.level == EncryptionLevel::Required {
            c.legacy_tls_pin(tiberius::CertPin::new(dbine_tls::pin_of(cfg)));
        }
    }
    if cfg.read_only {
        c.readonly(true);
    }
    // `vector` columns as their own TDS type (SQL Server 2025, Azure SQL),
    // so every result says which columns hold vectors and their dimensions.
    // Servers without vectors ignore it; legacy-TLS servers are too old.
    c.vector_support(vectors(variant) && !legacy_tls_on(cfg, variant));
    c.authentication(auth_method(login)?);
    Ok(c)
}

/// The variants whose engine has the `vector` type: SQL Server 2025 and
/// Azure SQL (not a Fabric warehouse nor Babelfish).
fn vectors(v: Variant) -> bool {
    matches!(v, Variant::SqlServer | Variant::AzureSql)
}

/// Whether this build negotiates TLS 1.0/1.1 (the `sqlserver_legacy` host,
/// and builds with every driver in one process).
pub const LEGACY_TLS_BUILT_IN: bool = cfg!(feature = "legacy-tls");

/// The [`ConnectFailure::code`] of a server that only speaks TLS 1.0/1.1:
/// the app asks the user once and, on yes, turns on `LegacyTls` for that
/// connection and connects again. Without that stored consent a failed
/// TLS 1.2 handshake never leads to a TLS 1.0 attempt.
pub const LEGACY_TLS_ONLY: &str = "TLS_LEGACY_ONLY";

/// The connection turned on legacy TLS (SQL Server only).
fn legacy_tls_on(cfg: &ConnectionConfig, v: Variant) -> bool {
    v == Variant::SqlServer && cfg.option(variant::LEGACY_TLS) == Some("true")
}

/// "SQL Server 2012, 11.0.2100" from a PRELOGIN version (major, minor and
/// build, high byte first).
fn server_label(version: Option<u32>) -> String {
    let Some(v) = version else {
        return "SQL Server".into();
    };
    let (major, minor, build) = (v >> 24, (v >> 16) & 0xff, v & 0xffff);
    let name = match (major, minor) {
        (8, _) => "2000",
        (9, _) => "2005",
        (10, 50) => "2008 R2",
        (10, _) => "2008",
        (11, _) => "2012",
        (12, _) => "2014",
        (13, _) => "2016",
        (14, _) => "2017",
        (15, _) => "2019",
        (16, _) => "2022",
        (17, _) => "2025",
        _ => return format!("SQL Server {major}.{minor}.{build}"),
    };
    format!("SQL Server {name}, {major}.{minor}.{build}")
}

/// What the connection's TLS options ask of tiberius.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Tls {
    level: EncryptionLevel,
    /// Accept any certificate (`trust_cert`).
    trust: bool,
    /// A certificate or CA trusted on top of the system's (`trust_cert_ca`).
    ca: Option<String>,
    /// The name the certificate must carry, when it isn't the host dialed.
    server_name: Option<String>,
}

/// The connection's `Encrypt`, `TrustServerCertificate`, `ServerCertificate`
/// and `HostNameInCertificate`. A connection saved before these options
/// existed reads them from its `encrypt` / `trust_server_certificate` pair
/// (the fields' legacy tables), which gives what it did before:
/// ff and ft `Optional`, tf `Mandatory`, tt `Mandatory` with
/// `TrustServerCertificate`.
fn tls_settings(cfg: &ConnectionConfig, v: Variant, token: bool) -> Result<Tls> {
    let explicit = cfg
        .option(variant::HOST_NAME_IN_CERTIFICATE)
        .map(str::trim)
        .filter(|n| !n.is_empty());
    // Through an SSH tunnel the client dials 127.0.0.1: the certificate
    // must still name the real server.
    let tunnelled = {
        let (real, _, _) = parse_host(cfg.tls_server_name(), DEFAULT_PORT);
        let (dialed, _, _) = parse_host(cfg.host.trim(), DEFAULT_PORT);
        (real != dialed).then_some(real)
    };
    let server_name = explicit.or(tunnelled).map(str::to_string);
    let Some(encrypt) = variant::encrypt_field(v) else {
        // Fabric: always encrypted and verified.
        return Ok(Tls {
            level: EncryptionLevel::Required,
            trust: false,
            ca: None,
            server_name,
        });
    };
    let mut mode = cfg.tls_value(&encrypt).unwrap_or("Mandatory");
    // Entra ID tokens only travel encrypted, and Azure SQL refuses plain
    // TDS: `Optional` goes up to `Mandatory`.
    if mode.eq_ignore_ascii_case("Optional") && (token || v.forces_encryption()) {
        mode = "Mandatory";
    }
    let trust = variant::trust_field(v).is_some_and(|f| cfg.tls_value(&f) == Some("true"));
    let ca = cfg
        .option(variant::SERVER_CERTIFICATE)
        .map(str::trim)
        .filter(|p| !p.is_empty() && v != Variant::AzureSql)
        .map(str::to_string);
    Ok(match mode.to_ascii_lowercase().as_str() {
        // TLS only wraps the login packet and, as ODBC's Encrypt=no, the
        // certificate isn't checked (SQL Server's auto-generated one is
        // self-signed and too old for rustls). Babelfish without SSL
        // configured refuses even that: plain TDS.
        "optional" => Tls {
            level: if v == Variant::Babelfish {
                EncryptionLevel::NotSupported
            } else {
                EncryptionLevel::Off
            },
            trust: true,
            ca: None,
            server_name,
        },
        "mandatory" => Tls {
            level: EncryptionLevel::Required,
            trust,
            ca: if trust { None } else { ca },
            server_name,
        },
        // As in ODBC, Strict always verifies: TrustServerCertificate
        // doesn't apply.
        "strict" if v != Variant::Babelfish => Tls {
            level: EncryptionLevel::Strict,
            trust: false,
            ca,
            server_name,
        },
        _ => {
            return Err(Error::Connect(format!(
            "Encrypt: «{mode}» no es un valor que este motor acepte (Optional, Mandatory o Strict)"
        )))
        }
    })
}

fn auth_method(login: Login) -> Result<AuthMethod> {
    Ok(match login {
        Login::Sql { user, password } => AuthMethod::sql_server(user, password),
        Login::Token(t) => AuthMethod::aad_token(t),
        Login::Integrated => AuthMethod::Integrated,
        // NTLMv2 on every OS (vendor/tiberius PATCHES.md: winauth off Windows too).
        Login::Windows { user, password } => AuthMethod::windows(user, password),
    })
}

/// "host\INSTANCE" or "host,port" as SQL Server tools accept them.
fn parse_host(host: &str, port: u16) -> (&str, Option<&str>, u16) {
    let host = if host.is_empty() { "localhost" } else { host };
    let (host, instance) = match host.split_once('\\') {
        Some((h, i)) => (h, Some(i)),
        None => (host, None),
    };
    match host.split_once(',') {
        Some((h, p)) => (h, instance, p.trim().parse().unwrap_or(port)),
        None => (host, instance, port),
    }
}

/// A result cell: a geometry / geography column's value (SQL Server's own
/// serialization) goes whole, for the map view; anything else as [`cell`].
pub(crate) fn spatial_cell(data: ColumnData<'static>, spatial: bool) -> serde_json::Value {
    match data {
        ColumnData::Binary(Some(b)) if spatial => json_spatial_bytes(&b),
        d => cell(d),
    }
}

/// A `vector` column's cell: its binary form as JSON-array text, whole.
pub(crate) fn vector_cell(data: ColumnData<'static>) -> serde_json::Value {
    match data {
        ColumnData::Binary(Some(b)) => match vector::decode(&b) {
            Some(t) => t.into(),
            None => json_bytes(&b),
        },
        d => cell(d),
    }
}

pub(crate) fn cell(data: ColumnData<'static>) -> serde_json::Value {
    use serde_json::Value;
    fn opt<T>(v: Option<T>, f: impl FnOnce(T) -> Value) -> Value {
        v.map_or(Value::Null, f)
    }
    fn chrono_of<T: for<'a> FromSql<'a>>(
        d: &ColumnData<'static>,
        fmt: impl FnOnce(T) -> String,
    ) -> Value {
        match T::from_sql(d) {
            Ok(Some(v)) => fmt(v).into(),
            Ok(None) => Value::Null,
            Err(e) => format!("<{e}>").into(),
        }
    }
    match data {
        ColumnData::U8(v) => opt(v, |x| x.into()),
        ColumnData::I16(v) => opt(v, |x| x.into()),
        ColumnData::I32(v) => opt(v, |x| x.into()),
        ColumnData::I64(v) => opt(v, json_i64),
        ColumnData::F32(v) => opt(v, |x| json_f64(x as f64)),
        ColumnData::F64(v) => opt(v, json_f64),
        ColumnData::Bit(v) => opt(v, Value::Bool),
        ColumnData::String(v) => opt(v, |s| s.into_owned().into()),
        ColumnData::Guid(v) => opt(v, |g| g.to_string().to_uppercase().into()),
        ColumnData::Binary(v) => opt(v, |b| json_bytes(&b)),
        ColumnData::Numeric(v) => opt(v, |n| n.to_string().into()),
        ColumnData::Xml(v) => opt(v, |x| x.to_string().into()),
        d @ (ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_)) => {
            chrono_of::<chrono::NaiveDateTime>(&d, |v| v.format("%Y-%m-%d %H:%M:%S%.f").to_string())
        }
        d @ ColumnData::Date(_) => {
            chrono_of::<chrono::NaiveDate>(&d, |v| v.format("%Y-%m-%d").to_string())
        }
        d @ ColumnData::Time(_) => {
            chrono_of::<chrono::NaiveTime>(&d, |v| v.format("%H:%M:%S%.f").to_string())
        }
        d @ ColumnData::DateTimeOffset(_) => {
            chrono_of::<chrono::DateTime<chrono::FixedOffset>>(&d, |v| {
                v.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string()
            })
        }
    }
}

/// A single-column result set that carries a plan while explaining.
fn is_plan_column(variant: Variant, name: &str) -> bool {
    match variant {
        // The plan, then the batch's parsing time under an unnamed column.
        Variant::Babelfish => name == babelfish::PLAN_COLUMN || name.is_empty(),
        _ => name == plan::SHOWPLAN_COLUMN,
    }
}

/// The object id of `@P1` in schema `@P2` (empty: the caller's default
/// schema, as `OBJECT_ID()` resolves a bare name), from the catalog views.
/// `OBJECT_ID()` itself waits for a schema lock another session holds on
/// the object, even under READ UNCOMMITTED (issue #123).
pub(crate) const OBJECT_BY_NAME: &str = "(SELECT o.object_id FROM sys.objects o
       JOIN sys.schemas s ON s.schema_id = o.schema_id
      WHERE o.name = @P1 AND s.name = COALESCE(NULLIF(@P2, N''), SCHEMA_NAME()))";

/// A structure read that doesn't wait for other sessions' schema locks
/// ([`SqlServerSession::catalog_rows`]), on SQL Server and Azure SQL.
/// Babelfish's catalogs are PostgreSQL's, which don't wait, and Fabric runs
/// snapshot isolation only: both keep the query as it is.
fn catalog_sql(v: Variant, sql: &str) -> std::borrow::Cow<'_, str> {
    match v {
        Variant::SqlServer | Variant::AzureSql => {
            format!("SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;\n{sql}").into()
        }
        Variant::Fabric | Variant::Babelfish => sql.into(),
    }
}

impl SqlServerSession {
    /// Rows of a catalog query with string parameters.
    /// Catalog reads depend on no session state, so a broken connection is
    /// replaced and the read retried.
    async fn rows(&mut self, sql: &str, params: &[&str]) -> Result<Vec<Row>> {
        self.settle().await?;
        match self.try_rows(sql, params).await {
            Err(e) if is_desync(&e) => {
                self.reconnect().await?;
                self.try_rows(sql, params).await.map_err(err)
            }
            other => other.map_err(err),
        }
    }

    /// Rows of a structure read the explorer waits on (objects, schemas,
    /// columns, definitions, the whole schema), under READ UNCOMMITTED for
    /// that call only. Another session's open transaction with DDL (an ETL
    /// creating or altering tables) otherwise holds the catalog until the
    /// app's time limit cuts the read (issue #123). `rows` runs through
    /// sp_executesql, so the session's own level is back when it ends.
    async fn catalog_rows(&mut self, sql: &str, params: &[&str]) -> Result<Vec<Row>> {
        let sql = catalog_sql(self.variant, sql);
        self.rows(&sql, params).await
    }

    /// `sql` (a catalog query on `sys.columns c`) with each vector column's
    /// dimensions and element type in place of its precision and scale,
    /// where the server describes them (SQL Server 2025, Azure SQL); as is
    /// elsewhere.
    pub(crate) async fn vector_shape(&mut self, sql: &str) -> String {
        if self.has_vector_catalog().await {
            sql.replace(vector::PRECISION_SCALE, vector::SHAPE)
        } else {
            sql.to_string()
        }
    }

    /// Whether `sys.columns` describes vector columns, asked once.
    async fn has_vector_catalog(&mut self) -> bool {
        if self.vector_catalog.is_none() {
            let has = vectors(self.variant)
                && self
                    .rows(vector::CATALOG_SQL, &[])
                    .await
                    .ok()
                    .and_then(|r| r.first().and_then(|r| r.get::<bool, _>(0)))
                    .unwrap_or(false);
            self.vector_catalog = Some(has);
        }
        self.vector_catalog == Some(true)
    }

    /// The float16 vector columns of the table `sql` browses (the browse
    /// query, filtered or sorted or not), as (name, dimensions). Version 1
    /// of the vector feature carries float32 only: a float16 vector (a
    /// preview type) arrives as `varchar(max)` JSON text, so the table's
    /// catalog says which of those columns are vectors. Empty for any other
    /// query, and where the server has no vectors.
    async fn browsed_float16(&mut self, sql: &str) -> Vec<(String, u32)> {
        let Some(table) = vector::browsed_table(sql) else {
            return Vec::new();
        };
        if !self.has_vector_catalog().await {
            return Vec::new();
        }
        self.rows(vector::FLOAT16_COLUMNS_SQL, &[&table])
            .await
            .map(|rows| {
                rows.iter()
                    .filter_map(|r| {
                        let name = r.get::<&str, _>(0)?.to_string();
                        let dims = u32::try_from(r.get::<i32, _>(1)?).ok()?;
                        Some((name, dims))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn try_rows(&mut self, sql: &str, params: &[&str]) -> tiberius::Result<Vec<Row>> {
        let p: Vec<&dyn tiberius::ToSql> =
            params.iter().map(|s| s as &dyn tiberius::ToSql).collect();
        self.client.query(sql, &p).await?.into_first_result().await
    }

    /// A new connection with the config the session logged in with. Not for
    /// a session with an "on connect" setup: that one fails with a
    /// connection error, so the app replaces it and runs the setup again.
    async fn reconnect(&mut self) -> Result<()> {
        if self.setup {
            return Err(Error::Connect(SETUP_LOST.into()));
        }
        let pin = self.config.get_legacy_tls_pin().cloned();
        self.client = connect_once(self.config.clone())
            .await
            .map_err(|e| pin_error(pin.as_ref(), connect_error(e)))?;
        // A new connection runs statements: no PARSEONLY or SHOWPLAN there.
        self.mode_pending = None;
        let rows = self
            .try_rows("SELECT CAST(@@SPID AS int)", &[])
            .await
            .map_err(err)?;
        self.spid = rows.first().and_then(|r| r.get::<i32, _>(0)).unwrap_or(0);
        self.arm_cancel().await.map_err(err)?;
        // What the tab sees stays true: the database it followed and its
        // manual-transaction mode (the transaction itself is gone).
        let mut restore = Vec::new();
        if let Some(db) = &self.database {
            restore.push(format!("USE [{}]", db.replace(']', "]]")));
        }
        if !self.autocommit {
            restore.push("SET IMPLICIT_TRANSACTIONS ON".into());
        }
        for sql in restore {
            let run = async {
                self.client
                    .simple_query(sql.as_str())
                    .await?
                    .into_results()
                    .await
            };
            if let Err(e) = run.await {
                tracing::debug!("could not restore `{sql}` after reconnecting: {e}");
            }
        }
        Ok(())
    }

    /// A batch whose results don't matter (SET, COMMIT…).
    async fn batch(&mut self, sql: &str) -> Result<()> {
        self.settle().await?;
        let sent = self.client.simple_query(sql).await;
        if matches!(&sent, Err(e) if is_desync(e)) {
            drop(sent);
            return Err(self.lost_connection().await);
        }
        sent.map_err(err)?.into_results().await.map_err(err)?;
        Ok(())
    }

    /// Point the interrupter at the current connection.
    async fn arm_cancel(&mut self) -> tiberius::Result<()> {
        let backend = if self.variant == Variant::Babelfish {
            let rows = self.try_rows(BABELFISH_LOGIN_TIME, &[]).await?;
            rows.first()
                .and_then(|r| text(r, 0))
                .map(|t| (self.spid, t))
        } else {
            None
        };
        *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = CancelTarget {
            attention: self.client.cancel_handle(),
            backend,
        };
        Ok(())
    }

    /// A user statement found the connection broken: a new one is opened for
    /// the next run, but the statement is not retried, since the tab's
    /// transaction, #temp tables, USE and SET are gone.
    async fn lost_connection(&mut self) -> Error {
        match self.reconnect().await {
            Ok(()) => Error::Query(
                "La conexión con el servidor había quedado inutilizable y se abrió una nueva. \
                 Se perdió el estado de la sesión anterior (transacción abierta, tablas #temp y SET): \
                 volvé a ejecutar."
                    .into(),
            ),
            Err(re) => re,
        }
    }
}

/// The online databases, by name, with what decides whether the explorer
/// shows them: the login's access and the engine edition.
const DATABASES_SQL: &str =
    "SELECT name, CAST(database_id AS int), CAST(HAS_DBACCESS(name) AS int),
       CAST(SERVERPROPERTY('EngineEdition') AS int)
  FROM sys.databases
 WHERE state_desc = 'ONLINE'
 ORDER BY name";

struct DatabaseRow {
    name: String,
    id: i32,
    /// `HAS_DBACCESS`: 1, 0, or NULL.
    access: Option<i32>,
}

/// Engines with no cross-database access (EngineEdition 5 Azure SQL
/// Database, 6 Synapse dedicated pool, 11 Synapse serverless, 12 SQL
/// database in Fabric): `HAS_DBACCESS` only says yes for the connection's
/// own database, even for the server admin, while `sys.databases` (in
/// `master`) already lists only the databases the login may see. Every one
/// of them is opened on a connection of its own that logs into it. The
/// Fabric warehouse driver keeps the access check.
fn database_scoped(variant: Variant, edition: i32) -> bool {
    variant != Variant::Fabric && matches!(edition, 5 | 6 | 11 | 12)
}

/// The databases the explorer lists, user databases first and the system
/// ones last, each group by name (`rows` come sorted by name). On SQL
/// Server the system databases are ids 1–4; on the database-scoped engines
/// only `master` is, whatever ids the rest have.
fn visible_databases(rows: Vec<DatabaseRow>, scoped: bool) -> Vec<String> {
    let mut dbs: Vec<(bool, String)> = rows
        .into_iter()
        .filter(|d| scoped || d.access == Some(1))
        .map(|d| {
            (
                if scoped {
                    d.name.eq_ignore_ascii_case("master")
                } else {
                    d.id <= 4
                },
                d.name,
            )
        })
        .collect();
    dbs.sort_by_key(|(system, _)| *system);
    dbs.into_iter().map(|(_, name)| name).collect()
}

/// Text for a `--` comment line: a server-controlled name can't end the
/// comment and turn the rest of the line into a statement. Line breaks
/// (CR, LF, NEL, U+2028/U+2029) and other control characters become `?`.
pub(crate) fn comment_text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                '?'
            } else {
                c
            }
        })
        .collect()
}

fn text(r: &Row, i: usize) -> Option<String> {
    r.try_get::<&str, _>(i).ok().flatten().map(str::to_string)
}

#[async_trait]
impl Session for SqlServerSession {
    /// The certificate pinned on first use on the legacy TLS path (the
    /// rustls path doesn't pin: tiberius' own verifier accepts any
    /// certificate with TrustServerCertificate).
    fn tls_pin_seen(&self) -> Option<String> {
        self.config.get_legacy_tls_pin()?.first_seen()
    }
    async fn server_version(&mut self) -> Result<String> {
        let rows = self
            .rows("SELECT CAST(@@VERSION AS nvarchar(4000))", &[])
            .await?;
        let v = rows.first().and_then(|r| text(r, 0)).unwrap_or_default();
        Ok(v.lines().next().unwrap_or("SQL Server").trim().to_string())
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let rows = self.rows(DATABASES_SQL, &[]).await?;
        let edition = rows.first().and_then(|r| r.get::<i32, _>(3)).unwrap_or(0);
        let dbs = rows
            .iter()
            .filter_map(|r| {
                Some(DatabaseRow {
                    name: text(r, 0)?,
                    id: r.get::<i32, _>(1).unwrap_or(0),
                    access: r.get::<i32, _>(2),
                })
            })
            .collect();
        Ok(visible_databases(
            dbs,
            database_scoped(self.variant, edition),
        ))
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let rows = self
            .catalog_rows(
                "SELECT RTRIM(o.type), s.name, o.name, OBJECT_NAME(o.parent_object_id)
                   FROM sys.objects o
                   JOIN sys.schemas s ON s.schema_id = o.schema_id
                  WHERE o.is_ms_shipped = 0
                    AND o.type IN ('U','V','P','PC','FN','IF','TF','FS','FT','TR')
                  ORDER BY s.name, o.name",
                &[],
            )
            .await?;
        let mut objects: Vec<DbObject> = rows
            .iter()
            .filter_map(|r| {
                let kind = match text(r, 0)?.as_str() {
                    "U" => kinds::TABLE,
                    "V" => kinds::VIEW,
                    "P" | "PC" => kinds::PROCEDURE,
                    "TR" => kinds::TRIGGER,
                    _ => kinds::FUNCTION,
                };
                Some(DbObject {
                    kind: kind.into(),
                    schema: text(r, 1),
                    name: text(r, 2)?,
                    parent: if kind == kinds::TRIGGER {
                        text(r, 3)
                    } else {
                        None
                    },
                })
            })
            .collect();
        objects.extend(structure::list_objects(self).await);
        Ok(objects)
    }

    /// The same objects as `list_objects`, a page at a time from the
    /// catalog (`objects_page`).
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        objects_page::page(self, query).await
    }

    async fn list_schemas(&mut self) -> Result<Option<Vec<dbine_driver::SchemaInfo>>> {
        let rows = self
            .catalog_rows(&security::list_schemas_sql(self.variant), &[])
            .await?;
        Ok(Some(
            rows.iter()
                .filter_map(|r| {
                    Some(dbine_driver::SchemaInfo {
                        name: text(r, 0)?,
                        system: r.get::<i32, _>(1).unwrap_or(0) == 1,
                    })
                })
                .collect(),
        ))
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let schema = obj.schema().unwrap_or_default();
        let sql = self
            .vector_shape(&format!("SELECT c.name, TYPE_NAME(c.user_type_id), CAST(c.max_length AS int),
                        CAST(c.precision AS int), CAST(c.scale AS int),
                        c.is_nullable, c.is_identity, OBJECT_DEFINITION(c.default_object_id),
                        CAST(CASE WHEN EXISTS (
                            SELECT 1 FROM sys.index_columns ic
                              JOIN sys.indexes i ON i.object_id = ic.object_id AND i.index_id = ic.index_id
                             WHERE i.is_primary_key = 1 AND ic.object_id = c.object_id AND ic.column_id = c.column_id
                        ) THEN 1 ELSE 0 END AS bit)
                   FROM sys.columns c
                  WHERE c.object_id = {OBJECT_BY_NAME}
                  ORDER BY c.column_id"))
            .await;
        let rows = self.catalog_rows(&sql, &[&obj.name, schema]).await?;
        Ok(rows
            .iter()
            .map(|r| {
                let ty = text(r, 1).unwrap_or_default();
                let max_len: i32 = r.get(2).unwrap_or(0);
                let precision: i32 = r.get(3).unwrap_or(0);
                let scale: i32 = r.get(4).unwrap_or(0);
                ColumnInfo {
                    name: text(r, 0).unwrap_or_default(),
                    data_type: format_type(&ty, max_len, precision, scale),
                    nullable: r.get(5).unwrap_or(true),
                    auto_increment: r.get(6).unwrap_or(false),
                    default_value: text(r, 7),
                    primary_key: r.get(8).unwrap_or(false),
                }
            })
            .collect())
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        // SQL Server has no CREATE TABLE of its own: the app builds one.
        if obj.kind == kinds::TABLE {
            return Ok(None);
        }
        // Objects without a stored source: rebuilt from the catalog.
        if structure::KINDS.contains(&obj.kind.as_str()) {
            return structure::definition(self, obj).await;
        }
        let rows = self
            .catalog_rows(
                &format!("SELECT m.definition FROM sys.sql_modules m WHERE m.object_id = {OBJECT_BY_NAME}"),
                &[&obj.name, obj.schema().unwrap_or_default()],
            )
            .await?;
        Ok(rows.first().and_then(|r| text(r, 0)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        select_top(Quote::Bracket, Limit::Top, obj.schema(), &obj.name, limit)
    }

    async fn execute(&mut self, sql: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        self.settle().await?;
        self.cancelled.store(false, Ordering::SeqCst);
        self.browse_f16 = self.browsed_float16(sql).await;
        let res = self.run_batches(sql, max_rows, out, None).await;
        self.browse_f16.clear();
        match res {
            Err(_) if self.cancelled.swap(false, Ordering::SeqCst) => Err(Error::Cancelled),
            other => other,
        }
    }

    /// One batch with its values bound (`sp_executesql`, see
    /// [`SqlServerSession::run_bound`]).
    async fn execute_bound(
        &mut self,
        statement: &dbine_driver::BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.settle().await?;
        self.cancelled.store(false, Ordering::SeqCst);
        let res = self.run_bound(statement, max_rows, out).await;
        match res {
            Err(_) if self.cancelled.swap(false, Ordering::SeqCst) => Err(Error::Cancelled),
            other => other,
        }
    }

    /// Estimated: `SET SHOWPLAN_XML ON` (nothing runs). Actual: `SET
    /// STATISTICS XML ON`, the script runs once and each statement's plan
    /// comes back with actual rows and times.
    async fn explain(
        &mut self,
        sql: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let babelfish = self.variant == Variant::Babelfish;
        let option = match (babelfish, analyze) {
            // PostgreSQL's EXPLAIN (ANALYZE) as text, per statement.
            (true, true) => "BABELFISH_STATISTICS PROFILE",
            (true, false) => "BABELFISH_SHOWPLAN_ALL",
            (false, true) => "STATISTICS XML",
            (false, false) => "SHOWPLAN_XML",
        };
        self.settle().await?;
        // Until it's switched off and confirmed, the connection may only
        // plan: a call dropped half-way or a failed OFF leaves this set, and
        // the next call sets it straight or replaces the connection first.
        self.mode_pending = Some(option);
        // Each SET must be alone in its batch.
        let sent = self.client.simple_query(format!("SET {option} ON")).await;
        if matches!(&sent, Err(e) if is_desync(e)) {
            drop(sent);
            return Err(self.lost_connection().await);
        }
        sent.map_err(err)?.into_results().await.map_err(err)?;
        self.cancelled.store(false, Ordering::SeqCst);
        let mut xmls = Vec::new();
        let res = self.run_batches(sql, max_rows, out, Some(&mut xmls)).await;
        // Always switched off, and confirmed: the session stays with this tab.
        let settled = self.settle().await;
        if babelfish {
            let text = xmls.concat();
            out.plans
                .extend(babelfish::parse_text_plans(&text, analyze));
            xmls.clear();
        }
        for xml in &xmls {
            match plan::parse_showplan(xml, analyze) {
                Ok(p) => out.plans.extend(p),
                Err(e) => out.messages.push(format!("No se pudo leer el plan: {e}")),
            }
        }
        if !analyze {
            // SHOWPLAN puts an empty "done" per statement; they aren't results.
            out.results.retain(|r| !r.columns.is_empty());
        }
        match res {
            Err(_) if self.cancelled.swap(false, Ordering::SeqCst) => Err(Error::Cancelled),
            other => other.and(settled),
        }
    }

    /// "Verificar sintaxis": `SET PARSEONLY ON`, each batch parsed and
    /// neither compiled nor run (see `syntax`).
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        self.parse_only(sql).await
    }

    /// `@@TRANCOUNT` and `XACT_STATE()` (-1: only a rollback ends it).
    async fn transaction_state(&mut self) -> Result<Option<dbine_driver::TxState>> {
        let rows = self
            .rows(
                "SELECT CAST(@@TRANCOUNT AS int), CAST(XACT_STATE() AS int)",
                &[],
            )
            .await?;
        let r = rows.first();
        let open = r.and_then(|r| r.get::<i32, _>(0)).unwrap_or(0) > 0;
        let state = r.and_then(|r| r.get::<i32, _>(1)).unwrap_or(0);
        Ok(Some(match (open, state) {
            (_, -1) => dbine_driver::TxState::Failed,
            (true, _) => dbine_driver::TxState::Open,
            _ => dbine_driver::TxState::Idle,
        }))
    }

    /// Manual: `SET IMPLICIT_TRANSACTIONS ON`, so the first statement opens
    /// a transaction that stays open until Commit / Rollback (as SSMS's
    /// option of the same name).
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        self.batch(if on {
            "SET IMPLICIT_TRANSACTIONS OFF"
        } else {
            "SET IMPLICIT_TRANSACTIONS ON"
        })
        .await?;
        self.autocommit = on;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        self.batch("WHILE @@TRANCOUNT > 0 COMMIT TRANSACTION").await
    }

    async fn rollback(&mut self) -> Result<()> {
        self.batch("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION").await
    }

    /// The cell editor's foreign-key list: `TOP n`, the search bound as
    /// `@P1`, `[` escaped with the other LIKE wildcards.
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<dbine_driver::LookupRow>> {
        dbine_driver::lookup::sql_lookup(
            self,
            "mssql",
            table,
            key_columns,
            label_column,
            search,
            limit,
        )
        .await
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let mut b = schema::Builder::default();
        for r in self.catalog_rows(schema::TABLES_SQL, &[]).await? {
            b.table(
                text(&r, 0).unwrap_or_default(),
                text(&r, 1).unwrap_or_default(),
                text(&r, 2),
            );
        }
        // Definitions the catalog returns as NULL (no VIEW DEFINITION): said
        // as the tables' warnings, never written empty.
        let mut hidden = Vec::new();
        let columns_sql = self.vector_shape(schema::COLUMNS_SQL).await;
        for r in self.catalog_rows(&columns_sql, &[]).await? {
            let (s, t) = (
                text(&r, 0).unwrap_or_default(),
                text(&r, 1).unwrap_or_default(),
            );
            let ty = text(&r, 3).unwrap_or_default();
            let name = text(&r, 2).unwrap_or_default();
            let computed = text(&r, 10).filter(|d| dbine_driver::ddl::has_body(d));
            let default_value = text(&r, 9).filter(|d| dbine_driver::ddl::has_body(d));
            let flag = |i| r.get::<bool, _>(i).unwrap_or(false);
            if computed.is_none() && flag(13) {
                hidden.push((
                    (s.clone(), t.clone()),
                    structure::Hidden::Computed(name.clone()),
                ));
            }
            if default_value.is_none() && flag(14) {
                hidden.push((
                    (s.clone(), t.clone()),
                    structure::Hidden::Default(name.clone()),
                ));
            }
            let data_type = match computed {
                Some(expr) if r.get::<bool, _>(11).unwrap_or(false) => {
                    format!("AS {expr} PERSISTED")
                }
                Some(expr) => format!("AS {expr}"),
                None => format_type(
                    &ty,
                    r.get(4).unwrap_or(0),
                    r.get(5).unwrap_or(0),
                    r.get(6).unwrap_or(0),
                ),
            };
            b.column(
                &s,
                &t,
                ColumnDef {
                    name,
                    data_type,
                    nullable: r.get(7).unwrap_or(true),
                    auto_increment: r.get(8).unwrap_or(false),
                    default_value,
                    comment: text(&r, 12),
                    ..Default::default()
                },
            );
        }
        // IDENTITY seed / increment (Fabric's IDENTITY has neither).
        if self.variant != Variant::Fabric {
            match self.catalog_rows(schema::IDENTITY_SQL, &[]).await {
                Ok(rows) => {
                    for r in rows {
                        let t = |i| text(&r, i).unwrap_or_default();
                        b.identity(&t(0), &t(1), &t(2), &t(3), &t(4));
                    }
                }
                Err(e) => tracing::warn!("sqlserver: identity seed / increment not read: {e}"),
            }
        }
        for r in self.catalog_rows(schema::INDEXES_SQL, &[]).await? {
            b.index_column(
                &text(&r, 0).unwrap_or_default(),
                &text(&r, 1).unwrap_or_default(),
                text(&r, 2).unwrap_or_default(),
                r.get(3).unwrap_or(false),
                r.get(4).unwrap_or(false),
                text(&r, 5).unwrap_or_default(),
                text(&r, 6),
                text(&r, 7).unwrap_or_default(),
                r.get(8).unwrap_or(false),
            );
        }
        for r in self.catalog_rows(schema::FOREIGN_KEYS_SQL, &[]).await? {
            b.fk_column(
                &text(&r, 0).unwrap_or_default(),
                &text(&r, 1).unwrap_or_default(),
                text(&r, 2).unwrap_or_default(),
                text(&r, 3).unwrap_or_default(),
                text(&r, 4).unwrap_or_default(),
                text(&r, 5).unwrap_or_default(),
                text(&r, 6).unwrap_or_default(),
                schema::fk_rule(text(&r, 7)),
                schema::fk_rule(text(&r, 8)),
            );
        }
        let mut tables = b.finish();
        structure::complete(self, &mut tables, hidden).await;
        Ok(tables)
    }

    async fn create_database(&mut self, name: &str) -> Result<()> {
        let sql = format!(
            "CREATE DATABASE {}",
            qualified_name(Quote::Bracket, None, name)
        );
        self.settle().await?;
        let sent = self.client.simple_query(sql).await;
        if matches!(&sent, Err(e) if is_desync(e)) {
            drop(sent);
            return Err(self.lost_connection().await);
        }
        sent.map_err(err)?.into_results().await.map_err(err)?;
        Ok(())
    }

    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health_checks_impl(database).await
    }

    /// Partition statistics, never a count (see `stats`).
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.row_estimates_impl().await
    }

    /// `MS_Description` of views, routines, triggers, sequences… (see `stats`).
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        self.object_comments_impl().await
    }

    async fn search_code(
        &mut self,
        query: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        self.search_code_impl(query).await
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.properties(database).await
    }

    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.alter_database_impl(database, changes).await
    }

    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        self.create_database_choices_impl().await
    }

    async fn create_database_with(
        &mut self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.create_database_with_impl(name, options).await
    }

    /// Other connections are rolled back and closed first (SINGLE_USER WITH
    /// ROLLBACK IMMEDIATE), as SSMS's "close existing connections" does.
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        let current = self
            .rows("SELECT DB_NAME()", &[])
            .await?
            .first()
            .and_then(|r| text(r, 0))
            .unwrap_or_default();
        if current.eq_ignore_ascii_case(name) {
            return Err(Error::Query(format!(
                "No se puede borrar «{name}»: es la base de esta conexión. Conectate a otra (por ejemplo master)."
            )));
        }
        let db = qualified_name(Quote::Bracket, None, name);
        // Not available everywhere (Azure SQL Database): the DROP still runs.
        let single = format!("ALTER DATABASE {db} SET SINGLE_USER WITH ROLLBACK IMMEDIATE");
        match self.client.simple_query(single).await {
            Ok(s) => {
                if let Err(e) = s.into_results().await {
                    tracing::debug!("sqlserver: SINGLE_USER refused: {e}");
                }
            }
            Err(e) => tracing::debug!("sqlserver: SINGLE_USER refused: {e}"),
        }
        self.client
            .simple_query(format!("DROP DATABASE {db}"))
            .await
            .map_err(err)?
            .into_results()
            .await
            .map_err(err)?;
        Ok(())
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        match self.variant {
            Variant::Babelfish => babelfish::monitor(self).await,
            _ => monitor::snapshot(self).await,
        }
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        match self.variant {
            Variant::SqlServer | Variant::AzureSql => monitor::blocking(self).await,
            _ => Err(Error::Unsupported(
                "este motor no informa bloqueos entre sesiones".into(),
            )),
        }
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        security::principals(self).await
    }
    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        security::unmapped_logins(self).await
    }

    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        match self.variant {
            Variant::SqlServer => backup::history(self, database).await,
            _ => Err(Error::Unsupported("este motor no lista sus backups".into())),
        }
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        security::grants(self, principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        security::list_privileges(self).await
    }

    async fn kill_session(&mut self, id: &str) -> Result<()> {
        monitor::kill(self, id).await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        processes::processes(self).await
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        processes::cancel(self)
    }

    async fn own_process_id(&mut self) -> Result<Option<String>> {
        eta::own_id(self).await
    }

    async fn statement_progress(
        &mut self,
        id: &str,
    ) -> Result<Option<dbine_driver::StatementProgress>> {
        eta::progress(self, id).await
    }

    async fn top_statements(
        &mut self,
        opts: &dbine_driver::TopStatementsOptions,
    ) -> Result<dbine_driver::TopStatements> {
        top_statements::read(self, opts).await
    }
    async fn statement_plan(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
    ) -> Result<dbine_driver::StatementPlan> {
        top_statements::plan(self, which).await
    }
    async fn plan_force_script(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
        force: bool,
    ) -> Result<String> {
        top_statements::force_script(which, force)
    }
    async fn statement_stats(&mut self, sql: &str) -> Result<Option<dbine_driver::StatementStats>> {
        eta::stats(self, sql).await
    }

    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        settings::read(self, database).await
    }

    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        jobs::list(self).await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        jobs::detail(self, id).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        jobs::runs(self, id, limit).await
    }

    async fn run_job(&mut self, id: &str) -> Result<()> {
        jobs::run(self, id).await
    }

    async fn stop_job(&mut self, id: &str) -> Result<()> {
        jobs::stop(self, id).await
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        jobs::set_enabled(self, id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        jobs::script(self, id).await
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        agent::info(self).await
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        agent::items(self, kind).await
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        agent::form(self, kind, id).await
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        agent::script(self, kind, id, values).await
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        agent::save(self, kind, id, values).await
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        agent::delete_script(self, kind, id).await
    }

    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        agent::delete(self, kind, id).await
    }

    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<String> {
        agent::action_script(self, kind, id, action).await
    }

    async fn scheduler_action(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<()> {
        agent::action(self, kind, id, action).await
    }

    async fn run_job_from(&mut self, id: &str, step: &str) -> Result<()> {
        agent::run_from(self, id, step).await
    }

    async fn clear_job_history(&mut self, id: &str) -> Result<()> {
        agent::clear_history(self, id).await
    }

    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        agent::logs(self).await
    }

    async fn profiler_start(
        &mut self,
        opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        let (state, started) = profiler::start(self, opts).await?;
        self.profiler = Some(state);
        Ok(started)
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        let mut state = self
            .profiler
            .take()
            .ok_or_else(|| Error::State("el profiler no está iniciado".into()))?;
        let r = profiler::poll(self, &mut state).await;
        self.profiler = Some(state);
        r
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        match self.profiler.take() {
            Some(state) => profiler::stop(self, state).await,
            None => Ok(()),
        }
    }

    /// Typed, lossless: one unordered `SELECT` (see `transfer`).
    async fn read_batches(
        &mut self,
        spec: &dbine_driver::transfer::ReadSpec,
        sink: dbine_driver::transfer::BatchSinkRef,
    ) -> Result<u64> {
        transfer::read_batches(self, spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::transfer::LoadSpec,
        columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        if !self.variant.bulk_load() {
            return Err(Error::Unsupported(
                "este motor no tiene carga masiva".into(),
            ));
        }
        transfer::bulk_load(self, spec, columns, source, progress).await
    }

    /// A `#temp` staging table loaded with `INSERT BULK`, then applied in
    /// one transaction (`dbine_driver::write`).
    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        if !self.variant.bulk_load() {
            return Err(Error::Unsupported(
                "este motor no tiene carga masiva".into(),
            ));
        }
        let identity_insert = transfer::writes_identity(self, spec).await?;
        let flavor = dbine_driver::write::StageFlavor::SqlServer { identity_insert };
        dbine_driver::write::staged_write(self, flavor, spec, columns, source, progress, true).await
    }

    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        Some(self)
    }

    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        if !self.variant.bulk_load() {
            return Err(Error::Unsupported(
                "este motor no sincroniza por filas".into(),
            ));
        }
        delta::key_range(self, table, column).await
    }

    async fn delta_summary(
        &mut self,
        spec: &dbine_driver::transfer::DeltaSpec,
    ) -> Result<Vec<dbine_driver::transfer::BucketSum>> {
        if !self.variant.bulk_load() {
            return Err(Error::Unsupported(
                "este motor no sincroniza por filas".into(),
            ));
        }
        delta::summary(self, spec).await
    }

    async fn delta_apply(
        &mut self,
        spec: &dbine_driver::transfer::DeltaSpec,
        buckets: &[i64],
        columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::transfer::DeltaResult> {
        if !self.variant.bulk_load() {
            return Err(Error::Unsupported(
                "este motor no sincroniza por filas".into(),
            ));
        }
        delta::apply(self, spec, buckets, columns, source, progress).await
    }

    /// A TDS attention on the session's own connection, as SSMS sends: the
    /// server stops the batch and the session lives on (transaction, #temp
    /// tables, SET options). Nothing goes to another connection, so no other
    /// session can be hit, and after a reconnect it reaches the new one.
    /// Babelfish: KILL of the verified session (see `CancelTarget`), which
    /// ends it.
    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let (target, flag, config) = (
            self.cancel.clone(),
            self.cancelled.clone(),
            self.config.clone(),
        );
        let rt = tokio::runtime::Handle::try_current().ok();
        Some(Arc::new(move || {
            flag.store(true, Ordering::SeqCst);
            let t = target.lock().unwrap_or_else(|e| e.into_inner());
            match (&t.backend, &rt) {
                (Some((spid, login)), Some(rt)) => {
                    rt.spawn(babelfish_kill(config.clone(), *spid, login.clone()));
                }
                _ => t.attention.cancel(),
            }
        }))
    }

    /// One query: IS_SRVROLEMEMBER and HAS_PERMS_BY_NAME (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        permissions::check(self, database).await
    }

    /// One cell by its row's key (see [`dbine_driver::cell`]), the key
    /// bound; a key that holds bytes goes as the update script's `0x…`
    /// literals instead (bytes don't bind as text).
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        use dbine_driver::cell::{cell_statement, read_cell, sql_cell_value, table_sql};
        let table = table_sql(Quote::Bracket, &req.table);
        if schema::key_has_bytes(&req.types, &req.key) {
            let (stmt, pairs) = cell_statement(Quote::Bracket, &table, req)?;
            let text = stmt.render(|i| schema::key_literal(&req.types, &pairs[i].0, &pairs[i].1));
            return read_cell(self, &text, &req.column, req.max_bytes).await;
        }
        sql_cell_value(self, req, Quote::Bracket, &table, &|c, v| {
            Ok(schema::key_literal(&req.types, c, v))
        })
        .await
    }

    /// The catalog plus `sys.dm_db_index_usage_stats` (see `index_usage`).
    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        if self.variant == Variant::Fabric {
            return Ok(None);
        }
        index_usage::report(self, table).await.map(Some)
    }

    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        match dependencies::dependents(self, target, scan).await {
            // Babelfish and Fabric may lack sys.sql_expression_dependencies: the generic scan.
            Err(_) if matches!(self.variant, Variant::Babelfish | Variant::Fabric) => {
                dbine_driver::dependencies::scan(self, target, scan).await
            }
            r => r,
        }
    }

    /// What the object uses, from `sys.sql_expression_dependencies` (see
    /// `references`).
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        references::references(self, target, scan).await
    }

    /// The whole database in two catalog reads (see `lineage`).
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        lineage::graph(self, database, scope, scan).await
    }

    /// T-SQL's built-ins for the server's version plus the database's own
    /// functions (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        functions::catalog(self).await
    }

    /// A routine's parameters from `sys.all_parameters` (see `functions`).
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<dbine_driver::RoutineSignature>> {
        functions::routines(self, routine).await
    }
}

/// The session's login time, as text, identifying its Babelfish backend.
const BABELFISH_LOGIN_TIME: &str =
    "SELECT CONVERT(varchar(40), login_time, 121) FROM sys.dm_exec_sessions WHERE session_id = @@SPID";

/// `KILL spid`, only if that session is still the one that logged in at
/// `login`: once that connection is gone the id can be another client's.
/// The check and the KILL go in one statement.
async fn babelfish_kill(config: Config, spid: i32, login: String) {
    let sql = format!(
        "IF EXISTS (SELECT 1 FROM sys.dm_exec_sessions \
                     WHERE session_id = {spid} AND CONVERT(varchar(40), login_time, 121) = @P1) \
         KILL {spid}"
    );
    let run = async {
        let mut c = connect_once(config).await?;
        c.execute(sql.as_str(), &[&login.as_str()]).await?;
        Ok::<_, tiberius::error::Error>(())
    };
    if let Err(e) = run.await {
        tracing::debug!("babelfish cancel failed: {e}");
    }
}

/// `nvarchar(50)`, `decimal(18,2)`, `varbinary(max)`… from sys.columns.
fn format_type(ty: &str, max_len: i32, precision: i32, scale: i32) -> String {
    let len = |bytes_per_char: i32| {
        if max_len == -1 {
            "max".to_string()
        } else {
            (max_len / bytes_per_char).to_string()
        }
    };
    match ty {
        "varchar" | "char" | "varbinary" | "binary" => format!("{ty}({})", len(1)),
        "nvarchar" | "nchar" => format!("{ty}({})", len(2)),
        "decimal" | "numeric" => format!("{ty}({precision},{scale})"),
        "datetime2" | "time" | "datetimeoffset" => format!("{ty}({scale})"),
        // Dimensions and element type from the catalog (`vector_shape`).
        "vector" => vector::format_type(max_len, precision, scale),
        _ => ty.to_string(),
    }
}

#[cfg(test)]
mod cancel_live;

#[cfg(test)]
mod script_live;

#[cfg(test)]
mod legacy_tls_live;

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #123: the explorer's structure reads don't wait for another
    /// session's schema locks on SQL Server and Azure SQL (the live test
    /// `catalog_blocking` checks it against a server).
    #[test]
    fn structure_reads_skip_other_sessions_locks() {
        let q = "SELECT name FROM sys.objects";
        for v in [Variant::SqlServer, Variant::AzureSql] {
            assert_eq!(
                catalog_sql(v, q),
                "SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;\nSELECT name FROM sys.objects"
            );
        }
        for v in [Variant::Fabric, Variant::Babelfish] {
            assert_eq!(catalog_sql(v, q), q);
        }
    }

    /// `UPDATE STATISTICS` from the plan: SQL Server and Azure SQL only.
    #[test]
    fn statistics_refresh_per_engine() {
        for d in crate::drivers() {
            let id = d.info().id;
            let yes = matches!(id, "sqlserver" | "azuresql");
            assert_eq!(d.supports_refresh_statistics(), yes, "{id}");
            let s = d.refresh_statistics_script(&["dbo.t.ix".to_string()]);
            if yes {
                assert_eq!(s.unwrap().statements, ["UPDATE STATISTICS [dbo].[t];"]);
            } else {
                assert!(matches!(s, Err(Error::Unsupported(_))), "{id}");
            }
        }
    }

    /// Vectors where the engine has them: SQL Server 2025 and Azure SQL.
    #[test]
    fn vectors_where_the_engine_has_them() {
        for d in crate::drivers() {
            let v = matches!(d.info().id, "sqlserver" | "azuresql");
            assert_eq!(d.capabilities().vectors, v, "{}", d.info().id);
            let spec = d.designer().unwrap();
            assert_eq!(spec.vector_indexes.is_some(), v, "{}", d.info().id);
            assert_eq!(
                spec.data_types.iter().any(|t| t.starts_with("vector")),
                v,
                "{}",
                d.info().id
            );
        }
    }

    #[test]
    fn a_name_cannot_end_a_comment_line() {
        let line = format!(
            "-- DROP INDEX {};",
            comment_text("[ix\r\nDROP TABLE t;\u{85}\u{2028}\u{2029}] ON [s].[t]")
        );
        assert_eq!(line, "-- DROP INDEX [ix??DROP TABLE t;???] ON [s].[t];");
        assert_eq!(line.lines().count(), 1);
    }

    /// "Con opción de otorgar" is offered on the new schema's grants
    /// exactly where the engine writes them (`SchemaSpec::grant_option`).
    #[test]
    fn schema_grant_option_matches_the_script() {
        for d in crate::drivers() {
            let Some(spec) = d.schema_spec() else {
                continue;
            };
            let Some(p) = spec.privileges.first() else {
                continue;
            };
            let grant = |grantable| {
                d.schema_grant_script(None, "ventas", &[p.to_string()], "ana", grantable)
            };
            assert!(grant(false).is_ok(), "{}", d.info().id);
            assert_eq!(
                grant(true).is_ok(),
                spec.grant_option,
                "{}: {:?}",
                d.info().id,
                grant(true)
            );
        }
    }

    #[test]
    fn go_splits_batches() {
        let b: Vec<String> = script::batches("select 1\nGO\n  go  \nselect 2\n")
            .into_iter()
            .map(|u| u.text)
            .collect();
        assert_eq!(b, vec!["select 1", "select 2"]);
    }

    #[test]
    fn types_carry_their_length() {
        assert_eq!(format_type("nvarchar", 100, 0, 0), "nvarchar(50)");
        assert_eq!(format_type("varchar", -1, 0, 0), "varchar(max)");
        assert_eq!(format_type("decimal", 9, 18, 2), "decimal(18,2)");
        assert_eq!(format_type("int", 4, 10, 0), "int");
    }

    /// Connect failures carry what the app explains: the kind, the error
    /// number, and the client's IP when Azure names it.
    #[test]
    fn connect_failures_are_classified() {
        use std::io::ErrorKind as K;
        let f = server_refusal(
            40615,
            "Cannot open server 'ventas' requested by the login. Client with IP address '203.0.113.7' is not allowed to access the server.  To enable access, use the Azure Management Portal or run sp_set_firewall_rule on the master database to create a firewall rule for this IP address or address range.  It may take up to five minutes for this change to take effect.",
        );
        assert_eq!(
            (f.kind, f.code.as_deref(), f.client_ip.as_deref()),
            (
                ConnectFailureKind::Firewall,
                Some("40615"),
                Some("203.0.113.7")
            )
        );
        assert_eq!(
            server_refusal(
                40532,
                "Cannot open server 'x' requested by the login. The login failed."
            )
            .kind,
            ConnectFailureKind::Auth
        );
        let f = server_refusal(
            40613,
            "Database 'ventas' on server 'srv' is not currently available.",
        );
        assert_eq!(
            (f.kind, f.code.as_deref()),
            (ConnectFailureKind::Unknown, Some("40613"))
        );
        let kind = |e: tiberius::error::Error| match connect_error(e) {
            Error::ConnectFailed(f) => f.kind,
            other => panic!("{other:?}"),
        };
        let cfg = Config::new();
        let io = |k: K, m: &str| tiberius::error::Error::Io {
            kind: k,
            message: m.into(),
        };
        assert_eq!(
            kind(unreachable(&cfg, io(K::ConnectionRefused, "refused"))),
            ConnectFailureKind::Refused
        );
        assert_eq!(
            kind(unreachable(
                &cfg,
                io(
                    K::Other,
                    "failed to lookup address information: nodename nor servname provided"
                )
            )),
            ConnectFailureKind::Dns
        );
        assert_eq!(
            kind(unreachable(&cfg, io(K::HostUnreachable, "no route"))),
            ConnectFailureKind::Refused
        );
        assert_eq!(
            kind(io(K::TimedOut, &no_answer(&cfg))),
            ConnectFailureKind::Timeout
        );
        assert_eq!(
            kind(tiberius::error::Error::Tls(
                "invalid peer certificate: UnknownIssuer".into()
            )),
            ConnectFailureKind::TlsUntrusted
        );
        assert_eq!(
            kind(tiberius::error::Error::Tls("handshake eof".into())),
            ConnectFailureKind::Tls
        );
        // The messages stay the same Spanish ones.
        assert!(
            connect_error(unreachable(&cfg, io(K::ConnectionRefused, "x")))
                .to_string()
                .contains("rechazó la conexión")
        );
    }

    #[test]
    fn desync_is_recognised() {
        let e = tiberius::error::Error::Protocol(
            "connection was left out of sync with the server by a command timeout (the previous response is only partly read) and can no longer be used; open a new connection".into(),
        );
        assert!(is_desync(&e));
        assert!(!is_desync(&tiberius::error::Error::Protocol(
            "bad token".into()
        )));
        // Half a message left on the wire by a cancelled write (the schema
        // compare report): the same, and a connection error for the app.
        let poisoned = tiberius::error::Error::Protocol(
            "connection was left in an inconsistent state by a cancelled write and can no longer be used; open a new connection".into(),
        );
        assert!(is_desync(&poisoned));
        assert!(matches!(err(poisoned), Error::Connect(_)));
        assert!(matches!(
            err(tiberius::error::Error::Protocol("bad token".into())),
            Error::Query(_)
        ));
    }

    /// Each form login becomes the tiberius authentication it stands for.
    #[tokio::test]
    async fn logins_become_their_auth_method() {
        let mut cfg = ConnectionConfig {
            host: "sql01.contoso.local".into(),
            username: Some("CONTOSO\\ana".into()),
            password: Some("s3cret".into()),
            ..Default::default()
        };
        let method = |cfg: &ConnectionConfig| {
            let cfg = cfg.clone();
            async move { auth_method(variant::login(&cfg, Variant::SqlServer).await?) }
        };
        assert_eq!(
            method(&cfg).await.unwrap(),
            AuthMethod::sql_server("CONTOSO\\ana", "s3cret")
        );

        cfg.options
            .insert("auth".into(), variant::WINDOWS_INTEGRATED.into());
        assert_eq!(method(&cfg).await.unwrap(), AuthMethod::Integrated);
        // No user or password travels with the current user's login.
        let c = build_config(&cfg, None, Variant::SqlServer, Login::Integrated).unwrap();
        assert!(!format!("{c:?}").contains("s3cret"));

        cfg.options
            .insert("auth".into(), variant::WINDOWS_NTLM.into());
        assert_eq!(
            method(&cfg).await.unwrap(),
            AuthMethod::windows("CONTOSO\\ana", "s3cret")
        );
    }

    #[cfg(unix)]
    #[test]
    fn kerberos_failures_say_what_to_do() {
        let e = connect_error(tiberius::error::Error::Gssapi(
            "gss_acquire_cred: No Kerberos credentials available (default cache: API:1234)".into(),
        ));
        assert!(
            matches!(&e, Error::AuthFailed(m) if m.contains("no hay un ticket de Kerberos vigente") && m.contains("kinit usuario@DOMINIO")),
            "{e:?}"
        );
        let e = connect_error(tiberius::error::Error::Gssapi(
            "Server not found in Kerberos database".into(),
        ));
        assert!(
            matches!(&e, Error::AuthFailed(m) if m.contains("MSSQLSvc")),
            "{e:?}"
        );
    }

    fn tls_cfg(encrypt: bool, trust: bool, options: &[(&str, &str)]) -> ConnectionConfig {
        ConnectionConfig {
            host: "sql01.contoso.com".into(),
            encrypt,
            trust_server_certificate: trust,
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn tls(level: EncryptionLevel, trust: bool) -> Tls {
        Tls {
            level,
            trust,
            ca: None,
            server_name: None,
        }
    }

    /// A connection saved before the TLS options gets exactly what it got
    /// before, for each `(encrypt, trust_server_certificate)` pair.
    #[test]
    fn legacy_connections_keep_their_tls() {
        use EncryptionLevel::{NotSupported, Off, Required};
        let pairs = [(false, false), (false, true), (true, false), (true, true)];
        let expect = |v: Variant| -> [Tls; 4] {
            match v {
                // ff/ft: login-only TLS, certificate not checked; tf:
                // verified; tt: trust_cert.
                Variant::SqlServer => [
                    tls(Off, true),
                    tls(Off, true),
                    tls(Required, false),
                    tls(Required, true),
                ],
                Variant::Babelfish => [
                    tls(NotSupported, true),
                    tls(NotSupported, true),
                    tls(Required, false),
                    tls(Required, true),
                ],
                Variant::AzureSql => [
                    tls(Required, false),
                    tls(Required, true),
                    tls(Required, false),
                    tls(Required, true),
                ],
                Variant::Fabric => [
                    tls(Required, false),
                    tls(Required, false),
                    tls(Required, false),
                    tls(Required, false),
                ],
            }
        };
        for v in Variant::ALL {
            for (i, (e, t)) in pairs.into_iter().enumerate() {
                assert_eq!(
                    tls_settings(&tls_cfg(e, t, &[]), v, false).unwrap(),
                    expect(v)[i],
                    "{v:?} encrypt={e} trust={t}"
                );
            }
        }
        // An Entra ID token always went encrypted (and verified unless trusted).
        assert_eq!(
            tls_settings(&tls_cfg(false, false, &[]), Variant::SqlServer, true).unwrap(),
            tls(Required, false)
        );
        assert_eq!(
            tls_settings(&tls_cfg(false, true, &[]), Variant::SqlServer, true).unwrap(),
            tls(Required, true)
        );
    }

    /// A new connection's defaults encrypt and verify.
    #[test]
    fn new_connections_verify() {
        for v in Variant::ALL {
            let info = variant::info(v);
            let mut cfg = tls_cfg(false, false, &[]);
            for f in info.fields.iter().filter(|f| f.tls.is_some()) {
                if !f.default.is_empty() {
                    cfg.options.insert(f.key.into(), f.default.into());
                }
            }
            assert_eq!(
                tls_settings(&cfg, v, false).unwrap(),
                tls(EncryptionLevel::Required, false),
                "{v:?}"
            );
            if v != Variant::Fabric {
                assert_eq!(
                    cfg.tls_level(&info.fields),
                    Some(dbine_driver::TlsLevel::VerifyFull),
                    "{v:?}"
                );
            }
        }
    }

    #[test]
    fn native_options_reach_tiberius() {
        let v = Variant::SqlServer;
        let get = |o: &[(&str, &str)]| tls_settings(&tls_cfg(false, false, o), v, false).unwrap();
        // Strict ignores TrustServerCertificate, as ODBC does.
        assert_eq!(
            get(&[("Encrypt", "Strict"), ("TrustServerCertificate", "true")]),
            tls(EncryptionLevel::Strict, false)
        );
        // The skip wins over a CA file (tiberius panics with both).
        let t = get(&[
            ("Encrypt", "Mandatory"),
            ("TrustServerCertificate", "true"),
            ("ServerCertificate", "/ca.pem"),
        ]);
        assert!(t.trust && t.ca.is_none());
        let t = get(&[("Encrypt", "Mandatory"), ("ServerCertificate", " /ca.pem ")]);
        assert_eq!(t.ca.as_deref(), Some("/ca.pem"));
        assert!(!t.trust);
        // The name checked: HostNameInCertificate, else the tunnel's far end.
        let t = get(&[
            ("Encrypt", "Mandatory"),
            ("HostNameInCertificate", "db.contoso.com"),
        ]);
        assert_eq!(t.server_name.as_deref(), Some("db.contoso.com"));
        let mut cfg = tls_cfg(
            false,
            false,
            &[
                ("Encrypt", "Mandatory"),
                ("tunnel.origin_host", "sql01.contoso.com\\SQLEXPRESS"),
            ],
        );
        cfg.host = "127.0.0.1".into();
        let t = tls_settings(&cfg, v, false).unwrap();
        assert_eq!(t.server_name.as_deref(), Some("sql01.contoso.com"));
        // Not tunnelled: tiberius checks the host it dials.
        assert_eq!(get(&[("Encrypt", "Mandatory")]).server_name, None);
        // Babelfish has no Strict; Azure SQL no Optional.
        assert!(tls_settings(
            &tls_cfg(false, false, &[("Encrypt", "Strict")]),
            Variant::Babelfish,
            false
        )
        .is_err());
        assert_eq!(
            tls_settings(
                &tls_cfg(false, false, &[("Encrypt", "Optional")]),
                Variant::AzureSql,
                false
            )
            .unwrap(),
            tls(EncryptionLevel::Required, false)
        );
    }

    /// `LegacyTls` reaches tiberius only on SQL Server and only when it's
    /// "true"; it's off by default and changes nothing else.
    #[test]
    fn legacy_tls_is_opt_in_per_connection() {
        let login = || Login::Sql {
            user: "sa".into(),
            password: "x".into(),
        };
        let with = |o: &[(&str, &str)], v: Variant| {
            let cfg = tls_cfg(false, false, o);
            build_config(&cfg, None, v, login())
        };
        let mandatory = [("Encrypt", "Mandatory")];
        assert!(!with(&mandatory, Variant::SqlServer)
            .unwrap()
            .get_legacy_tls());
        for off in ["false", "", "TRUE ", "1"] {
            let o = [("Encrypt", "Mandatory"), ("LegacyTls", off)];
            assert!(
                !with(&o, Variant::SqlServer).unwrap().get_legacy_tls(),
                "{off:?}"
            );
        }
        let on = [("Encrypt", "Mandatory"), ("LegacyTls", "true")];
        // Azure SQL and Babelfish never take it, whatever the option says.
        for v in [Variant::AzureSql, Variant::Babelfish] {
            assert!(!with(&on, v).unwrap().get_legacy_tls());
        }
        // On only where the backend is built in (the `sqlserver_legacy`
        // host); elsewhere the connect says so instead of using rustls.
        let got = with(&on, Variant::SqlServer);
        if LEGACY_TLS_BUILT_IN {
            assert!(got.unwrap().get_legacy_tls());
        } else {
            let e = got.unwrap_err();
            assert!(e.to_string().contains("TLS antiguo"), "{e}");
        }
        // Certificate checks stay what the connection says: verified by
        // default, skipped only with TrustServerCertificate.
        let cfg = tls_cfg(false, false, &on);
        assert_eq!(
            tls_settings(&cfg, Variant::SqlServer, false).unwrap(),
            tls(EncryptionLevel::Required, false)
        );
    }

    /// Only SQL Server shows the checkbox, off, in the SSL tab.
    #[test]
    fn legacy_tls_field_is_sql_server_only() {
        let field = |v: Variant| {
            variant::info(v)
                .fields
                .into_iter()
                .find(|f| f.key == variant::LEGACY_TLS)
        };
        let f = field(Variant::SqlServer).expect("SQL Server has LegacyTls");
        assert_eq!(f.default, "false");
        assert_eq!(f.section, dbine_driver::FieldSection::Ssl);
        assert!(f.tls.is_none());
        for v in [Variant::AzureSql, Variant::Fabric, Variant::Babelfish] {
            assert!(field(v).is_none());
        }
    }

    /// A server that answers with TLS 1.0/1.1 gets its own failure, which
    /// names the server and carries the code the app asks the user on.
    #[test]
    fn old_tls_servers_are_recognised() {
        let e = connect_error(tiberius::error::Error::TlsVersion {
            server_version: Some((11 << 24) | 2100),
            message: "peer is incompatible".into(),
        });
        let Error::ConnectFailed(f) = e else {
            panic!("{e:?}")
        };
        assert_eq!(f.kind, ConnectFailureKind::Tls);
        assert_eq!(f.code.as_deref(), Some(LEGACY_TLS_ONLY));
        assert!(
            f.message.contains("SQL Server 2012, 11.0.2100"),
            "{}",
            f.message
        );
        assert!(f.message.contains("KB3135244"));
        // Other TLS failures don't carry it.
        let Error::ConnectFailed(f) = connect_error(tiberius::error::Error::Tls("eof".into()))
        else {
            panic!()
        };
        assert_eq!(f.code, None);
        assert_eq!(server_label(None), "SQL Server");
        assert_eq!(
            server_label(Some((10 << 24) | (50 << 16) | 1600)),
            "SQL Server 2008 R2, 10.50.1600"
        );
        assert_eq!(server_label(Some(99 << 24)), "SQL Server 99.0.0");
    }

    #[test]
    fn host_forms() {
        assert_eq!(
            parse_host("srv\\SQLEXPRESS", 1433),
            ("srv", Some("SQLEXPRESS"), 1433)
        );
        assert_eq!(parse_host("srv,14330", 1433), ("srv", None, 14330));
        assert_eq!(parse_host("", 1433), ("localhost", None, 1433));
    }

    fn db(name: &str, id: i32, access: Option<i32>) -> DatabaseRow {
        DatabaseRow {
            name: name.into(),
            id,
            access,
        }
    }

    #[test]
    fn sql_server_lists_what_the_login_may_open() {
        for edition in [1, 2, 3, 4, 8, 9] {
            assert!(!database_scoped(Variant::SqlServer, edition), "{edition}");
        }
        // Sorted by name, as the query returns them.
        let rows = vec![
            db("master", 1, Some(1)),
            db("model", 3, Some(1)),
            db("sales", 7, Some(1)),
            db("secret", 6, Some(0)),
            db("tempdb", 2, Some(1)),
        ];
        assert_eq!(
            visible_databases(rows, false),
            ["sales", "master", "model", "tempdb"]
        );
    }

    #[test]
    fn azure_sql_database_lists_every_database_from_master() {
        // Connected to master as the server admin: HAS_DBACCESS is 0 or NULL
        // for every other database.
        for v in [Variant::SqlServer, Variant::AzureSql] {
            for edition in [5, 6, 11, 12] {
                assert!(database_scoped(v, edition), "{v:?} {edition}");
            }
        }
        let rows = vec![
            db("app", 3, Some(0)),
            db("Hyper", 4, None),
            db("master", 1, Some(1)),
            db("reports", 5, None),
        ];
        assert_eq!(
            visible_databases(rows, true),
            ["app", "Hyper", "reports", "master"]
        );
    }

    #[test]
    fn fabric_warehouse_keeps_the_access_check() {
        assert!(!database_scoped(Variant::Fabric, 11));
        assert!(!database_scoped(Variant::Fabric, 12));
    }

    #[test]
    fn browse_uses_top_and_brackets() {
        let s = SqlServerDriver {
            info: variant::info(Variant::SqlServer),
            variant: Variant::SqlServer,
        };
        assert_eq!(s.info().default_port, 1433);
        let q = select_top(Quote::Bracket, Limit::Top, Some("dbo"), "t", 5);
        assert_eq!(q, "SELECT TOP (5) *\nFROM [dbo].[t]");
    }
}

/// Issue #240: what a row sink takes (a database script, an export) is
/// whole; the grid's cells stay cut.
#[cfg(test)]
mod whole_value_tests {
    use super::*;

    #[test]
    fn binaries_are_whole_for_a_sink() {
        let bytes = vec![0xABu8; 2000];
        let data = || ColumnData::Binary(Some(std::borrow::Cow::Owned(bytes.clone())));
        let shown = cell(data());
        assert!(shown.as_str().unwrap().ends_with('…'));
        let _whole = dbine_driver::WholeValues::set(true);
        assert_eq!(cell(data()).as_str().unwrap().len(), 2 + 4000);
    }
}
