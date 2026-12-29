//! MongoDB through the official `mongodb` crate (async, tokio).
//!
//! # Query language (`Language::Json`)
//!
//! A script is a sequence of statements, separated by `;` or just by a new
//! line (a line starting with `.` continues the call chain above it):
//!
//! - **Shell calls**, as in `mongosh`:
//!   - `db.<coll>.find(<filter>, <projection>)` with `.sort({…})`,
//!     `.limit(n)`, `.skip(n)`, `.projection({…})`, `.hint(…)`,
//!     `.collation(…)`, `.maxTimeMS(n)`, `.count()`, `.explain()`;
//!     `findOne(…)`.
//!   - `db.<coll>.aggregate([…], {options})`, `countDocuments(filter)`,
//!     `estimatedDocumentCount()`, `distinct("field", filter)`,
//!     `getIndexes()`, `stats()`.
//!   - Writes: `insertOne`, `insertMany`, `updateOne`, `updateMany`,
//!     `replaceOne`, `deleteOne`, `deleteMany`, `drop` (a missing
//!     collection is not an error, as in mongosh),
//!     `renameCollection(new, dropTarget)` (in the session's database).
//!   - Indexes: `createIndex(keys, options)` (the shell's default name when
//!     `name` is missing), `createIndexes([keys…], options)`,
//!     `dropIndex(name | keys)`, `dropIndexes()`, `hideIndex(name | keys)`,
//!     `unhideIndex(name | keys)` (`collMod`, MongoDB 4.4+).
//!   - Creation: `db.createCollection(name, options)`,
//!     `db.createView(name, source, pipeline, options)`,
//!     `db.dropDatabase()`. DBine extension: a third argument
//!     `{ ifNotExists: true }` to `createCollection` leaves an existing
//!     collection alone instead of failing (mongosh ignores it). Likewise
//!     `db.runCommand({ grantRolesToUser: "x", … }, {}, { ifExists: true })`
//!     skips a user/role command whose user or role doesn't exist (the
//!     "Usuarios y permisos" scripts use it; see security.rs).
//!   - Database: `db.getCollectionNames()`, `db.getCollectionInfos(filter)`,
//!     `db.runCommand({…})`, `db.adminCommand({…})`, `db.stats()`,
//!     `db.version()`, `db.getCollection("name").<method>(…)`,
//!     `db["name"].<method>(…)`.
//! - **Shell helpers**, each on its own line: `use <db>` switches the
//!   session's database for the rest of the session; `show dbs`,
//!   `show collections`, `show users`, `show roles`.
//! - **Raw commands**: a JSON document run with `runCommand`, e.g.
//!   `{ "find": "users", "filter": { "age": { "$gt": 30 } }, "limit": 10 }`.
//!
//! Arguments are relaxed JSON: unquoted keys, single quotes, trailing
//! commas, `//` and `/* */` comments, and the shell helpers `ObjectId("…")`,
//! `ISODate("…")`/`new Date(…)`, `NumberLong(…)`, `NumberInt(…)`,
//! `NumberDecimal("…")`, `Timestamp(t, i)`, `UUID("…")`, `BinData(t, "…")`
//! and `/regex/flags`. Extended JSON (`{"$oid": "…"}`) works too.
//!
//! As `mongosh --file`, a script that doesn't parse runs nothing (the
//! error points at its line), and the first failing statement stops it;
//! server errors carry their code.
//!
//! # Results
//!
//! One row per document; columns are the union of top-level keys with `_id`
//! first; nested values are compact JSON (ObjectId as hex, dates as ISO).
//! A cursor is read up to `max_rows + 1` documents and then closed (the
//! result is marked truncated), so a huge collection isn't streamed in full.
//!
//! # Read-only and cancel
//!
//! Read-only connections only run a whitelist of read commands (find,
//! aggregate without `$out`/`$merge`, count, distinct, list*, stats…).
//! Cancel: every find/aggregate carries a per-session `comment`; the
//! interrupter finds those operations with `currentOp` and `killOp`s them
//! through the same client (the driver keeps other pooled connections free
//! for it). Dropping the session also closes open cursors.

mod blocking;
mod convert;
mod ddl;
mod functions;
mod index_usage;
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
mod search;
mod security;
mod settings;
mod shell;
mod stats;
mod steps;
mod sync;
mod top_statements;
mod transfer;
mod value_search;
mod vector;

use dbine_driver::async_trait;
use dbine_driver::{
    kinds, Capabilities, ColumnDef, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject,
    DdlParts, DesignerSpec, Driver, DriverInfo, Error, Family, Field, FieldKind, Language,
    MonitorSnapshot, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ResultColumn, ScriptError,
    Session, TableSchema, TlsLevel, TlsSupport, TUNNEL_ORIGIN_HOST,
};
use futures::TryStreamExt;
use mongodb::bson::{doc, Bson, Document};
use mongodb::error::ErrorKind;
use mongodb::options::{AuthMechanism, ClientOptions, Credential, ServerAddress, Tls, TlsOptions};
use mongodb::{Client, Database};
use shell::{Item, Shape, Stmt};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use steps::Step;

/// Syntax help for the editor (Spanish, as all UI text).
pub const QUERY_HELP: &str = "Sintaxis tipo mongosh, una sentencia por línea o separadas con `;`:\n\
db.coleccion.find({ edad: { $gt: 30 } }, { nombre: 1 }).sort({ edad: -1 }).limit(10)\n\
db.coleccion.aggregate([{ $group: { _id: \"$ciudad\", n: { $sum: 1 } } }])\n\
db.coleccion.countDocuments({}) · db.coleccion.distinct(\"campo\", {})\n\
db.coleccion.insertOne({…}) · updateMany(filtro, { $set: {…} }) · deleteOne(filtro)\n\
db.getCollectionNames() · db.runCommand({ dbStats: 1 })\n\
db.createCollection(\"c\", { capped: true, size: 4096 }) · db.createView(\"v\", \"c\", [{ $match: {} }])\n\
db.getCollection(\"c\").createIndex({ campo: 1, fecha: -1 }, { unique: true }) · dropIndex(\"campo_1\") · db.dropDatabase()\n\
Extensión de DBine: db.createCollection(\"c\", {…}, { ifNotExists: true }) no falla si la colección ya existe.\n\
También se acepta un comando crudo en JSON: { \"find\": \"coleccion\", \"filter\": {} }.\n\
Claves sin comillas, comillas simples, ObjectId(\"…\"), ISODate(\"…\"), NumberLong(…) y /regex/i.";

const TIMEOUT: Duration = Duration::from_secs(15);

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(MongoDriver {
            flavor: Flavor::Mongo,
        }),
        Arc::new(MongoDriver {
            flavor: Flavor::Ferret,
        }),
        Arc::new(MongoDriver {
            flavor: Flavor::DocumentDb,
        }),
    ]
}

/// The servers this crate talks to: all speak the MongoDB wire protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Mongo,
    /// FerretDB 2 (MongoDB protocol over PostgreSQL + DocumentDB extension).
    /// No `killOp`, `top`, `replSetGetStatus`; a reduced `serverStatus`.
    Ferret,
    /// Amazon DocumentDB: TLS with the AWS CA bundle, no retryable writes.
    DocumentDb,
}

pub struct MongoDriver {
    flavor: Flavor,
}

fn info(flavor: Flavor) -> &'static DriverInfo {
    static MONGO: OnceLock<DriverInfo> = OnceLock::new();
    static FERRET: OnceLock<DriverInfo> = OnceLock::new();
    static DOCDB: OnceLock<DriverInfo> = OnceLock::new();
    let cell = match flavor {
        Flavor::Mongo => &MONGO,
        Flavor::Ferret => &FERRET,
        Flavor::DocumentDb => &DOCDB,
    };
    cell.get_or_init(|| build_info(flavor))
}

fn build_info(flavor: Flavor) -> DriverInfo {
    let (id, name) = match flavor {
        Flavor::Mongo => ("mongodb", "MongoDB"),
        Flavor::Ferret => ("ferretdb", "FerretDB"),
        Flavor::DocumentDb => ("documentdb", "Amazon DocumentDB"),
    };
    let mut fields = vec![
        Field::new("host", "Servidor", FieldKind::Text)
            .placeholder(match flavor {
                Flavor::DocumentDb => "mi-cluster.cluster-xxxx.us-east-1.docdb.amazonaws.com",
                _ => "localhost",
            })
            .help("Varios miembros separados por coma: host1:27017,host2:27017."),
        Field::port(),
        Field::database().help("Base inicial; vacía = la de la cadena de conexión o «test»."),
    ];
    if flavor == Flavor::Mongo {
        // Kerberos is MongoDB Enterprise's; FerretDB and DocumentDB don't have it.
        fields.extend([
            Field::new(
                "auth",
                "Autenticación",
                FieldKind::Select(vec![(AUTH_PASSWORD, "Usuario y contraseña"), (AUTH_KERBEROS, "Kerberos (GSSAPI)")]),
            )
            .default_value(AUTH_PASSWORD)
            .help("Kerberos usa el ticket de la sesión (en macOS y Linux, el de kinit usuario@DOMINIO) y requiere MongoDB Enterprise."),
            Field::username().help("Con Kerberos, el principal (usuario@DOMINIO)."),
            Field::password().when("auth", &[AUTH_PASSWORD]),
            Field::new("auth_source", "Base de autenticación", FieldKind::Text)
                .placeholder("admin")
                .advanced()
                .when("auth", &[AUTH_PASSWORD]),
            Field::new("kerberos_service", "Servicio de Kerberos", FieldKind::Text)
                .placeholder("mongodb")
                .help("El nombre del servicio con el que está registrado el servidor; casi siempre «mongodb».")
                .advanced()
                .when("auth", &[AUTH_KERBEROS]),
        ]);
    } else {
        fields.extend([
            Field::username(),
            Field::password(),
            Field::new("auth_source", "Base de autenticación", FieldKind::Text)
                .placeholder("admin")
                .advanced(),
        ]);
    }
    match flavor {
        Flavor::Mongo => {
            fields.push(
                Field::new("replica_set", "Replica set", FieldKind::Text)
                    .help("Nombre del replica set; vacío = conexión directa al servidor.")
                    .advanced(),
            );
        }
        Flavor::Ferret => {}
        Flavor::DocumentDb => {
            fields.push(
                Field::new("replica_set", "Replica set", FieldKind::Text)
                    .placeholder("rs0")
                    .help("rs0 para conectarse al cluster; vacío = conexión directa a la instancia (útil con un túnel SSH).")
                    .advanced(),
            );
        }
    }
    fields.extend(tls_fields(flavor));
    fields.push(
        Field::new("connection_string", "Cadena de conexión", FieldKind::Password)
            .secret()
            .placeholder(match flavor {
                Flavor::DocumentDb => "mongodb://usuario:clave@cluster.docdb.amazonaws.com:27017/?tls=true&replicaSet=rs0&retryWrites=false",
                _ => "mongodb+srv://usuario:clave@cluster.example.net/base",
            })
            .help(match flavor {
                Flavor::Mongo => "Si se completa, reemplaza a los demás campos. Sirve también para Azure Cosmos DB \
                     (API de MongoDB) y MongoDB Atlas.",
                _ => "Si se completa, reemplaza a los demás campos.",
            }),
    );
    fields.push(Field::read_only());
    DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id,
        name,
        family: Family::Document,
        language: Language::Json,
        dialect: "",
        default_port: 27017,
        fields,
        databases_label: "Bases de datos",
        has_schemas: false,
        object_kinds: vec![
            ObjectKindInfo::new(kinds::COLLECTION, "Colecciones", true, true, true),
            ObjectKindInfo::views(),
        ],
    }
}

