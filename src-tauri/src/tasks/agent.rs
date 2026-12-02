//! "Agente IA" (`ai_agent`, docs/scheduled-tasks.md): an AI model works on
//! the step's connections through DBine's own tools, with the chat's tool
//! loop (commands/ai_loop.rs), for every provider: Claude Code and Codex
//! too, with no MCP configuration of theirs. It leaves a Markdown report.
//!
//! - It sees only the step's connections, and of those only the databases
//!   the step names (none named: all). Another one is refused.
//! - It reads the structure; table data only with a local model, or with
//!   the step's "Permitir enviar datos al proveedor" for a remote one; it
//!   changes data or structure only when the step allows it ("Permitir
//!   cambios"), never on a read-only or `prod` connection.
//! - Approvals follow Settings › AI (mcp/policy.rs). On, a write (or a
//!   read the server can't enforce) waits for the user in DBine's dialog,
//!   with an OS notification, up to the step's limit: in the app when the
//!   run is there, through the state store when the OS scheduler runs the
//!   task (`dbine --run-task`) and DBine is open (mcp/relay.rs). With DBine
//!   closed it's refused at once. Either way the model is told and the step
//!   lists what was refused. Off, it runs. "Approve all" covers the run.
//!   The task's saved write approval (`approved_writes`) can't cover the
//!   step: its SQL isn't known before it runs.
//! - Every call goes to the MCP activity log under the task's name, each run
//!   a session of its own, which the UI can open as a notebook.
//! - `raise_alert` sets the step's alert, for later steps' "Solo si hay
//!   alertas" and the task's notification.
//! - Outputs: `file` (the report), `answer` (the final answer: database
//!   text, kept out of SQL and paths like `{results}`), `calls`, `refused`.
//! - A provider error, the time limit or asking for more tool calls than
//!   allowed fails the step; `on_error` decides as for any step.

use super::steps::{config, out_path};
use super::{cancel_key, i18n, notify, Ctx, StepDone};
use crate::commands::ai::{neutral, tool_call_of, AiRuntime};
use crate::commands::ai_loop::{self, BoxFut, Host};
use crate::error::{CommandError, CommandResult};
use crate::mcp::activity::{ActivityEntry, ActivityLog, AGENT_START};
use crate::mcp::approvals::ApprovalRequest;
use crate::mcp::tools::{TaskCaller, TaskScope, TASK_TOOLS};
use crate::mcp::{Inner, McpClient, McpLevel, McpRuntime};
use dbine_ai::{AiError, Cancel, ChatMessage, ChatRequest, Endpoints, ProviderKind};
use dbine_core::tasks::{expand, Step};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

type Vars = BTreeMap<String, String>;

/// The tool the model raises an alert with.
pub const ALERT_TOOL: &str = "raise_alert";
/// Tools that return rows (or run the query, on some engines).
const DATA_TOOLS: [&str; 3] = ["sample_rows", "run_query", "explain"];
/// A tool's answer, cut before it goes back to the model.
const RESULT_MAX: usize = 12_000;

/// A connection the step may use, and the databases (none: all).
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ConnScope {
    pub connection_id: String,
    #[serde(default)]
    pub databases: Vec<String>,
}

/// The step's settings (`step.config`).
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Config {
    pub provider: ProviderKind,
    #[serde(default)]
    pub model: Option<String>,
    /// What to do, with the task's variables.
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub connections: Vec<ConnScope>,
    /// "Permitir enviar datos al proveedor": a remote model may read rows.
    #[serde(default)]
    pub allow_data: bool,
    /// "Permitir cambios": `execute` is offered.
    #[serde(default)]
    pub allow_writes: bool,
    #[serde(default = "default_calls")]
    pub max_calls: u32,
    #[serde(default = "default_minutes")]
    pub max_minutes: u32,
    /// How long an approval waits for the user when DBine is open.
    #[serde(default = "default_wait")]
    pub approval_minutes: u32,
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub file_name: String,
    /// Tests: a time limit shorter than a minute.
    #[cfg(test)]
    #[serde(default)]
    pub test_limit_ms: Option<u64>,
}

fn default_calls() -> u32 {
    30
}
fn default_minutes() -> u32 {
    15
}
fn default_wait() -> u32 {
    10
}

