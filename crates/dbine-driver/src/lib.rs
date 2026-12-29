//! The contract between DBine and its database drivers. Each engine lives
//! in its own crate under `crates/drivers/` and implements [`Driver`]; the
//! `dbine-drivers` crate registers them.
//!
//! One [`Driver`] per engine describes itself ([`DriverInfo`]) and opens
//! [`Session`]s, each a single live connection to one database (keyspace,
//! index group… whatever the engine's namespace is). Sessions are not
//! pooled on purpose: an editor tab needs its own connection so `USE`, temp
//! tables, `SET`s and open transactions persist between runs, and
//! cancelling can simply drop it.
//!
//! Results are always tabular ([`QueryOutcome`]); document and key-value
//! engines flatten what they return (top-level fields as columns).

pub mod aggregate;
pub mod alter;
pub mod backup;
pub mod cell;
pub mod changes;
pub mod config;
pub mod ddl;
pub mod dependencies;
pub mod error;
pub mod filter;
pub mod functions;
pub mod health;
pub mod index_usage;
pub mod info;
pub mod jobs;
pub mod keys;
pub mod lookup;
pub mod model;
pub mod monitor;
pub mod objects;
pub mod params;
pub mod permissions;
pub mod plan;
pub mod profiler;
pub mod read_only;
pub mod rename;
pub mod runtime;
pub mod scheduler;
pub mod schema;
pub mod search;
pub mod security;
pub mod serde_static;
pub mod settings;
pub mod sort;
pub mod sql;
pub mod statement_runs;
pub mod stats;
pub mod syntax;
pub mod top_statements;
pub mod transfer;
pub mod value_search;
pub mod vector;
pub mod vector_search;
pub mod write;

pub use aggregate::{
    AggFn, AggregateMethod, AggregateSpec, BoxStats, ChartAggregate, ChartKind, ChartSeries,
    GroupStats, Histogram, Measure,
};
pub use alter::{SyncScript, TableChange};
pub use backup::{BackupAction, BackupEntry, BackupSpec};
pub use cell::{CellRequest, CellValue};
pub use changes::Change;
pub use config::{ConnectionConfig, TLS_PIN, TUNNEL_ORIGIN_HOST, TUNNEL_ORIGIN_PORT};
pub use dependencies::{
    Confidence, DependencyReport, DependencyScan, DependencyTarget, Dependent, JobDependent,
    Mention, Relation,
};
pub use error::{ConnectFailure, ConnectFailureKind, Error, Result};
pub use filter::{ColumnFilter, FilterOp};
pub use functions::{
    signatures_from_rows, FunctionInfo, FunctionKind, ParamMode, ParamRow, RoutineParameter,
    RoutineSignature,
};
pub use index_usage::{IndexUsage, IndexUsageReport};
pub use info::{
    kinds, DatabaseProperties, DriverInfo, Family, Field, FieldChoices, FieldKind, FieldSection,
    FieldWhen, Language, Legacy, ObjectKindInfo, PropertyInfo, TlsLevel, TlsRole, TlsSupport,
};
pub use jobs::{JobDetail, JobList, JobOutcome, JobRun, JobStep, JobStepRun, ServerJob};
pub use keys::{KeyEntry, KeyPage, KeyScan, KeySearch, KeySyntax};
pub use lookup::LookupRow;
pub use model::{
    binary_cap, is_spatial_blob, is_spatial_type, json_bytes, json_bytes_hex, json_f64, json_i64,
    json_spatial_bytes, json_u64, values_up_to, values_whole, whole_values, ColumnInfo, DbObject,
    Message, MessageLevel, MessageSinkRef, ObjectRef, Plan, PlanNode, ProgressSinkRef,
    QueryOutcome, ResultColumn, RowChange, RowSink, RowSinkRef, SchemaInfo, ScriptError,
    StatementEnd, StatementResult, TxState, ValueScope, ValueScopeGuard, WholeValues,
};
pub use objects::{ObjectPage, ObjectQuery};
pub use rename::{Fold, ReferenceStyle, RenameRequest, RenameSpec, RenameTarget, ReplaceStyle};
pub use scheduler::{
    FormField, FormKind, FormList, FormSection, FormValues, ObjectForm, SchedulerAction,
    SchedulerInfo, SchedulerItem, SchedulerKind, SchedulerList, SECRET_MASK,
};
pub use settings::{
    Extension, ExtensionChange, ServerSettings, Setting, SettingChange, SettingsChanges,
};
pub use sort::SortKey;
pub use syntax::{SkippedUnit, SyntaxIssue, SyntaxReport};
pub use value_search::{
    KeyPart, ValueColumn, ValueHit, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};

pub use monitor::{
    BlockedSession, Metric, MetricUnit, MonitorSnapshot, MonitorTable, ServerProcess,
    StatementProgress, StatementStats,
};
pub use params::{BoundPart, BoundStatement, ParamValue};
pub use permissions::{Access, Permissions};
pub use profiler::{ProfiledStatement, ProfilerMode, ProfilerOptions, ProfilerStarted};
pub use schema::{
    enum_values_of_type, AppendOnly, Capabilities, CheckDef, ColumnDef, CreateTemplate, DdlParts,
    DesignerSpec, ForeignKeyDef, IndexDef, KeyDef, TableSchema, VectorIndexSpec, VectorParamSpec,
};
pub use security::{
    Grant, Principal, PrincipalKind, Privilege, SchemaOwnerKinds, SchemaSpec, SecurityAction,
    SecuritySpec,
};
pub use top_statements::{
    CompiledParam, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan, WaitCategory,
};
pub use vector::{VectorElement, VectorIndex, VectorMeta};
pub use vector_search::{
    similarity_metric, Fusion, SearchIndex, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};

pub use sql::{ScriptDefaults, ScriptDialect, ScriptMode, ScriptStatement, StatementKind};

pub use transfer::{
    BatchBuilder, BatchSink, BatchSinkRef, BatchSource, BucketSum, Buckets, Cell, CloneScript,
    CloneTable, CopySpec, DeltaDepth, DeltaResult, DeltaSpec, LoadSpec, ReadSpec, RowBatch,
    TransferColumn,
};

pub use write::{WriteMode, WriteResult, WriteSpec};

pub use async_trait::async_trait;
use std::sync::Arc;

