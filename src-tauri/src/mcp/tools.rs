//! The tools MCP clients call. Structure tools need a connection at level
//! `schema`; data tools (`sample_rows`, `run_query`, `explain`) need `read`
//! and always run on a read-only session of their own; `run_query` and
//! `explain` run without asking only where the server enforces the read
//! and the query calls only side-effect-free built-ins, and otherwise after
//! the user approves the query (`reads.rs`). `execute`
//! (writes) needs `write` and the user's approval of each call (`write.rs`).
//! Answers are compact text; no tool ever shows hosts, users or secrets.

use super::activity::ActivityEntry;
use super::approvals::{ApprovalKind, ApprovalRequest, Outcome, APPROVAL_TIMEOUT};
use super::reads::{self, Attempt, How, Refused, NO_USER, REFUSED};
use super::toon::{self, Node};
use super::{cap_of, effective_level, load_config, Inner, McpClient, McpLevel, ResultFormat};
use crate::commands::explorer::{META_LIMIT, SCHEMA_LIMIT};
use crate::error::CommandError;
use crate::state::SessionEntry;
use dbine_core::SavedConnection;
use dbine_driver::{kinds, Error, Language, ObjectRef, PlanNode, QueryOutcome, StatementResult};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub const INSTRUCTIONS: &str = "DBine exposes the user's saved database connections. Start with list_connections, \
then list_databases, list_objects and describe_object. Data tools (sample_rows, run_query, explain) only work on \
connections the user set to the 'read' level, and every query they run is read-only: statements that change data or \
structure are refused. run_query and explain run at once where the database server itself enforces the read as \
read-only and the query calls only built-in, side-effect-free functions; otherwise (other functions, or engines that \
can't enforce reads) the user approves each query in DBine first (it waits up to 2 minutes for the answer). \
To change data or structure use execute, on connections at the 'write' level: the user must \
approve each call in DBine (it waits up to 2 minutes for the answer), unless they turned approvals off in DBine's \
settings. Pass database \"\" for engines without databases. Tools that return rows (sample_rows, run_query, execute) \
take format \"text\" or \"toon\" (compact TOON tables); see each tool's format parameter.";

const SAMPLE_MAX: u64 = 100;
const QUERY_MAX: u64 = 500;
const QUERY_DEFAULT: u64 = 100;
pub(super) const TIMEOUT_DEFAULT: u64 = 30;
pub(super) const TIMEOUT_MAX: u64 = 300;
/// A cell longer than this is cut.
const CELL_MAX: usize = 300;
/// An answer longer than this is cut.
const TEXT_MAX: usize = 200_000;
const LIST_MAX: usize = 5_000;

/// What the `format` parameter tells an agent.
pub(super) const FORMAT_HELP: &str = "How the rows come back. Without it, the format the user chose in DBine \
(Settings > MCP > Result format; text unless changed). \"text\": a line of column names, then one line per row with \
the cells separated by ' | ', NULL for nulls. \"toon\": TOON (Token-Oriented Object Notation): `rows[N]{col1,col2}:` \
then one indented line per row with the values separated by commas; a string is in double quotes (escapes \\\\ \\\" \
\\n \\r \\t) when it is empty, has a comma, colon, quote, backslash, bracket or brace, starts with - or #, has \
spaces at either end, or would read as a number, true, false or null; nulls are null. A result with nested values \
(documents, arrays) is a list of `- column: value` items instead, and one without rows gives `columns[N]: …` and \
`rows: []`. Both formats cut cells over 300 characters and end with the same row-count line.";

/// The `format` property of the tools that return rows.
pub(super) fn format_property() -> Value {
    json!({ "type": "string", "enum": ["text", "toon"], "description": FORMAT_HELP })
}

/// The format a call asked for; without one, an MCP client gets the
/// user's setting and DBine's own assistant and tasks the text table.
pub(super) fn result_format(
    inner: &Inner,
    args: &Value,
    mcp: bool,
) -> Result<ResultFormat, String> {
    match args.get("format") {
        None | Some(Value::Null) if mcp => Ok(load_config(&inner.state).result_format),
        None | Some(Value::Null) => Ok(ResultFormat::Text),
        Some(Value::String(f)) => ResultFormat::parse(f)
            .ok_or_else(|| format!("format tiene que ser «text» o «toon», no «{f}»")),
        Some(_) => Err("format tiene que ser «text» o «toon»".into()),
    }
}

const NAMES: &[&str] = &[
    "list_connections",
    "list_databases",
    "list_objects",
    "describe_object",
    "index_usage",
    "sample_rows",
    "run_query",
    "explain",
    super::write::TOOL,
];

/// What DBine's own assistant may read (on the tab's connection; a remote
/// model only the catalog ones, commands/ai.rs REMOTE_TOOLS): no
/// list_connections (it stays on its connection). Its writes go through
/// `execute` ([`assistant_call`]), as an MCP client's.
pub const ASSISTANT_TOOLS: &[&str] = &[
    "list_databases",
    "list_objects",
    "describe_object",
    "index_usage",
    "sample_rows",
    "run_query",
    "explain",
];

pub fn exists(name: &str) -> bool {
    NAMES.contains(&name)
}

pub fn definitions() -> Value {
    let conn = json!({ "type": "string", "description": "Connection name (or id) from list_connections." });
    let db = json!({ "type": "string", "description": "Database from list_databases (\"\" for engines without databases)." });
    let obj = json!({ "type": "string", "description": "Object name as list_objects shows it: schema.name or name." });
    let ro = json!({ "readOnlyHint": true, "openWorldHint": false });
    json!([
        {
            "name": "list_connections",
            "description": "The user's database connections available to MCP: name, engine and access level (schema = structure only; read = also read-only queries; write = also execute, with the user's approval of each call).",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": ro,
        },
        {
            "name": "list_databases",
            "description": "Databases (or keyspaces, catalogs…) of a connection.",
            "inputSchema": { "type": "object", "properties": { "connection": conn }, "required": ["connection"] },
            "annotations": ro,
        },
        {
            "name": "list_objects",
            "description": "Tables, views, collections and other objects of a database, one per line: kind and name.",
            "inputSchema": { "type": "object", "properties": { "connection": conn, "database": db }, "required": ["connection", "database"] },
            "annotations": ro,
        },
        {
            "name": "describe_object",
            "description": "Columns (type, nullability, default), primary key, foreign keys and indexes of a table or other object; a vector index also gives its algorithm, distance metric and build parameters.",
            "inputSchema": { "type": "object", "properties": { "connection": conn, "database": db, "object": obj }, "required": ["connection", "database", "object"] },
            "annotations": ro,
        },
        {
            "name": "index_usage",
            "description": "A table's indexes and how they're used since the server's counters started: kind, key columns, size, reads (seeks, scans, lookups), writes, share of the table's reads, unused (written, never read) and disabled; a vector index also gives its algorithm, distance metric and build parameters.",
            "inputSchema": { "type": "object", "properties": { "connection": conn, "database": db, "object": obj }, "required": ["connection", "database", "object"] },
            "annotations": ro,
        },
        {
            "name": "sample_rows",
            "description": "The first rows of a table or collection (needs the 'read' level), as text or TOON (see format).",
            "inputSchema": { "type": "object", "properties": {
                "connection": conn, "database": db, "object": obj,
                "limit": { "type": "integer", "minimum": 1, "maximum": SAMPLE_MAX, "default": 20 },
                "format": format_property()
            }, "required": ["connection", "database", "object"] },
            "annotations": ro,
        },
        {
            "name": "run_query",
            "description": "Run a read-only query in the engine's own language (SQL, a Mongo command, Cypher…) and get the rows as text (or TOON: see format). Needs the 'read' level; writes are refused. Where the server can enforce a read-only transaction it runs at once (one statement per call); on other engines the user approves this exact query in DBine first (the call waits up to 2 minutes and is rejected without an answer).",
            "inputSchema": { "type": "object", "properties": {
                "connection": conn, "database": db,
                "query": { "type": "string" },
                "max_rows": { "type": "integer", "minimum": 1, "maximum": QUERY_MAX, "default": QUERY_DEFAULT },
                "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": TIMEOUT_MAX, "default": TIMEOUT_DEFAULT },
                "format": format_property()
            }, "required": ["connection", "database", "query"] },
            "annotations": ro,
        },
        {
            "name": "explain",
            "description": "The estimated execution plan of a query (nothing runs). Needs the 'read' level and an engine with plans. On engines where the server can't enforce reads as read-only, the user approves the query in DBine first (the call waits up to 2 minutes).",
            "inputSchema": { "type": "object", "properties": { "connection": conn, "database": db, "query": { "type": "string" } }, "required": ["connection", "database", "query"] },
            "annotations": ro,
        },
        super::write::definition(conn, db),
    ])
}

/// What a successful call returns.
pub(super) struct Done {
    pub text: String,
    pub rows: Option<u64>,
}

