//! "Comparar configuración" (docs/config-compare.md) on the variants that
//! keep PostgreSQL's `pg_settings`:
//!
//! - **Server:** every row of `pg_settings` with its unit, type, default
//!   (`boot_val`), source, context (`postmaster` needs a restart, `internal`
//!   can't change) and `pending_restart` (9.5+).
//! - **Database:** what `ALTER DATABASE … SET` gave the session's database
//!   (`pg_db_role_setting` with no role), its encoding and collation, and
//!   the extensions installed in it (`pg_extension`).
//! - **Script:** `ALTER SYSTEM SET` / `RESET` and `pg_reload_conf()`,
//!   `ALTER DATABASE … SET` / `RESET`, `CREATE EXTENSION`, `ALTER EXTENSION …
//!   UPDATE TO`, `DROP EXTENSION`.
//!
//! Values that can hold a password (`primary_conninfo`, the archive and
//! restore commands, any `*password*` or `*passphrase*` setting) are sealed.
//! Settings the client set for this connection (source `client` or
//! `session`: `application_name`, `client_encoding`, `DateStyle`…) and the
//! host's own paths, ports and addresses are marked host-specific.
//!
//! Yellowbrick reads the same catalogs (without `pending_restart`) and takes
//! `ALTER SYSTEM`, but its `ALTER DATABASE` only sets the connection limit.
//! The variants with catalogs of their own have their module: CockroachDB
//! ([`cockroach`]), RisingWave ([`risingwave`]), Materialize
//! ([`materialize`]), CrateDB ([`cratedb`]) and Redshift, H2 and Denodo
//! ([`others`]).

mod cockroach;
mod cratedb;
mod materialize;
mod others;
mod risingwave;

use crate::catalog::{cell, lit};
use crate::jobs::ident;
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use tokio_postgres::SimpleQueryRow;

/// Variants that read their configuration ([`read`]): every one, each from
/// its own catalog. Denodo only reports its version (see [`others`]).
pub(crate) fn reads(v: Variant) -> bool {
    let _ = v;
    true
}

/// Variants that write the script that gives a server other settings
/// ([`script`]). Not Redshift (its parameter group is AWS's API), H2 (its
/// database settings are fixed in the URL it opens with; the rest are the
/// session's) nor Denodo (its properties can't be read to compare).
pub(crate) fn scripts(v: Variant) -> bool {
    !matches!(v, Variant::Redshift | Variant::H2 | Variant::Denodo)
}

/// Variants whose `pg_settings`, `pg_db_role_setting` and `pg_extension` are
/// PostgreSQL's, and that take `ALTER SYSTEM`.
pub(crate) fn supported(v: Variant) -> bool {
    matches!(
        v,
        Variant::Postgres
            | Variant::Timescale
            | Variant::AlloyDb
            | Variant::CloudSql
            | Variant::Aurora
            | Variant::Edb
            | Variant::Fujitsu
            | Variant::Yugabyte
            | Variant::Greenplum
            | Variant::Cloudberry
            | Variant::Greengage
            | Variant::Kingbase
            | Variant::OpenGauss
    )
}

/// The distribution's name, shown as the edition.
fn edition(v: Variant) -> Option<&'static str> {
    Some(match v {
        Variant::Postgres => return None,
        Variant::Timescale => "TimescaleDB",
        Variant::AlloyDb => "AlloyDB",
        Variant::CloudSql => "Cloud SQL for PostgreSQL",
        Variant::Aurora => "Aurora PostgreSQL",
        Variant::Edb => "EDB Postgres Advanced Server",
        Variant::Fujitsu => "Fujitsu Enterprise Postgres",
        Variant::Yugabyte => "YugabyteDB",
        Variant::Greenplum => "Greenplum",
        Variant::Cloudberry => "Cloudberry",
        Variant::Greengage => "Greengage",
        Variant::Kingbase => "KingbaseES",
        Variant::OpenGauss => "openGauss",
        Variant::Yellowbrick => "Yellowbrick",
        _ => return None,
    })
}

/// Read through PostgreSQL's catalogs: the [`supported`] variants and
/// Yellowbrick.
fn pg_catalogs(v: Variant) -> bool {
    supported(v) || v == Variant::Yellowbrick
}

