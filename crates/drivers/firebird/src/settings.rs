//! "Comparar configuración" (docs/config-compare.md) on Firebird:
//!
//! - **Server:** `RDB$CONFIG` (Firebird 4+): every parameter of
//!   `firebird.conf` in effect for the connected database (with its
//!   `databases.conf` overrides), its default and the file that set it.
//!   Firebird has no SQL that changes them: they're edited in those files
//!   and take effect at the next server start (or the database's next
//!   first attachment). Before Firebird 4 nothing exposes them: a note.
//!   Only SYSDBA, RDB$ADMIN and the database's owner see its rows.
//! - **Database:** the connected database's own properties (`MON$DATABASE`,
//!   `RDB$DATABASE`, `RDB$PUBLICATIONS`): page size, dialect, ODS, buffers,
//!   sweep interval, forced writes, read-only, reserve space, replica mode,
//!   encryption, default character set, linger, default SQL SECURITY and
//!   the replication publication.
//! - **Extensions:** the external modules the database's functions and
//!   procedures use (UDR, Firebird 3+) and the legacy UDF libraries.
//! - **Script:** `ALTER DATABASE` for what it changes (character set,
//!   linger, SQL SECURITY, publication, see `properties`); warnings naming
//!   `firebird.conf` / `databases.conf` and the `gfix` switch for the rest.
//!
//! Every read runs in a short read-only transaction of its own, as the
//! monitor's: the session's transaction is left alone.

use crate::{err, int, text, Conn};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};
use rsfbclient_core::{
    Column, Dialect, FbError, FirebirdClientSqlOps, FreeStmtOp, SqlType, TrDataAccessMode,
    TrIsolationLevel, TrLockResolution, TrOp, TransactionConfiguration,
};
use std::collections::BTreeMap;

type Rows = Vec<Vec<Column>>;

/// Runs each of `queries` in one read-only transaction: the server's
/// refusal of one (an unknown table on an older version) comes back as its
/// message; a lost connection is an error.
fn read_all(c: &mut Conn, queries: &[&str]) -> Result<Vec<std::result::Result<Rows, String>>> {
    let conf = TransactionConfiguration {
        data_access: TrDataAccessMode::ReadOnly,
        isolation: TrIsolationLevel::Concurrency,
        lock_resolution: TrLockResolution::NoWait,
    };
    let mut tr = c.client.begin_transaction(&mut c.db, conf).map_err(err)?;
    let mut out = Vec::new();
    for sql in queries {
        let res = (|| {
            let (_, mut stmt) = c
                .client
                .prepare_statement(&mut c.db, &mut tr, Dialect::D3, sql)?;
            let rows = (|| {
                c.client.execute(&mut c.db, &mut tr, &mut stmt, vec![])?;
                let mut rows = Vec::new();
                while let Some(row) = c.client.fetch(&mut c.db, &mut tr, &mut stmt)? {
                    rows.push(row);
                }
                Ok(rows)
            })();
            let _ = c.client.free_statement(&mut stmt, FreeStmtOp::Drop);
            rows
        })();
        match res {
            Ok(rows) => out.push(Ok(rows)),
            Err(e @ FbError::Io(_)) => return Err(err(e)),
            Err(e) => out.push(Err(crate::message(&e))),
        }
    }
    let _ = c.client.transaction_operation(&mut tr, TrOp::Commit);
    Ok(out)
}

/// A cell as text: booleans as `true` / `false`, blanks as none.
fn cell(r: &[Column], i: usize) -> Option<String> {
    let c = r.get(i)?;
    match &c.value {
        SqlType::Boolean(b) => Some(b.to_string()),
        _ => text(c)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    }
}

/// A cell as text, keeping an empty string (RDB$CONFIG says `''` for a
/// parameter set to nothing, NULL for one without a value).
fn raw(r: &[Column], i: usize) -> Option<String> {
    r.get(i).and_then(text).map(|s| s.trim().to_string())
}

