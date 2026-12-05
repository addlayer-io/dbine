//! "Comparar configuración" (docs/config-compare.md) for DuckDB. Only
//! `dbine_driver` is used here: the Flight SQL driver includes this file for
//! the DuckDB behind GizmoSQL.
//!
//! - **Server** (the DuckDB instance): every row of `duckdb_settings()` with
//!   its description, input type and scope. `GLOBAL` settings are the
//!   instance's; `LOCAL` ones exist only per connection (`schema`,
//!   `search_path`, the progress bar…), so they are this connection's and
//!   marked host-specific. DuckDB reports no default and no source.
//! - **Database:** what `duckdb_databases()` says of the attached database
//!   asked: its type, encryption and the options it was attached with
//!   (all fixed when it's attached).
//! - **Extensions:** `duckdb_extensions()`'s installed or loaded ones, with
//!   their version (a statically linked one is DuckDB's own version).
//! - **Script:** `SET GLOBAL` / `RESET GLOBAL` (`SET SESSION` for the
//!   per-connection ones), `INSTALL` + `LOAD`, `UPDATE EXTENSIONS`.
//!
//! DuckDB keeps none of it in the database file: a `SET GLOBAL` lasts while
//! the instance is open, and the scripts say so.

use dbine_driver::settings::{
    quote, Extension, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Result, SyncScript};

/// The version, its build and its code name.
pub const VERSION_SQL: &str = "SELECT library_version, source_id, codename FROM pragma_version()";

/// Every setting: name, value, description, input type, scope (DuckDB 1.1+).
pub const SETTINGS_SQL: &str =
    "SELECT name, value, description, input_type, scope FROM duckdb_settings() ORDER BY name";

/// [`SETTINGS_SQL`] for DuckDB 1.0 and older, which have no `scope`.
pub const SETTINGS_SQL_OLD: &str =
    "SELECT name, value, description, input_type, NULL FROM duckdb_settings() ORDER BY name";

/// Installed or loaded extensions: name, loaded, version, install mode.
pub const EXTENSIONS_SQL: &str = "SELECT extension_name, loaded::VARCHAR, extension_version, \
     install_mode FROM duckdb_extensions() WHERE installed OR loaded ORDER BY 1";

/// [`EXTENSIONS_SQL`] for DuckDB 0.10 and older (no version or install mode).
pub const EXTENSIONS_SQL_OLD: &str = "SELECT extension_name, loaded::VARCHAR, NULL, NULL \
     FROM duckdb_extensions() WHERE installed OR loaded ORDER BY 1";

/// The attached database `name`: type, encrypted, cipher, its ATTACH
/// options (DuckDB 1.4+; older ones have no `encrypted` or `options`).
pub fn database_sql(name: &str) -> String {
    format!(
        "SELECT type, encrypted::VARCHAR, cipher, CAST(options AS VARCHAR) \
         FROM duckdb_databases() WHERE database_name = {}",
        quote(name)
    )
}

/// Settings that only take effect when the database is opened again.
const RESTART: &[&str] = &[
    "access_mode",
    "allow_unsigned_extensions",
    "allow_community_extensions",
    "duckdb_api",
];

/// Settings DuckDB never lets change (compiled in).
const READ_ONLY: &[&str] = &["standard_vector_size"];

/// Paths of this machine and what the client (not the instance) chose: the
/// time zone of the client's system, the API it opened DuckDB with, its
/// read-only mode, its user agent.
const HOST_SPECIFIC: &[&str] = &[
    "TimeZone",
    "home_directory",
    "temp_directory",
    "secret_directory",
    "extension_directory",
    "extension_directories",
    "extension_repository_directory",
    "log_query_path",
    "allowed_directories",
    "allowed_paths",
    "file_search_path",
    "duckdb_api",
    "custom_user_agent",
    "access_mode",
];

/// Settings that may hold a password, a key or a token.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "password"
        || n.contains("password")
        || n.contains("passphrase")
        || n.contains("secret_access_key")
        || n.contains("connection_string")
        || n.contains("account_key")
        || n.contains("api_key")
        || n.ends_with("_token")
        || n.ends_with("encryption_key")
}

