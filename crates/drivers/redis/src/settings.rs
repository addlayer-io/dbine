//! "Comparar configuración" (docs/config-compare.md) on Redis, Valkey,
//! Dragonfly and the servers that answer as Redis (KeyDB, Redis Stack):
//!
//! - **Version and edition:** `INFO server` (`valkey_version`,
//!   `dragonfly_version`, `redis_version`; the server's name and its
//!   `redis_mode`), plus its `config_file` and mode as read-only facts.
//! - **Settings:** every pair of `CONFIG GET *`. Redis says nothing more
//!   about them, so the rest comes from its source (`config.c`): the
//!   settings `CONFIG SET` refuses (`IMMUTABLE_CONFIG`: only `redis.conf`
//!   and a restart change them), the ones in bytes (`MEMORY_CONFIG`), the
//!   secrets (`SENSITIVE_CONFIG`). Dragonfly's flags change at runtime only
//!   when registered as mutable, which it doesn't report: their restart is
//!   unknown.
//! - **Extensions:** `MODULE LIST` (name and `ver`).
//! - **Script:** `CONFIG SET name value`, then `CONFIG REWRITE` (the
//!   configuration file keeps them); `MODULE UNLOAD`. What only the file
//!   sets goes to the warnings with its lines.
//!
//! There are no settings per database: `CONFIG SET` changes the whole
//! server. Secrets (`requirepass`, `masterauth`, `primaryauth`, the TLS key
//! passphrases, `masteruser`…) are sealed; paths, ports, addresses and CPU
//! lists are host-specific.

use crate::command::quote_arg;
use crate::monitor::parse_info;
use crate::shape::text_of;
use crate::RedisSession;
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use redis::{RedisError, Value};

/// `IMMUTABLE_CONFIG` in Redis 7.4 / 8.2's and Valkey 8.1 / 9.0's
/// `config.c` (and the `slaveof` alias): `CONFIG SET` refuses them.
const IMMUTABLE: &[&str] = &[
    "aclfile",
    "always-show-logo",
    "aof-rewrite-cpulist",
    "appenddirname",
    "appendfilename",
    "bgsave-cpulist",
    "bio-cpulist",
    "client-default-resp",
    "cluster-config-file",
    "cluster-databases",
    "cluster-enabled",
    "cluster-port",
    "daemonize",
    "databases",
    "disable-thp",
    "enable-debug-assert",
    "enable-debug-command",
    "enable-module-command",
    "enable-protected-configs",
    "io-threads",
    "io-threads-do-reads",
    "logfile",
    "mptcp",
    "pidfile",
    "rdbchecksum",
    "rdma-completion-vector",
    "rdma-rx-size",
    "repl-mptcp",
    "replicaof",
    "req-res-logfile",
    "server-cpulist",
    "set-proc-title",
    "slaveof",
    "socket-mark-id",
    "supervised",
    "syslog-enabled",
    "syslog-facility",
    "syslog-ident",
    "tcp-backlog",
    "unixsocket",
    "unixsocketgroup",
    "unixsocketperm",
];

/// `PROTECTED_CONFIG`: `CONFIG SET` takes them only with
/// `enable-protected-configs`.
const PROTECTED: &[&str] = &["dir", "dbfilename", "lua-enable-insecure-api"];

/// `MEMORY_CONFIG`: `CONFIG GET` shows them in bytes.
const BYTES: &[&str] = &[
    "active-defrag-ignore-bytes",
    "auto-aof-rewrite-min-size",
    "client-query-buffer-limit",
    "cluster-link-sendbuf-limit",
    "hash-max-listpack-value",
    "hll-sparse-max-bytes",
    "maxmemory",
    "maxmemory-clients",
    "proto-max-bulk-len",
    "repl-backlog-size",
    "replica-full-sync-buffer-limit",
    "slot-migration-max-failover-repl-bytes",
    "stream-node-max-bytes",
    "zset-max-listpack-value",
];

