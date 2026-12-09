//! "Comparar configuración" (docs/config-compare.md) on the graph engines:
//!
//! - **Neo4j:** `CALL dbms.components()` (version, edition), every setting
//!   of `SHOW SETTINGS YIELD *` (5.x; `CALL dbms.listConfig()` on 4.x) with
//!   its default, description, whether it's dynamic (else a restart) and
//!   whether `neo4j.conf` sets it; the plugins that report a version
//!   (`apoc.version()`, `gds.version()`…). The database asked: its access
//!   mode, store format, options (`txLogEnrichment`) and, in a cluster, its
//!   topology (`SHOW DATABASES YIELD *`). Script: `CALL
//!   dbms.setConfigValue` for the dynamic settings, `ALTER DATABASE` for
//!   the database.
//! - **Memgraph:** the startup flags of `SHOW CONFIG` (default, value,
//!   description; only a restart changes them), the runtime settings of
//!   `SHOW DATABASE SETTINGS`, the storage mode and isolation level in
//!   effect (`SHOW STORAGE INFO`), the query modules (`mg.procedures()`,
//!   `mg.functions()`) and the license (`SHOW LICENSE INFO`). Script: `SET
//!   DATABASE SETTING`, `STORAGE MODE`, `SET GLOBAL TRANSACTION ISOLATION
//!   LEVEL`.
//! - **Neptune:** what `GET /status` reports (engine version, query engine,
//!   lab mode, features, settings, serverless capacity, the query
//!   languages' versions). Neptune changes only through its DB cluster
//!   parameter groups (AWS console or CLI): no script.
//!
//! Values that can hold a password, a key or a token are sealed.

use crate::{as_text, cypher, Flavor, GraphSession, Transport};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::{Map, Value};

type Record = Map<String, Value>;

fn text(r: &Record, key: &str) -> Option<String> {
    match r.get(key)? {
        Value::Null => None,
        v => Some(as_text(v)),
    }
}

fn flag(r: &Record, key: &str) -> Option<bool> {
    match r.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => Some(s.eq_ignore_ascii_case("true")),
        _ => None,
    }
}

/// A value that may hold a password, a key, a token or a license.
pub(crate) fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "secret",
        "credential",
        "token",
        "license",
        "access_key",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n.ends_with("_key")
        || n.ends_with(".key")
}

/// Paths, addresses, ports and names of this server.
pub(crate) fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("file")
        || n.split(['.', '_', '-']).any(|t| {
            matches!(
                t,
                "address"
                    | "addresses"
                    | "directory"
                    | "directories"
                    | "dir"
                    | "path"
                    | "port"
                    | "hostname"
                    | "home"
                    | "endpoints"
                    | "advertised"
            )
        })
}

/// Neo4j's `validValues` text as the contract's kind.
fn neo4j_kind(valid: &str) -> Option<&'static str> {
    let v = valid.trim_start();
    if v.starts_with("A boolean") {
        Some("bool")
    } else if v.starts_with("An integer") || v.starts_with("A long") {
        Some("integer")
    } else if v.starts_with("A double") || v.starts_with("A float") {
        Some("real")
    } else if v.starts_with("One of [") {
        Some("enum")
    } else if v.starts_with("A comma-separated list") || v.starts_with("A comma separated list") {
        Some("list")
    } else if v.starts_with("A duration") || v.starts_with("A byte size") {
        // The value carries its unit (`0s`, `512.00MiB`).
        None
    } else {
        Some("string")
    }
}

