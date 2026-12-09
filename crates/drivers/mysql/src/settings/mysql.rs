//! MySQL (Percona, Aurora, Cloud SQL, RDS, Azure) and MariaDB.
//!
//! - **MySQL 8.0+:** `performance_schema.global_variables` with
//!   `variables_info` (where each value comes from: `COMPILED`, a file and
//!   its path, `PERSISTED`, `DYNAMIC`…), `variables_metadata` (9.x: type
//!   and description) and `persisted_variables` (a `SET PERSIST_ONLY` that
//!   waits for a restart). MySQL doesn't say which variables change at
//!   runtime: [`PERSIST_ONLY`] and [`FILE_ONLY`] were measured on 8.4 and
//!   9.7 (`SET SESSION x = DEFAULT` answers "is a read only variable"
//!   before anything else, and `SET PERSIST_ONLY` "non persistent" for the
//!   second list). Before 8.0: `SHOW GLOBAL VARIABLES`.
//! - **MariaDB 10.1+:** `information_schema.SYSTEM_VARIABLES`, which says
//!   it all: type, default, description, origin and its file, and
//!   `READ_ONLY` (only the configuration file and a restart change it).
//! - The plugins (`information_schema.PLUGINS`) and MySQL's components
//!   (`mysql.component`).
//! - **Script:** MySQL `SET PERSIST` (at once and kept) or `SET
//!   PERSIST_ONLY` (on the next restart), `RESET PERSIST` and `SET GLOBAL …
//!   = DEFAULT` back to the default; MariaDB `SET GLOBAL`, with a warning to
//!   copy the values into its configuration file. `INSTALL` / `UNINSTALL
//!   COMPONENT`, `UNINSTALL PLUGIN`. Aurora and Cloud SQL take neither `SET
//!   PERSIST` nor `SET GLOBAL`: their settings become a list for the
//!   parameter group or the instance's flags.

use super::{kind_of, listed, names, plain_name, read_optional, read_or_note, value_sql, yes};
use crate::session::{at, lit, MySqlSession};
use crate::Variant;
use dbine_driver::settings::{
    Extension, ExtensionChange, ServerSettings, Setting, SettingChange, EXTENSION_INSTALL,
    EXTENSION_REMOVE, EXTENSION_UPDATE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Result, SyncScript};
use mysql_async::Row;
use std::collections::HashMap;

/// MySQL variables that don't change at runtime but take `SET
/// PERSIST_ONLY`: they change on the next restart.
const PERSIST_ONLY: &str = "\
    back_log binlog_gtid_simple_recovery binlog_rotate_encryption_master_key_at_startup \
    binlog_row_event_max_size caching_sha2_password_digest_rounds \
    disabled_storage_engines disconnect_on_expired_password ft_max_word_len \
    ft_min_word_len ft_query_expansion_limit innodb_adaptive_hash_index_parts \
    innodb_api_disable_rowlock innodb_api_enable_binlog innodb_api_enable_mdl \
    innodb_autoinc_lock_mode innodb_buffer_pool_chunk_size innodb_buffer_pool_instances \
    innodb_doublewrite_batch_size innodb_doublewrite_dir innodb_doublewrite_files \
    innodb_doublewrite_pages innodb_flush_method innodb_force_recovery \
    innodb_ft_cache_size innodb_ft_max_token_size innodb_ft_min_token_size \
    innodb_ft_sort_pll_degree innodb_ft_total_cache_size innodb_log_file_size \
    innodb_log_files_in_group innodb_native_foreign_keys innodb_open_files \
    innodb_page_cleaners innodb_purge_threads innodb_read_io_threads \
    innodb_rollback_on_timeout innodb_sort_buffer_size innodb_sync_array_size \
    innodb_use_native_aio innodb_validate_tablespace_paths innodb_write_io_threads \
    large_pages log_replica_updates log_slave_updates lower_case_table_names \
    max_digest_length myisam_mmap_size myisam_recover_options mysqlx_bind_address \
    mysqlx_port mysqlx_port_open_timeout mysqlx_socket mysqlx_ssl_ca mysqlx_ssl_capath \
    mysqlx_ssl_cert mysqlx_ssl_cipher mysqlx_ssl_crl mysqlx_ssl_crlpath mysqlx_ssl_key \
    ngram_token_size open_files_limit performance_schema \
    performance_schema_accounts_size performance_schema_digests_size \
    performance_schema_error_size performance_schema_events_stages_history_long_size \
    performance_schema_events_stages_history_size \
    performance_schema_events_statements_history_long_size \
    performance_schema_events_statements_history_size \
    performance_schema_events_transactions_history_long_size \
    performance_schema_events_transactions_history_size \
    performance_schema_events_waits_history_long_size \
    performance_schema_events_waits_history_size performance_schema_hosts_size \
    performance_schema_max_cond_classes performance_schema_max_cond_instances \
    performance_schema_max_digest_length performance_schema_max_file_classes \
    performance_schema_max_file_handles performance_schema_max_file_instances \
    performance_schema_max_index_stat performance_schema_max_logger_classes \
    performance_schema_max_memory_classes performance_schema_max_metadata_locks \
    performance_schema_max_meter_classes performance_schema_max_metric_classes \
    performance_schema_max_mutex_classes performance_schema_max_mutex_instances \
    performance_schema_max_prepared_statements_instances \
    performance_schema_max_program_instances performance_schema_max_rwlock_classes \
    performance_schema_max_rwlock_instances performance_schema_max_socket_classes \
    performance_schema_max_socket_instances performance_schema_max_sql_text_length \
    performance_schema_max_stage_classes performance_schema_max_statement_classes \
    performance_schema_max_statement_stack performance_schema_max_table_handles \
    performance_schema_max_table_instances performance_schema_max_table_lock_stat \
    performance_schema_max_thread_classes performance_schema_max_thread_instances \
    performance_schema_session_connect_attrs_size performance_schema_setup_actors_size \
    performance_schema_setup_objects_size performance_schema_users_size \
    relay_log_recovery relay_log_space_limit replica_skip_errors report_host \
    report_password report_port report_user skip_name_resolve skip_replica_start \
    skip_show_database skip_slave_start slave_skip_errors ssl_fips_mode \
    table_open_cache_instances thread_handling thread_stack";

