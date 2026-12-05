//! OceanBase (MySQL mode), from the tenant of the connection:
//!
//! - **Parameters** (`SHOW PARAMETERS`: the cluster's and the tenant's,
//!   one row per server), as `observer.<name>`: value, type, section,
//!   description, scope, `EDIT_LEVEL` (`READONLY`, `STATIC_EFFECTIVE`
//!   needs a restart, `DYNAMIC_EFFECTIVE`) and, from 4.x, the default.
//! - **System variables:** `SHOW GLOBAL VARIABLES`, with the type, default
//!   and description of `oceanbase.DBA_OB_SYS_VARIABLES` where the version
//!   has it.
//! - The version from `ob_version()`; Community or Enterprise Edition from
//!   `VERSION()`.
//!
//! Script: `ALTER SYSTEM SET` for the parameters (the cluster's only from
//! the sys tenant), `SET GLOBAL` for the variables (both kept).

use super::{kind_of, names, plain_name, read_optional, read_or_note, value_sql};
use crate::session::{at, lit, named, MySqlSession};
use dbine_driver::settings::{ExtensionChange, ServerSettings, Setting, SettingChange};
use dbine_driver::{Result, SyncScript};
use std::collections::HashMap;

/// The edition `VERSION()` names (`5.7.25-OceanBase_CE-v4.4.2.0`).
fn edition(version: &str) -> Option<String> {
    if version.contains("OceanBase_CE") {
        Some("Community Edition".into())
    } else if version.contains("OceanBase") {
        Some("Enterprise Edition".into())
    } else {
        None
    }
}

pub(super) async fn read(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let version = s
        .rows("SELECT VERSION()")
        .await?
        .first()
        .and_then(|r| at(r, 0))
        .unwrap_or_default();
    out.edition = edition(&version);
    out.version = read_optional(s, "SELECT ob_version()")
        .await?
        .and_then(|r| r.first().and_then(|r| at(r, 0)))
        .unwrap_or_else(|| {
            version
                .rsplit_once("-v")
                .map_or(version.as_str(), |(_, v)| v)
                .to_string()
        });

    if let Some(rows) = read_or_note(
        s,
        "SHOW PARAMETERS",
        out,
        "los parámetros (SHOW PARAMETERS)",
    )
    .await?
    {
        let mut items = Vec::new();
        for r in rows {
            let Some(name) = named(&r, &["name"]) else {
                continue;
            };
            let server = named(&r, &["svr_type"]).unwrap_or_else(|| "observer".into());
            let level = named(&r, &["edit_level"])
                .unwrap_or_default()
                .to_ascii_uppercase();
            let scope = named(&r, &["scope"]);
            items.push(Setting {
                category: named(&r, &["section"]).map(|section| match &scope {
                    Some(scope) => format!("{section} ({scope})"),
                    None => section,
                }),
                kind: named(&r, &["data_type"]).and_then(|t| kind_of(&t)),
                default: named(&r, &["default_value"]),
                source: named(&r, &["source"]),
                description: named(&r, &["info"]).filter(|i| !i.is_empty()),
                restart: match level.as_str() {
                    "STATIC_EFFECTIVE" => Some(true),
                    "DYNAMIC_EFFECTIVE" => Some(false),
                    _ => None,
                },
                read_only: level == "READONLY",
                ..Setting::server(format!("{server}.{name}"), named(&r, &["value"]))
            });
        }
        super::merge_instances(items, out, "los servidores (OBServer)");
    }

    // Type, default and description, where the version has the view.
    let meta: HashMap<String, mysql_async::Row> =
        read_optional(s, "SELECT * FROM oceanbase.DBA_OB_SYS_VARIABLES")
            .await?
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| named(&r, &["NAME", "VARIABLE_NAME"]).map(|n| (n, r)))
            .collect();
    if let Some(rows) = read_or_note(
        s,
        "SHOW GLOBAL VARIABLES",
        out,
        "las variables del servidor",
    )
    .await?
    {
        for r in rows {
            let Some(name) = at(&r, 0) else { continue };
            let m = meta.get(&name);
            let flags = m
                .and_then(|m| named(m, &["FLAGS"]))
                .unwrap_or_default()
                .to_ascii_uppercase();
            let fixed = flags.contains("READONLY");
            out.settings.push(Setting {
                category: Some("Variables".into()),
                kind: m
                    .and_then(|m| named(m, &["DATA_TYPE"]))
                    .and_then(|t| kind_of(&t)),
                default: m.and_then(|m| named(m, &["DEFAULT_VALUE"])),
                description: m
                    .and_then(|m| named(m, &["INFO"]))
                    .filter(|i| !i.is_empty()),
                restart: (!fixed).then_some(false),
                read_only: fixed,
                ..Setting::server(name, at(&r, 1))
            });
        }
    }
    Ok(())
}

