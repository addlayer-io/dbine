//! "Comparar configuración" (docs/config-compare.md) on Cassandra,
//! ScyllaDB and Amazon Keyspaces:
//!
//! - **Cassandra 4.0+:** every row of `system_views.settings` (the
//!   `cassandra.yaml` in effect, with each value's own unit: `5000ms`,
//!   `64MiB/s`; the API reports no type, default or source) and the
//!   Cassandra-related JVM properties of `system_views.system_properties`.
//!   Neither table takes writes (5.0: "Modification is not supported"), so
//!   the script only names where each one changes. Before 4.0 there is no
//!   such table: a note says so.
//! - **ScyllaDB:** every row of `system.config` with its type and source
//!   (`default`, `config` for scylla.yaml, `cli`, `cql`…); its values come
//!   JSON-encoded (`"text"`, `["a"]`) and are decoded. The script is
//!   `UPDATE system.config`, which changes the live-updatable ones in
//!   memory on the node the session talks to.
//! - **Amazon Keyspaces:** a managed service with no configuration to read:
//!   a note.
//! - **Database (the keyspace asked):** its replication (a CQL map,
//!   strategy class without its package) and `durable_writes`, and on
//!   ScyllaDB whether it uses tablets (fixed at creation). The script is
//!   `ALTER KEYSPACE`.
//!
//! None of them has extensions or plugins to list. Values that can hold a
//! password or a key are sealed (Cassandra already shows them as
//! `<REDACTED>`).

use crate::{ddl, is_system_keyspace, CassandraSession, Flavor};
use dbine_driver::settings::{
    quote, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use scylla::value::{CqlValue, Row};
use std::collections::BTreeMap;

/// A cell as text; `None` when null.
fn cell(r: &Row, i: usize) -> Option<String> {
    match r.columns.get(i)? {
        None => None,
        Some(CqlValue::Text(s) | CqlValue::Ascii(s)) => Some(s.clone()),
        Some(CqlValue::Boolean(b)) => Some(b.to_string()),
        Some(CqlValue::Int(n)) => Some(n.to_string()),
        Some(CqlValue::BigInt(n)) => Some(n.to_string()),
        Some(v) => Some(crate::value::to_json(v).to_string()),
    }
}

/// Paths, addresses, ports, interfaces, seeds and names of this node.
pub(crate) fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if matches!(n.as_str(), "cluster_name" | "initial_token")
        || n.starts_with("seed_provider")
        || n.ends_with("file")
    {
        return true;
    }
    n.split(['_', '.']).any(|t| {
        matches!(
            t,
            "address"
                | "interface"
                | "directory"
                | "directories"
                | "dir"
                | "port"
                | "keystore"
                | "truststore"
                | "hostname"
                | "logdir"
                | "storagedir"
                | "home"
                | "path"
                | "seeds"
        )
    })
}

/// A value that may hold a password or a key.
pub(crate) fn secret(name: &str, value: Option<&str>) -> bool {
    let n = name.to_ascii_lowercase();
    let v = value.unwrap_or("").to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "secret",
        "credential",
        "token_secret",
    ]
    .iter()
    .any(|w| n.contains(w) || v.contains(w))
        // `ldap_bind_passwd`, `*_pwd`: only by name (a value like
        // `/etc/passwd` is not a secret).
        || n.contains("passwd")
        || n.contains("pwd")
        || n.ends_with("_key")
}

/// The kind a value shows: `true`/`false`, numbers, `[a, b]` lists.
fn kind_of(value: &str) -> Option<&'static str> {
    if value == "true" || value == "false" {
        Some("bool")
    } else if value.parse::<i64>().is_ok() {
        Some("integer")
    } else if !value.is_empty() && value.parse::<f64>().is_ok() && !value.contains(['e', 'E']) {
        Some("real")
    } else {
        None
    }
}