/// MySQL variables `SET PERSIST_ONLY` refuses ("non persistent read
/// only"): only my.cnf or the command line set them, with a restart.
const FILE_ONLY: &str = "\
    admin_address admin_port auto_generate_certs basedir bind_address \
    caching_sha2_password_auto_generate_rsa_keys caching_sha2_password_private_key_path \
    caching_sha2_password_public_key_path character_sets_dir \
    create_admin_listener_thread datadir ft_stopword_file init_file \
    innodb_buffer_pool_load_at_startup innodb_data_file_path innodb_data_home_dir \
    innodb_dedicated_server innodb_directories innodb_force_load_corrupted \
    innodb_log_group_home_dir innodb_page_size innodb_read_only \
    innodb_temp_data_file_path innodb_temp_tablespaces_dir innodb_undo_directory \
    lc_messages_dir log_error persist_only_admin_x509_subject \
    persist_sensitive_variables_in_plaintext persisted_globals_load pid_file plugin_dir \
    port relay_log replica_load_tmpdir secure_file_priv \
    sha256_password_auto_generate_rsa_keys sha256_password_private_key_path \
    sha256_password_public_key_path skip_external_locking skip_networking \
    slave_load_tmpdir socket tls_certificates_enforced_validation tmpdir";

/// Prefixes of plugins and services whose variables weren't measured:
/// whether they change at runtime is not known.
const UNMEASURED: &[&str] = &[
    "group_replication_",
    "audit_log",
    "aurora_",
    "cloudsql_",
    "rpl_semi_sync_",
    "keyring_aws",
    "keyring_encrypted_file",
    "keyring_file",
    "keyring_hashicorp",
    "keyring_oci",
    "keyring_okv",
    "thread_pool_",
    "mysql_firewall_",
    "connection_control",
    "authentication_fido",
    "authentication_kerberos",
    "authentication_ldap",
    "authentication_oci",
    "authentication_webauthn",
    "authentication_windows",
    "validate_password",
    "daemon_memcached_",
    "ndb",
];

/// Build facts, the host's own and state the server keeps: reported, never
/// set (MySQL and MariaDB).
pub(super) fn reported(name: &str) -> bool {
    name.starts_with("have_")
        || name.starts_with("version")
        || matches!(
            name,
            "license"
                | "protocol_version"
                | "character_set_system"
                | "large_files_support"
                | "lower_case_file_system"
                | "locked_in_memory"
                | "hostname"
                | "system_time_zone"
                | "large_page_size"
                | "server_uid"
                | "server_uuid"
                | "build_id"
                | "gtid_executed"
                | "gtid_owned"
                | "gtid_current_pos"
                | "gtid_binlog_pos"
                | "innodb_version"
                | "server_memory"
                | "container_aware"
                | "core_file"
                | "aria_used_for_temp_tables"
                | "log_bin"
                | "log_bin_basename"
                | "log_bin_index"
                | "relay_log_basename"
                | "relay_log_index"
                | "wsrep_patch_version"
        )
}

