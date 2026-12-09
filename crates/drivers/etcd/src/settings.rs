//! "Comparar configuración" (docs/config-compare.md) on etcd. etcd has no
//! API for its configuration: it takes it once, at start, from flags,
//! `ETCD_*` variables or the `--config-file`, and never reports it whole.
//! What can be read:
//!
//! - **Version:** `/v3/maintenance/status` (`version`, and on 3.6 its
//!   `storageVersion` and `dbSizeQuota`), the cluster's version from
//!   `/version`.
//! - **Flags:** the command line in `/debug/vars` (`cmdline`, the expvar
//!   handler on the client port): each `--flag=value` as a setting that
//!   needs a restart. Values from `ETCD_*` variables or the configuration
//!   file don't show (a note says so).
//! - **From `/metrics`:** the backend quota in effect
//!   (`etcd_server_quota_backend_bytes`, whatever set it) and, on 3.6, the
//!   feature gates (`etcd_server_feature_enabled`).
//! - **Auth:** whether authentication is on (`/v3/auth/status`), the one
//!   setting a command changes (`auth enable` / `auth disable`).
//!
//! The script has those two commands; every flag goes to the warnings as
//! `--flag=value`, for each member's start.

use crate::prom::{label, Samples};
use crate::EtcdSession;
use dbine_driver::settings::{ServerSettings, Setting, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::{json, Value};

/// The authentication switch (`auth enable` / `auth disable`).
const AUTH: &str = "auth";
const CLUSTER_VERSION: &str = "cluster-version";
const STORAGE_VERSION: &str = "storage-version";
const QUOTA: &str = "quota-backend-bytes";
const FEATURE_GATES: &str = "feature gates";

/// The flags of a command line, in order (`--a=b`, `--a b`, a bare
/// `--a` is `true`); the program name left out.
fn flags(cmdline: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut i = 1;
    while i < cmdline.len() {
        let t = &cmdline[i];
        i += 1;
        let Some(flag) = t.strip_prefix("--").or_else(|| t.strip_prefix('-')) else {
            continue;
        };
        let (name, value) = match flag.split_once('=') {
            Some((n, v)) => (n.to_string(), v.to_string()),
            None => match cmdline.get(i).filter(|n| !n.starts_with('-')) {
                Some(v) => {
                    i += 1;
                    (flag.to_string(), v.clone())
                }
                None => (flag.to_string(), "true".into()),
            },
        };
        // A flag given twice: the last one counts.
        out.retain(|(n, _)| *n != name);
        out.push((name, value));
    }
    out
}

/// Flags that name this member: its name, addresses, paths.
fn host_specific(name: &str) -> bool {
    matches!(
        name,
        "name"
            | "initial-cluster"
            | "initial-cluster-token"
            | "discovery"
            | "log-outputs"
            | "host-whitelist"
    ) || [
        "-urls",
        "-file",
        "-dir",
        "-srv",
        "-srv-name",
        "-endpoints",
        "-proxy",
    ]
    .iter()
    .any(|s| name.ends_with(s))
}

/// Flags whose value can hold a secret or a token.
fn secret(name: &str) -> bool {
    ["password", "token", "secret"]
        .iter()
        .any(|s| name.contains(s))
}

fn list(name: &str) -> bool {
    name.ends_with("-urls")
        || matches!(
            name,
            "initial-cluster"
                | "log-outputs"
                | "cipher-suites"
                | "cors"
                | "host-whitelist"
                | "discovery-endpoints"
                | "feature-gates"
        )
}

fn kind(name: &str, value: &str) -> &'static str {
    if list(name) {
        "list"
    } else if value == "true" || value == "false" {
        "bool"
    } else if value.parse::<i64>().is_ok() {
        "integer"
    } else {
        "string"
    }
}