/// The `tls` URI option, as a checkbox. A saved connection from before it
/// behaves as its `encrypt` said; DocumentDB's ff / ft keep the legacy rule
/// "TLS when there is a CA file" (an empty legacy entry).
fn tls_field(flavor: Flavor) -> Field {
    Field::tls_switch(
        "tls",
        "tls",
        TlsLevel::VerifyFull,
        TlsLevel::Off,
        true,
        match flavor {
            Flavor::DocumentDb => ["", "", "true", "true"],
            _ => ["false", "false", "true", "true"],
        },
    )
    .help("Cifra la conexión y verifica el certificado del servidor. Con una cadena de conexión no se aplica: manda la cadena.")
}

/// `tlsAllowInvalidCertificates`. Today's `trust_server_certificate` turned
/// it on whenever TLS was on (a saved `tls=true` or DocumentDB's CA file
/// with `encrypt` off too), so ft maps to `true`: it only matters when TLS
/// is on.
fn skip_verify_field() -> Field {
    Field::tls_skip_verify(
        "tlsAllowInvalidCertificates",
        "tlsAllowInvalidCertificates",
        false,
        ["false", "true", "false", "true"],
    )
    .help("No verifica el certificado del servidor (autofirmado, otro nombre): la conexión queda expuesta a una suplantación. Por un túnel SSH el certificado se verifica contra 127.0.0.1, porque el cliente de MongoDB no permite indicar el nombre real del servidor.")
}

/// `tlsCAFile`. DocumentDB keeps the key it always stored the AWS bundle
/// under (`ca_file`), so saved connections show it.
fn ca_field(flavor: Flavor) -> Field {
    match flavor {
        Flavor::DocumentDb => Field::tls_ca_file("ca_file", "tlsCAFile")
            .placeholder("global-bundle.pem")
            .help("El paquete de CA de Amazon RDS/DocumentDB (global-bundle.pem), descargable desde la documentación de AWS."),
        _ => Field::tls_ca_file("tlsCAFile", "tlsCAFile")
            .help("Archivo PEM con la CA que firmó el certificado del servidor; vacío = las autoridades públicas habituales."),
    }
}

fn tls_fields(flavor: Flavor) -> [Field; 3] {
    [tls_field(flavor), skip_verify_field(), ca_field(flavor)]
}

/// The client's TLS options for the form's fields (not a connection
/// string's: its own `tls` options apply).
fn tls_options(cfg: &ConnectionConfig, flavor: Flavor) -> Option<Tls> {
    let (ca_f, tls_f, skip_f) = (ca_field(flavor), tls_field(flavor), skip_verify_field());
    let ca = cfg.tls_value(&ca_f);
    let on = match cfg.tls_value(&tls_f) {
        Some(v) => v == "true",
        // DocumentDB's legacy rule (ff / ft): TLS when a CA file is set.
        None => ca.is_some(),
    };
    if !on {
        return None;
    }
    let mut t = TlsOptions::default();
    if cfg.tls_value(&skip_f).is_some_and(|v| skip_f.tls_skips(v)) {
        t.allow_invalid_certificates = Some(true);
    }
    if let Some(ca) = ca {
        t.ca_file_path = Some(ca.into());
    }
    Some(Tls::Enabled(t))
}

/// A failed connect, with what to change when TLS is why: the native option
/// to change, and the SSH tunnel limit (the client checks the certificate
/// against the address it dials, 127.0.0.1, and can't be told the real
/// name).
fn connect_failure(cfg: &ConnectionConfig, e: mongodb::error::Error) -> Error {
    let base = err(e);
    let Error::Connect(text) = &base else {
        return base;
    };
    let mut f = dbine_driver::ConnectFailure::from_message(text.clone());
    // A failed handshake comes wrapped in "Server selection timeout: …
    // Error: …": the wrapped error says why.
    f.kind = dbine_driver::error::classify_message(&text.replace("Server selection timeout:", ""));
    let tunnel = cfg.option(TUNNEL_ORIGIN_HOST).is_some();
    let uri = cfg.option("connection_string").is_some();
    f.message = match f.kind {
        dbine_driver::ConnectFailureKind::TlsUntrusted if tunnel => format!(
            "Por un túnel SSH, MongoDB verifica el certificado contra 127.0.0.1 y no contra el nombre real del servidor: usá un certificado que incluya 127.0.0.1 o activá tlsAllowInvalidCertificates ({})",
            f.message
        ),
        dbine_driver::ConnectFailureKind::TlsUntrusted if !uri => format!(
            "No se pudo verificar el certificado del servidor: indicá la CA en tlsCAFile o activá tlsAllowInvalidCertificates ({})",
            f.message
        ),
        k if k.is_tls() && !uri => format!(
            "Falló la conexión TLS: si el servidor no tiene TLS, desactivá tls ({})",
            f.message
        ),
        _ => return base,
    };
    Error::ConnectFailed(Box::new(f))
}

fn err(e: mongodb::error::Error) -> Error {
    match e.kind.as_ref() {
        ErrorKind::Authentication { message, .. } => Error::AuthFailed(message.clone()),
        ErrorKind::Command(c) if c.code == 18 => Error::AuthFailed(c.message.clone()),
        ErrorKind::ServerSelection { message, .. } => Error::Connect(message.clone()),
        ErrorKind::Io(io) => Error::Connect(io.to_string()),
        ErrorKind::DnsResolve { message, .. } => Error::Connect(message.clone()),
        ErrorKind::Command(c) => Error::Query(format!("{} ({})", c.message, c.code_name)),
        _ => Error::Query(e.to_string()),
    }
}

/// Sign in with a user and password (SCRAM, the server's default).
const AUTH_PASSWORD: &str = "password";
/// Sign in with the session's Kerberos ticket (MongoDB Enterprise).
const AUTH_KERBEROS: &str = "kerberos";

/// The login the form asks for; `None` without a user (no authentication).
fn credential(cfg: &ConnectionConfig, flavor: Flavor) -> Result<Option<Credential>> {
    let user = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let kerberos = flavor == Flavor::Mongo && cfg.option("auth") == Some(AUTH_KERBEROS);
    if kerberos {
        let user = user.ok_or_else(|| {
            Error::AuthFailed("Kerberos necesita el principal (usuario@DOMINIO)".into())
        })?;
        let mut c = Credential::default();
        c.username = Some(user.to_string());
        c.mechanism = Some(AuthMechanism::Gssapi);
        c.source = Some("$external".into());
        if let Some(service) = cfg
            .option("kerberos_service")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            c.mechanism_properties = Some(doc! { "SERVICE_NAME": service });
        }
        return Ok(Some(c));
    }
    Ok(user.map(|user| {
        let mut c = Credential::default();
        c.username = Some(user.to_string());
        c.password = cfg.password.clone();
        c.source = cfg.option("auth_source").map(str::to_string);
        c
    }))
}

async fn client_options(cfg: &ConnectionConfig, flavor: Flavor) -> Result<ClientOptions> {
    let mut o = base_options(cfg, flavor).await?;
    if flavor == Flavor::DocumentDb {
        // DocumentDB rejects retryable writes.
        o.retry_writes = Some(false);
        // With a connection string the form's CA file still applies, as it
        // always did (the form's own fields set it in `base_options`).
        let uri = cfg.option("connection_string").is_some();
        if let Some(ca) = cfg.option("ca_file").filter(|_| uri) {
            let mut t = match o.tls.take() {
                Some(Tls::Enabled(t)) => t,
                _ => TlsOptions::default(),
            };
            t.ca_file_path = Some(ca.into());
            o.tls = Some(Tls::Enabled(t));
        }
    }
    Ok(o)
}

async fn base_options(cfg: &ConnectionConfig, flavor: Flavor) -> Result<ClientOptions> {
    if let Some(uri) = cfg.option("connection_string") {
        return ClientOptions::parse(uri)
            .await
            .map_err(|e| Error::Connect(format!("cadena de conexión inválida: {e}")));
    }
    let mut o = ClientOptions::default();
    let host = if cfg.host.trim().is_empty() {
        "localhost"
    } else {
        cfg.host.trim()
    };
    o.hosts = host
        .split(',')
        .filter(|h| !h.trim().is_empty())
        .map(|h| {
            let h = h.trim();
            if h.contains(':') && !h.starts_with('[') {
                ServerAddress::parse(h)
            } else {
                Ok(ServerAddress::Tcp {
                    host: h.to_string(),
                    port: Some(cfg.port_or(27017)),
                })
            }
        })
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| Error::Connect(e.to_string()))?;
    o.credential = credential(cfg, flavor)?;
    match cfg.option("replica_set") {
        Some(rs) => o.repl_set_name = Some(rs.to_string()),
        None if o.hosts.len() == 1 => o.direct_connection = Some(true),
        None => {}
    }
    o.tls = tls_options(cfg, flavor);
    Ok(o)
}

#[async_trait]
impl Driver for MongoDriver {
    fn info(&self) -> &DriverInfo {
        info(self.flavor)
    }

