//! "Comparar configuración" (docs/config-compare.md) on Oracle:
//!
//! - **Server:** every initialization parameter of `V$SYSTEM_PARAMETER`
//!   (the instance's values, not this session's) with its type, default
//!   (`DEFAULT_VALUE`, and `V$PARAMETER_VALID_VALUES` for the enumerations),
//!   description, whether a change needs a restart (`ISSYS_MODIFIABLE =
//!   FALSE`) and where the value comes from (`V$SPPARAMETER`, `ALTER
//!   SYSTEM`, the root container). A value the SPFILE holds that differs
//!   from the one in effect waits for a restart. Without the grant on
//!   `V$SYSTEM_PARAMETER`, `V$PARAMETER` (this session's values), with a
//!   note. `V$DATABASE`'s archive log, force logging and flashback modes
//!   are the server's too (the CDB's, in a multitenant database).
//! - **Database:** Oracle's "database" in DBine is a schema, but the
//!   parameters belong to the database the connection is on (the PDB, when
//!   the service is a pluggable database's). With a database asked, the
//!   parameters a PDB sets on its own (`ISPDB_MODIFIABLE`, 12c+) go in the
//!   database scope, also on a non-CDB, so a PDB and a non-CDB compare
//!   alike; with `DATABASE_PROPERTIES`' defaults (tablespaces, time zone,
//!   edition, character sets, global name).
//! - **Extensions:** the options (`V$OPTION`, the server's), the
//!   components of the registry (`DBA_REGISTRY`) and the SQL patches
//!   applied (`DBA_REGISTRY_SQLPATCH`), these two the database's when one
//!   is asked (they're installed per PDB).
//! - **Version and edition:** `PRODUCT_COMPONENT_VERSION` (`VERSION_FULL`,
//!   18c+), else `V$VERSION`; Autonomous Database by its cloud service.
//! - **Script:** `ALTER SYSTEM SET … SCOPE=BOTH` (`SCOPE=SPFILE` for the
//!   ones that need a restart), `ALTER SYSTEM RESET … SCOPE=SPFILE`, and
//!   `ALTER DATABASE` for the database's defaults and modes. Options,
//!   components and patches are installed outside SQL: warnings.
//!
//! Values that can hold a password (`http_proxy`, any `*password*`,
//! `*secret*` or `*token*` parameter) are sealed. The host's own paths,
//! listeners, names and ids are marked host-specific, and so is what this
//! session changed (`ALTER SESSION`) when only `V$PARAMETER` was readable.

use crate::jobs::{col, texts, Cells};
use crate::{db_code, err, quote};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};
use oracledb::Connection;
use std::collections::{HashMap, HashSet};

/// Rows read per dictionary query at most (a 23ai instance has ~570
/// parameters).
const MAX_ROWS: usize = 20_000;

/// A dictionary read: its rows, or what the server refused (no grant, a
/// column an older version lacks).
type Refusable = std::result::Result<Vec<Cells>, oracledb::Error>;

/// Runs `sql`; the server's refusals come back to the caller, a lost
/// connection is an error.
fn read(c: &Connection, sql: &str) -> Result<Refusable> {
    match texts(c, sql, &[], MAX_ROWS) {
        Ok(rows) => Ok(Ok(rows)),
        Err(e) if db_code(&e).is_some() => Ok(Err(e)),
        Err(e) => Err(err(e)),
    }
}

/// The first of `sqls` (newest columns first) that the server's version
/// knows: the next one is tried on ORA-00904 (invalid identifier).
fn read_first(c: &Connection, sqls: &[&str]) -> Result<Refusable> {
    let mut last = Ok(Vec::new());
    for sql in sqls {
        last = read(c, sql)?;
        match &last {
            Err(e) if db_code(e) == Some(904) => continue,
            _ => break,
        }
    }
    Ok(last)
}

/// The first line of a refusal, for a note.
fn why(e: &oracledb::Error) -> String {
    crate::jobs::first_line(e)
}

// ------------------------------------------------------------ classification

/// Parameters whose value is a list of quoted items (`V$SYSTEM_PARAMETER2`
/// has one row per item).
const LISTS: &[&str] = &[
    "control_files",
    "db_file_name_convert",
    "log_file_name_convert",
    "pdb_file_name_convert",
    "service_names",
    "utl_file_dir",
    "dispatchers",
    "connection_brokers",
    "event",
    "instance_groups",
    "plsql_ccflags",
];

/// Paths, listeners, names and ids of this host or instance: they differ
/// on every server by nature.
fn host_specific(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "control_files",
        "db_name",
        "db_unique_name",
        "db_domain",
        "instance_name",
        "instance_number",
        "service_names",
        "spfile",
        "ifile",
        "fal_server",
        "fal_client",
        "log_archive_config",
        "cluster_interconnects",
        "cdb_cluster_name",
        "cpu_count",
        "thread",
        "utl_file_dir",
        "wallet_root",
        "clonedb_dir",
        "db_flash_cache_file",
        "pmem_filestore",
        "kafka_config_file",
        "external_keystore_credential_location",
        "processor_group_name",
        "hi_shared_memory_address",
        "shared_memory_address",
        "smtp_out_server",
        "mfa_smtp_host",
        "mfa_smtp_port",
        "mfa_duo_api_host",
        "mfa_oma_iam_domain_url",
        "lock_name_space",
        "instance_groups",
        "parallel_instance_group",
        "tracefile_identifier",
        "dispatchers",
        "connection_brokers",
        "standby_pdb_source_file_directory",
        "standby_pdb_source_file_dblink",
        "global_db_name",
    ];
    let n = name.to_ascii_lowercase();
    NAMES.contains(&n.as_str())
        || (n.starts_with("log_archive_dest") && !n.starts_with("log_archive_dest_state"))
        || (n.ends_with("_dest") && n != "log_archive_min_succeed_dest")
        || n.starts_with("db_create_online_log_dest_")
        || n.starts_with("dg_broker_config_file")
        || n.ends_with("_file_name_convert")
        || n.ends_with("_listener")
        || n == "listener_networks"
}

