//! "Comparar configuración" (docs/config-compare.md) on CouchDB:
//!
//! - **Version and edition:** `GET /` (`version`; the vendor when it isn't
//!   Apache's, e.g. IBM Cloudant). Its `features` (`partitioned`,
//!   `nouveau`, `quickjs`…) are the extensions.
//! - **Server:** `GET /_node/_local/_config` (server admins only): every
//!   `[section] key` the node's ini files and the config API set, named
//!   `section/key`. CouchDB keeps its defaults in code, so a key left at its
//!   default isn't listed. In a cluster it's the node that answered: each
//!   node has its own.
//! - **Database:** `_revs_limit`, `_purged_infos_limit`, and the ones fixed
//!   at creation (`partitioned`, shards `q`, replicas `n`).
//! - **Script:** in the driver's HTTP console: `PUT
//!   /_node/_local/_config/{section}/{key}` with the value as a JSON string
//!   (`DELETE` to go back to the default), `PUT /{db}/_revs_limit`,
//!   `PUT /{db}/_purged_infos_limit`.
//!
//! `[admins]` (password hashes), `[jwt_keys]` and any `*secret*`,
//! `*password*`, `*cookie*` are sealed; addresses, ports, paths and the
//! node's `uuid` are host-specific.

use crate::{seg, CouchSession};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use reqwest::Method;
use serde_json::Value;

const REVS_LIMIT: &str = "revs_limit";
const PURGED_INFOS_LIMIT: &str = "purged_infos_limit";
/// Fixed when the database is created.
const PARTITIONED: &str = "partitioned";
const SHARDS: &str = "q";
const REPLICAS: &str = "n";

/// Sizes in bytes.
const BYTES: &[&str] = &[
    "max_document_size",
    "max_http_request_size",
    "max_attachment_size",
    "doc_buffer_size",
    "keyvalue_buffer_size",
];

fn secret(section: &str, key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(section, "admins" | "jwt_keys")
        || ["password", "secret", "cookie", "token", "passphrase"]
            .iter()
            .any(|s| k.contains(s))
}

fn host_specific(section: &str, key: &str) -> bool {
    matches!(key, "port" | "bind_address" | "uuid" | "url" | "seedlist")
        || ["_dir", "_file", "_path", "_port"]
            .iter()
            .any(|s| key.ends_with(s))
        || (section == "log" && key == "file")
}

fn kind(value: &str) -> &'static str {
    if value == "true" || value == "false" {
        "bool"
    } else if value.parse::<i64>().is_ok() {
        "integer"
    } else {
        "string"
    }
}

/// One `[section] key = value` of the node's configuration.
fn setting(section: &str, key: &str, value: &Value) -> Setting {
    let value = match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut s = Setting {
        category: Some(section.into()),
        kind: Some(kind(&value).into()),
        unit: (BYTES.contains(&key) && value.parse::<u64>().is_ok()).then(|| "B".into()),
        host_specific: host_specific(section, key),
        ..Setting::server(format!("{section}/{key}"), Some(value))
    };
    if secret(section, key) {
        s.seal();
    }
    s
}

/// A refused read becomes a note; a lost connection is the error. A user
/// who isn't a server admin gets 401 from `_config` on a session that
/// already signed in.
fn refused(e: Error) -> Result<String> {
    if e.is_connect() || matches!(e, Error::Cancelled) {
        Err(e)
    } else {
        Ok(e.to_string())
    }
}

/// A number the API answers bare (`GET /db/_revs_limit` → `1000`).
fn number(v: &Value) -> Option<String> {
    v.as_u64().map(|n| n.to_string())
}