/// A value as the contract's default scripts and filter write it: text
/// (and a JSON array or object, as text) as the engine's own literal
/// ([`Driver::param_literal`]: backslash escapes where its strings read
/// them, `E'…'` on PostgreSQL, `N'…'` on SQL Server), so a value ending in
/// `\` can't escape its closing quote; anything else as [`ddl::sql_literal`].
fn default_literal<D: Driver + ?Sized>(
    d: &D,
    flavor: &ddl::SqlFlavor,
    v: &serde_json::Value,
) -> String {
    let text = |t: String| {
        d.param_literal(&params::ParamValue::Text(t.clone()))
            .unwrap_or_else(|_| ddl::sql_literal(flavor, &serde_json::Value::String(t)))
    };
    match v {
        serde_json::Value::String(t) => text(t.clone()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => text(v.to_string()),
        other => ddl::sql_literal(flavor, other),
    }
}

#[async_trait]
pub trait Driver: Send + Sync {
    fn info(&self) -> &DriverInfo;

    /// Short help on the query syntax, shown next to the editor (Spanish,
    /// plain text). Worth writing for non-SQL languages.
    fn query_help(&self) -> &'static str {
        ""
    }

    /// Its sessions implement [`Session::explain`] (the UI offers the plan
    /// buttons only then).
    fn supports_explain(&self) -> bool {
        false
    }

    /// Its sessions end a result at the first row past the display cap
    /// when the run asks for it ([`QueryOutcome::stop_at_cap`]): they stop
    /// reading when [`QueryOutcome::push_row`] (or
    /// [`QueryOutcome::count_row`]) returns `false`, leaving the session
    /// usable. The app arms the stop only for such drivers; for any other
    /// one an interactive read reads its whole result, as it always did.
    fn stops_at_cap(&self) -> bool {
        false
    }

    /// Its sessions implement the profiler ([`Session::profiler_start`]);
    /// the UI offers "Profiler" on its databases only then.
    fn supports_profiler(&self) -> bool {
        false
    }

    /// "Ver dependencias…" works: the engine reports foreign keys or has
    /// objects with source to search ([`Session::dependents`]).
    fn supports_dependencies(&self) -> bool {
        self.capabilities().foreign_keys || !dependencies::code_kinds(self.info()).is_empty()
    }

    /// Indexes can be disabled and enabled again ([`Driver::index_toggle_script`]);
    /// the explorer and the "Índices" tab offer "Deshabilitar índice…" /
    /// "Habilitar índice…" on what [`Session::index_usage`] lists.
    fn supports_index_toggle(&self) -> bool {
        false
    }

    /// The statements that disable (`enable` false) or enable `index` of
    /// `table`, in the driver's language, with what the user should know
    /// first (a clustered index makes the table unreadable…). `index` is as
    /// [`Session::index_usage`] reported it: what can't be disabled (a
    /// primary key on most engines) is refused with [`Error::Unsupported`].
    fn index_toggle_script(
        &self,
        table: &ObjectRef,
        index: &IndexUsage,
        enable: bool,
    ) -> Result<SyncScript> {
        let _ = (table, index, enable);
        Err(Error::Unsupported(
            "este motor no deshabilita índices".into(),
        ))
    }

    /// What "Renombrar…" renames on this engine and how it puts back the
    /// code that names it ([`rename::RenameSpec`]); `None`: not offered.
    fn rename_spec(&self) -> Option<RenameSpec> {
        None
    }

    /// The statements that rename the target, in the driver's language:
    /// only the rename itself (the app rewrites and puts back the
    /// dependents around it). A routine, view or trigger on an engine with
    /// no `RENAME` is dropped and created again with its header renamed
    /// ([`rename::rename_header`]). The new name is quoted as
    /// [`rename::quote_new`] does, so the rewritten code matches it.
    /// Warnings: grants lost, a `DEFINER`, data copied…
    fn rename_script(&self, req: &RenameRequest) -> Result<SyncScript> {
        let _ = req;
        Err(Error::Unsupported("este motor no renombra objetos".into()))
    }

    /// The statements that rename `database` to `new_name` (offered where
    /// [`rename::RenameSpec::databases`]). They run in
    /// [`rename::RenameSpec::database_from`], never in the database itself,
    /// and not atomically. `objects`: what the database holds, for engines
    /// that move it piece by piece (empty for a native rename). Warnings:
    /// the sessions it ends, what isn't moved, that it isn't atomic.
    fn rename_database_script(
        &self,
        database: &str,
        new_name: &str,
        objects: &[rename::DatabaseObject],
    ) -> Result<SyncScript> {
        let _ = (database, new_name, objects);
        Err(Error::Unsupported(
            "este motor no renombra bases de datos".into(),
        ))
    }

    /// The plan's "Actualizar estadísticas…" is offered
    /// ([`Driver::refresh_statistics_script`]).
    fn supports_refresh_statistics(&self) -> bool {
        false
    }

    /// The statements that refresh the optimizer's statistics of the tables
    /// behind `objects`, in the driver's language: what the plan offers
    /// where the estimated rows were far from the actual ones. `objects` are
    /// [`PlanNode::object`]s as this driver's own plans name them; the
    /// driver turns each into its table (dropping index names and aliases)
    /// and skips what isn't one. The app opens the script in a query tab
    /// and never runs it. Warnings: the time it takes on big tables, locks,
    /// plans it invalidates.
    fn refresh_statistics_script(&self, objects: &[String]) -> Result<SyncScript> {
        let _ = objects;
        Err(Error::Unsupported(
            "este motor no actualiza estadísticas desde el plan".into(),
        ))
    }

    /// "Comparar configuración" offers "Generar script para igualar…"
    /// ([`Driver::settings_script`]).
    fn supports_settings_script(&self) -> bool {
        false
    }

    /// The statements that give the server (and, for the database-scoped
    /// ones, `changes.database`) the settings and extensions in `changes`,
    /// in the engine's own commands (`ALTER SYSTEM SET`, `SET PERSIST`,
    /// `sp_configure`, `CONFIG SET`…). The app opens the script in a query
    /// tab and never runs it. Warnings: changes that need a restart, settings
    /// only a configuration file sets (named, with the file), what was left
    /// out and why.
    fn settings_script(&self, changes: &SettingsChanges) -> Result<SyncScript> {
        let _ = changes;
        Err(Error::Unsupported(
            "este motor no genera scripts de configuración".into(),
        ))
    }

    /// "Asignar login…" in the Users and permissions tab: a user of the
    /// current database for a login that already exists on the server
    /// ([`Driver::map_login_script`], [`Session::unmapped_logins`]). Only
    /// engines whose database users and server logins are separate
    /// principals (SQL Server, SAP ASE) have it.
    fn supports_map_login(&self) -> bool {
        false
    }

    /// The statement that creates the user `user` of the current database
    /// for the server login `login` (offered where
    /// [`Driver::supports_map_login`]). `default_schema` is ignored where
    /// the engine has none.
    fn map_login_script(
        &self,
        login: &str,
        user: &str,
        default_schema: Option<&str>,
    ) -> Result<String> {
        let _ = (login, user, default_schema);
        Err(Error::Unsupported(
            "este motor no asigna logins del servidor a usuarios de la base".into(),
        ))
    }

    /// Its sessions implement [`Session::index_usage`]: the explorer lists a
    /// table's indexes with their usage, and "Índices…" opens the details.
    fn supports_index_usage(&self) -> bool {
        false
    }

    /// Its sessions implement [`Session::cell_value`]: the value viewer
    /// reads a value the grid cut (binary past 1 KiB, a long text) whole, by
    /// its row's key.
    fn supports_cell_value(&self) -> bool {
        false
    }

    /// Its `update_script_typed` / `insert_script_typed` write a whole `0x…`
    /// value (as the grid gives binary) into a binary column as those bytes,
    /// not as that text: "Cargar desde archivo…" loads a file into a binary
    /// column only then.
    fn writes_binary_hex(&self) -> bool {
        false
    }

    /// A query on one database reads the other databases of the connection
    /// by putting the database's name in front (`db.table`, or
    /// `db.schema.table` when the engine has schemas): the editor's
    /// completion then offers their tables and columns too.
    fn cross_database(&self) -> bool {
        false
    }

    /// Its databases hold keys, too many to list at once: the explorer
    /// searches them on the server a page at a time ([`Session::scan_keys`])
    /// instead of listing them with `list_objects`. `None` for engines
    /// whose objects are a list of tables.
    fn key_search(&self) -> Option<KeySearch> {
        None
    }

    /// Database-level operations it offers (create / drop database,
    /// foreign keys for the ER diagram).
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    /// The table designer for this engine ("Nueva tabla", "Nueva
    /// colección", "Nuevo índice"…), or `None` when objects are only
    /// created by script.
    fn designer(&self) -> Option<DesignerSpec> {
        None
    }

    /// Starting scripts for creating the other kinds of objects (views,
    /// routines, triggers, sequences…), in the driver's language.
    fn create_templates(&self) -> Vec<CreateTemplate> {
        Vec::new()
    }

    /// Whether [`Driver::sync_script`] works: "Comparar esquemas" can apply
    /// the differences it finds.
    fn supports_schema_sync(&self) -> bool {
        false
    }

    /// Whether [`Driver::sync_script`] applies changes to objects of `kind`
    /// (a [`TableSchema::kind`]): "Comparar esquemas" asks it for the kinds
    /// of the objects it changes. By default, [`Driver::supports_schema_sync`]
    /// for every kind. A driver whose kinds differ answers per kind: Redis
    /// applies its search indexes' changes (`index`) but has no schema for
    /// its keys (`key`), so its `supports_schema_sync` stays off (the
    /// explorer's "Modificar…" and the designer, which work on the
    /// designer's kind, keep asking that one). Through a plugin host only
    /// the kinds of [`DriverInfo::object_kinds`] carry their own answer
    /// (see [`schema_sync_kinds`]).
    fn supports_schema_sync_for(&self, kind: &str) -> bool {
        let _ = kind;
        self.supports_schema_sync()
    }

    /// The statements that apply schema changes (create, drop and alter
    /// tables), in an order that respects dependencies. SQL engines build it
    /// with [`alter::sync_script`] and their [`alter::AlterStyle`].
    fn sync_script(&self, _changes: &[TableChange]) -> Result<SyncScript> {
        Err(Error::Unsupported(
            "este motor no aplica cambios de esquema".into(),
        ))
    }

    /// DDL in the driver's language for a table (or collection, index…):
    /// what the designer runs and what the script generator writes.
    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        let _ = (table, parts);
        Err(Error::Unsupported(
            "este motor no genera DDL de tablas".into(),
        ))
    }

    /// Rows as a script in the driver's language that inserts them (SQL
    /// INSERTs, `insertMany`, `_bulk`, Redis commands…): copy, import and
    /// the database script use it. `target` is the table / collection.
    /// A vector value comes as a JSON array of numbers
    /// ([`vector::rows_for_scripts`]); the driver writes it as its engine's
    /// vector literal.
    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        if self.info().language != Language::Sql {
            return Err(Error::Unsupported(
                "este motor no genera scripts de inserción".into(),
            ));
        }
        let quote = match self.info().dialect {
            "mssql" | "sybase" => sql::Quote::Bracket,
            "mysql" | "bigquery" | "spanner" | "hive" | "clickhouse" | "sparksql"
            | "databricks" => sql::Quote::backtick_for(self.info().dialect),
            _ => sql::Quote::Double,
        };
        let flavor = ddl::SqlFlavor {
            quote,
            ..ddl::SqlFlavor::ansi()
        };
        Ok(ddl::insert_script_with(
            &flavor,
            target.schema(),
            &target.name,
            columns,
            rows,
            100,
            &|v| default_literal(self, &flavor, v),
        ))
    }

    /// The browse query (`Session::browse_query`) restricted by the data
    /// grid's column filters. SQL engines add a WHERE with their own quoting
    /// and literals; other engines build their own filter, or say they can't
    /// (the grid then filters the rows it loaded).
    fn filtered_browse(&self, browse: &str, filters: &[ColumnFilter]) -> Result<String> {
        if filters.is_empty() {
            return Ok(browse.to_string());
        }
        if !matches!(self.info().language, Language::Sql | Language::Cql) {
            return Err(Error::Unsupported(
                "este motor no filtra en el servidor".into(),
            ));
        }
        let dialect = self.info().dialect;
        let quote = match dialect {
            "mssql" | "sybase" => sql::Quote::Bracket,
            "mysql" | "bigquery" | "spanner" | "hive" | "clickhouse" | "sparksql"
            | "databricks" => sql::Quote::backtick_for(self.info().dialect),
            _ => sql::Quote::Double,
        };
        let bits = matches!(dialect, "mssql" | "sybase" | "oracle" | "db2" | "informix");
        let unicode = matches!(dialect, "mssql" | "sybase");
        let flavor = ddl::SqlFlavor {
            quote,
            ..ddl::SqlFlavor::ansi()
        };
        let literal = |v: &serde_json::Value| match v {
            serde_json::Value::String(t) if unicode => format!("N'{}'", t.replace('\'', "''")),
            serde_json::Value::Bool(b) if bits => (if *b { "1" } else { "0" }).to_string(),
            other => default_literal(self, &flavor, other),
        };
        let style = filter::SqlFilterStyle {
            quote,
            literal: &literal,
            like: if dialect == "postgres" {
                "ILIKE"
            } else {
                "LIKE"
            },
            true_literal: if bits { "1" } else { "TRUE" },
            false_literal: if bits { "0" } else { "FALSE" },
        };
        let cond = filter::sql_condition(filters, &style)?;
        let backslash = quote == sql::Quote::BacktickBackslash;
        filter::insert_where_in(browse, &cond, backslash).ok_or_else(|| {
            Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
        })
    }

    /// The browse query (already filtered by [`Driver::filtered_browse`])
    /// sorted by the data grid's columns, the first key being the primary
    /// one. SQL and CQL engines put an `ORDER BY` with their own quoting
    /// after the WHERE and before the LIMIT / FETCH / `;` (replacing the
    /// query's own); other engines build their own sort, or say they can't
    /// (the grid then sorts the rows it loaded). An empty `sort` returns
    /// the query as is.
    fn sorted_browse(&self, query: &str, sort: &[SortKey]) -> Result<String> {
        if sort.is_empty() {
            return Ok(query.to_string());
        }
        if !matches!(self.info().language, Language::Sql | Language::Cql) {
            return Err(Error::Unsupported(
                "este motor no ordena en el servidor".into(),
            ));
        }
        let dialect = self.info().dialect;
        // SQL dialects whose browse query isn't plain SQL over a table
        // (Cosmos's `c`, N1QL's `d.*`, PartiQL, ksqlDB push queries,
        // InfluxQL and IoTDB time series): their driver sorts, or not.
        if matches!(
            dialect,
            "cosmos" | "n1ql" | "partiql" | "ksql" | "influxql" | "iotdb"
        ) {
            return Err(Error::Unsupported(
                "este motor todavía no ordena en el servidor".into(),
            ));
        }
        let quote = match dialect {
            "mssql" | "sybase" | "access" => sql::Quote::Bracket,
            "mysql" | "bigquery" | "hive" | "clickhouse" | "sparksql" | "databricks"
            | "spanner" | "drill" | "tdengine" | "orientdb" => sql::Quote::backtick_for(dialect),
            _ => sql::Quote::Double,
        };
        // Where quoted names read backslash escapes (ClickHouse, BigQuery,
        // Spanner) the clause finder can't tell where an escaped quote
        // (`'O\'Brien'`, `` `a\`b` ``) ends its literal or name: the ORDER BY
        // could land inside one. Those are left to the grid, as the
        // ClickHouse and BigQuery drivers do.
        if quote == sql::Quote::BacktickBackslash && sort::escaped_quote(query) {
            return Err(Error::Unsupported(
                "no se pudo agregar el orden a la consulta de este objeto".into(),
            ));
        }
        let backslash = sql::ScriptDialect::for_hint(dialect).backslash_escapes
            || quote == sql::Quote::BacktickBackslash;
        sort::set_order_by_in(query, &sort::order_list(sort, quote), backslash).ok_or_else(|| {
            Error::Unsupported("no se pudo agregar el orden a la consulta de este objeto".into())
        })
    }

    /// `query` (the user's, one `SELECT` / `WITH`) wrapped in a `GROUP BY`
    /// that aggregates a chart over its whole result on the server (see
    /// [`aggregate`]): what the results grid's and the notebook's charts
    /// run instead of aggregating only the rows they fetched. SQL dialects
    /// get [`aggregate::grouped_sql`] with their quoting, row limit and
    /// subquery rules ([`aggregate::SqlShape::for_dialect`]); drivers whose
    /// dialect needs something else override it. `Unsupported` (other
    /// languages, dialects that aren't plain SQL over rows, a query that
    /// isn't a single read): the app runs the query again and aggregates
    /// its rows itself.
    fn aggregate_query(&self, query: &str, spec: &aggregate::AggregateSpec) -> Result<String> {
        if self.info().language != Language::Sql {
            return Err(Error::Unsupported(
                "este motor no agrupa gráficos en el servidor".into(),
            ));
        }
        let shape = aggregate::SqlShape::for_dialect(self.info().dialect).ok_or_else(|| {
            Error::Unsupported("este motor no agrupa gráficos en el servidor".into())
        })?;
        let one = aggregate::single_read(
            &self.split_script(query),
            &self.script_dialect(),
            shape.derived_with,
        )?;
        aggregate::grouped_sql(&shape, &one, spec)
    }

    /// What its vector search can do ("Buscar similares" and the search
    /// panel, [`Driver::vector_search`]); `None`: the engine has no vector search
    /// DBine can write, and the UI doesn't offer it.
    fn vector_search_spec(&self) -> Option<VectorSearchSpec> {
        None
    }

    /// The native query of a vector search over `target` (a table,
    /// collection or index), in the driver's language. The app runs it like
    /// any other read. Drivers check the request against their spec
    /// ([`VectorSearch::check`]).
    fn vector_search(
        &self,
        _target: &ObjectRef,
        _req: &VectorSearch,
    ) -> Result<VectorSearchScript> {
        Err(Error::Unsupported(
            "este motor no ofrece búsqueda vectorial".into(),
        ))
    }

    /// Rows edited in the results grid as code in the driver's language
    /// that applies the changes (`UPDATE … WHERE <key>` in SQL, `updateOne`
    /// in MongoDB, `HSET` in Redis…). DBine only shows / inserts it: the
    /// user runs it. `target` is the table / collection. A vector value in
    /// `set` comes as a JSON array of numbers, as in [`Driver::insert_script`];
    /// vector columns are never part of `key`.
    fn update_script(&self, target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
        if self.info().language != Language::Sql {
            return Err(Error::Unsupported(
                "este motor no genera scripts de actualización".into(),
            ));
        }
        let quote = match self.info().dialect {
            "mssql" | "sybase" => sql::Quote::Bracket,
            "mysql" | "bigquery" | "spanner" | "hive" | "clickhouse" | "sparksql"
            | "databricks" => sql::Quote::backtick_for(self.info().dialect),
            _ => sql::Quote::Double,
        };
        let flavor = ddl::SqlFlavor {
            quote,
            ..ddl::SqlFlavor::ansi()
        };
        Ok(ddl::update_script_with(
            flavor.quote,
            target.schema(),
            &target.name,
            changes,
            &|v| default_literal(self, &flavor, v),
        ))
    }

    /// What the "Usuarios y permisos" tab offers (see [`security`]);
    /// `None`: the engine has no users/permissions DBine can manage.
    fn security(&self) -> Option<security::SecuritySpec> {
        None
    }

    /// The code that makes a change to users, roles or permissions, in the
    /// driver's language (`CREATE LOGIN…`, `GRANT…`, `db.createUser(…)`,
    /// `ACL SETUSER…`). DBine shows it and runs it only on the user's click.
    fn security_script(&self, action: &security::SecurityAction) -> Result<String> {
        let _ = action;
        Err(Error::Unsupported(
            "este motor no administra usuarios desde DBine".into(),
        ))
    }

    /// What "Nuevo esquema…" / "Borrar esquema…" offer (see
    /// [`security::SchemaSpec`]); `None`: the engine has no schemas DBine
    /// creates as plain objects (none at all, or a schema is a user or a
    /// database there). With `Some`, [`Driver::create_schema_script`] and
    /// [`Driver::drop_schema_script`] work, and so does
    /// [`Driver::schema_grant_script`] when `privileges` isn't empty.
    ///
    /// The schema methods get `database`: the database the explorer menu
    /// was opened on (`None` when there's none), for engines where a
    /// schema's path depends on it (a Dremio source, a Flight SQL catalog).
    ///
    /// "Nuevo esquema…" builds one script, in this order: the create, each
    /// grant, then the owner change when [`Driver::schema_owner_script`]
    /// gives one (see there).
    fn schema_spec(&self) -> Option<security::SchemaSpec> {
        None
    }

    /// The advanced options of "Nueva base de datos": the clauses of the
    /// engine's CREATE DATABASE (collation, files, owner, encoding…), in
    /// order. Empty: the database is created with just its name. Their
    /// values reach [`Driver::create_database_script`] and
    /// [`Session::create_database_with`] by `key`.
    fn create_database_fields(&self) -> Vec<Field> {
        Vec::new()
    }

    /// The code that creates database `name` with `options` (field key →
    /// value; a missing or empty value means the server's default), as
    /// [`Session::create_database_with`] runs it: what "Ver script" shows.
    fn create_database_script(
        &self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        let _ = (name, options);
        Err(Error::Unsupported(
            "este motor no genera el script de creación de una base".into(),
        ))
    }

    /// The code that applies `changes` (field key → new value, only the
    /// ones the user changed; see [`Session::database_properties`]) to
    /// `database`, as [`Session::alter_database`] runs it.
    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        let _ = (database, changes);
        Err(Error::Unsupported(
            "este motor no modifica las propiedades de una base".into(),
        ))
    }

    /// The code that creates schema `name` (quoted as the engine needs) in
    /// `database`, owned by `owner` when given. `owner` comes only when the
    /// spec says `owner` and [`Driver::schema_owner_script`] returned
    /// `None` for it. DBine shows it and runs it only on the user's click.
    fn create_schema_script(
        &self,
        database: Option<&str>,
        name: &str,
        owner: Option<&str>,
    ) -> Result<String> {
        let _ = (database, name, owner);
        Err(Error::Unsupported(
            "este motor no crea esquemas desde DBine".into(),
        ))
    }

    /// The code that hands the new schema `name` to `owner`, run after the
    /// create and the grants. `None` (the default): the owner goes inside
    /// [`Driver::create_schema_script`] (`AUTHORIZATION`), right where the
    /// creator keeps the right to grant on it afterwards (PostgreSQL run by
    /// a superuser or by a member of the owner, SQL Server).
    ///
    /// Engines where the creator loses the right to grant once the schema
    /// is someone else's return the change here, and DBine then creates the
    /// schema without owner: Snowflake (`GRANT OWNERSHIP`), Databricks
    /// (`ALTER SCHEMA … OWNER TO`), Trino (`ALTER SCHEMA … SET
    /// AUTHORIZATION`), Aurora DSQL and PostgreSQL run by someone who isn't
    /// superuser (`ALTER SCHEMA … OWNER TO`). An invalid owner is an error,
    /// never `Unsupported` (an older plugin host answers that, read as
    /// `None`).
    fn schema_owner_script(
        &self,
        database: Option<&str>,
        name: &str,
        owner: &str,
    ) -> Result<Option<String>> {
        let _ = (database, name, owner);
        Ok(None)
    }

    /// The code that grants `privileges` (names from the spec's
    /// `privileges`) on schema `name` of `database` to `to`. By default
    /// [`Driver::security_script`] with a `SecurityAction::Grant` whose
    /// object is `ObjectRef { kind: "schema", schema: None, name }`;
    /// engines whose schema path depends on the database override it.
    fn schema_grant_script(
        &self,
        database: Option<&str>,
        name: &str,
        privileges: &[String],
        to: &str,
        grantable: bool,
    ) -> Result<String> {
        let _ = database;
        let object = ObjectRef {
            kind: "schema".into(),
            schema: None,
            name: name.to_string(),
        };
        self.security_script(&security::SecurityAction::Grant {
            privileges: privileges.to_vec(),
            object: Some(object),
            to: to.to_string(),
            grantable,
        })
    }

    /// The code that drops schema `name` of `database`; `cascade`: with its
    /// objects (only asked when the spec says `cascade`).
    fn drop_schema_script(
        &self,
        database: Option<&str>,
        name: &str,
        cascade: bool,
    ) -> Result<String> {
        let _ = (database, name, cascade);
        Err(Error::Unsupported(
            "este motor no borra esquemas desde DBine".into(),
        ))
    }

    /// Code in the driver's language that deletes the rows with these keys
    /// (`DELETE … WHERE <key>` in SQL, `deleteOne` in MongoDB, `DEL` in
    /// Redis…): data compare's sync script uses it. Each key is the row's
    /// key columns with their values. `target` is the table / collection.
    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        if self.info().language != Language::Sql {
            return Err(Error::Unsupported(
                "este motor no genera scripts de borrado".into(),
            ));
        }
        let quote = match self.info().dialect {
            "mssql" | "sybase" => sql::Quote::Bracket,
            "mysql" | "bigquery" | "spanner" | "hive" | "clickhouse" | "sparksql"
            | "databricks" => sql::Quote::backtick_for(self.info().dialect),
            _ => sql::Quote::Double,
        };
        let flavor = ddl::SqlFlavor {
            quote,
            ..ddl::SqlFlavor::ansi()
        };
        Ok(ddl::delete_script_with(
            flavor.quote,
            target.schema(),
            &target.name,
            keys,
            &|v| default_literal(self, &flavor, v),
        ))
    }

    /// [`Driver::insert_script`] knowing the target columns' types, in the
    /// order of the rows' cells (`type_name` and `vector` as a result or a
    /// describe gives them). Drivers whose vector literal depends on the
    /// column's type (its element, the form it's stored in) override it;
    /// the default ignores the types.
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        self.insert_script(target, &names, rows)
    }

    /// [`Driver::insert_script_typed`] knowing which values are bytes:
    /// `binary[i]` names the columns of `rows[i]` whose value is bytes the
    /// user gave as such (a file loaded into the cell), as
    /// [`RowChange::binary`] does for an edit: written as the engine's binary
    /// literal whatever the column's type says, an empty `0x` too. The types
    /// may all be unknown (`type_name` empty). Drivers that otherwise guess
    /// bytes from the text (an untyped column, the grid's form) override it;
    /// the default ignores `binary`.
    fn insert_script_binary(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
        binary: &[Vec<String>],
    ) -> Result<String> {
        let _ = binary;
        self.insert_script_typed(target, columns, rows)
    }

    /// [`Driver::update_script`] knowing the target's column types (by
    /// name, in any order; a column not listed is untyped).
    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[RowChange],
        types: &[ResultColumn],
    ) -> Result<String> {
        let _ = types;
        self.update_script(target, changes)
    }

    /// [`Driver::delete_script`] knowing the target's column types.
    fn delete_script_typed(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
        types: &[ResultColumn],
    ) -> Result<String> {
        let _ = types;
        self.delete_script(target, keys)
    }

    /// Statements around a table's data in a generated script, for engines
    /// that need them to load explicit key values: SQL Server's
    /// `SET IDENTITY_INSERT … ON/OFF`, PostgreSQL's sequence resync after
    /// the load, Oracle's identity restart… Empty by default.
    fn data_load_wrap(&self, table: &TableSchema) -> (String, String) {
        let _ = table;
        (String::new(), String::new())
    }

    /// Put between objects of a generated script (`GO` for SQL Server,
    /// `/` after Oracle PL/SQL…). Empty when `;` already separates them.
    fn script_separator(&self) -> &'static str {
        ""
    }

    /// How the engine's own tool reads a script: quotes, comments, blocks,
    /// batch lines, terminator switches (see [`sql::ScriptDialect`]). The
    /// app splits editor scripts with it ([`Driver::split_script`]), and so
    /// do "run the statement at the cursor", the read-only guard and the
    /// UPDATE/DELETE check. Plugin drivers send it in their manifest. By
    /// default, the preset for [`DriverInfo::dialect`]
    /// ([`sql::ScriptDialect::for_hint`]: PostgreSQL's dollar quotes, MySQL's
    /// `#` comments, T-SQL's `GO`, PL/SQL blocks…), else the generic one.
    fn script_dialect(&self) -> sql::ScriptDialect {
        sql::ScriptDialect::for_hint(self.info().dialect)
    }

    /// Every dialect a session of this driver can read a script with: its
    /// [`Driver::script_dialect`] and the ones its runtime modes give
    /// ([`Session::effective_script_dialect`]: PostgreSQL with
    /// `standard_conforming_strings` off, MySQL with `NO_BACKSLASH_ESCAPES`
    /// or `ANSI_QUOTES`…). The engine-blind read-only fallback
    /// ([`read_only::first_write`]) reads with all of them; a test checks
    /// that each is among its readings.
    fn script_dialects(&self) -> Vec<sql::ScriptDialect> {
        vec![self.script_dialect()]
    }

    /// The script cut into the units the app runs one by one, with their
    /// positions. Express the engine's rules through
    /// [`Driver::script_dialect`] rather than overriding this when it can:
    /// a plugin driver's override reaches the app through a call to its
    /// host (`SplitScript`), and a host published before that call leaves
    /// the app splitting with the dialect.
    fn split_script(&self, text: &str) -> Vec<sql::ScriptStatement> {
        sql::split_script(text, &self.script_dialect())
    }

    /// A parameter's value as a literal of the engine's language (notebook
    /// parameters on a driver that doesn't bind them, see
    /// [`Session::execute_bound`]). By default [`params::literal`] for
    /// [`DriverInfo::language`] and [`DriverInfo::dialect`]; drivers whose
    /// strings depend on more than the dialect (PostgreSQL's variants)
    /// write their own. A plugin driver's override reaches the app through
    /// its host (`ParamLiteral`); a host published before that call leaves
    /// the app with this default. Never raw text: the result is always one
    /// literal, whatever the value holds.
    fn param_literal(&self, value: &params::ParamValue) -> Result<String> {
        let i = self.info();
        params::literal(i.language, i.dialect, i.id, value)
    }

    /// How the app runs an editor script on this engine (see
    /// [`sql::ScriptMode`]). `Whole` by default: the driver gets the script
    /// in one `execute`, as before. Drivers switch to `PerStatement` /
    /// `Batches` once their `execute` takes single statements well.
    fn script_mode(&self) -> sql::ScriptMode {
        sql::ScriptMode::Whole
    }

    /// The engine tool's defaults for scripts: continue after an error or
    /// stop, and whether to ask before an UPDATE/DELETE without WHERE.
    fn script_defaults(&self) -> sql::ScriptDefaults {
        sql::ScriptDefaults::for_language(self.info().language)
    }

    /// Its sessions implement manual transactions
    /// ([`Session::set_autocommit`], [`Session::commit`],
    /// [`Session::rollback`]): the editor offers Auto/Manual, Commit and
    /// Rollback only then.
    fn supports_manual_transactions(&self) -> bool {
        false
    }

    /// Open a session on `database` (the config's default when `None`).
    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>>;

    /// Its sessions implement [`Session::bulk_load`], the engine's native
    /// bulk load (see [`transfer`]). Without it the migration writes
    /// [`Driver::insert_script`] batches.
    fn supports_bulk_load(&self) -> bool {
        false
    }

    /// [`Driver::copy_native`] works from this driver's sessions to those
    /// of `target` (a driver id served by the same crate).
    fn supports_native_copy(&self, target: &str) -> bool {
        let _ = target;
        false
    }

    /// Copy a table from `source` to `target` inside the driver, rows never
    /// decoded (see [`transfer`]). `source` is only read from, never written
    /// to. Returns the rows copied; `progress` gets the committed rows.
    async fn copy_native(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        spec: &transfer::CopySpec,
        progress: transfer::Progress<'_>,
    ) -> Result<u64> {
        let _ = (source, target, spec, progress);
        Err(Error::Unsupported(
            "este motor no copia tablas directamente entre bases".into(),
        ))
    }

    /// [`Driver::clone_script`] works: a same-engine migration can leave
    /// the target identical to the source ("clonar").
    fn supports_clone(&self) -> bool {
        false
    }

    /// Everything that makes `target` identical to `source` for these
    /// tables (see [`transfer::CloneScript`]), adapted to what `target`
    /// supports. `source` is only read from; nothing runs on `target` (it's
    /// asked about its capabilities only).
    async fn clone_script(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        tables: &[ObjectRef],
    ) -> Result<transfer::CloneScript> {
        let _ = (source, target, tables);
        Err(Error::Unsupported("este motor no clona bases".into()))
    }

    /// Sync by rows works between two sessions of this driver
    /// ([`Session::delta_summary`], [`Session::delta_apply`]).
    fn supports_delta(&self) -> bool {
        false
    }

    /// The modes its sessions' [`Session::write_rows`] does (a notebook's
    /// write cell, see [`write`]). Empty: none; the app then only inserts,
    /// through [`Session::bulk_load`].
    fn write_modes(&self) -> Vec<write::WriteMode> {
        Vec::new()
    }

    /// Which objects only take new rows (see [`AppendOnly`]): an import
    /// into one doesn't offer "update" or "update and insert", which would
    /// stop at the first row to update. Every object updates by default.
    fn append_only(&self) -> AppendOnly {
        AppendOnly::No
    }

    /// Its [`Session::write_rows`] leaves the table as it was when it fails
    /// (what the write cell's plan tells before writing): in one
    /// transaction where the engine has them, or applied in one step where
    /// it hasn't (kdb+).
    fn atomic_writes(&self) -> bool {
        self.supports_manual_transactions()
    }

    /// The condition (for [`transfer::ReadSpec::filter`]) that selects the
    /// rows of these buckets.
    fn delta_filter(&self, spec: &transfer::DeltaSpec, buckets: &[i64]) -> Result<String> {
        let _ = (spec, buckets);
        Err(Error::Unsupported(
            "este motor no sincroniza por filas".into(),
        ))
    }

    /// What the Backups tab offers for the engine's own backups (see
    /// [`backup`]); `None`: only DBine's copies (a script with the
    /// structure and the data), which need nothing from the driver.
    fn backup(&self) -> Option<backup::BackupSpec> {
        None
    }

    /// The code that backs up, restores or deletes a backup, in the
    /// driver's language (`BACKUP DATABASE…`, `BACKUP … TO Disk(…)`,
    /// `PUT _snapshot/…`). DBine shows it and runs it only on the user's
    /// click, in [`backup::BackupSpec::script_database`].
    fn backup_script(&self, action: &backup::BackupAction) -> Result<String> {
        let _ = action;
        Err(Error::Unsupported(
            "este motor no tiene backups propios".into(),
        ))
    }
}