/// What a call of DBine's assistant returns.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// What the model gets.
    pub text: String,
    pub failed: bool,
    /// What a model that may not see data didn't get, for the user only:
    /// the engine's error, or what a change did.
    pub withheld: Option<String>,
}

#[cfg(test)]
impl Reply {
    /// `(text, failed)`, as most tests read a call.
    pub fn parts(self) -> (String, bool) {
        (self.text, self.failed)
    }
}

/// What a model that may not see data gets instead of an engine's error:
/// an error can quote the rows it was about.
pub(super) const ERROR_WITHHELD: &str =
    "El motor devolvió un error. Este modelo no recibe su texto: DBine se lo muestra al usuario.";

tokio::task_local! {
    /// While a tool runs for a model that may not see data: the engine's
    /// error text [`failure`] kept for the user (it returns
    /// [`ERROR_WITHHELD`] in its place).
    static WITHHELD: std::cell::RefCell<Option<String>>;
}

/// Run `f`; when the model may not see data (`!details`), the engine's
/// errors [`failure`] meets are kept out of what it returns, and come back
/// apart, for the user.
pub(super) async fn withholding<T>(
    details: bool,
    f: impl std::future::Future<Output = T>,
) -> (T, Option<String>) {
    // A tool's future is large: on the heap, not twice on the stack.
    let f = Box::pin(f);
    if details {
        return (f.await, None);
    }
    WITHHELD
        .scope(std::cell::RefCell::new(None), async {
            let out = f.await;
            (out, WITHHELD.with(|w| w.borrow_mut().take()))
        })
        .await
}

/// Run a tool and record it in the activity log. `(text, is_error)`.
pub async fn call(inner: &Inner, client: &McpClient, tool: &str, args: &Value) -> (String, bool) {
    crate::commands::telemetry::track_backend_feature(&inner.state, "mcp_tool");
    if tool == super::write::TOOL {
        return super::write::call(inner, client, args).await;
    }
    let mut connection = String::new();
    let mut phase = None;
    let result = run(
        inner,
        tool,
        args,
        &mut connection,
        &mut phase,
        None,
        Who::Mcp(client),
    )
    .await;
    logged(
        inner,
        client.name.as_str(),
        tool,
        phase,
        args,
        connection,
        result,
    )
}

/// DBine's own assistant: the same tools, on the tab's
/// connection only, at the level the user gave it in the chat (structure, or
/// also data with "datos"), whatever MCP's settings say. `execute` writes as
/// an MCP client's does, unless the connection is read-only or `prod`.
/// `approved`: the user approved this call in the chat (`false` only when
/// the approval setting is off and nobody was asked).
pub async fn assistant_call(
    inner: &Inner,
    conn: &SavedConnection,
    tool: &str,
    args: &Value,
    allow_data: bool,
    approved: bool,
) -> Reply {
    if tool == super::write::TOOL {
        return super::write::assistant_execute(inner, conn, args, allow_data, approved).await;
    }
    if !ASSISTANT_TOOLS.contains(&tool) {
        return Reply {
            text: format!("herramienta desconocida: {tool}"),
            failed: true,
            withheld: None,
        };
    }
    let level = if allow_data {
        McpLevel::Read
    } else {
        McpLevel::Schema
    };
    let mut connection = String::new();
    let mut phase = None;
    let (result, withheld) = withholding(
        allow_data,
        run(
            inner,
            tool,
            args,
            &mut connection,
            &mut phase,
            Some((conn.clone(), level)),
            Who::Chat { approved },
        ),
    )
    .await;
    let (text, failed) = logged_withheld(
        inner,
        ASSISTANT_CLIENT,
        tool,
        phase,
        args,
        connection,
        result,
        withheld.as_deref(),
    );
    Reply {
        text,
        failed,
        withheld,
    }
}

/// What the log calls DBine's own assistant.
pub(super) const ASSISTANT_CLIENT: &str = "Asistente de DBine";

/// What a scheduled task's agent step may call: the read tools, plus
/// `execute` when the step allows changes.
pub const TASK_TOOLS: &[&str] = &[
    "list_connections",
    "list_databases",
    "list_objects",
    "describe_object",
    "index_usage",
    "sample_rows",
    "run_query",
    "explain",
    super::write::TOOL,
];

/// A connection an agent step may use, and the databases (none: all).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskScope {
    pub connection_id: String,
    pub databases: Vec<String>,
}

/// Called when a request of an agent step waits for the user (the OS
/// notification).
pub type OnRequest = Arc<dyn Fn(&ApprovalRequest) + Send + Sync>;

/// A scheduled task's agent step (tasks/agent.rs) as a caller of the tools:
/// its own client in the log and the approval dialog, only the step's
/// connections and databases, at the step's level.
pub struct TaskCaller {
    /// The task's name, for the approval dialog.
    pub task: String,
    /// The log's and the dialog's client: "Tarea «name»", and the id
    /// "approve all" is kept under (`task:<id>`).
    pub client: McpClient,
    pub connections: Vec<TaskScope>,
    /// `Read`, or `Write` when the step allows changes; a read-only or
    /// `prod` connection stays at `Read`.
    pub level: McpLevel,
    /// Data tools may return rows: a local model, or the step's opt-in to
    /// send data to a remote one.
    pub rows: bool,
    /// The run is in the app, which asks the user itself. Otherwise (the
    /// OS scheduler's `dbine --run-task`) the open DBine is asked through
    /// the state store (`relay`), and with DBine closed what needs approval
    /// is refused at once.
    pub interactive: bool,
    /// How long an approval waits for the answer.
    pub wait: Duration,
    pub on_request: Option<OnRequest>,
}

/// What an agent step's call did.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskOutcome {
    /// What the model gets.
    pub text: String,
    pub failed: bool,
    /// It didn't run for want of the user's approval: rejected, unanswered,
    /// or nobody to ask (DBine closed).
    pub refused: bool,
}

/// A scheduled task's agent step: the same tools, on its connections only,
/// logged under the task's name.
pub async fn task_call(
    inner: &Inner,
    caller: &TaskCaller,
    tool: &str,
    args: &Value,
) -> TaskOutcome {
    if tool == super::write::TOOL {
        return super::write::task_execute(inner, caller, args).await;
    }
    if !TASK_TOOLS.contains(&tool) {
        return TaskOutcome {
            text: format!("herramienta desconocida: {tool}"),
            failed: true,
            refused: false,
        };
    }
    let mut connection = String::new();
    let mut phase = None;
    let (result, withheld) = withholding(
        caller.rows,
        run(
            inner,
            tool,
            args,
            &mut connection,
            &mut phase,
            None,
            Who::Task(caller),
        ),
    )
    .await;
    let refused = matches!(phase, Some("rejected" | "timeout" | NO_USER));
    let (text, failed) = logged_withheld(
        inner,
        &caller.client.name,
        tool,
        phase,
        args,
        connection,
        result,
        withheld.as_deref(),
    );
    TaskOutcome {
        text,
        failed,
        refused,
    }
}

