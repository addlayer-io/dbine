//! Informix and GBase 8s: the ONCONFIG parameters in use
//! (`sysmaster:sysconfig`), the database's logging mode and its DataBlade
//! modules (`sysbldregistered`); script through the SQL admin API
//! (`task('onmode', 'wf', …)`, `task('alter logmode', …)`) and
//! `SYSBldPrepare`.

use super::{kind_of, lit, plain, Reader, Warn};
use dbine_driver::settings::{
    Extension, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE, EXTENSION_UPDATE,
    SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};

/// This instance's own names, paths and devices.
fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.ends_with("PATH")
        || n.ends_with("DIR")
        || n.ends_with("DEV")
        || (n.starts_with("BAR_") && n.ends_with("LOG"))
        || matches!(
            n.as_str(),
            "DBSERVERNAME" | "DBSERVERALIASES" | "SERVERNUM" | "HA_ALIAS" | "CONSOLE" | "MSGPATH"
        )
}

/// `IBM Informix Dynamic Server Version 14.10.FC10` → `14.10.FC10`.
fn version(full: &str) -> String {
    let lower = full.to_ascii_lowercase();
    match lower.rfind("version ") {
        Some(i) => full[i + 8..].trim().to_string(),
        None => full.trim().to_string(),
    }
}

/// A registered DataBlade's id (`bts.3.10`, `spatial.8.22.FC2`): its name
/// and version.
fn blade(id: &str) -> (String, Option<String>) {
    match id.trim().split_once('.') {
        Some((n, v)) => (n.to_string(), Some(v.to_string())),
        None => (id.trim().to_string(), None),
    }
}

pub(super) fn read(r: &mut Reader, database: Option<&str>) -> Result<()> {
    if let Some(s) = r.q_quiet(
        "SELECT DBINFO('version', 'full') AS v, DBINFO('version', 'server-type') AS t FROM systables WHERE tabid = 1",
        &[],
    )? {
        if let Some(v) = s.text("v") {
            r.out.version = version(&v);
        }
        r.out.edition = s.text("t");
    }
    if let Some(s) = r.q(
        "la configuración del servidor (sysmaster:sysconfig)",
        "SELECT cf_name, cf_original, cf_effective, cf_default FROM sysmaster:sysconfig ORDER BY cf_name",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = s.get(i, "cf_name").map(str::to_string) else {
                continue;
            };
            let value = s.get(i, "cf_effective").map(str::to_string);
            let original = s.get(i, "cf_original").map(str::to_string);
            let secret = super::secret_name(&name);
            r.push(
                Setting {
                    category: Some("ONCONFIG".into()),
                    kind: value.as_deref().and_then(kind_of).filter(|k| k != "bool"),
                    default: s.get(i, "cf_default").map(str::to_string),
                    source: Some(if original.is_some() && original != value {
                        "onmode".into()
                    } else {
                        "ONCONFIG".into()
                    }),
                    host_specific: host_specific(&name),
                    ..Setting::server(name, value)
                },
                secret,
            );
        }
    }
    let Some(db) = database else {
        return Ok(());
    };
    if let Some(s) = r.q(
        "el modo de log de la base (sysmaster:sysdatabases)",
        "SELECT * FROM sysmaster:sysdatabases WHERE name = ?",
        &[db],
    )? {
        if !s.rows.is_empty() {
            let flag = |c: &str| s.get(0, c).is_some_and(|v| v != "0");
            let mode = if flag("is_ansi") {
                "ansi"
            } else if flag("is_buff_log") {
                "buffered"
            } else if flag("is_logging") {
                "unbuffered"
            } else {
                "none"
            };
            r.push(
                Setting {
                    category: Some("Database".into()),
                    kind: Some("enum".into()),
                    restart: Some(false),
                    ..Setting::database("logging", Some(mode.into()))
                },
                false,
            );
            for (name, col) in [("nls", "is_nls"), ("case_insensitive", "is_case_insens")] {
                if s.has(col) {
                    r.push(
                        Setting {
                            category: Some("Database".into()),
                            kind: Some("bool".into()),
                            read_only: true,
                            ..Setting::database(name, Some(flag(col).to_string()))
                        },
                        false,
                    );
                }
            }
        }
    }
    // Only a database with DataBlades registered has the table.
    if let Some(s) = r.q_quiet("SELECT bld_id FROM sysbldregistered ORDER BY 1", &[])? {
        for i in 0..s.rows.len() {
            let Some(id) = s.get(i, "bld_id") else {
                continue;
            };
            let (name, version) = blade(id);
            r.out.extensions.push(Extension {
                scope: SCOPE_DATABASE.into(),
                name,
                version,
                kind: "DataBlade".into(),
                status: None,
            });
        }
    }
    Ok(())
}

