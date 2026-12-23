//! Port forwards run by a cloud tool (docs/networking.md): AWS Systems
//! Manager Session Manager (`aws ssm start-session`) and Kubernetes
//! (`kubectl port-forward`). Like the SSH tunnel (tunnels.rs), the driver
//! gets 127.0.0.1 and a local port, so every engine that connects over the
//! network works through them without knowing about it. Here the port is
//! forwarded by a child process: DBine picks a free local port, starts the
//! tool on it, waits until the tool says the port is open, keeps the process
//! with the connection and stops it by its own PID (with what it started,
//! such as the Session Manager plugin) when the connection closes, when it's
//! edited, or when the app quits.
//!
//! The settings are the connection's options: `ssm.enabled`, `ssm.target`,
//! `ssm.profile`, `ssm.region`; `k8s.enabled`, `k8s.context`,
//! `k8s.namespace`, `k8s.kind`, `k8s.name`, `k8s.port`. None is a secret:
//! the tools sign in with the user's own AWS profile or kubeconfig, and
//! nothing secret goes on a command line or in the child's environment.

use crate::error::{CommandError, CommandResult};
use crate::secret_sources::cloud_auth;
use dbine_driver::ConnectionConfig;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "forwards_registry.rs"]
pub mod registry;

/// The SSM document that forwards to a port of the managed node itself.
pub const SSM_LOCAL_DOC: &str = "AWS-StartPortForwardingSession";
/// The SSM document that forwards, through the node, to another host.
pub const SSM_REMOTE_DOC: &str = "AWS-StartPortForwardingSessionToRemoteHost";

/// How long the tool may take to open the port (an SSO profile's token
/// refresh, a cold cluster API).
const READY_LIMIT: Duration = Duration::from_secs(45);
/// What's kept of the tool's output, for the error when it fails.
const SAID_KEPT: usize = 4_000;
/// What's shown of it in an error.
const SAID_SHOWN: usize = 400;

pub fn ssm_enabled(cfg: &ConnectionConfig) -> bool {
    cfg.option("ssm.enabled") == Some("true")
}

pub fn k8s_enabled(cfg: &ConnectionConfig) -> bool {
    cfg.option("k8s.enabled") == Some("true")
}

/// The program that forwards.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Aws,
    Kubectl,
}

impl Tool {
    fn program(self) -> &'static str {
        match self {
            Tool::Aws => "aws",
            Tool::Kubectl => "kubectl",
        }
    }
}

/// What a Kubernetes port-forward points at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum K8sKind {
    Pod,
    Service,
    Deployment,
}

impl K8sKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "" | "service" | "svc" => Some(K8sKind::Service),
            "pod" => Some(K8sKind::Pod),
            "deployment" | "deploy" => Some(K8sKind::Deployment),
            _ => None,
        }
    }

    /// `kubectl port-forward`'s resource prefix.
    pub fn resource(self) -> &'static str {
        match self {
            K8sKind::Pod => "pod",
            K8sKind::Service => "service",
            K8sKind::Deployment => "deployment",
        }
    }

    /// `kubectl get`'s resource, to list them.
    pub fn plural(self) -> &'static str {
        match self {
            K8sKind::Pod => "pods",
            K8sKind::Service => "services",
            K8sKind::Deployment => "deployments",
        }
    }
}

/// A forward as a connection asks for it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Spec {
    Ssm {
        /// The managed node: `i-…`, `mi-…` (or an ECS target).
        target: String,
        profile: Option<String>,
        region: Option<String>,
        /// The database server when it isn't the node itself.
        host: Option<String>,
        port: u16,
    },
    K8s {
        context: Option<String>,
        namespace: Option<String>,
        kind: K8sKind,
        name: String,
        port: u16,
    },
}

/// `localhost`, `127.x.x.x`, `::1` or nothing: the managed node itself.
pub fn is_loopback(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    if h.is_empty() || h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    h.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// The SSM document for a database server: the node's own port when the
/// server is the node (loopback or blank), else forwarded to that host.
pub fn ssm_document(host: &str) -> &'static str {
    if is_loopback(host) {
        SSM_LOCAL_DOC
    } else {
        SSM_REMOTE_DOC
    }
}