/// Parameters that may hold a password, a key or a token.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // remote_login_passwordfile only says how the password file is used.
    n == "http_proxy"
        || (n.contains("password") && n != "remote_login_passwordfile")
        || n.contains("secret")
        || n.contains("token")
}

/// The unit of an integer parameter (`TYPE` 3) when its description gives
/// one; big integers (`TYPE` 6) are always bytes.
fn integer_unit(name: &str) -> Option<&'static str> {
    Some(match name {
        "db_block_size"
        | "sort_area_size"
        | "sort_area_retained_size"
        | "hash_area_size"
        | "bitmap_merge_area_size"
        | "create_bitmap_area_size"
        | "java_max_sessionspace_size"
        | "java_soft_sessionspace_limit"
        | "parallel_execution_message_size"
        | "object_cache_optimal_size" => "B",
        "archive_lag_target"
        | "ddl_lock_timeout"
        | "distributed_lock_timeout"
        | "fast_start_mttr_target"
        | "instance_abort_delay_time"
        | "log_checkpoint_timeout"
        | "resumable_timeout"
        | "undo_retention"
        | "standby_parse_limit_seconds" => "s",
        "db_flashback_retention_target"
        | "max_idle_time"
        | "max_idle_blocker_time"
        | "result_cache_remote_expiration" => "min",
        "control_file_record_keep_time" => "d",
        _ => return None,
    })
}

/// `V$SYSTEM_PARAMETER.TYPE` as the contract's kind.
fn kind(name: &str, ty: &str, enumerated: bool) -> Option<String> {
    Some(
        match ty.trim() {
            "1" => "bool",
            "3" | "6" => "integer",
            "2" if LISTS.contains(&name) => "list",
            "2" if enumerated => "enum",
            "2" | "4" => "string",
            _ => return None,
        }
        .into(),
    )
}