/// A row of `SHOW SETTINGS YIELD *` (5.x) or `CALL dbms.listConfig()` (4.x).
pub(crate) fn neo4j_setting(r: &Record) -> Option<Setting> {
    let name = text(r, "name")?;
    let valid = text(r, "validValues").unwrap_or_default();
    let dynamic = flag(r, "isDynamic").or_else(|| flag(r, "dynamic"));
    let explicit = flag(r, "isExplicitlySet").or_else(|| flag(r, "explicitlySet"));
    let value = text(r, "value");
    let startup = text(r, "startupValue");
    let default = text(r, "defaultValue");
    let source = if dynamic == Some(true) && startup.is_some() && value != startup {
        Some("dbms.setConfigValue")
    } else if explicit == Some(true) {
        Some("neo4j.conf")
    } else if explicit == Some(false) {
        Some("default")
    } else {
        None
    };
    let mut s = Setting {
        category: name.split('.').next().map(str::to_string),
        kind: neo4j_kind(&valid).map(str::to_string),
        default,
        source: source.map(str::to_string),
        description: text(r, "description"),
        restart: dynamic.map(|d| !d),
        host_specific: host_specific(&name)
            || valid.starts_with("A path")
            || valid.starts_with("A socket address"),
        ..Setting::server(name, value)
    };
    if secret(&s.name) {
        s.seal();
    }
    Some(s)
}

/// The database's own settings, from its row of `SHOW DATABASES YIELD *`.
pub(crate) fn neo4j_database(r: &Record) -> Vec<Setting> {
    let mut out = Vec::new();
    let db = |name: &str, value: Option<String>, kind: &str, read_only: bool| Setting {
        category: Some("database".into()),
        kind: Some(kind.into()),
        restart: (!read_only).then_some(false),
        read_only,
        ..Setting::database(name, value)
    };
    if let Some(access) = text(r, "access") {
        out.push(db("access", Some(access), "enum", false));
    }
    if let Some(store) = text(r, "store") {
        // Changed only offline, with neo4j-admin database migrate.
        out.push(db("store", Some(store), "string", true));
    }
    for (key, name) in [
        ("requestedPrimariesCount", "primaries"),
        ("requestedSecondariesCount", "secondaries"),
    ] {
        if let Some(n) = text(r, key) {
            out.push(db(name, Some(n), "integer", false));
        }
    }
    if let Some(Value::Object(options)) = r.get("options") {
        for (k, v) in options {
            out.push(db(k, Some(as_text(v)), "string", false));
        }
    }
    out
}

/// Memgraph's `SHOW CONFIG` row (name, default_value, current_value,
/// description): startup flags.
pub(crate) fn memgraph_flag(r: &Record) -> Option<Setting> {
    let name = text(r, "name")?;
    let value = text(r, "current_value");
    let default = text(r, "default_value");
    let kind = value.as_deref().and_then(|v| {
        if v == "true" || v == "false" {
            Some("bool")
        } else if v.parse::<i64>().is_ok() {
            Some("integer")
        } else {
            None
        }
    });
    let mut s = Setting {
        category: Some("flags".into()),
        kind: kind.map(str::to_string),
        source: Some(
            if value == default {
                "default"
            } else {
                "memgraph.conf"
            }
            .into(),
        ),
        default,
        description: text(r, "description"),
        restart: Some(true),
        host_specific: host_specific(&name),
        ..Setting::server(name, value)
    };
    if secret(&s.name) {
        s.seal();
    }
    Some(s)
}

/// Memgraph's `SHOW DATABASE SETTINGS` row (setting_name, setting_value):
/// changed at once with `SET DATABASE SETTING`.
pub(crate) fn memgraph_runtime(r: &Record) -> Option<Setting> {
    let name = text(r, "setting_name")?;
    let value = text(r, "setting_value");
    let kind = value.as_deref().and_then(|v| {
        if v == "true" || v == "false" {
            Some("bool")
        } else if v.parse::<i64>().is_ok() {
            Some("integer")
        } else {
            None
        }
    });
    let mut s = Setting {
        category: Some("runtime settings".into()),
        kind: kind.map(str::to_string),
        restart: Some(false),
        ..Setting::server(name, value)
    };
    if secret(&s.name) {
        s.seal();
    }
    Some(s)
}

/// The storage mode and isolation level in effect, from `SHOW STORAGE INFO`.
pub(crate) fn memgraph_storage(rows: &[Record]) -> Vec<Setting> {
    rows.iter()
        .filter_map(|r| {
            let key = text(r, "storage info")?;
            if !matches!(
                key.as_str(),
                "global_storage_mode" | "global_isolation_level"
            ) {
                return None;
            }
            Some(Setting {
                category: Some("storage".into()),
                kind: Some("enum".into()),
                restart: Some(false),
                ..Setting::server(key, text(r, "value"))
            })
        })
        .collect()
}

