//! The messages between the app and a driver host, and their framing: a
//! little-endian `u32` length, then the message in MessagePack (cells are
//! `serde_json::Value`, which needs a self-describing format).

use dbine_driver::runtime::ComponentProgress;
use dbine_driver::transfer::{
    BucketSum, CloneScript, CopySpec, DeltaResult, DeltaSpec, LoadSpec, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{
    BlockedSession, Capabilities, ColumnFilter, ColumnInfo, ConnectionConfig, CreateTemplate,
    DbObject, DdlParts, DesignerSpec, DriverInfo, Error, KeyPage, KeyScan, KeySearch,
    MonitorSnapshot, ObjectRef, ProfiledStatement, ProfilerOptions, ProfilerStarted, QueryOutcome,
    ResultColumn, RowChange, SortKey, SyncScript, TableChange, TableSchema,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};

/// The messages' version. Adding a `Call` variant doesn't change it (a host
/// that doesn't know a call answers `Unsupported`); changing an existing
/// message does, and then every driver is published again. The app refuses
/// a host that speaks another one.
pub const PROTOCOL: u32 = 1;

/// Biggest frame accepted (a result page, a schema…); anything bigger is a
/// broken stream. A host never sends one (`host::fitted`).
pub const MAX_FRAME: usize = 512 * 1024 * 1024;

/// Batches of a transfer in flight between app and host, not yet taken by
/// the other side (`BatchAck`): what bounds a transfer's memory.
pub const BATCH_WINDOW: usize = 16;

/// First message, app → host.
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    /// The app's version (for the host's log).
    pub version: String,
    /// Where drivers keep downloaded components (`runtime::components_dir`).
    pub components_dir: Option<String>,
}

/// First message, host → app.
#[derive(Debug, Serialize, Deserialize)]
pub struct Ready {
    pub protocol: u32,
    /// The driver's own version (`DBINE_DRIVER_VERSION` when it was built).
    pub version: String,
    /// Ids of the drivers it serves.
    pub drivers: Vec<String>,
}

/// App → host.
// Wire messages, built once per call and serialized right away; boxing the
// big variants would touch every construction and match site.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Serialize, Deserialize)]
pub enum ToHost {
    Call {
        id: u64,
        call: Call,
    },
    /// Stop what the session is running (its interrupter), if it can.
    Cancel {
        session: u64,
    },
    /// Stop a call: the app stopped waiting for it.
    Abort {
        id: u64,
    },
    /// The app dropped the session: close it (and whatever it runs).
    Close {
        session: u64,
    },
    /// The app's row sink failed for this call: drop the rest of its rows.
    SinkFailed {
        id: u64,
        error: String,
    },
    /// A bulk load's next batch (`None`: that was the last). Only sent to
    /// hosts whose manifest says `supports_bulk_load`.
    Batch {
        id: u64,
        batch: Option<RowBatch>,
    },
    /// The app took a batch of a `ReadBatches` call: the host may send another.
    BatchAck {
        id: u64,
    },
}

/// One `Driver` or `Session` method. Driver methods name the driver (a
/// crate may serve several engines); session methods name the session.
#[derive(Debug, Serialize, Deserialize)]
pub enum Call {
    Manifest,
    Connect {
        driver: String,
        config: ConnectionConfig,
        database: Option<String>,
    },
    SyncScript {
        driver: String,
        changes: Vec<TableChange>,
    },
    /// The statements that disable or enable an index. A host published
    /// before it answers `Unsupported` (and its manifest doesn't offer it).
    IndexToggleScript {
        driver: String,
        table: ObjectRef,
        index: dbine_driver::IndexUsage,
        enable: bool,
    },
    TableDdl {
        driver: String,
        table: TableSchema,
        parts: DdlParts,
    },
    InsertScript {
        driver: String,
        target: ObjectRef,
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
        /// The columns' types, in `columns`' order (empty: untyped; an
        /// older app sends none).
        #[serde(default)]
        types: Vec<dbine_driver::ResultColumn>,
        /// Per row, the columns whose value is bytes the user gave as such
        /// (`Driver::insert_script_binary`). Empty: none (an older app);
        /// an older host ignores it and writes the script without them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        binary: Vec<Vec<String>>,
    },
    FilteredBrowse {
        driver: String,
        browse: String,
        filters: Vec<ColumnFilter>,
    },
    UpdateScript {
        driver: String,
        target: ObjectRef,
        changes: Vec<RowChange>,
        /// The target's column types (empty: untyped).
        #[serde(default)]
        types: Vec<dbine_driver::ResultColumn>,
    },
    DeleteScript {
        driver: String,
        target: ObjectRef,
        keys: Vec<Vec<(String, Value)>>,
        /// The target's column types (empty: untyped).
        #[serde(default)]
        types: Vec<dbine_driver::ResultColumn>,
    },
    SecurityScript {
        driver: String,
        action: dbine_driver::SecurityAction,
    },
    BackupScript {
        driver: String,
        action: dbine_driver::BackupAction,
    },
    DataLoadWrap {
        driver: String,
        table: TableSchema,
    },

