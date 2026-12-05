//! The engines that expose less of their configuration over SQL:
//!
//! - **SingleStore:** `SHOW GLOBAL VARIABLES` of the node of the
//!   connection, and `@@memsql_version`. Script: `SET GLOBAL`.
//! - **Databend:** `system.settings` (value, default, level, type and
//!   description) and the server's configuration file, `system.configs`,
//!   as `<group>.<name>`. Script: `SET GLOBAL` / `UNSET GLOBAL`; the
//!   configuration file only by hand.
//! - **Manticore Search:** `SHOW VARIABLES` (the ones set by the client's
//!   connection marked host-specific), the configuration file as `SHOW
//!   SETTINGS` reports it (`searchd.<setting>`, `common.<setting>`), the
//!   libraries `VERSION()` names, the UDF plugins (`SHOW PLUGINS`) and the
//!   Buddy plugins (`SHOW BUDDY PLUGINS`). Script: `SET GLOBAL`, `CREATE` /
//!   `DELETE BUDDY PLUGIN`; the configuration file only by hand.
//! - **GreptimeDB:** its configuration is served only over HTTP (`GET
//!   /config` of each node), not over SQL: the version, the storage engines
//!   and the database's TTL.

use super::{kind_of, names, plain_name, read_optional, read_or_note, value_sql};
use crate::session::{at, named, MySqlSession};
use crate::Variant;
use dbine_driver::settings::{
    Extension, ExtensionChange, ServerSettings, Setting, SettingChange, EXTENSION_INSTALL,
    EXTENSION_REMOVE, SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};
use std::collections::BTreeMap;

pub(super) async fn singlestore(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let row = s
        .rows("SELECT VERSION(), @@memsql_version")
        .await
        .ok()
        .and_then(|r| r.into_iter().next());
    out.version = row
        .as_ref()
        .and_then(|r| at(r, 1).or_else(|| at(r, 0)))
        .unwrap_or_default();
    if let Some(rows) = read_or_note(
        s,
        "SHOW GLOBAL VARIABLES",
        out,
        "las variables del servidor",
    )
    .await?
    {
        for r in rows {
            if let Some(name) = at(&r, 0) {
                out.settings.push(Setting::server(name, at(&r, 1)));
            }
        }
    }
    Ok(())
}

pub(super) async fn databend(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    out.version = s
        .rows("SELECT version()")
        .await?
        .first()
        .and_then(|r| at(r, 0))
        .unwrap_or_default();
    // `default` and `group` are reserved words: by name from `*`.
    let sql = "SELECT * FROM system.settings ORDER BY name";
    if let Some(rows) = read_or_note(s, sql, out, "los ajustes (system.settings)").await? {
        for r in rows {
            let Some(name) = named(&r, &["name"]) else {
                continue;
            };
            let level = named(&r, &["level"]);
            out.settings.push(Setting {
                category: Some("Settings".into()),
                default: named(&r, &["default"]),
                description: named(&r, &["description"]).filter(|d| !d.is_empty()),
                kind: named(&r, &["type"]).and_then(|t| kind_of(&t)),
                restart: Some(false),
                // SESSION: this connection set it, not the server.
                host_specific: level.as_deref() == Some("SESSION"),
                source: level,
                ..Setting::server(name, named(&r, &["value"]))
            });
        }
    }
    let sql = "SELECT * FROM system.configs";
    if let Some(rows) = read_or_note(
        s,
        sql,
        out,
        "la configuración del servidor (system.configs)",
    )
    .await?
    {
        let mut configs = BTreeMap::new();
        for r in rows {
            let (Some(group), Some(name)) = (named(&r, &["group"]), named(&r, &["name"])) else {
                continue;
            };
            let name = format!("{group}.{name}");
            configs.insert(
                name.clone(),
                Setting {
                    category: Some(group),
                    description: named(&r, &["description"]).filter(|d| !d.is_empty()),
                    source: Some("databend-query.toml".into()),
                    restart: Some(true),
                    ..Setting::server(name, named(&r, &["value"]))
                },
            );
        }
        out.settings.extend(configs.into_values());
    }
    Ok(())
}