pub(crate) async fn read(s: &CouchSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let root = s.call(Method::GET, "/", None).await?;
    out.version = root
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    out.edition = root
        .pointer("/vendor/name")
        .and_then(Value::as_str)
        .filter(|v| !v.contains("Apache"))
        .map(str::to_string);
    for f in root
        .get("features")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        out.extensions.push(Extension {
            scope: SCOPE_SERVER.into(),
            name: f.into(),
            version: None,
            kind: "feature".into(),
            status: None,
        });
    }

    match s.call(Method::GET, "/_node/_local/_config", None).await {
        Ok(Value::Object(sections)) => {
            for (section, keys) in &sections {
                let Some(keys) = keys.as_object() else {
                    continue;
                };
                for (key, value) in keys {
                    out.settings.push(setting(section, key, value));
                }
            }
            out.notes.push(
                "CouchDB lista solo lo que fijan sus archivos .ini y la API de configuración: \
                 una clave en su valor por omisión no aparece."
                    .into(),
            );
        }
        Ok(_) => {}
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!(
                "No se pudo leer la configuración (_node/_local/_config; solo la ve un \
                 administrador del servidor): {m}"
            ));
        }
    }
    if let Ok(m) = s.call(Method::GET, "/_membership", None).await {
        let nodes = m
            .get("cluster_nodes")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if nodes > 1 {
            out.notes.push(format!(
                "El clúster tiene {nodes} nodos y cada uno tiene su configuración: se leyó la del \
                 nodo que atendió el pedido."
            ));
        }
    }

    if let Some(db) = database.filter(|d| !d.is_empty() && !d.starts_with('_')) {
        read_database(s, db, &mut out).await?;
    }
    Ok(out)
}

/// The database's limits and what its creation fixed.
async fn read_database(s: &CouchSession, db: &str, out: &mut ServerSettings) -> Result<()> {
    let path = format!("/{}", seg(db));
    for (name, what) in [
        (REVS_LIMIT, "_revs_limit"),
        (PURGED_INFOS_LIMIT, "_purged_infos_limit"),
    ] {
        match s.call(Method::GET, &format!("{path}/{what}"), None).await {
            Ok(v) => out.settings.push(Setting {
                category: Some("Database".into()),
                kind: Some("integer".into()),
                default: Some("1000".into()),
                restart: Some(false),
                ..Setting::database(name, number(&v))
            }),
            Err(e) => {
                let m = refused(e)?;
                out.notes
                    .push(format!("No se pudo leer {what} de la base: {m}"));
            }
        }
    }
    match s.call(Method::GET, &path, None).await {
        Ok(info) => {
            let partitioned = info
                .pointer("/props/partitioned")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            for (name, kind, value) in [
                (PARTITIONED, "bool", Some(partitioned.to_string())),
                (
                    SHARDS,
                    "integer",
                    info.pointer("/cluster/q").and_then(number),
                ),
                (
                    REPLICAS,
                    "integer",
                    info.pointer("/cluster/n").and_then(number),
                ),
            ] {
                if value.is_some() {
                    out.settings.push(Setting {
                        category: Some("Database".into()),
                        kind: Some(kind.into()),
                        read_only: true,
                        ..Setting::database(name, value)
                    });
                }
            }
        }
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!("No se pudo leer la base: {m}"));
        }
    }
    Ok(())
}