    fn query_help(&self) -> &'static str {
        QUERY_HELP
    }

    /// The units `execute` runs and numbers, one per statement: a `db.…`
    /// call chain, a `{…}` command document or a `use` / `show` line, with
    /// or without `;` (see `shell::statements`).
    fn split_script(&self, text: &str) -> Vec<dbine_driver::ScriptStatement> {
        shell::statements(text)
    }

    fn supports_explain(&self) -> bool {
        true
    }

    fn supports_profiler(&self) -> bool {
        profiler::supported(self.flavor)
    }

    /// A BinData field the grid cut at 1 KiB, read whole by the document's
    /// key.
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` goes into a field the results type `binData` as a
    /// `BinData` (see [`ddl::bin_data`]).
    fn writes_binary_hex(&self) -> bool {
        true
    }

    /// `listIndexes` + `$indexStats` (see `index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// Hidden indexes (MongoDB 4.4+). FerretDB answers `collMod` with
    /// "'collMod.index.hidden' is not supported yet"; Amazon DocumentDB has
    /// no hidden indexes.
    fn supports_index_toggle(&self) -> bool {
        self.flavor == Flavor::Mongo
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
        if index.kind.starts_with("VECTOR SEARCH") || index.kind.starts_with("SEARCH") {
            return Err(dbine_driver::Error::Unsupported(
                "un índice de búsqueda vectorial no se deshabilita: se borra o se cambia".into(),
            ));
        }
        index_usage::toggle_script(table, index, enable)
    }

    /// Unordered `insertMany` (see `transfer`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Notebook writes: `insertMany`, `update` commands by key and
    /// `deleteMany` (no transactions: see `transfer::write_rows`).
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
    }

    /// Between MongoDB, FerretDB and DocumentDB: documents as raw BSON.
    fn supports_native_copy(&self, target: &str) -> bool {
        matches!(target, "mongodb" | "ferretdb" | "documentdb")
    }

    async fn copy_native(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        spec: &dbine_driver::CopySpec,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::copy_native(source, target, spec, progress).await
    }

    fn capabilities(&self) -> Capabilities {
        // FerretDB reports no lock waits and has no killOp (see blocking.rs).
        let locks = self.flavor != Flavor::Ferret;
        Capabilities {
            create_database: true,
            drop_database: true,
            foreign_keys: false,
            monitor: true,
            blocking: locks,
            kill_session: locks,
            processes: true,
            cancel_query: locks,
            database_properties: true,
            jobs: false,
            scheduler: false,
            // Atlas Vector Search / mongot, DocumentDB and FerretDB vector
            // indexes, BinData vectors (see `vector`).
            vectors: true,
            statement_progress: false,
            statement_stats: false,
            top_statements: top_statements::support(self.flavor),
            // buildInfo, getParameter, getCmdLineOpts, the profiler and the
            // cluster parameters (see `settings`).
            server_settings: true,
            billed_metadata: false,
            enforced_foreign_keys: false,
        }
    }

    /// setParameter, setFeatureCompatibilityVersion, setClusterParameter
    /// and profile (MongoDB only; see `settings`).
    fn supports_settings_script(&self) -> bool {
        settings::scripted(self.flavor)
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(self.flavor, changes)
    }

    /// The `profile` command, in mongosh form (see `properties`).
    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::script(self.flavor, database, changes)
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer(self.flavor))
    }

    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(search::spec(self.flavor))
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        search::search(self.flavor, target, req)
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        ddl::templates()
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    /// Vector indexes in this server's kind (see `vector::for_flavor`).
    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        use dbine_driver::TableChange as C;
        let mut warnings = Vec::new();
        let mut native = |t: &TableSchema| {
            let (t, w) = vector::for_flavor(t, self.flavor);
            warnings.extend(w);
            t
        };
        let changes: Vec<C> = changes
            .iter()
            .map(|c| match c {
                C::Create { table } => C::Create {
                    table: native(table),
                },
                C::Drop { table } => C::Drop {
                    table: table.clone(),
                },
                C::Alter { old, new } => C::Alter {
                    old: old.clone(),
                    new: native(new),
                },
            })
            .collect();
        let mut s = sync::sync_script(&changes)?;
        s.warnings.extend(warnings);
        Ok(s)
    }

    /// Vector indexes in this server's kind; what one can't take goes as a
    /// comment at the top (see `vector::for_flavor`).
    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        let (t, warnings) = vector::for_flavor(table, self.flavor);
        let script = ddl::table_ddl(&t, parts)?;
        if !parts.indexes || warnings.is_empty() {
            return Ok(script);
        }
        // A warning holds names from the source (an index's): a line break in
        // one can't end the comment and add a statement.
        let mut lines: Vec<String> = warnings
            .iter()
            .map(|w| format!("// {}", security::comment_text(w)))
            .collect();
        lines.push(script);
        Ok(lines.join("\n"))
    }

    /// Collections with `renameCollection`, views dropped and created,
    /// fields with `$rename` (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(rename::spec(self.flavor))
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(self.flavor, req)
    }

    /// Collections moved with `renameCollection`, views created again (see
    /// `rename::database_script`).
    fn rename_database_script(
        &self,
        database: &str,
        new_name: &str,
        objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<dbine_driver::SyncScript> {
        rename::database_script(self.flavor, database, new_name, objects)
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        // Vectors in the form the collection keeps them (DocumentDB
        // indexes arrays only).
        let binary = if self.flavor == Flavor::DocumentDb {
            Default::default()
        } else {
            vector::binary_fields(&target.name)
        };
        ddl::insert_script(target, columns, rows, &binary)
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        // DocumentDB indexes arrays only (no BinData vectors).
        ddl::update_script(
            target,
            changes,
            self.flavor != Flavor::DocumentDb,
            &Default::default(),
        )
    }

    /// Vectors in the form the columns' types name (`vector(N, float32 |
    /// int8 | bit)`: BinData, `vector(N)`: an array); a column whose type
    /// doesn't say is an array. Only the caller's types decide: the hint
    /// recent results leave (kept by collection name only) is for callers
    /// without types.
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let binary = if self.flavor == Flavor::DocumentDb {
            Default::default()
        } else {
            vector::typed_binary_fields(columns)
        };
        ddl::insert_script_bin(target, &names, rows, &binary, &bin_fields(columns))
    }

    /// Each document keeps its vector's form; a BinData gets the element
    /// its column's type names.
    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[ResultColumn],
    ) -> Result<String> {
        if self.flavor == Flavor::DocumentDb {
            return ddl::update_script_bin(
                target,
                changes,
                false,
                &Default::default(),
                &bin_fields(types),
            );
        }
        let elements = types
            .iter()
            .filter_map(|c| Some((c.name.clone(), vector::typed_form(c)??)))
            .collect();
        ddl::update_script_bin(target, changes, true, &elements, &bin_fields(types))
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        ddl::delete_script(target, keys)
    }

    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(security::spec(self.flavor))
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        security::script(self.flavor, action)
    }

    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        ddl::filtered_browse(browse, filters)
    }

    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        ddl::sorted_browse(query, sort)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let mut o = client_options(cfg, self.flavor).await?;
        o.app_name = Some("DBine".into());
        o.connect_timeout = Some(TIMEOUT);
        o.server_selection_timeout = Some(TIMEOUT);
        o.max_pool_size = Some(4);
        let db_name = database
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .or_else(|| Some(cfg.database.clone()).filter(|d| !d.is_empty()))
            .or_else(|| o.default_database.clone())
            .unwrap_or_else(|| "test".into());
        let client = Client::with_options(o).map_err(|e| connect_failure(cfg, e))?;
        // The client is lazy: a ping proves the server and the login.
        client
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(|e| connect_failure(cfg, e))?;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tag = format!(
            "dbine-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        Ok(Box::new(MongoSession {
            db: client.database(&db_name),
            client,
            read_only: cfg.read_only,
            tag,
            flavor: self.flavor,
            profiler: None,
            interrupted: Arc::default(),
            vectors: Default::default(),
            no_search: AtomicBool::new(self.flavor != Flavor::Mongo),
        }))
    }
}

pub struct MongoSession {
    client: Client,
    db: Database,
    read_only: bool,
    /// `comment` on this session's find/aggregate, so cancel can find them.
    tag: String,
    flavor: Flavor,
    /// The running profiler, if any.
    profiler: Option<profiler::State>,
    /// Set by the interrupter: the server only fails the killed operation
    /// with an ordinary error (11601 Interrupted), so `execute` turns it
    /// into a cancel and runs nothing more, even on a run that continues
    /// on errors.
    interrupted: Arc<AtomicBool>,
    /// The vector fields of the collections results came from, for a while
    /// (see `vector::Cache`).
    vectors: vector::Cache,
    /// The server has no search indexes (`$listSearchIndexes` failed, or
    /// FerretDB / DocumentDB): they aren't asked for again.
    no_search: AtomicBool,
}

