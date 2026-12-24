//! `execute`: code that changes data or structure. MCP clients need a
//! connection at the `write` level; DBine's assistant may write on its
//! tab's connection and an agent step on its own connections when the step
//! allows changes. A read-only or production connection never takes a write.
//!
//! Nothing runs before the user approves it (MCP clients and agent steps in
//! DBine's dialog, `approvals`; the assistant in the chat), unless the
//! approval setting is off (Settings › AI, `policy`): then it runs without
//! asking. An agent step run with DBine closed is refused at once while
//! approvals are on. An agent step limited to some databases has its code
//! read first (`scope`): naming another database is refused, and code DBine
//! can't place asks whatever the setting. The log gets the request and then
//! its outcome (approved and run, run without asking, rejected, no answer).
//!
//! A model that may not see data (a remote one without the user's opt-in)
//! only learns whether the code worked: the rows it returned, the counts
//! and the engine's error can carry table data, so they stay for the user
//! (the log, the chat's tool line).

use super::activity::ActivityEntry;
use super::approvals::{ApprovalKind, ApprovalRequest, Origin, Outcome, APPROVAL_TIMEOUT};
use super::reads::{NO_APPROVAL, NO_USER};
use super::tools::{
    arg, arg_num, ask_task, can_ask, check_task_code, check_task_database, code_of, database_of,
    failure, find_connection, find_task_connection, format_property, result_format, results_as,
    run_on, summary, withholding, Op, Reply, TaskCaller, TaskOutcome, ASSISTANT_CLIENT,
    ERROR_WITHHELD, NO_USER_MESSAGE, TIMEOUT_DEFAULT, TIMEOUT_MAX, UNSURE_NO_USER,
};
use super::{cap_of, effective_level, load_config, Cap, Inner, McpClient, McpLevel};
use dbine_core::SavedConnection;
use dbine_driver::QueryOutcome;
use serde_json::{json, Value};
use std::time::Duration;

pub const TOOL: &str = "execute";
/// How many rows a statement that returns rows shows.
const SHOW_MAX: u64 = 100;

pub fn definition(conn: Value, db: Value) -> Value {
    json!({
        "name": TOOL,
        "description": format!(
            "Run code that changes data or structure (INSERT, UPDATE, DELETE, DDL, a Mongo write command, Redis SET…) in the \
    engine's own language. Needs the 'write' level. Nothing runs until the user approves this exact code in DBine (unless \
    they turned approvals off in DBine's settings); the call waits up to {} seconds for the answer and is rejected without \
    one. Returns what was run (rows affected, or the rows it returned, as text or TOON: see format), or says it was \
    rejected. For reads use run_query.",
            APPROVAL_TIMEOUT.as_secs()
        ),
        "inputSchema": { "type": "object", "properties": {
            "connection": conn, "database": db,
            "code": { "type": "string", "description": "The exact code to run, as the user will see it." },
            "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": TIMEOUT_MAX, "default": TIMEOUT_DEFAULT,
                "description": "Limit for running it once approved (the wait for the approval doesn't count)." },
            "format": format_property()
        }, "required": ["connection", "database", "code"] },
        "annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false },
    })
}

/// What the log calls each step (the UI names them).
const REQUEST: &str = "execute:request";
const APPROVED: &str = "execute:approved";
const AUTO_APPROVED: &str = "execute:auto_approved";
const APPROVED_IN_CHAT: &str = "execute:approved_in_chat";
const REJECTED: &str = "execute:rejected";
const TIMEOUT: &str = "execute:timeout";

/// Who asked for the write.
#[derive(Clone, Copy)]
enum Writer<'a> {
    Mcp(&'a McpClient),
    /// DBine's assistant on its tab's connection. `rows`: the model may see
    /// returned rows (a local one); `approved`: the user approved it in
    /// the chat.
    Chat {
        conn: &'a SavedConnection,
        rows: bool,
        approved: bool,
    },
    Task(&'a TaskCaller),
}

impl Writer<'_> {
    fn client(&self) -> &str {
        match self {
            Writer::Mcp(c) => &c.name,
            Writer::Chat { .. } => ASSISTANT_CLIENT,
            Writer::Task(t) => &t.client.name,
        }
    }

    /// Whether the model may see what the code did: the rows a statement
    /// returns, the counts and the engine's errors.
    fn details(&self) -> bool {
        match self {
            Writer::Mcp(_) => true,
            Writer::Chat { rows, .. } => *rows,
            Writer::Task(t) => t.rows,
        }
    }
}

