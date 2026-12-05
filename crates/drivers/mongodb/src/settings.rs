//! "Comparar configuración" (docs/config-compare.md) on MongoDB, FerretDB
//! and Amazon DocumentDB:
//!
//! - **Version and edition:** `buildInfo` (its `modules`, `enterprise` on
//!   MongoDB Enterprise and Atlas, are the extensions); FerretDB's own
//!   version from its `ferretdb` field; Atlas and Azure Cosmos DB told by
//!   the hosts `hello` names.
//! - **Server parameters:** `getParameter` with `allParameters` and
//!   `showDetails` (`settableAtRuntime` / `settableAtStartup`, MongoDB 5.0+;
//!   older servers answer the plain values, read the same), the startup
//!   options of `getCmdLineOpts` (the parsed `mongod.conf` and command line:
//!   `net.port`, `storage.dbPath`… as dotted names, all needing a restart),
//!   the profiler's server-wide `slowms` and `sampleRate`, and the cluster
//!   parameters of `getClusterParameter` (6.0+, replica sets and sharded
//!   clusters).
//! - **Database:** its profiling level (`profile: -1`), the only setting
//!   MongoDB keeps per database.
//! - **Script** (MongoDB only), in the driver's console language:
//!   `db.adminCommand({setParameter: 1, …})`, `setFeatureCompatibilityVersion`,
//!   `setClusterParameter`, the `profile` command; what only `mongod.conf`
//!   sets (startup parameters and options) goes to the warnings with the
//!   lines to write there.
//!
//! FerretDB answers `getParameter` with four fixed values and has no
//! `setParameter`: its configuration (flags, `FERRETDB_*` variables, the
//! PostgreSQL behind it) isn't visible through the protocol. Amazon
//! DocumentDB keeps its settings in the cluster parameter group, which only
//! AWS's API shows. Both say so in the notes and have no script.
//!
//! Values that can hold a password or a key (`security.keyFile`,
//! `*Password*`…) are sealed. Paths, ports, addresses and replica-set
//! names are host-specific.

use crate::{err, Flavor, MongoSession};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use mongodb::bson::{doc, Bson, Document};

/// Every flavor reads; only MongoDB takes commands that change settings.
pub(crate) fn scripted(flavor: Flavor) -> bool {
    flavor == Flavor::Mongo
}

/// The feature compatibility version: changed with its own command.
const FCV: &str = "featureCompatibilityVersion";
/// The database's profiling level (`profile` command).
const PROFILE: &str = "profile";
/// The profiler's server-wide values (`profile` command on any database).
const SLOWMS: &str = "slowms";
const SAMPLE_RATE: &str = "sampleRate";
const PROFILER: &str = "Profiler";
const CLUSTER: &str = "Cluster parameters";

/// The cluster parameters `setClusterParameter` takes. Any other one
/// `getClusterParameter` lists (the server's own bookkeeping, like
/// `shardedClusterCardinalityForDirectConns` or `querySettings`) is
/// compared, never scripted.
const CLUSTER_PARAMETERS: &[&str] = &[
    "auditConfig",
    "changeStreamOptions",
    "changeStreams",
    "configServerReadPreferenceForCatalogQueries",
    "defaultMaxTimeMS",
    "fleCompactionOptions",
    "internalQueryCutoffForSampleFromRandomCursor",
    "pauseMigrationsDuringMultiUpdates",
];

/// The managed service behind the hosts `hello` names, if any.
fn service(hosts: &[String]) -> Option<&'static str> {
    let hosts: Vec<String> = hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
    if hosts.iter().any(|h| h.contains(".mongodb.net")) {
        Some("MongoDB Atlas")
    } else if hosts.iter().any(|h| h.contains(".cosmos.azure.com")) {
        Some("Azure Cosmos DB for MongoDB")
    } else {
        None
    }
}

