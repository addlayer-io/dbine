//! "Comparar configuración" (docs/config-compare.md) on Dremio.
//!
//! - **System options** (`sys.options`, the "support keys"): every option
//!   with its kind and whether `ALTER SYSTEM` changed it. Dremio reports no
//!   default nor description. The rows of a query or session (the job's
//!   own settings) are left out when the system has the option, else marked
//!   host-specific.
//! - **Boot options** (`sys.boot`, the `dremio.*` keys of `dremio.conf`) as
//!   `boot.<name>`: they need a restart. The rest are Java's system
//!   properties.
//! - **Database:** the space's or source's type and, for a source, its
//!   metadata and reflection refresh policies (what "Propiedades" shows).
//! - **Sources** (`/api/v3/source`) as extensions, with their type.
//! - **Script:** `ALTER SYSTEM SET` / `RESET`; boot options get the
//!   `dremio.conf` lines, a source's policies the REST request that changes
//!   them, sources themselves (connection, credentials) a warning.

use crate::{properties, text, DremioSession};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

/// The name prefix of the boot options.
const BOOT: &str = "boot.";
/// A source's policies whose value is a switch.
const SWITCHES: &[&str] = &[
    "delete_unavailable",
    "auto_promote",
    "reflection_never_refresh",
    "reflection_never_expire",
];

/// A kind of `sys.options` or `sys.boot` as the contract's.
fn kind(k: &str) -> Option<&'static str> {
    Some(match k {
        "BOOLEAN" => "bool",
        "LONG" => "integer",
        "DOUBLE" => "real",
        "STRING" => "string",
        _ => return None,
    })
}

/// A value that may hold a credential.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["password", "secret", "token", "credential"]
        .iter()
        .any(|w| n.contains(w))
}

/// This node's paths, ports and hosts.
fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let last = n.rsplit('.').next().unwrap_or(&n);
    let words = [
        "port",
        "host",
        "hostname",
        "path",
        "paths",
        "dir",
        "dirs",
        "directory",
        "directories",
        "file",
        "connect",
    ];
    last.split(['_', '-']).any(|w| words.contains(&w))
        || ["host", "port", "path", "file", "directory", "directories"]
            .iter()
            .any(|e| last.ends_with(e))
        || last == "cluster-id"
}

/// A boot option's value as HOCON renders it: strings without their
/// quotes, lists (`[ # origin \n "a", "b" ]`) as `a,b`.
fn boot_text(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return inner
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .flat_map(|l| l.split(','))
            .map(|i| i.trim().trim_matches('"'))
            .filter(|i| !i.is_empty())
            .collect::<Vec<_>>()
            .join(",");
    }
    raw.strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(raw)
        .to_string()
}

/// A `sys.options` / `sys.boot` row's value (in the column of its kind).
fn value(r: &Map<String, Value>) -> Option<String> {
    ["num_val", "bool_val", "float_val", "string_val"]
        .iter()
        .find_map(|c| r.get(*c).filter(|v| !v.is_null()))
        .map(|v| match v {
            Value::String(s) => boot_text(s),
            v => text(v),
        })
}

fn get(r: &Map<String, Value>, col: &str) -> Option<String> {
    r.get(col).filter(|v| !v.is_null()).map(text)
}

/// What can't be read becomes a note; a lost connection is an error.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    if !e.is_query() && !matches!(e, Error::AuthFailed(_)) {
        return Err(e);
    }
    out.notes.push(format!("{what}: {e}"));
    Ok(())
}

