//! "Comparar configuración" (docs/config-compare.md) on every engine this
//! crate speaks to:
//!
//! - **Server** (SQL Server, Managed Instance, Azure SQL Edge): every row of
//!   `sys.configurations` (`sp_configure`'s options) with its unit (from its
//!   name: `(MB)`, `(KB)`, `(s)`…), `is_dynamic` (0: a restart),
//!   `is_advanced` and `value` ≠ `value_in_use` (configured, not in effect
//!   yet); the global trace flags (`DBCC TRACESTATUS(-1)`) as extensions;
//!   and what `SERVERPROPERTY` reports (version, edition, collation, the
//!   features installed, the default paths), compared only.
//! - **Database**: `sys.database_scoped_configurations` (with the values
//!   for secondaries apart), the options of `sys.databases` that `ALTER
//!   DATABASE … SET` changes, the Query Store's options and, on Azure SQL
//!   Database, its edition, service objective and maximum size.
//! - Azure SQL Database, SQL database in Fabric, Fabric's warehouse and
//!   Synapse have no server configuration (`sp_configure`, trace flags):
//!   their notes say so.
//! - **Babelfish**: PostgreSQL's `pg_settings` and `pg_extension`, read
//!   through the T-SQL endpoint. Its T-SQL databases share one PostgreSQL
//!   database, so they have no settings of their own.
//! - **Script:** `sp_configure` + `RECONFIGURE` (`show advanced options` on
//!   first when an advanced option changes), `DBCC TRACEON/TRACEOFF (n, -1)`,
//!   `ALTER DATABASE SCOPED CONFIGURATION [FOR SECONDARY] SET`, `ALTER
//!   DATABASE … SET`, `SET QUERY_STORE (…)` and `MODIFY (EDITION …)`. On
//!   Babelfish, `sp_babelfish_configure … 'server'` for its own options; the
//!   rest are PostgreSQL's, set from PostgreSQL's port: the warnings carry
//!   their `ALTER SYSTEM`.
//!
//! Every value read here is reported, never a secret, except Babelfish's
//! PostgreSQL settings that can hold a password (archive and restore
//! commands, `primary_conninfo`…), which are sealed.

use crate::variant::Variant;
use crate::{text, SqlServerSession};
use dbine_driver::settings::{
    quote, Extension, ServerSettings, Setting, SettingChange, SettingsChanges, EXTENSION_INSTALL,
    EXTENSION_REMOVE, EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{qualified_name, Quote};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::Value;
use tiberius::Row;

/// `Extension::kind` of a global trace flag.
pub(crate) const TRACE_FLAG: &str = "trace flag";

/// Which configuration the server has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    /// SQL Server on a machine, Managed Instance, Azure SQL Edge:
    /// `sp_configure` and trace flags.
    Server,
    /// Azure SQL Database, SQL database in Fabric: the database's only.
    AzureDb,
    /// Fabric Data Warehouse, Synapse's pools: the database's only.
    Warehouse,
}

/// `EngineEdition`: 5 Azure SQL Database, 12 SQL database in Fabric, 6
/// Synapse dedicated pool, 11 Synapse serverless / Fabric warehouse, 8
/// Managed Instance, 9 Azure SQL Edge, 1–4 SQL Server.
fn flavor(v: Variant, engine_edition: i64) -> Flavor {
    match engine_edition {
        _ if v == Variant::Fabric => Flavor::Warehouse,
        5 | 12 => Flavor::AzureDb,
        6 | 11 => Flavor::Warehouse,
        _ => Flavor::Server,
    }
}

/// The edition as the user knows it: the Azure ones report `SQL Azure`.
fn edition(v: Variant, engine_edition: i64, reported: Option<String>) -> Option<String> {
    Some(
        match engine_edition {
            5 => "Azure SQL Database",
            8 => "Azure SQL Managed Instance",
            12 => "SQL database in Fabric",
            6 => "Azure Synapse Analytics (dedicated SQL pool)",
            _ if v == Variant::Fabric => "Fabric Data Warehouse",
            11 => "Azure Synapse Analytics (serverless SQL pool)",
            _ => return reported,
        }
        .into(),
    )
}

const INFO: &str = "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)),
       CAST(SERVERPROPERTY('Edition') AS nvarchar(128)),
       CAST(SERVERPROPERTY('EngineEdition') AS int),
       CAST(SERVERPROPERTY('Babelfish') AS int),
       CAST(SERVERPROPERTY('BabelfishVersion') AS nvarchar(128)),
       CAST(DB_NAME() AS nvarchar(128))";

const CONFIGURATIONS: &str = "SELECT CAST(name AS nvarchar(128)), CAST(value AS bigint),
       CAST(value_in_use AS bigint), CAST(minimum AS bigint), CAST(maximum AS bigint),
       CAST(description AS nvarchar(512)), CAST(is_dynamic AS int), CAST(is_advanced AS int)
  FROM sys.configurations ORDER BY name";

const TRACE_STATUS: &str = "DBCC TRACESTATUS(-1) WITH NO_INFOMSGS";

/// A number from a column of any integer type (or a bit).
fn num(r: &Row, i: usize) -> Option<i64> {
    if let Ok(Some(v)) = r.try_get::<i64, _>(i) {
        return Some(v);
    }
    if let Ok(Some(v)) = r.try_get::<i32, _>(i) {
        return Some(v.into());
    }
    if let Ok(Some(v)) = r.try_get::<i16, _>(i) {
        return Some(v.into());
    }
    if let Ok(Some(v)) = r.try_get::<u8, _>(i) {
        return Some(v.into());
    }
    if let Ok(Some(v)) = r.try_get::<bool, _>(i) {
        return Some(v.into());
    }
    None
}

/// A row as (column, value), for the views whose columns change from
/// release to release (`SELECT *`).
fn columns(r: Row) -> Vec<(String, Value)> {
    let names: Vec<String> = r.columns().iter().map(|c| c.name().to_string()).collect();
    names
        .into_iter()
        .zip(r.into_iter().map(crate::cell))
        .collect()
}

fn column<'a>(row: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    row.iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
        .filter(|v| !v.is_null())
}

/// A read the server refused (a view this login can't see, one the edition
/// lacks) becomes the note `what: <the server's message>`; a lost
/// connection stays an error.
fn quiet<T>(out: &mut ServerSettings, what: &str, r: Result<T>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Error::Query(e)) => {
            out.notes.push(format!("{what}: {e}"));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

// ------------------------------------------------------------ sp_configure

/// The documented defaults of `sp_configure`'s options that are the same on
/// every release that has them (the ones that changed between releases, like
/// `ADR cleaner retry timeout (min)`, aren't here).
const CONFIG_DEFAULTS: &[(&str, i64)] = &[
    ("access check cache bucket count", 0),
    ("access check cache quota", 0),
    ("Ad Hoc Distributed Queries", 0),
    ("ADR cleaner lock timeout (s)", 5),
    ("ADR Cleaner Thread Count", 1),
    ("ADR Preallocation Factor", 4),
    ("affinity I/O mask", 0),
    ("affinity mask", 0),
    ("affinity64 I/O mask", 0),
    ("affinity64 mask", 0),
    ("Agent XPs", 0),
    ("allow filesystem enumeration", 1),
    ("allow polybase export", 0),
    ("allow server scoped db credentials", 0),
    ("allow updates", 0),
    ("automatic soft-NUMA disabled", 0),
    ("availability group commit time (ms)", 0),
    ("backup checksum default", 0),
    ("backup compression algorithm", 0),
    ("backup compression default", 0),
    ("blocked process threshold (s)", 0),
    ("c2 audit mode", 0),
    ("clr enabled", 0),
    ("clr strict security", 1),
    ("column encryption enclave type", 0),
    ("common criteria compliance enabled", 0),
    ("contained database authentication", 0),
    ("cost threshold for parallelism", 5),
    ("cross db ownership chaining", 0),
    ("cursor threshold", -1),
    ("Data processed daily limit in TB", 2_147_483_647),
    ("Data processed monthly limit in TB", 2_147_483_647),
    ("Data processed weekly limit in TB", 2_147_483_647),
    ("Database Mail XPs", 0),
    ("default full-text language", 1033),
    ("default language", 0),
    ("default trace enabled", 1),
    ("disallow results from triggers", 0),
    ("EKM provider enabled", 0),
    ("external AI runtimes enabled", 0),
    ("external rest endpoint enabled", 0),
    ("external scripts enabled", 0),
    ("external xtp dll gen util enabled", 0),
    ("filestream access level", 0),
    ("fill factor (%)", 0),
    ("ft crawl bandwidth (max)", 100),
    ("ft crawl bandwidth (min)", 0),
    ("ft notify bandwidth (max)", 100),
    ("ft notify bandwidth (min)", 0),
    ("hadoop connectivity", 0),
    ("hardware offload config", 0),
    ("hardware offload enabled", 0),
    ("hardware offload mode", 0),
    ("in-doubt xact resolution", 0),
    ("index create memory (KB)", 0),
    ("lightweight pooling", 0),
    ("locks", 0),
    ("max degree of parallelism", 0),
    ("max full-text crawl range", 4),
    ("max lock manager cache memory (%)", 20),
    ("max RPC request params (KB)", 0),
    ("max server memory (MB)", 2_147_483_647),
    ("max server tiered memory (MB)", 2_147_483_647),
    ("max text repl size (B)", 65536),
    ("max UCS send boxcars", 256),
    ("max worker threads", 0),
    ("media retention", 0),
    ("min memory per query (KB)", 1024),
    ("min server memory (MB)", 0),
    ("nested triggers", 1),
    ("network packet size (B)", 4096),
    ("Ole Automation Procedures", 0),
    ("open objects", 0),
    ("openrowset auto_create_statistics", 1),
    ("optimize for ad hoc workloads", 0),
    ("PH timeout (s)", 60),
    ("polybase enabled", 0),
    ("polybase network encryption", 1),
    ("precompute rank", 0),
    ("priority boost", 0),
    ("query governor cost limit", 0),
    ("query wait (s)", -1),
    ("recovery interval (min)", 0),
    ("remote access", 1),
    ("remote admin connections", 0),
    ("remote data archive", 0),
    ("remote login timeout (s)", 10),
    ("remote proc trans", 0),
    ("remote query timeout (s)", 600),
    ("Replication XPs", 0),
    ("scan for startup procs", 0),
    ("server trigger recursion", 1),
    ("set working set size", 0),
    ("show advanced options", 0),
    ("SLOG memory quota (%)", 75),
    ("SMO and DMO XPs", 1),
    ("suppress recovery model errors", 0),
    ("tempdb metadata memory-optimized", 0),
    ("tiered memory enabled", 0),
    ("transform noise words", 0),
    ("two digit year cutoff", 2049),
    ("user connections", 0),
    ("user options", 0),
    ("xp_cmdshell", 0),
];

/// The options `sp_configure` changes without `show advanced options`
/// (`is_advanced` 0); any other one needs it on.
const BASIC: &[&str] = &[
    "allow polybase export",
    "allow updates",
    "backup checksum default",
    "backup compression algorithm",
    "backup compression default",
    "clr enabled",
    "column encryption enclave type",
    "contained database authentication",
    "cross db ownership chaining",
    "Data processed daily limit in TB",
    "Data processed monthly limit in TB",
    "Data processed weekly limit in TB",
    "default language",
    "external scripts enabled",
    "external xtp dll gen util enabled",
    "filestream access level",
    "hadoop connectivity",
    "max text repl size (B)",
    "nested triggers",
    "polybase enabled",
    "polybase network encryption",
    "remote access",
    "remote admin connections",
    "remote data archive",
    "remote login timeout (s)",
    "remote proc trans",
    "remote query timeout (s)",
    "server trigger recursion",
    "show advanced options",
    "user options",
];

/// Internal markers `sp_configure` lists but nobody sets.
const CONFIG_FIXED: &[&str] = &[
    "version high part of SQL Server",
    "version low part of SQL Server",
];

/// Options whose value in use the engine adjusts on its own (0 MB
/// configured runs as 16): never waiting for anything.
const CONFIG_ADJUSTED: &[&str] = &["min server memory (MB)"];

const SHOW_ADVANCED: &str = "show advanced options";

fn listed(list: &[&str], name: &str) -> bool {
    list.iter().any(|n| n.eq_ignore_ascii_case(name.trim()))
}

fn config_default(name: &str) -> Option<i64> {
    CONFIG_DEFAULTS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name.trim()))
        .map(|(_, d)| *d)
}