/// Times in a unit `redis.conf` documents.
const TIMES: &[(&str, &str)] = &[
    ("timeout", "s"),
    ("tcp-keepalive", "s"),
    ("repl-timeout", "s"),
    ("repl-ping-replica-period", "s"),
    ("repl-backlog-ttl", "s"),
    ("repl-diskless-sync-delay", "s"),
    ("min-replicas-max-lag", "s"),
    ("shutdown-timeout", "s"),
    ("tls-session-cache-timeout", "s"),
    ("lua-time-limit", "ms"),
    ("busy-reply-threshold", "ms"),
    ("cluster-node-timeout", "ms"),
    ("latency-monitor-threshold", "ms"),
    ("watchdog-period", "ms"),
    ("replication-timeout", "ms"),
    ("slowlog-log-slower-than", "us"),
    ("commandlog-execution-slower-than", "us"),
    ("active-defrag-cycle-us", "us"),
];

/// The server's flavor, from `INFO server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    Redis,
    RedisStack,
    Valkey,
    Dragonfly,
    KeyDb,
}

impl Server {
    fn of(info: &std::collections::HashMap<String, String>) -> Self {
        let exe = info
            .get("executable")
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if info.contains_key("dragonfly_version") {
            Server::Dragonfly
        } else if info.contains_key("valkey_version")
            || info.get("server_name").is_some_and(|n| n == "valkey")
        {
            Server::Valkey
        } else if exe.contains("keydb") {
            Server::KeyDb
        } else if exe.contains("redis-stack") {
            Server::RedisStack
        } else {
            Server::Redis
        }
    }

    fn name(self) -> &'static str {
        match self {
            Server::Redis => "Redis",
            Server::RedisStack => "Redis Stack",
            Server::Valkey => "Valkey",
            Server::Dragonfly => "Dragonfly",
            Server::KeyDb => "KeyDB",
        }
    }
}

/// The name as Redis spells it: Dragonfly's flags use `_`.
fn canonical(name: &str) -> String {
    name.to_ascii_lowercase().replace('_', "-")
}

/// A setting that names this host: paths, ports, addresses, CPUs.
fn host_specific(name: &str) -> bool {
    let n = canonical(name);
    matches!(
        n.as_str(),
        "bind"
            | "bind-source-addr"
            | "port"
            | "dir"
            | "logfile"
            | "pidfile"
            | "aclfile"
            | "unixsocket"
            | "unixsocketperm"
            | "unixsocketgroup"
            | "replicaof"
            | "slaveof"
            | "rdma-bind"
            | "availability-zone"
    ) || n.starts_with("cluster-announce-")
        || n.starts_with("replica-announce-")
        || n.starts_with("slave-announce-")
        || ["-file", "-dir", "-port", "-ip", "cpulist", "-hostname"]
            .iter()
            .any(|s| n.ends_with(s))
}

/// A setting whose value can hold a password, a key or the user that
/// signs in with them (`SENSITIVE_CONFIG`, and any `*pass*`/`*auth`).
fn secret(name: &str) -> bool {
    let n = canonical(name);
    matches!(n.as_str(), "masteruser" | "primaryuser")
        || n.contains("pass")
        || n.ends_with("auth")
        || n.contains("secret")
        || n.contains("token")
}

fn immutable(name: &str) -> bool {
    IMMUTABLE.contains(&canonical(name).as_str())
}

/// The unit of a value: bytes for the memory settings (when the value is a
/// number: `maxmemory-clients` takes a percentage too), the documented
/// time units, and Dragonfly's `_usec` / `_ms` names.
fn unit(name: &str, value: &str) -> Option<&'static str> {
    let n = canonical(name);
    if value.parse::<f64>().is_err() {
        return None;
    }
    if BYTES.contains(&n.as_str()) || n.ends_with("-bytes") {
        return Some("B");
    }
    if let Some((_, u)) = TIMES.iter().find(|(k, _)| *k == n) {
        return Some(u);
    }
    if n.ends_with("-usec") || n.ends_with("-us") {
        Some("us")
    } else if n.ends_with("-ms") {
        Some("ms")
    } else {
        None
    }
}

