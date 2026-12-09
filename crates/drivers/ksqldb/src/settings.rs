//! "Comparar configuración" (docs/config-compare.md) for ksqlDB:
//!
//! - **Server:** `SHOW PROPERTIES`, sent without the session's own
//!   properties so what comes back is the server's: every property with
//!   its value, whether `ALTER SYSTEM` can change it (`editable`), and,
//!   from `defaultProperties`, whether it's at its default.
//! - **Version and edition:** `/info` (`KsqlServerInfo.version`: 0.x is
//!   the standalone ksqlDB, 5.x onwards Confluent Platform's).
//! - **Extensions:** the user's UDFs, UDAFs and UDTFs (jars in
//!   `ksql.extension.dir`) with the version their author gave them:
//!   `DESCRIBE FUNCTION` of each function `SHOW FUNCTIONS` lists that the
//!   built-in catalog doesn't know, kept when its `path` isn't `internal`.
//! - **Script:** `ALTER SYSTEM 'name'='value';` for the editable
//!   properties (it needs the shared runtime,
//!   `ksql.runtime.feature.shared.enabled`); the rest go in
//!   `ksql-server.properties` and need a restart.
//!
//! ksqlDB has no databases: every setting is the server's.

use crate::{check, functions, http_error, KsqlSession, KSQL_JSON};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::{json, Value};
use std::collections::HashSet;

/// At most this many `DESCRIBE FUNCTION`s, one request each.
const MAX_DESCRIBES: usize = 40;

fn text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        v => Some(v.to_string()),
    }
}

fn guess_kind(v: &str) -> &'static str {
    if v == "true" || v == "false" {
        "bool"
    } else if v.parse::<i64>().is_ok() {
        "integer"
    } else if v.parse::<f64>().is_ok() {
        "real"
    } else {
        "string"
    }
}

/// Addresses, paths and ids of this server or cluster.
fn host_specific(name: &str) -> bool {
    [
        ".dir",
        ".location",
        ".url",
        ".file",
        ".path",
        "bootstrap.servers",
        "listeners",
        "listener",
        "service.id",
        "host.name",
        "application.server",
        "worker.config",
    ]
    .iter()
    .any(|s| name.ends_with(s))
}

/// Passwords, keys and JAAS configurations.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("password")
        || n.contains("secret")
        || n.ends_with("jaas.config")
        || n.ends_with("user.info")
        || n.ends_with("api.key")
}

fn unit(name: &str) -> Option<&'static str> {
    if name.ends_with(".ms") {
        Some("ms")
    } else if name.ends_with(".seconds") {
        Some("s")
    } else if name.ends_with(".bytes") || name.ends_with(".bytes.buffering") {
        Some("B")
    } else {
        None
    }
}

