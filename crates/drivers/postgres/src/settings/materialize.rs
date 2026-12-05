//! Materialize's configuration: `SHOW ALL` lists the system parameters
//! (`max_tables`, `max_connections`, `allowed_cluster_replica_sizes`…) and
//! the session ones, whose server-wide default `ALTER SYSTEM SET` also
//! sets. Values carry their own unit (`2 min`, `128MB`). Materialize has no
//! per-database configuration and no extensions.
//!
//! Script: `ALTER SYSTEM SET` / `ALTER SYSTEM RESET`, which only a superuser
//! runs (`mz_system` on a self-managed deployment); on Materialize Cloud the
//! limits are raised by Materialize's support.

use super::{at, guess_kind, literal, set_by_client};
use crate::jobs::ident;
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::settings::{ServerSettings, Setting, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{Error, Result, SyncScript};

const V: Variant = Variant::Materialize;

/// Parameters that only report.
fn reports(name: &str) -> bool {
    matches!(
        name,
        "mz_version"
            | "server_version"
            | "server_version_num"
            | "integer_datetimes"
            | "is_superuser"
    )
}

/// What this connection chose (its database, cluster and replica) or
/// says about its user, not the server's.
fn this_connection(name: &str) -> bool {
    set_by_client(name)
        || matches!(
            name,
            "database" | "cluster" | "cluster_replica" | "is_superuser"
        )
}

/// Settings whose value is a comma-separated list.
fn list(name: &str) -> bool {
    matches!(name, "search_path" | "allowed_cluster_replica_sizes")
}

pub(super) async fn read(s: &PgSession) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: Some("Materialize".into()),
        ..Default::default()
    };
    let full = super::first(s, "SELECT mz_version() AS v", "v")
        .await?
        .unwrap_or_default();
    out.version = full
        .trim_start_matches('v')
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    match s.text("SHOW ALL").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = at(&r, 0) else { continue };
                let value = at(&r, 1);
                out.settings.push(Setting {
                    kind: if list(&name) {
                        Some("list".into())
                    } else {
                        value.as_deref().and_then(guess_kind)
                    },
                    description: at(&r, 2),
                    restart: Some(false),
                    read_only: reports(&name),
                    host_specific: this_connection(&name),
                    ..Setting::server(name, value)
                });
            }
        }
        Err(Error::Query(e)) => out
            .notes
            .push(format!("No se pudo leer la configuración (SHOW ALL): {e}")),
        Err(e) => return Err(e),
    }
    Ok(out)
}

pub(super) fn script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            out.warnings.push(format!(
                "«{name}»: Materialize no tiene configuración por base: quedó afuera."
            ));
            continue;
        }
        out.statements.push(match &c.value {
            Some(value) => format!("ALTER SYSTEM SET {} = {}", ident(name), literal(V, value)),
            None => format!("ALTER SYSTEM RESET {}", ident(name)),
        });
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "ALTER SYSTEM lo corre un superusuario (mz_system en una instalación propia) y vale \
             al momento, también como valor por defecto de las sesiones nuevas; en Materialize \
             Cloud los límites los sube el soporte de Materialize."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Materialize no tiene extensiones: «{}» quedó afuera.",
            e.name
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{SettingChange, SCOPE_DATABASE};

    #[test]
    fn alter_system_script() {
        let c = |scope: &str, name: &str, value: Option<&str>| SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        };
        let s = script(&SettingsChanges {
            database: Some("materialize".into()),
            settings: vec![
                c(SCOPE_SERVER, "max_tables", Some("400")),
                c(SCOPE_SERVER, "statement_timeout", Some("2 min")),
                c(SCOPE_SERVER, "cluster", None),
                c(SCOPE_DATABASE, "search_path", Some("public")),
            ],
            extensions: vec![],
        });
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET \"max_tables\" = '400'",
                "ALTER SYSTEM SET \"statement_timeout\" = '2 min'",
                "ALTER SYSTEM RESET \"cluster\"",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("search_path")));
        assert!(s.warnings.iter().any(|w| w.contains("superusuario")));
        assert!(reports("mz_version"));
        assert!(this_connection("cluster") && this_connection("application_name"));
    }
}