/// Manticore's variables of the client's connection, not of the server.
const MANTICORE_SESSION: &[&str] = &[
    "autocommit",
    "character_set_client",
    "character_set_connection",
    "collation_connection",
    "last_insert_id",
    "session_read_only",
    "user",
    "threads_ex_effective",
];

/// A Buddy plugin's package (`vendor/name`) or URL, as `CREATE` / `DELETE
/// BUDDY PLUGIN` take it unquoted.
fn package(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | ':'))
}

/// The libraries `VERSION()` names after the version:
/// `29.9.0 58e88d5ab@26091108 (columnar 14.2.1 cb282a2@26090615) (knn …)`.
fn manticore_libraries(version: &str) -> Vec<(String, String)> {
    version
        .split('(')
        .skip(1)
        .filter_map(|part| {
            let mut words = part.trim_end_matches([')', ' ']).split_whitespace();
            Some((words.next()?.to_string(), words.next()?.to_string()))
        })
        .collect()
}

pub(super) async fn manticore(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let version = s
        .rows("SELECT VERSION()")
        .await?
        .first()
        .and_then(|r| at(r, 0))
        .unwrap_or_default();
    out.version = version.split_whitespace().next().unwrap_or_default().into();
    for (name, v) in manticore_libraries(&version) {
        out.extensions.push(Extension {
            scope: SCOPE_SERVER.into(),
            name,
            version: Some(v),
            kind: "library".into(),
            status: None,
        });
    }
    if let Some(rows) = read_or_note(s, "SHOW VARIABLES", out, "las variables del servidor").await?
    {
        for r in rows {
            let Some(name) = at(&r, 0) else { continue };
            out.settings.push(Setting {
                category: Some("Variables".into()),
                host_specific: MANTICORE_SESSION.contains(&name.as_str()),
                ..Setting::server(name, at(&r, 1))
            });
        }
    }
    // Manticore 6.3+; a key may repeat (`searchd.listen`): one list.
    if let Some(rows) = read_optional(s, "SHOW SETTINGS").await? {
        let mut items: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in rows {
            if let Some(name) = at(&r, 0) {
                items
                    .entry(name)
                    .or_default()
                    .push(at(&r, 1).unwrap_or_default());
            }
        }
        for (name, values) in items {
            let host = matches!(name.as_str(), "searchd.log" | "searchd.query_log");
            out.settings.push(Setting {
                category: Some("manticore.conf".into()),
                kind: (values.len() > 1).then(|| "list".into()),
                source: Some("manticore.conf".into()),
                restart: Some(true),
                host_specific: host || !name.contains('.'),
                ..Setting::server(name, Some(values.join(",")))
            });
        }
    } else {
        out.notes.push(
            "Este Manticore no tiene SHOW SETTINGS (6.3+): no se leyó su archivo de configuración."
                .into(),
        );
    }
    if let Some(rows) = read_optional(s, "SHOW PLUGINS").await? {
        for r in rows {
            if let Some(name) = named(&r, &["Name"]) {
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: None,
                    kind: "plugin".into(),
                    status: named(&r, &["Type"]),
                });
            }
        }
    }
    if let Some(rows) = read_optional(s, "SHOW BUDDY PLUGINS").await? {
        for r in rows {
            if let Some(name) = named(&r, &["Package"]) {
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: named(&r, &["Version"]),
                    kind: "buddy plugin".into(),
                    status: named(&r, &["Type"]),
                });
            }
        }
    }
    Ok(())
}