fn bad(m: &str) -> CommandError {
    CommandError::BadRequest(m.to_string())
}

/// A value that goes as one argument of a tool: never empty, never an
/// option (a leading `-`), no control characters.
fn plain(v: &str) -> bool {
    !v.is_empty() && !v.starts_with('-') && !v.chars().any(char::is_control)
}

/// A Kubernetes object name (RFC 1123 subdomain) or namespace.
fn k8s_name(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 253
        && v.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        && v.starts_with(|c: char| c.is_ascii_alphanumeric())
        && v.ends_with(|c: char| c.is_ascii_alphanumeric())
}

fn opt(cfg: &ConnectionConfig, key: &str) -> Option<String> {
    cfg.option(key)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
}

impl Spec {
    /// The connection's forward, if it has one. `host` and `port` are the
    /// database server as the connection says it.
    pub fn of(cfg: &ConnectionConfig, host: &str, port: u16) -> CommandResult<Option<Spec>> {
        if ssm_enabled(cfg) {
            let target = opt(cfg, "ssm.target").ok_or_else(|| {
                bad("AWS SSM: falta el nodo administrado (el id de la instancia)")
            })?;
            if !plain(&target)
                || !target
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
            {
                return Err(bad(
                    "AWS SSM: el nodo administrado no es válido (por ejemplo i-0123456789abcdef0)",
                ));
            }
            let profile = opt(cfg, "ssm.profile");
            let region = opt(cfg, "ssm.region");
            if profile.as_deref().is_some_and(|p| !plain(p))
                || region.as_deref().is_some_and(|r| {
                    !plain(r) || !r.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
            {
                return Err(bad("AWS SSM: el perfil o la región no son válidos"));
            }
            let host = host.trim();
            let host = (ssm_document(host) == SSM_REMOTE_DOC).then(|| host.to_string());
            if host.as_deref().is_some_and(|h| !plain(h)) {
                return Err(bad("AWS SSM: el servidor de la base no es válido"));
            }
            return Ok(Some(Spec::Ssm {
                target,
                profile,
                region,
                host,
                port,
            }));
        }
        if k8s_enabled(cfg) {
            let kind = K8sKind::parse(cfg.option("k8s.kind").unwrap_or(""))
                .ok_or_else(|| bad("Kubernetes: el tipo de destino no es válido"))?;
            let name = opt(cfg, "k8s.name")
                .ok_or_else(|| bad("Kubernetes: falta el nombre del destino"))?;
            if !k8s_name(&name) {
                return Err(bad("Kubernetes: el nombre del destino no es válido"));
            }
            let namespace = opt(cfg, "k8s.namespace");
            if namespace.as_deref().is_some_and(|n| !k8s_name(n)) {
                return Err(bad("Kubernetes: el namespace no es válido"));
            }
            let context = opt(cfg, "k8s.context");
            if context.as_deref().is_some_and(|c| !plain(c)) {
                return Err(bad("Kubernetes: el contexto no es válido"));
            }
            let port = match opt(cfg, "k8s.port") {
                Some(p) => p
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or_else(|| bad("Kubernetes: el puerto remoto no es un número"))?,
                None => port,
            };
            if port == 0 {
                return Err(bad("Kubernetes: indicá el puerto remoto"));
            }
            return Ok(Some(Spec::K8s {
                context,
                namespace,
                kind,
                name,
                port,
            }));
        }
        Ok(None)
    }

    pub fn tool(&self) -> Tool {
        match self {
            Spec::Ssm { .. } => Tool::Aws,
            Spec::K8s { .. } => Tool::Kubectl,
        }
    }

    /// The SSM document it runs (None for Kubernetes).
    pub fn document(&self) -> Option<&'static str> {
        match self {
            Spec::Ssm { host: None, .. } => Some(SSM_LOCAL_DOC),
            Spec::Ssm { host: Some(_), .. } => Some(SSM_REMOTE_DOC),
            Spec::K8s { .. } => None,
        }
    }

    /// The tool's arguments, forwarding `local` (127.0.0.1) to the target.
    pub fn args(&self, local: u16) -> Vec<String> {
        match self {
            Spec::Ssm {
                target, host, port, ..
            } => {
                let mut params = serde_json::Map::new();
                if let Some(h) = host {
                    params.insert("host".into(), serde_json::json!([h]));
                }
                params.insert("portNumber".into(), serde_json::json!([port.to_string()]));
                params.insert(
                    "localPortNumber".into(),
                    serde_json::json!([local.to_string()]),
                );
                vec![
                    "ssm".into(),
                    "start-session".into(),
                    "--target".into(),
                    target.clone(),
                    "--document-name".into(),
                    self.document().unwrap_or(SSM_LOCAL_DOC).into(),
                    "--parameters".into(),
                    serde_json::Value::Object(params).to_string(),
                ]
            }
            Spec::K8s {
                context,
                namespace,
                kind,
                name,
                port,
            } => {
                let mut a = vec!["port-forward".to_string()];
                if let Some(c) = context {
                    a.push(format!("--context={c}"));
                }
                if let Some(n) = namespace {
                    a.push(format!("--namespace={n}"));
                }
                a.push("--address=127.0.0.1".into());
                a.push(format!("{}/{name}", kind.resource()));
                a.push(format!("{local}:{port}"));
                a
            }
        }
    }

    /// The child's environment on top of DBine's: the AWS profile and
    /// region (names, not credentials).
    pub fn envs(&self) -> Vec<(&'static str, String)> {
        match self {
            Spec::Ssm {
                profile, region, ..
            } => {
                let mut e = Vec::new();
                if let Some(p) = profile {
                    e.push(("AWS_PROFILE", p.clone()));
                }
                if let Some(r) = region {
                    e.push(("AWS_REGION", r.clone()));
                    e.push(("AWS_DEFAULT_REGION", r.clone()));
                }
                e
            }
            Spec::K8s { .. } => Vec::new(),
        }
    }
}

// ------------------------------------------------------------------ tools

/// Where a tool may also be, beyond `PATH` and the usual folders
/// (`cloud_auth::find_cli`): its own installer's folder.
fn extra_candidates(name: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    match name {
        "session-manager-plugin" => {
            if cfg!(windows) {
                out.push(PathBuf::from(
                    r"C:\Program Files\Amazon\SessionManagerPlugin\bin\session-manager-plugin.exe",
                ));
            } else {
                out.push(PathBuf::from(
                    "/usr/local/sessionmanagerplugin/bin/session-manager-plugin",
                ));
            }
        }
        "kubectl" => {
            if cfg!(windows) {
                out.push(PathBuf::from(
                    r"C:\Program Files\Docker\Docker\resources\bin\kubectl.exe",
                ));
            } else {
                out.push(PathBuf::from(
                    "/Applications/Docker.app/Contents/Resources/bin/kubectl",
                ));
                if let Some(h) = home {
                    out.push(h.join(".rd/bin/kubectl"));
                    out.push(h.join(".docker/bin/kubectl"));
                }
            }
        }
        _ => {}
    }
    out
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// A tool's program: on Windows only an `.exe` (a `.cmd` would go through
/// cmd.exe and its parsing of the arguments).
pub fn find(name: &str) -> Option<PathBuf> {
    let exe =
        |p: &Path| !cfg!(windows) || p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    cloud_auth::find_cli(name).filter(|p| exe(p)).or_else(|| {
        extra_candidates(name, home().as_deref())
            .into_iter()
            .find(|p| p.is_file() && exe(p))
    })
}

/// What's installed, for the form and for a clear error.
#[derive(serde::Serialize, Debug, Default, PartialEq)]
pub struct Installed {
    pub aws: bool,
    pub ssm_plugin: bool,
    pub kubectl: bool,
    /// The Flathub build: none of them can run.
    pub sandboxed: bool,
}

pub fn installed() -> Installed {
    Installed {
        aws: find("aws").is_some(),
        ssm_plugin: find("session-manager-plugin").is_some(),
        kubectl: find("kubectl").is_some(),
        sandboxed: cloud_auth::sandboxed(),
    }
}

const MISSING_AWS: &str = "Para conectarse por AWS SSM hace falta la CLI de AWS («aws»): instalala desde https://aws.amazon.com/cli/ y volvé a conectar.";
const MISSING_PLUGIN: &str = "Para conectarse por AWS SSM hace falta el plugin de Session Manager («session-manager-plugin»): instalalo desde https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html y volvé a conectar.";
const MISSING_KUBECTL: &str = "Para conectarse por Kubernetes hace falta kubectl: instalalo desde https://kubernetes.io/docs/tasks/tools/ y volvé a conectar.";

fn sandbox_message(tool: Tool) -> String {
    format!(
        "la versión de Flathub de DBine no puede ejecutar «{}»: el sandbox de Flatpak no tiene acceso a los programas del sistema. Usá la versión de DBine de dbine.com",
        tool.program()
    )
}

/// The tool's program, or what to install.
fn program_for(tool: Tool) -> CommandResult<PathBuf> {
    if cloud_auth::sandboxed() {
        return Err(CommandError::Connect(sandbox_message(tool)));
    }
    match tool {
        Tool::Aws => {
            let aws = find("aws").ok_or_else(|| CommandError::Connect(MISSING_AWS.into()))?;
            if find("session-manager-plugin").is_none() {
                return Err(CommandError::Connect(MISSING_PLUGIN.into()));
            }
            Ok(aws)
        }
        Tool::Kubectl => {
            find("kubectl").ok_or_else(|| CommandError::Connect(MISSING_KUBECTL.into()))
        }
    }
}

/// The child's `PATH`: DBine's, then the folders of the tools it found and
/// the usual install folders. An app opened from the Finder doesn't get the
/// shell's `PATH`, and `aws` has to find the Session Manager plugin, and
/// `kubectl` its sign-in plugins (`aws`, `gke-gcloud-auth-plugin`,
/// `kubelogin`).
pub fn child_path(current: Option<&std::ffi::OsStr>, found: &[PathBuf]) -> OsString {
    let mut dirs: Vec<PathBuf> = current
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    let mut more: Vec<PathBuf> = found
        .iter()
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect();
    if cfg!(windows) {
        more.extend(
            [
                r"C:\Program Files\Amazon\AWSCLIV2",
                r"C:\Program Files\Amazon\SessionManagerPlugin\bin",
            ]
            .map(PathBuf::from),
        );
    } else {
        more.extend(
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/usr/bin",
                "/bin",
                "/usr/local/sessionmanagerplugin/bin",
                "/opt/homebrew/share/google-cloud-sdk/bin",
            ]
            .map(PathBuf::from),
        );
        if let Some(h) = home() {
            more.push(h.join(".rd/bin"));
            more.push(h.join("google-cloud-sdk/bin"));
        }
    }
    for d in more {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| current.map(OsString::from).unwrap_or_default())
}

/// A free port on 127.0.0.1 for the tool to listen on.
pub fn free_port() -> CommandResult<u16> {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| CommandError::Connect(format!("no hay un puerto local libre: {e}")))?;
    l.local_addr()
        .map(|a| a.port())
        .map_err(|e| CommandError::Connect(format!("no hay un puerto local libre: {e}")))
}

