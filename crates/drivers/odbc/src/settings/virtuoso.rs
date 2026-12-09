//! Virtuoso: `virtuoso.ini`, read section by section with
//! `cfg_section_name`, `cfg_item_name` and `cfg_item_value` (DBA only),
//! and the VAD packages installed (`vad_check_version`); script
//! `cfg_write`, which takes effect at the next start.

use super::{at, has_any, kind_of, lit, plain, Reader, Warn};
use dbine_driver::settings::{
    Extension, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE, EXTENSION_UPDATE,
    SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};

/// At most this many sections and items per section are read.
const MAX_SECTIONS: usize = 100;
const MAX_ITEMS: usize = 400;

/// VAD packages looked for by name.
const VADS: &[&str] = &[
    "conductor",
    "fct",
    "rdf_mappers",
    "iSPARQL",
    "dbpedia",
    "ods_framework",
    "ods_briefcase",
    "ods_wiki",
    "sparql_demo",
    "tutorial",
    "doc",
    "cartridges",
    "DAV",
];

/// The ini file through the server's own function.
const INI: &str = "virtuoso_ini_path()";

/// Keys naming this host's files, ports and addresses.
fn host_specific(key: &str) -> bool {
    has_any(
        key,
        &["file", "port", "dir", "path", "address", "host", "listen"],
    )
}

fn secret(key: &str) -> bool {
    super::secret_name(key) || has_any(key, &["pwd", "privatekey"])
}

/// `UNION ALL` of one-row selects.
fn union(parts: Vec<String>) -> String {
    parts.join(" UNION ALL ")
}

pub(super) fn read(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet(
        "SELECT sys_stat('st_dbms_ver') AS v, sys_stat('st_dbms_name') AS n",
        &[],
    )? {
        r.out.version = s.text("v").unwrap_or_default();
        r.out.edition = s.text("n");
    }
    vads(r)?;
    let Some(s) = r.q(
        "virtuoso.ini (cfg_section_count, solo para DBA)",
        &format!("SELECT cfg_section_count({INI}) AS n"),
        &[],
    )?
    else {
        return Ok(());
    };
    let n = s
        .get(0, "n")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_SECTIONS);
    if n == 0 {
        return Ok(());
    }
    let sql = union(
        (0..n)
            .map(|i| format!("SELECT cfg_section_name({INI}, {i}) AS s, cfg_item_count({INI}, cfg_section_name({INI}, {i})) AS n"))
            .collect(),
    );
    let Some(sections) = r.q("las secciones de virtuoso.ini", &sql, &[])? else {
        return Ok(());
    };
    for i in 0..sections.rows.len() {
        let (Some(section), Some(count)) = (at(&sections, i, 0), at(&sections, i, 1)) else {
            continue;
        };
        let section = section.to_string();
        let count = count.parse::<usize>().unwrap_or(0).min(MAX_ITEMS);
        if count == 0 {
            continue;
        }
        let sec = lit(&section);
        let sql = union(
            (0..count)
                .map(|j| {
                    format!(
                        "SELECT cfg_item_name({INI}, {sec}, {j}) AS k, \
                         cfg_item_value({INI}, {sec}, cfg_item_name({INI}, {sec}, {j})) AS v"
                    )
                })
                .collect(),
        );
        let Some(items) = r.q(
            &format!("la sección [{section}] de virtuoso.ini"),
            &sql,
            &[],
        )?
        else {
            continue;
        };
        for j in 0..items.rows.len() {
            let Some(key) = at(&items, j, 0).map(str::to_string) else {
                continue;
            };
            let value = at(&items, j, 1).map(str::to_string);
            let secret = secret(&key);
            r.push(
                Setting {
                    category: Some(section.clone()),
                    kind: value.as_deref().and_then(kind_of),
                    source: Some("virtuoso.ini".into()),
                    restart: Some(true),
                    host_specific: host_specific(&key),
                    ..Setting::server(format!("{section}.{key}"), value)
                },
                secret,
            );
        }
    }
    Ok(())
}

/// The VAD packages installed, by their names.
fn vads(r: &mut Reader) -> Result<()> {
    let sql = union(
        VADS.iter()
            .map(|n| format!("SELECT {} AS n, vad_check_version({}) AS v", lit(n), lit(n)))
            .collect(),
    );
    if let Some(s) = r.q_quiet(&sql, &[])? {
        for i in 0..s.rows.len() {
            let (Some(name), Some(version)) = (at(&s, i, 0), at(&s, i, 1)) else {
                continue;
            };
            r.out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name: name.to_string(),
                version: Some(version.to_string()),
                kind: "VAD package".into(),
                status: None,
            });
        }
    }
    Ok(())
}