impl Config {
    fn max_calls(&self) -> usize {
        self.max_calls.clamp(1, 200) as usize
    }
    fn limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(ms) = self.test_limit_ms {
            return Duration::from_millis(ms);
        }
        Duration::from_secs(60 * u64::from(self.max_minutes.clamp(1, 240)))
    }
    fn wait(&self) -> Duration {
        Duration::from_secs(60 * u64::from(self.approval_minutes.clamp(1, 60)))
    }
    /// Table data may reach the model.
    fn rows(&self) -> bool {
        self.provider.local() || self.allow_data
    }
}

/// One answer of the model.
pub(crate) trait Model: Send + Sync {
    fn answer<'a>(
        &'a self,
        req: &'a ChatRequest,
        cancel: &'a Cancel,
    ) -> BoxFut<'a, Result<String, AiError>>;
}

/// The user's provider, as the chat reaches it.
struct Provider<'a> {
    endpoints: &'a Endpoints,
}

impl Model for Provider<'_> {
    fn answer<'a>(
        &'a self,
        req: &'a ChatRequest,
        cancel: &'a Cancel,
    ) -> BoxFut<'a, Result<String, AiError>> {
        Box::pin(async move { dbine_ai::chat(req, self.endpoints, &|_| {}, cancel).await })
    }
}

/// What the OS scheduler's run (`dbine --run-task`) builds for the step,
/// since nothing of the app's start runs then: the tools' runtime (its
/// activity log, no MCP server) and the AI providers (with the API keys).
pub(crate) struct Headless {
    pub mcp: McpRuntime,
    pub ai: AiRuntime,
}

pub(crate) static HEADLESS: OnceLock<Headless> = OnceLock::new();

/// Build [`HEADLESS`] for `dbine --run-task`: the activity log next to the
/// state, the built-in model's files in `models/`, and the API keys read
/// from the vault within `limit` (a keychain prompt nobody answers fails
/// the run instead of hanging it).
pub(crate) async fn prepare_headless(
    state: &crate::state::AppState,
    dir: &std::path::Path,
    data_dir: &std::path::Path,
    limit: Duration,
) -> Result<(), String> {
    // Requests a run that stopped left behind (crate::mcp::relay).
    crate::mcp::relay::sweep(&state.store, chrono::Utc::now().timestamp_millis());
    let activity = ActivityLog::open(&dir.join("dbine-mcp-activity.sqlite")).unwrap_or_else(|e| {
        tracing::warn!(%e, "mcp activity log unavailable, keeping it in memory");
        ActivityLog::in_memory()
    });
    let ai = Arc::new(AiRuntime::new(data_dir.join("models")));
    let (store, loading) = (state.store.clone(), ai.clone());
    match tokio::time::timeout(
        limit,
        tokio::task::spawn_blocking(move || loading.load_api(&store)),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e.to_string()),
        Err(_) => return Err(
            "No se pudieron leer las claves de los proveedores de IA del llavero del sistema: no respondió. Abrí DBine una vez y permití el acceso al llavero."
                .into(),
        ),
    }
    let ai = Arc::try_unwrap(ai).map_err(|_| "AI runtime still shared".to_string())?;
    let _ = HEADLESS.set(Headless {
        mcp: McpRuntime::with_log(state.clone(), activity),
        ai,
    });
    Ok(())
}

/// Tests: the model, the tools' runtime and whether someone can answer an
/// approval, per task id (tests run in parallel).
#[cfg(test)]
pub(crate) struct TestEnv {
    pub model: Arc<dyn Model>,
    pub mcp: Arc<Inner>,
    pub interactive: bool,
}

#[cfg(test)]
pub(crate) static TEST_ENV: std::sync::Mutex<Option<std::collections::HashMap<String, TestEnv>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
fn test_env(task_id: &str) -> Option<(Arc<dyn Model>, Arc<Inner>, bool)> {
    TEST_ENV
        .lock()
        .unwrap()
        .as_ref()?
        .get(task_id)
        .map(|e| (e.model.clone(), e.mcp.clone(), e.interactive))
}

