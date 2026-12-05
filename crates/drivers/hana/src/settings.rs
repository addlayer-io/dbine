//! "Comparar configuración" (docs/config-compare.md) on SAP HANA:
//!
//! - **Server:** every parameter of the `.ini` files (`M_INIFILE_CONTENTS`),
//!   one per file, section and key, named `file.ini/section/key`, with the
//!   value of the highest layer that sets it (HOST over DATABASE over
//!   SYSTEM over DEFAULT): its default is the DEFAULT layer's and its
//!   source the layer. `CONFIGURATION_PARAMETER_PROPERTIES` (HANA 2 SPS04+
//!   and HANA Cloud) adds the type, unit, description and whether a change
//!   needs a restart, and `M_CONFIGURATION_PARAMETER_VALUES` what waits for
//!   one; both are read by column name, so a release without a column
//!   only leaves that out.
//! - **Database:** HANA's "databases" in DBine are schemas; the database
//!   whose configuration differs is the tenant the connection is on. With
//!   a database asked, the tenant's own values (the DATABASE layer) come
//!   in the database scope, and the server's are the system's (without
//!   that layer), as PostgreSQL's `ALTER DATABASE … SET`.
//! - **Extensions:** the plugins installed (`M_PLUGIN_MANIFESTS`: AFL,
//!   application function libraries…) with their version.
//! - **Version and edition:** `M_DATABASE`; HANA Cloud by its version (4+),
//!   else the license's product (`M_LICENSE`) when readable.
//! - **Script:** `ALTER SYSTEM ALTER CONFIGURATION ('file.ini', 'SYSTEM' |
//!   'DATABASE') SET | UNSET ('section', 'key') … WITH RECONFIGURE`.
//!   Plugins are installed with hdblcm: a warning.
//!
//! Keys that can hold a password, a secret or a token are sealed; host
//! names, ports, addresses and paths, and every value of the HOST layer,
//! are marked host-specific.

use crate::monitor::Set;
use crate::{err, message, read_lob, text};
use dbine_driver::settings::{
    quote, Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL,
    EXTENSION_REMOVE, EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};
use hdbconnect_async::Connection;
use std::collections::{BTreeMap, HashMap};

/// Runs `sql`: its rows (by column name), or the server's refusal of it
/// (no privilege, a view this release lacks) as text. A lost connection is
/// an error.
async fn read(conn: &Connection, sql: &str) -> Result<std::result::Result<Set, String>> {
    let rs = match conn.query(sql).await {
        Ok(rs) => rs,
        Err(e) if e.server_error().is_some() => return Ok(Err(message(&e))),
        Err(e) => return Err(err(e)),
    };
    let cols = rs
        .metadata()
        .iter()
        .map(|f| f.displayname().to_string())
        .collect();
    let mut rows = Vec::new();
    for row in rs.into_rows().await.map_err(err)? {
        let mut r = Vec::new();
        for v in row {
            r.push(text(&read_lob(v).await));
        }
        rows.push(r);
    }
    Ok(Ok(Set { cols, rows }))
}

// ------------------------------------------------------------ classification

/// The layers, lowest first.
const LAYERS: [&str; 4] = ["DEFAULT", "SYSTEM", "DATABASE", "HOST"];

fn rank(layer: &str) -> usize {
    LAYERS
        .iter()
        .position(|l| l.eq_ignore_ascii_case(layer))
        .unwrap_or(0)
}

/// The setting's name: `file.ini/section/key`.
fn setting_name(file: &str, section: &str, key: &str) -> String {
    format!("{file}/{section}/{key}")
}

/// A setting's name back into its file, section and key.
fn parse_name(name: &str) -> Option<(&str, &str, &str)> {
    let mut parts = name.splitn(3, '/');
    let (file, section, key) = (parts.next()?, parts.next()?, parts.next()?);
    let ok = |s: &str| !s.is_empty() && !s.contains('\'');
    (ok(file) && file.ends_with(".ini") && ok(section) && ok(key)).then_some((file, section, key))
}

/// Keys that may hold a password, a secret or a token.
fn secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    [
        "password",
        "secret",
        "token",
        "credential",
        "passphrase",
        "private_key",
    ]
    .iter()
    .any(|w| k.contains(w))
}

/// Host names, ports, addresses and paths: this host's own.
fn host_specific(section: &str, key: &str) -> bool {
    let s = section.to_ascii_lowercase();
    let k = key.to_ascii_lowercase();
    s.ends_with("hostname_resolution")
        || s == "system_landscape_hosts"
        || k.starts_with("basepath")
        || k.ends_with("path")
        || k.ends_with("directory")
        || k.contains("hostname")
        || k.contains("listeninterface")
        || k.contains("listenport")
        || k.ends_with("_port")
        || k.ends_with("address")
        || k == "sid"
        || k == "instance"
}

