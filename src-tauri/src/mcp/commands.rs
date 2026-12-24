//! Settings › MCP: the server switch, its port and default level, the
//! clients and their tokens, the activity log, and the answers to the
//! writes waiting for approval.

use super::activity::{ActivityEntry, Session};
use super::approvals::{ApprovalKind, ApprovalRequest, Decision};
use super::install::{self, ClientSetup, Places, SetupPreview, Target, TARGETS};
use super::{
    check_level, load_clients, load_config, save_config, McpLevel, McpRuntime, ResultFormat,
};
use crate::error::{CommandError, CommandResult};
use serde::{Deserialize, Serialize};
use tauri::State;

#[derive(Serialize)]
pub struct ClientView {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    /// "Approve all" is on: its writes run without asking until DBine
    /// closes (or the user removes it).
    pub approve_all: bool,
    /// The same for reads the engine can't enforce on the server: they
    /// run without asking (kept apart from writes).
    pub approve_all_reads: bool,
}

#[derive(Serialize)]
pub struct McpStatus {
    pub enabled: bool,
    pub port: u16,
    pub default_level: McpLevel,
    pub result_format: ResultFormat,
    /// Listening now.
    pub running: bool,
    /// Why it isn't running although it's on (the port is busy…).
    pub error: Option<String>,
    /// The endpoint clients use.
    pub url: String,
    pub clients: Vec<ClientView>,
}

/// The endpoint clients use.
fn server_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

fn status(rt: &McpRuntime) -> McpStatus {
    let state = &rt.inner.state;
    let cfg = load_config(state);
    let approve_all = rt.inner.approvals.approve_all_clients();
    McpStatus {
        enabled: cfg.enabled,
        port: cfg.port,
        default_level: cfg.default_level,
        result_format: cfg.result_format,
        running: rt.running_port().is_some(),
        error: rt.last_error(),
        url: server_url(cfg.port),
        clients: load_clients(state)
            .into_iter()
            .map(|c| ClientView {
                approve_all: approve_all.contains(&(c.id.clone(), ApprovalKind::Write)),
                approve_all_reads: approve_all.contains(&(c.id.clone(), ApprovalKind::Read)),
                id: c.id,
                name: c.name,
                created_at: c.created_at,
                last_used_at: c.last_used_at,
            })
            .collect(),
    }
}

#[tauri::command]
pub async fn mcp_status(rt: State<'_, McpRuntime>) -> CommandResult<McpStatus> {
    Ok(status(&rt))
}

#[derive(Deserialize)]
pub struct ConfigureArgs {
    pub enabled: bool,
    pub port: u16,
    pub default_level: McpLevel,
    /// Kept as it is when absent.
    #[serde(default)]
    pub result_format: Option<ResultFormat>,
}

/// Save the settings and start, stop or move the server to match. A busy
/// port doesn't fail the call: the status says so.
#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_configure(
    rt: State<'_, McpRuntime>,
    args: ConfigureArgs,
) -> CommandResult<McpStatus> {
    check_level(args.default_level)?;
    if args.port < 1024 {
        return Err(CommandError::BadRequest(
            "el puerto tiene que estar entre 1024 y 65535".into(),
        ));
    }
    let cfg = super::McpConfig {
        enabled: args.enabled,
        port: args.port,
        default_level: args.default_level,
        result_format: args
            .result_format
            .unwrap_or(load_config(&rt.inner.state).result_format),
    };
    save_config(&rt.inner.state, &cfg)?;
    rt.apply();
    Ok(status(&rt))
}

#[derive(Deserialize)]
pub struct CreateClientArgs {
    pub name: String,
}