fn number(r: &[Column], i: usize) -> Option<i64> {
    r.get(i).and_then(int)
}

// ------------------------------------------------------------ classification

/// Parameters whose value is a comma-separated list of plugins.
const LISTS: &[&str] = &[
    "Providers",
    "AuthServer",
    "AuthClient",
    "UserManager",
    "WireCryptPlugin",
    "KeyHolderPlugin",
    "TracePlugin",
    "CryptPlugin",
];

/// Parameters with a fixed set of values.
const ENUMS: &[&str] = &[
    "ServerMode",
    "GCPolicy",
    "WireCrypt",
    "DataTypeCompatibility",
];

/// Ports, addresses, paths and pipes of this host.
const HOST_SPECIFIC: &[&str] = &[
    "RemoteServiceName",
    "RemoteServicePort",
    "RemoteAuxPort",
    "RemoteBindAddress",
    "RemotePipeName",
    "IpcName",
    "TempDirectories",
    "TempTableDirectory",
    "SecurityDatabase",
    "AuditTraceConfigFile",
    "OutputRedirectionFile",
    "CpuAffinityMask",
    "RootDirectory",
];

/// The unit of a parameter, from Firebird's `firebird.conf` comments.
fn unit(name: &str) -> Option<&'static str> {
    Some(match name {
        "TempBlockSize"
        | "TempCacheLimit"
        | "LockMemSize"
        | "EventMemSize"
        | "DatabaseGrowthIncrement"
        | "ClientBatchBuffer"
        | "SnapshotsMemSize"
        | "TipCacheBlockSize"
        | "MaxStatementCacheSize"
        | "TcpRemoteBufferSize"
        | "InlineSortThreshold"
        | "SortMemBlockSize"
        | "SortMemUpperLimit" => "B",
        "ConnectionTimeout"
        | "DummyPacketInterval"
        | "DeadlockTimeout"
        | "MaxUnflushedWriteTime"
        | "StatementTimeout"
        | "OnDisconnectTriggerTimeout"
        | "ExtConnPoolLifeTime" => "s",
        "ConnectionIdleTimeout" => "min",
        "MaxUserTraceLogSize" => "MB",
        _ => return None,
    })
}

/// The kind of a parameter: by name for lists and enumerations, else by
/// what its value (or default) looks like.
fn kind(name: &str, value: Option<&str>, default: Option<&str>) -> Option<String> {
    if LISTS.contains(&name) {
        return Some("list".into());
    }
    if ENUMS.contains(&name) {
        return Some("enum".into());
    }
    let v = value.or(default)?.trim();
    Some(
        if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
            "bool"
        } else if !v.is_empty()
            && v.trim_start_matches('-')
                .chars()
                .all(|c| c.is_ascii_digit())
        {
            "integer"
        } else {
            "string"
        }
        .into(),
    )
}

