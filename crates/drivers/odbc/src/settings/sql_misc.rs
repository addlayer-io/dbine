//! Engines whose parameters are one catalog view and one `ALTER …`
//! statement: Vertica, Exasol, Teradata, Altibase, Machbase and Dameng.

use super::{cell, has_any, kind_of, lit, num_or_lit, pick, plain, Reader, Warn};
use dbine_driver::settings::{
    Extension, Setting, SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};

/// A true flag as an ODBC driver sends it (`t`, `true`, `1`, `Y`).
fn yes(v: Option<&str>) -> bool {
    matches!(
        v.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("t" | "true" | "1" | "y" | "yes")
    )
}

/// Names of paths, ports and addresses.
fn path_or_port(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.ends_with("_DIR")
        || n.ends_with("_PATH")
        || n == "PORT"
        || n.starts_with("PORT_")
        || n.ends_with("_PORT")
        || n.contains("_PORT_")
        || n.ends_with("_FILE")
        || n.contains("PATH")
        || n.ends_with("_IP")
        || n.contains("LISTEN")
}

// ------------------------------------------------------------------ Vertica

/// Vertica parameters that hold credentials or keys.
fn vertica_secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    super::secret_name(name)
        || n.ends_with("auth")
        || n.contains("privatekey")
        || n.contains("credentials")
}

/// `Vertica Analytic Database v24.1.0-0` → (`24.1.0-0`, `Vertica Analytic
/// Database`).
fn vertica_version(v: &str) -> (String, Option<String>) {
    match v.rfind(" v") {
        Some(i) => (
            v[i + 2..].trim().to_string(),
            Some(v[..i].trim().to_string()),
        ),
        None => (v.trim().to_string(), None),
    }
}

pub(super) fn vertica_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT version() AS v", &[])? {
        if let Some(v) = s.text("v") {
            let (ver, ed) = vertica_version(&v);
            r.out.version = ver;
            r.out.edition = ed;
        }
    }
    if let Some(s) = r.q_quiet("SELECT * FROM v_catalog.licenses", &[])? {
        if (0..s.rows.len()).any(|i| yes(s.get(i, "is_community_edition"))) {
            r.out.edition = Some(match r.out.edition.take() {
                Some(e) => format!("{e} (Community Edition)"),
                None => "Community Edition".into(),
            });
        }
    }
    if let Some(s) = r.q(
        "los parámetros de configuración (CONFIGURATION_PARAMETERS)",
        "SELECT parameter_name, current_value, restart_value, default_value, current_level, groups, \
         change_requires_restart, description FROM v_monitor.configuration_parameters ORDER BY parameter_name, node_name",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "parameter_name") else {
                continue;
            };
            let value = cell(&s, i, "current_value");
            let restart_value = cell(&s, i, "restart_value");
            let secret = vertica_secret(&name);
            r.push(
                Setting {
                    category: cell(&s, i, "groups"),
                    kind: value.as_deref().and_then(kind_of),
                    default: cell(&s, i, "default_value"),
                    source: cell(&s, i, "current_level"),
                    description: cell(&s, i, "description"),
                    restart: Some(yes(s.get(i, "change_requires_restart"))),
                    pending_restart: restart_value.is_some() && restart_value != value,
                    host_specific: has_any(&name, &["path", "directory", "address"]),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    if let Some(s) = r.q_quiet(
        "SELECT * FROM v_catalog.user_libraries ORDER BY lib_name",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "lib_name") else {
                continue;
            };
            r.out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name,
                version: pick(&s, i, &["revision", "lib_build_tag", "sdk_version"])
                    .map(str::to_string),
                kind: "library".into(),
                status: None,
            });
        }
    }
    Ok(())
}

pub(super) fn vertica_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        w.stmt(match &c.value {
            Some(v) => format!(
                "ALTER DATABASE DEFAULT SET PARAMETER {} = {}",
                c.name,
                num_or_lit(v)
            ),
            None => format!("ALTER DATABASE DEFAULT CLEAR PARAMETER {}", c.name),
        });
        w.restart_if(c);
    }
    w.extensions_left(
        &changes.extensions,
        "Las bibliotecas de Vertica se cargan con CREATE LIBRARY desde un archivo del servidor",
    );
    w.finish();
}

