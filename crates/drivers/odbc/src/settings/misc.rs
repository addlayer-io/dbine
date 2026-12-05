//! The rest of the engines with a readable configuration: MonetDB,
//! CUBRID, NuoDB, SQream, MaxDB, OpenEdge, Ingres and Ignite 2.

use super::{at, cell, has_any, kind_of, num_or_lit, pick, plain, Reader, Warn};
use dbine_driver::settings::{Setting, SettingsChanges};
use dbine_driver::{Result, SyncScript};

// ------------------------------------------------------------------ MonetDB

/// Read only: MonetDB's settings are `mserver5`'s options and monetdbd's
/// database properties (`monetdb set`), not SQL.
pub(super) fn monetdb_read(r: &mut Reader) -> Result<()> {
    let Some(s) = r.q(
        "el entorno del servidor (sys.environment)",
        "SELECT name, value FROM sys.environment ORDER BY name",
        &[],
    )?
    else {
        return Ok(());
    };
    let mut release = None;
    for i in 0..s.rows.len() {
        let Some(name) = cell(&s, i, "name") else {
            continue;
        };
        let value = cell(&s, i, "value");
        match name.as_str() {
            "monet_version" => r.out.version = value.clone().unwrap_or_default(),
            "monet_release" => release = value.clone(),
            _ => {}
        }
        if matches!(
            name.as_str(),
            "monet_version" | "monet_release" | "monet_pid"
        ) {
            continue;
        }
        r.push(
            Setting {
                kind: value.as_deref().and_then(kind_of),
                restart: Some(true),
                host_specific: has_any(
                    &name,
                    &[
                        "path",
                        "port",
                        "uri",
                        "listenaddr",
                        "usock",
                        "dbfarm",
                        "dbname",
                        "hostname",
                    ],
                ),
                ..Setting::server(name, value)
            },
            false,
        );
    }
    r.out.edition = release;
    Ok(())
}

// ------------------------------------------------------------------ CUBRID

/// The parameters `GET SYSTEM PARAMETERS` reads (those CUBRID lets SQL
/// change); the rest live only in cubrid.conf.
const CUBRID_PARAMS: &[&str] = &[
    "add_column_update_hard_default",
    "alter_table_change_type_strict",
    "ansi_quotes",
    "block_ddl_statement",
    "block_nowhere_statement",
    "call_stack_dump_on_error",
    "compat_numeric_division_scale",
    "deadlock_detection_interval_in_secs",
    "default_week_format",
    "error_log_level",
    "error_log_warning",
    "group_concat_max_len",
    "intl_check_input_string",
    "intl_date_lang",
    "intl_number_lang",
    "isolation_level",
    "lock_timeout",
    "no_backslash_escapes",
    "only_full_group_by",
    "optimization_level",
    "oracle_style_empty_string",
    "pipes_as_concat",
    "plus_as_concat",
    "query_trace",
    "require_like_escape_character",
    "return_null_on_function_errors",
    "sql_trace_execution_plan",
    "sql_trace_slow",
    "string_max_size_bytes",
    "unicode_input_normalization",
    "unicode_output_normalization",
    "update_use_attribute_references",
];

/// `GET SYSTEM PARAMETERS`' reply: `name=value[;name=value…]`.
fn cubrid_pairs(text: &str) -> Vec<(String, String)> {
    text.split(';')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

pub(super) fn cubrid_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT VERSION() AS v", &[])? {
        r.out.version = s.text("v").unwrap_or_default();
    }
    let mut read = 0;
    for p in CUBRID_PARAMS {
        let Some(s) = r.q_quiet(&format!("GET SYSTEM PARAMETERS '{p}'"), &[])? else {
            continue;
        };
        for i in 0..s.rows.len() {
            let Some(text) = at(&s, i, 0) else {
                continue;
            };
            for (name, value) in cubrid_pairs(text) {
                read += 1;
                r.push(
                    Setting {
                        kind: kind_of(&value),
                        restart: Some(false),
                        ..Setting::server(name, Some(value))
                    },
                    false,
                );
            }
        }
    }
    r.note(if read == 0 {
        "No se pudo leer ningún parámetro con GET SYSTEM PARAMETERS."
    } else {
        "CUBRID solo deja leer por SQL los parámetros que se pueden cambiar en línea; el resto está en cubrid.conf."
    });
    Ok(())
}