pub(super) async fn step(ctx: &Ctx<'_>, step: &Step, vars: &Vars) -> CommandResult<StepDone> {
    let c: Config = config(step)?;
    if c.prompt.trim().is_empty() {
        return Err(CommandError::BadRequest(
            "el paso de agente necesita una indicación: qué tiene que hacer".into(),
        ));
    }
    if c.connections.is_empty() {
        return Err(CommandError::BadRequest(
            "el paso de agente necesita al menos una conexión".into(),
        ));
    }
    for s in &c.connections {
        if ctx.state.store.get_connection(&s.connection_id)?.is_none() {
            return Err(CommandError::BadRequest(
                "una conexión de este paso ya no existe: elegila de nuevo en el paso".into(),
            ));
        }
        // The company decides whether the AI may use its connections.
        crate::enterprise::refuse_ai_if_not_allowed(&ctx.state.store, &s.connection_id)?;
    }
    #[cfg(test)]
    if let Some((model, mcp, interactive)) = test_env(&ctx.task.id) {
        return run(ctx, step, vars, &c, &mcp, model.as_ref(), interactive).await;
    }
    // Run from the app ("Ejecutar ahora", the phone): its runtimes, and the
    // user is there to approve.
    if let Some(app) = ctx.app {
        use tauri::Manager;
        let mcp = app.state::<McpRuntime>();
        let ai = app.state::<AiRuntime>();
        ai.load_api(&ctx.state.store);
        ensure_engine(&c, &ai.endpoints).await?;
        let model = Provider {
            endpoints: &ai.endpoints,
        };
        return run(ctx, step, vars, &c, &mcp.inner, &model, true).await;
    }
    // The OS scheduler's run: what `prepare_headless` built (or, where it
    // didn't run, a runtime of its own with no API keys).
    let own;
    let (mcp, ai) = match HEADLESS.get() {
        Some(h) => (&h.mcp, &h.ai),
        None => {
            own = Headless {
                mcp: McpRuntime::with_log(ctx.state.clone(), ActivityLog::in_memory()),
                ai: AiRuntime::new(std::env::temp_dir().join("dbine-models")),
            };
            (&own.mcp, &own.ai)
        }
    };
    ensure_engine(&c, &ai.endpoints).await?;
    let model = Provider {
        endpoints: &ai.endpoints,
    };
    run(ctx, step, vars, &c, &mcp.inner, &model, false).await
}

/// The built-in model's engine, the first time.
async fn ensure_engine(c: &Config, endpoints: &Endpoints) -> CommandResult<()> {
    if c.provider == ProviderKind::Embedded {
        dbine_ai::embedded::ensure_engine(&endpoints.models_dir, &|_, _| {}, &Cancel::new())
            .await?;
    }
    Ok(())
}

/// How a call went, for the report.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Status {
    Ok,
    Failed,
    Refused,
}

#[derive(Debug, Clone)]
struct CallRecord {
    tool: String,
    connection: String,
    database: String,
    status: Status,
    ms: u128,
    /// Why it failed or was refused.
    why: String,
}