/// `yes`/`no` (Dragonfly: `true`/`false`) are booleans, numbers are
/// numbers; the rest is text (`save`, `bind`… are space-separated).
fn kind(value: &str) -> &'static str {
    if matches!(value, "yes" | "no" | "true" | "false") {
        "bool"
    } else if value.parse::<i64>().is_ok() {
        "integer"
    } else if value.parse::<f64>().is_ok_and(f64::is_finite) {
        "real"
    } else {
        "string"
    }
}

/// One `CONFIG GET` pair as a setting.
fn setting(server: Server, name: String, value: String, valkey_major: u32) -> Setting {
    let restart = if server == Server::Dragonfly {
        None
    } else if canonical(&name) == "io-threads" && server == Server::Valkey && valkey_major >= 9 {
        // Valkey 9 changes its I/O threads at runtime.
        Some(false)
    } else {
        Some(immutable(&name))
    };
    let mut s = Setting {
        unit: unit(&name, &value).map(str::to_string),
        kind: Some(kind(&value).into()),
        restart,
        host_specific: host_specific(&name),
        ..Setting::server(name, Some(value))
    };
    if secret(&s.name) {
        s.seal();
    }
    s
}

/// A reply of pairs (RESP2 flat array or RESP3 map).
fn pairs(v: Value) -> Vec<(String, String)> {
    match v {
        Value::Map(m) => m
            .into_iter()
            .map(|(k, v)| (text_of(&k), text_of(&v)))
            .collect(),
        Value::Array(a) => a
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| (text_of(&c[0]), text_of(&c[1])))
            .collect(),
        _ => Vec::new(),
    }
}

/// `MODULE LIST`: each module as name and version.
fn modules(v: Value) -> Vec<Extension> {
    let Value::Array(list) = v else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|m| {
            let fields = pairs(m);
            let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            Some(Extension {
                scope: SCOPE_SERVER.into(),
                name: get("name")?,
                version: get("ver").filter(|v| !v.is_empty()),
                kind: "module".into(),
                status: None,
            })
        })
        .collect()
}

/// A refused read becomes a note; a lost connection is the error.
fn refused(e: RedisError) -> Result<String> {
    if e.is_io_error() || e.is_connection_refusal() || e.is_timeout() || e.is_connection_dropped() {
        Err(Error::Connect(e.to_string()))
    } else {
        Ok(e.to_string())
    }
}

/// The version as the server names itself (`df-v1.25.1` → `1.25.1`).
fn version(server: Server, info: &std::collections::HashMap<String, String>) -> String {
    let get = |k: &str| info.get(k).cloned();
    match server {
        Server::Dragonfly => get("dragonfly_version").map(|v| {
            v.trim_start_matches("df-")
                .trim_start_matches('v')
                .to_string()
        }),
        Server::Valkey => get("valkey_version").or_else(|| get("redis_version")),
        _ => get("redis_version"),
    }
    .unwrap_or_default()
}

pub(crate) async fn read(s: &mut RedisSession) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let info = match s.send(&[b"INFO", b"server"]).await {
        Ok(v) => parse_info(&text_of(&v)),
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!("No se pudo leer INFO server: {m}"));
            Default::default()
        }
    };
    let server = Server::of(&info);
    out.version = version(server, &info);
    let valkey_major = out
        .version
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    let mode = info.get("redis_mode").cloned();
    out.edition = Some(match &mode {
        Some(m) => format!("{} ({m})", server.name()),
        None => server.name().into(),
    });
    for (name, value, host) in [
        ("config_file", info.get("config_file").cloned(), true),
        ("redis_mode", mode, false),
    ] {
        if let Some(v) = value {
            out.settings.push(Setting {
                category: Some("INFO server".into()),
                kind: Some("string".into()),
                read_only: true,
                host_specific: host,
                ..Setting::server(name, Some(v))
            });
        }
    }

    match s.send(&[b"CONFIG", b"GET", b"*"]).await {
        Ok(v) => {
            let mut all = pairs(v);
            all.sort_by(|a, b| a.0.cmp(&b.0));
            all.dedup_by(|a, b| a.0 == b.0);
            for (name, value) in all {
                out.settings
                    .push(setting(server, name, value, valkey_major));
            }
        }
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!(
                "No se pudo leer la configuración (CONFIG GET): {m}. Los servicios administrados \
                 (ElastiCache, Memorystore, Azure Cache for Redis…) desactivan o renombran CONFIG: \
                 su configuración está en su consola o su grupo de parámetros; con ACL, el usuario \
                 necesita +config|get."
            ));
        }
    }

    match s.send(&[b"MODULE", b"LIST"]).await {
        Ok(v) => out.extensions = modules(v),
        Err(e) => {
            let m = refused(e)?;
            out.notes.push(format!(
                "No se pudieron leer los módulos (MODULE LIST): {m}"
            ));
        }
    }
    Ok(out)
}

