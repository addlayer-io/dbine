//! "Comparar configuración" (docs/config-compare.md) for the three APIs:
//!
//! - **InfluxDB 1 (InfluxQL):** `SHOW DIAGNOSTICS`' `config-*` sections
//!   (`influxdb.conf`, named `section.key`: `data.cache-max-memory-size`),
//!   the version and the build (`OSS`, `ENT`) from `/ping`.
//! - **InfluxDB 2 (Flux):** `GET /api/v2/config`, influxd's whole
//!   configuration (it needs an operator token), and the version from
//!   `/health`.
//! - **InfluxDB 3 (SQL):** `system.nodes`' `cli_params`, what was given to
//!   `influxdb3 serve` (flags or variables; the rest are defaults, and
//!   secrets come masked), `information_schema.df_settings` (the query
//!   engine's, DataFusion), and the processing engine's plugin files
//!   (`system.plugin_files`) as extensions.
//! - **Database:** what "Propiedades" shows (see [`crate::properties`]):
//!   the retention policies (v1), the bucket's retention (v2), the
//!   retention period (v3).
//!
//! The server's configuration is read at start in every version: the
//! script gives the lines for the configuration file or the variables,
//! as warnings, and changes only the database (the InfluxQL statements of
//! v1; for v2 and v3, the HTTP request, as "Propiedades" shows it).

use crate::properties::alter;
use crate::Api;
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{DatabaseProperties, FieldKind, Result, SyncScript};
use serde_json::Value as J;
use std::collections::BTreeMap;

fn text(v: &J) -> Option<String> {
    match v {
        J::Null => None,
        J::String(s) => Some(s.clone()),
        v => Some(v.to_string()),
    }
}

fn kind_of(v: &J) -> &'static str {
    match v {
        J::Bool(_) => "bool",
        J::Number(n) if n.is_i64() || n.is_u64() => "integer",
        J::Number(_) => "real",
        J::Array(_) => "list",
        J::String(s) if s == "true" || s == "false" => "bool",
        J::String(s) if s.parse::<i64>().is_ok() => "integer",
        _ => "string",
    }
}

/// Paths, addresses, ports and ids of this host.
fn host_specific(key: &str) -> bool {
    let k = key.rsplit('.').next().unwrap_or(key);
    [
        "dir",
        "path",
        "bind-address",
        "http-bind",
        "addr",
        "hostname",
        "tls-cert",
        "tls-key",
        "cert",
        "cacert",
        "capath",
        "client-key",
        "instance-id",
        "node-id",
        "pid-file",
        "cluster-id",
        "bucket",
        "serve-invocation-method",
        "nats-port",
        "certificate",
        "private-key",
    ]
    .iter()
    .any(|s| k == *s || k.ends_with(&format!("-{s}")) || k.starts_with(&format!("{s}-")))
}

/// Settings that hold a password, a token or a key.
fn secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    (k.contains("token") || k.contains("password") || k.contains("secret"))
        && !k.ends_with("secret-store")
        || k.ends_with("access-key")
        || k.ends_with("shared-secret")
}

/// Bytes and nanoseconds as the servers report them.
fn unit(key: &str, kind: &str) -> Option<&'static str> {
    let k = key.rsplit('.').next().unwrap_or(key);
    if kind != "integer" {
        return None;
    }
    if k.ends_with("-bytes")
        || k.ends_with("memory-size")
        || k.ends_with("log-file-size")
        || k == "max-body-size"
        || k.ends_with("throughput-burst")
        || k.ends_with("throughput")
    {
        Some("B")
    } else if k.ends_with("-timeout") || k.ends_with("-delay") {
        Some("ns")
    } else if k == "session-length" {
        Some("min")
    } else {
        None
    }
}

fn server_setting(name: String, v: &J, category: Option<String>, source: &str) -> Setting {
    let kind = kind_of(v);
    let mut s = Setting {
        category,
        kind: Some(kind.into()),
        unit: unit(&name, kind).map(str::to_string),
        source: Some(source.into()),
        restart: Some(true),
        host_specific: host_specific(&name),
        ..Setting::server(name, text(v))
    };
    if secret(&s.name) {
        s.seal();
    }
    s
}

