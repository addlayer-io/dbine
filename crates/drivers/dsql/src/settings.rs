//! "Comparar configuración" (docs/config-compare.md) on Aurora DSQL.
//!
//! DSQL is serverless: its one database (`postgres`) has no
//! `ALTER DATABASE … SET`, no extensions, and the instance-level parameters
//! are AWS's. What it reports is PostgreSQL's `pg_settings` (value, unit,
//! type, default, source, description), and `ALTER SYSTEM` sets the subset
//! of them it manages for the whole cluster group, applied on its own (no
//! reload, no restart). `SHOW ALL` is the fallback if `pg_settings` is
//! refused.
//!
//! The version is the PostgreSQL one DSQL speaks (`server_version`): DSQL
//! has no release number of its own. Parameters that only a restart would
//! change (`postmaster`) can't change on DSQL, so they're read-only with
//! the compiled-in (`internal`) ones. Values that can hold a password are
//! sealed; what the client set for this connection is host-specific.

use crate::{err, DsqlSession};
use dbine_driver::settings::{
    quote, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use tokio_postgres::{SimpleQueryMessage, SimpleQueryRow};

/// Settings whose value is a comma-separated list.
const LISTS: &[&str] = &[
    "search_path",
    "temp_tablespaces",
    "shared_preload_libraries",
    "session_preload_libraries",
    "local_preload_libraries",
    "log_destination",
    "unix_socket_directories",
];

/// Paths, ports and addresses of the host serving the connection.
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

fn cell(r: &SimpleQueryRow, name: &str) -> Option<String> {
    r.try_get(name).ok().flatten().map(str::to_string)
}

fn at(r: &SimpleQueryRow, i: usize) -> Option<String> {
    r.try_get(i).ok().flatten().map(str::to_string)
}

async fn text(s: &DsqlSession, sql: &str) -> Result<Vec<SimpleQueryRow>> {
    Ok(s.client
        .simple_query(sql)
        .await
        .map_err(err)?
        .into_iter()
        .filter_map(|m| match m {
            SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        })
        .collect())
}

/// One `pg_settings` row (or `SHOW ALL`'s name and value) as a setting.
fn setting(name: String, r: &SimpleQueryRow) -> Setting {
    let context = cell(r, "context").unwrap_or_default();
    let source = cell(r, "source");
    let by_client = matches!(source.as_deref(), Some("client" | "session"))
        || matches!(name.as_str(), "application_name" | "client_encoding");
    let fixed = matches!(context.as_str(), "internal" | "postmaster");
    let mut s = Setting {
        category: cell(r, "category"),
        unit: cell(r, "unit"),
        kind: kind(&name, &cell(r, "vartype").unwrap_or_default()),
        value: cell(r, "setting"),
        default: cell(r, "boot_val"),
        source,
        description: cell(r, "short_desc"),
        restart: (!fixed && !context.is_empty()).then_some(false),
        pending_restart: cell(r, "pending").as_deref() == Some("true"),
        read_only: fixed,
        host_specific: by_client || HOST_SPECIFIC.contains(&name.as_str()),
        ..Setting::server(name, None)
    };
    if secret(&s.name) {
        s.seal();
    }
    s
}

pub(crate) async fn read(s: &DsqlSession) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: Some("Aurora DSQL".into()),
        ..Default::default()
    };
    out.version = text(s, "SELECT current_setting('server_version') AS v")
        .await?
        .first()
        .and_then(|r| cell(r, "v"))
        .unwrap_or_default();
    let sql = "SELECT name, setting, unit, category, short_desc, source, boot_val, context, \
               vartype, pending_restart::text AS pending FROM pg_catalog.pg_settings ORDER BY name";
    match text(s, sql).await {
        Ok(rows) => {
            for r in rows {
                if let Some(name) = cell(&r, "name") {
                    out.settings.push(setting(name, &r));
                }
            }
        }
        Err(Error::Query(e)) => match text(s, "SHOW ALL").await {
            Ok(rows) => {
                for r in rows {
                    let Some(name) = at(&r, 0) else { continue };
                    let mut x = setting(name, &r);
                    x.value = at(&r, 1);
                    x.description = at(&r, 2);
                    if secret(&x.name) {
                        x.seal();
                    }
                    out.settings.push(x);
                }
                out.notes.push(format!(
                    "No se pudo leer pg_settings ({e}): se muestran los valores de SHOW ALL, sin \
                     unidad, tipo ni valor por defecto."
                ));
            }
            Err(Error::Query(e2)) => out
                .notes
                .push(format!("No se pudo leer la configuración: {e}; {e2}")),
            Err(e2) => return Err(e2),
        },
        Err(e) => return Err(e),
    }
    Ok(out)
}