pub(crate) async fn read(s: &mut DremioSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let v = s
        .strings("SELECT version FROM sys.version")
        .await?
        .first()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or_default();
    // `26.0.5-202509091642240013-f5051a07`: the build's date and commit.
    out.version = v.split('-').next().unwrap_or(&v).to_string();
    out.notes.push(
        "Las claves de dremio.conf fuera de dremio.* (paths, services…) no se leen por SQL: \
         se comparan las opciones del sistema (sys.options) y las de arranque (sys.boot)."
            .into(),
    );

    match s.records("SELECT * FROM sys.options ORDER BY name").await {
        Ok(rows) => {
            let system: HashSet<String> = rows
                .iter()
                .filter(|r| get(r, "type").as_deref() == Some("SYSTEM"))
                .filter_map(|r| get(r, "name"))
                .collect();
            for r in rows {
                let Some(name) = get(&r, "name") else {
                    continue;
                };
                let of_system = get(&r, "type").as_deref() == Some("SYSTEM");
                // A job's own (QUERY, SESSION): DBine's, not the server's.
                if !of_system && system.contains(&name) {
                    continue;
                }
                let changed = get(&r, "status").as_deref() == Some("CHANGED");
                let mut setting = Setting {
                    category: name.split('.').next().map(str::to_string),
                    kind: get(&r, "kind").and_then(|k| kind(&k)).map(str::to_string),
                    source: Some(
                        match (changed, of_system) {
                            (true, true) => "ALTER SYSTEM",
                            (true, false) => "session",
                            _ => "default",
                        }
                        .into(),
                    ),
                    restart: Some(false),
                    host_specific: !of_system,
                    ..Setting::server(name.clone(), value(&r))
                };
                if secret(&name) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer las opciones (sys.options)",
        )?,
    }

    match s.records("SELECT * FROM sys.boot").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = get(&r, "name") else {
                    continue;
                };
                if !name.starts_with("dremio.") || name.starts_with("dremio.classpath.") {
                    continue;
                }
                let mut setting = Setting {
                    category: Some("Boot (dremio.conf)".into()),
                    kind: get(&r, "kind").and_then(|k| kind(&k)).map(str::to_string),
                    source: Some("boot".into()),
                    restart: Some(true),
                    host_specific: host_specific(&name),
                    ..Setting::server(format!("{BOOT}{name}"), value(&r))
                };
                if get(&r, "string_val").is_some_and(|v| v.trim_start().starts_with('[')) {
                    setting.kind = Some("list".into());
                }
                if secret(&name) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer las opciones de arranque (sys.boot)",
        )?,
    }

    if let Some(db) = database.filter(|d| !d.is_empty()) {
        read_database(s, db, &mut out).await?;
    }

    match s
        .conn
        .send(reqwest::Method::GET, "/api/v3/source", None)
        .await
    {
        Ok(v) => {
            for src in v
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(name) = src.get("name").map(text).filter(|n| !n.is_empty()) else {
                    continue;
                };
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: None,
                    kind: "source".into(),
                    status: src.get("type").map(text).filter(|t| !t.is_empty()),
                });
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los orígenes (/api/v3/source)",
        )?,
    }
    Ok(out)
}

/// The space's or source's type and, for a source, its policies.
async fn read_database(s: &mut DremioSession, db: &str, out: &mut ServerSettings) -> Result<()> {
    let entity = match s.entity(db).await {
        Ok(e) => e,
        Err(e) => return note(out, e, &format!("No se pudo leer «{db}»")),
    };
    let kind_of = entity.get("entityType").map(text).unwrap_or_default();
    let ty = match kind_of.as_str() {
        "source" => entity.get("type").map(text).unwrap_or_default(),
        other => other.to_ascii_uppercase(),
    };
    out.settings.push(Setting {
        category: Some("Database".into()),
        kind: Some("string".into()),
        read_only: true,
        ..Setting::database("type", Some(ty))
    });
    if kind_of != "source" {
        return Ok(());
    }
    let props = match s.properties(db).await {
        Ok(p) => p,
        Err(e) => {
            return note(
                out,
                e,
                &format!("No se pudieron leer las políticas de «{db}»"),
            )
        }
    };
    for (key, v) in props.values {
        let (kind, unit, value) = if key.ends_with("_hours") {
            if v.is_empty() {
                continue;
            }
            ("real", Some("h"), v)
        } else if SWITCHES.contains(&key.as_str()) {
            ("bool", None, if v == "true" { v } else { "false".into() })
        } else {
            ("enum", None, v)
        };
        out.settings.push(Setting {
            category: Some(
                if key.starts_with("reflection_") {
                    "Source (reflection refresh)"
                } else {
                    "Source (metadata)"
                }
                .into(),
            ),
            kind: Some(kind.into()),
            unit: unit.map(str::to_string),
            restart: Some(false),
            ..Setting::database(key, Some(value))
        });
    }
    Ok(())
}

/// A value for `ALTER SYSTEM SET`: booleans and numbers bare, text quoted.
fn value_sql(v: &str) -> String {
    let number = !v.is_empty()
        && v.parse::<f64>().is_ok()
        && v.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'));
    if number || matches!(v, "true" | "false") {
        v.to_string()
    } else {
        dbine_driver::settings::quote(v)
    }
}