async fn run(
    ctx: &Ctx<'_>,
    step: &Step,
    vars: &Vars,
    c: &Config,
    mcp: &Inner,
    model: &dyn Model,
    interactive: bool,
) -> CommandResult<StepDone> {
    let state = ctx.state;
    let lang = i18n::ui_language(state);
    let p = dbine_ai::prompts::get(&lang);
    let task = ctx.task.name.trim().to_string();
    let label = if step.name.trim().is_empty() {
        "Agente IA".to_string()
    } else {
        step.name.trim().to_string()
    };
    let title = format!("DBine · {task}");
    let tell_lang = lang.clone();
    let on_request: crate::mcp::tools::OnRequest = Arc::new(move |r: &ApprovalRequest| {
        notify::send(
            &title,
            &i18n::translate(
                &tell_lang,
                &format!(
                    "La IA de esta tarea espera tu aprobación en DBine para ejecutar código en «{}».",
                    r.connection
                ),
            ),
        )
    });
    let caller = TaskCaller {
        task: task.clone(),
        client: McpClient {
            // The run: "approve all" covers the rest of this run only.
            id: ctx.run_key.clone(),
            name: format!("Tarea «{task}»"),
            token_hash: String::new(),
            created_at: String::new(),
            last_used_at: None,
        },
        connections: c
            .connections
            .iter()
            .map(|s| TaskScope {
                connection_id: s.connection_id.clone(),
                databases: s
                    .databases
                    .iter()
                    .map(|d| d.trim().to_string())
                    .filter(|d| !d.is_empty())
                    .collect(),
            })
            .collect(),
        level: if c.allow_writes {
            McpLevel::Write
        } else {
            McpLevel::Read
        },
        rows: c.rows(),
        interactive,
        wait: c.wait(),
        // Tests don't pop up the OS's notifications.
        on_request: (!cfg!(test)).then_some(on_request),
    };
    // The run's session starts here in the activity log.
    mcp.activity.record(&ActivityEntry {
        id: 0,
        at: chrono::Utc::now().to_rfc3339(),
        client: caller.client.name.clone(),
        connection: String::new(),
        database: String::new(),
        tool: AGENT_START.into(),
        summary: label.clone(),
        code: None,
        ok: true,
        rows: None,
        error: None,
    });
    let tools = offered(c);
    let prompt = expand(c.prompt.trim(), &super::without_db_text(vars));
    let mut req = ChatRequest {
        kind: c.provider,
        model: c.model.clone().filter(|m| !m.trim().is_empty()),
        system: instructions(&task, c, &tools, &lang),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: format!("<task>\n{}\n</task>", neutral(&prompt)),
        }],
        lang: p.lang(),
    };
    let cancel = Cancel::new();
    // Cancelled from the phone app or the history: the request is a
    // machine-local setting (the run may be in another process).
    let watcher = {
        let (state, cancel, key) = (
            state.clone(),
            cancel.clone(),
            ctx.run_key
                .strip_prefix("task:")
                .map(cancel_key)
                .unwrap_or_default(),
        );
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if state.store.get_setting(&key).ok().flatten().is_some() {
                    cancel.cancel();
                    return;
                }
            }
        })
    };
    let started = chrono::Local::now();
    let mut host = AgentHost {
        mcp,
        caller: &caller,
        model,
        cancel: &cancel,
        tools,
        asked: HashSet::new(),
        calls: Vec::new(),
        alerts: Vec::new(),
    };
    let ended = tokio::time::timeout(
        c.limit(),
        ai_loop::run(&mut host, &mut req, c.max_calls(), RESULT_MAX, p),
    )
    .await;
    watcher.abort();
    let ended = match ended {
        Err(_) => {
            return Err(CommandError::BadRequest(format!(
                "el agente no terminó en {} minutos: el paso se detuvo",
                c.limit().as_secs() / 60
            )))
        }
        Ok(Err(AiError::Cancelled)) => return Err(CommandError::Cancelled),
        Ok(Err(e)) => {
            return Err(CommandError::BadRequest(format!(
                "el proveedor de IA falló: {e}"
            )))
        }
        Ok(Ok(ended)) => ended,
    };
    if ended.over_limit {
        return Err(CommandError::BadRequest(format!(
            "el agente pidió más de {} llamadas a herramientas, el límite del paso: no terminó",
            c.max_calls()
        )));
    }
    let answer = ended.text.trim().to_string();
    let path = out_path(&c.folder, &c.file_name, "md", vars)?;
    let text = report(
        &task,
        &label,
        &lang,
        &started,
        &answer,
        &host.calls,
        &host.alerts,
    );
    std::fs::write(&path, text).map_err(|e| {
        CommandError::BadRequest(format!("no se pudo escribir {}: {e}", path.display()))
    })?;
    let refused: Vec<&CallRecord> = host
        .calls
        .iter()
        .filter(|r| r.status == Status::Refused)
        .collect();
    let mut done = StepDone {
        summary: format!(
            "El agente respondió después de {} llamadas a herramientas: informe en {}",
            ended.calls,
            path.display()
        ),
        ..Default::default()
    };
    done.messages = refused
        .iter()
        .map(|r| format!("No se ejecutó {} en «{}»: {}", r.tool, r.connection, r.why))
        .collect();
    if !host.alerts.is_empty() {
        done.alert = Some(format!("El agente avisó: {}", host.alerts.join("; ")));
    }
    done.outputs
        .insert("file".into(), path.to_string_lossy().into_owned());
    done.outputs.insert("answer".into(), answer);
    done.outputs.insert("calls".into(), ended.calls.to_string());
    done.outputs
        .insert("refused".into(), refused.len().to_string());
    Ok(done)
}