/// Who approves a read the engine can't enforce on the server.
#[derive(Clone, Copy)]
pub(crate) enum Who<'a> {
    /// An MCP client: DBine's approval dialog, as for `execute`.
    Mcp(&'a McpClient),
    /// DBine's assistant: the chat already showed the exact query and the
    /// user approved it (or approved the conversation's reads), before
    /// `assistant_call`; `approved: false` when the approval setting is
    /// off and nobody was asked.
    Chat { approved: bool },
    /// A scheduled task's agent step.
    Task(&'a TaskCaller),
}

/// The exact query a read of rows will run, for the user to approve first:
/// the engine's browse query for sample_rows, the model's own for
/// run_query and explain. An error (no such object) goes to the model.
pub async fn assistant_preview(
    inner: &Inner,
    conn: &SavedConnection,
    tool: &str,
    args: &Value,
) -> Result<String, String> {
    let db = args.get("database").and_then(Value::as_str).unwrap_or("");
    match tool {
        "sample_rows" => {
            let obj = find_object(inner, conn, db, arg(args, "object")?).await?;
            let limit = arg_num(args, "limit", 20, SAMPLE_MAX);
            let entry = inner
                .state
                .session(&crate::state::meta_key(&conn.id, db), &conn.id, db)
                .await
                .map_err(|e| failure(conn, e))?;
            let query = entry.session.lock().await.browse_query(&obj, limit as u32);
            Ok(query)
        }
        "run_query" | "explain" => Ok(arg(args, "query")?.to_string()),
        other => Err(format!("herramienta desconocida: {other}")),
    }
}

/// The log entry of a call; `phase` names how a read ran (`run_query:enforced`,
/// `run_query:approved`…) or why it didn't (`run_query:rejected`).
fn logged(
    inner: &Inner,
    client: &str,
    tool: &str,
    phase: Option<&str>,
    args: &Value,
    connection: String,
    result: Result<Done, String>,
) -> (String, bool) {
    logged_withheld(inner, client, tool, phase, args, connection, result, None)
}

/// [`logged`], with the engine's error the model didn't get (`withheld`)
/// in the log in place of [`ERROR_WITHHELD`].
#[allow(clippy::too_many_arguments)]
fn logged_withheld(
    inner: &Inner,
    client: &str,
    tool: &str,
    phase: Option<&str>,
    args: &Value,
    connection: String,
    result: Result<Done, String>,
    withheld: Option<&str>,
) -> (String, bool) {
    let (ok, rows, error) = match &result {
        Ok(d) => (true, d.rows, None),
        Err(e) => (
            false,
            None,
            Some(match withheld {
                Some(w) => e.replace(ERROR_WITHHELD, w),
                None => e.clone(),
            }),
        ),
    };
    inner.activity.record(&ActivityEntry {
        id: 0,
        at: chrono::Utc::now().to_rfc3339(),
        client: client.to_string(),
        connection,
        database: database_of(args),
        tool: match phase {
            Some(p) => format!("{tool}:{p}"),
            None => tool.to_string(),
        },
        summary: summary(tool, args),
        code: code_of(tool, args),
        ok,
        rows,
        error,
    });
    match result {
        Ok(d) => (d.text, false),
        Err(e) => (e, true),
    }
}

/// The call's arguments for the log: names, and the query cut short.
pub(super) fn summary(tool: &str, args: &Value) -> String {
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let where_ = [s("database"), s("object")]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(".");
    match tool {
        "run_query" | "explain" | super::write::TOOL => {
            let q = s(if tool == super::write::TOOL {
                "code"
            } else {
                "query"
            })
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
            let q = cut(&q, 200);
            if where_.is_empty() {
                q
            } else {
                format!("[{where_}] {q}")
            }
        }
        _ => where_,
    }
}

/// The query or code a call ran or asked to run, whole, for the log (and a
/// session's notebook); `None` for the other tools.
pub(super) fn code_of(tool: &str, args: &Value) -> Option<String> {
    let key = match tool {
        "run_query" | "explain" => "query",
        super::write::TOOL => "code",
        _ => return None,
    };
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

/// The database a call named ("" when none).
pub(super) fn database_of(args: &Value) -> String {
    args.get("database")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

pub(super) fn arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("falta el argumento «{key}»"))
}

pub(super) fn arg_num(args: &Value, key: &str, default: u64, max: u64) -> u64 {
    args.get(key)
        .and_then(Value::as_u64)
        .unwrap_or(default)
        .clamp(1, max)
}

async fn run(
    inner: &Inner,
    tool: &str,
    args: &Value,
    connection: &mut String,
    phase: &mut Option<&'static str>,
    on: Option<(SavedConnection, McpLevel)>,
    who: Who<'_>,
) -> Result<Done, String> {
    let default = load_config(&inner.state).default_level;
    if tool == "list_connections" {
        return match who {
            Who::Task(caller) => task_connections(inner, caller),
            _ => list_connections(inner, default),
        };
    }
    let (conn, level) = match (on, who) {
        (Some(c), _) => c,
        (None, Who::Task(caller)) => find_task_connection(inner, caller, arg(args, "connection")?)?,
        (None, _) => find_connection(inner, arg(args, "connection")?, default)?,
    };
    *connection = conn.name.clone();
    // An agent step's code DBine can't place within its databases: the user
    // approves it first, whatever the approval setting (scope.rs).
    let mut unsure = false;
    let needs = match tool {
        "sample_rows" | "run_query" | "explain" => McpLevel::Read,
        _ => McpLevel::Schema,
    };
    if let Who::Task(caller) = who {
        if needs == McpLevel::Read && !caller.rows {
            return Err(format!(
                "{tool} lee datos de las tablas, y este paso no permite enviar datos al proveedor de IA: solo lee la estructura."
            ));
        }
        if tool != "list_databases" {
            check_task_database(caller, &conn, arg(args, "database")?)?;
        }
        if matches!(tool, "run_query" | "explain") {
            unsure = check_task_code(caller, &conn, arg(args, "query")?)?;
        }
    }
    if level < needs {
        return Err(format!(
            "la conexión «{}» tiene el nivel «{}» por MCP y {tool} necesita «{}». El usuario lo puede cambiar en DBine, en la conexión o en Configuración › MCP.",
            conn.name,
            level.label(),
            needs.label()
        ));
    }
    let db = if tool == "list_databases" {
        ""
    } else {
        arg(args, "database")?
    };
    match tool {
        "list_databases" => {
            let mut dbs = inner
                .state
                .meta_read(&conn.id, "", META_LIMIT, |s| Box::pin(s.list_databases()))
                .await
                .map_err(|e| failure(&conn, e))?;
            if let Who::Task(caller) = who {
                let allowed = task_databases(caller, &conn);
                if !allowed.is_empty() {
                    dbs.retain(|d| allowed.iter().any(|a| a == d));
                }
            }
            let n = dbs.len() as u64;
            let text = if dbs.is_empty() {
                "(this engine has no databases: use database \"\")".to_string()
            } else {
                dbs.join("\n")
            };
            Ok(Done {
                text,
                rows: Some(n),
            })
        }
        "list_objects" => {
            let objects = inner
                .state
                .meta_read(&conn.id, db, META_LIMIT, |s| Box::pin(s.list_objects()))
                .await
                .map_err(|e| failure(&conn, e))?;
            let mut lines: Vec<String> = objects
                .iter()
                .take(LIST_MAX)
                .map(|o| {
                    let name = qualified(o.schema.as_deref(), &o.name);
                    match &o.parent {
                        Some(p) => format!("{} {name} (on {p})", o.kind),
                        None => format!("{} {name}", o.kind),
                    }
                })
                .collect();
            if objects.len() > LIST_MAX {
                lines.push(format!("… {} more not shown", objects.len() - LIST_MAX));
            }
            if lines.is_empty() {
                lines.push("(no objects)".into());
            }
            Ok(Done {
                text: lines.join("\n"),
                rows: Some(objects.len() as u64),
            })
        }
        "describe_object" => describe(inner, &conn, db, arg(args, "object")?).await,
        "index_usage" => match args
            .get("object")
            .and_then(Value::as_str)
            .filter(|o| !o.trim().is_empty())
        {
            Some(o) => index_usage(inner, &conn, db, o).await,
            None => index_overview(inner, &conn, db).await,
        },
        "sample_rows" => {
            let fmt = result_format(inner, args, matches!(who, Who::Mcp(_)))?;
            let obj = find_object(inner, &conn, db, arg(args, "object")?).await?;
            let limit = arg_num(args, "limit", 20, SAMPLE_MAX);
            let entry = inner
                .state
                .session(&crate::state::meta_key(&conn.id, db), &conn.id, db)
                .await
                .map_err(|e| failure(&conn, e))?;
            let query = entry.session.lock().await.browse_query(&obj, limit as u32);
            let out = run_read_only(
                inner,
                &conn,
                db,
                Op::Execute(query, limit as usize),
                Duration::from_secs(TIMEOUT_DEFAULT),
            )
            .await?;
            Ok(results_as(&out, limit, fmt))
        }
        "run_query" => {
            let query = arg(args, "query")?;
            let fmt = result_format(inner, args, matches!(who, Who::Mcp(_)))?;
            refuse_writes(&conn, query, phase)?;
            let max = arg_num(args, "max_rows", QUERY_DEFAULT, QUERY_MAX);
            let limit = Duration::from_secs(arg_num(
                args,
                "timeout_seconds",
                TIMEOUT_DEFAULT,
                TIMEOUT_MAX,
            ));
            // Nothing connects before the user approves what DBine can't
            // place.
            let session = match unsure {
                true => None,
                false => Some(read_only_session(inner, &conn, db).await?),
            };
            let routed = reads::route(
                !unsure && approval_free(&conn, query),
                async {
                    let Some((key, entry)) = &session else {
                        return Ok(Attempt::NotEnforced);
                    };
                    if !extension_calls_ok(inner, key, entry, &conn, query, limit).await {
                        return Ok(Attempt::NotEnforced);
                    }
                    match run_op(
                        inner,
                        key,
                        entry.clone(),
                        Op::ReadOnly(query.to_string(), max as usize),
                        limit,
                    )
                    .await
                    {
                        Ok(out) => Ok(Attempt::Done(out)),
                        Err(RunFail::Unsupported) => Ok(Attempt::NotEnforced),
                        Err(RunFail::Failed(e)) => Err(e),
                    }
                },
                approve_read(inner, who, tool, args, &conn, db, query, unsure),
                run_read_only(
                    inner,
                    &conn,
                    db,
                    Op::Execute(query.to_string(), max as usize),
                    limit,
                ),
            )
            .await;
            let (out, how) = routed_phase(routed, phase)?;
            Ok(approved_head(how, results_as(&out, max, fmt)))
        }
        "explain" => {
            let query = arg(args, "query")?;
            let driver = dbine_drivers::find(&conn.config.driver).ok_or_else(|| {
                format!("esta versión no incluye el driver '{}'", conn.config.driver)
            })?;
            if !driver.supports_explain() {
                return Err(format!(
                    "{} no ofrece planes de ejecución",
                    driver.info().name
                ));
            }
            refuse_writes(&conn, query, phase)?;
            let limit = Duration::from_secs(TIMEOUT_DEFAULT);
            let session = match unsure {
                true => None,
                false => Some(read_only_session(inner, &conn, db).await?),
            };
            // An estimated plan runs nothing where the engine enforces reads
            // (asked with a trivial read, `Op::Probe`: only `Unsupported`
            // says it can't). Elsewhere (SQL Server runs the batch under SHOWPLAN)
            // the guard alone isn't a boundary: the user approves it first.
            // A function outside the allowlist asks too: the planner may
            // run one (a user's function declared IMMUTABLE).
            let routed = reads::route(
                !unsure && approval_free(&conn, query),
                async {
                    let Some((key, entry)) = &session else {
                        return Ok(Attempt::NotEnforced);
                    };
                    if !extension_calls_ok(inner, key, entry, &conn, query, limit).await {
                        return Ok(Attempt::NotEnforced);
                    }
                    match run_op(inner, key, entry.clone(), Op::Probe, limit).await {
                        Err(RunFail::Unsupported) => Ok(Attempt::NotEnforced),
                        _ => run_on(
                            inner,
                            key,
                            entry.clone(),
                            Op::Explain(query.to_string()),
                            limit,
                        )
                        .await
                        .map(Attempt::Done),
                    }
                },
                approve_read(inner, who, tool, args, &conn, db, query, unsure),
                run_read_only(inner, &conn, db, Op::Explain(query.to_string()), limit),
            )
            .await;
            let (out, how) = routed_phase(routed, phase)?;
            Ok(approved_head(how, plans_text(&out)))
        }
        _ => Err(format!("herramienta desconocida: {tool}")),
    }
}

fn list_connections(inner: &Inner, default: McpLevel) -> Result<Done, String> {
    let conns = inner
        .state
        .store
        .list_connections()
        .map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    for c in &conns {
        let level = effective_level(c, default).level;
        if level < McpLevel::Schema {
            continue;
        }
        let engine = dbine_drivers::find(&c.config.driver)
            .map(|d| d.info().name)
            .unwrap_or(c.config.driver.as_str());
        lines.push(format!(
            "{} | {} | {} | id {}",
            c.name,
            engine,
            level.as_str(),
            c.id
        ));
    }
    let n = lines.len() as u64;
    let text = if lines.is_empty() {
        "(no connections are available to MCP: the user can enable them in DBine, Settings › MCP)"
            .to_string()
    } else {
        format!("name | engine | level | id\n{}", lines.join("\n"))
    };
    Ok(Done {
        text,
        rows: Some(n),
    })
}

/// The connection a client named, with its effective level. A connection
/// that doesn't exist and one MCP can't see answer the same.
pub(super) fn find_connection(
    inner: &Inner,
    wanted: &str,
    default: McpLevel,
) -> Result<(SavedConnection, McpLevel), String> {
    let conns = inner
        .state
        .store
        .list_connections()
        .map_err(|e| e.to_string())?;
    let visible: Vec<(SavedConnection, McpLevel)> = conns
        .into_iter()
        .map(|c| {
            let l = effective_level(&c, default).level;
            (c, l)
        })
        .filter(|(_, l)| *l >= McpLevel::Schema)
        .collect();
    let wanted = wanted.trim();
    if let Some(hit) = visible.iter().find(|(c, _)| c.id == wanted) {
        return Ok(hit.clone());
    }
    let named: Vec<_> = visible
        .into_iter()
        .filter(|(c, _)| c.name.trim().eq_ignore_ascii_case(wanted))
        .collect();
    match named.len() {
        1 => Ok(named.into_iter().next().unwrap()),
        0 => Err(format!("no hay ninguna conexión «{wanted}» disponible por MCP (list_connections muestra las que hay)")),
        _ => Err(format!("hay varias conexiones llamadas «{wanted}»: indicá su id (list_connections)")),
    }
}

/// A command error as the client sees it, without asking for things MCP
/// can't give (a password prompt, trusting an SSH host).
pub(super) fn failure(conn: &SavedConnection, e: CommandError) -> String {
    match e {
        CommandError::PasswordRequired(_) => format!(
            "la conexión «{}» necesita la contraseña: el usuario tiene que conectarse una vez desde DBine en esta sesión",
            conn.name
        ),
        CommandError::SshUnknownHost { .. } => format!(
            "el servidor SSH del túnel de «{}» no está verificado: el usuario tiene que conectarse una vez desde DBine",
            conn.name
        ),
        // Never the command (it may carry a password) nor the alias.
        CommandError::SshProxyCommand { .. } => format!(
            "el túnel SSH de «{}» ejecuta un ProxyCommand sin confirmar: el usuario tiene que conectarse una vez desde DBine",
            conn.name
        ),
        e => {
            let text = e.to_string();
            let kept = WITHHELD.try_with(|w| *w.borrow_mut() = Some(text.clone()));
            match kept {
                Ok(()) => ERROR_WITHHELD.to_string(),
                Err(_) => text,
            }
        }
    }
}

fn qualified(schema: Option<&str>, name: &str) -> String {
    match schema.filter(|s| !s.is_empty()) {
        Some(s) => format!("{s}.{name}"),
        None => name.to_string(),
    }
}

/// The object `wanted` names (`schema.name` or `name`, any case).
async fn find_object(
    inner: &Inner,
    conn: &SavedConnection,
    db: &str,
    wanted: &str,
) -> Result<ObjectRef, String> {
    let objects = inner
        .state
        .meta_read(&conn.id, db, META_LIMIT, |s| Box::pin(s.list_objects()))
        .await
        .map_err(|e| failure(conn, e))?;
    let wanted = wanted.trim();
    let matches = |o: &&dbine_driver::DbObject| {
        qualified(o.schema.as_deref(), &o.name).eq_ignore_ascii_case(wanted)
            || o.name.eq_ignore_ascii_case(wanted)
    };
    // An exact qualified name beats a bare name found in several schemas.
    let exact: Vec<_> = objects
        .iter()
        .filter(|o| qualified(o.schema.as_deref(), &o.name) == wanted)
        .collect();
    let hits: Vec<_> = if exact.len() == 1 {
        exact
    } else {
        objects.iter().filter(matches).collect()
    };
    let hits: Vec<_> = if hits.len() > 1 && hits.iter().any(|o| o.parent.is_none()) {
        hits.into_iter().filter(|o| o.parent.is_none()).collect()
    } else {
        hits
    };
    match hits.as_slice() {
        [o] => Ok(ObjectRef {
            kind: o.kind.clone(),
            schema: o.schema.clone(),
            name: o.name.clone(),
        }),
        [] => Err(format!(
            "no existe el objeto «{wanted}» en «{db}» (list_objects muestra los que hay)"
        )),
        many => Err(format!(
            "«{wanted}» coincide con varios objetos: {}. Indicá el esquema.",
            many.iter()
                .take(10)
                .map(|o| qualified(o.schema.as_deref(), &o.name))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Tables an overview reads at most, and for how long.
const OVERVIEW_TABLES: usize = 400;
const OVERVIEW_TIME: Duration = Duration::from_secs(120);

/// An index as index_usage lists it: kind, key and included columns, a
/// vector index's settings ([`vector_settings`]), size, reads and writes,
/// share and flags.
fn usage_line(i: &dbine_driver::IndexUsage, writes_counted: bool) -> String {
    let mut flags = Vec::new();
    if i.primary_key {
        flags.push("PK");
    }
    if i.unique {
        flags.push("UNIQUE");
    }
    if i.disabled {
        flags.push("DISABLED");
    }
    if i.unused {
        flags.push("UNUSED (written, never read)");
    }
    let share = i
        .read_share
        .map(|r| format!(" share {:.0}%", r * 100.0))
        .unwrap_or_default();
    let writes = if writes_counted {
        format!(" writes {}", i.updates)
    } else {
        String::new()
    };
    let size = i.size_kb.map(|k| format!(" {k} KB")).unwrap_or_default();
    format!(
        "  {} {} ({}){}{}{} reads {} (seeks {}, scans {}, lookups {}){writes}{share}{}",
        i.name,
        i.kind,
        i.key_columns.join(", "),
        if i.included_columns.is_empty() {
            String::new()
        } else {
            format!(" include ({})", i.included_columns.join(", "))
        },
        i.vector.as_ref().map(vector_settings).unwrap_or_default(),
        size,
        i.reads,
        i.seeks,
        i.scans,
        i.lookups,
        if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(", "))
        },
    )
}

/// An index as describe_object lists it: name, UNIQUE, columns, the
/// engine's kind and, for a vector index, its settings ([`vector_settings`]).
fn index_line(i: &dbine_driver::IndexDef) -> String {
    format!(
        "  {}{} ({}){}{}",
        i.name,
        if i.unique { " UNIQUE" } else { "" },
        i.columns.join(", "),
        i.kind
            .as_deref()
            .map(|k| format!(" {k}"))
            .unwrap_or_default(),
        i.vector.as_ref().map(vector_settings).unwrap_or_default()
    )
}

/// A vector index's settings for the assistant: the algorithm, the
/// distance metric (a similarity query uses the index only with that
/// metric's operator or function) and the build parameters, in the
/// engine's names as the driver gives them; a setting the driver doesn't
/// state is the engine's default.
fn vector_settings(v: &dbine_driver::VectorIndex) -> String {
    let mut parts = Vec::new();
    if let Some(a) = v
        .algorithm
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        parts.push(format!("algorithm {a}"));
    }
    parts.push(format!(
        "metric {}",
        v.metric
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("engine default")
    ));
    parts.extend(
        v.params
            .iter()
            .filter(|(_, x)| !x.trim().is_empty())
            .map(|(k, x)| format!("{k}={}", x.trim())),
    );
    format!(" [vector index: {}]", parts.join(", "))
}

/// index_usage without an object: every table of the database, summed up in
/// what an analysis needs (unused, disabled, never read), not every index.
async fn index_overview(inner: &Inner, conn: &SavedConnection, db: &str) -> Result<Done, String> {
    let objects = inner
        .state
        .meta_read(&conn.id, db, META_LIMIT, |s| Box::pin(s.list_objects()))
        .await
        .map_err(|e| failure(conn, e))?;
    let tables: Vec<ObjectRef> = objects
        .iter()
        .filter(|o| o.kind == kinds::TABLE || o.kind == kinds::COLLECTION)
        .map(|o| ObjectRef {
            kind: o.kind.clone(),
            schema: o.schema.clone(),
            name: o.name.clone(),
        })
        .collect();
    let start = std::time::Instant::now();
    let (mut read, mut total, mut since, mut no_stats) = (0usize, 0usize, None, false);
    let (mut unused, mut disabled, mut idle) = (Vec::new(), Vec::new(), Vec::new());
    for t in tables.iter().take(OVERVIEW_TABLES) {
        if start.elapsed() > OVERVIEW_TIME {
            break;
        }
        let o = t.clone();
        let Ok(Some(r)) = inner
            .state
            .meta_read(&conn.id, db, META_LIMIT, move |s| {
                Box::pin(async move { s.index_usage(&o).await })
            })
            .await
        else {
            continue;
        };
        let r = r.derived();
        read += 1;
        since = since.or(r.since.clone());
        no_stats |= !r.stats_available;
        let table = qualified(t.schema.as_deref(), &t.name);
        for i in &r.indexes {
            total += 1;
            let line = format!(
                "  {table}.{} ({}; {}){}{}",
                i.name,
                i.kind,
                i.key_columns.join(", "),
                i.vector.as_ref().map(vector_settings).unwrap_or_default(),
                i.size_kb.map(|k| format!(" {k} KB")).unwrap_or_default()
            );
            if i.disabled {
                disabled.push(line);
            } else if i.unused {
                unused.push(format!("{line} writes {}", i.updates));
            } else if r.stats_available && i.reads == 0 && !i.primary_key {
                idle.push(line);
            }
        }
    }
    let mut out = vec![format!(
        "{read} of {} tables read in {db}{}, {total} indexes{}",
        tables.len(),
        if read < tables.len() {
            " (stopped early: too many tables or too slow; ask index_usage per table for the rest)"
        } else {
            ""
        },
        since
            .map(|s| format!("; counters since {s}"))
            .unwrap_or_default()
    )];
    if no_stats {
        out.push("usage counters not available for some tables (permissions or engine): judge only by structure there".into());
    }
    let mut section = |title: &str, lines: Vec<String>| {
        out.push(format!("{title}: {}", lines.len()));
        out.extend(lines.into_iter().take(200));
    };
    section(
        "UNUSED (written, never read: they cost on every write)",
        unused,
    );
    section("DISABLED", disabled);
    section("never read nor written (no evidence either way)", idle);
    Ok(Done {
        rows: Some(total as u64),
        text: out.join("\n"),
    })
}

async fn index_usage(
    inner: &Inner,
    conn: &SavedConnection,
    db: &str,
    wanted: &str,
) -> Result<Done, String> {
    let obj = find_object(inner, conn, db, wanted).await?;
    let o = obj.clone();
    let report = inner
        .state
        .meta_read(&conn.id, db, META_LIMIT, move |s| {
            Box::pin(async move { s.index_usage(&o).await })
        })
        .await
        .map_err(|e| failure(conn, e))?;
    let Some(report) = report.map(dbine_driver::IndexUsageReport::derived) else {
        return Err(format!(
            "{} no informa el uso de índices",
            conn.config.driver
        ));
    };
    let name = qualified(obj.schema.as_deref(), &obj.name);
    let mut out = vec![format!(
        "indexes of {name}{}",
        report
            .since
            .as_deref()
            .map(|s| format!(" (counters since {s})"))
            .unwrap_or_default()
    )];
    if !report.stats_available {
        out.push(format!(
            "usage counters not available{}",
            report
                .note
                .as_deref()
                .map(|n| format!(": {n}"))
                .unwrap_or_default()
        ));
    }
    out.extend(
        report
            .indexes
            .iter()
            .map(|i| usage_line(i, report.writes_counted)),
    );
    if report.indexes.is_empty() {
        out.push("  (no indexes)".into());
    }
    Ok(Done {
        rows: Some(report.indexes.len() as u64),
        text: out.join("\n"),
    })
}

async fn describe(
    inner: &Inner,
    conn: &SavedConnection,
    db: &str,
    wanted: &str,
) -> Result<Done, String> {
    let obj = find_object(inner, conn, db, wanted).await?;
    let o = obj.clone();
    let columns = inner
        .state
        .meta_read(&conn.id, db, META_LIMIT, move |s| {
            Box::pin(async move { s.columns(&o).await })
        })
        .await
        .map_err(|e| failure(conn, e))?;
    let name = qualified(obj.schema.as_deref(), &obj.name);
    let mut out = vec![format!("{} {name}", obj.kind), "columns:".to_string()];
    for c in &columns {
        let mut line = format!(
            "  {} {}",
            c.name,
            if c.data_type.is_empty() {
                "?"
            } else {
                &c.data_type
            }
        );
        line.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
        if c.primary_key {
            line.push_str(" PK");
        }
        if c.auto_increment {
            line.push_str(" auto-increment");
        }
        if let Some(d) = &c.default_value {
            line.push_str(&format!(" default {}", cut(d, 80)));
        }
        out.push(line);
    }
    if columns.is_empty() {
        out.push("  (no columns reported)".into());
    }
    // Keys and indexes come with the whole database's structure.
    if obj.kind == kinds::TABLE || obj.kind == kinds::COLLECTION {
        match inner
            .state
            .meta_read_on(crate::state::Lane::Long, &conn.id, db, SCHEMA_LIMIT, |s| {
                Box::pin(s.database_schema())
            })
            .await
        {
            Ok(tables) => {
                if let Some(t) = tables.iter().find(|t| {
                    t.name == obj.name
                        && t.schema.as_deref().unwrap_or("") == obj.schema.as_deref().unwrap_or("")
                }) {
                    if let Some(pk) = &t.primary_key {
                        out.push(format!("primary key: ({})", pk.columns.join(", ")));
                    }
                    if !t.foreign_keys.is_empty() {
                        out.push("foreign keys:".into());
                        for fk in &t.foreign_keys {
                            let mut line = format!(
                                "  {}({}) -> {}({})",
                                fk.name
                                    .as_deref()
                                    .map(|n| format!("{n} "))
                                    .unwrap_or_default(),
                                fk.columns.join(", "),
                                qualified(fk.ref_schema.as_deref(), &fk.ref_table),
                                fk.ref_columns.join(", ")
                            );
                            if let Some(d) = &fk.on_delete {
                                line.push_str(&format!(" ON DELETE {d}"));
                            }
                            if let Some(u) = &fk.on_update {
                                line.push_str(&format!(" ON UPDATE {u}"));
                            }
                            out.push(line);
                        }
                    }
                    if !t.indexes.is_empty() {
                        out.push("indexes:".into());
                        out.extend(t.indexes.iter().map(index_line));
                    }
                    if let Some(c) = t.comment.as_deref().filter(|c| !c.is_empty()) {
                        out.push(format!("comment: {}", cut(c, 500)));
                    }
                }
            }
            Err(e) => out.push(format!(
                "(keys and indexes unavailable: {})",
                failure(conn, e)
            )),
        }
    }
    Ok(Done {
        text: out.join("\n"),
        rows: Some(columns.len() as u64),
    })
}

/// For SQL engines, refuse a write before it reaches the server (the
/// read-only session would refuse it too, with the session's own reading;
/// this says why up front), read as the driver reads it. Its default mode
/// only: a read in it isn't refused here, and the read-only session reads
/// the text again in the mode its server is in (`ReadOnlySession`, with the
/// session's `effective_script_dialect`), so a write only another mode sees
/// is refused there. Other engines refuse writes in their read-only mode.
pub(super) fn refuse_writes_in(
    driver: &dyn dbine_driver::Driver,
    query: &str,
) -> Result<(), String> {
    if driver.info().language == Language::Sql {
        if let Some(kw) = dbine_driver::read_only::first_write_for(query, &driver.script_dialect())
        {
            return Err(format!(
                "DBine solo permite lecturas por MCP: la consulta tiene una sentencia {kw}"
            ));
        }
    }
    Ok(())
}

/// Whether `query` may skip the approval where the engine enforces reads:
/// it calls only side-effect-free built-ins (`reads::approval_free`; for
/// Weaviate's GraphQL, one query that calls no model module; for HelixDB,
/// one native read batch), or, in DAX,
/// it's a single query as the driver's own splitter cuts it
/// (`reads::dax_approval_free`).
fn approval_free(conn: &SavedConnection, query: &str) -> bool {
    dbine_drivers::find(&conn.config.driver).is_some_and(|d| {
        let info = d.info();
        if info.language == Language::Dax {
            return reads::dax_approval_free(&d.split_script(query)).is_ok();
        }
        reads::approval_free(
            info.language,
            info.id,
            info.dialect,
            &d.script_dialect(),
            query,
        )
        .is_ok()
    })
}

/// Before a read that calls an extension's vector functions (pgvector's,
/// `reads::vector_extension`) skips the approval: whether the server says
/// every function of those names is the extension's or a built-in, asked
/// on the read-only session. `false` (a user's function of that name, in
/// any schema, or the check failed): the user approves the read instead.
async fn extension_calls_ok(
    inner: &Inner,
    key: &str,
    entry: &Arc<SessionEntry>,
    conn: &SavedConnection,
    query: &str,
    limit: Duration,
) -> bool {
    let Some(driver) = dbine_drivers::find(&conn.config.driver) else {
        return false;
    };
    let id = driver.info().id;
    let Some(extension) = reads::vector_extension(id) else {
        return true;
    };
    let names = reads::extension_calls(id, &driver.script_dialect(), query);
    if names.is_empty() {
        return true;
    }
    let sql = reads::extension_check_sql(extension, &names);
    match run_op(inner, key, entry.clone(), Op::ReadOnly(sql, 1), limit).await {
        Ok(out) => only_zero(&out),
        Err(RunFail::Failed(e)) => {
            tracing::debug!(%e, "mcp: the extension's functions weren't checked");
            false
        }
        Err(RunFail::Unsupported) => false,
    }
}

/// Whether a one-cell result says 0.
fn only_zero(out: &QueryOutcome) -> bool {
    let cell = out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())
        .and_then(|r| r.rows.first())
        .and_then(|row| row.first());
    match cell {
        Some(Value::Number(n)) => n.as_u64() == Some(0),
        Some(Value::String(s)) => s.trim() == "0",
        _ => false,
    }
}

/// `refuse_writes_in` for the connection's engine. A write it refuses is
/// logged under its own step (`run_query:refused`), apart from a read that
/// failed.
fn refuse_writes(
    conn: &SavedConnection,
    query: &str,
    phase: &mut Option<&'static str>,
) -> Result<(), String> {
    let driver = dbine_drivers::find(&conn.config.driver)
        .ok_or_else(|| format!("esta versión no incluye el driver '{}'", conn.config.driver))?;
    let language = driver.info().language;
    // DAX: only queries; the driver's own commands (permissions, renames)
    // change the model.
    let write = if language == Language::Dax {
        dbine_driver::read_only::dax_first_write(&driver.split_script(query)).map(|kw| {
            format!("DBine solo permite lecturas por MCP: la consulta tiene un comando {kw}")
        })
    } else {
        refuse_writes_in(driver.as_ref(), query).err()
    };
    match write {
        Some(e) => {
            *phase = Some(REFUSED);
            Err(e)
        }
        None => Ok(()),
    }
}

pub(super) enum Op {
    Execute(String, usize),
    Explain(String),
    /// `Session::run_read_only`: one statement as a read the server enforces.
    ReadOnly(String, usize),
    /// `run_read_only` of `SELECT 1`: whether the engine enforces reads at
    /// all. Only `Unsupported` says no (an engine whose language has no
    /// `SELECT 1` answers `Unsupported` before reading the statement, or an
    /// error that still means it enforces reads).
    Probe,
}

/// Why `run_op` failed.
pub(super) enum RunFail {
    /// `run_read_only` isn't there: the engine (or its driver host) can't
    /// enforce the read on the server.
    Unsupported,
    Failed(String),
}

/// The routed read's log step, and its error as the client sees it.
fn routed_phase(
    routed: Result<(QueryOutcome, How), Refused>,
    phase: &mut Option<&'static str>,
) -> Result<(QueryOutcome, How), String> {
    match routed {
        Ok((out, how)) => {
            *phase = Some(how.phase());
            Ok((out, how))
        }
        Err(r) => {
            *phase = Some(r.phase);
            Err(r.message)
        }
    }
}

/// An MCP client is told the user approved the read in DBine.
fn approved_head(how: How, mut done: Done) -> Done {
    if how == How::Approved {
        done.text = format!(
            "{}\n\n{}",
            "Aprobado por el usuario y ejecutado.", done.text
        );
    }
    done
}

/// The user's approval of a read the engine can't enforce: DBine's dialog
/// for an MCP client or an agent step (the log gets the request first, as
/// for `execute`); DBine's assistant was already approved in the chat.
/// With the approval setting off nobody is asked; an agent step running
/// with DBine closed is refused at once while it's on. An agent step's
/// read DBine can't place within its databases (`unsure`) asks whatever the
/// setting.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn approve_read(
    inner: &Inner,
    who: Who<'_>,
    tool: &str,
    args: &Value,
    conn: &SavedConnection,
    db: &str,
    code: &str,
    unsure: bool,
) -> Result<How, Refused> {
    let required = super::policy::required(&inner.state) || unsure;
    let no_user = if unsure {
        UNSURE_NO_USER
    } else {
        NO_USER_MESSAGE
    };
    let (client, wait, task) = match who {
        Who::Chat { approved: true } => return Ok(How::ApprovedInChat),
        Who::Chat { approved: false } if required => {
            return Err(Refused {
                message: NEEDS_APPROVAL.into(),
                phase: "rejected",
            })
        }
        _ if !required => return Ok(How::Unasked),
        Who::Chat { .. } => return Ok(How::Unasked),
        Who::Mcp(client) => (client, APPROVAL_TIMEOUT, None),
        Who::Task(caller) if !can_ask(inner, caller) => {
            return Err(Refused {
                message: no_user.into(),
                phase: NO_USER,
            })
        }
        Who::Task(caller) => (&caller.client, caller.wait, Some(caller.task.as_str())),
    };
    let request =
        super::write::approval_request(ApprovalKind::Read, client, conn, db, code, wait, task)
            .map_err(|message| Refused {
                message,
                phase: "request",
            })?;
    inner.activity.record(&ActivityEntry {
        id: 0,
        at: chrono::Utc::now().to_rfc3339(),
        client: client.name.clone(),
        connection: conn.name.clone(),
        database: database_of(args),
        tool: format!("{tool}:request"),
        summary: summary(tool, args),
        code: code_of(tool, args),
        ok: true,
        rows: None,
        error: None,
    });
    let outcome = match who {
        Who::Task(caller) => ask_task(inner, caller, request).await,
        _ => inner.approvals.ask(request, wait).await,
    };
    match outcome {
        Outcome::Approved => Ok(How::Approved),
        Outcome::AutoApproved => Ok(How::AutoApproved),
        Outcome::NotAsked => Ok(How::Unasked),
        Outcome::Rejected => Err(Refused {
            message: "Rechazado por el usuario en DBine: no se ejecutó nada.".into(),
            phase: "rejected",
        }),
        Outcome::NoUser => Err(Refused {
            message: no_user.into(),
            phase: NO_USER,
        }),
        Outcome::TimedOut => Err(Refused {
            message: format!(
                "Sin respuesta del usuario en {} segundos: rechazado, no se ejecutó nada.",
                wait.as_secs()
            ),
            phase: "timeout",
        }),
    }
}