pub(super) fn script(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        let Some((section, key)) = c.name.split_once('.') else {
            w.bad_name(c);
            continue;
        };
        if !plain(section, &['-', ' ']) || !plain(key, &['-', '.']) {
            w.bad_name(c);
            continue;
        }
        let Some(v) = &c.value else {
            w.no_default(c, "Virtuoso");
            continue;
        };
        w.stmt(format!(
            "SELECT cfg_write({INI}, {}, {}, {})",
            lit(section),
            lit(key),
            lit(v)
        ));
        w.restart_if(c);
    }
    if !w.out.statements.is_empty() {
        w.push("cfg_write escribe virtuoso.ini (corre como DBA): los cambios toman efecto al reiniciar Virtuoso.");
    }
    for e in &changes.extensions {
        match e.action.as_str() {
            EXTENSION_INSTALL | EXTENSION_UPDATE => w.push(format!(
                "El paquete VAD «{}» se instala con vad_install('…/{}_dav.vad', 0) (o el Conductor) desde el archivo del \
                 paquete: quedó afuera.",
                e.name, e.name
            )),
            EXTENSION_REMOVE => w.push(format!(
                "El paquete VAD «{}» se desinstala con vad_uninstall('{}/{}') desde el Conductor o isql: quedó afuera.",
                e.name,
                e.name,
                e.version.as_deref().unwrap_or("versión")
            )),
            other => w.push(format!(
                "Extensión «{}»: acción «{other}» desconocida: quedó afuera.",
                e.name
            )),
        }
    }
    w.finish();
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn reads_the_ini_by_sections() {
        let mut c = Canned {
            replies: vec![
                (
                    "st_dbms_ver",
                    set(
                        &["v", "n"],
                        vec![vec![
                            Some("07.20.3240"),
                            Some("OpenLink Virtuoso Universal Server"),
                        ]],
                    ),
                ),
                (
                    "vad_check_version",
                    set(
                        &["n", "v"],
                        vec![
                            vec![Some("conductor"), Some("1.00.8790")],
                            vec![Some("fct"), None],
                        ],
                    ),
                ),
                ("cfg_section_count", set(&["n"], vec![vec![Some("2")]])),
                (
                    "cfg_item_count",
                    set(
                        &["s", "n"],
                        vec![
                            vec![Some("Parameters"), Some("2")],
                            vec![Some("Database"), Some("1")],
                        ],
                    ),
                ),
                (
                    "'Parameters'",
                    set(
                        &["k", "v"],
                        vec![
                            vec![Some("NumberOfBuffers"), Some("10000")],
                            vec![Some("ServerPort"), Some("1111")],
                        ],
                    ),
                ),
                (
                    "'Database'",
                    set(
                        &["k", "v"],
                        vec![vec![Some("DatabaseFile"), Some("/data/virtuoso.db")]],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read(&mut r).unwrap();
        let got = r.out;
        assert_eq!(got.version, "07.20.3240");
        let nb = find(&got, SCOPE_SERVER, "Parameters.NumberOfBuffers");
        assert_eq!(nb.category.as_deref(), Some("Parameters"));
        assert_eq!(nb.restart, Some(true));
        assert!(find(&got, SCOPE_SERVER, "Parameters.ServerPort").host_specific);
        assert!(find(&got, SCOPE_SERVER, "Database.DatabaseFile").host_specific);
        assert_eq!(got.extensions.len(), 1);
        assert_eq!(got.extensions[0].name, "conductor");
    }

    #[test]
    fn script_cfg_write() {
        let mut out = SyncScript::default();
        script(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "Parameters.NumberOfBuffers",
                        Some("20000"),
                        Some(true),
                    ),
                    change(SCOPE_SERVER, "Parameters.MaxDirtyBuffers", None, Some(true)),
                    change(SCOPE_SERVER, "nosection", Some("1"), Some(true)),
                ],
                extensions: vec![ext(
                    "fct",
                    Some("1.13.79"),
                    EXTENSION_INSTALL,
                    "VAD package",
                )],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec!["SELECT cfg_write(virtuoso_ini_path(), 'Parameters', 'NumberOfBuffers', '20000')"]
        );
        let all = out.warnings.join("\n");
        assert!(all.contains("MaxDirtyBuffers"), "{all}");
        assert!(all.contains("«nosection»"), "{all}");
        assert!(all.contains("vad_install"), "{all}");
        assert!(
            all.contains("tomar efecto: Parameters.NumberOfBuffers"),
            "{all}"
        );
    }
}
