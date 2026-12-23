//! The running containers, from the Docker CLI (or Podman's, which takes the
//! same commands): `docker ps` for their ids, `docker container inspect` for
//! the rest. Read-only, with short time limits: with Docker missing or
//! stopped it fails fast, and the startup check stays quiet about it.
//!
//! The CLI is used rather than the Engine API's socket because it already
//! knows where the daemon is on every system and runtime (Docker Desktop's
//! named pipe, Colima's and OrbStack's sockets, the current context, a
//! `DOCKER_HOST`), and Podman's CLI answers the same commands.
//!
//! What `inspect` prints holds the containers' variables, passwords among
//! them: it's parsed and dropped, never logged.

use dbine_core::conn_import::docker::{self, Container};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// The Flatpak build can't run the host's CLI or reach its socket.
const SANDBOXED: bool = cfg!(feature = "flatpak");

const PS_LIMIT: Duration = Duration::from_secs(4);
const INSPECT_LIMIT: Duration = Duration::from_secs(8);

/// Why there's nothing to read (the startup check says none of it).
#[derive(Debug, PartialEq)]
pub enum Unavailable {
    /// No `docker` or `podman` on this machine.
    NotInstalled,
    /// The CLI is there but its daemon doesn't answer (stopped, no
    /// permission on the socket…).
    NotRunning,
}

pub struct Running {
    pub containers: Vec<Container>,
    /// Which CLI and context answered ("docker · orbstack", "podman").
    pub label: String,
    /// The daemon's host when it's another machine.
    pub remote: Option<String>,
}

/// The folders the runtimes install their CLI in, for a GUI app whose PATH
/// doesn't have them (macOS apps started from the Finder).
fn usual_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if let Some(h) = &home {
        for d in [".docker/bin", ".orbstack/bin", ".rd/bin", ".colima/bin"] {
            dirs.push(h.join(d));
        }
    }
    for d in [
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/Applications/Docker.app/Contents/Resources/bin",
        "/opt/podman/bin",
        "/usr/bin",
        "/snap/bin",
    ] {
        dirs.push(d.into());
    }
    for var in ["ProgramFiles", "ProgramW6432"] {
        if let Some(pf) = std::env::var_os(var).map(PathBuf::from) {
            dirs.push(
                pf.join("Docker")
                    .join("Docker")
                    .join("resources")
                    .join("bin"),
            );
            dirs.push(pf.join("RedHat").join("Podman"));
            dirs.push(
                pf.join("Rancher Desktop")
                    .join("resources")
                    .join("resources")
                    .join("win32")
                    .join("bin"),
            );
        }
    }
    dirs
}

/// The CLI to run: Docker's, else Podman's.
fn find_cli() -> Option<(PathBuf, &'static str)> {
    let usual = std::env::join_paths(usual_dirs()).ok();
    ["docker", "podman"].into_iter().find_map(|name| {
        dbine_ai::env::find(name)
            .or_else(|| {
                usual
                    .as_ref()
                    .and_then(|p| dbine_ai::env::find_in(name, &p.to_string_lossy()))
            })
            .map(|p| (p, name))
    })
}

/// Run the CLI (no shell) within `limit`; its output when it succeeds.
async fn run(bin: &Path, args: &[&str], limit: Duration) -> Result<Vec<u8>, String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .env("PATH", dbine_ai::env::search_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: no console window next to the app.
        cmd.creation_flags(0x0800_0000);
    }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => Ok(o.stdout),
        Ok(Ok(o)) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("timed out after {} s", limit.as_secs())),
    }
}

/// The current context's name and endpoint (`docker context inspect`).
async fn context(bin: &Path) -> Option<(String, String)> {
    let out = run(bin, &["context", "inspect"], PS_LIMIT).await.ok()?;
    let v: Value = serde_json::from_slice(&out).ok()?;
    let c = v.get(0)?;
    let name = c.get("Name")?.as_str()?.to_string();
    let host = c.pointer("/Endpoints/docker/Host")?.as_str()?.to_string();
    Some((name, host))
}

