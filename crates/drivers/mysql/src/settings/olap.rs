//! StarRocks, Doris and VeloDB (managed Doris):
//!
//! - **FE configuration** (`ADMIN SHOW FRONTEND CONFIG`: value, type,
//!   whether it changes at runtime, description), as `fe.<key>`: the
//!   configuration of the FE of the connection.
//! - **BE configuration**, as `be.<name>`: StarRocks'
//!   `information_schema.be_configs` (with its default), Doris' `SHOW
//!   BACKEND CONFIG`; one value per name, with a note when the BEs differ.
//! - **Variables:** `SHOW GLOBAL VARIABLES` (Doris adds the default);
//!   StarRocks' defaults from `SHOW VERBOSE VARIABLES`.
//! - **Plugins:** `SHOW PLUGINS`.
//!
//! Script: `SET GLOBAL` for the variables (both keep it), `ADMIN SET
//! FRONTEND CONFIG` (StarRocks: the FE of the connection; Doris: `ADMIN SET
//! ALL FRONTENDS CONFIG`) and StarRocks' `UPDATE information_schema.be_configs`
//! for what changes at runtime, neither kept after a restart; Doris' BE
//! configuration only over its HTTP API. What changes only with a restart
//! goes to fe.conf / be.conf.

use super::{kind_of, names, plain_name, read_optional, read_or_note, value_sql, yes};
use crate::session::{at, lit, named, MySqlSession};
use crate::Variant;
use dbine_driver::settings::{
    Extension, ExtensionChange, ServerSettings, Setting, SettingChange, EXTENSION_INSTALL,
    EXTENSION_REMOVE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Result, SyncScript};
use mysql_async::Row;
use std::collections::HashMap;

/// `4.1.4-4a9848e` (StarRocks) or `doris version doris-4.1.3-rc02-7126cf6`
/// (Doris) as the version.
fn version_of(comment: &str) -> String {
    let c = comment.trim();
    c.rsplit_once("doris-")
        .map_or(c, |(_, v)| v)
        .trim()
        .to_string()
}

/// A configuration row: `fe.` / `be.` and its key, value, type and
/// whether it changes at runtime.
fn config(prefix: &str, r: &Row, key: &[&str], value: &[&str]) -> Option<Setting> {
    let name = named(r, key)?;
    let mutable = named(r, &["IsMutable", "MUTABLE", "IS_MUTABLE"]).map(|m| yes(Some(&m)));
    Some(Setting {
        category: Some(prefix.to_ascii_uppercase()),
        kind: named(r, &["Type", "TYPE", "CONFIG_TYPE"]).and_then(|t| kind_of(&t)),
        default: named(r, &["DEFAULT"]),
        description: named(r, &["Comment"]).filter(|c| !c.is_empty()),
        source: Some(format!("{prefix}.conf")),
        restart: mutable.map(|m| !m),
        ..Setting::server(format!("{prefix}.{name}"), named(r, value))
    })
}

pub(super) async fn read(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let doris = s.variant == Variant::Doris;
    let comment = s
        .rows("SELECT @@version_comment")
        .await?
        .first()
        .and_then(|r| at(r, 0))
        .unwrap_or_default();
    out.version = version_of(&comment);
    if s.product == Variant::VeloDb {
        out.edition = Some("VeloDB".into());
    }

    if let Some(rows) = read_or_note(
        s,
        "ADMIN SHOW FRONTEND CONFIG",
        out,
        "la configuración del FE (ADMIN SHOW FRONTEND CONFIG, requiere privilegios de administración)",
    )
    .await?
    {
        for r in rows {
            if let Some(setting) = config("fe", &r, &["Key"], &["Value"]) {
                out.settings.push(setting);
            }
        }
    }

    let be = if doris {
        "SHOW BACKEND CONFIG"
    } else {
        "SELECT BE_ID, NAME, VALUE, TYPE, `DEFAULT`, MUTABLE FROM information_schema.be_configs"
    };
    if let Some(rows) = read_or_note(s, be, out, "la configuración de los BE").await? {
        let items = rows
            .iter()
            .filter_map(|r| config("be", r, &["Key", "NAME"], &["Value", "VALUE"]))
            .collect();
        super::merge_instances(items, out, "los BE");
    }

    // StarRocks' defaults come with the session's variables.
    let defaults: HashMap<String, Option<String>> = if doris {
        HashMap::new()
    } else {
        read_optional(s, "SHOW VERBOSE VARIABLES")
            .await?
            .unwrap_or_default()
            .iter()
            .filter_map(|r| at(r, 0).map(|n| (n, named(r, &["Default_value"]))))
            .collect()
    };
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
            let default =
                named(&r, &["Default_Value"]).or_else(|| defaults.get(&name).cloned().flatten());
            out.settings.push(Setting {
                category: Some("Variables".into()),
                default,
                restart: Some(false),
                ..Setting::server(name, at(&r, 1))
            });
        }
    }

    if let Some(rows) = read_or_note(s, "SHOW PLUGINS", out, "los plugins").await? {
        for r in rows {
            if let Some(name) = named(&r, &["Name"]) {
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: named(&r, &["Version"]),
                    kind: "plugin".into(),
                    status: named(&r, &["Status"]),
                });
            }
        }
    }
    Ok(())
}

