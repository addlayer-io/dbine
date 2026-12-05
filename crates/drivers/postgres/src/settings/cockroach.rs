//! CockroachDB's configuration:
//!
//! - **Server:** its cluster settings (`SHOW ALL CLUSTER SETTINGS`: type,
//!   description, default and origin on the versions that report them) and
//!   the default zone configuration (`SHOW ZONE CONFIGURATION FROM RANGE
//!   default`: replicas, GC TTL, range sizes, constraints).
//! - **Database:** what `ALTER DATABASE … SET` gave the session's database
//!   (`pg_db_role_setting` with no role), its zone configuration (its own or
//!   the one it inherits, named in `source`), and its multi-region options
//!   (primary and secondary region, regions, survival goal).
//! - **Script:** `SET CLUSTER SETTING` / `RESET CLUSTER SETTING`, `ALTER RANGE
//!   default` and `ALTER DATABASE … CONFIGURE ZONE USING` (`COPY FROM
//!   PARENT` to inherit again), `ALTER DATABASE … SET` / `RESET`, and the
//!   region statements. Cluster settings take effect without a restart.
//!
//! CockroachDB has no extensions. Settings that hold a secret
//! (`cluster.secret`, `enterprise.license`, the OIDC client secret, TLS keys)
//! are sealed.

use super::{literal, value_sql, LISTS};
use crate::catalog::cell;
use crate::jobs::ident;
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};

const V: Variant = Variant::Cockroach;

/// The variables of a zone configuration, with their kind.
const ZONE: &[(&str, &str)] = &[
    ("range_min_bytes", "integer"),
    ("range_max_bytes", "integer"),
    ("gc.ttlseconds", "integer"),
    ("global_reads", "bool"),
    ("num_replicas", "integer"),
    ("num_voters", "integer"),
    ("constraints", "string"),
    ("voter_constraints", "string"),
    ("lease_preferences", "string"),
    ("voter_lease_preferences", "string"),
];

/// The category of the zone configuration's settings.
const ZONE_CATEGORY: &str = "zone configuration";
/// The category of a database's multi-region options.
const REGION_CATEGORY: &str = "multi-region";

/// Cluster settings that name this cluster or its hosts.
const HOST_SPECIFIC: &[&str] = &[
    "cluster.secret",
    "server.oidc_authentication.redirect_url",
    "server.oidc_authentication.generate_cluster_sso_token.sql_host",
    "server.oidc_authentication.generate_cluster_sso_token.sql_port",
];

fn zone_kind(name: &str) -> Option<&'static str> {
    ZONE.iter().find(|(n, _)| *n == name).map(|(_, k)| *k)
}

/// `SHOW ALL CLUSTER SETTINGS`' `setting_type` as the contract's kind.
/// Durations (`d`) and byte sizes (`z`) carry their unit in the value
/// (`5m0s`, `128 MiB`) and have no kind of the contract's.
fn kind(setting_type: &str) -> Option<String> {
    Some(
        match setting_type {
            "b" => "bool",
            "i" => "integer",
            "f" => "real",
            "e" => "enum",
            "s" | "p" | "m" => "string",
            _ => return None,
        }
        .into(),
    )
}

/// A string setting that can hold a secret.
fn secret(name: &str, setting_type: &str) -> bool {
    let n = name.to_ascii_lowercase();
    setting_type == "s"
        && (n.contains("secret")
            || n.contains("password")
            || n.contains("token")
            || n.contains("credential")
            || n.ends_with("_key")
            || n.ends_with(".key")
            || n == "enterprise.license")
}

/// The CCL or OSS build in `version()`: `CockroachDB CCL v26.3.2 (…)`.
fn edition(version: &str) -> Option<String> {
    let rest = version.strip_prefix("CockroachDB ")?;
    let word = rest.split_whitespace().next()?;
    (word.chars().all(|c| c.is_ascii_uppercase()) && !word.is_empty())
        .then(|| format!("CockroachDB {word}"))
}

/// A zone configuration's `raw_config_sql` (`ALTER … CONFIGURE ZONE USING`
/// and one `name = value` per line) as names and unquoted values.
fn zone_values(raw: &str) -> Vec<(String, String)> {
    raw.lines()
        .skip(1)
        .filter_map(|l| {
            let (k, v) = l.trim().trim_end_matches(',').split_once(" = ")?;
            let v = v.trim();
            let v = match v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
                Some(inner) => inner.replace("''", "'"),
                None => v.to_string(),
            };
            Some((k.trim().to_string(), v))
        })
        .collect()
}