/// A value as text with the contract's kind: arrays of strings are lists,
/// documents are compact JSON.
fn text(v: &Bson) -> (Option<String>, Option<&'static str>) {
    match v {
        Bson::Null | Bson::Undefined => (None, None),
        Bson::Boolean(b) => (Some(b.to_string()), Some("bool")),
        Bson::Int32(n) => (Some(n.to_string()), Some("integer")),
        Bson::Int64(n) => (Some(n.to_string()), Some("integer")),
        Bson::Double(f) => (Some(f.to_string()), Some("real")),
        Bson::Decimal128(d) => (Some(d.to_string()), Some("real")),
        Bson::String(s) => (Some(s.clone()), Some("string")),
        Bson::Array(a) if a.iter().all(|x| matches!(x, Bson::String(_))) => (
            Some(
                a.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Some("list"),
        ),
        other => (
            Some(other.clone().into_relaxed_extjson().to_string()),
            Some("string"),
        ),
    }
}

/// A feature flag (`{value: true, version: "7.0"}`) or a boxed value
/// (`{value: false}`) as its value.
fn unbox(v: &Bson) -> &Bson {
    if let Bson::Document(d) = v {
        if let Some(inner) = d.get("value") {
            if d.keys().all(|k| matches!(k.as_str(), "value" | "version")) {
                return inner;
            }
        }
    }
    v
}

/// The unit MongoDB's names carry (`…MS`, `…Secs`, `…Megabytes`…), case
/// and all; rates (`…PerSec`) have none.
fn unit(name: &str) -> Option<&'static str> {
    const UNITS: &[(&str, &str)] = &[
        ("Milliseconds", "ms"),
        ("Millisecs", "ms"),
        ("Millis", "ms"),
        ("MS", "ms"),
        ("Ms", "ms"),
        ("Microseconds", "us"),
        ("Micros", "us"),
        ("Seconds", "s"),
        ("Secs", "s"),
        ("Sec", "s"),
        ("Minutes", "min"),
        ("Mins", "min"),
        ("Hours", "h"),
        ("Megabytes", "MB"),
        ("MegaBytes", "MB"),
        ("MB", "MB"),
        ("GB", "GB"),
        ("Kilobytes", "kB"),
        ("KB", "kB"),
        ("Bytes", "B"),
    ];
    let lower = name.to_ascii_lowercase();
    if lower.ends_with("persec") || lower.ends_with("persecond") {
        return None;
    }
    UNITS
        .iter()
        .find(|(suffix, _)| name.ends_with(suffix))
        .map(|(_, u)| *u)
}

/// A group for a server parameter, from its name.
fn category(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    let starts = |s: &[&str]| s.iter().any(|x| n.starts_with(x));
    Some(if n.starts_with("featureflag") {
        "Feature flags"
    } else if n.starts_with("internal") {
        "Internal"
    } else if n.starts_with("wiredtiger") {
        "WiredTiger"
    } else if starts(&["tls", "ssl", "openssl"]) {
        "TLS"
    } else if starts(&["repl", "initialsync", "oplog", "rollback", "enableelection"]) {
        "Replication"
    } else if starts(&[
        "shard",
        "balancer",
        "chunk",
        "migrat",
        "rangedeleter",
        "analyzeshardkey",
    ]) {
        "Sharding"
    } else if starts(&[
        "auth",
        "sasl",
        "ldap",
        "scram",
        "enablelocalhostauthbypass",
        "kmip",
    ]) {
        "Security"
    } else if starts(&["diagnosticdata"]) {
        "Diagnostics"
    } else if starts(&["logcomponent", "loglevel", "quiet", "redactclientlogdata"]) {
        "Logging"
    } else if starts(&["flowcontrol"]) {
        "Flow control"
    } else if starts(&["ttl"]) {
        "TTL"
    } else {
        return None;
    })
}

/// A server parameter that names this host (a path, a port, its name).
fn host_parameter(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["path", "file", "dir", "directory", "port", "hostname"]
        .iter()
        .any(|s| n.ends_with(s))
        || n == "openssldiffiehellmanparameters"
}

/// A startup option (dotted) that names this host.
fn host_option(name: &str) -> bool {
    let leaf = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    name == "config"
        || ["path", "pathprefix", "file", "dir", "directory", "port"]
            .iter()
            .any(|s| leaf.ends_with(s))
        || matches!(
            leaf.as_str(),
            "bindip"
                | "bindipall"
                | "replsetname"
                | "replset"
                | "configdb"
                | "servername"
                | "servers"
                | "certificateselector"
                | "clustercertificateselector"
                | "servicename"
        )
}

/// A name whose value can hold a password, a key or a token.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "keyfile",
        "credential",
        "apikey",
        "privatekey",
    ]
    .iter()
    .any(|s| n.contains(s))
}

/// Where `getCmdLineOpts` says the startup values came from.
struct Startup {
    argv: Vec<String>,
    /// The parsed options (the `setParameter` section apart).
    parsed: Document,
    parameters: Document,
    config_file: bool,
}

impl Startup {
    fn from(reply: &Document) -> Self {
        let mut parsed = reply.get_document("parsed").cloned().unwrap_or_default();
        let parameters = match parsed.remove("setParameter") {
            Some(Bson::Document(d)) => d,
            _ => Document::new(),
        };
        Startup {
            argv: reply
                .get_array("argv")
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            config_file: parsed.contains_key("config"),
            parsed,
            parameters,
        }
    }

