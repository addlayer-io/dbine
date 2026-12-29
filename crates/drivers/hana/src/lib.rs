//! SAP HANA through `hdbconnect_async`, a pure-Rust client of HANA's SQL
//! Command Network Protocol: no SAP client (hdbclient / ODBC) needed.
//!
//! The level below the connection is the schema, so `connect(database)`
//! runs `SET SCHEMA`.

mod backup;
mod blocking;
mod create_db;
mod dependents;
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
mod schema;
mod script;
mod search;
mod security;
mod settings;
mod stats;
mod steps;
mod structure;
#[path = "../../odbc/src/tally.rs"]
mod tally;
mod top_statements;
mod transfer;
mod vector;
mod vector_search;

use dbine_driver::sql::{leading_keyword, select_top, Limit, Quote, ScriptDefaults, ScriptDialect};
use dbine_driver::{
    async_trait, json_bytes, json_f64, json_i64, json_spatial_bytes, Capabilities, ColumnInfo,
    ConnectionConfig, CreateTemplate, DbObject, DdlParts, DesignerSpec, Driver, DriverInfo, Error,
    Family, Field, FieldKind, Language, Message, MessageLevel, MonitorSnapshot, ObjectKindInfo,
    ObjectRef, Plan, QueryOutcome, Result, ResultColumn, ScriptError, Session, TableSchema,
    TlsLevel, TlsSupport, TxState,
};
use dbine_driver::{ConnectFailure, ConnectFailureKind, TUNNEL_ORIGIN_HOST};
use hdbconnect_async::{
    ConnectParams, ConnectParamsBuilder, Connection, HdbError, HdbResponse, HdbReturnValue,
    HdbValue, ResultSet, ServerCerts,
};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

const DEFAULT_PORT: u16 = 30015;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Characters of a CLOB / NCLOB shown in a cell.
const TEXT_CAP: u32 = 64 * 1024;
/// Bytes of a BLOB read for a cell (json_bytes shows 1 KiB).
const BLOB_CAP: u32 = 1025;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(HanaDriver { info: info() })]
}

struct HanaDriver {
    info: DriverInfo,
}

/// The option key of SAP's `encrypt` (JDBC and hdbcli): `encrypt` itself is
/// the typed legacy bool of `ConnectionConfig`, so it's stored under another
/// key and shown with SAP's name.
const ENCRYPT: &str = "hana_encrypt";

/// The cell editor's foreign-key list in HANA SQL: `LOWER(…) LIKE LOWER(…)
/// ESCAPE '!'` and `LIMIT`, the search one standard string literal.
const LOOKUP_DIALECT: &str = "standard";

/// SAP's `encrypt`: TLS, verified unless `validateCertificate` is off. New
/// connections encrypt; one saved before the option keeps its "encrypt"
/// checkbox.
fn encrypt_field() -> Field {
    Field::tls_switch(
        ENCRYPT,
        "encrypt",
        TlsLevel::VerifyFull,
        TlsLevel::Off,
        true,
        ["false", "false", "true", "true"],
    )
    .help(
        "Cifra la conexión (obligatorio en SAP HANA Cloud). Por un túnel SSH el certificado se \
         verifica contra 127.0.0.1: el cliente no permite indicar el nombre real del servidor.",
    )
}

/// `validateCertificate`: unchecked, the server's certificate isn't
/// checked (the legacy "trust the certificate" checkbox).
fn validate_field() -> Field {
    Field::tls_skip_verify(
        "validateCertificate",
        "validateCertificate",
        true,
        ["true", "true", "true", "false"],
    )
    .help("Verifica el certificado del servidor: la CA y el nombre del servidor.")
    .when(ENCRYPT, &["true"])
}

/// `trustStore`: the PEM with the CA(s) to trust instead of the public ones.
fn trust_store_field() -> Field {
    Field::tls_ca_file("trustStore", "trustStore")
        .help(
            "Archivo PEM con la CA que firmó el certificado del servidor; vacío = las autoridades \
             públicas habituales.",
        )
        .when(ENCRYPT, &["true"])
}

fn info() -> DriverInfo {
    DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "hana",
        name: "SAP HANA",
        family: Family::Relational,
        language: Language::Sql,
        dialect: "standard",
        default_port: DEFAULT_PORT,
        fields: vec![
            Field::host(),
            Field::port().placeholder("30015").help(
                "3<instancia>15 en una base única; 3<instancia>41 (SQL del tenant) o 3<instancia>13 (SYSTEMDB) \
                 en contenedores; 443 en SAP HANA Cloud.",
            ),
            Field::new("database", "Base de datos tenant", FieldKind::Text)
                .placeholder("(ninguna)")
                .help("Opcional: nombre del tenant cuando el puerto es el de SYSTEMDB (3<instancia>13)."),
            Field::username().required(),
            Field::password(),
            encrypt_field(),
            validate_field(),
            trust_store_field(),
            Field::read_only(),
        ],
        databases_label: "Esquemas",
        has_schemas: false,
        object_kinds: vec![
            ObjectKindInfo::tables(),
            ObjectKindInfo::views(),
            ObjectKindInfo::procedures(),
            ObjectKindInfo::functions(),
            ObjectKindInfo::triggers(),
            ObjectKindInfo::sequences(),
            ObjectKindInfo::synonyms(),
            ObjectKindInfo::types(),
        ],
    }
}

// ---------------------------------------------------------------- errors

fn message(e: &HdbError) -> String {
    if let Some(s) = e.server_error() {
        return format!("[{}] {}", s.code(), s.text());
    }
    // The useful text is usually in the source chain.
    let mut m = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        m.push_str(": ");
        m.push_str(&s.to_string());
        src = s.source();
    }
    // A result type the client can't decode: what to do.
    if let Some(why) = vector::explain(&m) {
        m = format!("{why} ({m})");
    }
    m
}

/// A value as a HANA literal: a vector through `TO_REAL_VECTOR`, the rest
/// as the generic SQL literals.
fn literal(v: &Value) -> String {
    match v {
        Value::Array(_) => vector::literal(v)
            .unwrap_or_else(|| dbine_driver::ddl::sql_literal(&schema::flavor(), v)),
        _ => dbine_driver::ddl::sql_literal(&schema::flavor(), v),
    }
}

/// A value for a column whose type the caller knows (a result's or a
/// describe's): a `REAL_VECTOR` column's through `TO_REAL_VECTOR` and a
/// `HALF_VECTOR` one's through `TO_HALF_VECTOR`, from its numbers or its
/// text (HANA doesn't convert a string to a vector by itself); any other
/// column's as the plain literal, an array as its own JSON text. A column
/// without a type as [`literal`].
fn typed_literal(c: Option<&ResultColumn>, v: &Value) -> String {
    if let Some(b) = c.and_then(|c| binary_literal(&c.type_name, v)) {
        return b;
    }
    match c.map(|c| (c, vector::column_kind(c))) {
        Some((_, Some(kind))) => vector::typed_literal(kind, v).unwrap_or_else(|| literal(v)),
        Some((c, None)) if !c.type_name.trim().is_empty() => {
            dbine_driver::ddl::sql_literal(&schema::flavor(), v)
        }
        _ => literal(v),
    }
}

/// A whole `0x…` (a file loaded into the cell, or the bytes the results
/// gave) for a BLOB, VARBINARY or BINARY column as HANA's binary literal,
/// `X'…'`; `None` for any other column or value (a cut one included).
fn binary_literal(type_name: &str, v: &Value) -> Option<String> {
    let hex = dbine_driver::json_bytes_hex(v)?;
    let t = type_name.trim().to_ascii_uppercase();
    let base = t.split('(').next().unwrap_or("").trim();
    matches!(base, "BLOB" | "VARBINARY" | "BINARY").then(|| format!("X'{hex}'"))
}

/// A key value of `column` as the typed update script writes it in its
/// `WHERE`: a binary key by its bytes ([`binary_literal`]), the rest as
/// [`literal`]. The value viewer reads a cell by it.
fn key_literal(types: &[ResultColumn], column: &str, v: &Value) -> String {
    column_type(types, column)
        .and_then(|c| binary_literal(&c.type_name, v))
        .unwrap_or_else(|| literal(v))
}

/// A value already written as its literal, for the generic script
/// builders ([`as_written`] gives it back); a NULL stays a null, which they
/// write as `IS NULL` in a key.
fn written(literal: String, v: &Value) -> Value {
    if v.is_null() {
        Value::Null
    } else {
        Value::String(literal)
    }
}

