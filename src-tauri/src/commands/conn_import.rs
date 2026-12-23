//! Import connections from other tools, pasted URLs and the databases
//! running in local containers: find them, list what's there (without
//! secrets) and save the chosen ones. Passwords stay in the backend: they go
//! from the other tool's file (or the container's variables) straight to the
//! keychain.

mod docker;

use crate::error::{CommandError, CommandResult};
use crate::state::{driver_info, extract_secrets, AppState};
use dbine_core::conn_import::{self, Candidate, Source};
use dbine_core::{secrets, ConnectionFolder, SavedConnection};
use dbine_driver::ConnectionConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tauri::State;

/// Where each tool keeps its connections on this machine (`null` when it
/// isn't there).
#[tauri::command]
pub async fn import_connections_detect() -> CommandResult<HashMap<Source, Option<String>>> {
    Ok([
        Source::Dbeaver,
        Source::Dbgate,
        Source::Datagrip,
        Source::AzureDataStudio,
        Source::Ssms,
    ]
    .into_iter()
    .map(|s| {
        (
            s,
            conn_import::default_location(s).map(|p| p.display().to_string()),
        )
    })
    .collect())
}

#[derive(Deserialize)]
pub struct ScanArgs {
    pub source: Source,
    /// A file or folder; the tool's usual place when missing.
    pub path: Option<String>,
    /// For `url`: the pasted lines.
    pub text: Option<String>,
}

#[derive(Serialize)]
pub struct ScanItem {
    pub key: String,
    pub name: String,
    pub folder: Vec<String>,
    pub color: Option<String>,
    pub source_kind: String,
    pub driver: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: Option<String>,
    pub has_secret: bool,
    pub tags: Vec<String>,
    /// The password is in the other tool's keychain entry (read on import).
    pub keychain: bool,
    pub notes: Vec<String>,
    pub unsupported: Option<String>,
    /// A DBine connection that already points to the same place.
    pub existing: Option<String>,
}

#[derive(Serialize)]
pub struct ScanResult {
    pub path: String,
    pub items: Vec<ScanItem>,
    pub warnings: Vec<String>,
}

fn location(source: Source, path: Option<String>) -> CommandResult<PathBuf> {
    match path.filter(|p| !p.trim().is_empty()) {
        Some(p) => Ok(PathBuf::from(p)),
        None => conn_import::default_location(source).ok_or_else(|| {
            CommandError::BadRequest(format!(
                "no se encontraron conexiones de {} en esta máquina: elegí la carpeta o el archivo",
                source.label()
            ))
        }),
    }
}

/// Candidates whose engine isn't in this build count as unsupported.
async fn read(
    source: Source,
    path: Option<String>,
    text: Option<String>,
) -> CommandResult<conn_import::Found> {
    let mut found = match source {
        Source::Url => conn_import::read_text(text.as_deref().unwrap_or("")),
        Source::Docker => read_docker().await?,
        _ => conn_import::read(source, &location(source, path)?)?,
    };
    for c in &mut found.candidates {
        if c.unsupported.is_none() && driver_info(&c.config.driver).is_err() {
            c.unsupported = Some(format!(
                "el driver «{}» no está en esta versión de DBine",
                c.config.driver
            ));
        }
        // A container's TLS, by the driver's own options.
        if let (Some(want), Ok(info)) = (c.local_tls, driver_info(&c.config.driver)) {
            conn_import::docker::set_local_tls(&mut c.config, &info.fields, want);
        }
    }
    Ok(found)
}

async fn read_docker() -> CommandResult<conn_import::Found> {
    match docker::running().await {
        Ok(r) => Ok(conn_import::docker::found(
            &r.label,
            conn_import::docker::candidates(&r.containers, r.remote.as_deref()),
        )),
        Err(docker::Unavailable::NotInstalled) => Err(CommandError::BadRequest(
            "no se encontró Docker ni Podman en esta máquina".into(),
        )),
        Err(docker::Unavailable::NotRunning) => Err(CommandError::BadRequest(
            "Docker no responde; iniciá Docker Desktop o tu runtime de contenedores y volvé a leer"
                .into(),
        )),
    }
}

fn same_place(a: &dbine_driver::ConnectionConfig, b: &dbine_driver::ConnectionConfig) -> bool {
    a.driver == b.driver
        && a.host.eq_ignore_ascii_case(&b.host)
        && a.port == b.port
        && a.database.eq_ignore_ascii_case(&b.database)
        && a.username.as_deref().unwrap_or("") == b.username.as_deref().unwrap_or("")
}