pub(super) fn cubrid_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        let Some(v) = &c.value else {
            w.no_default(c, "CUBRID");
            continue;
        };
        if v.contains([';', '=', '\'']) {
            w.push(format!(
                "«{}»: el valor tiene «;», «=» o comillas, que SET SYSTEM PARAMETERS no acepta: quedó afuera.",
                c.name
            ));
            continue;
        }
        w.stmt(format!("SET SYSTEM PARAMETERS '{}={}'", c.name, v.trim()));
    }
    if !w.out.statements.is_empty() {
        w.push(
            "SET SYSTEM PARAMETERS dura hasta que se reinicia el servidor: para que quede, cambialo también en \
             cubrid.conf.",
        );
    }
    w.extensions_left(
        &changes.extensions,
        "CUBRID no instala extensiones por script",
    );
    w.finish();
}

// ------------------------------------------------------------------ NuoDB

pub(super) fn nuodb_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT GETRELEASEVERSION() AS v FROM DUAL", &[])? {
        r.out.version = s.text("v").unwrap_or_default();
    }
    if let Some(s) = r.q(
        "las propiedades del sistema (SYSTEM.PROPERTIES)",
        "SELECT * FROM SYSTEM.PROPERTIES",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = pick(&s, i, &["PROPERTY", "NAME"]).map(str::to_string) else {
                continue;
            };
            let value = cell(&s, i, "VALUE");
            let secret = super::secret_name(&name);
            r.push(
                Setting {
                    kind: value.as_deref().and_then(kind_of),
                    description: cell(&s, i, "DESCRIPTION"),
                    restart: Some(false),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    Ok(())
}

pub(super) fn nuodb_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        let Some(v) = &c.value else {
            w.no_default(c, "NuoDB");
            continue;
        };
        w.stmt(format!(
            "SET SYSTEM PROPERTY {} = {}",
            c.name.to_ascii_uppercase(),
            num_or_lit(v)
        ));
    }
    if !w.out.statements.is_empty() {
        w.push(
            "SET SYSTEM PROPERTY necesita el rol ADMINISTRATOR, no se deshace con ROLLBACK y toma efecto en hasta 15 \
             segundos.",
        );
    }
    w.extensions_left(
        &changes.extensions,
        "NuoDB no instala extensiones por script",
    );
    w.finish();
}

// ------------------------------------------------------------------ SQream

pub(super) fn sqream_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT SHOW_VERSION()", &[])? {
        r.out.version = at(&s, 0, 0).unwrap_or_default().to_string();
    }
    let Some(s) = r.q(
        "los parámetros (sqream_catalog.parameters)",
        "SELECT * FROM sqream_catalog.parameters",
        &[],
    )?
    else {
        return Ok(());
    };
    // Documented as (name, value, default, scope, description).
    let col = |names: &[&str], pos: usize| -> usize {
        names
            .iter()
            .find_map(|n| s.cols.iter().position(|c| c.trim().eq_ignore_ascii_case(n)))
            .unwrap_or(pos)
    };
    let (n, v, d, sc, ds) = (
        col(&["flag_name", "name", "parameter_name"], 0),
        col(&["value", "actual_value", "flag_value"], 1),
        col(&["default_value", "default"], 2),
        col(&["scope", "level"], 3),
        col(&["description"], 4),
    );
    for i in 0..s.rows.len() {
        let Some(name) = at(&s, i, n).map(str::to_string) else {
            continue;
        };
        let value = at(&s, i, v).map(str::to_string);
        let secret = super::secret_name(&name);
        r.push(
            Setting {
                kind: value.as_deref().and_then(kind_of),
                default: at(&s, i, d).map(str::to_string),
                source: at(&s, i, sc).map(str::to_string),
                description: at(&s, i, ds).map(str::to_string),
                ..Setting::server(name, value)
            },
            secret,
        );
    }
    Ok(())
}

