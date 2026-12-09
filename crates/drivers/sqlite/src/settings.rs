//! "Comparar configuración" (docs/config-compare.md) for SQLite and libSQL.
//! SQLite has no server: its configuration is what the PRAGMAs report.
//!
//! - **Database** (kept in the file): `page_size`, `auto_vacuum`,
//!   `encoding` (fixed at creation), `journal_mode` (only WAL persists),
//!   `user_version`, `application_id`.
//! - **Server** (the library and this connection): the PRAGMAs each
//!   connection sets for itself (`foreign_keys`, `synchronous`,
//!   `cache_size`, `busy_timeout`…), whose defaults the library was built
//!   with; and the build's `PRAGMA compile_options` with a value
//!   (`DEFAULT_CACHE_SIZE=2000`, `THREADSAFE=1`) as read-only settings.
//!   What DBine's own connection sets (`foreign_keys`, `busy_timeout`,
//!   `query_only`) is marked host-specific.
//! - **Extensions:** the build's flags (`ENABLE_FTS5`, `OMIT_…`) as
//!   options and the virtual table modules it has (`fts5`, `rtree`,
//!   `vec0`…).
//! - **Script:** `PRAGMA x = v` (the file's ones in a safe order, with the
//!   `VACUUM` that applies the page size and auto vacuum; the connection's
//!   ones warn that they last only on the connection that runs them).
//!
//! libSQL (sqld, Turso) reads the same over HTTP; its server manages the
//! journal, the page size and vacuuming, so its script only sets
//! `user_version` and the connection's PRAGMAs.
//!
//! Shared with the libSQL driver, which replays the reads over HTTP.

use crate::properties::Flavor;
use crate::schema::Rows;
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Result, SyncScript};
use serde_json::Value;
use std::collections::HashMap;

/// A PRAGMA the comparison reads: its name, kind, unit, documented default
/// and what it is about.
struct Pragma {
    name: &'static str,
    kind: &'static str,
    unit: Option<&'static str>,
    default: Option<&'static str>,
    description: &'static str,
}

const fn p(
    name: &'static str,
    kind: &'static str,
    unit: Option<&'static str>,
    default: Option<&'static str>,
    description: &'static str,
) -> Pragma {
    Pragma {
        name,
        kind,
        unit,
        default,
        description,
    }
}

/// Settings kept in the database file.
const DATABASE: &[Pragma] = &[
    p("page_size", "integer", Some("B"), Some("4096"), "Tamaño de página de la base (se aplica con VACUUM)."),
    p("auto_vacuum", "enum", None, Some("NONE"), "Devolución automática de páginas libres: NONE, FULL o INCREMENTAL (pasar de o a NONE necesita VACUUM)."),
    p("encoding", "enum", None, Some("UTF-8"), "Codificación del texto; se fija al crear la base."),
    p("journal_mode", "enum", None, Some("DELETE"), "Modo del diario; WAL queda guardado en la base, los otros valen por conexión."),
    p("user_version", "integer", None, Some("0"), "Número que la aplicación usa a su criterio (casi siempre, la versión de sus migraciones)."),
    p("application_id", "integer", None, Some("0"), "Identificador de la aplicación dueña del archivo."),
];