/// The file that set a parameter, without its folder (the folder is this
/// host's).
fn source_file(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

// -------------------------------------------------------------------- reading

const VERSION: &str = "SELECT RDB$GET_CONTEXT('SYSTEM', 'ENGINE_VERSION') FROM RDB$DATABASE";

const CONFIG: &str =
    "SELECT TRIM(RDB$CONFIG_NAME), RDB$CONFIG_VALUE, RDB$CONFIG_DEFAULT, RDB$CONFIG_IS_SET, \
     RDB$CONFIG_SOURCE FROM RDB$CONFIG ORDER BY RDB$CONFIG_ID";

/// MON$DATABASE's facts every version since 2.1 has.
const MON: &str = "SELECT MON$PAGE_SIZE, MON$SQL_DIALECT, MON$ODS_MAJOR || '.' || MON$ODS_MINOR, \
     MON$PAGE_BUFFERS, MON$SWEEP_INTERVAL, MON$FORCED_WRITES, MON$READ_ONLY, MON$RESERVE_SPACE \
     FROM MON$DATABASE";

/// Firebird 3+: encryption.
const MON3: &str = "SELECT MON$CRYPT_STATE FROM MON$DATABASE";
/// Firebird 4+: replica mode.
const MON4: &str = "SELECT MON$REPLICA_MODE FROM MON$DATABASE";
const CHARSET: &str = "SELECT TRIM(RDB$CHARACTER_SET_NAME) FROM RDB$DATABASE";
/// Firebird 3+.
const LINGER: &str = "SELECT COALESCE(RDB$LINGER, 0) FROM RDB$DATABASE";
/// Firebird 4+.
const SQL_SECURITY: &str =
    "SELECT CASE WHEN RDB$SQL_SECURITY THEN 'DEFINER' ELSE 'INVOKER' END FROM RDB$DATABASE";
/// Firebird 4+.
const PUBLICATION: &str = "SELECT RDB$ACTIVE_FLAG, RDB$AUTO_ENABLE FROM RDB$PUBLICATIONS \
     WHERE RDB$PUBLICATION_NAME = 'RDB$DEFAULT'";
/// Firebird 3+: the UDR modules (`module!entry!info`) and the legacy UDF
/// libraries.
const MODULES: &str = "SELECT DISTINCT 'UDR', TRIM(RDB$ENTRYPOINT) FROM RDB$FUNCTIONS \
     WHERE RDB$ENGINE_NAME = 'UDR' AND RDB$ENTRYPOINT IS NOT NULL \
     UNION SELECT DISTINCT 'UDR', TRIM(RDB$ENTRYPOINT) FROM RDB$PROCEDURES \
     WHERE RDB$ENGINE_NAME = 'UDR' AND RDB$ENTRYPOINT IS NOT NULL \
     UNION SELECT DISTINCT 'UDF', TRIM(RDB$MODULE_NAME) FROM RDB$FUNCTIONS \
     WHERE RDB$LEGACY_FLAG = 1 AND RDB$MODULE_NAME IS NOT NULL";
/// Before Firebird 3: UDF libraries only.
const MODULES_25: &str = "SELECT DISTINCT 'UDF', TRIM(RDB$MODULE_NAME) FROM RDB$FUNCTIONS \
     WHERE RDB$MODULE_NAME IS NOT NULL";

/// What [`read`]'s queries brought, in order.
const QUERIES: [&str; 11] = [
    VERSION,
    CONFIG,
    MON,
    MON3,
    MON4,
    CHARSET,
    LINGER,
    SQL_SECURITY,
    PUBLICATION,
    MODULES,
    MODULES_25,
];

pub(crate) fn read(c: &mut Conn, by_database: bool) -> Result<ServerSettings> {
    let mut res = read_all(c, &QUERIES)?.into_iter();
    let mut next = || res.next().unwrap_or_else(|| Err(String::new()));
    let mut out = ServerSettings::default();

    match next() {
        Ok(rows) => out.version = rows.first().and_then(|r| cell(r, 0)).unwrap_or_default(),
        Err(e) => out
            .notes
            .push(format!("No se pudo leer la versión de Firebird: {e}")),
    }
    match next() {
        Ok(rows) if rows.is_empty() => out.notes.push(
            "RDB$CONFIG no devolvió filas: la configuración del servidor solo la ven SYSDBA, \
             RDB$ADMIN y el dueño de la base."
                .into(),
        ),
        Ok(rows) => {
            for r in rows {
                let Some(name) = cell(&r, 0) else { continue };
                let value = raw(&r, 1);
                let default = raw(&r, 2);
                let is_set = cell(&r, 3).as_deref() == Some("true");
                let source = match raw(&r, 4).filter(|s| !s.is_empty()) {
                    Some(file) => source_file(&file),
                    None if is_set => "firebird.conf".into(),
                    None => "default".into(),
                };
                out.settings.push(Setting {
                    category: Some(
                        if source.eq_ignore_ascii_case("databases.conf") {
                            "databases.conf"
                        } else {
                            "firebird.conf"
                        }
                        .into(),
                    ),
                    unit: unit(&name).map(str::to_string),
                    kind: kind(&name, value.as_deref(), default.as_deref()),
                    default,
                    source: Some(source),
                    // Read at the server's start, or at the database's first
                    // attachment.
                    restart: Some(true),
                    host_specific: HOST_SPECIFIC.contains(&name.as_str()),
                    ..Setting::server(name, value)
                });
            }
        }
        Err(e) => out.notes.push(format!(
            "Firebird {} no expone su configuración por SQL (RDB$CONFIG existe desde Firebird \
             4.0): {e}",
            if out.version.is_empty() {
                "anterior a 4.0"
            } else {
                out.version.as_str()
            }
        )),
    }

    let mon = next();
    let (mon3, mon4) = (next(), next());
    let (charset, linger, security, publication) = (next(), next(), next(), next());
    let (modules, modules_25) = (next(), next());
    if !by_database {
        return Ok(out);
    }
    database(
        &mut out,
        DatabaseRows {
            mon,
            mon3,
            mon4,
            charset,
            linger,
            security,
            publication,
        },
    );
    let modules = match (modules, modules_25) {
        (Ok(rows), _) => Ok(rows),
        (Err(_), r) => r,
    };
    match modules {
        Ok(rows) => {
            let mut seen = std::collections::BTreeSet::new();
            for r in rows {
                let (Some(kind), Some(entry)) = (cell(&r, 0), cell(&r, 1)) else {
                    continue;
                };
                // A UDR's entry point is `module!function[!info]`.
                let module = entry
                    .split('!')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if !module.is_empty() && seen.insert((kind.clone(), module.clone())) {
                    out.extensions.push(Extension {
                        scope: SCOPE_DATABASE.into(),
                        name: module,
                        version: None,
                        kind: if kind == "UDR" { "module" } else { "UDF" }.into(),
                        status: None,
                    });
                }
            }
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer los módulos externos de la base: {e}"
        )),
    }
    Ok(out)
}

