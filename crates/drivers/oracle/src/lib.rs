//! Oracle Database through `oracledb`, Oracle's pure-Rust thin driver: it
//! speaks TNS/TTC itself, so no Instant Client (OCI) library is needed at
//! build time or at run time.
//!
//! The client is synchronous: every call runs on a blocking thread. The
//! level below the connection is the schema (Oracle users that own
//! objects), so `connect(database)` sets `CURRENT_SCHEMA`.

/// The users Oracle maintains (SYS, SYSTEM, XDB…) as a SQL list, for
/// servers before 12c, which have no `ALL_USERS.ORACLE_MAINTAINED`.
macro_rules! oracle_schemas_11g {
    () => {
        "'SYS','SYSTEM','OUTLN','DBSNMP','APPQOSSYS','XDB','CTXSYS','MDSYS','ORDSYS',
        'ORDDATA','OLAPSYS','WMSYS','EXFSYS','LBACSYS','DVSYS','GSMADMIN_INTERNAL','AUDSYS','OJVMSYS',
        'SI_INFORMTN_SCHEMA','ORDPLUGINS','APEX_PUBLIC_USER','FLOWS_FILES','ANONYMOUS','DIP','ORACLE_OCM',
        'XS$NULL','MDDATA','SPATIAL_CSW_ADMIN_USR','SPATIAL_WFS_ADMIN_USR','SYSBACKUP','SYSDG','SYSKM'"
    };
}

mod backup;
mod blocking;
mod create_db;
mod ddl;
mod dependents;
mod eta;
mod functions;
mod health;
mod index_usage;
mod jobs;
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
mod scheduler;
mod script;
mod search;
mod security;
mod settings;
mod spatial;
mod stats;
mod structure;
mod top_statements;
mod transfer;
mod vector;
mod vector_search;

use dbine_driver::sql::{select_top, Limit, Quote};
use dbine_driver::{
    async_trait, json_bytes, json_f64, json_i64, kinds, BoundStatement, Capabilities, ColumnInfo,
    ConnectionConfig, CreateTemplate, DbObject, DdlParts, DesignerSpec, Driver, DriverInfo, Error,
    Family, Field, FieldKind, Language, Message, MessageLevel, ObjectKindInfo, ObjectRef,
    ParamValue, QueryOutcome, Result, ResultColumn, ScriptDefaults, ScriptDialect, ScriptError,
    ScriptMode, Session, StatementEnd, TableSchema, TlsLevel, TlsSupport, TxState,
};
use dbine_driver::{ConnectFailure, ConnectFailureKind, TUNNEL_ORIGIN_HOST};
use oracledb::{Connection, Cursor, OracleNumber, OracleTimestamp, Row};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEFAULT_PORT: u16 = 1521;
/// The port Oracle listeners usually take TCPS on.
const TCPS_PORT: u16 = 2484;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Characters of a CLOB / LONG shown in a cell.
const TEXT_CAP: usize = 64 * 1024;
const PACKAGE: &str = "package";

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(OracleDriver {
            info: info(),
            autonomous: false,
        }),
        Arc::new(OracleDriver {
            info: autonomous_info(),
            autonomous: true,
        }),
    ]
}

struct OracleDriver {
    info: DriverInfo,
    /// Oracle Autonomous Database (ADW / ATP / JSON): TLS, with or without
    /// the wallet (mTLS).
    autonomous: bool,
}

/// Oracle Net's `PROTOCOL` (`TCP` / `TCPS`): new connections use TCPS
/// (port 2484); one saved before the field existed keeps what its
/// "encrypt" checkbox said. The thin client always verifies the certificate
/// (chain and host name): there is nothing to skip.
fn protocol_field() -> Field {
    Field::tls_mode(
        "PROTOCOL",
        "PROTOCOL",
        &[
            ("TCP", "TCP", TlsLevel::Off),
            ("TCPS", "TCPS", TlsLevel::VerifyFull),
        ],
        "TCPS",
        ["TCP", "TCP", "TCPS", "TCPS"],
    )
    .help(
        "TCPS cifra la conexión y verifica el certificado del servidor (el listener suele \
         atenderlo en el puerto 2484); TCP no cifra (puerto 1521). Con un descriptor de conexión \
         manda su propio PROTOCOL. Por un túnel SSH el certificado se verifica contra 127.0.0.1: \
         el cliente de Oracle no permite indicar el nombre real del servidor.",
    )
}

/// `WALLET_LOCATION`: a folder with `ewallet.pem` whose certificates are
/// trusted besides the public CAs (with a private key in it, the client's
/// certificate for mTLS instead).
fn wallet_location_field() -> Field {
    Field::tls_ca_file("WALLET_LOCATION", "WALLET_LOCATION")
        .placeholder("/ruta/wallet")
        .help(
            "Carpeta con ewallet.pem (o un archivo de adentro): sus certificados de CA se suman a \
             las autoridades públicas para verificar el servidor. Si trae una clave privada, es el \
             certificado del cliente (mTLS).",
        )
        .when("PROTOCOL", &["TCPS"])
}

fn info() -> DriverInfo {
    let mut host = Field::host();
    host.required = false;
    DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: Some(TCPS_PORT),
        id: "oracle",
        name: "Oracle",
        family: Family::Relational,
        language: Language::Sql,
        dialect: "oracle",
        default_port: DEFAULT_PORT,
        fields: vec![
            host.help("Se ignora si se completa el descriptor de conexión."),
            Field::port().placeholder("1521"),
            Field::new(
                "connect_by",
                "Conectar por",
                FieldKind::Select(vec![("service_name", "Nombre de servicio"), ("sid", "SID")]),
            )
            .default_value("service_name"),
            Field::new("service", "Servicio / SID", FieldKind::Text).placeholder("FREEPDB1"),
            Field::username().required(),
            Field::password(),
            Field::new(
                "role",
                "Rol",
                FieldKind::Select(vec![("", "Normal"), ("sysdba", "SYSDBA"), ("sysoper", "SYSOPER")]),
            ),
            Field::new("connect_descriptor", "Descriptor o alias TNS", FieldKind::Textarea)
                .placeholder("(DESCRIPTION=(ADDRESS=…)(CONNECT_DATA=…)) o MI_ALIAS")
                .help(
                    "Opcional. Reemplaza servidor, puerto y servicio. Acepta un descriptor completo, \
                     una cadena Easy Connect (host:puerto/servicio) o un alias de tnsnames.ora.",
                ),
            Field::new("tns_admin", "Carpeta de tnsnames.ora", FieldKind::Text)
                .placeholder("(la de TNS_ADMIN)")
                .help("Dónde buscar tnsnames.ora para resolver alias. No hace falta instalar Instant Client.")
                .advanced(),
            protocol_field(),
            wallet_location_field(),
            Field::new("autocommit", "Confirmar automáticamente (autocommit)", FieldKind::Bool)
                .default_value("true")
                .help("Si está apagado, los cambios esperan un COMMIT explícito.")
                .advanced(),
            Field::read_only(),
        ],
        databases_label: "Esquemas",
        has_schemas: false,
        object_kinds: vec![
            ObjectKindInfo::tables(),
            ObjectKindInfo::views(),
            ObjectKindInfo::materialized_views(),
            ObjectKindInfo::procedures(),
            ObjectKindInfo::functions(),
            ObjectKindInfo::new(PACKAGE, "Paquetes", false, false, true),
            ObjectKindInfo::triggers(),
            ObjectKindInfo::sequences(),
            ObjectKindInfo::synonyms(),
            ObjectKindInfo::types(),
        ],
    }
}

/// Oracle Autonomous Database: same client over TLS. With a wallet (mTLS)
/// the folder holds `tnsnames.ora` and `ewallet.pem`; without one (TLS
/// only, when the instance allows it) the console's connection string is
/// pasted as is.
fn autonomous_info() -> DriverInfo {
    let base = info();
    DriverInfo {
        // Always TCPS, verified; the wallet is the mTLS identity / trust.
        tls: TlsSupport::Forced,
        tls_port: None,
        id: "oracle_adb",
        name: "Oracle Autonomous Database",
        fields: vec![
            Field::new("wallet_dir", "Wallet (carpeta descomprimida)", FieldKind::File)
                .placeholder("/ruta/Wallet_MIBASE")
                .help(
                    "Para mTLS: la carpeta del wallet descomprimido (tnsnames.ora y ewallet.pem); podés elegir \
                     cualquier archivo de adentro. Vacío si la base acepta TLS sin wallet.",
                )
                .ssl(),
            Field::new("wallet_password", "Contraseña del wallet", FieldKind::Password)
                .secret()
                .help("La que se eligió al descargar el wallet (no la del usuario ADMIN).")
                .ssl(),
            Field::new("adb_name", "Nombre de la base", FieldKind::Text)
                .placeholder("mibase")
                .help("Con el wallet: arma el alias de tnsnames.ora (nombre_servicio)."),
            Field::new(
                "adb_service",
                "Servicio",
                FieldKind::Select(vec![
                    ("high", "high (máxima prioridad, paralelo)"),
                    ("medium", "medium"),
                    ("low", "low (más concurrencia)"),
                    ("tp", "tp (transaccional, ATP)"),
                    ("tpurgent", "tpurgent (ATP)"),
                ]),
            )
            .default_value("low"),
            Field::new("connect_descriptor", "Cadena de conexión o alias TNS", FieldKind::Textarea)
                .placeholder("(description=(retry_count=20)(address=(protocol=tcps)(port=1522)(host=…))…) o mibase_high")
                .help("Opcional con el wallet. Sin wallet (TLS), pegá la cadena de conexión TLS de la consola."),
            Field::username().required().default_value("ADMIN"),
            Field::password(),
            Field::new("autocommit", "Confirmar automáticamente (autocommit)", FieldKind::Bool)
                .default_value("true")
                .help("Si está apagado, los cambios esperan un COMMIT explícito.")
                .advanced(),
            Field::read_only(),
        ],
        default_port: 1522,
        ..base
    }
}

/// The wallet folder, also when a file inside it was picked.
fn wallet_dir(cfg: &ConnectionConfig) -> Option<String> {
    let p = std::path::Path::new(cfg.option("wallet_dir")?.trim());
    let dir = if p.is_file() { p.parent()? } else { p };
    Some(dir.to_string_lossy().into_owned())
}

/// Connect string for Autonomous Database: the pasted descriptor / alias,
/// or `<name>_<service>` from the wallet's tnsnames.ora.
fn autonomous_connect_string(cfg: &ConnectionConfig) -> Result<String> {
    if let Some(d) = cfg.option("connect_descriptor") {
        return Ok(d.trim().to_string());
    }
    let name = cfg.option("adb_name").map(str::trim).unwrap_or("");
    if name.is_empty() || wallet_dir(cfg).is_none() {
        return Err(Error::Connect(
            "Falta la cadena de conexión, o el wallet y el nombre de la base para armar el alias."
                .into(),
        ));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(Error::Connect(
            "El nombre de la base solo lleva letras, números y _.".into(),
        ));
    }
    Ok(format!(
        "{}_{}",
        name.to_ascii_lowercase(),
        cfg.option("adb_service").unwrap_or("low")
    ))
}

// ---------------------------------------------------------------- errors

fn err(e: oracledb::Error) -> Error {
    Error::Query(e.to_string())
}

fn db_code(e: &oracledb::Error) -> Option<usize> {
    match e.kind() {
        oracledb::ErrorKind::DbError(d) => Some(d.code()),
        _ => None,
    }
}

fn connect_err(e: oracledb::Error) -> Error {
    match db_code(&e) {
        // Invalid credentials, account locked / expired, no SYSDBA grant.
        Some(1017 | 1005 | 1031 | 1045 | 28000 | 28001 | 28009) => Error::AuthFailed(e.to_string()),
        _ => Error::Connect(e.to_string()),
    }
}

fn poisoned() -> Error {
    Error::State("la conexión quedó en un estado inválido".into())
}

fn join_err(e: tokio::task::JoinError) -> Error {
    Error::State(format!("la tarea de Oracle terminó inesperadamente: {e}"))
}

/// A caught panic's message.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "error interno".into())
}

// ------------------------------------------------------------ connecting

/// The connect string: the user's descriptor / alias / Easy Connect as is,
/// or a descriptor built from host, port and service name or SID.
fn connect_string(cfg: &ConnectionConfig) -> Result<String> {
    if let Some(d) = cfg.option("connect_descriptor") {
        return Ok(d.trim().to_string());
    }
    let host = cfg.host.trim();
    if host.is_empty() {
        return Err(Error::Connect(
            "Falta el servidor o el descriptor de conexión.".into(),
        ));
    }
    let service = cfg.option("service").map(str::trim).unwrap_or("");
    if service.is_empty() {
        return Err(Error::Connect(
            "Falta el nombre de servicio o el SID.".into(),
        ));
    }
    if [host, service]
        .iter()
        .any(|v| v.contains(['(', ')', '=', ' ']))
    {
        return Err(Error::Connect(
            "El servidor y el servicio no pueden llevar espacios, paréntesis ni '='. Para algo más \
             complejo usá el descriptor de conexión."
                .into(),
        ));
    }
    let key = if cfg.option("connect_by") == Some("sid") {
        "SID"
    } else {
        "SERVICE_NAME"
    };
    let protocol = if tcps(cfg) { "TCPS" } else { "TCP" };
    // No port typed: TCPS's when the connection chose it, 1521 for one saved
    // before the PROTOCOL option (it used 1521 for both).
    let port = if protocol == "TCPS" && cfg.option(PROTOCOL).is_some() {
        cfg.port_or(TCPS_PORT)
    } else {
        cfg.port_or(DEFAULT_PORT)
    };
    Ok(format!(
        "(DESCRIPTION=(ADDRESS=(PROTOCOL={protocol})(HOST={host})(PORT={port}))(CONNECT_DATA=({key}={service})))"
    ))
}

const PROTOCOL: &str = "PROTOCOL";

/// The host/port/service form asks for TCPS: the `PROTOCOL` option, or the
/// legacy "encrypt" checkbox of a connection saved before it.
fn tcps(cfg: &ConnectionConfig) -> bool {
    cfg.tls_value(&protocol_field())
        .is_some_and(|v| v.eq_ignore_ascii_case("TCPS"))
}

/// The connection goes over TLS, as far as its settings say: TCPS in the
/// form, or in the descriptor / Easy Connect string typed instead.
fn uses_tls(cfg: &ConnectionConfig, autonomous: bool) -> bool {
    if autonomous {
        return true;
    }
    match cfg.option("connect_descriptor") {
        Some(d) => {
            let d = d.to_ascii_lowercase().replace(' ', "");
            d.contains("protocol=tcps") || d.starts_with("tcps:")
        }
        None => tcps(cfg),
    }
}

/// The folder of `WALLET_LOCATION` (a file inside it stands for it), for
/// the host/port/service form over TCPS.
fn wallet_location(cfg: &ConnectionConfig) -> Option<String> {
    let field = wallet_location_field();
    let v = cfg.tls_value(&field)?.trim();
    let p = std::path::Path::new(v);
    let dir = if p.is_file() { p.parent()? } else { p };
    Some(dir.to_string_lossy().into_owned())
}

/// A failed connect over TLS, explained with the option to change: the
/// certificate (Oracle can't skip its check, nor check it against the real
/// server through an SSH tunnel), or a listener without TCPS.
fn tls_connect_err(cfg: &ConnectionConfig, autonomous: bool, e: Error) -> Error {
    let Error::Connect(text) = &e else {
        return e;
    };
    if !uses_tls(cfg, autonomous) {
        return e;
    }
    let kind = ConnectFailure::from_message(text.clone()).kind;
    let tunnel = cfg.option(TUNNEL_ORIGIN_HOST).is_some();
    let failure = match kind {
        ConnectFailureKind::TlsUntrusted if tunnel => ConnectFailure::new(
            kind,
            if autonomous {
                format!(
                    "Por un túnel SSH, Oracle verifica el certificado del servidor contra 127.0.0.1 y \
                     no contra su nombre real (el cliente de Oracle no permite indicarlo): conectate \
                     sin el túnel ({text})"
                )
            } else {
                format!(
                    "Por un túnel SSH, Oracle verifica el certificado del servidor contra 127.0.0.1 y \
                     no contra su nombre real (el cliente de Oracle no permite indicarlo): conectate \
                     sin el túnel o elegí TCP en PROTOCOL ({text})"
                )
            },
        ),
        ConnectFailureKind::TlsUntrusted => ConnectFailure::new(
            kind,
            if autonomous {
                format!("No se pudo verificar el certificado del servidor ({text})")
            } else {
                format!(
                    "No se pudo verificar el certificado del servidor: indicá en WALLET_LOCATION una \
                     carpeta con ewallet.pem que tenga su CA; el cliente de Oracle no permite saltear \
                     la verificación ({text})"
                )
            },
        ),
        _ if autonomous => return e,
        ConnectFailureKind::Tls | ConnectFailureKind::TlsNotOffered | ConnectFailureKind::Refused => {
            ConnectFailure::new(
            if kind == ConnectFailureKind::Refused {
                kind
            } else {
                ConnectFailureKind::TlsNotOffered
            },
            format!(
                "No se pudo abrir la conexión TCPS ({text}). El listener de Oracle suele atender TCPS \
                 en el puerto 2484; si no tiene TCPS configurado, elegí TCP en PROTOCOL (puerto 1521)."
            ),
            )
        }
        // The listener answered TCPS with something that isn't TLS.
        ConnectFailureKind::Unknown if stream_broke(text) => ConnectFailure::new(
            ConnectFailureKind::TlsNotOffered,
            format!(
                "No se pudo abrir la conexión TCPS ({text}). El listener de Oracle suele atender TCPS \
                 en el puerto 2484; si no tiene TCPS configurado, elegí TCP en PROTOCOL (puerto 1521)."
            ),
        ),
        _ => return e,
    };
    Error::connect_failed(failure)
}

/// The connection broke during the handshake (a peer that doesn't speak
/// TLS closes it or answers garbage).
fn stream_broke(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        "stream operation failed",
        "connection reset",
        "unexpected eof",
        "broken pipe",
    ]
    .iter()
    .any(|m| t.contains(m))
}

fn build_config(cfg: &ConnectionConfig, autonomous: bool) -> Result<oracledb::Config> {
    let connect_string = if autonomous {
        autonomous_connect_string(cfg)?
    } else {
        connect_string(cfg)?
    };
    let user = cfg.username_or_empty().trim();
    if user.is_empty() {
        return Err(Error::AuthFailed("Falta el usuario.".into()));
    }
    let mut config = oracledb::Config::default();
    if let Some(dir) = cfg.option("tns_admin") {
        config = config.set_config_dir(dir);
    }
    if !autonomous && cfg.option("connect_descriptor").is_none() && tcps(cfg) {
        if let Some(dir) = wallet_location(cfg) {
            if !std::path::Path::new(&dir).join("ewallet.pem").is_file() {
                return Err(Error::Connect(format!(
                    "WALLET_LOCATION ({dir}) no tiene un ewallet.pem."
                )));
            }
            config = config.set_wallet_location(dir);
        }
    }
    if autonomous {
        if let Some(dir) = wallet_dir(cfg) {
            // tnsnames.ora and ewallet.pem live together in the wallet.
            config = config.set_config_dir(&dir).set_wallet_location(dir);
            if let Some(pw) = cfg.option("wallet_password") {
                config = config.set_wallet_password(pw);
            }
        }
    }
    let mode = match cfg.option("role") {
        Some("sysdba") => oracledb::AUTH_MODE_SYSDBA,
        Some("sysoper") => oracledb::AUTH_MODE_SYSOPER,
        _ => oracledb::AUTH_MODE_DEFAULT,
    };
    config = config
        .set_credentials(user, cfg.password_or_empty())
        .set_auth_mode(mode)
        .set_program("DBine")
        .and_then(|c| c.set_connect_string(&connect_string))
        .map_err(|e| Error::Connect(e.to_string()))?;
    Ok(config)
}

#[async_trait]
impl Driver for OracleDriver {
    /// Other databases as `db.table` / `db.schema.table` in one query.
    fn cross_database(&self) -> bool {
        true
    }