/// `duckdb_settings().input_type` as the contract's kind.
fn kind(input_type: &str) -> Option<String> {
    let t = input_type.trim().to_ascii_uppercase();
    Some(
        match t.as_str() {
            "BOOLEAN" => "bool",
            "TINYINT" | "SMALLINT" | "INTEGER" | "BIGINT" | "HUGEINT" | "UTINYINT"
            | "USMALLINT" | "UINTEGER" | "UBIGINT" | "UHUGEINT" => "integer",
            "FLOAT" | "DOUBLE" => "real",
            "VARCHAR" => "string",
            _ if t.ends_with("[]") => "list",
            _ if t.is_empty() => return None,
            _ => "string",
        }
        .into(),
    )
}

/// A `LOCAL` setting: one connection's, never the instance's.
fn local(scope: Option<&str>) -> bool {
    scope.is_some_and(|s| s.eq_ignore_ascii_case("LOCAL"))
}

/// One row of [`SETTINGS_SQL`].
pub fn setting(row: &[Option<String>]) -> Option<Setting> {
    let cell = |i: usize| row.get(i).cloned().flatten();
    let name = cell(0)?;
    let scope = cell(4);
    let per_connection = local(scope.as_deref());
    let restart = RESTART.contains(&name.as_str());
    let read_only = READ_ONLY.contains(&name.as_str());
    let mut s = Setting {
        kind: cell(3).as_deref().and_then(kind),
        description: cell(2),
        category: per_connection.then(|| "Por conexión (LOCAL)".to_string()),
        restart: if read_only { None } else { Some(restart) },
        read_only,
        host_specific: per_connection || HOST_SPECIFIC.contains(&name.as_str()),
        ..Setting::server(name, cell(1))
    };
    if secret(&s.name) {
        s.seal();
    }
    Some(s)
}

/// One row of [`EXTENSIONS_SQL`].
pub fn extension(row: &[Option<String>]) -> Option<Extension> {
    let cell = |i: usize| row.get(i).cloned().flatten().filter(|v| !v.is_empty());
    let name = cell(0)?;
    let loaded = cell(1).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let status = match cell(3).as_deref() {
        Some("STATICALLY_LINKED") => "BUILT-IN",
        _ if loaded => "LOADED",
        _ => "INSTALLED",
    };
    Some(Extension {
        scope: SCOPE_SERVER.into(),
        name,
        version: cell(2),
        kind: "extension".into(),
        status: Some(status.into()),
    })
}

/// The row of [`database_sql`] as settings of the database: all fixed when
/// it's attached (`ATTACH … (TYPE …, ENCRYPTION_KEY …)`), so read-only.
pub fn database(row: &[Option<String>]) -> Vec<Setting> {
    let cell = |i: usize| row.get(i).cloned().flatten();
    let fixed = |name: &str, value: Option<String>, kind: &str| Setting {
        kind: Some(kind.into()),
        category: Some("ATTACH".into()),
        source: Some("ATTACH".into()),
        read_only: true,
        ..Setting::database(name, value)
    };
    let mut out = vec![
        fixed("type", cell(0), "string"),
        fixed("encrypted", cell(1), "bool"),
    ];
    if let Some(c) = cell(2).filter(|c| !c.is_empty()) {
        out.push(fixed("cipher", Some(c), "string"));
    }
    for (k, v) in map_entries(cell(3).as_deref().unwrap_or("")) {
        let mut s = fixed(&k, Some(v), "string");
        s.kind = None;
        if secret(&k) {
            s.seal();
        }
        out.push(s);
    }
    out
}

/// The entries of a MAP cast to text: `{a=1, b=x}`.
fn map_entries(text: &str) -> Vec<(String, String)> {
    let inner = text.trim().trim_start_matches('{').trim_end_matches('}');
    inner
        .split(", ")
        .filter_map(|e| {
            let (k, v) = e.split_once('=')?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_string(), v.trim().to_string()))
        })
        .collect()
}

/// `v2.0.0` from [`VERSION_SQL`]'s row; the build goes in parentheses.
pub fn version(row: &[Option<String>]) -> String {
    let cell = |i: usize| row.get(i).cloned().flatten().filter(|v| !v.is_empty());
    match (cell(0), cell(1)) {
        (Some(v), Some(build)) => format!("{v} ({build})"),
        (Some(v), None) => v,
        _ => String::new(),
    }
}

/// Settings that exist only per connection (`SET GLOBAL` refuses them),
/// as DuckDB 2.0 lists them with scope `LOCAL`.
const LOCAL_ONLY: &[&str] = &[
    "active_grammar_extensions",
    "current_dialect",
    "enable_profiling",
    "enable_progress_bar",
    "enable_progress_bar_print",
    "max_streaming_buffer_size",
    "operator_memory_limit",
    "profile_output",
    "profiling_coverage",
    "profiling_output",
    "profiling_renderer_settings",
    "profiling_mode",
    "progress_bar_time",
    "schema",
    "search_path",
    "streaming_buffer_size",
    "tracked_metrics",
];

