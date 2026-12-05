//! "Comparar configuración" (docs/config-compare.md) on MySQL and the
//! engines that speak its protocol, each from its own catalog:
//!
//! - **MySQL** (Percona, Aurora, Cloud SQL, RDS, Azure) and **MariaDB**:
//!   the system variables, plugins and components (see [`mysql`]).
//! - **TiDB**: its variables and the configuration of every TiDB, TiKV, PD
//!   and TiFlash of the cluster (see [`tidb`]).
//! - **OceanBase**: its parameters and system variables (see [`oceanbase`]).
//! - **StarRocks, Doris and VeloDB**: the FE and BE configuration, the
//!   variables and the plugins (see [`olap`]).
//! - **SingleStore, Databend, Manticore Search and GreptimeDB**: what each
//!   one exposes over SQL (see [`others`]).
//!
//! Every engine with databases adds the options of the database asked as
//! [`SCOPE_DATABASE`] settings: those "Propiedades" shows
//! (`crate::properties`), named as `ALTER DATABASE` takes them (`CHARACTER
//! SET`, `COLLATE`, `READ ONLY`…), and the script changes them with the same
//! `ALTER DATABASE`.
//!
//! The items of a configuration file (TiDB's `SHOW CONFIG`, the FE and BE
//! configuration of StarRocks and Doris, OceanBase's parameters, Databend's
//! configs, Manticore's settings) are named `<component>.<item>`
//! (`tikv.raftstore.capacity`, `fe.qe_max_connection`,
//! `observer.memory_limit`): they never clash with a variable of the same
//! name and the script knows which statement takes each. Variables keep
//! their bare name.
//!
//! Values that can hold a password, a key, a token or credentials are
//! sealed ([`secret`]); the host's own paths, ports, addresses and ids are
//! host-specific ([`host_specific`]). The MySQL family reports no units
//! (sizes are in bytes, times in the unit each variable documents), so
//! `unit` stays empty; engines whose values carry their unit (`8G`, `10s`,
//! `1GiB`) keep it in the value.

mod mysql;
mod oceanbase;
mod olap;
mod others;
mod tidb;