    /// Identity columns restart past the loaded values.
    fn data_load_wrap(&self, table: &dbine_driver::TableSchema) -> (String, String) {
        let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        let name = match table.schema.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => format!("{}.{}", q(s), q(&table.name)),
            None => q(&table.name),
        };
        let after: Vec<String> = table
            .columns
            .iter()
            .filter(|c| c.auto_increment)
            .map(|c| format!("ALTER TABLE {name} MODIFY ({} GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE));", q(&c.name)))
            .collect();
        (String::new(), after.join("\n"))
    }

    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn script_dialect(&self) -> ScriptDialect {
        ScriptDialect::oracle()
    }

    /// The units SQL*Plus runs, cut by this driver's own splitter (the one
    /// `execute` uses), so the app's statement map, the statement at the
    /// cursor and the UPDATE/DELETE check see what runs: every SQL*Plus
    /// command line (`PROMPT`, `SET SERVEROUTPUT`, `SHOW ERRORS`, `REM`…)
    /// and every `EXEC` is a unit of its own, a PL/SQL unit ends at its `/`
    /// line. Each unit's text is the script's own (`EXEC` as written), which
    /// `execute` reads again as one unit. Commands and `EXEC` are `Block`s:
    /// they run, and their words are never read as DML.
    fn split_script(&self, text: &str) -> Vec<dbine_driver::ScriptStatement> {
        script_units(text)
    }

    /// Statement by statement, as SQL*Plus runs a script (units from
    /// [`Driver::split_script`]).
    fn script_mode(&self) -> ScriptMode {
        ScriptMode::PerStatement
    }

    /// SQL*Plus and SQL Developer go on after a failed statement.
    fn script_defaults(&self) -> ScriptDefaults {
        ScriptDefaults {
            continue_on_error: true,
            confirm_unsafe_dml: true,
        }
    }

    /// The editor starts in Auto, as the connection's «autocommit» option
    /// does by default (SQL*Plus itself starts with AUTOCOMMIT OFF: Manual
    /// is the tab's toggle). In Auto every DML statement and PL/SQL block
    /// is committed after it runs.
    fn supports_manual_transactions(&self) -> bool {
        true
    }

    fn supports_explain(&self) -> bool {
        true
    }

    /// An interactive read ends its fetch loop at the first row past the
    /// cap; its statement is kept out of the cache, so its cursor is closed
    /// with the next call (see `fetch`).
    fn stops_at_cap(&self) -> bool {
        true
    }

    /// A BLOB the grid cut at 1 KiB, or a CLOB at 64 Ki characters, read
    /// whole by its row's key (`Session::cell_value`).
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` goes into a BLOB as `TO_BLOB(HEXTORAW('…'))`, built
    /// in PL/SQL past a literal's 4000 bytes, and into a RAW as
    /// `HEXTORAW('…')` (see [`conversion_literal`]).
    fn writes_binary_hex(&self) -> bool {
        true
    }

    /// ALL_INDEXES plus DBA_INDEX_USAGE / V$SEGSTAT (see `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// `ALTER INDEX … INVISIBLE` / `VISIBLE`, in Autonomous Database too
    /// (see `index_usage::toggle_script`).
    fn supports_index_toggle(&self) -> bool {
        true
    }

    fn index_toggle_script(
        &self,
        table: &ObjectRef,
        index: &dbine_driver::IndexUsage,
        enable: bool,
    ) -> Result<dbine_driver::SyncScript> {
        index_usage::toggle_script(table, index, enable)
    }

    /// Tables, views, sequences, private synonyms, triggers, columns,
    /// indexes and constraints with Oracle's own rename; procedures,
    /// functions and packages created again (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    /// `DBMS_STATS.GATHER_TABLE_STATS` for the tables behind the plan's
    /// tables and indexes (see `plan::refresh_statistics_script`), in
    /// Autonomous Database too.
    fn supports_refresh_statistics(&self) -> bool {
        true
    }

    fn refresh_statistics_script(&self, objects: &[String]) -> Result<dbine_driver::SyncScript> {
        Ok(plan::refresh_statistics_script(objects))
    }

    fn supports_profiler(&self) -> bool {
        true
    }

    /// `ALTER SYSTEM SET … SCOPE=` and `ALTER DATABASE` (see `settings`).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(changes).map(dbine_driver::settings::terminated)
    }

    /// Array DML (see `transfer`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Notebook writes: a global temporary staging table loaded with array
    /// DML, then `MERGE` / `INSERT … SELECT` in one transaction.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
    }

    /// Oracle to Oracle (either flavor): the same read and load, keeping
    /// time zone regions and extended JSON (see `transfer`).
    fn supports_native_copy(&self, target: &str) -> bool {
        matches!(target, "oracle" | "oracle_adb")
    }

    async fn copy_native(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        spec: &dbine_driver::transfer::CopySpec,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::copy_native(source, target, spec, progress).await
    }

    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(security::spec())
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        security::script(action)
    }

    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action)
    }

    /// "Nueva base de datos"'s options (see [`create_db`]).
    fn create_database_fields(&self) -> Vec<dbine_driver::Field> {
        create_db::fields()
    }

    fn create_database_script(
        &self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        create_db::script(name, options)
    }

    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::script(database, changes)
    }

    /// The "databases" are schemas: created as schema-only accounts
    /// (`CREATE USER … NO AUTHENTICATION`, 18c+), dropped with
    /// `DROP USER … CASCADE`. Both need the CREATE / DROP USER privilege.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            create_database: true,
            drop_database: true,
            foreign_keys: true,
            enforced_foreign_keys: true,
            monitor: true,
            // V$SESSION.BLOCKING_SESSION and ALTER SYSTEM KILL SESSION (also
            // in Autonomous Database, as ADMIN).
            blocking: true,
            kill_session: true,
            // V$SESSION, and ALTER SYSTEM CANCEL SQL (18c+).
            processes: true,
            cancel_query: true,
            // DBA_USERS / DBA_TS_QUOTAS and ALTER USER (see `properties`).
            database_properties: true,
            // DBMS_SCHEDULER (and DBMS_JOB before 19c), see `jobs`.
            jobs: true,
            // The whole Scheduler in the designer, see `scheduler`.
            scheduler: true,
            // VECTOR (23ai): results, describes, literals, transfers and
            // HNSW / IVF vector indexes (see `vector`).
            vectors: true,
            // V$SESSION_LONGOPS and V$SQL (see `eta`).
            statement_progress: true,
            statement_stats: true,
            top_statements: Some(top_statements::SUPPORT),
            // V$SYSTEM_PARAMETER, V$OPTION, DBA_REGISTRY (see `settings`).
            server_settings: true,
            billed_metadata: false,
        }
    }

    /// `VECTOR_DISTANCE` with `FETCH APPROX` (23ai), see `vector_search`.
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(vector_search::spec())
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        vector_search::script(target, req, &|q| self.filtered_browse(q, &req.filters))
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer())
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        ddl::create_templates()
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        Ok(ddl::table_ddl(table, parts))
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        ddl::sync_script(changes)
    }

    /// One INSERT per row (no multi-row VALUES before 23ai), booleans as
    /// 1 / 0, each value by its column ([`column_literal`]).
    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<Value>],
    ) -> Result<String> {
        Ok(insert_rows(
            target,
            columns,
            rows,
            &|i, v| match columns.get(i) {
                Some(c) => column_literal(target, c, v),
                None => literal(v),
            },
        ))
    }

    /// `UPDATE … WHERE <key>` per changed row, with the INSERTs' literals.
    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        Ok(update_rows(target, changes, &|k, v| {
            column_literal(target, k, v)
        }))
    }

    /// Each value written for its column's type ([`typed_literal`]): a
    /// vector in the column's own format (BINARY packed, SPARSE in
    /// Oracle's sparse text) without asking the dictionary.
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let lit = |i: usize, v: &Value| match columns.get(i) {
            Some(c) => typed_literal(target, c, v),
            None => literal(v),
        };
        // A BLOB past what one SQL literal holds goes through PL/SQL.
        let blobs: Vec<bool> = columns.iter().map(|c| is_blob(&c.type_name)).collect();
        Ok(rows
            .iter()
            .map(|r| {
                let long: Vec<usize> = (0..r.len())
                    .filter(|&i| {
                        blobs.get(i).copied().unwrap_or(false)
                            && dbine_driver::json_bytes_hex(&r[i])
                                .is_some_and(|h| h.len() > SQL_HEX_MAX)
                    })
                    .collect();
                if long.is_empty() {
                    insert_rows(target, &names, std::slice::from_ref(r), &lit)
                } else {
                    blob_block(target, &names, r, &long, &lit)
                }
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Each new value written for its column's type ([`typed_literal`]);
    /// a BLOB past what one SQL literal holds (a file loaded into it) goes
    /// through PL/SQL, as in [`Driver::insert_script_typed`].
    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[ResultColumn],
    ) -> Result<String> {
        let lit = |k: &str, v: &Value| match column_type(types, k) {
            Some(c) => typed_literal(target, c, v),
            None => column_literal(target, k, v),
        };
        Ok(changes
            .iter()
            .filter(|c| !c.set.is_empty())
            .map(|c| {
                let long: Vec<usize> = (0..c.set.len())
                    .filter(|&i| {
                        let (k, v) = &c.set[i];
                        column_type(types, k).is_some_and(|t| is_blob(&t.type_name))
                            && dbine_driver::json_bytes_hex(v)
                                .is_some_and(|h| h.len() > SQL_HEX_MAX)
                    })
                    .collect();
                if long.is_empty() {
                    return update_rows(target, std::slice::from_ref(c), &lit);
                }
                let blobs: Vec<(usize, &str)> = long
                    .iter()
                    .map(|&i| {
                        let hex = dbine_driver::json_bytes_hex(&c.set[i].1);
                        (i, hex.unwrap_or_default())
                    })
                    .collect();
                let set_lit = |k: &str, v: &Value| match c.set.iter().position(|(n, _)| n == k) {
                    Some(i) if long.contains(&i) => format!("b{i}"),
                    _ => lit(k, v),
                };
                lob_block(
                    &blobs,
                    &update_rows(target, std::slice::from_ref(c), &set_lit),
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// `DELETE … WHERE <key>` per row key, with the INSERTs' literals.
    fn delete_script(&self, target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
        Ok(dbine_driver::ddl::delete_script_with(
            ddl::FLAVOR.quote,
            target.schema(),
            &target.name,
            keys,
            &literal,
        ))
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let config = build_config(cfg, self.autonomous)?;
        let autocommit = cfg.option("autocommit").is_none_or(|v| v == "true");
        let schema = database.filter(|d| !d.is_empty()).map(str::to_string);
        let c2 = config.clone();
        // The thin client has no TCP connect timeout of its own: give up on
        // the blocking thread after a while (it ends when the OS gives up).
        let task = tokio::task::spawn_blocking(move || open(c2, schema.as_deref(), true));
        let (conn, ids, schema) = tokio::time::timeout(CONNECT_TIMEOUT, task)
            .await
            .map_err(|_| {
                let secs = CONNECT_TIMEOUT.as_secs();
                if !self.autonomous && uses_tls(cfg, false) {
                    // A TCP listener waits for TNS while TCPS waits for TLS.
                    Error::connect_failed(ConnectFailure::new(
                        ConnectFailureKind::Timeout,
                        format!(
                            "El servidor no respondió en {secs} s. Si el listener no atiende TCPS en \
                             ese puerto, elegí TCP en PROTOCOL (puerto 1521)."
                        ),
                    ))
                } else {
                    Error::Connect(format!("El servidor no respondió en {secs} s."))
                }
            })?
            .map_err(join_err)?
            .map_err(|e| tls_connect_err(cfg, self.autonomous, e))?;
        Ok(Box::new(OracleSession {
            shared: Arc::new(Shared {
                conn: Mutex::new(conn),
                ids: Mutex::new(ids),
                killed: AtomicBool::new(false),
                serveroutput: AtomicBool::new(true),
                vector_info: std::sync::atomic::AtomicU8::new(0),
            }),
            config,
            schema,
            autocommit,
            last_compiled: None,
            metadata_ready: false,
            last_os: None,
            profiler: None,
            setup: cfg.option(SESSION_SETUP) == Some("true"),
        }))
    }
}

/// A logged-in connection on `schema` (the user's own when `None`): the
/// connection, its (SID, SERIAL#) and the current schema. `serveroutput`:
/// DBMS_OUTPUT enabled (SET SERVEROUTPUT ON).
fn open(
    config: oracledb::Config,
    schema: Option<&str>,
    serveroutput: bool,
) -> Result<(Connection, (usize, usize), String)> {
    let conn = oracledb::connect(config).map_err(connect_err)?;
    let ids = (
        conn.session_id().map_err(err)?,
        conn.serial_num().map_err(err)?,
    );
    if let Some(s) = schema {
        conn.execute(
            &format!("ALTER SESSION SET CURRENT_SCHEMA = {}", quote(s)),
            &[],
        )
        .map_err(err)?;
    }
    let schema: String = conn
        .query_row(CURRENT_SCHEMA, &[])
        .and_then(|r| r.get(0))
        .map_err(err)?;
    // Server output becomes messages; unlimited buffer.
    if serveroutput {
        if let Err(e) = conn.execute(SERVEROUTPUT_ON, &[]) {
            tracing::debug!("oracle: DBMS_OUTPUT.ENABLE failed: {e}");
        }
    }
    Ok((conn, ids, schema))
}

// --------------------------------------------------------------- session

/// What the session and its interrupter share.
struct Shared {
    conn: Mutex<Connection>,
    /// (SID, SERIAL#) of `conn`, for the interrupter.
    ids: Mutex<(usize, usize)>,
    /// The interrupter killed the server session: reconnect before the next
    /// call.
    killed: AtomicBool,
    /// SET SERVEROUTPUT: DBMS_OUTPUT lines are fetched after each statement
    /// (on by default, as the editor wants them); kept across a reconnect.
    serveroutput: AtomicBool,
    /// Whether the dictionary has `VECTOR_INFO` ([`vector::info_column`]).
    vector_info: std::sync::atomic::AtomicU8,
}

struct OracleSession {
    shared: Arc<Shared>,
    /// To reconnect and to open the interrupter's side connection.
    config: oracledb::Config,
    /// The session's current schema (the "database" the UI picked).
    schema: String,
    autocommit: bool,
    /// The last PL/SQL unit or view created or altered: what a bare SHOW
    /// ERRORS lists.
    last_compiled: Option<script::Object>,
    /// DBMS_METADATA transform parameters already set in this session.
    metadata_ready: bool,
    /// V$OSSTAT (BUSY_TIME, IDLE_TIME) of the previous monitor snapshot.
    last_os: Option<(f64, f64)>,
    /// The running profiler, if any.
    profiler: Option<profiler::State>,
    /// The app ran statements of its own when it opened the session (its
    /// "on connect" setup: ALTER SESSION…). A new connection wouldn't have
    /// them, so a killed one fails the session instead of being replaced
    /// here: the app opens the next one and runs the setup there.
    setup: bool,
}

/// The connection option the app sets on a session it runs an "on connect"
/// setup in ([`OracleSession::setup`]).
const SESSION_SETUP: &str = "session_setup";

impl OracleSession {
    /// Run `f` with the connection on a blocking thread, first replacing a
    /// connection the interrupter killed.
    async fn run<T, F>(&mut self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
    {
        if self.setup && self.shared.killed.load(Ordering::SeqCst) {
            return Err(Error::Connect(
                "Se cortó la conexión con el servidor. La sesión tenía una configuración al conectar: se abre una nueva que la vuelve a aplicar. Volvé a ejecutar.".into(),
            ));
        }
        let shared = self.shared.clone();
        let config = self.config.clone();
        let schema = self.schema.clone();
        // A sink's run converts its cells whole on this thread too.
        let scope = dbine_driver::ValueScope::current();
        let (value, reconnected) = tokio::task::spawn_blocking(move || {
            let _scope = scope.enter();
            let mut conn = shared.conn.lock().map_err(|_| poisoned())?;
            let mut reconnected = false;
            if shared.killed.swap(false, Ordering::SeqCst) {
                let (c, ids, _) = open(config, Some(&schema), shared.serveroutput.load(Ordering::SeqCst))?;
                *conn = c;
                *shared.ids.lock().map_err(|_| poisoned())? = ids;
                reconnected = true;
            }
            // The client panics on some values (a TIMESTAMP WITH TIME ZONE
            // with a region): caught here, the lock isn't poisoned, and the
            // connection (its protocol state unknown) is replaced before the
            // next call.
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&conn))) {
                Ok(r) => r.map(|v| (v, reconnected)),
                Err(p) => {
                    shared.killed.store(true, Ordering::SeqCst);
                    Err(Error::State(format!(
                        "El cliente de Oracle no pudo leer la respuesta ({}). Si el resultado tiene TIMESTAMP WITH TIME ZONE \
                         con región, convertilo con TO_CHAR(…, 'YYYY-MM-DD HH24:MI:SS.FF TZR').",
                        panic_text(&*p)
                    )))
                }
            }
        })
        .await
        .map_err(join_err)??;
        if reconnected {
            self.metadata_ready = false;
        }
        Ok(value)
    }

    fn owner(&self, obj: &ObjectRef) -> String {
        obj.schema().unwrap_or(&self.schema).to_string()
    }

    /// The columns of a table or view for its browse query (name, whether
    /// it is `SDO_GEOMETRY`). `None` (a plain `SELECT *`) when the
    /// connection is busy or being replaced, or the lookup fails.
    fn browse_columns(&self, owner: &str, name: &str) -> Option<Vec<(String, bool)>> {
        if self.shared.killed.load(Ordering::SeqCst) {
            return None;
        }
        let conn = self.shared.conn.try_lock().ok()?;
        let rows = conn.query(spatial::BROWSE_COLUMNS, &[&owner, &name]).ok()?;
        let mut out = Vec::new();
        for row in rows {
            let row = row.ok()?;
            let geo: i64 = row.get(1).ok()?;
            out.push((row.get::<String>(0).ok()?, geo == 1));
        }
        Some(out)
    }
}

/// `"NAME"`, doubling embedded quotes.
fn quote(name: &str) -> String {
    dbine_driver::sql::quote_ident(Quote::Double, name)
}

/// A new schema's name: simple identifiers in upper case (as Oracle folds
/// them unquoted), anything else exactly as written.
fn schema_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta el nombre del esquema.".into()));
    }
    let simple = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'));
    Ok(if simple {
        name.to_ascii_uppercase()
    } else {
        name.to_string()
    })
}

/// First column of every row, as text.
fn strings(cursor: Cursor) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for row in cursor {
        let row = row.map_err(err)?;
        if let Some(s) = row.get::<Option<String>>(0).map_err(err)? {
            out.push(s);
        }
    }
    Ok(out)
}

fn object_kind(oracle_type: &str) -> Option<&'static str> {
    Some(match oracle_type {
        "TABLE" => "table",
        "VIEW" => "view",
        "MATERIALIZED VIEW" => "materialized_view",
        "PROCEDURE" => "procedure",
        "FUNCTION" => "function",
        "PACKAGE" => PACKAGE,
        "TRIGGER" => "trigger",
        "SEQUENCE" => "sequence",
        "SYNONYM" => "synonym",
        "TYPE" => "type",
        _ => return None,
    })
}

/// DBMS_METADATA object type of a kind.
fn metadata_type(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "table" => "TABLE",
        "view" => "VIEW",
        "materialized_view" => "MATERIALIZED_VIEW",
        "procedure" => "PROCEDURE",
        "function" => "FUNCTION",
        PACKAGE => "PACKAGE",
        "trigger" => "TRIGGER",
        "sequence" => "SEQUENCE",
        _ => return None,
    })
}

/// The explorer's level below the connection: Oracle's schemas are its
/// users, so they're listed here (and `Session::list_schemas` stays
/// `None`). Every user that isn't Oracle-maintained, with objects or
/// still empty (one just made in "Usuarios y permisos" shows at once);
/// the Oracle-maintained ones (SYS, SYSTEM, XDB…) are left out.
const LIST_SCHEMAS: &str = "SELECT u.username FROM all_users u
  WHERE u.oracle_maintained = 'N'
     OR u.username = SYS_CONTEXT('USERENV', 'SESSION_USER')
     OR u.username = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')
  ORDER BY u.username";

/// Before 12c there's no ORACLE_MAINTAINED column.
const LIST_SCHEMAS_11G: &str = concat!(
    "SELECT u.username FROM all_users u
  WHERE EXISTS (SELECT 1 FROM all_objects o WHERE o.owner = u.username)
    AND u.username NOT IN (",
    oracle_schemas_11g!(),
    ")
  ORDER BY u.username"
);

const LIST_OBJECTS: &str = "SELECT o.object_type, o.object_name, t.table_name
   FROM all_objects o
   LEFT JOIN all_triggers t
     ON o.object_type = 'TRIGGER' AND t.owner = o.owner AND t.trigger_name = o.object_name
  WHERE o.owner = :1
    AND o.object_type IN ('TABLE','VIEW','MATERIALIZED VIEW','PROCEDURE','FUNCTION','PACKAGE','TRIGGER','SEQUENCE',
                          'SYNONYM','TYPE')
    AND o.generated = 'N' AND o.secondary = 'N'
    AND o.object_name NOT LIKE 'BIN$%' AND NOT REGEXP_LIKE(o.object_name, '^VECTOR\\$.+\\$[0-9]+_[0-9]+_[0-9]+\\$')
    AND NOT (o.object_type = 'TABLE' AND EXISTS (
          SELECT 1 FROM all_mviews m WHERE m.owner = o.owner AND m.mview_name = o.object_name))
  ORDER BY o.object_name";

const COLUMNS: &str = "SELECT c.column_name, c.data_type, c.char_length, c.data_length, c.data_precision, c.data_scale,
        c.nullable, c.data_default, c.identity_column,
        CASE WHEN EXISTS (
          SELECT 1 FROM all_constraints k
            JOIN all_cons_columns kc ON kc.owner = k.owner AND kc.constraint_name = k.constraint_name
           WHERE k.owner = c.owner AND k.table_name = c.table_name
             AND k.constraint_type = 'P' AND kc.column_name = c.column_name
        ) THEN 1 ELSE 0 END, c.char_used, {vector_info}
   FROM all_tab_columns c
  WHERE c.owner = :1 AND c.table_name = :2
  ORDER BY c.column_id";

const SET_METADATA_TRANSFORMS: &str = "BEGIN
  DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SQLTERMINATOR', TRUE);
  DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'PRETTY', TRUE);
  DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SEGMENT_ATTRIBUTES', FALSE);
  DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'STORAGE', FALSE);
END;";

/// Pulls pending DBMS_OUTPUT lines through a ref cursor (no size limit on
/// an out bind that way).
const GET_OUTPUT: &str = "DECLARE l DBMSOUTPUT_LINESARRAY; n INTEGER := 10000;
BEGIN DBMS_OUTPUT.GET_LINES(l, n); OPEN :1 FOR SELECT column_value FROM TABLE(l) WHERE ROWNUM <= n; END;";

