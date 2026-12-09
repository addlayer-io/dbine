//! Hive (and Cloudera's), Spark Thrift Server, Kyuubi and Impala: what the
//! session sees of the server's configuration (`SET -v`, `SET ALL`), which
//! comes from `hive-site.xml`, `spark-defaults.conf` or impalad's
//! `--default_query_options` plus what the connection set. `SET` changes
//! only the session: the note and the script's warning say so.

use super::{has_any, kind_of, plain, Reader, Warn};
use dbine_driver::settings::{Setting, SettingsChanges};
use dbine_driver::{Result, SyncScript};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Flavor {
    Hive,
    Spark,
    Impala,
}

/// Values that may hold a password, a key or a URL with credentials.
fn secret(name: &str) -> bool {
    super::secret_name(name)
        || has_any(
            name,
            &[
                "access.key",
                "secret.key",
                "account.key",
                "keystore",
                "connectionurl",
                "sas.",
            ],
        )
}

/// Hosts, ports, addresses, paths and this service's principal.
fn host_specific(name: &str) -> bool {
    has_any(
        name,
        &[
            "host",
            ".port",
            "_port",
            "address",
            ".dir",
            "path",
            ".uri",
            ".url",
            "bind",
            "quorum",
            "principal",
            "keytab",
            "defaultfs",
        ],
    )
}

/// One `key=value` line of Hive's `SET -v`.
fn split_line(line: &str) -> Option<(String, Option<String>)> {
    let (k, v) = line.split_once('=')?;
    let k = k.trim();
    (!k.is_empty()).then(|| (k.to_string(), Some(v.to_string()).filter(|v| !v.is_empty())))
}

pub(super) fn read(r: &mut Reader, f: Flavor) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT version() AS v", &[])? {
        if let Some(v) = s.text("v") {
            // `4.0.1 r…` (Hive), `3.5.1 fd86f…` (Spark), `impalad version
            // 4.4.0-RELEASE …` (Impala): the first word that is a version.
            r.out.version = v
                .split_whitespace()
                .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))
                .unwrap_or(&v)
                .to_string();
        }
    }
    let (what, sql) = match f {
        Flavor::Impala => ("las opciones de consulta (SET ALL)", "SET ALL"),
        _ => ("la configuración (SET -v)", "SET -v"),
    };
    let Some(s) = r.q(what, sql, &[])? else {
        return Ok(());
    };
    for i in 0..s.rows.len() {
        let (name, value, description, category) = if s.has("key") && s.has("value") {
            (
                s.get(i, "key").map(str::to_string),
                s.get(i, "value").map(str::to_string),
                s.get(i, "meaning").map(str::to_string),
                None,
            )
        } else if s.has("option") && s.has("value") {
            (
                s.get(i, "option").map(str::to_string),
                s.get(i, "value").map(str::to_string),
                None,
                s.get(i, "level").map(str::to_string),
            )
        } else {
            match s.rows[i]
                .first()
                .cloned()
                .flatten()
                .as_deref()
                .and_then(split_line)
            {
                Some((k, v)) => (Some(k), v, None, None),
                None => continue,
            }
        };
        let Some(name) = name else {
            continue;
        };
        // The JVM's and the process's environment aren't configuration (and
        // may carry credentials).
        if name.starts_with("env:") || name.starts_with("system:") {
            continue;
        }
        if category.as_deref() == Some("REMOVED") {
            continue;
        }
        let secret = secret(&name);
        r.push(
            Setting {
                category,
                kind: value.as_deref().and_then(kind_of),
                description,
                source: Some("session".into()),
                host_specific: host_specific(&name),
                ..Setting::server(name, value)
            },
            secret,
        );
    }
    r.note(match f {
        Flavor::Hive => {
            "Son los valores que ve la sesión: HiveServer2 los toma de hive-site.xml y de lo que fijó la conexión."
        }
        Flavor::Spark => {
            "Son los valores que ve la sesión: el servidor los toma de spark-defaults.conf (o la configuración de \
             Kyuubi) y de lo que fijó la conexión."
        }
        Flavor::Impala => {
            "Son las opciones de consulta de la sesión: impalad las toma de --default_query_options y de lo que fijó \
             la conexión."
        }
    });
    Ok(())
}

/// A setting's name as SET writes it bare: letters, digits, `_`, `.`, `-`
/// and `:`, starting with a letter or a digit (`-v` is SET's own flag), and
/// no `--`, which opens a comment.
fn set_name(name: &str) -> bool {
    plain(name, &['.', '-', ':'])
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !name.contains("--")
}

/// A number (`-1`, `0.5`) or a word (`2g`, `NONE`): what Impala's SET
/// takes without quotes.
fn bare_impala(v: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let unsigned = v.strip_prefix('-').unwrap_or(v);
    let number = match unsigned.split_once('.') {
        Some((int, frac)) => digits(int) && digits(frac),
        None => digits(unsigned),
    };
    number || plain(v, &[])
}

