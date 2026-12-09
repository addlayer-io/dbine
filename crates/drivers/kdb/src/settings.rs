//! "Comparar configuración" (docs/config-compare.md) for kdb+: the process's
//! runtime settings, as its system commands show them, read in two round
//! trips (`process::FACTS`, which "Propiedades" reads too, and
//! [`EXTRA`]):
//!
//! - `\g` (garbage collection), `\T` (query timeout), `\P` (display
//!   precision), `\o` (offset from UTC), `\z` (date format), `\e` (error
//!   trap), `\W` (week offset), `\c` / `\C` (console and HTTP display size),
//!   `\t` (timer), `\s` (secondary threads), `\w` (the `-w` memory limit, in
//!   MB): each one changes with its system command.
//! - `\p` (the port: host-specific), `\E` (TLS mode) and what the command
//!   line set (`-b`, `-u`/`-U`, `-l`/`-L`, from `.z.X`): reported only.
//! - The version is `.z.K` and its release date `.z.k`. kdb+ has no
//!   extension catalog.
//!
//! The script is one system command per line (`\g 1`), as "Propiedades"
//! writes them. Each lasts until the process restarts.

use crate::cells;
use crate::ipc::K;
use crate::process::{Facts, Setting as Value_};
use dbine_driver::settings::{ServerSettings, Setting, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{Result, SyncScript};

/// The settings `process::FACTS` doesn't read, each as text (`25 80` for
/// a pair) and under protection (an older kdb+ answers the empty symbol).
pub const EXTRA: &str = "{{@[{$[0>type s:system x;string s;\" \" sv string s]};x;`]} each (\"e\";\"W\";\"c\";\"C\";\"t\")}[]";

/// The order of [`EXTRA`]'s answer.
const EXTRA_KEYS: [&str; 5] = ["e", "W", "c", "C", "t"];

/// A system command setting: its letter, kind, unit, default, description
/// and the values it takes (`pair`: two integers).
struct Command {
    key: &'static str,
    kind: &'static str,
    unit: Option<&'static str>,
    default: &'static str,
    description: &'static str,
    min: i64,
    max: i64,
    pair: bool,
}

const fn cmd(
    key: &'static str,
    kind: &'static str,
    unit: Option<&'static str>,
    default: &'static str,
    description: &'static str,
    min: i64,
    max: i64,
) -> Command {
    Command {
        key,
        kind,
        unit,
        default,
        description,
        min,
        max,
        pair: false,
    }
}

const MAX: i64 = i32::MAX as i64;

/// What a system command changes; `\p`, `\E` and `\w` are apart.
const COMMANDS: &[Command] = &[
    cmd(
        "g",
        "enum",
        None,
        "0",
        "Recolección de memoria: 0 diferida, 1 inmediata (-g).",
        0,
        1,
    ),
    cmd(
        "T",
        "integer",
        Some("s"),
        "0",
        "Tiempo máximo de una consulta de un cliente (0: sin límite) (-T).",
        0,
        MAX,
    ),
    cmd(
        "P",
        "integer",
        None,
        "7",
        "Dígitos significativos al mostrar números de punto flotante (-P).",
        0,
        17,
    ),
    cmd(
        "o",
        "integer",
        Some("h"),
        "0N",
        "Diferencia con UTC de .z.T y .z.P (0N: la del sistema operativo) (-o).",
        -23,
        23,
    ),
    cmd(
        "z",
        "enum",
        None,
        "0",
        "Cómo se leen las fechas en texto: 0 mm/dd/aaaa, 1 dd/mm/aaaa (-z).",
        0,
        1,
    ),
    cmd(
        "e",
        "enum",
        None,
        "0",
        "Qué hace un error de un cliente: 0 nada, 1 suspende, 2 vuelca (-e).",
        0,
        2,
    ),
    cmd(
        "W",
        "integer",
        None,
        "2",
        "Día en que empieza la semana para `week$ (0: sábado, 2: lunes) (-W).",
        0,
        6,
    ),
    Command {
        pair: true,
        ..cmd(
            "c",
            "list",
            None,
            "25 80",
            "Filas y columnas de la consola (-c).",
            10,
            2000,
        )
    },
    Command {
        pair: true,
        ..cmd(
            "C",
            "list",
            None,
            "36 2000",
            "Filas y columnas que muestra el servidor HTTP (-C).",
            10,
            2000,
        )
    },
    cmd(
        "t",
        "integer",
        Some("ms"),
        "0",
        "Período del temporizador que dispara .z.ts (0: apagado) (-t).",
        0,
        MAX,
    ),
    cmd(
        "s",
        "integer",
        None,
        "0",
        "Hilos secundarios (no más que los que dio -s al arrancar) (-s).",
        -MAX,
        MAX,
    ),
];

fn find(key: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.key == key)
}