#[async_trait]
impl Session for OracleSession {
    /// "Verificar sintaxis": `EXPLAIN PLAN` of each query and DML statement
    /// (parsed and planned, never run), its PLAN_TABLE rows removed. PL/SQL,
    /// SQL*Plus commands and DDL are never sent: on Oracle, parsing DDL
    /// runs it.
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        use dbine_driver::syntax::{issue_from, units_to_check, READS_AND_DML};
        let units = script_units(sql);
        let todo: Vec<(usize, String)> =
            units_to_check(&units, &ScriptDialect::oracle(), READS_AND_DML)
                .into_iter()
                .map(|(i, u)| (i, u.text.clone()))
                .collect();
        if todo.is_empty() {
            return Ok(dbine_driver::SyntaxReport::default());
        }
        let autocommit = self.autocommit;
        self.run(move |c| {
            let mut report = dbine_driver::SyntaxReport::default();
            let deadline = dbine_driver::syntax::Deadline::start();
            for (i, text) in &todo {
                if !report.in_time(deadline, *i) {
                    continue;
                }
                let id = statement_id();
                let sent = explain_into_plan_table(c, &id, text);
                forget_plan(c, &id, autocommit)?;
                let issue = match sent {
                    Ok(()) => None,
                    Err(e) => {
                        let wrapped = script::has_bind_like(text);
                        let prefix = plan_prefix(&id).len();
                        issue_from(*i, text, prefix, explain_error(&e, wrapped), is_syntax)?
                    }
                };
                report.parsed(*i, issue);
            }
            Ok(report)
        })
        .await
    }

    async fn server_version(&mut self) -> Result<String> {
        self.run(|c| {
            let banner = c
                .query_row(
                    "SELECT banner FROM v$version WHERE banner LIKE 'Oracle%'",
                    &[],
                )
                .and_then(|r| r.get::<String>(0));
            Ok(match banner {
                Ok(b) => b,
                Err(_) => format!("Oracle Database {}", c.version().map_err(err)?),
            })
        })
        .await
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        self.run(|c| match c.query(LIST_SCHEMAS, &[]) {
            Ok(cur) => strings(cur),
            // ORA-00904: ORACLE_MAINTAINED doesn't exist (11g).
            Err(e) if db_code(&e) == Some(904) => {
                strings(c.query(LIST_SCHEMAS_11G, &[]).map_err(err)?)
            }
            Err(e) => Err(err(e)),
        })
        .await
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let owner = self.schema.clone();
        self.run(move |c| {
            let mut out = Vec::new();
            for row in c.query(LIST_OBJECTS, &[&owner]).map_err(err)? {
                let row = row.map_err(err)?;
                let ty: String = row.get(0).map_err(err)?;
                let Some(kind) = object_kind(&ty) else {
                    continue;
                };
                out.push(DbObject {
                    kind: kind.to_string(),
                    schema: None,
                    name: row.get(1).map_err(err)?,
                    parent: row.get(2).map_err(err)?,
                });
            }
            // Public synonyms of this schema's objects (owned by PUBLIC).
            match c.query(structure::PUBLIC_SYNONYMS, &[&owner]) {
                Ok(rows) => {
                    for name in strings(rows)? {
                        out.push(DbObject {
                            kind: kinds::SYNONYM.into(),
                            schema: Some("PUBLIC".into()),
                            name,
                            parent: None,
                        });
                    }
                }
                Err(e) => tracing::debug!("oracle: public synonyms not listed: {e}"),
            }
            Ok(out)
        })
        .await
    }

    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        let Some(page) = objects_page::page_query(&self.schema, query) else {
            return Ok(Default::default());
        };
        self.run(move |c| {
            let params: Vec<&dyn oracledb::ToDbValue> = page
                .params
                .iter()
                .map(|p| p as &dyn oracledb::ToDbValue)
                .collect();
            let read = || -> std::result::Result<_, oracledb::Error> {
                let mut rows = Vec::new();
                for row in c.query(&page.sql, &params)? {
                    let row = row?;
                    rows.push([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]);
                }
                Ok(rows)
            };
            match read() {
                Ok(rows) => Ok(page.page(rows)),
                // A dictionary this server or user can't read so: the app
                // pages `list_objects`.
                Err(e) => {
                    tracing::debug!("oracle: objects by page: {e}");
                    Err(Error::Unsupported(
                        "este motor todavía no lista sus objetos por páginas".into(),
                    ))
                }
            }
        })
        .await
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let owner = self.owner(obj);
        let name = obj.name.clone();
        let shared = self.shared.clone();
        self.run(move |c| {
            let mut out = Vec::new();
            let sql = COLUMNS.replace(
                "{vector_info}",
                vector::info_expr(vector::info_column(c, &shared.vector_info)),
            );
            for row in c.query(&sql, &[&owner, &name]).map_err(err)? {
                let row = row.map_err(err)?;
                let ty: String = row.get(1).map_err(err)?;
                let len: Option<i64> = row.get(2).map_err(err)?;
                let data_len: Option<i64> = row.get(3).map_err(err)?;
                let precision: Option<i64> = row.get(4).map_err(err)?;
                let scale: Option<i64> = row.get(5).map_err(err)?;
                let nullable: Option<String> = row.get(6).map_err(err)?;
                let default: Option<String> = row.get(7).map_err(err)?;
                let identity: Option<String> = row.get(8).map_err(err)?;
                let pk: i64 = row.get(9).map_err(err)?;
                let char_used: Option<String> = row.get(10).map_err(err)?;
                let info: Option<String> = row.get(11).map_err(err)?;
                out.push(ColumnInfo {
                    name: row.get(0).map_err(err)?,
                    data_type: if ty == "VECTOR" {
                        vector::declared(info.as_deref())
                    } else {
                        char_semantics(
                            format_type(&ty, len, data_len, precision, scale),
                            &ty,
                            char_used.as_deref(),
                        )
                    },
                    nullable: nullable.as_deref() != Some("N"),
                    primary_key: pk == 1,
                    auto_increment: identity.as_deref() == Some("YES"),
                    default_value: default
                        .map(|d| d.trim().to_string())
                        .filter(|d| !d.is_empty()),
                });
            }
            Ok(out)
        })
        .await
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let owner = self.owner(obj);
        let name = obj.name.clone();
        // Built from the dictionary without the owner, so two schemas compare
        // equal and the DDL runs on either.
        match obj.kind.as_str() {
            kinds::SEQUENCE => {
                return self
                    .run(move |c| structure::sequence(c, &owner, &name))
                    .await
            }
            kinds::SYNONYM => {
                let schema = self.schema.clone();
                return self
                    .run(move |c| structure::synonym(c, &owner, &name, &schema))
                    .await;
            }
            kinds::TYPE => {
                return self
                    .run(move |c| definition_fallback(c, kinds::TYPE, &owner, &name))
                    .await
            }
            _ => {}
        }
        let Some(meta) = metadata_type(&obj.kind) else {
            return Ok(None);
        };
        let kind = obj.kind.clone();
        let prepare = !self.metadata_ready;
        self.metadata_ready = true;
        self.run(move |c| {
            if prepare {
                if let Err(e) = c.execute(SET_METADATA_TRANSFORMS, &[]) {
                    tracing::debug!("oracle: DBMS_METADATA transforms: {e}");
                }
            }
            let get_ddl = || {
                c.query_row(
                    "SELECT DBMS_METADATA.GET_DDL(:1, :2, :3) FROM dual",
                    &[&meta, &name, &owner],
                )
                .and_then(|r| r.get::<Option<String>>(0))
            };
            // Now and then DBMS_METADATA raises NO_DATA_FOUND for a
            // materialized view (the query then has no row) and answers the
            // next time: the fallback's shorter DDL would show as a difference.
            match get_ddl().or_else(|e| {
                if matches!(e.kind(), oracledb::ErrorKind::NoDataFound) {
                    get_ddl()
                } else {
                    Err(e)
                }
            }) {
                Ok(Some(ddl)) if kind == kinds::TABLE => {
                    Ok(Some(with_indexes(c, ddl.trim(), &owner, &name)))
                }
                Ok(Some(ddl)) => Ok(Some(ddl.trim().to_string())),
                // No privilege on DBMS_METADATA for someone else's object:
                // rebuild what the dictionary views give.
                _ => definition_fallback(c, &kind, &owner, &name),
            }
        })
        .await
    }

    /// The cell editor's foreign-key list: `FETCH FIRST n ROWS ONLY`, the
    /// search bound as `:1`.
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
            "oracle",
            table,
            key_columns,
            label_column,
            search,
            limit,
        )
        .await
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let owner = self.schema.clone();
        let shared = self.shared.clone();
        self.run(move |c| {
            let info = vector::info_column(c, &shared.vector_info);
            ddl::load_schema(c, &owner, info)
        })
        .await
    }

    /// A schema-only account with quota on the default tablespace. Simple
    /// names fold to upper case, as Oracle does unquoted.
    async fn create_database(&mut self, name: &str) -> Result<()> {
        let name = schema_name(name)?;
        self.run(move |c| {
            let ts: Option<String> = c
                .query_row(
                    "SELECT property_value FROM database_properties WHERE property_name = 'DEFAULT_PERMANENT_TABLESPACE'",
                    &[],
                )
                .and_then(|r| r.get(0))
                .unwrap_or(None);
            let quota = ts.map(|t| format!(" QUOTA UNLIMITED ON {}", quote(&t))).unwrap_or_default();
            c.execute(&format!("CREATE USER {} NO AUTHENTICATION{quota}", quote(&name)), &[]).map_err(err)?;
            Ok(())
        })
        .await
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

    /// `DROP USER … CASCADE`: the schema and everything in it.
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(Error::Query("Falta el nombre del esquema.".into()));
        }
        let current = self.schema.clone();
        self.run(move |c| {
            let user: String = c
                .query_row("SELECT SYS_CONTEXT('USERENV', 'SESSION_USER') FROM dual", &[])
                .and_then(|r| r.get(0))
                .map_err(err)?;
            if name == current || name == user {
                return Err(Error::Query(format!(
                    "No se puede borrar el esquema {name}: es el de la sesión actual. Conectate a otro esquema primero."
                )));
            }
            c.execute(&format!("DROP USER {} CASCADE", quote(&name)), &[]).map_err(err)?;
            Ok(())
        })
        .await
    }

    /// `SELECT *`, or with the `SDO_GEOMETRY` columns as EWKT when the
    /// object has some (the client can't read object types; `spatial`).
    /// The contract's method is synchronous: the columns are read here on
    /// the caller's thread, as the plugin proxy does for this call.
    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        let owner = obj.schema().unwrap_or(&self.schema);
        let plain = select_top(
            Quote::Double,
            Limit::FetchFirst,
            Some(owner),
            &obj.name,
            limit,
        );
        let columns = self.browse_columns(owner, &obj.name);
        let table = dbine_driver::sql::qualified_name(Quote::Double, Some(owner), &obj.name);
        columns
            .and_then(|c| spatial::browse(&table, &c, limit))
            .unwrap_or(plain)
    }

    /// SQL*Plus-like: statements end at `;` or a `/` line, PL/SQL units at a
    /// `/` line; PROMPT, SET SERVEROUTPUT and SHOW ERRORS run here; the
    /// DBMS_OUTPUT lines of each statement follow it as messages.
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let statements = script::split(text);
        let switches_schema = switches_schema(&statements);
        let text = text.to_string();
        let autocommit = self.autocommit;
        let last_compiled = self.last_compiled.clone();
        let shared = self.shared.clone();
        let fork = out.fork();
        let (local, result, last_compiled) = self
            .run(move |c| {
                let mut local = fork;
                let mut cx = Ctx {
                    text: &text,
                    autocommit,
                    serveroutput: &shared.serveroutput,
                    killed: &shared.killed,
                    last_compiled,
                    binds: &[],
                };
                let result = run_script(c, &statements, max_rows, &mut cx, &mut local);
                Ok((local, result, cx.last_compiled))
            })
            .await?;
        self.last_compiled = last_compiled;
        out.merge(local);
        // The statement died because the interrupter killed the session.
        if result.is_err() && self.shared.killed.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        // ALTER SESSION SET CURRENT_SCHEMA, Oracle's USE (also from a block's
        // EXECUTE IMMEDIATE, even one that failed later): the tab follows
        // the schema, and a reconnect goes back to it.
        if switches_schema && !self.shared.killed.load(Ordering::SeqCst) {
            let current: Result<String> = self
                .run(|c| {
                    c.query_row(CURRENT_SCHEMA, &[])
                        .and_then(|r| r.get(0))
                        .map_err(err)
                })
                .await;
            match current {
                Ok(schema) => {
                    self.schema = schema.clone();
                    out.database = Some(schema);
                }
                Err(e) => tracing::debug!("oracle: reading CURRENT_SCHEMA failed: {e}"),
            }
        }
        result
    }

    /// One SQL statement or PL/SQL block with its values bound (`:1`,
    /// `:2`…), run as `execute` runs it (DBMS_OUTPUT, autocommit, the
    /// schema it switches to). A SQL*Plus command, DDL (Oracle binds no
    /// values there) or more than one statement: `Unsupported`, before
    /// anything runs, and the app sends literals.
    async fn execute_bound(
        &mut self,
        bound: &BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let (text, values) = numbered_each(bound);
        let statements = script::split(&text);
        let ddl = |s: &script::Statement| {
            matches!(
                script::first_word(&s.text).as_str(),
                "CREATE"
                    | "ALTER"
                    | "DROP"
                    | "GRANT"
                    | "REVOKE"
                    | "TRUNCATE"
                    | "COMMENT"
                    | "RENAME"
                    | "AUDIT"
            )
        };
        match statements.as_slice() {
            [s] if s.command.is_none() && !ddl(s) => {}
            _ => {
                return Err(Error::Unsupported(
                    "Oracle recibe los parámetros de una sentencia por vez (sin DDL)".into(),
                ))
            }
        }
        let autocommit = self.autocommit;
        let last_compiled = self.last_compiled.clone();
        let shared = self.shared.clone();
        let fork = out.fork();
        let (local, result, last_compiled) = self
            .run(move |c| {
                let mut local = fork;
                let mut cx = Ctx {
                    text: &text,
                    autocommit,
                    serveroutput: &shared.serveroutput,
                    killed: &shared.killed,
                    last_compiled,
                    binds: &values,
                };
                let result = run_script(c, &statements, max_rows, &mut cx, &mut local);
                Ok((local, result, cx.last_compiled))
            })
            .await?;
        self.last_compiled = last_compiled;
        out.merge(local);
        if result.is_err() && self.shared.killed.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        result
    }

    /// Plans per statement (SELECT, WITH and DML; the rest get none).
    ///
    /// Estimated: `EXPLAIN PLAN SET STATEMENT_ID = … FOR <stmt>`, read back
    /// from `PLAN_TABLE` (and `DBMS_XPLAN.DISPLAY` for the raw text), then
    /// deleted. Nothing runs.
    ///
    /// Actual: the session switches to `STATISTICS_LEVEL = ALL` for the
    /// run (back to TYPICAL after), each statement runs once as with
    /// `execute`, and its plan comes from the cursor that ran it
    /// (`V$SESSION.PREV_SQL_ID` → `V$SQL_PLAN_STATISTICS_ALL`, raw text
    /// from `DBMS_XPLAN.DISPLAY_CURSOR(…, 'ALLSTATS LAST')`). Nothing runs
    /// twice, so DML gets actual figures too. Without access to those
    /// views (SELECT_CATALOG_ROLE) it falls back to estimated plans.
    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let statements: Vec<_> = script::split(text)
            .into_iter()
            .filter(|s| s.command.is_none())
            .collect();
        let autocommit = self.autocommit;
        let fork = out.fork();
        let (local, result) = self
            .run(move |c| {
                let mut local = fork;
                let result =
                    explain_script(c, &statements, analyze, max_rows, autocommit, &mut local);
                Ok((local, result))
            })
            .await?;
        out.merge(local);
        if result.is_err() && self.shared.killed.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        result
    }

    /// `DBMS_TRANSACTION.LOCAL_TRANSACTION_ID`: set while a transaction is
    /// open (Oracle has no failed-transaction state: a failed statement
    /// only rolls itself back).
    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        self.run(|c| {
            let id: Option<String> = c
                .query_row(TRANSACTION_ID, &[])
                .and_then(|r| r.get(0))
                .map_err(err)?;
            Ok(Some(if id.is_some() {
                TxState::Open
            } else {
                TxState::Idle
            }))
        })
        .await
    }

    /// Back to Auto commits what's pending, as JDBC's setAutoCommit(true)
    /// does (the editor asks Confirmar / Deshacer before switching).
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if on && !self.autocommit {
            self.run(|c| c.commit().map_err(err)).await?;
        }
        self.autocommit = on;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        self.run(|c| c.commit().map_err(err)).await
    }

    async fn rollback(&mut self) -> Result<()> {
        self.run(|c| c.rollback().map_err(err)).await
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        let mut last = self.last_os;
        let (snap, last) = self
            .run(move |c| {
                let snap = monitor::snapshot(c, &mut last);
                Ok((snap, last))
            })
            .await?;
        self.last_os = last;
        Ok(snap)
    }

    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        let database = database.map(str::to_string);
        self.run(move |c| backup::history(c, database.as_deref()))
            .await
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        self.run(security::principals).await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        let principal = principal.to_string();
        self.run(move |c| security::grants(c, &principal)).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        self.run(security::available).await
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        self.run(blocking::blocking).await
    }

    async fn kill_session(&mut self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.run(move |c| blocking::kill(c, &id)).await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        self.run(processes::processes).await
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.run(move |c| processes::cancel(c, &id)).await
    }

    async fn own_process_id(&mut self) -> Result<Option<String>> {
        self.run(eta::own_id).await
    }

    async fn statement_progress(
        &mut self,
        id: &str,
    ) -> Result<Option<dbine_driver::StatementProgress>> {
        let id = id.to_string();
        self.run(move |c| eta::progress(c, &id)).await
    }

    async fn statement_stats(&mut self, sql: &str) -> Result<Option<dbine_driver::StatementStats>> {
        let sql = sql.to_string();
        self.run(move |c| eta::stats(c, &sql)).await
    }

    async fn top_statements(
        &mut self,
        opts: &dbine_driver::TopStatementsOptions,
    ) -> Result<dbine_driver::TopStatements> {
        let opts = opts.clone();
        self.run(move |c| top_statements::read(c, &opts)).await
    }

    async fn statement_plan(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
    ) -> Result<dbine_driver::StatementPlan> {
        let which = which.clone();
        self.run(move |c| top_statements::plan(c, &which)).await
    }

    async fn plan_force_script(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
        force: bool,
    ) -> Result<String> {
        top_statements::force_script(which, force)
    }

    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        let by_database = database.is_some();
        self.run(move |c| settings::read_settings(c, by_database))
            .await
    }

    async fn jobs(&mut self) -> Result<dbine_driver::jobs::JobList> {
        self.run(jobs::list).await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::jobs::JobDetail> {
        let id = id.to_string();
        self.run(move |c| jobs::detail(c, &id)).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::jobs::JobRun>> {
        let id = id.to_string();
        self.run(move |c| jobs::runs(c, &id, limit)).await
    }

    async fn run_job(&mut self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.run(move |c| jobs::run(c, &id)).await
    }

    async fn stop_job(&mut self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.run(move |c| jobs::stop(c, &id)).await
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        let id = id.to_string();
        self.run(move |c| jobs::set_enabled(c, &id, enabled)).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        let id = id.to_string();
        self.run(move |c| jobs::script(c, &id)).await
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        self.run(scheduler::info).await
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        let kind = kind.to_string();
        self.run(move |c| scheduler::items(c, &kind)).await
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        let (kind, id) = (kind.to_string(), id.map(str::to_string));
        self.run(move |c| scheduler::form(c, &kind, id.as_deref()))
            .await
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        let (kind, id, values) = (kind.to_string(), id.map(str::to_string), values.clone());
        self.run(move |c| scheduler::script(c, &kind, id.as_deref(), &values))
            .await
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        let (kind, id, values) = (kind.to_string(), id.map(str::to_string), values.clone());
        self.run(move |c| scheduler::save(c, &kind, id.as_deref(), &values))
            .await
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        let (kind, id) = (kind.to_string(), id.to_string());
        self.run(move |c| scheduler::delete_script(c, &kind, &id))
            .await
    }

    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        let (kind, id) = (kind.to_string(), id.to_string());
        self.run(move |c| scheduler::delete(c, &kind, &id)).await
    }

    /// A step of the chain a job runs now, to steer or stop.
    async fn scheduler_action_form(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
    ) -> Result<dbine_driver::ObjectForm> {
        let (kind, id, action) = (kind.to_string(), id.to_string(), action.to_string());
        self.run(move |c| scheduler::action_form(c, &kind, &id, &action))
            .await
    }

    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        let (kind, id, action) = (kind.to_string(), id.to_string(), action.to_string());
        let values = values.clone();
        self.run(move |c| scheduler::action_script(c, &kind, &id, &action, &values))
            .await
    }

    async fn scheduler_action(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &dbine_driver::FormValues,
    ) -> Result<()> {
        let (kind, id, action) = (kind.to_string(), id.to_string(), action.to_string());
        let values = values.clone();
        self.run(move |c| scheduler::run_action(c, &kind, &id, &action, &values))
            .await
    }

    async fn run_job_from(&mut self, id: &str, step: &str) -> Result<()> {
        let (id, step) = (id.to_string(), step.to_string());
        self.run(move |c| scheduler::run_from(c, &id, &step)).await
    }

    async fn clear_job_history(&mut self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.run(move |c| scheduler::clear_history(c, &id)).await
    }

    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        self.run(scheduler::logs).await
    }

    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        transfer::read_batches(self, spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::bulk_load(self, spec, columns, source, progress).await
    }

    /// A global temporary staging table (rows private to this session) in
    /// the user's schema, then `MERGE` / `INSERT … SELECT` in one
    /// transaction (`dbine_driver::write`).
    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        dbine_driver::write::staged_write(
            self,
            dbine_driver::write::StageFlavor::Oracle,
            spec,
            columns,
            source,
            progress,
            true,
        )
        .await
    }

    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        Some(self)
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
        self.profiler = None;
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        // The thin client has no break call, and it hangs when the server
        // interrupts a call (ALTER SYSTEM CANCEL SQL). Killing the session
        // from a second connection does stop it; the next call reconnects.
        // Needs the ALTER SYSTEM privilege; without it this only logs.
        let config = self.config.clone();
        let shared = self.shared.clone();
        Some(Arc::new(move || {
            let config = config.clone();
            let shared = shared.clone();
            std::thread::spawn(move || {
                let Ok((sid, serial)) = shared.ids.lock().map(|ids| *ids) else {
                    return;
                };
                // Set first: the killed statement may return before KILL does.
                shared.killed.store(true, Ordering::SeqCst);
                let killed = oracledb::connect(config).and_then(|c| {
                    c.execute(
                        &format!("ALTER SYSTEM KILL SESSION '{sid}, {serial}' IMMEDIATE"),
                        &[],
                    )
                });
                match killed {
                    // ORA-00031: marked for kill, it goes away shortly.
                    Err(e) if db_code(&e) != Some(31) => {
                        shared.killed.store(false, Ordering::SeqCst);
                        tracing::warn!("oracle: no se pudo cancelar la sentencia: {e}");
                    }
                    _ => {}
                }
            });
        }))
    }

    /// "Chequeo de salud" of the schema (see `health`).
    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health_checks_impl(database).await
    }

    /// "Buscar en la base" from the dictionary (see `search`).
    async fn search_code(
        &mut self,
        query: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        self.search_code_impl(query).await
    }

    /// The dictionary plus DBA_INDEX_USAGE (see `index_usage`).
    /// One cell by its row's key (see [`dbine_driver::cell`]), the key
    /// bound; a key part whose type takes no conversion from text (a RAW,
    /// a DATE) goes as its typed literal instead. The CLOB and BLOB caps
    /// lift on the connection's thread (`ValueScope`).
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        use dbine_driver::cell::{cell_statement, read_cell, sql_cell_value, table_sql};
        let table = table_sql(Quote::Double, &req.table);
        if key_needs_conversion(&req.types, &req.key) {
            let (stmt, pairs) = cell_statement(Quote::Double, &table, req)?;
            let text = stmt.render(|i| key_literal(&req.types, &pairs[i].0, &pairs[i].1));
            return read_cell(self, &text, &req.column, req.max_bytes).await;
        }
        sql_cell_value(self, req, Quote::Double, &table, &|c, v| {
            Ok(key_literal(&req.types, c, v))
        })
        .await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        let owner = self.owner(table);
        let name = table.name.clone();
        self.run(move |c| index_usage::report(c, &owner, &name).map(Some))
            .await
    }

    /// ALL_DEPENDENCIES and the foreign keys filtered by the object, and a
    /// source search for what the dictionary can't resolve (see `dependents`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.dependents_impl(target, scan).await
    }

    /// ALL_DEPENDENCIES, the foreign keys, ALL_SYNONYMS, the database
    /// links and the external tables' files (see `references`).
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.references_impl(target, scan).await
    }

    /// The whole schema's lineage from ALL_DEPENDENCIES, the foreign keys
    /// and ALL_SYNONYMS (see `lineage`).
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        self.lineage_graph_impl(database, scope, scan).await
    }

    /// ALL_TABLES.NUM_ROWS, the optimizer statistics (see `stats`).
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.row_estimates_impl().await
    }

    /// ALL_TAB_COMMENTS (views) and ALL_MVIEW_COMMENTS (see `stats`).
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        self.object_comments_impl().await
    }

    /// The documented built-ins for the server's release, checked against
    /// V$SQLFN_METADATA, and the schema's functions (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        self.function_catalog_impl().await
    }

    /// A routine's parameters from ALL_ARGUMENTS, package members included
    /// (see `functions`).
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<dbine_driver::RoutineSignature>> {
        self.routine_parameters_impl(routine).await
    }

    /// One query: SESSION_PRIVS and SESSION_ROLES (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        let database = database.map(str::to_string);
        self.run(move |c| permissions::check(c, database.as_deref()))
            .await
    }
}