/// `SHOW PROPERTIES`' entity as settings.
pub(crate) fn properties(entity: &Value) -> Vec<Setting> {
    let defaults: HashSet<&str> = entity
        .get("defaultProperties")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut out: Vec<Setting> = entity
        .get("properties")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let name = text(p.get("name"))?;
            let value = text(p.get("value"));
            let editable = p.get("editable").and_then(Value::as_bool).unwrap_or(false);
            let level = text(p.get("level")).unwrap_or_default();
            let category = name.split('.').take(2).collect::<Vec<_>>().join(".");
            let mut s = Setting {
                category: Some(category),
                kind: value.as_deref().map(|v| guess_kind(v).into()),
                unit: unit(&name).map(str::to_string),
                source: Some(
                    if defaults.contains(name.as_str()) {
                        "default"
                    } else {
                        "ksql-server.properties / ALTER SYSTEM"
                    }
                    .into(),
                ),
                description: Some(match (editable, level.as_str()) {
                    (true, "QUERY") => "Se cambia con ALTER SYSTEM y, por sesión, con SET.".into(),
                    (true, _) => "Se cambia con ALTER SYSTEM.".into(),
                    (false, _) => "Se fija en ksql-server.properties.".into(),
                }),
                restart: Some(!editable),
                host_specific: host_specific(&name),
                ..Setting::server(name, value)
            };
            if secret(&s.name) {
                s.seal();
            }
            Some(s)
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A function name as ksqlDB writes one: a letter or `_`, then letters,
/// digits and `_`.
fn identifier(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The names `SHOW FUNCTIONS` lists that the built-in catalog doesn't
/// know (the user's functions, or built-ins newer than the catalog). Each
/// goes into a `DESCRIBE FUNCTION` of its own: a name that isn't an
/// identifier is left out, so the server's text never adds a statement.
pub(crate) fn unknown_functions(entity: &Value) -> Vec<String> {
    let known: HashSet<String> = functions::static_catalog()
        .into_iter()
        .map(|f| f.name.to_ascii_uppercase())
        .collect();
    let mut out: Vec<String> = entity
        .get("functions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| text(f.get("name")))
        .filter(|n| identifier(n))
        .filter(|n| {
            let u = n.to_ascii_uppercase();
            !known.contains(&u) && !functions::FIXTURES.contains(&u.as_str())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `DESCRIBE FUNCTION`'s entity as an extension, when it isn't a
/// built-in.
pub(crate) fn udf(entity: &Value) -> Option<Extension> {
    let path = text(entity.get("path")).unwrap_or_default();
    if path.is_empty() || path == "internal" {
        return None;
    }
    let kind = match text(entity.get("type")).as_deref() {
        Some("AGGREGATE") => "UDAF",
        Some("TABLE") => "UDTF",
        _ => "UDF",
    };
    Some(Extension {
        scope: SCOPE_SERVER.into(),
        name: text(entity.get("name"))?,
        version: text(entity.get("version")).filter(|v| !v.is_empty()),
        kind: kind.into(),
        status: None,
    })
}

/// 0.x is the standalone ksqlDB; Confluent Platform numbers it as itself.
pub(crate) fn edition(version: &str) -> Option<String> {
    let major = version.split('.').next()?.parse::<u32>().ok()?;
    Some(
        if major == 0 {
            "ksqlDB"
        } else {
            "ksqlDB (Confluent Platform)"
        }
        .into(),
    )
}

/// A statement through `/ksql` without the session's properties.
async fn plain(s: &KsqlSession, stmt: &str) -> Result<Vec<Value>> {
    let body = json!({ "ksql": stmt, "streamsProperties": {} });
    let resp = s
        .conn
        .post("/ksql")
        .header("Content-Type", KSQL_JSON)
        .header("Accept", KSQL_JSON)
        .body(body.to_string())
        .send()
        .await
        .map_err(http_error)?;
    let v: Value = check(resp).await?.json().await.map_err(Error::query)?;
    Ok(match v {
        Value::Array(a) => a,
        v => vec![v],
    })
}

pub(crate) async fn read(s: &KsqlSession) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    if let Ok(info) = s.get_json("/info").await {
        out.version = text(info.pointer("/KsqlServerInfo/version")).unwrap_or_default();
        out.edition = edition(&out.version);
    }
    let props = plain(s, "SHOW PROPERTIES;").await?;
    if let Some(e) = props.iter().find(|e| e.get("properties").is_some()) {
        out.settings = properties(e);
    }
    match plain(s, "SHOW FUNCTIONS;").await {
        Ok(list) => {
            let names = list
                .iter()
                .find(|e| e.get("functions").is_some())
                .map(unknown_functions)
                .unwrap_or_default();
            if names.len() > MAX_DESCRIBES {
                out.notes.push(format!(
                    "Hay {} funciones que no son de las conocidas: se revisaron las primeras \
                     {MAX_DESCRIBES}.",
                    names.len()
                ));
            }
            for name in names.iter().take(MAX_DESCRIBES) {
                match plain(s, &format!("DESCRIBE FUNCTION {name};")).await {
                    Ok(d) => out.extensions.extend(d.iter().filter_map(udf)),
                    Err(e) => out
                        .notes
                        .push(format!("No se pudo describir la función {name}: {e}")),
                }
            }
        }
        Err(e) => out
            .notes
            .push(format!("No se pudieron leer las funciones: {e}")),
    }
    out.extensions.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// A value between single quotes, as ksqlDB writes literals.
fn lit(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// `ALTER SYSTEM` for what the target lets change at run time; the rest,
/// as warnings.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut file = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope == SCOPE_DATABASE {
            out.warnings.push(format!(
                "«{name}»: ksqlDB no tiene bases de datos: quedó afuera."
            ));
            continue;
        }
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !valid {
            out.warnings.push(format!(
                "«{name}» no es una propiedad de ksqlDB: quedó afuera."
            ));
            continue;
        }
        let Some(value) = &c.value else {
            out.warnings.push(format!(
                "«{name}»: ALTER SYSTEM no tiene un RESET: para volver al valor por omisión, \
                 sacalo de ksql-server.properties y reiniciá."
            ));
            continue;
        };
        // `restart` is the target's: Some(true) when it isn't editable there.
        if c.restart == Some(true) {
            file.push(format!("{name}={value}"));
            continue;
        }
        out.statements
            .push(format!("ALTER SYSTEM {}={};", lit(name), lit(value)));
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "ALTER SYSTEM cambia todo el clúster y rige para las consultas nuevas; necesita el \
             runtime compartido (ksql.runtime.feature.shared.enabled=true, el de Confluent \
             Cloud) y rechaza las propiedades que no son editables. SET solo cambia la sesión."
                .into(),
        );
    }
    if !file.is_empty() {
        out.warnings.push(format!(
            "Estas propiedades no se cambian en caliente: van en ksql-server.properties (o en \
             variables KSQL_…) de cada servidor y rigen al reiniciarlo.\n{}",
            file.join("\n")
        ));
    }
    if !changes.extensions.is_empty() {
        out.warnings.push(
            "Las UDF son jars en ksql.extension.dir de cada servidor: se copian o se borran ahí y \
             rigen al reiniciarlo. Quedaron afuera."
                .into(),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;

    #[test]
    fn properties_functions_and_edition() {
        let e = json!({
            "properties": [
                {"name": "ksql.streams.commit.interval.ms", "scope": "KSQL", "value": "2000", "editable": true, "level": "SERVER"},
                {"name": "ksql.query.pull.table.scan.enabled", "value": "true", "editable": true, "level": "QUERY"},
                {"name": "ksql.streams.bootstrap.servers", "value": "kafka:9092", "editable": false, "level": "SERVER"},
                {"name": "ksql.extension.dir", "value": "ext", "editable": false, "level": "SERVER"},
                {"name": "ksql.streams.sasl.jaas.config", "value": "x required;", "editable": false, "level": "SERVER"},
            ],
            "defaultProperties": ["ksql.extension.dir"],
            "overwrittenProperties": [],
        });
        let s = properties(&e);
        let get = |n: &str| s.iter().find(|x| x.name == n).unwrap();
        let commit = get("ksql.streams.commit.interval.ms");
        assert_eq!(commit.unit.as_deref(), Some("ms"));
        assert_eq!(commit.restart, Some(false));
        assert_eq!(commit.category.as_deref(), Some("ksql.streams"));
        assert_eq!(
            commit.source.as_deref(),
            Some("ksql-server.properties / ALTER SYSTEM")
        );
        assert_eq!(
            get("ksql.query.pull.table.scan.enabled").kind.as_deref(),
            Some("bool")
        );
        assert!(get("ksql.streams.bootstrap.servers").host_specific);
        assert_eq!(get("ksql.streams.bootstrap.servers").restart, Some(true));
        assert_eq!(get("ksql.extension.dir").source.as_deref(), Some("default"));
        assert_eq!(get("ksql.streams.sasl.jaas.config").value, None);

        let f = json!({"functions": [
            {"name": "ABS", "type": "SCALAR"}, {"name": "MY_UDF", "type": "SCALAR"},
            {"name": "TEST_UDF", "type": "SCALAR"},
        ]});
        assert_eq!(unknown_functions(&f), vec!["MY_UDF"]);
        let ext = udf(
            &json!({"name": "MY_UDF", "path": "/ext/my.jar", "version": "1.2", "type": "SCALAR"}),
        );
        assert_eq!(
            ext.as_ref()
                .map(|e| (e.kind.as_str(), e.version.as_deref())),
            Some(("UDF", Some("1.2")))
        );
        assert!(udf(&json!({"name": "ABS", "path": "internal"})).is_none());
        assert_eq!(edition("0.29.0").as_deref(), Some("ksqlDB"));
        assert_eq!(
            edition("7.7.1").as_deref(),
            Some("ksqlDB (Confluent Platform)")
        );
    }

    /// Each name goes into a `DESCRIBE FUNCTION` statement of its own.
    #[test]
    fn only_identifiers_are_described() {
        let f = json!({"functions": [
            {"name": "MY_UDF"}, {"name": "X; DROP STREAM s"}, {"name": "a b"},
            {"name": "1X"}, {"name": ""}, {"name": "_u2"},
        ]});
        assert_eq!(unknown_functions(&f), vec!["MY_UDF", "_u2"]);
    }

    #[test]
    fn alter_system_or_file() {
        let c = |name: &str, value: Option<&str>, restart: Option<bool>| SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        };
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                c("ksql.streams.commit.interval.ms", Some("1000"), Some(false)),
                c("ksql.output.topic.name.prefix", Some("it's"), None),
                c("ksql.streams.num.stream.threads", Some("8"), Some(true)),
                c("ksql.query.retry.backoff.max.ms", None, Some(false)),
                c("x'; DROP", Some("1"), None),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM 'ksql.streams.commit.interval.ms'='1000';",
                "ALTER SYSTEM 'ksql.output.topic.name.prefix'='it''s';",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("ksql.streams.num.stream.threads=8"));
        assert!(has("«ksql.query.retry.backoff.max.ms»"));
        assert!(has("«x'; DROP»"));
        assert!(has("ksql.runtime.feature.shared.enabled"));
    }
}