pub(super) async fn greptime(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    out.version = read_optional(s, "SELECT pkg_version FROM information_schema.build_info")
        .await?
        .and_then(|r| r.first().and_then(|r| at(r, 0)))
        .unwrap_or_default();
    if out.version.is_empty() {
        // `8.4.2-GreptimeDB-1.2.1`
        out.version = s
            .rows("SELECT VERSION()")
            .await?
            .first()
            .and_then(|r| at(r, 0))
            .map(|v| v.rsplit('-').next().unwrap_or(&v).to_string())
            .unwrap_or_default();
    }
    if let Some(rows) =
        read_optional(s, "SELECT engine, support FROM information_schema.engines").await?
    {
        for r in rows {
            if let Some(name) = at(&r, 0) {
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: None,
                    kind: "engine".into(),
                    status: at(&r, 1),
                });
            }
        }
    }
    out.notes.push(
        "GreptimeDB no expone su configuración por SQL: cada nodo la sirve por HTTP (GET /config, \
         en el puerto HTTP). Se compararon la versión, los motores de almacenamiento y la \
         retención de la base."
            .into(),
    );
    Ok(())
}

pub(super) fn script(
    v: Variant,
    settings: &[&SettingChange],
    extensions: &[ExtensionChange],
    out: &mut SyncScript,
) {
    let mut file = Vec::new();
    let mut set = false;
    for c in settings {
        let name = c.name.as_str();
        if v == Variant::GreptimeDb {
            file.push(c.name.clone());
            continue;
        }
        // Databend's configuration file (`query.max_active_sessions`) and
        // Manticore's (`searchd.listen`).
        if name.contains('.') || c.restart == Some(true) {
            file.push(c.name.clone());
            continue;
        }
        if !plain_name(name) {
            out.warnings.push(format!(
                "«{name}» no es un nombre de variable: quedó afuera."
            ));
            continue;
        }
        out.statements.push(match (&c.value, v) {
            (Some(value), _) => format!("SET GLOBAL {name} = {}", value_sql(value)),
            (None, Variant::Databend) => format!("UNSET GLOBAL {name}"),
            (None, Variant::Manticore) => {
                out.warnings.push(format!(
                    "«{name}»: Manticore no vuelve una variable a su valor por defecto; indicá el \
                     valor: quedó afuera."
                ));
                continue;
            }
            (None, _) => format!("SET GLOBAL {name} = DEFAULT"),
        });
        set = true;
    }
    if !file.is_empty() {
        let place = match v {
            Variant::Databend => "el archivo de configuración de databend-query (TOML)",
            Variant::Manticore => "manticore.conf",
            Variant::GreptimeDb => "el archivo de configuración (TOML) de cada nodo",
            _ => "el archivo de configuración",
        };
        out.warnings.push(format!(
            "Solo se cambian en {place} y con un reinicio: {}. Quedaron afuera.",
            names(&file)
        ));
    }
    if set {
        match v {
            Variant::SingleStore => out.warnings.push(
                "SET GLOBAL cambia el nodo de esta conexión (las variables sincronizadas, todo el \
                 clúster desde el agregador maestro); para cambiar las demás en todos los nodos y \
                 conservarlas, usá sdb-admin update-config --set-global."
                    .into(),
            ),
            Variant::Manticore => out.warnings.push(
                "SET GLOBAL no se guarda: al reiniciar, Manticore vuelve a manticore.conf; copiá \
                 allí los valores."
                    .into(),
            ),
            _ => {}
        }
    }
    for e in extensions {
        let name = e.name.as_str();
        match (v, e.kind.as_str(), e.action.as_str()) {
            // The package goes as it is, unquoted (`manticoresoftware/buddy-plugin-x`).
            (Variant::Manticore, "buddy plugin", EXTENSION_INSTALL | EXTENSION_REMOVE)
                if !package(name) =>
            {
                out.warnings.push(format!(
                    "«{name}» no es el nombre de un paquete de Buddy: quedó afuera."
                ));
            }
            (Variant::Manticore, "buddy plugin", EXTENSION_INSTALL) => {
                out.statements.push(format!("CREATE BUDDY PLUGIN {name}"));
            }
            (Variant::Manticore, "buddy plugin", EXTENSION_REMOVE) => {
                out.statements.push(format!("DELETE BUDDY PLUGIN {name}"));
                out.warnings.push(format!(
                    "DELETE BUDDY PLUGIN {name}: los plugins del núcleo (core) vienen con \
                     Manticore y no se quitan."
                ));
            }
            _ => out.warnings.push(format!(
                "«{name}» ({}): no hay un comando para eso en este motor; las bibliotecas y \
                 plugins vienen con el servidor o con su archivo: quedó afuera.",
                e.kind
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::change;
    use super::*;

    #[test]
    fn manticore_version_libraries() {
        let v = "29.9.0 58e88d5ab@26091108 (columnar 14.2.1 cb282a2@26090615) (knn 14.2.1 cb282a2@26090615)";
        assert_eq!(
            manticore_libraries(v),
            vec![
                ("columnar".to_string(), "14.2.1".to_string()),
                ("knn".to_string(), "14.2.1".to_string()),
            ]
        );
        assert!(manticore_libraries("6.2.0").is_empty());
    }

    fn run(v: Variant, settings: &[SettingChange], extensions: &[ExtensionChange]) -> SyncScript {
        let refs: Vec<&SettingChange> = settings.iter().collect();
        let mut s = SyncScript::default();
        script(v, &refs, extensions, &mut s);
        s
    }

    #[test]
    fn databend_script() {
        let s = run(
            Variant::Databend,
            &[
                change("max_threads", Some("8"), Some(false)),
                change(
                    "timezone",
                    Some("America/Argentina/Buenos_Aires"),
                    Some(false),
                ),
                change("max_memory_usage", None, Some(false)),
                change("query.max_active_sessions", Some("512"), Some(true)),
            ],
            &[],
        );
        assert_eq!(
            s.statements,
            vec![
                "SET GLOBAL max_threads = 8",
                "SET GLOBAL timezone = 'America/Argentina/Buenos_Aires'",
                "UNSET GLOBAL max_memory_usage",
            ]
        );
        assert!(
            s.warnings[0].contains("databend-query")
                && s.warnings[0].contains("query.max_active_sessions")
        );
    }

    #[test]
    fn manticore_script() {
        let ext = |name: &str, kind: &str, action: &str| ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: kind.into(),
            version: None,
            action: action.into(),
        };
        let s = run(
            Variant::Manticore,
            &[
                change("log_level", Some("debug"), None),
                change("pseudo_sharding", Some("0"), None),
                change("query_log_format", None, None),
                change("searchd.listen", Some("9306:mysql41"), Some(true)),
            ],
            &[
                ext(
                    "manticoresoftware/buddy-plugin-pmm",
                    "buddy plugin",
                    EXTENSION_INSTALL,
                ),
                ext(
                    "manticoresoftware/buddy-plugin-show",
                    "buddy plugin",
                    EXTENSION_REMOVE,
                ),
                ext("columnar", "library", EXTENSION_INSTALL),
                ext("x; DROP TABLE t", "buddy plugin", EXTENSION_INSTALL),
            ],
        );
        assert_eq!(
            s.statements,
            vec![
                "SET GLOBAL log_level = 'debug'",
                "SET GLOBAL pseudo_sharding = 0",
                "CREATE BUDDY PLUGIN manticoresoftware/buddy-plugin-pmm",
                "DELETE BUDDY PLUGIN manticoresoftware/buddy-plugin-show",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("«query_log_format»: Manticore no vuelve"));
        assert!(w.contains("manticore.conf y con un reinicio: searchd.listen."));
        assert!(w.contains("«columnar» (library)"));
        assert!(w.contains("«x; DROP TABLE t» no es el nombre de un paquete"));
    }

    #[test]
    fn singlestore_and_greptime_script() {
        let s = run(
            Variant::SingleStore,
            &[change("max_connection_threads", Some("256"), None)],
            &[],
        );
        assert_eq!(
            s.statements,
            vec!["SET GLOBAL max_connection_threads = 256"]
        );
        assert!(s.warnings[0].contains("sdb-admin"));
        let s = run(
            Variant::GreptimeDb,
            &[change("default_timezone", Some("UTC"), None)],
            &[],
        );
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("TOML"));
    }
}