/// A value as the SPFILE and the instance may each write it, for telling
/// them apart: upper case, no blanks or quotes, sizes in bytes.
fn normalized(value: &str) -> String {
    value
        .split(',')
        .map(|item| {
            let item: String = item
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '\'' && *c != '"')
                .collect::<String>()
                .to_ascii_uppercase();
            size_bytes(&item).map_or(item, |b| b.to_string())
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// `512M`, `2G`… in bytes.
fn size_bytes(v: &str) -> Option<u128> {
    let (digits, factor) = match v.chars().last()? {
        'K' => (&v[..v.len() - 1], 1u128 << 10),
        'M' => (&v[..v.len() - 1], 1 << 20),
        'G' => (&v[..v.len() - 1], 1 << 30),
        'T' => (&v[..v.len() - 1], 1 << 40),
        'P' => (&v[..v.len() - 1], 1 << 50),
        _ => return None,
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u128>().ok().map(|n| n * factor)
}

/// The edition in a product or banner text.
fn edition_of(product: &str) -> Option<String> {
    for e in [
        "Enterprise Edition",
        "Standard Edition 2",
        "Standard Edition One",
        "Standard Edition",
        "Express Edition",
        "Personal Edition",
    ] {
        if product.contains(e) {
            return Some(e.into());
        }
    }
    product
        .split_whitespace()
        .any(|w| w == "Free")
        .then(|| "Free".into())
}

/// The release number in a `V$VERSION` banner (`… Release 19.0.0.0.0 -
/// Production`, `Version 19.21.0.0.0`).
fn banner_version(banner: &str) -> Option<String> {
    let words: Vec<&str> = banner.split_whitespace().collect();
    words
        .windows(2)
        .rev()
        .find(|w| w[0] == "Release" || w[0] == "Version")
        .map(|w| w[1].to_string())
}

// -------------------------------------------------------------------- reading

const PARAMETER_COLUMNS: [&str; 3] = [
    // 18c+: DEFAULT_VALUE.
    "name, type, value, display_value, default_value, isdefault, issys_modifiable, \
     ispdb_modifiable, ismodified, isadjusted, isdeprecated, isbasic, description, con_id",
    // 12c: multitenant, no DEFAULT_VALUE.
    "name, type, value, display_value, NULL, isdefault, issys_modifiable, \
     ispdb_modifiable, ismodified, isadjusted, isdeprecated, isbasic, description, con_id",
    // 11g.
    "name, type, value, display_value, NULL, isdefault, issys_modifiable, \
     NULL, ismodified, isadjusted, isdeprecated, isbasic, description, NULL",
];

/// The parameters from `view`, newest columns first.
fn parameters(c: &Connection, view: &str) -> Result<Refusable> {
    let sqls: Vec<String> = PARAMETER_COLUMNS
        .iter()
        .map(|cols| format!("SELECT {cols} FROM {view} ORDER BY name"))
        .collect();
    let sqls: Vec<&str> = sqls.iter().map(String::as_str).collect();
    read_first(c, &sqls)
}

/// The container the session is in: its id (`None` before 12c or in a
/// non-CDB's only container) and whether it's a PDB.
fn container(c: &Connection) -> Result<(Option<String>, bool)> {
    Ok(
        match read(c, "SELECT SYS_CONTEXT('USERENV', 'CON_ID') FROM dual")? {
            Ok(rows) => {
                let id = rows.first().and_then(|r| col(r, 0));
                let pdb = id
                    .as_deref()
                    .and_then(|i| i.trim().parse::<u32>().ok())
                    .is_some_and(|i| i > 2);
                (id, pdb)
            }
            Err(_) => (None, false),
        },
    )
}

/// Version and edition.
fn version(c: &Connection, out: &mut ServerSettings) -> Result<()> {
    let product = read_first(
        c,
        &[
            "SELECT product, version, version_full FROM product_component_version",
            "SELECT product, version, NULL FROM product_component_version",
        ],
    )?;
    let rows = product.unwrap_or_default();
    let row = rows
        .iter()
        .find(|r| col(r, 0).is_some_and(|p| p.contains("Database")))
        .or_else(|| rows.first());
    if let Some(r) = row {
        out.version = col(r, 2).or_else(|| col(r, 1)).unwrap_or_default();
        out.edition = col(r, 0).as_deref().and_then(edition_of);
    }
    if out.version.is_empty() || out.edition.is_none() {
        if let Ok(rows) = read(c, "SELECT banner FROM v$version")? {
            for banner in rows.iter().filter_map(|r| col(r, 0)) {
                if out.edition.is_none() {
                    out.edition = edition_of(&banner);
                }
                if out.version.is_empty() && banner.starts_with("Oracle") {
                    out.version = banner_version(&banner).unwrap_or_default();
                }
            }
        }
    }
    if out.version.is_empty() {
        out.notes.push(
            "No se pudo leer la versión de Oracle (PRODUCT_COMPONENT_VERSION, V$VERSION).".into(),
        );
    }
    // Autonomous Database (19c+ answers NULL elsewhere; older versions
    // refuse the parameter).
    if let Ok(rows) = read(
        c,
        "SELECT SYS_CONTEXT('USERENV', 'CLOUD_SERVICE') FROM dual",
    )? {
        if let Some(service) = rows.first().and_then(|r| col(r, 0)) {
            out.edition = Some(format!("Autonomous Database ({service})"));
            out.notes.push(
                "Autonomous Database administra la mayoría de los parámetros: solo algunos se \
                 cambian con ALTER SYSTEM."
                    .into(),
            );
        }
    }
    Ok(())
}

/// What the SPFILE holds for this container, by parameter: its items
/// joined in order. The instance's own entry (`SID`) wins over `*`.
fn spfile(c: &Connection) -> Result<Option<HashMap<String, String>>> {
    let sql = "SELECT name, sid, ordinal, value FROM v$spparameter \
               WHERE isspecified = 'TRUE' \
                 AND sid IN ('*', SYS_CONTEXT('USERENV', 'INSTANCE_NAME')) \
               ORDER BY name, CASE WHEN sid = '*' THEN 1 ELSE 0 END, ordinal";
    let Ok(rows) = read(c, sql)? else {
        return Ok(None);
    };
    let mut out: HashMap<String, (String, Vec<String>)> = HashMap::new();
    for r in rows {
        let (Some(name), Some(sid)) = (col(&r, 0), col(&r, 1)) else {
            continue;
        };
        let value = col(&r, 3).unwrap_or_default();
        let entry = out
            .entry(name.to_ascii_lowercase())
            .or_insert_with(|| (sid.clone(), Vec::new()));
        // Ordered instance-first: the `*` items of a parameter the
        // instance sets are skipped.
        if entry.0 == sid {
            entry.1.push(value);
        }
    }
    Ok(Some(
        out.into_iter()
            .map(|(name, (_, items))| (name, items.join(", ")))
            .collect(),
    ))
}

/// The configuration; `by_database`: a database was asked (see the
/// module's doc for what that brings).
pub(crate) fn read_settings(c: &Connection, by_database: bool) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    version(c, &mut out)?;
    let (con_id, in_pdb) = container(c)?;

    let mut session_view = false;
    let rows = match parameters(c, "v$system_parameter")? {
        Ok(rows) => rows,
        Err(e) => match parameters(c, "v$parameter")? {
            Ok(rows) => {
                session_view = true;
                out.notes.push(format!(
                    "Sin acceso a V$SYSTEM_PARAMETER ({}): los parámetros son los de esta sesión \
                     (V$PARAMETER). Para leer los de la instancia hace falta SELECT_CATALOG_ROLE.",
                    why(&e)
                ));
                rows
            }
            Err(e) => {
                out.notes.push(format!(
                    "No se pudieron leer los parámetros ({}): hace falta SELECT_CATALOG_ROLE o \
                     SELECT sobre V_$SYSTEM_PARAMETER.",
                    why(&e)
                ));
                Vec::new()
            }
        },
    };

    // Enumerations and their defaults.
    let mut valid: HashSet<String> = HashSet::new();
    let mut enum_default: HashMap<String, String> = HashMap::new();
    if let Ok(vv) = read(
        c,
        "SELECT name, value, isdefault FROM v$parameter_valid_values",
    )? {
        for r in vv {
            let Some(name) = col(&r, 0) else { continue };
            if col(&r, 2).as_deref() == Some("TRUE") {
                if let Some(v) = col(&r, 1) {
                    enum_default.insert(name.clone(), v);
                }
            }
            valid.insert(name);
        }
    }
    let sp = if rows.is_empty() { None } else { spfile(c)? };
    let uses_spfile = rows
        .iter()
        .any(|r| col(r, 0).as_deref() == Some("spfile") && col(r, 2).is_some());

    // One row per parameter: in a PDB (or from the root, which sees every
    // container's) the session's own container wins over 0 (inherited).
    let mut chosen: Vec<Cells> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for r in rows {
        let Some(name) = col(&r, 0) else { continue };
        let row_con = col(&r, 13);
        let own = row_con.is_some() && row_con == con_id;
        if row_con.as_deref().is_some_and(|x| x != "0") && !own {
            continue;
        }
        match at.get(&name) {
            Some(&i) if own => chosen[i] = r,
            Some(_) => {}
            None => {
                at.insert(name, chosen.len());
                chosen.push(r);
            }
        }
    }

    for r in chosen {
        let Some(name) = col(&r, 0) else { continue };
        let ty = col(&r, 1).unwrap_or_default();
        let value = col(&r, 2);
        let is_default = col(&r, 5).as_deref() == Some("TRUE");
        let sys_modifiable = col(&r, 6).unwrap_or_default();
        let pdb_modifiable = col(&r, 7).as_deref() == Some("TRUE");
        let modified = col(&r, 8).unwrap_or_default();
        let adjusted = col(&r, 9).as_deref() == Some("TRUE");
        let inherited = in_pdb && col(&r, 13).as_deref() == Some("0");
        let stored = sp.as_ref().and_then(|m| m.get(&name));
        // V$SYSTEM_PARAMETER says MODIFIED after an ALTER SYSTEM;
        // V$PARAMETER, after an ALTER SESSION (SYSTEM_MOD: ALTER SYSTEM).
        let source = if modified == "SYSTEM_MOD" || (!session_view && modified == "MODIFIED") {
            "ALTER SYSTEM"
        } else if modified == "MODIFIED" {
            "ALTER SESSION"
        } else if is_default {
            "default"
        } else if stored.is_some() {
            "SPFILE"
        } else if inherited {
            "CDB$ROOT"
        } else if in_pdb {
            "PDB"
        } else if adjusted {
            "adjusted"
        } else if uses_spfile {
            "instance"
        } else {
            "PFILE"
        };
        let default = col(&r, 4)
            .filter(|d| !(d == "NONE" && value.is_none()))
            .or_else(|| enum_default.get(&name).cloned())
            .or_else(|| is_default.then(|| value.clone()).flatten());
        let pending = stored
            .is_some_and(|s| normalized(s) != normalized(value.as_deref().unwrap_or_default()));
        let category = if col(&r, 10).as_deref() == Some("TRUE") {
            "Deprecated"
        } else if col(&r, 11).as_deref() == Some("TRUE") {
            "Basic"
        } else {
            "Advanced"
        };
        let mut setting = Setting {
            scope: if by_database && pdb_modifiable {
                SCOPE_DATABASE
            } else {
                SCOPE_SERVER
            }
            .into(),
            category: Some(category.into()),
            value,
            hash: None,
            unit: match ty.trim() {
                "6" => Some("B".into()),
                "3" => integer_unit(&name).map(str::to_string),
                _ => None,
            },
            kind: kind(&name, &ty, valid.contains(&name)),
            default,
            source: Some(source.into()),
            description: col(&r, 12),
            restart: match sys_modifiable.as_str() {
                "FALSE" => Some(true),
                "IMMEDIATE" | "DEFERRED" => Some(false),
                _ => None,
            },
            pending_restart: pending,
            read_only: name == "db_block_size",
            host_specific: host_specific(&name) || (session_view && modified == "MODIFIED"),
            name,
        };
        if secret(&setting.name) {
            setting.seal();
        }
        out.settings.push(setting);
    }
    if !uses_spfile && !out.settings.is_empty() && !session_view {
        out.notes.push(
            "La instancia arrancó con un PFILE (init.ora): ALTER SYSTEM … SCOPE=SPFILE no se \
             guarda; los parámetros se cambian en ese archivo."
                .into(),
        );
    }

    modes(c, &mut out)?;
    if by_database {
        database_properties(c, &mut out)?;
    }
    extensions(c, &mut out, by_database)?;
    Ok(out)
}

/// `V$DATABASE`'s archive log, force logging and flashback modes (the
/// CDB's in a multitenant database: server scope).
fn modes(c: &Connection, out: &mut ServerSettings) -> Result<()> {
    match read(
        c,
        "SELECT log_mode, force_logging, flashback_on FROM v$database",
    )? {
        Ok(rows) => {
            if let Some(r) = rows.first() {
                for (i, name, restart, description) in [
                    (
                        0,
                        "log_mode",
                        true,
                        "ARCHIVELOG or NOARCHIVELOG (V$DATABASE)",
                    ),
                    (
                        1,
                        "force_logging",
                        false,
                        "Redo for every change, NOLOGGING ignored (V$DATABASE)",
                    ),
                    (2, "flashback_on", false, "Flashback Database (V$DATABASE)"),
                ] {
                    out.settings.push(Setting {
                        category: Some("Database".into()),
                        kind: Some("enum".into()),
                        source: Some("V$DATABASE".into()),
                        description: Some(description.into()),
                        restart: Some(restart),
                        ..Setting::server(name, col(r, i))
                    });
                }
            }
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer los modos de la base (V$DATABASE: {}).",
            why(&e)
        )),
    }
    Ok(())
}

/// The database's own defaults (`DATABASE_PROPERTIES`, readable by
/// everyone): database scope.
fn database_properties(c: &Connection, out: &mut ServerSettings) -> Result<()> {
    /// (property, setting, kind, read only, description)
    const PROPERTIES: &[(&str, &str, &str, bool, &str)] = &[
        (
            "DEFAULT_PERMANENT_TABLESPACE",
            "default_permanent_tablespace",
            "string",
            false,
            "Default tablespace of new users",
        ),
        (
            "DEFAULT_TEMP_TABLESPACE",
            "default_temp_tablespace",
            "string",
            false,
            "Default temporary tablespace of new users",
        ),
        (
            "DEFAULT_EDITION",
            "default_edition",
            "string",
            false,
            "Default edition of new sessions",
        ),
        (
            "DEFAULT_TBS_TYPE",
            "default_tbs_type",
            "enum",
            false,
            "BIGFILE or SMALLFILE for new tablespaces",
        ),
        (
            "DBTIMEZONE",
            "dbtimezone",
            "string",
            false,
            "Database time zone",
        ),
        (
            "NLS_CHARACTERSET",
            "nls_characterset",
            "string",
            true,
            "Database character set",
        ),
        (
            "NLS_NCHAR_CHARACTERSET",
            "nls_nchar_characterset",
            "string",
            true,
            "National character set",
        ),
        (
            "GLOBAL_DB_NAME",
            "global_db_name",
            "string",
            false,
            "Global database name",
        ),
    ];
    match read(
        c,
        "SELECT property_name, property_value FROM database_properties",
    )? {
        Ok(rows) => {
            let values: HashMap<String, Option<String>> = rows
                .iter()
                .filter_map(|r| col(r, 0).map(|n| (n, col(r, 1))))
                .collect();
            for (property, name, kind, read_only, description) in PROPERTIES {
                let Some(value) = values.get(*property) else {
                    continue;
                };
                out.settings.push(Setting {
                    category: Some("Database".into()),
                    kind: Some((*kind).into()),
                    source: Some("DATABASE_PROPERTIES".into()),
                    description: Some((*description).into()),
                    restart: (*name == "dbtimezone").then_some(true).or(Some(false)),
                    read_only: *read_only,
                    host_specific: host_specific(name),
                    ..Setting::database(*name, value.clone())
                });
            }
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer las propiedades de la base (DATABASE_PROPERTIES: {}).",
            why(&e)
        )),
    }
    Ok(())
}