/// Whether the tool's output line says the local port is open.
pub fn ready_line(tool: Tool, line: &str, local: u16) -> bool {
    let line = line.trim();
    match tool {
        // session-manager-plugin: `Port 54321 opened for sessionId …` then
        // `Waiting for connections...`.
        Tool::Aws => {
            line.starts_with(&format!("Port {local} opened for sessionId"))
                || line.eq_ignore_ascii_case("waiting for connections...")
        }
        // `Forwarding from 127.0.0.1:54321 -> 5432`.
        Tool::Kubectl => line.starts_with(&format!("Forwarding from 127.0.0.1:{local} ->")),
    }
}

/// A line that says an open forward no longer works (the process may stay).
fn broken_line(tool: Tool, line: &str) -> bool {
    match tool {
        Tool::Aws => false,
        Tool::Kubectl => line.contains("lost connection to pod"),
    }
}

/// The tool's output says another program took the port first.
fn port_taken(said: &str) -> bool {
    let s = said.to_ascii_lowercase();
    s.contains("address already in use") || s.contains("unable to listen on port")
}

/// The tool's failure, said plainly when it's a known one; its own words
/// follow.
pub fn explain(tool: Tool, said: &str) -> String {
    let s = said.to_ascii_lowercase();
    let why = match tool {
        Tool::Aws if s.contains("targetnotconnected") => Some(
            "el nodo administrado no está conectado a Systems Manager (revisá que el agente de SSM esté corriendo y que la instancia sea la correcta)",
        ),
        Tool::Aws if s.contains("accessdenied") || s.contains("not authorized") => Some(
            "tu usuario o rol de AWS no tiene permiso para abrir la sesión: hace falta ssm:StartSession sobre la instancia y el documento",
        ),
        Tool::Aws
            if s.contains("unable to locate credentials")
                || s.contains("expiredtoken")
                || s.contains("token has expired")
                || s.contains("sso session")
                || s.contains("could not be found") && s.contains("profile") =>
        {
            Some("no hay credenciales de AWS válidas para ese perfil (si usás SSO, iniciá sesión con «aws sso login»)")
        }
        Tool::Aws if s.contains("sessionmanagerplugin is not found") => Some(MISSING_PLUGIN),
        Tool::Aws if s.contains("invalidparameters") || s.contains("invaliddocument") => Some(
            "AWS rechazó el documento o sus parámetros: revisá el servidor y el puerto de la base",
        ),
        Tool::Kubectl if s.contains("context") && s.contains("does not exist") => {
            Some("ese contexto no existe en tu kubeconfig")
        }
        Tool::Kubectl if s.contains("notfound") || s.contains("not found") => {
            Some("el destino no existe en ese namespace")
        }
        Tool::Kubectl if s.contains("forbidden") => {
            Some("tu usuario de Kubernetes no tiene permiso para hacer port-forward a ese destino")
        }
        Tool::Kubectl if s.contains("does not have a named port") || s.contains("matching port") => {
            Some("el destino no expone ese puerto")
        }
        Tool::Kubectl if s.contains("unable to connect to the server") => {
            Some("no se pudo llegar al servidor de Kubernetes del contexto")
        }
        _ => None,
    };
    let said = crate::secret_sources::exec::first_lines(said, SAID_SHOWN);
    match (why, said.is_empty()) {
        (Some(w), true) => w.to_string(),
        (Some(w), false) => format!("{w}. Lo que dijo {}: {said}", tool.program()),
        (None, true) => format!("«{}» terminó sin abrir el puerto", tool.program()),
        (None, false) => format!("«{}» terminó sin abrir el puerto: {said}", tool.program()),
    }
}

