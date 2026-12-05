//! "Comparar configuración" (docs/config-compare.md) on OrientDB:
//!
//! - **Server:** the global configuration of `GET /server`
//!   (`globalProperties`: key, value, default, description and whether it
//!   changes while running) and the `<properties>` of
//!   `orientdb-server-config.xml` (`properties`). `GET /server` needs a
//!   server user (root): without one, a note. The unit comes from the
//!   description when it says it ("in ms", "in megabytes").
//! - **Version:** `GET /database/{db}` (`server.version`), or `GET
//!   /server/version` without a database.
//! - **Database (the one asked):** the attributes `ALTER DATABASE` changes
//!   (`metadata:database`: time zone, locale, charset, date formats,
//!   cluster selection, minimum clusters, conflict strategy, validation)
//!   and its custom attributes (`strictSql`…), with the names "Propiedades"
//!   uses (`timezone`, `locale_language`, `custom:<name>`…).
//! - **Extensions:** the HTTP API lists no plugins.
//! - **Script:** `ALTER DATABASE` (as "Propiedades" writes it). The global
//!   configuration has no SQL: the warnings say where it changes (the
//!   HTTP call `POST /server/configuration.<key>/<value>` for those that
//!   change while running, `orientdb-server-config.xml` or `-D` and a
//!   restart for the rest).
//!
//! Values that can hold a password, a key or a token are sealed (OrientDB
//! already shows its own as `<hidden>`).

use crate::{as_text, properties, seg, OrientSession};
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// A value that may hold a password, a key or a token.
pub(crate) fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "secret",
        "credential",
        "token",
        "encryptionkey",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n.ends_with(".key")
}

/// Paths, addresses, ports and names of this server.
pub(crate) fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("file")
        || n.split(['.', '_', '-']).any(|t| {
            matches!(t, "port" | "address" | "host" | "hostname" | "dir" | "url")
                || t.ends_with("path")
                || t.ends_with("directory")
        })
        || n == "network.http.serverinfo"
}

/// The unit a description names ("Default timeout for commands (in ms)").
pub(crate) fn unit_of(description: &str) -> Option<&'static str> {
    let d = description.to_ascii_lowercase();
    const UNITS: &[(&str, &str)] = &[
        ("in milliseconds", "ms"),
        ("(in ms", "ms"),
        ("in seconds", "s"),
        ("in minutes", "min"),
        ("in megabytes", "MB"),
        ("(in mb", "MB"),
        ("in kilobytes", "kB"),
        ("(in kb", "kB"),
        ("in bytes", "B"),
    ];
    UNITS.iter().find(|(w, _)| d.contains(w)).map(|(_, u)| *u)
}

fn kind_of(v: &Value) -> Option<&'static str> {
    match v {
        Value::Bool(_) => Some("bool"),
        Value::Number(n) if n.is_f64() => Some("real"),
        Value::Number(_) => Some("integer"),
        Value::String(s) if s == "true" || s == "false" => Some("bool"),
        Value::String(s) if s.parse::<i64>().is_ok() => Some("integer"),
        Value::String(_) => Some("string"),
        _ => None,
    }
}

fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        other => Some(as_text(other)),
    }
}

