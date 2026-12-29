//! Redis over RESP with the `redis` crate, and the servers that speak the
//! same protocol (Valkey, Dragonfly). A session is one multiplexed
//! connection to one logical database (`db0`…`db15`); keys are the
//! explorer's objects. Scripts are one command per line (see [`command`]),
//! and each reply becomes a table (see [`shape`]). Search indexes (`FT.*`)
//! are objects too, and vectors (in hashes under a search index, and Redis
//! 8's vector sets) show as their text (see [`vectors`]).

mod backup;
mod command;
mod ddl;
mod functions;
mod monitor;
mod permissions;
mod pinned;
mod processes;
mod profiler;
mod properties;
mod rename;
mod search;
mod security;
mod settings;
mod shape;
mod stats;
mod steps;
mod top_statements;
mod transfer;
mod value_search;
mod vector_search;
mod vectors;

use dbine_driver::keys::has_wildcards;
use dbine_driver::{
    async_trait, kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject,
    DdlParts, DesignerSpec, Driver, DriverInfo, Error, Family, Field, FieldKind, KeyEntry, KeyPage,
    KeyScan, KeySearch, KeySyntax, Language, MonitorSnapshot, ObjectKindInfo, ObjectRef,
    QueryOutcome, Result, ResultColumn, ScriptError, Session, TableSchema, TlsLevel, TlsSupport,
    TUNNEL_ORIGIN_HOST,
};
use redis::aio::MultiplexedConnection;
use redis::{
    AsyncConnectionConfig, ConnectionAddr, ErrorKind, IntoConnectionInfo, RedisConnectionInfo,
    RedisError, Value,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use steps::Step;

/// Keys `list_objects` returns at most (SCAN stops there); the explorer
/// searches with `scan_keys` instead.
const MAX_KEYS: usize = 5000;
const SCAN_COUNT: usize = 1000;
/// Keys one page of a key search looks at, at most: a selective pattern
/// over millions of keys comes back with what it found so far and a cursor.
const SCAN_BUDGET: u64 = 50_000;
/// Types the key search filters by, as the explorer names them.
const KEY_TYPES: &[&str] = &[
    "string",
    "hash",
    "list",
    "set",
    "zset",
    "stream",
    "json",
    "vectorset",
];

/// How long the session trusts the search indexes it read (other clients
/// create and drop them too); its own `FT.CREATE`s read them again at once.
const FT_TTL: Duration = Duration::from_secs(30);

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    ["redis", "valkey", "dragonfly"]
        .into_iter()
        .zip(["Redis", "Valkey", "Dragonfly"])
        .map(|(id, name)| {
            Arc::new(RedisDriver {
                info: info(id, name),
                server: vectors::Server::of(id),
                known: vectors::Shared::default(),
            }) as Arc<dyn Driver>
        })
        .collect()
}

fn info(id: &'static str, name: &'static str) -> DriverInfo {
    DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id,
        name,
        family: Family::KeyValue,
        language: Language::Redis,
        dialect: "",
        default_port: 6379,
        fields: vec![
            Field::host(),
            Field::port().placeholder("6379"),
            Field::new("database", "Base de datos", FieldKind::Number)
                .placeholder("0")
                .help("Índice de la base lógica (0–15 en una instalación estándar)."),
            Field::username().help("Solo con ACL (Redis 6 o superior); vacío = default."),
            Field::password(),
            tls_field(),
            insecure_field(),
            cacert_field(),
            Field::read_only(),
        ],
        databases_label: "Bases de datos",
        has_schemas: false,
        // Keys first: the explorer searches them. Search indexes (FT.*),
        // with their fields as columns and their FT.CREATE as source.
        object_kinds: vec![
            ObjectKindInfo::new(kinds::KEY, "Claves", true, true, true),
            ObjectKindInfo::new(kinds::INDEX, "Índices de búsqueda", true, true, true),
        ],
    }
}

pub struct RedisDriver {
    info: DriverInfo,
    server: vectors::Server,
    /// What the sessions read of the server's vectors, for the scripts
    /// (which run without one).
    known: vectors::Shared,
}

impl RedisDriver {
    fn known(&self) -> std::sync::MutexGuard<'_, vectors::Known> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `--tls` (a `rediss://` URL), as a checkbox.
fn tls_field() -> Field {
    Field::tls_switch(
        "tls",
        "tls",
        TlsLevel::VerifyFull,
        TlsLevel::Off,
        true,
        ["false", "false", "true", "true"],
    )
    .help("Cifra la conexión (rediss://) y verifica el certificado del servidor.")
}

/// `--insecure`.
fn insecure_field() -> Field {
    Field::tls_skip_verify(
        "insecure",
        "insecure",
        false,
        ["false", "false", "false", "true"],
    )
    .help("No verifica el certificado del servidor (autofirmado, otro nombre): la conexión queda expuesta a una suplantación. Por un túnel SSH el certificado se verifica contra 127.0.0.1, porque el cliente de Redis no permite indicar el nombre real del servidor.")
}

/// `--cacert`.
fn cacert_field() -> Field {
    Field::tls_ca_file("cacert", "cacert")
        .help("Archivo PEM con la CA que firmó el certificado del servidor; vacío = las autoridades públicas habituales.")
}

/// Where to connect (plain TCP, or TLS with its verification), and the CA
/// file's PEM when one is set.
fn address(
    cfg: &ConnectionConfig,
    host: String,
    port: u16,
) -> Result<(ConnectionAddr, Option<Vec<u8>>)> {
    if cfg.tls_value(&tls_field()) != Some("true") {
        return Ok((ConnectionAddr::Tcp(host, port), None));
    }
    let skip = insecure_field();
    let insecure = cfg.tls_value(&skip).is_some_and(|v| skip.tls_skips(v));
    let ca = match cfg.tls_value(&cacert_field()) {
        Some(path) => Some(std::fs::read(path).map_err(|e| {
            Error::Connect(format!("no se pudo leer el archivo de cacert {path}: {e}"))
        })?),
        None => None,
    };
    let addr = ConnectionAddr::TcpTls {
        host,
        port,
        insecure,
        tls_params: None,
    };
    Ok((addr, ca))
}

/// A failed connect, with what to change when TLS is why (see
/// [`connect_err`]).
fn connect_failure(cfg: &ConnectionConfig, e: RedisError) -> Error {
    let base = connect_err(e);
    let Error::Connect(text) = &base else {
        return base;
    };
    let mut f = dbine_driver::ConnectFailure::from_message(text.clone());
    let tunnel = cfg.option(TUNNEL_ORIGIN_HOST).is_some();
    f.message = match f.kind {
        dbine_driver::ConnectFailureKind::TlsUntrusted if tunnel => format!(
            "Por un túnel SSH, Redis verifica el certificado contra 127.0.0.1 y no contra el nombre real del servidor: usá un certificado que incluya 127.0.0.1 o activá insecure ({})",
            f.message
        ),
        dbine_driver::ConnectFailureKind::TlsUntrusted => format!(
            "No se pudo verificar el certificado del servidor: indicá la CA en cacert o activá insecure ({})",
            f.message
        ),
        k if k.is_tls() => format!(
            "Falló la conexión TLS: si el servidor no tiene TLS, desactivá tls ({})",
            f.message
        ),
        _ => return base,
    };
    Error::ConnectFailed(Box::new(f))
}

/// `db3`, `3` or empty (= 0).
fn db_index(name: &str) -> Result<i64> {
    let n = name.trim();
    let n = n.strip_prefix("db").unwrap_or(n);
    if n.is_empty() {
        return Ok(0);
    }
    n.parse()
        .map_err(|_| Error::Connect(format!("'{name}' no es una base de Redis (db0, db1…)")))
}

#[async_trait]
impl Driver for RedisDriver {
    /// A hash field's or stream entry's binary value the grid cut at 1
    /// KiB, read whole by its row's key (see [`ddl::cell_command`]).
    fn supports_cell_value(&self) -> bool {
        true
    }

