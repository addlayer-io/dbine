//! Settings › MCP › Install: DBine's entry written into an MCP client's own
//! configuration file (docs/mcp.md), with the same settings the
//! copy-and-paste snippets give (web/src/api/mcp.ts, `mcpSnippets`).
//!
//! - Claude Code: its `claude mcp add --scope user` when the CLI is found;
//!   otherwise its user-scope file, `~/.claude.json` (`mcpServers`).
//! - Claude Desktop: `claude_desktop_config.json` in its folder of the
//!   system's app data. It only starts local servers by command, so the
//!   entry runs the `mcp-remote` bridge, as the snippet does.
//! - Cursor: `~/.cursor/mcp.json`.
//! - Codex: `config.toml` in `$CODEX_HOME` (default `~/.codex`),
//!   `[mcp_servers.dbine]`.
//!
//! The paths are fixed here, never taken from the UI. A file is parsed and
//! only the `dbine` entry changes: every other server and setting stays,
//! TOML keeps its comments and layout, JSON its key order and indentation.
//! The previous file is copied to `<file>.bak` first; the new one is
//! written whole and renamed over the old one, readable by its owner only
//! (it holds the token). A file that can't be parsed is never written.

use super::{load_clients, verify_token, Inner};
use crate::error::{CommandError, CommandResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The entry's name in every client.
pub const ENTRY: &str = "dbine";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    /// Claude Code.
    Claude,
    ClaudeDesktop,
    Cursor,
    Codex,
}

pub const TARGETS: [Target; 4] = [
    Target::Claude,
    Target::ClaudeDesktop,
    Target::Cursor,
    Target::Codex,
];

impl Target {
    /// Its name, as a new DBine client for it is called.
    pub fn label(self) -> &'static str {
        match self {
            Target::Claude => "Claude Code",
            Target::ClaudeDesktop => "Claude Desktop",
            Target::Cursor => "Cursor",
            Target::Codex => "Codex",
        }
    }

    fn toml(self) -> bool {
        self == Target::Codex
    }
}

/// Where this user's files are. Read from the environment; tests make their own.
#[derive(Debug, Clone)]
pub struct Places {
    pub home: PathBuf,
    /// The system's per-user app data: `~/Library/Application Support`,
    /// `%APPDATA%`, `$XDG_CONFIG_HOME` or `~/.config`.
    pub app_data: PathBuf,
    /// `$CODEX_HOME`, or `~/.codex`.
    pub codex: PathBuf,
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

impl Places {
    pub fn from_env() -> Option<Self> {
        let home = env_dir("HOME").or_else(|| env_dir("USERPROFILE"))?;
        let app_data = if cfg!(target_os = "macos") {
            home.join("Library").join("Application Support")
        } else if cfg!(windows) {
            env_dir("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"))
        } else {
            env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"))
        };
        let codex = env_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
        Some(Self {
            home,
            app_data,
            codex,
        })
    }

    /// The client's configuration file.
    pub fn file(&self, t: Target) -> PathBuf {
        match t {
            Target::Claude => self.home.join(".claude.json"),
            Target::ClaudeDesktop => self
                .app_data
                .join("Claude")
                .join("claude_desktop_config.json"),
            Target::Cursor => self.home.join(".cursor").join("mcp.json"),
            Target::Codex => self.codex.join("config.toml"),
        }
    }

    /// Whether the client is on this computer: its folder (or file) exists.
    pub fn detected(&self, t: Target) -> bool {
        match t {
            Target::Claude => self.home.join(".claude").is_dir() || self.file(t).is_file(),
            Target::ClaudeDesktop => self.app_data.join("Claude").is_dir(),
            Target::Cursor => self.home.join(".cursor").is_dir(),
            Target::Codex => self.codex.is_dir(),
        }
    }
}

