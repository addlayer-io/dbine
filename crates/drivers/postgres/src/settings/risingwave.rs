//! RisingWave's configuration:
//!
//! - **Server:** its system parameters (`SHOW PARAMETERS`: value,
//!   description and whether it can change) and the session parameters
//!   (`SHOW ALL`), whose server-wide default `ALTER SYSTEM SET` also sets.
//!   The units are the ones the parameters' names carry (`_ms`, `_mb`,
//!   `_kb`, `_sec`).
//! - **Database:** the session's database's own barrier interval,
//!   checkpoint frequency and resource group (`rw_catalog.rw_databases`;
//!   empty when it follows the system's).
//! - **Script:** `ALTER SYSTEM SET … = …` / `TO DEFAULT`, and `ALTER
//!   DATABASE … SET BARRIER_INTERVAL_MS | CHECKPOINT_FREQUENCY |
//!   RESOURCE_GROUP` (an Enterprise feature).
//!
//! The license key and the storage URLs (which may carry the object store's
//! credentials) are sealed. RisingWave has no extensions.

use super::{at, guess_kind, literal, set_by_client};
use crate::catalog::cell;
use crate::jobs::ident;
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};

const V: Variant = Variant::RisingWave;

/// The database parameters `ALTER DATABASE … SET` takes, as
/// `rw_databases` names them, with their unit.
const DATABASE: &[(&str, Option<&str>)] = &[
    ("barrier_interval_ms", Some("ms")),
    ("checkpoint_frequency", None),
    ("resource_group", None),
];

/// System parameters that name this deployment's storage.
const HOST_SPECIFIC: &[&str] = &[
    "state_store",
    "data_directory",
    "backup_storage_url",
    "backup_storage_directory",
];

/// Parameters that can hold a secret: the license and the storage URLs
/// (`hummock+minio://user:password@host/bucket`).
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "license_key" | "state_store" | "backup_storage_url"
    ) || n.contains("secret")
        || n.contains("password")
}

/// A parameter's unit, from its name's suffix.
fn unit(name: &str) -> Option<String> {
    let n = name.to_ascii_lowercase();
    Some(
        if n.ends_with("_ms") {
            "ms"
        } else if n.ends_with("_mb") {
            "MB"
        } else if n.ends_with("_kb") {
            "kB"
        } else if n.ends_with("_sec") || n.ends_with("_secs") {
            "s"
        } else if n.ends_with("_bytes") {
            "B"
        } else {
            return None;
        }
        .into(),
    )
}

/// A parameter name as RisingWave writes them: lowercase letters, digits
/// and underscores.
fn plain(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Session parameters that only report.
fn reports(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "server_version" | "server_version_num" | "server_encoding"
    )
}