pub(super) fn sqream_script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        w.stmt(match &c.value {
            Some(v) => format!("ALTER SYSTEM SET {} = {}", c.name, num_or_lit(v)),
            None => format!("ALTER SYSTEM RESET {}", c.name),
        });
        w.restart_if(c);
    }
    if !w.out.statements.is_empty() {
        w.push(
            "ALTER SYSTEM guarda el valor en la metadata del clúster (lo corre un superusuario); las sesiones abiertas \
             siguen con el anterior.",
        );
    }
    w.extensions_left(
        &changes.extensions,
        "SQream no instala extensiones por script",
    );
    w.finish();
}

// ------------------------------------------------------------------ MaxDB

pub(super) fn maxdb_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT * FROM SYSINFO.VERSION", &[])? {
        let v: Vec<String> = ["MAJORVERSION", "MINORVERSION", "CORRECTIONLEVEL", "BUILD"]
            .iter()
            .filter_map(|c| s.text(c))
            .collect();
        r.out.version = v.join(".");
    }
    let s = match r.q_quiet("SELECT * FROM SYSINFO.ACTIVECONFIGURATION", &[])? {
        Some(s) => Some(s),
        None => r.q(
            "los parámetros de la base (SYSINFO.ACTIVECONFIGURATION, DBPARAMETERS)",
            "SELECT * FROM DBPARAMETERS",
            &[],
        )?,
    };
    if let Some(s) = s {
        for i in 0..s.rows.len() {
            let Some(name) =
                pick(&s, i, &["PARAMETERNAME", "DESCRIPTION", "NAME"]).map(str::to_string)
            else {
                continue;
            };
            let value = cell(&s, i, "VALUE");
            let secret = super::secret_name(&name);
            r.push(
                Setting {
                    kind: value.as_deref().and_then(kind_of),
                    host_specific: has_any(&name, &["directory", "path", "volume_name", "file"]),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    r.note("Los parámetros de MaxDB se cambian con dbmcli (param_directput) o Database Studio, no por SQL.");
    Ok(())
}

// ------------------------------------------------------------------ OpenEdge

pub(super) fn openedge_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT * FROM PUB.\"_DbParams\"", &[])? {
        let col = |suffix: &str| {
            s.cols
                .iter()
                .find(|c| c.to_ascii_lowercase().ends_with(suffix))
                .cloned()
        };
        let (Some(n), Some(v)) = (col("-name"), col("-value")) else {
            return Ok(());
        };
        let d = col("-desc").or_else(|| col("-description"));
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, &n) else {
                continue;
            };
            let value = cell(&s, i, &v);
            r.push(
                Setting {
                    kind: value.as_deref().and_then(kind_of),
                    description: d.as_deref().and_then(|d| cell(&s, i, d)),
                    restart: Some(true),
                    host_specific: has_any(&name, &["path", "dir", "port", "host", "file"]),
                    ..Setting::server(name, value)
                },
                false,
            );
        }
    } else if let Some(s) = r.q(
        "los parámetros de arranque (_Startup)",
        "SELECT * FROM PUB.\"_Startup\"",
        &[],
    )? {
        for (i, c) in s.cols.iter().enumerate() {
            let Some(name) = c.strip_prefix("_Startup-") else {
                continue;
            };
            if name.eq_ignore_ascii_case("Id") {
                continue;
            }
            let value = at(&s, 0, i).map(str::to_string);
            r.push(
                Setting {
                    category: Some("_Startup".into()),
                    kind: value.as_deref().and_then(kind_of),
                    restart: Some(true),
                    host_specific: has_any(name, &["name", "path", "dir"]),
                    ..Setting::server(name, value)
                },
                false,
            );
        }
    }
    r.note(
        "OpenEdge toma estos parámetros al arrancar la base (proserve o su archivo .pf): se cambian ahí, no por SQL.",
    );
    Ok(())
}

// ------------------------------------------------------------------ Ingres