/// A name for `ALTER SYSTEM`, quoted.
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A literal that reads the same whatever `standard_conforming_strings`
/// says (`E'…'` when it has a backslash).
fn literal(value: &str) -> String {
    if value.contains('\\') {
        format!("E'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
    } else {
        quote(value)
    }
}

/// A list's elements one by one, as PostgreSQL's driver writes them: plain
/// identifiers and well-formed double-quoted names as they are, the rest as
/// literals (an element that only looks quoted is never SQL).
fn list_sql(value: &str) -> String {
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
                literal(i)
            }
        })
        .collect();
    if items.is_empty() {
        "''".into()
    } else {
        items.join(", ")
    }
}

pub(crate) fn script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => out.statements.push(match &c.value {
                Some(v) if LISTS.contains(&name) => {
                    format!("ALTER SYSTEM SET {} = {}", ident(name), list_sql(v))
                }
                Some(v) => format!("ALTER SYSTEM SET {} = {}", ident(name), literal(v)),
                None => format!("ALTER SYSTEM RESET {}", ident(name)),
            }),
            SCOPE_DATABASE => out.warnings.push(format!(
                "«{name}»: Aurora DSQL no configura parámetros por base: quedó afuera."
            )),
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "Aurora DSQL acepta ALTER SYSTEM (fuera de una transacción) solo para los parámetros \
             que administra, y lo aplica solo en todo el grupo de clústeres, sin recargar ni \
             reiniciar; el resto lo rechaza."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Aurora DSQL no tiene extensiones: «{}» quedó afuera.",
            e.name
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

    fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }
    }

    #[test]
    fn alter_system_script() {
        let s = script(&SettingsChanges {
            database: Some("postgres".into()),
            settings: vec![
                change(SCOPE_SERVER, "dsql.enable_batched_nestloop", Some("on")),
                change(SCOPE_SERVER, "statement_timeout", None),
                change(SCOPE_SERVER, "search_path", Some("\"$user\", public")),
                change(SCOPE_SERVER, "x", Some("a'b\\c")),
                change(SCOPE_DATABASE, "work_mem", Some("64MB")),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_DATABASE.into(),
                name: "vector".into(),
                kind: "extension".into(),
                version: None,
                action: "install".into(),
            }],
        });
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET \"dsql.enable_batched_nestloop\" = 'on'",
                "ALTER SYSTEM RESET \"statement_timeout\"",
                "ALTER SYSTEM SET \"search_path\" = \"$user\", public",
                "ALTER SYSTEM SET \"x\" = E'a''b\\\\c'",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("«work_mem»")));
        assert!(s.warnings.iter().any(|w| w.contains("«vector»")));
        assert!(s.warnings.iter().any(|w| w.contains("administra")));
    }

    #[test]
    fn a_list_item_that_only_looks_quoted_is_a_literal() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change(
                    SCOPE_SERVER,
                    "search_path",
                    Some("\"x\"; DROP TABLE t; SELECT \"y\""),
                ),
                change(SCOPE_SERVER, "temp_tablespaces", Some("\"a\"b\", fast")),
                change(
                    SCOPE_SERVER,
                    "search_path",
                    Some("\"My Schema\", \"a\"\"b\", public"),
                ),
            ],
            extensions: vec![],
        });
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET \"search_path\" = '\"x\"; DROP TABLE t; SELECT \"y\"'",
                "ALTER SYSTEM SET \"temp_tablespaces\" = '\"a\"b\"', fast",
                "ALTER SYSTEM SET \"search_path\" = \"My Schema\", \"a\"\"b\", public",
            ]
        );
    }

    #[test]
    fn secrets_and_kinds() {
        assert!(secret("primary_conninfo"));
        assert!(!secret("work_mem"));
        assert_eq!(kind("search_path", "string").as_deref(), Some("list"));
        assert_eq!(kind("work_mem", "integer").as_deref(), Some("integer"));
    }
}