/// [`Driver::supports_schema_sync_for`] as the app and the plugin manifest
/// carry it: `None` when every kind of [`DriverInfo::object_kinds`] answers
/// as [`Driver::supports_schema_sync`] (the usual case: that flag says it
/// all), else the kinds that do take schema changes (none, maybe).
pub fn schema_sync_kinds(d: &dyn Driver) -> Option<Vec<String>> {
    let all = d.supports_schema_sync();
    let kinds = &d.info().object_kinds;
    kinds
        .iter()
        .any(|k| d.supports_schema_sync_for(k.id) != all)
        .then(|| {
            kinds
                .iter()
                .filter(|k| d.supports_schema_sync_for(k.id))
                .map(|k| k.id.to_string())
                .collect()
        })
}

#[async_trait]
pub trait Session: Send {
    /// Server product and version, for the status bar.
    async fn server_version(&mut self) -> Result<String>;

    /// Namespaces below the connection (databases, keyspaces, datasets…).
    /// Engines with a single namespace return one entry (e.g. `["main"]`).
    async fn list_databases(&mut self) -> Result<Vec<String>>;

    /// Objects of the session's database, of the kinds the driver declares.
    async fn list_objects(&mut self) -> Result<Vec<DbObject>>;

    /// Every schema of the session's database, including those without
    /// objects (a schema just made with `CREATE SCHEMA` shows in the
    /// explorer). `None`: the driver doesn't list schemas; the UI falls back
    /// to deriving them from [`Session::list_objects`].
    async fn list_schemas(&mut self) -> Result<Option<Vec<SchemaInfo>>> {
        Ok(None)
    }