fn unit(name: &str) -> Option<&'static str> {
    if name.ends_with("-bytes") {
        Some("B")
    } else if matches!(name, "heartbeat-interval" | "election-timeout") {
        Some("ms")
    } else {
        None
    }
}

/// One flag of the command line.
fn flag(name: String, value: String) -> Setting {
    let mut s = Setting {
        category: Some("flags".into()),
        kind: Some(kind(&name, &value).into()),
        unit: unit(&name).map(str::to_string),
        source: Some("command line".into()),
        restart: Some(true),
        host_specific: host_specific(&name),
        ..Setting::server(name, Some(value))
    };
    if secret(&s.name) {
        s.seal();
    }
    s
}

/// A float the metrics give as a whole number (`2.147483648e+09`).
fn whole(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        format!("{}", v as i64)
    } else {
        v.to_string()
    }
}

/// A refused read becomes a note; a lost connection is the error.
fn refused(e: Error) -> Result<String> {
    if e.is_connect() || matches!(e, Error::AuthFailed(_) | Error::Cancelled) {
        Err(e)
    } else {
        Ok(e.to_string())
    }
}

pub(crate) async fn read(s: &EtcdSession) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let status = s.call("/v3/maintenance/status", json!({})).await?;
    out.version = status
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(v) = status.get("storageVersion").and_then(Value::as_str) {
        out.settings.push(Setting {
            category: Some("status".into()),
            kind: Some("string".into()),
            read_only: true,
            ..Setting::server(STORAGE_VERSION, Some(v.into()))
        });
    }
    match s.cancel.run(s.conn.get_text("/version")).await {
        Ok(text) => {
            if let Some(v) = serde_json::from_str::<Value>(&text).ok().and_then(|j| {
                j.get("etcdcluster")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }) {
                out.settings.push(Setting {
                    category: Some("status".into()),
                    kind: Some("string".into()),
                    description: Some(
                        "La versión que usa el clúster: la menor entre sus miembros.".into(),
                    ),
                    read_only: true,
                    ..Setting::server(CLUSTER_VERSION, Some(v))
                });
            }
        }
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!(
                "No se pudo leer la versión del clúster (/version): {m}"
            ));
        }
    }

    let mut from_line = Vec::new();
    match s.cancel.run(s.conn.get_text("/debug/vars")).await {
        Ok(text) => {
            let cmdline: Vec<String> = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|j| j.get("cmdline").cloned())
                .and_then(|c| serde_json::from_value(c).ok())
                .unwrap_or_default();
            from_line = flags(&cmdline);
        }
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!(
                "No se pudo leer la línea de comandos de etcd (/debug/vars): {m}"
            ));
        }
    }
    out.notes.push(
        "etcd no informa su configuración por la API: se ven las opciones de su línea de \
         comandos, no las que vienen de variables ETCD_* ni del archivo de --config-file."
            .into(),
    );
    let quota_on_line = from_line.iter().any(|(n, _)| n == QUOTA);
    for (name, value) in from_line {
        out.settings.push(flag(name, value));
    }

    match s.cancel.run(s.conn.get_text("/metrics")).await {
        Ok(text) => {
            let m = Samples::parse(&text);
            let quota = m
                .sum("etcd_server_quota_backend_bytes")
                .map(whole)
                .or_else(|| {
                    status.get("dbSizeQuota").and_then(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                });
            if let (Some(q), false) = (quota, quota_on_line) {
                out.settings.push(Setting {
                    category: Some("flags".into()),
                    kind: Some("integer".into()),
                    unit: Some("B".into()),
                    description: Some(
                        "La cuota de la base en vigor (etcd_server_quota_backend_bytes), la fije \
                         una opción, una variable ETCD_* o el archivo de configuración."
                            .into(),
                    ),
                    restart: Some(true),
                    ..Setting::server(QUOTA, Some(q))
                });
            }
            for (labels, v) in m.labeled("etcd_server_feature_enabled") {
                let Some(name) = label(labels, "name") else {
                    continue;
                };
                out.settings.push(Setting {
                    category: Some(FEATURE_GATES.into()),
                    kind: Some("bool".into()),
                    source: label(labels, "stage"),
                    restart: Some(true),
                    ..Setting::server(name, Some((v != 0.0).to_string()))
                });
            }
        }
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!("No se pudo leer /metrics: {m}"));
        }
    }

    match s.call("/v3/auth/status", json!({})).await {
        Ok(r) => out.settings.push(Setting {
            category: Some(AUTH.into()),
            kind: Some("bool".into()),
            default: Some("false".into()),
            description: Some("Autenticación con usuarios y roles (auth enable).".into()),
            restart: Some(false),
            ..Setting::server(
                AUTH,
                Some(
                    r.get("enabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        .to_string(),
                ),
            )
        }),
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!(
                "No se pudo leer si la autenticación está activa (auth status): {m}"
            ));
        }
    }
    Ok(out)
}