/// The version number after `marker` in a `version()` text (`CockroachDB
/// CCL v26.3.2 (…)`, `…-RisingWave-3.1.0 (…)`, `Redshift 1.0.12345`): the
/// first run of digits and dots after it.
pub(super) fn version_after(text: &str, marker: &str) -> Option<String> {
    let rest = &text[text.find(marker)? + marker.len()..];
    let start = rest.find(|c: char| c.is_ascii_digit())?;
    let v: String = rest[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v = v.trim_end_matches('.');
    (!v.is_empty()).then(|| v.to_string())
}

/// The kind of a value whose engine doesn't say: booleans and numbers by
/// their text, anything else unknown.
pub(super) fn guess_kind(value: &str) -> Option<String> {
    let v = value.trim();
    if matches!(
        v.to_ascii_lowercase().as_str(),
        "on" | "off" | "true" | "false"
    ) {
        return Some("bool".into());
    }
    if v.parse::<i64>().is_ok() {
        return Some("integer".into());
    }
    if !v.is_empty() && v.parse::<f64>().is_ok_and(f64::is_finite) {
        return Some("real".into());
    }
    None
}

/// A cell by position (`SHOW` statements name their columns differently in
/// every engine), `None` when null or missing.
pub(super) fn at(r: &SimpleQueryRow, i: usize) -> Option<String> {
    r.try_get(i).ok().flatten().map(str::to_string)
}

/// Session settings the client sets when it connects (or the read-only
/// mode does): this connection's, not the server's.
pub(super) fn set_by_client(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "application_name"
            | "client_encoding"
            | "default_transaction_read_only"
            | "transaction_read_only"
    )
}