    /// Where a server parameter set at startup came from.
    fn parameter_source(&self, name: &str) -> Option<String> {
        if !self.parameters.contains_key(name) {
            return None;
        }
        let prefix = format!("{name}=");
        let on_line = self
            .argv
            .iter()
            .any(|a| a.trim_start_matches("--setParameter=").starts_with(&prefix));
        Some(
            if on_line || !self.config_file {
                "command line"
            } else {
                "configuration file"
            }
            .into(),
        )
    }
}

/// The options of `parsed` as dotted names (`net.port`), leaves only.
fn flatten(prefix: &str, d: &Document, out: &mut Vec<(String, Bson)>) {
    for (k, v) in d {
        let name = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            Bson::Document(inner) if !inner.is_empty() => flatten(&name, inner, out),
            _ => out.push((name, v.clone())),
        }
    }
}

/// A server parameter of `getParameter`'s reply (with `showDetails` or
/// without); `None` when it shows no value.
fn parameter(name: &str, entry: &Bson, startup: &Startup, flavor: Flavor) -> Option<Setting> {
    let (value, runtime, at_startup) = match entry {
        Bson::Document(d)
            if d.contains_key("settableAtRuntime") || d.contains_key("settableAtStartup") =>
        {
            (
                d.get("value")?,
                d.get_bool("settableAtRuntime").ok(),
                d.get_bool("settableAtStartup").ok(),
            )
        }
        v => (v, None, None),
    };
    let value = if name == FCV {
        match value {
            Bson::Document(d) => d.get("version").unwrap_or(value),
            v => v,
        }
    } else {
        unbox(value)
    };
    let (value, kind) = text(value);
    let fixed = flavor == Flavor::Ferret;
    let (restart, read_only) = if fixed {
        // FerretDB's are fixed: it has no setParameter.
        (None, true)
    } else if name == FCV {
        (Some(false), false)
    } else {
        match (runtime, at_startup) {
            (Some(true), _) => (Some(false), false),
            (Some(false), Some(true)) => (Some(true), false),
            (Some(false), Some(false)) => (None, true),
            _ => (None, false),
        }
    };
    let numeric = matches!(kind, Some("integer" | "real"));
    let mut s = Setting {
        category: category(name).map(str::to_string),
        unit: if numeric { unit(name) } else { None }.map(str::to_string),
        kind: kind.map(str::to_string),
        source: startup.parameter_source(name),
        restart,
        read_only,
        host_specific: host_parameter(name),
        ..Setting::server(name, value)
    };
    if kind == Some("string") && secret(name) {
        s.seal();
    }
    Some(s)
}

/// A startup option of `getCmdLineOpts` (`net.port`, `storage.dbPath`…).
fn option(name: String, value: &Bson, config_file: bool) -> Setting {
    let (text, kind) = text(value);
    let numeric = matches!(kind, Some("integer" | "real"));
    let leaf = name.rsplit('.').next().unwrap_or(&name).to_string();
    let mut s = Setting {
        category: Some(name.split('.').next().unwrap_or(&name).to_string()),
        unit: if numeric { unit(&leaf) } else { None }.map(str::to_string),
        kind: kind.map(str::to_string),
        source: Some(
            if config_file {
                "configuration file"
            } else {
                "command line"
            }
            .into(),
        ),
        restart: Some(true),
        host_specific: host_option(&name),
        ..Setting::server(name.clone(), text)
    };
    if secret(&leaf) {
        s.seal();
    }
    s
}

/// A failed read: a note when the server refused it (privileges, a command
/// the service doesn't have), the error when the connection is gone.
fn refused(e: mongodb::error::Error) -> Result<String> {
    match err(e) {
        Error::Query(m) => Ok(m),
        other => Err(other),
    }
}

/// Codes that mean the command doesn't apply here (a standalone, an older
/// server): nothing to note.
fn not_here(e: &mongodb::error::Error) -> bool {
    matches!(
        e.kind.as_ref(),
        mongodb::error::ErrorKind::Command(c)
            if c.code == 20 /* IllegalOperation */ || c.code == 59 /* CommandNotFound */
    )
}