pub(super) fn script(
    settings: &[&SettingChange],
    extensions: &[ExtensionChange],
    out: &mut SyncScript,
) {
    let mut restart = Vec::new();
    let mut parameters = false;
    for c in settings {
        let (parameter, name) = match c.name.split_once('.') {
            Some(("observer", p)) => (true, p),
            _ => (false, c.name.as_str()),
        };
        if !plain_name(name) || name.contains('.') {
            out.warnings.push(format!(
                "«{}» no es un nombre de parámetro ni de variable: quedó afuera.",
                c.name
            ));
            continue;
        }
        if !parameter {
            out.statements.push(format!(
                "SET GLOBAL {name} = {}",
                c.value.as_deref().map_or("DEFAULT".into(), value_sql)
            ));
            continue;
        }
        let Some(value) = &c.value else {
            out.warnings.push(format!(
                "«{}»: indicá el valor por defecto que muestra SHOW PARAMETERS; ALTER SYSTEM no \
                 vuelve un parámetro a él: quedó afuera.",
                c.name
            ));
            continue;
        };
        out.statements.push(format!(
            "ALTER SYSTEM SET {name} = {}",
            if super::is_number(value) {
                value.clone()
            } else {
                lit(value)
            }
        ));
        parameters = true;
        if c.restart == Some(true) {
            restart.push(c.name.clone());
        }
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Necesitan reiniciar los OBServer para tomar efecto: {}.",
            names(&restart)
        ));
    }
    if parameters {
        out.warnings.push(
            "Los parámetros de alcance CLUSTER solo se cambian desde el tenant sys; los de un \
             tenant, desde él (o desde sys, con TENANT = 'nombre')."
                .into(),
        );
    }
    for e in extensions {
        out.warnings.push(format!(
            "«{}»: OceanBase no instala extensiones con SQL: quedó afuera.",
            e.name
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::change;
    use super::*;

    #[test]
    fn editions() {
        assert_eq!(
            edition("5.7.25-OceanBase_CE-v4.4.2.0").as_deref(),
            Some("Community Edition")
        );
        assert_eq!(
            edition("5.7.25-OceanBase-v4.2.1.0").as_deref(),
            Some("Enterprise Edition")
        );
    }

    #[test]
    fn parameters_and_variables_script() {
        let settings = [
            change("observer.memory_limit", Some("8G"), Some(false)),
            change("observer.syslog_level", Some("WDIAG"), Some(false)),
            change("observer.cpu_count", Some("8"), Some(true)),
            change("observer.enable_sql_audit", None, Some(false)),
            change("ob_query_timeout", Some("20000000"), Some(false)),
            change("ob_trx_timeout", None, Some(false)),
        ];
        let refs: Vec<&SettingChange> = settings.iter().collect();
        let mut s = SyncScript::default();
        script(&refs, &[], &mut s);
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET memory_limit = '8G'",
                "ALTER SYSTEM SET syslog_level = 'WDIAG'",
                "ALTER SYSTEM SET cpu_count = 8",
                "SET GLOBAL ob_query_timeout = 20000000",
                "SET GLOBAL ob_trx_timeout = DEFAULT",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("reiniciar los OBServer para tomar efecto: observer.cpu_count."));
        assert!(w.contains("«observer.enable_sql_audit»: indicá el valor por defecto"));
        assert!(w.contains("tenant sys"));
    }
}