/// Options, registry components and SQL patches.
fn extensions(c: &Connection, out: &mut ServerSettings, by_database: bool) -> Result<()> {
    let local = if by_database {
        SCOPE_DATABASE
    } else {
        SCOPE_SERVER
    };
    match read(
        c,
        "SELECT parameter, value FROM v$option ORDER BY parameter",
    )? {
        Ok(rows) => {
            let mut seen = HashSet::new();
            for r in rows {
                let Some(name) = col(&r, 0) else { continue };
                if seen.insert(name.clone()) {
                    out.extensions.push(Extension {
                        scope: SCOPE_SERVER.into(),
                        name,
                        version: None,
                        kind: "option".into(),
                        status: col(&r, 1),
                    });
                }
            }
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer las opciones (V$OPTION: {}).",
            why(&e)
        )),
    }
    match read_first(
        c,
        &[
            "SELECT comp_id, version_full, version, status FROM dba_registry ORDER BY comp_id",
            "SELECT comp_id, NULL, version, status FROM dba_registry ORDER BY comp_id",
        ],
    )? {
        Ok(rows) => {
            for r in rows {
                let Some(name) = col(&r, 0) else { continue };
                out.extensions.push(Extension {
                    scope: local.into(),
                    name,
                    version: col(&r, 1).or_else(|| col(&r, 2)),
                    kind: "component".into(),
                    status: col(&r, 3),
                });
            }
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer los componentes (DBA_REGISTRY: {}): hace falta \
             SELECT_CATALOG_ROLE.",
            why(&e)
        )),
    }
    // The latest action on each patch; the ones still applied.
    let sql = "SELECT patch_id, description, action, status FROM dba_registry_sqlpatch \
               ORDER BY action_time";
    match read(c, sql)? {
        Ok(rows) => {
            let mut last: Vec<(String, Cells)> = Vec::new();
            for r in rows {
                let Some(id) = col(&r, 0) else { continue };
                last.retain(|(i, _)| *i != id);
                last.push((id, r));
            }
            for (id, r) in last {
                if col(&r, 2).as_deref() != Some("APPLY") {
                    continue;
                }
                let name = match col(&r, 1) {
                    Some(d) => format!("{id} {}", d.trim()),
                    None => id,
                };
                out.extensions.push(Extension {
                    scope: local.into(),
                    name,
                    version: None,
                    kind: "patch".into(),
                    status: col(&r, 3),
                });
            }
        }
        // Only with SELECT_CATALOG_ROLE too: DBA_REGISTRY's note says so.
        Err(e) => tracing::debug!("oracle settings: dba_registry_sqlpatch: {e}"),
    }
    Ok(())
}

