//! "Comparar configuración" (docs/config-compare.md) over Flight SQL. The
//! protocol itself only describes the server (`GetSqlInfo`: name, version,
//! Arrow version, read-only, the SQL it supports); the settings are the
//! engine's behind it, read with its own SQL:
//!
//! - **DuckDB** (GizmoSQL): `duckdb_settings()`, `duckdb_extensions()` and
//!   the attached database's options, as the DuckDB driver reads them
//!   (`duckdb_settings`, the DuckDB driver's file); script `SET GLOBAL`,
//!   `INSTALL` + `LOAD`, `UPDATE EXTENSIONS`.
//! - **Dremio:** `sys.options` and `sys.version`; script `ALTER SYSTEM SET` /
//!   `RESET`.
//! - **DataFusion** (InfluxDB 3, other DataFusion servers): `SHOW ALL`, the
//!   defaults every session starts with; they are set when the server
//!   starts, so the script only warns.
//! - Any other engine (and SQLite behind GizmoSQL): only `GetSqlInfo`.
//!
//! Every `GetSqlInfo` value is a read-only setting. The script has no
//! session, so it tells the engine by the names: `datafusion.*` is
//! DataFusion's, a dotted name (`planner.slice_target`) Dremio's, anything
//! else DuckDB's.

use crate::{cells, duckdb_settings, flight_error, Engine, FlightSession};
use arrow_flight::sql::SqlInfo;
use dbine_driver::settings::{
    quote, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::Value;

/// A cell as the DuckDB reader takes it: `None` for NULL.
fn opt(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// A `GetSqlInfo` value as text and its kind.
fn info_value(v: &Value) -> (Option<String>, Option<&'static str>) {
    match v {
        Value::Null => (None, None),
        Value::Bool(b) => (Some(b.to_string()), Some("bool")),
        Value::Number(n) => (
            Some(n.to_string()),
            Some(if n.is_f64() { "real" } else { "integer" }),
        ),
        // Some servers send a list as its JSON text.
        Value::String(s) if s.starts_with('[') => match serde_json::from_str::<Value>(s) {
            Ok(list @ Value::Array(_)) => info_value(&list),
            _ => (Some(s.clone()), Some("string")),
        },
        Value::String(s) => (Some(s.clone()), Some("string")),
        Value::Array(items) => (
            Some(
                items
                    .iter()
                    .map(|i| opt(i).unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            Some("list"),
        ),
        Value::Object(_) => (Some(v.to_string()), None),
    }
}

/// The name of a `GetSqlInfo` id (`FLIGHT_SQL_SERVER_NAME`), or
/// `SQL_INFO_<id>` for one the standard doesn't name (a server's own).
fn info_name(id: u32) -> String {
    i32::try_from(id)
        .ok()
        .and_then(|i| SqlInfo::try_from(i).ok())
        .map(|i| i.as_str_name().to_string())
        .unwrap_or_else(|| format!("SQL_INFO_{id}"))
}

/// Every `GetSqlInfo` value, as read-only settings.
async fn sql_info(s: &FlightSession) -> Result<Vec<Setting>> {
    let mut c = s.conn.client();
    let info = c.get_sql_info(Vec::new()).await.map_err(flight_error)?;
    let mut out = Vec::new();
    for b in s.batches(info).await? {
        for (id, v) in cells::sql_info_rows(&b) {
            let (value, kind) = info_value(&v);
            out.push(Setting {
                category: Some("Flight SQL (GetSqlInfo)".into()),
                kind: kind.map(str::to_string),
                source: Some("GetSqlInfo".into()),
                read_only: true,
                ..Setting::server(info_name(id), value)
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Rows of `sql` as optional texts, `ncols` cells each.
async fn rows(s: &FlightSession, sql: &str, ncols: usize) -> Result<Vec<Vec<Option<String>>>> {
    let (_, rows) = s.rows(sql).await?;
    Ok(rows
        .iter()
        .map(|r| (0..ncols).map(|i| r.get(i).and_then(opt)).collect())
        .collect())
}

/// A failure that only means "can't read that": the server answered.
fn unreadable(e: &Error) -> bool {
    matches!(
        e,
        Error::Query(_) | Error::Unsupported(_) | Error::Statement(_)
    )
}

/// The DuckDB behind GizmoSQL, as the DuckDB driver reads it.
async fn duckdb(s: &FlightSession, database: Option<&str>, out: &mut ServerSettings) -> Result<()> {
    if let Ok(r) = rows(s, duckdb_settings::VERSION_SQL, 3).await {
        if let Some(r) = r.first() {
            // Without the build: the server's name goes around it.
            let v = duckdb_settings::version(&r[..1]);
            if !v.is_empty() {
                out.edition = Some(match out.edition.take() {
                    Some(server) => format!("{server} (DuckDB {v})"),
                    None => format!("DuckDB {v}"),
                });
            }
        }
    }
    let settings = match rows(s, duckdb_settings::SETTINGS_SQL, 5).await {
        Err(e) if unreadable(&e) => rows(s, duckdb_settings::SETTINGS_SQL_OLD, 5).await,
        r => r,
    };
    match settings {
        Ok(r) => out
            .settings
            .extend(r.iter().filter_map(|r| duckdb_settings::setting(r))),
        Err(e) if unreadable(&e) => out.notes.push(format!(
            "No se pudo leer la configuración de DuckDB (duckdb_settings()): {e}"
        )),
        Err(e) => return Err(e),
    }
    let extensions = match rows(s, duckdb_settings::EXTENSIONS_SQL, 4).await {
        Err(e) if unreadable(&e) => rows(s, duckdb_settings::EXTENSIONS_SQL_OLD, 4).await,
        r => r,
    };
    match extensions {
        Ok(r) => out
            .extensions
            .extend(r.iter().filter_map(|r| duckdb_settings::extension(r))),
        Err(e) if unreadable(&e) => out.notes.push(format!(
            "No se pudieron leer las extensiones de DuckDB (duckdb_extensions()): {e}"
        )),
        Err(e) => return Err(e),
    }
    if let Some(db) = database.filter(|d| !d.is_empty()) {
        match rows(s, &duckdb_settings::database_sql(db), 4).await {
            Ok(r) => {
                if let Some(r) = r.first() {
                    out.settings.extend(duckdb_settings::database(r));
                }
            }
            Err(e) if unreadable(&e) => out
                .notes
                .push(format!("No se pudieron leer las opciones de la base: {e}")),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// A Dremio option's value: the column of its kind that isn't empty.
fn dremio_value(r: &serde_json::Map<String, Value>) -> Option<String> {
    ["bool_val", "num_val", "float_val", "string_val"]
        .iter()
        .filter_map(|c| r.get(*c).and_then(opt))
        .next()
}

/// `sys.options`' kind (`BOOLEAN`, `LONG`, `DOUBLE`, `STRING`) as the
/// contract's.
fn dremio_kind(kind: &str) -> Option<&'static str> {
    Some(match kind.to_ascii_uppercase().as_str() {
        "BOOLEAN" | "BOOL" => "bool",
        "LONG" | "INTEGER" | "INT" => "integer",
        "DOUBLE" | "FLOAT" => "real",
        "STRING" | "VARCHAR" => "string",
        _ => return None,
    })
}

/// Options that may hold a password, a key or a token.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("password") || n.contains("secret") || n.ends_with("token") || n.contains("api_key")
}

async fn dremio(s: &FlightSession, out: &mut ServerSettings) -> Result<()> {
    if let Ok(v) = s.records("SELECT version FROM sys.version").await {
        if let Some(v) = v.first().and_then(|r| r.get("version")).and_then(opt) {
            out.version = v;
        }
    }
    match s.records("SELECT * FROM sys.options").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = r.get("name").and_then(opt) else {
                    continue;
                };
                let kind = ["kind", "type"]
                    .iter()
                    .filter_map(|c| r.get(*c).and_then(opt))
                    .find_map(|k| dremio_kind(&k));
                let mut setting = Setting {
                    kind: kind.map(str::to_string),
                    // DEFAULT or CHANGED.
                    source: r.get("status").and_then(opt),
                    restart: Some(false),
                    ..Setting::server(name, dremio_value(&r))
                };
                if secret(&setting.name) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(e) if unreadable(&e) => out.notes.push(format!(
            "No se pudieron leer las opciones de Dremio (sys.options): {e}"
        )),
        Err(e) => return Err(e),
    }
    Ok(())
}

/// A DataFusion value's kind, from its text.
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

async fn datafusion(s: &FlightSession, out: &mut ServerSettings) -> Result<()> {
    let read = match s.records("SHOW ALL VERBOSE").await {
        Err(e) if unreadable(&e) => s.records("SHOW ALL").await,
        r => r,
    };
    match read {
        Ok(rows) => {
            for r in rows {
                let Some(name) = r.get("name").and_then(opt) else {
                    continue;
                };
                let value = r.get("value").and_then(opt);
                let mut setting = Setting {
                    kind: value.as_deref().map(|v| guess_kind(v).to_string()),
                    category: Some("DataFusion".into()),
                    description: r.get("description").and_then(opt),
                    restart: Some(true),
                    ..Setting::server(name, value)
                };
                if secret(&setting.name) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(e) if unreadable(&e) => out.notes.push(format!(
            "No se pudo leer la configuración de DataFusion (SHOW ALL): {e}"
        )),
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(crate) async fn read(s: &mut FlightSession, database: Option<&str>) -> Result<ServerSettings> {
    if s.server.name.is_empty() {
        s.server = s.sql_info().await.unwrap_or_default();
    }
    let mut out = ServerSettings {
        version: s.server.version.clone(),
        edition: Some(s.server.name.clone()).filter(|n| !n.is_empty()),
        ..Default::default()
    };
    match sql_info(s).await {
        Ok(info) => out.settings = info,
        Err(e) if unreadable(&e) => out
            .notes
            .push(format!("El servidor no respondió GetSqlInfo completo: {e}")),
        Err(e) => return Err(e),
    }
    match s.server.engine() {
        Engine::DuckDb if s.server.is_sqlite() => out.notes.push(
            "Detrás del servidor hay SQLite: Flight SQL no expone sus PRAGMAs, solo lo que \
             informa GetSqlInfo. Para compararlos, conectate al archivo con la conexión SQLite."
                .into(),
        ),
        Engine::DuckDb => duckdb(s, database, &mut out).await?,
        Engine::Dremio => dremio(s, &mut out).await?,
        Engine::DataFusion => datafusion(s, &mut out).await?,
        Engine::Other => out.notes.push(
            "Flight SQL no tiene una forma estándar de leer la configuración del motor de \
             atrás: solo se compara lo que informa GetSqlInfo."
                .into(),
        ),
    }
    if out.version.is_empty() {
        out.notes
            .push("El servidor no informó su versión (GetSqlInfo).".into());
    }
    Ok(out)
}

/// The names `GetSqlInfo` gives: reported only.
fn is_sql_info(name: &str) -> bool {
    name.starts_with("FLIGHT_SQL_") || name.starts_with("SQL_")
}

/// The statements that give the engine behind the server `changes`, told
/// apart by their names (see the module's docs).
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut duck = SettingsChanges {
        database: changes.database.clone(),
        settings: Vec::new(),
        extensions: changes.extensions.clone(),
    };
    let mut dremio = Vec::new();
    let mut fixed = Vec::new();
    let mut datafusion = Vec::new();
    for c in &changes.settings {
        if c.scope == SCOPE_SERVER && is_sql_info(&c.name) {
            fixed.push(c.name.clone());
        } else if c.name.starts_with("datafusion.") {
            datafusion.push(c.name.clone());
        } else if c.scope == SCOPE_SERVER && c.name.contains('.') {
            dremio.push(c);
        } else {
            duck.settings.push(c.clone());
        }
    }
    let mut out = if duck.settings.is_empty() && duck.extensions.is_empty() {
        SyncScript::default()
    } else {
        duckdb_settings::script(&duck)?
    };
    for c in &dremio {
        let name = quote_ident(Quote::Double, &c.name);
        out.statements.push(match &c.value {
            Some(v) => {
                let bare =
                    v == "true" || v == "false" || (!v.is_empty() && v.parse::<f64>().is_ok());
                format!(
                    "ALTER SYSTEM SET {name} = {}",
                    if bare { v.clone() } else { quote(v) }
                )
            }
            None => format!("ALTER SYSTEM RESET {name}"),
        });
    }
    if !dremio.is_empty() {
        out.warnings.push(
            "Las opciones de Dremio (ALTER SYSTEM) valen para todo el clúster; en Dremio Cloud se \
             cambian desde su consola."
                .into(),
        );
    }
    if !fixed.is_empty() {
        out.warnings.push(format!(
            "Lo que informa GetSqlInfo no se cambia por SQL: quedó afuera: {}.",
            fixed.join(", ")
        ));
    }
    if !datafusion.is_empty() {
        out.warnings.push(format!(
            "Las opciones de DataFusion se fijan al arrancar el servidor (InfluxDB 3: \
             --datafusion-config o INFLUXDB3_DATAFUSION_CONFIG); un SET solo vale para una \
             sesión: quedaron afuera: {}.",
            datafusion.join(", ")
        ));
    }
    if changes
        .settings
        .iter()
        .any(|c| c.scope == SCOPE_DATABASE && c.name.contains('.'))
    {
        out.warnings
            .push("Las opciones de Dremio y DataFusion no tienen valores por base.".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;
    use serde_json::json;

    fn change(name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: None,
        }
    }

    #[test]
    fn script_by_engine() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change("threads", Some("4")),
                change("planner.slice_target", Some("10000")),
                change("store.json.all_text_mode", Some("true")),
                change("exec.queue.enable", None),
                change("planner.memory.query_max", Some("a'b")),
                change("datafusion.execution.batch_size", Some("4096")),
                change("FLIGHT_SQL_SERVER_READ_ONLY", Some("false")),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "SET GLOBAL threads = 4",
                "ALTER SYSTEM SET \"planner.slice_target\" = 10000",
                "ALTER SYSTEM SET \"store.json.all_text_mode\" = true",
                "ALTER SYSTEM RESET \"exec.queue.enable\"",
                "ALTER SYSTEM SET \"planner.memory.query_max\" = 'a''b'",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("datafusion.execution.batch_size"));
        assert!(has("FLIGHT_SQL_SERVER_READ_ONLY"));
        assert!(has("Dremio"));
        assert!(has("~/.duckdbrc"));
    }

    #[test]
    fn sql_info_values() {
        assert_eq!(
            info_name(SqlInfo::FlightSqlServerName as u32),
            "FLIGHT_SQL_SERVER_NAME"
        );
        assert_eq!(info_name(987_654), "SQL_INFO_987654");
        assert_eq!(
            info_value(&json!(true)),
            (Some("true".into()), Some("bool"))
        );
        assert_eq!(info_value(&json!(3)), (Some("3".into()), Some("integer")));
        assert_eq!(
            info_value(&json!(["a", "b"])),
            (Some("a,b".into()), Some("list"))
        );
        assert_eq!(
            info_value(&json!("[\"abort\",\"all\"]")),
            (Some("abort,all".into()), Some("list"))
        );
        assert_eq!(guess_kind("8192"), "integer");
        assert_eq!(dremio_kind("LONG"), Some("integer"));
        let r = json!({"name": "x", "kind": "BOOLEAN", "bool_val": true, "num_val": null});
        assert_eq!(
            dremio_value(r.as_object().unwrap()).as_deref(),
            Some("true")
        );
    }
}