impl MongoSession {
    /// `msg` is the whole refusal ("Conexión de solo lectura: no se puede …"),
    /// one message per action so it translates as a sentence.
    fn refuse_if_read_only(&self, msg: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(msg.into()));
        }
        Ok(())
    }

    async fn run_checked(&self, stmt: Stmt, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        if self.read_only {
            if let Some(w) = shell::write_reason(&stmt.cmd) {
                return Err(Error::Query(format!(
                    "Conexión de solo lectura: se bloqueó `{w}`. Solo se permiten lecturas (find, aggregate, count, distinct, list…)."
                )));
            }
        }
        self.run(stmt, max_rows, out).await
    }

    /// `use <db>`: the session's database for the rest of the session.
    fn use_db(&mut self, name: &str, out: &mut QueryOutcome) -> Result<()> {
        if name.is_empty() || name.contains(['/', '\\', '.', ' ', '"', '$']) {
            return Err(Error::Query(format!("Nombre de base inválido: {name}")));
        }
        self.db = self.client.database(name);
        // The tab's database selector follows it (the session keeps it).
        out.database = Some(name.to_string());
        out.info(format!("Base de datos actual: {name}"));
        Ok(())
    }

    /// mongosh's `show …` helpers.
    async fn show(&self, what: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let admin = self.client.database("admin");
        let docs: Vec<Document> = match what {
            "dbs" | "databases" => {
                let r = admin
                    .run_command(doc! { "listDatabases": 1 })
                    .await
                    .map_err(cmd_err)?;
                let mut v: Vec<Document> = r
                    .get_array("databases")
                    .map(|a| a.iter().filter_map(Bson::as_document).cloned().collect())
                    .unwrap_or_default();
                v.sort_by(|a, b| {
                    a.get_str("name")
                        .unwrap_or("")
                        .cmp(b.get_str("name").unwrap_or(""))
                });
                v
            }
            "collections" | "tables" => {
                let mut cur = self.db.run_cursor_command(doc! { "listCollections": 1, "nameOnly": true, "authorizedCollections": true }).await.map_err(cmd_err)?;
                let mut names = Vec::new();
                while let Some(d) = cur.try_next().await.map_err(cmd_err)? {
                    if let Ok(n) = d.get_str("name") {
                        names.push(doc! { "name": n });
                    }
                }
                names.sort_by(|a, b| {
                    a.get_str("name")
                        .unwrap_or("")
                        .cmp(b.get_str("name").unwrap_or(""))
                });
                names
            }
            "users" => {
                let r = self
                    .db
                    .run_command(doc! { "usersInfo": 1 })
                    .await
                    .map_err(cmd_err)?;
                r.get_array("users")
                    .map(|a| a.iter().filter_map(Bson::as_document).cloned().collect())
                    .unwrap_or_default()
            }
            "roles" => {
                let r = self
                    .db
                    .run_command(doc! { "rolesInfo": 1, "showBuiltinRoles": true })
                    .await
                    .map_err(cmd_err)?;
                r.get_array("roles")
                    .map(|a| a.iter().filter_map(Bson::as_document).cloned().collect())
                    .unwrap_or_default()
            }
            other => {
                return Err(Error::Unsupported(format!(
                    "`show {other}` no está disponible (sí show dbs, collections, users y roles)."
                )))
            }
        };
        push_docs(out, &docs, max_rows);
        Ok(())
    }

    async fn first_batch(&self, cmd: Document, limit: usize) -> Result<Vec<Document>> {
        let mut cur = self.db.run_cursor_command(cmd).await.map_err(err)?;
        let mut out = Vec::new();
        while out.len() < limit {
            match cur.try_next().await.map_err(err)? {
                Some(d) => out.push(d),
                None => break,
            }
        }
        Ok(out)
    }

    async fn run(&self, stmt: Stmt, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let db = if stmt.admin {
            self.client.database("admin")
        } else {
            self.db.clone()
        };
        let mut cmd = stmt.cmd;
        if stmt.shape == Shape::Rename {
            // `renameCollection` takes namespaces: the session's database.
            let here = self.db.name().to_string();
            for k in ["renameCollection", "to"] {
                if let Ok(name) = cmd.get_str(k) {
                    let ns = format!("{here}.{name}");
                    cmd.insert(k, ns);
                }
            }
        }
        if stmt.shape == Shape::IfExists {
            if let Some(skip) = security::missing_principal(&db, &cmd).await? {
                out.info(skip);
                return Ok(());
            }
        }
        // The collection a find / aggregate reads (its vector fields mark
        // the result's columns); any other statement may change indexes.
        let source = match cmd.iter().next() {
            Some((k, Bson::String(c))) if k == "find" || k == "aggregate" => Some(c.clone()),
            _ => {
                self.vectors.clear();
                None
            }
        };
        match stmt.shape {
            Shape::Cursor | Shape::CountAgg => {
                let first = cmd.keys().next().cloned().unwrap_or_default();
                // Only a `find` that keeps `_id` as stored gives the rows'
                // exact keys; an `aggregate`'s `_id` is whatever it computed.
                let keyed = first == "find" && keeps_id(&cmd);
                if matches!(first.as_str(), "find" | "aggregate") && !cmd.contains_key("comment") {
                    cmd.insert("comment", self.tag.as_str());
                }
                if stmt.shape == Shape::Cursor && counts_only(max_rows, out) {
                    // The count on click: the server counts, no document
                    // travels.
                    let n = match count_command(&cmd) {
                        Some(count) => {
                            let mut cur = db.run_cursor_command(count).await.map_err(cmd_err)?;
                            match cur.try_next().await.map_err(cmd_err)? {
                                Some(d) => count_of(&d, "n"),
                                None => 0,
                            }
                        }
                        None => {
                            // Anything else (a listing, a find with options
                            // a pipeline can't take): its documents counted.
                            let mut cur = db.run_cursor_command(cmd).await.map_err(cmd_err)?;
                            let mut n = 0u64;
                            while cur.advance().await.map_err(cmd_err)? {
                                n += 1;
                            }
                            n
                        }
                    };
                    out.begin_result(Vec::new());
                    if let Some(r) = out.results.last_mut() {
                        r.total_rows = n;
                    }
                    return Ok(());
                }
                let mut cur = db.run_cursor_command(cmd).await.map_err(cmd_err)?;
                if stmt.shape == Shape::CountAgg {
                    let n = match cur.try_next().await.map_err(cmd_err)? {
                        Some(d) => d.get("count").cloned().unwrap_or(Bson::Int32(0)),
                        None => Bson::Int32(0),
                    };
                    return scalar(out, "count", &n);
                }
                let mut docs = Vec::new();
                let mut more = false;
                while let Some(d) = cur.try_next().await.map_err(cmd_err)? {
                    if docs.len() == max_rows {
                        more = true;
                        break;
                    }
                    docs.push(d);
                }
                let metas = self.result_vectors(&db, source.as_deref(), &docs).await;
                push_docs_with(out, &docs, max_rows, &metas);
                if let Some(keys) = row_keys(&docs).filter(|_| keyed) {
                    let r = out.results.last_mut().expect("a result set");
                    // One per row, in their order, or none.
                    if keys.len() == r.rows.len() {
                        r.row_keys = Some(keys);
                    }
                }
                if more {
                    // The cursor closes here: the total is only how far it
                    // got ("5.000+"; counted on click).
                    let r = out.results.last_mut().expect("a result set");
                    r.truncated = true;
                    r.total_exact = false;
                    out.info(format!(
                        "Se muestran los primeros {max_rows} documentos; el cursor se cerró sin leer el resto."
                    ));
                }
            }
            Shape::Count => {
                let r = db.run_command(cmd).await.map_err(cmd_err)?;
                scalar(out, "count", r.get("n").unwrap_or(&Bson::Int32(0)))?;
            }
            Shape::Distinct(key) => {
                let r = db.run_command(cmd).await.map_err(cmd_err)?;
                out.begin_result(vec![ResultColumn {
                    name: key,
                    type_name: String::new(),
                    vector: None,
                }]);
                for v in r.get_array("values").map(|a| a.as_slice()).unwrap_or(&[]) {
                    out.push_row(vec![convert::cell(v)], max_rows);
                }
            }
            Shape::Write => {
                let upd = cmd.contains_key("update");
                let r = db.run_command(cmd).await.map_err(cmd_err)?;
                check_write_errors(&r)?;
                let n = if upd {
                    count_of(&r, "nModified")
                        + r.get_array("upserted").map(|a| a.len() as u64).unwrap_or(0)
                } else {
                    count_of(&r, "n")
                };
                out.push_affected(n);
            }
            Shape::Reply | Shape::CreateIfMissing | Shape::IfExists | Shape::Rename => {
                let first = cmd.keys().next().cloned().unwrap_or_default();
                let mut r = match db.run_command(cmd).await {
                    Ok(r) => r,
                    // As in mongosh, dropping a missing collection is not an
                    // error (servers before 7.0 answer NamespaceNotFound).
                    Err(e) if first == "drop" && command_code(&e) == Some(26) => {
                        out.info("La colección no existía; no se borró nada.");
                        return Ok(());
                    }
                    Err(e)
                        if stmt.shape == Shape::CreateIfMissing && command_code(&e) == Some(48) =>
                    {
                        out.info("La colección ya existía; se dejó como estaba.");
                        return Ok(());
                    }
                    // FerretDB answers some commands (`dropIndexes`) with
                    // `ok: true`, which the client refuses: it did run.
                    Err(e) if self.flavor == Flavor::Ferret && boolean_ok(&e) => {
                        out.info(format!("{first}: listo."));
                        return Ok(());
                    }
                    Err(e) => return Err(cmd_err(e)),
                };
                check_write_errors(&r)?;
                for k in ["$clusterTime", "operationTime", "$db"] {
                    r.remove(k);
                }
                push_docs(out, std::slice::from_ref(&r), max_rows);
            }
        }
        Ok(())
    }
}

/// A failed editor command with the server's code (its number; the
/// message ends with the code name, as mongosh shows it).
fn cmd_err(e: mongodb::error::Error) -> Error {
    match e.kind.as_ref() {
        ErrorKind::Command(c) if c.code != 18 => Error::Statement(Box::new(
            ScriptError::new(format!("{} ({})", c.message, c.code_name))
                .with_code(c.code.to_string()),
        )),
        _ => err(e),
    }
}

fn command_code(e: &mongodb::error::Error) -> Option<i32> {
    match e.kind.as_ref() {
        ErrorKind::Command(c) => Some(c.code),
        _ => None,
    }
}

/// The client refused a reply whose `ok` is `true` instead of `1`.
fn boolean_ok(e: &mongodb::error::Error) -> bool {
    matches!(e.kind.as_ref(), ErrorKind::InvalidResponse { message, .. } if message.contains("ok value") && message.contains("Boolean(true)"))
}

/// A run with nothing to keep (`max_rows` 0, no sink): the app's count on
/// click, which only wants each result's total.
fn counts_only(max_rows: usize, out: &QueryOutcome) -> bool {
    max_rows == 0 && out.sink.is_none()
}

/// The `aggregate` that counts what a `find` or an `aggregate` returns, on
/// the server (`$count`): a find's filter, skip and limit as stages (its
/// sort and projection don't change how many), an aggregate's pipeline as
/// it is. `None` when the command has something a pipeline can't take
/// (`min`/`max`, a tailable cursor…): its documents are counted instead.
fn count_command(cmd: &Document) -> Option<Document> {
    let (first, coll) = cmd.iter().next()?;
    let coll = coll.as_str()?.to_string();
    // What an `aggregate` keeps of the command (the rest is the cursor's).
    const KEEP: &[&str] = &[
        "collation",
        "hint",
        "comment",
        "maxTimeMS",
        "readConcern",
        "let",
        "allowDiskUse",
    ];
    let mut count = doc! { "aggregate": coll };
    let mut pipeline: Vec<Bson> = Vec::new();
    match first.as_str() {
        "find" => {
            const COUNT_FREE: &[&str] = &["projection", "sort", "batchSize", "singleBatch"];
            for (k, v) in cmd.iter().skip(1) {
                match k.as_str() {
                    "filter" => pipeline.insert(0, Bson::Document(doc! { "$match": v.clone() })),
                    "skip" | "limit" => {}
                    k if KEEP.contains(&k) || COUNT_FREE.contains(&k) => {}
                    _ => return None,
                }
            }
            let int = |k: &str| match cmd.get(k) {
                Some(Bson::Int32(n)) => Some(i64::from(*n)),
                Some(Bson::Int64(n)) => Some(*n),
                Some(Bson::Double(n)) => Some(*n as i64),
                _ => None,
            };
            if let Some(n) = int("skip").filter(|n| *n > 0) {
                pipeline.push(Bson::Document(doc! { "$skip": n }));
            }
            // A negative limit is a single batch of that many.
            if let Some(n) = int("limit").map(i64::abs).filter(|n| *n > 0) {
                pipeline.push(Bson::Document(doc! { "$limit": n }));
            }
        }
        "aggregate" => {
            pipeline = cmd.get_array("pipeline").ok()?.clone();
            for (k, _) in cmd.iter().skip(1) {
                if !(KEEP.contains(&k.as_str()) || matches!(k.as_str(), "pipeline" | "cursor")) {
                    return None;
                }
            }
        }
        _ => return None,
    }
    pipeline.push(Bson::Document(doc! { "$count": "n" }));
    count.insert("pipeline", pipeline);
    count.insert("cursor", Document::new());
    for k in KEEP {
        if let Some(v) = cmd.get(*k) {
            count.insert(*k, v.clone());
        }
    }
    Some(count)
}