// --------------------------------------------------------------------- script

/// A parameter name as `ALTER SYSTEM` takes it: hidden ones (`_x`) in
/// double quotes; `None` when it isn't a plain identifier.
fn parameter_name(name: &str) -> Option<String> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'));
    if !ok {
        return None;
    }
    Some(if name.starts_with('_') {
        format!("\"{name}\"")
    } else {
        name.to_string()
    })
}

/// A value for `ALTER SYSTEM SET … =`: numbers (with a size suffix too)
/// and booleans as they are, list items one by one in quotes, any other
/// text as one literal.
fn value_sql(name: &str, value: &str) -> String {
    let v = value.trim();
    if LISTS.contains(&name) {
        let items: Vec<String> = v
            .split(',')
            .map(str::trim)
            .filter(|i| !i.is_empty())
            .map(|i| dbine_driver::settings::quote(i.trim_matches('\'')))
            .collect();
        return if items.is_empty() {
            "''".into()
        } else {
            items.join(", ")
        };
    }
    let number = v.strip_prefix('-').unwrap_or(v);
    if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
        return v.to_string();
    }
    if size_bytes(&v.to_ascii_uppercase()).is_some() {
        return v.to_ascii_uppercase();
    }
    if v.eq_ignore_ascii_case("TRUE") || v.eq_ignore_ascii_case("FALSE") {
        return v.to_ascii_uppercase();
    }
    dbine_driver::settings::quote(value)
}