/// Whether a MySQL variable changes at runtime is known (it was measured).
fn measured(name: &str) -> bool {
    !name.contains('.') && !UNMEASURED.iter().any(|p| name.starts_with(p))
}

pub(super) async fn read(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let rows = s.rows("SELECT VERSION(), @@version_comment").await?;
    let (version, comment) = rows
        .first()
        .map(|r| (at(r, 0).unwrap_or_default(), at(r, 1)))
        .unwrap_or_default();
    let maria = version.to_ascii_lowercase().contains("mariadb");
    out.version = version.split('-').next().unwrap_or_default().to_string();
    out.edition = match s.product {
        Variant::AuroraMySql => {
            let aurora = read_optional(s, "SELECT AURORA_VERSION()")
                .await?
                .and_then(|r| r.first().and_then(|r| at(r, 0)));
            Some(match aurora {
                Some(a) => format!("Aurora MySQL {a}"),
                None => "Aurora MySQL".into(),
            })
        }
        Variant::CloudSqlMySql => Some("Cloud SQL for MySQL".into()),
        _ => comment.map(|c| {
            if maria && !c.to_ascii_lowercase().contains("mariadb") {
                format!("MariaDB ({c})")
            } else {
                c
            }
        }),
    };
    if maria {
        mariadb_variables(s, out).await?;
    } else {
        mysql_variables(s, out).await?;
    }
    plugins(s, out).await?;
    let major: u32 = out
        .version
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    if !maria && major >= 8 {
        let sql = "SELECT component_urn FROM mysql.component ORDER BY component_urn";
        if let Some(rows) = read_or_note(s, sql, out, "los componentes (mysql.component)").await? {
            for r in rows {
                if let Some(name) = at(&r, 0) {
                    out.extensions.push(Extension {
                        scope: SCOPE_SERVER.into(),
                        name,
                        version: None,
                        kind: "component".into(),
                        status: None,
                    });
                }
            }
        }
    }
    Ok(())
}

/// `SHOW GLOBAL VARIABLES`: names and values only, for servers without
/// the richer catalogs.
async fn show_global(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    if let Some(rows) = read_or_note(
        s,
        "SHOW GLOBAL VARIABLES",
        out,
        "las variables del servidor",
    )
    .await?
    {
        for r in rows {
            if let Some(name) = at(&r, 0) {
                out.settings.push(Setting::server(name, at(&r, 1)));
            }
        }
    }
    Ok(())
}

/// A map of the first column to the second (and third), from a catalog
/// the server may lack.
async fn lookup(s: &mut MySqlSession, sql: &str) -> Result<HashMap<String, Row>> {
    Ok(read_optional(s, sql)
        .await?
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| at(&r, 0).map(|n| (n.to_ascii_lowercase(), r)))
        .collect())
}

async fn mysql_variables(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let sql = "SELECT g.VARIABLE_NAME, g.VARIABLE_VALUE, i.VARIABLE_SOURCE, i.VARIABLE_PATH \
               FROM performance_schema.global_variables g \
               LEFT JOIN performance_schema.variables_info i ON i.VARIABLE_NAME = g.VARIABLE_NAME \
               ORDER BY g.VARIABLE_NAME";
    let rows = match read_optional(s, sql).await? {
        Some(rows) if !rows.is_empty() => rows,
        _ => return show_global(s, out).await,
    };
    let meta = lookup(
        s,
        "SELECT VARIABLE_NAME, DATA_TYPE, DOCUMENTATION FROM performance_schema.variables_metadata",
    )
    .await?;
    let persisted = lookup(
        s,
        "SELECT VARIABLE_NAME, VARIABLE_VALUE FROM performance_schema.persisted_variables",
    )
    .await?;
    for r in rows {
        let Some(name) = at(&r, 0) else { continue };
        let value = at(&r, 1);
        let source = at(&r, 2);
        let path = at(&r, 3).filter(|p| !p.is_empty());
        let reported = reported(&name);
        let file_only = listed(FILE_ONLY, &name);
        let at_restart = file_only || listed(PERSIST_ONLY, &name);
        let meta = meta.get(&name);
        let waiting = persisted
            .get(&name)
            .and_then(|p| at(p, 1))
            .is_some_and(|p| Some(&p) != value.as_ref());
        out.settings.push(Setting {
            scope: SCOPE_SERVER.into(),
            category: None,
            kind: meta.and_then(|m| at(m, 1)).and_then(|t| kind_of(&t)),
            description: meta.and_then(|m| at(m, 2)).filter(|d| *d != name),
            // A compiled-in value is the default.
            default: (source.as_deref() == Some("COMPILED"))
                .then(|| value.clone())
                .flatten(),
            source: source.map(|s| match &path {
                Some(p) => format!("{s} ({p})"),
                None => s,
            }),
            restart: if reported {
                None
            } else if at_restart {
                Some(true)
            } else if measured(&name) {
                Some(false)
            } else {
                None
            },
            pending_restart: at_restart && waiting,
            read_only: reported,
            host_specific: false,
            value,
            hash: None,
            unit: None,
            name,
        });
    }
    Ok(())
}