    ServerVersion {
        session: u64,
    },
    ListDatabases {
        session: u64,
    },
    ListObjects {
        session: u64,
    },
    Columns {
        session: u64,
        obj: ObjectRef,
    },
    Definition {
        session: u64,
        obj: ObjectRef,
    },
    BrowseQuery {
        session: u64,
        obj: ObjectRef,
        limit: u32,
    },
    /// `sink`: the app streams the rows (export, migration): they come back
    /// as `SinkBegin` / `SinkRow` events instead of in the outcome.
    ///
    /// `continue_on_error`: [`QueryOutcome::continue_on_error`] of an editor
    /// run. `live`: messages and ended statements come back as `Message` /
    /// `StatementEnded` events as they happen. Hosts published before them
    /// ignore both (one call that stops at the first error).
    ///
    /// `stop_at_cap`: [`QueryOutcome::stop_at_cap`], an interactive read
    /// that ends each result at the first row past `max_rows`. A host
    /// published before it ignores it and reads every row: the total is
    /// exact, as it always was. Left out when false, so the call is byte
    /// for byte what older apps send.
    Execute {
        session: u64,
        text: String,
        max_rows: u64,
        sink: bool,
        #[serde(default)]
        continue_on_error: Option<bool>,
        #[serde(default)]
        live: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stop_at_cap: bool,
    },
    Explain {
        session: u64,
        text: String,
        analyze: bool,
        max_rows: u64,
        sink: bool,
    },
    DatabaseSchema {
        session: u64,
    },
    CreateDatabase {
        session: u64,
        name: String,
    },
    DropDatabase {
        session: u64,
        name: String,
    },
    Monitor {
        session: u64,
    },
    Blocking {
        session: u64,
    },
    Principals {
        session: u64,
    },
    Grants {
        session: u64,
        principal: String,
    },
    /// What the server can grant. A host built before it answers
    /// `Unsupported`, as for any call it doesn't know.
    Privileges {
        session: u64,
    },
    Backups {
        session: u64,
        database: Option<String>,
    },
    KillSession {
        session: u64,
        id: String,
    },
    ProfilerStart {
        session: u64,
        opts: ProfilerOptions,
    },
    ProfilerPoll {
        session: u64,
    },
    ProfilerStop {
        session: u64,
    },
    ScanKeys {
        session: u64,
        scan: KeyScan,
    },
    /// A table's rows in batches: `BatchBegin` / `Batch` events, at most
    /// `BATCH_WINDOW` not yet acknowledged; the reply is the row count.
    ReadBatches {
        session: u64,
        spec: ReadSpec,
    },
    /// A bulk load: the app sends the batches (`ToHost::Batch`), at most
    /// `BATCH_WINDOW` not yet taken (`FromHost::BatchAck`); the reply is the
    /// row count, `Committed` events the progress.
    BulkLoad {
        session: u64,
        spec: LoadSpec,
        columns: Vec<TransferColumn>,
    },
    /// A table copied between two sessions of this host.
    CopyNative {
        driver: String,
        from: u64,
        to: u64,
        spec: CopySpec,
    },
    /// What makes the target identical to the source (two sessions of this host).
    CloneScript {
        driver: String,
        from: u64,
        to: u64,
        tables: Vec<ObjectRef>,
    },
    DeltaFilter {
        driver: String,
        spec: DeltaSpec,
        buckets: Vec<i64>,
    },
    KeyRange {
        session: u64,
        table: ObjectRef,
        column: String,
    },
    DeltaSummary {
        session: u64,
        spec: DeltaSpec,
    },
    /// Like `BulkLoad`: the app sends the source rows as `ToHost::Batch`.
    DeltaApply {
        session: u64,
        spec: DeltaSpec,
        buckets: Vec<i64>,
        columns: Vec<TransferColumn>,
    },
    /// A notebook's write cell (`Session::write_rows`); like `BulkLoad`, the
    /// app sends the rows as `ToHost::Batch`. Only for hosts whose manifest
    /// lists `write_modes`.
    WriteRows {
        session: u64,
        spec: dbine_driver::WriteSpec,
        columns: Vec<TransferColumn>,
    },
    Permissions {
        session: u64,
        database: Option<String>,
    },
    /// "Nuevo esquema…" / "Borrar esquema…". A host published before them
    /// answers `Unsupported` (see `unknown_call`). `database` came later: a
    /// host that doesn't know it ignores it, and an app that doesn't send
    /// it reads as `None`.
    CreateSchemaScript {
        driver: String,
        name: String,
        owner: Option<String>,
        #[serde(default)]
        database: Option<String>,
    },
    DropSchemaScript {
        driver: String,
        name: String,
        cascade: bool,
        #[serde(default)]
        database: Option<String>,
    },
    /// A host published before it answers `Unsupported`, which the app
    /// reads as `None` (the owner goes in the create).
    SchemaOwnerScript {
        driver: String,
        database: Option<String>,
        name: String,
        owner: String,
    },
    /// A host published before it answers `Unsupported`, and the app asks
    /// `SecurityScript` instead (what that host did).
    SchemaGrantScript {
        driver: String,
        database: Option<String>,
        name: String,
        privileges: Vec<String>,
        to: String,
        grantable: bool,
    },
    /// Every schema, even empty ones. A host published before it answers
    /// `Unsupported`, which the app reads as "not listed" (`None`).
    ListSchemas {
        session: u64,
    },
    /// Manual transactions. A host published before them answers
    /// `Unsupported`: `TransactionState` then reads as "not tracked" (`None`).
    TransactionState {
        session: u64,
    },
    SetAutocommit {
        session: u64,
        on: bool,
    },
    Commit {
        session: u64,
    },
    Rollback {
        session: u64,
    },
    /// The driver's own `split_script` (SQL*Plus lines, `EXEC`…), which the
    /// app's lexer can't reproduce from the dialect. A host published before
    /// it answers `Unsupported`, and the app splits with the dialect.
    SplitScript {
        driver: String,
        text: String,
    },
    /// What a run of `text` changes, for the editor's confirmation on a
    /// production connection (`Session::script_changes`). A host published
    /// before it answers `Unsupported`, and the app uses the language
    /// default.
    ScriptChanges {
        session: u64,
        text: String,
    },
    /// A table's indexes and their usage. A host published before it
    /// answers `Unsupported`, which the app reads as "not reported" (`None`).
    IndexUsage {
        session: u64,
        table: ObjectRef,
    },
    /// What depends on an object. A host published before it answers
    /// `Unsupported`, and the app runs the generic scan through the host's
    /// other calls.
    Dependents {
        session: u64,
        target: dbine_driver::DependencyTarget,
        scan: dbine_driver::DependencyScan,
    },
    /// What an object itself uses (the other direction). A host published
    /// before it answers `Unsupported`, and the app runs the generic scan
    /// through the host's other calls.
    References {
        session: u64,
        target: dbine_driver::DependencyTarget,
        scan: dbine_driver::DependencyScan,
    },
    /// The server's jobs whose steps run or name an object (the lineage). A
    /// host published before it answers `Unsupported`, and the app runs the
    /// generic job scan through the host's jobs calls.
    JobDependents {
        session: u64,
        database: String,
        target: dbine_driver::DependencyTarget,
        scan: dbine_driver::DependencyScan,
    },
    /// What a server job's steps use. Same fallback as `JobDependents`.
    JobReferences {
        session: u64,
        database: String,
        job_id: String,
        scan: dbine_driver::DependencyScan,
    },
    /// The lineage of a whole database. A host published before it answers
    /// `Unsupported`, and the app runs the generic scan through the host's
    /// other calls.
    LineageGraph {
        session: u64,
        database: String,
        scope: dbine_driver::dependencies::LineageScope,
        scan: dbine_driver::DependencyScan,
    },
    /// The server's sessions (the Monitor's "Procesos"). A host published
    /// before it answers `Unsupported`; the app only asks drivers whose
    /// capabilities say `processes`.
    Processes {
        session: u64,
    },
    /// Stop another session's statement. Same as `Processes` for older hosts.
    CancelQuery {
        session: u64,
        id: String,
    },
    /// This session's id as `Processes` reports it
    /// (`Session::own_process_id`). A host published before it answers
    /// `Unsupported`, which the app reads as `None`; the app only asks
    /// drivers whose capabilities say `statement_progress`.
    OwnProcessId {
        session: u64,
    },
    /// The progress the engine reports for another session's statement
    /// (`Session::statement_progress`). Same as `OwnProcessId` for older
    /// hosts.
    StatementProgress {
        session: u64,
        id: String,
    },
    /// What the engine records about past runs of a statement
    /// (`Session::statement_stats`). A host published before it answers
    /// `Unsupported`, which the app reads as `None`; the app only asks
    /// drivers whose capabilities say `statement_stats`.
    StatementStats {
        session: u64,
        sql: String,
    },
    /// "Consultas costosas" (`Session::top_statements`), the plan of one of
    /// them and the script that forces or releases it. A host published
    /// before them answers `Unsupported`; the app only asks drivers whose
    /// capabilities say `top_statements`.
    TopStatements {
        session: u64,
        opts: dbine_driver::TopStatementsOptions,
    },
    StatementPlan {
        session: u64,
        which: dbine_driver::StatementPlanRef,
    },
    PlanForceScript {
        session: u64,
        which: dbine_driver::StatementPlanRef,
        force: bool,
    },
    /// The server's configuration for "Comparar configuración"
    /// (`Session::server_settings`). A host published before it answers
    /// `Unsupported`; the app only asks drivers whose capabilities say
    /// `server_settings`.
    ServerSettings {
        session: u64,
        #[serde(default)]
        database: Option<String>,
    },
    /// "Nueva base de datos" with options: the script, the server's
    /// suggestions, and the creation. A host published before them
    /// answers `Unsupported`; the app only asks drivers whose manifest
    /// lists `create_database_fields`.
    CreateDatabaseScript {
        driver: String,
        name: String,
        options: std::collections::BTreeMap<String, String>,
    },
    CreateDatabaseChoices {
        session: u64,
    },
    CreateDatabaseWith {
        session: u64,
        name: String,
        options: std::collections::BTreeMap<String, String>,
    },
    /// "Propiedades" of a database: read, the script, apply. A host
    /// published before them answers `Unsupported`; the app only asks
    /// drivers whose capabilities say `database_properties`.
    DatabaseProperties {
        session: u64,
        database: String,
    },
    AlterDatabaseScript {
        driver: String,
        database: String,
        changes: std::collections::BTreeMap<String, String>,
    },
    AlterDatabase {
        session: u64,
        database: String,
        changes: std::collections::BTreeMap<String, String>,
    },
    /// "Buscar en la base" from the catalog. A host published before it
    /// answers `Unsupported`, and the app scans the definitions itself.
    SearchCode {
        session: u64,
        query: dbine_driver::search::CodeSearch,
    },
    /// Buscar un valor en los datos ("Buscar en la base" › Datos). A host
    /// published before it answers `Unsupported`, and the app takes its
    /// generic path.
    SearchValues {
        session: u64,
        search: dbine_driver::value_search::ValueSearch,
    },
    /// "Chequeo de salud": the engine's own findings. A host published
    /// before it answers `Unsupported` (none of its own).
    HealthChecks {
        session: u64,
        database: String,
    },
    /// "Documentar la base": rows from statistics and comments on views,
    /// routines… A host published before them answers `Unsupported`
    /// (none known).
    RowEstimates {
        session: u64,
    },
    ObjectComments {
        session: u64,
    },
    /// "Renombrar…": the statements that rename an object. A host published
    /// before it answers `Unsupported` (and its manifest doesn't offer it).
    RenameScript {
        driver: String,
        request: dbine_driver::RenameRequest,
    },
    /// "Renombrar…" on a database. A host published before it answers
    /// `Unsupported` (and its manifest doesn't offer it).
    RenameDatabaseScript {
        driver: String,
        database: String,
        new_name: String,
        objects: Vec<dbine_driver::rename::DatabaseObject>,
    },
    /// The plan's "Actualizar estadísticas…": the statements that refresh
    /// the statistics of the tables behind some plan objects. A host
    /// published before it answers `Unsupported` (and its manifest doesn't
    /// offer it).
    RefreshStatisticsScript {
        driver: String,
        objects: Vec<String>,
    },
    /// "Comparar configuración"'s "Generar script para igualar…"
    /// (`Driver::settings_script`). A host published before it answers
    /// `Unsupported` (and its manifest doesn't offer it).
    SettingsScript {
        driver: String,
        changes: dbine_driver::SettingsChanges,
    },
    /// "Asignar login…": the server's logins with no user in the session's
    /// database. A host published before it answers `Unsupported`, and the
    /// dialog lets the user type the login.
    UnmappedLogins {
        session: u64,
    },
    /// "Asignar login…": the statement that maps a server login to a user
    /// of the current database. A host published before it answers
    /// `Unsupported` (and its manifest doesn't offer it).
    MapLoginScript {
        driver: String,
        login: String,
        user: String,
        default_schema: Option<String>,
    },
    /// `Session::run_read_only`: one statement as a read the server
    /// enforces (what MCP and the AI assistant run without asking). Replies
    /// `Run` like `Execute`. A host published before it answers
    /// `Unsupported`, which the app treats as "the engine can't enforce
    /// it": the read needs the user's approval.
    RunReadOnly {
        session: u64,
        statement: String,
        max_rows: u64,
        sink: bool,
    },
    /// The data grid's column sort on a (filtered) browse query. A host
    /// published before it answers `Unsupported`: the grid then sorts the
    /// rows it loaded.
    SortedBrowse {
        driver: String,
        query: String,
        sort: Vec<SortKey>,
    },
    /// A chart over the whole result: the user's query in a `GROUP BY`
    /// (`Driver::aggregate_query`). A host published before it answers
    /// `Unsupported`: the app aggregates the rows itself.
    AggregateQuery {
        driver: String,
        query: String,
        spec: dbine_driver::AggregateSpec,
    },
    /// `Session::execute_bound`: one statement with its parameters bound
    /// (notebook parameters). Replies `Run` like `Execute`. A host published
    /// before it answers `Unsupported`: the app runs the statement with the
    /// values as literals.
    ExecuteBound {
        session: u64,
        statement: dbine_driver::BoundStatement,
        max_rows: u64,
        sink: bool,
    },
    /// `Driver::param_literal`: a parameter's value as a literal of the
    /// engine. A host published before it answers `Unsupported`: the app
    /// uses the contract's default for the driver's dialect.
    ParamLiteral {
        driver: String,
        value: dbine_driver::ParamValue,
    },
    /// The server's jobs and what's done with them ("Programadas", "En los
    /// servidores"). A host published before them answers `Unsupported`;
    /// the app only asks drivers whose capabilities say `jobs`.
    Jobs {
        session: u64,
    },
    JobDetail {
        session: u64,
        id: String,
    },
    JobRuns {
        session: u64,
        id: String,
        limit: u32,
    },
    RunJob {
        session: u64,
        id: String,
    },
    StopJob {
        session: u64,
        id: String,
    },
    SetJobEnabled {
        session: u64,
        id: String,
        enabled: bool,
    },
    JobScript {
        session: u64,
        id: String,
    },
    /// The scheduler's objects and their designer ("Programadas", "En los
    /// servidores"). A host published before them answers `Unsupported`;
    /// the app only asks drivers whose capabilities say `scheduler`.
    SchedulerInfo {
        session: u64,
    },
    SchedulerItems {
        session: u64,
        kind: String,
    },
    SchedulerForm {
        session: u64,
        kind: String,
        id: Option<String>,
    },
    SchedulerScript {
        session: u64,
        kind: String,
        id: Option<String>,
        values: dbine_driver::FormValues,
    },
    SchedulerSave {
        session: u64,
        kind: String,
        id: Option<String>,
        values: dbine_driver::FormValues,
    },
    SchedulerDeleteScript {
        session: u64,
        kind: String,
        id: String,
    },
    SchedulerDelete {
        session: u64,
        kind: String,
        id: String,
    },
    RunJobFrom {
        session: u64,
        id: String,
        step: String,
    },
    ClearJobHistory {
        session: u64,
        id: String,
    },
    SchedulerActionForm {
        session: u64,
        kind: String,
        id: String,
        action: String,
    },
    SchedulerActionScript {
        session: u64,
        kind: String,
        id: String,
        action: String,
        /// Older apps send none: an action without a form.
        #[serde(default)]
        values: dbine_driver::FormValues,
    },
    SchedulerAction {
        session: u64,
        kind: String,
        id: String,
        action: String,
        #[serde(default)]
        values: dbine_driver::FormValues,
    },
    SchedulerLogs {
        session: u64,
    },
    /// The functions (or commands, operators) the editor completes
    /// (`Session::function_catalog`). A host published before it answers
    /// `Unsupported`, which the app reads as an empty catalog.
    FunctionCatalog {
        session: u64,
    },
    /// The parameters of a user's routine, one signature per overload
    /// (`Session::routine_parameters`). A host published before it answers
    /// `Unsupported`, which the app reads as no parameters.
    RoutineParameters {
        session: u64,
        routine: ObjectRef,
    },
    /// One cell of a row, whole up to `request.max_bytes`
    /// (`Session::cell_value`). A host published before it answers
    /// `Unsupported`; the app only asks drivers whose manifest says
    /// `supports_cell_value`.
    CellValue {
        session: u64,
        request: dbine_driver::CellRequest,
    },
    /// One page of the database's objects (`Session::list_objects_page`). A
    /// host published before it, or a driver without it, answers
    /// `Unsupported`: the app then pages `list_objects` itself.
    ListObjectsPage {
        session: u64,
        query: dbine_driver::ObjectQuery,
    },
    /// The native query of a vector search (`Driver::vector_search`). A host
    /// published before it answers `Unsupported` (and its manifest doesn't
    /// offer it).
    VectorSearch {
        driver: String,
        target: ObjectRef,
        request: dbine_driver::VectorSearch,
    },
    /// Rows of a table to pick a foreign key's value from (`Session::lookup_rows`). A host published
    /// before it answers `Unsupported` (by `unknown_call`): the cell editor then shows no list.
    LookupRows {
        session: u64,
        table: ObjectRef,
        key_columns: Vec<String>,
        #[serde(default)]
        label_column: Option<String>,
        #[serde(default)]
        search: String,
        limit: u32,
    },
    /// Verificar sintaxis (`Session::check_syntax`). A host published before
    /// it answers `Unsupported`, which the app reads as not available.
    CheckSyntax {
        session: u64,
        sql: String,
    },
    /// How the session's server reads a script now
    /// (`Session::effective_script_dialect`: runtime modes such as
    /// PostgreSQL's `standard_conforming_strings` or MySQL's `sql_mode`).
    /// A host published before it answers `Unsupported`, which the app
    /// reads as the driver's dialect.
    EffectiveScriptDialect {
        session: u64,
    },
}

/// Host → app.
// Wire messages, built once per call and serialized right away; boxing the
// big variants would touch every construction and match site.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Serialize, Deserialize)]
pub enum FromHost {
    Reply {
        id: u64,
        result: Result<Reply, WireError>,
    },
    SinkBegin {
        id: u64,
        index: u64,
        columns: Vec<ResultColumn>,
    },
    SinkRow {
        id: u64,
        index: u64,
        row: Vec<Value>,
    },
    /// A message of a `live` `Execute`, as it arrives.
    Message {
        id: u64,
        message: dbine_driver::Message,
    },
    /// A statement of a `live` `Execute` ended.
    StatementEnded {
        id: u64,
        end: dbine_driver::StatementEnd,
    },
    /// A component download of a driver (DuckDB's library…).
    Progress(ComponentProgress),
    BatchBegin {
        id: u64,
        columns: Vec<TransferColumn>,
    },
    Batch {
        id: u64,
        batch: RowBatch,
    },
    /// A bulk load took a batch: the app may send another.
    BatchAck {
        id: u64,
    },
    /// Rows committed so far by a bulk load or native copy.
    Committed {
        id: u64,
        rows: u64,
    },
}

// Wire messages, built once per call and serialized right away; boxing the
// big variants would touch every construction and match site.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Unit,
    Text(String),
    MaybeText(Option<String>),
    Texts(Vec<String>),
    Pair(String, String),
    Objects(Vec<DbObject>),
    Columns(Vec<ColumnInfo>),
    Session {
        id: u64,
        interruptible: bool,
        /// `Session::tls_pin_seen`; absent from older hosts (nothing to
        /// pin) and ignored by older apps.
        #[serde(default)]
        tls_pin_seen: Option<String>,
    },
    /// A run (`execute` / `explain`): what it produced, and the error that
    /// stopped it (what ran before stays in the outcome).
    Run(QueryOutcome, Option<WireError>),
    Schema(Vec<TableSchema>),
    Sync(SyncScript),
    Monitor(MonitorSnapshot),
    Blocking(Vec<BlockedSession>),
    Principals(Vec<dbine_driver::Principal>),
    Grants(Vec<dbine_driver::Grant>),
    Privileges(Vec<dbine_driver::Privilege>),
    Backups(Vec<dbine_driver::BackupEntry>),
    ProfilerStarted(ProfilerStarted),
    Profiled(Vec<ProfiledStatement>),
    Keys(KeyPage),
    Manifest(Vec<DriverMeta>),
    Count(u64),
    Clone(CloneScript),
    KeyRange(Option<(i64, i64, u64)>),
    Buckets(Vec<BucketSum>),
    Delta(DeltaResult),
    Written(dbine_driver::WriteResult),
    Permissions(dbine_driver::Permissions),
    Schemas(Option<Vec<dbine_driver::SchemaInfo>>),
    TxState(Option<dbine_driver::TxState>),
    Units(Vec<dbine_driver::ScriptStatement>),
    /// `ScriptChanges`' answer. A host published before it answers
    /// `Unsupported`, and the app uses the language default.
    Changes(Option<Vec<dbine_driver::Change>>),
    IndexUsage(Option<dbine_driver::IndexUsageReport>),
    Dependents(dbine_driver::DependencyReport),
    References(dbine_driver::DependencyReport),
    JobDependents(dbine_driver::DependencyReport),
    JobReferences(dbine_driver::DependencyReport),
    LineageGraph(dbine_driver::dependencies::LineageGraph),
    Processes(Vec<dbine_driver::ServerProcess>),
    OwnProcessId(Option<String>),
    StatementProgress(Option<dbine_driver::StatementProgress>),
    StatementStats(Option<dbine_driver::StatementStats>),
    TopStatements(dbine_driver::TopStatements),
    StatementPlan(Box<dbine_driver::StatementPlan>),
    PlanForceScript(String),
    ServerSettings(dbine_driver::ServerSettings),
    Choices(Vec<dbine_driver::FieldChoices>),
    DatabaseProperties(dbine_driver::DatabaseProperties),
    CodeSearch(Option<dbine_driver::search::CodeSearchReport>),
    ValueSearch(Option<dbine_driver::value_search::ValueSearchReport>),
    HealthChecks(Vec<dbine_driver::health::HealthCheck>),
    RowEstimates(Vec<dbine_driver::stats::RowEstimate>),
    ObjectComments(Vec<dbine_driver::stats::ObjectComment>),
    Jobs(dbine_driver::JobList),
    JobDetail(dbine_driver::JobDetail),
    JobRuns(Vec<dbine_driver::JobRun>),
    SchedulerInfo(dbine_driver::SchedulerInfo),
    SchedulerList(dbine_driver::SchedulerList),
    ObjectForm(dbine_driver::ObjectForm),
    SchedulerLogs(Vec<dbine_driver::MonitorTable>),
    Functions(Vec<dbine_driver::FunctionInfo>),
    Routines(Vec<dbine_driver::RoutineSignature>),
    CellValue(dbine_driver::CellValue),
    ObjectPage(dbine_driver::ObjectPage),
    VectorSearch(dbine_driver::VectorSearchScript),
    /// Only ever answers `Call::LookupRows`, which only an app that knows it sends.
    LookupRows(Vec<dbine_driver::LookupRow>),
    /// `check_syntax`: the issues and the statements the server parsed.
    SyntaxIssues(dbine_driver::SyntaxReport),
    /// `effective_script_dialect`: `None` for the driver's own.
    Dialect(Option<dbine_driver::ScriptDialect>),
}