// ------------------------------------------------------------------ Exasol

pub(super) fn exasol_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet(
        "SELECT PARAM_VALUE FROM EXA_METADATA WHERE PARAM_NAME = 'databaseProductVersion'",
        &[],
    )? {
        r.out.version = s.text("PARAM_VALUE").unwrap_or_default();
    }
    if let Some(s) = r.q(
        "los parámetros del sistema (EXA_PARAMETERS)",
        "SELECT PARAMETER_NAME, SYSTEM_VALUE FROM EXA_PARAMETERS ORDER BY PARAMETER_NAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "PARAMETER_NAME") else {
                continue;
            };
            let value = cell(&s, i, "SYSTEM_VALUE");
            let secret = super::secret_name(&name);
            r.push(
                Setting {
                    kind: value.as_deref().and_then(kind_of),
                    restart: Some(false),
                    host_specific: name.ends_with("_ADDRESS"),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    Ok(())
}

/// A schema-qualified name used as is (`SQL_PREPROCESSOR_SCRIPT`).
fn object_name(v: &str) -> bool {
    !v.is_empty() && v.split('.').all(|p| plain(p, &[]))
}

pub(super) fn exasol_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        let Some(v) = &c.value else {
            w.no_default(c, "Exasol");
            continue;
        };
        let value = if c.name.eq_ignore_ascii_case("SQL_PREPROCESSOR_SCRIPT") && object_name(v) {
            v.clone()
        } else {
            num_or_lit(v)
        };
        w.stmt(format!(
            "ALTER SYSTEM SET {} = {value}",
            c.name.to_ascii_uppercase()
        ));
    }
    if !w.out.statements.is_empty() {
        w.push("ALTER SYSTEM rige para las sesiones nuevas; las abiertas siguen con su valor.");
    }
    w.extensions_left(
        &changes.extensions,
        "Exasol no instala extensiones por script",
    );
    w.finish();
}

// ------------------------------------------------------------------ Teradata

/// The database's settings `MODIFY DATABASE` changes, from DBC.DatabasesV:
/// (setting, column, unit, kind).
const TD_DB: &[(&str, &str, Option<&str>, &str)] = &[
    ("PERM", "PermSpace", Some("B"), "integer"),
    ("SPOOL", "SpoolSpace", Some("B"), "integer"),
    ("TEMPORARY", "TempSpace", Some("B"), "integer"),
    ("DEFAULT MAP", "DefaultMapName", None, "string"),
    ("ACCOUNT", "AccountName", None, "string"),
];