/// The rows of the database's properties.
struct DatabaseRows {
    mon: std::result::Result<Rows, String>,
    mon3: std::result::Result<Rows, String>,
    mon4: std::result::Result<Rows, String>,
    charset: std::result::Result<Rows, String>,
    linger: std::result::Result<Rows, String>,
    security: std::result::Result<Rows, String>,
    publication: std::result::Result<Rows, String>,
}

/// A database property: (name, value, kind, unit, read only, description).
type Property = (
    &'static str,
    Option<String>,
    &'static str,
    Option<&'static str>,
    bool,
    &'static str,
);

fn database(out: &mut ServerSettings, rows: DatabaseRows) {
    let first =
        |r: &std::result::Result<Rows, String>| r.as_ref().ok().and_then(|r| r.first().cloned());
    let flag = |v: Option<i64>| v.map(|n| (n != 0).to_string());
    let mut props: Vec<Property> = Vec::new();
    match &rows.mon {
        Ok(_) => {
            let m = first(&rows.mon).unwrap_or_default();
            props.extend([
                (
                    "page_size",
                    number(&m, 0).map(|n| n.to_string()),
                    "integer",
                    Some("B"),
                    true,
                    "Page size, fixed when the database is created",
                ),
                (
                    "sql_dialect",
                    number(&m, 1).map(|n| n.to_string()),
                    "integer",
                    None,
                    false,
                    "SQL dialect",
                ),
                (
                    "ods_version",
                    cell(&m, 2),
                    "string",
                    None,
                    true,
                    "On-disk structure version",
                ),
                (
                    "page_buffers",
                    number(&m, 3).map(|n| n.to_string()),
                    "integer",
                    None,
                    false,
                    "Page cache of the database (0: DefaultDbCachePages)",
                ),
                (
                    "sweep_interval",
                    number(&m, 4).map(|n| n.to_string()),
                    "integer",
                    None,
                    false,
                    "Transactions between automatic sweeps (0: off)",
                ),
                (
                    "forced_writes",
                    flag(number(&m, 5)),
                    "bool",
                    None,
                    false,
                    "Synchronous writes",
                ),
                (
                    "read_only",
                    flag(number(&m, 6)),
                    "bool",
                    None,
                    false,
                    "The database is read-only",
                ),
                (
                    "reserve_space",
                    flag(number(&m, 7)),
                    "bool",
                    None,
                    false,
                    "Space reserved on data pages for back versions",
                ),
            ]);
        }
        Err(e) => out.notes.push(format!("No se pudo leer MON$DATABASE: {e}")),
    }
    if let Some(r) = first(&rows.mon3) {
        let state = number(&r, 0).map(|n| {
            match n {
                0 => "not encrypted",
                1 => "encrypted",
                2 => "decrypting",
                3 => "encrypting",
                _ => "unknown",
            }
            .to_string()
        });
        props.push((
            "crypt_state",
            state,
            "enum",
            None,
            false,
            "Database encryption",
        ));
    }
    if let Some(r) = first(&rows.mon4) {
        let mode = number(&r, 0).map(|n| {
            match n {
                0 => "none",
                1 => "read-only",
                2 => "read-write",
                _ => "unknown",
            }
            .to_string()
        });
        props.push(("replica_mode", mode, "enum", None, false, "Replica mode"));
    }
    if let Some(r) = first(&rows.charset) {
        props.push((
            "default_character_set",
            cell(&r, 0).or(Some("NONE".into())),
            "string",
            None,
            false,
            "Default character set",
        ));
    }
    if let Some(r) = first(&rows.linger) {
        props.push((
            "linger",
            number(&r, 0).map(|n| n.to_string()),
            "integer",
            Some("s"),
            false,
            "Seconds the database stays open after its last attachment",
        ));
    }
    if let Some(r) = first(&rows.security) {
        props.push((
            "default_sql_security",
            cell(&r, 0),
            "enum",
            None,
            false,
            "Default SQL SECURITY of new objects",
        ));
    }
    if rows.publication.is_ok() {
        let r = first(&rows.publication);
        let on = |i: usize| {
            Some(r.as_ref().and_then(|r| number(r, i)) == Some(1)).map(|b| b.to_string())
        };
        props.push((
            "publication",
            on(0),
            "bool",
            None,
            false,
            "Replication publication enabled",
        ));
        props.push((
            "publication_include_all",
            on(1),
            "bool",
            None,
            false,
            "New tables join the publication",
        ));
    }
    for (name, value, kind, unit, read_only, description) in props {
        out.settings.push(Setting {
            category: Some("Database".into()),
            kind: Some(kind.into()),
            unit: unit.map(str::to_string),
            source: Some("database".into()),
            description: Some(description.into()),
            restart: Some(false),
            read_only,
            ..Setting::database(name, value)
        });
    }
}