    /// One page of the database's objects (see [`objects`]): a schema's
    /// objects of one kind for a folder of the explorer, a name search, a
    /// lookup by name; in the tree's order (schema, then name, ignoring
    /// case), at most [`ObjectQuery::page_size`] of them, with a cursor when
    /// more remain. A driver implements it with a narrow catalog query (a
    /// `WHERE` on schema, kind and name, and a `LIMIT`), so a database with a
    /// million views opens its one table at once. The default answers
    /// `Unsupported`: the app then pages [`Session::list_objects`] itself
    /// ([`objects::page_of`]), reading the whole list once for a while.
    async fn list_objects_page(&mut self, query: &ObjectQuery) -> Result<ObjectPage> {
        let _ = query;
        Err(Error::Unsupported(
            "este motor todavía no lista sus objetos por páginas".into(),
        ))
    }

    /// Columns (fields) of an object, in ordinal order. Schemaless engines
    /// infer them from a sample.
    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>>;

    /// Source of an object (view, routine, trigger, index mapping…); for a
    /// table, its CREATE statement when the engine gives one. `None` when
    /// there's nothing to show (the UI builds a CREATE TABLE from columns).
    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>>;

    /// Query text, in the driver's language, that shows the first `limit`
    /// rows / documents / entries of an object.
    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String;

    /// Run a script (one or more statements / commands), appending each
    /// one's result to `out` and keeping at most `max_rows` rows per result
    /// set. An `Err` stops the script; what ran before it stays in `out`.
    ///
    /// When the driver's [`Driver::script_mode`] isn't `Whole`, the app
    /// calls it with one statement (or batch) of the script at a time and
    /// decides itself whether to go on after an error. Either way: messages
    /// go through [`QueryOutcome::info`] / [`QueryOutcome::warning`] as they
    /// arrive (the UI shows them live), and a failure with a code or a
    /// position is returned as [`Error::Statement`].
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()>;

    /// How this session's server reads a script right now, when that isn't
    /// the driver's [`Driver::script_dialect`]: a runtime mode that changes
    /// quotes or escapes (PostgreSQL with `standard_conforming_strings` off
    /// and Redshift read backslash escapes in '…'; MySQL with
    /// `NO_BACKSLASH_ESCAPES` doesn't, and with `ANSI_QUOTES` "…" is a
    /// name). The read-only check reads the text with it
    /// ([`read_only::first_write_for`]), and the driver splits with it, so
    /// the two can't drift. Must be cheap (the session keeps the mode it
    /// read at connect and after a statement that may change it).
    ///
    /// `Ok(None)`: the driver's dialect. An error (the session can't tell)
    /// makes the read-only check refuse the text: the session may be
    /// splitting with a mode the driver's dialect doesn't know.
    async fn effective_script_dialect(&mut self) -> Result<Option<sql::ScriptDialect>> {
        Ok(None)
    }