// ---------------------------------------------------------------- forward

/// How a start failed.
#[derive(Debug)]
enum Failed {
    Spawn(String),
    /// The process ended before the port opened; what it said.
    Exited(String),
    /// It didn't open the port in time (killed); what it said.
    Timeout(String),
}

/// A running forward: the child's PID (it leads its own process group) and
/// the local port. Dropping it stops the process.
pub struct Forward {
    pid: u32,
    local_port: u16,
    tool: Tool,
    alive: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
    said: Arc<Mutex<String>>,
}

impl std::fmt::Debug for Forward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(stringify!(Forward))
            .field("pid", &self.pid)
            .field("local_port", &self.local_port)
            .field("tool", &self.tool)
            .finish()
    }
}

fn keep(said: &Mutex<String>, line: &str) {
    let mut kept = said.lock().unwrap();
    kept.push_str(line);
    kept.push('\n');
    if kept.len() > SAID_KEPT {
        let cut = kept.len() - SAID_KEPT;
        let cut = (cut..kept.len())
            .find(|i| kept.is_char_boundary(*i))
            .unwrap_or(0);
        kept.drain(..cut);
    }
}

impl Forward {
    /// Start the connection's forward on a free local port and wait until
    /// the tool says it's open.
    pub async fn open(spec: &Spec) -> CommandResult<Forward> {
        let tool = spec.tool();
        let program = program_for(tool)?;
        let mut found = vec![program.clone()];
        if tool == Tool::Aws {
            found.extend(find("session-manager-plugin"));
        }
        let path = child_path(std::env::var_os("PATH").as_deref(), &found);
        // A port taken between choosing it and the tool binding it: once more.
        for attempt in 0..2 {
            let local = free_port()?;
            let started = Self::start(
                &program,
                &spec.args(local),
                &spec.envs(),
                &path,
                tool,
                local,
                READY_LIMIT,
                registry::dir(),
            )
            .await;
            match started {
                Ok(f) => {
                    tracing::info!(
                        pid = f.pid,
                        port = local,
                        tool = tool.program(),
                        "port forward open"
                    );
                    return Ok(f);
                }
                Err(Failed::Exited(said)) if attempt == 0 && port_taken(&said) => continue,
                Err(Failed::Spawn(e)) => {
                    return Err(CommandError::Connect(format!(
                        "no se pudo ejecutar «{}»: {e}",
                        tool.program()
                    )))
                }
                Err(Failed::Exited(said)) => {
                    return Err(CommandError::Connect(explain(tool, &said)))
                }
                Err(Failed::Timeout(said)) => {
                    let said = crate::secret_sources::exec::first_lines(&said, SAID_SHOWN);
                    return Err(CommandError::Connect(if said.is_empty() {
                        format!(
                            "«{}» no abrió el puerto en {} s",
                            tool.program(),
                            READY_LIMIT.as_secs()
                        )
                    } else {
                        format!(
                            "«{}» no abrió el puerto en {} s: {said}",
                            tool.program(),
                            READY_LIMIT.as_secs()
                        )
                    }));
                }
            }
        }
        unreachable!("the loop returns")
    }