pub(crate) async fn read(s: &MongoSession, database: Option<&str>) -> Result<ServerSettings> {
    let admin = s.client.database("admin");
    let mut out = ServerSettings::default();

    let build = admin
        .run_command(doc! { "buildInfo": 1 })
        .await
        .map_err(err)?;
    let version = build.get_str("version").unwrap_or_default().to_string();
    let modules: Vec<String> = build
        .get_array("modules")
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let ferret = build
        .get_document("ferretdb")
        .ok()
        .and_then(|f| f.get_str("version").ok())
        .map(|v| v.trim_start_matches('v').to_string());
    let hosts: Vec<String> = match admin.run_command(doc! { "hello": 1 }).await {
        Ok(h) => {
            let mut v: Vec<String> = h
                .get_array("hosts")
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            v.extend(h.get_str("me").ok().map(str::to_string));
            v
        }
        Err(_) => Vec::new(),
    };
    let managed = service(&hosts);
    match (s.flavor, ferret) {
        (_, Some(fv)) => {
            out.edition = Some(format!("FerretDB (compatible con MongoDB {version})"));
            out.version = fv;
        }
        (Flavor::DocumentDb, None) => {
            out.edition = Some("Amazon DocumentDB".into());
            out.version = version.clone();
        }
        _ => {
            out.edition = Some(
                managed
                    .unwrap_or(if modules.iter().any(|m| m == "enterprise") {
                        "Enterprise"
                    } else {
                        "Community"
                    })
                    .into(),
            );
            out.version = version.clone();
        }
    }
    for m in &modules {
        out.extensions.push(Extension {
            scope: SCOPE_SERVER.into(),
            name: m.clone(),
            version: Some(version.clone()).filter(|v| !v.is_empty()),
            kind: "module".into(),
            status: None,
        });
    }
    match s.flavor {
        Flavor::Ferret => out.notes.push(
            "FerretDB informa solo unos pocos parámetros fijos: su configuración (opciones de \
             inicio, variables FERRETDB_* y el PostgreSQL que usa) no se ve por el protocolo."
                .into(),
        ),
        Flavor::DocumentDb => out.notes.push(
            "Amazon DocumentDB guarda su configuración en el grupo de parámetros del clúster \
             (tls, audit_logs, profiler, ttl_monitor…): se ve en la consola de AWS o con \
             «aws docdb describe-db-cluster-parameters», no por el protocolo."
                .into(),
        ),
        Flavor::Mongo => {}
    }

    // Startup options first: they say where startup parameters came from.
    let startup = match admin.run_command(doc! { "getCmdLineOpts": 1 }).await {
        Ok(r) => Startup::from(&r),
        Err(e) => {
            if !not_here(&e) {
                let m = refused(e)?;
                out.notes.push(format!(
                    "No se pudieron leer las opciones de inicio (getCmdLineOpts): {m}"
                ));
            }
            Startup::from(&Document::new())
        }
    };

    let detailed = admin
        .run_command(doc! {
            "getParameter": { "allParameters": true, "showDetails": true }
        })
        .await;
    let params = match detailed {
        Ok(p) => Some(p),
        // Before 5.0 there are no details: the plain values.
        Err(_) => match admin.run_command(doc! { "getParameter": "*" }).await {
            Ok(p) => Some(p),
            Err(e) => {
                let m = refused(e)?;
                out.notes.push(format!(
                    "No se pudieron leer los parámetros del servidor (getParameter): {m}"
                ));
                None
            }
        },
    };
    if let Some(params) = params {
        for (name, entry) in &params {
            if name == "ok" || name == "operationTime" || name.starts_with('$') {
                continue;
            }
            if let Some(setting) = parameter(name, entry, &startup, s.flavor) {
                out.settings.push(setting);
            }
        }
    }
    let mut options = Vec::new();
    flatten("", &startup.parsed, &mut options);
    for (name, value) in options {
        out.settings.push(option(name, &value, startup.config_file));
    }

    if s.flavor == Flavor::Mongo {
        read_profiler(s, database, &mut out).await?;
        read_cluster_parameters(s, &mut out).await?;
    }
    if let Some(m) = managed.filter(|_| !out.notes.is_empty()) {
        out.notes.push(format!(
            "En {m} buena parte de la configuración se ve y se cambia desde su consola."
        ));
    }
    Ok(out)
}

/// The profiler: `slowms` and `sampleRate` are the server's, the level is
/// the database's.
async fn read_profiler(
    s: &MongoSession,
    database: Option<&str>,
    out: &mut ServerSettings,
) -> Result<()> {
    let db = s.client.database(database.unwrap_or("admin"));
    let status = match db.run_command(doc! { PROFILE: -1 }).await {
        Ok(r) => r,
        Err(e) => {
            if !not_here(&e) {
                let m = refused(e)?;
                out.notes
                    .push(format!("No se pudo leer el profiler (profile): {m}"));
            }
            return Ok(());
        }
    };
    let get = |k: &str| status.get(k).map(text).and_then(|(v, _)| v);
    for (name, kind, unit, default) in [
        (SLOWMS, "integer", Some("ms"), "100"),
        (SAMPLE_RATE, "real", None, "1"),
    ] {
        if let Some(v) = get(name) {
            out.settings.push(Setting {
                category: Some(PROFILER.into()),
                kind: Some(kind.into()),
                unit: unit.map(str::to_string),
                default: Some(default.into()),
                restart: Some(false),
                description: Some("Del profiler; vale para todas las bases del servidor.".into()),
                ..Setting::server(name, Some(v))
            });
        }
    }
    if database.is_some() {
        if let Some(v) = get("was") {
            out.settings.push(Setting {
                category: Some(PROFILER.into()),
                kind: Some("enum".into()),
                default: Some("0".into()),
                restart: Some(false),
                description: Some(
                    "Nivel de profiling de la base: 0 apagado, 1 operaciones lentas, 2 todas."
                        .into(),
                ),
                ..Setting::database(PROFILE, Some(v))
            });
        }
    }
    Ok(())
}