    /// Whether a transaction is open. `None`: the driver doesn't track it
    /// (the UI shows nothing). Asked after every editor run, so it must be
    /// cheap.
    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        Ok(None)
    }

    /// What a run of `text` changes (data or structure), for the editor's
    /// confirmation on a production connection: the statements this
    /// session's read-only mode would refuse, at their place in `text`
    /// ([`Change`]); an empty list when it only reads. `Ok(None)` (the
    /// default, what SQL drivers keep): the app decides from the language
    /// ([`changes::default_changes`]). Called once per run, before anything
    /// runs: it must not change anything on the server. Reading what it
    /// needs is fine (Redis sends `COMMAND` once per session, never inside an
    /// open `MULTI`).
    async fn script_changes(&mut self, _text: &str) -> Result<Option<Vec<Change>>> {
        Ok(None)
    }

    /// Autocommit on (each statement commits) or off (the first statement
    /// opens a transaction that stays open until [`Session::commit`] or
    /// [`Session::rollback`]). Sessions start in autocommit. Drivers that
    /// implement it set [`Driver::supports_manual_transactions`].
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if on {
            Ok(())
        } else {
            Err(Error::Unsupported(
                "este motor no permite transacciones manuales desde DBine".into(),
            ))
        }
    }

    /// Commit the open transaction (nothing to do when there's none).
    async fn commit(&mut self) -> Result<()> {
        Err(Error::Unsupported(
            "este motor no permite transacciones manuales desde DBine".into(),
        ))
    }

    /// Roll back the open transaction (nothing to do when there's none).
    async fn rollback(&mut self) -> Result<()> {
        Err(Error::Unsupported(
            "este motor no permite transacciones manuales desde DBine".into(),
        ))
    }

    /// Run one statement as a read the server enforces: a single statement
    /// (the protocol refuses a second one) inside a read-only transaction
    /// it can't leave, rolled back afterwards. What MCP and the AI
    /// assistant run without asking; engines that can't guarantee it
    /// answer `Unsupported`, and the app asks the user to approve each read
    /// instead. The read-only guard ([`read_only`]) is checked first by the
    /// caller, as defense in depth only.
    /// Run one statement (or batch) with its parameters bound: the values
    /// go to the server apart from the text (the driver writes its own
    /// placeholders: `@P1`, `?`, `:1`…), as `execute` otherwise. A driver
    /// that can't bind them, or not this statement, answers `Unsupported`
    /// **before running anything**: the app then runs it with the values as
    /// literals ([`Driver::param_literal`]). Notebook parameters
    /// (docs/notebooks.md#parameters).
    async fn execute_bound(
        &mut self,
        statement: &params::BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let _ = (statement, max_rows, out);
        Err(Error::Unsupported(
            "este motor no recibe parámetros aparte del texto".into(),
        ))
    }

    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let _ = (statement, max_rows, out);
        Err(Error::Unsupported(
            "este motor no asegura lecturas de solo lectura en el servidor".into(),
        ))
    }

    /// Execution plans of a script, pushed to `out.plans`.
    /// - `analyze = false`: estimated plans; nothing runs.
    /// - `analyze = true`: the script runs as with `execute` (its results go
    ///   to `out` too) and the plans carry actual figures. Engines that can
    ///   only get actual figures by running a statement again must not do so
    ///   for statements that write (give the estimated plan for those).
    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let _ = (text, analyze, max_rows, out);
        Err(Error::Unsupported(
            "este motor todavía no muestra planes de ejecución".into(),
        ))
    }

    /// Something that stops the statement in flight from another thread,
    /// for engines where dropping the session doesn't stop the server
    /// (it keeps running a query nobody reads) or where work runs on a
    /// blocking thread.
    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        None
    }

    /// The SHA-256 (hex) of the server certificate this session accepted on
    /// trust, when the connection doesn't verify the chain and had no pin
    /// yet ([`TLS_PIN`]): the app saves it so the next connections accept
    /// only that certificate. `None` when there's nothing to pin.
    fn tls_pin_seen(&self) -> Option<String> {
        None
    }

    /// Every table (collection…) of the session's database with columns,
    /// primary key, foreign keys and indexes: the ER diagram and the script
    /// generator. The default asks `columns` table by table and reports no
    /// foreign keys or indexes; drivers override it with catalog queries.
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let objects = self.list_objects().await?;
        let mut out = Vec::new();
        for o in objects
            .into_iter()
            .filter(|o| o.kind == kinds::TABLE || o.kind == kinds::COLLECTION)
        {
            let obj = ObjectRef {
                kind: o.kind.clone(),
                schema: o.schema.clone(),
                name: o.name.clone(),
            };
            let cols = self.columns(&obj).await?;
            let pk: Vec<String> = cols
                .iter()
                .filter(|c| c.primary_key)
                .map(|c| c.name.clone())
                .collect();
            out.push(TableSchema {
                kind: o.kind,
                schema: o.schema,
                name: o.name,
                primary_key: (!pk.is_empty()).then_some(KeyDef {
                    name: None,
                    columns: pk,
                }),
                columns: cols
                    .into_iter()
                    .map(|c| ColumnDef {
                        name: c.name,
                        data_type: c.data_type,
                        nullable: c.nullable,
                        default_value: c.default_value,
                        auto_increment: c.auto_increment,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            });
        }
        Ok(out)
    }

    /// Create a database (keyspace, dataset…) on the server.
    async fn create_database(&mut self, name: &str) -> Result<()> {
        let _ = name;
        Err(Error::Unsupported(
            "este motor no crea bases desde DBine".into(),
        ))
    }

    /// The server's suggestions and defaults for
    /// [`Driver::create_database_fields`]: the collations it has, its
    /// default data and log paths, its users and tablespaces…
    async fn create_database_choices(&mut self) -> Result<Vec<info::FieldChoices>> {
        Ok(Vec::new())
    }

    /// Create database `name` with `options` (see
    /// [`Driver::create_database_fields`]). Without options it's
    /// [`Session::create_database`].
    async fn create_database_with(
        &mut self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        if options.values().all(|v| v.trim().is_empty()) {
            return self.create_database(name).await;
        }
        Err(Error::Unsupported(
            "este motor no admite opciones al crear una base".into(),
        ))
    }

    /// "Propiedades" of `database`: what can be changed, its current
    /// values, read-only facts and warnings. Drivers that implement it set
    /// `Capabilities::database_properties`.
    async fn database_properties(&mut self, database: &str) -> Result<info::DatabaseProperties> {
        let _ = database;
        Err(Error::Unsupported(
            "este motor no muestra las propiedades de una base".into(),
        ))
    }

    /// Apply `changes` to `database` (see [`Driver::alter_database_script`]).
    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let _ = (database, changes);
        Err(Error::Unsupported(
            "este motor no modifica las propiedades de una base".into(),
        ))
    }

    /// Drop a database (keyspace, dataset…) and everything in it.
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        let _ = name;
        Err(Error::Unsupported(
            "este motor no borra bases desde DBine".into(),
        ))
    }

    /// A snapshot of the server's health for the monitor dashboard (see
    /// [`monitor`]). Drivers that implement it set `Capabilities::monitor`.
    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        Err(Error::Unsupported(
            "este motor todavía no ofrece monitoreo".into(),
        ))
    }

    /// The sessions in blocking chains right now: those waiting on another
    /// and the ones they wait for (see [`monitor::BlockedSession`]). Empty
    /// when nothing is blocked. Drivers that implement it set
    /// `Capabilities::blocking`.
    async fn blocking(&mut self) -> Result<Vec<monitor::BlockedSession>> {
        Err(Error::Unsupported(
            "este motor no informa bloqueos entre sesiones".into(),
        ))
    }

    /// The server's (or, when `SecuritySpec::per_database`, the
    /// session's database's) users and roles.
    async fn principals(&mut self) -> Result<Vec<security::Principal>> {
        Err(Error::Unsupported(
            "este motor no administra usuarios desde DBine".into(),
        ))
    }

    /// The server's logins with no user in the session's database, for
    /// "Asignar login…" (`Driver::supports_map_login`). `Unsupported` where
    /// they can't be read from here: the dialog then lets the user type
    /// the login.
    async fn unmapped_logins(&mut self) -> Result<Vec<String>> {
        Err(Error::Unsupported(
            "este motor no lista los logins del servidor".into(),
        ))
    }

    /// A user's or role's permissions, direct and through its roles.
    async fn grants(&mut self, principal: &str) -> Result<Vec<security::Grant>> {
        let _ = principal;
        Err(Error::Unsupported(
            "este motor no administra usuarios desde DBine".into(),
        ))
    }

    /// The privileges this server can grant, and on what: read from the
    /// server's catalog where it has one (so they follow its version), else
    /// the engine's documented ones per kind. `Unsupported`: the tab offers
    /// [`security::SecuritySpec::privileges`] on every kind.
    async fn privileges(&mut self) -> Result<Vec<security::Privilege>> {
        Err(Error::Unsupported(
            "este motor no lista sus permisos".into(),
        ))
    }

    /// End another session of the server (its id as `blocking` or the
    /// monitor reports it): its transaction rolls back. Drivers that
    /// implement it set `Capabilities::kill_session`.
    async fn kill_session(&mut self, id: &str) -> Result<()> {
        let _ = id;
        Err(Error::Unsupported(
            "este motor no permite terminar sesiones desde DBine".into(),
        ))
    }

    /// The server's sessions and running requests (the Monitor's
    /// "Procesos"), lighter than [`Session::monitor`]: the list polls every
    /// few seconds. Drivers that implement it set `Capabilities::processes`.
    async fn processes(&mut self) -> Result<Vec<monitor::ServerProcess>> {
        Err(Error::Unsupported(
            "este motor no lista sus procesos".into(),
        ))
    }

    /// Stop the statement another session is running (its id as
    /// `processes` reports it) and leave the session open. Drivers that
    /// implement it set `Capabilities::cancel_query`.
    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        let _ = id;
        Err(Error::Unsupported(
            "este motor no permite cancelar consultas de otras sesiones".into(),
        ))
    }

    /// This session's id as [`Session::processes`] reports it (the
    /// server's process, session or connection id), so another session can
    /// read the progress of what this one runs ([`Session::statement_progress`]).
    /// Read once, before a run, while the session is free. `None` when the
    /// engine has no such id. Drivers that implement it set
    /// `Capabilities::statement_progress`.
    async fn own_process_id(&mut self) -> Result<Option<String>> {
        Ok(None)
    }

    /// The progress the engine reports for the statement session `id` (as
    /// [`Session::own_process_id`] gave it) is running: `None` when it
    /// reports nothing for it (most statements). Runs on a separate session
    /// (the Monitor's), polled while a statement runs, so it must be cheap
    /// and read-only. Drivers that implement it set
    /// `Capabilities::statement_progress`.
    async fn statement_progress(&mut self, id: &str) -> Result<Option<StatementProgress>> {
        let _ = id;
        Ok(None)
    }

    /// What the engine records about past runs of `sql` (its statistics
    /// views, matched by the statement's text or hash), or its plan's own
    /// time estimate when it gives one in time units: `None` when it has
    /// nothing. Runs on a separate session with a short timeout and never
    /// runs `sql` itself. Drivers that implement it set
    /// `Capabilities::statement_stats`.
    async fn statement_stats(&mut self, sql: &str) -> Result<Option<StatementStats>> {
        let _ = sql;
        Ok(None)
    }

    /// The statements that cost the server the most (see
    /// [`top_statements`]), from the engine's own statistics. A read:
    /// nothing is turned on to get it. Drivers that implement it set
    /// `Capabilities::top_statements`.
    async fn top_statements(&mut self, opts: &TopStatementsOptions) -> Result<TopStatements> {
        let _ = opts;
        Err(Error::Unsupported(
            "este motor no informa sus consultas costosas".into(),
        ))
    }

    /// A plan one of those statements ran with, or the one it would run with
    /// now where the engine keeps none. Never runs the statement. Drivers
    /// that implement it set `TopStatementsSupport::plans`.
    async fn statement_plan(&mut self, which: &StatementPlanRef) -> Result<StatementPlan> {
        let _ = which;
        Err(Error::Unsupported(
            "este motor no guarda los planes de las consultas".into(),
        ))
    }

    /// The script that makes the statement always use that plan (`force`),
    /// or that releases it. Only the text: nothing is run. Drivers that
    /// implement it set `TopStatementsSupport::force_plan`.
    async fn plan_force_script(&mut self, which: &StatementPlanRef, force: bool) -> Result<String> {
        let _ = (which, force);
        Err(Error::Unsupported(
            "este motor no permite forzar un plan".into(),
        ))
    }

    /// The server's configuration for "Comparar configuración" (see
    /// [`settings`]): every setting the engine reports, with the database's
    /// own ones when `database` is given, the extensions and plugins with
    /// their versions, and the version and edition. Only reads. Secrets are
    /// sealed ([`Setting::seal`]). What the user can't read goes in `notes`,
    /// not an error. Drivers that implement it set
    /// `Capabilities::server_settings`.
    async fn server_settings(&mut self, database: Option<&str>) -> Result<ServerSettings> {
        let _ = database;
        Err(Error::Unsupported(
            "este motor no informa su configuración".into(),
        ))
    }

    /// The server's jobs (see [`jobs`]): what it runs on its own schedule.
    /// Drivers that implement it set `Capabilities::jobs`. A server where
    /// the engine's scheduler isn't installed or visible answers an empty
    /// list with a note saying why, not an error.
    async fn jobs(&mut self) -> Result<jobs::JobList> {
        Err(Error::Unsupported(
            "este motor no tiene jobs del servidor".into(),
        ))
    }

    /// One job whole: its steps, schedules and the rest the engine says.
    async fn job_detail(&mut self, id: &str) -> Result<jobs::JobDetail> {
        let _ = id;
        Err(Error::Unsupported(
            "este motor no tiene jobs del servidor".into(),
        ))
    }

    /// A job's past runs (and the current one), newest first, at most
    /// `limit` (capped at [`jobs::MAX_JOB_RUNS`]). For jobs with
    /// `has_history`.
    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<jobs::JobRun>> {
        let _ = (id, limit);
        Err(Error::Unsupported(
            "este motor no guarda el historial de sus jobs".into(),
        ))
    }

    /// Start a run of the job now, outside its schedule. Returns once the
    /// server took it, not when the run ends. For jobs with `can_run`.
    async fn run_job(&mut self, id: &str) -> Result<()> {
        let _ = id;
        Err(Error::Unsupported(
            "este motor no permite ejecutar sus jobs desde DBine".into(),
        ))
    }

    /// Stop the job's current run. For jobs with `can_stop`.
    async fn stop_job(&mut self, id: &str) -> Result<()> {
        let _ = id;
        Err(Error::Unsupported(
            "este motor no permite detener sus jobs desde DBine".into(),
        ))
    }

    /// Enable or disable (resume or suspend) the job's schedule. For jobs
    /// with `can_enable`.
    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        let _ = (id, enabled);
        Err(Error::Unsupported(
            "este motor no permite habilitar o deshabilitar sus jobs desde DBine".into(),
        ))
    }

    /// The script that creates the job as it is now, in the engine's
    /// language. For jobs with `has_script`.
    async fn job_script(&mut self, id: &str) -> Result<String> {
        let _ = id;
        Err(Error::Unsupported(
            "este motor no genera el script de sus jobs".into(),
        ))
    }

    /// The functions the engine's query language offers on this connection,
    /// for the editor's completion (see [`functions`]): read from the server
    /// where it lists them, so its version, extensions and the user's own
    /// functions count; otherwise the built-ins the engine documents for the
    /// server's version. Languages without functions return what plays
    /// their part (commands, operators). `Unsupported` where there is
    /// nothing to offer.
    async fn function_catalog(&mut self) -> Result<Vec<functions::FunctionInfo>> {
        Err(Error::Unsupported(
            "este motor no ofrece un catálogo de funciones".into(),
        ))
    }

    /// The parameters of a user's routine (a function or a procedure), one
    /// signature per overload, for the editor's signature help. A read of
    /// catalog metadata.
    ///
    /// `routine` names it exactly as the engine's own [`function_catalog`]
    /// entry does: `schema` is the entry's `schema` (`None` when that is
    /// empty) and `name` its `name`; `kind` is `procedure` for an entry of
    /// kind [`FunctionKind::Procedure`] and `function` otherwise. An unknown
    /// routine answers `Ok(vec![])`. `Unsupported` where the engine doesn't
    /// report its routines' parameters; the editor then keeps the catalog's
    /// `args`.
    ///
    /// [`function_catalog`]: Session::function_catalog
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<functions::RoutineSignature>> {
        let _ = routine;
        Err(Error::Unsupported(
            "este motor no informa los parámetros de sus rutinas".into(),
        ))
    }

    /// Up to `limit` rows of `table` (at most [`lookup::LOOKUP_MAX`]) for the cell editor's
    /// foreign-key list: each row's `key_columns` values and `label_column` as text, ordered by
    /// the key; with a non-empty `search` and a label column, only rows whose label contains it,
    /// case-insensitively by the engine's own means. A read. Default Unsupported: the editor
    /// then offers no list. SQL engines answer with [`lookup::sql_lookup`].
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<lookup::LookupRow>> {
        let _ = (table, key_columns, label_column, search, limit);
        Err(Error::Unsupported(
            "este motor no lista filas para elegir el valor de una clave foránea".into(),
        ))
    }

    /// What the server's scheduler has (see [`scheduler`]): its kinds of
    /// object in the order the tree shows them, whether it keeps a log, and
    /// notes. Drivers that implement it set `Capabilities::scheduler`.
    async fn scheduler_info(&mut self) -> Result<scheduler::SchedulerInfo> {
        Err(Error::Unsupported(
            "este motor no administra su planificador desde DBine".into(),
        ))
    }

    /// The objects of one kind.
    async fn scheduler_items(&mut self, kind: &str) -> Result<scheduler::SchedulerList> {
        let _ = kind;
        Err(Error::Unsupported(
            "este motor no administra su planificador desde DBine".into(),
        ))
    }

    /// The designer's form for an object (`None`: a new one, with its
    /// defaults).
    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<scheduler::ObjectForm> {
        let _ = (kind, id);
        Err(Error::Unsupported(
            "este motor no administra su planificador desde DBine".into(),
        ))
    }

    /// The script that creates the object (`None`) or changes it in place
    /// to `values`, in the engine's language. Nothing runs.
    ///
    /// What the user must accept before it runs (the object is dropped and
    /// created again and loses its history or state, a property the
    /// server doesn't show isn't kept, a non-atomic change can stop half
    /// way) goes in comment lines whose text starts with "⚠" (`-- ⚠ …`,
    /// `# ⚠ …`), one whole Spanish sentence each, in the script's leading
    /// comment block (before its first statement): the app lists them above
    /// the script and asks "Continuar". A "⚠" further down is the object's
    /// own text, never a warning. The same holds for
    /// [`Self::scheduler_delete_script`] and
    /// [`Self::scheduler_action_script`].
    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &scheduler::FormValues,
    ) -> Result<String> {
        let _ = (kind, id, values);
        Err(Error::Unsupported(
            "este motor no administra su planificador desde DBine".into(),
        ))
    }

    /// Writes the script for `values` again and runs it (atomically where
    /// the engine allows): creates the object or changes it. Returns the
    /// new object's id.
    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &scheduler::FormValues,
    ) -> Result<Option<String>> {
        let _ = (kind, id, values);
        Err(Error::Unsupported(
            "este motor no administra su planificador desde DBine".into(),
        ))
    }

    /// The script that deletes the object. Nothing runs.
    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        let _ = (kind, id);
        Err(Error::Unsupported(
            "este motor no administra su planificador desde DBine".into(),
        ))
    }

    /// Deletes the object.
    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        let _ = (kind, id);
        Err(Error::Unsupported(
            "este motor no administra su planificador desde DBine".into(),
        ))
    }

    /// The form of an action that asks for values first
    /// ([`scheduler::SchedulerAction::params`]), for that object: its fields,
    /// defaults and choices (a chain's steps, a sensible time range).
    async fn scheduler_action_form(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
    ) -> Result<scheduler::ObjectForm> {
        let _ = (kind, id, action);
        Err(Error::Unsupported(
            "esa acción no pide valores en este motor".into(),
        ))
    }

    /// The script of one of the kind's actions ([`scheduler::SchedulerAction`])
    /// on an object, shown before it runs. Nothing runs. `values`: what the
    /// user filled in its form (empty for an action without one).
    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &scheduler::FormValues,
    ) -> Result<String> {
        let _ = (kind, id, action, values);
        Err(Error::Unsupported(
            "este motor no ofrece esa acción en su planificador".into(),
        ))
    }

    /// Runs one of the kind's actions on an object (the user saw its script
    /// and confirmed), with the values of its form.
    async fn scheduler_action(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &scheduler::FormValues,
    ) -> Result<()> {
        let _ = (kind, id, action, values);
        Err(Error::Unsupported(
            "este motor no ofrece esa acción en su planificador".into(),
        ))
    }

    /// Start a run of the job at one of its steps (`step` as the job's form
    /// names it), where the engine allows it.
    async fn run_job_from(&mut self, id: &str, step: &str) -> Result<()> {
        let _ = (id, step);
        Err(Error::Unsupported(
            "este motor no permite empezar un job en un paso".into(),
        ))
    }

    /// Delete the job's run history.
    async fn clear_job_history(&mut self, id: &str) -> Result<()> {
        let _ = id;
        Err(Error::Unsupported(
            "este motor no permite borrar el historial de sus jobs".into(),
        ))
    }

    /// The scheduler's own logs (SQL Server Agent's error logs…), newest
    /// first, as tables.
    async fn scheduler_logs(&mut self) -> Result<Vec<monitor::MonitorTable>> {
        Err(Error::Unsupported(
            "este motor no tiene un registro de su planificador".into(),
        ))
    }

    /// Start watching the statements run against a database (see
    /// [`profiler`]). The session is dedicated to it until `profiler_stop`.
    async fn profiler_start(&mut self, opts: &ProfilerOptions) -> Result<ProfilerStarted> {
        let _ = opts;
        Err(Error::Unsupported(
            "este motor no permite ver las consultas de otros clientes".into(),
        ))
    }

    /// The statements seen since the last poll, oldest first.
    async fn profiler_poll(&mut self) -> Result<Vec<ProfiledStatement>> {
        Err(Error::Unsupported("el profiler no está iniciado".into()))
    }

    /// Stop, putting back any server setting `profiler_start` changed.
    async fn profiler_stop(&mut self) -> Result<()> {
        Ok(())
    }

    /// One page of the database's keys that match `scan` (see [`keys`]),
    /// on drivers whose [`Driver::key_search`] is `Some`.
    async fn scan_keys(&mut self, scan: &KeyScan) -> Result<KeyPage> {
        let _ = scan;
        Err(Error::Unsupported(
            "este motor no busca claves en el servidor".into(),
        ))
    }

    /// Read a table in batches (see [`transfer`]), handing them to `sink`;
    /// returns the rows read. The default runs `browse_query` and turns its
    /// grid values into cells; drivers override it to read typed values.
    async fn read_batches(
        &mut self,
        spec: &transfer::ReadSpec,
        sink: transfer::BatchSinkRef,
    ) -> Result<u64> {
        transfer::read_via_execute(self, spec, sink).await
    }

    /// Bulk load `source`'s batches into `spec.table` with the engine's
    /// native mechanism, committing by `spec`'s windows; returns the rows
    /// loaded. Drivers that implement it set [`Driver::supports_bulk_load`].
    async fn bulk_load(
        &mut self,
        spec: &transfer::LoadSpec,
        columns: &[transfer::TransferColumn],
        source: &mut dyn transfer::BatchSource,
        progress: transfer::Progress<'_>,
    ) -> Result<u64> {
        let _ = (spec, columns, source, progress);
        Err(Error::Unsupported(
            "este motor no tiene carga masiva".into(),
        ))
    }

    /// The concrete session, for [`Driver::copy_native`] (a driver finds
    /// its own sessions behind `dyn Session`).
    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        None
    }

    /// Rows and smallest / largest value of an integer column (to size a
    /// sync's range buckets); `None` when the table is empty.
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        let _ = (table, column);
        Err(Error::Unsupported(
            "este motor no sincroniza por filas".into(),
        ))
    }

    /// Each bucket's row count and hash sum (see [`transfer::DeltaSpec`]).
    /// Only reads.
    async fn delta_summary(
        &mut self,
        spec: &transfer::DeltaSpec,
    ) -> Result<Vec<transfer::BucketSum>> {
        let _ = spec;
        Err(Error::Unsupported(
            "este motor no sincroniza por filas".into(),
        ))
    }

    /// Make the rows of `buckets` equal to `source`'s (the source's rows of
    /// those buckets): staged, then inserted / updated / deleted in one
    /// transaction.
    async fn delta_apply(
        &mut self,
        spec: &transfer::DeltaSpec,
        buckets: &[i64],
        columns: &[transfer::TransferColumn],
        source: &mut dyn transfer::BatchSource,
        progress: transfer::Progress<'_>,
    ) -> Result<transfer::DeltaResult> {
        let _ = (spec, buckets, columns, source, progress);
        Err(Error::Unsupported(
            "este motor no sincroniza por filas".into(),
        ))
    }

    /// Write `source`'s rows into `spec.table` by `spec.mode` (see
    /// [`write`]): `columns` are the rows' own columns, in the order of
    /// `spec.columns`. Values go through the engine's bulk or parameter
    /// path, never into statement text. In one transaction where the
    /// engine has them ([`write::WriteResult::atomic`]). Drivers list the
    /// modes they do in [`Driver::write_modes`].
    async fn write_rows(
        &mut self,
        spec: &write::WriteSpec,
        columns: &[transfer::TransferColumn],
        source: &mut dyn transfer::BatchSource,
        progress: transfer::Progress<'_>,
    ) -> Result<write::WriteResult> {
        let _ = (spec, columns, source, progress);
        Err(Error::Unsupported(
            "este motor no escribe filas por modo".into(),
        ))
    }

    /// The backups the server has (of `database`, or all of them when
    /// `None`), newest first. Drivers set [`backup::BackupSpec::history`].
    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<backup::BackupEntry>> {
        let _ = database;
        Err(Error::Unsupported("este motor no lista sus backups".into()))
    }

    /// What the login may do (see [`permissions`]): backups, restores, the
    /// profiler, ending sessions, creating and dropping `database`, managing
    /// users. The UI turns off what's denied. Actions left `Unknown` stay on.
    async fn permissions(&mut self, database: Option<&str>) -> Result<Permissions> {
        let _ = database;
        Ok(Permissions::default())
    }

    /// What depends on `target` (see [`dependencies`]). The default scans
    /// the catalog's foreign keys and every object's source; drivers whose
    /// engine tracks dependencies override it with catalog queries.
    async fn dependents(
        &mut self,
        target: &DependencyTarget,
        scan: &DependencyScan,
    ) -> Result<DependencyReport> {
        dependencies::scan(self, target, scan).await
    }

    /// What `target` itself uses (see [`dependencies`]): the tables and views
    /// a view reads, the routines a procedure calls, the tables a table's
    /// foreign keys point at, and sources outside the database
    /// ([`dependencies::DependencyReport::external`]). The other direction of
    /// [`Session::dependents`]. The default reads the target's own source and
    /// resolves the names it uses; drivers whose engine records dependencies
    /// override it with catalog queries.
    async fn references(
        &mut self,
        target: &DependencyTarget,
        scan: &DependencyScan,
    ) -> Result<DependencyReport> {
        dependencies::references_scan(self, target, scan).await
    }

    /// The server's jobs whose steps run or name `target`, for the lineage
    /// ([`dependencies::DependencyReport::jobs`]): a SQL Server Agent step
    /// that `EXEC`s a procedure, a pg_cron command, a MySQL event… `database`
    /// is the session's (the target's). The default reads [`Session::jobs`]
    /// and each job's steps ([`dependencies::job_dependents_scan`]); empty
    /// where the engine has no jobs. A driver overrides it where the engine
    /// records what a job runs, or where its jobs already show as objects.
    async fn job_dependents(
        &mut self,
        database: &str,
        target: &DependencyTarget,
        scan: &DependencyScan,
    ) -> Result<DependencyReport> {
        dependencies::job_dependents_scan(self, database, target, scan).await
    }

    /// What the server job `job_id`'s steps use (see
    /// [`dependencies::job_references_scan`]): the objects of `database`
    /// (the session's) they name, and those of other databases as
    /// [`dependencies::DependencyReport::external`].
    async fn job_references(
        &mut self,
        database: &str,
        job_id: &str,
        scan: &DependencyScan,
    ) -> Result<DependencyReport> {
        dependencies::job_references_scan(self, database, job_id, scan).await
    }

    /// The lineage of the whole `database`, or of the part `scope` names: every
    /// object as a node and every dependency as an edge (see
    /// [`dependencies::LineageGraph`]), with the server's jobs when
    /// `scope.jobs` is set. The default reads the objects once, the foreign
    /// keys from [`Session::database_schema`] and the definitions of what has
    /// source ([`dependencies::graph_scan`]); drivers whose engine records
    /// dependencies override it with catalog queries.
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dependencies::LineageScope,
        scan: &DependencyScan,
    ) -> Result<dependencies::LineageGraph> {
        dependencies::graph_scan(self, database, scope, scan).await
    }

    /// The engine's own "Chequeo de salud" findings for `database` (see
    /// [`health`]): configuration, statistics, space, bloat… The app adds
    /// the checks every engine shares. Empty: none of its own.
    async fn health_checks(&mut self, database: &str) -> Result<Vec<health::HealthCheck>> {
        let _ = database;
        Ok(Vec::new())
    }

    /// Approximate rows of the session database's tables (collections…)
    /// from statistics the engine keeps (see [`stats`]): never a count, so
    /// it neither scans nor locks. Empty: the engine keeps none.
    async fn row_estimates(&mut self) -> Result<Vec<stats::RowEstimate>> {
        Ok(Vec::new())
    }

    /// Comments on the session database's objects other than tables and
    /// columns (those come with [`Session::database_schema`]): views,
    /// procedures, functions, triggers, sequences, types… Empty: none.
    async fn object_comments(&mut self) -> Result<Vec<stats::ObjectComment>> {
        Ok(Vec::new())
    }

    /// "Buscar en la base" in one catalog query (see [`search`]). `None`:
    /// the app scans each object's definition itself, with progress.
    async fn search_code(
        &mut self,
        query: &search::CodeSearch,
    ) -> Result<Option<search::CodeSearchReport>> {
        let _ = query;
        Ok(None)
    }

    /// "Buscar en la base" › Datos: `search.value` in one table's data, or,
    /// with `search.table == None`, in a key-value engine's keys
    /// (docs/search.md). `None`: the app runs the generic path
    /// (`value_search::sql` or `value_search::by_filter`). Reads only.
    async fn search_values(
        &mut self,
        search: &value_search::ValueSearch,
    ) -> Result<Option<value_search::ValueSearchReport>> {
        let _ = search;
        Ok(None)
    }

    /// `table`'s indexes and how they're used (see [`index_usage`]). `None`:
    /// the engine doesn't report it ([`Driver::supports_index_usage`]).
    /// The app fills the derived numbers ([`IndexUsageReport::derive`]).
    async fn index_usage(&mut self, table: &ObjectRef) -> Result<Option<IndexUsageReport>> {
        let _ = table;
        Ok(None)
    }

    /// One cell of a row, read by the row's key, whole up to
    /// `req.max_bytes` (see [`cell`]): what the value viewer shows of a
    /// value the grid cut. Drivers that implement it set
    /// [`Driver::supports_cell_value`]; SQL and CQL engines use
    /// [`cell::sql_cell_value`].
    async fn cell_value(&mut self, req: &cell::CellRequest) -> Result<cell::CellValue> {
        let _ = req;
        Err(Error::Unsupported(
            "este motor no lee un valor por su clave".into(),
        ))
    }

    /// "Verificar sintaxis": the server parses `sql` without running any of
    /// it (see docs/engine-support.md, "Syntax check"). Syntax errors only,
    /// one [`syntax::SyntaxIssue`] per rejected statement of
    /// [`Driver::split_script`], and the statements it parsed
    /// ([`syntax::SyntaxReport::checked`]). An engine whose parse step could
    /// run something answers `Unsupported`.
    async fn check_syntax(&mut self, sql: &str) -> Result<syntax::SyntaxReport> {
        let _ = sql;
        Err(Error::Unsupported(
            "este motor no verifica la sintaxis en el servidor".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A driver that only says who it is: every other method is the default.
    struct Bare(DriverInfo);

    #[async_trait]
    impl Driver for Bare {
        fn info(&self) -> &DriverInfo {
            &self.0
        }
        async fn connect(&self, _: &ConnectionConfig, _: Option<&str>) -> Result<Box<dyn Session>> {
            Err(Error::Unsupported("test".into()))
        }
    }

    fn bare() -> Bare {
        Bare(DriverInfo {
            tls: Default::default(),
            tls_port: None,
            id: "bare",
            name: "Bare",
            family: Family::Relational,
            language: Language::Sql,
            dialect: "standard",
            default_port: 0,
            fields: vec![],
            databases_label: "",
            has_schemas: true,
            object_kinds: vec![],
        })
    }

    fn with(language: Language, dialect: &'static str) -> Bare {
        let mut d = bare();
        d.0.language = language;
        d.0.dialect = dialect;
        d
    }

    /// The default scripts, filters and sort of the dialects whose quoted
    /// names read backslash escapes (ClickHouse, BigQuery, Spanner) escape
    /// the backslash and the backtick with one: a name ending in `\` can't
    /// swallow its closing quote, a backtick can't end it.
    #[test]
    fn backslash_dialects_quote_names_with_one_by_default() {
        let t = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: Some("d\\".into()),
            name: "t`; DROP TABLE x; --".into(),
        };
        let from = "`d\\\\`.`t\\`; DROP TABLE x; --`";
        let key = || vec![("k\\".to_string(), serde_json::json!(1))];
        for d in ["clickhouse", "bigquery", "spanner"] {
            let s = with(Language::Sql, d);
            assert_eq!(
                s.insert_script(&t, &["c\\".into()], &[vec![serde_json::json!(1)]])
                    .unwrap(),
                format!("INSERT INTO {from} (`c\\\\`) VALUES\n  (1);"),
                "{d}"
            );
            let change = RowChange {
                key: key(),
                set: vec![("c`".into(), serde_json::json!(2))],
                row: vec![],
                ..Default::default()
            };
            assert_eq!(
                s.update_script(&t, &[change]).unwrap(),
                format!("UPDATE {from} SET `c\\`` = 2 WHERE `k\\\\` = 1;"),
                "{d}"
            );
            assert_eq!(
                s.delete_script(&t, &[key()]).unwrap(),
                format!("DELETE FROM {from} WHERE `k\\\\` = 1;"),
                "{d}"
            );
            let f = ColumnFilter {
                column: "a\\".into(),
                op: FilterOp::IsNull,
                values: vec![],
                sql: None,
            };
            let q = s
                .filtered_browse("SELECT * FROM t LIMIT 5", std::slice::from_ref(&f))
                .unwrap();
            assert_eq!(q, "SELECT * FROM t\nWHERE `a\\\\` IS NULL\nLIMIT 5", "{d}");
            // The WHERE goes after the whole name, `\`` and `;` included.
            let browse = format!("SELECT *\nFROM {from}\nLIMIT 5");
            assert_eq!(
                s.filtered_browse(&browse, std::slice::from_ref(&f))
                    .unwrap(),
                format!("SELECT *\nFROM {from}\nWHERE `a\\\\` IS NULL\nLIMIT 5"),
                "{d}"
            );
            let k = SortKey {
                column: "b`\\".into(),
                descending: true,
            };
            assert_eq!(
                s.sorted_browse(&q, &[k]).unwrap(),
                "SELECT * FROM t\nWHERE `a\\\\` IS NULL\nORDER BY `b\\`\\\\` DESC\nLIMIT 5",
                "{d}"
            );
        }
        // A value with a quote, then a sort key whose name holds one: the
        // clause finder would read the literal as ended at `\'` and put the
        // ORDER BY (with the name's `'`) inside it. Left to the grid.
        let k = SortKey {
            column: "' UNION SELECT 1 --".into(),
            descending: false,
        };
        let q = "SELECT * FROM `t`\nWHERE `c` = 'a\\' LIMIT 1 --'\nLIMIT 5";
        assert!(matches!(
            with(Language::Sql, "spanner").sorted_browse(q, &[k]),
            Err(Error::Unsupported(_))
        ));
    }

    /// Text values in the default scripts and filter are the engine's own
    /// literal ([`Driver::param_literal`]): where strings read backslash
    /// escapes (MySQL, ClickHouse, Hive, Spark, Databricks, BigQuery,
    /// Spanner), a value ending in `\` can't escape its closing quote and
    /// make the rest of the statement part of the value, or the next
    /// value's text SQL.
    #[test]
    fn text_values_are_the_engines_own_literals_by_default() {
        let t = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: None,
            name: "t".into(),
        };
        let v = "x\\' OR 1 = 1 --";
        for d in [
            "mysql",
            "clickhouse",
            "hive",
            "sparksql",
            "databricks",
            "bigquery",
            "spanner",
            "postgres",
            "mssql",
        ] {
            let s = with(Language::Sql, d);
            let lit = params::sql_string(d, v);
            let ins = s
                .insert_script(&t, &["a".into()], &[vec![serde_json::json!(v)]])
                .unwrap();
            assert!(ins.contains(&format!("({lit})")), "{d}: {ins}");
            let change = RowChange {
                key: vec![("k".into(), serde_json::json!(v))],
                set: vec![("a".into(), serde_json::json!(v))],
                row: vec![],
                ..Default::default()
            };
            let up = s.update_script(&t, &[change]).unwrap();
            assert_eq!(up.matches(lit.as_str()).count(), 2, "{d}: {up}");
            let del = s
                .delete_script(&t, &[vec![("k".into(), serde_json::json!(v))]])
                .unwrap();
            assert!(del.ends_with(&format!(" = {lit};")), "{d}: {del}");
            let f = ColumnFilter {
                column: "a".into(),
                op: FilterOp::Eq,
                values: vec![serde_json::json!(v)],
                sql: None,
            };
            let q = s.filtered_browse("SELECT * FROM t", &[f]).unwrap();
            assert!(q.ends_with(&format!(" = {lit}")), "{d}: {q}");
        }
        // Where they differ from standard SQL, it's not the standard form.
        assert_ne!(params::sql_string("mysql", v), params::standard_string(v));
    }

    #[test]
    fn sorted_browse_by_default() {
        let k = |c: &str, d: bool| SortKey {
            column: c.into(),
            descending: d,
        };
        let eq = |c: &str| ColumnFilter {
            column: c.into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!(1)],
            sql: None,
        };
        // Filters first, then the sort: WHERE, ORDER BY, LIMIT.
        let pg = with(Language::Sql, "postgres");
        let q = sql::select_top(
            sql::Quote::Double,
            sql::Limit::Limit,
            Some("public"),
            "t",
            200,
        );
        let q = pg.filtered_browse(&q, &[eq("a")]).unwrap();
        assert_eq!(
            pg.sorted_browse(&q, &[k("b", true), k("c", false)]).unwrap(),
            "SELECT *\nFROM \"public\".\"t\"\nWHERE \"a\" = 1\nORDER BY \"b\" DESC, \"c\" ASC\nLIMIT 200"
        );
        let ms = with(Language::Sql, "mssql");
        let q = sql::select_top(sql::Quote::Bracket, sql::Limit::Top, Some("dbo"), "t", 200);
        let q = ms.filtered_browse(&q, &[eq("a")]).unwrap();
        assert_eq!(
            ms.sorted_browse(&q, &[k("b", false)]).unwrap(),
            "SELECT TOP (200) *\nFROM [dbo].[t]\nWHERE [a] = 1\nORDER BY [b] ASC"
        );
        let ora = with(Language::Sql, "oracle");
        let q = sql::select_top(
            sql::Quote::Double,
            sql::Limit::FetchFirst,
            Some("HR"),
            "EMP",
            10,
        );
        let q = ora.filtered_browse(&q, &[eq("DEPT")]).unwrap();
        assert_eq!(
            ora.sorted_browse(&q, &[k("SAL", true)]).unwrap(),
            "SELECT *\nFROM \"HR\".\"EMP\"\nWHERE \"DEPT\" = 1\nORDER BY \"SAL\" DESC\nFETCH FIRST 10 ROWS ONLY"
        );
        let my = with(Language::Sql, "mysql");
        let q = sql::select_top(sql::Quote::Backtick, sql::Limit::Limit, Some("db"), "t", 5);
        assert_eq!(
            my.sorted_browse(&q, &[k("b", true)]).unwrap(),
            "SELECT *\nFROM `db`.`t`\nORDER BY `b` DESC\nLIMIT 5"
        );
        let cql = with(Language::Cql, "cql");
        let q = cql
            .filtered_browse("SELECT * FROM ks.t LIMIT 50;", &[eq("a")])
            .unwrap();
        assert_eq!(
            cql.sorted_browse(&q, &[k("ts", true)]).unwrap(),
            "SELECT * FROM ks.t\nWHERE \"a\" = 1\nORDER BY \"ts\" DESC\nLIMIT 50;"
        );
        // Empty sort: the query as is, on any engine.
        let mongo = with(Language::Json, "");
        assert_eq!(
            mongo.sorted_browse("db.t.find({})", &[]).unwrap(),
            "db.t.find({})"
        );
        assert!(matches!(
            mongo.sorted_browse("db.t.find({})", &[k("a", false)]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            with(Language::Sql, "cosmos").sorted_browse("SELECT TOP 5 * FROM c", &[k("a", false)]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            pg.sorted_browse("SHOW TABLES", &[k("a", false)]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn map_login_is_unsupported_by_default() {
        let d = bare();
        assert!(!d.supports_map_login());
        assert!(matches!(
            d.map_login_script("ana", "ana", None),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn renames_are_unsupported_by_default() {
        let d = bare();
        assert!(d.rename_spec().is_none());
        let req = RenameRequest {
            target: RenameTarget::Object {
                object: ObjectRef {
                    kind: "table".into(),
                    schema: None,
                    name: "t".into(),
                },
                parent: None,
            },
            new_name: "u".into(),
            table: None,
            definition: None,
        };
        assert!(matches!(d.rename_script(&req), Err(Error::Unsupported(_))));
    }

    #[test]
    fn schemas_are_unsupported_by_default() {
        let d = bare();
        assert!(d.schema_spec().is_none());
        assert!(matches!(
            d.create_schema_script(None, "ventas", Some("ana")),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            d.schema_owner_script(None, "ventas", "ana"),
            Ok(None)
        ));
        assert!(matches!(
            d.schema_grant_script(None, "ventas", &["USAGE".into()], "ana", false),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            d.drop_schema_script(None, "ventas", true),
            Err(Error::Unsupported(_))
        ));
    }

    /// A session that only implements the required methods.
    struct BareSession;

    #[async_trait]
    impl Session for BareSession {
        async fn server_version(&mut self) -> Result<String> {
            Ok(String::new())
        }
        async fn list_databases(&mut self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn columns(&mut self, _: &ObjectRef) -> Result<Vec<ColumnInfo>> {
            Ok(vec![])
        }
        async fn definition(&mut self, _: &ObjectRef) -> Result<Option<String>> {
            Ok(None)
        }
        fn browse_query(&self, _: &ObjectRef, _: u32) -> String {
            String::new()
        }
        async fn execute(&mut self, _: &str, _: usize, _: &mut QueryOutcome) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_session_has_no_value_search_of_its_own() {
        let r = ready(BareSession.search_values(&value_search::ValueSearch::default()));
        assert!(matches!(r, Ok(None)), "{r:?}");
    }

    /// The default's future is ready at once: poll it without a runtime.
    fn ready<T>(f: impl std::future::Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        match f
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        {
            std::task::Poll::Ready(v) => v,
            std::task::Poll::Pending => panic!("the default list_schemas waited"),
        }
    }

    #[test]
    fn scripts_run_whole_by_default() {
        let d = bare();
        assert_eq!(d.script_mode(), sql::ScriptMode::Whole);
        assert_eq!(d.script_dialect(), sql::ScriptDialect::generic());
        assert_eq!(
            d.script_defaults(),
            sql::ScriptDefaults {
                continue_on_error: false,
                confirm_unsafe_dml: true
            }
        );
        assert!(!d.supports_manual_transactions());
        let st = d.split_script("select 1; select 2");
        assert_eq!(
            st.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            vec!["select 1", "select 2"]
        );
    }

    #[test]
    fn cell_value_is_unsupported_by_default() {
        assert!(matches!(
            ready(BareSession.cell_value(&cell::hostile_request())),
            Err(Error::Unsupported(_))
        ));
        assert!(!bare().supports_cell_value() && !bare().writes_binary_hex());
    }

    #[test]
    fn transactions_are_not_tracked_by_default() {
        let mut s = BareSession;
        assert_eq!(ready(s.transaction_state()).unwrap(), None);
        assert!(ready(s.set_autocommit(true)).is_ok());
        assert!(matches!(
            ready(s.set_autocommit(false)),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(ready(s.commit()), Err(Error::Unsupported(_))));
        assert!(matches!(ready(s.rollback()), Err(Error::Unsupported(_))));
        let mut ro = read_only::ReadOnlySession::new(Box::new(BareSession));
        assert_eq!(ready(ro.transaction_state()).unwrap(), None);
        assert!(matches!(ready(ro.commit()), Err(Error::Unsupported(_))));
    }

    #[test]
    fn routine_parameters_are_unsupported_by_default() {
        let mut s = BareSession;
        let r = ObjectRef {
            kind: "function".into(),
            schema: None,
            name: "f".into(),
        };
        assert!(matches!(
            ready(s.routine_parameters(&r)),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn lookup_rows_are_unsupported_by_default() {
        let mut s = BareSession;
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "paises".into(),
        };
        assert!(matches!(
            ready(s.lookup_rows(&t, &["id".into()], Some("nombre"), "ar", 50)),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn check_syntax_is_unsupported_by_default() {
        assert!(matches!(
            ready(BareSession.check_syntax("select 1")),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn schemas_are_not_listed_by_default() {
        assert_eq!(ready(BareSession.list_schemas()).unwrap(), None);
        // The read-only wrapper passes the driver's list through.
        let mut ro = read_only::ReadOnlySession::new(Box::new(BareSession));
        assert_eq!(ready(ro.list_schemas()).unwrap(), None);
    }

    /// Schema sync per kind: by default every kind answers as
    /// `supports_schema_sync` and nothing more is carried; a driver whose
    /// kinds differ (Redis: search indexes, not keys) carries the kinds
    /// that take changes.
    #[test]
    fn schema_sync_is_asked_per_kind() {
        let mut d = bare();
        d.0.object_kinds = vec![ObjectKindInfo::tables(), ObjectKindInfo::views()];
        assert!(!d.supports_schema_sync_for(kinds::TABLE));
        assert_eq!(schema_sync_kinds(&d), None);

        struct Syncs(DriverInfo, &'static [&'static str], bool);
        #[async_trait]
        impl Driver for Syncs {
            fn info(&self) -> &DriverInfo {
                &self.0
            }
            async fn connect(
                &self,
                _: &ConnectionConfig,
                _: Option<&str>,
            ) -> Result<Box<dyn Session>> {
                Err(Error::Unsupported("test".into()))
            }
            fn supports_schema_sync(&self) -> bool {
                self.2
            }
            fn supports_schema_sync_for(&self, kind: &str) -> bool {
                self.1.contains(&kind)
            }
        }
        let kinds_of = |only: &'static [&'static str], all: bool| {
            let mut info = bare().0;
            info.object_kinds = vec![
                ObjectKindInfo::new(kinds::KEY, "Claves", true, true, true),
                ObjectKindInfo::new(kinds::INDEX, "Índices", true, true, true),
            ];
            schema_sync_kinds(&Syncs(info, only, all))
        };
        // Only search indexes, not keys.
        assert_eq!(
            kinds_of(&[kinds::INDEX], false),
            Some(vec!["index".to_string()])
        );
        // Every kind but one, with the flag on.
        assert_eq!(kinds_of(&[kinds::KEY], true), Some(vec!["key".to_string()]));
        // None at all, with the flag on: an empty list, not "every kind".
        assert_eq!(kinds_of(&[], true), Some(vec![]));
        // Every kind as the flag says: nothing to carry.
        assert_eq!(kinds_of(&[kinds::KEY, kinds::INDEX], true), None);
        assert_eq!(kinds_of(&[], false), None);
    }
}