pub(super) fn script(f: Flavor, changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !set_name(&c.name) {
            w.bad_name(c);
            continue;
        }
        match &c.value {
            Some(v) if v.contains(['\n', '\r', ';']) => w.push(format!(
                "«{}»: el valor tiene saltos de línea o «;», que SET no acepta: quedó afuera.",
                c.name
            )),
            // Impala's SET takes a string literal. Its escapes (`\"`, `\\`)
            // may reach the option as written, so a value that needs them
            // stays out.
            Some(v) if f == Flavor::Impala && v.contains(['"', '\\']) => w.push(format!(
                "«{}»: el valor tiene comillas dobles o «\\», que SET no puede escribir sin \
                 cambiarlo: quedó afuera.",
                c.name
            )),
            Some(v) if f == Flavor::Impala && !bare_impala(v) => {
                w.stmt(format!("SET {}=\"{v}\"", c.name))
            }
            // Hive's and Spark's SET take the rest of the line as the value,
            // quotes included: nothing can quote it, and a `--`, a `/*` or a
            // lone quote would cut the script where the value is.
            Some(v)
                if f != Flavor::Impala
                    && (v.contains(['\'', '"', '`']) || v.contains("--") || v.contains("/*")) =>
            {
                w.push(format!(
                    "«{}»: el valor tiene comillas, «--» o «/*», que en un SET sin comillas \
                     cortarían el script: quedó afuera.",
                    c.name
                ))
            }
            Some(v) => w.stmt(format!("SET {}={v}", c.name)),
            None if f == Flavor::Impala => w.stmt(format!("UNSET {}", c.name)),
            None => w.stmt(format!("RESET {}", c.name)),
        }
    }
    if !w.out.statements.is_empty() {
        w.push(match f {
            Flavor::Hive => {
                "SET solo cambia la sesión que corre el script: para cambiar el servidor, editá hive-site.xml y \
                 reiniciá HiveServer2."
            }
            Flavor::Spark => {
                "SET solo cambia la sesión que corre el script: para cambiar el servidor, editá spark-defaults.conf \
                 (o la configuración de Kyuubi) y reiniciá el servicio."
            }
            Flavor::Impala => {
                "SET solo cambia la sesión que corre el script: para cambiar el servidor, cambiá \
                 --default_query_options de impalad y reinicialo."
            }
        });
    }
    w.extensions_left(
        &changes.extensions,
        "Este motor no instala extensiones por script",
    );
    w.finish();
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use dbine_driver::settings::{SettingChange, SCOPE_SERVER};

    #[test]
    fn hive_set_v_lines() {
        let mut c = Canned {
            replies: vec![
                ("version()", set(&["v"], vec![vec![Some("4.0.1 rUnknown")]])),
                (
                    "SET -v",
                    set(
                        &["set"],
                        vec![
                            vec![Some("hive.exec.parallel=false")],
                            vec![Some("hive.server2.thrift.port=10000")],
                            vec![Some("fs.s3a.secret.key=abc")],
                            vec![Some("env:AWS_SECRET_ACCESS_KEY=xyz")],
                            vec![Some("system:java.version=17")],
                            vec![Some("hive.exec.scratchdir=")],
                        ],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read(&mut r, Flavor::Hive).unwrap();
        let got = r.out;
        assert_eq!(got.version, "4.0.1");
        assert_eq!(
            find(&got, SCOPE_SERVER, "hive.exec.parallel")
                .kind
                .as_deref(),
            Some("bool")
        );
        assert!(find(&got, SCOPE_SERVER, "hive.server2.thrift.port").host_specific);
        assert!(find(&got, SCOPE_SERVER, "fs.s3a.secret.key").hash.is_some());
        assert!(find(&got, SCOPE_SERVER, "hive.exec.scratchdir")
            .value
            .is_none());
        assert!(!got
            .settings
            .iter()
            .any(|s| s.name.starts_with("env:") || s.name.starts_with("system:")));
        assert_eq!(got.notes.len(), 1);
    }

    #[test]
    fn spark_and_impala_columns() {
        let mut c = Canned {
            replies: vec![(
                "SET -v",
                set(
                    &["key", "value", "meaning", "Since version"],
                    vec![vec![
                        Some("spark.sql.shuffle.partitions"),
                        Some("200"),
                        Some("Partitions"),
                        Some("1.1.0"),
                    ]],
                ),
            )],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read(&mut r, Flavor::Spark).unwrap();
        let s = find(&r.out, SCOPE_SERVER, "spark.sql.shuffle.partitions");
        assert_eq!(s.description.as_deref(), Some("Partitions"));
        assert_eq!(s.kind.as_deref(), Some("integer"));

        let mut c = Canned {
            replies: vec![(
                "SET ALL",
                set(
                    &["option", "value", "level"],
                    vec![
                        vec![Some("MEM_LIMIT"), Some("0"), Some("REGULAR")],
                        vec![Some("OLD_OPTION"), Some("x"), Some("REMOVED")],
                    ],
                ),
            )],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read(&mut r, Flavor::Impala).unwrap();
        assert_eq!(
            find(&r.out, SCOPE_SERVER, "MEM_LIMIT").category.as_deref(),
            Some("REGULAR")
        );
        assert!(!r.out.settings.iter().any(|s| s.name == "OLD_OPTION"));
    }

    #[test]
    fn scripts_set_and_reset() {
        let changes = SettingsChanges {
            database: None,
            settings: vec![
                change(SCOPE_SERVER, "hive.exec.parallel", Some("true"), None),
                change(SCOPE_SERVER, "hive.exec.dynamic.partition.mode", None, None),
                change(SCOPE_SERVER, "bad name", Some("1"), None),
                change(SCOPE_SERVER, "x.y", Some("a;DROP"), None),
            ],
            extensions: vec![],
        };
        let mut out = SyncScript::default();
        script(Flavor::Hive, &changes, &mut out);
        assert_eq!(
            out.statements,
            vec![
                "SET hive.exec.parallel=true",
                "RESET hive.exec.dynamic.partition.mode"
            ]
        );
        assert_eq!(out.warnings.len(), 3, "{:?}", out.warnings);
        assert!(out.warnings.iter().any(|w| w.contains("hive-site.xml")));

        let mut out = SyncScript::default();
        script(
            Flavor::Impala,
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "MEM_LIMIT", Some("2g"), None),
                    change(SCOPE_SERVER, "DEBUG_ACTION", Some("a b"), None),
                    change(SCOPE_SERVER, "MT_DOP", None, None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "SET MEM_LIMIT=2g",
                "SET DEBUG_ACTION=\"a b\"",
                "UNSET MT_DOP"
            ]
        );
    }

    #[test]
    fn a_value_or_name_never_opens_a_comment_or_a_quote() {
        // Hive's and Spark's SET take the value as written, quotes included:
        // a `--` or `/*` would comment out the script's `;` and glue the next
        // statement on, and a lone quote would open a string.
        let hostile = [
            ("a", "x --"),
            ("b", "1--"),
            ("c", "x /*"),
            ("d", "it's"),
            ("e", "say \"hi\""),
            ("f", "x`"),
            ("g--x", "1"),
            ("-v", "1"),
        ];
        let settings = |extra: Vec<SettingChange>| SettingsChanges {
            database: None,
            settings: hostile
                .iter()
                .map(|(n, v)| change(SCOPE_SERVER, n, Some(*v), None))
                .chain(extra)
                .collect(),
            extensions: vec![],
        };
        for f in [Flavor::Hive, Flavor::Spark] {
            let mut out = SyncScript::default();
            script(
                f,
                &settings(vec![
                    change(SCOPE_SERVER, "ok.path", Some("C:\\tmp\\"), None),
                    change(SCOPE_SERVER, "ok.size", Some("-1"), None),
                    change(SCOPE_SERVER, "g--x", None, None),
                ]),
                &mut out,
            );
            assert_eq!(
                out.statements,
                vec!["SET ok.path=C:\\tmp\\", "SET ok.size=-1"],
                "{f:?}"
            );
            let w = out.warnings.join("\n");
            for n in ["a", "b", "c", "d", "e", "f"] {
                assert!(
                    w.contains(&format!(
                        "«{n}»: el valor tiene comillas, «--» o «/*», que en un SET sin \
                         comillas cortarían el script: quedó afuera."
                    )),
                    "{f:?} {n}: {w}"
                );
            }
            assert!(
                w.contains("«g--x» no es un nombre de parámetro válido"),
                "{w}"
            );
            assert!(
                w.contains("«-v» no es un nombre de parámetro válido"),
                "{w}"
            );
        }

        // Impala's SET takes a string literal: anything but a number or a
        // word goes in double quotes; a `"` or `\` would need escapes SET
        // may keep, so it stays out.
        let mut out = SyncScript::default();
        script(
            Flavor::Impala,
            &settings(vec![
                change(SCOPE_SERVER, "h", Some("x\\"), None),
                change(SCOPE_SERVER, "i", Some("-1"), None),
                change(SCOPE_SERVER, "j", Some("0.5"), None),
                change(SCOPE_SERVER, "k", Some("x#"), None),
            ]),
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "SET a=\"x --\"",
                "SET b=\"1--\"",
                "SET c=\"x /*\"",
                "SET d=\"it's\"",
                "SET f=\"x`\"",
                "SET i=-1",
                "SET j=0.5",
                "SET k=\"x#\"",
            ]
        );
        let w = out.warnings.join("\n");
        for n in ["e", "h"] {
            assert!(
                w.contains(&format!(
                    "«{n}»: el valor tiene comillas dobles o «\\», que SET no puede escribir \
                     sin cambiarlo: quedó afuera."
                )),
                "{n}: {w}"
            );
        }
        assert!(
            w.contains("«g--x» no es un nombre de parámetro válido"),
            "{w}"
        );
    }
}
