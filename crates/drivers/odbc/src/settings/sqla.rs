//! SQL Anywhere: the server's configuration properties
//! (`sa_eng_properties`), the database's PUBLIC options (`SYSOPTIONS`) and
//! the properties fixed when it was created (`sa_db_properties`); script
//! `sa_server_option` and `SET OPTION PUBLIC.…`.

use super::{kind_of, lit, plain, Reader, Warn};
use dbine_driver::settings::{Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{Result, SyncScript};

/// Server properties `sa_server_option` changes while it runs: (name,
/// unit).
const RUNTIME: &[(&str, Option<&str>)] = &[
    ("AutoMultiProgrammingLevel", None),
    ("CollectStatistics", None),
    ("ConsoleLogMaxSize", Some("B")),
    ("IdleTimeout", Some("min")),
    ("LivenessTimeout", Some("s")),
    ("MaxMultiProgrammingLevel", None),
    ("MinMultiProgrammingLevel", None),
    ("RememberLastPlan", None),
    ("RememberLastStatement", None),
    ("RequestLogging", None),
    ("RequestLogMaxSize", Some("B")),
    ("RequestLogNumFiles", None),
    ("RequestTiming", None),
];

/// Server properties fixed by the server's start options: (name, unit,
/// read only, host specific).
const STARTUP: &[(&str, Option<&str>, bool, bool)] = &[
    ("MaxCacheSize", Some("kB"), false, false),
    ("MinCacheSize", Some("kB"), false, false),
    ("PageSize", Some("B"), false, false),
    ("CharSet", None, true, false),
    ("DefaultCollation", None, true, false),
    ("DefaultNcharCollation", None, true, false),
    ("LicenseType", None, true, false),
    ("LicenseCount", None, true, false),
    ("TempDir", None, false, true),
    ("ConsoleLogFile", None, false, true),
    ("RequestLogFile", None, false, true),
    ("CommandLine", None, false, true),
];

/// Database properties set when it was created.
const CREATION: &[&str] = &[
    "CharSet",
    "Collation",
    "NcharCharSet",
    "NcharCollation",
    "PageSize",
    "Encryption",
    "Checksum",
    "CaseSensitive",
    "BlankPadding",
];

pub(super) fn read(r: &mut Reader, database: bool) -> Result<()> {
    if let Some(s) = r.q_quiet(
        "SELECT PROPERTY('ProductVersion') AS v, PROPERTY('ProductName') AS p",
        &[],
    )? {
        r.out.version = s.text("v").unwrap_or_default();
        r.out.edition = s.text("p");
    }
    if let Some(s) = r.q(
        "las propiedades del servidor (sa_eng_properties)",
        "SELECT PropName, PropDescription, Value FROM sa_eng_properties() ORDER BY PropName",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = s.get(i, "PropName").map(str::to_string) else {
                continue;
            };
            let value = s.get(i, "Value").map(str::to_string);
            let description = s.get(i, "PropDescription").map(str::to_string);
            if let Some((_, u)) = RUNTIME.iter().find(|(n, _)| *n == name) {
                r.push(
                    Setting {
                        category: Some("sa_server_option".into()),
                        unit: u.map(str::to_string),
                        kind: value.as_deref().and_then(kind_of),
                        description,
                        restart: Some(false),
                        ..Setting::server(name, value)
                    },
                    false,
                );
            } else if let Some((_, u, ro, host)) = STARTUP.iter().find(|(n, ..)| *n == name) {
                // The command line may carry an encryption key (-ek).
                let secret = name == "CommandLine";
                r.push(
                    Setting {
                        category: Some("Server options".into()),
                        unit: u.map(str::to_string),
                        kind: value.as_deref().and_then(kind_of),
                        description,
                        restart: if *ro { None } else { Some(true) },
                        read_only: *ro,
                        host_specific: *host,
                        ..Setting::server(name, value)
                    },
                    secret,
                );
            }
        }
    }
    if !database {
        return Ok(());
    }
    if let Some(s) = r.q(
        "las opciones de la base (SYS.SYSOPTIONS)",
        "SELECT \"option\", \"setting\" FROM SYS.SYSOPTIONS WHERE \"user_name\" = 'PUBLIC' ORDER BY 1",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = s.get(i, "option").map(str::to_string) else {
                continue;
            };
            // An empty setting is a value too ('' for a default-less option).
            let value = s.rows[i].get(1).cloned().flatten();
            let secret = super::secret_name(&name);
            r.push(
                Setting {
                    category: Some("PUBLIC options".into()),
                    kind: value.as_deref().and_then(kind_of),
                    source: Some("PUBLIC".into()),
                    restart: Some(false),
                    ..Setting::database(name, value)
                },
                secret,
            );
        }
    }
    if let Some(s) = r.q_quiet(
        "SELECT PropName, PropDescription, Value FROM sa_db_properties(DB_ID()) ORDER BY PropName",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = s.get(i, "PropName").filter(|n| CREATION.contains(n)) else {
                continue;
            };
            let value = s.get(i, "Value").map(str::to_string);
            r.push(
                Setting {
                    category: Some("Database properties".into()),
                    kind: value.as_deref().and_then(kind_of),
                    description: s.get(i, "PropDescription").map(str::to_string),
                    read_only: true,
                    ..Setting::database(name, value)
                },
                false,
            );
        }
    }
    Ok(())
}