/// A FLOAT as Teradata's driver writes it (`1.00000000000000E+009`), as a
/// whole number when it is one.
fn whole(v: &str) -> String {
    match v.trim().parse::<f64>() {
        Ok(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => format!("{}", f as i64),
        _ => v.trim().to_string(),
    }
}

pub(super) fn teradata_read(r: &mut Reader, database: Option<&str>) -> Result<()> {
    if let Some(s) = r.q(
        "la información del sistema (DBC.DBCInfoV)",
        "SELECT InfoKey, InfoData FROM DBC.DBCInfoV",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(key) = cell(&s, i, "InfoKey") else {
                continue;
            };
            let value = cell(&s, i, "InfoData");
            if key.eq_ignore_ascii_case("VERSION") {
                r.out.version = value.clone().unwrap_or_default();
            }
            if key.eq_ignore_ascii_case("VERSION") || key.eq_ignore_ascii_case("RELEASE") {
                continue;
            }
            r.push(
                Setting {
                    category: Some("DBC.DBCInfoV".into()),
                    kind: value.as_deref().and_then(kind_of),
                    read_only: true,
                    ..Setting::server(key, value)
                },
                false,
            );
        }
    }
    r.note(
        "Los campos de DBS Control (dbscontrol) no se leen por SQL: se comparan la información del sistema y la \
         configuración de la base.",
    );
    let Some(db) = database else {
        return Ok(());
    };
    if let Some(s) = r.q(
        "la configuración de la base (DBC.DatabasesV)",
        "SELECT * FROM DBC.DatabasesV WHERE DatabaseName = ?",
        &[db],
    )? {
        if s.rows.is_empty() {
            return Ok(());
        }
        for (name, col, unit, kind) in TD_DB {
            if !s.has(col) {
                continue;
            }
            let value = s.get(0, col).map(|v| {
                if *kind == "integer" {
                    whole(v)
                } else {
                    v.to_string()
                }
            });
            r.push(
                Setting {
                    category: Some("MODIFY DATABASE".into()),
                    unit: unit.map(str::to_string),
                    kind: Some((*kind).into()),
                    restart: Some(false),
                    ..Setting::database(*name, value)
                },
                false,
            );
        }
        if s.has("ProtectionType") {
            r.push(
                Setting {
                    category: Some("MODIFY DATABASE".into()),
                    kind: Some("bool".into()),
                    restart: Some(false),
                    ..Setting::database(
                        "FALLBACK",
                        Some((s.get(0, "ProtectionType") == Some("F")).to_string()),
                    )
                },
                false,
            );
        }
    }
    Ok(())
}

/// `MODIFY DATABASE`'s clause for a change, or why not.
fn td_clause(c: &SettingChange) -> std::result::Result<String, String> {
    let Some(v) = c.value.as_deref().map(str::trim) else {
        return Err(format!(
            "«{}»: Teradata no tiene un valor por omisión al que volver: quedó afuera.",
            c.name
        ));
    };
    match c.name.as_str() {
        "PERM" | "SPOOL" | "TEMPORARY" => match v.parse::<f64>() {
            Ok(n) if n >= 0.0 => Ok(format!("{} = {}", c.name, whole(v))),
            _ => Err(format!(
                "«{}»: «{v}» no es un número de bytes: quedó afuera.",
                c.name
            )),
        },
        "FALLBACK" => match v.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok("FALLBACK".into()),
            "false" | "0" | "no" | "off" => Ok("NO FALLBACK".into()),
            _ => Err(format!(
                "«FALLBACK»: «{v}» no es verdadero ni falso: quedó afuera."
            )),
        },
        "DEFAULT MAP" if plain(v, &[]) => Ok(format!("DEFAULT MAP = {v}")),
        "ACCOUNT" => Ok(format!("ACCOUNT = {}", lit(v))),
        _ => Err(format!("«{}» no se puede cambiar: quedó afuera.", c.name)),
    }
}

pub(super) fn teradata_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in &changes.settings {
        match c.scope.as_str() {
            SCOPE_DATABASE => {
                let Some(db) = changes.database.as_deref().filter(|d| !d.trim().is_empty()) else {
                    w.no_database(c);
                    continue;
                };
                match td_clause(c) {
                    Ok(clause) => w.stmt(format!(
                        "MODIFY DATABASE {} AS {clause}",
                        dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, db)
                    )),
                    Err(why) => w.push(why),
                }
            }
            SCOPE_SERVER => w.push(format!(
                "«{}» es de la información del sistema (se fija con sysinit o DBS Control): quedó afuera.",
                c.name
            )),
            _ => w.bad_scope(c),
        }
    }
    if !w.out.statements.is_empty() {
        w.push("Si la base es un usuario, cambiá MODIFY DATABASE por MODIFY USER.");
    }
    w.extensions_left(
        &changes.extensions,
        "Teradata no instala extensiones por script",
    );
    w.finish();
}

// ------------------------------------------------------------------ Altibase