pub(super) fn script(
    product: Variant,
    settings: &[&SettingChange],
    extensions: &[ExtensionChange],
    out: &mut SyncScript,
) {
    let doris = product.base() == Variant::Doris;
    let mut restart = Vec::new();
    let mut runtime_fe = false;
    let mut runtime_be = false;
    let mut doris_be = Vec::new();
    for c in settings {
        let name = c.name.as_str();
        let config = ["fe", "be"].into_iter().find_map(|p| {
            name.strip_prefix(p)
                .and_then(|k| k.strip_prefix('.'))
                .map(|k| (p, k))
        });
        if let Some((part, key)) = config {
            if c.restart == Some(true) {
                restart.push(c.name.clone());
                continue;
            }
            let Some(value) = &c.value else {
                out.warnings.push(format!(
                    "«{name}»: no hay un comando que lo vuelva a su valor por defecto; indicá el \
                     valor: quedó afuera."
                ));
                continue;
            };
            match (part, doris) {
                ("fe", false) => {
                    out.statements.push(format!(
                        "ADMIN SET FRONTEND CONFIG ({} = {})",
                        lit(key),
                        lit(value)
                    ));
                    runtime_fe = true;
                }
                ("fe", true) => {
                    out.statements.push(format!(
                        "ADMIN SET ALL FRONTENDS CONFIG ({} = {})",
                        lit(key),
                        lit(value)
                    ));
                    runtime_fe = true;
                }
                ("be", false) => {
                    out.statements.push(format!(
                        "UPDATE information_schema.be_configs SET VALUE = {} WHERE NAME = {}",
                        lit(value),
                        lit(key)
                    ));
                    runtime_be = true;
                }
                _ => doris_be.push(format!("{key}={value}")),
            }
            continue;
        }
        if !plain_name(name) {
            out.warnings.push(format!(
                "«{name}» no es un nombre de variable: quedó afuera."
            ));
            continue;
        }
        out.statements.push(format!(
            "SET GLOBAL {name} = {}",
            c.value.as_deref().map_or("DEFAULT".into(), value_sql)
        ));
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Solo se cambian en fe.conf / be.conf de cada nodo y con un reinicio: {}. Quedaron \
             afuera.",
            names(&restart)
        ));
    }
    if runtime_fe {
        out.warnings.push(if doris {
            "ADMIN SET ALL FRONTENDS CONFIG no se guarda: al reiniciarse, cada FE vuelve a su \
             fe.conf; copiá allí los valores."
                .into()
        } else {
            "ADMIN SET FRONTEND CONFIG cambia solo el FE de esta conexión y no se guarda: corré \
             el script en cada FE y copiá los valores a fe.conf."
                .to_string()
        });
    }
    if runtime_be {
        out.warnings.push(
            "UPDATE information_schema.be_configs cambia todos los BE, pero no se guarda: copiá \
             los valores a be.conf de cada BE."
                .into(),
        );
    }
    if !doris_be.is_empty() {
        out.warnings.push(format!(
            "Doris cambia la configuración de un BE solo por su API HTTP, en cada BE: curl -X \
             POST 'http://<be>:<webserver_port>/api/update_config?{}&persist=true'. Quedaron \
             afuera.",
            doris_be.join("&")
        ));
    }
    for e in extensions {
        let name = e.name.as_str();
        match e.action.as_str() {
            EXTENSION_REMOVE => {
                out.statements.push(format!(
                    "UNINSTALL PLUGIN {}",
                    quote_ident(Quote::Backtick, name)
                ));
                out.warnings.push(format!(
                    "UNINSTALL PLUGIN {name}: los plugins integrados (__builtin_…) no se \
                     desinstalan."
                ));
            }
            EXTENSION_INSTALL => out.warnings.push(format!(
                "Plugin «{name}»: se instala con INSTALL PLUGIN FROM '<origen>', y el servidor de \
                 origen no informa de dónde vino: quedó afuera."
            )),
            _ => out.warnings.push(format!(
                "Plugin «{name}»: su versión viene con su paquete; instalá esa versión: quedó \
                 afuera."
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::change;
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(version_of("4.1.4-4a9848e"), "4.1.4-4a9848e");
        assert_eq!(
            version_of("doris version doris-4.1.3-rc02-7126cf65d96"),
            "4.1.3-rc02-7126cf65d96"
        );
    }

    fn run(product: Variant) -> SyncScript {
        let settings = [
            change("fe.qe_max_connection", Some("2048"), Some(true)),
            change(
                "fe.max_routine_load_task_num_per_be",
                Some("16"),
                Some(false),
            ),
            change("be.compaction_max_memory_limit", Some("-1"), Some(false)),
            change("be.storage_root_path", None, Some(false)),
            change("query_timeout", Some("600"), Some(false)),
            change("sql_mode", None, Some(false)),
        ];
        let refs: Vec<&SettingChange> = settings.iter().collect();
        let mut s = SyncScript::default();
        script(product, &refs, &[], &mut s);
        s
    }

    #[test]
    fn starrocks_script() {
        let s = run(Variant::StarRocks);
        assert_eq!(
            s.statements,
            vec![
                "ADMIN SET FRONTEND CONFIG ('max_routine_load_task_num_per_be' = '16')",
                "UPDATE information_schema.be_configs SET VALUE = '-1' WHERE NAME = 'compaction_max_memory_limit'",
                "SET GLOBAL query_timeout = 600",
                "SET GLOBAL sql_mode = DEFAULT",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("fe.conf / be.conf") && w.contains("fe.qe_max_connection"));
        assert!(w.contains("«be.storage_root_path»: no hay un comando"));
        assert!(w.contains("solo el FE de esta conexión"));
        assert!(w.contains("be.conf de cada BE"));
    }

    #[test]
    fn doris_script() {
        let s = run(Variant::VeloDb);
        assert_eq!(
            s.statements,
            vec![
                "ADMIN SET ALL FRONTENDS CONFIG ('max_routine_load_task_num_per_be' = '16')",
                "SET GLOBAL query_timeout = 600",
                "SET GLOBAL sql_mode = DEFAULT",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("update_config?compaction_max_memory_limit=-1&persist=true"));
    }
}