/// The first row's cell `col` of `sql`, or `None` when it fails (a
/// version the engine may not report).
pub(super) async fn first(s: &PgSession, sql: &str, col: &str) -> Result<Option<String>> {
    match s.text(sql).await {
        Ok(rows) => Ok(rows.first().and_then(|r| cell(r, col))),
        Err(Error::Query(e)) => {
            tracing::debug!("{:?}: {sql}: {e}", s.variant);
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Settings whose value is a comma-separated list (`GUC_LIST_INPUT`).
const LISTS: &[&str] = &[
    "shared_preload_libraries",
    "session_preload_libraries",
    "local_preload_libraries",
    "search_path",
    "temp_tablespaces",
    "log_destination",
    "unix_socket_directories",
];

/// Paths, ports, addresses and names of this host: they differ on every
/// server by nature.
const HOST_SPECIFIC: &[&str] = &[
    "data_directory",
    "config_file",
    "hba_file",
    "ident_file",
    "external_pid_file",
    "listen_addresses",
    "port",
    "unix_socket_directories",
    "unix_socket_group",
    "unix_socket_permissions",
    "cluster_name",
    "ssl_cert_file",
    "ssl_key_file",
    "ssl_ca_file",
    "ssl_crl_file",
    "ssl_crl_dir",
    "krb_server_keyfile",
    "stats_temp_directory",
    "log_directory",
    "data_directory_mode",
];

/// Settings that may hold a password or a key.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "primary_conninfo"
            | "archive_command"
            | "restore_command"
            | "archive_cleanup_command"
            | "recovery_end_command"
            | "ssl_passphrase_command"
    ) || n.contains("password")
        || n.contains("passphrase")
        || n.contains("secret")
        || n.contains("conninfo")
}

/// pg_settings' `vartype` as the contract's kind.
fn kind(name: &str, vartype: &str) -> Option<String> {
    if LISTS.contains(&name) {
        return Some("list".into());
    }
    match vartype {
        "bool" | "integer" | "real" | "enum" | "string" => Some(vartype.into()),
        _ => None,
    }
}

pub(crate) async fn read(s: &PgSession, database: Option<&str>) -> Result<ServerSettings> {
    match s.variant {
        Variant::Cockroach => return cockroach::read(s, database).await,
        Variant::RisingWave => return risingwave::read(s, database).await,
        Variant::Materialize => return materialize::read(s).await,
        Variant::CrateDb => return cratedb::read(s).await,
        Variant::Redshift => return others::redshift(s).await,
        Variant::H2 => return others::h2(s).await,
        Variant::Denodo => return others::denodo(s).await,
        _ => {}
    }
    if !pg_catalogs(s.variant) {
        return Err(Error::Unsupported(
            "este motor no informa su configuración".into(),
        ));
    }
    let mut out = ServerSettings {
        edition: edition(s.variant).map(str::to_string),
        ..Default::default()
    };
    out.version = s
        .catalog_text("SELECT pg_catalog.current_setting('server_version') AS v")
        .await?
        .first()
        .and_then(|r| cell(r, "v"))
        .unwrap_or_default();
    if s.variant == Variant::Yellowbrick {
        // `server_version` is the PostgreSQL it speaks; `version()` names
        // Yellowbrick's own release.
        if let Some(v) = first(s, "SELECT version() AS v", "v")
            .await?
            .and_then(|v| version_after(&v, "Yellowbrick"))
        {
            out.version = v;
        }
    }
    // Yellowbrick forked PostgreSQL around 9.5, when the column came: read
    // without it rather than fail on a release that lacks it.
    let pending = if s.version >= 90500 && s.variant != Variant::Yellowbrick {
        "pending_restart"
    } else {
        "false"
    };
    let sql = format!(
        "SELECT name, setting, unit, category, short_desc, source, boot_val, context, vartype, \
         {pending}::pg_catalog.text AS pending FROM pg_catalog.pg_settings ORDER BY name"
    );
    for r in s.catalog_text(&sql).await? {
        let Some(name) = cell(&r, "name") else {
            continue;
        };
        let context = cell(&r, "context").unwrap_or_default();
        let source = cell(&r, "source");
        let vartype = cell(&r, "vartype").unwrap_or_default();
        let by_client = matches!(source.as_deref(), Some("client" | "session"));
        let mut setting = Setting {
            scope: SCOPE_SERVER.into(),
            category: cell(&r, "category"),
            unit: cell(&r, "unit"),
            kind: kind(&name, &vartype),
            value: cell(&r, "setting"),
            default: cell(&r, "boot_val"),
            source,
            description: cell(&r, "short_desc"),
            restart: match context.as_str() {
                "postmaster" => Some(true),
                "internal" => None,
                _ => Some(false),
            },
            pending_restart: cell(&r, "pending").as_deref() == Some("true"),
            read_only: context == "internal",
            host_specific: by_client || HOST_SPECIFIC.contains(&name.as_str()),
            name,
            hash: None,
        };
        if secret(&setting.name) {
            setting.seal();
        }
        out.settings.push(setting);
    }
    if database.is_some() {
        read_database(s, &mut out).await?;
    }
    Ok(out)
}

/// The session's database: its `ALTER DATABASE … SET`s, encoding,
/// collation and extensions. A catalog the user can't read becomes a note.
async fn read_database(s: &PgSession, out: &mut ServerSettings) -> Result<()> {
    let sql = "SELECT pg_catalog.pg_encoding_to_char(d.encoding) AS encoding, \
               d.datcollate::pg_catalog.text AS collate, d.datctype::pg_catalog.text AS ctype, \
               d.datconnlimit::pg_catalog.text AS connlimit \
               FROM pg_catalog.pg_database d WHERE d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()";
    if let Some(r) = s.catalog_text(sql).await?.first() {
        for (name, col, read_only) in [
            ("encoding", "encoding", true),
            ("lc_collate", "collate", true),
            ("lc_ctype", "ctype", true),
            ("connection_limit", "connlimit", false),
        ] {
            out.settings.push(Setting {
                read_only,
                kind: Some(
                    if name == "connection_limit" {
                        "integer"
                    } else {
                        "string"
                    }
                    .into(),
                ),
                category: Some("Database".into()),
                ..Setting::database(name, cell(r, col))
            });
        }
    }
    let sql = "SELECT pg_catalog.unnest(s.setconfig) AS cfg FROM pg_catalog.pg_db_role_setting s \
               JOIN pg_catalog.pg_database d ON d.oid OPERATOR(pg_catalog.=) s.setdatabase \
               WHERE s.setrole OPERATOR(pg_catalog.=) 0 \
               AND d.datname OPERATOR(pg_catalog.=) pg_catalog.current_database()";
    match s.catalog_text(sql).await {
        Ok(rows) => {
            for r in rows {
                let Some(cfg) = cell(&r, "cfg") else { continue };
                let Some((name, value)) = cfg.split_once('=') else {
                    continue;
                };
                // Its unit and kind are the server setting's.
                let like = out.settings.iter().find(|x| x.name == name).cloned();
                let mut setting = Setting {
                    unit: None,
                    kind: like.as_ref().and_then(|l| l.kind.clone()),
                    category: like.as_ref().and_then(|l| l.category.clone()),
                    description: like.as_ref().and_then(|l| l.description.clone()),
                    source: Some("ALTER DATABASE".into()),
                    restart: Some(false),
                    ..Setting::database(name, Some(value.to_string()))
                };
                if secret(name) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudieron leer los ALTER DATABASE … SET de la base: {e}"
        )),
        Err(e) => return Err(e),
    }
    let sql = "SELECT e.extname::pg_catalog.text AS name, e.extversion AS version \
               FROM pg_catalog.pg_extension e ORDER BY 1";
    match s.catalog_text(sql).await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = cell(&r, "name") else {
                    continue;
                };
                out.extensions.push(Extension {
                    scope: SCOPE_DATABASE.into(),
                    name,
                    version: cell(&r, "version"),
                    kind: "extension".into(),
                    status: None,
                });
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudieron leer las extensiones de la base: {e}"
        )),
        Err(e) => return Err(e),
    }
    Ok(())
}