/// The tools the step offers the model: the catalog ones always; the data
/// ones when rows may reach it; `execute` when changes are allowed;
/// `raise_alert`.
fn offered(c: &Config) -> Vec<&'static str> {
    TASK_TOOLS
        .iter()
        .copied()
        .filter(|t| c.rows() || !DATA_TOOLS.contains(t))
        .filter(|t| c.allow_writes || *t != crate::mcp::write::TOOL)
        .chain([ALERT_TOOL])
        .collect()
}

/// The language the answer is written in, by the UI's code. Raw strings:
/// they only go to the model (scripts/i18n/extract_backend.py skips them).
fn language_name(code: &str) -> &'static str {
    match dbine_ai::prompts::lang(code) {
        "es" => r"Spanish",
        "pt" => r"Portuguese (Brazil)",
        "fr" => r"French",
        "it" => r"Italian",
        "de" => r"German",
        "ru" => r"Russian",
        "zh" => r"Simplified Chinese",
        "ja" => r"Japanese",
        "ko" => r"Korean",
        "uk" => r"Ukrainian",
        "pl" => r"Polish",
        "id" => r"Indonesian",
        _ => r"English",
    }
}

/// What the model is told (in English, like every new prompt of DBine's;
/// it answers in the UI language).
fn instructions(task: &str, c: &Config, tools: &[&str], lang: &str) -> String {
    let conn = r#""connection": "…", "database": "…""#;
    let mut lines = vec![
        format!(
            "You are an agent that DBine, a desktop database manager, runs as a step of the scheduled task “{}”. \
             Nobody is chatting with you: do the job in <task> with DBine's tools, then write the final answer, \
             which DBine saves as the step's report.",
            neutral(task)
        ),
        String::new(),
        "To use a tool, reply ONLY with a line like this, with nothing before or after it:".into(),
        r#"<tool>{"name": "NAME", "arguments": {…}}</tool>"#.into(),
        "DBine answers with <result>…</result> (or <error>…</error>) and you continue. One tool per reply. Tools:".into(),
    ];
    let line = |t: &str| -> Option<String> {
        Some(match t {
            "list_connections" => "- list_connections {}: the connections you may use, with their level and databases.".into(),
            "list_databases" => r#"- list_databases {"connection": "…"}: a connection's databases."#.into(),
            "list_objects" => format!("- list_objects {{{conn}}}: tables, views and routines of a database."),
            "describe_object" => format!(r#"- describe_object {{{conn}, "object": "schema.table"}}: columns, keys and indexes."#),
            "index_usage" => format!(r#"- index_usage {{{conn}, "object": "schema.table"}}: a table's indexes and how they are used (without "object": the whole database)."#),
            "sample_rows" => format!(r#"- sample_rows {{{conn}, "object": "schema.table", "limit": 20}}: the first rows of a table."#),
            "run_query" => format!(r#"- run_query {{{conn}, "query": "SELECT …"}}: a read-only query; it returns the rows (writes are refused)."#),
            "explain" => format!(r#"- explain {{{conn}, "query": "SELECT …"}}: the estimated plan of a query."#),
            "execute" => format!(r#"- execute {{{conn}, "code": "…"}}: runs code that changes data or structure. Use it only when the task asks for a change."#),
            ALERT_TOOL => r#"- raise_alert {"reason": "…"}: flags this run, so the task can notify the user or send a message. Use it when you find something they must know (differences, failed checks, anything unexpected), with one short sentence."#.into(),
            _ => return None,
        })
    };
    lines.extend(tools.iter().filter_map(|t| line(t)));
    if !c.rows() {
        lines.push(
            "You get the structure only, never table rows: this step doesn't send table data to the AI provider. \
             Work with the metadata."
                .into(),
        );
    }
    if c.allow_writes {
        lines.push(
            "A change may need the user's approval: if it's refused you get <error>. Don't retry it; say so in the answer."
                .into(),
        );
    } else {
        lines.push("This step only reads: it can't change data or structure.".into());
    }
    lines.extend([
        r#"Use only the connections list_connections shows, and database "" for engines without databases."#.into(),
        format!(
            "At most {} tool calls. When you have what you need, write the final answer: a short report in Markdown of what you checked and found. \
             Never say something ran or changed unless a <result> says so.",
            c.max_calls()
        ),
        format!(r"Write the answer in {}.", language_name(lang)),
    ]);
    lines.join("\n")
}

/// The step's side of the tool loop.
struct AgentHost<'a> {
    mcp: &'a Inner,
    caller: &'a TaskCaller,
    model: &'a dyn Model,
    cancel: &'a Cancel,
    tools: Vec<&'static str>,
    /// A repeated request isn't run again.
    asked: HashSet<String>,
    calls: Vec<CallRecord>,
    alerts: Vec<String>,
}

impl Host for AgentHost<'_> {
    fn ask<'a>(&'a self, req: &'a ChatRequest) -> BoxFut<'a, Result<String, AiError>> {
        Box::pin(async move {
            if self.cancel.is_cancelled() {
                return Err(AiError::Cancelled);
            }
            self.model.answer(req, self.cancel).await
        })
    }

    fn parse(&self, out: &str) -> Option<(String, Value)> {
        tool_call_of(out, &self.tools)
    }

    fn call<'a>(
        &'a mut self,
        name: &'a str,
        args: &'a mut Value,
        _n: usize,
    ) -> BoxFut<'a, Result<(String, bool), AiError>> {
        Box::pin(async move {
            let s = |k: &str| {
                args.get(k)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            if name == ALERT_TOOL {
                let reason = s("reason").trim().to_string();
                if reason.is_empty() {
                    return Ok(("raise_alert needs a \"reason\".".into(), true));
                }
                self.calls.push(CallRecord {
                    tool: name.into(),
                    connection: String::new(),
                    database: String::new(),
                    status: Status::Ok,
                    ms: 0,
                    why: String::new(),
                });
                self.alerts.push(reason);
                return Ok((
                    "Alert raised: the task will report it. Go on, or write the final answer."
                        .into(),
                    false,
                ));
            }
            if !self.asked.insert(format!("{name}{args}")) {
                return Ok((
                    "You already asked for exactly this and have the result above. Ask for something else or write the final answer."
                        .into(),
                    true,
                ));
            }
            let started = Instant::now();
            let out = tokio::select! {
                o = crate::mcp::tools::task_call(self.mcp, self.caller, name, args) => o,
                _ = self.cancel.cancelled() => return Err(AiError::Cancelled),
            };
            self.calls.push(CallRecord {
                tool: name.into(),
                connection: s("connection"),
                database: s("database"),
                status: if out.refused {
                    Status::Refused
                } else if out.failed {
                    Status::Failed
                } else {
                    Status::Ok
                },
                ms: started.elapsed().as_millis(),
                why: if out.failed {
                    out.text.lines().next().unwrap_or("").to_string()
                } else {
                    String::new()
                },
            });
            Ok((out.text, out.failed))
        })
    }
}

/// A table cell: one line, no column breaks.
fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

/// The report: the answer, the alerts and every call (tool, connection,
/// database, how it went, how long it took). Its headings in the UI
/// language; the answer as the model wrote it.
fn report(
    task: &str,
    step: &str,
    lang: &str,
    started: &chrono::DateTime<chrono::Local>,
    answer: &str,
    calls: &[CallRecord],
    alerts: &[String],
) -> String {
    let t = |s: &str| i18n::translate(lang, s);
    let mut out = format!(
        "# {task} · {step}\n\n{}\n\n## {}\n\n{}\n",
        started.format("%Y-%m-%d %H:%M"),
        t("Respuesta del agente"),
        if answer.is_empty() { "—" } else { answer }
    );
    if !alerts.is_empty() {
        out.push_str(&format!("\n## {}\n\n", t("Alertas del agente")));
        for a in alerts {
            out.push_str(&format!("- {}\n", cell(a)));
        }
    }
    out.push_str(&format!("\n## {}\n\n", t("Herramientas que usó el agente")));
    if calls.is_empty() {
        out.push_str(&format!("{}\n", t("El agente no usó herramientas.")));
        return out;
    }
    out.push_str(&t(
        "| # | Herramienta | Conexión | Base de datos | Resultado | Duración |",
    ));
    out.push_str("\n|---|---|---|---|---|---|\n");
    for (n, c) in calls.iter().enumerate() {
        let status = match c.status {
            Status::Ok => t("se ejecutó"),
            Status::Failed => format!("{}: {}", t("falló"), cell(&c.why)),
            Status::Refused => format!("{}: {}", t("no se ejecutó"), cell(&c.why)),
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} ms |\n",
            n + 1,
            cell(&c.tool),
            cell(&c.connection),
            cell(&c.database),
            status,
            c.ms
        ));
    }
    out
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