#[derive(Serialize)]
pub struct CreatedClient {
    pub client: ClientView,
    /// Shown once: only its hash is kept.
    pub token: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_create_client(
    rt: State<'_, McpRuntime>,
    args: CreateClientArgs,
) -> CommandResult<CreatedClient> {
    let (c, token) = rt.inner.create_client(&args.name)?;
    Ok(CreatedClient {
        client: ClientView {
            id: c.id,
            name: c.name,
            created_at: c.created_at,
            last_used_at: c.last_used_at,
            approve_all: false,
            approve_all_reads: false,
        },
        token,
    })
}

#[derive(Deserialize)]
pub struct RevokeClientArgs {
    pub id: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_revoke_client(
    rt: State<'_, McpRuntime>,
    args: RevokeClientArgs,
) -> CommandResult<()> {
    rt.inner.revoke_client(&args.id)
}

#[derive(Deserialize)]
pub struct ActivityArgs {
    #[serde(default)]
    pub client: Option<String>,
    #[serde(default)]
    pub connection: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_activity(
    rt: State<'_, McpRuntime>,
    args: ActivityArgs,
) -> CommandResult<Vec<ActivityEntry>> {
    let client = args.client.filter(|c| !c.is_empty());
    let connection = args.connection.filter(|c| !c.is_empty());
    rt.inner
        .activity
        .list(
            client.as_deref(),
            connection.as_deref(),
            args.limit.unwrap_or(200),
        )
        .map_err(|e| CommandError::State(e.to_string()))
}

/// The agents' sessions, newest first (the same filters as the activity).
#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_sessions(
    rt: State<'_, McpRuntime>,
    args: ActivityArgs,
) -> CommandResult<Vec<Session>> {
    let client = args.client.filter(|c| !c.is_empty());
    let connection = args.connection.filter(|c| !c.is_empty());
    rt.inner
        .activity
        .sessions(
            client.as_deref(),
            connection.as_deref(),
            args.limit.unwrap_or(50),
        )
        .map_err(|e| CommandError::State(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCallsArgs {
    pub client: String,
    pub first_id: i64,
    pub last_id: i64,
}

/// A session's calls, oldest first, with their whole queries: what its
/// notebook is made of.
#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_session_calls(
    rt: State<'_, McpRuntime>,
    args: SessionCallsArgs,
) -> CommandResult<Vec<ActivityEntry>> {
    rt.inner
        .activity
        .calls(&args.client, args.first_id, args.last_id)
        .map_err(|e| CommandError::State(e.to_string()))
}

/// The writes waiting for the user's answer (the UI also gets them as the
/// `mcp-approvals` event).
#[tauri::command]
pub async fn mcp_pending_approvals(
    rt: State<'_, McpRuntime>,
) -> CommandResult<Vec<ApprovalRequest>> {
    Ok(rt.inner.approvals.pending())
}

#[derive(Deserialize)]
pub struct AnswerArgs {
    pub id: String,
    pub decision: Decision,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_answer_approval(rt: State<'_, McpRuntime>, args: AnswerArgs) -> CommandResult<()> {
    rt.inner
        .approvals
        .answer(&args.id, args.decision)
        .map_err(CommandError::BadRequest)
}

#[derive(Deserialize)]
pub struct ClearApproveAllArgs {
    pub client_id: String,
    /// Only writes or only reads; absent, both.
    #[serde(default)]
    pub kind: Option<ApprovalKind>,
}

/// Ask again before each write (or read) of this client.
#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_clear_approve_all(
    rt: State<'_, McpRuntime>,
    args: ClearApproveAllArgs,
) -> CommandResult<McpStatus> {
    rt.inner
        .approvals
        .clear_approve_all(&args.client_id, args.kind);
    Ok(status(&rt))
}

// -- installing in the clients (install.rs) ---------------------------------------------

fn places() -> CommandResult<Places> {
    Places::from_env()
        .ok_or_else(|| CommandError::BadRequest("no se encontró la carpeta del usuario".into()))
}

fn setups(rt: &McpRuntime, places: &Places) -> Vec<ClientSetup> {
    let url = server_url(load_config(&rt.inner.state).port);
    TARGETS
        .iter()
        .map(|t| install::setup_of(&rt.inner, places, *t, &url))
        .collect()
}

/// Whether each client is on this computer and has DBine's entry, current or not.
#[tauri::command]
pub async fn mcp_client_setups(rt: State<'_, McpRuntime>) -> CommandResult<Vec<ClientSetup>> {
    Ok(setups(&rt, &places()?))
}

#[derive(Deserialize)]
pub struct SetupArgs {
    pub target: Target,
    /// The token to write (a client just created); without one, the
    /// file's own while it's valid, else a new client's.
    #[serde(default)]
    pub token: Option<String>,
}

/// What installing would write, and where, for the confirmation.
#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_setup_preview(
    rt: State<'_, McpRuntime>,
    args: SetupArgs,
) -> CommandResult<SetupPreview> {
    let places = places()?;
    let cli = args.target == Target::Claude && install::find_cli(&places).await.is_some();
    let url = server_url(load_config(&rt.inner.state).port);
    install::preview(
        &rt.inner,
        &places,
        args.target,
        &url,
        args.token.as_deref(),
        cli,
    )
}

#[derive(Serialize)]
pub struct InstallDone {
    pub setups: Vec<ClientSetup>,
    /// The DBine client created for it, when it needed a new token.
    pub created: Option<String>,
    pub status: McpStatus,
}

/// Write DBine's entry into the client's configuration.
#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_install_client(
    rt: State<'_, McpRuntime>,
    args: SetupArgs,
) -> CommandResult<InstallDone> {
    let places = places()?;
    let url = server_url(load_config(&rt.inner.state).port);
    let token = args.token.as_deref();
    let created = match args.target {
        Target::Claude => match install::find_cli(&places).await {
            Some(cli) => install::install_cli(&rt.inner, &places, &cli, &url, token).await?,
            None => install::install_file(&rt.inner, &places, Target::Claude, &url, token)?,
        },
        t => install::install_file(&rt.inner, &places, t, &url, token)?,
    };
    Ok(InstallDone {
        setups: setups(&rt, &places),
        created,
        status: status(&rt),
    })
}

#[derive(Deserialize)]
pub struct UninstallArgs {
    pub target: Target,
}

/// Take DBine's entry out of the client's configuration (only that entry).
#[tauri::command(rename_all = "camelCase")]
pub async fn mcp_uninstall_client(
    rt: State<'_, McpRuntime>,
    args: UninstallArgs,
) -> CommandResult<Vec<ClientSetup>> {
    let places = places()?;
    if args.target == Target::Claude {
        if let Some(cli) = install::find_cli(&places).await {
            let done = install::remove_cli(&cli).await;
            let after = setups(&rt, &places);
            // It fails too when there was nothing to remove.
            let left = after.iter().any(|s| {
                s.target == Target::Claude
                    && matches!(
                        s.state,
                        install::SetupState::Installed | install::SetupState::Outdated
                    )
            });
            if left {
                done?;
            }
            return Ok(after);
        }
    }
    install::remove_file(&places, args.target)?;
    Ok(setups(&rt, &places))
}