pub(super) fn altibase_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT PRODUCT_VERSION FROM V$VERSION", &[])? {
        r.out.version = s.text("PRODUCT_VERSION").unwrap_or_default();
    }
    if let Some(s) = r.q(
        "las propiedades (V$PROPERTY)",
        "SELECT * FROM V$PROPERTY ORDER BY NAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "NAME") else {
                continue;
            };
            let n = s
                .get(i, "STOREDCOUNT")
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 8);
            let values: Vec<String> = (1..=n)
                .filter_map(|k| cell(&s, i, &format!("VALUE{k}")))
                .collect();
            let list = values.len() > 1;
            let value = (!values.is_empty()).then(|| values.join(","));
            let secret = super::secret_name(&name);
            r.push(
                Setting {
                    kind: if list {
                        Some("list".into())
                    } else {
                        value.as_deref().and_then(kind_of).filter(|k| k != "bool")
                    },
                    host_specific: path_or_port(&name),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    Ok(())
}

pub(super) fn altibase_script(changes: &SettingsChanges, out: &mut SyncScript) {
    alter_system_set(changes, out, "Altibase", "altibase.properties");
}

/// `ALTER SYSTEM SET NAME = value` per server setting (Altibase,
/// Machbase).
fn alter_system_set(changes: &SettingsChanges, out: &mut SyncScript, engine: &str, file: &str) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        let Some(v) = &c.value else {
            w.no_default(c, engine);
            continue;
        };
        if c.restart == Some(true) {
            w.push(format!(
                "«{}» no se cambia en línea: editalo en {file} y reiniciá el servidor.",
                c.name
            ));
            continue;
        }
        w.stmt(format!(
            "ALTER SYSTEM SET {} = {}",
            c.name.to_ascii_uppercase(),
            num_or_lit(v)
        ));
    }
    if !w.out.statements.is_empty() {
        w.push(format!(
            "ALTER SYSTEM SET solo cambia en línea las propiedades que lo permiten y no las guarda en {file}: para que \
             queden al reiniciar, cambialas también ahí."
        ));
    }
    w.extensions_left(
        &changes.extensions,
        &format!("{engine} no instala extensiones por script"),
    );
    w.finish();
}

// ------------------------------------------------------------------ Machbase

/// The properties Machbase changes with ALTER SYSTEM SET (5.7 and later).
const MACHBASE_ONLINE: &[&str] = &[
    "QUERY_PARALLEL_FACTOR",
    "DEFAULT_DATE_FORMAT",
    "TRACE_LOG_LEVEL",
    "PAGE_CACHE_MAX_SIZE",
    "MAX_SESSION_COUNT",
];