/// Whether someone can answer an agent step's request: the run is in the
/// app, or the OS scheduler runs it while DBine is open (its heartbeat).
pub(super) fn can_ask(inner: &Inner, caller: &TaskCaller) -> bool {
    caller.interactive || super::relay::gui_alive(&inner.state.store)
}

/// Ask the user about an agent step's call, with the system notification:
/// in DBine's dialog when the run is in the app; through the state store
/// when the OS scheduler runs it and DBine is open (`relay`), which refuses
/// it if DBine closes meanwhile.
pub(super) async fn ask_task(
    inner: &Inner,
    caller: &TaskCaller,
    request: ApprovalRequest,
) -> Outcome {
    if !can_ask(inner, caller) {
        return Outcome::NoUser;
    }
    if let Some(tell) = &caller.on_request {
        tell(&request);
    }
    if caller.interactive {
        inner.approvals.ask(request, caller.wait).await
    } else {
        super::relay::ask(inner, request, caller.wait).await
    }
}

/// What the AI is told when a call needs the user's approval and nobody
/// can give it: an agent step run by the OS scheduler, with DBine closed.
pub(super) const NO_USER_MESSAGE: &str = "Hace falta la aprobación del usuario y DBine está cerrado: no se ejecutó nada. Para que estos pasos corran sin aprobación, el usuario la puede desactivar en Configuración › IA.";