// --------------------------------------------------------------------- script

/// The `gfix` switch that sets a database property: `None` when gfix
/// doesn't set it, `Some(Err(warning))` when the value isn't one it takes.
/// The command is for a terminal and the value comes from another server:
/// only numbers and fixed words go in.
fn gfix(name: &str, value: &str) -> Option<std::result::Result<String, String>> {
    let value = value.trim();
    let yes = matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "1" | "on" | "yes"
    );
    let number = |switch: &str| match value.parse::<u32>() {
        Ok(n) => Ok(format!("gfix -{switch} {n}")),
        Err(_) => Err(format!(
            "«{name}»: gfix necesita un número entero: quedó afuera."
        )),
    };
    Some(Ok(match name {
        "sql_dialect" => match value {
            "1" | "3" => format!("gfix -sql_dialect {value}"),
            _ => {
                return Some(Err(
                    "«sql_dialect»: gfix necesita 1 o 3: quedó afuera.".into()
                ))
            }
        },
        "page_buffers" => return Some(number("buffers")),
        "sweep_interval" => return Some(number("housekeeping")),
        "forced_writes" => format!("gfix -write {}", if yes { "sync" } else { "async" }),
        "read_only" => format!(
            "gfix -mode {}",
            if yes { "read_only" } else { "read_write" }
        ),
        "reserve_space" => format!("gfix -use {}", if yes { "reserve" } else { "full" }),
        "replica_mode" => format!(
            "gfix -replica {}",
            match value {
                "read-only" => "read_only",
                "read-write" => "read_write",
                _ => "none",
            }
        ),
        _ => return None,
    }))
}