pub(super) async fn read(s: &PgSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: Some("RisingWave".into()),
        ..Default::default()
    };
    let full = super::first(s, "SELECT version() AS v", "v")
        .await?
        .unwrap_or_default();
    out.version = super::version_after(&full, "RisingWave").unwrap_or(full);
    match s.text("SHOW PARAMETERS").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = at(&r, 0) else { continue };
                let value = at(&r, 1);
                let mutable = matches!(at(&r, 3).as_deref(), Some("t" | "true"));
                let mut setting = Setting {
                    category: Some("system".into()),
                    unit: unit(&name),
                    kind: value.as_deref().and_then(guess_kind),
                    description: at(&r, 2),
                    // Read when the cluster boots.
                    restart: mutable.then_some(name == "pause_on_next_bootstrap"),
                    read_only: !mutable,
                    host_specific: HOST_SPECIFIC.contains(&name.as_str()),
                    ..Setting::server(name.clone(), value)
                };
                if secret(&name) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudieron leer los parámetros del sistema: {e}"
        )),
        Err(e) => return Err(e),
    }
    match s.text("SHOW ALL").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = at(&r, 0) else { continue };
                if out.settings.iter().any(|x| x.name == name) {
                    continue;
                }
                let value = at(&r, 1);
                let mut setting = Setting {
                    category: Some("session".into()),
                    kind: value.as_deref().and_then(guess_kind),
                    description: at(&r, 2),
                    restart: Some(false),
                    read_only: reports(&name),
                    host_specific: set_by_client(&name),
                    ..Setting::server(name.clone(), value)
                };
                if secret(&name) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(Error::Query(e)) => out
            .notes
            .push(format!("No se pudieron leer los parámetros de sesión: {e}")),
        Err(e) => return Err(e),
    }
    if database.is_some() {
        let sql = "SELECT barrier_interval_ms::varchar AS barrier_interval_ms, \
                   checkpoint_frequency::varchar AS checkpoint_frequency, resource_group \
                   FROM rw_catalog.rw_databases WHERE name = current_database()";
        match s.text(sql).await {
            Ok(rows) => {
                if let Some(r) = rows.first() {
                    for (name, unit) in DATABASE {
                        let value = cell(r, name).filter(|v| !v.is_empty());
                        out.settings.push(Setting {
                            category: Some("database".into()),
                            unit: unit.map(str::to_string),
                            kind: Some(
                                if *name == "resource_group" {
                                    "string"
                                } else {
                                    "integer"
                                }
                                .into(),
                            ),
                            restart: Some(false),
                            ..Setting::database(*name, value)
                        });
                    }
                }
            }
            // Releases before per-database settings lack the columns.
            Err(Error::Query(e)) => out.notes.push(format!(
                "No se pudo leer la configuración de la base (rw_databases): {e}"
            )),
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

pub(super) fn script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    let mut restart = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                // `ALTER SYSTEM` takes the parameter's bare name: a quoted
                // one keeps its quotes and isn't found.
                if !plain(name) {
                    out.warnings.push(format!(
                        "«{name}» no es un nombre de parámetro de RisingWave: quedó afuera."
                    ));
                    continue;
                }
                out.statements.push(match &c.value {
                    Some(value) => format!("ALTER SYSTEM SET {name} = {}", literal(V, value)),
                    None => format!("ALTER SYSTEM SET {name} TO DEFAULT"),
                });
                if c.restart == Some(true) {
                    restart.push(name.to_string());
                }
            }
            SCOPE_DATABASE => {
                let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                if !DATABASE.iter().any(|(n, _)| *n == name) {
                    out.warnings.push(format!(
                        "«{name}»: RisingWave no lo configura por base: quedó afuera."
                    ));
                    continue;
                }
                let value = match (&c.value, name) {
                    (None, _) => "DEFAULT".to_string(),
                    (Some(v), "resource_group") => literal(V, v),
                    (Some(v), _) if v.parse::<u64>().is_ok() => v.clone(),
                    (Some(v), _) => {
                        out.warnings
                            .push(format!("«{name}»: «{v}» no es un número: quedó afuera."));
                        continue;
                    }
                };
                out.statements.push(format!(
                    "ALTER DATABASE {} SET {} = {value}",
                    ident(db),
                    name.to_ascii_uppercase()
                ));
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Toman efecto en el próximo arranque del clúster: {}.",
            restart.join(", ")
        ));
    }
    if changes.settings.iter().any(|c| c.scope == SCOPE_SERVER) {
        out.warnings.push(
            "ALTER SYSTEM cambia el parámetro en todo el clúster (y el valor por defecto de los \
             de sesión para las sesiones nuevas); en RisingWave Cloud algunos parámetros solo se \
             cambian desde su consola."
                .into(),
        );
    }
    if changes.settings.iter().any(|c| c.scope == SCOPE_DATABASE) {
        out.warnings.push(
            "La configuración por base de RisingWave necesita una licencia Enterprise.".into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "RisingWave no tiene extensiones: «{}» quedó afuera.",
            e.name
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;

    fn change(scope: &str, name: &str, value: Option<&str>, restart: bool) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(restart),
        }
    }

    #[test]
    fn system_session_and_database_script() {
        let s = script(&SettingsChanges {
            database: Some("dev".into()),
            settings: vec![
                change(SCOPE_SERVER, "barrier_interval_ms", Some("500"), false),
                change(SCOPE_SERVER, "pause_on_next_bootstrap", Some("true"), true),
                change(SCOPE_SERVER, "batch_parallelism", None, false),
                change(
                    SCOPE_SERVER,
                    "timezone",
                    Some("America/Buenos_Aires"),
                    false,
                ),
                change(SCOPE_SERVER, "x\"; DROP", Some("1"), false),
                change(SCOPE_DATABASE, "checkpoint_frequency", Some("5"), false),
                change(SCOPE_DATABASE, "barrier_interval_ms", None, false),
                change(SCOPE_DATABASE, "resource_group", Some("rg1"), false),
                change(SCOPE_DATABASE, "statement_timeout", Some("1s"), false),
            ],
            extensions: vec![],
        });
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET barrier_interval_ms = '500'",
                "ALTER SYSTEM SET pause_on_next_bootstrap = 'true'",
                "ALTER SYSTEM SET batch_parallelism TO DEFAULT",
                "ALTER SYSTEM SET timezone = 'America/Buenos_Aires'",
                "ALTER DATABASE \"dev\" SET CHECKPOINT_FREQUENCY = 5",
                "ALTER DATABASE \"dev\" SET BARRIER_INTERVAL_MS = DEFAULT",
                "ALTER DATABASE \"dev\" SET RESOURCE_GROUP = 'rg1'",
            ]
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("pause_on_next_bootstrap")));
        assert!(s.warnings.iter().any(|w| w.contains("statement_timeout")));
        assert!(s.warnings.iter().any(|w| w.contains("DROP")));
        assert!(s.warnings.iter().any(|w| w.contains("Enterprise")));
    }

    #[test]
    fn units_secrets_and_versions() {
        assert_eq!(unit("barrier_interval_ms").as_deref(), Some("ms"));
        assert_eq!(unit("sstable_size_mb").as_deref(), Some("MB"));
        assert_eq!(unit("block_size_kb").as_deref(), Some("kB"));
        assert_eq!(unit("checkpoint_frequency"), None);
        assert!(secret("license_key"));
        assert!(secret("backup_storage_url"));
        assert!(!secret("backup_storage_directory"));
        assert_eq!(
            super::super::version_after(
                "PostgreSQL 13.14.0-RisingWave-3.1.0 (45baf6460ea942e4ff57a5aa057d5b8db7f3b563)",
                "RisingWave"
            )
            .as_deref(),
            Some("3.1.0")
        );
    }
}