/// A call of DBine's assistant that reached the tools unapproved while the
/// approval setting is on (it never should: the chat asks first).
const NEEDS_APPROVAL: &str = "Hace falta la aprobación del usuario: no se ejecutó nada.";
/// What an agent step's call DBine can't place within its databases gets
/// with DBine closed: turning approvals off doesn't let it run.
pub(super) const UNSURE_NO_USER: &str = "DBine no puede confirmar que este código use solo las bases de datos de este paso, así que hace falta la aprobación del usuario, y DBine está cerrado: no se ejecutó nada. Nombrá solo esas bases, sin código dinámico.";

/// The connections an agent step may use, as list_connections shows them.
fn task_connections(inner: &Inner, caller: &TaskCaller) -> Result<Done, String> {
    let mut lines = Vec::new();
    for scope in &caller.connections {
        let Some(c) = inner
            .state
            .store
            .get_connection(&scope.connection_id)
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        let engine = dbine_drivers::find(&c.config.driver)
            .map(|d| d.info().name)
            .unwrap_or(c.config.driver.as_str());
        let dbs = if scope.databases.is_empty() {
            "all".to_string()
        } else {
            scope.databases.join(", ")
        };
        lines.push(format!(
            "{} | {} | {} | databases: {} | id {}",
            c.name,
            engine,
            task_level(&c, caller.level).as_str(),
            dbs,
            c.id
        ));
    }
    let n = lines.len() as u64;
    let text = if lines.is_empty() {
        // Only the model reads it (a raw string: not a UI message).
        r"(this step has no connections)".to_string()
    } else {
        format!(
            "name | engine | level | databases | id\n{}",
            lines.join("\n")
        )
    };
    Ok(Done {
        text,
        rows: Some(n),
    })
}

