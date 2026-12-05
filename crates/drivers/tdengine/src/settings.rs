//! "Comparar configuración" (docs/config-compare.md) for TDengine 3:
//!
//! - **Server:** `SHOW DNODE <id> VARIABLES` of the first dnode (every
//!   parameter of `taos.cfg` with its scope, `server`, `client` or `both`,
//!   and its category, `global` or `local`), with `info` as the
//!   description and, from 3.4 on, `reboot` (whether a change needs the
//!   dnode restarted); the client's own ones (`scope` `client`) and the
//!   host's paths, addresses and ports are host-specific.
//! - **Database:** the database's row of `information_schema.ins_databases`
//!   (its options); those `ALTER DATABASE` takes ([`crate::properties`])
//!   change, the rest are fixed at creation.
//! - **Version and edition:** `server_version()` and `SHOW GRANTS`.
//! - **Script:** `ALTER ALL DNODES 'name' 'value'` and `ALTER DATABASE`.
//!
//! TDengine has no extensions or plugins with versions (its UDFs are
//! objects of the database).

use crate::ddl::lit;
use crate::properties::{alter, tidy_keep, tidy_span};
use crate::TdSession;
use dbine_driver::settings::{ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::Value;
use std::collections::BTreeMap;

fn text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
        v => Some(v.to_string()),
    }
}

/// Parameters that may hold a password or a key (`s3Accesskey` is
/// `id:secret`).
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("password")
        || n.contains("secret")
        || n.contains("accesskey")
        || n.contains("accessstring")
        || n.contains("token")
        || n.contains("encryptkey")
}

/// This host's names, addresses, ports and paths.
fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["fqdn", "firstep", "secondep", "serverport", "localip"].contains(&n.as_str())
        || n.ends_with("dir")
        || n.ends_with("fqdn")
        || n.ends_with("port")
        || n.ends_with("ep")
        || n.ends_with("path")
        || n == "timezone"
        || n == "locale"
        || n == "charset"
}

/// A value's kind, from its text.
fn guess_kind(v: &str) -> &'static str {
    if v.parse::<i64>().is_ok() {
        "integer"
    } else if v.parse::<f64>().is_ok() {
        "real"
    } else {
        "string"
    }
}

/// One row of `SHOW [DNODE n] VARIABLES` as a server setting.
pub(crate) fn variable(r: &serde_json::Map<String, Value>) -> Option<Setting> {
    let name = text(r.get("name"))?;
    let value = text(r.get("value"));
    let scope = text(r.get("scope")).unwrap_or_default();
    let category = text(r.get("category"));
    let mut s = Setting {
        kind: value.as_deref().map(|v| guess_kind(v).to_string()),
        category: Some(match category.as_deref() {
            Some(c) if !c.is_empty() => format!("{scope} / {c}"),
            _ => scope.clone(),
        })
        .filter(|c| !c.is_empty()),
        description: text(r.get("info")).filter(|i| !i.is_empty()),
        // 3.4+: `reboot` is "true" or "false"; older servers don't say.
        restart: text(r.get("reboot")).and_then(|b| match b.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }),
        host_specific: scope == "client" || host_specific(&name),
        ..Setting::server(name, value)
    };
    if secret(&s.name) {
        s.seal();
    }
    Some(s)
}

/// `ins_databases` columns that aren't options.
const NOT_OPTIONS: &[&str] = &["name", "create_time", "ntables", "status", "dnodes"];

/// The options `ALTER DATABASE` takes ([`alter`]'s keys).
const ALTERABLE: &[&str] = &[
    "keep",
    "cachemodel",
    "wal_level",
    "replica",
    "compact_interval",
    "compact_time_range",
    "compact_time_offset",
    "s3_keeplocal",
    "ss_keeplocal",
    "buffer",
    "pages",
    "cachesize",
    "cacheshardbits",
    "wal_fsync_period",
    "wal_retention_period",
    "wal_retention_size",
    "minrows",
    "stt_trigger",
    "s3_compact",
    "ss_compact",
    "allow_drop",
    "secure_delete",
];

/// The options' units, as TDengine's docs write them.
fn unit(column: &str) -> Option<&'static str> {
    Some(match column {
        "buffer" | "cachesize" => "MB",
        "pagesize" | "tsdb_pagesize" | "wal_retention_size" => "KB",
        "wal_fsync_period" => "ms",
        "wal_retention_period" => "s",
        "keep_time_offset" | "compact_time_offset" => "h",
        _ => return None,
    })
}