    /// Run `program args` and wait until it says `local` is open; on
    /// record in `registry` while it runs.
    #[allow(clippy::too_many_arguments)]
    async fn start(
        program: &Path,
        args: &[String],
        envs: &[(&'static str, String)],
        path: &std::ffi::OsStr,
        tool: Tool,
        local: u16,
        limit: Duration,
        registry: Option<&Path>,
    ) -> Result<Forward, Failed> {
        use tokio::io::AsyncBufReadExt;
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .envs(envs.iter().map(|(k, v)| (*k, v.as_str())))
            .env("PATH", path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd.spawn().map_err(|e| Failed::Spawn(e.to_string()))?;
        let pid = child.id().ok_or_else(|| Failed::Spawn("sin PID".into()))?;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(Failed::Spawn("sin salida".into()));
        };
        // On record until it ends: a DBine that crashes leaves it to the next
        // start to stop (registry.rs).
        let record = match registry {
            Some(dir) => {
                let (dir, program, args) = (
                    dir.to_path_buf(),
                    program.to_string_lossy().into_owned(),
                    args.to_vec(),
                );
                tokio::task::spawn_blocking(move || registry::record(&dir, pid, &program, &args))
                    .await
                    .ok()
                    .flatten()
            }
            None => None,
        };
        let said = Arc::new(Mutex::new(String::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let broken = Arc::new(AtomicBool::new(false));
        let (ready_tx, mut ready_rx) = tokio::sync::watch::channel(false);
        let ready_tx = Arc::new(ready_tx);
        let read = |stream: Box<dyn tokio::io::AsyncRead + Send + Unpin>| {
            let said = said.clone();
            let broken = broken.clone();
            let ready_tx = ready_tx.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    keep(&said, &line);
                    if ready_line(tool, &line, local) {
                        let _ = ready_tx.send(true);
                    } else if *ready_tx.borrow() && broken_line(tool, &line) {
                        tracing::warn!(pid, %line, "port forward lost its target");
                        broken.store(true, Ordering::SeqCst);
                    }
                }
            })
        };
        let out = read(Box::new(stdout));
        let err = read(Box::new(stderr));
        let (exit_tx, mut exit_rx) = tokio::sync::watch::channel(false);
        {
            let alive = alive.clone();
            let said = said.clone();
            let ready = ready_rx.clone();
            tokio::spawn(async move {
                let status = child.wait().await;
                // Its output, to the end, for the message.
                let _ = tokio::time::timeout(Duration::from_secs(2), async {
                    let _ = out.await;
                    let _ = err.await;
                })
                .await;
                alive.store(false, Ordering::SeqCst);
                if let Some(file) = &record {
                    registry::remove(file);
                }
                if *ready.borrow() {
                    let said = said.lock().unwrap().clone();
                    tracing::warn!(
                        pid,
                        ?status,
                        said = %crate::secret_sources::exec::first_lines(&said, SAID_SHOWN),
                        "port forward ended"
                    );
                }
                let _ = exit_tx.send(true);
            });
        }
        let forward = Forward {
            pid,
            local_port: local,
            tool,
            alive,
            broken,
            said,
        };
        enum Outcome {
            Ready,
            Ended,
            Late,
        }
        let outcome = tokio::select! {
            r = ready_rx.wait_for(|r| *r) => if r.is_ok() { Outcome::Ready } else { Outcome::Ended },
            _ = exit_rx.wait_for(|e| *e) => Outcome::Ended,
            _ = tokio::time::sleep(limit) => Outcome::Late,
        };
        match outcome {
            Outcome::Ready if forward.is_alive() => Ok(forward),
            // Its output closed or it ended (maybe right after saying ready).
            Outcome::Ready | Outcome::Ended => {
                let _ = exit_rx.wait_for(|e| *e).await;
                Err(Failed::Exited(forward.output()))
            }
            Outcome::Late => {
                let said = forward.output();
                forward.stop(Duration::from_secs(1));
                Err(Failed::Timeout(said))
            }
        }
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    #[cfg(test)]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The process runs and hasn't said its target went away.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && !self.broken.load(Ordering::SeqCst)
    }

    /// What the tool said so far.
    pub fn output(&self) -> String {
        self.said.lock().unwrap().trim().to_string()
    }

    /// Stop the process (and what it started) by its PID: a polite signal,
    /// then, after `grace`, a kill. With no grace the kill comes from a
    /// thread of its own, so the caller doesn't wait.
    pub fn stop(&self, grace: Duration) {
        if !self.alive.load(Ordering::SeqCst) {
            return;
        }
        let pid = self.pid;
        #[cfg(unix)]
        {
            signal_group(pid, SIGTERM);
            let alive = self.alive.clone();
            let finish = move || {
                let until = std::time::Instant::now() + grace.max(Duration::from_millis(1500));
                while alive.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(25));
                }
                // Not reaped yet while `alive`, so the group id is still its.
                if alive.load(Ordering::SeqCst) {
                    signal_group(pid, SIGKILL);
                }
            };
            if grace.is_zero() {
                std::thread::spawn(finish);
            } else {
                finish();
            }
        }
        #[cfg(windows)]
        {
            let _ = grace;
            use std::os::windows::process::CommandExt;
            // The whole tree: `aws` started the Session Manager plugin.
            let _ = std::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(0x0800_0000)
                .status();
        }
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.stop(Duration::ZERO);
    }
}