/// `{a,b}` (an array as text) as `a,b`, `None` when null.
fn array_list(v: Option<String>) -> Option<String> {
    v.map(|v| {
        v.trim_start_matches('{')
            .trim_end_matches('}')
            .split(',')
            .map(|i| i.trim().trim_matches('"'))
            .filter(|i| !i.is_empty())
            .collect::<Vec<_>>()
            .join(",")
    })
}

pub(super) async fn read(s: &PgSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let full = super::first(s, "SELECT version() AS v", "v")
        .await?
        .unwrap_or_default();
    out.edition = edition(&full);
    out.version = super::version_after(&full, "CockroachDB").unwrap_or(full);
    match s.text("SHOW ALL CLUSTER SETTINGS").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = cell(&r, "variable") else {
                    continue;
                };
                let setting_type = cell(&r, "setting_type").unwrap_or_default();
                let mut setting = Setting {
                    category: name.split('.').next().map(str::to_string),
                    kind: kind(&setting_type),
                    value: cell(&r, "value"),
                    default: cell(&r, "default_value"),
                    source: cell(&r, "origin"),
                    description: cell(&r, "description"),
                    restart: Some(false),
                    // The cluster version moves with an upgrade, not a SET.
                    read_only: setting_type == "m",
                    host_specific: HOST_SPECIFIC.contains(&name.as_str()),
                    ..Setting::server(name.clone(), None)
                };
                if secret(&name, &setting_type) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudieron leer los ajustes del clúster (SHOW ALL CLUSTER SETTINGS pide el rol \
             admin o el privilegio VIEWCLUSTERSETTING): {e}"
        )),
        Err(e) => return Err(e),
    }
    zone(s, "RANGE default", SCOPE_SERVER, &mut out).await?;
    if let Some(db) = database.filter(|d| !d.is_empty()) {
        read_database(s, db, &mut out).await?;
    }
    Ok(out)
}

/// The zone configuration of `target` (`RANGE default`, `DATABASE x`) as
/// settings of `scope`; `source` says whose it is (an inherited one names
/// the parent).
async fn zone(s: &PgSession, target: &str, scope: &str, out: &mut ServerSettings) -> Result<()> {
    let sql = format!("SHOW ZONE CONFIGURATION FROM {target}");
    match s.text(&sql).await {
        Ok(rows) => {
            let Some(r) = rows.first() else {
                return Ok(());
            };
            let from = cell(r, "target");
            for (name, value) in zone_values(&cell(r, "raw_config_sql").unwrap_or_default()) {
                out.settings.push(Setting {
                    scope: scope.into(),
                    category: Some(ZONE_CATEGORY.into()),
                    kind: zone_kind(&name).map(str::to_string),
                    source: from.clone(),
                    restart: Some(false),
                    ..Setting::server(name, Some(value))
                });
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudo leer la configuración de zona de {target}: {e}"
        )),
        Err(e) => return Err(e),
    }
    Ok(())
}