fn count_of(r: &Document, key: &str) -> u64 {
    match r.get(key) {
        Some(Bson::Int32(n)) => *n as u64,
        Some(Bson::Int64(n)) => *n as u64,
        Some(Bson::Double(n)) => *n as u64,
        _ => 0,
    }
}

fn check_write_errors(r: &Document) -> Result<()> {
    let fail = |d: &Document| {
        let mut se = ScriptError::new(d.get_str("errmsg").unwrap_or("error de escritura"));
        if let Some(code) = d
            .get("code")
            .and_then(|c| c.as_i32().or_else(|| c.as_i64().map(|n| n as i32)))
        {
            se = se.with_code(code.to_string());
        }
        Err(Error::Statement(Box::new(se)))
    };
    if let Some(e) = r
        .get_array("writeErrors")
        .ok()
        .and_then(|a| a.first())
        .and_then(Bson::as_document)
    {
        return fail(e);
    }
    if let Ok(e) = r.get_document("writeConcernError") {
        return fail(e);
    }
    Ok(())
}

/// The fields the results type `binData` (bytes, not a vector).
fn bin_fields(types: &[ResultColumn]) -> std::collections::HashSet<String> {
    types
        .iter()
        .filter(|c| c.vector.is_none() && c.type_name == "binData")
        .map(|c| c.name.clone())
        .collect()
}

fn scalar(out: &mut QueryOutcome, name: &str, v: &Bson) -> Result<()> {
    out.begin_result(vec![ResultColumn {
        name: name.into(),
        type_name: convert::type_name(v).into(),
        vector: None,
    }]);
    out.push_row(vec![convert::cell(v)], usize::MAX);
    Ok(())
}

/// One row per document, columns = the union of their keys.
fn push_docs(out: &mut QueryOutcome, docs: &[Document], max_rows: usize) {
    push_docs_with(out, docs, max_rows, &Default::default());
}

/// [`push_docs`] with the vector columns marked: their cells are the
/// vector's numbers as text, whole (an array or a BinData vector alike).
fn push_docs_with(
    out: &mut QueryOutcome,
    docs: &[Document],
    max_rows: usize,
    vectors: &std::collections::HashMap<String, ResultColumn>,
) {
    let keys = convert::union_keys(docs);
    out.begin_result(
        keys.iter()
            .map(|k| match vectors.get(k) {
                Some(c) => c.clone(),
                None if all_binary(docs, k) => ResultColumn::new(k.clone(), "binData"),
                None => ResultColumn::new(k.clone(), ""),
            })
            .collect(),
    );
    for d in docs {
        out.push_row(
            keys.iter()
                .map(|k| match d.get(k) {
                    None => serde_json::Value::Null,
                    Some(v) if vectors.contains_key(k) => vector::text_of(v)
                        .map(serde_json::Value::String)
                        .unwrap_or_else(|| convert::cell(v)),
                    Some(v) => convert::cell(v),
                })
                .collect(),
            max_rows,
        );
    }
}

/// Whether a `find`'s documents come with their `_id` as stored: no
/// projection, or one that leaves `_id` alone (`_id: 1`, or only other
/// fields). One that trims it (`"_id.a": 1`, `_id: { a: 1 }`), computes it
/// (`_id: "$x"`, `_id: { $concat: … }`) or drops it (`_id: 0`) gives values
/// that may be another document's key, or none.
fn keeps_id(cmd: &Document) -> bool {
    let projection = match cmd.get("projection") {
        None | Some(Bson::Null) => return true,
        Some(Bson::Document(p)) => p,
        Some(_) => return false,
    };
    projection.iter().all(|(k, v)| {
        if k == "_id" {
            match v {
                Bson::Boolean(b) => *b,
                Bson::Int32(n) => *n != 0,
                Bson::Int64(n) => *n != 0,
                Bson::Double(n) => *n != 0.0,
                _ => false,
            }
        } else {
            !k.starts_with("_id.")
        }
    })
}

/// The exact keys of a result's rows (`StatementResult::row_keys`), for a
/// `find` whose documents come with their `_id` as stored ([`keeps_id`]):
/// a compound `_id` (a document or an array), which its cell shows as
/// relaxed JSON, as `{"_id": <its Extended JSON>}` ([`convert::exact`]);
/// any other `_id` as null, its cell being the key the scripts take. `None`
/// when no `_id` is compound: the cells are the keys.
fn row_keys(docs: &[Document]) -> Option<Vec<serde_json::Value>> {
    let compound = |d: &Document| matches!(d.get("_id"), Some(Bson::Document(_) | Bson::Array(_)));
    if !docs.iter().any(compound) {
        return None;
    }
    Some(
        docs.iter()
            .map(|d| match d.get("_id") {
                Some(id @ (Bson::Document(_) | Bson::Array(_))) => {
                    serde_json::json!({ "_id": convert::exact(id) })
                }
                _ => serde_json::Value::Null,
            })
            .collect(),
    )
}

/// Every document that has the field `k` (not null) holds a BinData
/// there, and one does at least: the column is typed `binData`, so an edit
/// or a file loaded into it is written back as bytes (see
/// [`ddl::update_script_bin`]).
fn all_binary(docs: &[Document], k: &str) -> bool {
    let mut seen = false;
    for d in docs {
        match d.get(k) {
            None | Some(Bson::Null) => {}
            Some(Bson::Binary(_)) => seen = true,
            Some(_) => return false,
        }
    }
    seen
}

/// `db.<name>.find({}).limit(n)`, or `db.getCollection("…")` for names
/// that aren't plain identifiers.
fn browse_text(name: &str, limit: u32) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        format!("db.{name}.find({{}}).limit({limit})")
    } else {
        format!(
            "db.getCollection({}).find({{}}).limit({limit})",
            serde_json::Value::String(name.into())
        )
    }
}

fn clip(s: &str, n: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        one
    } else {
        format!("{}…", one.chars().take(n).collect::<String>())
    }
}

async fn kill_tagged(client: Client, tag: String) {
    let admin = client.database("admin");
    let filter = doc! { "currentOp": 1, "$or": [
        { "command.comment": tag.as_str() },
        { "cursor.originatingCommand.comment": tag.as_str() },
    ] };
    let Ok(r) = admin.run_command(filter).await else {
        return;
    };
    for op in r.get_array("inprog").map(|a| a.as_slice()).unwrap_or(&[]) {
        if let Some(id) = op.as_document().and_then(|d| d.get("opid")) {
            let _ = admin
                .run_command(doc! { "killOp": 1, "op": id.clone() })
                .await;
        }
    }
}