/// `CONFIGURATION_PARAMETER_PROPERTIES.DATA_TYPE_NAME` as the contract's
/// kind.
fn kind_of_type(data_type: &str) -> Option<&'static str> {
    let t = data_type.to_ascii_uppercase();
    Some(if t.contains("LIST") {
        "list"
    } else if t.contains("BOOL") {
        "bool"
    } else if t.contains("INT") {
        "integer"
    } else if t.contains("DOUBLE")
        || t.contains("FLOAT")
        || t.contains("DECIMAL")
        || t.contains("REAL")
    {
        "real"
    } else if t.contains("STRING") || t.contains("CHAR") || t.contains("TEXT") {
        "string"
    } else {
        return None;
    })
}

/// A kind from what the value looks like, without the metadata.
fn kind_of_value(value: &str) -> &'static str {
    let v = value.trim();
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
        "bool"
    } else if !v.is_empty()
        && v.trim_start_matches('-')
            .chars()
            .all(|c| c.is_ascii_digit())
    {
        "integer"
    } else {
        "string"
    }
}

/// The metadata's unit as the contract writes units (any other text as
/// it comes).
fn unit(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    let singular = match lower.as_str() {
        "s" | "ms" | "us" => lower.as_str(),
        other => other.trim_end_matches('s'),
    };
    Some(
        match singular {
            "byte" | "b" => "B",
            "kb" | "kilobyte" | "kib" => "kB",
            "mb" | "megabyte" | "mib" => "MB",
            "gb" | "gigabyte" | "gib" => "GB",
            "tb" | "terabyte" => "TB",
            "ms" | "millisecond" => "ms",
            "us" | "microsecond" => "us",
            "s" | "second" | "sec" => "s",
            "min" | "minute" => "min",
            "h" | "hour" => "h",
            "d" | "day" => "d",
            _ => return Some(t.to_string()),
        }
        .into(),
    )
}

// -------------------------------------------------------------------- reading

/// What the metadata says of one parameter.
#[derive(Default, Clone)]
struct Meta {
    kind: Option<&'static str>,
    unit: Option<String>,
    default: Option<String>,
    restart: Option<bool>,
    read_only: bool,
    description: Option<String>,
}

fn yes(v: Option<&str>) -> Option<bool> {
    v.map(|v| matches!(v.trim().to_ascii_uppercase().as_str(), "TRUE" | "1" | "YES"))
}

/// `CONFIGURATION_PARAMETER_PROPERTIES` by (file, section, key); by
/// (section, key) under file `""` when the release has no FILE_NAME.
async fn metadata(conn: &Connection) -> Result<HashMap<(String, String, String), Meta>> {
    let mut out = HashMap::new();
    let set = match read(conn, "SELECT * FROM SYS.CONFIGURATION_PARAMETER_PROPERTIES").await? {
        Ok(set) => set,
        Err(e) => {
            tracing::debug!("hana settings: configuration_parameter_properties: {e}");
            return Ok(out);
        }
    };
    let has = |c: &str| set.cols.iter().any(|x| x.eq_ignore_ascii_case(c));
    let read_only_col = set
        .cols
        .iter()
        .find(|c| c.to_ascii_uppercase().contains("READ_ONLY"))
        .cloned();
    for r in 0..set.rows.len() {
        let (Some(section), Some(key)) = (set.get(r, "SECTION"), set.get(r, "KEY")) else {
            continue;
        };
        let file = if has("FILE_NAME") {
            set.get(r, "FILE_NAME").unwrap_or_default().to_string()
        } else {
            String::new()
        };
        let meta = Meta {
            kind: set.get(r, "DATA_TYPE_NAME").and_then(kind_of_type),
            unit: set.get(r, "UNIT").and_then(unit),
            default: set.get(r, "DEFAULT_VALUE").map(str::to_string),
            restart: yes(set.get(r, "RESTART_REQUIRED")),
            read_only: read_only_col
                .as_deref()
                .and_then(|c| yes(set.get(r, c)))
                .unwrap_or(false),
            description: set.get(r, "DESCRIPTION").map(str::to_string),
        };
        out.insert((file, section.to_string(), key.to_string()), meta);
    }
    Ok(out)
}