async fn read_database(s: &PgSession, db: &str, out: &mut ServerSettings) -> Result<()> {
    let sql = "SELECT unnest(s.setconfig) AS cfg FROM pg_catalog.pg_db_role_setting s \
               JOIN pg_catalog.pg_database d ON d.oid = s.setdatabase \
               WHERE s.setrole = 0 AND d.datname = current_database()";
    match s.text(sql).await {
        Ok(rows) => {
            for r in rows {
                let Some(cfg) = cell(&r, "cfg") else { continue };
                let Some((name, value)) = cfg.split_once('=') else {
                    continue;
                };
                out.settings.push(Setting {
                    kind: LISTS.contains(&name).then(|| "list".into()),
                    source: Some("ALTER DATABASE".into()),
                    restart: Some(false),
                    ..Setting::database(name, Some(value.to_string()))
                });
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudieron leer los ALTER DATABASE … SET de la base: {e}"
        )),
        Err(e) => return Err(e),
    }
    zone(s, &format!("DATABASE {}", ident(db)), SCOPE_DATABASE, out).await?;
    let sql = "SELECT primary_region, secondary_region, regions::STRING AS regions, survival_goal \
               FROM [SHOW DATABASES] WHERE database_name = current_database()";
    match s.text(sql).await {
        Ok(rows) => {
            if let Some(r) = rows.first() {
                for (name, value, kind) in [
                    ("primary_region", cell(r, "primary_region"), "string"),
                    ("secondary_region", cell(r, "secondary_region"), "string"),
                    ("regions", array_list(cell(r, "regions")), "list"),
                    ("survival_goal", cell(r, "survival_goal"), "enum"),
                ] {
                    out.settings.push(Setting {
                        category: Some(REGION_CATEGORY.into()),
                        kind: Some(kind.into()),
                        restart: Some(false),
                        ..Setting::database(name, value.filter(|v| !v.is_empty()))
                    });
                }
            }
        }
        // Versions before multi-region databases (21.1) lack the columns.
        Err(Error::Query(e)) => {
            tracing::debug!("cockroach: no multi-region options: {e}");
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// A zone variable's value: numbers and booleans as they are, the rest
/// (constraints, preferences) as a literal.
fn zone_value(name: &str, value: &str) -> String {
    let bare = match zone_kind(name) {
        Some("integer") => value.parse::<i64>().is_ok(),
        Some("bool") => matches!(value, "true" | "false"),
        _ => false,
    };
    if bare {
        value.to_string()
    } else {
        literal(V, value)
    }
}

/// `ALTER … CONFIGURE ZONE USING` for `target` with its variables.
fn configure_zone(target: &str, items: &[(String, Option<String>)]) -> String {
    let using: Vec<String> = items
        .iter()
        .map(|(name, value)| match value {
            Some(v) => format!("{name} = {}", zone_value(name, v)),
            None => format!("{name} = COPY FROM PARENT"),
        })
        .collect();
    format!("ALTER {target} CONFIGURE ZONE USING {}", using.join(", "))
}

pub(super) fn script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    let mut server_zone = Vec::new();
    let mut db_zone = Vec::new();
    let db = changes.database.as_deref().filter(|d| !d.is_empty());
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER if zone_kind(name).is_some() => {
                server_zone.push((name.to_string(), c.value.clone()));
            }
            SCOPE_SERVER if name == "version" => out.warnings.push(
                "«version» es la versión del clúster: sube al actualizarlo y finalizar la \
                 actualización, no con SET CLUSTER SETTING: quedó afuera."
                    .into(),
            ),
            SCOPE_SERVER => out.statements.push(match &c.value {
                Some(value) => format!(
                    "SET CLUSTER SETTING {} = {}",
                    ident(name),
                    literal(V, value)
                ),
                None => format!("RESET CLUSTER SETTING {}", ident(name)),
            }),
            SCOPE_DATABASE => {
                let Some(db) = db else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                if zone_kind(name).is_some() {
                    db_zone.push((name.to_string(), c.value.clone()));
                    continue;
                }
                let alter = format!("ALTER DATABASE {}", ident(db));
                match (name, c.value.as_deref()) {
                    ("primary_region", Some(r)) => out
                        .statements
                        .push(format!("{alter} SET PRIMARY REGION {}", ident(r))),
                    ("secondary_region", Some(r)) => out
                        .statements
                        .push(format!("{alter} SET SECONDARY REGION {}", ident(r))),
                    ("secondary_region", None) => out
                        .statements
                        .push(format!("{alter} DROP SECONDARY REGION")),
                    ("regions", Some(list)) => {
                        for r in list.split(',').map(str::trim).filter(|r| !r.is_empty()) {
                            out.statements
                                .push(format!("{alter} ADD REGION IF NOT EXISTS {}", ident(r)));
                        }
                        out.warnings.push(
                            "Las regiones que solo tiene el destino no se quitan: DROP REGION \
                             las quita si no son la primaria ni tienen datos propios."
                                .into(),
                        );
                    }
                    ("survival_goal", Some(goal)) if matches!(goal, "zone" | "region") => out
                        .statements
                        .push(format!("{alter} SURVIVE {} FAILURE", goal.to_uppercase())),
                    ("primary_region" | "regions" | "survival_goal", _) => {
                        out.warnings.push(format!(
                            "«{name}»: dejar de ser multirregión se hace quitando las regiones \
                             una por una (DROP REGION): quedó afuera."
                        ))
                    }
                    (_, Some(value)) => out.statements.push(format!(
                        "{alter} SET {} = {}",
                        ident(name),
                        value_sql(V, value, LISTS.contains(&name))
                    )),
                    (_, None) => out
                        .statements
                        .push(format!("{alter} RESET {}", ident(name))),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !server_zone.is_empty() {
        out.statements
            .push(configure_zone("RANGE default", &server_zone));
    }
    if let (Some(db), false) = (db, db_zone.is_empty()) {
        out.statements
            .push(configure_zone(&format!("DATABASE {}", ident(db)), &db_zone));
    }
    if changes
        .settings
        .iter()
        .any(|c| c.scope == SCOPE_SERVER && c.name != "version")
    {
        out.warnings.push(
            "Los ajustes del clúster valen al momento en todos los nodos, sin reiniciar; en \
             CockroachDB Cloud algunos están reservados y solo los cambia Cockroach Labs."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "CockroachDB no tiene extensiones: «{}» quedó afuera.",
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
    fn cluster_zone_and_database_script() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(SCOPE_SERVER, "kv.rangefeed.enabled", Some("true")),
                change(SCOPE_SERVER, "bulkio.backup.file_size", Some("128 MiB")),
                change(SCOPE_SERVER, "sql.stats.automatic_collection.enabled", None),
                change(SCOPE_SERVER, "num_replicas", Some("5")),
                change(SCOPE_SERVER, "gc.ttlseconds", None),
                change(SCOPE_SERVER, "version", Some("26.3")),
                change(SCOPE_DATABASE, "statement_timeout", Some("10s")),
                change(SCOPE_DATABASE, "search_path", Some("public, x")),
                change(SCOPE_DATABASE, "timezone", None),
                change(SCOPE_DATABASE, "gc.ttlseconds", Some("600")),
                change(SCOPE_DATABASE, "constraints", Some("[+region=us-east1]")),
                change(SCOPE_DATABASE, "global_reads", Some("true")),
                change(SCOPE_DATABASE, "survival_goal", Some("region")),
                change(SCOPE_DATABASE, "primary_region", Some("us-east1")),
                change(SCOPE_DATABASE, "regions", Some("us-east1,us-west1")),
                change(SCOPE_DATABASE, "secondary_region", None),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_DATABASE.into(),
                name: "postgis".into(),
                kind: "extension".into(),
                version: None,
                action: "install".into(),
            }],
        });
        assert_eq!(
            s.statements,
            vec![
                "SET CLUSTER SETTING \"kv.rangefeed.enabled\" = 'true'",
                "SET CLUSTER SETTING \"bulkio.backup.file_size\" = '128 MiB'",
                "RESET CLUSTER SETTING \"sql.stats.automatic_collection.enabled\"",
                "ALTER DATABASE \"ventas\" SET \"statement_timeout\" = '10s'",
                "ALTER DATABASE \"ventas\" SET \"search_path\" = public, x",
                "ALTER DATABASE \"ventas\" RESET \"timezone\"",
                "ALTER DATABASE \"ventas\" SURVIVE REGION FAILURE",
                "ALTER DATABASE \"ventas\" SET PRIMARY REGION \"us-east1\"",
                "ALTER DATABASE \"ventas\" ADD REGION IF NOT EXISTS \"us-east1\"",
                "ALTER DATABASE \"ventas\" ADD REGION IF NOT EXISTS \"us-west1\"",
                "ALTER DATABASE \"ventas\" DROP SECONDARY REGION",
                "ALTER RANGE default CONFIGURE ZONE USING num_replicas = 5, gc.ttlseconds = COPY FROM PARENT",
                "ALTER DATABASE \"ventas\" CONFIGURE ZONE USING gc.ttlseconds = 600, constraints = '[+region=us-east1]', global_reads = true",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("«version»")));
        assert!(s.warnings.iter().any(|w| w.contains("postgis")));
    }

    #[test]
    fn a_database_change_needs_the_database() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![change(SCOPE_DATABASE, "statement_timeout", Some("1s"))],
            extensions: vec![],
        });
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("statement_timeout"));
    }

    #[test]
    fn reads_zone_configs_and_versions() {
        let raw = "ALTER RANGE default CONFIGURE ZONE USING\n\trange_min_bytes = 134217728,\n\
                   \tgc.ttlseconds = 14400,\n\tconstraints = '[+region=a, +region=b]',\n\
                   \tlease_preferences = '[]'";
        assert_eq!(
            zone_values(raw),
            vec![
                ("range_min_bytes".to_string(), "134217728".to_string()),
                ("gc.ttlseconds".into(), "14400".into()),
                ("constraints".into(), "[+region=a, +region=b]".into()),
                ("lease_preferences".into(), "[]".into()),
            ]
        );
        let v = "CockroachDB CCL v26.3.2 (aarch64-unknown-linux-gnu, built 2026/09/16, go1.26.6)";
        assert_eq!(edition(v).as_deref(), Some("CockroachDB CCL"));
        assert_eq!(
            super::super::version_after(v, "CockroachDB").as_deref(),
            Some("26.3.2")
        );
        assert_eq!(
            array_list(Some("{us-east1,\"us-west1\"}".into())).as_deref(),
            Some("us-east1,us-west1")
        );
        assert_eq!(array_list(Some("{}".into())).as_deref(), Some(""));
    }

    #[test]
    fn kinds_and_secrets() {
        assert_eq!(kind("b").as_deref(), Some("bool"));
        assert_eq!(kind("d"), None);
        assert_eq!(kind("z"), None);
        assert!(secret("cluster.secret", "s"));
        assert!(secret("enterprise.license", "s"));
        assert!(secret("server.oidc_authentication.client_secret", "s"));
        assert!(secret("server.ldap_authentication.client.tls_key", "s"));
        assert!(!secret("server.user_login.min_password_length", "i"));
        assert!(!secret("server.oidc_authentication.client_id", "s"));
    }
}