async fn mariadb_variables(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let sql = "SELECT VARIABLE_NAME, GLOBAL_VALUE, GLOBAL_VALUE_ORIGIN, GLOBAL_VALUE_PATH, \
               DEFAULT_VALUE, VARIABLE_TYPE, VARIABLE_COMMENT, READ_ONLY \
               FROM information_schema.SYSTEM_VARIABLES \
               WHERE VARIABLE_SCOPE <> 'SESSION ONLY' ORDER BY VARIABLE_NAME";
    let Some(rows) = read_optional(s, sql).await? else {
        return show_global(s, out).await;
    };
    for r in rows {
        let Some(name) = at(&r, 0).map(|n| n.to_ascii_lowercase()) else {
            continue;
        };
        let path = at(&r, 3).filter(|p| !p.is_empty());
        let reported = reported(&name);
        let fixed = yes(at(&r, 7).as_deref());
        out.settings.push(Setting {
            scope: SCOPE_SERVER.into(),
            category: None,
            value: at(&r, 1),
            hash: None,
            unit: None,
            kind: at(&r, 5).and_then(|t| kind_of(&t)),
            default: at(&r, 4),
            source: at(&r, 2).map(|s| match &path {
                Some(p) => format!("{s} ({p})"),
                None => s,
            }),
            description: at(&r, 6).filter(|d| !d.is_empty()),
            restart: if reported { None } else { Some(fixed) },
            pending_restart: false,
            read_only: reported,
            host_specific: false,
            name,
        });
    }
    Ok(())
}

async fn plugins(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    let sql = "SELECT PLUGIN_NAME, PLUGIN_VERSION, PLUGIN_STATUS \
               FROM information_schema.PLUGINS ORDER BY PLUGIN_NAME";
    if let Some(rows) = read_or_note(s, sql, out, "los plugins").await? {
        for r in rows {
            if let Some(name) = at(&r, 0) {
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: at(&r, 1),
                    kind: "plugin".into(),
                    status: at(&r, 2),
                });
            }
        }
    }
    Ok(())
}

/// Where a managed service takes its configuration instead of `SET`.
fn managed(product: Variant) -> Option<(&'static str, &'static str)> {
    match product {
        Variant::AuroraMySql => Some((
            "Aurora",
            "los grupos de parámetros del clúster y de la instancia",
        )),
        Variant::CloudSqlMySql => Some(("Cloud SQL", "las marcas (flags) de la instancia")),
        _ => None,
    }
}