/// The unit an option's name ends with: `max server memory (MB)`,
/// `blocked process threshold (s)`, `fill factor (%)`, `… limit in TB`.
fn config_unit(name: &str) -> Option<String> {
    if name.ends_with(" in TB") {
        return Some("TB".into());
    }
    let unit = name.strip_suffix(')')?.rsplit_once('(')?.1;
    matches!(unit, "B" | "KB" | "MB" | "ms" | "s" | "min" | "%").then(|| unit.to_string())
}

async fn configurations(s: &mut SqlServerSession, out: &mut ServerSettings) -> Result<()> {
    let Some(rows) = quiet(
        out,
        "No se pudo leer sys.configurations",
        s.rows(CONFIGURATIONS, &[]).await,
    )?
    else {
        return Ok(());
    };
    for r in rows {
        let Some(name) = text(&r, 0) else { continue };
        let (configured, in_use) = (num(&r, 1), num(&r, 2));
        let advanced = num(&r, 7) == Some(1);
        out.settings.push(Setting {
            category: Some(
                if advanced {
                    "sp_configure (advanced)"
                } else {
                    "sp_configure"
                }
                .into(),
            ),
            unit: config_unit(&name),
            kind: Some(
                if num(&r, 3) == Some(0) && num(&r, 4) == Some(1) {
                    "bool"
                } else {
                    "integer"
                }
                .into(),
            ),
            default: config_default(&name).map(|d| d.to_string()),
            description: text(&r, 5),
            restart: Some(num(&r, 6) == Some(0)),
            // Configured but not in effect: a RECONFIGURE (or, for the
            // static ones, a restart) applies it.
            pending_restart: configured != in_use && !listed(CONFIG_ADJUSTED, &name),
            read_only: listed(CONFIG_FIXED, &name),
            ..Setting::server(name, in_use.map(|v| v.to_string()))
        });
    }
    Ok(())
}

async fn trace_flags(s: &mut SqlServerSession, out: &mut ServerSettings) -> Result<()> {
    let what = "No se pudieron leer las marcas de traza (DBCC TRACESTATUS)";
    let Some(rows) = quiet(out, what, s.rows(TRACE_STATUS, &[]).await)? else {
        return Ok(());
    };
    // TraceFlag, Status, Global, Session: the global ones that are on.
    for r in rows {
        if num(&r, 1) != Some(1) || num(&r, 2) != Some(1) {
            continue;
        }
        let Some(flag) = num(&r, 0) else { continue };
        out.extensions.push(Extension {
            scope: SCOPE_SERVER.into(),
            name: flag.to_string(),
            version: None,
            kind: TRACE_FLAG.into(),
            status: Some("ON".into()),
        });
    }
    Ok(())
}

// --------------------------------------------------------- SERVERPROPERTY

/// What `SERVERPROPERTY` reports that tells two servers apart: compared,
/// never scripted (setup, SQL Server Configuration Manager or a rebuild of
/// `master` change them). Name, kind, whether it names this host.
const PROPERTIES: &[(&str, &str, bool)] = &[
    ("ProductVersion", "string", false),
    ("ProductLevel", "string", false),
    ("ProductUpdateLevel", "string", false),
    ("ProductUpdateReference", "string", false),
    ("Edition", "string", false),
    ("EngineEdition", "integer", false),
    ("Collation", "string", false),
    ("SqlCharSetName", "string", false),
    ("SqlSortOrderName", "string", false),
    ("LCID", "integer", false),
    ("IsClustered", "bool", false),
    ("IsHadrEnabled", "bool", false),
    ("IsFullTextInstalled", "bool", false),
    ("IsIntegratedSecurityOnly", "bool", false),
    ("IsPolyBaseInstalled", "bool", false),
    ("IsXTPSupported", "bool", false),
    ("IsAdvancedAnalyticsInstalled", "bool", false),
    ("IsExternalGovernanceEnabled", "bool", false),
    ("IsExternalAuthenticationOnly", "bool", false),
    ("FilestreamConfiguredLevel", "integer", false),
    ("FilestreamEffectiveLevel", "integer", false),
    ("BuildClrVersion", "string", false),
    ("FilestreamShareName", "string", true),
    ("InstanceDefaultDataPath", "string", true),
    ("InstanceDefaultLogPath", "string", true),
    ("InstanceDefaultBackupPath", "string", true),
    ("ErrorLogFileName", "string", true),
    ("ServerName", "string", true),
    ("MachineName", "string", true),
    ("InstanceName", "string", true),
];

fn properties_sql() -> String {
    let names: Vec<String> = PROPERTIES.iter().map(|p| format!("(N'{}')", p.0)).collect();
    format!(
        "SELECT p, CAST(SERVERPROPERTY(p) AS nvarchar(4000)) FROM (VALUES {}) t(p)",
        names.join(", ")
    )
}

async fn server_properties(s: &mut SqlServerSession, out: &mut ServerSettings) -> Result<()> {
    let what = "No se pudieron leer las propiedades del servidor (SERVERPROPERTY)";
    let Some(rows) = quiet(out, what, s.rows(&properties_sql(), &[]).await)? else {
        return Ok(());
    };
    for r in rows {
        let (Some(name), Some(value)) = (text(&r, 0), text(&r, 1)) else {
            continue;
        };
        let Some((_, kind, host)) = PROPERTIES.iter().find(|p| p.0 == name) else {
            continue;
        };
        out.settings.push(Setting {
            category: Some("SERVERPROPERTY".into()),
            kind: Some((*kind).into()),
            read_only: true,
            host_specific: *host,
            ..Setting::server(name, Some(value))
        });
    }
    Ok(())
}

// ------------------------------------------- database scoped configuration

/// `FOR SECONDARY` settings are listed as `MAXDOP (FOR SECONDARY)`.
const SECONDARY: &str = " (FOR SECONDARY)";

/// The configurations that take a value for secondaries (`PRIMARY`: the
/// primary's): listed even when it's the primary's, so two servers compare.
const WITH_SECONDARY: &[&str] = &[
    "MAXDOP",
    "LEGACY_CARDINALITY_ESTIMATION",
    "PARAMETER_SNIFFING",
    "QUERY_OPTIMIZER_HOTFIXES",
];

/// Documented defaults of the database scoped configurations that are the
/// same on every release that has them (`DOP_FEEDBACK`, off in 2022 and on
/// in 2025, isn't here).
const SCOPED_DEFAULTS: &[(&str, &str)] = &[
    ("ACCELERATED_PLAN_FORCING", "ON"),
    ("ASYNC_STATS_UPDATE_WAIT_AT_LOW_PRIORITY", "OFF"),
    ("BATCH_MODE_ADAPTIVE_JOINS", "ON"),
    ("BATCH_MODE_MEMORY_GRANT_FEEDBACK", "ON"),
    ("BATCH_MODE_ON_ROWSTORE", "ON"),
    ("CE_FEEDBACK", "ON"),
    ("CE_FEEDBACK_FOR_EXPRESSIONS", "ON"),
    ("DEFERRED_COMPILATION_TV", "ON"),
    ("DW_COMPATIBILITY_LEVEL", "0"),
    ("ELEVATE_ONLINE", "OFF"),
    ("ELEVATE_RESUMABLE", "OFF"),
    ("EXEC_QUERY_STATS_FOR_SCALAR_FUNCTIONS", "ON"),
    ("FORCE_SHOWPLAN_RUNTIME_PARAMETER_COLLECTION", "OFF"),
    ("GLOBAL_TEMPORARY_TABLE_AUTO_DROP", "ON"),
    ("IDENTITY_CACHE", "ON"),
    ("INTERLEAVED_EXECUTION_TVF", "ON"),
    ("ISOLATE_SECURITY_POLICY_CARDINALITY", "OFF"),
    ("LAST_QUERY_PLAN_STATS", "OFF"),
    ("LEDGER_DIGEST_STORAGE_ENDPOINT", "OFF"),
    ("LEGACY_CARDINALITY_ESTIMATION", "OFF"),
    ("LIGHTWEIGHT_QUERY_PROFILING", "ON"),
    ("MAXDOP", "0"),
    ("MEMORY_GRANT_FEEDBACK_PERCENTILE_GRANT", "ON"),
    ("MEMORY_GRANT_FEEDBACK_PERSISTENCE", "ON"),
    ("OPTIMIZE_FOR_AD_HOC_WORKLOADS", "OFF"),
    ("OPTIMIZED_PLAN_FORCING", "ON"),
    ("OPTIMIZED_SP_EXECUTESQL", "OFF"),
    ("OPTIONAL_PARAMETER_OPTIMIZATION", "ON"),
    ("PARAMETER_SENSITIVE_PLAN_OPTIMIZATION", "ON"),
    ("PARAMETER_SNIFFING", "ON"),
    ("PAUSED_RESUMABLE_INDEX_ABORT_DURATION_MINUTES", "1440"),
    ("QUERY_OPTIMIZER_HOTFIXES", "OFF"),
    ("READABLE_SECONDARY_TEMPORARY_STATS_AUTO_CREATE", "ON"),
    ("READABLE_SECONDARY_TEMPORARY_STATS_AUTO_UPDATE", "ON"),
    ("ROW_MODE_MEMORY_GRANT_FEEDBACK", "ON"),
    ("TSQL_SCALAR_UDF_INLINING", "ON"),
    ("VERBOSE_TRUNCATION_WARNINGS", "ON"),
    ("XTP_PROCEDURE_EXECUTION_STATISTICS", "OFF"),
    ("XTP_QUERY_EXECUTION_STATISTICS", "OFF"),
];