/// The step's level on a connection: a read-only or `prod` one never goes
/// above `read`.
pub(super) fn task_level(conn: &SavedConnection, level: McpLevel) -> McpLevel {
    if level > McpLevel::Read && cap_of(conn).is_some() {
        McpLevel::Read
    } else {
        level
    }
}

/// The connection an agent step named, if it's one of the step's. Another
/// one answers as if it didn't exist.
pub(super) fn find_task_connection(
    inner: &Inner,
    caller: &TaskCaller,
    wanted: &str,
) -> Result<(SavedConnection, McpLevel), String> {
    let wanted = wanted.trim();
    let mut named = Vec::new();
    for scope in &caller.connections {
        let Some(c) = inner
            .state
            .store
            .get_connection(&scope.connection_id)
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        if c.id == wanted {
            let level = task_level(&c, caller.level);
            return Ok((c, level));
        }
        if c.name.trim().eq_ignore_ascii_case(wanted) {
            named.push(c);
        }
    }
    match named.len() {
        1 => {
            let c = named.remove(0);
            let level = task_level(&c, caller.level);
            Ok((c, level))
        }
        0 => Err(format!(
            "la conexión «{wanted}» no es una de las de este paso: el agente solo usa las que el paso eligió (list_connections las muestra)"
        )),
        _ => Err(format!(
            "hay varias conexiones llamadas «{wanted}»: indicá su id (list_connections)"
        )),
    }
}

