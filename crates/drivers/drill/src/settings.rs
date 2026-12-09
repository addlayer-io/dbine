//! "Comparar configuración" (docs/config-compare.md) on Apache Drill.
//!
//! - **System options** (`sys.options`): every option with its kind, the
//!   scope it was set at (`ALTER SYSTEM`, or the session's own), and its
//!   description. Its default is the boot option
//!   `drill.exec.options.<name>`. Options only a session or a query can
//!   set (`accessibleScopes` without `SYSTEM`) can't be changed server-wide:
//!   read-only. The ones this session set (DBine's verbose errors, the
//!   user's `ALTER SESSION`) are marked host-specific.
//! - **Boot options** (`sys.boot`): Drill's configuration
//!   (`drill-override.conf`) as `boot.<name>`, the `drill.*` keys only (the
//!   rest are Java's system properties). They need a restart.
//! - **Storage plugins** (`/storage.json`) as extensions, with their type
//!   (and "disabled" when they are).
//! - **Version:** the drillbit's (`sys.drillbits`), with a note when the
//!   cluster's drillbits run different ones.
//! - **Script:** `ALTER SYSTEM SET` / `RESET`; boot options get the
//!   `drill-override.conf` lines in a warning; storage plugins are
//!   configured in the web console or its REST API (their configuration
//!   holds credentials): a warning.

use crate::{lit, quote, text, DrillSession};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// The name prefix of the boot options.
const BOOT: &str = "boot.";
/// The boot options that hold the system options' defaults.
const DEFAULTS: &str = "drill.exec.options.";

/// A kind of `sys.options` or `sys.boot` as the contract's.
fn kind(k: &str) -> Option<&'static str> {
    Some(match k {
        "BIT" | "BOOLEAN" => "bool",
        "BIGINT" | "LONG" | "INT" | "INTEGER" => "integer",
        "FLOAT" | "DOUBLE" => "real",
        "VARCHAR" | "STRING" => "string",
        _ => return None,
    })
}

/// A value that may hold a credential.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["password", "secret", "token", "credential"]
        .iter()
        .any(|w| n.contains(w))
        && !n.ends_with(".type")
}

/// This drillbit's paths, ports, hosts and ids.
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

/// A `sys.boot` row's value (it's in the column of its kind).
fn boot_value(r: &Map<String, Value>) -> Option<String> {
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

pub(crate) async fn read(s: &mut DrillSession) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    match s.records("SELECT * FROM sys.drillbits").await {
        Ok(rows) => {
            let current = rows
                .iter()
                .find(|r| r.get("current").and_then(Value::as_bool) == Some(true))
                .or(rows.first());
            out.version = current.and_then(|r| get(r, "version")).unwrap_or_default();
            let mut versions: Vec<String> = rows.iter().filter_map(|r| get(r, "version")).collect();
            versions.sort();
            versions.dedup();
            if versions.len() > 1 {
                out.notes.push(format!(
                    "Los drillbits del clúster corren versiones distintas: {}.",
                    versions.join(", ")
                ));
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los drillbits (sys.drillbits)",
        )?,
    }
    if out.version.is_empty() {
        out.version = s
            .strings("SELECT version FROM sys.version")
            .await?
            .first()
            .and_then(|r| r.first())
            .cloned()
            .unwrap_or_default();
    }

    let mut boot: Vec<Map<String, Value>> = Vec::new();
    match s.records("SELECT * FROM sys.boot").await {
        Ok(rows) => boot = rows,
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer las opciones de arranque (sys.boot)",
        )?,
    }
    let defaults: HashMap<String, Option<String>> = boot
        .iter()
        .filter_map(|r| {
            let name = get(r, "name")?;
            Some((name.strip_prefix(DEFAULTS)?.to_string(), boot_value(r)))
        })
        .collect();

    match s.records("SELECT * FROM sys.options ORDER BY name").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = get(&r, "name") else {
                    continue;
                };
                let scope = get(&r, "optionScope").unwrap_or_default();
                let changed = get(&r, "status").as_deref() == Some("CHANGED");
                let by_session = changed && matches!(scope.as_str(), "SESSION" | "QUERY");
                let system = get(&r, "accessibleScopes")
                    .is_some_and(|a| matches!(a.as_str(), "ALL" | "SYSTEM" | "SYSTEM_AND_SESSION"));
                let mut setting = Setting {
                    category: name.split('.').next().map(str::to_string),
                    kind: get(&r, "kind").and_then(|k| kind(&k)).map(str::to_string),
                    default: defaults.get(&name).cloned().flatten(),
                    source: Some(
                        match (changed, scope.as_str()) {
                            (true, "SYSTEM") => "ALTER SYSTEM",
                            (true, _) => "session",
                            _ => "default",
                        }
                        .into(),
                    ),
                    description: get(&r, "description").filter(|d| !d.is_empty()),
                    restart: Some(false),
                    read_only: !system,
                    host_specific: by_session,
                    ..Setting::server(name.clone(), get(&r, "val"))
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

    for r in &boot {
        let Some(name) = get(r, "name") else { continue };
        if !name.starts_with("drill.") || name.starts_with(DEFAULTS) {
            continue;
        }
        let mut setting = Setting {
            category: Some("Boot (drill-override.conf)".into()),
            kind: get(r, "kind").and_then(|k| kind(&k)).map(str::to_string),
            source: Some("boot".into()),
            restart: Some(true),
            host_specific: host_specific(&name),
            ..Setting::server(format!("{BOOT}{name}"), boot_value(r))
        };
        if setting.value.as_deref().is_some_and(|v| v.contains(',')) {
            setting.kind = Some("list".into());
        }
        if secret(&name) {
            setting.seal();
        }
        out.settings.push(setting);
    }

    match s.conn.get("/storage.json").await {
        Ok(Value::Array(plugins)) => {
            for p in plugins {
                let Some(name) = p.get("name").map(text).filter(|n| !n.is_empty()) else {
                    continue;
                };
                let ty = p.pointer("/config/type").map(text).unwrap_or_default();
                let enabled = p.pointer("/config/enabled").and_then(Value::as_bool) == Some(true);
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: None,
                    kind: "storage plugin".into(),
                    status: Some(if enabled {
                        ty
                    } else {
                        format!("{ty} (disabled)")
                    }),
                });
            }
        }
        Ok(_) => {}
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los storage plugins (/storage.json)",
        )?,
    }
    Ok(out)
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
        lit(v)
    }
}