fn scoped_default(name: &str) -> Option<&'static str> {
    SCOPED_DEFAULTS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, d)| *d)
}

/// A bit as the statement writes it.
fn on_off(v: &str) -> String {
    match v {
        "1" => "ON".into(),
        "0" => "OFF".into(),
        other => other.into(),
    }
}

/// The kind of a scoped configuration from its value's base type.
fn scoped_kind(name: &str, base_type: &str) -> &'static str {
    match base_type {
        "bit" => "bool",
        "int" | "smallint" | "tinyint" | "bigint" => "integer",
        _ if name.starts_with("ELEVATE_") => "enum",
        _ => "string",
    }
}

/// `sql` run in `db`: as it is when the session is there, else through
/// that database's `sp_executesql` (how SQL Server reaches another
/// database's own views).
fn in_db(db: &str, here: bool, sql: &str) -> String {
    if here {
        sql.to_string()
    } else {
        format!(
            "EXEC {}.sys.sp_executesql N'{}'",
            qualified_name(Quote::Bracket, None, db),
            sql.replace('\'', "''")
        )
    }
}

async fn scoped_configurations(
    s: &mut SqlServerSession,
    out: &mut ServerSettings,
    db: &str,
    here: bool,
) -> Result<()> {
    let what = "No se pudieron leer las configuraciones con alcance de base de datos";
    // `is_value_default` came with SQL Server 2019. A failed probe reads
    // without it (the read below says what failed).
    let has_default = match s
        .rows(
            "SELECT CAST(COL_LENGTH('sys.database_scoped_configurations', 'is_value_default') AS int)",
            &[],
        )
        .await
    {
        Ok(r) => r.first().and_then(|r| num(r, 0)).is_some(),
        Err(Error::Query(_)) => false,
        Err(e) => return Err(e),
    };
    let sql = format!(
        "SELECT CAST(name AS nvarchar(128)), CAST(value AS nvarchar(4000)),
                CAST(SQL_VARIANT_PROPERTY(value, 'BaseType') AS nvarchar(128)),
                CAST(value_for_secondary AS nvarchar(4000)), {}
           FROM sys.database_scoped_configurations ORDER BY name",
        if has_default {
            "CAST(is_value_default AS int)"
        } else {
            "CAST(NULL AS int)"
        }
    );
    let Some(rows) = quiet(out, what, s.rows(&in_db(db, here, &sql), &[]).await)? else {
        return Ok(());
    };
    for r in rows {
        let Some(name) = text(&r, 0) else { continue };
        let base = text(&r, 2).unwrap_or_default();
        let kind = scoped_kind(&name, &base);
        let fix = |v: String| if kind == "bool" { on_off(&v) } else { v };
        let value = text(&r, 1).map(fix);
        let default = if num(&r, 4) == Some(1) {
            value.clone()
        } else {
            scoped_default(&name).map(str::to_string)
        };
        let secondary = text(&r, 3).map(fix);
        let setting = Setting {
            category: Some("DATABASE SCOPED CONFIGURATION".into()),
            kind: Some(kind.into()),
            unit: (name == "PAUSED_RESUMABLE_INDEX_ABORT_DURATION_MINUTES").then(|| "min".into()),
            restart: Some(false),
            ..Setting::database(name.clone(), value)
        };
        if secondary.is_some() || listed(WITH_SECONDARY, &name) {
            out.settings.push(Setting {
                name: format!("{name}{SECONDARY}"),
                value: Some(secondary.unwrap_or_else(|| "PRIMARY".into())),
                default: Some("PRIMARY".into()),
                // `PRIMARY` is a word among numbers (MAXDOP).
                kind: Some("string".into()),
                ..setting.clone()
            });
        }
        out.settings.push(Setting { default, ..setting });
    }
    Ok(())
}

// --------------------------------------------------------- database options

/// How `ALTER DATABASE … SET` takes an option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Set {
    /// `SET KW ON|OFF`.
    Switch,
    /// `SET KW = ON|OFF`.
    SwitchEq,
    /// `SET KW WORD`.
    Word,
    /// `SET KW = WORD` (or a number).
    WordEq,
    /// `SET KW = [name]` (a language).
    Name,
    /// `SET TARGET_RECOVERY_TIME = n SECONDS`.
    Seconds,
    /// `ALTER DATABASE [db] COLLATE name`.
    Collate,
    /// `SET READ_COMMITTED_SNAPSHOT ON|OFF WITH ROLLBACK IMMEDIATE`.
    Exclusive,
    /// `SET ENABLE_BROKER` / `SET DISABLE_BROKER`, WITH ROLLBACK IMMEDIATE.
    Broker,
    /// `SET AUTO_CREATE_STATISTICS ON (INCREMENTAL = ON|OFF)`.
    Incremental,
    /// `EXEC [db].sys.sp_cdc_enable_db` / `sp_cdc_disable_db`.
    Cdc,
    /// Fixed when the database is created: compared only.
    Fixed,
}

/// An option of `sys.databases`: its column, its name in `ALTER DATABASE …
/// SET`, kind, how it's set, and the words a bit column reads as.
struct DbOption {
    column: &'static str,
    name: &'static str,
    kind: &'static str,
    set: Set,
    /// (true, false) for a bit column.
    words: (&'static str, &'static str),
}

const fn opt(column: &'static str, name: &'static str, kind: &'static str, set: Set) -> DbOption {
    DbOption {
        column,
        name,
        kind,
        set,
        words: ("ON", "OFF"),
    }
}

/// The options `ALTER DATABASE … SET` changes. A column the release lacks,
/// or a null one (the contained-database options of a database that isn't
/// contained), isn't listed.
const DB_OPTIONS: &[DbOption] = &[
    opt(
        "compatibility_level",
        "COMPATIBILITY_LEVEL",
        "integer",
        Set::WordEq,
    ),
    opt("collation_name", "COLLATE", "string", Set::Collate),
    opt("recovery_model_desc", "RECOVERY", "enum", Set::Word),
    opt("page_verify_option_desc", "PAGE_VERIFY", "enum", Set::Word),
    opt(
        "snapshot_isolation_state_desc",
        "ALLOW_SNAPSHOT_ISOLATION",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_read_committed_snapshot_on",
        "READ_COMMITTED_SNAPSHOT",
        "bool",
        Set::Exclusive,
    ),
    opt("is_auto_close_on", "AUTO_CLOSE", "bool", Set::Switch),
    opt("is_auto_shrink_on", "AUTO_SHRINK", "bool", Set::Switch),
    opt(
        "is_auto_create_stats_on",
        "AUTO_CREATE_STATISTICS",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_auto_create_stats_incremental_on",
        "AUTO_CREATE_STATISTICS_INCREMENTAL",
        "bool",
        Set::Incremental,
    ),
    opt(
        "is_auto_update_stats_on",
        "AUTO_UPDATE_STATISTICS",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_auto_update_stats_async_on",
        "AUTO_UPDATE_STATISTICS_ASYNC",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_ansi_null_default_on",
        "ANSI_NULL_DEFAULT",
        "bool",
        Set::Switch,
    ),
    opt("is_ansi_nulls_on", "ANSI_NULLS", "bool", Set::Switch),
    opt("is_ansi_padding_on", "ANSI_PADDING", "bool", Set::Switch),
    opt("is_ansi_warnings_on", "ANSI_WARNINGS", "bool", Set::Switch),
    opt("is_arithabort_on", "ARITHABORT", "bool", Set::Switch),
    opt(
        "is_concat_null_yields_null_on",
        "CONCAT_NULL_YIELDS_NULL",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_numeric_roundabort_on",
        "NUMERIC_ROUNDABORT",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_quoted_identifier_on",
        "QUOTED_IDENTIFIER",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_recursive_triggers_on",
        "RECURSIVE_TRIGGERS",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_cursor_close_on_commit_on",
        "CURSOR_CLOSE_ON_COMMIT",
        "bool",
        Set::Switch,
    ),
    DbOption {
        words: ("LOCAL", "GLOBAL"),
        ..opt(
            "is_local_cursor_default",
            "CURSOR_DEFAULT",
            "enum",
            Set::Word,
        )
    },
    opt("is_trustworthy_on", "TRUSTWORTHY", "bool", Set::Switch),
    opt("is_db_chaining_on", "DB_CHAINING", "bool", Set::Switch),
    DbOption {
        words: ("FORCED", "SIMPLE"),
        ..opt(
            "is_parameterization_forced",
            "PARAMETERIZATION",
            "enum",
            Set::Word,
        )
    },
    opt(
        "is_date_correlation_on",
        "DATE_CORRELATION_OPTIMIZATION",
        "bool",
        Set::Switch,
    ),
    opt("is_broker_enabled", "ENABLE_BROKER", "bool", Set::Broker),
    opt(
        "is_honor_broker_priority_on",
        "HONOR_BROKER_PRIORITY",
        "bool",
        Set::Switch,
    ),
    opt(
        "target_recovery_time_in_seconds",
        "TARGET_RECOVERY_TIME",
        "integer",
        Set::Seconds,
    ),
    opt(
        "delayed_durability_desc",
        "DELAYED_DURABILITY",
        "enum",
        Set::WordEq,
    ),
    opt(
        "is_memory_optimized_elevate_to_snapshot_on",
        "MEMORY_OPTIMIZED_ELEVATE_TO_SNAPSHOT",
        "bool",
        Set::SwitchEq,
    ),
    opt("is_query_store_on", "QUERY_STORE", "bool", Set::SwitchEq),
    opt(
        "is_accelerated_database_recovery_on",
        "ACCELERATED_DATABASE_RECOVERY",
        "bool",
        Set::SwitchEq,
    ),
    opt(
        "is_optimized_locking_on",
        "OPTIMIZED_LOCKING",
        "bool",
        Set::SwitchEq,
    ),
    opt("containment_desc", "CONTAINMENT", "enum", Set::WordEq),
    opt(
        "default_language_name",
        "DEFAULT_LANGUAGE",
        "string",
        Set::Name,
    ),
    opt(
        "default_fulltext_language_name",
        "DEFAULT_FULLTEXT_LANGUAGE",
        "string",
        Set::Name,
    ),
    opt(
        "two_digit_year_cutoff",
        "TWO_DIGIT_YEAR_CUTOFF",
        "integer",
        Set::WordEq,
    ),
    opt(
        "is_nested_triggers_on",
        "NESTED_TRIGGERS",
        "bool",
        Set::SwitchEq,
    ),
    opt(
        "is_transform_noise_words_on",
        "TRANSFORM_NOISE_WORDS",
        "bool",
        Set::SwitchEq,
    ),
    opt("is_encrypted", "ENCRYPTION", "bool", Set::Switch),
    opt(
        "is_mixed_page_allocation_on",
        "MIXED_PAGE_ALLOCATION",
        "bool",
        Set::Switch,
    ),
    opt(
        "is_temporal_history_retention_enabled",
        "TEMPORAL_HISTORY_RETENTION",
        "bool",
        Set::Switch,
    ),
    opt("is_cdc_enabled", "CDC", "bool", Set::Cdc),
    opt(
        "is_result_set_caching_on",
        "RESULT_SET_CACHING",
        "bool",
        Set::Switch,
    ),
    opt("is_vorder_enabled", "VORDER", "bool", Set::SwitchEq),
    opt(
        "data_lake_log_publishing_desc",
        "DATA_LAKE_LOG_PUBLISHING",
        "enum",
        Set::WordEq,
    ),
    opt("is_ledger_on", "LEDGER", "bool", Set::Fixed),
    opt(
        "catalog_collation_type_desc",
        "CATALOG_COLLATION",
        "enum",
        Set::Fixed,
    ),
    opt("is_change_feed_enabled", "CHANGE_FEED", "bool", Set::Fixed),
];

