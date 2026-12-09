//! The variants that read their configuration but have no statement to
//! change it:
//!
//! - **Redshift:** `SHOW ALL`, the values this session got from the
//!   cluster's parameter group (or the workgroup's, on Serverless). The
//!   parameter group itself is AWS's API, not SQL.
//! - **H2:** `INFORMATION_SCHEMA.SETTINGS`: the database settings, fixed
//!   when the database opens (its URL's `;NAME=value`), this connection's
//!   compatibility settings, and the JVM's properties. Its runtime counters
//!   (`info.*`) aren't configuration and are left out.
//! - **Denodo:** only its version: VQL's `SET` writes the server's
//!   properties but nothing reads them back.

use super::{at, guess_kind, set_by_client};
use crate::catalog::cell;
use crate::session::PgSession;
use dbine_driver::settings::{ServerSettings, Setting};
use dbine_driver::{Error, Result};

pub(super) async fn redshift(s: &PgSession) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: Some("Amazon Redshift".into()),
        ..Default::default()
    };
    let full = super::first(s, "SELECT version() AS v", "v")
        .await?
        .unwrap_or_default();
    out.version = super::version_after(&full, "Redshift").unwrap_or(full);
    match s.text("SHOW ALL").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = at(&r, 0) else { continue };
                let value = at(&r, 1);
                out.settings.push(Setting {
                    kind: if name == "search_path" {
                        Some("list".into())
                    } else {
                        value.as_deref().and_then(guess_kind)
                    },
                    host_specific: set_by_client(&name),
                    ..Setting::server(name, value)
                });
            }
        }
        Err(Error::Query(e)) => out
            .notes
            .push(format!("No se pudo leer la configuración (SHOW ALL): {e}")),
        Err(e) => return Err(e),
    }
    out.notes.push(
        "Redshift no expone su grupo de parámetros por SQL: se ven los valores que tomó esta \
         sesión, y la configuración se cambia en la consola de AWS o con su API."
            .into(),
    );
    Ok(out)
}

/// H2's settings of the session (the PostgreSQL server sets `MODE` for
/// every connection): this connection's, not the database's.
const H2_SESSION: &[&str] = &[
    "DEFAULT_NULL_ORDERING",
    "EXCLUSIVE",
    "MODE",
    "QUERY_TIMEOUT",
    "TIME ZONE",
    "TRUNCATE_LARGE_LENGTH",
    "VARIABLE_BINARY",
    "OLD_INFORMATION_SCHEMA",
];

pub(super) async fn h2(s: &PgSession) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        version: super::first(s, "SELECT H2VERSION() AS v", "v")
            .await?
            .unwrap_or_default(),
        ..Default::default()
    };
    match s.text("SELECT * FROM INFORMATION_SCHEMA.SETTINGS").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = at(&r, 0) else { continue };
                if name.starts_with("info.") {
                    continue;
                }
                let value = at(&r, 1);
                let property = name.starts_with("property.");
                let session = H2_SESSION.contains(&name.as_str());
                out.settings.push(Setting {
                    category: Some(
                        if property {
                            "JVM"
                        } else if session {
                            "session"
                        } else {
                            "database"
                        }
                        .into(),
                    ),
                    kind: value.as_deref().and_then(guess_kind),
                    // The database's settings are read when it opens.
                    restart: (!property && name != "create_build")
                        .then_some(!session && name != "RETENTION_TIME"),
                    read_only: property || name == "create_build",
                    host_specific: property || session,
                    ..Setting::server(name, value)
                });
            }
        }
        Err(Error::Query(e)) => out.notes.push(format!(
            "No se pudo leer la configuración (INFORMATION_SCHEMA.SETTINGS): {e}"
        )),
        Err(e) => return Err(e),
    }
    Ok(out)
}

pub(super) async fn denodo(s: &PgSession) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: Some("Denodo Virtual DataPort".into()),
        ..Default::default()
    };
    out.version = match s.text("SELECT version() AS v").await {
        Ok(rows) => rows.first().and_then(|r| cell(r, "v")).unwrap_or_default(),
        Err(Error::Query(e)) => {
            out.notes.push(format!("No se pudo leer la versión: {e}"));
            String::new()
        }
        Err(e) => return Err(e),
    };
    out.notes.push(
        "Denodo no expone por VQL la configuración del servidor: el comando SET la escribe pero \
         nada la lee; se ve en la configuración del servidor de Design Studio."
            .into(),
    );
    Ok(out)
}