pub(super) fn script(
    product: Variant,
    settings: &[&SettingChange],
    extensions: &[ExtensionChange],
    out: &mut SyncScript,
) {
    let maria = product.base() == Variant::MariaDb;
    let service = managed(product);
    let mut restart = Vec::new();
    let mut file_only = Vec::new();
    let mut for_service = Vec::new();
    let mut set_global = false;
    let mut reset = false;
    for c in settings {
        let name = c.name.as_str();
        if !plain_name(name) {
            out.warnings.push(format!(
                "«{name}» no es un nombre de variable: quedó afuera."
            ));
            continue;
        }
        if reported(name) {
            out.warnings.push(format!(
                "«{name}» lo informa el servidor y no se cambia: quedó afuera."
            ));
            continue;
        }
        if service.is_some() {
            for_service.push(format!(
                "{name} = {}",
                c.value.as_deref().unwrap_or("(por defecto)")
            ));
            continue;
        }
        if maria {
            if c.restart == Some(true) {
                file_only.push(c.name.clone());
                continue;
            }
            out.statements.push(format!(
                "SET GLOBAL {name} = {}",
                c.value.as_deref().map_or("DEFAULT".into(), value_sql)
            ));
            set_global = true;
            continue;
        }
        if listed(FILE_ONLY, name) {
            file_only.push(c.name.clone());
            continue;
        }
        let at_restart = c.restart == Some(true) || listed(PERSIST_ONLY, name);
        match &c.value {
            Some(value) => out.statements.push(format!(
                "SET {} {name} = {}",
                if at_restart {
                    "PERSIST_ONLY"
                } else {
                    "PERSIST"
                },
                value_sql(value)
            )),
            None => {
                out.statements
                    .push(format!("RESET PERSIST IF EXISTS {name}"));
                if !at_restart {
                    out.statements.push(format!("SET GLOBAL {name} = DEFAULT"));
                }
                reset = true;
            }
        }
        if at_restart {
            restart.push(c.name.clone());
        }
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Necesitan reiniciar el servidor para tomar efecto: {}.",
            names(&restart)
        ));
    }
    if !file_only.is_empty() {
        out.warnings.push(if maria {
            format!(
                "Solo se cambian en el archivo de configuración (my.cnf o server.cnf, sección \
                 [mariadb]) y con un reinicio: {}. Quedaron afuera.",
                names(&file_only)
            )
        } else {
            format!(
                "Solo se cambian en my.cnf (sección [mysqld]) y con un reinicio, no con SET \
                 PERSIST: {}. Quedaron afuera.",
                names(&file_only)
            )
        });
    }
    if set_global {
        out.warnings.push(
            "SET GLOBAL dura hasta el próximo reinicio: copiá esos valores al archivo de \
             configuración (my.cnf o server.cnf, sección [mariadb]) para conservarlos."
                .into(),
        );
    }
    if !maria && service.is_none() && out.statements.iter().any(|s| s.contains("PERSIST")) {
        out.warnings.push(
            "SET PERSIST y SET PERSIST_ONLY guardan los valores en mysqld-auto.cnf (en la \
             carpeta de datos), que gana sobre my.cnf. MySQL 5.7 no los tiene: ahí usá SET \
             GLOBAL y copiá los valores a my.cnf. En servicios administrados (RDS, Azure…) la \
             configuración se cambia desde su consola o sus grupos de parámetros."
                .into(),
        );
    }
    if reset {
        out.warnings.push(
            "RESET PERSIST quita el valor guardado; si my.cnf fija la variable, al reiniciar \
             vuelve a ese valor."
                .into(),
        );
    }
    if let Some((service, place)) = service {
        if !for_service.is_empty() {
            out.warnings.push(format!(
                "{service} no permite cambiar variables del servidor con SET: cambialas desde \
                 {place}: {}.",
                names(&for_service)
            ));
        }
    }
    for e in extensions {
        extension(e, out);
    }
}