/// The parameters whose new value waits for a restart
/// (`M_CONFIGURATION_PARAMETER_VALUES`: the ini file's value differs from
/// the one in use and needs a restart).
async fn pending(conn: &Connection) -> Result<Vec<(String, String)>> {
    let set = match read(conn, "SELECT * FROM SYS.M_CONFIGURATION_PARAMETER_VALUES").await? {
        Ok(set) => set,
        Err(e) => {
            tracing::debug!("hana settings: m_configuration_parameter_values: {e}");
            return Ok(Vec::new());
        }
    };
    let mut out = Vec::new();
    for r in 0..set.rows.len() {
        let (Some(section), Some(key)) = (set.get(r, "SECTION"), set.get(r, "KEY")) else {
            continue;
        };
        let differs = set.get(r, "VALUE") != set.get(r, "RAW_VALUE");
        if differs && yes(set.get(r, "RESTART_REQUIRED")) == Some(true) {
            out.push((section.to_string(), key.to_string()));
        }
    }
    Ok(out)
}

/// One parameter's values by layer.
#[derive(Default)]
struct Layers {
    /// Lowest first: (layer, value).
    values: Vec<(String, Option<String>)>,
}

impl Layers {
    /// The value in effect and its layer, leaving the DATABASE layer out
    /// when `without_database`.
    fn effective(&self, without_database: bool) -> Option<(&str, Option<String>)> {
        self.values
            .iter()
            .filter(|(l, _)| !(without_database && l == "DATABASE"))
            .max_by_key(|(l, _)| rank(l))
            .map(|(l, v)| (l.as_str(), v.clone()))
    }
    fn layer(&self, name: &str) -> Option<Option<String>> {
        self.values
            .iter()
            .find(|(l, _)| l == name)
            .map(|(_, v)| v.clone())
    }
}

pub(crate) async fn read_settings(conn: &Connection, by_database: bool) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    match read(conn, "SELECT VERSION, USAGE FROM SYS.M_DATABASE").await? {
        Ok(set) => {
            out.version = set.get(0, "VERSION").unwrap_or_default().to_string();
        }
        Err(e) => out
            .notes
            .push(format!("No se pudo leer la versión (M_DATABASE): {e}")),
    }
    let cloud = out
        .version
        .split('.')
        .next()
        .and_then(|m| m.parse::<u32>().ok())
        .is_some_and(|m| m >= 4);
    if cloud {
        out.edition = Some("SAP HANA Cloud".into());
        out.notes.push(
            "En SAP HANA Cloud SAP administra la mayoría de los parámetros: solo algunos se \
             cambian, en la capa DATABASE."
                .into(),
        );
    } else if let Ok(set) = read(conn, "SELECT PRODUCT_NAME FROM SYS.M_LICENSE").await? {
        out.edition = set.get(0, "PRODUCT_NAME").map(str::to_string);
    }

    let meta = metadata(conn).await?;
    let waiting = pending(conn).await?;
    let sql =
        "SELECT FILE_NAME, LAYER_NAME, HOST, SECTION, KEY, VALUE FROM SYS.M_INIFILE_CONTENTS \
               ORDER BY FILE_NAME, SECTION, KEY, LAYER_NAME, HOST";
    let set = match read(conn, sql).await? {
        Ok(set) => set,
        Err(e) => {
            out.notes.push(format!(
                "No se pudieron leer los parámetros (M_INIFILE_CONTENTS: {e}): hace falta \
                 CATALOG READ o INIFILE ADMIN."
            ));
            Set::default()
        }
    };
    let mut params: BTreeMap<(String, String, String), Layers> = BTreeMap::new();
    for r in 0..set.rows.len() {
        let (Some(file), Some(layer), Some(section), Some(key)) = (
            set.get(r, "FILE_NAME"),
            set.get(r, "LAYER_NAME"),
            set.get(r, "SECTION"),
            set.get(r, "KEY"),
        ) else {
            continue;
        };
        let entry = params
            .entry((file.to_string(), section.to_string(), key.to_string()))
            .or_default();
        let layer = layer.to_ascii_uppercase();
        // One value per layer: of the HOST layer, the first host's.
        if entry.values.iter().any(|(l, _)| *l == layer) {
            continue;
        }
        let idx = set
            .cols
            .iter()
            .position(|c| c.eq_ignore_ascii_case("VALUE"));
        let value = idx
            .and_then(|i| set.rows[r].get(i).cloned().flatten())
            .map(|v| v.trim().to_string());
        entry.values.push((layer, value));
    }

    for ((file, section, key), layers) in &params {
        let m = meta
            .get(&(file.clone(), section.clone(), key.clone()))
            .or_else(|| meta.get(&(String::new(), section.clone(), key.clone())))
            .cloned()
            .unwrap_or_default();
        let default = layers.layer("DEFAULT").flatten().or(m.default.clone());
        let mut push = |scope: &str, layer: &str, value: Option<String>| {
            let kind = m
                .kind
                .or_else(|| value.as_deref().or(default.as_deref()).map(kind_of_value));
            let mut setting = Setting {
                scope: scope.into(),
                category: Some(format!("{file} [{section}]")),
                name: setting_name(file, section, key),
                value,
                hash: None,
                unit: m.unit.clone(),
                kind: kind.map(str::to_string),
                default: default.clone(),
                source: Some(layer.to_string()),
                description: m.description.clone(),
                restart: m.restart,
                pending_restart: waiting.iter().any(|(s, k)| s == section && k == key),
                read_only: m.read_only,
                host_specific: layer == "HOST" || host_specific(section, key),
            };
            if secret(key) {
                setting.seal();
            }
            out.settings.push(setting);
        };
        if let Some((layer, value)) = layers.effective(by_database) {
            push(SCOPE_SERVER, layer, value);
        }
        if by_database {
            if let Some(value) = layers.layer("DATABASE") {
                push(SCOPE_DATABASE, "DATABASE", value);
            }
        }
    }

    match read(
        conn,
        "SELECT PLUGIN_NAME, KEY, VALUE FROM SYS.M_PLUGIN_MANIFESTS ORDER BY PLUGIN_NAME",
    )
    .await?
    {
        Ok(set) => {
            let mut plugins: BTreeMap<String, Option<String>> = BTreeMap::new();
            for r in 0..set.rows.len() {
                let Some(name) = set.get(r, "PLUGIN_NAME") else {
                    continue;
                };
                let entry = plugins.entry(name.to_string()).or_default();
                let key = set.get(r, "KEY").unwrap_or_default().to_ascii_lowercase();
                if key == "fullversion" || (key == "version" && entry.is_none()) {
                    *entry = set.get(r, "VALUE").map(str::to_string);
                }
            }
            for (name, version) in plugins {
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version,
                    kind: "plugin".into(),
                    status: None,
                });
            }
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer los plugins (M_PLUGIN_MANIFESTS: {e})."
        )),
    }
    Ok(out)
}