// -- the entry ------------------------------------------------------------------------

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// DBine's entry in a JSON client, as the snippets write it.
fn json_entry(t: Target, url: &str, token: &str) -> Value {
    match t {
        Target::Claude => {
            json!({ "type": "http", "url": url, "headers": { "Authorization": bearer(token) } })
        }
        Target::Cursor => json!({ "url": url, "headers": { "Authorization": bearer(token) } }),
        Target::ClaudeDesktop => json!({
            "command": "npx",
            "args": ["-y", "mcp-remote", url, "--header", "Authorization:${DBINE_AUTH}"],
            "env": { "DBINE_AUTH": bearer(token) },
        }),
        Target::Codex => Value::Null,
    }
}

/// DBine's table in Codex's config.toml.
fn toml_entry(url: &str, token: &str) -> toml_edit::Table {
    let mut t = toml_edit::Table::new();
    t.insert("url", toml_edit::value(url));
    let mut headers = toml_edit::InlineTable::new();
    headers.insert("Authorization", bearer(token).into());
    t.insert("http_headers", toml_edit::value(headers));
    t
}

/// The entry found in a file: its URL and token, and whether it is exactly
/// what DBine writes for them.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub url: String,
    pub token: String,
    pub exact: bool,
}

fn strip_bearer(s: &str) -> String {
    s.strip_prefix("Bearer ").unwrap_or(s).trim().to_string()
}

fn json_found(t: Target, e: &Value) -> Found {
    let (url, token) = match t {
        Target::ClaudeDesktop => (
            e["args"]
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .find(|s| s.starts_with("http"))
                })
                .unwrap_or_default()
                .to_string(),
            strip_bearer(e["env"]["DBINE_AUTH"].as_str().unwrap_or_default()),
        ),
        _ => (
            e["url"].as_str().unwrap_or_default().to_string(),
            strip_bearer(e["headers"]["Authorization"].as_str().unwrap_or_default()),
        ),
    };
    let exact = *e == json_entry(t, &url, &token);
    Found { url, token, exact }
}

// -- reading and editing the text -----------------------------------------------------

fn parse_json(path: &Path, text: &str) -> Result<serde_json::Map<String, Value>, String> {
    if text.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(o)) => Ok(o),
        Ok(_) => Err(format!(
            "{} no es un objeto JSON: DBine no lo modifica",
            path.display()
        )),
        Err(e) => Err(format!(
            "{} no es JSON válido ({e}): DBine no lo modifica",
            path.display()
        )),
    }
}

fn parse_toml(path: &Path, text: &str) -> Result<toml_edit::DocumentMut, String> {
    text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        format!(
            "{} no es TOML válido ({}): DBine no lo modifica",
            path.display(),
            e.message()
        )
    })
}

fn not_a_table(path: &Path, key: &str) -> String {
    format!(
        "en {}, «{key}» no es una tabla de servidores: DBine no lo modifica",
        path.display()
    )
}

/// DBine's entry in the file's text, if any. `Err`: the file can't be parsed.
pub fn entry_in(t: Target, path: &Path, text: &str) -> Result<Option<Found>, String> {
    if t.toml() {
        let doc = parse_toml(path, text)?;
        let Some(servers) = doc.get("mcp_servers") else {
            return Ok(None);
        };
        let servers = servers
            .as_table_like()
            .ok_or_else(|| not_a_table(path, "mcp_servers"))?;
        let Some(e) = servers.get(ENTRY).and_then(|e| e.as_table_like()) else {
            return Ok(None);
        };
        let url = e
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let token = strip_bearer(
            e.get("http_headers")
                .and_then(|h| h.as_table_like())
                .and_then(|h| h.get("Authorization"))
                .and_then(|v| v.as_str())
                .unwrap_or_default(),
        );
        let keys: Vec<&str> = e.iter().map(|(k, _)| k).collect();
        let headers = e
            .get("http_headers")
            .and_then(|h| h.as_table_like())
            .map(|h| h.len())
            .unwrap_or(0);
        let exact = keys.len() == 2 && headers == 1 && !url.is_empty() && !token.is_empty();
        return Ok(Some(Found { url, token, exact }));
    }
    let root = parse_json(path, text)?;
    match root.get("mcpServers") {
        None => Ok(None),
        Some(Value::Object(servers)) => Ok(servers.get(ENTRY).map(|e| json_found(t, e))),
        Some(_) => Err(not_a_table(path, "mcpServers")),
    }
}