use crate::session::{lit, MySqlSession};
use crate::Variant;
use dbine_driver::settings::{
    ServerSettings, Setting, SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{FieldKind, Result, SyncScript};
use mysql_async::Row;
use std::collections::BTreeMap;

/// Every variant reads its configuration and scripts at least part of it.
pub(crate) fn supported(_v: Variant) -> bool {
    true
}

pub(crate) async fn read(s: &mut MySqlSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    match s.variant {
        Variant::MySql | Variant::MariaDb => mysql::read(s, &mut out).await?,
        Variant::TiDb => tidb::read(s, &mut out).await?,
        Variant::OceanBase => oceanbase::read(s, &mut out).await?,
        Variant::StarRocks | Variant::Doris => olap::read(s, &mut out).await?,
        Variant::SingleStore => others::singlestore(s, &mut out).await?,
        Variant::Databend => others::databend(s, &mut out).await?,
        Variant::Manticore => others::manticore(s, &mut out).await?,
        Variant::GreptimeDb => others::greptime(s, &mut out).await?,
        // Managed products behave as their base engine.
        Variant::AuroraMySql | Variant::CloudSqlMySql | Variant::VeloDb => {}
    }
    if let Some(db) = database.filter(|d| !d.is_empty()) {
        database_settings(s, db, &mut out).await?;
    }
    for setting in &mut out.settings {
        // A switch (`true`, `OFF`) is neither a path nor a secret, whatever
        // its name (Doris' `allow_replica_on_same_host`).
        if setting.value.as_deref().is_some_and(on_off) {
            continue;
        }
        setting.host_specific |= host_specific(&setting.name);
        if secret(&setting.name) || setting.value.as_deref().is_some_and(secret_value) {
            setting.seal();
        }
    }
    Ok(out)
}

/// The statements that give the target `changes`: the engine's own for the
/// server's settings and extensions, `ALTER DATABASE` for the database's.
pub(crate) fn script(product: Variant, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut server = Vec::new();
    for c in &changes.settings {
        match c.scope.as_str() {
            SCOPE_SERVER => server.push(c),
            SCOPE_DATABASE => {}
            other => out.warnings.push(format!(
                "«{}»: alcance «{other}» desconocido: quedó afuera.",
                c.name
            )),
        }
    }
    let extensions = &changes.extensions;
    match product.base() {
        Variant::MySql | Variant::MariaDb => mysql::script(product, &server, extensions, &mut out),
        Variant::TiDb => tidb::script(&server, extensions, &mut out),
        Variant::OceanBase => oceanbase::script(&server, extensions, &mut out),
        Variant::StarRocks | Variant::Doris => olap::script(product, &server, extensions, &mut out),
        v => others::script(v, &server, extensions, &mut out),
    }
    database_script(product.base(), changes, &mut out);
    Ok(out)
}

/// A catalog read the server may refuse (privileges): `None`, with a note
/// saying what couldn't be read and why. Only a lost connection is an error.
pub(super) async fn read_or_note(
    s: &mut MySqlSession,
    sql: &str,
    out: &mut ServerSettings,
    what: &str,
) -> Result<Option<Vec<Row>>> {
    match s.rows(sql).await {
        Ok(rows) => Ok(Some(rows)),
        Err(e) if e.is_query() => {
            out.notes.push(format!("No se pudo leer {what}: {e}"));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// A catalog read an older version may lack: `None` when it fails.
pub(super) async fn read_optional(s: &mut MySqlSession, sql: &str) -> Result<Option<Vec<Row>>> {
    match s.rows(sql).await {
        Ok(rows) => Ok(Some(rows)),
        Err(e) if e.is_query() => {
            tracing::debug!("{:?}: {sql}: {e}", s.variant);
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// A name lowercased with `-` and `.` as `_`, to match its words.
fn words(name: &str) -> String {
    name.to_ascii_lowercase().replace(['-', '.'], "_")
}

/// `name` is one of `list`, or ends in one of them after a `_`.
fn ends_in(name: &str, list: &[&str]) -> bool {
    list.iter()
        .any(|w| name == *w || name.strip_suffix(w).is_some_and(|rest| rest.ends_with('_')))
}

/// Settings whose value is a password, a key, a token or credentials (a
/// connection string, a URL).
pub(super) fn secret(name: &str) -> bool {
    let n = words(name);
    // `disconnect_on_expired_password` is a switch.
    if n.contains("expired_password") || switch(&n) {
        return false;
    }
    ends_in(
        &n,
        &[
            "password",
            "passwd",
            "pwd",
            "passphrase",
            "secret",
            "secret_key",
            "secret_id",
            "access_key",
            "private_key",
            "master_key",
            "shared_key",
            "token",
            "credential",
            "credentials",
            "sst_auth",
            "filekey",
            "kms_info",
            "conninfo",
            "uri",
            "url",
            "dsn",
        ],
    )
}

/// A value that carries credentials whatever its setting's name:
/// `password=…`, `secret-access-key=…`, `scheme://user:password@host`.
pub(super) fn secret_value(value: &str) -> bool {
    let v = value.to_ascii_lowercase();
    let keys = [
        "password=",
        "passwd=",
        "pwd=",
        "secret=",
        "secret_key=",
        "secret-key=",
        "access_key=",
        "access-key=",
        "secret_access_key=",
        "secret-access-key=",
        "token=",
    ];
    keys.iter().any(|k| v.contains(k))
        || v.split("://").skip(1).any(|rest| {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            authority
                .rsplit_once('@')
                .is_some_and(|(user, _)| user.contains(':'))
        })
}

/// Paths, ports, addresses and ids of this host (or of this member of the
/// cluster): they differ on every server by nature.
pub(super) fn host_specific(name: &str) -> bool {
    let n = words(name);
    const NAMES: &[&str] = &[
        "datadir",
        "basedir",
        "tmpdir",
        "server_id",
        "log_error",
        "relay_log",
        "relay_log_index",
        "log_bin_index",
        "secure_file_priv",
        "gtid_executed",
        "gtid_purged",
        "gtid_owned",
        "gtid_current_pos",
        "gtid_binlog_pos",
        "gtid_binlog_state",
        "gtid_slave_pos",
        "system_time_zone",
        "wsrep_node_name",
        "report_user",
        "report_password",
        "worker_pid",
        "configuration_file",
        "zone",
        "devname",
        "rootservice_list",
    ];
    const LAST_WORDS: &[&str] = &[
        "port",
        "ports",
        "dir",
        "directory",
        "directories",
        "path",
        "host",
        "hostname",
        "addr",
        "address",
        "addresses",
        "socket",
        "file",
        "filename",
        "basename",
        "networks",
        "listen",
        "uuid",
        "uid",
        "ip",
    ];
    const SSL_FILES: &[&str] = &[
        "ssl_ca",
        "ssl_capath",
        "ssl_cert",
        "ssl_key",
        "ssl_crl",
        "ssl_crlpath",
    ];
    // Switches, and specs whose name ends like a path.
    const NOT_HOST: &[&str] = &[
        "core_file",
        "aria_sync_log_dir",
        "reuse_addr",
        "data_file_path",
    ];
    if NAMES.contains(&n.as_str()) {
        return true;
    }
    if ends_in(&n, NOT_HOST) || switch(&n) || n.split('_').any(|w| w == "per") {
        return false;
    }
    // The LDAP server is another host, the same for every member.
    if n.split('_').any(|w| w == "ldap") && ends_in(&n, &["host", "port"]) {
        return false;
    }
    n.rsplit('_')
        .next()
        .is_some_and(|w| LAST_WORDS.contains(&w))
        || ends_in(&n, SSL_FILES)
}

/// A switch whose name mentions what it turns on: StarRocks'
/// `enable_collect_tablet_num_in_show_proc_backend_disk_path`,
/// `enable_task_info_mask_credential`.
fn switch(words: &str) -> bool {
    words
        .split('_')
        .any(|w| matches!(w, "enable" | "enabled" | "disable" | "disabled"))
}

/// The contract's kind for an engine's type name: MySQL's `Integer`,
/// MariaDB's `BIGINT UNSIGNED`, StarRocks' `long[]`, Doris'
/// `std::vector<std::string>`, OceanBase's `STR_LIST`, Databend's `UInt64`.
/// Types whose values carry a unit (`CAPACITY`, `TIME`) have none.
pub(super) fn kind_of(engine_type: &str) -> Option<String> {
    let t = engine_type.trim().to_ascii_lowercase();
    let kind = if t.starts_with("bool") {
        "bool"
    } else if t.contains("[]")
        || t.starts_with("list")
        || t.starts_with("std::vector")
        || t.ends_with("_list")
        || t == "set"
        || t == "flagset"
    {
        "list"
    } else if t.starts_with("enum") {
        "enum"
    } else if t.contains("int") || matches!(t.as_str(), "long" | "short" | "byte") {
        "integer"
    } else if t.starts_with("float")
        || matches!(t.as_str(), "double" | "numeric" | "real" | "decimal")
    {
        "real"
    } else if t.contains("string") || t.starts_with("varchar") || t == "str" {
        "string"
    } else {
        return None;
    };
    Some(kind.into())
}

/// A switch's value: `true`, `false`, `ON`, `OFF`.
fn on_off(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "true" | "false" | "on" | "off"
    )
}

pub(super) fn yes(v: Option<&str>) -> bool {
    matches!(
        v.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "y" | "on")
    )
}

/// A plain number (`64`, `-1`, `0.5`).
pub(super) fn is_number(v: &str) -> bool {
    let digits = v.strip_prefix('-').unwrap_or(v);
    let (int, frac) = digits.split_once('.').unwrap_or((digits, "0"));
    !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && !frac.is_empty()
        && frac.bytes().all(|b| b.is_ascii_digit())
}

/// A value for `SET … =`: numbers as they are (a quoted number is a type
/// error for MySQL's numeric variables), anything else as a string.
pub(super) fn value_sql(value: &str) -> String {
    if is_number(value) {
        value.to_string()
    } else {
        lit(value)
    }
}

/// A variable's name as `SET` takes it unquoted (component variables have
/// a dot: `validate_password.length`).
pub(super) fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.'))
}

/// `name` is one of the whitespace-separated names of `list`.
pub(super) fn listed(list: &str, name: &str) -> bool {
    list.split_ascii_whitespace().any(|n| n == name)
}

/// A comma-separated list of names, for a warning.
pub(super) fn names(list: &[String]) -> String {
    list.join(", ")
}

/// One setting per name from rows of several instances (TiKV stores, BEs,
/// OceanBase servers): the first instance's, and a note naming the
/// settings whose instances disagree.
pub(super) fn merge_instances(rows: Vec<Setting>, out: &mut ServerSettings, what: &str) {
    let mut merged: BTreeMap<String, Setting> = BTreeMap::new();
    let mut differ = Vec::new();
    for s in rows {
        match merged.get(&s.name) {
            Some(first) => {
                if first.value != s.value && !differ.contains(&s.name) {
                    differ.push(s.name);
                }
            }
            None => {
                merged.insert(s.name.clone(), s);
            }
        }
    }
    out.settings.extend(merged.into_values());
    if !differ.is_empty() {
        let shown = differ.len().min(20);
        let more = if differ.len() > shown { ", …" } else { "" };
        out.notes.push(format!(
            "Difieren entre las instancias de {what} (se muestra el valor de la primera): {}{more}.",
            differ[..shown].join(", ")
        ));
    }
}

/// "Propiedades"' keys (`crate::properties`) and the names `ALTER
/// DATABASE` gives them.
const DATABASE_OPTIONS: &[(&str, &str)] = &[
    ("charset", "CHARACTER SET"),
    ("collation", "COLLATE"),
    ("read_only", "READ ONLY"),
    ("encryption", "DEFAULT ENCRYPTION"),
    ("comment", "COMMENT"),
    ("placement_policy", "PLACEMENT POLICY"),
    ("replication", "REPLICATION"),
    ("data_quota", "DATA QUOTA"),
    ("replica_quota", "REPLICA QUOTA"),
    ("transaction_quota", "TRANSACTION QUOTA"),
    ("properties", "PROPERTIES"),
    ("ttl", "ttl"),
];

/// The options of the database asked, from "Propiedades". A database the
/// user can't read becomes a note.
async fn database_settings(
    s: &mut MySqlSession,
    database: &str,
    out: &mut ServerSettings,
) -> Result<()> {
    if !crate::properties::supported(s.variant) {
        return Ok(());
    }
    let props = match s.properties(database).await {
        Ok(p) => p,
        Err(e) if e.is_query() || matches!(e, dbine_driver::Error::Unsupported(_)) => {
            out.notes.push(format!(
                "No se pudieron leer las opciones de la base «{database}»: {e}"
            ));
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    for f in &props.fields {
        let Some(value) = props.values.get(f.key) else {
            continue;
        };
        let name = DATABASE_OPTIONS
            .iter()
            .find(|(k, _)| *k == f.key)
            .map_or(f.key, |(_, n)| n);
        let (value, kind) = match &f.kind {
            FieldKind::Bool => (
                if yes(Some(value)) { "ON" } else { "OFF" }.to_string(),
                "bool",
            ),
            FieldKind::Select(_) => (value.clone(), "enum"),
            _ => (value.clone(), "string"),
        };
        out.settings.push(Setting {
            category: Some(if f.group.is_empty() {
                "Base de datos".into()
            } else {
                format!("Base de datos / {}", f.group)
            }),
            kind: Some(kind.into()),
            description: Some(f.label.into()),
            source: Some("ALTER DATABASE".into()),
            restart: Some(false),
            ..Setting::database(name, Some(value))
        });
    }
    Ok(())
}

/// `ALTER DATABASE` for the database's options, through "Propiedades"'
/// own statements (they validate each value).
fn database_script(v: Variant, changes: &SettingsChanges, out: &mut SyncScript) {
    let wanted: Vec<&SettingChange> = changes
        .settings
        .iter()
        .filter(|c| c.scope == SCOPE_DATABASE)
        .collect();
    if wanted.is_empty() {
        return;
    }
    let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
        for c in wanted {
            out.warnings.push(format!(
                "«{}» es de la base y no se indicó cuál: quedó afuera.",
                c.name
            ));
        }
        return;
    };
    if !crate::properties::supported(v) {
        for c in wanted {
            out.warnings.push(format!(
                "«{}»: este motor no cambia opciones de una base: quedó afuera.",
                c.name
            ));
        }
        return;
    }
    let mut keys = BTreeMap::new();
    for c in wanted {
        let name = c.name.as_str();
        let Some(key) = DATABASE_OPTIONS
            .iter()
            .find(|(_, n)| n.eq_ignore_ascii_case(name))
            .map(|(k, _)| *k)
        else {
            out.warnings.push(format!(
                "«{name}» no es una opción de la base que se pueda cambiar: quedó afuera."
            ));
            continue;
        };
        let value = match (&c.value, key) {
            (Some(value), "read_only" | "encryption") => {
                if yes(Some(value)) { "true" } else { "" }.to_string()
            }
            (Some(value), _) => value.clone(),
            (None, "read_only" | "encryption" | "comment" | "placement_policy" | "ttl") => {
                String::new()
            }
            (None, _) => {
                out.warnings.push(format!(
                    "«{name}» de la base no tiene un valor por defecto al que volver: quedó afuera."
                ));
                continue;
            }
        };
        // Each one alone first: a value it refuses stays out, with why.
        let one = BTreeMap::from([(key.to_string(), value.clone())]);
        if let Err(e) = crate::properties::alter(v, db, &one) {
            out.warnings
                .push(format!("«{name}» de la base: {e}: quedó afuera."));
            continue;
        }
        keys.insert(key.to_string(), value);
    }
    if keys.is_empty() {
        return;
    }
    let charset = keys.contains_key("charset") || keys.contains_key("collation");
    match crate::properties::alter(v, db, &keys) {
        Ok(statements) => out.statements.extend(statements),
        Err(e) => out
            .warnings
            .push(format!("Las opciones de la base quedaron afuera: {e}")),
    }
    if charset {
        out.warnings.push(
            "CHARACTER SET y COLLATE de la base valen para las tablas nuevas: las existentes \
             conservan los suyos."
                .into(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn change(name: &str, value: Option<&str>, restart: Option<bool>) -> SettingChange {
        SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        }
    }

    #[test]
    fn secrets() {
        for name in [
            "report_password",
            "keyring_encrypted_file_password",
            "authentication_ldap_simple_bind_root_pwd",
            "wsrep_sst_auth",
            "aws_s3_secret_key",
            "azure_blob_sas_token",
            "fe.azure_adls2_oauth2_client_secret",
            "be.object_storage_secret_access_key",
            "default_master_key",
            "file_key_management_filekey",
            "tikv.security.encryption.master-key.secret-access-key",
            "observer.external_kms_info",
        ] {
            assert!(secret(name), "{name}");
        }
        for name in [
            "disconnect_on_expired_password",
            "validate_password.length",
            "password_history",
            "caching_sha2_password_private_key_path",
            "innodb_ft_max_token_size",
            "ngram_token_size",
            "enable_token_check",
            "fe.enable_task_info_mask_credential",
            "be.enable_resolve_hostname_to_ip_in_load_error_url",
            "max_connections",
        ] {
            assert!(!secret(name), "{name}");
        }
        assert!(secret_value("host=db user=x password=y"));
        assert!(secret_value(
            "s3://bucket/path?access-key=AK&secret-access-key=SK"
        ));
        assert!(secret_value("mysql://repl:pw@primary:3306/"));
        assert!(!secret_value("http://primary:8080/x@y"));
        assert!(!secret_value("STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION"));
    }

    #[test]
    fn host_settings() {
        for name in [
            "datadir",
            "port",
            "server_id",
            "server_uuid",
            "bind_address",
            "slow_query_log_file",
            "ssl_ca",
            "mysqlx_ssl_key",
            "innodb_data_home_dir",
            "tidb.advertise-address",
            "tidb.status.status-port",
            "be.storage_root_path",
            "fe.priority_networks",
            "searchd.listen",
        ] {
            assert!(host_specific(name), "{name}");
        }
        for name in [
            "max_connections",
            "innodb_file_per_table",
            "slow_query_log",
            "innodb_log_file_size",
            "local_infile",
            "core_file",
            "innodb_buffer_pool_in_core_file",
            "fe.brpc_reuse_addr",
            "fe.enable_collect_tablet_num_in_show_proc_backend_disk_path",
            "fe.tablet_sched_slot_num_per_path",
            "be.max_client_cache_size_per_host",
            "innodb_data_file_path",
            "innodb_temp_data_file_path",
            "authentication_ldap_simple_server_host",
            "fe.ldap_port",
        ] {
            assert!(!host_specific(name), "{name}");
        }
        assert!(host_specific("authentication_ldap_sasl_ca_path"));
        assert!(on_off("OFF") && on_off("true") && !on_off("1") && !on_off("/var/lib"));
    }

    #[test]
    fn kinds() {
        for (t, k) in [
            ("Integer", "integer"),
            ("BIGINT UNSIGNED", "integer"),
            ("Boolean", "bool"),
            ("BOOLEAN", "bool"),
            ("Enumeration", "enum"),
            ("Set", "list"),
            ("FLAGSET", "list"),
            ("Numeric", "real"),
            ("DOUBLE", "real"),
            ("VARCHAR", "string"),
            ("long[]", "list"),
            ("std::vector<std::string>", "list"),
            ("std::string", "string"),
            ("int32_t", "integer"),
            ("STR_LIST", "list"),
            ("UInt64", "integer"),
        ] {
            assert_eq!(kind_of(t).as_deref(), Some(k), "{t}");
        }
        assert_eq!(kind_of("CAPACITY"), None);
    }

    #[test]
    fn values_and_names() {
        assert_eq!(value_sql("200"), "200");
        assert_eq!(value_sql("-1"), "-1");
        assert_eq!(value_sql("10.000000"), "10.000000");
        assert_eq!(value_sql("ON"), "'ON'");
        assert_eq!(value_sql("it's"), "'it''s'");
        assert_eq!(value_sql("1e5"), "'1e5'");
        assert!(plain_name("validate_password.length"));
        assert!(!plain_name("x; DROP TABLE t"));
        assert!(!plain_name(""));
    }

    #[test]
    fn database_options_script() {
        let db = |name: &str, value: Option<&str>| SettingChange {
            scope: SCOPE_DATABASE.into(),
            ..change(name, value, None)
        };
        let s = script(
            Variant::MySql,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    db("CHARACTER SET", Some("utf8mb4")),
                    db("COLLATE", Some("utf8mb4_0900_ai_ci")),
                    db("READ ONLY", Some("OFF")),
                    db("DATA QUOTA", Some("1GB")),
                    db("COLLATE", None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER DATABASE `ventas` READ ONLY = 0",
                "ALTER DATABASE `ventas` CHARACTER SET = utf8mb4 COLLATE = utf8mb4_0900_ai_ci",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("«DATA QUOTA»")));
        assert!(s.warnings.iter().any(|w| w.contains("valor por defecto")));
        assert!(s.warnings.iter().any(|w| w.contains("tablas nuevas")));

        let s = script(
            Variant::GreptimeDb,
            &SettingsChanges {
                database: Some("metrics".into()),
                settings: vec![db("ttl", None)],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(s.statements, vec!["ALTER DATABASE metrics UNSET 'ttl'"]);

        let s = script(
            Variant::MySql,
            &SettingsChanges {
                database: None,
                settings: vec![db("COLLATE", Some("utf8mb4_bin"))],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("no se indicó cuál"));
    }
}