/// A value for `drill-override.conf` (HOCON).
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

/// The statements that give the server `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let (mut conf, mut conf_reset) = (Vec::new(), Vec::new());
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            out.warnings.push(if c.scope == SCOPE_DATABASE {
                format!("«{name}»: Drill no tiene configuración por base: quedó afuera.")
            } else {
                format!("«{name}»: alcance «{}» desconocido: quedó afuera.", c.scope)
            });
            continue;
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
        out.statements.push(match &c.value {
            Some(v) => format!("ALTER SYSTEM SET {} = {}", quote(name), value_sql(v)),
            None => format!("ALTER SYSTEM RESET {}", quote(name)),
        });
    }
    if !conf.is_empty() {
        out.warnings.push(format!(
            "Las opciones de arranque no se cambian por SQL: van en conf/drill-override.conf de \
             cada drillbit, y necesitan reiniciarlo:\n{}",
            conf.join("\n")
        ));
    }
    if !conf_reset.is_empty() {
        out.warnings.push(format!(
            "Para volver a su valor por defecto, quitalas de conf/drill-override.conf y \
             reiniciá: {}.",
            conf_reset.join(", ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Storage plugin «{}»: se configura en la consola web de Drill (Storage) o con su API \
             REST (/storage/{}.json); su configuración tiene credenciales que no se leen: quedó \
             afuera.",
            e.name, e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};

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
    fn alter_system_script() {
        let s = script(&SettingsChanges {
            database: Some("dfs.tmp".into()),
            settings: vec![
                change(SCOPE_SERVER, "planner.width.max_per_node", Some("8")),
                change(SCOPE_SERVER, "store.format", Some("it's")),
                change(SCOPE_SERVER, "exec.enable_union_type", Some("true")),
                change(
                    SCOPE_SERVER,
                    "planner.memory.max_query_memory_per_node",
                    None,
                ),
                change(
                    SCOPE_SERVER,
                    "boot.drill.exec.http.ssl_enabled",
                    Some("true"),
                ),
                change(
                    SCOPE_SERVER,
                    "boot.drill.exec.cluster-id",
                    Some("prod drillbits"),
                ),
                change(SCOPE_SERVER, "boot.drill.exec.zk.root", None),
                change(SCOPE_SERVER, "boot.a b", Some("1")),
                change(SCOPE_DATABASE, "x", Some("1")),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "mongo".into(),
                kind: "storage plugin".into(),
                version: None,
                action: EXTENSION_INSTALL.into(),
            }],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET `planner.width.max_per_node` = 8",
                "ALTER SYSTEM SET `store.format` = 'it''s'",
                "ALTER SYSTEM SET `exec.enable_union_type` = true",
                "ALTER SYSTEM RESET `planner.memory.max_query_memory_per_node`",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains(
            "drill.exec.http.ssl_enabled: true\ndrill.exec.cluster-id: \"prod drillbits\""
        )));
        assert!(s.warnings.iter().any(|w| w.contains("drill.exec.zk.root")));
        assert!(s.warnings.iter().any(|w| w.contains("«boot.a b»")));
        assert!(s.warnings.iter().any(|w| w.contains("por base")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("Storage plugin «mongo»")));
    }

    #[test]
    fn boot_values_and_names() {
        assert_eq!(boot_text("\"/tmp/drill\""), "/tmp/drill");
        assert_eq!(
            boot_text("[\n    # jar:file:/x.jar!/drill-module.conf: 317\n    \"/tmp/a\",\n    \"/tmp/b\"\n]"),
            "/tmp/a,/tmp/b"
        );
        assert_eq!(boot_text("8047"), "8047");
        assert!(host_specific("drill.exec.http.port"));
        assert!(host_specific("drill.exec.zk.connect"));
        assert!(host_specific("drill.exec.spill.directories"));
        assert!(!host_specific("drill.exec.http.ssl_enabled"));
        assert!(!host_specific("drill.client.supports-complex-types"));
        assert!(!host_specific("drill.exec.zk.timeout"));
        assert!(secret("drill.exec.ssl.keyStorePassword"));
        assert!(secret("drill.exec.net_proxy.http.password"));
        assert!(!secret("planner.width.max_per_node"));
        assert_eq!(kind("BIT"), Some("bool"));
        assert_eq!(kind("LONG"), Some("integer"));
        assert_eq!(kind("FLOAT"), Some("real"));
    }
}