/// What a driver says about itself without a connection: the connection
/// form, the explorer and the editor need it before the driver is
/// downloaded, so the app carries it (the plugins' manifest).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverMeta {
    /// The driver crate that serves it (`sqlserver` serves Azure SQL too):
    /// which host to download.
    pub package: String,
    #[serde(deserialize_with = "owned")]
    pub info: DriverInfo,
    pub query_help: String,
    pub supports_explain: bool,
    pub supports_profiler: bool,
    #[serde(deserialize_with = "owned")]
    pub key_search: Option<KeySearch>,
    pub capabilities: Capabilities,
    #[serde(deserialize_with = "owned")]
    pub designer: Option<DesignerSpec>,
    #[serde(deserialize_with = "owned")]
    pub create_templates: Vec<CreateTemplate>,
    pub supports_schema_sync: bool,
    /// `Driver::supports_schema_sync_for` per kind of `info.object_kinds`,
    /// when the kinds answer differently (`dbine_driver::schema_sync_kinds`:
    /// the kinds that take schema changes). Absent (older manifests, and
    /// drivers whose kinds all answer alike): `supports_schema_sync` for
    /// every kind. Left out when absent, so the manifest stays as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_sync_kinds: Option<Vec<String>>,
    pub script_separator: String,
    /// Users and permissions (absent in manifests of drivers published
    /// before it existed).
    #[serde(default, deserialize_with = "owned")]
    pub security: Option<dbine_driver::SecuritySpec>,
    /// The engine's own backups (absent in older manifests).
    #[serde(default, deserialize_with = "owned")]
    pub backup: Option<dbine_driver::BackupSpec>,
    /// Native bulk load (`Session::bulk_load`).
    #[serde(default)]
    pub supports_bulk_load: bool,
    /// Native copy between two sessions of its host (`Driver::copy_native`).
    #[serde(default)]
    pub native_copy: bool,
    /// Same-engine clone (`Driver::clone_script`).
    #[serde(default)]
    pub supports_clone: bool,
    /// Sync by rows (`Driver::supports_delta`).
    #[serde(default)]
    pub supports_delta: bool,
    /// The write cell's modes (`Driver::write_modes`; absent in older
    /// manifests: none). Only the four an app before `InsertNew` reads
    /// ([`dbine_driver::WriteMode::ALL`]): that one goes in `insert_new`, so
    /// an older app still reads the manifest. A mode this app doesn't know
    /// (a newer host's) is left out rather than failing the manifest.
    #[serde(default, deserialize_with = "known_modes")]
    pub write_modes: Vec<dbine_driver::WriteMode>,
    /// `write_modes` has [`dbine_driver::WriteMode::InsertNew`] (absent in
    /// older manifests: false, the import looks keys up itself). Left out
    /// when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insert_new: bool,
    /// `Driver::atomic_writes` (absent in older manifests: false, read
    /// with `supports_manual_transactions` as before).
    #[serde(default)]
    pub atomic_writes: bool,
    /// `Driver::append_only` (absent in older manifests: every object
    /// updates, as the app assumed then).
    #[serde(default)]
    pub append_only: dbine_driver::AppendOnly,
    /// Creating and dropping schemas (absent in older manifests: `None`,
    /// the explorer doesn't offer them).
    #[serde(default, deserialize_with = "owned")]
    pub schema_spec: Option<dbine_driver::SchemaSpec>,
    /// How the app splits and runs its scripts (absent in older manifests:
    /// the dialect hint's preset, the whole script in one call, stop on
    /// errors). Read leniently: a value this build can't read (a newer
    /// host's) falls back to that default instead of failing the manifest.
    #[serde(default, deserialize_with = "lenient")]
    pub script_dialect: Option<dbine_driver::ScriptDialect>,
    /// Every dialect a session of the driver can read a script with,
    /// runtime modes included (`Driver::script_dialects`). Absent in older
    /// manifests (see `RemoteDriver::script_dialects`); read leniently.
    #[serde(default, deserialize_with = "lenient")]
    pub script_dialects: Option<Vec<dbine_driver::ScriptDialect>>,
    #[serde(default, deserialize_with = "lenient")]
    pub script_mode: Option<dbine_driver::ScriptMode>,
    #[serde(default, deserialize_with = "lenient")]
    pub script_defaults: Option<dbine_driver::ScriptDefaults>,
    /// Auto/Manual, Commit and Rollback in the editor.
    #[serde(default)]
    pub supports_manual_transactions: bool,
    /// A table's indexes and their usage (`Session::index_usage`; absent
    /// in older manifests: not offered).
    #[serde(default)]
    pub supports_index_usage: bool,
    /// The value viewer reads a cut value whole (`Session::cell_value`;
    /// absent in older manifests: not offered).
    #[serde(default)]
    pub supports_cell_value: bool,
    /// Change scripts write a whole `0x…` into a binary column as bytes
    /// (`Driver::writes_binary_hex`; absent in older manifests: "Cargar
    /// desde archivo…" isn't offered on binary columns).
    #[serde(default)]
    pub writes_binary_hex: bool,
    /// Queries read other databases as `db.table` (`Driver::cross_database`;
    /// absent in older manifests: not offered).
    #[serde(default)]
    pub cross_database: bool,
    /// "Deshabilitar / Habilitar índice" (`Driver::index_toggle_script`;
    /// absent in older manifests: not offered).
    #[serde(default)]
    pub supports_index_toggle: bool,
    /// The plan's "Actualizar estadísticas…"
    /// (`Driver::refresh_statistics_script`; absent in older manifests: not
    /// offered).
    #[serde(default)]
    pub supports_refresh_statistics: bool,
    /// "Comparar configuración"'s script (`Driver::settings_script`; absent
    /// in older manifests: not offered).
    #[serde(default)]
    pub supports_settings_script: bool,
    /// "Renombrar…" (`Driver::rename_spec`; absent in older manifests: not
    /// offered).
    #[serde(default)]
    pub rename: Option<dbine_driver::RenameSpec>,
    /// "Nueva base de datos"'s advanced options (absent in older
    /// manifests: just the name).
    #[serde(default, deserialize_with = "owned")]
    pub create_database_fields: Vec<dbine_driver::Field>,
    /// "Asignar login…" (`Driver::supports_map_login`; absent in older
    /// manifests: not offered).
    #[serde(default)]
    pub supports_map_login: bool,
    /// The vector search (`Driver::vector_search_spec`; absent in older
    /// manifests: not offered). Left out when absent, so the manifest of a
    /// driver without it stays as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_search: Option<dbine_driver::VectorSearchSpec>,
    /// `Driver::stops_at_cap` (absent in older manifests: false, so the app
    /// never asks its host to stop at the cap). Left out when false, so the
    /// manifest of a driver without it stays as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stops_at_cap: bool,
}

/// The write modes this app knows, a newer one left out: an unknown mode
/// must not fail the whole manifest.
fn known_modes<'de, D>(d: D) -> Result<Vec<dbine_driver::WriteMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Vec::<Value>::deserialize(d)?;
    Ok(v.into_iter()
        .filter_map(|m| serde_json::from_value(m).ok())
        .collect())
}

/// The contract's metadata types hold `&'static str` (interned when read),
/// which serde only reads from `'static` input: read them through an owned
/// JSON value, whatever the input.
fn owned<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'static>,
{
    let v = Value::deserialize(d)?;
    T::deserialize(v).map_err(serde::de::Error::custom)
}

/// `None` instead of an error when the value doesn't read as a `T`.
fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

impl DriverMeta {
    pub fn of(package: &str, d: &dyn dbine_driver::Driver) -> Self {
        DriverMeta {
            package: package.to_string(),
            info: d.info().clone(),
            query_help: d.query_help().to_string(),
            supports_explain: d.supports_explain(),
            supports_profiler: d.supports_profiler(),
            key_search: d.key_search(),
            capabilities: d.capabilities(),
            designer: d.designer(),
            create_templates: d.create_templates(),
            supports_schema_sync: d.supports_schema_sync(),
            schema_sync_kinds: dbine_driver::schema_sync_kinds(d),
            script_separator: d.script_separator().to_string(),
            security: d.security(),
            backup: d.backup(),
            supports_bulk_load: d.supports_bulk_load(),
            native_copy: d.supports_native_copy(d.info().id),
            supports_clone: d.supports_clone(),
            supports_delta: d.supports_delta(),
            write_modes: d
                .write_modes()
                .into_iter()
                .filter(|m| dbine_driver::WriteMode::ALL.contains(m))
                .collect(),
            insert_new: d
                .write_modes()
                .contains(&dbine_driver::WriteMode::InsertNew),
            atomic_writes: d.atomic_writes(),
            append_only: d.append_only(),
            schema_spec: d.schema_spec(),
            script_dialect: Some(d.script_dialect()),
            script_dialects: Some(d.script_dialects()),
            script_mode: Some(d.script_mode()),
            script_defaults: Some(d.script_defaults()),
            supports_manual_transactions: d.supports_manual_transactions(),
            supports_index_usage: d.supports_index_usage(),
            supports_cell_value: d.supports_cell_value(),
            writes_binary_hex: d.writes_binary_hex(),
            cross_database: d.cross_database(),
            supports_index_toggle: d.supports_index_toggle(),
            supports_refresh_statistics: d.supports_refresh_statistics(),
            supports_settings_script: d.supports_settings_script(),
            rename: d.rename_spec(),
            create_database_fields: d.create_database_fields(),
            supports_map_login: d.supports_map_login(),
            vector_search: d.vector_search_spec(),
            stops_at_cap: d.stops_at_cap(),
        }
    }
}

/// A driver error across the wire: its kind, so the app rebuilds the same
/// variant (code matches on `Cancelled`, `Connect`, `Unsupported`…).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireError {
    pub kind: String,
    pub message: String,
    /// An `Error::Statement`'s details; its `kind` is "query", so an app
    /// that doesn't know them still gets the query error.
    #[serde(default)]
    pub detail: Option<dbine_driver::ScriptError>,
    /// An `Error::ConnectFailed`'s classification; its `kind` is "connect",
    /// so a peer that doesn't know it gets the plain connect error. Left out
    /// when there's none: the reply is byte for byte what older peers send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect: Option<dbine_driver::ConnectFailure>,
}

impl From<&Error> for WireError {
    fn from(e: &Error) -> Self {
        let (kind, message) = match e {
            Error::Connect(m) => ("connect", m.clone()),
            Error::AuthFailed(m) => ("auth_failed", m.clone()),
            Error::Unsupported(m) => ("unsupported", m.clone()),
            Error::Query(m) => ("query", m.clone()),
            Error::Statement(d) => {
                return WireError {
                    kind: "query".into(),
                    message: d.message.clone(),
                    detail: Some((**d).clone()),
                    connect: None,
                }
            }
            Error::ConnectFailed(f) => {
                return WireError {
                    kind: "connect".into(),
                    message: f.message.clone(),
                    detail: None,
                    connect: Some((**f).clone()),
                }
            }
            Error::State(m) => ("state", m.clone()),
            Error::Secrets(m) => ("secrets", m.clone()),
            Error::Cancelled => ("cancelled", String::new()),
            Error::Io(e) => ("io", e.to_string()),
            Error::Serde(e) => ("serde", e.to_string()),
        };
        WireError {
            kind: kind.into(),
            message,
            detail: None,
            connect: None,
        }
    }
}