/// The running containers. Fails quietly (a debug line) when there's no
/// CLI or no daemon.
pub async fn running() -> Result<Running, Unavailable> {
    if SANDBOXED {
        tracing::debug!("docker detection: not available in the Flatpak sandbox");
        return Err(Unavailable::NotInstalled);
    }
    let Some((bin, cli)) = find_cli() else {
        tracing::debug!("docker detection: neither the docker nor the podman CLI was found");
        return Err(Unavailable::NotInstalled);
    };
    let ps = run(&bin, &["ps", "-q", "--no-trunc"], PS_LIMIT);
    let (ps, ctx) = if cli == "docker" {
        let (ps, ctx) = tokio::join!(ps, context(&bin));
        (ps, ctx)
    } else {
        (ps.await, None)
    };
    let ids = match ps {
        Ok(out) => String::from_utf8_lossy(&out)
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Err(e) => {
            tracing::debug!("docker detection: `{cli} ps` failed: {e}");
            return Err(Unavailable::NotRunning);
        }
    };
    let (label, remote) = match &ctx {
        Some((name, host)) => (format!("{cli} · {name}"), docker::remote_host(host)),
        None => (cli.to_string(), None),
    };
    if ids.is_empty() {
        return Ok(Running {
            containers: Vec::new(),
            label,
            remote,
        });
    }
    let mut args = vec!["container", "inspect"];
    args.extend(ids.iter().map(String::as_str));
    let out = run(&bin, &args, INSPECT_LIMIT).await.map_err(|e| {
        tracing::debug!("docker detection: `{cli} container inspect` failed: {e}");
        Unavailable::NotRunning
    })?;
    let containers = docker::parse_inspect(&String::from_utf8_lossy(&out));
    tracing::debug!(
        "docker detection: {} running containers via {label}",
        containers.len()
    );
    Ok(Running {
        containers,
        label,
        remote,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the machine's own Docker: lists the running containers and
    /// recognizes the test ones (`dbine-test-*`). Only reads.
    /// `cargo test -p dbine --lib -- --ignored docker_live --nocapture`
    #[tokio::test]
    #[ignore]
    async fn docker_live_detection_reads_the_test_containers() {
        let r = running().await.expect("docker running");
        let found = docker::candidates(&r.containers, r.remote.as_deref());
        let test: Vec<_> = found
            .iter()
            .filter(|c| c.name.starts_with("dbine-test-"))
            .collect();
        for c in &test {
            println!(
                "{} -> {} {}:{} user={:?} password={}",
                c.name,
                c.config.driver,
                c.config.host,
                c.config.port,
                c.config.username,
                c.config.password.is_some()
            );
        }
        assert!(
            !test.is_empty(),
            "no dbine-test-* database found via {}",
            r.label
        );
        for c in &test {
            assert!(c.config.port > 0, "{}", c.name);
            assert_eq!(c.folder, vec![docker::FOLDER.to_string()]);
        }
        // The usual test servers, when they're up.
        let want = [
            ("dbine-test-postgres", "postgres"),
            ("dbine-test-mysql", "mysql"),
            ("dbine-test-mariadb", "mariadb"),
            ("dbine-test-sqlserver", "sqlserver"),
            ("dbine-test-mongodb", "mongodb"),
            ("dbine-test-clickhouse", "clickhouse"),
            ("dbine-test-oracle", "oracle"),
        ];
        for (name, driver) in want {
            if r.containers.iter().any(|c| c.name == name && c.running) {
                let c = test
                    .iter()
                    .find(|c| c.name == name)
                    .unwrap_or_else(|| panic!("{name} not recognized"));
                assert_eq!(c.config.driver, driver, "{name}");
                // The connection as it would be imported (its TLS included)
                // logs in: it only reads the server's version.
                let mut cfg = c.config.clone();
                let info = crate::state::driver_info(driver).unwrap();
                docker::set_local_tls(&mut cfg, &info.fields, c.local_tls.unwrap());
                let d = dbine_drivers::find(driver).unwrap();
                let db = (!cfg.database.is_empty()).then_some(cfg.database.as_str());
                let mut session = d
                    .connect(&cfg, db)
                    .await
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                let v = session.server_version().await.unwrap_or_default();
                println!("{name}: connected ({v})");
            }
        }
    }
}