/// An MCP client's `execute`.
pub async fn call(inner: &Inner, client: &McpClient, args: &Value) -> (String, bool) {
    let done = execute(inner, Writer::Mcp(client), args).await;
    (done.text, done.failed)
}

/// DBine's assistant's `execute`, on its tab's connection. `approved`: the
/// chat showed the exact code and the user approved it; `false` only when
/// the approval setting is off.
pub async fn assistant_execute(
    inner: &Inner,
    conn: &SavedConnection,
    args: &Value,
    rows: bool,
    approved: bool,
) -> Reply {
    let done = execute(
        inner,
        Writer::Chat {
            conn,
            rows,
            approved,
        },
        args,
    )
    .await;
    Reply {
        text: done.text,
        failed: done.failed,
        withheld: done.withheld,
    }
}

/// The assistant's write the user rejected in the chat: logged, not run.
pub fn assistant_rejected(inner: &Inner, conn: &SavedConnection, args: &Value) {
    record(
        inner,
        ASSISTANT_CLIENT,
        REJECTED,
        &conn.name,
        args,
        false,
        None,
        Some("rechazado por el usuario: no se ejecutó nada".into()),
    );
}

/// An agent step's `execute`, on one of its connections.
pub async fn task_execute(inner: &Inner, caller: &TaskCaller, args: &Value) -> TaskOutcome {
    let done = execute(inner, Writer::Task(caller), args).await;
    TaskOutcome {
        text: done.text,
        failed: done.failed,
        refused: done.refused,
    }
}

/// What an `execute` did.
struct Executed {
    /// What the model gets.
    text: String,
    failed: bool,
    /// It didn't run for want of the user's approval.
    refused: bool,
    /// What the model didn't get (it may not see data), for the user.
    withheld: Option<String>,
}

impl Executed {
    fn new(text: String, failed: bool, refused: bool) -> Self {
        Self {
            text,
            failed,
            refused,
            withheld: None,
        }
    }
}

/// What a model that may not see data learns of a change that ran.
const RAN_WITHHELD: &str =
    "Este modelo no recibe lo que devolvió ni cuántas filas cambió: DBine se lo muestra al usuario.";

#[allow(clippy::too_many_arguments)]
fn record(
    inner: &Inner,
    client: &str,
    tool: &str,
    connection: &str,
    args: &Value,
    ok: bool,
    rows: Option<u64>,
    error: Option<String>,
) {
    inner.activity.record(&ActivityEntry {
        id: 0,
        at: chrono::Utc::now().to_rfc3339(),
        client: client.to_string(),
        connection: connection.to_string(),
        database: database_of(args),
        tool: tool.to_string(),
        summary: summary(TOOL, args),
        code: code_of(TOOL, args),
        ok,
        rows,
        error,
    })
}