pub(super) fn ingres_read(r: &mut Reader, database: bool) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT dbmsinfo('_version') AS v", &[])? {
        r.out.version = s.text("v").unwrap_or_default();
    }
    r.note(
        "La configuración del servidor de Ingres (config.dat) se cambia con CBF o iisetres y no se lee por SQL: se \
         comparan las capacidades de la base.",
    );
    if !database {
        return Ok(());
    }
    if let Some(s) = r.q(
        "las capacidades de la base (iidbcapabilities)",
        "SELECT cap_capability, cap_value FROM iidbcapabilities ORDER BY cap_capability",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "cap_capability") else {
                continue;
            };
            let value = cell(&s, i, "cap_value");
            r.push(
                Setting {
                    category: Some("iidbcapabilities".into()),
                    kind: value.as_deref().and_then(kind_of),
                    read_only: true,
                    ..Setting::database(name, value)
                },
                false,
            );
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ Ignite 2

pub(super) fn ignite_read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT VERSION FROM SYS.NODES WHERE IS_LOCAL = TRUE", &[])? {
        r.out.version = s.text("VERSION").unwrap_or_default();
    }
    if let Some(s) = r.q(
        "la configuración del nodo (SYS.CONFIGURATION, Ignite 2.14 o posterior)",
        "SELECT * FROM SYS.CONFIGURATION",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "NAME") else {
                continue;
            };
            let value = cell(&s, i, "VALUE");
            let secret = super::secret_name(&name) || has_any(&name, &["keystore", "truststore"]);
            r.push(
                Setting {
                    kind: value.as_deref().and_then(kind_of),
                    restart: Some(true),
                    host_specific: has_any(
                        &name,
                        &[
                            "host",
                            "port",
                            "address",
                            "path",
                            "dir",
                            "consistentid",
                            "nodeid",
                            "instancename",
                        ],
                    ),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    r.note(
        "La configuración de Ignite es la del nodo de la conexión (su XML): se cambia ahí y al reiniciar el nodo; las \
         propiedades distribuidas, con control.sh --property.",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use dbine_driver::settings::{SCOPE_DATABASE, SCOPE_SERVER};

    #[test]
    fn monetdb_environment() {
        let mut c = Canned {
            replies: vec![(
                "sys.environment",
                set(
                    &["name", "value"],
                    vec![
                        vec![Some("gdk_nr_threads"), Some("8")],
                        vec![Some("mapi_port"), Some("50000")],
                        vec![Some("monet_version"), Some("11.51.7")],
                        vec![Some("monet_release"), Some("Aug2024-SP2")],
                    ],
                ),
            )],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        monetdb_read(&mut r).unwrap();
        let got = r.out;
        assert_eq!(got.version, "11.51.7");
        assert_eq!(got.edition.as_deref(), Some("Aug2024-SP2"));
        assert!(find(&got, SCOPE_SERVER, "mapi_port").host_specific);
        assert!(!got.settings.iter().any(|s| s.name == "monet_version"));
    }

    #[test]
    fn cubrid() {
        assert_eq!(
            cubrid_pairs("lock_timeout=-1;isolation_level=4"),
            vec![
                ("lock_timeout".to_string(), "-1".to_string()),
                ("isolation_level".to_string(), "4".to_string())
            ]
        );
        let mut c = Canned {
            replies: vec![
                ("VERSION()", set(&["v"], vec![vec![Some("11.3.0.1089")]])),
                (
                    "'lock_timeout'",
                    set(&["x"], vec![vec![Some("lock_timeout=-1")]]),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        cubrid_read(&mut r).unwrap();
        assert_eq!(
            find(&r.out, SCOPE_SERVER, "lock_timeout").value.as_deref(),
            Some("-1")
        );
        let mut out = SyncScript::default();
        cubrid_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "lock_timeout", Some("10"), None),
                    change(SCOPE_SERVER, "intl_date_lang", Some("x';y"), None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec!["SET SYSTEM PARAMETERS 'lock_timeout=10'"]
        );
        assert!(out.warnings.iter().any(|w| w.contains("intl_date_lang")));
    }

    #[test]
    fn nuodb_and_sqream() {
        let mut c = Canned {
            replies: vec![(
                "SYSTEM.PROPERTIES",
                set(
                    &["PROPERTY", "VALUE", "DESCRIPTION"],
                    vec![vec![
                        Some("IDLE_CONNECTION_TIMEOUT"),
                        Some("0"),
                        Some("Idle timeout"),
                    ]],
                ),
            )],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        nuodb_read(&mut r).unwrap();
        assert_eq!(
            find(&r.out, SCOPE_SERVER, "IDLE_CONNECTION_TIMEOUT")
                .description
                .as_deref(),
            Some("Idle timeout")
        );
        let mut out = SyncScript::default();
        nuodb_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "IDLE_CONNECTION_TIMEOUT", Some("300"), None),
                    change(
                        SCOPE_SERVER,
                        "DEFAULT_ISOLATION_LEVEL",
                        Some("read_committed"),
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
                "SET SYSTEM PROPERTY IDLE_CONNECTION_TIMEOUT = 300",
                "SET SYSTEM PROPERTY DEFAULT_ISOLATION_LEVEL = 'read_committed'",
            ]
        );

        // Unnamed columns: by position.
        let mut c = Canned {
            replies: vec![(
                "sqream_catalog.parameters",
                set(
                    &["c0", "c1", "c2", "c3", "c4"],
                    vec![vec![
                        Some("varcharEncoding"),
                        Some("ascii"),
                        Some("ascii"),
                        Some("default"),
                        Some("Encoding"),
                    ]],
                ),
            )],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        sqream_read(&mut r).unwrap();
        let v = find(&r.out, SCOPE_SERVER, "varcharEncoding");
        assert_eq!(v.default.as_deref(), Some("ascii"));
        assert_eq!(v.source.as_deref(), Some("default"));
        let mut out = SyncScript::default();
        sqream_script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "heartbeatTimeout", Some("111"), None),
                    change(SCOPE_SERVER, "varcharEncoding", None, None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "ALTER SYSTEM SET heartbeatTimeout = 111",
                "ALTER SYSTEM RESET varcharEncoding"
            ]
        );
    }

    #[test]
    fn read_only_engines() {
        let mut c = Canned {
            replies: vec![
                (
                    "ACTIVECONFIGURATION",
                    set(
                        &["PARAMETERNAME", "VALUE"],
                        vec![
                            vec![Some("MAXUSERTASKS"), Some("50")],
                            vec![Some("RUNDIRECTORY"), Some("/sapdb/data/wrk/MAXDB1")],
                        ],
                    ),
                ),
                (
                    "_Startup",
                    set(
                        &["_Startup-Id", "_Startup-Buffs", "_Startup-LockTable"],
                        vec![vec![Some("1"), Some("3000"), Some("8192")]],
                    ),
                ),
                (
                    "iidbcapabilities",
                    set(
                        &["cap_capability", "cap_value"],
                        vec![vec![Some("DB_NAME_CASE"), Some("LOWER")]],
                    ),
                ),
                (
                    "SYS.CONFIGURATION",
                    set(
                        &["NAME", "VALUE"],
                        vec![
                            vec![Some("sslContextFactory.keyStorePassword"), Some("pw")],
                            vec![Some("failureDetectionTimeout"), Some("10000")],
                        ],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        maxdb_read(&mut r).unwrap();
        assert!(find(&r.out, SCOPE_SERVER, "RUNDIRECTORY").host_specific);
        let mut r = Reader::new(&mut c);
        openedge_read(&mut r).unwrap();
        assert_eq!(find(&r.out, SCOPE_SERVER, "Buffs").restart, Some(true));
        assert!(!r.out.settings.iter().any(|s| s.name == "Id"));
        let mut r = Reader::new(&mut c);
        ingres_read(&mut r, true).unwrap();
        assert!(find(&r.out, SCOPE_DATABASE, "DB_NAME_CASE").read_only);
        let mut r = Reader::new(&mut c);
        ignite_read(&mut r).unwrap();
        assert!(
            find(&r.out, SCOPE_SERVER, "sslContextFactory.keyStorePassword")
                .hash
                .is_some()
        );
    }
}