/// A cell of `sys.databases` as the option's value.
fn option_value(o: &DbOption, v: &Value) -> Option<String> {
    Some(match v {
        Value::Bool(b) => (if *b { o.words.0 } else { o.words.1 }).into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    })
}

async fn database_options(
    s: &mut SqlServerSession,
    out: &mut ServerSettings,
    db: &str,
) -> Result<()> {
    let what = "No se pudieron leer las opciones de la base (sys.databases)";
    let sql = "SELECT * FROM sys.databases WHERE name = @P1";
    let Some(rows) = quiet(out, what, s.rows(sql, &[db]).await)? else {
        return Ok(());
    };
    let Some(row) = rows.into_iter().next().map(columns) else {
        out.notes
            .push(format!("No se encontró la base «{db}» en sys.databases."));
        return Ok(());
    };
    for o in DB_OPTIONS {
        let Some(value) = column(&row, o.column).and_then(|v| option_value(o, v)) else {
            continue;
        };
        let fixed = o.set == Set::Fixed;
        out.settings.push(Setting {
            category: Some("Database options".into()),
            kind: Some(o.kind.into()),
            unit: (o.set == Set::Seconds).then(|| "s".into()),
            restart: (!fixed).then_some(false),
            read_only: fixed,
            ..Setting::database(o.name, Some(value))
        });
    }
    Ok(())
}

/// The Query Store's options (`ALTER DATABASE … SET QUERY_STORE (…)`):
/// column, option, kind, unit. Listed as `QUERY_STORE.<option>`.
const QUERY_STORE: &[(&str, &str, &str, Option<&str>)] = &[
    ("desired_state_desc", "OPERATION_MODE", "enum", None),
    (
        "query_capture_mode_desc",
        "QUERY_CAPTURE_MODE",
        "enum",
        None,
    ),
    (
        "max_storage_size_mb",
        "MAX_STORAGE_SIZE_MB",
        "integer",
        Some("MB"),
    ),
    (
        "stale_query_threshold_days",
        "STALE_QUERY_THRESHOLD_DAYS",
        "integer",
        Some("d"),
    ),
    (
        "flush_interval_seconds",
        "DATA_FLUSH_INTERVAL_SECONDS",
        "integer",
        Some("s"),
    ),
    (
        "interval_length_minutes",
        "INTERVAL_LENGTH_MINUTES",
        "integer",
        Some("min"),
    ),
    (
        "max_plans_per_query",
        "MAX_PLANS_PER_QUERY",
        "integer",
        None,
    ),
    (
        "size_based_cleanup_mode_desc",
        "SIZE_BASED_CLEANUP_MODE",
        "enum",
        None,
    ),
    (
        "wait_stats_capture_mode_desc",
        "WAIT_STATS_CAPTURE_MODE",
        "enum",
        None,
    ),
];

const QUERY_STORE_PREFIX: &str = "QUERY_STORE.";

async fn query_store(
    s: &mut SqlServerSession,
    out: &mut ServerSettings,
    db: &str,
    here: bool,
) -> Result<()> {
    let what = "No se pudieron leer las opciones del Almacén de consultas (Query Store)";
    let sql = in_db(db, here, "SELECT * FROM sys.database_query_store_options");
    let Some(rows) = quiet(out, what, s.rows(&sql, &[]).await)? else {
        return Ok(());
    };
    let Some(row) = rows.into_iter().next().map(columns) else {
        return Ok(());
    };
    for (col, option, kind, unit) in QUERY_STORE {
        let value = match column(&row, col) {
            Some(Value::String(v)) => v.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        out.settings.push(Setting {
            category: Some("Query Store".into()),
            kind: Some((*kind).into()),
            unit: unit.map(str::to_string),
            restart: Some(false),
            ..Setting::database(format!("{QUERY_STORE_PREFIX}{option}"), Some(value))
        });
    }
    Ok(())
}

/// Azure SQL Database's service (`ALTER DATABASE … MODIFY (…)`).
const SERVICE: &[&str] = &["EDITION", "SERVICE_OBJECTIVE", "MAXSIZE"];

async fn azure_service(s: &mut SqlServerSession, out: &mut ServerSettings) -> Result<()> {
    let what = "No se pudo leer el nivel de servicio de la base";
    let sql = "SELECT CAST(DATABASEPROPERTYEX(DB_NAME(), 'Edition') AS nvarchar(128)),
                      CAST(DATABASEPROPERTYEX(DB_NAME(), 'ServiceObjective') AS nvarchar(128)),
                      CAST(DATABASEPROPERTYEX(DB_NAME(), 'MaxSizeInBytes') AS bigint)";
    let Some(rows) = quiet(out, what, s.rows(sql, &[]).await)? else {
        return Ok(());
    };
    let Some(r) = rows.first() else {
        return Ok(());
    };
    for (i, name) in SERVICE.iter().enumerate() {
        let value = if i == 2 {
            num(r, i).filter(|n| *n > 0).map(|n| n.to_string())
        } else {
            text(r, i)
        };
        if value.is_none() {
            continue;
        }
        out.settings.push(Setting {
            category: Some("Service".into()),
            kind: Some(if i == 2 { "integer" } else { "string" }.into()),
            unit: (i == 2).then(|| "B".into()),
            restart: Some(false),
            ..Setting::database(*name, value)
        });
    }
    Ok(())
}

// --------------------------------------------------------------- the read

pub(crate) async fn read(
    s: &mut SqlServerSession,
    database: Option<&str>,
) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let info = quiet(
        &mut out,
        "No se pudo leer la versión del servidor",
        s.rows(INFO, &[]).await,
    )?
    .and_then(|r| r.into_iter().next());
    let engine_edition = info.as_ref().and_then(|r| num(r, 2)).unwrap_or(0);
    let database = database.filter(|d| !d.is_empty());
    if s.variant == Variant::Babelfish || info.as_ref().and_then(|r| num(r, 3)) == Some(1) {
        out.version = info
            .as_ref()
            .and_then(|r| text(r, 4).or_else(|| text(r, 0)))
            .unwrap_or_default();
        return babelfish_read(s, database, out).await;
    }
    out.version = info.as_ref().and_then(|r| text(r, 0)).unwrap_or_default();
    out.edition = edition(
        s.variant,
        engine_edition,
        info.as_ref().and_then(|r| text(r, 1)),
    );
    let current = info.as_ref().and_then(|r| text(r, 5)).unwrap_or_default();
    let flavor = flavor(s.variant, engine_edition);
    match flavor {
        Flavor::Server => {
            configurations(s, &mut out).await?;
            trace_flags(s, &mut out).await?;
        }
        _ => out.notes.push(format!(
            "{} no tiene configuración de servidor (sp_configure ni marcas de traza): se comparan \
             sus propiedades y la configuración de la base.",
            out.edition.as_deref().unwrap_or("Este servicio")
        )),
    }
    server_properties(s, &mut out).await?;
    if let Some(db) = database {
        let here = current.eq_ignore_ascii_case(db);
        if !here && flavor != Flavor::Server {
            out.notes.push(format!(
                "La conexión está en «{current}», no en «{db}»: se leyó la configuración de «{current}»."
            ));
        }
        // Only SQL Server reaches another database's views.
        let here = here || flavor != Flavor::Server;
        scoped_configurations(s, &mut out, db, here).await?;
        let named = if here && !current.is_empty() {
            current.as_str()
        } else {
            db
        };
        database_options(s, &mut out, named).await?;
        if flavor != Flavor::Warehouse {
            query_store(s, &mut out, db, here).await?;
        }
        if engine_edition == 5 {
            azure_service(s, &mut out).await?;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- Babelfish

const BABELFISH_SETTINGS: &str =
    "SELECT CAST(name AS varchar(256)), CAST(setting AS varchar(8000)),
       CAST(unit AS varchar(32)), CAST(category AS varchar(256)), CAST(short_desc AS varchar(8000)),
       CAST(source AS varchar(64)), CAST(boot_val AS varchar(8000)), CAST(context AS varchar(32)),
       CAST(vartype AS varchar(16)), CAST(pending_restart AS int)
  FROM pg_catalog.pg_settings ORDER BY name";

const BABELFISH_EXTENSIONS: &str =
    "SELECT CAST(extname AS varchar(256)), CAST(extversion AS varchar(64))
  FROM pg_catalog.pg_extension ORDER BY 1";

/// PostgreSQL settings whose value is a comma-separated list.
const PG_LISTS: &[&str] = &[
    "shared_preload_libraries",
    "session_preload_libraries",
    "local_preload_libraries",
    "search_path",
    "temp_tablespaces",
    "log_destination",
    "unix_socket_directories",
    "babelfishpg_tds.unix_socket_directories",
];

/// Paths, ports, addresses and names of this host.
const PG_HOST_SPECIFIC: &[&str] = &[
    "data_directory",
    "config_file",
    "hba_file",
    "ident_file",
    "external_pid_file",
    "listen_addresses",
    "port",
    "unix_socket_directories",
    "unix_socket_group",
    "unix_socket_permissions",
    "cluster_name",
    "ssl_cert_file",
    "ssl_key_file",
    "ssl_ca_file",
    "ssl_crl_file",
    "ssl_crl_dir",
    "krb_server_keyfile",
    "log_directory",
    "babelfishpg_tds.listen_addresses",
    "babelfishpg_tds.port",
    "babelfishpg_tds.unix_socket_directories",
    "babelfishpg_tds.unix_socket_group",
    "babelfishpg_tds.unix_socket_permissions",
    "babelfishpg_tds.default_server_name",
    "babelfishpg_tsql.host_distribution",
    "babelfishpg_tsql.host_release",
    "babelfishpg_tsql.host_service_pack_level",
];

/// PostgreSQL settings that may hold a password or a key.
fn pg_secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "primary_conninfo"
            | "archive_command"
            | "restore_command"
            | "archive_cleanup_command"
            | "recovery_end_command"
            | "ssl_passphrase_command"
    ) || n.contains("password")
        || n.contains("passphrase")
        || n.contains("secret")
        || n.contains("conninfo")
}

/// What `sp_babelfish_configure` changes (`sys.babelfish_configurations_view`).
fn babelfish_option(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let Some(o) = n.strip_prefix("babelfishpg_tsql.") else {
        return false;
    };
    o.starts_with("escape_hatch_")
        || o.starts_with("explain_")
        || o.starts_with("isolation_level_")
        || o == "enable_pg_hint"
        || o == "weak_view_binding"
}

async fn babelfish_read(
    s: &mut SqlServerSession,
    database: Option<&str>,
    mut out: ServerSettings,
) -> Result<ServerSettings> {
    if let Some(rows) = quiet(
        &mut out,
        "No se pudo leer la configuración de PostgreSQL (pg_settings)",
        s.rows(BABELFISH_SETTINGS, &[]).await,
    )? {
        for r in rows {
            let Some(name) = text(&r, 0) else { continue };
            let context = text(&r, 7).unwrap_or_default();
            let source = text(&r, 5);
            let vartype = text(&r, 8).unwrap_or_default();
            let by_client = matches!(source.as_deref(), Some("client" | "session"));
            let kind = if PG_LISTS.contains(&name.as_str()) {
                Some("list".to_string())
            } else {
                matches!(
                    vartype.as_str(),
                    "bool" | "integer" | "real" | "enum" | "string"
                )
                .then(|| vartype.clone())
            };
            let mut setting = Setting {
                scope: SCOPE_SERVER.into(),
                category: text(&r, 3),
                unit: text(&r, 2),
                kind,
                value: text(&r, 1),
                default: text(&r, 6),
                source,
                description: text(&r, 4),
                restart: match context.as_str() {
                    "postmaster" => Some(true),
                    "internal" => None,
                    _ => Some(false),
                },
                pending_restart: num(&r, 9) == Some(1),
                read_only: context == "internal",
                host_specific: by_client || PG_HOST_SPECIFIC.contains(&name.as_str()),
                name,
                hash: None,
            };
            if pg_secret(&setting.name) {
                setting.seal();
            }
            out.settings.push(setting);
        }
    }
    let pg = out
        .settings
        .iter()
        .find(|x| x.name == "server_version")
        .and_then(|x| x.value.clone());
    out.edition = Some(match pg {
        Some(pg) => format!("Babelfish for PostgreSQL (PostgreSQL {pg})"),
        None => "Babelfish for PostgreSQL".into(),
    });
    if let Some(rows) = quiet(
        &mut out,
        "No se pudieron leer las extensiones (pg_extension)",
        s.rows(BABELFISH_EXTENSIONS, &[]).await,
    )? {
        for r in rows {
            let Some(name) = text(&r, 0) else { continue };
            out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name,
                version: text(&r, 1),
                kind: "extension".into(),
                status: None,
            });
        }
    }
    if database.is_some() {
        out.notes.push(
            "Babelfish no tiene configuración propia por base: todas sus bases de T-SQL comparten \
             una base de PostgreSQL y su configuración."
                .into(),
        );
    }
    Ok(out)
}