/// `getClusterParameter: '*'` (6.0+; standalones have none).
async fn read_cluster_parameters(s: &MongoSession, out: &mut ServerSettings) -> Result<()> {
    let reply = match s
        .client
        .database("admin")
        .run_command(doc! { "getClusterParameter": "*" })
        .await
    {
        Ok(r) => r,
        Err(e) => {
            if !not_here(&e) {
                let m = refused(e)?;
                out.notes.push(format!(
                    "No se pudieron leer los parámetros del clúster (getClusterParameter): {m}"
                ));
            }
            return Ok(());
        }
    };
    for p in reply
        .get_array("clusterParameters")
        .map(|a| a.as_slice())
        .unwrap_or(&[])
    {
        let Some(d) = p.as_document() else { continue };
        let Ok(name) = d.get_str("_id") else { continue };
        let mut value = d.clone();
        value.remove("_id");
        value.remove("clusterParameterTime");
        out.settings.push(Setting {
            category: Some(CLUSTER.into()),
            kind: Some("string".into()),
            source: Some("setClusterParameter".into()),
            restart: Some(false),
            read_only: !CLUSTER_PARAMETERS.contains(&name),
            ..Setting::server(
                name,
                Some(Bson::Document(value).into_relaxed_extjson().to_string()),
            )
        });
    }
    Ok(())
}

/// A key of a command document: bare when it's an identifier, else quoted.
fn key(name: &str) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if plain {
        name.to_string()
    } else {
        serde_json::Value::String(name.to_string()).to_string()
    }
}

