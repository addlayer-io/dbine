//! SAP ASE: the configuration parameters (`master..sysconfigures` with the
//! values in use from `syscurconfigs`) and the database's `sp_dboption`s
//! (from `sp_helpdb`); script `sp_configure` and `sp_dboption`.

use super::{has_any, kind_of, lit, Reader, Warn};
use dbine_driver::settings::{Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{Result, SyncScript};

/// The database options `sp_dboption` sets (as `sp_helpdb` lists them).
const DBOPTIONS: &[&str] = &[
    "abort tran on log full",
    "allow incremental dumps",
    "allow nulls by default",
    "allow wide dol rows",
    "async log service",
    "auto identity",
    "dbo use only",
    "ddl in tran",
    "deferred table allocation",
    "delayed commit",
    "enforce dump tran sequence",
    "full logging for all",
    "full logging for alter table",
    "full logging for reorg rebuild",
    "full logging for select into",
    "identity in nonunique index",
    "no chkpt on recovery",
    "no free space acctg",
    "read only",
    "scratch database",
    "select into/bulkcopy/pllsort",
    "single user",
    "trunc log on chkpt",
    "unique auto_identity index",
];

/// `syscurconfigs.unit` as the contract's unit.
fn unit(u: &str) -> Option<&'static str> {
    Some(match u.trim().to_ascii_lowercase().as_str() {
        "bytes" => "B",
        "kilobytes" => "kB",
        "megabytes" => "MB",
        "memory pages(2k)" => "2kB",
        "seconds" => "s",
        "milliseconds" => "ms",
        "microseconds" => "us",
        "minutes" => "min",
        _ => return None,
    })
}

/// `@@version`: `Adaptive Server Enterprise/16.0 SP04 PL04/EBF …` →
/// (`16.0 SP04 PL04`, `Adaptive Server Enterprise`).
fn version(v: &str) -> (String, Option<String>) {
    let mut parts = v.split('/');
    let product = parts
        .next()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    match parts.next() {
        Some(ver) => (ver.trim().to_string(), product),
        None => (v.trim().to_string(), None),
    }
}

pub(super) fn read(r: &mut Reader, database: Option<&str>) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT @@version AS v", &[])? {
        if let Some(v) = s.text("v") {
            let (ver, ed) = version(&v);
            r.out.version = ver;
            r.out.edition = ed;
        }
    }
    if let Some(s) = r.q(
        "la configuración del servidor (master..sysconfigures, syscurconfigs)",
        "SELECT c.name AS cfg_name, c.value AS cfg_value, c.value2 AS cfg_value2, g.name AS cfg_group, cc.* \
         FROM master.dbo.sysconfigures c \
         JOIN master.dbo.syscurconfigs cc ON cc.config = c.config \
         LEFT JOIN master.dbo.sysconfigures g ON g.config = c.parent \
         ORDER BY c.name",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = s.get(i, "cfg_name").map(str::to_string) else {
                continue;
            };
            let run = s.get(i, "value2").or(s.get(i, "value")).map(str::to_string);
            let config = s
                .get(i, "cfg_value2")
                .or(s.get(i, "cfg_value"))
                .map(str::to_string);
            let u = s.get(i, "unit").unwrap_or("").to_ascii_lowercase();
            let ty = s.get(i, "type").unwrap_or("").to_ascii_lowercase();
            let text = run.as_deref().is_some_and(|v| v.parse::<f64>().is_err());
            let st = Setting {
                category: s.get(i, "cfg_group").map(str::to_string),
                unit: unit(&u).map(str::to_string),
                kind: if u == "switch" {
                    Some("bool".into())
                } else if text {
                    Some("string".into())
                } else {
                    run.as_deref().and_then(kind_of).filter(|k| k != "bool")
                },
                default: s.get(i, "defvalue").map(str::to_string),
                restart: if ty.contains("static") {
                    Some(true)
                } else if ty.contains("dynamic") {
                    Some(false)
                } else {
                    None
                },
                pending_restart: config.is_some() && config != run,
                read_only: ty.contains("read"),
                host_specific: text && has_any(&name, &["file", "path", "directory"]),
                ..Setting::server(name.clone(), run)
            };
            r.push(st, has_any(&name, &["password"]) && text);
        }
    }
    let Some(db) = database else {
        return Ok(());
    };
    if let Some(s) = r.q(
        "las opciones de la base (sp_helpdb)",
        &format!("EXEC sp_helpdb {}", lit(db)),
        &[],
    )? {
        let status = s.text("status").unwrap_or_default();
        let set: Vec<String> = status
            .split(',')
            .map(|o| o.trim().to_ascii_lowercase())
            .filter(|o| !o.is_empty() && o != "no options set")
            .collect();
        for o in DBOPTIONS {
            r.push(
                Setting {
                    category: Some("sp_dboption".into()),
                    kind: Some("bool".into()),
                    restart: Some(false),
                    ..Setting::database(*o, Some(set.iter().any(|x| x == o).to_string()))
                },
                false,
            );
        }
        for o in set.iter().filter(|o| !DBOPTIONS.contains(&o.as_str())) {
            r.push(
                Setting {
                    category: Some("sp_helpdb".into()),
                    read_only: true,
                    ..Setting::database(o.clone(), Some("true".into()))
                },
                false,
            );
        }
        if let Some(d) = s.text("durability") {
            r.push(
                Setting {
                    category: Some("sp_helpdb".into()),
                    kind: Some("enum".into()),
                    read_only: true,
                    ..Setting::database("durability", Some(d))
                },
                false,
            );
        }
    }
    Ok(())
}