/// `\g` from a setting's name.
fn name(key: &str) -> String {
    format!("\\{key}")
}

/// A system command's value as text: `0N` for null.
fn shown(v: Value_) -> Option<String> {
    match v {
        Value_::Value(n) => Some(n.to_string()),
        Value_::Null => Some("0N".into()),
        Value_::Unknown => None,
    }
}

fn command_setting(c: &Command, value: Option<String>) -> Setting {
    Setting {
        kind: Some(c.kind.into()),
        unit: c.unit.map(str::to_string),
        default: Some(c.default.into()),
        description: Some(c.description.into()),
        category: Some("Comandos de sistema".into()),
        restart: Some(false),
        ..Setting::server(name(c.key), value)
    }
}

/// [`EXTRA`]'s answer: each setting's text, `None` when it failed.
fn extra(k: &K) -> Vec<Option<String>> {
    let K::List(items) = k else {
        return vec![None; EXTRA_KEYS.len()];
    };
    items
        .iter()
        .map(|i| match cells::cell(i) {
            serde_json::Value::String(s) if !s.is_empty() => Some(s),
            _ => None,
        })
        .collect()
}

/// The settings from `facts` and [`EXTRA`]'s answer.
pub fn read(facts: &Facts, extra_answer: &K) -> ServerSettings {
    let mut out = ServerSettings {
        version: facts.release.trim_start_matches("kdb+ ").trim().to_string(),
        ..Default::default()
    };
    if out.version.starts_with('(') || out.version.is_empty() {
        out.notes.push("kdb+ no informó su versión (.z.K).".into());
    }
    for (key, v) in [
        ("g", facts.gc),
        ("T", facts.timeout),
        ("P", facts.precision),
        ("o", facts.offset),
        ("z", facts.date_format),
        ("s", facts.threads),
    ] {
        if let (Some(c), Some(value)) = (find(key), shown(v)) {
            out.settings.push(command_setting(c, Some(value)));
        }
    }
    for (key, value) in EXTRA_KEYS.iter().zip(extra(extra_answer)) {
        if let (Some(c), Some(value)) = (find(key), value) {
            out.settings.push(command_setting(c, Some(value)));
        }
    }
    if let Some(v) = shown(facts.port) {
        out.settings.push(Setting {
            kind: Some("integer".into()),
            category: Some("Comandos de sistema".into()),
            description: Some("Puerto en el que escucha el proceso (-p).".into()),
            host_specific: true,
            restart: Some(false),
            ..Setting::server(name("p"), Some(v))
        });
    }
    if let Some(v) = shown(facts.tls) {
        out.settings.push(Setting {
            kind: Some("enum".into()),
            category: Some("Línea de comandos".into()),
            description: Some(
                "Conexiones TLS: 0 solo sin cifrar, 1 ambas, 2 solo TLS (-E, al arrancar).".into(),
            ),
            default: Some("0".into()),
            read_only: true,
            ..Setting::server(name("E"), Some(v))
        });
    }
    // The -w limit, in MB as `\w` takes it; with none, `\w` can't set one.
    if let Some(wmax) = facts.memory.wmax {
        let mb = (wmax / (1024.0 * 1024.0)).round() as i64;
        out.settings.push(Setting {
            kind: Some("integer".into()),
            unit: Some("MB".into()),
            default: Some("0".into()),
            category: Some("Comandos de sistema".into()),
            description: Some(
                "Límite de memoria del proceso (0: sin límite); \\w solo lo sube, y solo si \
                 arrancó con -w (-w)."
                    .into(),
            ),
            restart: Some(false),
            read_only: mb == 0,
            ..Setting::server(name("w"), Some(mb.to_string()))
        });
    }
    match &facts.command_line {
        Some(args) => {
            let has = |flags: &[&str]| args.iter().any(|a| flags.contains(&a.as_str()));
            let value_of = |flags: &[&str]| {
                args.iter()
                    .position(|a| flags.contains(&a.as_str()))
                    .and_then(|i| args.get(i + 1))
                    .cloned()
            };
            let flag = |n: &str, desc: &str, on: bool| Setting {
                kind: Some("bool".into()),
                default: Some("0".into()),
                category: Some("Línea de comandos".into()),
                description: Some(desc.into()),
                source: Some(".z.X".into()),
                read_only: true,
                ..Setting::server(n, Some(if on { "1" } else { "0" }.into()))
            };
            out.settings.push(flag(
                "-b",
                "Los clientes no pueden escribir (bloqueo de escrituras).",
                has(&["-b"]),
            ));
            out.settings.push(flag(
                "-l",
                "Registra las actualizaciones en un log (-l, o -L sincrónico).",
                has(&["-l", "-L"]),
            ));
            out.settings.push(Setting {
                kind: Some("string".into()),
                category: Some("Línea de comandos".into()),
                description: Some(
                    "Archivo de usuarios y contraseñas (-u: dentro de la carpeta, -U: sin \
                     restricción)."
                        .into(),
                ),
                source: Some(".z.X".into()),
                read_only: true,
                host_specific: true,
                ..Setting::server("-u", value_of(&["-u", "-U"]))
            });
        }
        None => out.notes.push(
            "kdb+ no informó su línea de comandos (.z.X, desde 4.0): faltan -b, -l y -u.".into(),
        ),
    }
    out
}