/// The database's row of `ins_databases` as database settings.
pub(crate) fn database_options(r: &serde_json::Map<String, Value>) -> Vec<Setting> {
    let mut out: Vec<Setting> = r
        .iter()
        .filter(|(k, _)| !NOT_OPTIONS.contains(&k.as_str()))
        .filter_map(|(k, v)| {
            let raw = text(Some(v))?;
            let value = match k.as_str() {
                "keep" => tidy_keep(&raw),
                "duration" | "s3_keeplocal" | "ss_keeplocal" => tidy_span(&raw),
                _ => raw,
            };
            let alterable = ALTERABLE.contains(&k.as_str());
            Some(Setting {
                kind: Some(
                    match v {
                        Value::Bool(_) => "bool",
                        Value::Number(_) => "integer",
                        _ if k == "keep" || k == "compact_time_range" => "list",
                        _ => "string",
                    }
                    .into(),
                ),
                unit: unit(k).map(str::to_string),
                category: alterable.then(|| "ALTER DATABASE".into()),
                source: Some("ins_databases".into()),
                restart: alterable.then_some(false),
                read_only: !alterable,
                ..Setting::database(k.clone(), Some(value))
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A failure that only means "can't read that": the server answered.
fn unreadable(e: &Error) -> bool {
    matches!(
        e,
        Error::Query(_) | Error::Statement(_) | Error::Unsupported(_)
    )
}

pub(crate) async fn read(s: &TdSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    if let Some(r) = s.records("SELECT server_version() AS v").await?.first() {
        out.version = text(r.get("v")).unwrap_or_default();
    }
    match s.records("SHOW GRANTS").await {
        Ok(rows) => out.edition = rows.first().and_then(|r| text(r.get("version"))),
        Err(e) if unreadable(&e) => {}
        Err(e) => return Err(e),
    }
    // The first dnode's own view; `SHOW VARIABLES` (the cluster's) when
    // the dnodes can't be listed.
    let dnodes = match s.records("SHOW DNODES").await {
        Ok(rows) => rows
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_i64))
            .collect::<Vec<_>>(),
        Err(e) if unreadable(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    let sql = match dnodes.first() {
        Some(id) => format!("SHOW DNODE {id} VARIABLES"),
        None => "SHOW VARIABLES".to_string(),
    };
    match s.records(&sql).await {
        Ok(rows) => out.settings = rows.iter().filter_map(variable).collect(),
        Err(e) if unreadable(&e) => out.notes.push(format!(
            "No se pudo leer la configuración del servidor ({sql}): {e}"
        )),
        Err(e) => return Err(e),
    }
    if dnodes.len() > 1 {
        out.notes.push(format!(
            "El clúster tiene {} dnodes: se muestra la configuración del dnode {}.",
            dnodes.len(),
            dnodes[0]
        ));
    }
    if let Some(db) = database.filter(|d| !d.is_empty()) {
        let sql = format!(
            "SELECT * FROM information_schema.ins_databases WHERE name = {}",
            lit(db)
        );
        match s.records(&sql).await {
            Ok(rows) => {
                if let Some(r) = rows.first() {
                    out.settings.extend(database_options(r));
                }
            }
            Err(e) if unreadable(&e) => out
                .notes
                .push(format!("No se pudieron leer las opciones de la base: {e}")),
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// The statements that give the cluster and `changes.database` the
/// settings in `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut server = false;
    let mut db_changes = BTreeMap::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope == SCOPE_DATABASE {
            match &c.value {
                Some(v) if ALTERABLE.contains(&name) => {
                    db_changes.insert(name.to_string(), v.clone());
                }
                Some(_) => out.warnings.push(format!(
                    "«{name}» de la base se fija al crearla (CREATE DATABASE … {}): quedó afuera.",
                    name.to_ascii_uppercase()
                )),
                None => out.warnings.push(format!(
                    "«{name}» de la base no tiene un valor por omisión al que volver con ALTER \
                     DATABASE: quedó afuera."
                )),
            }
            continue;
        }
        let valid_name = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric());
        match (&c.value, valid_name) {
            (Some(v), true) => {
                out.statements
                    .push(format!("ALTER ALL DNODES {} {}", lit(name), lit(v)));
                server = true;
            }
            (None, true) => out.warnings.push(format!(
                "«{name}»: TDengine no tiene un RESET; el valor por omisión se fija en taos.cfg: \
                 quedó afuera."
            )),
            (_, false) => out.warnings.push(format!(
                "«{name}» no es un parámetro de TDengine: quedó afuera."
            )),
        }
    }
    if !db_changes.is_empty() {
        let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
            out.warnings
                .push("Hay opciones de la base y no se indicó cuál: quedaron afuera.".into());
            return Ok(out);
        };
        // One at a time, so a value it refuses leaves only itself out.
        for (k, v) in db_changes {
            let one = BTreeMap::from([(k.clone(), v)]);
            match alter(db, &one) {
                Ok(stmts) => out.statements.extend(stmts),
                Err(e) => out.warnings.push(format!("«{k}»: {e}: quedó afuera.")),
            }
        }
    }
    if server {
        out.warnings.push(
            "ALTER ALL DNODES cambia en caliente solo los parámetros que TDengine deja (rechaza \
             el resto): esos se fijan en el taos.cfg de cada dnode y necesitan reiniciarlo. En \
             TDengine Cloud se cambian desde su consola."
                .into(),
        );
    }
    if !changes.extensions.is_empty() {
        out.warnings
            .push("TDengine no tiene extensiones que instalar: quedaron afuera.".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{SettingChange, SCOPE_SERVER};
    use serde_json::json;

    fn row(v: Value) -> serde_json::Map<String, Value> {
        v.as_object().unwrap().clone()
    }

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
    fn variables_and_options() {
        let v = variable(&row(json!({"dnode_id": 1, "name": "numOfCommitThreads", "value": "4", "scope": "server", "category": "local", "info": ""}))).unwrap();
        assert_eq!(v.kind.as_deref(), Some("integer"));
        assert_eq!(v.category.as_deref(), Some("server / local"));
        assert!(!v.host_specific);
        assert_eq!(v.restart, None);
        let r = variable(&row(json!({"dnode_id": 1, "name": "supportVnodes", "value": "41", "scope": "server", "category": "local", "info": "", "reboot": "true"}))).unwrap();
        assert_eq!(r.restart, Some(true));
        assert!(
            variable(&row(
                json!({"name": "fqdn", "value": "td1", "scope": "both"})
            ))
            .unwrap()
            .host_specific
        );
        assert!(
            variable(&row(
                json!({"name": "dataDir", "value": "/var/lib/taos", "scope": "server"})
            ))
            .unwrap()
            .host_specific
        );
        assert!(
            variable(&row(
                json!({"name": "maxRetryWaitTime", "value": "1", "scope": "client"})
            ))
            .unwrap()
            .host_specific
        );
        let s3 = variable(&row(
            json!({"name": "s3Accesskey", "value": "id:secret", "scope": "server"}),
        ))
        .unwrap();
        assert_eq!(s3.value, None);
        assert!(s3.hash.is_some());

        let db = database_options(&row(json!({
            "name": "x", "create_time": "2026-01-01", "ntables": 3, "status": "ready",
            "vgroups": 2, "replica": 1, "keep": "5256000m,5256000m,5256000m", "duration": "14400m",
            "buffer": 256, "precision": "ms", "single_stable": false, "cachemodel": "none",
            "retentions": null,
        })));
        let get = |n: &str| db.iter().find(|s| s.name == n);
        assert!(get("name").is_none() && get("ntables").is_none() && get("retentions").is_none());
        let keep = get("keep").unwrap();
        assert_eq!(keep.value.as_deref(), Some("3650d"));
        assert!(!keep.read_only);
        assert_eq!(get("duration").unwrap().value.as_deref(), Some("10d"));
        assert!(get("duration").unwrap().read_only);
        assert_eq!(get("buffer").unwrap().unit.as_deref(), Some("MB"));
        assert!(get("precision").unwrap().read_only);
        assert_eq!(get("single_stable").unwrap().value.as_deref(), Some("0"));
        assert!(db.iter().all(|s| s.scope == SCOPE_DATABASE));
    }

    #[test]
    fn server_and_database_script() {
        let s = script(&SettingsChanges {
            database: Some("power".into()),
            settings: vec![
                change(SCOPE_SERVER, "queryPolicy", Some("2")),
                change(SCOPE_SERVER, "monitorFqdn", Some("it's")),
                change(SCOPE_SERVER, "debugFlag", None),
                change(SCOPE_SERVER, "x' 'y", Some("1")),
                change(SCOPE_DATABASE, "keep", Some("365d")),
                change(SCOPE_DATABASE, "wal_level", Some("2")),
                change(SCOPE_DATABASE, "buffer", Some("abc")),
                change(SCOPE_DATABASE, "precision", Some("us")),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER ALL DNODES 'queryPolicy' '2'",
                "ALTER ALL DNODES 'monitorFqdn' 'it\\'s'",
                "ALTER DATABASE `power` KEEP 365d",
                "ALTER DATABASE `power` WAL_LEVEL 2",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("«debugFlag»"));
        assert!(has("«x' 'y»"));
        assert!(has("«buffer»"));
        assert!(has("«precision»"));
        assert!(has("taos.cfg"));
    }
}