/// The statements that give the server and the database `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut restart = Vec::new();
    let mut reset = Vec::new();
    let mut parameters = false;
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER && c.scope != SCOPE_DATABASE {
            out.warnings.push(format!(
                "«{name}»: alcance «{}» desconocido: quedó afuera.",
                c.scope
            ));
            continue;
        }
        if let Some(done) = database_change(name, c.value.as_deref(), &mut out) {
            if done {
                continue;
            }
        } else {
            let Some(param) = parameter_name(name) else {
                out.warnings.push(format!(
                    "«{name}» no es un nombre de parámetro válido: quedó afuera."
                ));
                continue;
            };
            parameters = true;
            match &c.value {
                Some(value) => {
                    let scope = if c.restart == Some(true) {
                        restart.push(name.to_string());
                        "SPFILE"
                    } else {
                        "BOTH"
                    };
                    out.statements.push(format!(
                        "ALTER SYSTEM SET {param} = {} SCOPE={scope}",
                        value_sql(name, value)
                    ));
                }
                None => {
                    reset.push(name.to_string());
                    out.statements
                        .push(format!("ALTER SYSTEM RESET {param} SCOPE=SPFILE"));
                }
            }
        }
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Necesitan reiniciar la instancia para tomar efecto (se escriben con SCOPE=SPFILE): {}.",
            restart.join(", ")
        ));
    }
    if !reset.is_empty() {
        out.warnings.push(format!(
            "ALTER SYSTEM RESET quita el parámetro del SPFILE: vuelve a su valor por omisión al \
             reiniciar la instancia: {}.",
            reset.join(", ")
        ));
    }
    if parameters {
        out.warnings.push(
            "SCOPE=SPFILE y SCOPE=BOTH necesitan que la instancia haya arrancado con un SPFILE; \
             con un PFILE, los parámetros se cambian en init<SID>.ora. En una base multitenant, \
             los parámetros del servidor se cambian conectado a CDB$ROOT y los de la base, \
             conectado a su PDB. En Amazon RDS for Oracle se cambian desde los grupos de \
             parámetros, y en Autonomous Database solo algunos se pueden cambiar."
                .into(),
        );
    }
    extension_warnings(changes, &mut out);
    Ok(out)
}

/// The database's defaults and modes, which `ALTER DATABASE` changes:
/// `None` when `name` is an initialization parameter, `Some(true)` when
/// handled (a statement or a warning).
fn database_change(name: &str, value: Option<&str>, out: &mut SyncScript) -> Option<bool> {
    let known = matches!(
        name,
        "default_permanent_tablespace"
            | "default_temp_tablespace"
            | "default_edition"
            | "default_tbs_type"
            | "dbtimezone"
            | "global_db_name"
            | "nls_characterset"
            | "nls_nchar_characterset"
            | "log_mode"
            | "force_logging"
            | "flashback_on"
    );
    if !known {
        return None;
    }
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        out.warnings.push(format!(
            "«{name}» no tiene un valor por omisión al que volver: quedó afuera."
        ));
        return Some(true);
    };
    let upper = value.to_ascii_uppercase();
    let statement = match name {
        "default_permanent_tablespace" => Some(format!(
            "ALTER DATABASE DEFAULT TABLESPACE {}",
            quote(value)
        )),
        "default_temp_tablespace" => Some(format!(
            "ALTER DATABASE DEFAULT TEMPORARY TABLESPACE {}",
            quote(value)
        )),
        "default_edition" => Some(format!("ALTER DATABASE DEFAULT EDITION = {}", quote(value))),
        "default_tbs_type" if matches!(upper.as_str(), "BIGFILE" | "SMALLFILE") => {
            Some(format!("ALTER DATABASE SET DEFAULT {upper} TABLESPACE"))
        }
        "dbtimezone" => {
            out.warnings.push(
                "El huso horario de la base (dbtimezone) toma efecto al reiniciar, y ALTER \
                 DATABASE SET TIME_ZONE falla si hay columnas TIMESTAMP WITH LOCAL TIME ZONE con \
                 datos."
                    .into(),
            );
            Some(format!(
                "ALTER DATABASE SET TIME_ZONE = {}",
                dbine_driver::settings::quote(value)
            ))
        }
        "global_db_name"
            if value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$' | '#')) =>
        {
            Some(format!("ALTER DATABASE RENAME GLOBAL_NAME TO {value}"))
        }
        "force_logging" if upper == "YES" => Some("ALTER DATABASE FORCE LOGGING".into()),
        "force_logging" if upper == "NO" => Some("ALTER DATABASE NO FORCE LOGGING".into()),
        "flashback_on" if upper == "YES" => Some("ALTER DATABASE FLASHBACK ON".into()),
        "flashback_on" if upper == "NO" => Some("ALTER DATABASE FLASHBACK OFF".into()),
        "nls_characterset" | "nls_nchar_characterset" => {
            out.warnings.push(format!(
                "«{name}» no se cambia con una sentencia: se fija al crear la base y se migra \
                 con Database Migration Assistant for Unicode (DMU)."
            ));
            None
        }
        "log_mode" => {
            out.warnings.push(format!(
                "log_mode ({upper}) se cambia con la base montada: SHUTDOWN IMMEDIATE, STARTUP \
                 MOUNT, ALTER DATABASE {}, ALTER DATABASE OPEN (como SYSDBA): quedó afuera.",
                if upper == "NOARCHIVELOG" {
                    "NOARCHIVELOG"
                } else {
                    "ARCHIVELOG"
                }
            ));
            None
        }
        _ => {
            out.warnings.push(format!(
                "«{name}»: el valor «{value}» no se puede escribir: quedó afuera."
            ));
            None
        }
    };
    if let Some(s) = statement {
        out.statements.push(s);
    }
    Some(true)
}