/// The query modules of `mg.procedures()` and `mg.functions()` (name and
/// path), once per module; Memgraph keeps no version for them.
pub(crate) fn memgraph_modules(rows: &[Record]) -> Vec<Extension> {
    let mut names: Vec<String> = rows
        .iter()
        .filter_map(|r| text(r, "name"))
        .filter_map(|n| n.split_once('.').map(|(m, _)| m.to_string()))
        .filter(|m| m != "mg")
        .collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|name| Extension {
            scope: SCOPE_SERVER.into(),
            name,
            version: None,
            kind: "query module".into(),
            status: None,
        })
        .collect()
}

/// Neptune's `GET /status`: settings and the query languages.
pub(crate) fn neptune_status(st: &Value) -> (Vec<Setting>, Vec<Extension>) {
    let mut settings = Vec::new();
    let mut push = |name: String, v: &Value, read_only: bool, host: bool| {
        let value = match v {
            Value::Null => None,
            other => Some(as_text(other)),
        };
        let kind = value.as_deref().and_then(|v| match v {
            "enabled" | "disabled" => Some("enum"),
            "true" | "false" => Some("bool"),
            _ if v.parse::<i64>().is_ok() => Some("integer"),
            _ if v.parse::<f64>().is_ok() => Some("real"),
            _ => None,
        });
        let mut s = Setting {
            category: name.split('.').next().map(str::to_string),
            kind: kind.map(str::to_string),
            read_only,
            host_specific: host,
            ..Setting::server(name, value)
        };
        if secret(&s.name) {
            s.seal();
        }
        settings.push(s);
    };
    for key in ["dfeQueryEngine", "role"] {
        if let Some(v) = st.get(key) {
            // The instance's role (writer, reader) is this endpoint's.
            push(key.to_string(), v, key == "role", key == "role");
        }
    }
    for section in ["settings", "labMode", "features", "serverlessConfiguration"] {
        let Some(Value::Object(o)) = st.get(section) else {
            continue;
        };
        for (k, v) in o {
            match v {
                // `"ResultCache": {"status": "disabled"}`.
                Value::Object(inner) => {
                    for (ik, iv) in inner {
                        let name = if ik == "status" {
                            format!("{section}.{k}")
                        } else {
                            format!("{section}.{k}.{ik}")
                        };
                        push(name, iv, false, false);
                    }
                }
                other => push(
                    format!("{section}.{k}"),
                    other,
                    section == "serverlessConfiguration",
                    false,
                ),
            }
        }
    }
    let mut extensions = Vec::new();
    for lang in ["gremlin", "sparql", "opencypher"] {
        if let Some(v) = st.get(lang).and_then(|l| l.get("version")) {
            extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name: lang.into(),
                version: Some(as_text(v)),
                kind: "query language".into(),
                status: None,
            });
        }
    }
    (settings, extensions)
}