fn extension(e: &ExtensionChange, out: &mut SyncScript) {
    let name = e.name.as_str();
    match (e.kind.as_str(), e.action.as_str()) {
        ("component", EXTENSION_INSTALL) => {
            out.statements
                .push(format!("INSTALL COMPONENT {}", lit(name)));
        }
        ("component", EXTENSION_REMOVE) => {
            out.statements
                .push(format!("UNINSTALL COMPONENT {}", lit(name)));
        }
        ("plugin", EXTENSION_REMOVE) => {
            out.statements.push(format!(
                "UNINSTALL PLUGIN {}",
                quote_ident(Quote::Backtick, name)
            ));
            out.warnings.push(format!(
                "UNINSTALL PLUGIN {name} solo quita un plugin cargado (INSTALL PLUGIN o \
                 plugin-load): los integrados al servidor no se desinstalan."
            ));
        }
        ("plugin", EXTENSION_INSTALL) => out.warnings.push(format!(
            "Plugin «{name}»: se instala con INSTALL PLUGIN {name} SONAME '<biblioteca>', y el \
             servidor de origen no informa su biblioteca: quedó afuera."
        )),
        (_, EXTENSION_UPDATE) => out.warnings.push(format!(
            "«{name}»: su versión viene con el servidor o con su biblioteca; actualizá esa: \
             quedó afuera."
        )),
        (kind, action) => out.warnings.push(format!(
            "«{name}» ({kind}): acción «{action}» desconocida: quedó afuera."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::change;
    use super::*;

    fn run(product: Variant, settings: Vec<SettingChange>) -> SyncScript {
        let mut out = SyncScript::default();
        let refs: Vec<&SettingChange> = settings.iter().collect();
        script(product, &refs, &[], &mut out);
        out
    }

    #[test]
    fn mysql_persists() {
        let s = run(
            Variant::MySql,
            vec![
                change("max_connections", Some("500"), Some(false)),
                change("sql_mode", Some("STRICT_TRANS_TABLES"), Some(false)),
                change("innodb_log_file_size", Some("268435456"), None),
                change("long_query_time", None, Some(false)),
                change("innodb_buffer_pool_instances", None, Some(true)),
                change("datadir", Some("/data"), Some(true)),
                change("version", Some("8.4.0"), None),
                change("x; DROP", Some("1"), None),
            ],
        );
        assert_eq!(
            s.statements,
            vec![
                "SET PERSIST max_connections = 500",
                "SET PERSIST sql_mode = 'STRICT_TRANS_TABLES'",
                "SET PERSIST_ONLY innodb_log_file_size = 268435456",
                "RESET PERSIST IF EXISTS long_query_time",
                "SET GLOBAL long_query_time = DEFAULT",
                "RESET PERSIST IF EXISTS innodb_buffer_pool_instances",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("reiniciar el servidor para tomar efecto: innodb_log_file_size, innodb_buffer_pool_instances."));
        assert!(w.contains("my.cnf (sección [mysqld])") && w.contains("datadir"));
        assert!(w.contains("«version» lo informa el servidor"));
        assert!(w.contains("«x; DROP» no es un nombre"));
        assert!(w.contains("mysqld-auto.cnf"));
        assert!(w.contains("RESET PERSIST quita"));
    }

    #[test]
    fn mariadb_sets_global() {
        let s = run(
            Variant::MariaDb,
            vec![
                change("max_connections", Some("500"), Some(false)),
                change("innodb_buffer_pool_size", None, Some(false)),
                change("innodb_log_buffer_size", Some("16777216"), Some(true)),
            ],
        );
        assert_eq!(
            s.statements,
            vec![
                "SET GLOBAL max_connections = 500",
                "SET GLOBAL innodb_buffer_pool_size = DEFAULT",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("sección [mariadb]) y con un reinicio: innodb_log_buffer_size."));
        assert!(w.contains("SET GLOBAL dura hasta el próximo reinicio"));
    }

    #[test]
    fn managed_services_list_the_values() {
        let s = run(
            Variant::AuroraMySql,
            vec![
                change("max_connections", Some("500"), Some(false)),
                change("long_query_time", None, Some(false)),
            ],
        );
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].starts_with("Aurora no permite"));
        assert!(s.warnings[0].contains("max_connections = 500, long_query_time = (por defecto)"));
        let s = run(
            Variant::CloudSqlMySql,
            vec![change("max_connections", Some("500"), Some(false))],
        );
        assert!(s.warnings[0].contains("marcas (flags)"));
    }

    #[test]
    fn plugins_and_components() {
        let ext = |name: &str, kind: &str, action: &str| ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: kind.into(),
            version: None,
            action: action.into(),
        };
        let mut out = SyncScript::default();
        script(
            Variant::MySql,
            &[],
            &[
                ext(
                    "file://component_validate_password",
                    "component",
                    EXTENSION_INSTALL,
                ),
                ext(
                    "file://component_log_sink_json",
                    "component",
                    EXTENSION_REMOVE,
                ),
                ext("clone", "plugin", EXTENSION_REMOVE),
                ext("rpl_semi_sync_source", "plugin", EXTENSION_INSTALL),
                ext("InnoDB", "plugin", EXTENSION_UPDATE),
            ],
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "INSTALL COMPONENT 'file://component_validate_password'",
                "UNINSTALL COMPONENT 'file://component_log_sink_json'",
                "UNINSTALL PLUGIN `clone`",
            ]
        );
        let w = out.warnings.join("\n");
        assert!(w.contains("Plugin «rpl_semi_sync_source»"));
        assert!(w.contains("«InnoDB»: su versión"));
    }

    #[test]
    fn variable_lists() {
        assert!(reported("version_comment") && reported("have_ssl"));
        assert!(!reported("max_connections"));
        assert!(listed(PERSIST_ONLY, "innodb_buffer_pool_instances"));
        assert!(listed(FILE_ONLY, "datadir"));
        assert!(!listed(PERSIST_ONLY, "innodb_buffer_pool_size"));
        assert!(measured("innodb_buffer_pool_size"));
        assert!(!measured("validate_password.length"));
        assert!(!measured("group_replication_group_name"));
    }
}