// --------------------------------------------------------------------- script

/// The statements that give the system and the tenant `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut restart = Vec::new();
    let mut system = false;
    for c in &changes.settings {
        let layer = match c.scope.as_str() {
            SCOPE_SERVER => "SYSTEM",
            SCOPE_DATABASE => "DATABASE",
            other => {
                out.warnings.push(format!(
                    "«{}»: alcance «{other}» desconocido: quedó afuera.",
                    c.name
                ));
                continue;
            }
        };
        let Some((file, section, key)) = parse_name(&c.name) else {
            out.warnings.push(format!(
                "«{}» no es un parámetro archivo.ini/sección/clave: quedó afuera.",
                c.name
            ));
            continue;
        };
        system |= layer == "SYSTEM";
        let target = format!(
            "ALTER SYSTEM ALTER CONFIGURATION ({}, '{layer}')",
            quote(file)
        );
        out.statements.push(match &c.value {
            Some(v) => format!(
                "{target} SET ({}, {}) = {} WITH RECONFIGURE",
                quote(section),
                quote(key),
                quote(v)
            ),
            None => format!(
                "{target} UNSET ({}, {}) WITH RECONFIGURE",
                quote(section),
                quote(key)
            ),
        });
        if c.restart == Some(true) {
            restart.push(c.name.clone());
        }
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "WITH RECONFIGURE no alcanza: necesitan reiniciar el servicio para tomar efecto: {}.",
            restart.join(", ")
        ));
    }
    if system {
        out.warnings.push(
            "La capa SYSTEM se cambia conectado a SYSTEMDB (desde una base tenant solo se cambia \
             la capa DATABASE); en SAP HANA Cloud solo algunos parámetros se pueden cambiar."
                .into(),
        );
    }
    let mut plugins = Vec::new();
    for e in &changes.extensions {
        if matches!(
            e.action.as_str(),
            EXTENSION_INSTALL | EXTENSION_UPDATE | EXTENSION_REMOVE
        ) {
            plugins.push(e.name.clone());
        } else {
            out.warnings.push(format!(
                "«{}»: acción «{}» desconocida: quedó afuera.",
                e.name, e.action
            ));
        }
    }
    if !plugins.is_empty() {
        out.warnings.push(format!(
            "Los plugins de SAP HANA (AFL y otros) se instalan, actualizan o quitan con hdblcm en \
             el servidor, no con SQL: quedaron afuera: {}.",
            plugins.join(", ")
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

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
    fn configuration_script() {
        let s = script(&SettingsChanges {
            database: Some("APP".into()),
            settings: vec![
                change(
                    SCOPE_SERVER,
                    "global.ini/memorymanager/global_allocation_limit",
                    Some("65536"),
                    Some(false),
                ),
                change(
                    SCOPE_SERVER,
                    "indexserver.ini/sql/plan_cache_size",
                    None,
                    Some(false),
                ),
                change(
                    SCOPE_DATABASE,
                    "indexserver.ini/sql/sql_executors",
                    Some("it's"),
                    Some(true),
                ),
                change(SCOPE_SERVER, "not a parameter", Some("1"), None),
                change(SCOPE_SERVER, "global.ini/x'y/z", Some("1"), None),
                change("cluster", "global.ini/a/b", Some("1"), None),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM ALTER CONFIGURATION ('global.ini', 'SYSTEM') SET ('memorymanager', 'global_allocation_limit') = '65536' WITH RECONFIGURE",
                "ALTER SYSTEM ALTER CONFIGURATION ('indexserver.ini', 'SYSTEM') UNSET ('sql', 'plan_cache_size') WITH RECONFIGURE",
                "ALTER SYSTEM ALTER CONFIGURATION ('indexserver.ini', 'DATABASE') SET ('sql', 'sql_executors') = 'it''s' WITH RECONFIGURE",
            ]
        );
        let has = |n: &str| s.warnings.iter().any(|w| w.contains(n));
        assert!(has("reiniciar el servicio") && has("indexserver.ini/sql/sql_executors"));
        assert!(has("«not a parameter»"));
        assert!(has("«global.ini/x'y/z»"));
        assert!(has("«cluster»"));
        assert!(has("SYSTEMDB"));
    }

    #[test]
    fn plugins_only_warn() {
        let s = script(&SettingsChanges {
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "afl".into(),
                kind: "plugin".into(),
                version: Some("2.00.070".into()),
                action: EXTENSION_INSTALL.into(),
            }],
            ..Default::default()
        })
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("hdblcm") && w.contains("afl")));
        assert!(!s.warnings.iter().any(|w| w.contains("SYSTEMDB")));
    }

    #[test]
    fn names_layers_and_kinds() {
        assert_eq!(
            parse_name("global.ini/memorymanager/global_allocation_limit"),
            Some(("global.ini", "memorymanager", "global_allocation_limit"))
        );
        assert_eq!(
            parse_name("global.ini/a/b/c"),
            Some(("global.ini", "a", "b/c"))
        );
        assert_eq!(parse_name("global.ini/a"), None);
        assert_eq!(parse_name("notes.txt/a/b"), None);
        let l = Layers {
            values: vec![
                ("DEFAULT".into(), Some("0".into())),
                ("DATABASE".into(), Some("2".into())),
                ("SYSTEM".into(), Some("1".into())),
            ],
        };
        assert_eq!(l.effective(false), Some(("DATABASE", Some("2".into()))));
        assert_eq!(l.effective(true), Some(("SYSTEM", Some("1".into()))));
        assert_eq!(kind_of_type("INTEGER"), Some("integer"));
        assert_eq!(kind_of_type("BOOLEAN"), Some("bool"));
        assert_eq!(kind_of_type("LIST OF STRINGS"), Some("list"));
        assert_eq!(kind_of_value("-1"), "integer");
        assert_eq!(kind_of_value("on"), "string");
        assert_eq!(unit("Bytes").as_deref(), Some("B"));
        assert_eq!(unit("MB").as_deref(), Some("MB"));
        assert_eq!(unit("ms").as_deref(), Some("ms"));
        assert_eq!(unit("s").as_deref(), Some("s"));
        assert_eq!(unit("Seconds").as_deref(), Some("s"));
        assert_eq!(unit("Days").as_deref(), Some("d"));
        assert_eq!(unit("%").as_deref(), Some("%"));
        assert_eq!(unit(""), None);
        assert!(secret("sapcontrol_password"));
        assert!(!secret("plan_cache_size"));
        assert!(host_specific("communication", "listeninterface"));
        assert!(host_specific("persistence", "basepath_datavolumes"));
        assert!(host_specific("internal_hostname_resolution", "10.0.0.1"));
        assert!(!host_specific("sql", "plan_cache_size"));
    }
}