/// A value for `dremio.conf` (HOCON).
fn hocon(v: &str) -> String {
    let plain = !v.is_empty()
        && (v.parse::<f64>().is_ok()
            || matches!(v, "true" | "false")
            || v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    if plain {
        v.to_string()
    } else {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// The statements that give the server and the source `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let (mut conf, mut conf_reset) = (Vec::new(), Vec::new());
    let mut policies = BTreeMap::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {}
            SCOPE_DATABASE => {
                if name == "type" {
                    out.warnings.push(
                        "El tipo de un origen o espacio no se cambia: se fija al crearlo.".into(),
                    );
                } else {
                    let v = c.value.clone().unwrap_or_default();
                    policies.insert(
                        name.to_string(),
                        if v == "false" { String::new() } else { v },
                    );
                }
                continue;
            }
            other => {
                out.warnings.push(format!(
                    "«{name}»: alcance «{other}» desconocido: quedó afuera."
                ));
                continue;
            }
        }
        if let Some(key) = name.strip_prefix(BOOT) {
            let valid = !key.is_empty()
                && key
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
            if !valid {
                out.warnings
                    .push(format!("«{name}» no es un nombre válido: quedó afuera."));
                continue;
            }
            match &c.value {
                Some(v) => conf.push(format!("{key}: {}", hocon(v))),
                None => conf_reset.push(key.to_string()),
            }
            continue;
        }
        let ident = quote_ident(Quote::Double, name);
        out.statements.push(match &c.value {
            Some(v) => format!("ALTER SYSTEM SET {ident} = {}", value_sql(v)),
            None => format!("ALTER SYSTEM RESET {ident}"),
        });
    }
    if !conf.is_empty() {
        out.warnings.push(format!(
            "Las opciones de arranque no se cambian por SQL: van en conf/dremio.conf de cada \
             nodo, y necesitan reiniciarlo:\n{}",
            conf.join("\n")
        ));
    }
    if !conf_reset.is_empty() {
        out.warnings.push(format!(
            "Para volver a su valor por defecto, quitalas de conf/dremio.conf y reiniciá: {}.",
            conf_reset.join(", ")
        ));
    }
    if !policies.is_empty() {
        match changes.database.as_deref().filter(|d| !d.is_empty()) {
            None => out
                .warnings
                .push("Las políticas del origen quedaron afuera: no se indicó cuál.".into()),
            Some(db) => match properties::script(db, &policies) {
                Ok(req) => out.warnings.push(format!(
                    "Las políticas del origen no se cambian por SQL: se cambian en sus \
                     Propiedades (o en la consola de Dremio), que mandan este pedido a su API \
                     REST:\n{req}"
                )),
                Err(e) => out
                    .warnings
                    .push(format!("Las políticas del origen quedaron afuera: {e}")),
            },
        }
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Origen «{}»: se crea o se cambia en la consola de Dremio o con su API REST \
             (/api/v3/catalog); su conexión y sus credenciales no se leen: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_REMOVE};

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
    fn alter_system_and_source_script() {
        let s = script(&SettingsChanges {
            database: Some("lake".into()),
            settings: vec![
                change(SCOPE_SERVER, "planner.width.max_per_node", Some("8")),
                change(SCOPE_SERVER, "store.plugin.max_metadata_leaf_columns", None),
                change(
                    SCOPE_SERVER,
                    "planner.enable_join_optimization",
                    Some("false"),
                ),
                change(SCOPE_SERVER, "exec.storage.file.format", Some("it's")),
                change(SCOPE_SERVER, "boot.dremio.exec.http.port", Some("9047")),
                change(SCOPE_SERVER, "boot.dremio.exec.trace.directory", None),
                change(SCOPE_DATABASE, "names_refresh_hours", Some("2")),
                change(SCOPE_DATABASE, "auto_promote", Some("false")),
                change(SCOPE_DATABASE, "type", Some("S3")),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "pg".into(),
                kind: "source".into(),
                version: None,
                action: EXTENSION_REMOVE.into(),
            }],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET \"planner.width.max_per_node\" = 8",
                "ALTER SYSTEM RESET \"store.plugin.max_metadata_leaf_columns\"",
                "ALTER SYSTEM SET \"planner.enable_join_optimization\" = false",
                "ALTER SYSTEM SET \"exec.storage.file.format\" = 'it''s'",
            ]
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("dremio.conf") && w.contains("dremio.exec.http.port: 9047")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("dremio.exec.trace.directory")));
        let rest = s
            .warnings
            .iter()
            .find(|w| w.contains("PUT /api/v3/catalog"))
            .unwrap();
        assert!(rest.contains("\"namesRefreshMs\": 7200000"), "{rest}");
        assert!(rest.contains("\"autoPromoteDatasets\": false"), "{rest}");
        assert!(s.warnings.iter().any(|w| w.contains("El tipo")));
        assert!(s.warnings.iter().any(|w| w.contains("Origen «pg»")));
    }

    #[test]
    fn boot_values_and_names() {
        assert_eq!(boot_text("\"/tmp/dremio\""), "/tmp/dremio");
        assert_eq!(
            boot_text("[\n  # dremio.conf: 19\n  \"/a\",\n  \"/b\"\n]"),
            "/a,/b"
        );
        assert!(host_specific("dremio.exec.rpc.user.server.port"));
        assert!(host_specific("dremio.exec.rpc.publishedhost"));
        assert!(host_specific("dremio.plugins.path"));
        assert!(!host_specific("dremio.client.supports-complex-types"));
        assert_eq!(kind("LONG"), Some("integer"));
        assert_eq!(kind("BOOLEAN"), Some("bool"));
        assert!(secret("dremio.services.ssl.keystore.password"));
    }
}