// ------------------------------------------------------------------ script

/// `N'…'`, quotes doubled.
fn nquote(v: &str) -> String {
    format!("N{}", quote(v))
}

/// A bare word a statement takes as it is (`FULL`, `CHECKSUM`,
/// `Latin1_General_CI_AS`, `120`).
fn word(v: &str) -> bool {
    !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn integer(v: &str) -> Option<i64> {
    v.trim().parse().ok()
}

/// A boolean as `true`/`false`, in any of the words the app and the engines
/// use.
fn truth(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" | "enabled" => Some(true),
        "0" | "off" | "false" | "no" | "disabled" => Some(false),
        _ => None,
    }
}

/// What a statement in the script can't take: left out with this warning.
type Skip = String;

/// `sp_configure`'s value: a number, or 1/0 for a boolean.
fn config_value(name: &str, value: Option<&str>) -> std::result::Result<i64, Skip> {
    match value {
        None => config_default(name).ok_or_else(|| {
            format!("No se conoce el valor predeterminado de «{name}»: quedó afuera.")
        }),
        Some(v) => integer(v)
            .or_else(|| truth(v).map(i64::from))
            .ok_or_else(|| format!("«{name}»: «{v}» no es un número: quedó afuera.")),
    }
}

/// The value of a database scoped configuration as `SET` takes it.
fn scoped_value(
    name: &str,
    value: Option<&str>,
    secondary: bool,
) -> std::result::Result<String, Skip> {
    let Some(v) = value.map(str::trim) else {
        if secondary {
            return Ok("PRIMARY".into());
        }
        return scoped_default(name).map(str::to_string).ok_or_else(|| {
            format!("No se conoce el valor predeterminado de «{name}»: quedó afuera.")
        });
    };
    if integer(v).is_some() {
        return Ok(v.to_string());
    }
    if let Some(b) = truth(v) {
        return Ok(if b { "ON" } else { "OFF" }.into());
    }
    if word(v) {
        return Ok(v.to_ascii_uppercase());
    }
    // A text value (LEDGER_DIGEST_STORAGE_ENDPOINT's URL).
    Ok(quote(v))
}

/// The statements that give the server and the database `changes`.
pub(crate) fn script(v: Variant, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    if v == Variant::Babelfish {
        babelfish_script(changes, &mut out);
        return Ok(out);
    }
    server_script(v, changes, &mut out);
    trace_flag_script(v, changes, &mut out);
    database_script(v, changes, &mut out);
    Ok(out)
}

fn server_script(v: Variant, changes: &SettingsChanges, out: &mut SyncScript) {
    let mut configure: Vec<(String, i64)> = Vec::new();
    let mut restart = Vec::new();
    for c in changes.settings.iter().filter(|c| c.scope == SCOPE_SERVER) {
        let name = c.name.trim();
        if PROPERTIES.iter().any(|p| p.0.eq_ignore_ascii_case(name)) {
            out.warnings.push(format!(
                "«{name}» es una propiedad del servidor: no se cambia con T-SQL (la fijan la instalación \
                 o el Administrador de configuración de SQL Server). Quedó afuera."
            ));
            continue;
        }
        if listed(CONFIG_FIXED, name) {
            out.warnings
                .push(format!("«{name}» no se puede cambiar: quedó afuera."));
            continue;
        }
        match config_value(name, c.value.as_deref()) {
            Ok(n) => {
                if c.restart == Some(true) {
                    restart.push(name.to_string());
                }
                configure.push((name.to_string(), n));
            }
            Err(w) => out.warnings.push(w),
        }
    }
    if configure.is_empty() {
        return;
    }
    if v == Variant::Fabric {
        out.warnings.push(format!(
            "Fabric no tiene configuración de servidor (sp_configure): quedaron afuera {}.",
            configure
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        return;
    }
    // `show advanced options` itself goes last: the others may need it on.
    let show = configure
        .iter()
        .position(|(n, _)| n.eq_ignore_ascii_case(SHOW_ADVANCED))
        .map(|i| configure.remove(i));
    let advanced = configure.iter().any(|(n, _)| !listed(BASIC, n));
    if advanced {
        out.statements.push(format!(
            "EXEC sys.sp_configure {}, 1",
            nquote(SHOW_ADVANCED)
        ));
        out.statements.push("RECONFIGURE".into());
        if show.is_none() {
            out.warnings.push(
                "El script activa «show advanced options» para poder cambiar las opciones avanzadas, \
                 y la deja activa."
                    .into(),
            );
        }
    }
    for (name, n) in &configure {
        out.statements
            .push(format!("EXEC sys.sp_configure {}, {n}", nquote(name)));
    }
    if let Some((name, n)) = &show {
        out.statements
            .push(format!("EXEC sys.sp_configure {}, {n}", nquote(name)));
    }
    out.statements.push("RECONFIGURE".into());
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Necesitan reiniciar SQL Server para tomar efecto: {}.",
            restart.join(", ")
        ));
    }
    if v == Variant::AzureSql {
        out.warnings.push(
            "sp_configure existe en Azure SQL Managed Instance (no en Azure SQL Database), y ahí no \
             todas las opciones se pueden cambiar."
                .into(),
        );
    }
}