/// Options, components and patches are installed outside SQL.
fn extension_warnings(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut by_kind: Vec<(&str, Vec<String>)> = Vec::new();
    for e in &changes.extensions {
        if !matches!(
            e.action.as_str(),
            EXTENSION_INSTALL | EXTENSION_UPDATE | EXTENSION_REMOVE
        ) {
            out.warnings.push(format!(
                "«{}»: acción «{}» desconocida: quedó afuera.",
                e.name, e.action
            ));
            continue;
        }
        let kind = e.kind.as_str();
        match by_kind.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, names)) => names.push(e.name.clone()),
            None => by_kind.push((kind, vec![e.name.clone()])),
        }
    }
    for (kind, names) in by_kind {
        let names = names.join(", ");
        out.warnings.push(match kind {
            "option" => format!(
                "Las opciones de Oracle (V$OPTION) se activan o desactivan en el servidor con \
                 chopt y reiniciando la instancia, no con SQL: quedaron afuera: {names}."
            ),
            "component" => format!(
                "Los componentes (DBA_REGISTRY) se instalan o quitan con DBCA o con los scripts \
                 de $ORACLE_HOME/rdbms/admin, no con una sentencia: quedaron afuera: {names}."
            ),
            "patch" => format!(
                "Los parches se aplican o se quitan en el servidor con OPatch y datapatch: \
                 quedaron afuera: {names}."
            ),
            _ => format!("Oracle no los instala con una sentencia: quedaron afuera: {names}."),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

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

    #[test]
    fn parameters_script() {
        let s = script(&SettingsChanges {
            database: Some("APP".into()),
            settings: vec![
                change(SCOPE_SERVER, "open_cursors", Some("500"), Some(false)),
                change(SCOPE_SERVER, "processes", Some("300"), Some(true)),
                change(
                    SCOPE_SERVER,
                    "optimizer_mode",
                    Some("FIRST_ROWS"),
                    Some(false),
                ),
                change(SCOPE_SERVER, "resource_limit", Some("true"), Some(false)),
                change(
                    SCOPE_SERVER,
                    "pga_aggregate_target",
                    Some("1G"),
                    Some(false),
                ),
                change(
                    SCOPE_SERVER,
                    "nls_date_format",
                    Some("YYYY-MM-DD'T'HH24"),
                    Some(false),
                ),
                change(
                    SCOPE_SERVER,
                    "control_files",
                    Some("/u01/a.ctl, /u02/b.ctl"),
                    Some(true),
                ),
                change(SCOPE_SERVER, "_hidden_thing", Some("1"), Some(false)),
                change(
                    SCOPE_DATABASE,
                    "job_queue_processes",
                    Some("20"),
                    Some(false),
                ),
                change(SCOPE_SERVER, "statistics_level", None, Some(false)),
                change(SCOPE_SERVER, "bad name; DROP", Some("1"), None),
                change("cluster", "x", Some("1"), None),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET open_cursors = 500 SCOPE=BOTH",
                "ALTER SYSTEM SET processes = 300 SCOPE=SPFILE",
                "ALTER SYSTEM SET optimizer_mode = 'FIRST_ROWS' SCOPE=BOTH",
                "ALTER SYSTEM SET resource_limit = TRUE SCOPE=BOTH",
                "ALTER SYSTEM SET pga_aggregate_target = 1G SCOPE=BOTH",
                "ALTER SYSTEM SET nls_date_format = 'YYYY-MM-DD''T''HH24' SCOPE=BOTH",
                "ALTER SYSTEM SET control_files = '/u01/a.ctl', '/u02/b.ctl' SCOPE=SPFILE",
                "ALTER SYSTEM SET \"_hidden_thing\" = 1 SCOPE=BOTH",
                "ALTER SYSTEM SET job_queue_processes = 20 SCOPE=BOTH",
                "ALTER SYSTEM RESET statistics_level SCOPE=SPFILE",
            ]
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("reiniciar") && w.contains("processes, control_files")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("RESET") && w.contains("statistics_level")));
        assert!(s.warnings.iter().any(|w| w.contains("bad name; DROP")));
        assert!(s.warnings.iter().any(|w| w.contains("«cluster»")));
        assert!(s.warnings.iter().any(|w| w.contains("CDB$ROOT")));
    }

    #[test]
    fn database_defaults_and_modes_script() {
        let s = script(&SettingsChanges {
            database: Some("APP".into()),
            settings: vec![
                change(
                    SCOPE_DATABASE,
                    "default_permanent_tablespace",
                    Some("USERS"),
                    Some(false),
                ),
                change(
                    SCOPE_DATABASE,
                    "default_temp_tablespace",
                    Some("TEMP"),
                    Some(false),
                ),
                change(
                    SCOPE_DATABASE,
                    "default_edition",
                    Some("ORA$BASE"),
                    Some(false),
                ),
                change(
                    SCOPE_DATABASE,
                    "default_tbs_type",
                    Some("smallfile"),
                    Some(false),
                ),
                change(SCOPE_DATABASE, "dbtimezone", Some("+00:00"), Some(true)),
                change(
                    SCOPE_DATABASE,
                    "global_db_name",
                    Some("SALES.EXAMPLE.COM"),
                    Some(false),
                ),
                change(SCOPE_DATABASE, "nls_characterset", Some("AL32UTF8"), None),
                change(SCOPE_SERVER, "force_logging", Some("YES"), Some(false)),
                change(SCOPE_SERVER, "flashback_on", Some("NO"), Some(false)),
                change(SCOPE_SERVER, "log_mode", Some("ARCHIVELOG"), Some(true)),
                change(SCOPE_DATABASE, "default_edition", None, Some(false)),
                change(
                    SCOPE_DATABASE,
                    "global_db_name",
                    Some("x; DROP"),
                    Some(false),
                ),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER DATABASE DEFAULT TABLESPACE \"USERS\"",
                "ALTER DATABASE DEFAULT TEMPORARY TABLESPACE \"TEMP\"",
                "ALTER DATABASE DEFAULT EDITION = \"ORA$BASE\"",
                "ALTER DATABASE SET DEFAULT SMALLFILE TABLESPACE",
                "ALTER DATABASE SET TIME_ZONE = '+00:00'",
                "ALTER DATABASE RENAME GLOBAL_NAME TO SALES.EXAMPLE.COM",
                "ALTER DATABASE FORCE LOGGING",
                "ALTER DATABASE FLASHBACK OFF",
            ]
        );
        for needle in [
            "DMU",
            "STARTUP MOUNT",
            "TIME ZONE",
            "«default_edition» no tiene",
            "«x; DROP»",
        ] {
            assert!(
                s.warnings.iter().any(|w| w.contains(needle)),
                "{needle}: {:?}",
                s.warnings
            );
        }
        // No initialization parameter: no SPFILE warning.
        assert!(!s.warnings.iter().any(|w| w.contains("SCOPE=SPFILE y")));
    }

    #[test]
    fn extensions_only_warn() {
        let ext = |name: &str, kind: &str, action: &str| ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: kind.into(),
            version: None,
            action: action.into(),
        };
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![],
            extensions: vec![
                ext("Partitioning", "option", EXTENSION_INSTALL),
                ext("JAVAVM", "component", EXTENSION_INSTALL),
                ext("OLS", "component", EXTENSION_REMOVE),
                ext(
                    "35643107 Database Release Update",
                    "patch",
                    EXTENSION_UPDATE,
                ),
                ext("x", "option", "upgrade"),
            ],
        })
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("chopt") && w.contains("Partitioning")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("DBCA") && w.contains("JAVAVM, OLS")));
        assert!(s.warnings.iter().any(|w| w.contains("datapatch")));
        assert!(s.warnings.iter().any(|w| w.contains("«upgrade»")));
    }

    #[test]
    fn classifies_parameters() {
        assert!(host_specific("control_files"));
        assert!(host_specific("log_archive_dest_2"));
        assert!(!host_specific("log_archive_dest_state_2"));
        assert!(host_specific("audit_file_dest"));
        assert!(!host_specific("log_archive_min_succeed_dest"));
        assert!(!host_specific("db_recovery_file_dest_size"));
        assert!(host_specific("db_recovery_file_dest"));
        assert!(host_specific("local_listener"));
        assert!(host_specific("db_file_name_convert"));
        assert!(!host_specific("open_cursors"));
        assert!(secret("http_proxy"));
        assert!(!secret("remote_login_passwordfile"));
        assert!(!secret("open_cursors"));
        assert_eq!(kind("open_cursors", "3", false).as_deref(), Some("integer"));
        assert_eq!(kind("sga_target", "6", false).as_deref(), Some("integer"));
        assert_eq!(kind("resource_limit", "1", false).as_deref(), Some("bool"));
        assert_eq!(kind("optimizer_mode", "2", true).as_deref(), Some("enum"));
        assert_eq!(kind("control_files", "2", false).as_deref(), Some("list"));
        assert_eq!(
            kind("nls_date_format", "2", false).as_deref(),
            Some("string")
        );
        assert_eq!(integer_unit("undo_retention"), Some("s"));
        assert_eq!(integer_unit("open_cursors"), None);
    }

    #[test]
    fn spfile_and_instance_values_compare() {
        assert_eq!(normalized("1G"), normalized("1073741824"));
        assert_eq!(
            normalized("'/a.ctl', '/b.ctl'"),
            normalized("/a.ctl, /b.ctl")
        );
        assert_eq!(normalized("true"), normalized("TRUE"));
        assert_ne!(normalized("300"), normalized("200"));
        assert_eq!(size_bytes("512M"), Some(512 << 20));
        assert_eq!(size_bytes("M"), None);
        assert_eq!(size_bytes("ALL_ROWS"), None);
    }

    #[test]
    fn editions_and_versions() {
        assert_eq!(
            edition_of("Oracle Database 19c Enterprise Edition ").as_deref(),
            Some("Enterprise Edition")
        );
        assert_eq!(
            edition_of("Oracle Database 19c Standard Edition 2 Release 19.0.0.0.0 - Production")
                .as_deref(),
            Some("Standard Edition 2")
        );
        assert_eq!(
            edition_of("Oracle AI Database 26ai Free").as_deref(),
            Some("Free")
        );
        assert_eq!(
            edition_of("Oracle Database 21c Express Edition Release 21.0.0.0.0").as_deref(),
            Some("Express Edition")
        );
        assert_eq!(edition_of("PL/SQL Release 11.2.0.4.0 - Production"), None);
        assert_eq!(
            banner_version(
                "Oracle Database 11g Enterprise Edition Release 11.2.0.4.0 - 64bit Production"
            )
            .as_deref(),
            Some("11.2.0.4.0")
        );
    }

    #[test]
    fn names_and_values() {
        assert_eq!(
            parameter_name("open_cursors").as_deref(),
            Some("open_cursors")
        );
        assert_eq!(parameter_name("_x").as_deref(), Some("\"_x\""));
        assert_eq!(parameter_name("a b"), None);
        assert_eq!(parameter_name(""), None);
        assert_eq!(value_sql("open_cursors", "-1"), "-1");
        assert_eq!(value_sql("recyclebin", "on"), "'on'");
        assert_eq!(value_sql("service_names", ""), "''");
    }
}