    fn info(&self) -> &DriverInfo {
        &self.info
    }

    /// One command per line, the ones `execute` numbers (see
    /// [`command::split`]): MULTI, each queued command and EXEC are units of
    /// their own.
    fn split_script(&self, text: &str) -> Vec<dbine_driver::ScriptStatement> {
        command::split(text)
    }

    /// As redis-cli with a piped script: a failed command doesn't stop the script (the tab's
    /// toggle overrides it).
    fn script_defaults(&self) -> dbine_driver::ScriptDefaults {
        dbine_driver::ScriptDefaults {
            continue_on_error: true,
            ..dbine_driver::ScriptDefaults::for_language(self.info().language)
        }
    }

    /// Redis' databases are a fixed, numbered set (`databases` in the
    /// config): they aren't created or dropped (FLUSHDB empties one, from
    /// the console). Keys have no relations. Clients are listed with
    /// `CLIENT LIST`, closed with `CLIENT KILL` and a blocking command is
    /// cancelled with `CLIENT UNBLOCK`, which Dragonfly lacks (see
    /// [`processes`]).
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            create_database: false,
            drop_database: false,
            foreign_keys: false,
            monitor: true,
            top_statements: Some(top_statements::SUPPORT),
            kill_session: true,
            processes: true,
            cancel_query: self.info.id != "dragonfly",
            database_properties: true,
            // Vector fields of search indexes (all three), vector sets (Redis 8).
            vectors: true,
            // INFO server, CONFIG GET *, MODULE LIST (see `settings`).
            server_settings: true,
            ..Default::default()
        }
    }

    /// `CONFIG SET` + `CONFIG REWRITE`, `MODULE UNLOAD` (see `settings`).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(self.info.id == "dragonfly", changes)
    }

    fn supports_profiler(&self) -> bool {
        true
    }

    /// Pipelined `HSET`s (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// By key, one `EVAL` per row that checks `EXISTS` and writes (see
    /// [`transfer::write`]). No replace: a target is keys under a prefix.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        use dbine_driver::WriteMode;
        vec![
            WriteMode::Insert,
            WriteMode::Update,
            WriteMode::Upsert,
            WriteMode::InsertNew,
        ]
    }

    /// ACL users (Redis 6+, Valkey, Dragonfly): no roles.
    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(security::spec())
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        security::script(action)
    }

    /// An RDB snapshot of the whole server (BGSAVE / SAVE).
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action)
    }

    fn key_search(&self) -> Option<KeySearch> {
        Some(KeySearch {
            syntax: KeySyntax::Glob,
            separator: ":",
            types: KEY_TYPES.to_vec(),
            case_sensitive: true,
        })
    }

    /// "Comparar esquemas" applies the search indexes' changes (see
    /// [`Driver::sync_script`]); keys are data, with no schema to sync.
    fn supports_schema_sync_for(&self, kind: &str) -> bool {
        kind == kinds::INDEX
    }

    /// Keys are data, not tables: the only schema is the search indexes
    /// (see [`Session::database_schema`]), made again when they change
    /// (`FT.DROPINDEX` keeps the documents, `FT.CREATE` indexes them).
    /// `supports_schema_sync` stays off: the app offers "Modificar…" on
    /// the designer's kind (keys) with it, and keys can't be altered;
    /// [`Driver::supports_schema_sync_for`] says it per kind.
    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        use dbine_driver::TableChange as C;
        let only = |t: &TableSchema| t.kind == kinds::INDEX;
        if !changes.iter().all(|c| match c {
            C::Create { table } | C::Drop { table } => only(table),
            C::Alter { old, new } => only(old) && only(new),
        }) {
            return Err(Error::Unsupported("Redis no tiene esquema: las keys son datos (no tablas con columnas), así que no hay cambios de esquema que aplicar; para llevar keys de una base a otra usá la copia de datos o la exportación".into()));
        }
        let ddl = |t: &TableSchema, drop: bool, create: bool| {
            ddl::table_ddl(
                t,
                DdlParts {
                    drop,
                    create,
                    ..Default::default()
                },
                self.server,
            )
        };
        let mut statements = Vec::new();
        let mut warnings = Vec::new();
        for c in changes {
            let s = match c {
                C::Create { table } => ddl(table, false, true)?,
                C::Drop { table } => {
                    warnings.push(format!(
                        "Se borra el índice de búsqueda {}; sus documentos quedan.",
                        table.name
                    ));
                    ddl(table, true, false)?
                }
                C::Alter { old, new } => {
                    if ddl(old, false, true)? == ddl(new, false, true)? {
                        continue;
                    }
                    warnings.push(format!(
                        "El índice de búsqueda {} se crea de nuevo: Redis no cambia sus campos; vuelve a indexar sus documentos.",
                        new.name
                    ));
                    ddl(old, true, false)? + &ddl(new, false, true)?
                }
            };
            statements.extend(s.lines().map(str::to_string));
        }
        Ok(dbine_driver::SyncScript {
            statements,
            warnings,
        })
    }

    /// Keys, with `RENAMENX` (see [`rename`]).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer(self.info.id))
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        ddl::templates(self.server)
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        ddl::table_ddl(table, parts, self.server)
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        ddl::insert_script(target, columns, rows, &self.known(), &Default::default())
    }

    /// A vector's blob type comes from the column's type when Redis spells
    /// it (`VECTOR(3, FLOAT16)`), not from what DBine read of the open
    /// servers (see [`ddl::insert_script`]).
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let types = vectors::Types::of(columns);
        ddl::insert_script(target, &names, rows, &self.known(), &types)
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        ddl::update_script(target, changes, &self.known(), &Default::default())
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        ddl::update_script(target, changes, &self.known(), &vectors::Types::of(types))
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        ddl::delete_script(target, keys)
    }

    /// KNN in a search index, `VSIM` in a vector set (see
    /// [`vector_search`]).
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(vector_search::spec(self.server))
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        vector_search::search(self.server, &self.known(), target, req)
    }

    /// Redis commands read whole keys (a string, a hash, a list…): nothing
    /// to filter by column on the server.
    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        if filters.is_empty() {
            return Ok(browse.to_string());
        }
        Err(Error::Unsupported(
            "Redis lee claves enteras: no filtra por columna en el servidor".into(),
        ))
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let db = db_index(database.filter(|d| !d.is_empty()).unwrap_or(&cfg.database))?;
        let host = if cfg.host.trim().is_empty() {
            "localhost".to_string()
        } else {
            cfg.host.trim().to_string()
        };
        let port = cfg.port_or(6379);
        // What the scripts know of this server's vectors is kept under it.
        let server_id = format!("{host}:{port}");
        // redis' rustls needs a process-wide crypto provider when more
        // than one is compiled in; a second install is a no-op error.
        dbine_tls::install_default_provider();
        let (mut addr, ca) = address(cfg, host.clone(), port)?;
        let mut redis_info = RedisConnectionInfo::default().set_db(db);
        if let Some(u) = cfg.username.as_deref().filter(|u| !u.is_empty()) {
            redis_info = redis_info.set_username(u);
        }
        if let Some(p) = cfg.password.as_deref().filter(|p| !p.is_empty()) {
            redis_info = redis_info.set_password(p);
        }
        // `insecure`: DBine opens the TLS connections itself and pins the
        // certificate (pinned.rs); redis' client, used only for its
        // settings then, would verify fully.
        let pinned = match &mut addr {
            ConnectionAddr::TcpTls { insecure, .. } if *insecure => {
                *insecure = false;
                Some(pinned::Pinned::new(
                    host,
                    port,
                    cfg.tls_server_name(),
                    dbine_tls::pin_of(cfg),
                    redis_info.clone(),
                )?)
            }
            _ => None,
        };
        let conn_info = addr
            .into_connection_info()
            .map_err(connect_err)?
            .set_redis_settings(redis_info);
        let client = match ca {
            // Only this CA is trusted, as `redis-cli --cacert`.
            Some(pem) => redis::Client::build_with_tls(
                conn_info,
                redis::TlsCertificates {
                    client_tls: None,
                    root_cert: Some(pem),
                },
            ),
            None => redis::Client::open(conn_info),
        }
        .map_err(connect_err)?;
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(15)))
            .set_response_timeout(Some(Duration::from_secs(300)));
        let conn = tokio::time::timeout(Duration::from_secs(20), async {
            match &pinned {
                Some(p) => p.connect(config).await,
                None => {
                    client
                        .get_multiplexed_async_connection_with_config(&config)
                        .await
                }
            }
        })
        .await
        .map_err(|_| Error::Connect("tiempo de espera agotado".into()))?
        .map_err(|e| {
            let e = connect_failure(cfg, e);
            match &pinned {
                Some(p) => p.watch.explain(e),
                None => e,
            }
        })?;
        Ok(Box::new(RedisSession {
            conn,
            client,
            pinned,
            db,
            read_only: cfg.read_only,
            types: HashMap::new(),
            profiler: None,
            scan_type: true,
            multi: false,
            queued: 0,
            queued_db: None,
            server: self.server,
            known: {
                self.known().attach(&server_id);
                self.known.clone()
            },
            server_id,
            ft: None,
            vrange: None,
            commands: None,
        }))
    }
}