/// The statements that give the server and the database `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut files: Vec<String> = Vec::new();
    let mut gfixes: Vec<String> = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => files.push(match &c.value {
                Some(v) => format!("{name} = {v}"),
                None => format!("{name} (comentada: valor por omisión)"),
            }),
            SCOPE_DATABASE => {
                // properties' keys for what ALTER DATABASE changes.
                let key = match name {
                    "default_character_set" => Some("charset"),
                    "linger" => Some("linger"),
                    "default_sql_security" => Some("sql_security"),
                    "publication" => Some("publication"),
                    "publication_include_all" => Some("publication_all"),
                    _ => None,
                };
                if let Some(key) = key {
                    let value = c.value.clone().unwrap_or_else(|| {
                        match key {
                            "charset" => "NONE",
                            "sql_security" => "INVOKER",
                            "linger" => "0",
                            _ => "false",
                        }
                        .into()
                    });
                    let one = BTreeMap::from([(key.to_string(), value)]);
                    match crate::properties::alter(&one) {
                        // The app joins the statements with blank lines and
                        // splits the tab on `;`.
                        Ok(statements) => out
                            .statements
                            .extend(statements.into_iter().map(|s| format!("{s};"))),
                        Err(e) => {
                            let why = match e {
                                dbine_driver::Error::Query(m) => m,
                                other => other.to_string(),
                            };
                            out.warnings.push(format!("«{name}»: {why}: quedó afuera."));
                        }
                    }
                    continue;
                }
                match (name, c.value.as_deref()) {
                    ("page_size" | "ods_version", _) => out.warnings.push(format!(
                        "«{name}» se fija al crear la base: cambia solo con un backup y restore \
                         (gbak): quedó afuera."
                    )),
                    ("crypt_state", _) => out.warnings.push(
                        "El cifrado se cambia con ALTER DATABASE ENCRYPT WITH / DECRYPT, con el \
                         plugin de cifrado y su clave configurados en el servidor: quedó afuera."
                            .into(),
                    ),
                    (_, Some(v)) => match gfix(name, v) {
                        Some(Ok(cmd)) => gfixes.push(cmd),
                        Some(Err(warning)) => out.warnings.push(warning),
                        None => out.warnings.push(format!(
                            "«{name}» no es una propiedad de la base que Firebird cambie: quedó \
                             afuera."
                        )),
                    },
                    (_, None) => out.warnings.push(format!(
                        "«{name}» no tiene un valor por omisión al que volver: quedó afuera."
                    )),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !files.is_empty() {
        out.warnings.push(format!(
            "Firebird no cambia su configuración por SQL: se edita en firebird.conf (o, para una \
             base, en su entrada de databases.conf) y toma efecto al reiniciar el servidor (o al \
             abrir de nuevo la base): {}.",
            files.join("; ")
        ));
    }
    if !gfixes.is_empty() {
        out.warnings.push(format!(
            "Estas propiedades de la base se cambian con gfix (o la API de servicios), con la ruta \
             de la base y un usuario SYSDBA: {}.",
            gfixes.join("; ")
        ));
    }
    let mut modules = Vec::new();
    for e in &changes.extensions {
        if matches!(
            e.action.as_str(),
            EXTENSION_INSTALL | EXTENSION_UPDATE | EXTENSION_REMOVE
        ) {
            modules.push(e.name.clone());
        } else {
            out.warnings.push(format!(
                "«{}»: acción «{}» desconocida: quedó afuera.",
                e.name, e.action
            ));
        }
    }
    if !modules.is_empty() {
        out.warnings.push(format!(
            "Los módulos externos se copian a la carpeta plugins/udr (o UDF) del servidor y se \
             declaran con CREATE FUNCTION / PROCEDURE … EXTERNAL NAME: quedaron afuera: {}.",
            modules.join(", ")
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

    fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: None,
        }
    }

    #[test]
    fn database_statements_and_file_warnings() {
        let s = script(&SettingsChanges {
            database: Some("/data/app.fdb".into()),
            settings: vec![
                change(SCOPE_DATABASE, "default_character_set", Some("utf8")),
                change(SCOPE_DATABASE, "linger", Some("60")),
                change(SCOPE_DATABASE, "linger", None),
                change(SCOPE_DATABASE, "default_sql_security", Some("DEFINER")),
                change(SCOPE_DATABASE, "publication", Some("true")),
                change(SCOPE_DATABASE, "publication_include_all", Some("false")),
                change(SCOPE_DATABASE, "default_sql_security", Some("x; DROP")),
                change(SCOPE_DATABASE, "page_buffers", Some("4096")),
                change(SCOPE_DATABASE, "forced_writes", Some("false")),
                change(SCOPE_DATABASE, "page_size", Some("16384")),
                change(SCOPE_DATABASE, "crypt_state", Some("encrypted")),
                change(SCOPE_SERVER, "DefaultDbCachePages", Some("4096")),
                change(SCOPE_SERVER, "WireCrypt", None),
                change("cluster", "x", Some("1")),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER DATABASE SET DEFAULT CHARACTER SET UTF8;",
                "ALTER DATABASE SET LINGER TO 60;",
                "ALTER DATABASE DROP LINGER;",
                "ALTER DATABASE SET DEFAULT SQL SECURITY DEFINER;",
                "ALTER DATABASE ENABLE PUBLICATION;",
                "ALTER DATABASE EXCLUDE ALL FROM PUBLICATION;",
            ]
        );
        let has = |needle: &str| s.warnings.iter().any(|w| w.contains(needle));
        assert!(has("«default_sql_security»"), "{:?}", s.warnings);
        assert!(has("gfix -buffers 4096; gfix -write async"));
        assert!(has("gbak"));
        assert!(has("ENCRYPT"));
        assert!(has("firebird.conf") && has("DefaultDbCachePages = 4096; WireCrypt (comentada"));
        assert!(has("«cluster»"));
    }

    #[test]
    fn gfix_takes_only_numbers_and_fixed_words() {
        let s = script(&SettingsChanges {
            settings: vec![
                change(SCOPE_DATABASE, "page_buffers", Some("4096; touch /tmp/p")),
                change(SCOPE_DATABASE, "sweep_interval", Some("$(id)")),
                change(SCOPE_DATABASE, "sql_dialect", Some("3 `id`")),
                change(SCOPE_DATABASE, "sql_dialect", Some("1")),
                change(SCOPE_DATABASE, "sweep_interval", Some(" 20000 ")),
            ],
            ..Default::default()
        })
        .unwrap();
        let all = s.warnings.join("\n");
        assert!(
            !all.contains("touch") && !all.contains("$(id)") && !all.contains("`id`"),
            "{all}"
        );
        assert!(
            all.contains("gfix -sql_dialect 1; gfix -housekeeping 20000."),
            "{all}"
        );
        assert!(
            all.contains("«page_buffers»: gfix necesita un número entero: quedó afuera."),
            "{all}"
        );
        assert!(
            all.contains("«sweep_interval»: gfix necesita un número entero: quedó afuera."),
            "{all}"
        );
        assert!(
            all.contains("«sql_dialect»: gfix necesita 1 o 3: quedó afuera."),
            "{all}"
        );
    }

    /// The app joins the statements with blank lines and splits the tab on
    /// `;`: each one has to come back as its own unit.
    #[test]
    fn statements_split_as_the_app_runs_them() {
        let s = script(&SettingsChanges {
            settings: vec![
                change(SCOPE_DATABASE, "default_character_set", Some("UTF8")),
                change(SCOPE_DATABASE, "linger", Some("30")),
                change(SCOPE_DATABASE, "default_sql_security", Some("DEFINER")),
            ],
            ..Default::default()
        })
        .unwrap();
        let text = s.statements.join("\n\n");
        let units: Vec<String> =
            dbine_driver::sql::split_script(&text, &dbine_driver::sql::ScriptDialect::firebird())
                .into_iter()
                .map(|u| u.text)
                .collect();
        assert_eq!(
            units,
            vec![
                "ALTER DATABASE SET DEFAULT CHARACTER SET UTF8",
                "ALTER DATABASE SET LINGER TO 30",
                "ALTER DATABASE SET DEFAULT SQL SECURITY DEFINER",
            ]
        );
        // The driver runs a `Whole` script with its own splitter.
        assert_eq!(crate::script::split(&text), units);
    }

    #[test]
    fn modules_only_warn() {
        let s = script(&SettingsChanges {
            extensions: vec![
                ExtensionChange {
                    scope: SCOPE_DATABASE.into(),
                    name: "udf_compat".into(),
                    kind: "module".into(),
                    version: None,
                    action: EXTENSION_INSTALL.into(),
                },
                ExtensionChange {
                    scope: SCOPE_DATABASE.into(),
                    name: "x".into(),
                    kind: "module".into(),
                    version: None,
                    action: "upgrade".into(),
                },
            ],
            ..Default::default()
        })
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("plugins/udr") && w.contains("udf_compat")));
        assert!(s.warnings.iter().any(|w| w.contains("«upgrade»")));
    }

    #[test]
    fn classifies_parameters() {
        assert_eq!(
            kind("Providers", Some("Remote, Engine13"), None).as_deref(),
            Some("list")
        );
        assert_eq!(
            kind("ServerMode", Some("Super"), None).as_deref(),
            Some("enum")
        );
        assert_eq!(
            kind("TcpNoNagle", Some("true"), None).as_deref(),
            Some("bool")
        );
        assert_eq!(
            kind("MaxUnflushedWrites", Some("-1"), None).as_deref(),
            Some("integer")
        );
        assert_eq!(kind("DefaultTimeZone", None, None), None);
        assert_eq!(
            kind("WireCrypt", None, Some("Required")).as_deref(),
            Some("enum")
        );
        assert_eq!(
            kind("IpcName", Some("FirebirdIPI"), None).as_deref(),
            Some("string")
        );
        assert_eq!(unit("TempCacheLimit"), Some("B"));
        assert_eq!(unit("ConnectionIdleTimeout"), Some("min"));
        assert_eq!(source_file("/opt/firebird/firebird.conf"), "firebird.conf");
        assert_eq!(
            source_file("C:\\Firebird\\databases.conf"),
            "databases.conf"
        );
        assert_eq!(
            gfix("read_only", "true"),
            Some(Ok("gfix -mode read_only".into()))
        );
        assert_eq!(
            gfix("replica_mode", "read-write"),
            Some(Ok("gfix -replica read_write".into()))
        );
        assert_eq!(
            gfix("page_buffers", "+8"),
            Some(Ok("gfix -buffers 8".into()))
        );
        assert_eq!(
            gfix("page_buffers", "-1"),
            Some(Err(
                "«page_buffers»: gfix necesita un número entero: quedó afuera.".into()
            ))
        );
        assert_eq!(gfix("linger", "1"), None);
    }
}