/// The databases the step allows on `conn` (none: all).
pub(super) fn task_databases<'a>(caller: &'a TaskCaller, conn: &SavedConnection) -> &'a [String] {
    caller
        .connections
        .iter()
        .find(|s| s.connection_id == conn.id)
        .map(|s| s.databases.as_slice())
        .unwrap_or(&[])
}

/// A database outside the step's list is refused.
pub(super) fn check_task_database(
    caller: &TaskCaller,
    conn: &SavedConnection,
    db: &str,
) -> Result<(), String> {
    let allowed = task_databases(caller, conn);
    if allowed.is_empty() || allowed.iter().any(|a| a == db) {
        return Ok(());
    }
    Err(format!(
        "la base «{db}» de «{}» no es una de las de este paso: el agente solo usa {}",
        conn.name,
        allowed.join(", ")
    ))
}

/// What an agent step's `code` names, when the step lists databases on
/// `conn` (scope.rs): a database outside the list is refused; `Ok(true)`
/// when DBine can't tell, and the user approves the call first whatever the
/// approval setting.
pub(super) fn check_task_code(
    caller: &TaskCaller,
    conn: &SavedConnection,
    code: &str,
) -> Result<bool, String> {
    let allowed = task_databases(caller, conn);
    if allowed.is_empty() {
        return Ok(false);
    }
    let Some(driver) = dbine_drivers::find(&conn.config.driver) else {
        return Ok(true);
    };
    match super::scope::check(driver.info(), &driver.script_dialect(), allowed, code) {
        super::scope::Scope::Inside => Ok(false),
        super::scope::Scope::Unsure => Ok(true),
        super::scope::Scope::Outside(db) => Err(format!(
            "el código nombra la base «{db}», que no es una de las de este paso: el agente solo usa {}",
            allowed.join(", ")
        )),
    }
}

/// A read-only session of MCP's own for the database: `cfg.read_only` is
/// forced, so SQL engines get the read-only decorator and the others their
/// own read-only mode. Kept between calls; editing the connection drops it.
async fn read_only_session(
    inner: &Inner,
    conn: &SavedConnection,
    db: &str,
) -> Result<(String, Arc<SessionEntry>), String> {
    let key = format!("mcp:{}:{db}", conn.id);
    if let Some(e) = inner.state.sessions.get(&key) {
        if e.connection_id == conn.id && e.database == db {
            return Ok((key, e.clone()));
        }
    }
    let entry = inner
        .state
        .dedicated_session(&key, &conn.id, db, true)
        .await
        .map_err(|e| failure(conn, e))?;
    Ok((key, entry))
}

async fn run_read_only(
    inner: &Inner,
    conn: &SavedConnection,
    db: &str,
    op: Op,
    limit: Duration,
) -> Result<QueryOutcome, String> {
    let (key, entry) = read_only_session(inner, conn, db).await?;
    run_on(inner, &key, entry, op, limit).await
}

/// Run `op` on the session `key` holds, within `limit`; on timeout the
/// statement is interrupted and the session dropped.
pub(super) async fn run_on(
    inner: &Inner,
    key: &str,
    entry: Arc<SessionEntry>,
    op: Op,
    limit: Duration,
) -> Result<QueryOutcome, String> {
    run_op(inner, key, entry, op, limit)
        .await
        .map_err(|e| match e {
            RunFail::Unsupported => Error::Unsupported(
                "este motor no asegura lecturas de solo lectura en el servidor".into(),
            )
            .to_string(),
            RunFail::Failed(e) => e,
        })
}

/// `run_on`, telling `Unsupported` of `run_read_only` apart.
pub(super) async fn run_op(
    inner: &Inner,
    key: &str,
    entry: Arc<SessionEntry>,
    op: Op,
    limit: Duration,
) -> Result<QueryOutcome, RunFail> {
    let mut out = QueryOutcome::default();
    let work = async {
        let mut s = entry.session.lock().await;
        match &op {
            Op::Execute(q, max) => s.execute(q, *max, &mut out).await,
            Op::Explain(q) => s.explain(q, false, 100, &mut out).await,
            Op::ReadOnly(q, max) => s.run_read_only(q, *max, &mut out).await,
            Op::Probe => s.run_read_only("SELECT 1", 1, &mut out).await,
        }
    };
    let enforced_call = matches!(op, Op::ReadOnly(..) | Op::Probe);
    match tokio::time::timeout(limit, work).await {
        Ok(Ok(())) => {}
        Ok(Err(Error::Unsupported(_))) if enforced_call => return Err(RunFail::Unsupported),
        Ok(Err(e)) => return Err(RunFail::Failed(e.to_string())),
        Err(_) => {
            if let Some(i) = &entry.interrupter {
                i();
            }
            entry.cancel.notify_waiters();
            inner
                .state
                .sessions
                .remove_if(key, |_, e| Arc::ptr_eq(e, &entry));
            return Err(RunFail::Failed(format!(
                "la consulta superó el límite de {} s y se canceló",
                limit.as_secs()
            )));
        }
    }
    if let Some(e) = out.error.take() {
        return Err(RunFail::Failed(e));
    }
    Ok(out)
}