fn is_auth(e: &RedisError) -> bool {
    e.kind() == ErrorKind::AuthenticationFailed
        || matches!(e.code(), Some("WRONGPASS" | "NOAUTH" | "NOPERM"))
}

fn connect_err(e: RedisError) -> Error {
    if is_auth(&e) {
        Error::AuthFailed(e.to_string())
    } else {
        Error::Connect(e.to_string())
    }
}

/// Servers without ACLs (Redis before 6, services that disable the
/// command) refuse `ACL …`.
fn no_acl(e: Error) -> Error {
    match e {
        Error::Query(m) if m.contains("unknown command") || m.contains("ERR unknown") => Error::Unsupported(format!(
            "Este servidor no tiene ACL (Redis 6 o superior) o no permite el comando ACL: no hay usuarios que administrar ({m})."
        )),
        other => other,
    }
}

/// A command the server refused, with its error code (`ERR`, `WRONGTYPE`…).
fn command_err(e: RedisError) -> Error {
    let code = e.code().map(str::to_string);
    match err(e) {
        Error::Query(m) => {
            let mut se = ScriptError::new(m);
            if let Some(c) = code {
                se = se.with_code(c);
            }
            Error::Statement(Box::new(se))
        }
        other => other,
    }
}

pub(crate) fn err(e: RedisError) -> Error {
    if is_auth(&e) {
        Error::AuthFailed(e.to_string())
    } else if e.is_io_error() || e.is_connection_refusal() || e.is_timeout() {
        Error::Connect(e.to_string())
    } else {
        Error::Query(e.to_string())
    }
}