#[async_trait]
impl Session for MongoSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(shell::changes(text))
    }
    async fn server_version(&mut self) -> Result<String> {
        let r = self
            .client
            .database("admin")
            .run_command(doc! { "buildInfo": 1 })
            .await
            .map_err(err)?;
        let version = r.get_str("version").unwrap_or("?");
        Ok(
            match (
                self.flavor,
                r.get_document("ferretdb")
                    .and_then(|f| f.get_str("version")),
            ) {
                (_, Ok(fv)) => format!(
                    "FerretDB {} (compatible con MongoDB {version})",
                    fv.trim_start_matches('v')
                ),
                (Flavor::DocumentDb, _) => {
                    format!("Amazon DocumentDB (compatible con MongoDB {version})")
                }
                _ => format!("MongoDB {version}"),
            },
        )
    }

    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        monitor::snapshot(&self.client, self.flavor).await
    }

    /// Only admin commands that read (buildInfo, getParameter…): nothing
    /// for read-only mode to refuse.
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        settings::read(self, database).await
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        blocking::blocking(&self.client, self.flavor).await
    }

    async fn kill_session(&mut self, id: &str) -> Result<()> {
        self.refuse_if_read_only("Conexión de solo lectura: no se pueden terminar operaciones.")?;
        blocking::kill(&self.client, self.flavor, id).await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        processes::processes(&self.client, self.flavor, &self.tag).await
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
        top_statements::statement_plan(self, which).await
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        self.refuse_if_read_only("Conexión de solo lectura: no se pueden cancelar operaciones.")?;
        processes::cancel(&self.client, self.flavor, &self.tag, id).await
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
            Some(state) => profiler::stop(state).await,
            None => Ok(()),
        }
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

    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        transfer::write_rows(self, spec, columns, source, progress).await
    }

    /// For `copy_native`.
    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        Some(self)
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let cmd = doc! { "listDatabases": 1, "nameOnly": true, "authorizedDatabases": true };
        match self.client.database("admin").run_command(cmd).await {
            Ok(r) => {
                let mut v: Vec<String> = r
                    .get_array("databases")
                    .map(|a| a.as_slice())
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|d| d.as_document()?.get_str("name").ok().map(str::to_string))
                    .collect();
                if !v.iter().any(|n| n == self.db.name()) {
                    v.push(self.db.name().to_string());
                }
                v.sort();
                Ok(v)
            }
            // Without the privilege, at least the session's database.
            Err(e) if matches!(e.kind.as_ref(), ErrorKind::Command(_)) => {
                Ok(vec![self.db.name().to_string()])
            }
            Err(e) => Err(err(e)),
        }
    }

    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        stats::row_estimates(self).await
    }

    /// MongoDB keeps no comments on collections, views or indexes.
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let cmd = doc! { "listCollections": 1, "nameOnly": true, "authorizedCollections": true };
        let docs = self.first_batch(cmd, usize::MAX).await?;
        let mut v: Vec<DbObject> = docs.iter().filter_map(objects_page::object).collect();
        v.sort_by_key(|a| a.name.to_lowercase());
        Ok(v)
    }

    /// One filtered `listCollections` (see `objects_page`).
    async fn list_objects_page(
        &mut self,
        q: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(q).await
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let cmd = doc! { "aggregate": &obj.name, "pipeline": [{ "$sample": { "size": 100 } }], "cursor": {} };
        let docs = self.first_batch(cmd, 100).await?;
        Ok(convert::infer_columns(&docs))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let spec = self
            .first_batch(
                doc! { "listCollections": 1, "filter": { "name": &obj.name } },
                1,
            )
            .await?;
        let Some(mut spec) = spec.into_iter().next() else {
            return Ok(None);
        };
        spec.remove("idIndex");
        // A view: the command that creates it (what the schema compare runs).
        if spec.get_str("type") == Ok("view") {
            return Ok(Some(ddl::view_definition(
                &obj.name,
                spec.get_document("options").ok(),
            )));
        }
        if let Ok(ix) = self
            .first_batch(doc! { "listIndexes": &obj.name }, usize::MAX)
            .await
        {
            spec.insert("indexes", ix);
        }
        match self.search_indexes(&self.db, &obj.name).await {
            Ok(search) if !search.is_empty() => {
                spec.insert("searchIndexes", search);
            }
            Ok(_) => {}
            Err(e) => {
                spec.insert("searchIndexesError", e);
            }
        }
        let v = Bson::Document(spec).into_relaxed_extjson();
        Ok(Some(serde_json::to_string_pretty(&v)?))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        browse_text(&obj.name, limit)
    }

    /// One `find` per collection whose `$or` holds a condition per field
    /// (see [`value_search`]); `None` for the whole database.
    async fn search_values(
        &mut self,
        search: &dbine_driver::value_search::ValueSearch,
    ) -> Result<Option<dbine_driver::value_search::ValueSearchReport>> {
        let Some(table) = &search.table else {
            return Ok(None);
        };
        let Some(text) = value_search::request(table, search) else {
            return Ok(Some(Default::default()));
        };
        let mut out = QueryOutcome::default();
        self.execute(&text, search.row_limit() as usize, &mut out)
            .await?;
        Ok(Some(value_search::report(search, &out)))
    }

    /// As `mongosh --file`: a script that doesn't parse runs nothing, and
    /// the first failing statement stops it.
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let units = shell::parse_units(text).map_err(|e| {
            Error::Statement(Box::new(
                ScriptError::new(e.message)
                    .at_offset(e.offset)
                    .at_line(e.line),
            ))
        })?;
        if units.is_empty() {
            return Err(Error::Query("No hay nada para ejecutar.".into()));
        }
        let own = out.current_statement.is_none();
        self.interrupted.store(false, Ordering::SeqCst);
        for (i, u) in units.into_iter().enumerate() {
            if self.interrupted.load(Ordering::SeqCst) {
                return Err(Error::Cancelled);
            }
            let step = Step::start(out, own, i, u.start, u.line);
            let r = match u.item {
                Item::Run(stmt) => self.run_checked(stmt, max_rows, out).await,
                Item::Use(name) => self.use_db(&name, out),
                Item::Show(what) => self.show(&what, max_rows, out).await,
            };
            let r = r.map_err(|e| {
                if self.interrupted.load(Ordering::SeqCst) {
                    Error::Cancelled
                } else {
                    e
                }
            });
            step.end(out, r)?;
        }
        Ok(())
    }

    /// `explain` with verbosity `queryPlanner` (estimated) or
    /// `executionStats` (actual). With `executionStats` MongoDB runs the
    /// query plan but does not apply the modifications of an update,
    /// delete or findAndModify, so a write's figures come from that dry run
    /// and the write itself runs once afterwards. Aggregations with
    /// `$out`/`$merge` only get the `queryPlanner` plan.
    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let stmts = shell::parse_script_text(text).map_err(Error::Query)?;
        if stmts.is_empty() {
            return Err(Error::Query("No hay nada para ejecutar.".into()));
        }
        for (src, stmt) in stmts {
            // An explicit `.explain()` / `{ explain: … }`: plan its command.
            let stmt = match stmt.cmd.iter().next() {
                Some((k, Bson::Document(inner))) if k == "explain" => {
                    shell::command_stmt(inner.clone(), stmt.admin)
                }
                _ => stmt,
            };
            let writes = shell::write_reason(&stmt.cmd);
            if analyze && self.read_only {
                if let Some(w) = &writes {
                    return Err(Error::Query(format!(
                        "Conexión de solo lectura: se bloqueó `{w}`. Solo se permiten lecturas (find, aggregate, count, distinct, list…)."
                    )));
                }
            }
            let name = stmt
                .cmd
                .keys()
                .next()
                .map(|k| k.to_ascii_lowercase())
                .unwrap_or_default();
            if !plan::explainable(&name) {
                out.info(format!(
                    "`{}`: el comando {name} no tiene plan de ejecución.",
                    clip(&src, 80)
                ));
                if analyze {
                    self.run(stmt, max_rows, out).await?;
                }
                continue;
            }
            let pipeline_writes = name == "aggregate" && writes.is_some();
            let actual = analyze && !pipeline_writes;
            let verbosity = if actual {
                "executionStats"
            } else {
                "queryPlanner"
            };
            let db = if stmt.admin {
                self.client.database("admin")
            } else {
                self.db.clone()
            };
            let reply = db
                .run_command(doc! { "explain": stmt.cmd.clone(), "verbosity": verbosity })
                .await
                .map_err(err)?;
            let p = plan::from_explain(&src, &name, &reply, actual);
            if analyze {
                self.run(stmt, max_rows, out).await?;
            }
            out.plans.push(p);
        }
        Ok(())
    }

    /// Collections and views with the fields of a `$sample` of 100
    /// documents (plus those a `$jsonSchema` validator declares), `_id` as
    /// primary key, the indexes and the creation options.
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let infos = self
            .first_batch(
                doc! { "listCollections": 1, "authorizedCollections": true },
                usize::MAX,
            )
            .await?;
        let mut out = Vec::new();
        for info in infos {
            let Ok(name) = info.get_str("name") else {
                continue;
            };
            if name.starts_with("system.") {
                continue;
            }
            let view = info.get_str("type") == Ok("view");
            let sample = doc! { "aggregate": name, "pipeline": [{ "$sample": { "size": 100 } }], "cursor": {} };
            let columns = self
                .first_batch(sample, 100)
                .await
                .map(|docs| convert::infer_columns(&docs))
                .unwrap_or_default()
                .into_iter()
                .map(|c| ColumnDef {
                    name: c.name,
                    data_type: c.data_type,
                    nullable: c.nullable,
                    ..Default::default()
                })
                .collect();
            let (indexes, search) = if view {
                (Vec::new(), Ok(Vec::new()))
            } else {
                (
                    self.first_batch(doc! { "listIndexes": name }, usize::MAX)
                        .await
                        .unwrap_or_default(),
                    self.search_indexes(&self.db, name).await,
                )
            };
            let mut t = ddl::table_schema_with(
                &info,
                columns,
                &indexes,
                search.as_deref().unwrap_or_default(),
            );
            // The vector search names these indexes, and the hybrid search
            // the text ones (see `search`).
            if let (Ok(docs), false) = (&search, view) {
                search::note(name, &t.indexes);
                search::note_text(name, docs);
            }
            // Not read now (no permission, mongot not up yet…): said, so a
            // copy or a compare doesn't leave them out without a word.
            if let Err(e) = search {
                t.warnings.push(format!(
                    "No se pudieron leer los índices de búsqueda de «{name}» ({e}): la copia, la comparación y la sincronización no los incluyen."
                ));
            }
            out.push(t);
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        Ok(out)
    }

    /// MongoDB creates databases lazily, when their first collection is
    /// created: this one gets an empty `_dbine` collection, which can be
    /// dropped once the database has collections of its own.
    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.refuse_if_read_only("Conexión de solo lectura: no se puede crear una base.")?;
        ddl::check_database_name(name)?;
        let names = self.client.list_database_names().await.map_err(err)?;
        if names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return Err(Error::Query(format!("la base «{name}» ya existe")));
        }
        self.client
            .database(name)
            .create_collection("_dbine")
            .await
            .map_err(err)
    }

    async fn drop_database(&mut self, name: &str) -> Result<()> {
        self.refuse_if_read_only("Conexión de solo lectura: no se puede borrar una base.")?;
        if ddl::is_system_database(name) {
            return Err(Error::Query(format!(
                "«{name}» es una base del sistema de MongoDB y no se borra"
            )));
        }
        self.client.database(name).drop().await.map_err(err)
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

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        security::principals(self).await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        security::grants(self, principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        Ok(security::privileges(self).await)
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let client = self.client.clone();
        let tag = self.tag.clone();
        let interrupted = self.interrupted.clone();
        Some(Arc::new(move || {
            interrupted.store(true, Ordering::SeqCst);
            handle.spawn(kill_tagged(client.clone(), tag.clone()));
        }))
    }

    /// `connectionStatus` with `showPrivileges` (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        permissions::check(self, database).await
    }

    /// One field of one document by its key (`_id`, see
    /// [`ddl::cell_find`]), converted up to the viewer's limit; no document
    /// (a result without columns: they come from the documents found) is
    /// not found.
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        let text = ddl::cell_find(&req.table.name, &req.key, &req.column)?;
        dbine_driver::cell::read_cell(self, &text, &req.column, req.max_bytes).await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        self.index_usage_report(table).await
    }

    /// A view's `viewOn` and pipeline (see [`references`]).
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        self.references_report(target, scan).await
    }

    /// The whole database's lineage: its views' definitions in one
    /// `listCollections` (see `lineage`).
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        self.lineage_of(database, scope, scan).await
    }

    /// Operators and shell methods for the version `buildInfo` reports (see
    /// [`functions`]).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        let version = self
            .client
            .database("admin")
            .run_command(doc! { "buildInfo": 1 })
            .await
            .ok()
            .and_then(|r| r.get_str("version").ok().map(str::to_string));
        Ok(functions::catalog(self.flavor, version.as_deref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The count on click as one `$count` pipeline: a find's filter, skip
    /// and limit (its sort and projection left out), an aggregate's own
    /// pipeline; options a pipeline can't take count the documents instead.
    #[test]
    fn counts_are_count_pipelines() {
        let c = count_command(&doc! {
            "find": "t", "filter": { "a": 1 }, "sort": { "b": 1 }, "projection": { "a": 1 },
            "skip": 5_i64, "limit": -20_i64, "singleBatch": true, "collation": { "locale": "es" }, "comment": "tag"
        })
        .unwrap();
        assert_eq!(
            c,
            doc! {
                "aggregate": "t",
                "pipeline": [{ "$match": { "a": 1 } }, { "$skip": 5_i64 }, { "$limit": 20_i64 }, { "$count": "n" }],
                "cursor": {}, "collation": { "locale": "es" }, "comment": "tag"
            }
        );
        let c = count_command(&doc! { "find": "t", "limit": 0_i64 }).unwrap();
        assert_eq!(c.get_array("pipeline").unwrap().len(), 1);
        let c = count_command(&doc! {
            "aggregate": "t", "pipeline": [{ "$match": {} }], "cursor": { "batchSize": 10 }, "allowDiskUse": true
        })
        .unwrap();
        assert_eq!(
            c,
            doc! {
                "aggregate": "t", "pipeline": [{ "$match": {} }, { "$count": "n" }], "cursor": {}, "allowDiskUse": true
            }
        );
        assert!(count_command(&doc! { "find": "t", "max": { "_id": 1 } }).is_none());
        assert!(count_command(&doc! { "listCollections": 1 }).is_none());
        let mut o = QueryOutcome::default();
        assert!(counts_only(0, &o));
        assert!(!counts_only(1, &o));
        o.sink = Some(dbine_driver::RowSinkRef(std::sync::Arc::new(
            std::sync::Mutex::new(NoRows),
        )));
        assert!(!counts_only(0, &o));
    }

    struct NoRows;
    impl dbine_driver::RowSink for NoRows {
        fn begin(&mut self, _: usize, _: &[ResultColumn]) -> std::io::Result<()> {
            Ok(())
        }
        fn row(&mut self, _: usize, _: &[serde_json::Value]) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// An index's name from the source can't add a command to the script:
    /// a line break in it stays inside the `//` warning (security scan F1).
    #[test]
    fn a_line_break_in_an_index_name_stays_in_the_warning() {
        let t = dbine_driver::TableSchema {
            name: "c".into(),
            columns: vec![dbine_driver::ColumnDef {
                name: "v".into(),
                data_type: "vector(3)".into(),
                ..Default::default()
            }],
            indexes: vec![dbine_driver::IndexDef {
                name: "x\ndb.dropDatabase()//".into(),
                columns: vec!["v".into()],
                vector: Some(dbine_driver::VectorIndex {
                    algorithm: Some("ivfflat".into()),
                    metric: Some("ip".into()),
                    params: [("lists".to_string(), "10".to_string())]
                        .into_iter()
                        .collect(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let d = MongoDriver {
            flavor: Flavor::Mongo,
        };
        let parts = dbine_driver::DdlParts {
            create: true,
            indexes: true,
            ..Default::default()
        };
        let text = d.table_ddl(&t, parts).unwrap();
        assert!(text.starts_with("// "), "{text}");
        assert!(
            !text
                .lines()
                .any(|l| l.trim_start().starts_with("db.dropDatabase")),
            "{text}"
        );
        // As the driver runs it: the collection and its index, and nothing
        // else (the name stays escaped inside the index's JSON).
        let stmts = shell::parse_script(&text).unwrap();
        assert_eq!(stmts.len(), 2, "{text}");
        assert!(
            stmts.iter().all(|st| !st.cmd.contains_key("dropDatabase")),
            "{text}"
        );
    }

    #[test]
    fn browse_query_quotes_odd_names() {
        assert_eq!(browse_text("users", 50), "db.users.find({}).limit(50)");
        assert_eq!(
            browse_text("my-coll", 50),
            "db.getCollection(\"my-coll\").find({}).limit(50)"
        );
        // What browse_query writes, the parser reads back.
        for n in ["users", "my-coll", "a.b", "stats", "getCollection"] {
            let st = shell::parse_script(&browse_text(n, 5)).unwrap();
            assert_eq!(st[0].cmd.get_str("find"), Ok(n));
        }
    }

    #[test]
    fn kerberos_logins() {
        let mut cfg = ConnectionConfig {
            username: Some("ana@CONTOSO.LOCAL".into()),
            password: Some("x".into()),
            ..Default::default()
        };
        // Unchanged: user and password, SCRAM by default.
        let c = credential(&cfg, Flavor::Mongo).unwrap().unwrap();
        assert_eq!((c.mechanism, c.password.as_deref()), (None, Some("x")));
        cfg.options.insert("auth".into(), AUTH_KERBEROS.into());
        cfg.options
            .insert("kerberos_service".into(), "mongosvc".into());
        let c = credential(&cfg, Flavor::Mongo).unwrap().unwrap();
        assert_eq!(c.mechanism, Some(AuthMechanism::Gssapi));
        assert_eq!(
            (c.username.as_deref(), c.password, c.source.as_deref()),
            (Some("ana@CONTOSO.LOCAL"), None, Some("$external"))
        );
        assert_eq!(
            c.mechanism_properties.unwrap().get_str("SERVICE_NAME"),
            Ok("mongosvc")
        );
        // Only MongoDB offers it.
        assert_eq!(
            credential(&cfg, Flavor::Ferret).unwrap().unwrap().mechanism,
            None
        );
        cfg.username = None;
        assert!(matches!(
            credential(&cfg, Flavor::Mongo),
            Err(Error::AuthFailed(_))
        ));
        // The form: the password and auth database only for passwords.
        let info = build_info(Flavor::Mongo);
        let when = |k: &str| {
            info.fields
                .iter()
                .find(|f| f.key == k)
                .and_then(|f| f.when.as_ref())
                .map(|w| w.values.clone())
        };
        assert_eq!(when("password"), Some(vec![AUTH_PASSWORD]));
        assert_eq!(when("kerberos_service"), Some(vec![AUTH_KERBEROS]));
        assert!(build_info(Flavor::DocumentDb)
            .fields
            .iter()
            .all(|f| f.key != "auth" && f.when.is_none()));
    }

    /// Every flavor cuts a script into the units `execute` numbers, also
    /// the scripts this driver writes for the grid and data compare.
    #[test]
    fn split_script_gives_one_statement_per_unit() {
        let target = ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "clientes".into(),
        };
        let cols = vec!["_id".to_string(), "nombre".to_string()];
        let rows: Vec<Vec<serde_json::Value>> = (1..=3)
            .map(|i| vec![serde_json::json!(i), serde_json::json!(format!("n;{i}"))])
            .collect();
        let changes: Vec<dbine_driver::RowChange> = (1..=2)
            .map(|i| dbine_driver::RowChange {
                key: vec![("_id".into(), serde_json::json!(i))],
                set: vec![("nombre".into(), serde_json::json!("x\ny"))],
                row: vec![],
                ..Default::default()
            })
            .collect();
        let keys = vec![vec![("_id".to_string(), serde_json::json!(9))]];
        for d in drivers() {
            let id = d.info().id;
            let texts = |t: &str| -> Vec<String> {
                d.split_script(t).into_iter().map(|s| s.text).collect()
            };
            assert_eq!(
                texts("db.a.find({})\ndb.b.find({})"),
                ["db.a.find({})", "db.b.find({})"],
                "{id}"
            );
            assert_eq!(
                texts("use test\nshow collections"),
                ["use test", "show collections"],
                "{id}"
            );
            assert_eq!(
                texts("db.a.aggregate([\n  { $match: {} },\n  { $count: 'n' }\n])\ndb.b.countDocuments({})"),
                [
                    "db.a.aggregate([\n  { $match: {} },\n  { $count: 'n' }\n])",
                    "db.b.countDocuments({})"
                ],
                "{id}"
            );
            assert_eq!(texts(&browse_text("my-coll", 5)).len(), 1, "{id}");
            for script in [
                d.insert_script(&target, &cols, &rows),
                d.update_script(&target, &changes),
                d.delete_script(&target, &keys),
            ] {
                let script = script.unwrap();
                let units = shell::parse_units(&script).unwrap();
                let split = d.split_script(&script);
                assert_eq!(split.len(), units.len(), "{id}: {script}");
                for (s, u) in split.iter().zip(&units) {
                    assert_eq!((s.start, s.line), (u.start, u.line), "{id}: {script}");
                    assert_eq!(shell::parse_units(&s.text).unwrap()[0].item, u.item);
                }
            }
        }
    }

    #[test]
    fn typed_scripts_write_the_columns_form() {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let target = ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "typed_forms_test".into(),
        };
        let d = &drivers()[0];
        let rows = vec![vec![
            serde_json::json!(1),
            serde_json::json!([1.0, -2.0, 3.0]),
            serde_json::json!([1.0, 0.0, 1.0]),
            serde_json::json!([0.5, 0.25, 1.0]),
            serde_json::json!([1.0, 2.0, 3.0]),
        ]];
        let cols = [
            ResultColumn::new("_id", "int"),
            ResultColumn::new("q", "vector(3, int8)"),
            ResultColumn::new("b", "vector(3, bit)"),
            ResultColumn::new("f", "vector(3, float32)"),
            ResultColumn::new("a", "vector(3)"),
        ];
        // A recent result said `a` holds int8 BinData: its type wins.
        vector::note_binary_fields(
            "typed_forms_test",
            &[("a".into(), dbine_driver::VectorElement::I8)],
        );
        let ins = d.insert_script_typed(&target, &cols, &rows).unwrap();
        let lit = |v: &[f64], el| format!("BinData(9, \"{}\")", b64(&vector::encode(v, el).bytes));
        use dbine_driver::VectorElement as E;
        assert!(
            ins.contains(&format!("\"q\": {}", lit(&[1.0, -2.0, 3.0], E::I8))),
            "{ins}"
        );
        assert!(
            ins.contains(&format!("\"b\": {}", lit(&[1.0, 0.0, 1.0], E::Bit))),
            "{ins}"
        );
        assert!(
            ins.contains(&format!("\"f\": {}", lit(&[0.5, 0.25, 1.0], E::F32))),
            "{ins}"
        );
        assert!(ins.contains("\"a\": [1.0,2.0,3.0]"), "{ins}");
        // It runs as the shell reads it.
        let st = crate::shell::parse_script(&ins).unwrap();
        assert_eq!(st.len(), 1);
        // Untyped: as before, recent results decide.
        let names: Vec<String> = cols.iter().map(|c| c.name.clone()).collect();
        let old = d.insert_script(&target, &names, &rows).unwrap();
        assert!(old.contains("\"q\": [1.0,-2.0,3.0]"), "{old}");
        assert!(
            old.contains(&format!("\"a\": {}", lit(&[1.0, 2.0, 3.0], E::I8))),
            "{old}"
        );
        // DocumentDB indexes arrays only.
        let docdb = &drivers()[2];
        let ins = docdb.insert_script_typed(&target, &cols, &rows).unwrap();
        assert!(!ins.contains("BinData"), "{ins}");

        // An update without the grid's row: the type says the element.
        let change = dbine_driver::RowChange {
            key: vec![("_id".into(), serde_json::json!(1))],
            set: vec![("q".into(), serde_json::json!([4.0, 5.0]))],
            row: Vec::new(),
            ..Default::default()
        };
        let upd = d
            .update_script_typed(&target, std::slice::from_ref(&change), &cols)
            .unwrap();
        assert!(!upd.contains("$switch"), "{upd}");
        assert!(upd.contains(&lit(&[4.0, 5.0], E::I8)), "{upd}");
        let untyped = d
            .update_script(&target, std::slice::from_ref(&change))
            .unwrap();
        assert!(untyped.contains("$switch"), "{untyped}");
        let st = crate::shell::parse_script(&upd).unwrap();
        assert!(st[0].cmd.get_array("updates").is_ok());
        let upd = docdb
            .update_script_typed(&target, std::slice::from_ref(&change), &cols)
            .unwrap();
        assert!(!upd.contains("BinData"), "{upd}");
    }

    #[test]
    fn info_is_consistent() {
        let ids: Vec<&str> = drivers().iter().map(|d| d.info().id).collect();
        assert_eq!(ids, ["mongodb", "ferretdb", "documentdb"]);
        for f in [Flavor::Mongo, Flavor::Ferret, Flavor::DocumentDb] {
            assert!(info(f)
                .fields
                .iter()
                .any(|x| x.key == "connection_string" && x.secret));
        }
        assert!(info(Flavor::DocumentDb)
            .fields
            .iter()
            .any(|x| x.key == "ca_file"));
    }

    /// (TLS on, skip verification, CA file) of the options a config gives.
    async fn tls_of(c: &ConnectionConfig, flavor: Flavor) -> Option<(bool, Option<String>)> {
        match client_options(c, flavor).await.unwrap().tls {
            Some(Tls::Enabled(t)) => Some((
                t.allow_invalid_certificates == Some(true),
                t.ca_file_path.map(|p| p.display().to_string()),
            )),
            Some(Tls::Disabled) | None => None,
        }
    }

    fn legacy(encrypt: bool, trust: bool, options: &[(&str, &str)]) -> ConnectionConfig {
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

    #[tokio::test]
    async fn legacy_pairs_keep_todays_tls() {
        for flavor in [Flavor::Mongo, Flavor::Ferret, Flavor::DocumentDb] {
            // ff, ft: no TLS; tf: verified; tt: allow invalid certificates.
            assert_eq!(tls_of(&legacy(false, false, &[]), flavor).await, None);
            assert_eq!(tls_of(&legacy(false, true, &[]), flavor).await, None);
            assert_eq!(
                tls_of(&legacy(true, false, &[]), flavor).await,
                Some((false, None))
            );
            assert_eq!(
                tls_of(&legacy(true, true, &[]), flavor).await,
                Some((true, None))
            );
        }
        // A saved `tls=true` turned TLS on with `encrypt` off; trust applied.
        for (trust, skip) in [(false, false), (true, true)] {
            assert_eq!(
                tls_of(&legacy(false, trust, &[("tls", "true")]), Flavor::Mongo).await,
                Some((skip, None))
            );
        }
        // DocumentDB: a CA file turned TLS on with `encrypt` off.
        let ca = [("ca_file", "/b.pem")];
        assert_eq!(
            tls_of(&legacy(false, false, &ca), Flavor::DocumentDb).await,
            Some((false, Some("/b.pem".into())))
        );
        assert_eq!(
            tls_of(&legacy(false, true, &ca), Flavor::DocumentDb).await,
            Some((true, Some("/b.pem".into())))
        );
        // MongoDB never read `ca_file`.
        assert_eq!(
            tls_of(&legacy(false, false, &ca), Flavor::Mongo).await,
            None
        );
    }

    #[tokio::test]
    async fn new_connections_verify_and_options_apply() {
        for flavor in [Flavor::Mongo, Flavor::Ferret, Flavor::DocumentDb] {
            let i = build_info(flavor);
            assert!(i.fields.iter().all(|f| !f.is_legacy_tls()));
            assert_eq!(i.tls, TlsSupport::Configurable);
            // A new connection: the fields' defaults.
            let defaults: Vec<(&str, &str)> = i
                .fields
                .iter()
                .filter(|f| f.tls.is_some() && !f.default.is_empty())
                .map(|f| (f.key, f.default))
                .collect();
            let c = legacy(false, false, &defaults);
            assert_eq!(c.tls_level(&i.fields), Some(TlsLevel::VerifyFull));
            assert_eq!(tls_of(&c, flavor).await, Some((false, None)));
            let ca_key = ca_field(flavor).key;
            let c = legacy(
                false,
                false,
                &[
                    ("tls", "true"),
                    ("tlsAllowInvalidCertificates", "true"),
                    (ca_key, "/ca.pem"),
                ],
            );
            assert_eq!(c.tls_level(&i.fields), Some(TlsLevel::Unverified));
            assert_eq!(
                tls_of(&c, flavor).await,
                Some((true, Some("/ca.pem".into())))
            );
            // Turned off, even with the bools and a CA file saying otherwise.
            let c = legacy(true, true, &[("tls", "false"), (ca_key, "/ca.pem")]);
            assert_eq!(tls_of(&c, flavor).await, None);
        }
        // A connection string: its own TLS, the fields don't apply.
        let c = legacy(
            true,
            true,
            &[("connection_string", "mongodb://h:27017/?tls=false")],
        );
        assert_eq!(tls_of(&c, Flavor::Mongo).await, None);
    }

    #[test]
    fn tls_failures_name_the_option() {
        let e = |m: &str| mongodb::error::Error::from(std::io::Error::other(m.to_string()));
        let msg = |r: Error| match r {
            Error::ConnectFailed(f) => (f.kind, f.message),
            other => panic!("{other:?}"),
        };
        let c = legacy(false, false, &[]);
        let (k, m) = msg(connect_failure(
            &c,
            e("invalid peer certificate: UnknownIssuer"),
        ));
        assert_eq!(k, dbine_driver::ConnectFailureKind::TlsUntrusted);
        assert!(m.contains("tlsCAFile") && m.contains("UnknownIssuer"));
        let mut t = c.clone();
        t.options
            .insert(TUNNEL_ORIGIN_HOST.into(), "db.example.com".into());
        let (_, m) = msg(connect_failure(
            &t,
            e("invalid peer certificate: NotValidForName"),
        ));
        assert!(m.contains("127.0.0.1") && m.contains("tlsAllowInvalidCertificates"));
        assert!(matches!(
            connect_failure(&c, e("connection refused")),
            Error::Connect(_)
        ));
    }

    #[tokio::test]
    async fn documentdb_disables_retryable_writes() {
        let mut c = ConnectionConfig {
            driver: "documentdb".into(),
            host: "h".into(),
            ..Default::default()
        };
        c.options
            .insert("ca_file".into(), "/tmp/global-bundle.pem".into());
        let o = client_options(&c, Flavor::DocumentDb).await.unwrap();
        assert_eq!(o.retry_writes, Some(false));
        match o.tls {
            Some(Tls::Enabled(t)) => assert_eq!(
                t.ca_file_path.as_deref(),
                Some(std::path::Path::new("/tmp/global-bundle.pem"))
            ),
            _ => panic!("TLS expected"),
        }
        let o = client_options(&c, Flavor::Mongo).await.unwrap();
        assert!(o.tls.is_none() && o.retry_writes.is_none());
    }

    /// A compound `_id`: its cell stays the relaxed JSON every other
    /// nested field shows (and exports, charts, copies take), the column
    /// untyped; the rows' exact keys go apart, in Extended JSON, and only
    /// for a `find` that keeps `_id` as stored.
    #[test]
    fn a_compound_id_keys_its_rows_apart_from_its_cell() {
        use mongodb::bson::oid::ObjectId;
        let oid = ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap();
        let docs = vec![
            doc! { "_id": { "a": 1, "b": "x" }, "n": 1 },
            doc! { "_id": "{\"a\":1}", "n": 2 },
            doc! { "_id": { "u": oid }, "n": 3 },
            doc! { "_id": oid, "n": 4 },
        ];
        let mut out = QueryOutcome::default();
        push_docs(&mut out, &docs, 10);
        let r = &out.results[0];
        assert_eq!(r.columns[0].type_name, "");
        assert_eq!(
            r.rows[2][0],
            serde_json::json!(r#"{"u":"65a1b2c3d4e5f60718293a4b"}"#)
        );
        assert!(r.row_keys.is_none());
        assert_eq!(
            row_keys(&docs).unwrap(),
            [
                serde_json::json!({"_id": {"a": 1, "b": "x"}}),
                serde_json::Value::Null,
                serde_json::json!({"_id": {"u": {"$oid": "65a1b2c3d4e5f60718293a4b"}}}),
                serde_json::Value::Null,
            ]
        );
        // No compound `_id`: the cells are the keys.
        assert!(row_keys(&[doc! { "_id": 1 }, doc! { "_id": oid }]).is_none());
    }

    /// The projections whose `_id` is the stored one: none, `_id: 1`, only
    /// other fields. Not one that trims, computes or drops it.
    #[test]
    fn only_a_projection_that_keeps_id_keys_the_rows() {
        let find = |p: Option<Document>| {
            let mut c = doc! { "find": "c", "filter": {} };
            if let Some(p) = p {
                c.insert("projection", p);
            }
            c
        };
        for p in [
            None,
            Some(doc! {}),
            Some(doc! { "_id": 1 }),
            Some(doc! { "_id": true, "n": 1 }),
            Some(doc! { "n": 1 }),
            Some(doc! { "n": 0 }),
            Some(doc! { "n.x": 1 }),
        ] {
            assert!(keeps_id(&find(p.clone())), "{p:?}");
        }
        for p in [
            doc! { "_id.a": 1, "n": 1 },
            doc! { "_id": { "a": 1 } },
            doc! { "_id": 0 },
            doc! { "_id": false },
            doc! { "_id": "$n" },
            doc! { "_id": { "$concat": ["$a", "x"] } },
            doc! { "_id": { "$literal": 1 } },
        ] {
            assert!(!keeps_id(&find(Some(p.clone()))), "{p:?}");
        }
    }
}