/// A literal: plain quotes unless the value has a backslash (then the
/// variant's own escaping, which never depends on
/// `standard_conforming_strings`).
fn literal(v: Variant, value: &str) -> String {
    if value.contains('\\') {
        lit(v, value)
    } else {
        dbine_driver::settings::quote(value)
    }
}

/// A value for `SET … =`: a list's elements one by one (plain identifiers
/// and well-formed double-quoted names as they are, the rest as literals),
/// any other value as one literal. The value comes from another server or
/// a snapshot: an element that only looks quoted (`"x"; DROP TABLE t;
/// SELECT "y"`) is a literal, never SQL.
fn value_sql(v: Variant, value: &str, list: bool) -> String {
    if !list {
        return literal(v, value);
    }
    let items: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|i| !i.is_empty())
        .map(|i| {
            let plain = i
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                && i.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$');
            if plain || dbine_driver::settings::quoted_ident(i) {
                i.to_string()
            } else {
                literal(v, i)
            }
        })
        .collect();
    if items.is_empty() {
        "''".into()
    } else {
        items.join(", ")
    }
}

/// The statements that give the server and the database `changes`.
pub(crate) fn script(v: Variant, changes: &SettingsChanges) -> Result<SyncScript> {
    match v {
        Variant::Cockroach => return Ok(cockroach::script(changes)),
        Variant::RisingWave => return Ok(risingwave::script(changes)),
        Variant::Materialize => return Ok(materialize::script(changes)),
        Variant::CrateDb => return Ok(cratedb::script(changes)),
        _ => {}
    }
    if !pg_catalogs(v) {
        return Err(Error::Unsupported(
            "este motor no genera scripts de configuración".into(),
        ));
    }
    let yellowbrick = v == Variant::Yellowbrick;
    let mut out = SyncScript::default();
    let mut reload = false;
    let mut restart = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        let list = LISTS.contains(&name);
        match c.scope.as_str() {
            SCOPE_SERVER => {
                out.statements.push(match &c.value {
                    Some(value) => format!(
                        "ALTER SYSTEM SET {} = {}",
                        ident(name),
                        value_sql(v, value, list)
                    ),
                    None => format!("ALTER SYSTEM RESET {}", ident(name)),
                });
                if c.restart == Some(true) {
                    restart.push(name.to_string());
                } else {
                    reload = true;
                }
            }
            SCOPE_DATABASE => {
                let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                if matches!(name, "encoding" | "lc_collate" | "lc_ctype") {
                    out.warnings.push(format!(
                        "«{name}» de la base no se cambia: se fija al crearla."
                    ));
                    continue;
                }
                if name == "connection_limit" {
                    let n = c.value.as_deref().unwrap_or("-1");
                    if n.parse::<i64>().is_err() {
                        out.warnings
                            .push(format!("«{name}»: «{n}» no es un número: quedó afuera."));
                        continue;
                    }
                    out.statements
                        .push(format!("ALTER DATABASE {} CONNECTION LIMIT {n}", ident(db)));
                    continue;
                }
                if yellowbrick {
                    out.warnings.push(format!(
                        "«{name}»: el ALTER DATABASE de Yellowbrick no tiene SET de parámetros: quedó afuera."
                    ));
                    continue;
                }
                out.statements.push(match &c.value {
                    Some(value) => format!(
                        "ALTER DATABASE {} SET {} = {}",
                        ident(db),
                        ident(name),
                        value_sql(v, value, list)
                    ),
                    None => format!("ALTER DATABASE {} RESET {}", ident(db), ident(name)),
                });
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if reload {
        out.statements
            .push("SELECT pg_catalog.pg_reload_conf()".into());
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Necesitan reiniciar el servidor para tomar efecto: {}.",
            restart.join(", ")
        ));
    }
    if yellowbrick && changes.settings.iter().any(|c| c.scope == SCOPE_SERVER) {
        out.warnings.push(
            "En Yellowbrick, ALTER SYSTEM lo corre un sysadmin fuera de una transacción y vale \
             para las sesiones que se abran después de pg_reload_conf(), no para las de \
             superusuarios."
                .into(),
        );
    } else if changes.settings.iter().any(|c| c.scope == SCOPE_SERVER) {
        out.warnings.push(
            "ALTER SYSTEM escribe postgresql.auto.conf, que gana sobre postgresql.conf; \
             en servicios administrados (RDS, Cloud SQL, Azure…) la configuración se cambia \
             desde su consola o sus grupos de parámetros."
                .into(),
        );
    }
    for e in &changes.extensions {
        let name = ident(&e.name);
        let version = e
            .version
            .as_deref()
            .map(|ver| format!(" VERSION {}", literal(v, ver)))
            .unwrap_or_default();
        match e.action.as_str() {
            EXTENSION_INSTALL => out
                .statements
                .push(format!("CREATE EXTENSION IF NOT EXISTS {name}{version}")),
            EXTENSION_UPDATE => out.statements.push(match &e.version {
                Some(ver) => format!("ALTER EXTENSION {name} UPDATE TO {}", literal(v, ver)),
                None => format!("ALTER EXTENSION {name} UPDATE"),
            }),
            EXTENSION_REMOVE => {
                out.statements.push(format!("DROP EXTENSION {name}"));
                out.warnings.push(format!(
                    "DROP EXTENSION {} borra sus objetos y falla si otros dependen de ellos.",
                    e.name
                ));
            }
            other => out.warnings.push(format!(
                "Extensión «{}»: acción «{other}» desconocida: quedó afuera.",
                e.name
            )),
        }
    }
    if !changes.extensions.is_empty() {
        out.warnings.push(
            "Las extensiones se instalan en la base de la conexión que corra el script; \
             sus archivos tienen que estar en el servidor."
                .into(),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

    fn change(
        scope: &str,
        name: &str,
        value: Option<&str>,
        restart: Option<bool>,
    ) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        }
    }

    #[test]
    fn server_and_database_settings_script() {
        let s = script(
            Variant::Postgres,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(SCOPE_SERVER, "work_mem", Some("65536"), Some(false)),
                    change(SCOPE_SERVER, "shared_buffers", Some("16384"), Some(true)),
                    change(SCOPE_SERVER, "statement_timeout", None, Some(false)),
                    change(
                        SCOPE_SERVER,
                        "shared_preload_libraries",
                        Some("pg_stat_statements,auto_explain,$libdir/x"),
                        Some(true),
                    ),
                    change(
                        SCOPE_DATABASE,
                        "search_path",
                        Some("\"$user\", public"),
                        None,
                    ),
                    change(SCOPE_DATABASE, "work_mem", None, None),
                    change(SCOPE_DATABASE, "lc_collate", Some("C"), None),
                    change(SCOPE_DATABASE, "connection_limit", Some("50"), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET \"work_mem\" = '65536'",
                "ALTER SYSTEM SET \"shared_buffers\" = '16384'",
                "ALTER SYSTEM RESET \"statement_timeout\"",
                "ALTER SYSTEM SET \"shared_preload_libraries\" = pg_stat_statements, auto_explain, '$libdir/x'",
                "ALTER DATABASE \"ventas\" SET \"search_path\" = \"$user\", public",
                "ALTER DATABASE \"ventas\" RESET \"work_mem\"",
                "ALTER DATABASE \"ventas\" CONNECTION LIMIT 50",
                "SELECT pg_catalog.pg_reload_conf()",
            ]
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("shared_buffers, shared_preload_libraries")));
        assert!(s.warnings.iter().any(|w| w.contains("lc_collate")));
    }

    #[test]
    fn a_list_item_that_only_looks_quoted_is_a_literal() {
        let evil = "\"x\"; DROP TABLE t; SELECT \"y\"";
        assert_eq!(
            value_sql(Variant::Postgres, evil, true),
            "'\"x\"; DROP TABLE t; SELECT \"y\"'"
        );
        assert_eq!(
            value_sql(Variant::Postgres, "\"a\"b\", public", true),
            "'\"a\"b\"', public"
        );
        // Well-formed quoted names stay names.
        assert_eq!(
            value_sql(Variant::Postgres, "\"My Schema\", \"a\"\"b\", public", true),
            "\"My Schema\", \"a\"\"b\", public"
        );
        let s = script(
            Variant::Postgres,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(SCOPE_SERVER, "search_path", Some(evil), Some(false)),
                    change(SCOPE_DATABASE, "temp_tablespaces", Some(evil), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements[..2],
            [
                "ALTER SYSTEM SET \"search_path\" = '\"x\"; DROP TABLE t; SELECT \"y\"'",
                "ALTER DATABASE \"ventas\" SET \"temp_tablespaces\" = '\"x\"; DROP TABLE t; SELECT \"y\"'",
            ]
        );
        // CockroachDB's database settings write lists the same way.
        let s = script(
            Variant::Cockroach,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![change(SCOPE_DATABASE, "search_path", Some(evil), None)],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["ALTER DATABASE \"ventas\" SET \"search_path\" = '\"x\"; DROP TABLE t; SELECT \"y\"'"]
        );
    }

    #[test]
    fn extension_script() {
        let ext = |name: &str, version: Option<&str>, action: &str| ExtensionChange {
            scope: SCOPE_DATABASE.into(),
            name: name.into(),
            kind: "extension".into(),
            version: version.map(str::to_string),
            action: action.into(),
        };
        let s = script(
            Variant::Postgres,
            &SettingsChanges {
                database: None,
                settings: vec![],
                extensions: vec![
                    ext("vector", Some("0.8.0"), EXTENSION_INSTALL),
                    ext("postgis", Some("3.5.0"), EXTENSION_UPDATE),
                    ext("hstore", None, EXTENSION_REMOVE),
                ],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "CREATE EXTENSION IF NOT EXISTS \"vector\" VERSION '0.8.0'",
                "ALTER EXTENSION \"postgis\" UPDATE TO '3.5.0'",
                "DROP EXTENSION \"hstore\"",
            ]
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("DROP EXTENSION hstore")));
    }

    #[test]
    fn secrets_and_host_settings() {
        assert!(secret("primary_conninfo"));
        assert!(secret("ssl_passphrase_command"));
        assert!(!secret("work_mem"));
        assert_eq!(kind("search_path", "string").as_deref(), Some("list"));
        assert_eq!(kind("work_mem", "integer").as_deref(), Some("integer"));
    }

    #[test]
    fn other_variants_say_no() {
        for v in [Variant::Redshift, Variant::H2, Variant::Denodo] {
            assert!(script(v, &SettingsChanges::default()).is_err(), "{v:?}");
            assert!(!scripts(v), "{v:?}");
        }
        for v in Variant::ALL {
            assert!(reads(v), "{v:?}");
            if scripts(v) {
                assert!(script(v, &SettingsChanges::default()).is_ok(), "{v:?}");
            }
        }
    }

    #[test]
    fn yellowbrick_sets_the_system_but_not_the_database() {
        let s = script(
            Variant::Yellowbrick,
            &SettingsChanges {
                database: Some("dw".into()),
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "idle_session_timeout",
                        Some("10min"),
                        Some(false),
                    ),
                    change(SCOPE_DATABASE, "work_mem", Some("64MB"), None),
                    change(SCOPE_DATABASE, "connection_limit", Some("20"), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET \"idle_session_timeout\" = '10min'",
                "ALTER DATABASE \"dw\" CONNECTION LIMIT 20",
                "SELECT pg_catalog.pg_reload_conf()",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("«work_mem»")));
        assert!(s.warnings.iter().any(|w| w.contains("sysadmin")));
        assert!(!s
            .warnings
            .iter()
            .any(|w| w.contains("postgresql.auto.conf")));
    }

    #[test]
    fn helpers() {
        assert_eq!(
            version_after(
                "PostgreSQL 8.0.2 on i686-pc-linux-gnu, Redshift 1.0.77467",
                "Redshift"
            )
            .as_deref(),
            Some("1.0.77467")
        );
        assert_eq!(version_after("PostgreSQL 9.5", "Yellowbrick"), None);
        assert_eq!(guess_kind("on").as_deref(), Some("bool"));
        assert_eq!(guess_kind("-1").as_deref(), Some("integer"));
        assert_eq!(guess_kind("0.55").as_deref(), Some("real"));
        assert_eq!(guess_kind("2 min"), None);
        assert_eq!(guess_kind("NaN"), None);
        assert!(set_by_client("application_name"));
        assert!(!set_by_client("work_mem"));
    }
}