/// A value as the shell writes it: booleans and numbers bare, a JSON
/// document or array as it is, anything else a string.
fn value(v: &str) -> String {
    let t = v.trim();
    if t == "true" || t == "false" || t.parse::<i64>().is_ok() {
        return t.to_string();
    }
    if t.parse::<f64>().is_ok_and(f64::is_finite) {
        return t.to_string();
    }
    if (t.starts_with('{') || t.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(t).is_ok()
    {
        return t.to_string();
    }
    serde_json::Value::String(v.to_string()).to_string()
}

/// The statements that give the server (and the database) `changes`.
pub(crate) fn script(flavor: Flavor, changes: &SettingsChanges) -> Result<SyncScript> {
    if !scripted(flavor) {
        return Err(Error::Unsupported(
            "este motor no genera scripts de configuración".into(),
        ));
    }
    let mut out = SyncScript::default();
    let mut runtime = Vec::new();
    let mut profiler = Vec::new();
    let mut startup_parameters = Vec::new();
    let mut startup_options = Vec::new();
    let mut no_default = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {}
            SCOPE_DATABASE => {
                if name != PROFILE {
                    out.warnings.push(format!(
                        "«{name}» de la base no se cambia con un comando: quedó afuera."
                    ));
                    continue;
                }
                let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                let level = c.value.as_deref().unwrap_or("0").trim();
                if !matches!(level, "0" | "1" | "2") {
                    out.warnings.push(format!(
                        "«{name}»: «{level}» no es 0, 1 ni 2: quedó afuera."
                    ));
                    continue;
                }
                if let Err(e) = crate::ddl::check_database_name(db) {
                    out.warnings.push(format!("«{name}»: {e}: quedó afuera."));
                    continue;
                }
                out.statements
                    .push(format!("use {db}\ndb.runCommand({{profile: {level}}})"));
                continue;
            }
            other => {
                out.warnings.push(format!(
                    "«{name}»: alcance «{other}» desconocido: quedó afuera."
                ));
                continue;
            }
        }
        if name == SLOWMS || name == SAMPLE_RATE {
            let v = c
                .value
                .clone()
                .unwrap_or_else(|| if name == SLOWMS { "100" } else { "1" }.into());
            if v.trim().parse::<f64>().is_err() {
                out.warnings
                    .push(format!("«{name}»: «{v}» no es un número: quedó afuera."));
                continue;
            }
            profiler.push(format!("{name}: {}", v.trim()));
            continue;
        }
        if name.contains('.') && name != "storageGlobalParams.directoryperdb" {
            // A startup option (`net.port`): only mongod.conf sets it.
            startup_options.push(match &c.value {
                Some(v) => format!("{name}: {v}"),
                None => format!("{name} (sacarlo)"),
            });
            continue;
        }
        let Some(v) = &c.value else {
            no_default.push(name.to_string());
            continue;
        };
        if name == FCV {
            out.statements.push(format!(
                "db.adminCommand({{setFeatureCompatibilityVersion: {}, confirm: true}})",
                serde_json::Value::String(v.trim().to_string())
            ));
            out.warnings.push(
                "setFeatureCompatibilityVersion habilita o deshabilita funciones que dejan datos \
                 en disco; bajarla después puede no ser posible. Antes de MongoDB 7.0, sacá \
                 «confirm: true»."
                    .into(),
            );
            continue;
        }
        if CLUSTER_PARAMETERS.contains(&name) {
            out.statements.push(format!(
                "db.adminCommand({{setClusterParameter: {{{}: {}}}}})",
                key(name),
                value(v)
            ));
            continue;
        }
        if c.restart == Some(true) {
            startup_parameters.push(format!("{name}: {v}"));
            continue;
        }
        runtime.push(format!("{}: {}", key(name), value(v)));
    }
    if !profiler.is_empty() {
        out.statements.push(format!(
            "db.adminCommand({{profile: -1, {}}})",
            profiler.join(", ")
        ));
    }
    // One setParameter per value: a value the server refuses stops only its
    // own statement.
    for r in &runtime {
        out.statements
            .push(format!("db.adminCommand({{setParameter: 1, {r}}})"));
    }
    if !runtime.is_empty() || !profiler.is_empty() {
        out.warnings.push(
            "setParameter y profile cambian el valor en memoria del servidor donde se corren: \
             no sobreviven a un reinicio (agregalos también a mongod.conf) y en un replica set \
             o un clúster con shards hay que correrlos en cada miembro."
                .into(),
        );
    }
    if !startup_parameters.is_empty() {
        out.warnings.push(format!(
            "Solo se fijan al iniciar: van en la sección setParameter de mongod.conf (o con \
             --setParameter) y necesitan reiniciar mongod: {}.",
            startup_parameters.join(", ")
        ));
    }
    if !startup_options.is_empty() {
        out.warnings.push(format!(
            "Son opciones de inicio: se cambian en mongod.conf (o en la línea de comandos) y \
             necesitan reiniciar mongod: {}.",
            startup_options.join(", ")
        ));
    }
    if !no_default.is_empty() {
        out.warnings.push(format!(
            "MongoDB no tiene un comando para volver un parámetro a su valor por omisión: \
             sacalos de mongod.conf y reiniciá: {}.",
            no_default.join(", ")
        ));
    }
    if !changes.settings.is_empty() {
        out.warnings.push(
            "En MongoDB Atlas y Azure Cosmos DB la mayoría de los parámetros no se cambian con \
             comandos: se configuran desde su consola."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "El módulo «{}» viene con el binario del servidor (MongoDB Enterprise): no se \
             instala ni se quita con un comando; cambia con la edición instalada.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};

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
    fn server_and_database_script() {
        let s = script(
            Flavor::Mongo,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "maxIndexBuildMemoryUsageMegabytes",
                        Some("300"),
                        Some(false),
                    ),
                    change(SCOPE_SERVER, "notablescan", Some("true"), Some(false)),
                    change(SCOPE_SERVER, "planCacheSize", Some("5%"), Some(false)),
                    change(
                        SCOPE_SERVER,
                        "mirrorReads",
                        Some(r#"{"samplingRate":0.01,"maxTimeMS":1000}"#),
                        Some(false),
                    ),
                    change(
                        SCOPE_SERVER,
                        "storageGlobalParams.directoryperdb",
                        Some("true"),
                        None,
                    ),
                    change(
                        SCOPE_SERVER,
                        "authenticationMechanisms",
                        Some("SCRAM-SHA-256"),
                        Some(true),
                    ),
                    change(
                        SCOPE_SERVER,
                        "net.maxIncomingConnections",
                        Some("2000"),
                        Some(true),
                    ),
                    change(SCOPE_SERVER, "logLevel", None, Some(false)),
                    change(SCOPE_SERVER, SLOWMS, Some("250"), Some(false)),
                    change(SCOPE_SERVER, SAMPLE_RATE, None, Some(false)),
                    change(SCOPE_SERVER, FCV, Some("7.0"), Some(false)),
                    change(
                        SCOPE_SERVER,
                        "changeStreamOptions",
                        Some(r#"{"preAndPostImages":{"expireAfterSeconds":"off"}}"#),
                        Some(false),
                    ),
                    change(SCOPE_DATABASE, PROFILE, Some("1"), Some(false)),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                r#"db.adminCommand({setFeatureCompatibilityVersion: "7.0", confirm: true})"#,
                r#"db.adminCommand({setClusterParameter: {changeStreamOptions: {"preAndPostImages":{"expireAfterSeconds":"off"}}}})"#,
                "use ventas\ndb.runCommand({profile: 1})",
                "db.adminCommand({profile: -1, slowms: 250, sampleRate: 1})",
                "db.adminCommand({setParameter: 1, maxIndexBuildMemoryUsageMegabytes: 300})",
                "db.adminCommand({setParameter: 1, notablescan: true})",
                r#"db.adminCommand({setParameter: 1, planCacheSize: "5%"})"#,
                r#"db.adminCommand({setParameter: 1, mirrorReads: {"samplingRate":0.01,"maxTimeMS":1000}})"#,
                r#"db.adminCommand({setParameter: 1, "storageGlobalParams.directoryperdb": true})"#,
            ]
        );
        let all = s.warnings.join("\n");
        assert!(
            all.contains("authenticationMechanisms: SCRAM-SHA-256"),
            "{all}"
        );
        assert!(all.contains("net.maxIncomingConnections: 2000"), "{all}");
        assert!(
            all.contains("valor por omisión") && all.contains("logLevel"),
            "{all}"
        );
        assert!(all.contains("no sobreviven a un reinicio"), "{all}");
    }

    #[test]
    fn bad_values_stay_out() {
        let s = script(
            Flavor::Mongo,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(SCOPE_DATABASE, PROFILE, Some("3"), None),
                    change(SCOPE_SERVER, SLOWMS, Some("x"), None),
                    change(SCOPE_DATABASE, "nope", Some("1"), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty(), "{:?}", s.statements);
        assert_eq!(
            s.warnings
                .iter()
                .filter(|w| w.contains("quedó afuera"))
                .count(),
            3
        );
        // The database's level needs the database.
        let s = script(
            Flavor::Mongo,
            &SettingsChanges {
                database: None,
                settings: vec![change(SCOPE_DATABASE, PROFILE, Some("1"), None)],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
    }

    #[test]
    fn modules_are_warned_and_other_flavors_say_no() {
        let s = script(
            Flavor::Mongo,
            &SettingsChanges {
                database: None,
                settings: vec![],
                extensions: vec![ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "enterprise".into(),
                    kind: "module".into(),
                    version: None,
                    action: EXTENSION_INSTALL.into(),
                }],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("enterprise"));
        assert!(script(Flavor::Ferret, &SettingsChanges::default()).is_err());
        assert!(script(Flavor::DocumentDb, &SettingsChanges::default()).is_err());
    }

    #[test]
    fn parameters_read() {
        let startup = Startup::from(&doc! {
            "argv": ["mongod", "--config", "/etc/mongod.conf", "--setParameter", "logLevel=1"],
            "parsed": {
                "config": "/etc/mongod.conf",
                "net": { "port": 27017, "bindIp": "0.0.0.0", "tls": { "certificateKeyFilePassword": "<password>" } },
                "security": { "keyFile": "/etc/key" },
                "storage": { "wiredTiger": { "engineConfig": { "cacheSizeGB": 1.5 } } },
                "setParameter": { "logLevel": "1", "cursorTimeoutMillis": "600000" },
            },
        });
        let p = |name: &str, entry: Bson| parameter(name, &entry, &startup, Flavor::Mongo).unwrap();
        let s = p(
            "cursorTimeoutMillis",
            Bson::Document(doc! {
                "value": 600000_i64, "settableAtRuntime": true, "settableAtStartup": true
            }),
        );
        assert_eq!(s.value.as_deref(), Some("600000"));
        assert_eq!(s.unit.as_deref(), Some("ms"));
        assert_eq!(s.kind.as_deref(), Some("integer"));
        assert_eq!(s.restart, Some(false));
        assert_eq!(s.source.as_deref(), Some("configuration file"));
        assert_eq!(
            p("logLevel", Bson::Int32(1)).source.as_deref(),
            Some("command line")
        );
        let s = p(
            "authenticationMechanisms",
            Bson::Document(doc! {
                "value": ["SCRAM-SHA-1", "SCRAM-SHA-256"], "settableAtRuntime": false, "settableAtStartup": true
            }),
        );
        assert_eq!(s.value.as_deref(), Some("SCRAM-SHA-1,SCRAM-SHA-256"));
        assert_eq!(s.kind.as_deref(), Some("list"));
        assert_eq!(s.restart, Some(true));
        let s = p(
            "authSchemaVersion",
            Bson::Document(doc! {
                "value": 5, "settableAtRuntime": false, "settableAtStartup": false
            }),
        );
        assert!(s.read_only);
        let s = p(
            FCV,
            Bson::Document(doc! {
                "value": { "version": "7.0" }, "settableAtRuntime": false, "settableAtStartup": false
            }),
        );
        assert_eq!(s.value.as_deref(), Some("7.0"));
        assert!(!s.read_only);
        let s = p(
            "featureFlagAutoMerger",
            Bson::Document(doc! {
                "value": { "value": true, "version": "7.0" }, "settableAtRuntime": false, "settableAtStartup": true
            }),
        );
        assert_eq!(s.value.as_deref(), Some("true"));
        assert_eq!(s.kind.as_deref(), Some("bool"));
        assert_eq!(s.category.as_deref(), Some("Feature flags"));
        let s = p(
            "ldapQueryPassword",
            Bson::Document(doc! {
                "value": "hunter2", "settableAtRuntime": true, "settableAtStartup": true
            }),
        );
        assert_eq!(s.value, None);
        assert_eq!(s.hash.as_deref().map(str::len), Some(64));
        assert!(
            p(
                "diagnosticDataCollectionDirectoryPath",
                Bson::String("/data/db/d".into())
            )
            .host_specific
        );
        assert!(!p("connPoolMaxConnsPerHost", Bson::Int32(1)).host_specific);
        // No value shown: nothing to compare.
        assert!(parameter(
            "tlsX509ClusterAuthDNOverride",
            &Bson::Document(doc! { "settableAtRuntime": true, "settableAtStartup": true }),
            &startup,
            Flavor::Mongo
        )
        .is_none());
        // FerretDB's are fixed.
        assert!(
            parameter("quiet", &Bson::Boolean(false), &startup, Flavor::Ferret)
                .unwrap()
                .read_only
        );

        let mut opts = Vec::new();
        flatten("", &startup.parsed, &mut opts);
        let opts: Vec<Setting> = opts.into_iter().map(|(n, v)| option(n, &v, true)).collect();
        let o = |n: &str| {
            opts.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        assert!(o("net.port").host_specific);
        assert!(o("net.bindIp").host_specific);
        assert!(o("config").host_specific);
        assert_eq!(o("net.port").restart, Some(true));
        assert_eq!(o("net.port").category.as_deref(), Some("net"));
        assert_eq!(o("security.keyFile").value, None);
        assert!(o("security.keyFile").hash.is_some());
        assert_eq!(o("net.tls.certificateKeyFilePassword").value, None);
        let cache = o("storage.wiredTiger.engineConfig.cacheSizeGB");
        assert_eq!(cache.unit.as_deref(), Some("GB"));
        assert_eq!(cache.kind.as_deref(), Some("real"));
        assert!(!cache.host_specific);
        assert!(!opts.iter().any(|s| s.name.starts_with("setParameter")));
    }

    #[test]
    fn values_and_keys() {
        assert_eq!(value("12"), "12");
        assert_eq!(value("0.5"), "0.5");
        assert_eq!(value("off"), "\"off\"");
        assert_eq!(value("a\"b"), "\"a\\\"b\"");
        assert_eq!(value("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(value("{nope"), "\"{nope\"");
        assert_eq!(value("inf"), "\"inf\"");
        assert_eq!(key("logLevel"), "logLevel");
        assert_eq!(key("a.b"), "\"a.b\"");
        assert_eq!(unit("transactionLifetimeLimitSeconds"), Some("s"));
        assert_eq!(unit("maxIndexBuildMemoryUsageMegabytes"), Some("MB"));
        assert_eq!(unit("ShardingTaskExecutorPoolHostTimeoutMS"), Some("ms"));
        assert_eq!(unit("notablescan"), None);
        assert_eq!(unit("ingressConnectionEstablishmentRatePerSec"), None);
        assert_eq!(unit("maxLogSizeKB"), Some("kB"));
        assert_eq!(unit("internalQueryMaxItems"), None);
        assert_eq!(
            service(&["ac-1-shard-00-00.abc.mongodb.net:27017".into()]),
            Some("MongoDB Atlas")
        );
        assert_eq!(
            service(&["x.mongo.cosmos.azure.com:10255".into()]),
            Some("Azure Cosmos DB for MongoDB")
        );
        assert_eq!(service(&["localhost:27017".into()]), None);
    }
}