/// Settings each connection has (the library's defaults unless the
/// connection changes them).
const CONNECTION: &[Pragma] = &[
    p(
        "foreign_keys",
        "bool",
        None,
        Some("0"),
        "Hace cumplir las claves foráneas.",
    ),
    p(
        "synchronous",
        "enum",
        None,
        Some("FULL"),
        "Cuánto espera a que el disco confirme las escrituras: OFF, NORMAL, FULL o EXTRA.",
    ),
    p(
        "cache_size",
        "integer",
        None,
        Some("-2000"),
        "Páginas en caché (negativo: KiB).",
    ),
    p(
        "temp_store",
        "enum",
        None,
        Some("DEFAULT"),
        "Dónde van las tablas e índices temporales: DEFAULT, FILE o MEMORY.",
    ),
    p(
        "busy_timeout",
        "integer",
        Some("ms"),
        Some("0"),
        "Cuánto espera una base bloqueada antes de fallar.",
    ),
    p(
        "locking_mode",
        "enum",
        None,
        Some("NORMAL"),
        "NORMAL o EXCLUSIVE (no suelta el bloqueo del archivo).",
    ),
    p(
        "mmap_size",
        "integer",
        Some("B"),
        Some("0"),
        "Bytes del archivo leídos por memoria mapeada.",
    ),
    p(
        "journal_size_limit",
        "integer",
        Some("B"),
        Some("-1"),
        "Tamaño que conserva el diario o el WAL después de una transacción (-1: sin límite).",
    ),
    p(
        "wal_autocheckpoint",
        "integer",
        Some("pages"),
        Some("1000"),
        "Páginas del WAL que disparan un checkpoint automático.",
    ),
    p(
        "secure_delete",
        "enum",
        None,
        Some("0"),
        "Sobrescribe con ceros lo borrado: 0, 1 o FAST.",
    ),
    p(
        "recursive_triggers",
        "bool",
        None,
        Some("0"),
        "Los triggers pueden disparar otros triggers recursivamente.",
    ),
    p(
        "automatic_index",
        "bool",
        None,
        Some("1"),
        "Índices automáticos transitorios para las consultas.",
    ),
    p(
        "trusted_schema",
        "bool",
        None,
        Some("1"),
        "Las funciones de las vistas y triggers del esquema se consideran seguras.",
    ),
    p(
        "cell_size_check",
        "bool",
        None,
        Some("0"),
        "Verifica las celdas de las páginas al leerlas.",
    ),
    p(
        "fullfsync",
        "bool",
        None,
        Some("0"),
        "F_FULLFSYNC en macOS.",
    ),
    p(
        "checkpoint_fullfsync",
        "bool",
        None,
        Some("0"),
        "F_FULLFSYNC en los checkpoints (macOS).",
    ),
    p(
        "defer_foreign_keys",
        "bool",
        None,
        Some("0"),
        "Las claves foráneas se verifican al confirmar la transacción.",
    ),
    p(
        "ignore_check_constraints",
        "bool",
        None,
        Some("0"),
        "No verifica las restricciones CHECK.",
    ),
    p(
        "legacy_alter_table",
        "bool",
        None,
        Some("0"),
        "ALTER TABLE RENAME como antes de 3.26.",
    ),
    p(
        "reverse_unordered_selects",
        "bool",
        None,
        Some("0"),
        "Invierte el orden de los SELECT sin ORDER BY (para probar).",
    ),
    p(
        "query_only",
        "bool",
        None,
        Some("0"),
        "La conexión no puede escribir.",
    ),
    p(
        "threads",
        "integer",
        None,
        Some("0"),
        "Hilos auxiliares que puede usar un ordenamiento.",
    ),
    p(
        "soft_heap_limit",
        "integer",
        Some("B"),
        Some("0"),
        "Límite blando de memoria del proceso (0: sin límite).",
    ),
    p(
        "hard_heap_limit",
        "integer",
        Some("B"),
        Some("0"),
        "Límite duro de memoria del proceso (0: sin límite).",
    ),
    p(
        "analysis_limit",
        "integer",
        None,
        Some("0"),
        "Filas por índice que mira ANALYZE (0: todas).",
    ),
    p(
        "max_page_count",
        "integer",
        Some("pages"),
        None,
        "Páginas máximas de la base.",
    ),
];

/// The only PRAGMAs that change something that sqld (libSQL's server)
/// accepts; it refuses the rest as "unsupported statement".
const LIBSQL_WRITABLE: &[&str] = &["user_version", "foreign_keys", "defer_foreign_keys"];

/// What DBine's connection sets for itself: not the database's.
const SET_BY_DBINE: &[&str] = &["foreign_keys", "busy_timeout", "query_only"];

/// Compile options that are the default of a connection PRAGMA.
const COMPILED_DEFAULTS: &[(&str, &str)] = &[
    ("DEFAULT_PAGE_SIZE", "page_size"),
    ("DEFAULT_CACHE_SIZE", "cache_size"),
    ("DEFAULT_SYNCHRONOUS", "synchronous"),
    ("DEFAULT_FOREIGN_KEYS", "foreign_keys"),
    ("DEFAULT_WAL_AUTOCHECKPOINT", "wal_autocheckpoint"),
    ("DEFAULT_MMAP_SIZE", "mmap_size"),
    ("DEFAULT_JOURNAL_SIZE_LIMIT", "journal_size_limit"),
    ("DEFAULT_LOCKING_MODE", "locking_mode"),
    ("DEFAULT_RECURSIVE_TRIGGERS", "recursive_triggers"),
    ("DEFAULT_AUTOVACUUM", "auto_vacuum"),
    ("DEFAULT_WORKER_THREADS", "threads"),
    ("TRUSTED_SCHEMA", "trusted_schema"),
    ("MAX_PAGE_COUNT", "max_page_count"),
];