fn cell(v: &Value) -> String {
    let s = match v {
        Value::Null => "NULL".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    cut(
        &s.replace('\r', "").replace('\n', "\\n").replace('\t', " "),
        CELL_MAX,
    )
}

/// The line after a result's rows: how many, and whether some were left out.
fn count_line(r: &StatementResult, shown_max: u64) -> String {
    let total = r.total_rows.max(r.rows.len() as u64);
    if r.truncated || total > r.rows.len() as u64 {
        format!(
            "({} of {total} rows shown; limit {shown_max})",
            r.rows.len()
        )
    } else {
        format!("({} rows)", r.rows.len())
    }
}

fn table_text(r: &StatementResult, shown_max: u64) -> String {
    let mut lines = vec![r
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect::<Vec<_>>()
        .join(" | ")];
    for row in &r.rows {
        lines.push(row.iter().map(cell).collect::<Vec<_>>().join(" | "));
    }
    lines.push(count_line(r, shown_max));
    lines.join("\n")
}

/// A cell for TOON: its strings cut as the text table cuts them.
fn toon_cell(v: &Value) -> Node {
    match v {
        Value::String(s) => Node::Prim(Value::String(cut(s, CELL_MAX))),
        Value::Array(a) => Node::Arr(a.iter().map(toon_cell).collect()),
        Value::Object(o) => Node::Obj(o.iter().map(|(k, v)| (k.clone(), toon_cell(v))).collect()),
        p => Node::Prim(p.clone()),
    }
}

/// Column names as TOON keys: a repeated one (`a.id`, `b.id` both `id`)
/// gets `_2`, `_3`…
fn unique_names(r: &StatementResult) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(r.columns.len());
    for c in &r.columns {
        let mut name = c.name.clone();
        let mut n = 1;
        while out.contains(&name) {
            n += 1;
            name = format!("{}_{n}", c.name);
        }
        out.push(name);
    }
    out
}

fn table_toon(r: &StatementResult, shown_max: u64) -> String {
    let names = unique_names(r);
    let rows: Vec<Node> = r
        .rows
        .iter()
        .map(|row| {
            Node::Obj(
                names
                    .iter()
                    .cloned()
                    .zip(row.iter().map(toon_cell))
                    .collect(),
            )
        })
        .collect();
    let mut doc = Vec::new();
    if rows.is_empty() {
        let cols = names.iter().map(|n| Node::Prim(Value::String(n.clone())));
        doc.push(("columns".to_string(), Node::Arr(cols.collect())));
    }
    doc.push(("rows".to_string(), Node::Arr(rows)));
    format!(
        "{}\n{}",
        toon::encode(&Node::Obj(doc)),
        count_line(r, shown_max)
    )
}

pub(super) fn results_text(out: &QueryOutcome, max: u64) -> Done {
    results_as(out, max, ResultFormat::Text)
}

/// A query's results as the agent asked for them (`format`).
pub(super) fn results_as(out: &QueryOutcome, max: u64, fmt: ResultFormat) -> Done {
    let mut parts = Vec::new();
    let mut rows = 0u64;
    for r in &out.results {
        if !r.columns.is_empty() {
            rows += r.rows.len() as u64;
            parts.push(match fmt {
                ResultFormat::Text => table_text(r, max),
                ResultFormat::Toon => table_toon(r, max),
            });
        } else if let Some(n) = r.rows_affected {
            parts.push(format!("({n} rows affected)"));
        }
    }
    if !out.messages.is_empty() {
        parts.push(format!(
            "messages:\n{}",
            out.messages
                .iter()
                .map(|m| cut(m, 500))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if parts.is_empty() {
        parts.push("(no results)".into());
    }
    Done {
        text: cap_text(parts.join("\n\n")),
        rows: Some(rows),
    }
}

fn cap_text(s: String) -> String {
    if s.len() <= TEXT_MAX {
        return s;
    }
    let mut end = TEXT_MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (answer cut at {TEXT_MAX} characters)", &s[..end])
}

fn plan_lines(n: &PlanNode, depth: usize, out: &mut Vec<String>) {
    if out.len() > 2_000 {
        return;
    }
    let mut line = format!("{}{}", "  ".repeat(depth), n.op);
    if !n.detail.is_empty() {
        line.push_str(&format!(" [{}]", n.detail));
    }
    if let Some(o) = &n.object {
        line.push_str(&format!(" on {o}"));
    }
    let mut figures = Vec::new();
    if let Some(c) = n.total_cost {
        figures.push(format!("cost={c}"));
    }
    if let Some(r) = n.est_rows {
        figures.push(format!("rows={r}"));
    }
    if !figures.is_empty() {
        line.push_str(&format!(" ({})", figures.join(", ")));
    }
    for w in &n.warnings {
        line.push_str(&format!(" !{w}"));
    }
    out.push(line);
    for c in &n.children {
        plan_lines(c, depth + 1, out);
    }
}

fn plans_text(out: &QueryOutcome) -> Done {
    let mut parts = Vec::new();
    for p in &out.plans {
        let mut lines = vec![format!("plan for: {}", cut(&p.statement, 500))];
        if p.root.op.is_empty() {
            lines.push(cut(&p.raw, 20_000));
        } else {
            plan_lines(&p.root, 1, &mut lines);
        }
        parts.push(lines.join("\n"));
    }
    if parts.is_empty() {
        // Engines that give the plan as a result set.
        return results_text(out, 100);
    }
    Done {
        text: cap_text(parts.join("\n\n")),
        rows: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// describe_object's index lines and index_usage's give a vector
    /// index's algorithm, metric and parameters; an ordinary index's line
    /// stays as it was.
    #[test]
    fn vector_indexes_show_their_settings() {
        let hnsw = dbine_driver::VectorIndex {
            algorithm: Some("hnsw".into()),
            metric: Some("cosine".into()),
            params: [
                ("m", "16"),
                ("ef_construction", "64"),
                ("quantization", " "),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        };
        let ix = |name: &str, vector: Option<dbine_driver::VectorIndex>| dbine_driver::IndexDef {
            name: name.into(),
            columns: vec!["emb".into()],
            kind: Some("hnsw".into()),
            vector,
            ..Default::default()
        };
        assert_eq!(
            index_line(&ix("items_emb", Some(hnsw.clone()))),
            "  items_emb (emb) hnsw [vector index: algorithm hnsw, metric cosine, ef_construction=64, m=16]"
        );
        assert_eq!(index_line(&ix("plain", None)), "  plain (emb) hnsw");
        assert_eq!(
            vector_settings(&dbine_driver::VectorIndex::default()),
            " [vector index: metric engine default]"
        );
        let usage = dbine_driver::IndexUsage {
            name: "items_emb".into(),
            kind: "hnsw".into(),
            key_columns: vec!["emb".into()],
            scans: 3,
            reads: 3,
            vector: Some(hnsw),
            ..Default::default()
        };
        assert_eq!(
            usage_line(&usage, false),
            "  items_emb hnsw (emb) [vector index: algorithm hnsw, metric cosine, ef_construction=64, m=16] reads 3 (seeks 0, scans 3, lookups 0)"
        );
        let plain = dbine_driver::IndexUsage {
            vector: None,
            ..usage
        };
        assert_eq!(
            usage_line(&plain, true),
            "  items_emb hnsw (emb) reads 3 (seeks 0, scans 3, lookups 0) writes 0"
        );
    }

    #[test]
    fn mcp_run_query_refuses_writes() {
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        assert!(refuse_writes_in(pg, "select 1").is_ok());
        assert!(refuse_writes_in(pg, "-- note\nWITH x AS (SELECT 1) SELECT * FROM x").is_ok());
        let e = refuse_writes_in(pg, "select 1; delete from t").unwrap_err();
        assert!(e.contains("DELETE"), "{e}");
        assert!(refuse_writes_in(pg, "DROP TABLE t").is_err());
        assert!(refuse_writes_in(pg, "update t set a = 1").is_err());
        // Read as the driver reads it: a backslash in a PostgreSQL string is
        // a character, a write word in it is text; on MySQL, `\'` escapes.
        assert!(
            refuse_writes_in(pg, r"SELECT * FROM f WHERE dir = 'C:\' AND a = 'delete'").is_ok()
        );
        let my = dbine_drivers::find("mysql").unwrap().as_ref();
        assert!(refuse_writes_in(my, r"SELECT 'a\''; DELETE FROM t; -- '").is_err());
    }

    #[test]
    fn mcp_summary_cuts_queries() {
        let long = "select ".to_string() + &"x, ".repeat(200);
        let s = summary(
            "run_query",
            &json!({ "connection": "c", "database": "main", "query": long }),
        );
        assert!(s.starts_with("[main] select"));
        assert!(s.chars().count() < 220);
    }
}