impl From<WireError> for Error {
    fn from(w: WireError) -> Self {
        match w.kind.as_str() {
            "connect" => match w.connect {
                Some(f) => Error::ConnectFailed(Box::new(f)),
                None => Error::Connect(w.message),
            },
            "auth_failed" => Error::AuthFailed(w.message),
            "unsupported" => Error::Unsupported(w.message),
            "query" => match w.detail {
                Some(d) => Error::Statement(Box::new(d)),
                None => Error::Query(w.message),
            },
            "secrets" => Error::Secrets(w.message),
            "cancelled" => Error::Cancelled,
            "io" => Error::Io(io::Error::other(w.message)),
            // Its text reads the same as the original's ("serde: …").
            "serde" => Error::State(format!("serde: {}", w.message)),
            _ => Error::State(w.message),
        }
    }
}

pub fn write_frame<T: Serialize>(w: &mut impl Write, msg: &T) -> io::Result<()> {
    write_body(w, &frame_body(msg)?)
}

/// A message's frame body, as [`write_frame`] writes it.
pub fn frame_body<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    rmp_serde::to_vec_named(msg).map_err(io::Error::other)
}

/// Write a frame whose body [`frame_body`] made.
pub fn write_body(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let len =
        u32::try_from(body.len()).map_err(|_| io::Error::other("mensaje demasiado grande"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// The next message, or `None` at the end of the stream.
pub fn read_frame<T: for<'de> Deserialize<'de>>(r: &mut impl Read) -> io::Result<Option<T>> {
    match read_raw(r)? {
        Some(body) => rmp_serde::from_slice(&body)
            .map(Some)
            .map_err(io::Error::other),
        None => Ok(None),
    }
}

/// The next message's bytes, or `None` at the end of the stream.
pub fn read_raw(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::other(format!(
            "mensaje de {len} bytes: el canal con el driver está roto"
        )));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(Some(body))
}

/// A call this host doesn't know (the app is newer): its id and name, so
/// it can answer `Unsupported` instead of dropping the channel.
pub fn unknown_call(body: &[u8]) -> Option<(u64, String)> {
    let v: Value = rmp_serde::from_slice(body).ok()?;
    let call = v.get("Call")?;
    let id = call.get("id")?.as_u64()?;
    let name = match call.get("call")? {
        Value::Object(m) => m.keys().next().cloned().unwrap_or_default(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    };
    Some((id, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An app published before `stop_at_cap` sends `Execute` without it: it
    /// reads as false (the host reads every row). And an app that doesn't
    /// ask sends the very bytes older apps send, so an older host reads it.
    #[test]
    fn execute_without_stop_at_cap_is_the_old_call() {
        #[derive(Serialize)]
        enum OldCall {
            Execute {
                session: u64,
                text: String,
                max_rows: u64,
                sink: bool,
                continue_on_error: Option<bool>,
                live: bool,
            },
        }
        let old = OldCall::Execute {
            session: 7,
            text: "SELECT 1".into(),
            max_rows: 5_000,
            sink: false,
            continue_on_error: Some(true),
            live: true,
        };
        let body = frame_body(&old).unwrap();
        let call: Call = rmp_serde::from_slice(&body).unwrap();
        assert!(matches!(
            &call,
            Call::Execute {
                stop_at_cap: false,
                max_rows: 5_000,
                live: true,
                ..
            }
        ));
        assert_eq!(frame_body(&call).unwrap(), body);
        let asked = Call::Execute {
            session: 7,
            text: "SELECT 1".into(),
            max_rows: 5_000,
            sink: false,
            continue_on_error: Some(true),
            live: true,
            stop_at_cap: true,
        };
        let back: Call = rmp_serde::from_slice(&frame_body(&asked).unwrap()).unwrap();
        assert!(matches!(
            back,
            Call::Execute {
                stop_at_cap: true,
                ..
            }
        ));
    }

    /// A manifest without `stops_at_cap` (every driver published before
    /// it) reads as a driver that doesn't stop; one that doesn't stop
    /// writes no such field, so its manifest stays as it was.
    #[test]
    fn stops_at_cap_is_optional_in_the_manifest() {
        struct Stops(DriverInfo, bool);
        #[async_trait::async_trait]
        impl dbine_driver::Driver for Stops {
            fn info(&self) -> &DriverInfo {
                &self.0
            }
            async fn connect(
                &self,
                _: &ConnectionConfig,
                _: Option<&str>,
            ) -> dbine_driver::Result<Box<dyn dbine_driver::Session>> {
                Err(Error::Unsupported("test".into()))
            }
            fn stops_at_cap(&self) -> bool {
                self.1
            }
        }
        let info = DriverInfo {
            tls: Default::default(),
            tls_port: None,
            id: "stops",
            name: "Stops",
            family: dbine_driver::Family::Relational,
            language: dbine_driver::Language::Sql,
            dialect: "standard",
            default_port: 0,
            fields: vec![],
            databases_label: "",
            has_schemas: true,
            object_kinds: vec![],
        };
        let plain =
            serde_json::to_value(DriverMeta::of("stops", &Stops(info.clone(), false))).unwrap();
        assert!(plain.get("stops_at_cap").is_none());
        let m: DriverMeta = serde_json::from_value(plain).unwrap();
        assert!(!m.stops_at_cap);
        let body = rmp_serde::to_vec_named(&DriverMeta::of("stops", &Stops(info, true))).unwrap();
        let m: DriverMeta = rmp_serde::from_slice(&body).unwrap();
        assert!(m.stops_at_cap);
    }

    /// `InsertNew` travels in its own field: an app from before it reads
    /// the four modes it knows, and this one reads the fifth back. A mode
    /// this app doesn't know is left out, never a failed manifest.
    #[test]
    fn insert_new_travels_apart_from_the_four_modes() {
        use dbine_driver::WriteMode;
        struct Writes(DriverInfo, Vec<WriteMode>);
        #[async_trait::async_trait]
        impl dbine_driver::Driver for Writes {
            fn info(&self) -> &DriverInfo {
                &self.0
            }
            async fn connect(
                &self,
                _: &ConnectionConfig,
                _: Option<&str>,
            ) -> dbine_driver::Result<Box<dyn dbine_driver::Session>> {
                Err(Error::Unsupported("test".into()))
            }
            fn write_modes(&self) -> Vec<WriteMode> {
                self.1.clone()
            }
        }
        let info = DriverInfo {
            tls: Default::default(),
            tls_port: None,
            id: "writes",
            name: "Writes",
            family: dbine_driver::Family::Relational,
            language: dbine_driver::Language::Sql,
            dialect: "standard",
            default_port: 0,
            fields: vec![],
            databases_label: "",
            has_schemas: true,
            object_kinds: vec![],
        };
        let all = serde_json::to_value(DriverMeta::of(
            "writes",
            &Writes(info.clone(), WriteMode::WITH_INSERT_NEW.to_vec()),
        ))
        .unwrap();
        assert_eq!(
            all["write_modes"],
            serde_json::json!(["insert", "update", "upsert", "replace"])
        );
        assert_eq!(all["insert_new"], true);
        // What an app before `InsertNew` reads: the four modes, as before.
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum OldMode {
            Insert,
            Update,
            Upsert,
            Replace,
        }
        #[derive(Deserialize)]
        struct OldMeta {
            write_modes: Vec<OldMode>,
        }
        let old: OldMeta = serde_json::from_value(all.clone()).unwrap();
        assert_eq!(old.write_modes.len(), 4);
        assert!(matches!(
            old.write_modes[..],
            [
                OldMode::Insert,
                OldMode::Update,
                OldMode::Upsert,
                OldMode::Replace
            ]
        ));
        let body = rmp_serde::to_vec_named(&DriverMeta::of(
            "writes",
            &Writes(info.clone(), WriteMode::WITH_INSERT_NEW.to_vec()),
        ))
        .unwrap();
        let m: DriverMeta = rmp_serde::from_slice(&body).unwrap();
        assert!(m.insert_new);
        assert_eq!(m.write_modes, WriteMode::ALL.to_vec());
        // Without it the field isn't written.
        let four = serde_json::to_value(DriverMeta::of(
            "writes",
            &Writes(info, WriteMode::ALL.to_vec()),
        ))
        .unwrap();
        assert!(four.get("insert_new").is_none());
        // A newer host's unknown mode is skipped.
        let mut newer = four;
        newer["write_modes"] = serde_json::json!(["insert", "merge_somehow", "upsert"]);
        let m: DriverMeta = serde_json::from_value(newer).unwrap();
        assert_eq!(m.write_modes, [WriteMode::Insert, WriteMode::Upsert]);
        assert!(!m.insert_new);
        // A host before `append_only`: every object updates, as before.
        assert_eq!(m.append_only, dbine_driver::AppendOnly::No);
        newer_append_only(&newer_meta_json(m));
    }

    fn newer_meta_json(m: DriverMeta) -> serde_json::Value {
        let mut j = serde_json::to_value(m).unwrap();
        j["append_only"] = serde_json::json!("except_tables");
        j
    }

    /// `append_only` travels in the manifest, both encodings.
    fn newer_append_only(j: &serde_json::Value) {
        let m: DriverMeta = serde_json::from_value(j.clone()).unwrap();
        assert_eq!(m.append_only, dbine_driver::AppendOnly::ExceptTables);
        let m: DriverMeta = rmp_serde::from_slice(&rmp_serde::to_vec_named(&m).unwrap()).unwrap();
        assert_eq!(m.append_only, dbine_driver::AppendOnly::ExceptTables);
    }

    #[test]
    fn script_settings_a_newer_host_sends_fall_back() {
        #[derive(Serialize)]
        #[serde(rename_all = "snake_case")]
        enum NewMode {
            Parallel,
        }
        #[derive(Serialize)]
        struct NewMeta {
            script_mode: NewMode,
            script_dialect: Value,
            script_defaults: Value,
        }
        #[derive(Deserialize)]
        struct Meta {
            #[serde(default, deserialize_with = "lenient")]
            script_mode: Option<dbine_driver::ScriptMode>,
            #[serde(default, deserialize_with = "lenient")]
            script_dialect: Option<dbine_driver::ScriptDialect>,
            #[serde(default, deserialize_with = "lenient")]
            script_defaults: Option<dbine_driver::ScriptDefaults>,
        }
        let body = rmp_serde::to_vec_named(&NewMeta {
            script_mode: NewMode::Parallel,
            script_dialect: json!({ "batch": "semicolon_line", "plsql_blocks": true, "future": 1 }),
            script_defaults: json!("not a struct"),
        })
        .unwrap();
        let m: Meta = rmp_serde::from_slice(&body).unwrap();
        assert_eq!(m.script_mode, Some(dbine_driver::ScriptMode::Whole));
        let d = m.script_dialect.unwrap();
        assert_eq!(
            (d.batch, d.plsql_blocks),
            (dbine_driver::sql::BatchLine::None, true)
        );
        assert!(m.script_defaults.is_none());
        // Known values still read.
        let body = rmp_serde::to_vec_named(&json!({ "script_mode": "batches" })).unwrap();
        let m: Meta = rmp_serde::from_slice(&body).unwrap();
        assert_eq!(m.script_mode, Some(dbine_driver::ScriptMode::Batches));
        assert!(m.script_dialect.is_none());
    }

    #[test]
    fn a_vector_engine_reaches_older_and_newer_apps() {
        let info = dbine_driver::DriverInfo {
            id: "qdrant",
            name: "Qdrant",
            family: dbine_driver::Family::Vector,
            language: dbine_driver::Language::Json,
            dialect: "",
            default_port: 6334,
            fields: vec![],
            databases_label: "",
            has_schemas: false,
            object_kinds: vec![],
            tls: Default::default(),
            tls_port: None,
        };
        // The manifest as the host writes it (named maps, the flattened
        // family among the other fields).
        let body: &'static [u8] = rmp_serde::to_vec_named(&info).unwrap().leak();
        let back: dbine_driver::DriverInfo = rmp_serde::from_slice(body).unwrap();
        assert_eq!(
            (back.id, back.family, back.default_port),
            ("qdrant", dbine_driver::Family::Vector, 6334)
        );
        // An app from before Family::Vector: a search engine, not a failed
        // manifest (its catalog, Enterprise's gateway).
        #[derive(Debug, PartialEq, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum OldFamily {
            Search,
            Relational,
        }
        #[derive(Deserialize)]
        struct OldInfo {
            id: String,
            family: OldFamily,
        }
        let old: OldInfo = rmp_serde::from_slice(body).unwrap();
        assert_eq!((old.id.as_str(), old.family), ("qdrant", OldFamily::Search));
    }

    #[test]
    fn a_folder_field_reaches_older_and_newer_apps() {
        let f = dbine_driver::Field::file("Carpeta").directory();
        // Fields read as `'static` (their texts are leaked), as the manifest is.
        let body: &'static [u8] = rmp_serde::to_vec_named(&f).unwrap().leak();
        let back: dbine_driver::Field = rmp_serde::from_slice(body).unwrap();
        assert!(back.directory && matches!(back.kind, dbine_driver::FieldKind::File));
        // An older app's field, without the flag: it reads a file field.
        #[derive(Deserialize)]
        struct OldField {
            kind: dbine_driver::FieldKind,
            required: bool,
        }
        let old: OldField = rmp_serde::from_slice(body).unwrap();
        assert!(matches!(old.kind, dbine_driver::FieldKind::File) && old.required);
        // An older host's field (the flag is never sent unset): no folder
        // picker.
        let plain: &'static [u8] = rmp_serde::to_vec_named(&dbine_driver::Field::file("Archivo"))
            .unwrap()
            .leak();
        let back: dbine_driver::Field = rmp_serde::from_slice(plain).unwrap();
        assert!(!back.directory);
    }

    /// The value viewer's flags: an older app reads a newer manifest
    /// (they're ignored), and a newer app reads an older one (they're
    /// absent: not offered).
    #[test]
    fn the_cell_flags_reach_older_and_newer_apps() {
        struct Flags(DriverInfo);
        #[async_trait::async_trait]
        impl dbine_driver::Driver for Flags {
            fn info(&self) -> &DriverInfo {
                &self.0
            }
            async fn connect(
                &self,
                _: &ConnectionConfig,
                _: Option<&str>,
            ) -> dbine_driver::Result<Box<dyn dbine_driver::Session>> {
                Err(Error::Unsupported("test".into()))
            }
            fn supports_cell_value(&self) -> bool {
                true
            }
            fn writes_binary_hex(&self) -> bool {
                true
            }
        }
        let d = Flags(DriverInfo {
            tls: Default::default(),
            tls_port: None,
            id: "flags",
            name: "Flags",
            family: dbine_driver::Family::Relational,
            language: dbine_driver::Language::Sql,
            dialect: "standard",
            default_port: 0,
            fields: vec![],
            databases_label: "",
            has_schemas: true,
            object_kinds: vec![],
        });
        let meta = DriverMeta::of("flags", &d);
        assert!(meta.supports_cell_value && meta.writes_binary_hex);
        #[derive(Deserialize)]
        struct OldMeta {
            supports_index_usage: bool,
        }
        // On the wire (MessagePack) and in the manifest file (JSON).
        let body = rmp_serde::to_vec_named(&meta).unwrap();
        let old: OldMeta = rmp_serde::from_slice(&body).unwrap();
        assert!(!old.supports_index_usage);
        let text = serde_json::to_string(&meta).unwrap();
        let old: OldMeta = serde_json::from_str(&text).unwrap();
        assert!(!old.supports_index_usage);
        // An older host's manifest: neither key.
        let mut v: Value = rmp_serde::from_slice(&body).unwrap();
        let fields = v.as_object_mut().unwrap();
        assert!(fields.remove("supports_cell_value").is_some());
        assert!(fields.remove("writes_binary_hex").is_some());
        let body = rmp_serde::to_vec_named(&v).unwrap();
        let back: DriverMeta = rmp_serde::from_slice(&body).unwrap();
        assert!(!back.supports_cell_value && !back.writes_binary_hex);
        let back: DriverMeta = serde_json::from_value(v).unwrap();
        assert!(!back.supports_cell_value && !back.writes_binary_hex);
    }

    #[test]
    fn an_aggregate_spec_with_more_keys_reaches_older_hosts() {
        #[derive(Serialize, Deserialize)]
        struct OldSpec {
            x: Option<String>,
            split: Option<String>,
            measures: Vec<dbine_driver::Measure>,
            max_groups: u32,
        }
        let count = || {
            vec![dbine_driver::Measure {
                column: None,
                func: dbine_driver::AggFn::Count,
            }]
        };
        let new = dbine_driver::AggregateSpec {
            x: Some("r".into()),
            split: Some("c".into()),
            measures: count(),
            max_groups: 100_000,
            more: vec!["k".into()],
        };
        let body = rmp_serde::to_vec_named(&new).unwrap();
        // An older host decodes it (and groups by x and split only).
        let old: OldSpec = rmp_serde::from_slice(&body).unwrap();
        assert_eq!(
            (old.x.as_deref(), old.split.as_deref()),
            (Some("r"), Some("c"))
        );
        assert_eq!(
            rmp_serde::from_slice::<dbine_driver::AggregateSpec>(&body).unwrap(),
            new
        );
        // Without extra keys the request is byte for byte today's, and
        // today's reads with none.
        let plain = dbine_driver::AggregateSpec {
            more: vec![],
            ..new
        };
        let today = OldSpec {
            x: Some("r".into()),
            split: Some("c".into()),
            measures: count(),
            max_groups: 100_000,
        };
        let today = rmp_serde::to_vec_named(&today).unwrap();
        assert_eq!(rmp_serde::to_vec_named(&plain).unwrap(), today);
        assert!(rmp_serde::from_slice::<dbine_driver::AggregateSpec>(&today)
            .unwrap()
            .more
            .is_empty());
    }

    #[test]
    fn the_session_reply_reads_with_and_without_the_tls_pin() {
        // An older host's reply: no tls_pin_seen.
        #[derive(Serialize)]
        enum OldReply {
            Session { id: u64, interruptible: bool },
        }
        let body = rmp_serde::to_vec_named(&OldReply::Session {
            id: 7,
            interruptible: true,
        })
        .unwrap();
        let r: Reply = rmp_serde::from_slice(&body).unwrap();
        assert!(matches!(
            r,
            Reply::Session {
                id: 7,
                interruptible: true,
                tls_pin_seen: None
            }
        ));
        // A newer one, read by an older app: the field is ignored.
        let body = rmp_serde::to_vec_named(&Reply::Session {
            id: 7,
            interruptible: false,
            tls_pin_seen: Some("ab".repeat(32)),
        })
        .unwrap();
        #[derive(Deserialize)]
        enum OldRead {
            Session { id: u64, interruptible: bool },
        }
        let OldRead::Session { id, interruptible } = rmp_serde::from_slice(&body).unwrap();
        assert_eq!((id, interruptible), (7, false));
    }

    #[test]
    fn an_unknown_call_is_identified() {
        // What a newer app sends: a call this host's `Call` doesn't have.
        #[derive(Serialize)]
        enum NewCall {
            FutureThing { session: u64, depth: u32 },
        }
        #[derive(Serialize)]
        enum NewToHost {
            Call { id: u64, call: NewCall },
        }
        let body = rmp_serde::to_vec_named(&NewToHost::Call {
            id: 42,
            call: NewCall::FutureThing {
                session: 1,
                depth: 3,
            },
        })
        .unwrap();
        assert!(rmp_serde::from_slice::<ToHost>(&body).is_err());
        assert_eq!(unknown_call(&body), Some((42, "FutureThing".to_string())));
        // A known one still reads as such.
        let known = rmp_serde::to_vec_named(&ToHost::Call {
            id: 1,
            call: Call::Manifest,
        })
        .unwrap();
        assert!(rmp_serde::from_slice::<ToHost>(&known).is_ok());
    }

    #[test]
    fn the_schema_calls_database_is_optional_both_ways() {
        // An app built before `database`: a new host reads `None`.
        #[derive(Serialize)]
        enum OldCall {
            CreateSchemaScript {
                driver: String,
                name: String,
                owner: Option<String>,
            },
        }
        #[derive(Serialize)]
        enum OldToHost {
            Call { id: u64, call: OldCall },
        }
        let body = rmp_serde::to_vec_named(&OldToHost::Call {
            id: 1,
            call: OldCall::CreateSchemaScript {
                driver: "dremio".into(),
                name: "a.b".into(),
                owner: None,
            },
        })
        .unwrap();
        match rmp_serde::from_slice::<ToHost>(&body).unwrap() {
            ToHost::Call {
                call: Call::CreateSchemaScript { database, name, .. },
                ..
            } => assert_eq!((database, name.as_str()), (None, "a.b")),
            other => panic!("{other:?}"),
        }
        // A host built before `database` ignores it.
        #[derive(Deserialize, Debug)]
        #[allow(dead_code)]
        enum HostCall {
            DropSchemaScript {
                driver: String,
                name: String,
                cascade: bool,
            },
        }
        #[derive(Deserialize, Debug)]
        #[allow(dead_code)]
        enum HostToHost {
            Call { id: u64, call: HostCall },
        }
        let call = Call::DropSchemaScript {
            driver: "dremio".into(),
            name: "a.b".into(),
            cascade: true,
            database: Some("lake".into()),
        };
        let body = rmp_serde::to_vec_named(&ToHost::Call { id: 2, call }).unwrap();
        assert!(rmp_serde::from_slice::<HostToHost>(&body).is_ok());
    }

    fn rename_request() -> dbine_driver::RenameRequest {
        dbine_driver::RenameRequest {
            target: dbine_driver::RenameTarget::Column {
                table: ObjectRef {
                    kind: "table".into(),
                    schema: Some("public".into()),
                    name: "t".into(),
                },
                column: "a".into(),
            },
            new_name: "b".into(),
            table: Some(TableSchema {
                name: "t".into(),
                ..Default::default()
            }),
            definition: None,
        }
    }

    #[test]
    fn a_rename_round_trips() {
        let body = rmp_serde::to_vec_named(&ToHost::Call {
            id: 9,
            call: Call::RenameScript {
                driver: "postgres".into(),
                request: rename_request(),
            },
        })
        .unwrap();
        match rmp_serde::from_slice::<ToHost>(&body).unwrap() {
            ToHost::Call {
                call: Call::RenameScript { driver, request },
                ..
            } => {
                assert_eq!(driver, "postgres");
                assert_eq!(request.new_name, "b");
                assert!(
                    matches!(request.target, dbine_driver::RenameTarget::Column { ref column, .. } if column == "a")
                );
                assert_eq!(request.table.unwrap().name, "t");
            }
            other => panic!("{other:?}"),
        }
        // The manifest's spec, and a manifest without it.
        let spec = dbine_driver::RenameSpec {
            kinds: vec!["table".into()],
            columns: true,
            fold: dbine_driver::Fold::Lower,
            transactional: true,
            ..Default::default()
        };
        let back: dbine_driver::RenameSpec =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&spec).unwrap()).unwrap();
        assert_eq!(back.kinds, vec!["table".to_string()]);
        assert_eq!(back.fold, dbine_driver::Fold::Lower);
        assert!(back.transactional && back.columns && !back.schemas);
    }

    #[test]
    fn a_host_older_than_schema_calls_answers_unsupported() {
        // A host published before the schema calls: its `Call` lacks them.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        enum OldCall {
            Manifest,
            SecurityScript {
                driver: String,
                action: dbine_driver::SecurityAction,
            },
        }
        #[derive(Deserialize)]
        #[allow(dead_code)]
        enum OldToHost {
            Call { id: u64, call: OldCall },
        }
        for (id, call, name) in [
            (
                5,
                Call::CreateSchemaScript {
                    driver: "postgres".into(),
                    name: "ventas".into(),
                    owner: Some("ana".into()),
                    database: None,
                },
                "CreateSchemaScript",
            ),
            (
                6,
                Call::DropSchemaScript {
                    driver: "postgres".into(),
                    name: "ventas".into(),
                    cascade: true,
                    database: None,
                },
                "DropSchemaScript",
            ),
            (7, Call::ListSchemas { session: 3 }, "ListSchemas"),
            (
                8,
                Call::SchemaOwnerScript {
                    driver: "postgres".into(),
                    database: None,
                    name: "ventas".into(),
                    owner: "ana".into(),
                },
                "SchemaOwnerScript",
            ),
            (
                9,
                Call::SchemaGrantScript {
                    driver: "postgres".into(),
                    database: None,
                    name: "v".into(),
                    privileges: vec![],
                    to: "ana".into(),
                    grantable: false,
                },
                "SchemaGrantScript",
            ),
            (
                10,
                Call::SplitScript {
                    driver: "oracle".into(),
                    text: "PROMPT a\n".into(),
                },
                "SplitScript",
            ),
            (
                11,
                Call::IndexUsage {
                    session: 3,
                    table: ObjectRef {
                        kind: "table".into(),
                        schema: Some("dbo".into()),
                        name: "t".into(),
                    },
                },
                "IndexUsage",
            ),
            (
                12,
                Call::Dependents {
                    session: 3,
                    target: dbine_driver::DependencyTarget {
                        object: ObjectRef {
                            kind: "table".into(),
                            schema: Some("dbo".into()),
                            name: "t".into(),
                        },
                        column: None,
                    },
                    scan: dbine_driver::DependencyScan {
                        source_kinds: vec!["view".into()],
                        dialect: dbine_driver::ScriptDialect::generic(),
                        foreign_keys: true,
                        written_kinds: vec!["view".into()],
                        has_schemas: true,
                        databases: None,
                    },
                },
                "Dependents",
            ),
            (13, Call::Processes { session: 3 }, "Processes"),
            (
                14,
                Call::CancelQuery {
                    session: 3,
                    id: "53".into(),
                },
                "CancelQuery",
            ),
            (
                15,
                Call::CreateDatabaseScript {
                    driver: "sqlserver".into(),
                    name: "v".into(),
                    options: Default::default(),
                },
                "CreateDatabaseScript",
            ),
            (
                16,
                Call::CreateDatabaseChoices { session: 3 },
                "CreateDatabaseChoices",
            ),
            (
                17,
                Call::CreateDatabaseWith {
                    session: 3,
                    name: "v".into(),
                    options: Default::default(),
                },
                "CreateDatabaseWith",
            ),
            (
                18,
                Call::DatabaseProperties {
                    session: 3,
                    database: "v".into(),
                },
                "DatabaseProperties",
            ),
            (
                19,
                Call::AlterDatabaseScript {
                    driver: "sqlserver".into(),
                    database: "v".into(),
                    changes: Default::default(),
                },
                "AlterDatabaseScript",
            ),
            (
                20,
                Call::AlterDatabase {
                    session: 3,
                    database: "v".into(),
                    changes: Default::default(),
                },
                "AlterDatabase",
            ),
            (
                21,
                Call::SearchCode {
                    session: 3,
                    query: Default::default(),
                },
                "SearchCode",
            ),
            (
                22,
                Call::HealthChecks {
                    session: 3,
                    database: "v".into(),
                },
                "HealthChecks",
            ),
            (23, Call::RowEstimates { session: 3 }, "RowEstimates"),
            (24, Call::ObjectComments { session: 3 }, "ObjectComments"),
            (
                25,
                Call::RenameScript {
                    driver: "postgres".into(),
                    request: rename_request(),
                },
                "RenameScript",
            ),
            (
                26,
                Call::RenameDatabaseScript {
                    driver: "postgres".into(),
                    database: "v".into(),
                    new_name: "w".into(),
                    objects: Vec::new(),
                },
                "RenameDatabaseScript",
            ),
            (27, Call::UnmappedLogins { session: 3 }, "UnmappedLogins"),
            (
                28,
                Call::MapLoginScript {
                    driver: "sqlserver".into(),
                    login: "ana".into(),
                    user: "ana".into(),
                    default_schema: Some("dbo".into()),
                },
                "MapLoginScript",
            ),
            (
                29,
                Call::RunReadOnly {
                    session: 3,
                    statement: "SELECT 1".into(),
                    max_rows: 10,
                    sink: false,
                },
                "RunReadOnly",
            ),
            (
                30,
                Call::SortedBrowse {
                    driver: "postgres".into(),
                    query: "SELECT * FROM t".into(),
                    sort: vec![SortKey {
                        column: "a".into(),
                        descending: true,
                    }],
                },
                "SortedBrowse",
            ),
            (
                31,
                Call::AggregateQuery {
                    driver: "postgres".into(),
                    query: "SELECT * FROM t".into(),
                    spec: dbine_driver::AggregateSpec {
                        x: Some("a".into()),
                        split: None,
                        measures: vec![dbine_driver::Measure {
                            column: None,
                            func: dbine_driver::AggFn::Count,
                        }],
                        max_groups: 10,
                        more: Vec::new(),
                    },
                },
                "AggregateQuery",
            ),
            (
                32,
                Call::ExecuteBound {
                    session: 3,
                    statement: dbine_driver::BoundStatement {
                        parts: vec![
                            dbine_driver::BoundPart::Text("SELECT ".into()),
                            dbine_driver::BoundPart::Param(0),
                        ],
                        values: vec![dbine_driver::ParamValue::Text("x".into())],
                    },
                    max_rows: 10,
                    sink: false,
                },
                "ExecuteBound",
            ),
            (
                33,
                Call::ParamLiteral {
                    driver: "postgres".into(),
                    value: dbine_driver::ParamValue::Date("2026-10-18".into()),
                },
                "ParamLiteral",
            ),
            (34, Call::Jobs { session: 3 }, "Jobs"),
            (
                35,
                Call::JobDetail {
                    session: 3,
                    id: "j".into(),
                },
                "JobDetail",
            ),
            (
                36,
                Call::JobRuns {
                    session: 3,
                    id: "j".into(),
                    limit: 20,
                },
                "JobRuns",
            ),
            (
                37,
                Call::RunJob {
                    session: 3,
                    id: "j".into(),
                },
                "RunJob",
            ),
            (
                38,
                Call::StopJob {
                    session: 3,
                    id: "j".into(),
                },
                "StopJob",
            ),
            (
                39,
                Call::SetJobEnabled {
                    session: 3,
                    id: "j".into(),
                    enabled: false,
                },
                "SetJobEnabled",
            ),
            (
                40,
                Call::JobScript {
                    session: 3,
                    id: "j".into(),
                },
                "JobScript",
            ),
            (41, Call::SchedulerInfo { session: 3 }, "SchedulerInfo"),
            (
                42,
                Call::SchedulerItems {
                    session: 3,
                    kind: "job".into(),
                },
                "SchedulerItems",
            ),
            (
                43,
                Call::SchedulerForm {
                    session: 3,
                    kind: "job".into(),
                    id: None,
                },
                "SchedulerForm",
            ),
            (
                44,
                Call::SchedulerScript {
                    session: 3,
                    kind: "job".into(),
                    id: Some("j".into()),
                    values: Default::default(),
                },
                "SchedulerScript",
            ),
            (
                45,
                Call::SchedulerSave {
                    session: 3,
                    kind: "job".into(),
                    id: None,
                    values: Default::default(),
                },
                "SchedulerSave",
            ),
            (
                46,
                Call::SchedulerDeleteScript {
                    session: 3,
                    kind: "operator".into(),
                    id: "o".into(),
                },
                "SchedulerDeleteScript",
            ),
            (
                47,
                Call::SchedulerDelete {
                    session: 3,
                    kind: "operator".into(),
                    id: "o".into(),
                },
                "SchedulerDelete",
            ),
            (
                48,
                Call::RunJobFrom {
                    session: 3,
                    id: "j".into(),
                    step: "2".into(),
                },
                "RunJobFrom",
            ),
            (
                49,
                Call::ClearJobHistory {
                    session: 3,
                    id: "j".into(),
                },
                "ClearJobHistory",
            ),
            (50, Call::SchedulerLogs { session: 3 }, "SchedulerLogs"),
            (
                51,
                Call::SchedulerActionScript {
                    session: 3,
                    kind: "window".into(),
                    id: "w".into(),
                    action: "open_window".into(),
                    values: Default::default(),
                },
                "SchedulerActionScript",
            ),
            (
                52,
                Call::SchedulerAction {
                    session: 3,
                    kind: "window".into(),
                    id: "w".into(),
                    action: "open_window".into(),
                    values: Default::default(),
                },
                "SchedulerAction",
            ),
            (
                53,
                Call::SchedulerActionForm {
                    session: 3,
                    kind: "job".into(),
                    id: "j".into(),
                    action: "backfill".into(),
                },
                "SchedulerActionForm",
            ),
            (54, Call::FunctionCatalog { session: 3 }, "FunctionCatalog"),
            (
                55,
                Call::ListObjectsPage {
                    session: 3,
                    query: dbine_driver::ObjectQuery {
                        schema: Some("dbo".into()),
                        kind: Some("table".into()),
                        ..Default::default()
                    },
                },
                "ListObjectsPage",
            ),
            (
                56,
                Call::VectorSearch {
                    driver: "postgres".into(),
                    target: ObjectRef {
                        kind: "table".into(),
                        schema: Some("public".into()),
                        name: "items".into(),
                    },
                    request: dbine_driver::VectorSearch {
                        column: "embedding".into(),
                        query: dbine_driver::VectorQuery::Dense {
                            values: vec![0.5, 1.0],
                        },
                        k: 5,
                        metric: None,
                        threshold: None,
                        filters: vec![],
                        keywords: None,
                        fusion: None,
                        alpha: None,
                        column_type: None,
                        index: None,
                        columns: vec![],
                        column_types: vec![],
                        keywords_column: None,
                        server_version: None,
                    },
                },
                "VectorSearch",
            ),
            (57, Call::OwnProcessId { session: 3 }, "OwnProcessId"),
            (
                58,
                Call::StatementProgress {
                    session: 3,
                    id: "53".into(),
                },
                "StatementProgress",
            ),
            (
                59,
                Call::StatementStats {
                    session: 3,
                    sql: "SELECT 1".into(),
                },
                "StatementStats",
            ),
            (
                60,
                Call::RefreshStatisticsScript {
                    driver: "postgres".into(),
                    objects: vec!["public.orders".into()],
                },
                "RefreshStatisticsScript",
            ),
            (
                61,
                Call::ScriptChanges {
                    session: 3,
                    text: "GET k".into(),
                },
                "ScriptChanges",
            ),
            (
                62,
                Call::RoutineParameters {
                    session: 3,
                    routine: ObjectRef {
                        kind: "procedure".into(),
                        schema: Some("dbo".into()),
                        name: "p".into(),
                    },
                },
                "RoutineParameters",
            ),
            (
                63,
                Call::LookupRows {
                    session: 3,
                    table: ObjectRef {
                        kind: "table".into(),
                        schema: Some("public".into()),
                        name: "paises".into(),
                    },
                    key_columns: vec!["id".into()],
                    label_column: Some("nombre".into()),
                    search: "ar".into(),
                    limit: 50,
                },
                "LookupRows",
            ),
            (
                64,
                Call::CellValue {
                    session: 3,
                    request: dbine_driver::cell::hostile_request(),
                },
                "CellValue",
            ),
            (
                65,
                Call::SearchValues {
                    session: 3,
                    search: dbine_driver::ValueSearch {
                        value: "x".into(),
                        ..Default::default()
                    },
                },
                "SearchValues",
            ),
            (
                66,
                Call::ServerSettings {
                    session: 3,
                    database: Some("db".into()),
                },
                "ServerSettings",
            ),
            (
                67,
                Call::SettingsScript {
                    driver: "postgres".into(),
                    changes: Default::default(),
                },
                "SettingsScript",
            ),
            (
                70,
                Call::CheckSyntax {
                    session: 3,
                    sql: "SELECT 1".into(),
                },
                "CheckSyntax",
            ),
            (
                71,
                Call::EffectiveScriptDialect { session: 3 },
                "EffectiveScriptDialect",
            ),
            (
                72,
                Call::TopStatements {
                    session: 3,
                    opts: Default::default(),
                },
                "TopStatements",
            ),
            (
                73,
                Call::StatementPlan {
                    session: 3,
                    which: Default::default(),
                },
                "StatementPlan",
            ),
            (
                74,
                Call::PlanForceScript {
                    session: 3,
                    which: Default::default(),
                    force: true,
                },
                "PlanForceScript",
            ),
        ] {
            let body = rmp_serde::to_vec_named(&ToHost::Call { id, call }).unwrap();
            assert!(rmp_serde::from_slice::<OldToHost>(&body).is_err());
            // What the host loop answers with: an `Unsupported` reply for that id.
            assert_eq!(unknown_call(&body), Some((id, name.to_string())));
        }
        // An older host's `Permissions` reply, without `create_schema`.
        #[derive(Serialize)]
        struct OldPermissions {
            backup: dbine_driver::Access,
        }
        let body = rmp_serde::to_vec_named(&OldPermissions {
            backup: dbine_driver::Access::Allowed,
        })
        .unwrap();
        let p: dbine_driver::Permissions = rmp_serde::from_slice(&body).unwrap();
        assert_eq!(p.create_schema, dbine_driver::Access::Unknown);
    }

    #[test]
    fn top_statements_replies_round_trip() {
        let top = dbine_driver::TopStatements {
            source: "Query Store".into(),
            since: Some(1_767_000_000_000),
            statements: vec![dbine_driver::TopStatement {
                id: "4".into(),
                text: "SELECT 1".into(),
                runs: 50,
                total_ms: 1_755.5,
                waits: vec![dbine_driver::StatementWait {
                    category: dbine_driver::WaitCategory::Parallelism,
                    name: "Parallelism".into(),
                    ms: 448.0,
                }],
                plans: vec![dbine_driver::UsedPlan {
                    id: "5".into(),
                    runs: 20,
                    forced: true,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let body = rmp_serde::to_vec_named(&Reply::TopStatements(top.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::TopStatements(back) => assert_eq!(back, top),
            other => panic!("{other:?}"),
        }
        let params = vec![dbine_driver::CompiledParam {
            name: "@k".into(),
            data_type: Some("int".into()),
            value: "(1)".into(),
        }];
        let plan = dbine_driver::StatementPlan {
            compiled_params: params.clone(),
            estimated_now: true,
            ..Default::default()
        };
        let body = rmp_serde::to_vec_named(&Reply::StatementPlan(Box::new(plan))).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::StatementPlan(back) => {
                assert_eq!(back.compiled_params, params);
                assert!(back.estimated_now);
            }
            other => panic!("{other:?}"),
        }
        // Capabilities of a host published before the call.
        let mut old = serde_json::to_value(dbine_driver::Capabilities::default()).unwrap();
        old.as_object_mut().unwrap().remove("top_statements");
        let caps: dbine_driver::Capabilities = serde_json::from_value(old).unwrap();
        assert_eq!(caps.top_statements, None);
    }

    #[test]
    fn server_settings_reply_round_trips() {
        let mut secret =
            dbine_driver::Setting::server("primary_conninfo", Some("password=x".into()));
        secret.seal();
        let settings = dbine_driver::ServerSettings {
            version: "16.4".into(),
            edition: None,
            settings: vec![
                dbine_driver::Setting {
                    unit: Some("kB".into()),
                    kind: Some("integer".into()),
                    restart: Some(false),
                    ..dbine_driver::Setting::server("work_mem", Some("4096".into()))
                },
                secret,
            ],
            extensions: vec![dbine_driver::Extension {
                scope: dbine_driver::settings::SCOPE_DATABASE.into(),
                name: "vector".into(),
                version: Some("0.8.0".into()),
                kind: "extension".into(),
                status: None,
            }],
            notes: vec![],
        };
        let body = rmp_serde::to_vec_named(&FromHost::Reply {
            id: 9,
            result: Ok(Reply::ServerSettings(settings.clone())),
        })
        .unwrap();
        match rmp_serde::from_slice::<FromHost>(&body).unwrap() {
            FromHost::Reply {
                id: 9,
                result: Ok(Reply::ServerSettings(back)),
            } => {
                assert_eq!(back, settings);
                assert_eq!(back.settings[1].value, None);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn script_changes_reply_round_trips() {
        let changes = vec![dbine_driver::Change {
            keyword: "SET".into(),
            start: 6,
            end: 13,
            line: 2,
        }];
        let body = rmp_serde::to_vec_named(&Reply::Changes(Some(changes.clone()))).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::Changes(Some(back)) => assert_eq!(back, changes),
            other => panic!("{other:?}"),
        }
        let body = rmp_serde::to_vec_named(&Reply::Changes(None)).unwrap();
        assert!(matches!(
            rmp_serde::from_slice::<Reply>(&body).unwrap(),
            Reply::Changes(None)
        ));
        let body = rmp_serde::to_vec_named(&Call::ScriptChanges {
            session: 3,
            text: "SET k v".into(),
        })
        .unwrap();
        assert!(matches!(
            rmp_serde::from_slice::<Call>(&body).unwrap(),
            Call::ScriptChanges { session: 3, .. }
        ));
    }

    #[test]
    fn syntax_issues_round_trip() {
        use dbine_driver::SyntaxIssue;
        let v = vec![
            SyntaxIssue {
                statement_index: 1,
                offset: Some(9),
                message: "m".into(),
            },
            SyntaxIssue {
                statement_index: 3,
                offset: None,
                message: "n".into(),
            },
        ];
        let report = dbine_driver::SyntaxReport {
            issues: v,
            checked: vec![0, 1, 3],
            skipped: vec![dbine_driver::SkippedUnit {
                statement_index: 2,
                reason: "r".into(),
            }],
        };
        let body = rmp_serde::to_vec_named(&Reply::SyntaxIssues(report.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::SyntaxIssues(back) => assert_eq!(back, report),
            o => panic!("{o:?}"),
        }
        // A report without `checked` (a host older than it): unknown, empty.
        #[derive(Serialize)]
        struct OldReport {
            issues: Vec<SyntaxIssue>,
        }
        let old = rmp_serde::to_vec_named(&OldReport {
            issues: report.issues.clone(),
        })
        .unwrap();
        let back = rmp_serde::from_slice::<dbine_driver::SyntaxReport>(&old).unwrap();
        assert_eq!((back.issues.len(), back.checked), (2, vec![]));
        // An app older than `checked` reads a newer report.
        #[derive(Deserialize)]
        struct OlderApp {
            issues: Vec<SyntaxIssue>,
        }
        let body = rmp_serde::to_vec_named(&report).unwrap();
        assert_eq!(
            rmp_serde::from_slice::<OlderApp>(&body)
                .unwrap()
                .issues
                .len(),
            2
        );
        // A newer host's issue, with a field this build doesn't know.
        #[derive(Serialize)]
        struct Newer {
            statement_index: usize,
            message: String,
            line: u32,
        }
        let b = rmp_serde::to_vec_named(&Newer {
            statement_index: 0,
            message: "x".into(),
            line: 2,
        })
        .unwrap();
        assert_eq!(
            rmp_serde::from_slice::<SyntaxIssue>(&b).unwrap().offset,
            None
        );
    }

    #[test]
    fn statement_progress_and_stats_round_trip() {
        let progress = dbine_driver::StatementProgress {
            percent: Some(42.5),
            remaining_ms: Some(9_000),
            phase: Some("building index: scanning table".into()),
            source: "pg_stat_progress_create_index".into(),
        };
        let body =
            rmp_serde::to_vec_named(&Reply::StatementProgress(Some(progress.clone()))).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::StatementProgress(back) => assert_eq!(back, Some(progress)),
            other => panic!("{other:?}"),
        }
        let stats = dbine_driver::StatementStats {
            mean_ms: 1_250,
            executions: 8,
            source: "v$sql".into(),
        };
        let body = rmp_serde::to_vec_named(&Reply::StatementStats(Some(stats.clone()))).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::StatementStats(back) => assert_eq!(back, Some(stats)),
            other => panic!("{other:?}"),
        }
        let body = rmp_serde::to_vec_named(&Reply::OwnProcessId(Some("53".into()))).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::OwnProcessId(back) => assert_eq!(back.as_deref(), Some("53")),
            other => panic!("{other:?}"),
        }
        let body = rmp_serde::to_vec_named(&Reply::StatementProgress(None)).unwrap();
        assert!(matches!(
            rmp_serde::from_slice::<Reply>(&body).unwrap(),
            Reply::StatementProgress(None)
        ));
    }

    #[test]
    fn scheduler_round_trip() {
        use dbine_driver::{FormField, FormKind, FormSection, FormValues, ObjectForm};
        let form = ObjectForm {
            sections: vec![FormSection {
                key: "general".into(),
                label: "General".into(),
                fields: vec![FormField::new("name", "Nombre", FormKind::Text)],
                lists: vec![],
                when: None,
            }],
            values: [("name".to_string(), serde_json::json!("j"))].into(),
            ..Default::default()
        };
        let body = rmp_serde::to_vec_named(&Reply::ObjectForm(form.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::ObjectForm(back) => assert_eq!(back, form),
            other => panic!("{other:?}"),
        }
        let values = FormValues {
            values: [("enabled".to_string(), serde_json::json!(true))].into(),
            lists: [(
                "steps".to_string(),
                vec![[("name".to_string(), serde_json::json!("uno"))].into()],
            )]
            .into(),
        };
        let call = Call::SchedulerSave {
            session: 1,
            kind: "job".into(),
            id: None,
            values: values.clone(),
        };
        let body = rmp_serde::to_vec_named(&ToHost::Call { id: 1, call }).unwrap();
        match rmp_serde::from_slice::<ToHost>(&body).unwrap() {
            ToHost::Call {
                call: Call::SchedulerSave { values: back, .. },
                ..
            } => assert_eq!(back, values),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_function_catalog_round_trips_and_reads_with_missing_fields() {
        use dbine_driver::{FunctionInfo, FunctionKind};
        let catalog = vec![
            FunctionInfo::new("approx_distinct", FunctionKind::Aggregate)
                .args("(x)")
                .returns("bigint")
                .description("Returns the approximate number of distinct input values."),
            FunctionInfo::new("total", FunctionKind::Scalar)
                .args("(id integer)")
                .schema("sales"),
            FunctionInfo::new("HSET", FunctionKind::Command).args("key field value"),
        ];
        let body = rmp_serde::to_vec_named(&Reply::Functions(catalog.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::Functions(back) => assert_eq!(back, catalog),
            other => panic!("{other:?}"),
        }
        // A host that only sends the name and the kind: the rest is empty.
        #[derive(Serialize)]
        struct Bare {
            name: &'static str,
            kind: FunctionKind,
        }
        #[derive(Serialize)]
        enum OldReply {
            Functions(Vec<Bare>),
        }
        let body = rmp_serde::to_vec_named(&OldReply::Functions(vec![Bare {
            name: "$match",
            kind: FunctionKind::Operator,
        }]))
        .unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::Functions(back) => {
                assert_eq!(
                    back,
                    vec![FunctionInfo::new("$match", FunctionKind::Operator)]
                )
            }
            other => panic!("{other:?}"),
        }
        let call = rmp_serde::to_vec_named(&ToHost::Call {
            id: 7,
            call: Call::FunctionCatalog { session: 2 },
        })
        .unwrap();
        match rmp_serde::from_slice::<ToHost>(&call).unwrap() {
            ToHost::Call {
                id: 7,
                call: Call::FunctionCatalog { session: 2 },
            } => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_app_older_than_procedures_reads_a_catalog_with_one() {
        use dbine_driver::{FunctionInfo, FunctionKind};
        // FunctionKind and FunctionInfo as an app before `Procedure` has them.
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(rename_all = "snake_case")]
        enum OldKind {
            Scalar,
            Aggregate,
            Window,
            Table,
            Operator,
            Command,
        }
        #[derive(Debug, Deserialize)]
        struct OldInfo {
            name: String,
            kind: OldKind,
            #[serde(default)]
            schema: String,
        }
        #[derive(Debug, Deserialize)]
        enum OldReply {
            Functions(Vec<OldInfo>),
        }
        let catalog = vec![
            FunctionInfo::new("upper", FunctionKind::Scalar),
            FunctionInfo::new("cerrar_mes", FunctionKind::Procedure)
                .args("(p_mes date)")
                .schema("public"),
        ];
        let body = rmp_serde::to_vec_named(&Reply::Functions(catalog.clone())).unwrap();
        let OldReply::Functions(old) = rmp_serde::from_slice::<OldReply>(&body).unwrap();
        assert_eq!(old.len(), 2);
        assert_eq!(
            (old[0].name.as_str(), &old[0].kind),
            ("upper", &OldKind::Scalar)
        );
        // A kind no SQL editor offers: the old app leaves the procedure out.
        assert_eq!(
            (old[1].name.as_str(), &old[1].kind, old[1].schema.as_str()),
            ("cerrar_mes", &OldKind::Command, "public")
        );
        // A new app reads it back as a procedure.
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::Functions(back) => assert_eq!(back, catalog),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn routine_signatures_round_trip() {
        use dbine_driver::{ParamMode, RoutineParameter, RoutineSignature};
        let sig = vec![
            RoutineSignature {
                params: vec![RoutineParameter {
                    name: "@a".into(),
                    data_type: "int".into(),
                    mode: ParamMode::InOut,
                    has_default: true,
                }],
                returns: "int".into(),
            },
            RoutineSignature::default(),
        ];
        let body = rmp_serde::to_vec_named(&Reply::Routines(sig.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::Routines(back) => assert_eq!(back, sig),
            other => panic!("{other:?}"),
        }
        let routine = ObjectRef {
            kind: "function".into(),
            schema: Some("ventas".into()),
            name: "total".into(),
        };
        let call = rmp_serde::to_vec_named(&ToHost::Call {
            id: 7,
            call: Call::RoutineParameters {
                session: 2,
                routine: routine.clone(),
            },
        })
        .unwrap();
        match rmp_serde::from_slice::<ToHost>(&call).unwrap() {
            ToHost::Call {
                id: 7,
                call:
                    Call::RoutineParameters {
                        session: 2,
                        routine: back,
                    },
            } => assert_eq!(
                (back.kind, back.schema, back.name),
                (routine.kind, routine.schema, routine.name)
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn jobs_round_trip() {
        let list = dbine_driver::JobList {
            jobs: vec![dbine_driver::ServerJob {
                id: "SYS.NIGHTLY".into(),
                name: "NIGHTLY".into(),
                kind: "DBMS_SCHEDULER".into(),
                enabled: true,
                last_outcome: Some(dbine_driver::JobOutcome::Failed),
                can_run: true,
                system: true,
                ..Default::default()
            }],
            notes: vec!["se ven solo los jobs de este usuario".into()],
        };
        let body = rmp_serde::to_vec_named(&Reply::Jobs(list.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::Jobs(back) => assert_eq!(back, list),
            other => panic!("{other:?}"),
        }
        let detail = dbine_driver::JobDetail {
            job: list.jobs[0].clone(),
            steps: vec![dbine_driver::JobStep {
                name: "1".into(),
                kind: Some("PL/SQL".into()),
                target: None,
                command: Some("BEGIN NULL; END;".into()),
            }],
            schedules: vec![],
            properties: vec![dbine_driver::PropertyInfo {
                group: String::new(),
                label: "Clase".into(),
                value: "DEFAULT_JOB_CLASS".into(),
            }],
            notes: vec!["el warehouse WH está suspendido".into()],
        };
        let body = rmp_serde::to_vec_named(&Reply::JobDetail(detail.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::JobDetail(back) => assert_eq!(back, detail),
            other => panic!("{other:?}"),
        }
        // An older host's detail, without `system` or `notes`: not a system
        // job, no notes.
        #[derive(serde::Serialize)]
        struct OldJob {
            id: String,
            name: String,
            kind: String,
            group: Option<String>,
            description: Option<String>,
            owner: Option<String>,
            enabled: bool,
            schedule: Option<String>,
            last_outcome: Option<dbine_driver::JobOutcome>,
            last_started: Option<String>,
            last_duration_ms: Option<u64>,
            next_run: Option<String>,
        }
        #[derive(serde::Serialize)]
        struct OldDetail {
            job: OldJob,
            steps: Vec<dbine_driver::JobStep>,
            schedules: Vec<String>,
            properties: Vec<dbine_driver::PropertyInfo>,
        }
        let old = OldDetail {
            job: OldJob {
                id: "1".into(),
                name: "j".into(),
                kind: "Event".into(),
                group: None,
                description: None,
                owner: None,
                enabled: true,
                schedule: None,
                last_outcome: None,
                last_started: None,
                last_duration_ms: None,
                next_run: None,
            },
            steps: vec![],
            schedules: vec![],
            properties: vec![],
        };
        let body = rmp_serde::to_vec_named(&old).unwrap();
        let back: dbine_driver::JobDetail = rmp_serde::from_slice(&body).unwrap();
        assert!(!back.job.system);
        assert!(back.notes.is_empty());
        let runs = vec![dbine_driver::JobRun {
            outcome: dbine_driver::JobOutcome::Running,
            steps: vec![dbine_driver::JobStepRun {
                name: "1".into(),
                outcome: dbine_driver::JobOutcome::Succeeded,
                ..Default::default()
            }],
            ..Default::default()
        }];
        let body = rmp_serde::to_vec_named(&Reply::JobRuns(runs.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::JobRuns(back) => assert_eq!(back, runs),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn database_properties_round_trip() {
        let p = dbine_driver::DatabaseProperties {
            fields: vec![dbine_driver::Field::new(
                "recovery",
                "Modelo de recuperación",
                dbine_driver::FieldKind::Text,
            )
            .group("Opciones")],
            values: [("recovery".to_string(), "FULL".to_string())].into(),
            info: vec![dbine_driver::PropertyInfo {
                group: String::new(),
                label: "Tamaño".into(),
                value: "16 MB".into(),
            }],
            choices: Vec::new(),
            warnings: [(
                "recovery".to_string(),
                "rompe la cadena de backups".to_string(),
            )]
            .into(),
        };
        let body = rmp_serde::to_vec_named(&Reply::DatabaseProperties(p)).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::DatabaseProperties(back) => {
                assert_eq!(back.fields[0].group, "Opciones");
                assert_eq!(back.values["recovery"], "FULL");
                assert_eq!(back.warnings.len(), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn value_search_reply_round_trips() {
        use dbine_driver::{
            KeyPart, ValueHit, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
        };
        let report = Some(ValueSearchReport {
            hits: vec![ValueHit {
                table: None,
                column: "name".into(),
                kind: ValueKind::Text,
                value: "Ana".into(),
                whole: true,
                key: vec![KeyPart {
                    column: "id".into(),
                    value: json!(7),
                }],
            }],
            truncated: true,
            timed_out: false,
            scanned: 3,
        });
        for r in [report, None] {
            let body = rmp_serde::to_vec_named(&Reply::ValueSearch(r.clone())).unwrap();
            match rmp_serde::from_slice::<Reply>(&body).unwrap() {
                Reply::ValueSearch(back) => assert_eq!(back, r),
                other => panic!("{other:?}"),
            }
        }
        // The whole search crosses as it is.
        let search = ValueSearch {
            table: Some(ObjectRef {
                kind: "table".into(),
                schema: Some("ventas".into()),
                name: "clientes".into(),
            }),
            columns: vec![dbine_driver::ValueColumn {
                name: "doc.city".into(),
                data_type: "jsonb".into(),
                kind: ValueKind::Json,
            }],
            key_columns: vec!["id".into()],
            value: "50%_off!'\"\\;--".into(),
            mode: ValueMatch::StartsWith,
            case_sensitive: true,
            limit: 7,
            key_pattern: "user:*".into(),
            time_limit_ms: 30_000,
        };
        let body = rmp_serde::to_vec_named(&ToHost::Call {
            id: 1,
            call: Call::SearchValues {
                session: 2,
                search: search.clone(),
            },
        })
        .unwrap();
        match rmp_serde::from_slice::<ToHost>(&body).unwrap() {
            ToHost::Call {
                call:
                    Call::SearchValues {
                        session: 2,
                        search: back,
                    },
                ..
            } => assert_eq!(back, search),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_index_usage_report_round_trips() {
        let report = Some(dbine_driver::IndexUsageReport {
            since: Some("2026-01-02 03:04:05".into()),
            stats_available: true,
            seek_scan_split: true,
            writes_counted: false,
            note: None,
            indexes: vec![dbine_driver::IndexUsage {
                name: "ix".into(),
                kind: "NONCLUSTERED".into(),
                key_columns: vec!["a".into(), "b DESC".into()],
                size_kb: Some(16),
                seeks: 4,
                last_read: Some("2026-01-02 04:00:00".into()),
                ..Default::default()
            }],
            foreign_keys: vec![dbine_driver::ForeignKeyDef {
                columns: vec!["p".into()],
                ref_table: "p".into(),
                ref_columns: vec!["id".into()],
                ..Default::default()
            }],
        });
        let body = rmp_serde::to_vec_named(&Reply::IndexUsage(report.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::IndexUsage(back) => assert_eq!(back, report),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_cell_value_round_trips() {
        let request = dbine_driver::cell::hostile_request();
        let body = rmp_serde::to_vec_named(&ToHost::Call {
            id: 9,
            call: Call::CellValue {
                session: 3,
                request: request.clone(),
            },
        })
        .unwrap();
        match rmp_serde::from_slice::<ToHost>(&body).unwrap() {
            ToHost::Call {
                id: 9,
                call:
                    Call::CellValue {
                        session,
                        request: back,
                    },
            } => {
                assert_eq!(session, 3);
                // Key order, the null key value and the limit come back as sent.
                assert_eq!(back, request);
            }
            other => panic!("{other:?}"),
        }
        let v = dbine_driver::CellValue {
            value: json!("0x00FF…"),
            found: true,
            truncated: true,
        };
        let body = rmp_serde::to_vec_named(&Reply::CellValue(v.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::CellValue(back) => assert_eq!(back, v),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_object_page_and_its_query_round_trip() {
        let query = dbine_driver::ObjectQuery {
            schema: Some("dbo".into()),
            kind: Some("view".into()),
            not_kinds: vec!["table".into()],
            pattern: Some("ord".into()),
            after: Some("1000".into()),
            limit: 50,
            ..Default::default()
        };
        let call = Call::ListObjectsPage {
            session: 4,
            query: query.clone(),
        };
        match rmp_serde::from_slice::<Call>(&rmp_serde::to_vec_named(&call).unwrap()).unwrap() {
            Call::ListObjectsPage { session, query: q } => {
                assert_eq!(session, 4);
                assert_eq!(q, query);
            }
            other => panic!("{other:?}"),
        }
        let page = dbine_driver::ObjectPage {
            objects: vec![DbObject {
                kind: "view".into(),
                schema: Some("dbo".into()),
                name: "orders_v".into(),
                parent: None,
            }],
            next: Some("1050".into()),
        };
        let body = rmp_serde::to_vec_named(&Reply::ObjectPage(page.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::ObjectPage(back) => assert_eq!(back, page),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_schema_list_round_trips() {
        let list = Some(vec![
            dbine_driver::SchemaInfo {
                name: "ventas".into(),
                system: false,
            },
            dbine_driver::SchemaInfo {
                name: "sys".into(),
                system: true,
            },
        ]);
        let body = rmp_serde::to_vec_named(&Reply::Schemas(list.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::Schemas(back) => assert_eq!(back, list),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn frames_round_trip_with_json_cells() {
        let mut buf = Vec::new();
        let msg = FromHost::SinkRow {
            id: 7,
            index: 1,
            row: vec![json!(1), json!("a"), json!(null), json!({"k": [1.5, true]})],
        };
        write_frame(&mut buf, &msg).unwrap();
        write_frame(
            &mut buf,
            &FromHost::Reply {
                id: 7,
                result: Err(WireError::from(&Error::Cancelled)),
            },
        )
        .unwrap();
        let mut r = buf.as_slice();
        match read_frame::<FromHost>(&mut r).unwrap().unwrap() {
            FromHost::SinkRow { id, index, row } => {
                assert_eq!((id, index), (7, 1));
                assert_eq!(row[3], json!({"k": [1.5, true]}));
            }
            other => panic!("{other:?}"),
        }
        match read_frame::<FromHost>(&mut r).unwrap().unwrap() {
            FromHost::Reply { result: Err(w), .. } => {
                assert!(matches!(Error::from(w), Error::Cancelled))
            }
            other => panic!("{other:?}"),
        }
        assert!(read_frame::<FromHost>(&mut r).unwrap().is_none());
    }

    #[test]
    fn errors_keep_their_kind() {
        for e in [
            Error::Connect("c".into()),
            Error::Unsupported("u".into()),
            Error::Query("q".into()),
            Error::State("s".into()),
        ] {
            let back = Error::from(WireError::from(&e));
            assert_eq!(std::mem::discriminant(&back), std::mem::discriminant(&e));
            assert_eq!(back.to_string(), e.to_string());
        }
        let io = Error::Io(io::Error::other("x"));
        assert_eq!(
            Error::from(WireError::from(&io)).to_string(),
            io.to_string()
        );
    }

    #[test]
    fn connect_failures_cross_with_their_kind_and_stay_compatible() {
        use dbine_driver::{ConnectFailure, ConnectFailureKind};
        let mut f = ConnectFailure::from_message(
            "Client with IP address '203.0.113.7' is not allowed to access the server.",
        );
        f.code = Some("40615".into());
        let e = Error::connect_failed(f.clone());
        let body = rmp_serde::to_vec_named(&WireError::from(&e)).unwrap();
        let back = Error::from(rmp_serde::from_slice::<WireError>(&body).unwrap());
        let Error::ConnectFailed(got) = back else {
            panic!("unexpected round-trip result")
        };
        assert_eq!(*got, f);
        assert_eq!(got.kind, ConnectFailureKind::Firewall);
        // A changed certificate carries the one presented, as data.
        let mut pin = ConnectFailure::new(ConnectFailureKind::TlsPinChanged, "cambió");
        pin.presented_pin = Some("cd".repeat(32));
        let pin_body =
            rmp_serde::to_vec_named(&WireError::from(&Error::connect_failed(pin.clone()))).unwrap();
        let back = Error::from(rmp_serde::from_slice::<WireError>(&pin_body).unwrap());
        assert_eq!(back.connect_failure().as_ref(), Some(&pin));
        // An app built before the classification reads a plain connect error.
        #[derive(Deserialize)]
        struct OldWire {
            kind: String,
            message: String,
            #[serde(default)]
            #[allow(dead_code)]
            detail: Option<dbine_driver::ScriptError>,
        }
        let old: OldWire = rmp_serde::from_slice(&body).unwrap();
        assert_eq!(old.kind, "connect");
        assert_eq!(old.message, f.message);
        // A host built before it answers the old shape: text only, which
        // reads as a plain connect error (kind unknown in the app).
        #[derive(Serialize)]
        struct OldHost {
            kind: String,
            message: String,
            detail: Option<dbine_driver::ScriptError>,
        }
        let body = rmp_serde::to_vec_named(&OldHost {
            kind: "connect".into(),
            message: "se cayó".into(),
            detail: None,
        })
        .unwrap();
        let back = Error::from(rmp_serde::from_slice::<WireError>(&body).unwrap());
        assert!(
            matches!(&back, Error::Connect(m) if m == "se cayó"),
            "{back:?}"
        );
        assert_eq!(
            back.connect_failure().unwrap().kind,
            ConnectFailureKind::Unknown
        );
        // A plain connect error still leaves the field out: same bytes as before.
        let plain = rmp_serde::to_vec_named(&WireError::from(&Error::Connect("x".into()))).unwrap();
        let old = rmp_serde::to_vec_named(&OldHost {
            kind: "connect".into(),
            message: "x".into(),
            detail: None,
        })
        .unwrap();
        assert_eq!(plain, old);
    }

    #[test]
    fn statement_errors_cross_with_their_details() {
        let e = Error::from(
            dbine_driver::ScriptError::new("Invalid object name 't'.")
                .with_code("208")
                .at_line(3),
        );
        let body = rmp_serde::to_vec_named(&WireError::from(&e)).unwrap();
        let back = Error::from(rmp_serde::from_slice::<WireError>(&body).unwrap());
        let Error::Statement(d) = back else {
            panic!("{back:?}")
        };
        assert_eq!((d.code.as_deref(), d.line), (Some("208"), Some(3)));
        // An app built before the details reads a plain query error.
        #[derive(Deserialize)]
        struct OldWire {
            kind: String,
            message: String,
        }
        let old: OldWire = rmp_serde::from_slice(&body).unwrap();
        assert_eq!(
            (old.kind.as_str(), old.message.as_str()),
            ("query", "Invalid object name 't'.")
        );
        // A host built before them sends no detail.
        #[derive(Serialize)]
        struct OldHost {
            kind: String,
            message: String,
        }
        let body = rmp_serde::to_vec_named(&OldHost {
            kind: "query".into(),
            message: "x".into(),
        })
        .unwrap();
        assert!(matches!(
            Error::from(rmp_serde::from_slice::<WireError>(&body).unwrap()),
            Error::Query(_)
        ));
    }

    #[test]
    fn run_replies_of_older_hosts_still_read() {
        #[derive(Serialize)]
        struct OldOutcome {
            results: Vec<Value>,
            messages: Vec<String>,
            error: Option<String>,
            elapsed_ms: u64,
        }
        let old = OldOutcome {
            results: vec![],
            messages: vec!["PRINT".into()],
            error: None,
            elapsed_ms: 1,
        };
        let body = rmp_serde::to_vec_named(&Reply::Run(QueryOutcome::default(), None)).unwrap();
        assert!(rmp_serde::from_slice::<Reply>(&body).is_ok());
        let o: QueryOutcome =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&old).unwrap()).unwrap();
        assert_eq!(o.messages, vec!["PRINT"]);
        assert!(o.log.is_empty() && o.errors.is_empty());
    }

    #[test]
    fn lookup_rows_round_trip() {
        let rows = vec![
            dbine_driver::LookupRow {
                key: vec![json!(1), json!("sur")],
                label: Some("Sur 1".into()),
            },
            dbine_driver::LookupRow {
                key: vec![json!(2), json!("norte")],
                label: None,
            },
        ];
        let body = rmp_serde::to_vec_named(&Reply::LookupRows(rows.clone())).unwrap();
        match rmp_serde::from_slice::<Reply>(&body).unwrap() {
            Reply::LookupRows(back) => assert_eq!(back, rows),
            o => panic!("{o:?}"),
        }
        // An app's call with only the required fields still reads (defaults).
        let call = rmp_serde::to_vec_named(&json!({"LookupRows": {"session": 3,
            "table": {"kind": "table", "schema": null, "name": "paises"},
            "key_columns": ["id"], "limit": 50}}))
        .unwrap();
        assert!(matches!(
            rmp_serde::from_slice::<Call>(&call).unwrap(),
            Call::LookupRows { label_column: None, ref search, .. } if search.is_empty()
        ));
    }

    #[test]
    fn enum_values_cross_older_peers() {
        #[derive(Serialize, Deserialize)]
        struct OldColumnDef {
            name: String,
            data_type: String,
            nullable: bool,
            default_value: Option<String>,
            auto_increment: bool,
            comment: Option<String>,
            options: std::collections::BTreeMap<String, String>,
        }
        let new = dbine_driver::ColumnDef {
            name: "estado".into(),
            data_type: "enum('a','b')".into(),
            enum_values: Some(vec!["a".into(), "b".into()]),
            ..Default::default()
        };
        // An app older than enum_values reads a new host's column (Reply::Schema carries these).
        let old: OldColumnDef =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&new).unwrap()).unwrap();
        assert_eq!(old.data_type, "enum('a','b')");
        // A host older than it: no values.
        let back: dbine_driver::ColumnDef =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&old).unwrap()).unwrap();
        assert_eq!(back.enum_values, None);
        // Nothing extra on the wire for a column without values.
        let plain = rmp_serde::to_vec_named(&dbine_driver::ColumnDef {
            name: "x".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(!String::from_utf8_lossy(&plain).contains("enum_values"));
    }
}