/// The literal [`written`] kept.
fn as_written(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => "NULL".into(),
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

fn err(e: HdbError) -> Error {
    Error::Query(message(&e))
}

/// A statement of `script` (starting at byte `start`) failed: HANA's code
/// and SQLSTATE, and where (`position`, the 1-based character in the
/// statement). A fatal error ends the script.
fn stmt_err(e: HdbError, script: &str, start: usize) -> Error {
    let Some(s) = e.server_error() else {
        return err(e);
    };
    let state = String::from_utf8_lossy(s.sqlstate()).trim().to_string();
    let fatal = matches!(s.severity(), hdbconnect_async::Severity::Fatal);
    server_error(
        s.code(),
        s.text(),
        &state,
        s.position(),
        fatal,
        script,
        start,
    )
    .into()
}

fn server_error(
    code: i32,
    text: &str,
    state: &str,
    position: i32,
    fatal: bool,
    script: &str,
    start: usize,
) -> ScriptError {
    let mut se = ScriptError::new(format!("[{code}] {text}")).with_code(code.to_string());
    if !state.is_empty() && state != "HY000" {
        se = se.with_sqlstate(state);
    }
    let start = start.min(script.len());
    let offset = match usize::try_from(position) {
        Ok(p) if p >= 1 => script[start..]
            .char_indices()
            .nth(p - 1)
            .map_or(start, |(b, _)| start + b),
        _ => start,
    };
    se = se
        .at_offset(offset)
        .at_line(script[..offset].matches('\n').count() as u32 + 1);
    if fatal {
        se = se.fatal();
    }
    se
}

fn connect_err(e: HdbError) -> Error {
    // 10: authentication failed; 414: password must be changed.
    let auth = matches!(e, HdbError::Authentication { .. })
        || e.server_error()
            .is_some_and(|s| matches!(s.code(), 10 | 414 | 663));
    if auth {
        Error::AuthFailed(message(&e))
    } else {
        Error::Connect(message(&e))
    }
}

// ------------------------------------------------------------ connecting

/// The client's parameters, and the trustStore folder they name (it has to
/// outlive every connection made with them: it goes when it's dropped).
fn params(cfg: &ConnectionConfig) -> Result<(ConnectParams, Option<TempDir>)> {
    let host = cfg.host.trim();
    if host.is_empty() {
        return Err(Error::Connect("Falta el servidor.".into()));
    }
    let user = cfg.username_or_empty().trim();
    if user.is_empty() {
        return Err(Error::AuthFailed("Falta el usuario.".into()));
    }
    let mut b = ConnectParamsBuilder::new();
    let mut trust_store = None;
    b.hostname(host)
        .port(cfg.port_or(DEFAULT_PORT))
        .dbuser(user)
        .password(cfg.password_or_empty());
    if !cfg.database.trim().is_empty() {
        b.dbname(cfg.database.trim());
    }
    if cfg.tls_value(&encrypt_field()) == Some("true") {
        let validate = validate_field();
        let store = trust_store_field();
        if cfg
            .tls_value(&validate)
            .is_some_and(|v| validate.tls_skips(v))
        {
            b.tls_without_server_verification();
        } else if let Some(path) = cfg.tls_value(&store).map(str::trim) {
            let dir = trust_store_dir(path)?;
            b.tls_with(ServerCerts::Directory(
                dir.path().to_string_lossy().into_owned(),
            ));
            trust_store = Some(dir);
        } else {
            b.tls_with(ServerCerts::RootCertificates);
        }
    }
    let params = b.build().map_err(|e| Error::Connect(message(&e)))?;
    Ok((params, trust_store))
}

/// The certificates of a `trustStore` file (PEM, or one DER certificate) as
/// a folder of DER `.crt` files: hdbconnect reads each file of a folder as
/// one DER certificate (its `Direct` takes DER too), not PEM, and trusts
/// every file in it. So the folder is a fresh one with an unpredictable name,
/// only this user's (0700 on Unix), never a shared path another user could
/// create first; it's removed when the session that uses it ends.
fn trust_store_dir(path: &str) -> Result<TempDir> {
    let bytes = std::fs::read(path).map_err(|e| {
        Error::Connect(format!(
            "no se pudo leer el archivo de trustStore {path}: {e}"
        ))
    })?;
    let certs = match std::str::from_utf8(&bytes) {
        Ok(text) if text.contains("-----BEGIN") => pem_certificates(text),
        _ => vec![bytes.clone()],
    };
    if certs.is_empty() {
        return Err(Error::Connect(format!(
            "trustStore ({path}) no tiene certificados"
        )));
    }
    let mut b = tempfile::Builder::new();
    b.prefix("dbine-hana-truststore-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = b.tempdir()?;
    for (i, der) in certs.iter().enumerate() {
        std::fs::write(dir.path().join(format!("ca{i}.crt")), der)?;
    }
    Ok(dir)
}

/// The DER bytes of each `CERTIFICATE` block of a PEM text.
fn pem_certificates(text: &str) -> Vec<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut out = vec![];
    let mut rest = text;
    while let Some(start) = rest.find(BEGIN) {
        let body = &rest[start + BEGIN.len()..];
        let Some(end) = body.find(END) else { break };
        if let Some(der) = base64_decode(&body[..end]) {
            out.push(der);
        }
        rest = &body[end + END.len()..];
    }
    out
}

/// Standard base64, whitespace ignored; `None` when it isn't base64.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// A failed connect over TLS, explained with the option to change. Through
/// an SSH tunnel the client checks the certificate against 127.0.0.1 (it
/// can't be told the real server's name).
fn tls_connect_err(cfg: &ConnectionConfig, e: Error) -> Error {
    let Error::Connect(text) = &e else {
        return e;
    };
    if cfg.tls_value(&encrypt_field()) != Some("true") {
        return e;
    }
    let kind = ConnectFailure::from_message(text.clone()).kind;
    let message = match kind {
        ConnectFailureKind::TlsUntrusted if cfg.option(TUNNEL_ORIGIN_HOST).is_some() => format!(
            "Por un túnel SSH, SAP HANA verifica el certificado contra 127.0.0.1 y no contra el \
             nombre real del servidor (el cliente no permite indicarlo): usá un certificado que \
             incluya 127.0.0.1 o desactivá validateCertificate ({text})"
        ),
        ConnectFailureKind::TlsUntrusted => format!(
            "No se pudo verificar el certificado del servidor: indicá la CA en trustStore o \
             desactivá validateCertificate ({text})"
        ),
        ConnectFailureKind::Tls | ConnectFailureKind::TlsNotOffered => format!(
            "Falló la conexión TLS: si el servidor no tiene TLS, desactivá encrypt ({text})"
        ),
        _ => return e,
    };
    Error::connect_failed(ConnectFailure::new(kind, message))
}

#[async_trait]
impl Driver for HanaDriver {
    /// Other databases as `db.table` / `db.schema.table` in one query.
    fn cross_database(&self) -> bool {
        true
    }

    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn supports_profiler(&self) -> bool {
        true
    }

    fn supports_explain(&self) -> bool {
        true
    }

    /// hdbsql's: `;` outside quotes and comments; procedure, function and
    /// trigger bodies whole.
    fn script_dialect(&self) -> ScriptDialect {
        dialect()
    }

    // `script_mode` stays `Whole`: the shared lexer doesn't yet keep an
    // anonymous `DO BEGIN … END` block whole, which this driver's splitter
    // (`script`) does. The driver runs the script statement by statement
    // itself and stops at the first error.

    /// hdbsql goes on after an error unless told to stop.
    fn script_defaults(&self) -> ScriptDefaults {
        ScriptDefaults {
            continue_on_error: true,
            confirm_unsafe_dml: true,
        }
    }

    fn supports_manual_transactions(&self) -> bool {
        true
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

    /// Nothing can change (see [`properties`]).
    fn alter_database_script(
        &self,
        _database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::script(changes)
    }

    fn capabilities(&self) -> Capabilities {
        // The "databases" below a connection are schemas.
        Capabilities {
            create_database: true,
            drop_database: true,
            foreign_keys: true,
            enforced_foreign_keys: true,
            monitor: true,
            // M_BLOCKED_TRANSACTIONS and ALTER SYSTEM DISCONNECT SESSION.
            blocking: true,
            kill_session: true,
            // M_CONNECTIONS + M_ACTIVE_STATEMENTS, and ALTER SYSTEM CANCEL
            // SESSION.
            processes: true,
            cancel_query: true,
            // Facts only: HANA has no ALTER SCHEMA (see `properties`).
            database_properties: true,
            // Scheduler jobs (SAP HANA Cloud; an empty list with a note
            // where the server has none); see `jobs`.
            jobs: true,
            // The same scheduler jobs, created, changed and dropped from the
            // designer (see `scheduler`).
            scheduler: true,
            // REAL_VECTOR and HALF_VECTOR (HANA Cloud): describes, DDL,
            // literals, transfers and HNSW vector indexes (see `vector`).
            vectors: true,
            statement_progress: false,
            statement_stats: false,
            top_statements: Some(top_statements::SUPPORT),
            // M_INIFILE_CONTENTS and CONFIGURATION_PARAMETER_PROPERTIES
            // (see `settings`).
            server_settings: true,
            billed_metadata: false,
        }
    }

    /// COSINE_SIMILARITY / L2DISTANCE (HANA Cloud), see `vector_search`.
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
        Some(schema::designer())
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        schema::create_templates()
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        Ok(schema::table_ddl(table, parts))
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    /// A BLOB the grid cut at 1 KiB, or a CLOB/NCLOB at 64 Ki characters,
    /// read whole by its row's key.
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` goes into a BLOB or VARBINARY as `X'…'` (see
    /// [`binary_literal`]).
    fn writes_binary_hex(&self) -> bool {
        true
    }

    /// The indexes, keys and row-store sizes, without counters (see [`index_usage`]).
    fn supports_index_usage(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        schema::sync_script(changes)
    }

    /// `RENAME TABLE`, `RENAME COLUMN`, `RENAME INDEX` (see [`rename`]).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req, &self.script_dialect())
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<Value>],
    ) -> Result<String> {
        // No multi-row VALUES in HANA: one INSERT per row.
        Ok(dbine_driver::ddl::insert_script_with(
            &schema::flavor(),
            target.schema(),
            &target.name,
            columns,
            rows,
            1,
            &literal,
        ))
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        Ok(dbine_driver::ddl::update_script_with(
            schema::flavor().quote,
            target.schema(),
            &target.name,
            changes,
            &literal,
        ))
    }

    fn delete_script(&self, target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
        Ok(dbine_driver::ddl::delete_script_with(
            schema::flavor().quote,
            target.schema(),
            &target.name,
            keys,
            &literal,
        ))
    }

    /// Each value written for its column's type ([`typed_literal`]): a
    /// `REAL_VECTOR` column's also from the grid's text.
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let rows: Vec<Vec<Value>> = rows
            .iter()
            .map(|r| {
                r.iter()
                    .enumerate()
                    .map(|(i, v)| written(typed_literal(columns.get(i), v), v))
                    .collect()
            })
            .collect();
        Ok(dbine_driver::ddl::insert_script_with(
            &schema::flavor(),
            target.schema(),
            &target.name,
            &names,
            &rows,
            1,
            &as_written,
        ))
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[ResultColumn],
    ) -> Result<String> {
        let changes: Vec<dbine_driver::RowChange> = changes
            .iter()
            .map(|c| dbine_driver::RowChange {
                key: c
                    .key
                    .iter()
                    .map(|(k, v)| (k.clone(), written(key_literal(types, k, v), v)))
                    .collect(),
                set: c
                    .set
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            written(typed_literal(column_type(types, k), v), v),
                        )
                    })
                    .collect(),
                row: Vec::new(),
                ..Default::default()
            })
            .collect();
        Ok(dbine_driver::ddl::update_script_with(
            schema::flavor().quote,
            target.schema(),
            &target.name,
            &changes,
            &as_written,
        ))
    }

    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(security::spec())
    }

    /// `ALTER SYSTEM ALTER CONFIGURATION … WITH RECONFIGURE` (see
    /// `settings`).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(changes).map(dbine_driver::settings::terminated)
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

    /// Batched prepared `INSERT` (see `transfer`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let (params, trust_store) = params(cfg)?;
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, Connection::new(params.clone()))
            .await
            .map_err(|_| {
                Error::Connect(format!(
                    "El servidor no respondió en {} s.",
                    CONNECT_TIMEOUT.as_secs()
                ))
            })?
            .map_err(connect_err)
            .map_err(|e| tls_connect_err(cfg, e))?;
        conn.set_application("DBine").await;
        if let Some(schema) = database.filter(|d| !d.is_empty()) {
            conn.exec(format!("SET SCHEMA {}", quote(schema)))
                .await
                .map_err(err)?;
        }
        let schema = single_text(&conn, "SELECT CURRENT_SCHEMA FROM DUMMY")
            .await?
            .unwrap_or_default();
        Ok(Box::new(HanaSession {
            id: conn.id().await,
            conn,
            params,
            trust_store: trust_store.map(Arc::new),
            schema,
            profiler: None,
            dirty: false,
        }))
    }
}

/// `SET SCHEMA name`: switches the session's schema.
fn sets_schema(stmt: &str) -> bool {
    let plain = dbine_driver::sql::strip_comments(stmt, &ScriptDialect::generic(), false);
    let mut words = plain.split_whitespace();
    words.next().is_some_and(|w| w.eq_ignore_ascii_case("set"))
        && words
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("schema"))
}

// --------------------------------------------------------------- session

struct HanaSession {
    conn: Connection,
    /// For the interrupter's side connection.
    params: ConnectParams,
    /// The trustStore folder `params` names, kept while the session lives.
    /// Shared with the interrupter: its side connection reads the folder
    /// after the session may be gone, so the folder lives while either does.
    trust_store: Option<Arc<TempDir>>,
    /// Server connection id, to cancel from another session.
    id: u32,
    schema: String,
    /// The running profiler, if any.
    profiler: Option<profiler::State>,
    /// Without autocommit: something changed since the last commit or
    /// rollback.
    dirty: bool,
}

fn quote(name: &str) -> String {
    dbine_driver::sql::quote_ident(Quote::Double, name)
}

/// A view's definition: its CREATE around the catalog's `DEFINITION`.
fn view_ddl(owner: &str, name: &str, body: &str) -> String {
    format!(
        "CREATE VIEW {}.{} AS\n{}",
        quote(owner),
        quote(name),
        body.trim()
    )
}

/// First column of the first row, as text.
async fn single_text(conn: &Connection, sql: &str) -> Result<Option<String>> {
    let rows = conn
        .query(sql)
        .await
        .map_err(err)?
        .into_rows()
        .await
        .map_err(err)?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|mut row| row.next_value())
        .and_then(|v| text(&v)))
}

fn text(v: &HdbValue) -> Option<String> {
    match v {
        HdbValue::NULL => None,
        HdbValue::STRING(s) => Some(s.clone()),
        HdbValue::STR(s) => Some(s.to_string()),
        other => Some(other.to_string()),
    }
}

fn num(v: &HdbValue) -> Option<f64> {
    match v {
        HdbValue::DOUBLE(f) => Some(*f),
        HdbValue::REAL(f) => Some(f64::from(*f)),
        HdbValue::DECIMAL(d) => d.to_string().parse().ok(),
        other => int(other).map(|i| i as f64),
    }
}

/// Statements `EXPLAIN PLAN` takes.
fn plannable(stmt: &str) -> bool {
    let head = script::strip_leading_comments(stmt)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(
        head.as_str(),
        "SELECT" | "WITH" | "INSERT" | "UPDATE" | "DELETE" | "UPSERT" | "REPLACE" | "MERGE"
    )
}

fn int(v: &HdbValue) -> Option<i64> {
    match v {
        HdbValue::TINYINT(n) => Some(i64::from(*n)),
        HdbValue::SMALLINT(n) => Some(i64::from(*n)),
        HdbValue::INT(n) => Some(i64::from(*n)),
        HdbValue::BIGINT(n) => Some(*n),
        HdbValue::DECIMAL(d) => d.to_string().parse().ok(),
        HdbValue::STRING(s) => s.parse().ok(),
        _ => None,
    }
}

impl HanaSession {
    /// A browse query (`SELECT *` of a table, filtered or sorted or not) of
    /// a table with `REAL_VECTOR` columns, as the same query with each
    /// column named and the vectors read as text, and those columns with
    /// their dimension. `None` for any other query, or a table without
    /// vectors.
    async fn browse_vectors_as_text(
        &self,
        sql: &str,
    ) -> Option<(String, Vec<(String, vector::Declared)>)> {
        let (schema, table, rest) = vector::browsed_table(sql)?;
        let rows = self
            .conn
            .query(&vector::all_columns_sql(&schema, &table))
            .await
            .ok()?
            .into_rows()
            .await
            .ok()?;
        let cols: Vec<(String, String, Option<i64>)> = rows
            .into_iter()
            .filter_map(|mut r| {
                let name = text(&r.next_value()?)?;
                let ty = text(&r.next_value()?)?;
                let len = r
                    .next_value()
                    .and_then(|v| text(&v))
                    .and_then(|n| n.parse().ok());
                Some((name, ty, len))
            })
            .collect();
        let known: Vec<(String, vector::Declared)> = cols
            .iter()
            .filter_map(|(n, ty, d)| Some((n.clone(), vector::Declared::new(ty, *d)?)))
            .collect();
        if known.is_empty() {
            return None;
        }
        let list: Vec<String> = cols
            .iter()
            .map(|(n, ty, _)| {
                if vector::is_vector(ty) {
                    vector::read_expr(&quote(n))
                } else {
                    quote(n)
                }
            })
            .collect();
        Some((format!("SELECT {}{rest}", list.join(", ")), known))
    }

    /// The operators `EXPLAIN PLAN … FOR {what}` gives: it only compiles,
    /// and its rows are removed right after reading them.
    async fn plan_of(&mut self, name: &str, what: &str) -> Result<Vec<plan::Op>> {
        self.conn
            .exec(format!(
                "EXPLAIN PLAN SET STATEMENT_NAME = '{name}' FOR {what}"
            ))
            .await
            .map_err(err)?;
        let rows = self.rows(EXPLAIN_ROWS, &[name]).await;
        if let Err(e) = self
            .conn
            .exec(format!(
                "DELETE FROM EXPLAIN_PLAN_TABLE WHERE STATEMENT_NAME = '{name}'"
            ))
            .await
        {
            tracing::debug!("hana: EXPLAIN_PLAN_TABLE cleanup: {}", message(&e));
        }
        Ok(rows?
            .iter()
            .map(|r| {
                let t = |i: usize| r.get(i).and_then(text).unwrap_or_default();
                plan::Op {
                    id: r.first().and_then(int).unwrap_or_default(),
                    parent: r.get(1).and_then(int),
                    name: t(2),
                    details: t(3),
                    schema: t(4),
                    table: t(5),
                    table_type: t(6),
                    output_size: r.get(7).and_then(num),
                    subtree_cost: r.get(8).and_then(num),
                    engine: t(9),
                }
            })
            .collect())
    }

    /// One statement of a script; its error is placed in the statement.
    async fn run_one(&mut self, stmt: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let response = self.conn.statement(stmt).await;
        self.warnings(out).await;
        let response = match response {
            Ok(r) => r,
            // A result type the client can't decode (a vector type newer than
            // REAL_VECTOR): a table's browse goes again with its vectors as
            // text.
            Err(e) if vector::explain(&message(&e)).is_some() => {
                let Some((sql, known)) = self.browse_vectors_as_text(stmt).await else {
                    return Err(stmt_err(e, stmt, 0));
                };
                let r = self
                    .conn
                    .statement(&sql)
                    .await
                    .map_err(|e| stmt_err(e, stmt, 0))?;
                return push_response(&self.conn, r, max_rows, out, &known).await;
            }
            Err(e) => {
                let e = stmt_err(e, stmt, 0);
                // REAL_VECTOR is HANA Cloud's: on another server, say so.
                if !vector::mentions_vectors(stmt) {
                    return Err(e);
                }
                let version = single_text(&self.conn, "SELECT VERSION FROM SYS.M_DATABASE")
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                return Err(vector::with_release_hint(e, &version));
            }
        };
        let before = out.results.len();
        push_response(&self.conn, response, max_rows, out, &[]).await?;
        let reads = out.results[before..].iter().all(|r| !r.columns.is_empty());
        match leading_keyword(stmt, &ScriptDialect::generic()).as_deref() {
            Some("commit" | "rollback") => self.dirty = false,
            Some("set") if sets_schema(stmt) => {
                // The schema is the connection's database level: the tab follows it.
                if let Some(schema) =
                    single_text(&self.conn, "SELECT CURRENT_SCHEMA FROM DUMMY").await?
                {
                    self.schema = schema.clone();
                    out.database = Some(schema);
                }
            }
            _ if !reads => self.dirty = true,
            _ => {}
        }
        Ok(())
    }

    /// The server's warnings of the last statement, with their codes.
    async fn warnings(&self, out: &mut QueryOutcome) {
        for w in self.conn.pop_warnings().await.unwrap_or_default() {
            out.message(Message {
                level: MessageLevel::Warning,
                text: format!("[{}] {}", w.code(), w.text()),
                code: Some(w.code().to_string()),
                ..Default::default()
            });
        }
    }

    /// Rows of a catalog query with string parameters, as values.
    async fn rows(&self, sql: &str, params: &[&str]) -> Result<Vec<Vec<HdbValue<'static>>>> {
        let response = self
            .conn
            .prepare_and_execute(sql, &params.to_vec())
            .await
            .map_err(err)?;
        let rs = response.into_result_set().map_err(err)?;
        let rows = rs.into_rows().await.map_err(err)?;
        let mut out = Vec::new();
        for row in rows {
            let mut vals = Vec::new();
            for v in row {
                vals.push(read_lob(v).await);
            }
            out.push(vals);
        }
        Ok(out)
    }

    fn owner(&self, obj: &ObjectRef) -> String {
        obj.schema().unwrap_or(&self.schema).to_string()
    }
}

/// LOBs of catalog rows (definitions) read into strings.
async fn read_lob(v: HdbValue<'static>) -> HdbValue<'static> {
    match v {
        HdbValue::ASYNC_CLOB(c) => c
            .into_string()
            .await
            .map_or(HdbValue::NULL, HdbValue::STRING),
        HdbValue::ASYNC_NCLOB(c) => c
            .into_string()
            .await
            .map_or(HdbValue::NULL, HdbValue::STRING),
        other => other,
    }
}

const EXPLAIN_ROWS: &str =
    "SELECT OPERATOR_ID, PARENT_OPERATOR_ID, OPERATOR_NAME, OPERATOR_DETAILS, SCHEMA_NAME,
       TABLE_NAME, TABLE_TYPE, OUTPUT_SIZE, SUBTREE_COST, EXECUTION_ENGINE
  FROM EXPLAIN_PLAN_TABLE WHERE STATEMENT_NAME = ? ORDER BY OPERATOR_ID";

const LIST_SCHEMAS: &str = "SELECT SCHEMA_NAME FROM SYS.SCHEMAS
  WHERE HAS_PRIVILEGES = 'TRUE'
    AND ((SCHEMA_NAME NOT LIKE '\\_SYS%' ESCAPE '\\'
          AND SCHEMA_NAME NOT IN ('SYS', 'PUBLIC', 'UIS', 'HANA_XS_BASE', 'SAP_XS_LM', 'SAP_REST_API',
                                  'SAP_PA_APL', 'SAPHANADB_SYS', 'BROKER_PO_USER', 'SAP_HANA_ADMIN'))
         OR SCHEMA_NAME = CURRENT_SCHEMA)
  ORDER BY SCHEMA_NAME";

const LIST_OBJECTS: &str = "
SELECT 'table', TABLE_NAME, NULL FROM SYS.TABLES WHERE SCHEMA_NAME = ? AND IS_SYSTEM_TABLE = 'FALSE' AND IS_USER_DEFINED_TYPE = 'FALSE'
UNION ALL SELECT 'view', VIEW_NAME, NULL FROM SYS.VIEWS WHERE SCHEMA_NAME = ?
UNION ALL SELECT 'procedure', PROCEDURE_NAME, NULL FROM SYS.PROCEDURES WHERE SCHEMA_NAME = ?
UNION ALL SELECT 'function', FUNCTION_NAME, NULL FROM SYS.FUNCTIONS WHERE SCHEMA_NAME = ?
UNION ALL SELECT 'trigger', TRIGGER_NAME, SUBJECT_TABLE_NAME FROM SYS.TRIGGERS WHERE SCHEMA_NAME = ?
UNION ALL SELECT 'sequence', SEQUENCE_NAME, NULL FROM SYS.SEQUENCES WHERE SCHEMA_NAME = ?
ORDER BY 2";

const TABLE_COLUMNS: &str = "
SELECT c.COLUMN_NAME, c.DATA_TYPE_NAME, c.LENGTH, c.SCALE, c.IS_NULLABLE, c.DEFAULT_VALUE, c.GENERATION_TYPE,
       CASE WHEN EXISTS (SELECT 1 FROM SYS.CONSTRAINTS k
                          WHERE k.SCHEMA_NAME = c.SCHEMA_NAME AND k.TABLE_NAME = c.TABLE_NAME
                            AND k.COLUMN_NAME = c.COLUMN_NAME AND k.IS_PRIMARY_KEY = 'TRUE')
            THEN 1 ELSE 0 END
  FROM SYS.TABLE_COLUMNS c
 WHERE c.SCHEMA_NAME = ? AND c.TABLE_NAME = ?
 ORDER BY c.POSITION";

const VIEW_COLUMNS: &str = "
SELECT COLUMN_NAME, DATA_TYPE_NAME, LENGTH, SCALE, IS_NULLABLE, DEFAULT_VALUE, NULL, 0
  FROM SYS.VIEW_COLUMNS
 WHERE SCHEMA_NAME = ? AND VIEW_NAME = ?
 ORDER BY POSITION";

/// HANA's script dialect (see `Driver::script_dialect`).
fn dialect() -> ScriptDialect {
    ScriptDialect {
        backtick_idents: false,
        ..ScriptDialect::generic()
    }
}

/// A syntax error: code 257 (`sql syntax error`).
fn is_syntax(e: &ScriptError) -> bool {
    e.code.as_deref() == Some("257")
}

#[async_trait]
impl Session for HanaSession {
    /// "Verificar sintaxis": each query and DML statement is prepared and
    /// dropped, never executed. DDL isn't sent.
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        use dbine_driver::syntax::{issue_from, units_to_check, READS_AND_DML};
        let d = dialect();
        let units = dbine_driver::sql::split_script(sql, &d);
        let mut report = dbine_driver::SyntaxReport::default();
        let deadline = dbine_driver::syntax::Deadline::start();
        for (i, u) in units_to_check(&units, &d, READS_AND_DML) {
            if !report.in_time(deadline, i) {
                continue;
            }
            let issue = match self.conn.prepare(&u.text).await {
                Ok(stmt) => {
                    drop(stmt);
                    None
                }
                Err(e) => issue_from(i, &u.text, 0, stmt_err(e, &u.text, 0), is_syntax)?,
            };
            report.parsed(i, issue);
        }
        Ok(report)
    }

    async fn server_version(&mut self) -> Result<String> {
        let v = single_text(&self.conn, "SELECT VERSION FROM SYS.M_DATABASE")
            .await?
            .unwrap_or_default();
        Ok(format!("SAP HANA {v}"))
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let rows = self.rows(LIST_SCHEMAS, &[]).await?;
        Ok(rows
            .iter()
            .filter_map(|r| r.first().and_then(text))
            .collect())
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let s = self.schema.clone();
        let rows = self.rows(LIST_OBJECTS, &[&s, &s, &s, &s, &s, &s]).await?;
        let mut out: Vec<DbObject> = rows
            .iter()
            .filter_map(|r| {
                Some(DbObject {
                    kind: text(r.first()?)?,
                    schema: None,
                    name: text(r.get(1)?)?,
                    parent: r.get(2).and_then(text),
                })
            })
            .collect();
        out.extend(structure::list_objects(self).await);
        Ok(out)
    }

    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        let Some(page) = objects_page::page_query(&self.schema, query) else {
            return Ok(Default::default());
        };
        let params: Vec<&str> = page.params.iter().map(String::as_str).collect();
        match self.rows(&page.sql, &params).await {
            Ok(rows) => Ok(page.page(&rows)),
            // A catalog view this user can't read: the app pages
            // `list_objects`, which reads what it can.
            Err(e) => {
                tracing::debug!("hana: objects by page: {e}");
                Err(Error::Unsupported(
                    "este motor todavía no lista sus objetos por páginas".into(),
                ))
            }
        }
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let owner = self.owner(obj);
        let sql = if obj.kind == "view" {
            VIEW_COLUMNS
        } else {
            TABLE_COLUMNS
        };
        let rows = self.rows(sql, &[&owner, &obj.name]).await?;
        Ok(rows
            .iter()
            .map(|r| {
                let t = |i: usize| r.get(i).and_then(text);
                let n = |i: usize| r.get(i).and_then(int);
                let generation = t(6);
                ColumnInfo {
                    name: t(0).unwrap_or_default(),
                    data_type: format_type(&t(1).unwrap_or_default(), n(2), n(3)),
                    nullable: t(4).as_deref() != Some("FALSE"),
                    primary_key: n(7) == Some(1),
                    auto_increment: generation
                        .as_deref()
                        .is_some_and(|g| g.contains("IDENTITY")),
                    default_value: t(5),
                }
            })
            .collect())
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let owner = self.owner(obj);
        let name = obj.name.as_str();
        let one = |rows: Vec<Vec<HdbValue<'static>>>| {
            rows.into_iter()
                .next()
                .and_then(|r| r.first().and_then(text))
        };
        let qualified = format!("{}.{}", quote(&owner), quote(name));
        // Built from the catalog without the schema, so two schemas compare
        // equal and the DDL runs on either.
        if matches!(obj.kind.as_str(), "sequence" | "synonym" | "type") {
            if let Some(ddl) = structure::definition(self, &obj.kind, &owner, name).await? {
                return Ok(Some(ddl));
            }
        }
        match obj.kind.as_str() {
            "view" => {
                let rows = self
                    .rows("SELECT DEFINITION FROM SYS.VIEWS WHERE SCHEMA_NAME = ? AND VIEW_NAME = ?", &[&owner, name])
                    .await?;
                Ok(one(rows).map(|d| view_ddl(&owner, name, &d)))
            }
            "procedure" => Ok(one(self
                .rows("SELECT DEFINITION FROM SYS.PROCEDURES WHERE SCHEMA_NAME = ? AND PROCEDURE_NAME = ?", &[
                    &owner, name,
                ])
                .await?)),
            "function" => Ok(one(self
                .rows("SELECT DEFINITION FROM SYS.FUNCTIONS WHERE SCHEMA_NAME = ? AND FUNCTION_NAME = ?", &[
                    &owner, name,
                ])
                .await?)),
            "trigger" => Ok(one(self
                .rows("SELECT DEFINITION FROM SYS.TRIGGERS WHERE SCHEMA_NAME = ? AND TRIGGER_NAME = ?", &[
                    &owner, name,
                ])
                .await?)),
            "table" | "sequence" => {
                // GET_OBJECT_DEFINITION hands out the full CREATE statement.
                let ddl = async {
                    let mut resp = self
                        .conn
                        .prepare_and_execute("CALL SYS.GET_OBJECT_DEFINITION(?, ?)", &(&owner, name))
                        .await?;
                    let rs = resp.get_result_set()?;
                    let md = rs.metadata();
                    let col = md.iter().position(|f| f.columnname() == "OBJECT_CREATION_STATEMENT");
                    let rows = rs.into_rows().await?;
                    let mut ddl = None;
                    for mut row in rows {
                        if let Some(v) = row.nth(col.unwrap_or(0)) {
                            ddl = text(&read_lob(v).await);
                        }
                    }
                    Ok::<_, HdbError>(ddl)
                }
                .await;
                match ddl {
                    Ok(Some(d)) => Ok(Some(d)),
                    _ if obj.kind == "sequence" => {
                        let rows = self
                            .rows(
                                "SELECT START_NUMBER, INCREMENT_BY FROM SYS.SEQUENCES
                                  WHERE SCHEMA_NAME = ? AND SEQUENCE_NAME = ?",
                                &[&owner, name],
                            )
                            .await?;
                        Ok(rows.first().map(|r| {
                            let n = |i: usize| r.get(i).and_then(int).unwrap_or(1);
                            format!("CREATE SEQUENCE {qualified} START WITH {} INCREMENT BY {};", n(0), n(1))
                        }))
                    }
                    // The UI builds a CREATE TABLE from the columns.
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        select_top(
            Quote::Double,
            Limit::Limit,
            Some(obj.schema().unwrap_or(&self.schema)),
            &obj.name,
            limit,
        )
    }

    /// The driver splits the script (`Whole`) and runs it as the app would:
    /// on editor runs it goes on after errors (`out.continue_on_error`, as
    /// hdbsql) and reports each statement live (`out.progress_sink`).
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let own = out.current_statement.is_none();
        for (i, (stmt, start)) in script::pieces(text).into_iter().enumerate() {
            let step = steps::Step::start(out, own, i, start, steps::line_at(text, start));
            let r = self.run_one(&stmt, max_rows, out).await;
            step.end(out, r)?;
        }
        Ok(())
    }

    /// `Open` when, without autocommit, something changed since the last
    /// commit or rollback (HANA keeps a transaction open for reads too).
    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        let open = self.dirty && !self.conn.is_auto_commit().await;
        Ok(Some(if open { TxState::Open } else { TxState::Idle }))
    }

    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        self.conn.set_auto_commit(on).await;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        self.conn.commit().await.map_err(err)?;
        self.dirty = false;
        Ok(())
    }

    async fn rollback(&mut self) -> Result<()> {
        self.conn.rollback().await.map_err(err)?;
        self.dirty = false;
        Ok(())
    }

    async fn explain(
        &mut self,
        script: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let mut noted = false;
        for (i, stmt) in script::split(script).into_iter().enumerate() {
            if plannable(&stmt) {
                let ops = self
                    .plan_of(&format!("DBINE_{}_{}", self.id, i), &stmt)
                    .await?;
                out.plans.push(Plan {
                    statement: stmt.clone(),
                    root: plan::tree(&ops),
                    actual: false,
                    raw_format: "text".into(),
                    raw: plan::raw(&ops),
                });
                if analyze && !noted {
                    out.messages.push(
                        "HANA no da cifras reales por operador por SQL (eso es PlanViz): se muestra el plan estimado junto al resultado."
                            .into(),
                    );
                    noted = true;
                }
            } else if !analyze {
                out.messages.push(format!(
                    "Sin plan para «{}»: HANA explica consultas y DML.",
                    stmt.trim()
                ));
            }
            if analyze {
                self.execute(&stmt, max_rows, out).await?;
            }
        }
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        // Cancel from a second connection (needs SESSION ADMIN for another
        // user's session; one's own may need it too, depending on version).
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let params = self.params.clone();
        let trust_store = self.trust_store.clone();
        let sql = format!("ALTER SYSTEM CANCEL SESSION '{}'", self.id);
        Some(Arc::new(move || {
            let params = params.clone();
            let sql = sql.clone();
            // Held until the cancel connection is done with the folder.
            let trust_store = trust_store.clone();
            handle.spawn(async move {
                let _trust_store = trust_store;
                let r = async { Connection::new(params).await?.exec(sql).await }.await;
                if let Err(e) = r {
                    tracing::warn!("hana: no se pudo cancelar la sentencia: {}", message(&e));
                }
            });
        }))
    }

    /// The cell editor's foreign-key list ([`LOOKUP_DIALECT`]).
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
            LOOKUP_DIALECT,
            table,
            key_columns,
            label_column,
            search,
            limit,
        )
        .await
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        schema::database_schema(self).await
    }

    /// One cell by its row's key (see [`dbine_driver::cell`]), the key as
    /// the typed update script's literals; a LOB is read up to the viewer's
    /// limit ([`lob_cap`]).
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        let quote = schema::flavor().quote;
        let table = dbine_driver::cell::table_sql(quote, &req.table);
        dbine_driver::cell::sql_cell_value(self, req, quote, &table, &|c, v| {
            Ok(key_literal(&req.types, c, v))
        })
        .await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        index_usage::report(self, table).await.map(Some)
    }

    /// `SYS.OBJECT_DEPENDENCIES` and the foreign keys filtered by the
    /// object, and a source search for what the catalog can't resolve (see
    /// `dependents`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.dependents_impl(target, scan).await
    }

    /// From `SYS.OBJECT_DEPENDENCIES` and the foreign keys (see `references`).
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        references::references(self, target, scan).await
    }

    /// The whole schema's lineage from `SYS.OBJECT_DEPENDENCIES`, the
    /// foreign keys and the virtual tables (see `lineage`).
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        lineage::graph(self, database, scope, scan).await
    }

    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.conn
            .exec(format!("CREATE SCHEMA {}", quote(name.trim())))
            .await
            .map_err(err)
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

    /// M_TABLES.RECORD_COUNT (see `stats`).
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.row_estimates_impl().await
    }

    /// SYS.VIEWS.COMMENTS (see `stats`).
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        self.object_comments_impl().await
    }

    /// The built-ins of the server's version and the schema's functions
    /// from SYS.FUNCTIONS (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        self.function_catalog_impl().await
    }

    /// A routine's parameters from `SYS.FUNCTION_PARAMETERS` or
    /// `SYS.PROCEDURE_PARAMETERS` (see `functions`).
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<dbine_driver::RoutineSignature>> {
        self.routine_parameters_impl(routine).await
    }

    /// "Chequeo de salud" of the schema (see `health`).
    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health_checks_impl(database).await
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

    async fn drop_database(&mut self, name: &str) -> Result<()> {
        let name = name.trim();
        if name == self.schema {
            return Err(Error::Query(
                "No se puede borrar el esquema de la conexión actual.".into(),
            ));
        }
        self.conn
            .exec(format!("DROP SCHEMA {} CASCADE", quote(name)))
            .await
            .map_err(err)
    }

    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        Ok(monitor::snapshot(&self.conn).await)
    }

    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        settings::read_settings(&self.conn, database.is_some()).await
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        blocking::blocking(&self.conn).await
    }

    async fn kill_session(&mut self, id: &str) -> Result<()> {
        blocking::kill(&self.conn, id).await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        processes::processes(&self.conn).await
    }

    async fn top_statements(
        &mut self,
        opts: &dbine_driver::TopStatementsOptions,
    ) -> Result<dbine_driver::TopStatements> {
        top_statements::collect(&self.conn, &dialect(), opts).await
    }

    async fn statement_plan(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
    ) -> Result<dbine_driver::StatementPlan> {
        let (id, statement) = top_statements::cached_plan(&self.conn, &dialect(), which).await?;
        let name = format!("DBINE_{}_TOP", self.id);
        let mut ops = self
            .plan_of(&name, &format!("SQL PLAN CACHE ENTRY {id}"))
            .await?;
        // The details have the filters, with the values of whoever ran it.
        for op in &mut ops {
            op.details = dbine_driver::sql::without_values(&op.details, &dialect());
        }
        Ok(dbine_driver::StatementPlan {
            plan: Plan {
                statement,
                root: plan::tree(&ops),
                actual: false,
                raw_format: "text".into(),
                raw: plan::raw(&ops),
            },
            ..Default::default()
        })
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        processes::cancel(&self.conn, id).await
    }

    /// Scheduler jobs (see [`jobs`]).
    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        jobs::list(&self.conn).await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        jobs::info(&self.conn, id).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        jobs::runs(&self.conn, id, limit).await
    }

    async fn run_job(&mut self, _id: &str) -> Result<()> {
        Err(jobs::no_run())
    }

    async fn stop_job(&mut self, id: &str) -> Result<()> {
        jobs::stop(&self.conn, id).await
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        jobs::set_enabled(&self.conn, id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        jobs::create_script(&self.conn, id).await
    }

    /// The scheduler jobs through the designer (see [`scheduler`]).
    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        scheduler::info(&self.conn).await
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        scheduler::items(&self.conn, kind).await
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        scheduler::form(&self.conn, &self.schema, kind, id).await
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        scheduler::script(&self.conn, kind, id, values).await
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        scheduler::save(&self.conn, kind, id, values).await
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        scheduler::delete_script(&self.conn, kind, id).await
    }

    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        scheduler::delete(&self.conn, kind, id).await
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        security::principals(self).await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        security::grants(self, principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        security::available(self).await
    }

    /// Of the whole database (the tab opens from the connection): the
    /// schema DBine calls a database doesn't narrow it.
    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        self.backup_history().await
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
        _columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::bulk_load(self, spec, source, progress).await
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

    /// One query on EFFECTIVE_PRIVILEGES (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        permissions::check(self, database).await
    }
}

// ------------------------------------------------------------- execution

/// `known`: result columns (by name) that hold a vector's text, with their
/// declared type (a browse read again with `TO_NVARCHAR`, see
/// [`HanaSession::browse_vectors_as_text`]).
async fn push_response(
    conn: &Connection,
    response: HdbResponse,
    max_rows: usize,
    out: &mut QueryOutcome,
    known: &[(String, vector::Declared)],
) -> Result<()> {
    for rv in response {
        match rv {
            HdbReturnValue::ResultSet(rs) => {
                push_result_set(conn, rs, max_rows, out, known).await?
            }
            HdbReturnValue::AffectedRows(v) => out.push_affected(v.iter().map(|n| *n as u64).sum()),
            HdbReturnValue::OutputParameters(op) => {
                let (descriptors, values) = op.into_descriptors_and_values();
                out.begin_result(
                    descriptors
                        .iter()
                        .map(|d| ResultColumn {
                            name: d.name().unwrap_or_default().to_string(),
                            type_name: format!("{:?}", d.type_id()),
                            vector: None,
                        })
                        .collect(),
                );
                let mut row = Vec::with_capacity(values.len());
                for v in values {
                    row.push(cell(v).await);
                }
                out.push_row(row, max_rows);
            }
            HdbReturnValue::Success => out.results.push(Default::default()),
            #[allow(unreachable_patterns)]
            _ => out.results.push(Default::default()),
        }
    }
    Ok(())
}

async fn push_result_set(
    conn: &Connection,
    mut rs: ResultSet,
    max_rows: usize,
    out: &mut QueryOutcome,
    known: &[(String, vector::Declared)],
) -> Result<()> {
    let md = rs.metadata();
    let mut vectors = vector_columns(conn, &md).await;
    // Vectors read as text: marked by name, their cells made canonical.
    let mut texts = vec![false; vectors.len()];
    for (i, f) in md.iter().enumerate() {
        if let Some((_, d)) = known.iter().find(|(n, _)| n == f.displayname()) {
            vectors[i] = Some(*d);
            texts[i] = true;
        }
    }
    out.begin_result(
        md.iter()
            .zip(&vectors)
            .map(|(f, d)| match d {
                Some(d) => ResultColumn::new(f.displayname(), d.type_name()).with_vector(d.meta()),
                None => ResultColumn::new(f.displayname(), format!("{:?}", f.type_id())),
            })
            .collect(),
    );
    while let Some(row) = rs.next_row().await.map_err(err)? {
        if !out.wants_row(max_rows) {
            // Past the cap a row is only counted, never converted. A read
            // that stops at the cap ends here: dropping the result set
            // closes it on the server (CloseResultSet). The driver doesn't
            // declare `stops_at_cap` until that is checked on a real server.
            if out.count_row() {
                continue;
            }
            break;
        }
        let mut cells = Vec::with_capacity(row.len());
        for (i, v) in row.into_iter().enumerate() {
            cells.push(if texts.get(i) == Some(&true) {
                match cell(v).await {
                    Value::String(t) => vector::canonical(&t).into(),
                    other => other,
                }
            } else if matches!(vectors.get(i), Some(Some(_))) {
                vector_cell(v).await
            } else {
                cell(v).await
            });
        }
        out.push_row(cells, max_rows);
    }
    Ok(())
}

/// For each result column, its declared type when it's a vector (see
/// [`vector`]): the catalog of the tables the vector or binary columns come
/// from says which are `REAL_VECTOR` or `HALF_VECTOR`, with their
/// dimension; a column the server sent as `REAL_VECTOR` that the catalog
/// doesn't describe (computed, a view's) is one of any dimension. A
/// catalog that can't be read marks only the latter.
async fn vector_columns(
    conn: &Connection,
    md: &hdbconnect_async::ResultSetMetadata,
) -> Vec<Option<vector::Declared>> {
    // (schema, table) → its vector columns and their types.
    type Columns = Vec<(String, vector::Declared)>;
    let mut found: std::collections::HashMap<(String, String), Columns> =
        std::collections::HashMap::new();
    for f in md.iter().filter(|f| vector::may_be_vector(f.type_id())) {
        let key = (f.schemaname().to_string(), f.tablename().to_string());
        if key.0.is_empty() || key.1.is_empty() || found.contains_key(&key) {
            continue;
        }
        let rows = match conn.query(&vector::columns_sql(&key.0, &key.1)).await {
            Ok(rs) => rs.into_rows().await.ok(),
            Err(_) => None,
        };
        let cols = rows
            .into_iter()
            .flatten()
            .filter_map(|mut r| {
                let name = text(&r.next_value()?)?;
                let ty = text(&r.next_value()?)?;
                let dims = r
                    .next_value()
                    .and_then(|v| text(&v))
                    .and_then(|n| n.parse().ok());
                Some((name, vector::Declared::new(&ty, dims)?))
            })
            .collect();
        found.insert(key, cols);
    }
    md.iter()
        .map(|f| {
            if !vector::may_be_vector(f.type_id()) {
                return None;
            }
            found
                .get(&(f.schemaname().to_string(), f.tablename().to_string()))
                .and_then(|cols| cols.iter().find(|(c, _)| c == f.columnname()))
                .map(|(_, d)| *d)
                .or_else(|| vector::sent_as_vector(f.type_id()))
        })
        .collect()
}

/// A vector cell the server sent as binary: its JSON-array text.
async fn vector_cell(v: HdbValue<'static>) -> Value {
    let bytes = match v {
        HdbValue::BINARY(b) => b,
        HdbValue::ASYNC_BLOB(mut b) => match b
            .read_slice(0, lob_cap(b.total_byte_length(), BLOB_CAP))
            .await
        {
            Ok(bytes) => bytes,
            Err(e) => return format!("<{}>", message(&e)).into(),
        },
        other => return cell(other).await,
    };
    match vector::decode(&bytes) {
        Some(t) => t.into(),
        None => json_bytes(&bytes),
    }
}

/// A cell as JSON.
async fn cell(v: HdbValue<'static>) -> Value {
    match v {
        HdbValue::NULL => Value::Null,
        HdbValue::TINYINT(n) => n.into(),
        HdbValue::SMALLINT(n) => n.into(),
        HdbValue::INT(n) => n.into(),
        HdbValue::BIGINT(n) => json_i64(n),
        HdbValue::DECIMAL(d) => d.to_string().into(),
        HdbValue::REAL(f) => json_f64(f64::from(f)),
        HdbValue::DOUBLE(f) => json_f64(f),
        HdbValue::BOOLEAN(b) => Value::Bool(b),
        HdbValue::STRING(s) => s.into(),
        HdbValue::STR(s) => s.into(),
        HdbValue::DBSTRING(b) => String::from_utf8_lossy(&b).into_owned().into(),
        HdbValue::BINARY(b) => json_bytes(&b),
        // WKB, whole: the map view reads it.
        HdbValue::GEOMETRY(b) | HdbValue::POINT(b) => json_spatial_bytes(&b),
        HdbValue::LONGDATE(d) => iso(&d.to_string()).into(),
        HdbValue::SECONDDATE(d) => iso(&d.to_string()).into(),
        HdbValue::DAYDATE(d) => d.to_string().into(),
        HdbValue::SECONDTIME(t) => t.to_string().into(),
        HdbValue::ASYNC_CLOB(mut c) => {
            let total = c.total_byte_length();
            let cap = lob_cap(total, TEXT_CAP);
            match c.read_slice(0, cap).await {
                Ok(s) => capped(s.data, total > u64::from(cap)).into(),
                Err(e) => format!("<{}>", message(&e)).into(),
            }
        }
        HdbValue::ASYNC_NCLOB(mut c) => {
            let total = c.total_char_length();
            let cap = lob_cap(total, TEXT_CAP);
            match c.read_slice(0, cap).await {
                Ok(s) => capped(s.data, total > u64::from(cap)).into(),
                Err(e) => format!("<{}>", message(&e)).into(),
            }
        }
        HdbValue::ASYNC_BLOB(mut b) => match b
            .read_slice(0, lob_cap(b.total_byte_length(), BLOB_CAP))
            .await
        {
            Ok(bytes) => json_bytes(&bytes),
            Err(e) => format!("<{}>", message(&e)).into(),
        },
        HdbValue::ARRAY(items) => {
            let mut arr = Vec::with_capacity(items.len());
            for i in items {
                arr.push(Box::pin(cell(i)).await);
            }
            Value::Array(arr).to_string().into()
        }
        other => other.to_string().into(),
    }
}

/// How much of a LOB of `total` to read: up to `cap` for the grid, all of
/// it for a sink's run ([`dbine_driver::values_whole`]), and for the value
/// viewer one more than its limit ([`dbine_driver::binary_cap`]: enough
/// to know the value goes on), never the whole of a bigger one.
fn lob_cap(total: u64, cap: u32) -> u32 {
    if dbine_driver::values_whole() {
        let total = match dbine_driver::binary_cap() {
            Some(limit) => total.min(limit as u64 + 1),
            None => total,
        };
        u32::try_from(total).unwrap_or(u32::MAX)
    } else {
        cap
    }
}

fn capped(mut s: String, more: bool) -> String {
    if more {
        s.push('…');
    }
    s
}

/// `2024-01-31T13:45:00.1230000` → `2024-01-31 13:45:00.123`.
fn iso(s: &str) -> String {
    let s = s.replacen('T', " ", 1);
    match s.split_once('.') {
        Some((head, frac)) => {
            let frac = frac.trim_end_matches('0');
            if frac.is_empty() {
                head.to_string()
            } else {
                format!("{head}.{frac}")
            }
        }
        None => s,
    }
}

/// `NVARCHAR(50)`, `DECIMAL(10,2)`… from SYS.TABLE_COLUMNS.
fn format_type(ty: &str, len: Option<i64>, scale: Option<i64>) -> String {
    match ty {
        "VARCHAR" | "NVARCHAR" | "CHAR" | "NCHAR" | "ALPHANUM" | "SHORTTEXT" | "VARBINARY"
        | "BINARY" => match len {
            Some(n) if n > 0 => format!("{ty}({n})"),
            _ => ty.to_string(),
        },
        "DECIMAL" => match (len, scale) {
            (Some(p), Some(s)) => format!("DECIMAL({p},{s})"),
            _ => "DECIMAL".to_string(),
        },
        // LENGTH is the dimension (0: any).
        vector::TYPE | vector::HALF => vector::type_name(ty, len),
        _ => ty.to_string(),
    }
}

#[cfg(test)]
mod tests {
    /// The foreign-key list's query (no HANA container: checked here): the
    /// search one standard string, its LIKE wildcards escaped with `!`.
    #[test]
    fn hana_lookup_sql_escapes_the_search() {
        use dbine_driver::lookup::{lookup_statement, LookupStyle};
        use dbine_driver::ParamValue;
        let style = LookupStyle::for_dialect(super::LOOKUP_DIALECT).unwrap();
        let s = lookup_statement(
            &style,
            "\"S\".\"dbine_lk_parent\"",
            &["id".into()],
            Some("nom'bre"),
            "a'b\"c\\d;e%f_g!h[i",
            500,
        )
        .unwrap();
        let text = s
            .literal_text(&|v| match v {
                ParamValue::Text(t) => {
                    Ok(dbine_driver::params::sql_string(super::LOOKUP_DIALECT, t))
                }
                _ => unreachable!(),
            })
            .unwrap();
        assert_eq!(
            text,
            "SELECT \"id\", \"nom'bre\" FROM \"S\".\"dbine_lk_parent\" WHERE LOWER(\"nom'bre\") LIKE LOWER('%a''b\"c\\d;e!%f!_g!!h[i%') ESCAPE '!' ORDER BY \"id\" LIMIT 50"
        );
    }

    /// Issue #240: a sink's run reads a LOB whole, the grid up to its cap.
    #[test]
    fn lobs_are_read_whole_for_a_sink() {
        assert_eq!(lob_cap(5_000_000, TEXT_CAP), TEXT_CAP);
        let _whole = dbine_driver::WholeValues::set(true);
        assert_eq!(lob_cap(5_000_000, TEXT_CAP), 5_000_000);
        assert_eq!(lob_cap(u64::MAX, BLOB_CAP), u32::MAX);
    }

    fn ready<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn a_blob_is_read_up_to_the_viewer_limit() {
        assert_eq!(
            ready(dbine_driver::values_up_to(10, async {
                lob_cap(5_000_000, BLOB_CAP)
            })),
            11
        );
        assert_eq!(
            ready(dbine_driver::values_up_to(10, async {
                lob_cap(4, BLOB_CAP)
            })),
            4
        );
    }

    #[test]
    fn cell_sql_is_quoted_and_escaped() {
        use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
        let r = hostile_request();
        let quote = schema::flavor().quote;
        let (st, pairs) = cell_statement(quote, &table_sql(quote, &r.table), &r).unwrap();
        assert_eq!(
            st.render(|i| key_literal(&r.types, &pairs[i].0, &pairs[i].1)),
            r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
        );
        let types = [ResultColumn::new("ID", "VARBINARY(16)")];
        assert_eq!(key_literal(&types, "ID", &Value::from("0x0A0B")), "X'0A0B'");
        assert_eq!(key_literal(&[], "ID", &Value::from("0x0A0B")), "'0x0A0B'");
    }

    #[test]
    fn whole_hex_writes_a_binary_column() {
        let d = drivers().remove(0);
        assert!(d.supports_cell_value() && d.writes_binary_hex());
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("S".into()),
            name: "T".into(),
        };
        let types = [
            ResultColumn::new("ID", "INTEGER"),
            ResultColumn::new("B", "BLOB"),
            ResultColumn::new("V", "VARBINARY(10)"),
            ResultColumn::new("C", "NVARCHAR(10)"),
        ];
        let change = dbine_driver::RowChange {
            key: vec![("ID".into(), Value::from(1))],
            set: vec![
                ("B".into(), Value::from("0x00FF")),
                ("V".into(), Value::from("0x00FF")),
                ("C".into(), Value::from("0x00FF")),
            ],
            ..Default::default()
        };
        assert_eq!(
            d.update_script_typed(&t, &[change], &types).unwrap(),
            r#"UPDATE "S"."T" SET "B" = X'00FF', "V" = X'00FF', "C" = '0x00FF' WHERE "ID" = 1;"#
        );
        let ins = d
            .insert_script_typed(
                &t,
                &types,
                &[vec![
                    Value::from(1),
                    Value::from("0x00FF"),
                    Value::Null,
                    Value::Null,
                ]],
            )
            .unwrap();
        assert!(ins.contains("(1, X'00FF', NULL, NULL)"), "{ins}");
    }

    use super::*;

    #[test]
    fn hana_syntax_is_257() {
        assert!(is_syntax(&ScriptError::new("x").with_code("257")));
        assert!(!is_syntax(&ScriptError::new("x").with_code("259")));
    }

    #[test]
    fn vectors_in_scripts_and_types() {
        let d = drivers().remove(0);
        assert!(d.capabilities().vectors);
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("APP".into()),
            name: "DOCS".into(),
        };
        let ins = d
            .insert_script(
                &t,
                &["ID".into(), "EMB".into()],
                &[vec![
                    serde_json::json!(1),
                    serde_json::json!([0.5, 1.0, -2.0]),
                ]],
            )
            .unwrap();
        assert_eq!(
            ins,
            "INSERT INTO \"APP\".\"DOCS\" (\"ID\", \"EMB\") VALUES (1, TO_REAL_VECTOR('[0.5,1,-2]'));"
        );
        let up = d
            .update_script(
                &t,
                &[dbine_driver::RowChange {
                    key: vec![("ID".into(), serde_json::json!(1))],
                    set: vec![("EMB".into(), serde_json::json!([1, 2, 3]))],
                    ..Default::default()
                }],
            )
            .unwrap();
        assert!(
            up.contains("SET \"EMB\" = TO_REAL_VECTOR('[1,2,3]')"),
            "{up}"
        );
        assert_eq!(
            format_type("REAL_VECTOR", Some(1536), None),
            "REAL_VECTOR(1536)"
        );
        assert_eq!(format_type("REAL_VECTOR", Some(0), None), "REAL_VECTOR");
    }

    #[test]
    fn typed_scripts_write_vectors_from_numbers_or_text() {
        use dbine_driver::{VectorElement, VectorMeta};
        let d = &drivers()[0];
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("APP".into()),
            name: "DOCS".into(),
        };
        let cols = [
            ResultColumn::new("ID", "INT"),
            // From a describe; from a result (its meta).
            ResultColumn::new("EMB", "REAL_VECTOR(3)"),
            ResultColumn::new("V2", "").with_vector(VectorMeta::dense(Some(2), VectorElement::F32)),
            ResultColumn::new("DOC", "NCLOB"),
            // HALF_VECTOR, by its type or by a half meta.
            ResultColumn::new("H", "HALF_VECTOR(2)"),
            ResultColumn::new("H2", "").with_vector(VectorMeta::dense(Some(2), VectorElement::F16)),
        ];
        let ins = d
            .insert_script_typed(
                &t,
                &cols,
                &[vec![
                    serde_json::json!(1),
                    // The grid's text: HANA doesn't cast a string to a vector.
                    serde_json::json!("[0.5,1,-2]"),
                    serde_json::json!([1.0, 2]),
                    serde_json::json!([1.0, 2]),
                    serde_json::json!(" [0.5, 1] "),
                    serde_json::json!([0.25, 2]),
                ]],
            )
            .unwrap();
        assert_eq!(
            ins,
            "INSERT INTO \"APP\".\"DOCS\" (\"ID\", \"EMB\", \"V2\", \"DOC\", \"H\", \"H2\") VALUES (1, TO_REAL_VECTOR('[0.5,1,-2]'), TO_REAL_VECTOR('[1,2]'), '[1.0,2]', TO_HALF_VECTOR('[0.5,1]'), TO_HALF_VECTOR('[0.25,2]'));"
        );
        // Text that isn't a vector stays a plain literal.
        let ins = d
            .insert_script_typed(
                &t,
                &cols[4..5],
                &[vec![serde_json::json!("x'); DROP TABLE DOCS; --")]],
            )
            .unwrap();
        assert_eq!(
            ins,
            "INSERT INTO \"APP\".\"DOCS\" (\"H\") VALUES ('x''); DROP TABLE DOCS; --');"
        );
        let up = d
            .update_script_typed(
                &t,
                &[dbine_driver::RowChange {
                    key: vec![("ID".into(), serde_json::json!(1))],
                    set: vec![
                        ("emb".into(), serde_json::json!("[1,2,3]")),
                        ("DOC".into(), Value::Null),
                    ],
                    ..Default::default()
                }],
                &cols,
            )
            .unwrap();
        assert_eq!(
            up,
            "UPDATE \"APP\".\"DOCS\" SET \"emb\" = TO_REAL_VECTOR('[1,2,3]'), \"DOC\" = NULL WHERE \"ID\" = 1;"
        );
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
    fn dates_are_iso() {
        assert_eq!(
            iso("2024-01-31T13:45:00.1230000"),
            "2024-01-31 13:45:00.123"
        );
        assert_eq!(iso("2024-01-31T13:45:00.0000000"), "2024-01-31 13:45:00");
        assert_eq!(iso("2024-01-31T13:45:00"), "2024-01-31 13:45:00");
    }

    #[test]
    fn types() {
        assert_eq!(format_type("NVARCHAR", Some(50), None), "NVARCHAR(50)");
        assert_eq!(format_type("DECIMAL", Some(10), Some(2)), "DECIMAL(10,2)");
        assert_eq!(format_type("DECIMAL", Some(34), None), "DECIMAL");
        assert_eq!(format_type("INTEGER", Some(10), Some(0)), "INTEGER");
    }

    #[test]
    fn connect_params() {
        let mut cfg = ConnectionConfig {
            host: "hana.local".into(),
            port: 39041,
            username: Some("SYSTEM".into()),
            password: Some("x".into()),
            ..Default::default()
        };
        let (p, _) = params(&cfg).unwrap();
        assert_eq!(p.addr(), "hana.local:39041");
        cfg.username = None;
        assert!(matches!(params(&cfg), Err(Error::AuthFailed(_))));
    }

    fn tls_cfg(encrypt: bool, trust: bool, options: &[(&str, &str)]) -> ConnectionConfig {
        ConnectionConfig {
            host: "hana.local".into(),
            username: Some("SYSTEM".into()),
            encrypt,
            trust_server_certificate: trust,
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    /// (TLS, certificates checked against): what the client is set to.
    fn tls_of(cfg: &ConnectionConfig) -> (bool, Option<Vec<ServerCerts>>) {
        let (p, _) = params(cfg).unwrap();
        (p.is_tls(), p.server_certs().cloned())
    }

    #[test]
    fn saved_connections_keep_their_tls() {
        let roots = Some(vec![ServerCerts::RootCertificates]);
        // [ff, ft, tf, tt] as before the native options.
        assert_eq!(tls_of(&tls_cfg(false, false, &[])), (false, None));
        assert_eq!(tls_of(&tls_cfg(false, true, &[])), (false, None));
        assert_eq!(tls_of(&tls_cfg(true, false, &[])), (true, roots));
        assert_eq!(tls_of(&tls_cfg(true, true, &[])), (true, None));
        let fields = info().fields;
        for (e, t, level) in [
            (false, false, TlsLevel::Off),
            (false, true, TlsLevel::Off),
            (true, false, TlsLevel::VerifyFull),
            (true, true, TlsLevel::Unverified),
        ] {
            assert_eq!(tls_cfg(e, t, &[]).tls_level(&fields), Some(level));
        }
    }

    #[test]
    fn new_connections_encrypt_and_verify() {
        let i = info();
        assert_eq!((i.tls, i.tls_port), (TlsSupport::Configurable, None));
        assert!(!i.fields.iter().any(Field::is_legacy_tls));
        // A new connection: the fields' defaults.
        let defaults: Vec<(&str, &str)> = i
            .fields
            .iter()
            .filter(|f| f.tls.is_some() && !f.default.is_empty())
            .map(|f| (f.key, f.default))
            .collect();
        let c = tls_cfg(false, false, &defaults);
        assert_eq!(c.tls_level(&i.fields), Some(TlsLevel::VerifyFull));
        assert_eq!(
            tls_of(&c),
            (true, Some(vec![ServerCerts::RootCertificates]))
        );
        // validateCertificate=false: no check; encrypt=false: plain.
        let c = tls_cfg(true, false, &[("validateCertificate", "false")]);
        assert_eq!(tls_of(&c), (true, None));
        let c = tls_cfg(true, false, &[(ENCRYPT, "false")]);
        assert_eq!(tls_of(&c), (false, None));
        // trustStore: its certificates (as DER files), instead of the public roots.
        let pem = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/tls/ca.pem");
        let c = tls_cfg(false, false, &[(ENCRYPT, "true"), ("trustStore", pem)]);
        let (p, guard) = params(&c).unwrap();
        let Some([ServerCerts::Directory(dir)]) = p.server_certs().map(Vec::as_slice) else {
            panic!("trustStore didn't become a single certificate folder")
        };
        assert!(p.is_tls());
        let dir = std::path::PathBuf::from(dir);
        assert_eq!(guard.as_ref().map(|g| g.path()), Some(dir.as_path()));
        let der = std::fs::read(dir.join("ca0.crt")).unwrap();
        // A DER certificate: a SEQUENCE.
        assert_eq!(der[0], 0x30);
        assert!(!dir.join("ca1.crt").exists());
        // A fresh, private folder each time, gone with the session.
        let (_, again) = params(&c).unwrap();
        assert_ne!(again.as_ref().map(|g| g.path()), Some(dir.as_path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        drop(guard);
        assert!(!dir.exists());
        let c = tls_cfg(
            false,
            false,
            &[(ENCRYPT, "true"), ("trustStore", "/nope.pem")],
        );
        assert!(params(&c).unwrap_err().to_string().contains("trustStore"));
    }

    #[test]
    fn pem_blocks_decode_to_der() {
        assert_eq!(base64_decode("TWFu\nTWE=").unwrap(), b"ManMa");
        assert_eq!(base64_decode("TQ==").unwrap(), b"M");
        assert!(base64_decode("@@").is_none());
        let pem = "junk\n-----BEGIN CERTIFICATE-----\nTWFu\n-----END CERTIFICATE-----\n\
                   -----BEGIN CERTIFICATE-----\nTWE=\n-----END CERTIFICATE-----\n";
        assert_eq!(pem_certificates(pem), vec![b"Man".to_vec(), b"Ma".to_vec()]);
        let empty =
            std::env::temp_dir().join(format!("dbine-hana-empty-{}.pem", std::process::id()));
        std::fs::write(
            &empty,
            "-----BEGIN PRIVATE KEY-----\nTWFu\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        let e = trust_store_dir(&empty.to_string_lossy())
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("no tiene certificados"), "{e}");
        let _ = std::fs::remove_file(empty);
    }

    #[test]
    fn tls_failures_name_the_option_to_change() {
        let untrusted = || Error::Connect("invalid peer certificate: UnknownIssuer".into());
        let on = tls_cfg(true, false, &[]);
        let Error::ConnectFailed(f) = tls_connect_err(&on, untrusted()) else {
            panic!()
        };
        assert_eq!(f.kind, ConnectFailureKind::TlsUntrusted);
        assert!(f.message.contains("trustStore") && f.message.contains("validateCertificate"));
        let mut t = on.clone();
        t.options
            .insert(TUNNEL_ORIGIN_HOST.into(), "hana.example.com".into());
        let Error::ConnectFailed(f) = tls_connect_err(&t, untrusted()) else {
            panic!()
        };
        assert!(f.message.contains("127.0.0.1"), "{}", f.message);
        let Error::ConnectFailed(f) =
            tls_connect_err(&on, Error::Connect("tls handshake eof".into()))
        else {
            panic!()
        };
        assert!(f.message.contains("desactivá encrypt"), "{}", f.message);
        // Plain connections, and other errors, unchanged.
        assert!(matches!(
            tls_connect_err(&tls_cfg(false, false, &[]), untrusted()),
            Error::Connect(_)
        ));
        assert!(matches!(
            tls_connect_err(&on, Error::Connect("[10] authentication failed".into())),
            Error::Connect(_)
        ));
    }

    #[test]
    fn statement_errors_are_placed_in_the_script() {
        let e = stmt_err(HdbError::Evaluation("x"), "select 1", 0);
        assert!(matches!(e, Error::Query(_)));
        let script = "select 1 from dummy;\nselect ñ from\n dummy x y";
        let start = script.find("select ñ").unwrap();
        let e = server_error(257, "sql syntax error", "42000", 24, false, script, start);
        assert_eq!(
            (e.code.as_deref(), e.sqlstate.as_deref()),
            (Some("257"), Some("42000"))
        );
        assert_eq!(e.offset, Some(script.rfind('y').unwrap()));
        assert_eq!(e.line, Some(3));
        let e = server_error(
            129,
            "transaction rolled back",
            "HY000",
            0,
            true,
            script,
            start,
        );
        assert_eq!(
            (e.sqlstate, e.offset, e.line, e.fatal),
            (None, Some(start), Some(2), true)
        );
    }

    #[test]
    fn browse_uses_limit() {
        assert_eq!(
            select_top(Quote::Double, Limit::Limit, Some("S"), "T", 5),
            "SELECT *\nFROM \"S\".\"T\"\nLIMIT 5"
        );
    }

    #[tokio::test]
    async fn cells() {
        assert_eq!(
            cell(HdbValue::BIGINT(i64::MAX)).await,
            serde_json::json!("9223372036854775807")
        );
        assert_eq!(
            cell(HdbValue::BINARY(vec![0xDE, 0xAD])).await,
            serde_json::json!("0xDEAD")
        );
        assert_eq!(cell(HdbValue::NULL).await, Value::Null);
    }

    #[test]
    fn info_is_complete() {
        let i = info();
        assert_eq!(i.id, "hana");
        assert_eq!(i.databases_label, "Esquemas");
        assert!(!i.has_schemas);
    }

    #[test]
    fn set_schema_is_recognised() {
        assert!(super::sets_schema("SET SCHEMA \"OTHER\""));
        assert!(super::sets_schema("/* c */ set\n  schema x"));
        assert!(!super::sets_schema(
            "SET TRANSACTION ISOLATION LEVEL READ COMMITTED"
        ));
        assert!(!super::sets_schema("SELECT 1 FROM DUMMY"));
    }
}