fn trace_flag_script(v: Variant, changes: &SettingsChanges, out: &mut SyncScript) {
    let mut on = Vec::new();
    for e in &changes.extensions {
        if e.kind != TRACE_FLAG {
            out.warnings.push(format!(
                "«{}» ({}) no se instala con un script: quedó afuera.",
                e.name, e.kind
            ));
            continue;
        }
        let flag = e.name.trim();
        if flag.is_empty() || !flag.chars().all(|c| c.is_ascii_digit()) {
            out.warnings
                .push(format!("«{flag}» no es una marca de traza: quedó afuera."));
            continue;
        }
        if v == Variant::Fabric {
            out.warnings.push(format!(
                "Fabric no tiene marcas de traza: la {flag} quedó afuera."
            ));
            continue;
        }
        match e.action.as_str() {
            EXTENSION_INSTALL => {
                out.statements.push(format!("DBCC TRACEON ({flag}, -1)"));
                on.push(flag.to_string());
            }
            EXTENSION_REMOVE => out.statements.push(format!("DBCC TRACEOFF ({flag}, -1)")),
            EXTENSION_UPDATE => out.warnings.push(format!(
                "La marca de traza {flag} no tiene versión: quedó afuera."
            )),
            other => out.warnings.push(format!(
                "Marca de traza {flag}: acción «{other}» desconocida: quedó afuera."
            )),
        }
    }
    if !on.is_empty() {
        out.warnings.push(format!(
            "DBCC TRACEON (…, -1) no sobrevive un reinicio: para que quede, agregá {} a los parámetros \
             de inicio del servicio (Administrador de configuración de SQL Server; en Linux, \
             mssql-conf traceflag).",
            on.iter()
                .map(|f| format!("-T{f}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        if v == Variant::AzureSql {
            out.warnings.push(
                "Azure SQL Managed Instance activa solo algunas marcas de traza globales; Azure SQL \
                 Database no tiene."
                    .into(),
            );
        }
    }
}

fn database_script(v: Variant, changes: &SettingsChanges, out: &mut SyncScript) {
    let wanted: Vec<&SettingChange> = changes
        .settings
        .iter()
        .filter(|c| c.scope == SCOPE_DATABASE)
        .collect();
    for c in changes
        .settings
        .iter()
        .filter(|c| c.scope != SCOPE_SERVER && c.scope != SCOPE_DATABASE)
    {
        out.warnings.push(format!(
            "«{}»: alcance «{}» desconocido: quedó afuera.",
            c.name, c.scope
        ));
    }
    if wanted.is_empty() {
        return;
    }
    let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
        for c in wanted {
            out.warnings.push(format!(
                "«{}» es de la base y no se indicó cuál: quedó afuera.",
                c.name
            ));
        }
        return;
    };
    let qdb = qualified_name(Quote::Bracket, None, db);
    let (mut options, mut stores, mut scoped, mut service) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut exclusive = Vec::new();
    for c in wanted {
        let name = c.name.trim();
        let value = c.value.as_deref().map(str::trim);
        let done = if let Some(o) = DB_OPTIONS
            .iter()
            .find(|o| o.name.eq_ignore_ascii_case(name))
        {
            option_statement(o, &qdb, value).map(|sql| {
                if matches!(o.set, Set::Exclusive | Set::Broker | Set::Collate) {
                    exclusive.push(o.name);
                }
                if o.set == Set::Collate {
                    out.warnings.push(
                        "Cambiar la intercalación de la base no cambia la de las columnas que ya \
                         existen."
                            .into(),
                    );
                }
                if o.name == "ENCRYPTION" && value.and_then(truth) == Some(true) {
                    out.warnings.push(
                        "ENCRYPTION ON necesita antes una clave de cifrado de la base (CREATE DATABASE \
                         ENCRYPTION KEY) protegida por un certificado del servidor."
                            .into(),
                    );
                }
                options.push(sql);
            })
        } else if let Some(option) = name
            .get(..QUERY_STORE_PREFIX.len())
            .filter(|p| p.eq_ignore_ascii_case(QUERY_STORE_PREFIX))
            .map(|_| &name[QUERY_STORE_PREFIX.len()..])
        {
            query_store_statement(&qdb, option, value).map(|sql| stores.push(sql))
        } else if listed(SERVICE, name) {
            service_part(v, name, value).map(|part| service.push(part))
        } else {
            scoped_statement(name, value).map(|sql| scoped.push(sql))
        };
        if let Err(w) = done {
            out.warnings.push(w);
        }
    }
    out.statements.extend(options);
    out.statements.extend(stores);
    if !scoped.is_empty() {
        // ALTER DATABASE SCOPED CONFIGURATION changes the current database.
        out.statements.push(format!("USE {qdb}"));
        out.statements.extend(scoped);
    }
    if !service.is_empty() {
        out.statements.push(format!(
            "ALTER DATABASE {qdb} MODIFY ({})",
            service.join(", ")
        ));
        out.warnings.push(
            "Cambiar la edición, el objetivo de servicio o el tamaño máximo de Azure SQL Database \
             cambia su costo y tarda unos minutos; la base sigue en línea."
                .into(),
        );
    }
    if !exclusive.is_empty() {
        out.warnings.push(format!(
            "{} necesitan la base para sí: el script cierra las demás sesiones (WITH ROLLBACK \
             IMMEDIATE).",
            exclusive.join(", ")
        ));
    }
}

fn option_statement(
    o: &DbOption,
    qdb: &str,
    value: Option<&str>,
) -> std::result::Result<String, Skip> {
    let name = o.name;
    if o.set == Set::Fixed {
        return Err(format!("«{name}» se fija al crear la base: quedó afuera."));
    }
    let Some(value) = value else {
        return Err(format!(
            "«{name}» no tiene un valor predeterminado del motor (las bases nuevas copian el de \
             model): quedó afuera."
        ));
    };
    let set = |what: String| Ok(format!("ALTER DATABASE {qdb} SET {what}"));
    let switch = || {
        // A bit column's words (LOCAL/GLOBAL, FORCED/SIMPLE) or ON/OFF.
        truth(value)
            .or_else(|| {
                if value.eq_ignore_ascii_case(o.words.0) {
                    Some(true)
                } else if value.eq_ignore_ascii_case(o.words.1) {
                    Some(false)
                } else {
                    None
                }
            })
            .ok_or_else(|| format!("«{name}»: «{value}» no es ON ni OFF: quedó afuera."))
    };
    let on = |b: bool| if b { "ON" } else { "OFF" };
    let bare = || {
        if word(value) {
            Ok(value.to_ascii_uppercase())
        } else {
            Err(format!(
                "«{name}»: «{value}» no es un valor válido: quedó afuera."
            ))
        }
    };
    match o.set {
        Set::Switch => set(format!("{name} {}", on(switch()?))),
        Set::SwitchEq => set(format!("{name} = {}", on(switch()?))),
        Set::Word if o.kind == "enum" && o.words != ("ON", "OFF") => set(format!(
            "{name} {}",
            if switch()? { o.words.0 } else { o.words.1 }
        )),
        Set::Word => set(format!("{name} {}", bare()?)),
        Set::WordEq => set(format!("{name} = {}", bare()?)),
        Set::Name => set(format!(
            "{name} = {}",
            qualified_name(Quote::Bracket, None, value)
        )),
        Set::Seconds => match integer(value) {
            Some(n) if n >= 0 => set(format!("{name} = {n} SECONDS")),
            _ => Err(format!(
                "«{name}»: «{value}» no es un número: quedó afuera."
            )),
        },
        Set::Collate if word(value) => Ok(format!("ALTER DATABASE {qdb} COLLATE {value}")),
        Set::Collate => Err(format!(
            "«{name}»: «{value}» no es una intercalación: quedó afuera."
        )),
        Set::Exclusive => set(format!("{name} {} WITH ROLLBACK IMMEDIATE", on(switch()?))),
        Set::Broker => set(format!(
            "{} WITH ROLLBACK IMMEDIATE",
            if switch()? {
                "ENABLE_BROKER"
            } else {
                "DISABLE_BROKER"
            }
        )),
        Set::Incremental => set(format!(
            "AUTO_CREATE_STATISTICS ON (INCREMENTAL = {})",
            on(switch()?)
        )),
        Set::Cdc => Ok(format!(
            "EXEC {qdb}.sys.{}",
            if switch()? {
                "sp_cdc_enable_db"
            } else {
                "sp_cdc_disable_db"
            }
        )),
        Set::Fixed => unreachable!("handled above"),
    }
}

fn query_store_statement(
    qdb: &str,
    option: &str,
    value: Option<&str>,
) -> std::result::Result<String, Skip> {
    let name = format!("{QUERY_STORE_PREFIX}{option}");
    let Some((_, option, kind, _)) = QUERY_STORE
        .iter()
        .find(|q| q.1.eq_ignore_ascii_case(option))
    else {
        return Err(format!("«{name}»: opción desconocida: quedó afuera."));
    };
    let Some(value) = value else {
        return Err(format!(
            "No se conoce el valor predeterminado de «{name}»: quedó afuera."
        ));
    };
    let value = if *kind == "integer" {
        integer(value)
            .filter(|n| *n >= 0)
            .map(|n| n.to_string())
            .ok_or_else(|| format!("«{name}»: «{value}» no es un número: quedó afuera."))?
    } else if word(value) {
        value.to_ascii_uppercase()
    } else {
        return Err(format!(
            "«{name}»: «{value}» no es un valor válido: quedó afuera."
        ));
    };
    let what = if *option == "STALE_QUERY_THRESHOLD_DAYS" {
        format!("CLEANUP_POLICY = (STALE_QUERY_THRESHOLD_DAYS = {value})")
    } else {
        format!("{option} = {value}")
    };
    Ok(format!("ALTER DATABASE {qdb} SET QUERY_STORE ({what})"))
}

fn service_part(v: Variant, name: &str, value: Option<&str>) -> std::result::Result<String, Skip> {
    if v != Variant::AzureSql {
        return Err(format!(
            "«{name}» solo existe en Azure SQL Database: quedó afuera."
        ));
    }
    let Some(value) = value else {
        return Err(format!(
            "«{name}» no tiene un valor predeterminado: quedó afuera."
        ));
    };
    let name = name.to_ascii_uppercase();
    if name == "MAXSIZE" {
        const MB: i64 = 1024 * 1024;
        const GB: i64 = 1024 * MB;
        return match integer(value) {
            Some(n) if n > 0 && n % GB == 0 => Ok(format!("MAXSIZE = {} GB", n / GB)),
            Some(n) if n > 0 && n % MB == 0 => Ok(format!("MAXSIZE = {} MB", n / MB)),
            _ => Err(format!(
                "«MAXSIZE»: «{value}» bytes no es un tamaño en MB o GB: quedó afuera."
            )),
        };
    }
    if !word(value) {
        return Err(format!(
            "«{name}»: «{value}» no es un valor válido: quedó afuera."
        ));
    }
    Ok(format!("{name} = {}", quote(value)))
}

fn scoped_statement(name: &str, value: Option<&str>) -> std::result::Result<String, Skip> {
    let (option, secondary) = match name.strip_suffix(SECONDARY) {
        Some(o) => (o.trim(), true),
        None => (name, false),
    };
    if !word(option) {
        return Err(format!("«{name}»: opción desconocida: quedó afuera."));
    }
    let option = option.to_ascii_uppercase();
    let value = scoped_value(&option, value, secondary)?;
    Ok(format!(
        "ALTER DATABASE SCOPED CONFIGURATION {}SET {option} = {value}",
        if secondary { "FOR SECONDARY " } else { "" }
    ))
}

/// A PostgreSQL identifier in double quotes.
fn pg_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A PostgreSQL literal that reads the same whatever
/// `standard_conforming_strings` is (with it off, `\'` ends a plain
/// literal): with a backslash, `E'…'` with backslashes and quotes doubled;
/// otherwise plain quotes with quotes doubled.
fn pg_literal(value: &str) -> String {
    if value.contains('\\') {
        format!("E'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
    } else {
        quote(value)
    }
}

/// Babelfish: its own options through `sp_babelfish_configure … 'server'`
/// (it keeps them with `ALTER DATABASE` on its PostgreSQL database, for
/// every T-SQL session); PostgreSQL's are set from PostgreSQL's port, so
/// the warnings carry their `ALTER SYSTEM`.
fn babelfish_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut pg = Vec::new();
    let mut restart = Vec::new();
    for c in &changes.settings {
        let name = c.name.trim();
        if c.scope != SCOPE_SERVER {
            out.warnings.push(format!(
                "Babelfish no tiene configuración por base: «{name}» quedó afuera."
            ));
            continue;
        }
        if pg_secret(name) {
            out.warnings.push(format!(
                "«{name}» puede tener una contraseña: se cambia a mano."
            ));
            continue;
        }
        if babelfish_option(name) {
            let value = c.value.as_deref().map(str::trim).unwrap_or("default");
            // sp_babelfish_configure writes the value into an ALTER
            // DATABASE as it comes: only plain words go.
            if value.is_empty()
                || !value
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
            {
                out.warnings.push(format!(
                    "«{name}»: «{value}» no es un valor válido: quedó afuera."
                ));
                continue;
            }
            out.statements.push(format!(
                "EXEC sys.sp_babelfish_configure {}, {}, N'server'",
                nquote(name),
                nquote(value)
            ));
            continue;
        }
        pg.push(match &c.value {
            Some(v) => format!("ALTER SYSTEM SET {} = {};", pg_ident(name), pg_literal(v)),
            None => format!("ALTER SYSTEM RESET {};", pg_ident(name)),
        });
        if c.restart == Some(true) {
            restart.push(name.to_string());
        }
    }
    if !pg.is_empty() {
        out.warnings.push(format!(
            "Los parámetros de PostgreSQL no se cambian desde T-SQL: corré esto conectado al puerto de \
             PostgreSQL (psql) o cambialos en postgresql.conf; en Aurora, en el grupo de parámetros \
             del clúster. {} SELECT pg_reload_conf();",
            pg.join(" ")
        ));
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Necesitan reiniciar el servidor para tomar efecto: {}.",
            restart.join(", ")
        ));
    }
    if !changes.extensions.is_empty() {
        let sql: Vec<String> = changes
            .extensions
            .iter()
            .map(|e| match (e.action.as_str(), &e.version) {
                (EXTENSION_INSTALL, Some(v)) => format!(
                    "CREATE EXTENSION IF NOT EXISTS {} VERSION {};",
                    pg_ident(&e.name),
                    pg_literal(v)
                ),
                (EXTENSION_INSTALL, None) => {
                    format!("CREATE EXTENSION IF NOT EXISTS {};", pg_ident(&e.name))
                }
                (EXTENSION_REMOVE, _) => format!("DROP EXTENSION {};", pg_ident(&e.name)),
                (_, Some(v)) => format!(
                    "ALTER EXTENSION {} UPDATE TO {};",
                    pg_ident(&e.name),
                    pg_literal(v)
                ),
                (_, None) => format!("ALTER EXTENSION {} UPDATE;", pg_ident(&e.name)),
            })
            .collect();
        out.warnings.push(format!(
            "Las extensiones de Babelfish se instalan desde el puerto de PostgreSQL: {}",
            sql.join(" ")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::ExtensionChange;

    fn change(
        scope: &str,
        name: &str,
        value: Option<&str>,
        restart: Option<bool>,
    ) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        }
    }

    fn flag(name: &str, action: &str) -> ExtensionChange {
        ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: TRACE_FLAG.into(),
            version: None,
            action: action.into(),
        }
    }

    fn changes(settings: Vec<SettingChange>) -> SettingsChanges {
        SettingsChanges {
            database: Some("ventas".into()),
            settings,
            extensions: vec![],
        }
    }

    #[test]
    fn units_come_from_the_names() {
        assert_eq!(config_unit("max server memory (MB)").as_deref(), Some("MB"));
        assert_eq!(
            config_unit("index create memory (KB)").as_deref(),
            Some("KB")
        );
        assert_eq!(config_unit("network packet size (B)").as_deref(), Some("B"));
        assert_eq!(config_unit("query wait (s)").as_deref(), Some("s"));
        assert_eq!(
            config_unit("recovery interval (min)").as_deref(),
            Some("min")
        );
        assert_eq!(config_unit("fill factor (%)").as_deref(), Some("%"));
        assert_eq!(
            config_unit("availability group commit time (ms)").as_deref(),
            Some("ms")
        );
        assert_eq!(
            config_unit("Data processed daily limit in TB").as_deref(),
            Some("TB")
        );
        // A parenthesis that isn't a unit.
        assert_eq!(config_unit("ft crawl bandwidth (max)"), None);
        assert_eq!(config_unit("max degree of parallelism"), None);
    }

    #[test]
    fn sp_configure_script() {
        let s = script(
            Variant::SqlServer,
            &changes(vec![
                change(
                    SCOPE_SERVER,
                    "max server memory (MB)",
                    Some("4096"),
                    Some(false),
                ),
                change(SCOPE_SERVER, "remote access", Some("false"), Some(true)),
                change(
                    SCOPE_SERVER,
                    "cost threshold for parallelism",
                    None,
                    Some(false),
                ),
                change(SCOPE_SERVER, "user connections", Some("200"), Some(true)),
                change(SCOPE_SERVER, "it's new", None, None),
                change(
                    SCOPE_SERVER,
                    "Collation",
                    Some("Latin1_General_CI_AS"),
                    None,
                ),
                change(SCOPE_SERVER, "max worker threads", Some("lots"), None),
            ]),
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "EXEC sys.sp_configure N'show advanced options', 1",
                "RECONFIGURE",
                "EXEC sys.sp_configure N'max server memory (MB)', 4096",
                "EXEC sys.sp_configure N'remote access', 0",
                "EXEC sys.sp_configure N'cost threshold for parallelism', 5",
                "EXEC sys.sp_configure N'user connections', 200",
                "RECONFIGURE",
            ]
        );
        let all = s.warnings.join("\n");
        assert!(all.contains("remote access, user connections"), "{all}");
        assert!(all.contains("«it's new»"), "{all}");
        assert!(
            all.contains("«Collation» es una propiedad del servidor"),
            "{all}"
        );
        assert!(all.contains("«lots» no es un número"), "{all}");
        assert!(all.contains("show advanced options"), "{all}");
    }

    #[test]
    fn basic_options_need_no_advanced_ones_and_show_goes_last() {
        let s = script(
            Variant::SqlServer,
            &changes(vec![change(
                SCOPE_SERVER,
                "remote query timeout (s)",
                Some("300"),
                Some(false),
            )]),
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "EXEC sys.sp_configure N'remote query timeout (s)', 300",
                "RECONFIGURE"
            ]
        );
        let s = script(
            Variant::SqlServer,
            &changes(vec![
                change(
                    SCOPE_SERVER,
                    "show advanced options",
                    Some("0"),
                    Some(false),
                ),
                change(SCOPE_SERVER, "xp_cmdshell", Some("0"), Some(false)),
            ]),
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "EXEC sys.sp_configure N'show advanced options', 1",
                "RECONFIGURE",
                "EXEC sys.sp_configure N'xp_cmdshell', 0",
                "EXEC sys.sp_configure N'show advanced options', 0",
                "RECONFIGURE",
            ]
        );
        assert!(!s.warnings.iter().any(|w| w.contains("la deja activa")));
    }

    #[test]
    fn fabric_has_no_server_configuration() {
        let s = script(
            Variant::Fabric,
            &SettingsChanges {
                database: None,
                settings: vec![change(
                    SCOPE_SERVER,
                    "max degree of parallelism",
                    Some("4"),
                    None,
                )],
                extensions: vec![flag("1222", EXTENSION_INSTALL)],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        assert_eq!(s.warnings.len(), 2);
    }

    #[test]
    fn trace_flags_script() {
        let s = script(
            Variant::SqlServer,
            &SettingsChanges {
                database: None,
                settings: vec![],
                extensions: vec![
                    flag("1222", EXTENSION_INSTALL),
                    flag("3226", EXTENSION_REMOVE),
                    flag("1; DROP", EXTENSION_INSTALL),
                    flag("7412", EXTENSION_UPDATE),
                    ExtensionChange {
                        kind: "extension".into(),
                        ..flag("x", EXTENSION_INSTALL)
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["DBCC TRACEON (1222, -1)", "DBCC TRACEOFF (3226, -1)"]
        );
        let all = s.warnings.join("\n");
        assert!(all.contains("-T1222"), "{all}");
        assert!(all.contains("«1; DROP» no es una marca de traza"), "{all}");
        assert!(all.contains("7412 no tiene versión"), "{all}");
        assert!(all.contains("«x» (extension)"), "{all}");
    }

    #[test]
    fn database_script_statements() {
        let s = script(
            Variant::SqlServer,
            &changes(vec![
                change(SCOPE_DATABASE, "MAXDOP", Some("4"), Some(false)),
                change(
                    SCOPE_DATABASE,
                    "LEGACY_CARDINALITY_ESTIMATION",
                    Some("ON"),
                    None,
                ),
                change(SCOPE_DATABASE, "PARAMETER_SNIFFING", None, None),
                change(SCOPE_DATABASE, "MAXDOP (FOR SECONDARY)", Some("2"), None),
                change(
                    SCOPE_DATABASE,
                    "PARAMETER_SNIFFING (FOR SECONDARY)",
                    None,
                    None,
                ),
                change(
                    SCOPE_DATABASE,
                    "ELEVATE_ONLINE",
                    Some("when_supported"),
                    None,
                ),
                change(
                    SCOPE_DATABASE,
                    "LEDGER_DIGEST_STORAGE_ENDPOINT",
                    Some("https://x.blob.core.windows.net"),
                    None,
                ),
                change(SCOPE_DATABASE, "DOP_FEEDBACK", None, None),
                change(SCOPE_DATABASE, "RECOVERY", Some("SIMPLE"), None),
                change(SCOPE_DATABASE, "COMPATIBILITY_LEVEL", Some("150"), None),
                change(SCOPE_DATABASE, "AUTO_CLOSE", Some("true"), None),
                change(SCOPE_DATABASE, "QUERY_STORE", Some("ON"), None),
                change(SCOPE_DATABASE, "READ_COMMITTED_SNAPSHOT", Some("ON"), None),
                change(SCOPE_DATABASE, "ENABLE_BROKER", Some("OFF"), None),
                change(SCOPE_DATABASE, "PARAMETERIZATION", Some("FORCED"), None),
                change(SCOPE_DATABASE, "CURSOR_DEFAULT", Some("GLOBAL"), None),
                change(SCOPE_DATABASE, "TARGET_RECOVERY_TIME", Some("60"), None),
                change(SCOPE_DATABASE, "DELAYED_DURABILITY", Some("ALLOWED"), None),
                change(
                    SCOPE_DATABASE,
                    "AUTO_CREATE_STATISTICS_INCREMENTAL",
                    Some("ON"),
                    None,
                ),
                change(SCOPE_DATABASE, "DEFAULT_LANGUAGE", Some("Español"), None),
                change(SCOPE_DATABASE, "CDC", Some("ON"), None),
                change(
                    SCOPE_DATABASE,
                    "COLLATE",
                    Some("Latin1_General_CI_AS"),
                    None,
                ),
                change(SCOPE_DATABASE, "PAGE_VERIFY", Some("CHECKSUM; DROP"), None),
                change(SCOPE_DATABASE, "AUTO_SHRINK", None, None),
                change(SCOPE_DATABASE, "LEDGER", Some("ON"), None),
                change(
                    SCOPE_DATABASE,
                    "QUERY_STORE.MAX_STORAGE_SIZE_MB",
                    Some("2048"),
                    None,
                ),
                change(
                    SCOPE_DATABASE,
                    "QUERY_STORE.STALE_QUERY_THRESHOLD_DAYS",
                    Some("30"),
                    None,
                ),
                change(
                    SCOPE_DATABASE,
                    "QUERY_STORE.QUERY_CAPTURE_MODE",
                    Some("auto"),
                    None,
                ),
            ]),
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER DATABASE [ventas] SET RECOVERY SIMPLE",
                "ALTER DATABASE [ventas] SET COMPATIBILITY_LEVEL = 150",
                "ALTER DATABASE [ventas] SET AUTO_CLOSE ON",
                "ALTER DATABASE [ventas] SET QUERY_STORE = ON",
                "ALTER DATABASE [ventas] SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE",
                "ALTER DATABASE [ventas] SET DISABLE_BROKER WITH ROLLBACK IMMEDIATE",
                "ALTER DATABASE [ventas] SET PARAMETERIZATION FORCED",
                "ALTER DATABASE [ventas] SET CURSOR_DEFAULT GLOBAL",
                "ALTER DATABASE [ventas] SET TARGET_RECOVERY_TIME = 60 SECONDS",
                "ALTER DATABASE [ventas] SET DELAYED_DURABILITY = ALLOWED",
                "ALTER DATABASE [ventas] SET AUTO_CREATE_STATISTICS ON (INCREMENTAL = ON)",
                "ALTER DATABASE [ventas] SET DEFAULT_LANGUAGE = [Español]",
                "EXEC [ventas].sys.sp_cdc_enable_db",
                "ALTER DATABASE [ventas] COLLATE Latin1_General_CI_AS",
                "ALTER DATABASE [ventas] SET QUERY_STORE (MAX_STORAGE_SIZE_MB = 2048)",
                "ALTER DATABASE [ventas] SET QUERY_STORE (CLEANUP_POLICY = (STALE_QUERY_THRESHOLD_DAYS = 30))",
                "ALTER DATABASE [ventas] SET QUERY_STORE (QUERY_CAPTURE_MODE = AUTO)",
                "USE [ventas]",
                "ALTER DATABASE SCOPED CONFIGURATION SET MAXDOP = 4",
                "ALTER DATABASE SCOPED CONFIGURATION SET LEGACY_CARDINALITY_ESTIMATION = ON",
                "ALTER DATABASE SCOPED CONFIGURATION SET PARAMETER_SNIFFING = ON",
                "ALTER DATABASE SCOPED CONFIGURATION FOR SECONDARY SET MAXDOP = 2",
                "ALTER DATABASE SCOPED CONFIGURATION FOR SECONDARY SET PARAMETER_SNIFFING = PRIMARY",
                "ALTER DATABASE SCOPED CONFIGURATION SET ELEVATE_ONLINE = WHEN_SUPPORTED",
                "ALTER DATABASE SCOPED CONFIGURATION SET LEDGER_DIGEST_STORAGE_ENDPOINT = 'https://x.blob.core.windows.net'",
            ]
        );
        let all = s.warnings.join("\n");
        assert!(all.contains("«DOP_FEEDBACK»"), "{all}");
        assert!(all.contains("«PAGE_VERIFY»"), "{all}");
        assert!(
            all.contains("«AUTO_SHRINK» no tiene un valor predeterminado"),
            "{all}"
        );
        assert!(all.contains("«LEDGER» se fija al crear la base"), "{all}");
        assert!(
            all.contains("READ_COMMITTED_SNAPSHOT, ENABLE_BROKER, COLLATE necesitan la base"),
            "{all}"
        );
        assert!(all.contains("intercalación"), "{all}");
    }

    #[test]
    fn database_changes_need_a_database() {
        let s = script(
            Variant::SqlServer,
            &SettingsChanges {
                database: None,
                settings: vec![change(SCOPE_DATABASE, "MAXDOP", Some("4"), None)],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("no se indicó cuál"));
    }

    #[test]
    fn names_with_brackets_and_quotes_stay_quoted() {
        let s = script(
            Variant::SqlServer,
            &SettingsChanges {
                database: Some("a]b".into()),
                settings: vec![
                    change(SCOPE_DATABASE, "AUTO_CLOSE", Some("OFF"), None),
                    change(SCOPE_DATABASE, "MAXDOP; DROP TABLE x", Some("1"), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["ALTER DATABASE [a]]b] SET AUTO_CLOSE OFF"]
        );
        assert!(s.warnings[0].contains("opción desconocida"));
    }

    #[test]
    fn azure_service_script() {
        let mut c = changes(vec![
            change(SCOPE_DATABASE, "EDITION", Some("GeneralPurpose"), None),
            change(SCOPE_DATABASE, "SERVICE_OBJECTIVE", Some("GP_Gen5_2"), None),
            change(SCOPE_DATABASE, "MAXSIZE", Some("34359738368"), None),
        ]);
        let s = script(Variant::AzureSql, &c).unwrap();
        assert_eq!(
            s.statements,
            vec!["ALTER DATABASE [ventas] MODIFY (EDITION = 'GeneralPurpose', SERVICE_OBJECTIVE = 'GP_Gen5_2', MAXSIZE = 32 GB)"]
        );
        assert!(s.warnings.iter().any(|w| w.contains("costo")));
        c.settings.truncate(1);
        let s = script(Variant::SqlServer, &c).unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("solo existe en Azure SQL Database"));
    }

    #[test]
    fn babelfish_script_text() {
        let s = script(
            Variant::Babelfish,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "babelfishpg_tsql.escape_hatch_storage_options",
                        Some("strict"),
                        Some(false),
                    ),
                    change(
                        SCOPE_SERVER,
                        "babelfishpg_tsql.explain_costs",
                        None,
                        Some(false),
                    ),
                    change(
                        SCOPE_SERVER,
                        "babelfishpg_tsql.escape_hatch_join_hints",
                        Some("x; DROP"),
                        Some(false),
                    ),
                    change(SCOPE_SERVER, "work_mem", Some("65536"), Some(false)),
                    change(SCOPE_SERVER, "shared_buffers", None, Some(true)),
                    change(SCOPE_SERVER, "archive_command", Some("x"), Some(false)),
                    change(SCOPE_DATABASE, "MAXDOP", Some("1"), None),
                ],
                extensions: vec![ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "pg_trgm".into(),
                    kind: "extension".into(),
                    version: Some("1.6".into()),
                    action: EXTENSION_INSTALL.into(),
                }],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "EXEC sys.sp_babelfish_configure N'babelfishpg_tsql.escape_hatch_storage_options', N'strict', N'server'",
                "EXEC sys.sp_babelfish_configure N'babelfishpg_tsql.explain_costs', N'default', N'server'",
            ]
        );
        let all = s.warnings.join("\n");
        assert!(
            all.contains(
                "ALTER SYSTEM SET \"work_mem\" = '65536'; ALTER SYSTEM RESET \"shared_buffers\"; SELECT pg_reload_conf();"
            ),
            "{all}"
        );
        assert!(all.contains(": shared_buffers."), "{all}");
        assert!(
            all.contains("«archive_command» puede tener una contraseña"),
            "{all}"
        );
        assert!(all.contains("«x; DROP» no es un valor válido"), "{all}");
        assert!(all.contains("«MAXDOP» quedó afuera"), "{all}");
        assert!(
            all.contains("CREATE EXTENSION IF NOT EXISTS \"pg_trgm\" VERSION '1.6';"),
            "{all}"
        );
    }

    /// With `standard_conforming_strings` off, `\'` ends a plain literal.
    #[test]
    fn babelfish_postgres_literals_hold_backslashes() {
        let s = script(
            Variant::Babelfish,
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "application_name",
                        Some(r"x\'; SELECT 1; --"),
                        Some(false),
                    ),
                    change(SCOPE_SERVER, "work_mem", Some("it's"), Some(false)),
                ],
                extensions: vec![ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "pg_trgm".into(),
                    kind: "extension".into(),
                    version: Some(r"1\'6".into()),
                    action: EXTENSION_INSTALL.into(),
                }],
            },
        )
        .unwrap();
        let all = s.warnings.join("\n");
        assert!(
            all.contains(r#"ALTER SYSTEM SET "application_name" = E'x\\''; SELECT 1; --';"#),
            "{all}"
        );
        assert!(
            all.contains(r#"ALTER SYSTEM SET "work_mem" = 'it''s';"#),
            "{all}"
        );
        assert!(all.contains(r#"VERSION E'1\\''6';"#), "{all}");
    }

    #[test]
    fn babelfish_options_and_secrets() {
        assert!(babelfish_option("babelfishpg_tsql.escape_hatch_rowversion"));
        assert!(babelfish_option(
            "babelfishpg_tsql.isolation_level_serializable"
        ));
        assert!(babelfish_option("babelfishpg_tsql.enable_pg_hint"));
        assert!(!babelfish_option("babelfishpg_tsql.migration_mode"));
        assert!(!babelfish_option("babelfishpg_tds.port"));
        assert!(pg_secret("primary_conninfo"));
        assert!(pg_secret("archive_command"));
        assert!(!pg_secret("work_mem"));
    }

    #[test]
    fn values_as_the_statements_take_them() {
        assert_eq!(config_value("x", Some("on")), Ok(1));
        assert_eq!(config_value("x", Some(" 12 ")), Ok(12));
        assert_eq!(
            config_value("max server memory (MB)", None),
            Ok(2_147_483_647)
        );
        assert_eq!(on_off("1"), "ON");
        assert_eq!(on_off("0"), "OFF");
        assert_eq!(on_off("WHEN_SUPPORTED"), "WHEN_SUPPORTED");
        assert_eq!(scoped_kind("MAXDOP", "int"), "integer");
        assert_eq!(scoped_kind("IDENTITY_CACHE", "bit"), "bool");
        assert_eq!(scoped_kind("ELEVATE_ONLINE", "nvarchar"), "enum");
        assert_eq!(
            scoped_kind("LEDGER_DIGEST_STORAGE_ENDPOINT", "nvarchar"),
            "string"
        );
        assert_eq!(
            in_db("a]b", false, "SELECT 'x'"),
            "EXEC [a]]b].sys.sp_executesql N'SELECT ''x'''"
        );
        assert_eq!(in_db("a", true, "SELECT 1"), "SELECT 1");
    }

    #[test]
    fn editions_and_flavors() {
        assert_eq!(flavor(Variant::SqlServer, 3), Flavor::Server);
        assert_eq!(flavor(Variant::AzureSql, 8), Flavor::Server);
        assert_eq!(flavor(Variant::AzureSql, 5), Flavor::AzureDb);
        assert_eq!(flavor(Variant::AzureSql, 6), Flavor::Warehouse);
        assert_eq!(flavor(Variant::Fabric, 12), Flavor::Warehouse);
        assert_eq!(
            edition(Variant::AzureSql, 8, Some("SQL Azure".into())).as_deref(),
            Some("Azure SQL Managed Instance")
        );
        assert_eq!(
            edition(Variant::Fabric, 11, None).as_deref(),
            Some("Fabric Data Warehouse")
        );
        assert_eq!(
            edition(
                Variant::SqlServer,
                3,
                Some("Developer Edition (64-bit)".into())
            )
            .as_deref(),
            Some("Developer Edition (64-bit)")
        );
    }
}