async fn execute(inner: &Inner, who: Writer<'_>, args: &Value) -> Executed {
    let client = who.client().to_string();
    let mut connection = String::new();
    let log = |tool: &str, connection: &str, ok: bool, rows: Option<u64>, error: Option<String>| {
        record(inner, &client, tool, connection, args, ok, rows, error)
    };
    // A bad format is refused before anything is asked or run.
    let fmt = match result_format(inner, args, matches!(who, Writer::Mcp(_))) {
        Ok(f) => f,
        Err(e) => {
            log(TOOL, &connection, false, None, Some(e.clone()));
            return Executed::new(e, true, false);
        }
    };
    let (prepared, withheld) =
        withholding(who.details(), prepare(inner, who, args, &mut connection)).await;
    let prepared = match prepared {
        Ok(p) => p,
        Err(e) => {
            let full = match &withheld {
                Some(w) => e.replace(ERROR_WITHHELD, w),
                None => e.clone(),
            };
            log(TOOL, &connection, false, None, Some(full));
            return Executed {
                withheld,
                ..Executed::new(e, true, false)
            };
        }
    };
    // Code DBine can't place within an agent step's databases asks whatever
    // the setting.
    let required = super::policy::required(&inner.state) || prepared.unsure;
    let outcome = match who {
        Writer::Chat { approved: true, .. } => Outcome::Approved,
        _ if !required => Outcome::NotAsked,
        // The chat asks before it calls; unapproved with the setting on, it
        // doesn't run.
        Writer::Chat { .. } => Outcome::Rejected,
        Writer::Task(caller) if !can_ask(inner, caller) => Outcome::NoUser,
        Writer::Mcp(_) => {
            log(REQUEST, &connection, true, None, None);
            inner
                .approvals
                .ask(prepared.request.clone(), prepared.wait)
                .await
        }
        Writer::Task(caller) => {
            log(REQUEST, &connection, true, None, None);
            ask_task(inner, caller, prepared.request.clone()).await
        }
    };
    let step = match outcome {
        Outcome::Rejected => {
            let e = "rechazado por el usuario: no se ejecutó nada".to_string();
            log(REJECTED, &connection, false, None, Some(e.clone()));
            return Executed::new(
                "Rechazado por el usuario en DBine: no se ejecutó nada.".to_string(),
                true,
                true,
            );
        }
        Outcome::TimedOut => {
            let e = format!(
                "sin respuesta en {} s: rechazado, no se ejecutó nada",
                prepared.wait.as_secs()
            );
            log(TIMEOUT, &connection, false, None, Some(e));
            return Executed::new(
                format!(
                    "Sin respuesta del usuario en {} segundos: rechazado, no se ejecutó nada.",
                    prepared.wait.as_secs()
                ),
                true,
                true,
            );
        }
        Outcome::NoUser => {
            let why = if prepared.unsure {
                UNSURE_NO_USER
            } else {
                NO_USER_MESSAGE
            };
            log(
                &format!("{TOOL}:{NO_USER}"),
                &connection,
                false,
                None,
                Some(why.into()),
            );
            return Executed::new(why.to_string(), true, true);
        }
        Outcome::Approved if matches!(who, Writer::Chat { .. }) => APPROVED_IN_CHAT.to_string(),
        Outcome::Approved => APPROVED.to_string(),
        Outcome::AutoApproved => AUTO_APPROVED.to_string(),
        Outcome::NotAsked => format!("{TOOL}:{NO_APPROVAL}"),
    };
    let (key, entry) = match prepared.session {
        Some(s) => s,
        // Opened only now: it was code DBine couldn't place, approved.
        None => {
            let (opened, withheld) = withholding(
                who.details(),
                write_session(inner, &prepared.conn, &prepared.db),
            )
            .await;
            match opened {
                Ok(s) => s,
                Err(e) => {
                    let full = match &withheld {
                        Some(w) => e.replace(ERROR_WITHHELD, w),
                        None => e.clone(),
                    };
                    log(&step, &connection, false, None, Some(full));
                    return Executed {
                        withheld,
                        ..Executed::new(e, true, false)
                    };
                }
            }
        }
    };
    match run_on(
        inner,
        &key,
        entry,
        Op::Execute(prepared.code, SHOW_MAX as usize),
        prepared.limit,
    )
    .await
    {
        Ok(out) => {
            let affected: u64 = out.results.iter().filter_map(|r| r.rows_affected).sum();
            let returned: u64 = out.results.iter().map(|r| r.rows.len() as u64).sum();
            log(&step, &connection, true, Some(affected + returned), None);
            let head = match outcome {
                Outcome::AutoApproved => {
                    "Aprobado (el usuario aprobó todo lo de este cliente) y ejecutado."
                }
                Outcome::NotAsked => {
                    "Ejecutado sin pedir aprobación (el usuario la desactivó en DBine)."
                }
                _ => "Aprobado por el usuario y ejecutado.",
            };
            if !who.details() {
                return Executed {
                    withheld: Some(counts_text(&out)),
                    ..Executed::new(format!("{head} {RAN_WITHHELD}"), false, false)
                };
            }
            let body = results_as(&out, SHOW_MAX, fmt).text;
            Executed::new(format!("{head}\n\n{body}"), false, false)
        }
        Err(e) => {
            log(&step, &connection, false, None, Some(e.clone()));
            let not_asked = outcome == Outcome::NotAsked;
            if !who.details() {
                let text = if not_asked {
                    "Falló al ejecutarse. Este modelo no recibe el error: DBine se lo muestra al usuario."
                } else {
                    "Aprobado por el usuario, pero falló al ejecutarse. Este modelo no recibe el error: DBine se lo muestra al usuario."
                };
                return Executed {
                    withheld: Some(e),
                    ..Executed::new(text.to_string(), true, false)
                };
            }
            let text = if not_asked {
                format!("Falló al ejecutarse: {e}")
            } else {
                format!("Aprobado por el usuario, pero falló al ejecutarse: {e}")
            };
            Executed::new(text, true, false)
        }
    }
}