/// Capitalized: `community` → `Community`.
fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// Turns a refusal into a note; a lost connection stays an error.
fn noted<T>(r: Result<T>, what: &str, notes: &mut Vec<String>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Error::Query(e)) => {
            notes.push(format!("No se pudo leer {what}: {e}"));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// A read on the `system` database (where Neo4j 4 runs its
/// administration commands).
async fn system_records(s: &mut GraphSession, q: &str) -> Result<Vec<Record>> {
    let mut rows = Vec::new();
    let ran = s
        .run_with_as(
            q,
            Some("system"),
            crate::Bolt::Map(Vec::new()),
            true,
            &mut |_, r| rows.push(r),
        )
        .await?;
    Ok(crate::keyed(&ran.fields, rows))
}

pub(crate) async fn read(s: &mut GraphSession, database: Option<&str>) -> Result<ServerSettings> {
    match s.flavor {
        Flavor::Neo4j => read_neo4j(s, database).await,
        Flavor::Memgraph => read_memgraph(s).await,
        Flavor::Neptune => read_neptune(s).await,
    }
}

async fn read_neo4j(s: &mut GraphSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let comps = s
        .read_records("CALL dbms.components() YIELD name, versions, edition")
        .await?;
    if let Some(k) = comps
        .iter()
        .find(|r| text(r, "name").as_deref() == Some("Neo4j Kernel"))
        .or(comps.first())
    {
        out.version = crate::strs(k.get("versions")).join(", ");
        out.edition = text(k, "edition").map(|e| capitalized(&e));
    }
    let rows = match s.read_records("SHOW SETTINGS YIELD *").await {
        Ok(rows) => Some(rows),
        // 4.x has no SHOW SETTINGS.
        Err(Error::Query(_)) => noted(
            s.read_records("CALL dbms.listConfig()").await,
            "la configuración",
            &mut out.notes,
        )?,
        Err(e) => return Err(e),
    };
    out.settings = rows.iter().flatten().filter_map(neo4j_setting).collect();
    // Plugins that say their version: apoc.version(), gds.version()…
    if let Ok(fns) = s
        .read_records("SHOW FUNCTIONS YIELD name WHERE name ENDS WITH '.version' RETURN name")
        .await
    {
        for f in fns.iter().filter_map(|r| text(r, "name")) {
            let Some((plugin, _)) = f.rsplit_once('.') else {
                continue;
            };
            if matches!(plugin, "db" | "dbms" | "tx") {
                continue;
            }
            let call = f
                .split('.')
                .map(cypher::ident)
                .collect::<Vec<_>>()
                .join(".");
            let version = s
                .read_strings(&format!("RETURN {call}() AS v"))
                .await
                .ok()
                .and_then(|v| v.into_iter().next());
            out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name: plugin.to_string(),
                version,
                kind: "plugin".into(),
                status: None,
            });
        }
    }
    if let Some(db) = database.filter(|d| !d.is_empty()) {
        if let Some(rows) = noted(
            system_records(s, "SHOW DATABASES YIELD *").await,
            "la base",
            &mut out.notes,
        )? {
            match rows.iter().find(|r| text(r, "name").as_deref() == Some(db)) {
                Some(r) => out.settings.extend(neo4j_database(r)),
                None => out.notes.push(format!("No existe la base «{db}».")),
            }
        }
    }
    Ok(out)
}

async fn read_memgraph(s: &mut GraphSession) -> Result<ServerSettings> {
    let version = s
        .read_strings("SHOW VERSION")
        .await?
        .into_iter()
        .next()
        .unwrap_or_default();
    let edition = Some(match s.read_records("SHOW LICENSE INFO").await {
        Ok(rows) => {
            let get = |k: &str| {
                rows.iter()
                    .find(|r| text(r, "license info").as_deref() == Some(k))
                    .and_then(|r| text(r, "value"))
            };
            match (get("is_valid").as_deref(), get("license_type")) {
                (Some("true"), Some(t)) if !t.is_empty() => capitalized(&t),
                (Some("true"), _) => "Enterprise".into(),
                _ => "Community".into(),
            }
        }
        Err(_) => "Community".into(),
    });
    let mut out = ServerSettings {
        version,
        edition,
        ..Default::default()
    };
    if let Some(rows) = noted(
        s.read_records("SHOW CONFIG").await,
        "la configuración",
        &mut out.notes,
    )? {
        out.settings.extend(rows.iter().filter_map(memgraph_flag));
    }
    if let Some(rows) = noted(
        s.read_records("SHOW DATABASE SETTINGS").await,
        "los ajustes en caliente",
        &mut out.notes,
    )? {
        out.settings
            .extend(rows.iter().filter_map(memgraph_runtime));
    }
    if let Ok(rows) = s.read_records("SHOW STORAGE INFO").await {
        out.settings.extend(memgraph_storage(&rows));
    }
    let mut modules = Vec::new();
    for q in [
        "CALL mg.procedures() YIELD name RETURN name",
        "CALL mg.functions() YIELD name RETURN name",
    ] {
        if let Ok(rows) = s.read_records(q).await {
            modules.extend(rows);
        }
    }
    out.extensions = memgraph_modules(&modules);
    Ok(out)
}