/// Where a connection points, for telling a container already saved: its
/// endpoint (`localhost:5432`), with this machine's names as `localhost`
/// and the driver's default port for none.
fn local_target(c: &ConnectionConfig) -> String {
    let default = driver_info(&c.driver).map(|i| i.default_port).unwrap_or(0);
    let target = match c.option("endpoint_url") {
        Some(url) => url.to_string(),
        // A URL (libSQL, Cosmos DB) carries its own port.
        None if c.host.contains("://") || (c.port == 0 && default == 0) => c.host.clone(),
        None => format!("{}:{}", c.host.trim(), c.port_or(default)),
    };
    let t = target.trim().to_ascii_lowercase();
    let t = t.split_once("://").map(|(_, r)| r).unwrap_or(&t);
    let t = t.trim_end_matches('/');
    for local in ["127.0.0.1", "[::1]", "::1", "0.0.0.0"] {
        if let Some(rest) = t.strip_prefix(local) {
            if rest.is_empty() || rest.starts_with(':') {
                return format!("localhost{rest}");
            }
        }
    }
    t.to_string()
}

/// A saved connection to the same engine at the same host and port as the
/// container (not through an SSH tunnel, whose `localhost` is another
/// machine's).
fn same_container(saved: &ConnectionConfig, c: &ConnectionConfig) -> bool {
    saved.driver == c.driver
        && !crate::tunnels::enabled(saved)
        && local_target(saved) == local_target(c)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn import_connections_scan(
    state: State<'_, AppState>,
    args: ScanArgs,
) -> CommandResult<ScanResult> {
    let found = read(args.source, args.path, args.text).await?;
    let saved = state.store.list_connections()?;
    let same = |s: &ConnectionConfig, c: &ConnectionConfig| {
        if args.source == Source::Docker {
            same_container(s, c)
        } else {
            same_place(s, c)
        }
    };
    let items = found
        .candidates
        .iter()
        .map(|c: &Candidate| ScanItem {
            key: c.key.clone(),
            name: c.name.clone(),
            folder: c.folder.clone(),
            color: c.color.clone(),
            source_kind: c.source_kind.clone(),
            driver: c.config.driver.clone(),
            host: c.config.host.clone(),
            port: c.config.port,
            database: c.config.database.clone(),
            username: c.config.username.clone(),
            has_secret: c.has_secret(),
            tags: c.tags.clone(),
            keychain: c.keychain.is_some() && !c.has_secret(),
            notes: c.notes.clone(),
            unsupported: c.unsupported.clone(),
            existing: saved
                .iter()
                .find(|s| same(&s.config, &c.config))
                .map(|s| s.name.clone()),
        })
        .collect();
    Ok(ScanResult {
        path: found.path.display().to_string(),
        items,
        warnings: found.warnings,
    })
}

#[derive(Deserialize)]
pub struct ApplyArgs {
    pub source: Source,
    /// What the scan read (`path` of its result, or the pasted `text`).
    pub path: Option<String>,
    pub text: Option<String>,
    /// The `key`s to import.
    pub keys: Vec<String>,
    /// Keep the passwords in the keychain; otherwise they're asked on connect.
    pub passwords: bool,
}

#[derive(Serialize)]
pub struct ApplyResult {
    pub imported: usize,
    pub folders: usize,
    /// `[name, error]`.
    pub failed: Vec<(String, String)>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn import_connections_apply(
    state: State<'_, AppState>,
    args: ApplyArgs,
) -> CommandResult<ApplyResult> {
    let found = read(args.source, args.path, args.text).await?;
    // Existing folders by (parent, lowercase name), so imports land in them.
    let mut folders: HashMap<(Option<String>, String), String> = state
        .store
        .list_folders()?
        .into_iter()
        .map(|f| ((f.parent_id.clone(), f.name.to_lowercase()), f.id))
        .collect();
    let mut new_folders = 0;
    let mut out = ApplyResult {
        imported: 0,
        folders: 0,
        failed: Vec::new(),
    };
    for c in found
        .candidates
        .into_iter()
        .filter(|c| args.keys.contains(&c.key))
    {
        if let Some(why) = &c.unsupported {
            out.failed.push((c.name.clone(), why.clone()));
            continue;
        }
        let mut parent: Option<String> = None;
        for name in &c.folder {
            let k = (parent.clone(), name.to_lowercase());
            let id = match folders.get(&k) {
                Some(id) => id.clone(),
                None => {
                    let f = state.store.save_folder(&ConnectionFolder {
                        id: uuid::Uuid::new_v4().to_string(),
                        name: name.clone(),
                        parent_id: parent.clone(),
                        color: None,
                    })?;
                    new_folders += 1;
                    folders.insert(k, f.id.clone());
                    f.id
                }
            };
            parent = Some(id);
        }
        let result = (|| -> CommandResult<()> {
            let info = driver_info(&c.config.driver)?;
            let mut config = c.config;
            // From the other tool's keychain entry (the system may ask first).
            if args.passwords && config.password.is_none() {
                config.password = c.keychain.as_ref().and_then(|k| k.fetch());
            }
            let secret = extract_secrets(&mut config, info);
            let id = uuid::Uuid::new_v4().to_string();
            let keep = args.passwords && !secret.is_empty();
            if keep {
                secrets::set(&id, &secret)?;
            }
            let conn = SavedConnection {
                id,
                name: c.name.clone(),
                color: c.color,
                config,
                save_password: keep,
                folder_id: parent,
                tags: c.tags.clone(),
                mcp_level: None,
                updated_at: String::new(),
            };
            state.store.save_connection(&conn)?;
            Ok(())
        })();
        match result {
            Ok(()) => out.imported += 1,
            Err(e) => out.failed.push((c.name, e.to_string())),
        }
    }
    out.folders = new_folders;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use conn_import::docker::{self as dk, LocalTls};
    use dbine_driver::TlsLevel;

    fn conn(driver: &str, host: &str, port: u16) -> ConnectionConfig {
        ConnectionConfig {
            driver: driver.into(),
            host: host.into(),
            port,
            ..Default::default()
        }
    }

    /// Every engine the container detection names is a driver of DBine.
    #[test]
    fn every_docker_engine_is_a_driver() {
        for r in dk::RULES {
            assert!(driver_info(r.driver).is_ok(), "{}", r.driver);
        }
    }

    /// A container already saved (same engine, host and port) is marked, so
    /// it isn't offered again; another port, engine or a tunnel isn't it.
    #[test]
    fn saved_containers_are_recognized() {
        let c = conn("postgres", "localhost", 5432);
        assert!(same_container(&conn("postgres", "127.0.0.1", 5432), &c));
        assert!(same_container(&conn("postgres", "LOCALHOST", 0), &c));
        assert!(same_container(&conn("postgres", "::1", 5432), &c));
        assert!(!same_container(&conn("postgres", "localhost", 5433), &c));
        assert!(!same_container(&conn("mysql", "localhost", 5432), &c));
        assert!(!same_container(&conn("postgres", "db.acme.com", 5432), &c));
        let mut tunneled = conn("postgres", "localhost", 5432);
        tunneled.options.insert("ssh.enabled".into(), "true".into());
        assert!(!same_container(&tunneled, &c));
        // Engines whose host is a URL, and DynamoDB's endpoint.
        let l = conn("libsql", "http://localhost:8080", 0);
        assert!(same_container(
            &conn("libsql", "http://127.0.0.1:8080/", 0),
            &l
        ));
        let mut d = conn("dynamodb", "", 0);
        d.options
            .insert("endpoint_url".into(), "http://localhost:8000".into());
        let mut saved = conn("dynamodb", "", 0);
        saved
            .options
            .insert("endpoint_url".into(), "http://127.0.0.1:8000".into());
        assert!(same_container(&saved, &d));
        saved
            .options
            .insert("endpoint_url".into(), "http://127.0.0.1:8001".into());
        assert!(!same_container(&saved, &d));
    }

    /// The TLS each image needs, on the drivers' real fields: what the
    /// server offers where the engine has such a mode, TLS without checking
    /// the self-signed certificate where the image serves one, else off.
    #[test]
    fn container_tls_on_the_real_drivers() {
        let level = |driver: &str, want: LocalTls| {
            let info = driver_info(driver).unwrap();
            let mut c = conn(driver, "localhost", 1);
            dk::set_local_tls(&mut c, &info.fields, want);
            c.tls_level(&info.fields)
        };
        for d in ["postgres", "timescaledb", "cockroachdb", "mysql"] {
            assert_eq!(level(d, LocalTls::Plain), Some(TlsLevel::Optional), "{d}");
        }
        for d in ["sqlserver", "elasticsearch", "opensearch"] {
            assert_eq!(
                level(d, LocalTls::Unverified),
                Some(TlsLevel::Unverified),
                "{d}"
            );
        }
        for d in [
            "mariadb",
            "mongodb",
            "redis",
            "oracle",
            "neo4j",
            "clickhouse",
            "cassandra",
            "qdrant",
            "weaviate",
            "milvus",
            "chroma",
            "influxdb",
            "couchdb",
            "elasticsearch",
        ] {
            assert_eq!(level(d, LocalTls::Plain), Some(TlsLevel::Off), "{d}");
        }
        // No mode at all: the emulator's certificate isn't checked.
        let info = driver_info("cosmosdb").unwrap();
        let mut c = conn("cosmosdb", "https://localhost:8081/", 0);
        dk::set_local_tls(&mut c, &info.fields, LocalTls::Unverified);
        assert_eq!(c.option("DisableServerCertificateValidation"), Some("true"));
    }

    /// Every mapped engine gets a TLS setting the driver can connect with to
    /// a container: never a verified one (there is no certificate for
    /// `localhost` to verify).
    #[test]
    fn no_container_connection_verifies_a_certificate() {
        for r in dk::RULES {
            let info = driver_info(r.driver).unwrap();
            for want in [LocalTls::Plain, LocalTls::Unverified] {
                let mut c = conn(r.driver, "localhost", 1);
                dk::set_local_tls(&mut c, &info.fields, want);
                if let Some(l) = c.tls_level(&info.fields) {
                    assert!(l <= TlsLevel::Unverified, "{} {want:?}: {l:?}", r.driver);
                }
            }
        }
    }
}