fn text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// `database` as a PRAGMA's schema prefix (`main`, `temp` or an attached name).
fn schema(database: &str) -> String {
    let d = if database.is_empty() {
        "main"
    } else {
        database
    };
    if d.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !d.starts_with(|c: char| c.is_ascii_digit())
    {
        d.to_string()
    } else {
        quote_ident(Quote::Double, d)
    }
}

/// A PRAGMA's value as the comparison shows it: the enums by name.
fn shown(name: &str, raw: &str) -> String {
    let named = |names: &[&str]| {
        raw.parse::<usize>()
            .ok()
            .and_then(|i| names.get(i))
            .map(|s| s.to_string())
            .unwrap_or_else(|| raw.to_ascii_uppercase())
    };
    match name {
        "auto_vacuum" => named(&["NONE", "FULL", "INCREMENTAL"]),
        "synchronous" => named(&["OFF", "NORMAL", "FULL", "EXTRA"]),
        "temp_store" => named(&["DEFAULT", "FILE", "MEMORY"]),
        "secure_delete" if raw == "2" => "FAST".into(),
        "journal_mode" | "locking_mode" | "encoding" => raw.to_ascii_uppercase(),
        _ => raw.to_string(),
    }
}

/// The first cell of the first row of `sql`, `None` when it fails.
fn first<E>(q: &mut dyn FnMut(&str) -> std::result::Result<Rows, E>, sql: &str) -> Option<String> {
    q(sql)
        .ok()
        .and_then(|r| r.into_iter().next())
        .and_then(|r| r.into_iter().next())
        .and_then(|v| text(&v))
}

/// What the comparison reads, through `q` (rows of a query; the libSQL
/// driver replays it over HTTP, so a missing answer reads as empty).
/// `database` is the attached database whose file settings are read
/// (`main` when none).
pub fn read<E: std::fmt::Display>(
    q: &mut dyn FnMut(&str) -> std::result::Result<Rows, E>,
    database: Option<&str>,
    flavor: Flavor,
) -> ServerSettings {
    let mut out = ServerSettings {
        version: first(q, "SELECT sqlite_version()").unwrap_or_default(),
        ..Default::default()
    };

    // The build: flags as options, KEY=VALUE as read-only settings.
    let mut compiled: HashMap<String, String> = HashMap::new();
    match q("PRAGMA compile_options") {
        Ok(rows) => {
            for opt in rows.iter().filter_map(|r| r.first().and_then(text)) {
                match opt.split_once('=') {
                    Some((k, v)) => {
                        compiled.insert(k.to_string(), v.to_string());
                        out.settings.push(Setting {
                            category: Some("Opciones de compilación".into()),
                            source: Some("compile_options".into()),
                            read_only: true,
                            ..Setting::server(k, Some(v.to_string()))
                        });
                    }
                    None => {
                        compiled.insert(opt.clone(), String::new());
                        out.extensions.push(Extension {
                            scope: SCOPE_SERVER.into(),
                            name: opt,
                            version: None,
                            kind: "option".into(),
                            status: None,
                        });
                    }
                }
            }
        }
        Err(e) => out.notes.push(format!(
            "No se pudieron leer las opciones de compilación (PRAGMA compile_options): {e}"
        )),
    }
    let compiled_default = |name: &str| {
        COMPILED_DEFAULTS
            .iter()
            .find(|(_, p)| *p == name)
            .and_then(|(k, _)| compiled.get(*k))
            .filter(|v| !v.is_empty())
            .map(|v| shown(name, v))
    };

    let prefix = schema(database.unwrap_or("main"));
    for (pragmas, scope, category) in [
        (DATABASE, SCOPE_DATABASE, "Base (archivo)"),
        (CONNECTION, SCOPE_SERVER, "Conexión"),
    ] {
        for pr in pragmas {
            let sql = if scope == SCOPE_DATABASE {
                format!("PRAGMA {prefix}.{}", pr.name)
            } else {
                format!("PRAGMA {}", pr.name)
            };
            // A PRAGMA this build or server doesn't have answers nothing.
            let Some(raw) = first(q, &sql) else { continue };
            let set_by_dbine = SET_BY_DBINE.contains(&pr.name);
            out.settings.push(Setting {
                scope: scope.into(),
                category: Some(category.into()),
                kind: Some(pr.kind.into()),
                unit: pr.unit.map(str::to_string),
                default: compiled_default(pr.name).or(pr.default.map(str::to_string)),
                description: Some(pr.description.into()),
                source: set_by_dbine.then(|| "conexión de DBine".to_string()),
                restart: Some(false),
                read_only: pr.name == "encoding",
                host_specific: set_by_dbine,
                value: Some(shown(pr.name, &raw)),
                name: pr.name.into(),
                ..Default::default()
            });
        }
    }

    // Virtual table modules (FTS, R*Tree, vector indexes…), without the
    // eponymous ones of the PRAGMAs.
    if let Ok(rows) = q("SELECT name FROM pragma_module_list ORDER BY name") {
        for name in rows.iter().filter_map(|r| r.first().and_then(text)) {
            if name.starts_with("pragma_") {
                continue;
            }
            out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name,
                version: None,
                kind: "module".into(),
                status: None,
            });
        }
    }
    if flavor == Flavor::Libsql {
        out.notes.push(
            "libSQL administra el diario (siempre WAL), el tamaño de página y el VACUUM: \
             no se cambian por SQL."
                .into(),
        );
    }
    out
}