async fn read_neptune(s: &mut GraphSession) -> Result<ServerSettings> {
    let Transport::Http(c) = &s.transport else {
        return Err(Error::Unsupported(
            "este motor no informa su configuración".into(),
        ));
    };
    let st = c.json("/status").await?;
    let (settings, extensions) = neptune_status(&st);
    Ok(ServerSettings {
        version: st.get("dbEngineVersion").map(as_text).unwrap_or_default(),
        edition: Some(
            if st.get("serverlessConfiguration").is_some() {
                "Amazon Neptune Serverless"
            } else {
                "Amazon Neptune"
            }
            .into(),
        ),
        settings,
        extensions,
        notes: vec![
            "Neptune no expone su grupo de parámetros: esto es lo que informa /status. Se cambia en el grupo de parámetros del clúster (consola de AWS o aws neptune modify-db-cluster-parameter-group)."
                .into(),
        ],
    })
}

/// The statements that give the server and the database `changes`.
pub(crate) fn script(flavor: Flavor, changes: &SettingsChanges) -> Result<SyncScript> {
    match flavor {
        Flavor::Neo4j => Ok(neo4j_script(changes)),
        Flavor::Memgraph => Ok(memgraph_script(changes)),
        Flavor::Neptune => Err(Error::Unsupported(
            "Neptune se configura con grupos de parámetros del clúster (consola de AWS o CLI), no con sentencias".into(),
        )),
    }
}

fn unknown_scope(out: &mut SyncScript, name: &str, scope: &str) {
    out.warnings.push(format!(
        "«{name}»: alcance «{scope}» desconocido: quedó afuera."
    ));
}

fn neo4j_script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    let mut file_only = Vec::new();
    let mut set = false;
    let mut db_changes = false;
    let mut topology: (Option<String>, Option<String>) = (None, None);
    let db = changes
        .database
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(cypher::ident);
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                if c.restart == Some(true) {
                    file_only.push(name.to_string());
                    continue;
                }
                out.statements.push(format!(
                    "CALL dbms.setConfigValue({}, {})",
                    cypher::string(name),
                    cypher::string(c.value.as_deref().unwrap_or(""))
                ));
                set = true;
            }
            SCOPE_DATABASE => {
                let Some(db) = &db else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                db_changes = true;
                match (name, c.value.as_deref()) {
                    ("access", Some(v)) if v.eq_ignore_ascii_case("read-only") => out
                        .statements
                        .push(format!("ALTER DATABASE {db} SET ACCESS READ ONLY")),
                    ("access", Some(v)) if v.eq_ignore_ascii_case("read-write") => out
                        .statements
                        .push(format!("ALTER DATABASE {db} SET ACCESS READ WRITE")),
                    ("store", _) => out.warnings.push(
                        "El formato de almacenamiento («store») se cambia con la base detenida, con neo4j-admin database migrate: quedó afuera."
                            .into(),
                    ),
                    ("primaries", Some(n)) if n.parse::<u32>().is_ok() => {
                        topology.0 = Some(n.to_string())
                    }
                    ("secondaries", Some(n)) if n.parse::<u32>().is_ok() => {
                        topology.1 = Some(n.to_string())
                    }
                    ("access" | "primaries" | "secondaries", v) => out.warnings.push(format!(
                        "«{name}»: «{}» no es un valor válido: quedó afuera.",
                        v.unwrap_or("")
                    )),
                    // Database options (txLogEnrichment…).
                    (option, Some(v)) => out.statements.push(format!(
                        "ALTER DATABASE {db} SET OPTION {} {}",
                        cypher::ident(option),
                        cypher::string(v)
                    )),
                    (option, None) => out.statements.push(format!(
                        "ALTER DATABASE {db} REMOVE OPTION {}",
                        cypher::ident(option)
                    )),
                }
            }
            other => unknown_scope(&mut out, name, other),
        }
    }
    match (&db, topology) {
        (Some(db), (Some(p), s)) => out.statements.push(format!(
            "ALTER DATABASE {db} SET TOPOLOGY {p} PRIMARIES{}",
            s.map(|s| format!(" {s} SECONDARIES")).unwrap_or_default()
        )),
        (Some(db), (None, Some(s))) => out.warnings.push(format!(
            "La topología se fija entera: ALTER DATABASE {db} SET TOPOLOGY <n> PRIMARIES {s} SECONDARIES, con las primarias que tenga. Quedó afuera."
        )),
        _ => {}
    }
    if set {
        out.warnings.push(
            "dbms.setConfigValue es de Neo4j Enterprise (en Community estas opciones también van en neo4j.conf, con un reinicio). Cambia el valor solo en el servidor conectado y no lo escribe en neo4j.conf: se pierde al reiniciar; en un clúster, hay que correrlo en cada miembro. Un valor vacío vuelve al de neo4j.conf o al de fábrica."
                .into(),
        );
    }
    if !file_only.is_empty() {
        out.warnings.push(format!(
            "Solo se cambian en neo4j.conf de cada servidor y con un reinicio: {}. Quedaron afuera.",
            file_only.join(", ")
        ));
    }
    if db_changes {
        out.warnings
            .push("ALTER DATABASE es de Neo4j Enterprise y se corre contra la base system.".into());
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Plugin «{}»{}: se instala o quita copiando su .jar en la carpeta plugins/ (o con NEO4J_PLUGINS en Docker) de cada servidor y reiniciando; sus procedimientos se habilitan en dbms.security.procedures.unrestricted / allowlist: quedó afuera.",
            e.name,
            e.version
                .as_deref()
                .map(|v| format!(" (versión {v})"))
                .unwrap_or_default()
        ));
    }
    out
}