/// The indentation the JSON file uses (two spaces when it has none).
fn json_indent(text: &str) -> String {
    text.lines()
        .skip(1)
        .map(|l| {
            l.chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect::<String>()
        })
        .find(|i| !i.is_empty())
        .unwrap_or_else(|| "  ".into())
}

fn json_text(root: &serde_json::Map<String, Value>, original: &str) -> String {
    use serde::Serialize as _;
    let indent = json_indent(original);
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
    root.serialize(&mut ser).expect("a JSON map serializes");
    let mut s = String::from_utf8(out).expect("serde_json writes UTF-8");
    if original.is_empty() || original.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// The file's text with DBine's entry set to `url` and `token`; `text` is
/// `None` for a file that doesn't exist yet.
pub fn merged(
    t: Target,
    path: &Path,
    text: Option<&str>,
    url: &str,
    token: &str,
) -> Result<String, String> {
    let text = text.unwrap_or("");
    if t.toml() {
        let mut doc = parse_toml(path, text)?;
        let root = doc.as_table_mut();
        if !root.contains_key("mcp_servers") {
            let mut servers = toml_edit::Table::new();
            servers.set_implicit(true);
            root.insert("mcp_servers", toml_edit::Item::Table(servers));
        }
        let entry = toml_entry(url, token);
        match root.get_mut("mcp_servers") {
            Some(toml_edit::Item::Table(servers)) => {
                let mut entry = entry;
                // In the old one's place in the file.
                if let Some(pos) = servers
                    .get(ENTRY)
                    .and_then(|e| e.as_table())
                    .and_then(|e| e.position())
                {
                    entry.set_position(Some(pos));
                }
                servers.insert(ENTRY, toml_edit::Item::Table(entry));
            }
            Some(toml_edit::Item::Value(toml_edit::Value::InlineTable(servers))) => {
                servers.insert(
                    ENTRY,
                    toml_edit::Value::InlineTable(entry.into_inline_table()),
                );
            }
            _ => return Err(not_a_table(path, "mcp_servers")),
        }
        return Ok(doc.to_string());
    }
    let mut root = parse_json(path, text)?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Value::Object(servers) = servers else {
        return Err(not_a_table(path, "mcpServers"));
    };
    servers.insert(ENTRY.into(), json_entry(t, url, token));
    Ok(json_text(&root, text))
}

/// The file's text without DBine's entry; `None` when it has none. In
/// TOML, comment lines right above `[mcp_servers.dbine]` belong to it and
/// go with it.
pub fn removed(t: Target, path: &Path, text: &str) -> Result<Option<String>, String> {
    if t.toml() {
        let mut doc = parse_toml(path, text)?;
        let Some(servers) = doc.get_mut("mcp_servers") else {
            return Ok(None);
        };
        let servers = servers
            .as_table_like_mut()
            .ok_or_else(|| not_a_table(path, "mcp_servers"))?;
        return Ok(servers.remove(ENTRY).map(|_| doc.to_string()));
    }
    let mut root = parse_json(path, text)?;
    let Some(servers) = root.get_mut("mcpServers") else {
        return Ok(None);
    };
    let Value::Object(servers) = servers else {
        return Err(not_a_table(path, "mcpServers"));
    };
    if servers.shift_remove(ENTRY).is_none() {
        return Ok(None);
    }
    Ok(Some(json_text(&root, text)))
}

// -- files ----------------------------------------------------------------------------

/// The file's text; `None` when it doesn't exist.
fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("no se pudo leer {}: {e}", path.display())),
    }
}