/// A value for `sp_dboption`: `true` or `false`.
fn on(v: Option<&str>) -> Option<bool> {
    match v.map(|v| v.trim().to_ascii_lowercase()) {
        None => Some(false),
        Some(v) => match v.as_str() {
            "true" | "on" | "1" | "yes" => Some(true),
            "false" | "off" | "0" | "no" => Some(false),
            _ => None,
        },
    }
}

pub(super) fn script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    let mut options = Vec::new();
    for c in &changes.settings {
        if c.name.trim().is_empty() || c.name.chars().any(char::is_control) {
            w.bad_name(c);
            continue;
        }
        match c.scope.as_str() {
            SCOPE_SERVER => {
                let name = lit(&c.name);
                w.stmt(match c.value.as_deref() {
                    None => format!("EXEC sp_configure {name}, 0, 'DEFAULT'"),
                    Some(v) if v.trim().parse::<i64>().is_ok() => {
                        format!("EXEC sp_configure {name}, {}", v.trim())
                    }
                    Some(v) => format!("EXEC sp_configure {name}, 0, {}", lit(v)),
                });
                w.restart_if(c);
            }
            SCOPE_DATABASE => {
                if !DBOPTIONS.contains(&c.name.as_str()) {
                    w.read_only(c);
                    continue;
                }
                let Some(db) = changes.database.as_deref().filter(|d| !d.trim().is_empty()) else {
                    w.no_database(c);
                    continue;
                };
                let Some(on) = on(c.value.as_deref()) else {
                    w.push(format!(
                        "«{}»: «{}» no es verdadero ni falso: quedó afuera.",
                        c.name,
                        c.value.as_deref().unwrap_or_default()
                    ));
                    continue;
                };
                options.push(format!(
                    "EXEC sp_dboption {}, {}, {on}",
                    lit(db),
                    lit(&c.name)
                ));
            }
            _ => w.bad_scope(c),
        }
    }
    if !options.is_empty() {
        let db = changes.database.as_deref().unwrap_or_default();
        w.stmt("USE master");
        for o in options {
            w.stmt(o);
        }
        w.stmt(format!(
            "USE {}",
            dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Bracket, db)
        ));
        w.stmt("CHECKPOINT");
        w.push("sp_dboption corre en master y la opción toma efecto después del CHECKPOINT en la base.");
    }
    if changes.settings.iter().any(|c| c.scope == SCOPE_SERVER) {
        w.push(
            "sp_configure guarda los cambios en el archivo de configuración del servidor; los parámetros estáticos \
             toman efecto al reiniciar.",
        );
    }
    w.extensions_left(
        &changes.extensions,
        "SAP ASE no instala extensiones por script (las opciones con licencia se activan con sp_lmconfig)",
    );
    w.finish();
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn reads_parameters_and_database_options() {
        let mut c = Canned {
            replies: vec![
                (
                    "@@version",
                    set(
                        &["v"],
                        vec![vec![Some("Adaptive Server Enterprise/16.0 SP04 PL04/EBF 30399 SMP/P/x86_64")]],
                    ),
                ),
                (
                    "sysconfigures",
                    set(
                        &[
                            "cfg_name", "cfg_value", "cfg_value2", "cfg_group", "config", "value", "value2",
                            "defvalue", "type", "unit",
                        ],
                        vec![
                            vec![
                                Some("max memory"), Some("300000"), None, Some("Memory Use"), Some("104"),
                                Some("250000"), None, Some("229376"), Some("dynamic"), Some("memory pages(2k)"),
                            ],
                            vec![
                                Some("number of user connections"), Some("50"), None, Some("User Environment"),
                                Some("103"), Some("25"), None, Some("25"), Some("static"), Some("number"),
                            ],
                            vec![
                                Some("allow updates to system tables"), Some("0"), None, Some("General"),
                                Some("102"), Some("0"), None, Some("0"), Some("dynamic"), Some("switch"),
                            ],
                            vec![
                                Some("default character set id"), Some("190"), None, Some("Languages"),
                                Some("131"), Some("190"), None, Some("1"), Some("static"), Some("id"),
                            ],
                        ],
                    ),
                ),
                (
                    "sp_helpdb",
                    set(
                        &["name", "status", "durability"],
                        vec![vec![Some("ventas"), Some("select into/bulkcopy/pllsort, trunc log on chkpt, mixed log and data"), Some("full")]],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read(&mut r, Some("ventas")).unwrap();
        let got = r.out;
        assert_eq!(got.version, "16.0 SP04 PL04");
        assert_eq!(got.edition.as_deref(), Some("Adaptive Server Enterprise"));
        let mm = find(&got, SCOPE_SERVER, "max memory");
        assert_eq!(mm.unit.as_deref(), Some("2kB"));
        assert_eq!(mm.value.as_deref(), Some("250000"));
        assert_eq!(mm.restart, Some(false));
        assert!(mm.pending_restart);
        let uc = find(&got, SCOPE_SERVER, "number of user connections");
        assert_eq!(uc.restart, Some(true));
        assert_eq!(uc.kind.as_deref(), Some("integer"));
        assert_eq!(uc.category.as_deref(), Some("User Environment"));
        assert_eq!(
            find(&got, SCOPE_SERVER, "allow updates to system tables")
                .kind
                .as_deref(),
            Some("bool")
        );
        assert_eq!(
            find(&got, SCOPE_DATABASE, "trunc log on chkpt")
                .value
                .as_deref(),
            Some("true")
        );
        assert_eq!(
            find(&got, SCOPE_DATABASE, "single user").value.as_deref(),
            Some("false")
        );
        assert!(find(&got, SCOPE_DATABASE, "mixed log and data").read_only);
        assert!(find(&got, SCOPE_DATABASE, "durability").read_only);
    }

    #[test]
    fn script_sp_configure_and_sp_dboption() {
        let mut out = SyncScript::default();
        script(
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(SCOPE_SERVER, "max memory", Some("300000"), Some(false)),
                    change(
                        SCOPE_SERVER,
                        "number of user connections",
                        Some("50"),
                        Some(true),
                    ),
                    change(
                        SCOPE_SERVER,
                        "default sortorder",
                        Some("bin_utf8"),
                        Some(true),
                    ),
                    change(SCOPE_SERVER, "lock scheme", None, Some(false)),
                    change(SCOPE_DATABASE, "trunc log on chkpt", Some("true"), None),
                    change(SCOPE_DATABASE, "single user", None, None),
                    change(SCOPE_DATABASE, "mixed log and data", Some("false"), None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "EXEC sp_configure 'max memory', 300000",
                "EXEC sp_configure 'number of user connections', 50",
                "EXEC sp_configure 'default sortorder', 0, 'bin_utf8'",
                "EXEC sp_configure 'lock scheme', 0, 'DEFAULT'",
                "USE master",
                "EXEC sp_dboption 'ventas', 'trunc log on chkpt', true",
                "EXEC sp_dboption 'ventas', 'single user', false",
                "USE [ventas]",
                "CHECKPOINT",
            ]
        );
        let all = out.warnings.join("\n");
        assert!(
            all.contains("number of user connections, default sortorder"),
            "{all}"
        );
        assert!(
            all.contains("«mixed log and data» no se puede cambiar"),
            "{all}"
        );
    }
}