fn memgraph_script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    let mut flags = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            if c.scope == SCOPE_DATABASE {
                out.warnings.push(format!(
                    "«{name}»: Memgraph no tiene configuración por base: quedó afuera."
                ));
            } else {
                unknown_scope(&mut out, name, &c.scope);
            }
            continue;
        }
        match (name, c.value.as_deref()) {
            ("global_storage_mode", Some(v)) if is_word(v) => {
                out.statements.push(format!("STORAGE MODE {v}"))
            }
            ("global_isolation_level", Some(v)) if is_word(v) => out.statements.push(format!(
                "SET GLOBAL TRANSACTION ISOLATION LEVEL {}",
                v.replace('_', " ")
            )),
            ("global_storage_mode" | "global_isolation_level", _) => out.warnings.push(format!(
                "«{name}»: «{}» no es un valor válido: quedó afuera.",
                c.value.as_deref().unwrap_or("")
            )),
            _ if c.restart == Some(true) => flags.push(name.to_string()),
            (_, Some(v)) => out.statements.push(format!(
                "SET DATABASE SETTING {} TO {}",
                cypher::string(name),
                cypher::string(v)
            )),
            (_, None) => out.warnings.push(format!(
                "«{name}»: Memgraph no vuelve un ajuste a su valor de fábrica por consulta: quedó afuera."
            )),
        }
    }
    if out.statements.iter().any(|s| s.starts_with("STORAGE MODE")) {
        out.warnings.push(
            "STORAGE MODE cambia el modo de la base de la sesión; pasar a ON_DISK_TRANSACTIONAL requiere que esté vacía."
                .into(),
        );
    }
    if !flags.is_empty() {
        out.warnings.push(format!(
            "Son opciones de arranque: solo se cambian en memgraph.conf (o en la línea de comandos) y con un reinicio: {}. Quedaron afuera.",
            flags.join(", ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Módulo «{}»: se instala o quita poniendo su archivo en --query-modules-directory y corriendo CALL mg.load_all(): quedó afuera.",
            e.name
        ));
    }
    out
}