/// A table's indexes GET_DDL('TABLE') leaves out: every one that doesn't
/// back its primary key or a unique constraint (those are in the table's
/// DDL), including domain indexes such as Oracle Text's. LOB, IOT and
/// cluster indexes come with the table.
const TABLE_INDEXES: &str = "SELECT i.owner, i.index_name, i.index_type FROM all_indexes i
  WHERE i.table_owner = :1 AND i.table_name = :2
    AND i.generated = 'N'
    AND i.index_type NOT IN ('LOB', 'IOT - TOP', 'CLUSTER')
    AND NOT EXISTS (
          SELECT 1 FROM all_constraints k
           WHERE k.owner = i.table_owner AND k.table_name = i.table_name
             AND k.index_owner = i.owner AND k.index_name = i.index_name
             AND k.constraint_type IN ('P', 'U'))
  ORDER BY i.index_name";

/// The table's DDL followed by its standalone indexes' (see
/// [`TABLE_INDEXES`]). An index DBMS_METADATA can't describe is left out.
/// A vector index is asked for as `VECTOR_INDEX`: as an `INDEX`
/// DBMS_METADATA writes a bare `CREATE INDEX … ("V")`, a B-tree.
fn with_indexes(c: &Connection, table_ddl: &str, owner: &str, name: &str) -> String {
    let mut out = table_ddl.to_string();
    let indexes: Vec<(String, String, &str)> = match c.query(TABLE_INDEXES, &[&owner, &name]) {
        Ok(rows) => rows
            .filter_map(|r| r.ok())
            .filter_map(|r| {
                let vector = r.get::<Option<String>>(2).ok()?.as_deref() == Some(vector::KIND);
                Some((
                    r.get::<String>(0).ok()?,
                    r.get::<String>(1).ok()?,
                    if vector { "VECTOR_INDEX" } else { "INDEX" },
                ))
            })
            .collect(),
        Err(e) => {
            tracing::debug!("oracle: indexes of {owner}.{name}: {e}");
            return out;
        }
    };
    for (ix_owner, ix, kind) in indexes {
        let get_ddl = || {
            c.query_row(
                "SELECT DBMS_METADATA.GET_DDL(:1, :2, :3) FROM dual",
                &[&kind, &ix, &ix_owner],
            )
            .and_then(|r| r.get::<Option<String>>(0))
        };
        // A vector index's first GET_DDL in a session raises NO_DATA_FOUND
        // now and then, like a materialized view's; the next one answers.
        match get_ddl().or_else(|e| {
            if matches!(e.kind(), oracledb::ErrorKind::NoDataFound) {
                get_ddl()
            } else {
                Err(e)
            }
        }) {
            Ok(Some(d)) if !d.trim().is_empty() => {
                out.push_str("\n\n");
                out.push_str(d.trim());
            }
            Ok(_) => {}
            Err(e) => tracing::debug!("oracle: DDL of index {ix_owner}.{ix}: {e}"),
        }
    }
    out
}

fn definition_fallback(
    c: &Connection,
    kind: &str,
    owner: &str,
    name: &str,
) -> Result<Option<String>> {
    let qualified = format!("{}.{}", quote(owner), quote(name));
    match kind {
        "view" => {
            let text = c
                .query_row(
                    "SELECT text FROM all_views WHERE owner = :1 AND view_name = :2",
                    &[&owner, &name],
                )
                .and_then(|r| r.get::<Option<String>>(0))
                .map_err(err)?;
            Ok(text.map(|t| format!("CREATE OR REPLACE VIEW {qualified} AS\n{}", t.trim())))
        }
        "materialized_view" => {
            let text = c
                .query_row(
                    "SELECT query FROM all_mviews WHERE owner = :1 AND mview_name = :2",
                    &[&owner, &name],
                )
                .and_then(|r| r.get::<Option<String>>(0))
                .map_err(err)?;
            Ok(text.map(|t| format!("CREATE MATERIALIZED VIEW {qualified} AS\n{}", t.trim())))
        }
        "procedure" | "function" | "trigger" | "type" | PACKAGE => {
            let body = match kind {
                PACKAGE => "PACKAGE BODY",
                "type" => "TYPE BODY",
                _ => "",
            };
            let ty = kind.to_uppercase();
            let rows = c
                .query(
                    "SELECT line, text FROM all_source WHERE owner = :1 AND name = :2 AND type IN (:3, :4)
                      ORDER BY CASE WHEN type LIKE '% BODY' THEN 2 ELSE 1 END, line",
                    &[&owner, &name, &ty, &body],
                )
                .map_err(err)?;
            let mut lines = Vec::new();
            for row in rows {
                let row = row.map_err(err)?;
                lines.push((
                    row.get::<i64>(0).map_err(err)?,
                    row.get::<Option<String>>(1)
                        .map_err(err)?
                        .unwrap_or_default(),
                ));
            }
            Ok(plsql_source(&lines))
        }
        _ => Ok(None),
    }
}

/// A unit's CREATE from its ALL_SOURCE lines (spec first, then body).
fn plsql_source(lines: &[(i64, String)]) -> Option<String> {
    let mut src = String::new();
    for (line, text) in lines {
        if *line == 1 {
            if !src.is_empty() {
                src.push_str("\n/\n\n");
            }
            src.push_str("CREATE OR REPLACE ");
        }
        src.push_str(text);
    }
    (!src.is_empty()).then(|| format!("{}\n/", src.trim_end()))
}

// ------------------------------------------------------------- execution

/// What `execute` keeps between statements.
struct Ctx<'a> {
    /// The text `execute` got: error positions and lines are relative to it.
    text: &'a str,
    autocommit: bool,
    serveroutput: &'a AtomicBool,
    /// The interrupter killed the session: the script stops there.
    killed: &'a AtomicBool,
    last_compiled: Option<script::Object>,
    /// `execute_bound`: the values of the statement's `:1`, `:2`… (one per
    /// occurrence, see [`numbered_each`]).
    binds: &'a [ParamValue],
}

/// The statement with `:1`, `:2`… one per occurrence, and the values in
/// that order: Oracle binds a SQL statement's placeholders by position, so
/// a value used twice is bound twice.
fn numbered_each(bound: &BoundStatement) -> (String, Vec<ParamValue>) {
    let mut values = Vec::new();
    let text = bound.render(|i| {
        if let Some(v) = bound.values.get(i) {
            values.push(v.clone());
        }
        format!(":{}", values.len())
    });
    (text, values)
}

const SERVEROUTPUT_ON: &str = "BEGIN DBMS_OUTPUT.ENABLE(NULL); END;";
const SERVEROUTPUT_OFF: &str = "BEGIN DBMS_OUTPUT.DISABLE; END;";
const CURRENT_SCHEMA: &str = "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual";
const TRANSACTION_ID: &str = "SELECT DBMS_TRANSACTION.LOCAL_TRANSACTION_ID FROM dual";

/// A statement of the script may switch the current schema: an `ALTER
/// SESSION` or a PL/SQL unit that names `CURRENT_SCHEMA`.
fn switches_schema(statements: &[script::Statement]) -> bool {
    statements.iter().any(|s| {
        s.command.is_none()
            && (s.plsql || script::first_word(&s.text) == "ALTER")
            && s.text.to_ascii_uppercase().contains("CURRENT_SCHEMA")
    })
}