/// `v` as one word of a POSIX shell: as it is when no shell reads any of
/// its characters specially, otherwise in single quotes (a `'` written as
/// `'\''`). The values come from another server or a snapshot, and the user
/// may paste the flags into a terminal.
fn sh_quote(v: &str) -> String {
    if !v.is_empty()
        && v.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '@' | '+' | ':' | ',' | '.' | '/' | '_' | '-')
        })
    {
        return v.to_string();
    }
    format!("'{}'", v.replace('\'', r"'\''"))
}

/// A flag's or a feature gate's name: letters, digits, `.`, `_` and `-`,
/// starting with a letter or a digit.
fn flag_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The statements that give the cluster `changes`: `auth enable` /
/// `auth disable`; every flag goes to the warnings.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut start = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            out.warnings.push(format!(
                "«{name}»: etcd no tiene configuración por base: quedó afuera."
            ));
            continue;
        }
        match name {
            AUTH => match c.value.as_deref().unwrap_or("false") {
                "true" => {
                    out.statements.push("auth enable".into());
                    out.warnings.push(
                        "auth enable necesita el usuario root con el rol root; desde ese \
                         momento todo pedido necesita usuario y contraseña."
                            .into(),
                    );
                }
                "false" => out.statements.push("auth disable".into()),
                other => out.warnings.push(format!(
                    "«{name}»: «{other}» no es true ni false: quedó afuera."
                )),
            },
            CLUSTER_VERSION | STORAGE_VERSION => out.warnings.push(format!(
                "«{name}» la fija etcd según las versiones de sus miembros: quedó afuera."
            )),
            // The flags go into a command line: a name is never quoted.
            _ if !flag_name(name) => out
                .warnings
                .push(format!("«{name}» no es una opción de etcd: quedó afuera.")),
            // Feature gates are CamelCase (`StopGRPCServiceOnDefrag`).
            _ if name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) => {
                start.push(match &c.value {
                    Some(v) => format!("--feature-gates={name}={}", sh_quote(v)),
                    None => format!("--feature-gates sin {name}"),
                });
            }
            _ => start.push(match &c.value {
                Some(v) => format!("--{name}={}", sh_quote(v)),
                None => format!("sin --{name}"),
            }),
        }
    }
    if !start.is_empty() {
        out.warnings.push(format!(
            "etcd toma su configuración solo al iniciar: cambiá la línea de comandos (o la \
             variable ETCD_* o el archivo de --config-file que la fije) de cada miembro y \
             reinicialos de a uno: {}.",
            start.join(" ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: etcd no tiene extensiones: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{SettingChange, SCOPE_DATABASE};

    fn change(name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(true),
        }
    }

    #[test]
    fn command_line_flags() {
        let argv: Vec<String> = [
            "etcd",
            "--name",
            "infra0",
            "--listen-client-urls=http://0.0.0.0:2379,http://127.0.0.1:2379",
            "--quota-backend-bytes=8589934592",
            "--client-cert-auth",
            "-heartbeat-interval",
            "200",
            "--initial-cluster-token",
            "tkn",
            "--name=infra1",
        ]
        .map(String::from)
        .to_vec();
        let f = flags(&argv);
        assert_eq!(
            f.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            vec![
                "listen-client-urls",
                "quota-backend-bytes",
                "client-cert-auth",
                "heartbeat-interval",
                "initial-cluster-token",
                "name"
            ]
        );
        let s: Vec<Setting> = f.into_iter().map(|(n, v)| flag(n, v)).collect();
        let g = |n: &str| s.iter().find(|x| x.name == n).unwrap();
        assert_eq!(g("name").value.as_deref(), Some("infra1"));
        assert!(g("name").host_specific);
        assert_eq!(g("listen-client-urls").kind.as_deref(), Some("list"));
        assert!(g("listen-client-urls").host_specific);
        assert_eq!(g("quota-backend-bytes").unit.as_deref(), Some("B"));
        assert_eq!(g("quota-backend-bytes").kind.as_deref(), Some("integer"));
        assert_eq!(g("client-cert-auth").value.as_deref(), Some("true"));
        assert_eq!(g("client-cert-auth").kind.as_deref(), Some("bool"));
        assert_eq!(g("heartbeat-interval").unit.as_deref(), Some("ms"));
        assert_eq!(g("heartbeat-interval").restart, Some(true));
        assert_eq!(g("initial-cluster-token").value, None);
        assert!(g("initial-cluster-token").hash.is_some());
        assert_eq!(whole(2.147483648e9), "2147483648");
    }

    #[test]
    fn start_flags_are_safe_to_paste() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change("log-outputs", Some("stderr; touch /tmp/p")),
                change("name", Some("it's")),
                change("x;touch /tmp/p", Some("1")),
                change("StopGRPCServiceOnDefrag", Some("$(id)")),
            ],
            extensions: vec![],
        })
        .unwrap();
        let all = s.warnings.join("\n");
        assert!(
            all.contains(
                "--log-outputs='stderr; touch /tmp/p' --name='it'\\''s' \
                 --feature-gates=StopGRPCServiceOnDefrag='$(id)'."
            ),
            "{all}"
        );
        assert!(
            all.contains("«x;touch /tmp/p» no es una opción de etcd: quedó afuera."),
            "{all}"
        );
        assert!(!all.contains("--x;"), "{all}");
    }

    #[test]
    fn shell_words() {
        assert_eq!(sh_quote("50000"), "50000");
        assert_eq!(
            sh_quote("http://0.0.0.0:2379,http://h:2379"),
            "http://0.0.0.0:2379,http://h:2379"
        );
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("`id`"), "'`id`'");
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
        assert!(flag_name("snapshot-count") && flag_name("StopGRPCServiceOnDefrag"));
        assert!(!flag_name("-x") && !flag_name("a=b") && !flag_name(""));
    }

    #[test]
    fn auth_commands_and_flag_warnings() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change(AUTH, Some("true")),
                change("snapshot-count", Some("50000")),
                change("auto-compaction-retention", None),
                change("StopGRPCServiceOnDefrag", Some("true")),
                change(CLUSTER_VERSION, Some("3.6.0")),
                SettingChange {
                    scope: SCOPE_DATABASE.into(),
                    ..change("x", Some("1"))
                },
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(s.statements, vec!["auth enable"]);
        let all = s.warnings.join("\n");
        assert!(all.contains("root"), "{all}");
        assert!(
            all.contains(
                "--snapshot-count=50000 sin --auto-compaction-retention \
                 --feature-gates=StopGRPCServiceOnDefrag=true"
            ),
            "{all}"
        );
        assert!(all.contains("cluster-version"), "{all}");
        assert!(all.contains("«x»"), "{all}");
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![change(AUTH, None)],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(s.statements, vec!["auth disable"]);
    }
}