/// An upper-case keyword value (`IN_MEMORY_ANALYTICAL`, `READ_COMMITTED`).
fn is_word(v: &str) -> bool {
    !v.is_empty() && v.chars().all(|c| c.is_ascii_uppercase() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};
    use serde_json::json;

    fn rec(v: Value) -> Record {
        v.as_object().unwrap().clone()
    }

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
    fn neo4j_script_text() {
        let s = script(
            Flavor::Neo4j,
            &SettingsChanges {
                database: Some("ventas-2".into()),
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "db.transaction.timeout",
                        Some("30s"),
                        Some(false),
                    ),
                    change(SCOPE_SERVER, "db.logs.query.threshold", None, Some(false)),
                    change(
                        SCOPE_SERVER,
                        "server.memory.heap.max_size",
                        Some("2g"),
                        Some(true),
                    ),
                    change(SCOPE_DATABASE, "access", Some("read-only"), Some(false)),
                    change(SCOPE_DATABASE, "txLogEnrichment", Some("FULL"), Some(false)),
                    change(SCOPE_DATABASE, "store", Some("block-block-1.1"), None),
                    change(SCOPE_DATABASE, "primaries", Some("3"), Some(false)),
                ],
                extensions: vec![ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "apoc".into(),
                    kind: "plugin".into(),
                    version: Some("5.26.0".into()),
                    action: EXTENSION_INSTALL.into(),
                }],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "CALL dbms.setConfigValue('db.transaction.timeout', '30s')",
                "CALL dbms.setConfigValue('db.logs.query.threshold', '')",
                "ALTER DATABASE `ventas-2` SET ACCESS READ ONLY",
                "ALTER DATABASE `ventas-2` SET OPTION txLogEnrichment 'FULL'",
                "ALTER DATABASE `ventas-2` SET TOPOLOGY 3 PRIMARIES",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains(
            "neo4j.conf de cada servidor y con un reinicio: server.memory.heap.max_size."
        ));
        assert!(w.contains("neo4j-admin database migrate"));
        assert!(w.contains("Neo4j Enterprise"));
        assert!(w.contains("Plugin «apoc» (versión 5.26.0)"));
    }

    #[test]
    fn memgraph_script_text() {
        let s = script(
            Flavor::Memgraph,
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "query.timeout", Some("300"), Some(false)),
                    change(SCOPE_SERVER, "log.level", None, Some(false)),
                    change(
                        SCOPE_SERVER,
                        "global_storage_mode",
                        Some("IN_MEMORY_ANALYTICAL"),
                        Some(false),
                    ),
                    change(
                        SCOPE_SERVER,
                        "global_isolation_level",
                        Some("READ_COMMITTED"),
                        Some(false),
                    ),
                    change(SCOPE_SERVER, "bolt_num_workers", Some("8"), Some(true)),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "SET DATABASE SETTING 'query.timeout' TO '300'",
                "STORAGE MODE IN_MEMORY_ANALYTICAL",
                "SET GLOBAL TRANSACTION ISOLATION LEVEL READ COMMITTED",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("«log.level»"));
        assert!(w.contains(
            "memgraph.conf (o en la línea de comandos) y con un reinicio: bolt_num_workers."
        ));
        assert!(script(Flavor::Neptune, &SettingsChanges::default()).is_err());
    }

    #[test]
    fn neo4j_rows() {
        let s = neo4j_setting(&rec(json!({
            "name": "db.transaction.timeout", "value": "10s", "isDynamic": true,
            "defaultValue": "0s", "startupValue": "0s", "isExplicitlySet": false,
            "description": "The maximum time…", "validValues": "A duration (Valid units are: `ms`)."
        })))
        .unwrap();
        assert_eq!(s.restart, Some(false));
        assert_eq!(s.source.as_deref(), Some("dbms.setConfigValue"));
        assert_eq!(s.kind, None);
        assert_eq!(s.default.as_deref(), Some("0s"));
        assert_eq!(s.category.as_deref(), Some("db"));
        let s = neo4j_setting(&rec(json!({
            "name": "server.bolt.listen_address", "value": "0.0.0.0:7687", "isDynamic": false,
            "defaultValue": ":7687", "startupValue": "0.0.0.0:7687", "isExplicitlySet": true,
            "validValues": "A socket address in the format of `hostname:port`."
        })))
        .unwrap();
        assert_eq!(s.restart, Some(true));
        assert_eq!(s.source.as_deref(), Some("neo4j.conf"));
        assert!(s.host_specific);
        let s = neo4j_setting(&rec(json!({
            "name": "dbms.security.ldap.authorization.system_password", "value": "pw", "dynamic": false
        })))
        .unwrap();
        assert_eq!(s.value, None);
        assert!(s.hash.is_some());
        assert_eq!(s.restart, Some(true));
        assert_eq!(neo4j_kind("One of [OFF, INFO]."), Some("enum"));
        assert_eq!(neo4j_kind("A boolean."), Some("bool"));
        assert_eq!(
            neo4j_kind("A comma-separated list where each element is a string."),
            Some("list")
        );
        assert_eq!(
            neo4j_kind("An integer that is minimum `1`."),
            Some("integer")
        );

        let db = neo4j_database(&rec(json!({
            "name": "neo4j", "access": "read-write", "store": "record-aligned-1.1",
            "options": {"txLogEnrichment": "OFF"}, "requestedPrimariesCount": null
        })));
        assert_eq!(db.len(), 3);
        assert_eq!(db[0].scope, SCOPE_DATABASE);
        assert!(db[1].read_only);
        assert_eq!(db[2].name, "txLogEnrichment");
    }

    #[test]
    fn memgraph_rows() {
        let f = memgraph_flag(&rec(json!({
            "name": "bolt_port", "default_value": "7687", "current_value": "7687", "description": "Port"
        })))
        .unwrap();
        assert_eq!(f.restart, Some(true));
        assert!(f.host_specific);
        assert_eq!(f.kind.as_deref(), Some("integer"));
        assert_eq!(f.source.as_deref(), Some("default"));
        let f = memgraph_flag(&rec(json!({
            "name": "aws_secret_key", "default_value": "", "current_value": "abc"
        })))
        .unwrap();
        assert!(f.hash.is_some());
        let r = memgraph_runtime(&rec(
            json!({"setting_name": "enterprise.license", "setting_value": "x"}),
        ))
        .unwrap();
        assert!(r.hash.is_some());
        let r = memgraph_runtime(&rec(
            json!({"setting_name": "query.timeout", "setting_value": "600"}),
        ))
        .unwrap();
        assert_eq!(r.restart, Some(false));
        let st = memgraph_storage(&[
            rec(json!({"storage info": "memory_res", "value": "86MiB"})),
            rec(json!({"storage info": "global_storage_mode", "value": "IN_MEMORY_TRANSACTIONAL"})),
        ]);
        assert_eq!(st.len(), 1);
        let m = memgraph_modules(&[
            rec(json!({"name": "date.format"})),
            rec(json!({"name": "date.parse"})),
            rec(json!({"name": "mg.procedures"})),
            rec(json!({"name": "convert.from_json_list"})),
        ]);
        assert_eq!(
            m.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["convert", "date"]
        );
    }

    #[test]
    fn neptune_rows() {
        let st = json!({
            "status": "healthy", "dbEngineVersion": "1.3.2.0.R1", "role": "writer",
            "dfeQueryEngine": "viaQueryHint",
            "gremlin": {"version": "tinkerpop-3.7.1"}, "opencypher": {"version": "Neptune-9.0.20190305-1.0"},
            "labMode": {"ObjectIndex": "disabled"},
            "features": {"ResultCache": {"status": "disabled"}, "IAMAuthentication": "enabled"},
            "settings": {"clusterQueryTimeoutInMs": "120000"},
            "serverlessConfiguration": {"minCapacity": "1.0", "maxCapacity": "128.0"}
        });
        let (s, e) = neptune_status(&st);
        let find = |n: &str| {
            s.iter()
                .find(|x| x.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        assert!(find("role").host_specific);
        assert_eq!(
            find("features.ResultCache").value.as_deref(),
            Some("disabled")
        );
        assert_eq!(
            find("settings.clusterQueryTimeoutInMs").kind.as_deref(),
            Some("integer")
        );
        assert!(find("serverlessConfiguration.maxCapacity").read_only);
        assert_eq!(find("labMode.ObjectIndex").kind.as_deref(), Some("enum"));
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].version.as_deref(), Some("tinkerpop-3.7.1"));
    }
}