#[cfg(unix)]
const SIGTERM: i32 = 15;
#[cfg(unix)]
const SIGKILL: i32 = 9;

#[cfg(unix)]
fn signal_group(pid: u32, sig: i32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if let Ok(pid) = i32::try_from(pid) {
        if pid > 1 {
            // SAFETY: plain syscall; a negative pid names the process group
            // the child leads (`process_group(0)`), so what it started goes too.
            unsafe {
                kill(-pid, sig);
            }
        }
    }
}

// ------------------------------------------------------------ the form's lists

/// A `kubectl` listing for the form (contexts, namespaces, targets): its
/// lines, or its error.
async fn kubectl_lines(args: &[String]) -> CommandResult<Vec<String>> {
    let program = program_for(Tool::Kubectl)?;
    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(args).env(
        "PATH",
        child_path(
            std::env::var_os("PATH").as_deref(),
            std::slice::from_ref(&program),
        ),
    );
    match crate::secret_sources::exec::run_capped(cmd, Duration::from_secs(20), 1024 * 1024).await {
        Ok(out) => Ok(out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()),
        Err(crate::secret_sources::exec::Failure::Exit { stderr, .. }) => {
            Err(CommandError::BadRequest(explain(Tool::Kubectl, &stderr)))
        }
        Err(crate::secret_sources::exec::Failure::Timeout(d)) => Err(CommandError::BadRequest(
            format!("kubectl no respondió en {} s", d.as_secs()),
        )),
        Err(crate::secret_sources::exec::Failure::Spawn(e)) => Err(CommandError::BadRequest(
            format!("no se pudo ejecutar «{}»: {e}", Tool::Kubectl.program()),
        )),
        Err(_) => Err(CommandError::BadRequest(
            "la respuesta de kubectl no se pudo leer".into(),
        )),
    }
}