pub(super) fn script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    let mut runtime = false;
    for c in &changes.settings {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        match c.scope.as_str() {
            SCOPE_SERVER => {
                if RUNTIME.iter().any(|(n, _)| *n == c.name) {
                    let Some(v) = &c.value else {
                        w.no_default(c, "sa_server_option");
                        continue;
                    };
                    w.stmt(format!(
                        "CALL sa_server_option({}, {})",
                        lit(&c.name),
                        lit(v)
                    ));
                    runtime = true;
                } else if STARTUP.iter().any(|(n, _, ro, _)| *n == c.name && !ro) {
                    w.push(format!(
                        "«{}» se fija con las opciones de arranque del servidor (dbsrv, el archivo de configuración o el \
                         servicio): cambialo ahí y reiniciá el servidor.",
                        c.name
                    ));
                } else {
                    w.read_only(c);
                }
            }
            SCOPE_DATABASE => {
                if CREATION.contains(&c.name.as_str()) {
                    w.push(format!(
                        "«{}» se fija al crear la base (dbinit): quedó afuera.",
                        c.name
                    ));
                    continue;
                }
                let Some(v) = &c.value else {
                    w.push(format!(
                        "«{}»: SQL Anywhere no borra la opción de PUBLIC; asignale su valor por omisión a mano: quedó afuera.",
                        c.name
                    ));
                    continue;
                };
                w.stmt(format!("SET OPTION PUBLIC.{} = {}", c.name, lit(v)));
            }
            _ => w.bad_scope(c),
        }
    }
    if runtime {
        w.push(
            "sa_server_option dura hasta que el servidor se reinicia: para que quede, agregá la opción a la línea de \
             comandos del servidor.",
        );
    }
    if changes.settings.iter().any(|c| c.scope == SCOPE_DATABASE) {
        w.push(
            "SET OPTION PUBLIC rige en la base de la conexión que corra el script y necesita el privilegio SET ANY \
             PUBLIC OPTION (o DBA).",
        );
    }
    w.extensions_left(
        &changes.extensions,
        "SQL Anywhere no tiene extensiones que se instalen por script",
    );
    w.finish();
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn reads_server_and_database() {
        let mut c = Canned {
            replies: vec![
                (
                    "ProductVersion",
                    set(
                        &["v", "p"],
                        vec![vec![Some("17.0.11.7058"), Some("SQL Anywhere")]],
                    ),
                ),
                (
                    "sa_eng_properties",
                    set(
                        &["PropName", "PropDescription", "Value"],
                        vec![
                            vec![Some("IdleTimeout"), Some("Idle timeout"), Some("240")],
                            vec![Some("MaxCacheSize"), Some("Max cache size"), Some("262144")],
                            vec![Some("CacheHits"), Some("Cache hits"), Some("12345")],
                            vec![
                                Some("CommandLine"),
                                Some("Command line"),
                                Some("dbsrv17 -ek secret demo.db"),
                            ],
                        ],
                    ),
                ),
                (
                    "SYSOPTIONS",
                    set(
                        &["option", "setting"],
                        vec![
                            vec![Some("ansi_nulls"), Some("On")],
                            vec![Some("isolation_level"), Some("0")],
                        ],
                    ),
                ),
                (
                    "sa_db_properties",
                    set(
                        &["PropName", "PropDescription", "Value"],
                        vec![
                            vec![Some("Collation"), Some("Collation"), Some("UCA")],
                            vec![Some("ConnCount"), Some("Connections"), Some("3")],
                        ],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read(&mut r, true).unwrap();
        let got = r.out;
        assert_eq!(got.version, "17.0.11.7058");
        let it = find(&got, SCOPE_SERVER, "IdleTimeout");
        assert_eq!(it.unit.as_deref(), Some("min"));
        assert_eq!(it.restart, Some(false));
        assert_eq!(find(&got, SCOPE_SERVER, "MaxCacheSize").restart, Some(true));
        assert!(!got
            .settings
            .iter()
            .any(|s| s.name == "CacheHits" || s.name == "ConnCount"));
        let cl = find(&got, SCOPE_SERVER, "CommandLine");
        assert!(cl.value.is_none() && cl.hash.is_some() && cl.host_specific);
        assert_eq!(
            find(&got, SCOPE_DATABASE, "ansi_nulls").kind.as_deref(),
            Some("bool")
        );
        assert!(find(&got, SCOPE_DATABASE, "Collation").read_only);
    }

    #[test]
    fn script_options() {
        let mut out = SyncScript::default();
        script(
            &SettingsChanges {
                database: Some("demo".into()),
                settings: vec![
                    change(SCOPE_SERVER, "IdleTimeout", Some("30"), Some(false)),
                    change(SCOPE_SERVER, "MaxCacheSize", Some("524288"), Some(true)),
                    change(SCOPE_DATABASE, "ansi_nulls", Some("Off"), None),
                    change(SCOPE_DATABASE, "isolation_level", None, None),
                    change(SCOPE_DATABASE, "Collation", Some("1252LATIN1"), None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "CALL sa_server_option('IdleTimeout', '30')",
                "SET OPTION PUBLIC.ansi_nulls = 'Off'",
            ]
        );
        let all = out.warnings.join("\n");
        assert!(
            all.contains("«MaxCacheSize» se fija con las opciones de arranque"),
            "{all}"
        );
        assert!(all.contains("«isolation_level»"), "{all}");
        assert!(
            all.contains("«Collation» se fija al crear la base"),
            "{all}"
        );
    }
}