pub struct RedisSession {
    conn: MultiplexedConnection,
    /// For the profiler's own `MONITOR` connection.
    client: redis::Client,
    /// `insecure`: the connections DBine opens itself, pinned.
    pinned: Option<pinned::Pinned>,
    db: i64,
    read_only: bool,
    /// Key types seen by `list_objects`/`columns`: `browse_query` is sync
    /// and the right read command depends on the type.
    types: HashMap<String, String>,
    /// The running profiler, if any.
    profiler: Option<profiler::State>,
    /// The server takes `SCAN … TYPE` (Redis 6+); when it refuses, the key
    /// search filters by type itself.
    scan_type: bool,
    /// A `MULTI` is open: commands are queued until `EXEC` / `DISCARD`.
    multi: bool,
    /// Commands queued in the open `MULTI`.
    queued: usize,
    /// The last `SELECT` queued in the open `MULTI` (its place in the
    /// queue and the database): it only switches at `EXEC`.
    queued_db: Option<(usize, i64)>,
    server: vectors::Server,
    /// The driver's [`vectors::Known`], filled as indexes and vector sets
    /// are read.
    known: vectors::Shared,
    /// The server, as [`vectors::Known`] keeps it (`host:port`).
    server_id: String,
    /// The database's search indexes as last read (see [`FT_TTL`]).
    ft: Option<(std::time::Instant, Vec<vectors::FtIndex>)>,
    /// The server has `VRANGE` (Redis 8.4+), for browsing a vector set in
    /// order; `None`: not asked yet.
    vrange: Option<bool>,
    /// The server's command table, for a production run's changes: `None`
    /// not read yet, `Some(None)` the server refused `COMMAND`.
    commands: Option<Option<command::ServerCommands>>,
}

impl Drop for RedisSession {
    fn drop(&mut self) {
        self.known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .detach(&self.server_id);
    }
}

impl RedisSession {
    async fn run(&mut self, args: &[&[u8]]) -> Result<Value> {
        self.send(args).await.map_err(err)
    }

    async fn send(&mut self, args: &[&[u8]]) -> std::result::Result<Value, RedisError> {
        let mut c = redis::cmd(&String::from_utf8_lossy(args[0]));
        for a in &args[1..] {
            c.arg(*a);
        }
        c.query_async(&mut self.conn).await
    }

    /// The server's reply as it came: only an error reply as a whole is an
    /// `Err` (`query_async` also fails on an error nested in an array, as
    /// one command of an `EXEC`).
    async fn send_raw(&mut self, args: &[&[u8]]) -> std::result::Result<Value, RedisError> {
        use redis::aio::ConnectionLike;
        let mut c = redis::cmd(&String::from_utf8_lossy(args[0]));
        for a in &args[1..] {
            c.arg(*a);
        }
        match self.conn.req_packed_command(&c).await? {
            Value::ServerError(e) => Err(e.into()),
            v => Ok(v),
        }
    }

    /// One editor command into `out`.
    async fn command(
        &mut self,
        cmd: &[Vec<u8>],
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let name = String::from_utf8_lossy(&cmd[0]).to_ascii_uppercase();
        if command::is_streaming(&name) {
            return Err(Error::Unsupported(format!(
                "El editor no admite {name}: deja la conexión ocupada."
            )));
        }
        let args: Vec<&[u8]> = cmd.iter().map(Vec::as_slice).collect();
        let reply = self
            .send_raw(&args)
            .await
            .map_err(command_err)
            .map_err(|e| {
                // A refused index that asked for a vector type or algorithm
                // not every version has: say which, and since when.
                match (name.as_str(), e) {
                    ("FT.CREATE" | "FT.ALTER", Error::Statement(mut se)) => {
                        if let Some(h) = vectors::create_hint(cmd, self.server) {
                            se.message = format!("{} ({h})", se.message.trim_end());
                        }
                        Error::Statement(se)
                    }
                    (_, e) => e,
                }
            });
        // A refused command inside MULTI makes EXEC fail (EXECABORT): the
        // transaction is over either way.
        let was_multi = self.multi;
        let mut switch_to = None;
        match (name.as_str(), &reply) {
            ("MULTI", Ok(_)) => {
                self.multi = true;
                self.queued = 0;
                self.queued_db = None;
            }
            ("EXEC" | "DISCARD", _) => {
                self.multi = false;
                // EXEC switches to the last queued SELECT that didn't fail.
                if let (Some((at, db)), "EXEC", Ok(Value::Array(items))) =
                    (self.queued_db.take(), name.as_str(), &reply)
                {
                    if !matches!(items.get(at), Some(Value::ServerError(_))) {
                        switch_to = Some(db);
                    }
                }
            }
            _ => {}
        }
        let reply = reply?;
        let select = (name == "SELECT")
            .then(|| {
                cmd.get(1)
                    .and_then(|d| std::str::from_utf8(d).ok()?.parse::<i64>().ok())
            })
            .flatten();
        if was_multi && self.multi && name != "MULTI" {
            if let Some(db) = select {
                self.queued_db = Some((self.queued, db));
            }
            self.queued += 1;
        } else if let Some(db) = select {
            switch_to = Some(db);
        }
        if let Some(db) = switch_to {
            self.db = db;
            self.types.clear();
            // The tab's database selector follows it.
            out.database = Some(format!("db{db}"));
        }
        if name == "EXEC" {
            // As redis-cli: a command that failed inside the transaction is
            // an error line of the reply; the others were applied.
            if let Value::Array(items) = &reply {
                let failed = items
                    .iter()
                    .filter(|v| matches!(v, Value::ServerError(_)))
                    .count();
                if failed > 0 {
                    out.warning(format!(
                        "EXEC: {failed} de {} comandos de la transacción fallaron; los demás se aplicaron.",
                        items.len()
                    ));
                }
            }
        }
        self.ft_after(&name, cmd).await;
        let table = match self.vector_table(&name, cmd, &reply, max_rows).await {
            Some(t) => t,
            None => shape::shape(cmd, reply),
        };
        out.begin_result(
            table
                .columns
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let col = ResultColumn::new(
                        c.clone(),
                        table.types.get(i).cloned().unwrap_or_default(),
                    );
                    match table.vectors.get(i).cloned().flatten() {
                        Some(m) => col.with_vector(m),
                        None => col,
                    }
                })
                .collect(),
        );
        if let Some(m) = table.message {
            out.info(m);
        }
        for row in table.rows {
            out.push_row(row, max_rows);
        }
        for _ in 0..table.left_out {
            out.count_row();
        }
        if let Some(why) = table.partial {
            // The server's own most: the total is only what came back.
            if let Some(r) = out.results.last_mut() {
                r.truncated = true;
                r.total_exact = false;
            }
            out.warning(why);
        }
        Ok(())
    }

    async fn key_type(&mut self, key: &str) -> Result<String> {
        let t = shape::text_of(&self.run(&[b"TYPE", key.as_bytes()]).await?);
        if t != "none" {
            self.types.insert(key.to_string(), t.clone());
        }
        Ok(t)
    }

    /// A number from a command, or `None` when the server refuses it
    /// (commands renamed or disabled on managed services).
    async fn int(&mut self, args: &[&[u8]]) -> Option<i64> {
        match self.run(args).await.ok()? {
            Value::Int(i) => Some(i),
            _ => None,
        }
    }
}