/// The global configuration and server properties of `GET /server`.
pub(crate) fn server_settings(server: &Value) -> Vec<Setting> {
    let file: BTreeMap<String, Option<String>> = server
        .get("properties")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    Some((as_text(p.get("name")?), p.get("value").and_then(value_text)))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in server
        .get("globalProperties")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let Some(key) = p.get("key").map(as_text) else {
            continue;
        };
        let raw = p.get("value").unwrap_or(&Value::Null);
        let value = value_text(raw);
        let default = p.get("defaultValue").and_then(value_text);
        let description = p.get("description").map(as_text).filter(|d| !d.is_empty());
        let numeric = value.as_deref().is_some_and(|v| v.parse::<f64>().is_ok());
        let source = if file.contains_key(&key) {
            Some("orientdb-server-config.xml")
        } else if value == default {
            Some("default")
        } else {
            None
        };
        let can_change = p.get("canChange").and_then(Value::as_bool);
        let mut s = Setting {
            category: key.split('.').next().map(str::to_string),
            unit: description
                .as_deref()
                .and_then(unit_of)
                .filter(|_| numeric)
                .map(str::to_string),
            kind: kind_of(raw)
                .or_else(|| p.get("defaultValue").and_then(kind_of))
                .map(str::to_string),
            default,
            source: source.map(str::to_string),
            description,
            restart: can_change.map(|c| !c),
            host_specific: host_specific(&key),
            ..Setting::server(key.clone(), value)
        };
        if secret(&key) {
            s.seal();
        }
        seen.insert(key);
        out.push(s);
    }
    // Server properties that aren't global settings.
    for (name, value) in file {
        if seen.contains(&name) {
            continue;
        }
        let mut s = Setting {
            category: Some("server".into()),
            source: Some("orientdb-server-config.xml".into()),
            restart: Some(true),
            host_specific: host_specific(&name),
            ..Setting::server(name.clone(), value)
        };
        if secret(&name) {
            s.seal();
        }
        out.push(s);
    }
    out
}

/// The database's attributes (`metadata:database`) and custom attributes
/// (`GET /database/{db}`, `config.properties`), as "Propiedades" names them.
pub(crate) fn database_settings(meta: &serde_json::Map<String, Value>, db: &Value) -> Vec<Setting> {
    let m = |k: &str| {
        meta.get(k)
            .map(as_text)
            .filter(|s| !s.is_empty() && s != "null")
    };
    let attr = |name: &str, value: Option<String>, kind: &str| Setting {
        category: Some("database".into()),
        kind: Some(kind.into()),
        source: Some("ALTER DATABASE".into()),
        restart: Some(false),
        ..Setting::database(name, value)
    };
    let mut out = vec![
        attr("timezone", m("timezone"), "string"),
        attr("locale_language", m("localeLanguage"), "string"),
        attr("locale_country", m("localeCountry"), "string"),
        attr("charset", m("charset"), "string"),
        attr("date_format", m("dateFormat"), "string"),
        attr("datetime_format", m("dateTimeFormat"), "string"),
        attr("cluster_selection", m("clusterSelection"), "enum"),
        attr("minimum_clusters", m("minimumClusters"), "integer"),
        attr("conflict_strategy", m("conflictStrategy"), "enum"),
        attr(
            "validation",
            Some((m("validation").as_deref() != Some("false")).to_string()),
            "bool",
        ),
    ];
    for p in db
        .pointer("/config/properties")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let Some(name) = p.get("name").map(as_text) else {
            continue;
        };
        // Its own id, and validation (above) live here too.
        if matches!(name.as_str(), "databaseInstenceId" | "validation") {
            continue;
        }
        let value = p.get("value").and_then(value_text);
        let mut s = if name == "strictSql" {
            attr("strict_sql", value, "bool")
        } else {
            attr(&format!("custom:{name}"), value, "string")
        };
        if secret(&name) {
            s.seal();
        }
        out.push(s);
    }
    out
}