/// A row of Cassandra's `system_views.settings`.
pub(crate) fn cassandra_setting(name: &str, value: Option<String>) -> Setting {
    let (value, kind) = match value {
        // A list prints as `[a, b]`.
        Some(v) if v.starts_with('[') && v.ends_with(']') => (
            Some(
                v[1..v.len() - 1]
                    .split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Some("list"),
        ),
        Some(v) => {
            let k = kind_of(&v);
            (Some(v), k)
        }
        None => (None, None),
    };
    let mut s = Setting {
        category: name.split_once('.').map(|(c, _)| c.to_string()),
        kind: kind.map(str::to_string),
        host_specific: host_specific(name),
        ..Setting::server(name, value)
    };
    if secret(name, s.value.as_deref()) {
        s.seal();
    }
    s
}

/// JVM properties of `system_views.system_properties` that say nothing
/// about Cassandra's configuration.
fn jvm_noise(name: &str) -> bool {
    (["java.", "os.", "sun.", "user.", "line.", "file.", "path."]
        .iter()
        .any(|p| name.starts_with(p))
        && name != "java.version")
        || name == "JAVA_HOME"
}

/// A row of `system_views.system_properties`.
pub(crate) fn system_property(name: &str, value: Option<String>) -> Option<Setting> {
    if jvm_noise(name) {
        return None;
    }
    let built_in = name == "java.version";
    let mut s = Setting {
        category: Some("system".into()),
        kind: value.as_deref().and_then(kind_of).map(str::to_string),
        source: Some(if built_in { "JVM" } else { "jvm.options" }.into()),
        restart: (!built_in).then_some(true),
        read_only: built_in,
        host_specific: host_specific(name),
        ..Setting::server(name, value)
    };
    if secret(name, s.value.as_deref()) {
        s.seal();
    }
    Some(s)
}

/// A ScyllaDB `system.config` value, JSON-encoded: strings lose their
/// quotes, arrays become comma-separated lists.
fn scylla_value(raw: &str) -> (Option<String>, bool) {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::String(s)) => (Some(s), false),
        Ok(serde_json::Value::Null) => (None, false),
        Ok(serde_json::Value::Array(items)) => (
            Some(
                items
                    .iter()
                    .map(|i| match i {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            true,
        ),
        _ => (Some(raw.to_string()), false),
    }
}

/// A row of ScyllaDB's `system.config` (name, source, type, value).
pub(crate) fn scylla_setting(
    name: &str,
    source: Option<String>,
    ty: Option<&str>,
    raw: Option<&str>,
) -> Setting {
    let (value, is_list) = raw.map(scylla_value).unwrap_or((None, false));
    let kind = match ty.unwrap_or("") {
        "bool" => Some("bool"),
        "integer" => Some("integer"),
        "float" | "double" => Some("real"),
        "string" => Some("string"),
        t if is_list || t.ends_with(" list") => Some("list"),
        t if t.ends_with(" map") || t.contains("map") => None,
        "" => None,
        // Named choices: "tablets mode", "restriction mode"…
        t if t.ends_with(" mode") || t.ends_with(" level") => Some("enum"),
        _ => None,
    };
    let mut s = Setting {
        kind: kind.map(str::to_string),
        source,
        host_specific: host_specific(name),
        ..Setting::server(name, value)
    };
    if secret(name, s.value.as_deref()) {
        s.seal();
    }
    s
}

/// The replication map as a CQL literal, `class` first and without its
/// package (`SimpleStrategy`), the rest by key.
pub(crate) fn replication_literal(map: &BTreeMap<String, String>) -> String {
    let mut parts = Vec::new();
    if let Some(class) = map.get("class") {
        let short = class.rsplit('.').next().unwrap_or(class);
        parts.push(format!("'class': {}", quote(short)));
    }
    for (k, v) in map.iter().filter(|(k, _)| k.as_str() != "class") {
        parts.push(format!("{}: {}", quote(k), quote(v)));
    }
    format!("{{{}}}", parts.join(", "))
}

/// A CQL map literal of quoted strings (`{'class': 'SimpleStrategy',
/// 'replication_factor': '3'}`; a value may also be a bare integer), or
/// `None` for anything else, a repeated key included. The text comes from
/// another server or a snapshot: only its pairs reach a statement, written
/// again by [`replication_literal`].
fn cql_map(v: &str) -> Option<BTreeMap<String, String>> {
    let mut rest = v.trim().strip_prefix('{')?.trim_start();
    let mut map = BTreeMap::new();
    if let Some(r) = rest.strip_prefix('}') {
        return r.trim().is_empty().then_some(map);
    }
    loop {
        let (key, r) = cql_string(rest)?;
        let r = r.trim_start().strip_prefix(':')?.trim_start();
        let (value, r) = match cql_string(r) {
            Some(x) => x,
            None => {
                let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
                if end == 0 {
                    return None;
                }
                (r[..end].to_string(), &r[end..])
            }
        };
        if map.insert(key, value).is_some() {
            return None;
        }
        let r = r.trim_start();
        match r.strip_prefix(',') {
            Some(r) => rest = r.trim_start(),
            None => return r.strip_prefix('}')?.trim().is_empty().then_some(map),
        }
    }
}

/// The single-quoted CQL string `s` starts with (`''` inside is one quote)
/// and what follows it.
fn cql_string(s: &str) -> Option<(String, &str)> {
    let mut rest = s.strip_prefix('\'')?;
    let mut out = String::new();
    loop {
        let i = rest.find('\'')?;
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        match rest.strip_prefix('\'') {
            Some(r) => {
                out.push('\'');
                rest = r;
            }
            None => return Some((out, rest)),
        }
    }
}

/// A setting of the keyspace asked.
fn keyspace_setting(name: &str, value: Option<String>, kind: &str, read_only: bool) -> Setting {
    Setting {
        category: Some("keyspace".into()),
        kind: Some(kind.into()),
        source: Some("system_schema".into()),
        restart: (!read_only).then_some(false),
        read_only,
        ..Setting::database(name, value)
    }
}

/// Turns a refusal into a note; anything else stays an error.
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

pub(crate) async fn read(s: &CassandraSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let release = s
        .rows("SELECT release_version FROM system.local", ())
        .await?
        .first()
        .and_then(|r| cell(r, 0))
        .unwrap_or_default();
    out.version = release.clone();
    match s.flavor {
        Flavor::Keyspaces => {
            out.edition = Some("Amazon Keyspaces".into());
            out.notes.push(
                "Amazon Keyspaces es un servicio administrado: no expone su configuración por CQL."
                    .into(),
            );
        }
        Flavor::Scylla => {
            out.edition = Some("ScyllaDB".into());
            if let Ok(rows) = s.rows("SELECT version FROM system.versions", ()).await {
                if let Some(v) = rows
                    .first()
                    .and_then(|r| cell(r, 0))
                    .filter(|v| !v.is_empty())
                {
                    out.version = v;
                }
            }
            if let Some(rows) = noted(
                s.rows("SELECT name, source, type, value FROM system.config", ())
                    .await,
                "system.config",
                &mut out.notes,
            )? {
                for r in rows {
                    let Some(name) = cell(&r, 0) else { continue };
                    let ty = cell(&r, 2);
                    let raw = cell(&r, 3);
                    out.settings.push(scylla_setting(
                        &name,
                        cell(&r, 1),
                        ty.as_deref(),
                        raw.as_deref(),
                    ));
                }
            }
        }
        Flavor::Cassandra => {
            match s
                .rows("SELECT name, value FROM system_views.settings", ())
                .await
            {
                Ok(rows) => {
                    for r in rows {
                        let Some(name) = cell(&r, 0) else { continue };
                        out.settings.push(cassandra_setting(&name, cell(&r, 1)));
                    }
                }
                Err(Error::Query(e)) => out.notes.push(
                    if e.contains("system_views") || e.contains("unconfigured") {
                        format!(
                            "Cassandra {release} no expone su configuración por CQL: system_views.settings existe desde la 4.0."
                        )
                    } else {
                        format!("No se pudo leer system_views.settings: {e}")
                    },
                ),
                Err(e) => return Err(e),
            }
            if let Ok(rows) = s
                .rows("SELECT name, value FROM system_views.system_properties", ())
                .await
            {
                for r in rows {
                    let Some(name) = cell(&r, 0) else { continue };
                    out.settings.extend(system_property(&name, cell(&r, 1)));
                }
            }
        }
    }
    out.settings.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(ks) = database.map(str::trim).filter(|d| !d.is_empty()) {
        read_keyspace(s, ks, &mut out).await?;
    }
    Ok(out)
}

/// The keyspace's replication and `durable_writes` (and ScyllaDB's
/// tablets).
async fn read_keyspace(s: &CassandraSession, ks: &str, out: &mut ServerSettings) -> Result<()> {
    let Some(rows) = noted(
        s.rows(
            "SELECT durable_writes, replication FROM system_schema.keyspaces WHERE keyspace_name = ?",
            (ks,),
        )
        .await,
        "el keyspace",
        &mut out.notes,
    )?
    else {
        return Ok(());
    };
    let Some(r) = rows.first() else {
        out.notes.push(format!("No existe el keyspace «{ks}»."));
        return Ok(());
    };
    let system = is_system_keyspace(ks);
    let repl: BTreeMap<String, String> = match r.columns.get(1) {
        Some(Some(CqlValue::Map(pairs))) => pairs
            .iter()
            .filter_map(|(k, v)| {
                let text = |x: &CqlValue| match x {
                    CqlValue::Text(s) | CqlValue::Ascii(s) => Some(s.clone()),
                    _ => None,
                };
                Some((text(k)?, text(v)?))
            })
            .collect(),
        _ => BTreeMap::new(),
    };
    out.settings.push(keyspace_setting(
        "replication",
        Some(replication_literal(&repl)),
        "string",
        system,
    ));
    if s.flavor != Flavor::Keyspaces {
        out.settings.push(keyspace_setting(
            "durable_writes",
            cell(r, 0),
            "bool",
            system,
        ));
    }
    if s.flavor == Flavor::Scylla {
        if let Ok(rows) = s
            .rows(
                "SELECT initial_tablets FROM system_schema.scylla_keyspaces WHERE keyspace_name = ?",
                (ks,),
            )
            .await
        {
            let tablets = rows.first().and_then(|r| cell(r, 0)).is_some();
            out.settings.push(keyspace_setting(
                "tablets",
                Some(tablets.to_string()),
                "bool",
                true,
            ));
        }
    }
    Ok(())
}

/// The statements that give the server and the keyspace `changes`.
pub(crate) fn script(flavor: Flavor, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut file_only = Vec::new();
    let mut updated = false;
    let mut replication: Option<String> = None;
    let mut durable: Option<&str> = None;
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => match flavor {
                Flavor::Keyspaces => out.warnings.push(format!(
                    "«{name}»: Amazon Keyspaces es un servicio administrado, sin configuración que se cambie por CQL: quedó afuera."
                )),
                Flavor::Cassandra => file_only.push(name.to_string()),
                Flavor::Scylla => match &c.value {
                    Some(v) => {
                        out.statements.push(format!(
                            "UPDATE system.config SET value = {} WHERE name = {};",
                            quote(v),
                            quote(name)
                        ));
                        updated = true;
                    }
                    None => out.warnings.push(format!(
                        "«{name}»: ScyllaDB no vuelve una opción a su valor por defecto por CQL: sacala de scylla.yaml de cada nodo y reiniciá. Quedó afuera."
                    )),
                },
            },
            SCOPE_DATABASE => {
                if flavor == Flavor::Keyspaces {
                    out.warnings.push(format!(
                        "«{name}»: en Amazon Keyspaces la replicación se amplía agregando regiones (Propiedades del keyspace) o desde la consola de AWS: quedó afuera."
                    ));
                    continue;
                }
                match (name, c.value.as_deref()) {
                    // Re-written from its pairs: the text can't carry more
                    // options (`AND tablets = …`) into the ALTER.
                    ("replication", Some(v)) => {
                        match cql_map(v).filter(|m| m.contains_key("class")) {
                            Some(m) => replication = Some(replication_literal(&m)),
                            None => out.warnings.push(
                                "«replication»: no es un mapa de CQL con su 'class': quedó \
                                 afuera."
                                    .into(),
                            ),
                        }
                    }
                    ("durable_writes", Some(v @ ("true" | "false"))) => durable = Some(v),
                    ("tablets", _) => out.warnings.push(
                        "«tablets»: se fija al crear el keyspace y no se cambia: quedó afuera."
                            .into(),
                    ),
                    (_, None) => out.warnings.push(format!(
                        "«{name}» del keyspace no tiene un valor por defecto al que volver: quedó afuera."
                    )),
                    (_, Some(v)) => out.warnings.push(format!(
                        "«{name}»: «{v}» no es un valor válido: quedó afuera."
                    )),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if replication.is_some() || durable.is_some() {
        match changes
            .database
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            None => out
                .warnings
                .push("Los cambios del keyspace no dicen de cuál: quedaron afuera.".into()),
            Some(db) if is_system_keyspace(db) => out
                .warnings
                .push(format!("{db} es un keyspace del sistema: no se modifica.")),
            Some(db) => {
                let ks = ddl::keyspace_name(db)?;
                match (&replication, durable) {
                    // ScyllaDB puts durable_writes back to true on an ALTER
                    // that doesn't name it: both go in one statement.
                    (Some(r), Some(d)) if flavor == Flavor::Scylla => out.statements.push(format!(
                        "ALTER KEYSPACE {ks} WITH replication = {r} AND durable_writes = {d};"
                    )),
                    _ => {
                        if let Some(d) = durable {
                            out.statements
                                .push(format!("ALTER KEYSPACE {ks} WITH durable_writes = {d};"));
                        }
                        if let Some(r) = &replication {
                            out.statements
                                .push(format!("ALTER KEYSPACE {ks} WITH replication = {r};"));
                            if flavor == Flavor::Scylla {
                                out.warnings.push(
                                    "ScyllaDB vuelve durable_writes a true con un ALTER KEYSPACE que no lo nombra: si el keyspace lo tiene en false, agregá AND durable_writes = false."
                                        .into(),
                                );
                            }
                        }
                    }
                }
                if replication.is_some() {
                    out.warnings.push(
                        "Después de cambiar la replicación hay que correr nodetool repair (o, al bajar réplicas, nodetool cleanup) en cada nodo."
                            .into(),
                    );
                }
            }
        }
    }
    if !file_only.is_empty() {
        out.warnings.push(format!(
            "Solo se cambian en cassandra.yaml (las propiedades del sistema, en jvm-server.options) de cada nodo y con un reinicio; algunas también en caliente con nodetool (setcompactionthroughput, setconcurrency, settimeout…): {}. Quedaron afuera.",
            file_only.join(", ")
        ));
    }
    if updated {
        out.warnings.push(
            "UPDATE system.config cambia el valor en memoria del nodo al que está conectada la sesión: hay que correrlo en cada nodo y no queda en scylla.yaml (se pierde al reiniciar). \
             Las opciones que no se cambian en caliente fallan con «option is not live-updateable»: van en scylla.yaml, con un reinicio."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: este motor no tiene extensiones que se instalen por CQL: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;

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
    fn scylla_script() {
        let s = script(
            Flavor::Scylla,
            &SettingsChanges {
                database: Some("App".into()),
                settings: vec![
                    change(SCOPE_SERVER, "query_tombstone_page_limit", Some("20000")),
                    change(SCOPE_SERVER, "x", Some("it's")),
                    change(SCOPE_SERVER, "compaction_static_shares", None),
                    change(
                        SCOPE_DATABASE,
                        "replication",
                        Some("{'class': 'NetworkTopologyStrategy', 'dc1': '3'}"),
                    ),
                    change(SCOPE_DATABASE, "durable_writes", Some("false")),
                    change(SCOPE_DATABASE, "tablets", Some("true")),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "UPDATE system.config SET value = '20000' WHERE name = 'query_tombstone_page_limit';",
                "UPDATE system.config SET value = 'it''s' WHERE name = 'x';",
                "ALTER KEYSPACE \"App\" WITH replication = {'class': 'NetworkTopologyStrategy', 'dc1': '3'} AND durable_writes = false;",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("«compaction_static_shares»: ScyllaDB no vuelve"));
        assert!(w.contains("«tablets»"));
        assert!(w.contains("live-updateable"));
        assert!(w.contains("nodetool repair"));
    }

    #[test]
    fn cassandra_script() {
        let s = script(
            Flavor::Cassandra,
            &SettingsChanges {
                database: Some("app".into()),
                settings: vec![
                    change(SCOPE_SERVER, "concurrent_reads", Some("64")),
                    change(SCOPE_SERVER, "read_request_timeout", Some("10000ms")),
                    change(SCOPE_DATABASE, "durable_writes", Some("true")),
                    change(
                        SCOPE_DATABASE,
                        "replication",
                        Some("{'class': 'SimpleStrategy', 'replication_factor': '3'}; DROP KEYSPACE x"),
                    ),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["ALTER KEYSPACE app WITH durable_writes = true;"]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("cassandra.yaml"));
        assert!(w.contains("concurrent_reads, read_request_timeout"));
        assert!(w.contains("«replication»: no es un mapa de CQL"));

        let sys = script(
            Flavor::Cassandra,
            &SettingsChanges {
                database: Some("system_auth".into()),
                settings: vec![change(SCOPE_DATABASE, "durable_writes", Some("true"))],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(sys.statements.is_empty());
        let k = script(
            Flavor::Keyspaces,
            &SettingsChanges {
                database: Some("app".into()),
                settings: vec![change(SCOPE_DATABASE, "replication", Some("{}"))],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(k.statements.is_empty());
        assert!(k.warnings[0].contains("Amazon Keyspaces"));
    }

    #[test]
    fn replication_is_a_map_or_nothing() {
        let run = |flavor: Flavor, v: &str| {
            script(
                flavor,
                &SettingsChanges {
                    database: Some("app".into()),
                    settings: vec![change(SCOPE_DATABASE, "replication", Some(v))],
                    extensions: vec![],
                },
            )
            .unwrap()
        };
        for bad in [
            "{'class': 'NetworkTopologyStrategy', 'dc1': '3'} AND tablets = {'enabled': 'false'}",
            "{'class': 'SimpleStrategy'} AND durable_writes = false AND x = {}",
            "{'class' 'SimpleStrategy'}",
            "{'class': 'SimpleStrategy',}",
            "{class: 'SimpleStrategy'}",
            "{'class': 'SimpleStrategy'",
            "{'class': 'Simple'Strategy'}",
            "{'dc1': '3'}",
            "{}",
        ] {
            let s = run(Flavor::Scylla, bad);
            assert!(s.statements.is_empty(), "{bad}: {:?}", s.statements);
            assert!(
                s.warnings
                    .iter()
                    .any(|w| w.starts_with("«replication»: no es un mapa de CQL")),
                "{bad}: {:?}",
                s.warnings
            );
        }
        let s = run(
            Flavor::Cassandra,
            " { 'class' : 'org.apache.cassandra.locator.NetworkTopologyStrategy', 'dc''1': 3 ,'dc2':'2'} ",
        );
        assert_eq!(
            s.statements,
            vec![
                "ALTER KEYSPACE app WITH replication = {'class': 'NetworkTopologyStrategy', 'dc''1': '3', 'dc2': '2'};"
            ]
        );
    }

    #[test]
    fn passwd_and_pwd_names_are_secrets() {
        assert!(secret("ldap_bind_passwd", Some("hunter2")));
        assert!(secret("service_pwd", Some("hunter2")));
        assert!(!secret("some_path", Some("/etc/passwd")));
        let s = scylla_setting(
            "ldap_bind_passwd",
            None,
            Some("string"),
            Some("\"hunter2\""),
        );
        assert_eq!(s.value, None);
        assert!(s.hash.is_some());
    }

    #[test]
    fn rows_become_settings() {
        let s = cassandra_setting("data_file_directories", Some("[/a, /b]".into()));
        assert_eq!(s.value.as_deref(), Some("/a,/b"));
        assert_eq!(s.kind.as_deref(), Some("list"));
        assert!(s.host_specific);
        let s = cassandra_setting("read_request_timeout", Some("5000ms".into()));
        assert_eq!(s.kind, None);
        assert!(!s.host_specific);
        assert_eq!(
            cassandra_setting("concurrent_reads", Some("32".into()))
                .kind
                .as_deref(),
            Some("integer")
        );
        assert!(!host_specific("native_transport_max_threads"));
        assert!(host_specific("native_transport_port"));
        let s = cassandra_setting(
            "client_encryption_options.keystore_password",
            Some("<REDACTED>".into()),
        );
        assert_eq!(s.value, None);
        assert!(s.hash.is_some());
        assert_eq!(s.category.as_deref(), Some("client_encryption_options"));
        assert!(system_property("java.home", Some("/x".into())).is_none());
        let v = system_property("java.version", Some("17".into())).unwrap();
        assert!(v.read_only);
        assert!(
            system_property("cassandra.logdir", Some("/l".into()))
                .unwrap()
                .host_specific
        );

        let s = scylla_setting(
            "authenticator",
            Some("default".into()),
            Some("string"),
            Some("\"org.x.AllowAll\""),
        );
        assert_eq!(s.value.as_deref(), Some("org.x.AllowAll"));
        assert_eq!(s.kind.as_deref(), Some("string"));
        assert_eq!(s.source.as_deref(), Some("default"));
        let s = scylla_setting(
            "data_file_directories",
            Some("internal".into()),
            Some("string list"),
            Some("[\"/var/lib/scylla/data\"]"),
        );
        assert_eq!(s.value.as_deref(), Some("/var/lib/scylla/data"));
        assert_eq!(s.kind.as_deref(), Some("list"));
        assert!(s.host_specific);
        let s = scylla_setting(
            "tablets_mode_for_new_keyspaces",
            None,
            Some("tablets mode"),
            Some("\"enabled\""),
        );
        assert_eq!(s.kind.as_deref(), Some("enum"));
        assert_eq!(
            scylla_setting("compaction_static_shares", None, Some("float"), Some("0"))
                .kind
                .as_deref(),
            Some("real")
        );

        let mut m = BTreeMap::new();
        m.insert(
            "class".to_string(),
            "org.apache.cassandra.locator.NetworkTopologyStrategy".to_string(),
        );
        m.insert("dc1".to_string(), "3".to_string());
        assert_eq!(
            replication_literal(&m),
            "{'class': 'NetworkTopologyStrategy', 'dc1': '3'}"
        );
    }
}