pub(super) fn machbase_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT * FROM V$VERSION", &[])? {
        let ver = s
            .cols
            .iter()
            .position(|c| c.to_ascii_uppercase().contains("VERSION"))
            .and_then(|i| super::at(&s, 0, i));
        r.out.version = ver.unwrap_or_default().to_string();
    }
    if let Some(s) = r.q(
        "las propiedades (V$PROPERTY)",
        "SELECT * FROM V$PROPERTY",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "NAME") else {
                continue;
            };
            let value = cell(&s, i, "VALUE");
            let online = MACHBASE_ONLINE.contains(&name.to_ascii_uppercase().as_str());
            let secret = super::secret_name(&name);
            r.push(
                Setting {
                    kind: value.as_deref().and_then(kind_of).filter(|k| k != "bool"),
                    restart: Some(!online),
                    host_specific: path_or_port(&name),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    Ok(())
}

pub(super) fn machbase_script(changes: &SettingsChanges, out: &mut SyncScript) {
    // Only the online ones: the rest are machbase.conf's.
    let fixed = SettingsChanges {
        database: changes.database.clone(),
        settings: changes
            .settings
            .iter()
            .map(|c| SettingChange {
                restart: Some(!MACHBASE_ONLINE.contains(&c.name.to_ascii_uppercase().as_str())),
                ..c.clone()
            })
            .collect(),
        extensions: changes.extensions.clone(),
    };
    alter_system_set(&fixed, out, "Machbase", "$MACHBASE_HOME/conf/machbase.conf");
}

// ------------------------------------------------------------------ Dameng

pub(super) fn dameng_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT * FROM V$INSTANCE", &[])? {
        r.out.version = pick(&s, 0, &["BUILD_VERSION", "SVR_VERSION"])
            .unwrap_or_default()
            .to_string();
    }
    if r.out.version.is_empty() {
        if let Some(s) = r.q_quiet("SELECT BANNER FROM V$VERSION", &[])? {
            r.out.version = s.text("BANNER").unwrap_or_default();
        }
    }
    if let Some(s) = r.q(
        "los parámetros (V$DM_INI)",
        "SELECT * FROM V$DM_INI ORDER BY PARA_NAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "PARA_NAME") else {
                continue;
            };
            let value = cell(&s, i, "PARA_VALUE");
            let file = cell(&s, i, "FILE_VALUE");
            let ty = s.get(i, "PARA_TYPE").unwrap_or("").to_ascii_uppercase();
            let secret = super::secret_name(&name) || has_any(&name, &["pwd"]);
            r.push(
                Setting {
                    category: s.get(i, "PARA_TYPE").map(str::to_string),
                    kind: value.as_deref().and_then(kind_of).filter(|k| k != "bool"),
                    default: cell(&s, i, "DEFAULT_VALUE"),
                    description: cell(&s, i, "DESCRIPTION"),
                    restart: if ty.contains("READ") {
                        None
                    } else {
                        Some(ty.contains("FILE"))
                    },
                    pending_restart: file.is_some() && file != value,
                    read_only: ty.contains("READ"),
                    host_specific: path_or_port(&name) || has_any(&name, &["instance_name"]),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    Ok(())
}

pub(super) fn dameng_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        let Some(v) = &c.value else {
            w.no_default(c, "DM");
            continue;
        };
        // 1: memory and dm.ini; 2: dm.ini only (static ones).
        let scope = if c.restart == Some(true) { 2 } else { 1 };
        let name = lit(&c.name.to_ascii_uppercase());
        let t = v.trim();
        w.stmt(if t.parse::<i64>().is_ok() {
            format!("CALL SP_SET_PARA_VALUE({scope}, {name}, {t})")
        } else if t.parse::<f64>().is_ok()
            && t.chars()
                .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == '-')
        {
            format!("CALL SP_SET_PARA_DOUBLE_VALUE({scope}, {name}, {t})")
        } else {
            format!("CALL SP_SET_PARA_STRING_VALUE({scope}, {name}, {})", lit(v))
        });
        w.restart_if(c);
    }
    if !w.out.statements.is_empty() {
        w.push(
            "Los parámetros estáticos se escriben solo en dm.ini (alcance 2) y toman efecto al reiniciar; los \
             procedimientos SP_SET_PARA_* necesitan un usuario DBA.",
        );
    }
    w.extensions_left(&changes.extensions, "DM no instala extensiones por script");
    w.finish();
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn vertica() {
        let mut c = Canned {
            replies: vec![
                (
                    "version()",
                    set(
                        &["v"],
                        vec![vec![Some("Vertica Analytic Database v24.1.0-0")]],
                    ),
                ),
                (
                    "configuration_parameters",
                    set(
                        &[
                            "parameter_name",
                            "current_value",
                            "restart_value",
                            "default_value",
                            "current_level",
                            "groups",
                            "change_requires_restart",
                            "description",
                        ],
                        vec![
                            vec![
                                Some("MaxClientSessions"),
                                Some("50"),
                                Some("60"),
                                Some("50"),
                                Some("DEFAULT"),
                                None,
                                Some("1"),
                                Some("Max sessions"),
                            ],
                            vec![
                                Some("MaxClientSessions"),
                                Some("50"),
                                Some("60"),
                                Some("50"),
                                Some("DEFAULT"),
                                None,
                                Some("1"),
                                Some("Max sessions"),
                            ],
                            vec![
                                Some("AWSAuth"),
                                Some("key:secret"),
                                Some("key:secret"),
                                Some(""),
                                Some("DATABASE"),
                                Some("S3"),
                                Some("0"),
                                None,
                            ],
                        ],
                    ),
                ),
                (
                    "user_libraries",
                    set(
                        &["lib_name", "sdk_version", "revision"],
                        vec![vec![Some("ParquetExport"), Some("24.1.0"), Some("abc")]],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        vertica_read(&mut r).unwrap();
        let got = r.out;
        assert_eq!(got.version, "24.1.0-0");
        assert_eq!(got.edition.as_deref(), Some("Vertica Analytic Database"));
        assert_eq!(
            got.settings
                .iter()
                .filter(|s| s.name == "MaxClientSessions")
                .count(),
            1
        );
        let m = find(&got, SCOPE_SERVER, "MaxClientSessions");
        assert_eq!(m.restart, Some(true));
        assert!(m.pending_restart);
        assert_eq!(m.source.as_deref(), Some("DEFAULT"));
        let a = find(&got, SCOPE_SERVER, "AWSAuth");
        assert!(a.value.is_none() && a.hash.is_some());
        assert_eq!(got.extensions[0].version.as_deref(), Some("abc"));

        let mut out = SyncScript::default();
        vertica_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "MaxClientSessions", Some("100"), Some(true)),
                    change(
                        SCOPE_SERVER,
                        "DefaultIntervalStyle",
                        Some("PLAIN"),
                        Some(false),
                    ),
                    change(SCOPE_SERVER, "AnalyzeRowCountInterval", None, Some(false)),
                    change(SCOPE_DATABASE, "X", Some("1"), None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "ALTER DATABASE DEFAULT SET PARAMETER MaxClientSessions = 100",
                "ALTER DATABASE DEFAULT SET PARAMETER DefaultIntervalStyle = 'PLAIN'",
                "ALTER DATABASE DEFAULT CLEAR PARAMETER AnalyzeRowCountInterval",
            ]
        );
        assert!(out.warnings.iter().any(|w| w.contains("MaxClientSessions")));
        assert!(out.warnings.iter().any(|w| w.contains("«X»")));
    }

    #[test]
    fn exasol() {
        let mut c = Canned {
            replies: vec![
                (
                    "EXA_METADATA",
                    set(&["PARAM_VALUE"], vec![vec![Some("8.29.1")]]),
                ),
                (
                    "EXA_PARAMETERS",
                    set(
                        &["PARAMETER_NAME", "SYSTEM_VALUE"],
                        vec![
                            vec![Some("QUERY_TIMEOUT"), Some("0")],
                            vec![Some("SCRIPT_OUTPUT_ADDRESS"), Some("10.0.0.1:3000")],
                        ],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        exasol_read(&mut r).unwrap();
        let got = r.out;
        assert_eq!(got.version, "8.29.1");
        assert_eq!(
            find(&got, SCOPE_SERVER, "QUERY_TIMEOUT").kind.as_deref(),
            Some("integer")
        );
        assert!(find(&got, SCOPE_SERVER, "SCRIPT_OUTPUT_ADDRESS").host_specific);

        let mut out = SyncScript::default();
        exasol_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "QUERY_TIMEOUT", Some("120"), None),
                    change(SCOPE_SERVER, "NLS_DATE_FORMAT", Some("DD.MM.YYYY"), None),
                    change(
                        SCOPE_SERVER,
                        "SQL_PREPROCESSOR_SCRIPT",
                        Some("my_schema.my_script"),
                        None,
                    ),
                    change(SCOPE_SERVER, "TIME_ZONE", None, None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "ALTER SYSTEM SET QUERY_TIMEOUT = 120",
                "ALTER SYSTEM SET NLS_DATE_FORMAT = 'DD.MM.YYYY'",
                "ALTER SYSTEM SET SQL_PREPROCESSOR_SCRIPT = my_schema.my_script",
            ]
        );
        assert!(out.warnings.iter().any(|w| w.contains("«TIME_ZONE»")));
    }

    #[test]
    fn teradata() {
        let mut c = Canned {
            replies: vec![
                (
                    "DBCInfoV",
                    set(
                        &["InfoKey", "InfoData"],
                        vec![
                            vec![Some("VERSION"), Some("17.20.03.13")],
                            vec![Some("LANGUAGE SUPPORT MODE"), Some("Standard")],
                        ],
                    ),
                ),
                (
                    "DatabasesV",
                    set(
                        &[
                            "DatabaseName",
                            "PermSpace",
                            "SpoolSpace",
                            "TempSpace",
                            "ProtectionType",
                            "DefaultMapName",
                        ],
                        vec![vec![
                            Some("ventas"),
                            Some("1.00000000000000E+009"),
                            Some("0"),
                            Some("0"),
                            Some("F"),
                            Some("TD_Map1"),
                        ]],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        teradata_read(&mut r, Some("ventas")).unwrap();
        let got = r.out;
        assert_eq!(got.version, "17.20.03.13");
        assert!(find(&got, SCOPE_SERVER, "LANGUAGE SUPPORT MODE").read_only);
        let perm = find(&got, SCOPE_DATABASE, "PERM");
        assert_eq!(perm.value.as_deref(), Some("1000000000"));
        assert_eq!(perm.unit.as_deref(), Some("B"));
        assert_eq!(
            find(&got, SCOPE_DATABASE, "FALLBACK").value.as_deref(),
            Some("true")
        );

        let mut out = SyncScript::default();
        teradata_script(
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(SCOPE_DATABASE, "PERM", Some("2000000000"), None),
                    change(SCOPE_DATABASE, "FALLBACK", Some("false"), None),
                    change(SCOPE_DATABASE, "DEFAULT MAP", Some("TD_Map2"), None),
                    change(SCOPE_DATABASE, "SPOOL", None, None),
                    change(
                        SCOPE_SERVER,
                        "LANGUAGE SUPPORT MODE",
                        Some("Japanese"),
                        None,
                    ),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "MODIFY DATABASE \"ventas\" AS PERM = 2000000000",
                "MODIFY DATABASE \"ventas\" AS NO FALLBACK",
                "MODIFY DATABASE \"ventas\" AS DEFAULT MAP = TD_Map2",
            ]
        );
        assert!(out.warnings.iter().any(|w| w.contains("«SPOOL»")));
        assert!(out
            .warnings
            .iter()
            .any(|w| w.contains("LANGUAGE SUPPORT MODE")));
    }

    #[test]
    fn altibase_and_machbase() {
        let mut c = Canned {
            replies: vec![
                (
                    "V$VERSION",
                    set(&["PRODUCT_VERSION"], vec![vec![Some("7.3.0.0.1")]]),
                ),
                (
                    "V$PROPERTY",
                    set(
                        &[
                            "NAME",
                            "STOREDCOUNT",
                            "ATTR",
                            "MIN",
                            "MAX",
                            "VALUE1",
                            "VALUE2",
                        ],
                        vec![
                            vec![
                                Some("QUERY_TIMEOUT"),
                                Some("1"),
                                Some("0"),
                                Some("0"),
                                Some("4294967295"),
                                Some("600"),
                                None,
                            ],
                            vec![
                                Some("MEM_DB_DIR"),
                                Some("2"),
                                Some("0"),
                                None,
                                None,
                                Some("/a/dbs0"),
                                Some("/a/dbs1"),
                            ],
                            vec![
                                Some("PORT_NO"),
                                Some("1"),
                                Some("0"),
                                None,
                                None,
                                Some("20300"),
                                None,
                            ],
                        ],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        altibase_read(&mut r).unwrap();
        let got = r.out;
        assert_eq!(got.version, "7.3.0.0.1");
        let dirs = find(&got, SCOPE_SERVER, "MEM_DB_DIR");
        assert_eq!(dirs.value.as_deref(), Some("/a/dbs0,/a/dbs1"));
        assert_eq!(dirs.kind.as_deref(), Some("list"));
        assert!(dirs.host_specific && find(&got, SCOPE_SERVER, "PORT_NO").host_specific);

        let mut out = SyncScript::default();
        altibase_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "QUERY_TIMEOUT", Some("300"), None),
                    change(
                        SCOPE_SERVER,
                        "DEFAULT_DATE_FORMAT",
                        Some("YYYY-MM-DD"),
                        None,
                    ),
                    change(SCOPE_SERVER, "MEM_MAX_DB_SIZE", Some("4G"), Some(true)),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "ALTER SYSTEM SET QUERY_TIMEOUT = 300",
                "ALTER SYSTEM SET DEFAULT_DATE_FORMAT = 'YYYY-MM-DD'",
            ]
        );
        assert!(out
            .warnings
            .iter()
            .any(|w| w.contains("«MEM_MAX_DB_SIZE»") && w.contains("altibase.properties")));

        let mut out = SyncScript::default();
        machbase_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "TRACE_LOG_LEVEL", Some("277"), None),
                    change(SCOPE_SERVER, "PORT_NO", Some("5656"), None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec!["ALTER SYSTEM SET TRACE_LOG_LEVEL = 277"]
        );
        assert!(out
            .warnings
            .iter()
            .any(|w| w.contains("«PORT_NO»") && w.contains("machbase.conf")));
    }

    #[test]
    fn dameng() {
        let mut c = Canned {
            replies: vec![
                (
                    "V$INSTANCE",
                    set(
                        &["SVR_VERSION", "BUILD_VERSION"],
                        vec![vec![
                            Some("DM Database Server 64 V8"),
                            Some("DM Database Server 64 V8 03134284194-20240703"),
                        ]],
                    ),
                ),
                (
                    "V$DM_INI",
                    set(
                        &[
                            "PARA_NAME",
                            "PARA_VALUE",
                            "FILE_VALUE",
                            "DEFAULT_VALUE",
                            "DESCRIPTION",
                            "PARA_TYPE",
                        ],
                        vec![
                            vec![
                                Some("BUFFER"),
                                Some("1000"),
                                Some("2000"),
                                Some("1000"),
                                Some("Buffer pages"),
                                Some("IN FILE"),
                            ],
                            vec![
                                Some("MAX_SESSIONS"),
                                Some("100"),
                                Some("100"),
                                Some("10000"),
                                None,
                                Some("IN FILE"),
                            ],
                            vec![
                                Some("SVR_LOG"),
                                Some("0"),
                                Some("0"),
                                Some("0"),
                                None,
                                Some("SYS"),
                            ],
                            vec![
                                Some("PORT_NUM"),
                                Some("5236"),
                                Some("5236"),
                                Some("5236"),
                                None,
                                Some("READ ONLY"),
                            ],
                        ],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        dameng_read(&mut r).unwrap();
        let got = r.out;
        assert!(got.version.contains("03134284194"));
        let b = find(&got, SCOPE_SERVER, "BUFFER");
        assert_eq!(b.restart, Some(true));
        assert!(b.pending_restart);
        assert_eq!(find(&got, SCOPE_SERVER, "SVR_LOG").restart, Some(false));
        let p = find(&got, SCOPE_SERVER, "PORT_NUM");
        assert!(p.read_only && p.host_specific);

        let mut out = SyncScript::default();
        dameng_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "BUFFER", Some("2000"), Some(true)),
                    change(SCOPE_SERVER, "SVR_LOG", Some("1"), Some(false)),
                    change(SCOPE_SERVER, "SQL_TRACE_MASK", Some("2:3"), Some(false)),
                    change(SCOPE_SERVER, "CKPT_DIRTY_PAGES", Some("0.5"), Some(false)),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "CALL SP_SET_PARA_VALUE(2, 'BUFFER', 2000)",
                "CALL SP_SET_PARA_VALUE(1, 'SVR_LOG', 1)",
                "CALL SP_SET_PARA_STRING_VALUE(1, 'SQL_TRACE_MASK', '2:3')",
                "CALL SP_SET_PARA_DOUBLE_VALUE(1, 'CKPT_DIRTY_PAGES', 0.5)",
            ]
        );
        assert!(out
            .warnings
            .iter()
            .any(|w| w.contains("tomar efecto: BUFFER")));
    }
}