/// A name as it goes in `SET`: bare when DuckDB reads it as is.
fn name_sql(name: &str) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        name.to_string()
    } else {
        quote_ident(Quote::Double, name)
    }
}

/// A value for `SET … =`: numbers and booleans bare, the rest quoted (DuckDB
/// casts the text to the setting's type, lists included).
fn value_sql(value: &str) -> String {
    let v = value.trim();
    let number = !v.is_empty()
        && v.parse::<f64>().is_ok()
        && v.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-'));
    if number || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
        v.to_string()
    } else {
        quote(value)
    }
}

/// The statements that give the instance `changes`.
pub fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut restart = Vec::new();
    let mut session = Vec::new();
    let mut any_global = false;
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                if READ_ONLY.contains(&name) {
                    out.warnings.push(format!(
                        "«{name}» se fija al compilar DuckDB: no se puede cambiar, quedó afuera."
                    ));
                    continue;
                }
                if c.restart == Some(true) || RESTART.contains(&name) {
                    restart.push(name.to_string());
                    continue;
                }
                let per_connection = LOCAL_ONLY.contains(&name);
                let level = if per_connection { "SESSION" } else { "GLOBAL" };
                out.statements.push(match &c.value {
                    Some(v) => format!("SET {level} {} = {}", name_sql(name), value_sql(v)),
                    None => format!("RESET {level} {}", name_sql(name)),
                });
                if per_connection {
                    session.push(name.to_string());
                } else {
                    any_global = true;
                }
            }
            SCOPE_DATABASE => out.warnings.push(format!(
                "«{name}» se fija al adjuntar la base (ATTACH … ({name} …)): no se cambia con \
                 un SET, quedó afuera."
            )),
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "DuckDB no deja cambiarlas con la base abierta, así que quedaron afuera: hay que \
             fijarlas al abrirla (en la configuración de la conexión o de la aplicación): {}.",
            restart.join(", ")
        ));
    }
    if !session.is_empty() {
        out.warnings.push(format!(
            "Solo valen para la conexión que corra el script (DuckDB no las tiene por \
             instancia): {}.",
            session.join(", ")
        ));
    }
    if any_global {
        out.warnings.push(
            "SET GLOBAL vale mientras la instancia de DuckDB esté abierta: DuckDB no guarda la \
             configuración en el archivo. Quien abra la base tiene que volver a fijarla \
             (la CLI lee ~/.duckdbrc)."
                .into(),
        );
    }
    for e in &changes.extensions {
        let name = name_sql(&e.name);
        match e.action.as_str() {
            EXTENSION_INSTALL => {
                out.statements.push(format!("INSTALL {name}"));
                out.statements.push(format!("LOAD {name}"));
            }
            EXTENSION_UPDATE => out.statements.push(format!("UPDATE EXTENSIONS ({name})")),
            EXTENSION_REMOVE => out.warnings.push(format!(
                "DuckDB no tiene una sentencia para desinstalar «{}»: se borra su archivo \
                 .duckdb_extension de la carpeta de extensiones (~/.duckdb/extensions); si está \
                 cargada, sigue cargada hasta cerrar la base.",
                e.name
            )),
            other => out.warnings.push(format!(
                "Extensión «{}»: acción «{other}» desconocida: quedó afuera.",
                e.name
            )),
        }
    }
    if changes
        .extensions
        .iter()
        .any(|e| matches!(e.action.as_str(), EXTENSION_INSTALL | EXTENSION_UPDATE))
    {
        out.warnings.push(
            "INSTALL y UPDATE EXTENSIONS bajan la versión de cada extensión que corresponde a la \
             versión de DuckDB del destino, que puede no ser la del origen; las que vienen \
             incluidas (BUILT-IN) no se instalan."
                .into(),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

    fn row(cells: &[Option<&str>]) -> Vec<Option<String>> {
        cells.iter().map(|c| c.map(str::to_string)).collect()
    }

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
    fn rows_become_settings() {
        let s = setting(&row(&[
            Some("threads"),
            Some("8"),
            Some("The number of total threads"),
            Some("BIGINT"),
            Some("GLOBAL"),
        ]))
        .unwrap();
        assert_eq!(s.scope, SCOPE_SERVER);
        assert_eq!(s.kind.as_deref(), Some("integer"));
        assert_eq!(s.restart, Some(false));
        assert!(!s.host_specific && !s.read_only);

        let s = setting(&row(&[
            Some("schema"),
            Some("main"),
            None,
            Some("VARCHAR"),
            Some("LOCAL"),
        ]))
        .unwrap();
        assert!(s.host_specific);

        let s = setting(&row(&[
            Some("http_proxy_password"),
            Some("hunter2"),
            None,
            Some("VARCHAR"),
            Some("GLOBAL"),
        ]))
        .unwrap();
        assert_eq!(s.value, None);
        assert_eq!(s.hash.as_deref().map(str::len), Some(64));
        assert!(!secret("secret_directory"));
        assert!(!secret("allow_persistent_secrets"));

        let s = setting(&row(&[
            Some("standard_vector_size"),
            Some("2048"),
            None,
            Some("UBIGINT"),
            Some("GLOBAL"),
        ]))
        .unwrap();
        assert!(s.read_only);
        assert_eq!(kind("VARCHAR[]").as_deref(), Some("list"));
        assert_eq!(kind("DOUBLE").as_deref(), Some("real"));
    }

    #[test]
    fn extensions_and_database_rows() {
        let e = extension(&row(&[
            Some("json"),
            Some("true"),
            Some("v2.0.0"),
            Some("STATICALLY_LINKED"),
        ]))
        .unwrap();
        assert_eq!(e.status.as_deref(), Some("BUILT-IN"));
        let e = extension(&row(&[
            Some("httpfs"),
            Some("false"),
            Some("77392a7207"),
            Some("REPOSITORY"),
        ]))
        .unwrap();
        assert_eq!(e.status.as_deref(), Some("INSTALLED"));
        assert_eq!(e.version.as_deref(), Some("77392a7207"));

        let db = database(&row(&[
            Some("duckdb"),
            Some("true"),
            Some("GCM"),
            Some("{row_group_size=122880, encryption_key=abc}"),
        ]));
        let get = |n: &str| db.iter().find(|s| s.name == n).unwrap();
        assert!(db.iter().all(|s| s.read_only && s.scope == SCOPE_DATABASE));
        assert_eq!(get("row_group_size").value.as_deref(), Some("122880"));
        assert_eq!(get("encryption_key").value, None);
        assert!(get("encryption_key").hash.is_some());
        assert_eq!(
            version(&row(&[Some("v2.0.0"), Some("d54cbbe3df"), None])),
            "v2.0.0 (d54cbbe3df)"
        );
    }

    #[test]
    fn settings_script() {
        let s = script(&SettingsChanges {
            database: Some("memory".into()),
            settings: vec![
                change("threads", Some("4")),
                change("memory_limit", Some("8.0 GiB")),
                change("TimeZone", None),
                change("preserve_insertion_order", Some("false")),
                change("allowed_directories", Some("[/data, /tmp]")),
                change("search_path", Some("main,other")),
                change("access_mode", Some("READ_ONLY")),
                change("standard_vector_size", Some("1024")),
                SettingChange {
                    scope: SCOPE_DATABASE.into(),
                    ..change("row_group_size", Some("1"))
                },
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "SET GLOBAL threads = 4",
                "SET GLOBAL memory_limit = '8.0 GiB'",
                "RESET GLOBAL TimeZone",
                "SET GLOBAL preserve_insertion_order = false",
                "SET GLOBAL allowed_directories = '[/data, /tmp]'",
                "SET SESSION search_path = 'main,other'",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("al abrirla"), "{:?}", s.warnings);
        assert!(has("access_mode"));
        assert!(has("standard_vector_size"));
        assert!(has("row_group_size"));
        assert!(has("search_path"));
        assert!(has("~/.duckdbrc"));
    }

    #[test]
    fn extension_script() {
        let ext = |name: &str, action: &str| ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: "extension".into(),
            version: Some("v1".into()),
            action: action.into(),
        };
        let s = script(&SettingsChanges {
            extensions: vec![
                ext("spatial", EXTENSION_INSTALL),
                ext("httpfs", EXTENSION_UPDATE),
                ext("excel", EXTENSION_REMOVE),
                ext("odd-name", "rename"),
            ],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "INSTALL spatial",
                "LOAD spatial",
                "UPDATE EXTENSIONS (httpfs)",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("«excel»"));
        assert!(has("«odd-name»"));
        assert!(has("BUILT-IN"));
    }
}