/// The statements that give the server `changes`. `dragonfly`: the driver
/// is Dragonfly's (its restart needs aren't known).
pub(crate) fn script(dragonfly: bool, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut file = Vec::new();
    let mut no_default = Vec::new();
    let mut protected = Vec::new();
    let mut set = 0;
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            out.warnings.push(format!(
                "«{name}»: {} no tiene configuración por base: quedó afuera.",
                if dragonfly { "Dragonfly" } else { "Redis" }
            ));
            continue;
        }
        let n = canonical(name);
        if matches!(n.as_str(), "config_file" | "config-file" | "redis-mode") {
            continue;
        }
        if n == "replicaof" || n == "slaveof" {
            out.warnings.push(format!(
                "«{name}» se cambia con el comando REPLICAOF (o en el archivo de configuración), \
                 no con CONFIG SET: quedó afuera para no convertir el servidor en réplica de otro."
            ));
            continue;
        }
        let Some(value) = &c.value else {
            no_default.push(name.to_string());
            continue;
        };
        let restart = c.restart.unwrap_or_else(|| !dragonfly && immutable(name));
        if restart {
            file.push(format!("{name} {}", quote_arg(value)));
            continue;
        }
        if PROTECTED.contains(&n.as_str()) {
            protected.push(name.to_string());
        }
        out.statements.push(format!(
            "CONFIG SET {} {}",
            quote_arg(name),
            quote_arg(value)
        ));
        set += 1;
    }
    if set > 0 {
        out.statements.push("CONFIG REWRITE".into());
        out.warnings.push(
            "CONFIG REWRITE guarda los cambios en el archivo de configuración del servidor; \
             falla si arrancó sin uno (config_file vacío en INFO server) y entonces lo cambiado \
             se pierde al reiniciar. En un cluster, CONFIG SET cambia solo el nodo donde se corre."
                .into(),
        );
    }
    if dragonfly && set > 0 {
        out.warnings.push(
            "Dragonfly cambia en caliente solo algunos flags (maxmemory, timeout, \
             slowlog_log_slower_than…): CONFIG SET rechaza los demás, que se fijan al iniciar \
             con --flag o en el archivo de --flagfile."
                .into(),
        );
    }
    if !protected.is_empty() {
        out.warnings.push(format!(
            "CONFIG SET los rechaza salvo que el servidor tenga enable-protected-configs: {}.",
            protected.join(", ")
        ));
    }
    if !file.is_empty() {
        out.warnings.push(format!(
            "Solo se fijan al iniciar: van en {} y necesitan reiniciar el servidor: {}.",
            if dragonfly {
                "los flags de inicio (--flag o --flagfile)"
            } else {
                "redis.conf (valkey.conf en Valkey)"
            },
            file.join("; ")
        ));
    }
    if !no_default.is_empty() {
        out.warnings.push(format!(
            "No hay un comando para volver una opción a su valor por omisión: se saca del archivo \
             de configuración y se reinicia: {}.",
            no_default.join(", ")
        ));
    }
    if !changes.settings.is_empty() {
        out.warnings.push(
            "En servicios administrados (ElastiCache, Memorystore, Azure Cache for Redis…) CONFIG \
             está desactivado o limitado: la configuración se cambia desde su consola o su grupo \
             de parámetros."
                .into(),
        );
    }
    for e in &changes.extensions {
        match e.action.as_str() {
            EXTENSION_REMOVE => {
                out.statements
                    .push(format!("MODULE UNLOAD {}", quote_arg(&e.name)));
                out.warnings.push(format!(
                    "MODULE UNLOAD {} necesita enable-module-command y falla si hay claves de sus \
                     tipos o si el módulo viene con el servidor; sacá también su loadmodule del \
                     archivo de configuración.",
                    e.name
                ));
            }
            EXTENSION_INSTALL | EXTENSION_UPDATE => out.warnings.push(format!(
                "El módulo «{}»{} se carga desde su archivo en el servidor: loadmodule en el \
                 archivo de configuración y reiniciar (o MODULE LOAD <ruta>, con \
                 enable-module-command).",
                e.name,
                e.version
                    .as_deref()
                    .map(|v| format!(" (versión {v})"))
                    .unwrap_or_default()
            )),
            other => out.warnings.push(format!(
                "Módulo «{}»: acción «{other}» desconocida: quedó afuera.",
                e.name
            )),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, SCOPE_DATABASE};
    use std::collections::HashMap;

    fn change(name: &str, value: Option<&str>, restart: Option<bool>) -> SettingChange {
        SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        }
    }

    #[test]
    fn config_set_and_rewrite() {
        let s = script(
            false,
            &SettingsChanges {
                database: None,
                settings: vec![
                    change("maxmemory", Some("104857600"), Some(false)),
                    change("maxmemory-policy", Some("allkeys-lru"), Some(false)),
                    change("save", Some("3600 1 300 100"), Some(false)),
                    change("notify-keyspace-events", Some(""), Some(false)),
                    change("dir", Some("/data/redis"), Some(false)),
                    change("databases", Some("32"), Some(true)),
                    // The target didn't say: the list knows.
                    change("io-threads", Some("4"), None),
                    change("replicaof", Some("10.0.0.1 6379"), Some(true)),
                    change("hz", None, Some(false)),
                    SettingChange {
                        scope: SCOPE_DATABASE.into(),
                        ..change("x", Some("1"), None)
                    },
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "CONFIG SET maxmemory 104857600",
                "CONFIG SET maxmemory-policy allkeys-lru",
                "CONFIG SET save \"3600 1 300 100\"",
                "CONFIG SET notify-keyspace-events \"\"",
                "CONFIG SET dir /data/redis",
                "CONFIG REWRITE",
            ]
        );
        let all = s.warnings.join("\n");
        assert!(all.contains("databases 32; io-threads 4"), "{all}");
        assert!(all.contains("REPLICAOF"), "{all}");
        assert!(all.contains("enable-protected-configs: dir"), "{all}");
        assert!(
            all.contains("valor por omisión") && all.contains("hz"),
            "{all}"
        );
        assert!(all.contains("config_file vacío"), "{all}");
    }

    #[test]
    fn dragonfly_script_and_modules() {
        let s = script(
            true,
            &SettingsChanges {
                database: None,
                settings: vec![change("slowlog_log_slower_than", Some("5000"), None)],
                extensions: vec![
                    ExtensionChange {
                        scope: SCOPE_SERVER.into(),
                        name: "search".into(),
                        kind: "module".into(),
                        version: Some("21015".into()),
                        action: EXTENSION_INSTALL.into(),
                    },
                    ExtensionChange {
                        scope: SCOPE_SERVER.into(),
                        name: "my mod".into(),
                        kind: "module".into(),
                        version: None,
                        action: EXTENSION_REMOVE.into(),
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "CONFIG SET slowlog_log_slower_than 5000",
                "CONFIG REWRITE",
                "MODULE UNLOAD \"my mod\"",
            ]
        );
        let all = s.warnings.join("\n");
        assert!(all.contains("Dragonfly cambia en caliente"), "{all}");
        assert!(all.contains("«search» (versión 21015)"), "{all}");
    }

    #[test]
    fn settings_read() {
        let s = setting(Server::Redis, "requirepass".into(), "hunter2".into(), 0);
        assert_eq!(s.value, None);
        assert_eq!(s.hash.as_deref().map(str::len), Some(64));
        for n in [
            "masterauth",
            "primaryauth",
            "tls-key-file-pass",
            "masteruser",
        ] {
            assert!(secret(n), "{n}");
        }
        assert!(!secret("tls-auth-clients"));
        let s = setting(Server::Redis, "maxmemory".into(), "0".into(), 0);
        assert_eq!(s.unit.as_deref(), Some("B"));
        assert_eq!(s.kind.as_deref(), Some("integer"));
        assert_eq!(s.restart, Some(false));
        let s = setting(Server::Redis, "maxmemory-clients".into(), "10%".into(), 0);
        assert_eq!(s.unit, None);
        assert_eq!(s.kind.as_deref(), Some("string"));
        let s = setting(Server::Redis, "databases".into(), "16".into(), 0);
        assert_eq!(s.restart, Some(true));
        assert!(!s.read_only);
        assert_eq!(
            setting(Server::Redis, "appendonly".into(), "no".into(), 0)
                .kind
                .as_deref(),
            Some("bool")
        );
        assert_eq!(
            setting(Server::Redis, "timeout".into(), "0".into(), 0)
                .unit
                .as_deref(),
            Some("s")
        );
        assert_eq!(
            setting(
                Server::Redis,
                "slowlog-log-slower-than".into(),
                "10000".into(),
                0
            )
            .unit
            .as_deref(),
            Some("us")
        );
        assert_eq!(
            setting(Server::Redis, "io-threads".into(), "1".into(), 0).restart,
            Some(true)
        );
        assert_eq!(
            setting(Server::Valkey, "io-threads".into(), "1".into(), 9).restart,
            Some(false)
        );
        let d = setting(
            Server::Dragonfly,
            "tiered_max_pending_stash_bytes".into(),
            "1".into(),
            0,
        );
        assert_eq!(d.restart, None);
        assert_eq!(d.unit.as_deref(), Some("B"));
        assert_eq!(
            setting(
                Server::Dragonfly,
                "max_busy_read_usec".into(),
                "1".into(),
                0
            )
            .unit
            .as_deref(),
            Some("us")
        );
        for n in [
            "bind",
            "port",
            "dir",
            "tls-cert-file",
            "cluster-announce-ip",
            "server-cpulist",
            "announce_port",
            "tls_ca_cert_dir",
        ] {
            assert!(host_specific(n), "{n}");
        }
        assert!(!host_specific("dbfilename"));
        assert!(!host_specific("maxmemory"));
    }

    #[test]
    fn servers_and_replies() {
        let info = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let df = info(&[
            ("redis_version", "7.4.0"),
            ("dragonfly_version", "df-v2.0.0"),
        ]);
        assert_eq!(Server::of(&df), Server::Dragonfly);
        assert_eq!(version(Server::Dragonfly, &df), "2.0.0");
        let vk = info(&[
            ("redis_version", "7.2.4"),
            ("server_name", "valkey"),
            ("valkey_version", "9.1.2"),
        ]);
        assert_eq!(Server::of(&vk), Server::Valkey);
        assert_eq!(version(Server::Valkey, &vk), "9.1.2");
        let kdb = info(&[
            ("redis_version", "6.3.4"),
            ("executable", "/usr/local/bin/keydb-server"),
        ]);
        assert_eq!(Server::of(&kdb), Server::KeyDb);
        assert_eq!(
            Server::of(&info(&[("redis_version", "7.4.1")])),
            Server::Redis
        );

        let flat = Value::Array(vec![
            Value::BulkString(b"maxmemory".to_vec()),
            Value::BulkString(b"0".to_vec()),
            Value::BulkString(b"save".to_vec()),
            Value::BulkString(b"".to_vec()),
        ]);
        assert_eq!(
            pairs(flat),
            vec![
                ("maxmemory".to_string(), "0".to_string()),
                ("save".to_string(), String::new())
            ]
        );
        let list = Value::Array(vec![Value::Array(vec![
            Value::BulkString(b"name".to_vec()),
            Value::BulkString(b"search".to_vec()),
            Value::BulkString(b"ver".to_vec()),
            Value::Int(21015),
        ])]);
        let m = modules(list);
        assert_eq!(m[0].name, "search");
        assert_eq!(m[0].version.as_deref(), Some("21015"));
        assert_eq!(m[0].kind, "module");
    }
}