/// The units of `statements` in order. When the app hands over the whole
/// script (`Whole`: no running statement), this driver numbers them, stamps
/// their results, reports each one live to `out.progress_sink` and, with
/// `out.continue_on_error == Some(true)`, records a failure and goes on, as
/// SQL*Plus does; a fatal error or a cancel still ends the script. Every
/// other caller stops at the first failure, as before.
fn run_script(
    c: &Connection,
    statements: &[script::Statement],
    max_rows: usize,
    cx: &mut Ctx,
    out: &mut QueryOutcome,
) -> Result<()> {
    let own = out.current_statement.is_none();
    for (index, s) in statements.iter().enumerate() {
        let offset = s.start.min(cx.text.len());
        let line = line_of(cx.text, offset);
        if own {
            out.current_statement = Some(index);
        }
        out.adopt_plain_messages();
        let (r0, l0, e0) = (out.results.len(), out.log.len(), out.errors.len());
        let started = std::time::Instant::now();
        let r = run_unit(c, s, max_rows, cx, out);
        // Its DBMS_OUTPUT lines, failed or not (what a block printed before
        // raising), after every statement as SQL*Plus does: DDL and DML
        // print too through their triggers.
        if s.command.is_none()
            && cx.serveroutput.load(Ordering::SeqCst)
            && !cx.killed.load(Ordering::SeqCst)
        {
            drain_output(c, out);
        }
        if !own {
            r?;
            continue;
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        for res in &mut out.results[r0..] {
            res.statement = Some(index);
            res.offset = Some(offset);
            res.line = Some(line);
            res.elapsed_ms.get_or_insert(elapsed_ms);
        }
        // Killed by the interrupter: whatever the statement says, it's a cancel.
        if r.is_err() && cx.killed.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        let failed = r.err().map(|e| match e {
            Error::Statement(_)
            | Error::Cancelled
            | Error::Connect(_)
            | Error::AuthFailed(_)
            | Error::Io(_) => e,
            // No place given (SHOW ERRORS reading ALL_ERRORS…): the unit's.
            other => ScriptError::new(other.to_string())
                .at_offset(offset)
                .at_line(line)
                .into(),
        });
        let editor = out.continue_on_error.is_some() || out.progress_sink.is_some();
        if let Some(e) = &failed {
            if matches!(e, Error::Cancelled) {
                return Err(Error::Cancelled);
            }
            if editor {
                out.push_error(e.to_script_error());
            }
        }
        out.adopt_plain_messages();
        if let Some(sink) = out.progress_sink.clone() {
            (sink.0)(&StatementEnd {
                statement: index,
                offset,
                line,
                elapsed_ms,
                results: out.results[r0..].to_vec(),
                log: out.log[l0..].to_vec(),
                errors: out.errors[e0..].to_vec(),
            });
        }
        match failed {
            Some(e) if out.continue_on_error != Some(true) || e.ends_script() => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// One statement or SQL*Plus command of the script.
fn run_unit(
    c: &Connection,
    s: &script::Statement,
    max_rows: usize,
    cx: &mut Ctx,
    out: &mut QueryOutcome,
) -> Result<()> {
    use script::Command;
    match &s.command {
        Some(Command::Prompt(text)) => out.info(text.clone()),
        Some(Command::ServerOutput(on)) => {
            c.execute(
                if *on {
                    SERVEROUTPUT_ON
                } else {
                    SERVEROUTPUT_OFF
                },
                &[],
            )
            .map_err(|e| statement_error(&e, cx.text, s))?;
            cx.serveroutput.store(*on, Ordering::SeqCst);
        }
        Some(Command::ShowErrors(target)) => {
            show_errors(c, target.as_ref().or(cx.last_compiled.as_ref()), out)?
        }
        Some(Command::Ignored) => {}
        Some(Command::Unsupported) if script::first_word(&s.text) == "WHENEVER" => {
            out.warning(format!(
                "SQL*Plus: «{}» no se aplica; para eso está «Seguir si hay un error».",
                s.text
            ));
        }
        Some(Command::Unsupported) => out.warning(format!(
            "SQL*Plus: DBine no ejecuta «{}»; se omite.",
            s.text
        )),
        None => {
            let before = out.results.len();
            run_statement(c, &s.text, max_rows, cx.autocommit, out, cx.binds).map_err(|e| {
                let server = c.version().map_or(0, |v| v.0 as u32);
                vector::with_release_hint(statement_error(&e, cx.text, s), server, &s.text)
            })?;
            let tag = script::tag(&s.text);
            for r in &mut out.results[before..] {
                r.tag.get_or_insert_with(|| tag.clone());
            }
            if let Some(obj) = script::compiled_object(&s.text) {
                report_compile(c, &obj, cx.text, s, out);
                cx.last_compiled = Some(obj);
            }
        }
    }
    Ok(())
}

/// A failed statement with Oracle's code and, when it says, the place:
/// PL/SQL's `line L, column C` (ORA-06550) or `at line L` (ORA-06512 in an
/// anonymous block), else the parse offset. Offsets and lines are relative
/// to `text`, what `execute` got.
fn statement_error(e: &oracledb::Error, text: &str, s: &script::Statement) -> Error {
    match e.kind() {
        oracledb::ErrorKind::DbError(d) => {
            db_statement_error(d.code(), d.offset(), d.message(), text, s)
        }
        kind => {
            let mut se = ScriptError::new(e.to_string());
            if matches!(
                kind,
                oracledb::ErrorKind::DeadConnection
                    | oracledb::ErrorKind::NotConnected
                    | oracledb::ErrorKind::UnableToRecover
            ) {
                se = se.fatal();
            }
            let at = s.start.min(text.len());
            se.at_offset(at).at_line(line_of(text, at)).into()
        }
    }
}

/// [`statement_error`] for a server error: its code, parse offset and text.
fn db_statement_error(
    code: usize,
    offset: usize,
    message: &str,
    text: &str,
    s: &script::Statement,
) -> Error {
    let message = message.trim_end();
    let mut se = ScriptError::new(message).with_code(format!("ORA-{code:05}"));
    // The session is gone (killed, connection lost, instance down).
    if matches!(code, 28 | 1012 | 1089 | 1092 | 3113 | 3114 | 3135) {
        se = se.fatal();
    }
    let place = if s.verbatim {
        error_place(&s.text, message, offset)
    } else {
        None
    };
    let at = (s.start + place.unwrap_or(0)).min(text.len());
    se.at_offset(at).at_line(line_of(text, at)).into()
}

/// The script cut as SQL*Plus runs it (see [`Driver::split_script`]).
fn script_units(text: &str) -> Vec<dbine_driver::ScriptStatement> {
    use dbine_driver::sql::StatementKind;
    script::split(text)
        .into_iter()
        .filter_map(|s| {
            let (start, end) = (s.start.min(text.len()), s.end.min(text.len()));
            let written = text.get(start..end)?.trim_end();
            (!written.is_empty()).then(|| dbine_driver::ScriptStatement {
                text: written.to_string(),
                start,
                end: start + written.len(),
                line: line_of(text, start),
                kind: if s.plsql || s.command.is_some() {
                    StatementKind::Block
                } else {
                    StatementKind::Sql
                },
                repeat: 1,
                error: None,
            })
        })
        .collect()
}

/// 1-based line of byte `at` in `text`.
fn line_of(text: &str, at: usize) -> u32 {
    text.as_bytes()[..at.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as u32
        + 1
}

/// Byte offset in `stmt` of where the server says it failed (see
/// [`statement_error`]). `offset`: the server's parse offset, in bytes of
/// the UTF-8 text (0 when it gives none).
fn error_place(stmt: &str, message: &str, offset: usize) -> Option<usize> {
    if let Some((line, col)) = plsql_line_col(message) {
        return line_col_offset(stmt, line, col);
    }
    if let Some(line) = anonymous_block_line(message) {
        if matches!(script::first_word(stmt).as_str(), "BEGIN" | "DECLARE") {
            return line_col_offset(stmt, line, 1);
        }
    }
    (offset > 0).then(|| {
        (0..=offset.min(stmt.len()))
            .rev()
            .find(|&i| stmt.is_char_boundary(i))
            .unwrap_or(0)
    })
}

/// `ORA-06550: line 3, column 7:` → (3, 7).
fn plsql_line_col(message: &str) -> Option<(usize, usize)> {
    let rest = &message[message.find("ORA-06550: line ")? + "ORA-06550: line ".len()..];
    let (line, rest) = rest.split_once(", column ")?;
    let col: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((line.parse().ok()?, col.parse().ok()?))
}

/// `ORA-06512: at line 4` (no object name: the anonymous block itself) → 4.
fn anonymous_block_line(message: &str) -> Option<usize> {
    let rest = &message[message.find("ORA-06512: at line ")? + "ORA-06512: at line ".len()..];
    rest.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// Byte offset of 1-based `line`, `col` (characters) in `text`.
fn line_col_offset(text: &str, line: usize, col: usize) -> Option<usize> {
    let start = if line <= 1 {
        0
    } else {
        text.match_indices('\n').nth(line - 2)?.0 + 1
    };
    let row = &text[start..];
    let row = &row[..row.find('\n').unwrap_or(row.len())];
    Some(
        start
            + row
                .char_indices()
                .nth(col.saturating_sub(1))
                .map_or(row.len(), |(i, _)| i),
    )
}

/// The compile errors and warnings of `obj`, by ALL_ERRORS: (line,
/// position, text, is a warning).
const OBJECT_ERRORS: &str = "SELECT line, position, text, attribute FROM all_errors
  WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND name = :2 AND type = :3
  ORDER BY sequence";

struct CompileError {
    line: usize,
    position: usize,
    text: String,
    warning: bool,
}

fn object_errors(
    c: &Connection,
    obj: &script::Object,
) -> std::result::Result<Vec<CompileError>, oracledb::Error> {
    // '' binds as NULL: the current schema.
    let owner = obj.owner.clone().unwrap_or_default();
    let mut errors = Vec::new();
    for row in c.query(OBJECT_ERRORS, &[&owner, &obj.name, &obj.kind])? {
        let row = row?;
        errors.push(CompileError {
            line: row.get::<i64>(0)?.max(0) as usize,
            position: row.get::<i64>(1)?.max(0) as usize,
            text: row
                .get::<Option<String>>(2)?
                .unwrap_or_default()
                .trim_end()
                .to_string(),
            warning: row.get::<Option<String>>(3)?.as_deref() == Some("WARNING"),
        });
    }
    Ok(errors)
}

fn object_label(obj: &script::Object) -> String {
    match &obj.owner {
        Some(o) => format!("{} {o}.{}", obj.kind, obj.name),
        None => format!("{} {}", obj.kind, obj.name),
    }
}

/// `PLS-00201: …` → `PLS-00201`.
fn message_code(text: &str) -> Option<String> {
    let (code, _) = text.split_once(':')?;
    let ok = code.len() == 9
        && code.as_bytes()[3] == b'-'
        && code[..3].bytes().all(|b| b.is_ascii_uppercase())
        && code[4..].bytes().all(|b| b.is_ascii_digit());
    ok.then(|| code.to_string())
}

/// After a CREATE / ALTER of PL/SQL or a view: its compile errors, as
/// SQL Developer shows them. The object exists (invalid), so the statement
/// itself didn't fail: a warning says so, and each error is recorded at its
/// line of the script, with PL/SQL's code. Warnings (PLW-) are messages.
fn report_compile(
    c: &Connection,
    obj: &script::Object,
    text: &str,
    s: &script::Statement,
    out: &mut QueryOutcome,
) {
    let errors = match object_errors(c, obj) {
        Ok(e) => e,
        Err(e) => {
            tracing::debug!("oracle: ALL_ERRORS unreadable: {e}");
            return;
        }
    };
    if errors.iter().any(|e| !e.warning) {
        out.message(Message {
            level: MessageLevel::Warning,
            text: format!("{} se creó con errores de compilación.", object_label(obj)),
            code: Some("ORA-24344".into()),
            line: Some(line_of(text, s.start)),
            ..Default::default()
        });
    }
    for e in errors {
        // Error lines count from the object's kind keyword (its source's
        // first line); a trigger's from its PL/SQL block.
        let at = obj
            .source_line
            .filter(|_| s.verbatim && e.line > 0)
            .and_then(|l| line_col_offset(&s.text, l as usize + e.line - 1, e.position.max(1)))
            .map_or(s.start, |o| s.start + o);
        let code = message_code(&e.text);
        if e.warning {
            out.message(Message {
                level: MessageLevel::Warning,
                text: e.text,
                code,
                line: Some(line_of(text, at)),
                ..Default::default()
            });
        } else {
            let mut se = ScriptError::new(e.text)
                .at_offset(at)
                .at_line(line_of(text, at));
            se.code = code;
            out.push_error(se);
        }
    }
}

/// SHOW ERRORS: `obj`'s compile errors as messages, SQL*Plus style.
fn show_errors(c: &Connection, obj: Option<&script::Object>, out: &mut QueryOutcome) -> Result<()> {
    let Some(obj) = obj else {
        out.info("No se compiló ningún objeto en esta sesión.");
        return Ok(());
    };
    let errors = object_errors(c, obj).map_err(err)?;
    if errors.is_empty() {
        out.info(format!("{}: sin errores.", object_label(obj)));
        return Ok(());
    }
    out.info(format!("Errores de {}:", object_label(obj)));
    for e in errors {
        out.message(Message {
            level: MessageLevel::Warning,
            text: format!("Línea {}, columna {}: {}", e.line, e.position, e.text),
            code: message_code(&e.text),
            ..Default::default()
        });
    }
    Ok(())
}

fn run_statement(
    c: &Connection,
    sql: &str,
    max_rows: usize,
    autocommit: bool,
    out: &mut QueryOutcome,
    binds: &[ParamValue],
) -> std::result::Result<(), oracledb::Error> {
    match run_statement_with(c, sql, max_rows, autocommit, out, true, binds) {
        // The thin client keeps a statement whose parse failed in its cache,
        // with a cursor the server never opened: running it again reports
        // ORA-01003 instead of the real error. Taking it out of the cache
        // (building it uncached, not running it) evicts that entry; the
        // retry then parses it afresh.
        Err(e) if db_code(&e) == Some(1003) => {
            drop(
                c.statement(sql)
                    .map(|b| b.exclude_from_cache())
                    .and_then(|b| b.build()),
            );
            run_statement_with(c, sql, max_rows, autocommit, out, false, binds)
        }
        other => other,
    }
}

fn run_statement_with(
    c: &Connection,
    sql: &str,
    max_rows: usize,
    autocommit: bool,
    out: &mut QueryOutcome,
    cached: bool,
    binds: &[ParamValue],
) -> std::result::Result<(), oracledb::Error> {
    let owned: Vec<Box<dyn oracledb::ToDbValue>> = binds.iter().map(bind_value).collect();
    let params: Vec<&dyn oracledb::ToDbValue> = owned.iter().map(|b| b.as_ref()).collect();
    let params = params.as_slice();
    // The client looks for binds in DDL too, so a trigger's `:new.x` would
    // ask for bind values: hand such DDL to EXECUTE IMMEDIATE as a string.
    let is_ddl = matches!(script::first_word(sql).as_str(), "CREATE" | "ALTER");
    if is_ddl && script::has_bind_like(sql) {
        c.execute(&execute_immediate(sql), &[])?;
        out.results.push(Default::default());
        return Ok(());
    }
    // A read that may stop at the cap stays out of the cache: its cursor,
    // left with rows unread, is closed with the next call instead of kept.
    let cached = cached && !out.stop_at_cap;
    let mut stmt = c
        .statement(sql)
        .map(|b| if cached { b } else { b.exclude_from_cache() })
        .and_then(|b| b.build())?;
    if stmt.is_query() {
        // Object columns (SDO_GEOMETRY…): the client can't read them, the
        // query runs again with them converted on the server.
        let cursor = match stmt.query(params) {
            Ok(cursor) => cursor,
            Err(e) if is_object_error(&e) => {
                return run_converted(c, sql, max_rows, out, Some(e), params)
            }
            Err(e) => return Err(e),
        };
        if cursor.columns().iter().any(|m| is_object_type(m.db_type())) {
            drop(cursor);
            return run_converted(c, sql, max_rows, out, None, params);
        }
        return fetch(c, sql, cursor, max_rows, out);
    }
    let (dml, plsql) = (stmt.is_dml(), stmt.is_plsql());
    let res = stmt.execute(params)?;
    if dml {
        out.push_affected(res.rows_affected());
    } else {
        out.results.push(Default::default());
    }
    // Auto: what a DML statement or a block (and CALL) changed is committed
    // at once.
    if autocommit && (dml || plsql) {
        c.commit()?;
    }
    Ok(())
}

/// A parameter as the thin client sends it: text as VARCHAR2, numbers as
/// NUMBER (exact), dates as DATE / TIMESTAMP, booleans as 1 / 0 (BOOLEAN
/// is only 23ai's), NULL as a NULL VARCHAR2.
fn bind_value(v: &ParamValue) -> Box<dyn oracledb::ToDbValue> {
    let part =
        |s: &str, a: usize, b: usize| s.get(a..b).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
    match v {
        ParamValue::Null => Box::new(None::<String>),
        ParamValue::Text(s) => Box::new(s.clone()),
        ParamValue::Number(n) => match n.parse::<OracleNumber>() {
            Ok(n) => Box::new(n),
            Err(_) => Box::new(n.clone()),
        },
        ParamValue::Bool(b) => Box::new(*b as i64),
        ParamValue::Date(d) => Box::new(OracleTimestamp::new_date(
            part(d, 0, 4) as i16,
            part(d, 5, 7) as u8,
            part(d, 8, 10) as u8,
        )),
        ParamValue::DateTime(d) => {
            let nanos = d
                .get(20..)
                .map(|f| format!("{f:0<9}")[..9].parse::<u32>().unwrap_or(0))
                .unwrap_or(0);
            Box::new(OracleTimestamp::new_timestamp(
                part(d, 0, 4) as i16,
                part(d, 5, 7) as u8,
                part(d, 8, 10) as u8,
                part(d, 11, 13) as u8,
                part(d, 14, 16) as u8,
                part(d, 17, 19) as u8,
                nanos,
            ))
        }
    }
}

/// A query's rows into `out`. Columns that are geometries converted to
/// text (`spatial::converted`) are typed `SDO_GEOMETRY` and come whole.
///
/// Each round trip brings as many rows as fit [`FETCH_BYTES`] (100 to
/// 1,000, see [`fetch_size`]). Past the cap a row is only counted, never
/// converted; an interactive read ends at the first one, its cursor
/// dropped (and closed with the next call: such a statement isn't cached).
fn fetch(
    c: &Connection,
    sql: &str,
    mut cursor: Cursor,
    max_rows: usize,
    out: &mut QueryOutcome,
) -> std::result::Result<(), oracledb::Error> {
    cursor.set_fetch_array_size(fetch_size(cursor.columns()));
    let types: Vec<&'static oracledb::DbType> =
        cursor.columns().iter().map(|m| m.db_type()).collect();
    let names: Vec<&str> = cursor.columns().iter().map(|m| m.name()).collect();
    let geo = spatial::converted(sql, &names);
    // WITH LOCAL TIME ZONE values come in the database's time zone.
    let dbtz = if types.iter().any(|t| t.name() == "DB_TYPE_TIMESTAMP_LTZ") {
        db_time_zone(c)
    } else {
        None
    };
    out.begin_result(
        cursor
            .columns()
            .iter()
            .zip(&geo)
            .map(|(m, g)| {
                if *g {
                    ResultColumn::new(m.name(), spatial::TYPE_NAME)
                } else if m.db_type().name() == "DB_TYPE_VECTOR" {
                    // `VECTOR(3, FLOAT32)`, its cells JSON arrays.
                    let shape = vector::column_shape(&m.data_type(), m.is_sparse_vector());
                    ResultColumn::new(m.name(), shape.ddl()).with_vector(shape.meta())
                } else {
                    ResultColumn::new(m.name(), m.data_type())
                }
            })
            .collect(),
    );
    for row in cursor {
        let row = row?;
        if !out.wants_row(max_rows) {
            if out.count_row() {
                continue;
            }
            break;
        }
        out.push_row(
            types
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    if geo[i] {
                        geometry_text(&row, i)
                    } else {
                        cell_in(&row, i, t, dbtz)
                    }
                })
                .collect(),
            max_rows,
        );
    }
    Ok(())
}

/// What one fetch round trip should bring at most, by the columns' declared
/// widths: about 1 MiB.
const FETCH_BYTES: u64 = 1 << 20;

/// The rows per fetch for a query with these columns: as many as fit
/// [`FETCH_BYTES`] by their declared widths (a LOB, LONG, JSON, XML or
/// vector column counted as 32 KiB), between the client's own 100 and
/// 1,000. A capped read of 5,001 narrow rows takes 6 round trips, not 51.
fn fetch_size(columns: &[oracledb::Metadata]) -> u32 {
    let width: u64 = columns
        .iter()
        .map(|m| match m.db_type().name() {
            "DB_TYPE_CLOB"
            | "DB_TYPE_NCLOB"
            | "DB_TYPE_BLOB"
            | "DB_TYPE_BFILE"
            | "DB_TYPE_LONG"
            | "DB_TYPE_LONG_NVARCHAR"
            | "DB_TYPE_LONG_RAW"
            | "DB_TYPE_JSON"
            | "DB_TYPE_VECTOR"
            | "DB_TYPE_XMLTYPE"
            | "DB_TYPE_OBJECT" => 32 * 1024,
            _ => u64::from(m.buffer_size()).max(8),
        })
        .sum();
    fetch_rows_for(width)
}

/// [`fetch_size`] for rows `width` bytes wide.
fn fetch_rows_for(width: u64) -> u32 {
    (FETCH_BYTES / width.max(1)).clamp(100, 1_000) as u32
}

fn is_object_type(t: &oracledb::DbType) -> bool {
    t.name() == "DB_TYPE_OBJECT"
}

/// The client's "unsupported database type DB_TYPE_OBJECT".
fn is_object_error(e: &oracledb::Error) -> bool {
    matches!(e.kind(), oracledb::ErrorKind::UnsupportedDbType(t) if is_object_type(t))
}

/// A query with object columns, again as `spatial::wrap`: its SDO_GEOMETRY
/// columns as EWKT. Any other object type fails the conversion: the
/// client's error, with a message on what to select instead.
fn run_converted(
    c: &Connection,
    sql: &str,
    max_rows: usize,
    out: &mut QueryOutcome,
    original: Option<oracledb::Error>,
    params: &[&dyn oracledb::ToDbValue],
) -> std::result::Result<(), oracledb::Error> {
    let mut stmt = c
        .statement(sql)
        .and_then(|b| b.exclude_from_cache().build())?;
    stmt.ensure_fully_parsed()?;
    let columns: Vec<(String, bool)> = stmt
        .out_metadata()
        .iter()
        .map(|m| (m.name().to_string(), is_object_type(m.db_type())))
        .collect();
    drop(stmt);
    let objects: Vec<String> = columns
        .iter()
        .filter(|(_, o)| *o)
        .map(|(n, _)| n.clone())
        .collect();
    if objects.is_empty() {
        // Not described as objects after all: run it as it is.
        return match original {
            Some(e) => Err(e),
            None => {
                let cursor = c
                    .statement(sql)
                    .and_then(|b| b.exclude_from_cache().build())
                    .and_then(|s| s.query(params))?;
                fetch(c, sql, cursor, max_rows, out)
            }
        };
    }
    let wrapped = spatial::wrap(sql, &columns);
    let run = c
        .statement(&wrapped)
        .and_then(|b| b.exclude_from_cache().build())
        .and_then(|s| s.query(params));
    match run {
        Ok(cursor) => {
            fetch(c, &wrapped, cursor, max_rows, out)?;
            out.info(format!(
                "{}: SDO_GEOMETRY como texto (EWKT, con SDO_UTIL.TO_WKTGEOMETRY), porque el cliente de Oracle no lee tipos de objeto.",
                objects.join(", ")
            ));
            Ok(())
        }
        Err(e) => {
            tracing::debug!("oracle: converting object columns failed: {e}");
            out.warning(spatial::hint(&objects));
            Err(original.unwrap_or(e))
        }
    }
}

/// A geometry converted to EWKT / WKT text: whole, up to
/// `spatial::TEXT_CAP`.
fn geometry_text(row: &Row, i: usize) -> Value {
    match row.get::<Option<String>>(i) {
        Ok(Some(mut s)) => {
            if s.len() > spatial::TEXT_CAP && !dbine_driver::values_whole() {
                let mut end = spatial::TEXT_CAP;
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                s.truncate(end);
                s.push('…');
            }
            s.into()
        }
        Ok(None) => Value::Null,
        Err(e) => format!("<{e}>").into(),
    }
}

// ------------------------------------------------------------------ plans

fn explain_script(
    c: &Connection,
    statements: &[script::Statement],
    analyze: bool,
    max_rows: usize,
    autocommit: bool,
    out: &mut QueryOutcome,
) -> Result<()> {
    let stats = analyze && cursor_stats_available(c);
    if analyze && !stats {
        out.messages.push(
            "Sin acceso a V$SESSION / V$SQL_PLAN_STATISTICS_ALL (SELECT_CATALOG_ROLE): se muestran los planes estimados."
                .into(),
        );
    }
    if stats {
        c.execute("ALTER SESSION SET statistics_level = ALL", &[])
            .map_err(err)?;
    }
    let result = statements.iter().try_for_each(|s| {
        let explainable = !s.plsql && plan::explainable(&script::first_word(&s.text));
        if !analyze {
            if explainable {
                out.plans.push(estimated_plan(c, &s.text, autocommit)?);
            } else {
                out.messages.push(format!("Sin plan (no se ejecutó): {}", plan::short(&s.text)));
            }
            return Ok(());
        }
        if explainable && stats {
            run_statement(c, &s.text, max_rows, autocommit, out, &[]).map_err(err)?;
            match cursor_plan(c, &s.text) {
                Ok(Some(p)) => {
                    if !p.actual {
                        out.messages.push(format!(
                            "Oracle reutilizó un cursor sin estadísticas de ejecución; el plan no trae cifras reales: {}",
                            plan::short(&s.text)
                        ));
                    }
                    out.plans.push(p);
                }
                other => {
                    if let Err(e) = other {
                        tracing::debug!("oracle: cursor plan unavailable: {e}");
                    }
                    out.plans.push(estimated_plan(c, &s.text, autocommit)?);
                }
            }
        } else if explainable {
            out.plans.push(estimated_plan(c, &s.text, autocommit)?);
            run_statement(c, &s.text, max_rows, autocommit, out, &[]).map_err(err)?;
        } else {
            let r = run_statement(c, &s.text, max_rows, autocommit, out, &[]).map_err(err);
            if s.plsql {
                drain_output(c, out);
            }
            r?;
        }
        Ok(())
    });
    if stats {
        if let Err(e) = c.execute("ALTER SESSION SET statistics_level = TYPICAL", &[]) {
            tracing::debug!("oracle: could not restore statistics_level: {e}");
        }
    }
    if analyze {
        drain_output(c, out);
    }
    result
}

/// Whether this login can read the executed cursor's plan statistics.
fn cursor_stats_available(c: &Connection) -> bool {
    [
        "SELECT 1 FROM v$session WHERE 1 = 0",
        "SELECT 1 FROM v$sql_plan_statistics_all WHERE 1 = 0",
    ]
    .iter()
    .all(|q| c.query(q, &[]).is_ok())
}

/// A `STATEMENT_ID` for PLAN_TABLE, unique enough for one session.
fn statement_id() -> String {
    use std::sync::atomic::AtomicU64;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() % 1_000_000_000_000);
    format!(
        "DBINE_{nanos}_{}",
        SEQ.fetch_add(1, Ordering::Relaxed) % 10_000
    )
}

/// Every row of a plan query, columns by lower-case name, NULLs left out.
fn plan_rows(
    c: &Connection,
    sql: &str,
    params: &[&dyn oracledb::ToDbValue],
) -> Result<Vec<plan::PlanRow>> {
    let cursor = c.query(sql, params).map_err(err)?;
    let names: Vec<String> = cursor
        .columns()
        .iter()
        .map(|m| m.name().to_ascii_lowercase())
        .collect();
    let mut out = Vec::new();
    for row in cursor {
        let row = row.map_err(err)?;
        let mut r = Vec::new();
        for (i, n) in names.iter().enumerate() {
            if let Some(v) = row.get::<Option<String>>(i).map_err(err)? {
                r.push((n.clone(), v));
            }
        }
        out.push(r);
    }
    Ok(out)
}

/// DBMS_XPLAN's text, or empty when it can't be had.
fn xplan(c: &Connection, sql: &str, params: &[&dyn oracledb::ToDbValue]) -> String {
    match c.query(sql, params).and_then(|cur| {
        cur.map(|r| {
            r.and_then(|r| r.get::<Option<String>>(0))
                .map(Option::unwrap_or_default)
        })
        .collect::<std::result::Result<Vec<_>, _>>()
    }) {
        Ok(lines) => lines.join("\n"),
        Err(e) => {
            tracing::debug!("oracle: DBMS_XPLAN unavailable: {e}");
            String::new()
        }
    }
}

/// What `EXPLAIN PLAN` of a statement under `id` sends before it.
pub(crate) fn plan_prefix(id: &str) -> String {
    format!("EXPLAIN PLAN SET STATEMENT_ID = '{id}' FOR ")
}

/// `EXPLAIN PLAN` of `stmt` into PLAN_TABLE under `id`: parsed and
/// planned, never run. A statement with bind-like names (`:x`) goes
/// through an anonymous block ([`execute_immediate`]).
fn explain_into_plan_table(
    c: &Connection,
    id: &str,
    stmt: &str,
) -> std::result::Result<(), oracledb::Error> {
    let sql = format!("{}{stmt}", plan_prefix(id));
    if script::has_bind_like(stmt) {
        c.execute(&execute_immediate(&sql), &[]).map(|_| ())
    } else {
        c.execute(&sql, &[]).map(|_| ())
    }
}

/// PLAN_TABLE's rows of `id` removed (a failure is only logged), committed
/// in autocommit mode.
fn forget_plan(c: &Connection, id: &str, autocommit: bool) -> Result<()> {
    if let Err(e) = c.execute("DELETE FROM plan_table WHERE statement_id = :1", &[&id]) {
        tracing::debug!("oracle: could not clean PLAN_TABLE: {e}");
    }
    if autocommit {
        c.commit().map_err(err)?;
    }
    Ok(())
}

/// Oracle's parser errors ("Verificar sintaxis"): missing or invalid
/// keywords, expressions, parentheses, quotes, identifiers and the like.
pub(crate) const SYNTAX_CODES: &[usize] = &[
    900, 905, 906, 907, 908, 909, 911, 917, 920, 921, 923, 924, 925, 926, 927, 928, 933, 936, 969,
    971, 1740, 1756,
];

/// A syntax error: an `ORA-` code of [`SYNTAX_CODES`].
pub(crate) fn is_syntax(e: &ScriptError) -> bool {
    e.code
        .as_deref()
        .and_then(|c| c.strip_prefix("ORA-"))
        .and_then(|n| n.parse::<usize>().ok())
        .is_some_and(|n| SYNTAX_CODES.contains(&n))
}

/// A failed `EXPLAIN PLAN` as a statement error: Oracle's code and, unless
/// the anonymous block sent it, its parse offset in the sent text. A lost
/// session or a client error fails the whole check.
fn explain_error(e: &oracledb::Error, wrapped: bool) -> Error {
    match e.kind() {
        oracledb::ErrorKind::DbError(d)
            if !matches!(d.code(), 28 | 1012 | 1089 | 1092 | 3113 | 3114 | 3135) =>
        {
            let mut se =
                ScriptError::new(d.message().trim_end()).with_code(format!("ORA-{:05}", d.code()));
            if !wrapped && d.offset() > 0 {
                se = se.at_offset(d.offset());
            }
            Error::Statement(Box::new(se))
        }
        _ => Error::Connect(e.to_string()),
    }
}

fn estimated_plan(c: &Connection, stmt: &str, autocommit: bool) -> Result<dbine_driver::Plan> {
    let id = statement_id();
    explain_into_plan_table(c, &id, stmt).map_err(err)?;
    let result = plan_rows(
        c,
        &format!(
            "SELECT {} FROM plan_table WHERE statement_id = :1 ORDER BY id",
            plan::select_list(&[])
        ),
        &[&id],
    )
    .map(|rows| {
        let raw = xplan(
            c,
            "SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY('PLAN_TABLE', :1, 'TYPICAL'))",
            &[&id],
        );
        plan::tree(stmt, &rows, false, &raw)
    });
    forget_plan(c, &id, autocommit)?;
    result
}

/// The plan of the statement that just ran, with its row-source figures;
/// `None` when the cursor is already gone from the shared pool.
fn cursor_plan(c: &Connection, stmt: &str) -> Result<Option<dbine_driver::Plan>> {
    let row = c
        .query_row(
            "SELECT prev_sql_id, TO_CHAR(prev_child_number) FROM v$session WHERE sid = SYS_CONTEXT('USERENV', 'SID')",
            &[],
        )
        .map_err(err)?;
    let (Some(sql_id), Some(child)) = (
        row.get::<Option<String>>(0).map_err(err)?,
        row.get::<Option<String>>(1).map_err(err)?,
    ) else {
        return Ok(None);
    };
    let rows = plan_rows(
        c,
        &format!(
            "SELECT {} FROM v$sql_plan_statistics_all WHERE sql_id = :1 AND child_number = TO_NUMBER(:2) ORDER BY id",
            plan::select_list(plan::STAT_COLUMNS)
        ),
        &[&sql_id, &child],
    )?;
    if rows.is_empty() {
        return Ok(None);
    }
    let raw = xplan(
        c,
        "SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY_CURSOR(:1, TO_NUMBER(:2), 'ALLSTATS LAST'))",
        &[&sql_id, &child],
    );
    let mut p = plan::tree(stmt, &rows, plan::has_stats(&rows), &raw);
    p.root.props.insert(0, ("sql_id".into(), sql_id));
    Ok(Some(p))
}

/// A PL/SQL block that runs `sql` with EXECUTE IMMEDIATE, the text built
/// from quoted chunks (a CLOB, so there's no 32 KB limit).
fn execute_immediate(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut block = String::from("DECLARE s CLOB;\nBEGIN\n  s := '';\n");
    for chunk in chars.chunks(4000) {
        let text: String = chunk.iter().collect();
        block.push_str(&format!("  s := s || '{}';\n", text.replace('\'', "''")));
    }
    // Created with compilation errors (ORA-24344) is raised here: the
    // object exists, as with the statement run directly.
    block.push_str("  EXECUTE IMMEDIATE s;\nEXCEPTION WHEN OTHERS THEN\n  IF SQLCODE != -24344 THEN RAISE; END IF;\nEND;");
    block
}

/// Move pending DBMS_OUTPUT lines to `out.messages`. Best effort: a user
/// without EXECUTE on DBMS_OUTPUT just gets no messages.
fn drain_output(c: &Connection, out: &mut QueryOutcome) {
    for _ in 0..100 {
        let lines = c
            .execute(GET_OUTPUT, &[&oracledb::DB_TYPE_CURSOR])
            .and_then(|mut r| {
                let cursor: Cursor = r.out_bind_data().take(0)?;
                let mut lines = Vec::new();
                for row in cursor {
                    lines.push(row?.get::<Option<String>>(0)?.unwrap_or_default());
                }
                Ok(lines)
            });
        match lines {
            Ok(lines) => {
                let n = lines.len();
                for line in lines {
                    out.info(line);
                }
                if n < 10000 {
                    return;
                }
            }
            Err(e) => {
                tracing::debug!("oracle: DBMS_OUTPUT.GET_LINES failed: {e}");
                return;
            }
        }
    }
}

// ----------------------------------------------------------------- values

/// A cell as JSON, by the column's Oracle type.
fn cell(row: &Row, i: usize, ty: &oracledb::DbType) -> Value {
    cell_in(row, i, ty, None)
}

/// [`cell`], knowing the database's time zone (offset in minutes), in
/// which WITH LOCAL TIME ZONE values come: shown with it (without it, with
/// no offset).
fn cell_in(row: &Row, i: usize, ty: &oracledb::DbType, dbtz: Option<i32>) -> Value {
    fn val<T>(
        r: std::result::Result<Option<T>, oracledb::Error>,
        f: impl FnOnce(T) -> Value,
    ) -> Value {
        match r {
            Ok(Some(v)) => f(v),
            Ok(None) => Value::Null,
            Err(e) => format!("<{e}>").into(),
        }
    }
    match ty.name() {
        "DB_TYPE_NUMBER" | "DB_TYPE_BINARY_INTEGER" => {
            val(row.get::<Option<OracleNumber>>(i), |n| {
                number(&n.to_string())
            })
        }
        "DB_TYPE_BINARY_FLOAT" => val(row.get::<Option<f32>>(i), |v| json_f64(v as f64)),
        "DB_TYPE_BINARY_DOUBLE" => val(row.get::<Option<f64>>(i), json_f64),
        "DB_TYPE_BOOLEAN" => val(row.get::<Option<bool>>(i), Value::Bool),
        "DB_TYPE_DATE" => val(row.get::<Option<OracleTimestamp>>(i), |t| {
            timestamp(&t, false, false).into()
        }),
        "DB_TYPE_TIMESTAMP" => val(row.get::<Option<OracleTimestamp>>(i), |t| {
            timestamp(&t, true, false).into()
        }),
        "DB_TYPE_TIMESTAMP_LTZ" => val(row.get::<Option<OracleTimestamp>>(i), |t| {
            let s = timestamp(&t, true, false);
            dbtz.map_or(s.clone(), |off| format!("{s} {}", offset_text(off)))
                .into()
        }),
        "DB_TYPE_TIMESTAMP_TZ" => val(row.get::<Option<OracleTimestamp>>(i), |t| {
            timestamp(&t, true, true).into()
        }),
        "DB_TYPE_RAW" | "DB_TYPE_LONG_RAW" | "DB_TYPE_BLOB" => {
            val(row.get::<Option<Vec<u8>>>(i), |b| json_bytes(&b))
        }
        "DB_TYPE_INTERVAL_DS" => val(row.get::<Option<oracledb::OracleIntervalDS>>(i), |v| {
            v.to_string().into()
        }),
        "DB_TYPE_INTERVAL_YM" => val(row.get::<Option<oracledb::OracleIntervalYM>>(i), |v| {
            v.to_string().into()
        }),
        "DB_TYPE_JSON" => val(row.get::<Option<oracledb::JsonValue>>(i), |j| {
            json_text(&j).into()
        }),
        "DB_TYPE_VECTOR" => val(row.get::<Option<oracledb::Vector>>(i), |v| {
            vector(&v).into()
        }),
        "DB_TYPE_CURSOR" => "<cursor>".into(),
        // VARCHAR2, CHAR, NCHAR, NVARCHAR2, LONG, CLOB, NCLOB, ROWID…
        _ => val(row.get::<Option<String>>(i), |s| cap(s).into()),
    }
}

/// NUMBER: a JSON number when it's an integer that fits i64, else the exact
/// decimal as a string.
fn number(s: &str) -> Value {
    match s.parse::<i64>() {
        Ok(i) => json_i64(i),
        Err(_) => s.into(),
    }
}

/// `2024-01-31 13:45:00[.123][ +02:00]` (BC years with a `-`). `tz`: a
/// WITH TIME ZONE value, which the client gives as its UTC clock and its
/// offset: shown as its own local clock with that offset.
fn timestamp(t: &OracleTimestamp, fraction: bool, tz: bool) -> String {
    let off = if tz {
        t.tz_hour_offset() as i32 * 60 + t.tz_minute_offset() as i32
    } else {
        0
    };
    let ((y, mo, d), h, mi) = shift(
        (t.year() as i32, t.month() as u32, t.day() as u32),
        t.hour() as u32,
        t.minute() as u32,
        off,
    );
    let mut s = format!(
        "{}{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        if y < 0 { "-" } else { "" },
        y.unsigned_abs(),
        mo,
        d,
        h,
        mi,
        t.second()
    );
    if fraction && t.nanoseconds() != 0 {
        let f = format!("{:09}", t.nanoseconds());
        s.push('.');
        s.push_str(f.trim_end_matches('0'));
    }
    if tz {
        s.push(' ');
        s.push_str(&offset_text(off));
    }
    s
}

/// `±HH:MM` of an offset in minutes.
fn offset_text(off: i32) -> String {
    format!(
        "{}{:02}:{:02}",
        if off < 0 { '-' } else { '+' },
        off.abs() / 60,
        off.abs() % 60
    )
}

/// The database's time zone as an offset in minutes (`DBTIMEZONE`); `None`
/// when it's a region other than UTC (its offset changes with the date).
fn db_time_zone(c: &Connection) -> Option<i32> {
    let tz: String = c
        .query_row("SELECT DBTIMEZONE FROM dual", &[])
        .and_then(|r| r.get(0))
        .ok()?;
    parse_offset(&tz)
}

fn parse_offset(tz: &str) -> Option<i32> {
    let tz = tz.trim();
    if ["UTC", "GMT", "Z", "ETC/UTC", "ETC/GMT"]
        .iter()
        .any(|z| tz.eq_ignore_ascii_case(z))
    {
        return Some(0);
    }
    let sign = match tz.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (h, m) = tz[1..].split_once(':')?;
    Some(sign * (h.parse::<i32>().ok()? * 60 + m.parse::<i32>().ok()?))
}

/// A date and time moved by `minutes` (less than a day either way), on
/// Oracle's calendar: Julian until 1582-10-04, Gregorian from 1582-10-15,
/// no year 0 (-1 is 1 BC, and BC leap years are the multiples of 4).
fn shift(date: (i32, u32, u32), h: u32, mi: u32, minutes: i32) -> ((i32, u32, u32), u32, u32) {
    fn month_days(y: i32, m: u32) -> u32 {
        let leap = if y > 1582 {
            y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
        } else {
            y % 4 == 0
        };
        match m {
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 31,
        }
    }
    let total = (h * 60 + mi) as i32 + minutes;
    let mut date = date;
    let days = total.div_euclid(1440);
    for _ in 0..days.max(0) {
        let (y, m, d) = date;
        date = match (y, m, d) {
            (1582, 10, 4) => (1582, 10, 15),
            _ if d < month_days(y, m) => (y, m, d + 1),
            _ if m < 12 => (y, m + 1, 1),
            _ => (if y == -1 { 1 } else { y + 1 }, 1, 1),
        };
    }
    for _ in days.min(0)..0 {
        let (y, m, d) = date;
        date = match (y, m, d) {
            (1582, 10, 15) => (1582, 10, 4),
            _ if d > 1 => (y, m, d - 1),
            _ if m > 1 => (y, m - 1, month_days(y, m - 1)),
            _ => (if y == 1 { -1 } else { y - 1 }, 12, 31),
        };
    }
    let rem = total.rem_euclid(1440);
    (date, (rem / 60) as u32, (rem % 60) as u32)
}

/// Whole for a sink's run ([`dbine_driver::values_whole`]).
fn cap(mut s: String) -> String {
    if dbine_driver::values_whole() {
        return s;
    }
    if let Some((i, _)) = s.char_indices().nth(TEXT_CAP) {
        s.truncate(i);
        s.push('…');
    }
    s
}

/// A JSON value as text with its numbers exact (through `serde_json`
/// they'd be rounded to `f64`).
fn json_text(j: &oracledb::JsonValue) -> String {
    fn write(j: &oracledb::JsonValue, out: &mut String) {
        use oracledb::JsonValue as J;
        match j {
            J::Number(n) => out.push_str(&n.to_string()),
            J::JsonArray(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(v, out);
                }
                out.push(']');
            }
            J::JsonObject(o) => {
                out.push('{');
                for (i, (k, v)) in o.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    write(v, out);
                }
                out.push('}');
            }
            other => out.push_str(&json_value(other).to_string()),
        }
    }
    let mut out = String::new();
    write(j, &mut out);
    out
}

fn json_value(j: &oracledb::JsonValue) -> Value {
    use oracledb::JsonValue as J;
    match j {
        J::Null => Value::Null,
        J::Boolean(b) => Value::Bool(*b),
        J::BinaryDouble(v) => json_f64(*v),
        J::BinaryFloat(v) => json_f64(*v as f64),
        J::Number(n) => {
            let s = n.to_string();
            serde_json::from_str::<serde_json::Number>(&s)
                .map(Value::Number)
                .unwrap_or(Value::String(s))
        }
        J::String(s) => Value::String(s.clone()),
        J::Timestamp(t) => timestamp(t, true, false).into(),
        J::IntervalDS(v) => v.to_string().into(),
        J::IntervalYM(v) => v.to_string().into(),
        J::Raw(b) | J::JsonId(b) => json_bytes(b.as_slice()),
        J::Vector(v) => vector(v).into(),
        J::JsonArray(a) => Value::Array(a.iter().map(json_value).collect()),
        J::JsonObject(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), json_value(v))).collect())
        }
    }
}