/// A value `\key` takes: integers in range (two for `\c` and `\C`), `0N`
/// for `\o`.
fn valid(c: &Command, value: &str) -> Option<String> {
    let v = value.trim();
    if c.key == "o" && (v == "0N" || v.is_empty()) {
        return Some("0N".into());
    }
    let n: Vec<i64> = v
        .split_whitespace()
        .map(|p| p.parse::<i64>().ok())
        .collect::<Option<_>>()?;
    let count_ok = if c.pair { n.len() == 2 } else { n.len() == 1 };
    (count_ok && n.iter().all(|x| (c.min..=c.max).contains(x)))
        .then(|| n.iter().map(i64::to_string).collect::<Vec<_>>().join(" "))
}

/// The system commands that give the process `changes`, one per line.
pub fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut fixed = Vec::new();
    for ch in &changes.settings {
        if ch.scope != SCOPE_SERVER {
            out.warnings.push(format!(
                "«{}»: kdb+ no tiene configuración por base: quedó afuera.",
                ch.name
            ));
            continue;
        }
        let key = ch.name.trim_start_matches('\\');
        if key == "w" {
            match ch.value.as_deref().map(str::trim) {
                Some(v) if v.parse::<i64>().is_ok_and(|n| n > 0) => {
                    out.statements.push(format!("\\w {v}"));
                    out.warnings.push(
                        "\\w solo sube el límite de memoria y solo si el proceso arrancó con -w; \
                         para bajarlo o quitarlo hay que reiniciarlo con otro -w."
                            .into(),
                    );
                }
                _ => fixed.push(ch.name.clone()),
            }
            continue;
        }
        let Some(c) = find(key) else {
            fixed.push(ch.name.clone());
            continue;
        };
        let value = ch.value.as_deref().unwrap_or(c.default);
        let Some(v) = valid(c, value) else {
            out.warnings.push(format!(
                "\\{key}: «{value}» no es un valor que tome: quedó afuera."
            ));
            continue;
        };
        out.statements.push(format!("\\{key} {v}"));
        match key {
            "s" => out
                .warnings
                .push("\\s no puede pasar los hilos secundarios que dio -s al arrancar.".into()),
            "t" => out.warnings.push(
                "\\t cambia cada cuánto corre .z.ts: si el proceso tiene un temporizador, \
                 cambia cuándo corre."
                    .into(),
            ),
            _ => {}
        }
    }
    if !fixed.is_empty() {
        out.warnings.push(format!(
            "Se fijan al arrancar el proceso (línea de comandos) o cambiarían el puerto de esta \
             conexión: quedaron afuera: {}.",
            fixed.join(", ")
        ));
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "Cada comando vale para todo el proceso hasta que se reinicie: para que quede, va \
             en su línea de comandos (-g, -T, -P, -o, -z, -e, -W, -c, -C, -t, -s, -w) o en su \
             script de arranque."
                .into(),
        );
    }
    if !changes.extensions.is_empty() {
        out.warnings
            .push("kdb+ no tiene extensiones que instalar por q: quedaron afuera.".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::Vector;
    use crate::process::Memory;
    use dbine_driver::settings::SettingChange;

    fn change(name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }
    }

    fn chars(s: &str) -> K {
        K::Vector(0, Vector::Char(s.as_bytes().to_vec()))
    }

    #[test]
    fn facts_become_settings() {
        let facts = Facts {
            gc: Value_::Value(1),
            timeout: Value_::Value(30),
            precision: Value_::Value(7),
            offset: Value_::Null,
            date_format: Value_::Value(0),
            threads: Value_::Value(4),
            port: Value_::Value(5000),
            tls: Value_::Value(1),
            memory: Memory {
                wmax: Some(2048.0 * 1024.0 * 1024.0),
                ..Default::default()
            },
            command_line: Some(vec![
                "-p".into(),
                "5000".into(),
                "-u".into(),
                "/u.txt".into(),
            ]),
            release: "kdb+ 4.1 (2024.10.16)".into(),
            ..Default::default()
        };
        let extra = K::List(vec![
            chars("0"),
            chars("2"),
            chars("25 80"),
            K::Symbol(String::new()),
            chars("100"),
        ]);
        let s = read(&facts, &extra);
        assert_eq!(s.version, "4.1 (2024.10.16)");
        let get = |n: &str| {
            s.settings
                .iter()
                .find(|x| x.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        assert_eq!(get("\\g").value.as_deref(), Some("1"));
        assert_eq!(get("\\T").unit.as_deref(), Some("s"));
        assert_eq!(get("\\o").value.as_deref(), Some("0N"));
        assert_eq!(get("\\c").value.as_deref(), Some("25 80"));
        assert_eq!(get("\\c").kind.as_deref(), Some("list"));
        assert_eq!(get("\\t").unit.as_deref(), Some("ms"));
        assert!(get("\\p").host_specific);
        assert!(get("\\E").read_only);
        assert_eq!(get("\\w").value.as_deref(), Some("2048"));
        assert!(!get("\\w").read_only);
        assert_eq!(get("-b").value.as_deref(), Some("0"));
        assert_eq!(get("-u").value.as_deref(), Some("/u.txt"));
        assert!(get("-u").host_specific);
        // An older kdb+ that didn't answer \C leaves it out.
        assert!(!s.settings.iter().any(|x| x.name == "\\C"));
    }

    #[test]
    fn script_is_system_commands() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change("\\g", Some("1")),
                change("\\T", Some("60")),
                change("\\P", None),
                change("\\o", None),
                change("\\c", Some("50 200")),
                change("\\w", Some("4096")),
                change("\\p", Some("5001")),
                change("\\E", Some("2")),
                change("\\z", Some("1; exit 0")),
                change("\\t", Some("1000")),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "\\g 1",
                "\\T 60",
                "\\P 7",
                "\\o 0N",
                "\\c 50 200",
                "\\w 4096",
                "\\t 1000"
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("\\p, \\E"));
        assert!(has("«1; exit 0»"));
        assert!(has("solo sube"));
        assert!(has(".z.ts"));
        assert!(has("hasta que se reinicie"));
    }
}