fn col(name: &str, data_type: &str, primary_key: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: data_type.into(),
        nullable: false,
        primary_key,
        auto_increment: false,
        default_value: None,
    }
}

/// A type as `TYPE` / `SCAN … TYPE` name it, from the explorer's name.
fn server_type(t: &str) -> &str {
    match t {
        "json" => "ReJSON-RL",
        "timeseries" => "TSDB-TYPE",
        other => other,
    }
}

/// Redis' name for a type (`TYPE`), as the explorer shows it.
fn type_label(t: &str) -> &str {
    match t {
        "ReJSON-RL" => "json",
        "TSDB-TYPE" => "timeseries",
        other => other,
    }
}

#[async_trait]
impl Session for RedisSession {
    /// The commands that don't only read. The server's command table is
    /// read once per session, never inside an open `MULTI` (the server
    /// would queue `COMMAND` into the user's transaction): until then, the
    /// built-in list.
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        if self.commands.is_none() && !self.multi {
            let table = self
                .run(&[b"COMMAND"])
                .await
                .ok()
                .map(|r| functions::server_commands(&r));
            self.commands = Some(table);
        }
        let table = self.commands.as_ref().and_then(Option::as_ref);
        Ok(command::changes(text, table))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.pinned.as_ref()?.seen()
    }
    /// One row's value by its key (a hash field, a stream entry; see
    /// [`ddl::cell_command`]), converted up to the viewer's limit. A hash
    /// answers nil for a field no longer there: not found. Another type's
    /// rows have no key of their own: the error names the key's type as
    /// `TYPE` gives it, and a key that's gone is not found.
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        let Some(text) = ddl::cell_command(&req.table, &req.key)? else {
            return match self.key_type(&req.table.name).await?.as_str() {
                "none" => Ok(dbine_driver::CellValue::default()),
                kind => Err(ddl::no_row_key(kind)),
            };
        };
        let v = dbine_driver::cell::read_cell(self, &text, &req.column, req.max_bytes).await?;
        Ok(if v.value.is_null() {
            dbine_driver::CellValue::default()
        } else {
            v
        })
    }

    async fn server_version(&mut self) -> Result<String> {
        let text = shape::text_of(&self.run(&[b"INFO", b"server"]).await?);
        let field = |k: &str| {
            text.lines().find_map(|l| {
                l.trim()
                    .strip_prefix(k)
                    .and_then(|r| r.strip_prefix(':'))
                    .map(str::to_string)
            })
        };
        Ok(if let Some(v) = field("valkey_version") {
            format!("Valkey {v}")
        } else if let Some(v) = field("dragonfly_version") {
            format!("Dragonfly {}", v.trim_start_matches("df-v"))
        } else {
            let mode = field("redis_mode")
                .filter(|m| m != "standalone")
                .map(|m| format!(" ({m})"))
                .unwrap_or_default();
            format!("Redis {}{mode}", field("redis_version").unwrap_or_default())
        })
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let n = match self.run(&[b"CONFIG", b"GET", b"databases"]).await {
            Ok(v) => {
                let t = shape::shape(&[b"CONFIG".to_vec(), b"GET".to_vec()], v);
                t.rows
                    .first()
                    .and_then(|r| r.get(1))
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(16)
            }
            Err(_) => 16,
        };
        let n = n.clamp(1, 1024).max(self.db as usize + 1);
        Ok((0..n).map(|i| format!("db{i}")).collect())
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut cursor = String::from("0");
        loop {
            let reply = self
                .run(&[
                    b"SCAN",
                    cursor.as_bytes(),
                    b"COUNT",
                    SCAN_COUNT.to_string().as_bytes(),
                ])
                .await?;
            let Value::Array(mut parts) = reply else {
                break;
            };
            if parts.len() != 2 {
                break;
            }
            let batch = parts.pop().expect("two parts");
            cursor = shape::text_of(&parts[0]);
            if let Value::Array(items) = batch {
                keys.extend(items.into_iter().filter_map(|k| match k {
                    Value::BulkString(b) => Some(b),
                    _ => None,
                }));
            }
            if cursor == "0" || keys.len() >= MAX_KEYS {
                break;
            }
        }
        keys.sort();
        keys.dedup();
        keys.truncate(MAX_KEYS);

        // Every key's type in one round trip, for `browse_query`.
        let mut pipe = redis::pipe();
        for k in &keys {
            pipe.cmd("TYPE").arg(k.as_slice());
        }
        let types: Vec<Value> = if keys.is_empty() {
            Vec::new()
        } else {
            pipe.query_async(&mut self.conn).await.map_err(err)?
        };
        self.types.clear();
        let mut out = Vec::with_capacity(keys.len());
        for (k, t) in keys.into_iter().zip(types) {
            let name = String::from_utf8_lossy(&k).into_owned();
            self.types.insert(name.clone(), shape::text_of(&t));
            out.push(DbObject {
                kind: kinds::KEY.into(),
                schema: None,
                name,
                parent: None,
            });
        }
        // The search indexes, read now.
        self.ft = None;
        for ix in self.ft_indexes().await {
            out.push(DbObject {
                kind: kinds::INDEX.into(),
                schema: None,
                name: ix.name,
                parent: None,
            });
        }
        Ok(out)
    }

    /// The values of the strings and hashes the key pattern finds (see
    /// [`value_search`]); `None` for one table: keys are the whole search.
    async fn search_values(
        &mut self,
        search: &dbine_driver::value_search::ValueSearch,
    ) -> Result<Option<dbine_driver::value_search::ValueSearchReport>> {
        if search.table.is_some() {
            return Ok(None);
        }
        value_search::scan_values(self, search).await.map(Some)
    }

    async fn scan_keys(&mut self, scan: &KeyScan) -> Result<KeyPage> {
        let text = scan.pattern.trim();
        let literal = !text.is_empty() && !has_wildcards(text);
        // Plain text finds the keys that contain it; wildcards go as typed.
        let pattern = value_search::scan_pattern(text);
        let want = scan.count.clamp(1, 5000) as usize;
        let wanted_type = scan
            .key_type
            .as_deref()
            .filter(|t| !t.is_empty())
            .map(server_type);
        let first = scan.cursor.is_none();
        let mut cursor = scan.cursor.clone().unwrap_or_else(|| "0".into());
        let mut names: Vec<Vec<u8>> = Vec::new();
        // The exact key first, when there is one.
        if first && literal && self.int(&[b"EXISTS", text.as_bytes()]).await == Some(1) {
            names.push(text.as_bytes().to_vec());
        }
        let count = SCAN_COUNT.to_string();
        let mut scanned = 0u64;
        loop {
            let mut args: Vec<&[u8]> = vec![
                b"SCAN",
                cursor.as_bytes(),
                b"MATCH",
                pattern.as_bytes(),
                b"COUNT",
                count.as_bytes(),
            ];
            let by_server = wanted_type.filter(|_| self.scan_type);
            if let Some(t) = by_server {
                args.extend([b"TYPE".as_slice(), t.as_bytes()]);
            }
            let reply = match self.run(&args).await {
                // Before Redis 6 SCAN has no TYPE: filter here instead.
                Err(Error::Query(_)) if by_server.is_some() => {
                    self.scan_type = false;
                    continue;
                }
                r => r?,
            };
            let Value::Array(mut parts) = reply else {
                break;
            };
            if parts.len() != 2 {
                break;
            }
            let batch = parts.pop().expect("two parts");
            cursor = shape::text_of(&parts[0]);
            scanned += SCAN_COUNT as u64;
            if let Value::Array(items) = batch {
                names.extend(items.into_iter().filter_map(|k| match k {
                    Value::BulkString(b) => Some(b),
                    _ => None,
                }));
            }
            if cursor == "0" || names.len() >= want || scanned >= SCAN_BUDGET {
                break;
            }
        }
        // SCAN may repeat a key; keep the first time it came.
        let mut seen = std::collections::HashSet::new();
        names.retain(|k| seen.insert(k.clone()));

        // Every key's type and time to live in one round trip.
        let mut pipe = redis::pipe();
        for k in &names {
            pipe.cmd("TYPE")
                .arg(k.as_slice())
                .cmd("PTTL")
                .arg(k.as_slice());
        }
        let meta: Vec<Value> = if names.is_empty() {
            Vec::new()
        } else {
            pipe.query_async(&mut self.conn).await.map_err(err)?
        };
        let mut keys = Vec::with_capacity(names.len());
        for (k, m) in names.into_iter().zip(meta.chunks(2)) {
            let t = shape::text_of(&m[0]);
            if t == "none" || wanted_type.is_some_and(|w| w != t) {
                continue;
            }
            let name = String::from_utf8_lossy(&k).into_owned();
            self.types.insert(name.clone(), t.clone());
            let ttl_ms = match m.get(1) {
                Some(Value::Int(ms)) if *ms >= 0 => Some(*ms),
                _ => None,
            };
            keys.push(KeyEntry {
                name,
                key_type: Some(type_label(&t).to_string()),
                ttl_ms,
            });
        }
        // A vector set is browsed in order with VRANGE where the server has it.
        if keys
            .iter()
            .any(|k| k.key_type.as_deref() == Some("vectorset"))
        {
            self.has_vrange().await;
        }
        let total = if first {
            self.int(&[b"DBSIZE"]).await.map(|n| n.max(0) as u64)
        } else {
            None
        };
        Ok(KeyPage {
            keys,
            cursor: (cursor != "0").then_some(cursor),
            total,
            scanned,
        })
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        // A search index: the document's key, then its fields.
        if obj.kind == kinds::INDEX {
            let Some(ix) = self.ft_index(&obj.name).await else {
                return Ok(Vec::new());
            };
            return Ok(vectors::index_columns(&ix)
                .into_iter()
                .enumerate()
                .map(|(i, (name, data_type))| ColumnInfo {
                    nullable: i > 0,
                    ..col(&name, &data_type, i == 0)
                })
                .collect());
        }
        let t = self.key_type(&obj.name).await?;
        Ok(match t.as_str() {
            "vectorset" => {
                self.has_vrange().await;
                let (dims, _) = self.vset_shape(obj.name.as_bytes()).await;
                let vector = dims
                    .map(|d| vectors::spell(d as u32, vectors::VType::F32))
                    .unwrap_or_else(|| "VECTOR".into());
                vec![
                    col("element", "string", true),
                    col("vector", &vector, false),
                    ColumnInfo {
                        nullable: true,
                        ..col("attributes", "json", false)
                    },
                ]
            }
            "string" => vec![col("value", "string", false)],
            "hash" => vec![col("field", "string", true), col("value", "string", false)],
            "list" => vec![col("value", "string", false)],
            "set" => vec![col("value", "string", true)],
            "zset" => vec![col("member", "string", true), col("score", "double", false)],
            "stream" => {
                let v = self
                    .run(&[b"XRANGE", obj.name.as_bytes(), b"-", b"+", b"COUNT", b"100"])
                    .await?;
                let table = shape::shape(&[b"XRANGE".to_vec()], v);
                let mut cols = vec![col("id", "stream id", true)];
                cols.extend(table.columns.iter().skip(1).map(|c| ColumnInfo {
                    nullable: true,
                    ..col(c, "string", false)
                }));
                cols
            }
            "ReJSON-RL" => vec![col("value", "json", false)],
            "none" => Vec::new(),
            other => vec![col("value", type_label(other), false)],
        })
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        // A search index: the FT.CREATE that makes it.
        if obj.kind == kinds::INDEX {
            return Ok(self.ft_index(&obj.name).await.map(|ix| ix.definition()));
        }
        let key = obj.name.as_bytes();
        let t = self.key_type(&obj.name).await?;
        if t == "none" {
            return Ok(None);
        }
        let mut lines = vec![format!("TYPE      {}", type_label(&t))];
        let ttl = self.int(&[b"TTL", key]).await.unwrap_or(-1);
        lines.push(match ttl {
            -1 => "TTL       -1 (sin vencimiento)".to_string(),
            s => format!("TTL       {s} s"),
        });
        if let Some(bytes) = self.int(&[b"MEMORY", b"USAGE", key]).await {
            lines.push(format!("MEMORY    {bytes} bytes"));
        }
        if let Ok(v) = self.run(&[b"OBJECT", b"ENCODING", key]).await {
            lines.push(format!("ENCODING  {}", shape::text_of(&v)));
        }
        let len_cmd: Option<&[u8]> = match t.as_str() {
            "string" => Some(b"STRLEN"),
            "hash" => Some(b"HLEN"),
            "list" => Some(b"LLEN"),
            "set" => Some(b"SCARD"),
            "zset" => Some(b"ZCARD"),
            "stream" => Some(b"XLEN"),
            "vectorset" => Some(b"VCARD"),
            _ => None,
        };
        if let Some(c) = len_cmd {
            if let Some(n) = self.int(&[c, key]).await {
                let unit = if t == "string" { "bytes" } else { "elementos" };
                lines.push(format!("LENGTH    {n} {unit}"));
            }
        }
        if t == "vectorset" {
            let (dims, quant) = self.vset_shape(key).await;
            if let Some(d) = dims {
                lines.push(format!("VDIM      {d}"));
            }
            if let Some(q) = quant {
                lines.push(format!("QUANT     {q}"));
            }
        }
        Ok(Some(lines.join("\n")))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        let k = command::quote_arg(&obj.name);
        let last = limit.max(1) - 1;
        if obj.kind == kinds::INDEX {
            // The index as this session read it, or as its describe did.
            let ix = self
                .ft
                .as_ref()
                .and_then(|(_, l)| l.iter().find(|i| i.name == obj.name).cloned())
                .or_else(|| {
                    let k = self.known.lock().unwrap_or_else(|e| e.into_inner());
                    k.index_at(&self.server_id, self.db, &obj.name).cloned()
                });
            return vectors::browse(&obj.name, ix.as_ref(), self.server, limit);
        }
        match self.types.get(&obj.name).map(String::as_str) {
            Some("vectorset") if self.vrange == Some(true) => format!("VRANGE {k} - + {limit}"),
            Some("vectorset") => format!("VRANDMEMBER {k} {limit}"),
            Some("string") => format!("GET {k}"),
            Some("hash") => format!("HGETALL {k}"),
            Some("list") => format!("LRANGE {k} 0 {last}"),
            Some("set") => format!("SSCAN {k} 0 COUNT {limit}"),
            Some("zset") => format!("ZRANGE {k} 0 {last} WITHSCORES"),
            Some("stream") => format!("XRANGE {k} - + COUNT {limit}"),
            Some("ReJSON-RL") => format!("JSON.GET {k} $"),
            Some("TSDB-TYPE") => format!("TS.RANGE {k} - + COUNT {limit}"),
            _ => format!("TYPE {k}"),
        }
    }

    /// Keys aren't tables: the schema to draw, script and compare is the
    /// search indexes (see [`ddl::index_schema`]), read now.
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        self.ft = None;
        Ok(self
            .ft_indexes()
            .await
            .iter()
            .map(ddl::index_schema)
            .collect())
    }

    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.stats_rows().await
    }

    /// Redis, Valkey and Dragonfly keep no comments.
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    /// Facts only: nothing is set per database (see [`properties`]).
    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.properties(database).await
    }

    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        self.snapshot().await
    }

    /// Reads only (INFO, CONFIG GET, MODULE LIST): nothing for read-only
    /// mode to refuse. Redis has no settings per database.
    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        settings::read(self).await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        RedisSession::processes(self).await
    }

    async fn top_statements(
        &mut self,
        opts: &dbine_driver::TopStatementsOptions,
    ) -> Result<dbine_driver::TopStatements> {
        top_statements::read(self, opts).await
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        self.cancel(id).await
    }

    async fn kill_session(&mut self, id: &str) -> Result<()> {
        self.kill(id).await
    }

    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        backup::history(self).await
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        security::principals(self).await.map_err(no_acl)
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        security::grants(self, principal).await.map_err(no_acl)
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        Ok(security::privileges(self).await)
    }

    async fn profiler_start(
        &mut self,
        opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        if let Some(old) = self.profiler.take() {
            profiler::stop(old).await?;
        }
        let (state, started) = profiler::start(self, opts).await?;
        self.profiler = Some(state);
        Ok(started)
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        profiler::poll(
            self.profiler
                .as_mut()
                .ok_or_else(|| Error::State("el profiler no está iniciado".into()))?,
        )
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        match self.profiler.take() {
            Some(state) => profiler::stop(state).await,
            None => Ok(()),
        }
    }

    async fn read_batches(
        &mut self,
        spec: &dbine_driver::transfer::ReadSpec,
        sink: dbine_driver::transfer::BatchSinkRef,
    ) -> Result<u64> {
        transfer::read(self, spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::transfer::LoadSpec,
        columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::load(self, spec, columns, source, progress).await
    }

    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        transfer::write(self, spec, columns, source, progress).await
    }

    /// One command per line, as redis-cli reads a script. A line that
    /// doesn't parse runs nothing; a refused command stops the script
    /// unless the editor run continues on errors, as redis-cli does (see
    /// `Step::end`).
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let script = command::parse_placed(text).map_err(|(m, line, at)| {
            Error::from(ScriptError::new(m).at_line(line).at_offset(at))
        })?;
        if self.read_only {
            if let Some(w) = script.iter().find(|c| !command::is_read(&c.args)) {
                return Err(Error::Query(format!(
                    "Conexión de solo lectura: se bloqueó el comando {}. Solo se permiten lecturas (GET, HGETALL, SCAN, INFO…).",
                    String::from_utf8_lossy(&w.args[0]).to_uppercase()
                )));
            }
        }
        let own = out.current_statement.is_none();
        for (i, c) in script.iter().enumerate() {
            let step = Step::start(out, own, i, c.start, c.line);
            let r = self.command(&c.args, max_rows, out).await;
            step.end(out, r)?;
        }
        if self.multi {
            out.warning(
                "MULTI sigue abierto: los comandos siguientes se encolan hasta EXEC o DISCARD.",
            );
        }
        Ok(())
    }

    /// `ACL DRYRUN` per action (see `permissions`); the database doesn't
    /// matter, ACL rules are server-wide.
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        permissions::check(self).await
    }

    /// The server's commands, from `COMMAND DOCS` (see [`functions`]).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog(self).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(encrypt: bool, trust: bool, options: &[(&str, &str)]) -> ConnectionConfig {
        ConnectionConfig {
            host: "h".into(),
            encrypt,
            trust_server_certificate: trust,
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    /// TLS on, and `insecure`: None for plaintext.
    fn tls_of(c: &ConnectionConfig) -> Option<bool> {
        match address(c, "h".into(), 6379).unwrap().0 {
            ConnectionAddr::TcpTls { insecure, .. } => Some(insecure),
            _ => None,
        }
    }

    #[test]
    fn legacy_pairs_keep_todays_tls() {
        assert_eq!(tls_of(&cfg(false, false, &[])), None);
        assert_eq!(tls_of(&cfg(false, true, &[])), None);
        assert_eq!(tls_of(&cfg(true, false, &[])), Some(false));
        assert_eq!(tls_of(&cfg(true, true, &[])), Some(true));
    }

    /// Every driver of the crate (Redis, Valkey, Dragonfly) hands the
    /// editor one unit per command line, as `execute` numbers them.
    #[test]
    fn every_driver_splits_one_command_per_line() {
        for d in drivers() {
            for (s, n) in [
                ("SET a 1\nGET a", 2),
                ("SET k \"a;b\"\nGET k", 2),
                ("MULTI\nINCR a\nEXEC", 3),
                ("# c\r\nSET a 1 # x\r\n\r\nGET a\r\n", 2),
            ] {
                let units = d.split_script(s);
                let placed = command::parse_placed(s).unwrap();
                assert_eq!(units.len(), n, "{} {s:?}", d.info().id);
                let a: Vec<_> = units.iter().map(|u| (u.start, u.end, u.line)).collect();
                let b: Vec<_> = placed.iter().map(|p| (p.start, p.end, p.line)).collect();
                assert_eq!(a, b, "{} {s:?}", d.info().id);
            }
        }
    }

    #[test]
    fn new_connections_verify_and_options_apply() {
        for d in drivers() {
            let i = d.info();
            assert!(i.fields.iter().all(|f| !f.is_legacy_tls()));
            assert_eq!(i.tls, TlsSupport::Configurable);
            let defaults: Vec<(&str, &str)> = i
                .fields
                .iter()
                .filter(|f| f.tls.is_some() && !f.default.is_empty())
                .map(|f| (f.key, f.default))
                .collect();
            let c = cfg(false, false, &defaults);
            assert_eq!(c.tls_level(&i.fields), Some(TlsLevel::VerifyFull));
            assert_eq!(tls_of(&c), Some(false));
        }
        let c = cfg(false, false, &[("tls", "true"), ("insecure", "true")]);
        assert_eq!(tls_of(&c), Some(true));
        assert_eq!(tls_of(&cfg(true, true, &[("tls", "false")])), None);
        // The CA file is read; a missing one fails before connecting.
        let ca = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/tls/ca.pem");
        let (_, pem) = address(
            &cfg(false, false, &[("tls", "true"), ("cacert", ca)]),
            "h".into(),
            1,
        )
        .unwrap();
        assert!(pem.is_some_and(|p| p.starts_with(b"-----BEGIN")));
        assert!(address(
            &cfg(false, false, &[("tls", "true"), ("cacert", "/nope.pem")]),
            "h".into(),
            1
        )
        .is_err());
        // Plaintext ignores the CA file.
        assert!(address(
            &cfg(false, false, &[("tls", "false"), ("cacert", "/nope.pem")]),
            "h".into(),
            1
        )
        .unwrap()
        .1
        .is_none());
    }

    #[test]
    fn tls_failures_name_the_option() {
        let e = |m: &str| RedisError::from(std::io::Error::other(m.to_string()));
        let msg = |r: Error| match r {
            Error::ConnectFailed(f) => (f.kind, f.message),
            other => panic!("{other:?}"),
        };
        let c = cfg(true, false, &[]);
        let (k, m) = msg(connect_failure(
            &c,
            e("invalid peer certificate: UnknownIssuer"),
        ));
        assert_eq!(k, dbine_driver::ConnectFailureKind::TlsUntrusted);
        assert!(m.contains("cacert") && m.contains("insecure"));
        let mut t = c.clone();
        t.options
            .insert(TUNNEL_ORIGIN_HOST.into(), "cache.example.com".into());
        let (_, m) = msg(connect_failure(
            &t,
            e("invalid peer certificate: NotValidForName"),
        ));
        assert!(m.contains("127.0.0.1"));
        assert!(matches!(
            connect_failure(&c, e("connection refused")),
            Error::Connect(_)
        ));
    }

    #[test]
    fn no_server_side_filters() {
        let f = dbine_driver::ColumnFilter {
            column: "value".into(),
            op: dbine_driver::FilterOp::Eq,
            values: vec![serde_json::json!("a")],
            sql: None,
        };
        for d in drivers() {
            assert_eq!(d.filtered_browse("GET k", &[]).unwrap(), "GET k");
            assert!(matches!(
                d.filtered_browse("GET k", std::slice::from_ref(&f)),
                Err(Error::Unsupported(_))
            ));
        }
    }

    #[test]
    fn database_names() {
        assert_eq!(db_index("db3").unwrap(), 3);
        assert_eq!(db_index("5").unwrap(), 5);
        assert_eq!(db_index("").unwrap(), 0);
        assert!(db_index("users").is_err());
    }

    #[test]
    fn three_drivers_with_stable_ids() {
        let ids: Vec<_> = drivers().iter().map(|d| d.info().id).collect();
        assert_eq!(ids, ["redis", "valkey", "dragonfly"]);
    }

    /// The typed scripts go through the driver: a vector column Redis
    /// spells `VECTOR(2, FLOAT64)` is written as that blob, on every
    /// server of the family.
    #[test]
    fn typed_scripts_through_the_driver() {
        use dbine_driver::ResultColumn as C;
        for d in drivers() {
            let target = ObjectRef {
                kind: kinds::KEY.into(),
                schema: None,
                name: "doc".into(),
            };
            let cols = [C::new("id", "key"), C::new("emb", "VECTOR(2, FLOAT64)")];
            let rows = [vec![serde_json::json!(1), serde_json::json!([1, 2])]];
            let blob = vectors::quote_bytes(&vectors::VType::F64.encode(&[1.0, 2.0]));
            let s = d.insert_script_typed(&target, &cols, &rows).unwrap();
            assert!(s.contains(&blob), "{s}");
            // Untyped, nothing read: FLOAT32.
            let names = ["id".to_string(), "emb".into()];
            let s = d.insert_script(&target, &names, &rows).unwrap();
            assert!(!s.contains(&blob), "{s}");
            let hash = ObjectRef {
                name: "doc:1".into(),
                ..target
            };
            let ch = dbine_driver::RowChange {
                key: vec![("field".into(), serde_json::json!("emb"))],
                set: vec![("value".into(), serde_json::json!("[1,2]"))],
                ..Default::default()
            };
            let types = [
                C::new("field", "string"),
                C::new("value", "VECTOR(2, FLOAT64)"),
            ];
            let s = d
                .update_script_typed(&hash, std::slice::from_ref(&ch), &types)
                .unwrap();
            assert!(s.contains(&blob), "{s}");
            // Deletes have no vector literal: the same either way.
            let keys = [vec![("field".to_string(), serde_json::json!("emb"))]];
            assert_eq!(
                d.delete_script_typed(&hash, &keys, &types).unwrap(),
                d.delete_script(&hash, &keys).unwrap()
            );
        }
    }
}