/// A vector's cell text (see [`vector::text`]).
fn vector(v: &oracledb::Vector) -> String {
    vector::text(v)
}

/// `INSERT … VALUES (…)` per row, each value written by `lit` (its
/// column's position and the value).
fn insert_rows(
    target: &ObjectRef,
    columns: &[String],
    rows: &[Vec<Value>],
    lit: &dyn Fn(usize, &Value) -> String,
) -> String {
    let name = dbine_driver::sql::qualified_name(Quote::Double, target.schema(), &target.name);
    let cols: Vec<String> = columns
        .iter()
        .map(|c| dbine_driver::sql::quote_ident(Quote::Double, c))
        .collect();
    let head = format!("INSERT INTO {name} ({}) VALUES", cols.join(", "));
    rows.iter()
        .map(|r| {
            let values: Vec<String> = r.iter().enumerate().map(|(i, v)| lit(i, v)).collect();
            format!("{head} ({});", values.join(", "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `UPDATE … SET … WHERE <key>` per changed row: the new values written by
/// `lit` (the column and the value), the key's with the plain literals (a
/// vector is never a key).
fn update_rows(
    target: &ObjectRef,
    changes: &[dbine_driver::RowChange],
    lit: &dyn Fn(&str, &Value) -> String,
) -> String {
    let q = |c: &str| dbine_driver::sql::quote_ident(Quote::Double, c);
    let name = dbine_driver::sql::qualified_name(Quote::Double, target.schema(), &target.name);
    changes
        .iter()
        .filter(|c| !c.set.is_empty())
        .map(|c| {
            let set: Vec<String> = c
                .set
                .iter()
                .map(|(k, v)| format!("{} = {}", q(k), lit(k, v)))
                .collect();
            let wh: Vec<String> = c
                .key
                .iter()
                .map(|(k, v)| match v {
                    Value::Null => format!("{} IS NULL", q(k)),
                    v => format!("{} = {}", q(k), literal(v)),
                })
                .collect();
            if wh.is_empty() {
                format!("UPDATE {name} SET {};", set.join(", "))
            } else {
                format!(
                    "UPDATE {name} SET {} WHERE {};",
                    set.join(", "),
                    wh.join(" AND ")
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A value for a column whose type the caller knows (a result's or a
/// describe's): a vector column's in its format
/// ([`vector::typed_literal`]), or as the plain literal when it isn't a
/// vector; any other column's as the plain literal, an array or object as
/// its own JSON text (not rewritten as a vector's), and that text or a
/// long-text column's string chained through `TO_CLOB` past the 4000
/// bytes of a literal ([`vector::text_literal`]). A column without a type
/// is looked up as the untyped scripts do ([`column_literal`]).
fn typed_literal(target: &ObjectRef, c: &ResultColumn, v: &Value) -> String {
    match vector::shape_of(c) {
        Some(shape) => vector::typed_literal(&shape, v).unwrap_or_else(|| literal(v)),
        None if !c.type_name.trim().is_empty() => match v {
            Value::Array(_) | Value::Object(_) => vector::text_literal(&v.to_string()),
            Value::String(s) if is_long_text(&c.type_name) => vector::text_literal(s),
            _ => conversion_literal(&c.type_name, v)
                .unwrap_or_else(|| dbine_driver::ddl::sql_literal(&ddl::FLAVOR, v)),
        },
        None => column_literal(target, &c.name, v),
    }
}

/// The column named `name` among `types` (the same spelling first, then
/// any case).
fn column_type<'a>(types: &'a [ResultColumn], name: &str) -> Option<&'a ResultColumn> {
    types
        .iter()
        .find(|c| c.name == name)
        .or_else(|| types.iter().find(|c| c.name.eq_ignore_ascii_case(name)))
}

/// A key value of `column` for the value viewer's read where it isn't
/// bound: through its type's conversion when it has one (a RAW key's
/// bytes, a DATE's format: [`conversion_literal`]), else as the update
/// script's `WHERE` writes it.
fn key_literal(types: &[ResultColumn], column: &str, v: &Value) -> String {
    column_type(types, column)
        .and_then(|c| conversion_literal(&c.type_name, v))
        .unwrap_or_else(|| literal(v))
}

/// A key part whose type takes no implicit conversion from the text the
/// grid has (RAW, dates, intervals): bound as text it wouldn't match, so
/// the cell is read with [`key_literal`].
fn key_needs_conversion(types: &[ResultColumn], key: &[(String, Value)]) -> bool {
    key.iter().any(|(c, v)| {
        column_type(types, c).is_some_and(|t| conversion_literal(&t.type_name, v).is_some())
    })
}

/// A value of a column whose type takes no implicit conversion from the
/// text the results give (issue #240): bytes (`0x…`) through `HEXTORAW`,
/// dates and timestamps through `TO_DATE` / `TO_TIMESTAMP[_TZ]` with their
/// format (not the session's NLS one), intervals (ISO 8601, as the client
/// writes them) through `TO_DSINTERVAL` / `TO_YMINTERVAL`, an
/// SDO_GEOMETRY's (E)WKT through its constructor and XML through
/// `XMLTYPE`. `None` for any other column or value.
fn conversion_literal(type_name: &str, v: &Value) -> Option<String> {
    let ty = type_name.trim().to_ascii_uppercase();
    let ty = ty.rsplit('.').next().unwrap_or(&ty);
    let s = v.as_str()?;
    let quoted = |t: &str| format!("'{}'", t.replace('\'', "''"));
    let base = ty.split('(').next().unwrap_or("").trim();
    if matches!(base, "RAW" | "LONG RAW" | "BLOB") {
        let hex = dbine_driver::json_bytes_hex(v)?;
        return Some(if base == "BLOB" {
            format!("TO_BLOB(HEXTORAW('{hex}'))")
        } else {
            format!("HEXTORAW('{hex}')")
        });
    }
    if base == "DATE" {
        return Some(format!("TO_DATE({}, 'SYYYY-MM-DD HH24:MI:SS')", quoted(s)));
    }
    if base.starts_with("TIMESTAMP") {
        let frac = if s.contains('.') { ".FF" } else { "" };
        return Some(if ty.contains("TIME ZONE") && s.matches(' ').count() >= 2 {
            format!(
                "TO_TIMESTAMP_TZ({}, 'SYYYY-MM-DD HH24:MI:SS{frac} TZH:TZM')",
                quoted(s)
            )
        } else {
            format!(
                "TO_TIMESTAMP({}, 'SYYYY-MM-DD HH24:MI:SS{frac}')",
                quoted(s)
            )
        });
    }
    if base.starts_with("INTERVAL") && s.starts_with('P') {
        let iso = iso_interval(s);
        return Some(if ty.contains("MONTH") {
            format!("TO_YMINTERVAL({})", quoted(&iso))
        } else {
            format!("TO_DSINTERVAL({})", quoted(&iso))
        });
    }
    if base == "SDO_GEOMETRY" {
        let (srid, wkt) = match s.strip_prefix("SRID=").and_then(|r| r.split_once(';')) {
            Some((n, wkt)) if n.parse::<i64>().is_ok() => (n.to_string(), wkt),
            _ => ("NULL".to_string(), s),
        };
        return Some(format!(
            "SDO_GEOMETRY({}, {srid})",
            vector::text_literal(wkt)
        ));
    }
    if base == "XMLTYPE" {
        return Some(format!("XMLTYPE({})", vector::text_literal(s)));
    }
    None
}

/// Hex digits in one `HEXTORAW('…')` of a SQL statement (a literal holds
/// 4000 bytes).
const SQL_HEX_MAX: usize = 4000;

/// A BLOB column: a describe's `BLOB`, or a result's `LONG RAW`, which is
/// how the thin client types a BLOB it fetches as bytes (its define turns
/// it into one; `vendor/oracledb/src/metadata.rs`, `define_metadata`).
/// A real LONG RAW column (deprecated since 8i) takes a value up to a
/// literal's 2,000 bytes the same way; past that, the PL/SQL block's BLOB
/// is refused by the server (ORA-00932) and nothing is written.
fn is_blob(type_name: &str) -> bool {
    let t = type_name.trim().to_ascii_uppercase();
    t == "BLOB" || t.ends_with(".BLOB") || t == "LONG RAW"
}

/// One row whose BLOBs at `long` are bigger than a SQL literal holds, as a
/// PL/SQL block that builds each one in a temporary LOB (16,000 bytes per
/// PL/SQL literal) and inserts the row with them (issue #240).
fn blob_block(
    target: &ObjectRef,
    columns: &[String],
    row: &[Value],
    long: &[usize],
    lit: &dyn Fn(usize, &Value) -> String,
) -> String {
    let blobs: Vec<(usize, &str)> = long
        .iter()
        .map(|&i| (i, dbine_driver::json_bytes_hex(&row[i]).unwrap_or_default()))
        .collect();
    let insert = insert_rows(target, columns, &[row.to_vec()], &|i, v| {
        if long.contains(&i) {
            format!("b{i}")
        } else {
            lit(i, v)
        }
    });
    lob_block(&blobs, &insert)
}

/// A PL/SQL block that builds each BLOB of `blobs` (its number and hex
/// digits) in a temporary LOB `b<number>`, 16,000 bytes per PL/SQL
/// literal, runs `dml` (which names them), and frees them.
fn lob_block(blobs: &[(usize, &str)], dml: &str) -> String {
    let mut s = String::from("DECLARE\n");
    for (i, _) in blobs {
        s.push_str(&format!("  b{i} BLOB;\n"));
    }
    s.push_str("BEGIN\n");
    for (i, hex) in blobs {
        s.push_str(&format!("  DBMS_LOB.CREATETEMPORARY(b{i}, TRUE);\n"));
        for chunk in hex.as_bytes().chunks(32_000) {
            let chunk = std::str::from_utf8(chunk).unwrap_or_default();
            s.push_str(&format!(
                "  DBMS_LOB.WRITEAPPEND(b{i}, {}, HEXTORAW('{chunk}'));\n",
                chunk.len() / 2
            ));
        }
    }
    s.push_str(&format!("  {dml}\n"));
    for (i, _) in blobs {
        s.push_str(&format!("  DBMS_LOB.FREETEMPORARY(b{i});\n"));
    }
    s.push_str("END;\n/");
    s
}

/// The client writes a negative interval with each part negative
/// (`P-1DT-2H-3M-4.5S`); Oracle reads the sign before the `P`.
fn iso_interval(s: &str) -> String {
    if s.contains('-') {
        format!("-{}", s.replace('-', ""))
    } else {
        s.to_string()
    }
}

/// Whether a column of this type takes text longer than a literal, so a
/// long string goes as a `TO_CLOB` chain (verified on 23.26 for every
/// one): a describe's `CLOB`, `NCLOB`, `JSON` or `LONG`, and a result's,
/// where the client fetches a CLOB as `LONG` and an NCLOB as `LONG
/// NVARCHAR`.
fn is_long_text(type_name: &str) -> bool {
    let base = type_name.split('(').next().unwrap_or("").trim();
    ["CLOB", "NCLOB", "JSON", "LONG", "LONG NVARCHAR"]
        .iter()
        .any(|t| base.eq_ignore_ascii_case(t))
}

/// A value of `column` of `target` as an Oracle literal: [`literal`],
/// except a vector that may be a BINARY one, whose literal asks the
/// dictionary for the column's format ([`vector::column_literal`]).
fn column_literal(target: &ObjectRef, column: &str, v: &Value) -> String {
    match v {
        Value::Array(_) => vector::column_literal(target.schema(), &target.name, column, v)
            .unwrap_or_else(|| literal(v)),
        _ => literal(v),
    }
}

/// A value as an Oracle literal: a vector as its text (the server converts
/// it to the column's type), the rest as the generic SQL literals.
fn literal(v: &Value) -> String {
    match v {
        Value::Array(_) => {
            vector::literal(v).unwrap_or_else(|| dbine_driver::ddl::sql_literal(&ddl::FLAVOR, v))
        }
        _ => dbine_driver::ddl::sql_literal(&ddl::FLAVOR, v),
    }
}

/// `VARCHAR2(20 CHAR)` for a column with character length semantics
/// (ALL_TAB_COLUMNS.CHAR_USED = 'C'): without it the length would be read
/// back, and recreated, as bytes (the default), a narrower column.
/// NCHAR / NVARCHAR2 are always in characters and take no qualifier.
fn char_semantics(formatted: String, ty: &str, char_used: Option<&str>) -> String {
    match (ty, char_used) {
        ("VARCHAR2" | "CHAR" | "VARCHAR", Some("C")) if formatted.ends_with(')') => {
            format!("{} CHAR)", &formatted[..formatted.len() - 1])
        }
        _ => formatted,
    }
}

/// `VARCHAR2(20)`, `NUMBER(10,2)`, `NUMBER`, `TIMESTAMP(6)`… from
/// ALL_TAB_COLUMNS (character lengths in characters; `CHAR` semantics are
/// added by [`char_semantics`]).
fn format_type(
    ty: &str,
    char_len: Option<i64>,
    data_len: Option<i64>,
    precision: Option<i64>,
    scale: Option<i64>,
) -> String {
    match ty {
        "RAW" => match data_len {
            Some(n) if n > 0 => format!("RAW({n})"),
            _ => ty.to_string(),
        },
        "VARCHAR2" | "NVARCHAR2" | "CHAR" | "NCHAR" | "VARCHAR" => match char_len {
            Some(n) if n > 0 => format!("{ty}({n})"),
            _ => ty.to_string(),
        },
        "NUMBER" => match (precision, scale) {
            (None, Some(0)) => "INTEGER".to_string(),
            (None, _) => "NUMBER".to_string(),
            (Some(p), Some(0) | None) => format!("NUMBER({p})"),
            (Some(p), Some(s)) => format!("NUMBER({p},{s})"),
        },
        "FLOAT" => match precision {
            Some(p) => format!("FLOAT({p})"),
            None => ty.to_string(),
        },
        _ => ty.to_string(),
    }
}

#[cfg(test)]
mod tests {

    /// A fetch brings about 1 MiB by the declared widths: 1,000 narrow rows,
    /// never fewer than the client's own 100 however wide the row.
    #[test]
    fn fetch_size_follows_the_row_width() {
        assert_eq!(super::fetch_rows_for(0), 1_000);
        assert_eq!(super::fetch_rows_for(300), 1_000);
        assert_eq!(super::fetch_rows_for(2_000), 524);
        assert_eq!(super::fetch_rows_for(4_000 * 4), 100);
        assert_eq!(super::fetch_rows_for(3 * 32 * 1024), 100);
    }

    #[test]
    fn a_value_used_twice_is_bound_twice() {
        use dbine_driver::params::BoundPart;
        let b = BoundStatement {
            parts: vec![
                BoundPart::Text("SELECT 1 FROM dual WHERE a LIKE ".into()),
                BoundPart::Param(0),
                BoundPart::Text(" OR b LIKE ".into()),
                BoundPart::Param(0),
                BoundPart::Text(" OR c = ".into()),
                BoundPart::Param(1),
            ],
            values: vec![
                ParamValue::Text("%x%".into()),
                ParamValue::Number("42".into()),
            ],
        };
        assert_eq!(
            numbered_each(&b),
            (
                "SELECT 1 FROM dual WHERE a LIKE :1 OR b LIKE :2 OR c = :3".to_string(),
                vec![
                    ParamValue::Text("%x%".into()),
                    ParamValue::Text("%x%".into()),
                    ParamValue::Number("42".into())
                ]
            )
        );
    }
    /// Both flavors gather the plan's tables with DBMS_STATS.
    #[test]
    fn statistics_refresh_on_both_flavors() {
        for d in super::drivers() {
            assert!(d.supports_refresh_statistics(), "{}", d.info().id);
            let s = d
                .refresh_statistics_script(&["VENTAS.CLIENTES".to_string()])
                .unwrap();
            assert!(s.statements[0].contains("IN (('VENTAS', 'CLIENTES'))"));
            assert!(s.statements[0].ends_with("END;\n/"));
        }
    }

    /// Issue #240: a sink's run takes long text whole, and a BLOB past a
    /// SQL literal goes in through PL/SQL.
    #[test]
    fn long_values_are_whole_for_a_sink() {
        let long = "é".repeat(TEXT_CAP + 5);
        assert!(cap(long.clone()).ends_with('…'));
        {
            let _whole = dbine_driver::WholeValues::set(true);
            assert_eq!(cap(long.clone()), long);
        }
        let blob = Value::from(format!("0x{}", "AB".repeat(20_000)));
        let target = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "T".into(),
        };
        let cols = [
            ResultColumn::new("ID", "NUMBER"),
            ResultColumn::new("B", "BLOB"),
        ];
        let s = drivers()[0]
            .insert_script_typed(&target, &cols, &[vec![Value::from(1), blob]])
            .unwrap();
        assert!(
            s.starts_with("DECLARE\n  b1 BLOB;\nBEGIN\n"),
            "{}",
            &s[..200]
        );
        assert_eq!(
            s.matches("DBMS_LOB.WRITEAPPEND(b1, 16000, HEXTORAW('")
                .count(),
            1
        );
        assert_eq!(
            s.matches("DBMS_LOB.WRITEAPPEND(b1, 4000, HEXTORAW('")
                .count(),
            1
        );
        assert!(s.contains("INSERT INTO \"T\" (\"ID\", \"B\") VALUES (1, b1);"));
        assert!(s.ends_with("END;\n/"));
    }

    #[test]
    fn cell_sql_is_quoted_and_escaped() {
        use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
        let r = hostile_request();
        let (st, pairs) =
            cell_statement(Quote::Double, &table_sql(Quote::Double, &r.table), &r).unwrap();
        assert_eq!(
            st.render(|i| key_literal(&r.types, &pairs[i].0, &pairs[i].1)),
            r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
        );
        // A RAW key by its bytes, a DATE by its format; text stays text.
        let types = [
            ResultColumn::new("ID", "RAW(16)"),
            ResultColumn::new("D", "DATE"),
            ResultColumn::new("C", "VARCHAR2(10)"),
        ];
        assert_eq!(
            key_literal(&types, "id", &Value::from("0x0A0B")),
            "HEXTORAW('0A0B')"
        );
        assert_eq!(
            key_literal(&types, "D", &Value::from("2024-01-02 03:04:05")),
            "TO_DATE('2024-01-02 03:04:05', 'SYYYY-MM-DD HH24:MI:SS')"
        );
        assert_eq!(key_literal(&types, "C", &Value::from("0x0A0B")), "'0x0A0B'");
        assert!(key_needs_conversion(
            &types,
            &[("ID".into(), Value::from("0x0A0B"))]
        ));
        assert!(!key_needs_conversion(
            &types,
            &[("C".into(), Value::from("x"))]
        ));
        assert!(!key_needs_conversion(
            &[],
            &[("ID".into(), Value::from("0x0A0B"))]
        ));
    }

    /// Review of #310: a result types a BLOB as the client fetches it,
    /// `LONG RAW` (a CLOB as `LONG`), and the scripts only knew a describe's
    /// `BLOB`: a file past a literal's 2,000 bytes went as one
    /// `HEXTORAW('…')` (ORA-01704). It goes through the PL/SQL block.
    #[test]
    fn a_results_long_raw_is_a_blob() {
        let d = &drivers()[0];
        let target = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "T".into(),
        };
        let cols = [
            ResultColumn::new("ID", "NUMBER"),
            ResultColumn::new("B", "LONG RAW"),
        ];
        let big = format!("0x{}", "AB".repeat(40_000));
        let up = d
            .update_script_typed(
                &target,
                &[dbine_driver::RowChange {
                    key: vec![("ID".into(), Value::from(1))],
                    set: vec![("B".into(), Value::from(big.clone()))],
                    ..Default::default()
                }],
                &cols,
            )
            .unwrap();
        assert!(
            up.starts_with("DECLARE\n  b0 BLOB;\nBEGIN\n"),
            "{}",
            &up[..200]
        );
        assert!(up.contains("UPDATE \"T\" SET \"B\" = b0 WHERE \"ID\" = 1;"));
        assert_eq!(
            up.matches("DBMS_LOB.WRITEAPPEND(b0, 16000, HEXTORAW('")
                .count(),
            2
        );
        assert_eq!(
            up.matches("DBMS_LOB.WRITEAPPEND(b0, 8000, HEXTORAW('")
                .count(),
            1
        );
        let ins = d
            .insert_script_typed(&target, &cols, &[vec![Value::from(1), Value::from(big)]])
            .unwrap();
        assert!(
            ins.starts_with("DECLARE\n  b1 BLOB;\nBEGIN\n"),
            "{}",
            &ins[..200]
        );
        // A small one stays a literal.
        let ins = d
            .insert_script_typed(
                &target,
                &cols,
                &[vec![Value::from(1), Value::from("0x00FF")]],
            )
            .unwrap();
        assert!(ins.contains("(1, HEXTORAW('00FF'))"), "{ins}");
    }

    #[test]
    fn whole_hex_writes_a_binary_column() {
        let d = &drivers()[0];
        assert!(d.supports_cell_value() && d.writes_binary_hex());
        let target = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "T".into(),
        };
        let cols = [
            ResultColumn::new("ID", "NUMBER"),
            ResultColumn::new("B", "BLOB"),
            ResultColumn::new("R", "RAW(16)"),
        ];
        let change = |b: &str| dbine_driver::RowChange {
            key: vec![("ID".into(), Value::from(1))],
            set: vec![
                ("B".into(), Value::from(b)),
                ("R".into(), Value::from("0x00FF")),
            ],
            ..Default::default()
        };
        let up = d
            .update_script_typed(&target, &[change("0x00FF")], &cols)
            .unwrap();
        assert_eq!(
            up,
            "UPDATE \"T\" SET \"B\" = TO_BLOB(HEXTORAW('00FF')), \"R\" = HEXTORAW('00FF') WHERE \"ID\" = 1;"
        );
        let ins = d
            .insert_script_typed(
                &target,
                &cols,
                &[vec![
                    Value::from(1),
                    Value::from("0x00FF"),
                    Value::from("0x00FF"),
                ]],
            )
            .unwrap();
        assert!(
            ins.contains("TO_BLOB(HEXTORAW('00FF'))") && !ins.contains("'0x00FF'"),
            "{ins}"
        );
        // A file past what a literal holds goes through PL/SQL.
        let big = format!("0x{}", "AB".repeat(20_000));
        let up = d
            .update_script_typed(&target, &[change(&big)], &cols)
            .unwrap();
        assert!(
            up.starts_with("DECLARE\n  b0 BLOB;\nBEGIN\n"),
            "{}",
            &up[..80]
        );
        assert_eq!(
            up.matches("DBMS_LOB.WRITEAPPEND(b0, 16000, HEXTORAW('")
                .count(),
            1
        );
        assert_eq!(
            up.matches("DBMS_LOB.WRITEAPPEND(b0, 4000, HEXTORAW('")
                .count(),
            1
        );
        assert!(up.contains(
            "  UPDATE \"T\" SET \"B\" = b0, \"R\" = HEXTORAW('00FF') WHERE \"ID\" = 1;\n  DBMS_LOB.FREETEMPORARY(b0);\nEND;\n/"
        ), "{up}");
    }

    /// Issue #240: values whose type Oracle doesn't take from text went to
    /// a data script as quoted text.
    #[test]
    fn data_script_values_go_through_their_conversion() {
        let lit = |ty: &str, v: &str| conversion_literal(ty, &Value::from(v));
        assert_eq!(
            lit("RAW(16)", "0x00FF").as_deref(),
            Some("HEXTORAW('00FF')")
        );
        assert_eq!(
            lit("BLOB", "0xDEADBEEF").as_deref(),
            Some("TO_BLOB(HEXTORAW('DEADBEEF'))")
        );
        // A value cut at 1 KiB isn't bytes to write.
        assert_eq!(lit("BLOB", "0xDEAD…"), None);
        assert_eq!(
            lit("DATE", "2024-01-02 03:04:05").as_deref(),
            Some("TO_DATE('2024-01-02 03:04:05', 'SYYYY-MM-DD HH24:MI:SS')")
        );
        assert_eq!(
            lit("TIMESTAMP(6)", "2024-01-02 03:04:05.5").as_deref(),
            Some("TO_TIMESTAMP('2024-01-02 03:04:05.5', 'SYYYY-MM-DD HH24:MI:SS.FF')")
        );
        assert_eq!(
            lit("TIMESTAMP(6) WITH TIME ZONE", "2024-01-02 03:04:05 +05:30").as_deref(),
            Some("TO_TIMESTAMP_TZ('2024-01-02 03:04:05 +05:30', 'SYYYY-MM-DD HH24:MI:SS TZH:TZM')")
        );
        assert_eq!(
            lit("INTERVAL DAY(3) TO SECOND(6)", "P-1DT-2H-3M-4.5S").as_deref(),
            Some("TO_DSINTERVAL('-P1DT2H3M4.5S')")
        );
        assert_eq!(
            lit("INTERVAL YEAR(2) TO MONTH", "P1Y2M").as_deref(),
            Some("TO_YMINTERVAL('P1Y2M')")
        );
        assert_eq!(
            lit("MDSYS.SDO_GEOMETRY", "SRID=4326;POINT (1 2)").as_deref(),
            Some("SDO_GEOMETRY('POINT (1 2)', 4326)")
        );
        assert_eq!(
            lit("SDO_GEOMETRY", "POINT (1 2)").as_deref(),
            Some("SDO_GEOMETRY('POINT (1 2)', NULL)")
        );
        assert_eq!(lit("XMLTYPE", "<a/>").as_deref(), Some("XMLTYPE('<a/>')"));
        assert_eq!(lit("VARCHAR2(10)", "0x41"), None);
    }

    use super::*;

    #[test]
    fn oracle_syntax_codes() {
        assert!(
            is_syntax(&ScriptError::new("x").with_code("ORA-00936"))
                && is_syntax(&ScriptError::new("x").with_code("ORA-01756"))
        );
        assert!(
            !is_syntax(&ScriptError::new("x").with_code("ORA-00942"))
                && !is_syntax(&ScriptError::new("x").with_code("ORA-00904"))
        );
        assert_eq!(
            plan_prefix("DBINE_1_2"),
            "EXPLAIN PLAN SET STATEMENT_ID = 'DBINE_1_2' FOR "
        );
    }

    #[test]
    fn the_explorer_leaves_out_vector_index_internals() {
        let not = format!(
            "NOT REGEXP_LIKE(o.object_name, {})",
            vector::INTERNAL_TABLES
        );
        assert!(LIST_OBJECTS.contains(&not), "{LIST_OBJECTS}");
    }

    #[test]
    fn update_script_by_key() {
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("APP".into()),
            name: "CLIENTES".into(),
        };
        let c = dbine_driver::RowChange {
            key: vec![
                ("ID".into(), serde_json::json!(7)),
                ("REGION".into(), Value::Null),
            ],
            set: vec![
                ("NOMBRE".into(), serde_json::json!("O'Brien")),
                ("BAJA".into(), Value::Null),
            ],
            ..Default::default()
        };
        assert_eq!(
            drivers()[0].update_script(&t, &[c]).unwrap(),
            "UPDATE \"APP\".\"CLIENTES\" SET \"NOMBRE\" = \'O\'\'Brien\', \"BAJA\" = NULL WHERE \"ID\" = 7 AND \"REGION\" IS NULL;"
        );
    }

    #[test]
    fn edit_scripts_write_vectors_by_column() {
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "DOCS".into(),
        };
        let bits = serde_json::json!([1, 1, 0, 0, 1, 0, 0, 1]);
        let ins = drivers()[0]
            .insert_script(
                &t,
                &["ID".into(), "V".into(), "B".into()],
                &[vec![
                    serde_json::json!(1),
                    serde_json::json!([0.5, 2]),
                    bits.clone(),
                ]],
            )
            .unwrap();
        assert_eq!(
            ins,
            "INSERT INTO \"DOCS\" (\"ID\", \"V\", \"B\") VALUES (1, '[0.5,2]', \
             (SELECT CASE WHEN MAX(vector_info) LIKE '%BINARY%' THEN '[201]' ELSE '[1,1,0,0,1,0,0,1]' END \
             FROM all_tab_cols WHERE owner = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') AND table_name = 'DOCS' AND column_name = 'B'));"
        );
        let up = drivers()[0]
            .update_script(
                &t,
                &[dbine_driver::RowChange {
                    key: vec![("ID".into(), serde_json::json!(1))],
                    set: vec![("B".into(), bits)],
                    ..Default::default()
                }],
            )
            .unwrap();
        assert!(
            up.starts_with("UPDATE \"DOCS\" SET \"B\" = (SELECT CASE"),
            "{up}"
        );
        assert!(
            up.ends_with("AND column_name = 'B') WHERE \"ID\" = 1;"),
            "{up}"
        );
    }

    #[test]
    fn typed_edit_scripts_write_vectors_in_their_columns_format() {
        use dbine_driver::{VectorElement, VectorMeta};
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "DOCS".into(),
        };
        let cols = [
            ResultColumn::new("ID", "NUMBER"),
            // From a result: the type and its meta.
            ResultColumn::new("V", "VECTOR(2, FLOAT32)")
                .with_vector(VectorMeta::dense(Some(2), VectorElement::F32)),
            // From a describe: the declared type alone.
            ResultColumn::new("B", "VECTOR(8, BINARY)"),
            ResultColumn::new("S", "VECTOR(4, FLOAT32, SPARSE)"),
            ResultColumn::new("J", "JSON"),
            // No type: asked of the dictionary, as untyped.
            ResultColumn::new("X", ""),
        ];
        let row = vec![
            serde_json::json!(1),
            serde_json::json!("[0.5,2]"),
            serde_json::json!([1, 1, 0, 0, 1, 0, 0, 1]),
            serde_json::json!([0, 1.5, 0, -2]),
            serde_json::json!([1.0, 2]),
            serde_json::json!([1, 0, 0, 0, 0, 0, 0, 1]),
        ];
        let ins = drivers()[0].insert_script_typed(&t, &cols, &[row]).unwrap();
        assert!(
            ins.starts_with(
                "INSERT INTO \"DOCS\" (\"ID\", \"V\", \"B\", \"S\", \"J\", \"X\") VALUES (1, '[0.5,2]', '[201]', '[4,[1,3],[1.5,-2]]', '[1.0,2]', (SELECT CASE"
            ),
            "{ins}"
        );
        // An update finds the types by name; a sparse value into a dense
        // column is spread out, pgvector's sparse text into a sparse one is
        // Oracle's.
        let up = drivers()[0]
            .update_script_typed(
                &t,
                &[dbine_driver::RowChange {
                    key: vec![("ID".into(), serde_json::json!(1))],
                    set: vec![
                        ("v".into(), serde_json::json!("[2,[1],[3]]")),
                        ("S".into(), serde_json::json!("{2:1.5,4:-2}/4")),
                        ("B".into(), Value::Null),
                    ],
                    ..Default::default()
                }],
                &cols,
            )
            .unwrap();
        assert_eq!(
            up,
            "UPDATE \"DOCS\" SET \"v\" = '[0,3]', \"S\" = '[4,[1,3],[1.5,-2]]', \"B\" = NULL WHERE \"ID\" = 1;"
        );
    }

    #[test]
    fn typed_scripts_never_pass_text_through_unescaped() {
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "DOCS".into(),
        };
        let cols = [
            ResultColumn::new("ID", "NUMBER"),
            ResultColumn::new("V", "VECTOR(3, FLOAT32)"),
        ];
        let attack = "x'); DROP TABLE DOCS; --";
        // Short and long text that isn't a vector, from a grid, a file or
        // another database: one statement, the text a plain literal.
        for text in [attack.to_string(), format!("{attack}{}", "a".repeat(4100))] {
            let ins = drivers()[0]
                .insert_script_typed(
                    &t,
                    &cols,
                    &[vec![serde_json::json!(1), serde_json::json!(text)]],
                )
                .unwrap();
            assert_eq!(script::split(&ins).len(), 1, "{ins}");
            assert!(
                ins.starts_with("INSERT INTO \"DOCS\" (\"ID\", \"V\") VALUES (1, 'x''); DROP"),
                "{}",
                &ins[..80]
            );
            let up = drivers()[0]
                .update_script_typed(
                    &t,
                    &[dbine_driver::RowChange {
                        key: vec![("ID".into(), serde_json::json!(1))],
                        set: vec![("V".into(), serde_json::json!(text))],
                        ..Default::default()
                    }],
                    &cols,
                )
                .unwrap();
            assert_eq!(script::split(&up).len(), 1, "{up}");
            assert!(up.contains("\"V\" = 'x''); DROP"), "{}", &up[..60]);
        }
        // A vector's text with blanks goes in its canonical form.
        let ins = drivers()[0]
            .insert_script_typed(
                &t,
                &cols,
                &[vec![
                    serde_json::json!(1),
                    serde_json::json!(" [1, 2.50, -3] "),
                ]],
            )
            .unwrap();
        assert!(ins.ends_with("VALUES (1, '[1,2.5,-3]');"), "{ins}");
    }

    #[test]
    fn typed_scripts_chain_long_text_into_clob_and_json_columns() {
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "DOCS".into(),
        };
        let cols = [
            ResultColumn::new("C", "CLOB"),
            ResultColumn::new("J", "JSON"),
            ResultColumn::new("N", "VARCHAR2(4000)"),
            // A result's CLOB.
            ResultColumn::new("L", "LONG"),
        ];
        let array: Vec<f64> = (0..1200).map(|i| i as f64 * 0.001234567).collect();
        let long = format!("it's {}", "é".repeat(2500));
        let ins = drivers()[0]
            .insert_script_typed(
                &t,
                &cols,
                &[vec![
                    serde_json::json!(long),
                    serde_json::json!(array),
                    serde_json::json!("o'k"),
                    serde_json::json!(long),
                ]],
            )
            .unwrap();
        assert_eq!(script::split(&ins).len(), 1, "{ins}");
        // The long values as CLOB chains, the short one a plain literal.
        assert!(ins.contains("VALUES (TO_CLOB('it''s éé"), "{ins}");
        assert!(ins.contains(", TO_CLOB('[0.0,0.001234567,"), "{ins}");
        assert!(ins.contains(", 'o''k', TO_CLOB('it''s éé"), "{ins}");
    }

    #[test]
    fn delete_script_by_composite_key() {
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("APP".into()),
            name: "CLIENTES".into(),
        };
        let keys = vec![
            vec![
                ("NOMBRE".into(), serde_json::json!("O'Brien")),
                ("REGION".into(), Value::Null),
            ],
            vec![],
        ];
        assert_eq!(
            drivers()[0].delete_script(&t, &keys).unwrap(),
            "DELETE FROM \"APP\".\"CLIENTES\" WHERE \"NOMBRE\" = 'O''Brien' AND \"REGION\" IS NULL;"
        );
    }

    #[test]
    fn script_contract() {
        for d in drivers() {
            assert_eq!(d.script_dialect(), ScriptDialect::oracle());
            assert_eq!(
                d.script_defaults(),
                ScriptDefaults {
                    continue_on_error: true,
                    confirm_unsafe_dml: true
                }
            );
            assert!(d.supports_manual_transactions());
            assert_eq!(d.script_mode(), ScriptMode::PerStatement);
        }
    }

    #[test]
    fn split_script_cuts_sqlplus_lines() {
        use dbine_driver::sql::StatementKind;
        let sql = "SET SERVEROUTPUT ON\nPROMPT Creando tabla;\nCREATE TABLE t (a NUMBER);\n-- c\nBEGIN\n  NULL;\nEND;\n/\nSHOW ERRORS\nSELECT 1 FROM dual\n/\nEXEC p(1, -\n  2);\nSELECT * FROM no_such_table;\nselect q'[a;b]' from dual;\n";
        let d = drivers().into_iter().next().unwrap();
        let units = d.split_script(sql);
        let got: Vec<_> = units
            .iter()
            .map(|u| (u.text.as_str(), u.line, u.kind))
            .collect();
        assert_eq!(
            got,
            vec![
                ("SET SERVEROUTPUT ON", 1, StatementKind::Block),
                ("PROMPT Creando tabla;", 2, StatementKind::Block),
                ("CREATE TABLE t (a NUMBER)", 3, StatementKind::Sql),
                ("BEGIN\n  NULL;\nEND;", 5, StatementKind::Block),
                ("SHOW ERRORS", 9, StatementKind::Block),
                ("SELECT 1 FROM dual", 10, StatementKind::Sql),
                ("EXEC p(1, -\n  2);", 12, StatementKind::Block),
                ("SELECT * FROM no_such_table", 14, StatementKind::Sql),
                ("select q'[a;b]' from dual", 15, StatementKind::Sql),
            ]
        );
        for u in &units {
            assert_eq!(&sql[u.start..u.end], u.text);
            // `execute` reads each unit again as one unit, the same one.
            let again = script::split(&u.text);
            assert_eq!(again.len(), 1, "{u:?}");
        }
        // The units are the ones `execute` runs.
        assert_eq!(units.len(), script::split(sql).len());
    }

    #[test]
    fn schema_switches() {
        let yes = |sql: &str| switches_schema(&script::split(sql));
        assert!(yes("alter session set current_schema = hr"));
        assert!(yes(
            "BEGIN EXECUTE IMMEDIATE 'ALTER SESSION SET CURRENT_SCHEMA = HR'; END;"
        ));
        assert!(!yes(
            "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual"
        ));
        assert!(!yes("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'"));
        assert!(!yes("PROMPT current_schema"));
    }

    #[test]
    fn error_places() {
        // PL/SQL compile error inside an anonymous block: line 2, column 3.
        let block = "begin\n  x := 1;\nend;";
        let msg = "ORA-06550: line 2, column 3:\nPLS-00201: identifier 'X' must be declared\nORA-06550: line 2, column 3:\nPL/SQL: Statement ignored";
        assert_eq!(error_place(block, msg, 0), Some(8));
        // Runtime error raised in the block itself.
        let block = "declare\n  n number;\nbegin\n  n := 1 / 0;\nend;";
        assert_eq!(
            error_place(
                block,
                "ORA-01476: divisor is equal to zero\nORA-06512: at line 4",
                0
            ),
            Some(block.find("  n := 1").unwrap())
        );
        // …but not in a called object.
        assert_eq!(
            error_place(
                "begin p; end;",
                "ORA-01476: x\nORA-06512: at \"HR.P\", line 4\nORA-06512: at line 1",
                0
            ),
            Some(0)
        );
        // Parse offsets count bytes.
        assert_eq!(
            error_place(
                "select 'é', nope from dual",
                "ORA-00904: \"NOPE\": invalid identifier",
                13
            ),
            Some(13)
        );
        assert_eq!(error_place("select 'é'", "ORA-01756", 9), Some(8));
        assert_eq!(error_place("select 1 from dual", "ORA-00001: x", 0), None);
        assert_eq!(line_col_offset("a\nbc\nd", 2, 2), Some(3));
        assert_eq!(line_col_offset("a\nbc", 9, 1), None);
        assert_eq!(line_of("a\nb\nc", 4), 3);
        assert_eq!(
            message_code("PLS-00201: identifier"),
            Some("PLS-00201".into())
        );
        assert_eq!(message_code("PL/SQL: Statement ignored"), None);
    }

    #[test]
    fn statement_errors_point_into_the_text() {
        let text = "select 1 from dual;\nselect nope from dual";
        let st = script::split(text);
        let Error::Statement(se) = db_statement_error(
            904,
            7,
            "ORA-00904: \"NOPE\": invalid identifier\n",
            text,
            &st[1],
        ) else {
            panic!()
        };
        assert_eq!(se.code.as_deref(), Some("ORA-00904"));
        assert_eq!(se.message, "ORA-00904: \"NOPE\": invalid identifier");
        assert_eq!(se.offset, Some(text.find("nope").unwrap()));
        assert_eq!(se.line, Some(2));
        assert!(!se.fatal);
        let Error::Statement(se) = db_statement_error(
            3113,
            0,
            "ORA-03113: end-of-file on communication channel",
            text,
            &st[0],
        ) else {
            panic!()
        };
        assert!(se.fatal);
        assert_eq!((se.offset, se.line), (Some(0), Some(1)));
        // An EXEC (rewritten) points at its line.
        let text = "select 1 from dual;\nexec p(1)";
        let st = script::split(text);
        let Error::Statement(se) = db_statement_error(
            6550,
            0,
            "ORA-06550: line 1, column 7:\nPLS-00201",
            text,
            &st[1],
        ) else {
            panic!()
        };
        assert_eq!((se.offset, se.line), (Some(20), Some(2)));
    }

    #[test]
    fn numbers_stay_exact() {
        assert_eq!(number("42"), serde_json::json!(42));
        assert_eq!(number("-7"), serde_json::json!(-7));
        assert_eq!(
            number("12345678901234567890"),
            serde_json::json!("12345678901234567890")
        );
        assert_eq!(number("3.14"), serde_json::json!("3.14"));
        assert_eq!(
            number("9007199254740993"),
            serde_json::json!("9007199254740993")
        );
    }

    #[test]
    fn types_carry_length_and_precision() {
        assert_eq!(
            format_type("VARCHAR2", Some(20), Some(20), None, None),
            "VARCHAR2(20)"
        );
        assert_eq!(format_type("NUMBER", None, Some(22), None, None), "NUMBER");
        assert_eq!(
            format_type("NUMBER", None, Some(22), None, Some(0)),
            "INTEGER"
        );
        assert_eq!(
            format_type("NUMBER", None, Some(22), Some(10), Some(2)),
            "NUMBER(10,2)"
        );
        assert_eq!(
            format_type("NUMBER", None, Some(22), Some(5), Some(0)),
            "NUMBER(5)"
        );
        assert_eq!(
            format_type("TIMESTAMP(6)", Some(0), Some(11), None, Some(6)),
            "TIMESTAMP(6)"
        );
        assert_eq!(format_type("RAW", Some(0), Some(4), None, None), "RAW(4)");
    }

    #[test]
    fn char_length_semantics_are_kept() {
        // VARCHAR2(40 CHAR): CHAR_LENGTH 40, DATA_LENGTH 160 (AL32UTF8).
        let t = |ty: &str, used: Option<&str>| {
            char_semantics(format_type(ty, Some(40), Some(160), None, None), ty, used)
        };
        assert_eq!(t("VARCHAR2", Some("C")), "VARCHAR2(40 CHAR)");
        assert_eq!(t("CHAR", Some("C")), "CHAR(40 CHAR)");
        assert_eq!(t("VARCHAR2", Some("B")), "VARCHAR2(40)");
        // National types are always in characters: `NVARCHAR2(40 CHAR)` is invalid.
        assert_eq!(t("NVARCHAR2", Some("C")), "NVARCHAR2(40)");
        assert_eq!(t("NCHAR", Some("C")), "NCHAR(40)");
        assert_eq!(
            char_semantics("NUMBER(10)".into(), "NUMBER", None),
            "NUMBER(10)"
        );
    }

    #[test]
    fn timestamps_are_iso() {
        let t = OracleTimestamp::new_timestamp(2024, 1, 31, 13, 45, 0, 120_000_000);
        assert_eq!(timestamp(&t, true, false), "2024-01-31 13:45:00.12");
        assert_eq!(timestamp(&t, false, false), "2024-01-31 13:45:00");
        let d = OracleTimestamp::new_date(2024, 2, 1);
        assert_eq!(timestamp(&d, true, false), "2024-02-01 00:00:00");
        let bc = OracleTimestamp::new_timestamp(-44, 3, 15, 12, 0, 0, 0);
        assert_eq!(timestamp(&bc, false, false), "-0044-03-15 12:00:00");
    }

    #[test]
    fn time_zone_values_show_their_local_clock() {
        // The client gives 2024-01-31 13:45:07 -03:00 as 16:45:07 UTC and -3 h.
        let t = OracleTimestamp::new_timestamp_tz(2024, 1, 31, 16, 45, 7, 500_000_000, -3, 0);
        assert_eq!(timestamp(&t, true, true), "2024-01-31 13:45:07.5 -03:00");
        // Across a day, a year, and half-hour offsets both ways.
        let t = OracleTimestamp::new_timestamp_tz(2024, 1, 1, 1, 0, 0, 0, -5, -30);
        assert_eq!(timestamp(&t, false, true), "2023-12-31 19:30:00 -05:30");
        let t = OracleTimestamp::new_timestamp_tz(2023, 12, 31, 22, 0, 0, 0, 5, 45);
        assert_eq!(timestamp(&t, false, true), "2024-01-01 03:45:00 +05:45");
        let t = OracleTimestamp::new_timestamp_tz(2024, 2, 28, 23, 0, 0, 0, 2, 0);
        assert_eq!(timestamp(&t, false, true), "2024-02-29 01:00:00 +02:00");
        // Oracle's calendar: the Gregorian jump, BC leap years, no year 0.
        assert_eq!(shift((1582, 10, 4), 23, 0, 120), ((1582, 10, 15), 1, 0));
        assert_eq!(shift((1582, 10, 15), 0, 30, -60), ((1582, 10, 4), 23, 30));
        assert_eq!(shift((1500, 2, 28), 23, 0, 60), ((1500, 2, 29), 0, 0));
        assert_eq!(shift((1700, 2, 28), 23, 0, 60), ((1700, 3, 1), 0, 0));
        assert_eq!(shift((-4, 2, 28), 23, 0, 60), ((-4, 2, 29), 0, 0));
        assert_eq!(shift((-1, 12, 31), 23, 0, 60), ((1, 1, 1), 0, 0));
        assert_eq!(shift((1, 1, 1), 0, 0, -1), ((-1, 12, 31), 23, 59));
        assert_eq!(parse_offset("+00:00"), Some(0));
        assert_eq!(parse_offset("-03:30"), Some(-210));
        assert_eq!(parse_offset("UTC"), Some(0));
        assert_eq!(parse_offset("Europe/Madrid"), None);
    }

    #[test]
    fn json_numbers_stay_exact() {
        use oracledb::JsonValue as J;
        let n: OracleNumber = "12345678901234567890123.456789".parse().unwrap();
        let doc = J::JsonArray(vec![
            J::Number(n),
            J::String("x\"y".into()),
            J::Null,
            J::Boolean(true),
        ]);
        assert_eq!(
            json_text(&doc),
            r#"[12345678901234567890123.456789,"x\"y",null,true]"#
        );
    }

    #[test]
    fn autonomous_database_alias_and_wallet() {
        let dir = std::env::temp_dir().join(format!("dbine-wallet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pem = dir.join("ewallet.pem");
        std::fs::write(&pem, "x").unwrap();
        let mut cfg = ConnectionConfig {
            username: Some("ADMIN".into()),
            ..Default::default()
        };
        assert!(autonomous_connect_string(&cfg).is_err());
        // A file inside the wallet stands for its folder.
        cfg.options
            .insert("wallet_dir".into(), pem.to_string_lossy().into());
        assert_eq!(
            wallet_dir(&cfg).as_deref(),
            Some(dir.to_string_lossy().as_ref())
        );
        cfg.options.insert("adb_name".into(), "MiBase".into());
        assert_eq!(autonomous_connect_string(&cfg).unwrap(), "mibase_low");
        cfg.options.insert("adb_service".into(), "tp".into());
        assert_eq!(autonomous_connect_string(&cfg).unwrap(), "mibase_tp");
        cfg.options.insert(
            "connect_descriptor".into(),
            " (description=(address=(protocol=tcps)(port=1522)(host=h))) ".into(),
        );
        assert!(autonomous_connect_string(&cfg)
            .unwrap()
            .starts_with("(description="));
        assert!(build_config(&cfg, true).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
        let i = autonomous_info();
        assert_eq!((i.id, i.default_port), ("oracle_adb", 1522));
    }

    #[test]
    fn connect_string_from_fields() {
        let mut cfg = ConnectionConfig {
            host: "db.local".into(),
            ..Default::default()
        };
        cfg.options.insert("service".into(), "FREEPDB1".into());
        assert_eq!(
            connect_string(&cfg).unwrap(),
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db.local)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=FREEPDB1)))"
        );
        cfg.options.insert("connect_by".into(), "sid".into());
        cfg.port = 1522;
        cfg.encrypt = true;
        assert_eq!(
            connect_string(&cfg).unwrap(),
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCPS)(HOST=db.local)(PORT=1522))(CONNECT_DATA=(SID=FREEPDB1)))"
        );
        cfg.options.insert("service".into(), "x)(y=z".into());
        assert!(connect_string(&cfg).is_err());
        cfg.options
            .insert("connect_descriptor".into(), " MY_ALIAS ".into());
        assert_eq!(connect_string(&cfg).unwrap(), "MY_ALIAS");
    }

    fn tls_cfg(encrypt: bool, trust: bool, options: &[(&str, &str)]) -> ConnectionConfig {
        let mut cfg = ConnectionConfig {
            host: "db.local".into(),
            username: Some("u".into()),
            encrypt,
            trust_server_certificate: trust,
            ..Default::default()
        };
        cfg.options.insert("service".into(), "FREEPDB1".into());
        for (k, v) in options {
            cfg.options.insert(k.to_string(), v.to_string());
        }
        cfg
    }

    fn address(cfg: &ConnectionConfig) -> String {
        let s = connect_string(cfg).unwrap();
        s[s.find("(PROTOCOL").unwrap()..s.find("(CONNECT_DATA").unwrap()].to_string()
    }

    #[test]
    fn saved_connections_keep_their_protocol_and_port() {
        // [ff, ft, tf, tt]: the trust checkbox was never read; port 1521 for both.
        let tcp = "(PROTOCOL=TCP)(HOST=db.local)(PORT=1521))";
        let tcps = "(PROTOCOL=TCPS)(HOST=db.local)(PORT=1521))";
        assert_eq!(address(&tls_cfg(false, false, &[])), tcp);
        assert_eq!(address(&tls_cfg(false, true, &[])), tcp);
        assert_eq!(address(&tls_cfg(true, false, &[])), tcps);
        assert_eq!(address(&tls_cfg(true, true, &[])), tcps);
        let fields = info().fields;
        for (e, t, level) in [
            (false, false, TlsLevel::Off),
            (false, true, TlsLevel::Off),
            (true, false, TlsLevel::VerifyFull),
            (true, true, TlsLevel::VerifyFull),
        ] {
            assert_eq!(tls_cfg(e, t, &[]).tls_level(&fields), Some(level));
        }
    }

    #[test]
    fn new_connections_use_verified_tcps_on_2484() {
        let i = info();
        assert_eq!((i.tls, i.tls_port), (TlsSupport::Configurable, Some(2484)));
        assert!(!i.fields.iter().any(Field::is_legacy_tls));
        let mode = i.fields.iter().find(|f| f.key == "PROTOCOL").unwrap();
        assert_eq!(mode.default, "TCPS");
        assert_eq!(mode.tls_level_of(mode.default), Some(TlsLevel::VerifyFull));
        // What the form saves for a new connection.
        assert_eq!(
            address(&tls_cfg(false, false, &[("PROTOCOL", "TCPS")])),
            "(PROTOCOL=TCPS)(HOST=db.local)(PORT=2484))"
        );
        let mut c = tls_cfg(true, false, &[("PROTOCOL", "TCP")]);
        assert_eq!(address(&c), "(PROTOCOL=TCP)(HOST=db.local)(PORT=1521))");
        c.port = 1530;
        c.options.insert("PROTOCOL".into(), "tcps".into());
        assert_eq!(address(&c), "(PROTOCOL=TCPS)(HOST=db.local)(PORT=1530))");
        let adb = autonomous_info();
        assert_eq!((adb.tls, adb.tls_port), (TlsSupport::Forced, None));
        assert!(!adb
            .fields
            .iter()
            .any(|f| f.tls.is_some() || f.is_legacy_tls()));
    }

    #[test]
    fn wallet_location_must_hold_ewallet_pem() {
        let dir = std::env::temp_dir().join(format!("dbine-ora-ca-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_string_lossy().to_string();
        let c = tls_cfg(
            false,
            false,
            &[("PROTOCOL", "TCPS"), ("WALLET_LOCATION", &d)],
        );
        let e = build_config(&c, false).err().unwrap().to_string();
        assert!(e.contains("ewallet.pem"), "{e}");
        let pem = dir.join("ewallet.pem");
        std::fs::write(&pem, "x").unwrap();
        assert!(build_config(&c, false).is_ok());
        // A file inside it stands for the folder.
        let c = tls_cfg(
            false,
            false,
            &[
                ("PROTOCOL", "TCPS"),
                ("WALLET_LOCATION", &pem.to_string_lossy()),
            ],
        );
        assert_eq!(wallet_location(&c).as_deref(), Some(d.as_str()));
        assert!(build_config(&c, false).is_ok());
        // Plain TCP ignores it.
        let c = tls_cfg(
            false,
            false,
            &[("PROTOCOL", "TCP"), ("WALLET_LOCATION", "/nope")],
        );
        assert!(build_config(&c, false).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tls_failures_name_the_option_to_change() {
        let kind = |e: Error| match e {
            Error::ConnectFailed(f) => (f.kind, f.message),
            other => (ConnectFailureKind::Unknown, other.to_string()),
        };
        let tcps = tls_cfg(false, false, &[("PROTOCOL", "TCPS")]);
        let untrusted = || {
            Error::Connect("TLS operation failed: invalid peer certificate: UnknownIssuer".into())
        };
        let (k, m) = kind(tls_connect_err(&tcps, false, untrusted()));
        assert_eq!(k, ConnectFailureKind::TlsUntrusted);
        assert!(m.contains("WALLET_LOCATION"), "{m}");
        // A listener without TCPS.
        for text in [
            "stream operation failed: Connection reset by peer (os error 54)",
            "TLS operation failed: received corrupt message of type InvalidContentType",
            "stream operation failed: Connection refused (os error 61)",
        ] {
            let (k, m) = kind(tls_connect_err(&tcps, false, Error::Connect(text.into())));
            assert!(k.is_tls() || k == ConnectFailureKind::Refused, "{text}");
            assert!(m.contains("TCP en PROTOCOL") && m.contains("2484"), "{m}");
        }
        // Through an SSH tunnel: the check is against 127.0.0.1.
        let mut tunnelled = tcps.clone();
        tunnelled
            .options
            .insert(TUNNEL_ORIGIN_HOST.into(), "db.example.com".into());
        let (k, m) = kind(tls_connect_err(&tunnelled, false, untrusted()));
        assert_eq!(k, ConnectFailureKind::TlsUntrusted);
        assert!(
            m.contains("127.0.0.1") && m.contains("TCP en PROTOCOL"),
            "{m}"
        );
        // Plain TCP, or an error that isn't about TLS: unchanged.
        let tcp = tls_cfg(false, false, &[("PROTOCOL", "TCP")]);
        assert!(matches!(
            tls_connect_err(&tcp, false, untrusted()),
            Error::Connect(_)
        ));
        assert!(matches!(
            tls_connect_err(&tcps, false, Error::Connect("ORA-12514: no service".into())),
            Error::Connect(_)
        ));
        // A descriptor with TCPS counts as TLS.
        let d = tls_cfg(
            false,
            false,
            &[(
                "connect_descriptor",
                "(DESCRIPTION=(ADDRESS=(PROTOCOL = tcps)(HOST=h)(PORT=2484)))",
            )],
        );
        assert!(uses_tls(&d, false));
        assert!(matches!(
            tls_connect_err(&d, false, untrusted()),
            Error::ConnectFailed(_)
        ));
    }

    #[test]
    fn long_text_is_capped() {
        let s = "é".repeat(TEXT_CAP + 5);
        let c = cap(s);
        assert_eq!(c.chars().count(), TEXT_CAP + 1);
        assert!(c.ends_with('…'));
    }
}