/// The statements that give the node and the database `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut server = false;
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                let Some((section, key)) = name
                    .split_once('/')
                    .filter(|(s, k)| !s.is_empty() && !k.is_empty())
                else {
                    out.warnings
                        .push(format!("«{name}» no es «sección/clave»: quedó afuera."));
                    continue;
                };
                let path = format!("/_node/_local/_config/{}/{}", seg(section), seg(key));
                out.statements.push(match &c.value {
                    Some(v) => format!("PUT {path}\n{}", Value::String(v.clone())),
                    None => format!("DELETE {path}"),
                });
                server = true;
            }
            SCOPE_DATABASE => {
                let Some(db) = changes
                    .database
                    .as_deref()
                    .filter(|d| !d.is_empty() && !d.starts_with('_'))
                else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                let what = match name {
                    REVS_LIMIT => "_revs_limit",
                    PURGED_INFOS_LIMIT => "_purged_infos_limit",
                    PARTITIONED | SHARDS | REPLICAS => {
                        out.warnings.push(format!(
                            "«{name}» se fija al crear la base: quedó afuera (hay que crear otra \
                             y replicar los documentos)."
                        ));
                        continue;
                    }
                    _ => {
                        out.warnings.push(format!(
                            "«{name}» de la base no se cambia por la API: quedó afuera."
                        ));
                        continue;
                    }
                };
                let n = c.value.as_deref().unwrap_or("1000").trim();
                if n.parse::<u64>().map_or(true, |n| n == 0) {
                    out.warnings.push(format!(
                        "«{name}»: «{n}» no es un entero positivo: quedó afuera."
                    ));
                    continue;
                }
                out.statements.push(format!("PUT /{}/{what}\n{n}", seg(db)));
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if server {
        out.warnings.push(
            "La API de configuración cambia solo el nodo que atiende el pedido: en un clúster \
             corré el script en cada nodo (o cambiá _local por el nombre de cada uno). Los \
             cambios quedan en su local.ini; algunos (puertos, direcciones) toman efecto al \
             reiniciar."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}» es una función de CouchDB que se habilita con su configuración o su \
             instalación, no con un comando: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};
    use serde_json::json;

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
    fn server_and_database_script() {
        let s = script(&SettingsChanges {
            database: Some("ventas/2024".into()),
            settings: vec![
                change(SCOPE_SERVER, "couchdb/max_document_size", Some("8000000")),
                change(SCOPE_SERVER, "log/level", Some("warning")),
                change(SCOPE_SERVER, "feature_flags/partitioned||*", Some("true")),
                change(SCOPE_SERVER, "chttpd/require_valid_user", None),
                change(SCOPE_SERVER, "sinbarra", Some("x")),
                change(SCOPE_DATABASE, REVS_LIMIT, Some("500")),
                change(SCOPE_DATABASE, PURGED_INFOS_LIMIT, None),
                change(SCOPE_DATABASE, SHARDS, Some("8")),
                change(SCOPE_DATABASE, REVS_LIMIT, Some("0")),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "nouveau".into(),
                kind: "feature".into(),
                version: None,
                action: EXTENSION_INSTALL.into(),
            }],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "PUT /_node/_local/_config/couchdb/max_document_size\n\"8000000\"",
                "PUT /_node/_local/_config/log/level\n\"warning\"",
                "PUT /_node/_local/_config/feature_flags/partitioned%7C%7C%2A\n\"true\"",
                "DELETE /_node/_local/_config/chttpd/require_valid_user",
                "PUT /ventas%2F2024/_revs_limit\n500",
                "PUT /ventas%2F2024/_purged_infos_limit\n1000",
            ]
        );
        let all = s.warnings.join("\n");
        for w in ["«sinbarra»", "«q» se fija", "«0»", "cada nodo", "«nouveau»"] {
            assert!(all.contains(w), "{w}: {all}");
        }
    }

    #[test]
    fn settings_read() {
        let s = setting("admins", "admin", &json!("-pbkdf2:sha256-abc,def,600000"));
        assert_eq!(s.value, None);
        assert_eq!(s.hash.as_deref().map(str::len), Some(64));
        assert!(setting("chttpd_auth", "secret", &json!("x")).hash.is_some());
        let s = setting("chttpd", "port", &json!("5984"));
        assert!(s.host_specific);
        assert_eq!(s.name, "chttpd/port");
        assert_eq!(s.category.as_deref(), Some("chttpd"));
        assert_eq!(s.kind.as_deref(), Some("integer"));
        assert!(setting("couchdb", "database_dir", &json!("./data")).host_specific);
        assert!(setting("couchdb", "uuid", &json!("beaf")).host_specific);
        let s = setting("couchdb", "max_document_size", &json!("8000000"));
        assert_eq!(s.unit.as_deref(), Some("B"));
        assert!(!s.host_specific);
        assert_eq!(
            setting("feature_flags", "partitioned||*", &json!("true"))
                .kind
                .as_deref(),
            Some("bool")
        );
    }
}