/// Turns a refusal into a note; a lost connection stays an error.
fn noted<T>(r: Result<T>, what: &str, notes: &mut Vec<String>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Error::Query(e) | Error::AuthFailed(e)) => {
            notes.push(format!("No se pudo leer {what}: {e}"));
            Ok(None)
        }
        Err(Error::Statement(e)) => {
            notes.push(format!("No se pudo leer {what}: {}", e.message));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub(crate) async fn read(s: &OrientSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let db = database
        .filter(|d| !d.is_empty())
        .map(str::to_string)
        .or_else(|| (!s.db.is_empty()).then(|| s.db.clone()));
    let meta = match &db {
        Some(d) => noted(
            s.call(Method::GET, &format!("/database/{}", seg(d)), None)
                .await,
            "la base",
            &mut out.notes,
        )?,
        None => None,
    };
    out.version = match meta
        .as_ref()
        .and_then(|m| m.pointer("/server/version"))
        .map(as_text)
    {
        Some(v) => v,
        None => crate::request(
            &s.http,
            &s.base,
            &s.auth,
            Method::GET,
            "/server/version",
            None,
        )
        .await
        .map(|t| t.trim().to_string())
        .unwrap_or_default(),
    };
    if let Some(server) = noted(
        s.call(Method::GET, "/server", None).await,
        "la configuración del servidor (GET /server pide un usuario del servidor, como root)",
        &mut out.notes,
    )? {
        out.settings = server_settings(&server);
    }
    if let (Some(d), Some(meta)) = (database.filter(|d| !d.is_empty()), &meta) {
        let path = format!("/command/{}/sql/-/-1", seg(d));
        let body = json!({ "command": "SELECT FROM metadata:database" });
        if let Some(text) = noted(
            crate::request(&s.http, &s.base, &s.auth, Method::POST, &path, Some(&body)).await,
            "los atributos de la base",
            &mut out.notes,
        )? {
            let attrs: serde_json::Map<String, Value> = crate::parse_reply(&text)
                .map_err(Error::Query)?
                .records
                .into_iter()
                .next()
                .unwrap_or_default()
                .into_iter()
                .collect();
            out.settings.extend(database_settings(&attrs, meta));
        }
    }
    Ok(out)
}

/// The statements that give the database `changes`; the server's global
/// configuration has no SQL, so it goes in the warnings.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut live = Vec::new();
    let mut file_only = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                if c.restart == Some(false) {
                    live.push(format!(
                        "{name} → POST /server/configuration.{name}/{}",
                        seg(c.value.as_deref().unwrap_or(""))
                    ));
                } else {
                    file_only.push(name.to_string());
                }
            }
            SCOPE_DATABASE => {
                let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                let Some(value) = &c.value else {
                    out.warnings.push(format!(
                        "«{name}»: OrientDB no vuelve un atributo de la base a su valor de fábrica: quedó afuera."
                    ));
                    continue;
                };
                let mut one = BTreeMap::new();
                // "Propiedades" takes `validation` and `strict_sql` as
                // "true" or "" (off).
                let v = match (name, value.as_str()) {
                    ("validation" | "strict_sql", "false") => String::new(),
                    _ => value.clone(),
                };
                one.insert(name.to_string(), v);
                match properties::alter(db, &one) {
                    Ok(statements) => out.statements.extend(statements),
                    Err(e) => out.warnings.push(format!("«{name}»: {e}: quedó afuera.")),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "ALTER DATABASE cambia la base donde corre: abrí el script sobre esa base.".into(),
        );
    }
    if !live.is_empty() {
        out.warnings.push(format!(
            "La configuración global no tiene SQL: las que cambian en caliente se cambian con la API HTTP (usuario root), sin quedar guardadas: {}. Quedaron afuera.",
            live.join("; ")
        ));
    }
    if !file_only.is_empty() {
        out.warnings.push(format!(
            "Solo se cambian en orientdb-server-config.xml (<properties>) o con -D<nombre>=<valor> en server.sh, y con un reinicio: {}. Quedaron afuera.",
            file_only.join(", ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: los plugins de OrientDB se instalan en su carpeta plugins/ con un reinicio: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;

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
    fn script_text() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(
                    SCOPE_DATABASE,
                    "timezone",
                    Some("America/Argentina/Buenos_Aires"),
                    Some(false),
                ),
                change(SCOPE_DATABASE, "validation", Some("false"), Some(false)),
                change(SCOPE_DATABASE, "strict_sql", Some("true"), Some(false)),
                change(SCOPE_DATABASE, "custom:miClave", Some("it's"), Some(false)),
                change(SCOPE_DATABASE, "minimum_clusters", Some("x"), Some(false)),
                change(SCOPE_DATABASE, "charset", None, Some(false)),
                change(SCOPE_SERVER, "command.timeout", Some("1000"), Some(false)),
                change(
                    SCOPE_SERVER,
                    "storage.diskCache.bufferSize",
                    Some("4096"),
                    Some(true),
                ),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER DATABASE TIMEZONE 'America/Argentina/Buenos_Aires'",
                "ALTER DATABASE VALIDATION false",
                "ALTER DATABASE CUSTOM strictSql=true",
                "ALTER DATABASE CUSTOM miClave='it\\'s'",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("«minimum_clusters»"));
        assert!(w.contains("«charset»"));
        assert!(w.contains("POST /server/configuration.command.timeout/1000"));
        assert!(w.contains("con un reinicio: storage.diskCache.bufferSize."));
    }

    #[test]
    fn server_rows() {
        let server = serde_json::json!({
            "properties": [{"name": "profiler.enabled", "value": "false"}, {"name": "my.prop", "value": "x"}],
            "globalProperties": [
                {"key": "command.timeout", "description": "Default timeout for commands (in ms)", "value": "12345", "defaultValue": 0, "canChange": true},
                {"key": "profiler.enabled", "description": "", "value": false, "defaultValue": false, "canChange": true},
                {"key": "storage.encryptionKey", "description": "hidden", "value": "<hidden>", "defaultValue": null, "canChange": false},
                {"key": "distributed.backupDirectory", "description": "", "value": "../backup/databases", "defaultValue": "../backup/databases", "canChange": false},
                {"key": "storage.diskCache.bufferSize", "description": "Size of disk buffer in megabytes", "value": 4096, "defaultValue": 4096, "canChange": false}
            ]
        });
        let got = server_settings(&server);
        let find = |n: &str| {
            got.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        let t = find("command.timeout");
        assert_eq!(t.unit.as_deref(), Some("ms"));
        assert_eq!(t.kind.as_deref(), Some("integer"));
        assert_eq!(t.restart, Some(false));
        assert_eq!(t.source, None);
        assert_eq!(t.default.as_deref(), Some("0"));
        assert_eq!(
            find("profiler.enabled").source.as_deref(),
            Some("orientdb-server-config.xml")
        );
        assert!(find("storage.encryptionKey").hash.is_some());
        assert!(find("distributed.backupDirectory").host_specific);
        assert!(host_specific("storage.wal.path"));
        assert!(!host_specific("db.custom.support"));
        assert_eq!(
            find("storage.diskCache.bufferSize").unit.as_deref(),
            Some("MB")
        );
        assert_eq!(find("storage.diskCache.bufferSize").restart, Some(true));
        assert_eq!(
            find("my.prop").source.as_deref(),
            Some("orientdb-server-config.xml")
        );
    }

    #[test]
    fn database_rows() {
        let meta: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
            "timezone": "Etc/UTC", "localeLanguage": "en", "clusterSelection": "null",
            "minimumClusters": "18", "validation": "true"
        }))
        .unwrap();
        let db = serde_json::json!({"config": {"properties": [
            {"name": "databaseInstenceId", "value": "x"}, {"name": "strictSql", "value": "true"},
            {"name": "validation", "value": "true"}, {"name": "apiPassword", "value": "s"}
        ]}});
        let got = database_settings(&meta, &db);
        let find = |n: &str| {
            got.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        assert_eq!(find("timezone").value.as_deref(), Some("Etc/UTC"));
        assert_eq!(find("cluster_selection").value, None);
        assert_eq!(find("validation").value.as_deref(), Some("true"));
        assert_eq!(find("strict_sql").kind.as_deref(), Some("bool"));
        assert!(find("custom:apiPassword").hash.is_some());
        assert!(!got.iter().any(|s| s.name.contains("databaseInstenceId")));
        assert!(got.iter().all(|s| s.scope == SCOPE_DATABASE));
        assert_eq!(unit_of("Timeout in seconds"), Some("s"));
    }
}