/// A value the server hides (`*******`): its hash would be the same on
/// every server, so it isn't compared at all.
fn masked(v: &J) -> bool {
    v.as_str()
        .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c == '*'))
}

/// `influxdb.conf`'s section of a `SHOW DIAGNOSTICS` series.
fn v1_section(series: &str) -> Option<&str> {
    let section = series.strip_prefix("config")?;
    Some(match section.strip_prefix('-') {
        None if section.is_empty() => "",
        None => return None,
        Some("httpd") => "http",
        Some("cqs") => "continuous_queries",
        Some("precreator") => "shard-precreation",
        Some(s) => s,
    })
}

/// `SHOW DIAGNOSTICS`' results: the version (`build`) and the settings
/// of every `config-*` series.
pub(crate) fn v1_diagnostics(results: &[J]) -> (Option<String>, Vec<Setting>) {
    let mut version = None;
    let mut out = Vec::new();
    for series in results
        .iter()
        .filter_map(|r| r.get("series")?.as_array())
        .flatten()
    {
        let name = series.get("name").and_then(J::as_str).unwrap_or_default();
        let columns: Vec<&str> = series
            .get("columns")
            .and_then(J::as_array)
            .into_iter()
            .flatten()
            .filter_map(J::as_str)
            .collect();
        let Some(row) = series.pointer("/values/0").and_then(J::as_array) else {
            continue;
        };
        if name == "build" {
            version = columns
                .iter()
                .position(|c| *c == "Version")
                .and_then(|i| row.get(i))
                .and_then(text);
            continue;
        }
        let Some(section) = v1_section(name) else {
            continue;
        };
        for (c, v) in columns.iter().zip(row) {
            let key = if section.is_empty() {
                c.to_string()
            } else {
                format!("{section}.{c}")
            };
            let category = Some(if section.is_empty() {
                "(general)".to_string()
            } else {
                format!("[{section}]")
            });
            out.push(server_setting(key, v, category, "SHOW DIAGNOSTICS"));
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    (version, out)
}

/// `/api/v2/config`'s `config` object.
pub(crate) fn v2_config(v: &J) -> Vec<Setting> {
    let mut out: Vec<Setting> = v
        .get("config")
        .and_then(J::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let category = k.split('-').next().map(str::to_string);
            server_setting(k.clone(), v, category, "/api/v2/config")
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// `system.nodes`' `cli_params` (a JSON object as text), and the names of
/// the options the server hides (left out: see [`masked`]).
pub(crate) fn v3_cli_params(params: &str) -> (Vec<Setting>, Vec<String>) {
    let v: J = serde_json::from_str(params).unwrap_or_default();
    let mut hidden = Vec::new();
    let mut out: Vec<Setting> = Vec::new();
    for (k, v) in v.as_object().into_iter().flatten() {
        if masked(v) {
            hidden.push(k.clone());
            continue;
        }
        let category = Some("influxdb3 serve".to_string());
        out.push(server_setting(
            k.clone(),
            v,
            category,
            "system.nodes (cli_params)",
        ));
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    hidden.sort();
    (out, hidden)
}

/// `information_schema.df_settings` rows (name, value, description).
pub(crate) fn v3_datafusion(rows: &[BTreeMap<String, J>]) -> Vec<Setting> {
    let mut out: Vec<Setting> = rows
        .iter()
        .filter_map(|r| {
            let name = r.get("name").and_then(text)?;
            let value = r.get("value").cloned().unwrap_or(J::Null);
            let category = name.split('.').take(2).collect::<Vec<_>>().join(".");
            let mut s = server_setting(
                name,
                &value,
                Some(category),
                "information_schema.df_settings",
            );
            s.description = r
                .get("description")
                .and_then(text)
                .filter(|d| !d.is_empty());
            Some(s)
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The processing engine's plugin files (`system.plugin_files`).
pub(crate) fn v3_plugins(rows: &[BTreeMap<String, J>]) -> Vec<Extension> {
    let mut out: Vec<Extension> = rows
        .iter()
        .filter_map(|r| {
            let name = r
                .get("plugin_name")
                .and_then(text)
                .or_else(|| r.get("file_name").and_then(text))?;
            Some(Extension {
                scope: SCOPE_SERVER.into(),
                name,
                version: None,
                kind: "plugin".into(),
                status: None,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

/// "Propiedades"' values as database settings (the bucket's description
/// is text, not configuration).
pub(crate) fn database(p: &DatabaseProperties) -> Vec<Setting> {
    p.values
        .iter()
        .filter(|(k, _)| k.as_str() != "description")
        .map(|(k, v)| {
            let field = p.fields.iter().find(|f| f.key == k);
            let kind = match field.map(|f| &f.kind) {
                Some(FieldKind::Number) => "integer",
                Some(FieldKind::Bool) => "bool",
                _ => "string",
            };
            let value = match v.as_str() {
                "" if kind == "bool" => Some("false".to_string()),
                "" => None,
                v => Some(v.to_string()),
            };
            Setting {
                category: field.map(|f| f.group.to_string()).filter(|g| !g.is_empty()),
                kind: Some(kind.into()),
                description: field.map(|f| f.label.to_string()),
                source: Some("Propiedades".into()),
                restart: Some(false),
                ..Setting::database(k.clone(), value)
            }
        })
        .collect()
}

/// `KEY` of an environment variable from a setting's name.
fn env_key(name: &str) -> String {
    name.replace(['.', '-'], "_").to_ascii_uppercase()
}

/// `v` as one word of a POSIX shell: as it is when no shell reads any of
/// its characters specially, otherwise in single quotes (a `'` written as
/// `'\''`). The values come from another server or a snapshot, and the user
/// may paste the flags and variables into a terminal.
fn sh_quote(v: &str) -> String {
    if !v.is_empty()
        && v.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '@' | '+' | ':' | ',' | '.' | '/' | '_' | '-')
        })
    {
        return v.to_string();
    }
    format!("'{}'", v.replace('\'', r"'\''"))
}

/// An option's name: letters, digits, `.`, `_` and `-`, starting with a
/// letter or a digit.
fn flag_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Where a server setting goes, for the warning. `name` is a
/// [`flag_name`]; the flags and variables carry `value` as one shell word.
fn config_line(api: Api, name: &str, value: &str) -> String {
    let word = sh_quote(value);
    match api {
        Api::InfluxQl => match name.split_once('.') {
            Some((section, key)) => format!(
                "[{section}] {key} = {value} (o INFLUXDB_{}={word})",
                env_key(name)
            ),
            None => format!("{name} = {value} (o INFLUXDB_{}={word})", env_key(name)),
        },
        Api::Flux => format!("--{name}={word} (o INFLUXD_{}={word})", env_key(name)),
        Api::Sql => format!("--{name} {word} (o INFLUXDB3_{}={word})", env_key(name)),
    }
}

/// The statements and warnings that give the server and
/// `changes.database` the settings in `changes`.
pub(crate) fn script(api: Api, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut lines = Vec::new();
    let mut datafusion = Vec::new();
    let mut db_changes = BTreeMap::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope == SCOPE_DATABASE {
            match (&c.value, name) {
                (Some(v), _) => {
                    db_changes.insert(name.to_string(), v.clone());
                }
                // No retention: the data never expire.
                (None, "retention") => {
                    db_changes.insert(name.to_string(), String::new());
                }
                (None, _) => out.warnings.push(format!(
                    "«{name}» de la base no tiene un valor por omisión al que volver: quedó afuera."
                )),
            }
            continue;
        }
        // The options go into a command line: a name is never quoted.
        if !flag_name(name) {
            out.warnings
                .push(format!("«{name}» no es un nombre válido: quedó afuera."));
            continue;
        }
        let Some(value) = &c.value else {
            out.warnings.push(format!(
                "«{name}»: para volver al valor por omisión, sacalo de la configuración del \
                 servidor."
            ));
            continue;
        };
        // A line break would start another line of the configuration file.
        if value.chars().any(char::is_control) {
            out.warnings.push(format!(
                "El valor de «{name}» tiene caracteres de control: quedó afuera."
            ));
            continue;
        }
        if matches!(api, Api::Sql) && name.starts_with("datafusion.") {
            datafusion.push(format!("{name}:{value}"));
        } else {
            lines.push(config_line(api, name, value));
        }
    }
    if !datafusion.is_empty() {
        lines.push(format!(
            "--datafusion-config {0} (o INFLUXDB3_DATAFUSION_CONFIG={0})",
            sh_quote(&datafusion.join(","))
        ));
    }
    if !lines.is_empty() {
        let (what, file) = match api {
            Api::InfluxQl => ("influxd", "influxdb.conf"),
            Api::Flux => (
                "influxd",
                "su archivo de configuración (config.toml/yaml/json)",
            ),
            Api::Sql => ("influxdb3 serve", "sus opciones"),
        };
        out.warnings.push(format!(
            "InfluxDB lee su configuración al arrancar y no tiene un comando que la cambie: \
             se pone en {file} (o en las variables de entorno de {what}) y rige al reiniciar.\n{}",
            lines.join("\n")
        ));
    }
    if !db_changes.is_empty() {
        match changes.database.as_deref().filter(|d| !d.trim().is_empty()) {
            None => out
                .warnings
                .push("Hay opciones de la base y no se indicó cuál: quedaron afuera.".into()),
            Some(db) => {
                // A value it refuses leaves only itself out.
                let mut ok = BTreeMap::new();
                for (k, v) in db_changes {
                    match alter(api, db, &BTreeMap::from([(k.clone(), v.clone())])) {
                        Ok(_) => {
                            ok.insert(k, v);
                        }
                        Err(e) => out.warnings.push(format!("«{k}»: {e}: quedó afuera.")),
                    }
                }
                let statements = alter(api, db, &ok)?;
                if !statements.is_empty() && !matches!(api, Api::InfluxQl) {
                    out.warnings.push(
                        "InfluxDB 2 y 3 cambian la base por su API HTTP, no con una consulta: el \
                         script es el pedido (método, ruta y cuerpo JSON) que hace «Propiedades»."
                            .into(),
                    );
                }
                out.statements.extend(statements);
            }
        }
    }
    if !changes.extensions.is_empty() {
        out.warnings.push(match api {
            Api::Sql => "Los plugins del motor de procesamiento son archivos .py en el \
                         --plugin-dir del servidor (o se suben con influxdb3 create trigger): \
                         quedaron afuera."
                .into(),
            Api::InfluxQl | Api::Flux => {
                "InfluxDB no tiene extensiones que instalar: quedaron afuera.".into()
            }
        });
    }
    Ok(out)
}

/// Builds InfluxDB 1's answer.
pub(crate) fn v1(
    version: Option<String>,
    build: Option<String>,
    diagnostics: Result<Vec<J>>,
    database: Option<Result<DatabaseProperties>>,
) -> ServerSettings {
    let mut out = ServerSettings {
        version: version.unwrap_or_default(),
        edition: build.map(|b| match b.as_str() {
            "OSS" => "InfluxDB OSS".to_string(),
            "ENT" => "InfluxDB Enterprise".to_string(),
            b => format!("InfluxDB {b}"),
        }),
        ..Default::default()
    };
    match diagnostics {
        Ok(results) => {
            let (v, settings) = v1_diagnostics(&results);
            if out.version.is_empty() {
                out.version = v.unwrap_or_default();
            }
            out.settings = settings;
        }
        Err(e) => out.notes.push(format!(
            "No se pudo leer SHOW DIAGNOSTICS (necesita un usuario administrador): {e}"
        )),
    }
    add_database(&mut out, database);
    out
}

/// Builds InfluxDB 2's answer.
pub(crate) fn v2(
    version: String,
    config: Result<J>,
    database: Option<Result<DatabaseProperties>>,
) -> ServerSettings {
    let mut out = ServerSettings {
        version,
        edition: Some("InfluxDB OSS 2".into()),
        ..Default::default()
    };
    match config {
        Ok(v) => out.settings = v2_config(&v),
        Err(e) => out.notes.push(format!(
            "No se pudo leer /api/v2/config (necesita un token de operador; InfluxDB Cloud no lo \
             tiene): {e}"
        )),
    }
    add_database(&mut out, database);
    out
}

fn add_database(out: &mut ServerSettings, database: Option<Result<DatabaseProperties>>) {
    match database {
        Some(Ok(p)) => out.settings.extend(self::database(&p)),
        Some(Err(e)) => out
            .notes
            .push(format!("No se pudieron leer las opciones de la base: {e}")),
        None => {}
    }
}

/// What InfluxDB 3 answered, to build its settings.
pub(crate) struct V3Facts {
    pub product: Option<String>,
    pub version: String,
    pub nodes: Result<Vec<BTreeMap<String, J>>>,
    pub datafusion: Result<Vec<BTreeMap<String, J>>>,
    pub plugins: Result<Vec<BTreeMap<String, J>>>,
    pub database: Option<Result<DatabaseProperties>>,
}

/// Builds InfluxDB 3's answer.
pub(crate) fn v3(f: V3Facts) -> ServerSettings {
    let mut out = ServerSettings {
        version: f.version,
        edition: f.product,
        ..Default::default()
    };
    match f.nodes {
        Ok(nodes) => {
            if let Some(n) = nodes.first() {
                let params = n.get("cli_params").and_then(text).unwrap_or_default();
                let (settings, hidden) = v3_cli_params(&params);
                out.settings = settings;
                if !hidden.is_empty() {
                    out.notes.push(format!(
                        "InfluxDB 3 oculta el valor de estas opciones, así que no se comparan: {}.",
                        hidden.join(", ")
                    ));
                }
            }
            if nodes.len() > 1 {
                out.notes.push(format!(
                    "El clúster tiene {} nodos: se muestran las opciones del primero ({}).",
                    nodes.len(),
                    nodes[0].get("node_id").and_then(text).unwrap_or_default()
                ));
            }
            out.notes.push(
                "InfluxDB 3 solo informa las opciones que se le dieron a influxdb3 serve: las que \
                 no figuran están en su valor por omisión, y las secretas vienen ocultas."
                    .into(),
            );
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer las opciones del servidor (system.nodes): {e}"
        )),
    }
    match f.datafusion {
        Ok(rows) => out.settings.extend(v3_datafusion(&rows)),
        Err(e) => out.notes.push(format!(
            "No se pudo leer la configuración de DataFusion: {e}"
        )),
    }
    match f.plugins {
        Ok(rows) => out.extensions = v3_plugins(&rows),
        Err(e) => out
            .notes
            .push(format!("No se pudieron leer los plugins: {e}")),
    }
    add_database(&mut out, f.database);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;
    use dbine_driver::{Error, Field};
    use serde_json::json;

    fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: None,
        }
    }

    fn get<'a>(s: &'a [Setting], n: &str) -> &'a Setting {
        s.iter()
            .find(|x| x.name == n)
            .unwrap_or_else(|| panic!("{n} missing"))
    }

    #[test]
    fn v1_diagnostics_sections() {
        let results = vec![json!({"statement_id": 0, "series": [
            {"name": "build", "columns": ["Branch", "Version"], "values": [["1.8", "1.8.10"]]},
            {"name": "config", "columns": ["bind-address", "reporting-disabled"], "values": [["127.0.0.1:8088", false]]},
            {"name": "config-data", "columns": ["cache-max-memory-size", "dir", "wal-fsync-delay", "max-series-per-database"],
             "values": [[1073741824, "/var/lib/influxdb/data", "0s", 1000000]]},
            {"name": "config-httpd", "columns": ["bind-address", "shared-secret"], "values": [[":8086", "abc"]]},
            {"name": "config-cqs", "columns": ["enabled"], "values": [[true]]},
            {"name": "network", "columns": ["hostname"], "values": [["h1"]]},
        ]})];
        let s = v1(
            None,
            Some("OSS".into()),
            Ok(results),
            Some(Err(Error::Query("x".into()))),
        );
        assert_eq!(s.version, "1.8.10");
        assert_eq!(s.edition.as_deref(), Some("InfluxDB OSS"));
        let cache = get(&s.settings, "data.cache-max-memory-size");
        assert_eq!(cache.unit.as_deref(), Some("B"));
        assert_eq!(cache.category.as_deref(), Some("[data]"));
        assert_eq!(cache.restart, Some(true));
        assert!(get(&s.settings, "data.dir").host_specific);
        assert!(get(&s.settings, "bind-address").host_specific);
        assert!(get(&s.settings, "http.bind-address").host_specific);
        assert_eq!(
            get(&s.settings, "continuous_queries.enabled")
                .kind
                .as_deref(),
            Some("bool")
        );
        assert_eq!(get(&s.settings, "http.shared-secret").value, None);
        assert!(!s.settings.iter().any(|x| x.name.contains("hostname")));
        assert!(!s.notes.is_empty());
    }

    #[test]
    fn v2_and_v3_settings() {
        let s = v2_config(&json!({"config": {
            "log-level": "info", "http-idle-timeout": 180000000000_u64, "bolt-path": "/x",
            "storage-cache-max-memory-size": 1073741824, "vault-token": "s3cr3t",
            "secret-store": "bolt", "session-length": 60,
        }}));
        assert_eq!(get(&s, "http-idle-timeout").unit.as_deref(), Some("ns"));
        assert_eq!(
            get(&s, "storage-cache-max-memory-size").unit.as_deref(),
            Some("B")
        );
        assert_eq!(get(&s, "session-length").unit.as_deref(), Some("min"));
        assert!(get(&s, "bolt-path").host_specific);
        assert_eq!(get(&s, "vault-token").value, None);
        assert_eq!(get(&s, "secret-store").value.as_deref(), Some("bolt"));
        assert_eq!(get(&s, "log-level").category.as_deref(), Some("log"));

        let (p, hidden) = v3_cli_params(
            r#"{"log-filter":"info","without-auth":"*******","data-dir":"/d","node-id":"n1","gen1-duration":"10m"}"#,
        );
        // A hidden value isn't compared: its hash would match any server's.
        assert!(!p.iter().any(|s| s.name == "without-auth"));
        assert_eq!(hidden, ["without-auth"]);
        assert!(get(&p, "data-dir").host_specific && get(&p, "node-id").host_specific);
        assert_eq!(get(&p, "gen1-duration").value.as_deref(), Some("10m"));
        let row = |n: &str, v: J, d: &str| -> BTreeMap<String, J> {
            [
                ("name".into(), json!(n)),
                ("value".into(), v),
                ("description".into(), json!(d)),
            ]
            .into()
        };
        let df = v3_datafusion(&[
            row(
                "datafusion.execution.batch_size",
                json!("8192"),
                "Rows per batch",
            ),
            row("datafusion.catalog.format", J::Null, ""),
        ]);
        let b = get(&df, "datafusion.execution.batch_size");
        assert_eq!(b.kind.as_deref(), Some("integer"));
        assert_eq!(b.category.as_deref(), Some("datafusion.execution"));
        assert_eq!(b.description.as_deref(), Some("Rows per batch"));
        assert_eq!(get(&df, "datafusion.catalog.format").value, None);
        let ext = v3_plugins(&[[("plugin_name".to_string(), json!("downsample.py"))].into()]);
        assert_eq!(ext[0].name, "downsample.py");
    }

    #[test]
    fn database_from_properties() {
        let p = DatabaseProperties {
            fields: vec![
                Field::new(
                    "rp:autogen:replication",
                    "autogen: réplicas",
                    FieldKind::Number,
                ),
                Field::new(
                    "rp:autogen:default",
                    "autogen: predeterminada",
                    FieldKind::Bool,
                ),
            ],
            values: [
                ("rp:autogen:duration".to_string(), "INF".to_string()),
                ("rp:autogen:replication".to_string(), "1".to_string()),
                ("rp:autogen:default".to_string(), String::new()),
                ("description".to_string(), "x".to_string()),
            ]
            .into(),
            info: vec![],
            choices: vec![],
            warnings: BTreeMap::new(),
        };
        let s = database(&p);
        assert_eq!(s.len(), 3);
        assert_eq!(
            get(&s, "rp:autogen:replication").kind.as_deref(),
            Some("integer")
        );
        assert_eq!(
            get(&s, "rp:autogen:default").value.as_deref(),
            Some("false")
        );
        assert!(s.iter().all(|x| x.scope == SCOPE_DATABASE && !x.read_only));
    }

    #[test]
    fn start_options_are_safe_to_paste() {
        let hostile = "x'; touch /tmp/p; echo '";
        let script_of = |api: Api, settings: Vec<SettingChange>| {
            script(
                api,
                &SettingsChanges {
                    database: None,
                    settings,
                    extensions: vec![],
                },
            )
            .unwrap()
            .warnings
            .join("\n")
        };
        let v2 = script_of(
            Api::Flux,
            vec![
                change(SCOPE_SERVER, "log-level", Some(hostile)),
                change(SCOPE_SERVER, "engine-path", Some("$(id)")),
                change(SCOPE_SERVER, "x;touch /tmp/p", Some("1")),
                change(SCOPE_SERVER, "-x", Some("1")),
                change(SCOPE_SERVER, "bolt-path", Some("a\nb")),
            ],
        );
        assert!(
            v2.contains(
                r"--log-level='x'\''; touch /tmp/p; echo '\''' (o INFLUXD_LOG_LEVEL='x'\''; touch /tmp/p; echo '\''')"
            ),
            "{v2}"
        );
        assert!(
            v2.contains("--engine-path='$(id)' (o INFLUXD_ENGINE_PATH='$(id)')"),
            "{v2}"
        );
        assert!(
            v2.contains("«x;touch /tmp/p» no es un nombre válido: quedó afuera."),
            "{v2}"
        );
        assert!(
            v2.contains("«-x» no es un nombre válido: quedó afuera."),
            "{v2}"
        );
        assert!(!v2.contains("--x;") && !v2.contains("---x"), "{v2}");
        assert!(
            v2.contains("El valor de «bolt-path» tiene caracteres de control: quedó afuera."),
            "{v2}"
        );
        assert!(!v2.contains("--bolt-path"), "{v2}");

        let v3 = script_of(
            Api::Sql,
            vec![
                change(SCOPE_SERVER, "gen1-duration", Some("$(id)")),
                change(
                    SCOPE_SERVER,
                    "datafusion.execution.batch_size",
                    Some("$(id)"),
                ),
                change(SCOPE_SERVER, "datafusion.x\"$(id)\"", Some("1")),
            ],
        );
        assert!(
            v3.contains("--gen1-duration '$(id)' (o INFLUXDB3_GEN1_DURATION='$(id)')"),
            "{v3}"
        );
        assert!(
            v3.contains(
                "--datafusion-config 'datafusion.execution.batch_size:$(id)' \
                 (o INFLUXDB3_DATAFUSION_CONFIG='datafusion.execution.batch_size:$(id)')"
            ),
            "{v3}"
        );
        assert!(
            v3.contains("«datafusion.x\"$(id)\"» no es un nombre válido: quedó afuera."),
            "{v3}"
        );

        let v1 = script_of(
            Api::InfluxQl,
            vec![change(SCOPE_SERVER, "data.dir", Some(hostile))],
        );
        assert!(
            v1.contains(r"(o INFLUXDB_DATA_DIR='x'\''; touch /tmp/p; echo '\''')"),
            "{v1}"
        );
    }

    #[test]
    fn scripts_per_api() {
        let v1 = script(
            Api::InfluxQl,
            &SettingsChanges {
                database: Some("telegraf".into()),
                settings: vec![
                    change(SCOPE_SERVER, "data.cache-max-memory-size", Some("2g")),
                    change(SCOPE_SERVER, "reporting-disabled", Some("true")),
                    change(SCOPE_SERVER, "data.wal-fsync-delay", None),
                    change(SCOPE_DATABASE, "rp:autogen:duration", Some("30d")),
                    change(SCOPE_DATABASE, "rp:autogen:replication", Some("2")),
                    change(SCOPE_DATABASE, "rp:old:default", Some("false")),
                    change(SCOPE_DATABASE, "rp:old:duration", None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            v1.statements,
            vec!["ALTER RETENTION POLICY \"autogen\" ON \"telegraf\" DURATION 30d REPLICATION 2"]
        );
        let has = |s: &SyncScript, t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has(
            &v1,
            "[data] cache-max-memory-size = 2g (o INFLUXDB_DATA_CACHE_MAX_MEMORY_SIZE=2g)"
        ));
        assert!(has(
            &v1,
            "reporting-disabled = true (o INFLUXDB_REPORTING_DISABLED=true)"
        ));
        assert!(has(&v1, "«data.wal-fsync-delay»"));
        assert!(has(&v1, "«rp:old:default»"));
        assert!(has(&v1, "«rp:old:duration»"));

        let v2 = script(
            Api::Flux,
            &SettingsChanges {
                database: Some("b".into()),
                settings: vec![
                    change(SCOPE_SERVER, "log-level", Some("debug")),
                    change(SCOPE_DATABASE, "retention", None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(v2.statements.len(), 1);
        assert!(v2.statements[0].starts_with("PATCH /api/v2/buckets/"));
        assert!(v2.statements[0].contains("\"everySeconds\":0"));
        assert!(has(&v2, "--log-level=debug (o INFLUXD_LOG_LEVEL=debug)"));
        assert!(has(&v2, "API HTTP"));

        let v3 = script(
            Api::Sql,
            &SettingsChanges {
                database: Some("db".into()),
                settings: vec![
                    change(SCOPE_SERVER, "gen1-duration", Some("1m")),
                    change(
                        SCOPE_SERVER,
                        "datafusion.execution.batch_size",
                        Some("4096"),
                    ),
                    change(
                        SCOPE_SERVER,
                        "datafusion.execution.target_partitions",
                        Some("4"),
                    ),
                    change(SCOPE_DATABASE, "retention", Some("7d")),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(v3.statements.len(), 1);
        assert!(v3.statements[0].starts_with("PUT /api/v3/configure/database"));
        assert!(has(
            &v3,
            "--gen1-duration 1m (o INFLUXDB3_GEN1_DURATION=1m)"
        ));
        assert!(has(
            &v3,
            "--datafusion-config datafusion.execution.batch_size:4096,datafusion.execution.target_partitions:4 \
             (o INFLUXDB3_DATAFUSION_CONFIG=datafusion.execution.batch_size:4096,datafusion.execution.target_partitions:4)"
        ));
    }

    #[test]
    fn shell_words() {
        assert_eq!(sh_quote("10m"), "10m");
        assert_eq!(sh_quote("/var/lib/influxdb"), "/var/lib/influxdb");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("\"x\""), "'\"x\"'");
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
        assert!(flag_name("data.cache-max-memory-size") && flag_name("gen1-duration"));
        assert!(flag_name("continuous_queries.enabled"));
        assert!(!flag_name("-x") && !flag_name("a=b") && !flag_name("a b") && !flag_name(""));
    }
}
