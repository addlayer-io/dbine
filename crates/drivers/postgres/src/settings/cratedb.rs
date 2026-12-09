//! CrateDB's configuration: the cluster settings in effect
//! (`sys.cluster.settings`, one object), flattened to the dotted names `SET
//! GLOBAL` takes (`cluster.routing.allocation.enable`, `stats.jobs_log_size`;
//! the loggers as `logger.<name>`). Values carry their own unit (`50ms`,
//! `40mb`, `85%`). CrateDB reports neither defaults nor where a value comes
//! from, has no per-schema configuration and no extensions.
//!
//! Script: `SET GLOBAL PERSISTENT` / `RESET GLOBAL`. The settings that can't
//! change at runtime (the gateway's, the usage data collector's,
//! `fdw.allow_local`, `statement_max_length`) go in `crate.yml` and need a
//! restart: left out with a warning.

use super::at;
use crate::jobs::ident;
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::settings::{ServerSettings, Setting, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::Value as Json;

const V: Variant = Variant::CrateDb;

/// Settings only `crate.yml` sets (CrateDB refuses them at runtime).
fn static_setting(name: &str) -> bool {
    name.starts_with("gateway.")
        || name.starts_with("udc.")
        || matches!(name, "fdw.allow_local" | "statement_max_length")
}

/// Allocation filters that name this cluster's nodes.
fn host_specific(name: &str) -> bool {
    name.starts_with("cluster.routing.allocation.include.")
        || name.starts_with("cluster.routing.allocation.exclude.")
        || name.starts_with("cluster.routing.allocation.require.")
}

/// The settings object as `(name, value, kind)`, depth first.
fn flatten(prefix: &str, v: &Json, out: &mut Vec<(String, Option<String>, Option<&'static str>)>) {
    let name = |k: &str| {
        if prefix.is_empty() {
            k.to_string()
        } else {
            format!("{prefix}.{k}")
        }
    };
    match v {
        Json::Object(map) => {
            for (k, v) in map {
                // `awareness.force` keys by attribute; an empty key is no
                // setting.
                if !k.is_empty() {
                    flatten(&name(k), v, out);
                }
            }
        }
        // The loggers: `[{"name": "action", "level": "DEBUG"}]`.
        Json::Array(items) if prefix == "logger" => {
            for i in items {
                if let (Some(n), Some(l)) = (
                    i.get("name").and_then(Json::as_str),
                    i.get("level").and_then(Json::as_str),
                ) {
                    out.push((name(n), Some(l.to_string()), Some("enum")));
                }
            }
        }
        Json::Array(items) => {
            let list: Vec<String> = items
                .iter()
                .map(|i| match i {
                    Json::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            out.push((prefix.to_string(), Some(list.join(",")), Some("list")));
        }
        Json::Bool(b) => out.push((prefix.to_string(), Some(b.to_string()), Some("bool"))),
        Json::Number(n) => out.push((
            prefix.to_string(),
            Some(n.to_string()),
            Some(if n.is_f64() { "real" } else { "integer" }),
        )),
        Json::String(s) => out.push((prefix.to_string(), Some(s.clone()), Some("string"))),
        Json::Null => out.push((prefix.to_string(), None, None)),
    }
}

pub(super) async fn read(s: &PgSession) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let full = super::first(s, "SELECT version() AS v", "v")
        .await?
        .unwrap_or_default();
    out.version = super::version_after(&full, "CrateDB").unwrap_or(full);
    match s.text("SELECT settings FROM sys.cluster").await {
        Ok(rows) => {
            let text = rows.first().and_then(|r| at(r, 0)).unwrap_or_default();
            match serde_json::from_str::<Json>(&text) {
                Ok(json) => {
                    let mut flat = Vec::new();
                    flatten("", &json, &mut flat);
                    flat.sort_by(|a, b| a.0.cmp(&b.0));
                    for (name, value, kind) in flat {
                        out.settings.push(Setting {
                            category: name.split('.').next().map(str::to_string),
                            kind: kind.map(str::to_string),
                            restart: Some(static_setting(&name)),
                            host_specific: host_specific(&name),
                            ..Setting::server(name, value)
                        });
                    }
                }
                Err(e) => out.notes.push(format!(
                    "No se pudieron leer los ajustes del clúster (sys.cluster.settings): {e}"
                )),
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudieron leer los ajustes del clúster (sys.cluster.settings): {e}"
        )),
        Err(e) => return Err(e),
    }
    Ok(out)
}

pub(super) fn script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    let mut file = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            out.warnings.push(format!(
                "«{name}»: CrateDB no tiene configuración por esquema: quedó afuera."
            ));
            continue;
        }
        if static_setting(name) {
            file.push(name.to_string());
            continue;
        }
        out.statements.push(match &c.value {
            Some(value) => format!(
                "SET GLOBAL PERSISTENT {} = {}",
                ident(name),
                super::literal(V, value)
            ),
            None => format!("RESET GLOBAL {}", ident(name)),
        });
    }
    if !file.is_empty() {
        out.warnings.push(format!(
            "No se cambian en caliente: van en crate.yml de cada nodo y necesitan reiniciarlo: {}.",
            file.join(", ")
        ));
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "SET GLOBAL PERSISTENT vale al momento en todo el clúster y sobrevive a un reinicio; \
             le gana a crate.yml."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "CrateDB no tiene extensiones: «{}» quedó afuera.",
            e.name
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{SettingChange, SCOPE_DATABASE};

    #[test]
    fn flattens_the_settings_object() {
        let json: Json = serde_json::from_str(
            r#"{"stats":{"enabled":true,"jobs_log_size":10000,"service":{"interval":"24h"}},
                "cluster":{"routing":{"allocation":{"balance":{"index":0.55},
                  "awareness":{"force":{"":{}},"attributes":["zone","rack"]},
                  "include":{"_ip":""}}}},
                "logger":[{"name":"action","level":"DEBUG"}],"udc":{"url":null}}"#,
        )
        .unwrap();
        let mut flat = Vec::new();
        flatten("", &json, &mut flat);
        flat.sort_by(|a, b| a.0.cmp(&b.0));
        let get = |n: &str| flat.iter().find(|x| x.0 == n).cloned().unwrap();
        assert_eq!(get("stats.enabled").1.as_deref(), Some("true"));
        assert_eq!(get("stats.enabled").2, Some("bool"));
        assert_eq!(get("stats.jobs_log_size").2, Some("integer"));
        assert_eq!(get("stats.service.interval").1.as_deref(), Some("24h"));
        assert_eq!(
            get("cluster.routing.allocation.balance.index").2,
            Some("real")
        );
        assert_eq!(
            get("cluster.routing.allocation.awareness.attributes")
                .1
                .as_deref(),
            Some("zone,rack")
        );
        assert_eq!(get("logger.action").1.as_deref(), Some("DEBUG"));
        assert_eq!(get("udc.url").1, None);
        assert!(!flat.iter().any(|x| x.0.contains("force")));
        assert!(host_specific("cluster.routing.allocation.include._ip"));
    }

    #[test]
    fn set_global_script() {
        let c = |scope: &str, name: &str, value: Option<&str>| SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        };
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                c(SCOPE_SERVER, "stats.jobs_log_size", Some("20000")),
                c(SCOPE_SERVER, "cluster.routing.allocation.enable", None),
                c(SCOPE_SERVER, "gateway.expected_data_nodes", Some("3")),
                c(SCOPE_SERVER, "udc.enabled", Some("false")),
                c(SCOPE_DATABASE, "x", Some("1")),
            ],
            extensions: vec![],
        });
        assert_eq!(
            s.statements,
            vec![
                "SET GLOBAL PERSISTENT \"stats.jobs_log_size\" = '20000'",
                "RESET GLOBAL \"cluster.routing.allocation.enable\"",
            ]
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("gateway.expected_data_nodes, udc.enabled")));
        assert_eq!(
            super::super::version_after("CrateDB 6.4.5 (built 1b58099/NA, Linux …)", "CrateDB")
                .as_deref(),
            Some("6.4.5")
        );
    }
}