/// Owner only (it holds the token).
#[cfg(unix)]
fn private(path: &Path, from: Option<u32>) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = from.map(|m| m & 0o700).unwrap_or(0o600) | 0o600;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Write `text` to `path`: the old file to `<file>.bak` first, then the new
/// one whole, renamed over it. A link is followed: the file it points to
/// changes.
pub fn write(path: &Path, text: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("no se pudo escribir {}: {e}", path.display());
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let existing = std::fs::metadata(&real).ok();
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        existing.as_ref().map(|m| m.permissions().mode())
    };
    if existing.is_some() {
        let bak = real.with_file_name(format!("{name}.bak"));
        std::fs::copy(&real, &bak).map_err(fail)?;
        #[cfg(unix)]
        private(&bak, mode).map_err(fail)?;
    } else if let Some(dir) = real.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let tmp = real.with_file_name(format!(".{name}.dbine-{}", uuid::Uuid::new_v4()));
    let written = (|| {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        std::io::Write::write_all(&mut f, text.as_bytes())?;
        f.sync_all()?;
        #[cfg(unix)]
        private(&tmp, mode)?;
        std::fs::rename(&tmp, &real)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(fail)
}

// -- status ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    /// The client isn't on this computer (and its file has no entry).
    NotDetected,
    NotInstalled,
    /// The entry is DBine's current URL and a token of one of its clients.
    Installed,
    /// The entry has another port, a revoked token or another shape.
    Outdated,
    /// The file can't be parsed: nothing is written to it.
    Malformed,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClientSetup {
    pub target: Target,
    pub label: &'static str,
    /// The client's configuration file.
    pub path: String,
    pub state: SetupState,
    /// Why the file can't be used (state `malformed`).
    pub error: Option<String>,
    /// The DBine client the entry's token belongs to.
    pub client: Option<String>,
}

/// The DBine client a token belongs to.
fn owner(inner: &Inner, token: &str) -> Option<String> {
    if token.is_empty() {
        return None;
    }
    load_clients(&inner.state)
        .into_iter()
        .find(|c| verify_token(token, &c.token_hash))
        .map(|c| c.name)
}

pub fn setup_of(inner: &Inner, places: &Places, t: Target, url: &str) -> ClientSetup {
    let path = places.file(t);
    let mut out = ClientSetup {
        target: t,
        label: t.label(),
        path: path.display().to_string(),
        state: SetupState::NotInstalled,
        error: None,
        client: None,
    };
    let found = read(&path).and_then(|text| match text {
        Some(text) => entry_in(t, &path, &text),
        None => Ok(None),
    });
    match found {
        Err(e) => {
            out.state = SetupState::Malformed;
            out.error = Some(e);
        }
        Ok(None) if !places.detected(t) => out.state = SetupState::NotDetected,
        Ok(None) => {}
        Ok(Some(f)) => {
            out.client = owner(inner, &f.token);
            out.state = if f.exact && f.url == url && out.client.is_some() {
                SetupState::Installed
            } else {
                SetupState::Outdated
            };
        }
    }
    out
}

// -- installing -----------------------------------------------------------------------

/// A name for a new DBine client no other has: "Cursor", "Cursor (2)"…
fn free_name(inner: &Inner, t: Target) -> String {
    let taken: Vec<String> = load_clients(&inner.state)
        .into_iter()
        .map(|c| c.name.to_lowercase())
        .collect();
    let base = t.label().to_string();
    (1..)
        .map(|n| match n {
            1 => base.clone(),
            n => format!("{base} ({n})"),
        })
        .find(|n| !taken.contains(&n.to_lowercase()))
        .expect("some name is free")
}

/// Which token the entry gets: the one given (it must be a DBine client's),
/// else the one the file already has while it's valid, else a new client's.
enum Token {
    Given(String),
    Kept(String),
    /// A new client with this name gets one.
    New(String),
}

fn token_for(
    inner: &Inner,
    places: &Places,
    t: Target,
    given: Option<&str>,
) -> CommandResult<Token> {
    if let Some(token) = given {
        if owner(inner, token).is_none() {
            return Err(CommandError::BadRequest(
                "ese token no es de ningún cliente de DBine".into(),
            ));
        }
        return Ok(Token::Given(token.to_string()));
    }
    let path = places.file(t);
    let found = read(&path)
        .and_then(|text| match text {
            Some(text) => entry_in(t, &path, &text),
            None => Ok(None),
        })
        .map_err(CommandError::BadRequest)?;
    Ok(match found {
        Some(f) if owner(inner, &f.token).is_some() => Token::Kept(f.token),
        _ => Token::New(free_name(inner, t)),
    })
}

/// What the confirmation shows: where, how, and the entry (token hidden).
#[derive(Debug, Clone, Serialize)]
pub struct SetupPreview {
    pub target: Target,
    pub path: String,
    /// `create` (no file yet), `add` (the file has no entry) or `update`.
    pub action: &'static str,
    /// The entry as it will be written, with the token cut.
    pub content: String,
    /// The command DBine runs instead of editing the file (Claude Code).
    pub command: Option<String>,
    /// A new DBine client with this name is created for it.
    pub new_client: Option<String>,
    /// The token's owner when one is reused or given.
    pub client: Option<String>,
}

/// The token as the preview shows it.
fn masked(token: &str) -> String {
    let head: String = token.chars().take(10).collect();
    format!("{head}…")
}

fn shown_entry(t: Target, url: &str, token: &str) -> String {
    if t.toml() {
        let mut doc = toml_edit::DocumentMut::new();
        let mut servers = toml_edit::Table::new();
        servers.set_implicit(true);
        servers.insert(ENTRY, toml_edit::Item::Table(toml_entry(url, token)));
        doc.insert("mcp_servers", toml_edit::Item::Table(servers));
        return doc.to_string().trim_end().to_string();
    }
    serde_json::to_string_pretty(&json!({ "mcpServers": { ENTRY: json_entry(t, url, token) } }))
        .unwrap_or_default()
}

fn claude_args(url: &str, token: &str) -> Vec<String> {
    [
        "mcp",
        "add",
        "--scope",
        "user",
        "--transport",
        "http",
        ENTRY,
        url,
        "--header",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([format!("Authorization: {}", bearer(token))])
    .collect()
}

pub fn preview(
    inner: &Inner,
    places: &Places,
    t: Target,
    url: &str,
    given: Option<&str>,
    cli: bool,
) -> CommandResult<SetupPreview> {
    let path = places.file(t);
    let text = read(&path).map_err(CommandError::BadRequest)?;
    let action = match &text {
        None => "create",
        Some(text) => match entry_in(t, &path, text).map_err(CommandError::BadRequest)? {
            Some(_) => "update",
            None => "add",
        },
    };
    let (shown, new_client, client) = match token_for(inner, places, t, given)? {
        Token::Given(tk) | Token::Kept(tk) => (masked(&tk), None, owner(inner, &tk)),
        Token::New(name) => ("dbine_…".to_string(), Some(name), None),
    };
    let command = (t == Target::Claude && cli).then(|| {
        let mut parts = vec!["claude".to_string()];
        for a in claude_args(url, &shown) {
            parts.push(if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a
            });
        }
        parts.join(" ")
    });
    Ok(SetupPreview {
        target: t,
        path: path.display().to_string(),
        action,
        content: shown_entry(t, url, &shown),
        command,
        new_client,
        client,
    })
}

/// Set DBine's entry in the client's file. Returns the new client's name
/// when one was created for it.
pub fn install_file(
    inner: &Inner,
    places: &Places,
    t: Target,
    url: &str,
    given: Option<&str>,
) -> CommandResult<Option<String>> {
    let path = places.file(t);
    let text = read(&path).map_err(CommandError::BadRequest)?;
    // Parse before a client is created: a bad file changes nothing.
    if let Some(text) = &text {
        entry_in(t, &path, text).map_err(CommandError::BadRequest)?;
    }
    let (token, created) = resolve(inner, places, t, given)?;
    let new = merged(t, &path, text.as_deref(), url, &token).map_err(CommandError::BadRequest)?;
    write(&path, &new).map_err(CommandError::BadRequest)?;
    Ok(created)
}

/// The token to write, creating the client when it needs a new one.
fn resolve(
    inner: &Inner,
    places: &Places,
    t: Target,
    given: Option<&str>,
) -> CommandResult<(String, Option<String>)> {
    Ok(match token_for(inner, places, t, given)? {
        Token::Given(tk) | Token::Kept(tk) => (tk, None),
        Token::New(name) => {
            let (c, tk) = inner.create_client(&name)?;
            (tk, Some(c.name))
        }
    })
}

/// Take DBine's entry out of the client's file. `false`: it had none.
pub fn remove_file(places: &Places, t: Target) -> CommandResult<bool> {
    let path = places.file(t);
    let Some(text) = read(&path).map_err(CommandError::BadRequest)? else {
        return Ok(false);
    };
    match removed(t, &path, &text).map_err(CommandError::BadRequest)? {
        Some(new) => {
            write(&path, &new).map_err(CommandError::BadRequest)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

// -- Claude Code's CLI ----------------------------------------------------------------

/// Claude Code's `claude`, and the `PATH` to run it with (an app started
/// from the desktop doesn't get the terminal's: the login shell's is read).
pub struct Cli {
    pub bin: PathBuf,
    pub path: Option<std::ffi::OsString>,
}

#[cfg(unix)]
async fn login_path() -> Option<std::ffi::OsString> {
    let cmd = crate::secret_sources::exec::shell_command("printf '%s' \"$PATH\"");
    crate::secret_sources::exec::run(cmd, std::time::Duration::from_secs(10))
        .await
        .ok()
        .filter(|p| !p.is_empty())
        .map(Into::into)
}

#[cfg(windows)]
async fn login_path() -> Option<std::ffi::OsString> {
    None
}

pub async fn find_cli(places: &Places) -> Option<Cli> {
    let shell = login_path().await;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in [shell.clone(), std::env::var_os("PATH")]
        .into_iter()
        .flatten()
    {
        dirs.extend(std::env::split_paths(&p));
    }
    // Where its installers put it.
    dirs.push(places.home.join(".claude").join("local"));
    dirs.push(places.home.join(".local").join("bin"));
    if cfg!(windows) {
        dirs.push(places.app_data.join("npm"));
    } else {
        dirs.push("/opt/homebrew/bin".into());
        dirs.push("/usr/local/bin".into());
    }
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    let bin = dirs
        .iter()
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())?;
    Some(Cli { bin, path: shell })
}

async fn run_cli(cli: &Cli, args: &[String]) -> Result<String, String> {
    use crate::secret_sources::exec::{run, Failure};
    let mut cmd = tokio::process::Command::new(&cli.bin);
    cmd.args(args);
    if let Some(p) = &cli.path {
        cmd.env("PATH", p);
    }
    run(cmd, std::time::Duration::from_secs(60))
        .await
        .map_err(|f| match f {
            Failure::Spawn(e) => format!("no se pudo ejecutar claude: {e}"),
            Failure::Timeout(_) => "claude no terminó a tiempo".into(),
            Failure::Exit { stderr, .. } => format!("claude falló: {stderr}"),
            Failure::TooLong | Failure::NotText => "claude falló".into(),
        })
}

/// Install with Claude Code's own command (user scope).
pub async fn install_cli(
    inner: &Inner,
    places: &Places,
    cli: &Cli,
    url: &str,
    given: Option<&str>,
) -> CommandResult<Option<String>> {
    let (token, created) = resolve(inner, places, Target::Claude, given)?;
    // `add` refuses a name that exists: the old entry goes first.
    let _ = run_cli(cli, &remove_args()).await;
    run_cli(cli, &claude_args(url, &token))
        .await
        .map_err(CommandError::BadRequest)?;
    Ok(created)
}

fn remove_args() -> Vec<String> {
    ["mcp", "remove", "--scope", "user", ENTRY]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub async fn remove_cli(cli: &Cli) -> CommandResult<()> {
    run_cli(cli, &remove_args())
        .await
        .map(|_| ())
        .map_err(CommandError::BadRequest)
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