/// `alter logmode`'s letter for a mode.
fn logmode(v: &str) -> Option<&'static str> {
    Some(match v.trim().to_ascii_lowercase().as_str() {
        "ansi" => "a",
        "buffered" => "b",
        "unbuffered" => "u",
        "none" => "n",
        _ => return None,
    })
}

pub(super) fn script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    let mut server = false;
    for c in &changes.settings {
        match c.scope.as_str() {
            SCOPE_SERVER => {
                if !plain(&c.name, &[]) {
                    w.bad_name(c);
                    continue;
                }
                let Some(v) = &c.value else {
                    w.no_default(c, "Informix");
                    continue;
                };
                w.stmt(format!(
                    "EXECUTE FUNCTION task('onmode', 'wf', {})",
                    lit(&format!("{}={}", c.name.to_ascii_uppercase(), v.trim()))
                ));
                w.restart_if(c);
                server = true;
            }
            SCOPE_DATABASE => {
                if c.name != "logging" {
                    w.read_only(c);
                    continue;
                }
                let Some(db) = changes.database.as_deref().filter(|d| !d.trim().is_empty()) else {
                    w.no_database(c);
                    continue;
                };
                let Some(mode) = c.value.as_deref().and_then(logmode) else {
                    w.push(format!(
                        "«logging»: «{}» no es un modo de log (ansi, buffered, unbuffered, none): quedó afuera.",
                        c.value.as_deref().unwrap_or_default()
                    ));
                    continue;
                };
                w.stmt(format!(
                    "EXECUTE FUNCTION task('alter logmode', {}, '{mode}')",
                    lit(db)
                ));
                w.push(
                    "Cambiar el modo de log de una base puede pedir antes un backup de nivel 0 y nadie conectado a ella.",
                );
                server = true;
            }
            _ => w.bad_scope(c),
        }
    }
    if server {
        w.push(
            "Las funciones task() del SQL admin API corren conectado a la base sysadmin con un usuario DBSA (informix).",
        );
    }
    if changes.settings.iter().any(|c| c.scope == SCOPE_SERVER) {
        w.push(
            "onmode -wf cambia en el momento solo los parámetros dinámicos y los guarda en el archivo ONCONFIG; los \
             demás se cambian en $INFORMIXDIR/etc/$ONCONFIG y toman efecto al reiniciar el servidor.",
        );
    }
    for e in &changes.extensions {
        if !plain(&e.name, &[]) || e.version.as_deref().is_some_and(|v| !plain(v, &['.'])) {
            w.push(format!(
                "«{}» no es un nombre de DataBlade válido: quedó afuera.",
                e.name
            ));
            continue;
        }
        let id = format!("{}.{}", e.name, e.version.as_deref().unwrap_or("*"));
        match e.action.as_str() {
            EXTENSION_INSTALL | EXTENSION_UPDATE => w.stmt(format!(
                "EXECUTE FUNCTION SYSBldPrepare({}, 'create')",
                lit(&id)
            )),
            EXTENSION_REMOVE => {
                w.stmt(format!(
                    "EXECUTE FUNCTION SYSBldPrepare({}, 'drop')",
                    lit(&id)
                ));
                w.push(format!(
                    "Quitar el DataBlade «{}» falla si hay objetos de la base que usan sus tipos o funciones.",
                    e.name
                ));
            }
            other => w.push(format!(
                "Extensión «{}»: acción «{other}» desconocida: quedó afuera.",
                e.name
            )),
        }
    }
    if !changes.extensions.is_empty() {
        w.push(
            "SYSBldPrepare registra el DataBlade en la base de la conexión que corra el script; sus archivos tienen que \
             estar instalados en $INFORMIXDIR/extend del servidor.",
        );
    }
    w.finish();
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn reads_onconfig_logging_and_blades() {
        let mut c = Canned {
            replies: vec![
                (
                    "DBINFO",
                    set(
                        &["v", "t"],
                        vec![vec![
                            Some("IBM Informix Dynamic Server Version 14.10.FC10"),
                            Some("IBM Informix Dynamic Server"),
                        ]],
                    ),
                ),
                (
                    "sysconfig",
                    set(
                        &["cf_name", "cf_original", "cf_effective", "cf_default"],
                        vec![
                            vec![Some("LOCKS"), Some("20000"), Some("40000"), Some("20000")],
                            vec![
                                Some("ROOTPATH"),
                                Some("/opt/ifx/rootdbs"),
                                Some("/opt/ifx/rootdbs"),
                                Some(""),
                            ],
                            vec![
                                Some("DBSERVERNAME"),
                                Some("ol_ifx"),
                                Some("ol_ifx"),
                                Some(""),
                            ],
                        ],
                    ),
                ),
                (
                    "sysdatabases",
                    set(
                        &["name", "is_logging", "is_buff_log", "is_ansi", "is_nls"],
                        vec![vec![
                            Some("ventas"),
                            Some("1"),
                            Some("1"),
                            Some("0"),
                            Some("0"),
                        ]],
                    ),
                ),
                (
                    "sysbldregistered",
                    set(
                        &["bld_id"],
                        vec![vec![Some("bts.3.10")], vec![Some("spatial.8.22.FC2")]],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read(&mut r, Some("ventas")).unwrap();
        let got = r.out;
        assert_eq!(got.version, "14.10.FC10");
        let locks = find(&got, SCOPE_SERVER, "LOCKS");
        assert_eq!(locks.source.as_deref(), Some("onmode"));
        assert_eq!(locks.default.as_deref(), Some("20000"));
        assert_eq!(locks.kind.as_deref(), Some("integer"));
        assert!(find(&got, SCOPE_SERVER, "ROOTPATH").host_specific);
        assert!(find(&got, SCOPE_SERVER, "DBSERVERNAME").host_specific);
        assert_eq!(
            find(&got, SCOPE_DATABASE, "logging").value.as_deref(),
            Some("buffered")
        );
        assert_eq!(
            find(&got, SCOPE_DATABASE, "nls").value.as_deref(),
            Some("false")
        );
        assert!(got
            .extensions
            .iter()
            .any(|e| e.name == "spatial" && e.version.as_deref() == Some("8.22.FC2")));
    }

    #[test]
    fn script_admin_api() {
        let mut out = SyncScript::default();
        script(
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(SCOPE_SERVER, "LOCKS", Some("40000"), None),
                    change(SCOPE_SERVER, "SHMVIRTSIZE", None, None),
                    change(SCOPE_DATABASE, "logging", Some("unbuffered"), None),
                    change(SCOPE_DATABASE, "nls", Some("true"), None),
                ],
                extensions: vec![
                    ext("bts", Some("3.10"), EXTENSION_INSTALL, "DataBlade"),
                    ext("TimeSeries", None, EXTENSION_REMOVE, "DataBlade"),
                ],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "EXECUTE FUNCTION task('onmode', 'wf', 'LOCKS=40000')",
                "EXECUTE FUNCTION task('alter logmode', 'ventas', 'u')",
                "EXECUTE FUNCTION SYSBldPrepare('bts.3.10', 'create')",
                "EXECUTE FUNCTION SYSBldPrepare('TimeSeries.*', 'drop')",
            ]
        );
        let all = out.warnings.join("\n");
        assert!(all.contains("«SHMVIRTSIZE»"), "{all}");
        assert!(all.contains("«nls» no se puede cambiar"), "{all}");
        assert!(all.contains("sysadmin"), "{all}");
    }
}