fn find(list: &'static [Pragma], name: &str) -> Option<&'static Pragma> {
    list.iter().find(|p| p.name == name)
}

/// A PRAGMA value: numbers (`-2000`, `2.5`) and words (`WAL`, `NORMAL`)
/// bare, anything else quoted. Values come from another server or a
/// snapshot: a bare `1--` or `x /*` would open a comment that swallows the
/// script's `;` and glues the next statement on.
fn value_sql(value: &str) -> String {
    let v = value.trim();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let unsigned = v.strip_prefix('-').unwrap_or(v);
    let number = match unsigned.split_once('.') {
        Some((int, frac)) => digits(int) && digits(frac),
        None => digits(unsigned),
    };
    let word = v
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if number || word {
        v.to_string()
    } else {
        dbine_driver::settings::quote(v)
    }
}

/// The statements that give `changes.database` (`main` when none) and the
/// connection that runs the script `changes`.
pub fn script(flavor: Flavor, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let prefix = schema(changes.database.as_deref().unwrap_or("main"));
    let (mut first, mut numbers, mut storage, mut last) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut vacuum_for = Vec::new();
    let mut per_connection = Vec::new();
    let mut managed = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_DATABASE => {
                if find(DATABASE, name).is_none() {
                    out.warnings.push(format!(
                        "«{name}» no es una configuración de la base que SQLite cambie con un \
                         PRAGMA: quedó afuera."
                    ));
                    continue;
                }
                if name == "encoding" {
                    out.warnings.push(
                        "«encoding» se fija al crear la base: no se cambia, quedó afuera.".into(),
                    );
                    continue;
                }
                if flavor == Flavor::Libsql && !LIBSQL_WRITABLE.contains(&name) {
                    managed.push(name.to_string());
                    continue;
                }
                let value = c
                    .value
                    .clone()
                    .or_else(|| find(DATABASE, name)?.default.map(str::to_string))
                    .unwrap_or_default();
                let stmt = format!("PRAGMA {prefix}.{name} = {}", value_sql(&value));
                match name {
                    "journal_mode" if value.eq_ignore_ascii_case("WAL") => last.push(stmt),
                    "journal_mode" => first.push(stmt),
                    "page_size" | "auto_vacuum" => {
                        storage.push(stmt);
                        vacuum_for.push(name.to_string());
                    }
                    _ => numbers.push(stmt),
                }
            }
            SCOPE_SERVER => {
                if find(CONNECTION, name).is_none() {
                    out.warnings.push(format!(
                        "«{name}» viene con la biblioteca de SQLite (o no es un PRAGMA que se \
                         cambie): quedó afuera."
                    ));
                    continue;
                }
                if flavor == Flavor::Libsql && !LIBSQL_WRITABLE.contains(&name) {
                    managed.push(name.to_string());
                    continue;
                }
                match &c.value {
                    Some(v) => {
                        numbers.push(format!("PRAGMA {name} = {}", value_sql(v)));
                        per_connection.push(name.to_string());
                    }
                    None => out.warnings.push(format!(
                        "«{name}» vuelve a su valor por omisión en cada conexión nueva: no hace \
                         falta un PRAGMA."
                    )),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !storage.is_empty() {
        storage.push(format!("VACUUM {prefix}"));
        out.warnings.push(format!(
            "{} se aplican con el VACUUM del final, que reescribe toda la base (lleva tiempo, \
             bloquea y necesita espacio libre); en modo WAL el tamaño de página no cambia.",
            vacuum_for.join(" y ")
        ));
    }
    out.statements = first
        .into_iter()
        .chain(numbers)
        .chain(storage)
        .chain(last)
        .collect();
    if !per_connection.is_empty() {
        out.warnings.push(format!(
            "Solo valen para la conexión que corra el script: la aplicación que use la base \
             tiene que fijarlos al conectarse: {}.",
            per_connection.join(", ")
        ));
    }
    if !managed.is_empty() {
        out.warnings.push(format!(
            "El servidor de libSQL no deja cambiarlos por SQL (solo user_version, foreign_keys \
             y defer_foreign_keys): quedaron afuera: {}.",
            managed.join(", ")
        ));
    }
    if !changes.extensions.is_empty() {
        out.warnings.push(
            "Las opciones de compilación y los módulos vienen con la biblioteca de SQLite: no se \
             instalan por SQL (una extensión se carga desde la aplicación con load_extension)."
                .into(),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};
    use serde_json::json;

    fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }
    }

    /// A fake connection: each PRAGMA's answer.
    fn answers(sql: &str) -> std::result::Result<Rows, String> {
        Ok(match sql {
            "SELECT sqlite_version()" => vec![vec![json!("3.46.0")]],
            "PRAGMA compile_options" => vec![
                vec![json!("ENABLE_FTS5")],
                vec![json!("DEFAULT_CACHE_SIZE=-4000")],
                vec![json!("DEFAULT_SYNCHRONOUS=1")],
                vec![json!("THREADSAFE=1")],
            ],
            "PRAGMA main.page_size" => vec![vec![json!(8192)]],
            "PRAGMA main.auto_vacuum" => vec![vec![json!(2)]],
            "PRAGMA main.journal_mode" => vec![vec![json!("wal")]],
            "PRAGMA main.encoding" => vec![vec![json!("UTF-8")]],
            "PRAGMA main.user_version" => vec![vec![json!(7)]],
            "PRAGMA main.application_id" => vec![vec![json!(0)]],
            "PRAGMA foreign_keys" => vec![vec![json!(1)]],
            "PRAGMA synchronous" => vec![vec![json!(1)]],
            "PRAGMA cache_size" => vec![vec![json!(-4000)]],
            "PRAGMA busy_timeout" => vec![vec![json!(5000)]],
            "SELECT name FROM pragma_module_list ORDER BY name" => vec![
                vec![json!("fts5")],
                vec![json!("pragma_table_info")],
                vec![json!("rtree")],
            ],
            _ => return Err("no such pragma".into()),
        })
    }

    #[test]
    fn pragmas_become_settings() {
        let s = read(&mut answers, None, Flavor::Sqlite);
        assert_eq!(s.version, "3.46.0");
        let find = |scope: &str, name: &str| {
            s.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .unwrap_or_else(|| panic!("{scope} {name}"))
        };
        let page = find(SCOPE_DATABASE, "page_size");
        assert_eq!(page.value.as_deref(), Some("8192"));
        assert_eq!(page.unit.as_deref(), Some("B"));
        assert_eq!(page.kind.as_deref(), Some("integer"));
        assert_eq!(
            find(SCOPE_DATABASE, "auto_vacuum").value.as_deref(),
            Some("INCREMENTAL")
        );
        assert_eq!(
            find(SCOPE_DATABASE, "journal_mode").value.as_deref(),
            Some("WAL")
        );
        assert!(find(SCOPE_DATABASE, "encoding").read_only);
        let sync = find(SCOPE_SERVER, "synchronous");
        assert_eq!(sync.value.as_deref(), Some("NORMAL"));
        // The build's default, not the documented one.
        assert_eq!(sync.default.as_deref(), Some("NORMAL"));
        assert_eq!(
            find(SCOPE_SERVER, "cache_size").default.as_deref(),
            Some("-4000")
        );
        assert!(find(SCOPE_SERVER, "foreign_keys").host_specific);
        assert!(!find(SCOPE_SERVER, "synchronous").host_specific);
        let threadsafe = find(SCOPE_SERVER, "THREADSAFE");
        assert!(threadsafe.read_only);
        assert_eq!(threadsafe.value.as_deref(), Some("1"));
        // A PRAGMA the build doesn't answer is left out.
        assert!(!s.settings.iter().any(|x| x.name == "mmap_size"));
        let names: Vec<(&str, &str)> = s
            .extensions
            .iter()
            .map(|e| (e.kind.as_str(), e.name.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("option", "ENABLE_FTS5"),
                ("module", "fts5"),
                ("module", "rtree")
            ]
        );
    }

    #[test]
    fn sqlite_script() {
        let s = script(
            Flavor::Sqlite,
            &SettingsChanges {
                database: Some("main".into()),
                settings: vec![
                    change(SCOPE_DATABASE, "journal_mode", Some("WAL")),
                    change(SCOPE_DATABASE, "page_size", Some("8192")),
                    change(SCOPE_DATABASE, "user_version", Some("3")),
                    change(SCOPE_DATABASE, "application_id", None),
                    change(SCOPE_DATABASE, "encoding", Some("UTF-16le")),
                    change(SCOPE_SERVER, "synchronous", Some("NORMAL")),
                    change(SCOPE_SERVER, "cache_size", None),
                    change(SCOPE_SERVER, "THREADSAFE", Some("2")),
                    change(SCOPE_SERVER, "x; DROP TABLE t", Some("1")),
                ],
                extensions: vec![ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "fts5".into(),
                    kind: "module".into(),
                    version: None,
                    action: EXTENSION_INSTALL.into(),
                }],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "PRAGMA main.user_version = 3",
                "PRAGMA main.application_id = 0",
                "PRAGMA synchronous = NORMAL",
                "PRAGMA main.page_size = 8192",
                "VACUUM main",
                "PRAGMA main.journal_mode = WAL",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("VACUUM"));
        assert!(has("«encoding»"));
        assert!(has("«cache_size»"));
        assert!(has("«THREADSAFE»"));
        assert!(has("«x; DROP TABLE t»"));
        assert!(has("Solo valen para la conexión"));
        assert!(has("load_extension"));
    }

    #[test]
    fn libsql_script_keeps_what_the_server_takes() {
        let s = script(
            Flavor::Libsql,
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_DATABASE, "user_version", Some("5")),
                    change(SCOPE_DATABASE, "page_size", Some("8192")),
                    change(SCOPE_DATABASE, "journal_mode", Some("DELETE")),
                    change(SCOPE_SERVER, "foreign_keys", Some("1")),
                    change(SCOPE_SERVER, "cache_size", Some("-4000")),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["PRAGMA main.user_version = 5", "PRAGMA foreign_keys = 1"]
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("page_size, journal_mode, cache_size")));
    }

    #[test]
    fn a_value_never_opens_a_comment() {
        // `1--` bare would comment out the `;` the script adds and glue the
        // next statement on; `x /*` would swallow the rest of the script.
        let s = script(
            Flavor::Sqlite,
            &SettingsChanges {
                database: Some("main".into()),
                settings: vec![
                    change(SCOPE_DATABASE, "user_version", Some("1--")),
                    change(SCOPE_DATABASE, "application_id", Some("x /*")),
                    change(SCOPE_SERVER, "synchronous", Some("--x")),
                    change(SCOPE_SERVER, "cache_size", Some("-4000")),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "PRAGMA main.user_version = '1--'",
                "PRAGMA main.application_id = 'x /*'",
                "PRAGMA synchronous = '--x'",
                "PRAGMA cache_size = -4000",
            ]
        );
    }

    #[test]
    fn values_and_names() {
        assert_eq!(value_sql("WAL"), "WAL");
        assert_eq!(value_sql("-2000"), "-2000");
        assert_eq!(value_sql("2.5"), "2.5");
        assert_eq!(value_sql("a b"), "'a b'");
        assert_eq!(value_sql("1--"), "'1--'");
        assert_eq!(value_sql("-"), "'-'");
        assert_eq!(value_sql("1-2"), "'1-2'");
        assert_eq!(value_sql("1."), "'1.'");
        assert_eq!(value_sql("a.b"), "'a.b'");
        assert_eq!(value_sql("x\\"), "'x\\'");
        assert_eq!(value_sql("it's"), "'it''s'");
        assert_eq!(schema("my db"), "\"my db\"");
        assert_eq!(shown("secure_delete", "2"), "FAST");
    }
}