/// What a change did, for the user when the model may not see it: the
/// counts of each statement, never the rows it returned.
fn counts_text(out: &QueryOutcome) -> String {
    out.results
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let affected = r
                .rows_affected
                .map(|n| format!("{n} rows affected"))
                .unwrap_or_else(|| "done".into());
            if r.columns.is_empty() {
                format!("statement {}: {affected}", i + 1)
            } else {
                format!(
                    "statement {}: {affected}; it returned {} rows",
                    i + 1,
                    r.rows.len()
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct Prepared {
    request: ApprovalRequest,
    wait: Duration,
    code: String,
    limit: Duration,
    /// `None` until the user approves code DBine can't place.
    session: Option<(String, std::sync::Arc<crate::state::SessionEntry>)>,
    conn: SavedConnection,
    db: String,
    /// An agent step's code DBine can't place within its databases.
    unsure: bool,
}

/// Everything short of running: the level, the arguments and a session of
/// its own (so a missing password fails before the user is asked).
async fn prepare(
    inner: &Inner,
    who: Writer<'_>,
    args: &Value,
    connection: &mut String,
) -> Result<Prepared, String> {
    let mut unsure = false;
    let (conn, client, wait, task) = match who {
        Writer::Mcp(client) => {
            let default = load_config(&inner.state).default_level;
            let (conn, level) = find_connection(inner, arg(args, "connection")?, default)?;
            *connection = conn.name.clone();
            check_write(&conn, level, default)?;
            (conn, client.clone(), APPROVAL_TIMEOUT, None)
        }
        Writer::Chat { conn, .. } => {
            *connection = conn.name.clone();
            check_capped(conn)?;
            let client = McpClient {
                id: "dbine-assistant".into(),
                name: ASSISTANT_CLIENT.into(),
                token_hash: String::new(),
                created_at: String::new(),
                last_used_at: None,
            };
            (conn.clone(), client, APPROVAL_TIMEOUT, None)
        }
        Writer::Task(caller) => {
            let (conn, level) = find_task_connection(inner, caller, arg(args, "connection")?)?;
            *connection = conn.name.clone();
            if level < McpLevel::Write {
                check_capped(&conn)?;
                return Err(
                    "este paso no permite cambiar datos ni estructura: el usuario lo puede habilitar en el paso, con «Permitir cambios»."
                        .into(),
                );
            }
            check_task_database(caller, &conn, arg(args, "database")?)?;
            unsure = check_task_code(caller, &conn, arg(args, "code")?)?;
            (
                conn,
                caller.client.clone(),
                caller.wait,
                Some(caller.task.as_str()),
            )
        }
    };
    let db = arg(args, "database")?;
    let code = arg(args, "code")?.trim();
    if code.is_empty() {
        return Err("falta el código a ejecutar («code» está vacío)".into());
    }
    let request = approval_request(ApprovalKind::Write, &client, &conn, db, code, wait, task)?;
    // Nothing connects before the user approves what DBine can't place.
    let session = match unsure {
        true => None,
        false => Some(write_session(inner, &conn, db).await?),
    };
    Ok(Prepared {
        request,
        wait,
        code: code.to_string(),
        limit: Duration::from_secs(arg_num(
            args,
            "timeout_seconds",
            TIMEOUT_DEFAULT,
            TIMEOUT_MAX,
        )),
        session,
        db: db.to_string(),
        conn,
        unsure,
    })
}

/// What the approval dialog shows for `code` on `conn` · `db`: a write of
/// `execute`, or a read the engine can't enforce (`run_query`, `explain`).
pub(super) fn approval_request(
    kind: ApprovalKind,
    client: &McpClient,
    conn: &SavedConnection,
    db: &str,
    code: &str,
    wait: Duration,
    task: Option<&str>,
) -> Result<ApprovalRequest, String> {
    let driver = dbine_drivers::find(&conn.config.driver)
        .ok_or_else(|| format!("esta versión no incluye el driver '{}'", conn.config.driver))?;
    let info = driver.info();
    let now = chrono::Utc::now();
    Ok(ApprovalRequest {
        id: uuid::Uuid::new_v4().to_string(),
        kind,
        origin: if task.is_some() {
            Origin::Task
        } else {
            Origin::Mcp
        },
        task: task.map(str::to_string),
        client_id: client.id.clone(),
        client: client.name.clone(),
        connection: conn.name.clone(),
        database: db.to_string(),
        engine: info.name.to_string(),
        language: serde_json::to_value(info.language)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "sql".into()),
        dialect: info.dialect.to_string(),
        code: code.to_string(),
        expires_at: (now + chrono::Duration::from_std(wait).unwrap_or_default()).to_rfc3339(),
        timeout_secs: wait.as_secs(),
    })
}

/// A read-only or production connection never takes a write from the AI.
fn check_capped(conn: &SavedConnection) -> Result<(), String> {
    match cap_of(conn) {
        Some(Cap::Prod) => Err(format!(
            "la conexión «{}» tiene la etiqueta de producción «{}»: la IA nunca pasa de lectura en ella.",
            conn.name,
            prod_tag(conn)
        )),
        Some(Cap::ReadOnly) => Err(format!(
            "la conexión «{}» es de solo lectura: la IA nunca pasa de lectura en ella.",
            conn.name
        )),
        None => Ok(()),
    }
}

/// The production tag that caps `conn`, as the user wrote it.
fn prod_tag(conn: &SavedConnection) -> &str {
    dbine_core::production::production_tag(&conn.tags).unwrap_or("prod")
}

/// `execute` needs the `write` level; say why a connection doesn't have it.
fn check_write(conn: &SavedConnection, level: McpLevel, default: McpLevel) -> Result<(), String> {
    if level >= McpLevel::Write {
        return Ok(());
    }
    let why = match effective_level(conn, default).cap {
        Some(Cap::Prod) => format!(
            " Tiene la etiqueta de producción «{}»: por MCP nunca pasa de lectura.",
            prod_tag(conn)
        ),
        Some(Cap::ReadOnly) => " Es de solo lectura: por MCP nunca pasa de lectura.".into(),
        None => {
            " El usuario lo puede cambiar en DBine, en la conexión o en Configuración › MCP.".into()
        }
    };
    Err(format!(
        "la conexión «{}» tiene el nivel «{}» por MCP y {TOOL} necesita «{}».{why}",
        conn.name,
        level.label(),
        McpLevel::Write.label()
    ))
}

/// A session of MCP's own for writes (not read-only), kept between calls
/// like the read one; editing the connection drops it.
async fn write_session(
    inner: &Inner,
    conn: &SavedConnection,
    db: &str,
) -> Result<(String, std::sync::Arc<crate::state::SessionEntry>), String> {
    let key = format!("mcp-write:{}:{db}", conn.id);
    if let Some(e) = inner.state.sessions.get(&key) {
        if e.connection_id == conn.id && e.database == db {
            return Ok((key, e.clone()));
        }
    }
    let entry = inner
        .state
        .dedicated_session(&key, &conn.id, db, false)
        .await
        .map_err(|e| failure(conn, e))?;
    Ok((key, entry))
}