/// The kubeconfig's contexts and the current one.
pub async fn kube_contexts() -> CommandResult<(Vec<String>, Option<String>)> {
    let contexts = kubectl_lines(&[
        "config".into(),
        "get-contexts".into(),
        "-o".into(),
        "name".into(),
    ])
    .await?;
    // No current context is not an error.
    let current = kubectl_lines(&["config".into(), "current-context".into()])
        .await
        .ok()
        .and_then(|l| l.into_iter().next());
    Ok((contexts, current))
}

fn scope(context: &str, namespace: Option<&str>) -> CommandResult<Vec<String>> {
    let mut a = Vec::new();
    let context = context.trim();
    if !context.is_empty() {
        if !plain(context) {
            return Err(bad("Kubernetes: el contexto no es válido"));
        }
        a.push(format!("--context={context}"));
    }
    if let Some(n) = namespace.map(str::trim).filter(|n| !n.is_empty()) {
        if !k8s_name(n) {
            return Err(bad("Kubernetes: el namespace no es válido"));
        }
        a.push(format!("--namespace={n}"));
    }
    a.push("--request-timeout=15s".into());
    Ok(a)
}

/// `kind/name` lines without the kind.
fn names(lines: Vec<String>) -> Vec<String> {
    let mut v: Vec<String> = lines
        .into_iter()
        .map(|l| match l.split_once('/') {
            Some((_, n)) => n.to_string(),
            None => l,
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

pub async fn kube_namespaces(context: &str) -> CommandResult<Vec<String>> {
    let mut a = vec![
        "get".into(),
        "namespaces".into(),
        "-o".into(),
        "name".into(),
    ];
    a.extend(scope(context, None)?);
    Ok(names(kubectl_lines(&a).await?))
}

pub async fn kube_targets(
    context: &str,
    namespace: &str,
    kind: &str,
) -> CommandResult<Vec<String>> {
    let kind =
        K8sKind::parse(kind).ok_or_else(|| bad("Kubernetes: el tipo de destino no es válido"))?;
    let mut a = vec![
        "get".into(),
        kind.plural().into(),
        "-o".into(),
        "name".into(),
    ];
    a.extend(scope(context, Some(namespace))?);
    Ok(names(kubectl_lines(&a).await?))
}

#[cfg(test)]
#[path = "forwards_tests.rs"]
mod tests;
