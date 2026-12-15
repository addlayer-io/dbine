//! The display cap of the query editor's reads: a read
//! with a cap stops at the first row past it, and its total is counted only
//! when the user asks (the "5.000+" badge).
//!
//! - [`arms`]: which statements of an editor run stop at the cap. Only
//!   those that only read, on drivers that can stop
//!   ([`Driver::stops_at_cap`]); every other statement, and every other
//!   caller (exports, charts, notebooks, MCP, the CLI), reads whole results
//!   as before.
//! - [`count_result`]: the count on click. On the tab's own session (its
//!   temporary tables, its open transaction), as `SELECT count(*) FROM
//!   (<statement>)` where that's safe ([`count_sql`]), else the statement
//!   again with nothing kept, only counted. Reads only.

use crate::commands::query::{self, Run};
use crate::error::{CommandError, CommandResult};
use crate::state::{AppState, SessionEntry};
use dbine_driver::sql::{self, ScriptDialect, ScriptStatement, StatementKind, TokenKind};
use dbine_driver::{read_only, Driver, Error, Language, QueryOutcome, Session, TxState};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use tauri::State;

/// What a statement that only reads starts with. `FOR UPDATE`, `SELECT …
/// INTO`, `WITH … INSERT` and the like are writes to
/// [`read_only::first_write_for_driver`], which every statement passes too.
const READ_LEADS: &[&str] = &[
    "select", "with", "values", "table", "show", "describe", "desc", "from",
];

/// Whether `unit` (one unit of a script, as the driver splits it) only
/// reads (see [`reads`]).
pub(crate) fn only_reads(driver: &dyn Driver, unit: &str) -> bool {
    reads(driver, unit) == Some(true)
}

/// Whether `unit` only reads, in the driver's language; `None` for a
/// language whose reads DBine doesn't tell apart (its results are never
/// counted on click).
/// - SQL and CQL: its first word is a read's, and the read-only guard
///   finds no write in it with any dialect the driver's sessions use.
/// - Cypher (Neo4j, Memgraph, Neptune): by its own conservative check
///   ([`crate::mcp::reads::cypher::only_reads`]); not HelixDB's.
/// - MongoDB: a `find` or `aggregate` (shell call or command document)
///   with no `$out` / `$merge` anywhere ([`mongo_reads`]).
/// - Elasticsearch / OpenSearch: a SQL statement that reads, bare or in
///   a `_sql` request's `query` ([`search_reads`]); their `_search`
///   results come whole in one answer and are never cut.
/// - Solr: a bare SQL statement that reads; its HTTP requests answer
///   whole too.
fn reads(driver: &dyn Driver, unit: &str) -> Option<bool> {
    let info = driver.info();
    match info.language {
        Language::Sql | Language::Cql => Some(sql_reads(driver, unit)),
        Language::Cypher if info.id != "helixdb" => {
            Some(crate::mcp::reads::cypher::only_reads(unit))
        }
        Language::Json if MONGO_IDS.contains(&info.id) => Some(mongo_reads(unit)),
        Language::Json if SEARCH_IDS.contains(&info.id) => Some(search_reads(driver, unit)),
        // Solr: its SQL (SolrCloud); a request's results aren't cut.
        Language::Json if info.id == "solr" => {
            let lead = unit.split_whitespace().next().unwrap_or("");
            ["select", "with"]
                .iter()
                .any(|w| lead.eq_ignore_ascii_case(w))
                .then(|| sql_reads(driver, unit))
        }
        _ => None,
    }
}

fn sql_reads(driver: &dyn Driver, unit: &str) -> bool {
    let Some(first) = sql::leading_keyword(unit, &driver.script_dialect()) else {
        return false;
    };
    READ_LEADS.contains(&first.as_str())
        && read_only::first_write_for_driver(driver, unit).is_none()
}

const MONGO_IDS: &[&str] = &["mongodb", "ferretdb", "documentdb"];
const SEARCH_IDS: &[&str] = &["elasticsearch", "opensearch", "opendistro"];

/// A MongoDB unit that only reads: `db.<collection>.find(…)` /
/// `.aggregate(…)` (or `db.getCollection("…")`), or a `{ find: … }` /
/// `{ aggregate: … }` command document, with no `$out` or `$merge`
/// anywhere in it (strings included: a false "no" only costs the count).
/// The driver's shell builds every other method from that head, and none
/// of them writes.
fn mongo_reads(unit: &str) -> bool {
    let t = unit.trim();
    if t.contains("$out") || t.contains("$merge") {
        return false;
    }
    let method = |name: &str| matches!(name, "find" | "aggregate");
    if let Some(doc) = t.strip_prefix('{') {
        // The command's name is its first key, bare or quoted.
        let key: String = doc
            .trim_start()
            .trim_start_matches(['"', '\''])
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        return method(&key);
    }
    let Some(rest) = t.strip_prefix("db") else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('.') else {
        return false;
    };
    let rest = rest.trim_start();
    // `db.getCollection("x").find(` : past the collection's call.
    let after = if let Some(call) = rest.strip_prefix("getCollection") {
        let call = call.trim_start();
        let Some(args) = call.strip_prefix('(') else {
            return false;
        };
        let mut quote = None;
        let mut end = None;
        for (i, c) in args.char_indices() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'' | '`') => quote = Some(c),
                (None, ')') => {
                    end = Some(i);
                    break;
                }
                (None, _) => {}
            }
        }
        let Some(end) = end else { return false };
        let tail = args[end + 1..].trim_start();
        let Some(tail) = tail.strip_prefix('.') else {
            return false;
        };
        tail.trim_start()
    } else {
        // `db.a.b.find(`: the collection is every name but the last.
        let head = &rest[..rest.find('(').unwrap_or(rest.len())];
        let names: Vec<&str> = head.split('.').map(str::trim).collect();
        if names.len() < 2
            || names.iter().any(|n| {
                n.is_empty() || !n.chars().all(|c| c.is_alphanumeric() || "_-$".contains(c))
            })
        {
            return false;
        }
        rest[head.rfind('.').map_or(0, |i| i + 1)..].trim_start()
    };
    let name: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    method(&name) && after[name.len()..].trim_start().starts_with('(')
}

/// An Elasticsearch / OpenSearch console unit that only reads, as a SQL
/// statement: bare (`SELECT …`), or a `GET` / `POST` to `_sql` whose body's
/// `query` is one. No other request is ever cut (see [`reads`]).
fn search_reads(driver: &dyn Driver, unit: &str) -> bool {
    let t = unit.trim();
    let first = t.split_whitespace().next().unwrap_or("");
    let is_method = |w: &str| {
        matches!(
            w.to_ascii_uppercase().as_str(),
            "GET" | "POST" | "PUT" | "DELETE" | "HEAD" | "PATCH"
        )
    };
    if !is_method(first) {
        return sql_reads(driver, t);
    }
    let (line, body) = t.split_once('\n').unwrap_or((t, ""));
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or("").to_ascii_uppercase();
    let path = words.next().unwrap_or("");
    let path = path.split('?').next().unwrap_or("");
    let endpoint = path
        .split('/')
        .find(|s| s.starts_with('_') && *s != "_plugins" && *s != "_opendistro");
    if !matches!(method.as_str(), "GET" | "POST") || endpoint != Some("_sql") {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(body.trim())
        .ok()
        .and_then(|b| b.get("query")?.as_str().map(|q| sql_reads(driver, q)))
        .unwrap_or(false)
}

/// Whether an editor run's `unit` stops at the cap: a read, on a driver
/// that stops.
pub(crate) fn arms(driver: &dyn Driver, unit: &str) -> bool {
    driver.stops_at_cap() && only_reads(driver, unit)
}

/// [`arms`] for a whole script the driver gets at once (its
/// `script_mode` is `Whole`): only when it is a single statement.
pub(crate) fn arms_script(driver: &dyn Driver, script: &str) -> bool {
    let units = code_units(driver, script);
    units.len() == 1 && arms(driver, &units[0].text)
}

/// The script's units that reach the server, as the run splits them.
fn code_units(driver: &dyn Driver, script: &str) -> Vec<ScriptStatement> {
    driver
        .split_script(script)
        .into_iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
        .collect()
}

/// The unit of `script` a result came from: its only one, or the one at
/// `statement` (the result's index among the script's units).
pub(crate) fn unit_of(
    driver: &dyn Driver,
    script: &str,
    statement: Option<usize>,
) -> Option<ScriptStatement> {
    let code = code_units(driver, script);
    if code.len() == 1 {
        return code.into_iter().next();
    }
    driver
        .split_script(script)
        .into_iter()
        .nth(statement?)
        .filter(|u| u.kind != StatementKind::ClientCommand)
}

/// The alias of the counted subquery: no `AS`, which Oracle refuses and
/// every other engine takes.
const ALIAS: &str = "dbine_count";

/// `SELECT count(*) FROM (<unit>) dbine_count`, when `unit` can go inside
/// a subquery as it is: one `SELECT` (or `WITH`) statement, whose columns
/// all have a name and no two the same (`columns`, when known: a derived
/// table refuses them on SQL Server and MySQL). On T-SQL the top-level
/// `ORDER BY` goes (a subquery refuses it), and a `TOP`, `OFFSET`, `FOR`,
/// `OPTION` or leading `WITH` leaves it unwrapped. `None`: count by reading
/// the result instead.
pub(crate) fn count_sql(
    driver: &dyn Driver,
    unit: &str,
    columns: Option<&[String]>,
) -> Option<String> {
    let info = driver.info();
    if info.language != Language::Sql || NO_WRAP.contains(&info.id) {
        return None;
    }
    let dialect = driver.script_dialect();
    count_sql_in(
        &dialect,
        info.dialect == "mssql" || dialect.tsql_blocks,
        unit,
        columns,
    )
}

/// SQL engines whose statements can't go inside `count(*) FROM (…) alias`:
/// their drivers count a statement run with `max_rows` 0 their own way
/// (Cosmos DB `SELECT VALUE COUNT(1)`, IoTDB pages, DynamoDB
/// `Select=COUNT`, OrientDB `count(*)` over a subquery without an alias,
/// Timeplus `count()` on its batch endpoint), or never count it (streaming
/// Timeplus and ksqlDB push queries never end).
const NO_WRAP: &[&str] = &[
    "cosmosdb", "dynamodb", "iotdb", "ksqldb", "orientdb", "timeplus",
];

fn count_sql_in(
    dialect: &ScriptDialect,
    tsql: bool,
    unit: &str,
    columns: Option<&[String]>,
) -> Option<String> {
    if let Some(cols) = columns {
        let mut seen = HashSet::new();
        if cols
            .iter()
            .any(|c| c.trim().is_empty() || !seen.insert(c.to_lowercase()))
        {
            return None;
        }
    }
    let statements: Vec<ScriptStatement> = sql::split_script(unit, &dialect.statements())
        .into_iter()
        .filter(|s| s.kind != StatementKind::ClientCommand)
        .collect();
    let [stmt] = statements.as_slice() else {
        return None;
    };
    let mut text = stmt.text.trim_end().trim_end_matches(';').trim_end();
    let lead = sql::leading_keyword(text, dialect)?;
    if lead != "select" && !(lead == "with" && !tsql) {
        return None;
    }
    if tsql {
        let toks = sql::name_tokens(text, dialect);
        let mut depth = 0i32;
        let mut order_at = None;
        for (i, t) in toks.iter().enumerate() {
            match (t.kind, t.text) {
                (TokenKind::Punct, "(") => depth += 1,
                (TokenKind::Punct, ")") => depth -= 1,
                (TokenKind::Name, w) if depth == 0 && !is_quoted(text, t.start) => {
                    let w = w.to_ascii_lowercase();
                    match w.as_str() {
                        "top" | "offset" | "for" | "option" | "into" => return None,
                        "order"
                            if order_at.is_none()
                                && toks.get(i + 1).is_some_and(|n| {
                                    n.kind == TokenKind::Name && n.text.eq_ignore_ascii_case("by")
                                }) =>
                        {
                            order_at = Some(t.start);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if let Some(at) = order_at {
            text = text[..at].trim_end();
        }
    }
    // The statement on lines of its own: a line comment it ends with can't
    // hide the closing parenthesis.
    Some(format!("SELECT count(*) FROM (\n{text}\n) {ALIAS}"))
}

/// A name written quoted (`"top"`, `[order]`): a column, never a clause.
fn is_quoted(text: &str, start: usize) -> bool {
    matches!(text.as_bytes().get(start), Some(b'"' | b'[' | b'`'))
}

/// The count a wrapped statement answered: its first cell.
fn first_count(out: &QueryOutcome) -> Option<u64> {
    let v = out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())?
        .rows
        .first()?
        .first()?;
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// What a statement left as its failure: the error it returned, else one
/// it recorded.
fn failure(r: dbine_driver::Result<()>, out: &QueryOutcome) -> dbine_driver::Result<()> {
    r?;
    match out
        .errors
        .first()
        .map(|e| e.message.clone())
        .or(out.error.clone())
    {
        Some(e) => Err(Error::Query(e)),
        None => Ok(()),
    }
}

/// Count result `set` of `unit` on `session`: by `wrapped` (see
/// [`count_sql`]) when given and it works, else by running `unit` again
/// with nothing kept (`max_rows` 0: every row only counted, and a driver
/// that can skips converting it). `savepoint`: the count runs inside the
/// user's open transaction under `SAVEPOINT dbine_count`, so a wrap the
/// engine refuses doesn't leave it aborted.
pub(crate) async fn count_on(
    session: &mut dyn Session,
    unit: &str,
    set: usize,
    wrapped: Option<&str>,
    savepoint: bool,
    cancelled: &AtomicBool,
) -> dbine_driver::Result<u64> {
    if let Some(w) = wrapped {
        let mut out = QueryOutcome::default();
        let r = session.execute(w, 1, &mut out).await;
        if cancelled.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        match failure(r, &out) {
            Ok(()) => {
                if let Some(n) = first_count(&out) {
                    return Ok(n);
                }
            }
            Err(
                e @ (Error::Cancelled | Error::Connect(_) | Error::ConnectFailed(_) | Error::Io(_)),
            ) => return Err(e),
            Err(e) => tracing::debug!(%e, "count(*) wrap refused: counting the rows"),
        }
        if savepoint {
            rollback_to_savepoint(session).await;
        }
    }
    let mut out = QueryOutcome::default();
    let r = session.execute(unit, 0, &mut out).await;
    failure(r, &out)?;
    let r = out
        .results
        .get(set)
        .ok_or_else(|| Error::Query("La sentencia ya no devuelve ese resultado.".into()))?;
    if !r.total_exact {
        return Err(Error::Query(
            "El motor no pudo contar el total de este resultado.".into(),
        ));
    }
    Ok(r.total_rows)
}

const SAVEPOINT: &str = "SAVEPOINT dbine_count";

async fn rollback_to_savepoint(session: &mut dyn Session) {
    let mut out = QueryOutcome::default();
    if let Err(e) = session
        .execute("ROLLBACK TO SAVEPOINT dbine_count", 0, &mut out)
        .await
    {
        tracing::warn!(%e, "count: rollback to its savepoint failed");
    }
}

async fn release_savepoint(session: &mut dyn Session) {
    let mut out = QueryOutcome::default();
    if let Err(e) = session
        .execute("RELEASE SAVEPOINT dbine_count", 0, &mut out)
        .await
    {
        tracing::warn!(%e, "count: releasing its savepoint failed");
    }
}

/// Engines of the PostgreSQL dialect without savepoints: Aurora DSQL
/// refuses `SAVEPOINT`.
const NO_SAVEPOINTS: &[&str] = &["dsql"];

/// How the count guards an open transaction on a PostgreSQL-family
/// engine, where any failed statement aborts it (25P02), a cancel too.
/// Other engines keep their transaction after a failed or cancelled read.
#[derive(Debug, PartialEq)]
enum Guard {
    /// No transaction open, or an engine that keeps it.
    None,
    /// The count runs under `SAVEPOINT dbine_count`.
    Savepoint,
    /// No savepoints (DSQL): no `count(*)` wrap the engine could refuse,
    /// the statement (it just ran) is read again with nothing kept.
    NoWrap,
}

async fn guard(driver: &dyn Driver, session: &mut dyn Session) -> Guard {
    let info = driver.info();
    if info.dialect != "postgres" {
        return Guard::None;
    }
    let open = matches!(session.transaction_state().await, Ok(Some(TxState::Open)));
    guard_for(info.id, open)
}

/// [`guard`] for a PostgreSQL-dialect engine `id`, its transaction `open`.
fn guard_for(id: &str, open: bool) -> Guard {
    if !open {
        Guard::None
    } else if NO_SAVEPOINTS.contains(&id) {
        Guard::NoWrap
    } else {
        Guard::Savepoint
    }
}

// ---------------------------------------------------------------------------
// Counts running, per tab session

/// Tab sessions with a count running: a run on the same tab cancels it
/// first ([`stop_count`]).
static COUNTING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// Marks `key` as counting while alive.
struct Counting(String);

impl Counting {
    fn start(key: &str) -> Self {
        COUNTING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.to_string());
        Counting(key.to_string())
    }
}

impl Drop for Counting {
    fn drop(&mut self) {
        COUNTING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.0);
    }
}

fn counting(key: &str) -> bool {
    COUNTING
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(key)
}

/// A run is about to use the tab session `key`: a count on it is cancelled
/// first, through the normal cancel (the driver's interrupter), so the run
/// gets the session as soon as the count stops. Only while the count holds
/// the session: an idle one is never interrupted.
pub(crate) fn stop_count(key: &str, entry: &SessionEntry) {
    if counting(key) && entry.session.try_lock().is_err() {
        query::request_cancel(entry);
    }
}

// ---------------------------------------------------------------------------
// The command

#[derive(Deserialize, Debug, Clone)]
pub struct CountArgs {
    /// The editor tab's session, as the run used it.
    pub session_id: String,
    pub connection_id: String,
    pub database: String,
    /// The script the result came from, as it was sent.
    pub sql: String,
    /// The result's statement (its `statement`), and which of that
    /// statement's results it is.
    #[serde(default)]
    pub statement: Option<usize>,
    #[serde(default)]
    pub set: usize,
    /// The result's column names, to tell whether a subquery can hold it.
    #[serde(default)]
    pub columns: Option<Vec<String>>,
    /// Where else the total goes: the results store's run and the result's
    /// index in it, and the run's history entry with the total it shows now.
    #[serde(default)]
    pub store_run: Option<String>,
    #[serde(default)]
    pub result_index: Option<usize>,
    #[serde(default)]
    pub history_id: Option<i64>,
    #[serde(default)]
    pub shown_total: Option<u64>,
}

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct CountResponse {
    /// The result's total; `None` when the count was cancelled.
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    /// The cancel ended the tab's session (see `query::cancel_ends_session`):
    /// its open transaction is gone.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub session_closed: bool,
}

/// Count a result that stopped at the display cap ("5.000+"), on the tab's
/// session. Refuses anything but a read. Cancelled by `cancel_query` on the
/// tab, and by the tab's next run.
#[tauri::command(rename_all = "camelCase")]
pub async fn count_result(
    state: State<'_, AppState>,
    args: CountArgs,
) -> CommandResult<CountResponse> {
    count(&state, args).await
}

pub(crate) async fn count(state: &AppState, args: CountArgs) -> CommandResult<CountResponse> {
    let conn = state
        .store
        .get_connection(&args.connection_id)?
        .ok_or_else(|| CommandError::NotFound("La conexión ya no existe.".into()))?;
    let driver = dbine_drivers::find(&conn.config.driver)
        .ok_or_else(|| CommandError::NotFound(format!("no hay driver '{}'", conn.config.driver)))?
        .as_ref();
    let unit = unit_of(driver, &args.sql, args.statement).ok_or_else(|| {
        CommandError::BadRequest("No se encontró la sentencia de este resultado.".into())
    })?;
    match reads(driver, &unit.text) {
        Some(true) => {}
        Some(false) => {
            return Err(CommandError::BadRequest(
                "Solo se cuenta el total de una consulta que únicamente lee.".into(),
            ))
        }
        // A language whose reads aren't told apart: nothing runs.
        None => {
            return Err(CommandError::BadRequest(
                "El motor no pudo contar el total de este resultado.".into(),
            ))
        }
    }
    let wrapped = (args.set == 0)
        .then(|| count_sql(driver, &unit.text, args.columns.as_deref()))
        .flatten();
    let entry = state
        .session(&args.session_id, &args.connection_id, &args.database)
        .await?;
    let _counting = Counting::start(&args.session_id);
    let mut session = entry.session.lock().await;
    // A cancel left over from an earlier run.
    entry.cancelled.store(false, Ordering::SeqCst);
    let guard = guard(driver, &mut **session).await;
    let savepoint = guard == Guard::Savepoint;
    let wrapped = wrapped.filter(|_| guard != Guard::NoWrap);
    if savepoint {
        let mut out = QueryOutcome::default();
        let r = session.execute(SAVEPOINT, 0, &mut out).await;
        failure(r, &out)?;
    }
    let mut total = None;
    let run = async {
        total = Some(
            count_on(
                &mut **session,
                &unit.text,
                args.set,
                wrapped.as_deref(),
                savepoint,
                &entry.cancelled,
            )
            .await?,
        );
        Ok(())
    };
    let registered = || {
        state
            .sessions
            .get(&args.session_id)
            .is_some_and(|e| Arc::ptr_eq(&e, &entry))
    };
    let finished = query::run_cancellable(run, &entry, query::CANCEL_GRACE, registered).await;
    let gone = |e: &Error| {
        matches!(
            e,
            Error::Connect(_) | Error::ConnectFailed(_) | Error::Io(_)
        )
    };
    match finished {
        Run::Finished(Ok(())) => {
            if savepoint {
                release_savepoint(&mut **session).await;
            }
        }
        Run::Finished(Err(e)) => {
            if gone(&e) {
                drop(session);
                query::forget_session(state, &args.session_id, &entry);
            } else if savepoint {
                rollback_to_savepoint(&mut **session).await;
                release_savepoint(&mut **session).await;
            }
            return Err(e.into());
        }
        Run::Cancelled { keep, .. } => {
            let closed = !keep || query::cancel_ends_session(Some(&conn.config.driver));
            if closed {
                drop(session);
                query::forget_session(state, &args.session_id, &entry);
            } else if savepoint {
                rollback_to_savepoint(&mut **session).await;
                release_savepoint(&mut **session).await;
            }
            return Ok(CountResponse {
                total: None,
                cancelled: true,
                session_closed: closed,
            });
        }
    }
    drop(session);
    let Some(n) = total else {
        return Ok(CountResponse::default());
    };
    // The total where the run is kept: its stored copy, its history entry.
    if let (Some(run), Some(i)) = (args.store_run.clone(), args.result_index) {
        if let Err(e) = crate::results_store::set_total(run, i, n).await {
            tracing::warn!(%e, "count: the stored result keeps its capped total");
        }
    }
    if let (Some(id), Some(shown)) = (args.history_id, args.shown_total) {
        let delta = i64::try_from(n).unwrap_or(i64::MAX) - i64::try_from(shown).unwrap_or(0);
        if let Err(e) = state.store.add_history_rows(id, delta) {
            tracing::warn!(%e, "count: the history keeps the capped rows");
        }
    }
    Ok(CountResponse {
        total: Some(n),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_core::{SavedConnection, StateStore};
    use dbine_driver::ConnectionConfig;

    fn d(id: &str) -> &'static dyn Driver {
        dbine_drivers::find(id).unwrap().as_ref()
    }

    /// Reads stop; writes, locks, procedures and anything that may change
    /// something read whole, as before.
    #[test]
    fn only_reads_are_gated() {
        for (id, sql) in [
            ("postgres", "select * from t"),
            ("postgres", "  -- c\nWITH x AS (select 1) select * from x"),
            ("postgres", "values (1), (2)"),
            ("postgres", "table t"),
            ("mysql", "show tables"),
            ("sqlite", "select * from t;"),
            ("sqlserver", "SELECT TOP 10 * FROM t ORDER BY id"),
            ("oracle", "select * from dual"),
        ] {
            assert!(only_reads(d(id), sql), "{id}: {sql}");
        }
        for (id, sql) in [
            ("postgres", "insert into t values (1) returning id"),
            ("postgres", "update t set a = 1 returning *"),
            ("postgres", "delete from t returning *"),
            ("postgres", "select * from t for update"),
            ("postgres", "select * into t2 from t"),
            (
                "postgres",
                "with x as (delete from t returning *) select * from x",
            ),
            ("postgres", "call p()"),
            ("postgres", "explain analyze select 1"),
            ("postgres", "select 1; delete from t"),
            ("sqlserver", "EXEC dbo.p"),
            ("sqlserver", "SELECT * INTO #t FROM t"),
            ("mysql", "select * from t for update"),
            ("oracle", "begin p; end;"),
            ("sqlite", "delete from t"),
        ] {
            assert!(!only_reads(d(id), sql), "{id}: {sql}");
        }
    }

    /// Cypher reads, told apart conservatively: a read's first clause and no
    /// write, procedure call or file load anywhere in the statement.
    #[test]
    fn cypher_reads_are_gated() {
        for (id, q) in [
            ("neo4j", "MATCH (n:Person) RETURN n.name ORDER BY n.name"),
            (
                "neo4j",
                "  // c\nOPTIONAL MATCH (n)-[r]->(m) RETURN n, r, m;",
            ),
            ("neo4j", "UNWIND range(1, 10) AS i RETURN i"),
            ("neo4j", "WITH 1 AS x RETURN x"),
            ("neo4j", "MATCH (n) WHERE n.name = 'CREATE' RETURN n"),
            ("memgraph", "MATCH (n) RETURN count(n)"),
        ] {
            assert!(only_reads(d(id), q), "{id}: {q}");
        }
        for (id, q) in [
            ("neo4j", "CREATE (n) RETURN n"),
            ("neo4j", "MATCH (n) SET n.x = 1 RETURN n"),
            ("neo4j", "MATCH (n) DETACH DELETE n"),
            ("neo4j", "match (n) remove n.x return n"),
            ("neo4j", "MATCH (n) MERGE (m {k: n.k}) RETURN m"),
            ("neo4j", "MATCH (n) CALL { WITH n CREATE (m) } RETURN n"),
            ("neo4j", "CALL db.labels()"),
            (
                "neo4j",
                "MATCH (n) CALL apoc.do.it(n) YIELD value RETURN value",
            ),
            ("neo4j", "LOAD CSV FROM 'file:///x.csv' AS r RETURN r"),
            (
                "neo4j",
                "MATCH (n) FOREACH (x IN [1] | SET n.y = x) RETURN n",
            ),
            ("neo4j", "MATCH (n) RETURN n; MATCH (m) DELETE m"),
            ("neo4j", "MATCH (n) \\u0053ET n.x = 1 RETURN n"),
            (
                "neo4j",
                "SHOW TRANSACTIONS YIELD transactionId TERMINATE TRANSACTIONS transactionId",
            ),
            ("neo4j", "MATCH (n) RETURN n.set"),
            ("neo4j", "MATCH (n) RETURN 'unterminated"),
            ("memgraph", "STORAGE MODE IN_MEMORY_ANALYTICAL"),
        ] {
            assert!(!only_reads(d(id), q), "{id}: {q}");
        }
    }

    /// The other languages' reads: MongoDB's `find` / `aggregate` (shell or
    /// command document) without `$out` / `$merge`, Elasticsearch's SQL
    /// (bare or through `_sql`); every other request or method is no read,
    /// and a language DBine doesn't read gives no answer.
    #[test]
    fn non_sql_reads_are_gated() {
        for (id, unit) in [
            ("mongodb", "db.t.find({})"),
            (
                "mongodb",
                "db.t.find({a: {$gt: 1}}).sort({a: -1}).limit(10);",
            ),
            ("mongodb", " db . t . aggregate([{ $match: {} }])"),
            ("mongodb", "db.system.profile.find()"),
            ("mongodb", "db.getCollection('a.b (x)').find({})"),
            ("ferretdb", r#"{ "find": "t", "filter": {} }"#),
            ("documentdb", "{aggregate: 't', pipeline: [], cursor: {}}"),
            ("elasticsearch", "SELECT * FROM logs"),
            (
                "opensearch",
                "POST _plugins/_sql\n{\"query\": \"select * from logs\"}",
            ),
            (
                "elasticsearch",
                "POST /_sql?format=json\n{\"query\": \"SHOW TABLES\"}",
            ),
            ("solr", "SELECT id FROM books WHERE y > 3"),
        ] {
            assert_eq!(reads(d(id), unit), Some(true), "{id}: {unit}");
        }
        assert_eq!(reads(d("solr"), "GET /solr/books/select?q=*:*"), None);
        for (id, unit) in [
            ("mongodb", "db.t.insertOne({a: 1})"),
            ("mongodb", "db.t.findOneAndUpdate({}, {$set: {a: 1}})"),
            ("mongodb", "db.t.aggregate([{ $out: 'u' }])"),
            ("mongodb", "db.t.aggregate([{ $merge: { into: 'u' } }])"),
            ("mongodb", "db.t.drop()"),
            ("mongodb", "db.getCollection('t').deleteMany({})"),
            ("mongodb", "{ delete: 't', deletes: [] }"),
            ("mongodb", "use other"),
            ("mongodb", "show collections"),
            ("elasticsearch", "DELETE FROM logs"),
            ("elasticsearch", "GET logs/_search\n{}"),
            (
                "elasticsearch",
                "POST _sql\n{\"query\": \"DELETE FROM logs\"}",
            ),
            ("elasticsearch", "PUT logs/_doc/1\n{}"),
            ("cassandra", "INSERT INTO t (a) VALUES (1)"),
        ] {
            assert_eq!(reads(d(id), unit), Some(false), "{id}: {unit}");
        }
        assert_eq!(reads(d("cassandra"), "SELECT * FROM t"), Some(true));
        assert_eq!(reads(d("redis"), "KEYS *"), None);
        assert_eq!(reads(d("powerbi"), "EVALUATE 'Ventas'"), None);
    }

    /// Only drivers that stop are armed: with none converted, an editor run
    /// on any other engine reads exactly as before. A whole script given to
    /// the driver is armed only as a single read.
    #[test]
    fn only_drivers_that_stop_are_armed() {
        assert!(d("sqlite").stops_at_cap());
        assert!(arms(d("sqlite"), "select * from t"));
        assert!(!arms(d("sqlite"), "insert into t values (1) returning *"));
        for id in ["duckdb"] {
            assert!(!d(id).stops_at_cap(), "{id}");
            assert!(!arms(d(id), "select * from t"), "{id}");
        }
        // MySQL and MariaDB servers stop (sql_select_limit); the engines
        // that only speak their protocol read on.
        for id in ["mysql", "mariadb"] {
            assert!(arms(d(id), "select * from t"), "{id}");
            assert!(!arms(d(id), "delete from t returning *"), "{id}");
            assert!(!arms(d(id), "select * from t for update"), "{id}");
        }
        assert!(!d("tidb").stops_at_cap());
        // SQL Server and Azure SQL stop (an attention, one SELECT per
        // batch); Babelfish reads the attention too late, Fabric unchecked.
        for id in ["sqlserver", "azuresql"] {
            assert!(arms(d(id), "SELECT * FROM t"), "{id}");
            assert!(!arms(d(id), "DELETE FROM t OUTPUT deleted.id"), "{id}");
            assert!(!arms(d(id), "SELECT * INTO #t FROM t"), "{id}");
        }
        for id in ["babelfish", "fabric"] {
            assert!(!d(id).stops_at_cap(), "{id}");
        }
        // Oracle stops (the fetch loop ends, the cursor closed).
        assert!(arms(d("oracle"), "select * from dual"));
        assert!(!arms(d("oracle"), "select * from t for update"));
        // Firebird stops (the fetch loop ends, the statement freed).
        assert!(arms(d("firebird"), "select * from t"));
        // The analytics engines: reads armed, writes never. Timeplus opts
        // out (its streaming queries stop with a total never counted).
        for id in [
            "clickhouse",
            "trino",
            "presto",
            "phoenix",
            "flightsql",
            "databricks",
            "athena",
        ] {
            assert!(d(id).stops_at_cap(), "{id}");
            assert!(arms(d(id), "select * from t"), "{id}");
            assert!(!arms(d(id), "insert into t select * from u"), "{id}");
        }
        assert!(!d("timeplus").stops_at_cap());
        for id in ["neo4j", "memgraph"] {
            assert!(d(id).stops_at_cap(), "{id}");
            assert!(arms(d(id), "MATCH (n) RETURN n"), "{id}");
            assert!(!arms(d(id), "MATCH (n) SET n.x = 1 RETURN n"), "{id}");
        }
        assert!(arms_script(d("sqlite"), "select * from t;"));
        assert!(!arms_script(d("sqlite"), "select * from t; select 1"));
    }

    /// The local engines: ODBC reads stop (every preset), never Db2's
    /// data-change reads (its RETURNING) nor locking reads. DuckDB, libSQL
    /// and kdb+ aren't armed: their totals are exact without reading on.
    #[test]
    fn local_engines_are_armed_only_for_reads() {
        for id in ["odbc", "db2", "db2i", "sybase", "informix", "teradata"] {
            assert!(d(id).stops_at_cap(), "{id}");
            assert!(arms(d(id), "select * from t order by 1"), "{id}");
            for sql in [
                "insert into t select * from u",
                "select * from t for update",
                "SELECT * FROM FINAL TABLE (INSERT INTO t VALUES (1))",
                "SELECT id FROM OLD TABLE (DELETE FROM t WHERE id = 1)",
                "call p()",
            ] {
                assert!(!arms(d(id), sql), "{id}: {sql}");
            }
        }
        for id in ["duckdb", "libsql", "kdb"] {
            assert!(!d(id).stops_at_cap(), "{id}");
        }
    }

    /// The PostgreSQL family stops by a cursor where one was checked
    /// live; Redshift and DSQL read whole. A count inside an open
    /// transaction runs under a savepoint, except on DSQL, which has none:
    /// there it reads the statement again rather than risk a wrap.
    #[test]
    fn postgres_family_stops_and_guards_its_transactions() {
        for id in [
            "postgres",
            "cockroachdb",
            "yugabytedb",
            "timescaledb",
            "alloydb",
        ] {
            assert!(d(id).stops_at_cap(), "{id}");
            assert!(arms(d(id), "select * from t"), "{id}");
            assert!(!arms(d(id), "update t set a = 1 returning *"), "{id}");
            assert!(!arms(d(id), "select * from t for update"), "{id}");
        }
        for id in ["redshift", "dsql"] {
            assert!(!d(id).stops_at_cap(), "{id}");
        }
        assert_eq!(guard_for("postgres", false), Guard::None);
        assert_eq!(guard_for("postgres", true), Guard::Savepoint);
        assert_eq!(guard_for("cockroachdb", true), Guard::Savepoint);
        assert_eq!(guard_for("dsql", true), Guard::NoWrap);
        assert_eq!(guard_for("dsql", false), Guard::None);
    }

    fn cols(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    /// The count(*) wrap per dialect: one form everywhere (no `AS`, which
    /// Oracle refuses), the statement on lines of its own, `;` and trailing
    /// comments harmless; T-SQL without its top-level ORDER BY; whatever a
    /// subquery can't hold falls back to reading the rows.
    #[test]
    fn count_wrap_per_dialect() {
        let c = cols(&["id", "name"]);
        assert_eq!(
            count_sql(d("postgres"), "select * from t;", Some(&c)).as_deref(),
            Some("SELECT count(*) FROM (\nselect * from t\n) dbine_count")
        );
        // A trailing line comment stays on its own line.
        let w = count_sql(d("postgres"), "select * from t -- the end", Some(&c)).unwrap();
        assert!(w.ends_with("-- the end\n) dbine_count"), "{w}");
        let w = count_sql(d("mysql"), "/* a */ select * from t order by id;", Some(&c)).unwrap();
        assert!(w.contains("order by id"), "{w}");
        let w = count_sql(d("oracle"), "select * from t order by id", Some(&c)).unwrap();
        assert!(w.ends_with(") dbine_count") && !w.contains(" AS "), "{w}");
        assert!(count_sql(
            d("oracle"),
            "with x as (select 1 a from dual) select * from x",
            None
        )
        .is_some());
        // SQL Server: ORDER BY goes, unless TOP / OFFSET / FOR / OPTION.
        assert_eq!(
            count_sql(d("sqlserver"), "SELECT id, name FROM t WHERE a IN (SELECT a FROM u ORDER BY a OFFSET 0 ROWS) ORDER BY id", Some(&c)).as_deref(),
            Some("SELECT count(*) FROM (\nSELECT id, name FROM t WHERE a IN (SELECT a FROM u ORDER BY a OFFSET 0 ROWS)\n) dbine_count")
        );
        for sql in [
            "SELECT TOP 10 id, name FROM t ORDER BY id",
            "SELECT id, name FROM t ORDER BY id OFFSET 5 ROWS",
            "SELECT id, name FROM t FOR JSON PATH",
            "SELECT id, name FROM t OPTION (RECOMPILE)",
            "WITH x AS (SELECT 1 a) SELECT * FROM x",
        ] {
            assert_eq!(count_sql(d("sqlserver"), sql, Some(&c)), None, "{sql}");
        }
        // A quoted column named like a clause is a column.
        assert!(count_sql(d("sqlserver"), "SELECT [top], [order] FROM t", None).is_some());
        // Columns a derived table refuses: unnamed, or twice the same.
        assert_eq!(
            count_sql(d("mysql"), "select 1, 1", Some(&cols(&["1", "1"]))),
            None
        );
        assert_eq!(
            count_sql(d("sqlserver"), "SELECT 1", Some(&cols(&[""]))),
            None
        );
        assert_eq!(
            count_sql(
                d("postgres"),
                "select a, A from t",
                Some(&cols(&["a", "A"]))
            ),
            None
        );
        // Not one SELECT: read the rows instead.
        assert_eq!(count_sql(d("postgres"), "select 1; select 2", None), None);
        assert_eq!(count_sql(d("postgres"), "values (1)", None), None);
        assert_eq!(count_sql(d("mysql"), "show tables", None), None);
        assert_eq!(count_sql(d("mongodb"), "db.t.find({})", None), None);
        // Engines that count their own way, or never.
        for id in [
            "cosmosdb", "dynamodb", "iotdb", "ksqldb", "orientdb", "timeplus",
        ] {
            assert_eq!(count_sql(d(id), "SELECT * FROM t", None), None, "{id}");
        }
        assert!(count_sql(d("lancedb"), "SELECT * FROM t", None).is_some());
    }

    #[test]
    fn a_result_finds_its_unit() {
        let sl = d("sqlite");
        let script = "create table t(a);\nselect * from t;\nselect 1";
        assert_eq!(
            unit_of(sl, script, Some(1)).unwrap().text,
            "select * from t"
        );
        assert_eq!(unit_of(sl, script, Some(2)).unwrap().text, "select 1");
        assert!(unit_of(sl, script, None).is_none());
        assert!(unit_of(sl, script, Some(9)).is_none());
        // A tab holding one statement: whatever its index in the script it came from.
        assert_eq!(
            unit_of(sl, "select * from t", Some(4)).unwrap().text,
            "select * from t"
        );
    }

    /// A state with the SQLite connection `id`, its file holding `t` with
    /// `rows` rows; the folder goes when the guard drops.
    struct Fixture {
        state: AppState,
        dir: std::path::PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture(name: &str, rows: u32) -> Fixture {
        let dir = std::env::temp_dir().join(format!(
            "dbine-row-cap-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.sqlite");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
                 INSERT INTO t SELECT i, 'row ' || i FROM n;"
            ))
            .unwrap();
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        state
            .store
            .save_connection(&SavedConnection {
                id: "c".into(),
                name: "c".into(),
                color: None,
                config: ConnectionConfig {
                    driver: "sqlite".into(),
                    host: file.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        Fixture { state, dir }
    }

    fn args(sql: &str) -> CountArgs {
        CountArgs {
            session_id: "tab".into(),
            connection_id: "c".into(),
            database: String::new(),
            sql: sql.into(),
            statement: None,
            set: 0,
            columns: Some(cols(&["id", "name"])),
            store_run: None,
            result_index: None,
            history_id: None,
            shown_total: None,
        }
    }

    /// End to end on SQLite: the editor's read stops at cap + 1 ("5.000+"),
    /// the session is still usable (also inside an open transaction), and
    /// the click counts the real total, by the wrap and by reading the rows
    /// again; the same run unarmed reads everything, as before.
    #[tokio::test(flavor = "multi_thread")]
    async fn sqlite_stops_at_the_cap_and_counts_on_click() {
        let f = fixture("e2e", 12_345);
        let sl = d("sqlite");
        let entry = f.state.session("tab", "c", "").await.unwrap();
        let sql = "select * from t;\nselect count(*) from t";
        {
            let mut s = entry.session.lock().await;
            let out = query::run_editor_units(sl, &mut **s, sql, 5_000, true).await;
            let r = &out.results[0];
            assert_eq!(
                (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
                (5_000, 5_000, true, false)
            );
            assert_eq!(r.rows[4_999][0], serde_json::json!(5_000));
            // The next statement ran on the same session.
            assert_eq!(out.results[1].rows[0][0], serde_json::json!(12_345));
            assert!(out.results[1].total_exact);
            // Unarmed (any other caller): every row read, the total exact.
            let out = query::run_editor_units(sl, &mut **s, sql, 5_000, false).await;
            let r = &out.results[0];
            assert_eq!(
                (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
                (5_000, 12_345, true, true)
            );
        }
        // The click: by the wrap…
        let got = count(&f.state, args(sql).with_statement(0)).await.unwrap();
        assert_eq!(
            got,
            CountResponse {
                total: Some(12_345),
                ..Default::default()
            }
        );
        // …and, when the wrap can't hold it, by reading the rows again.
        let mut a = args("select * from t").with_statement(0);
        a.columns = Some(cols(&["id", "id"]));
        assert_eq!(count(&f.state, a).await.unwrap().total, Some(12_345));
        // Inside an open transaction: stopped, counted, and still open.
        {
            let mut s = entry.session.lock().await;
            let mut out = QueryOutcome::default();
            s.execute("BEGIN; INSERT INTO t (name) VALUES ('new')", 0, &mut out)
                .await
                .unwrap();
            let out = query::run_editor_units(sl, &mut **s, "select * from t", 100, true).await;
            assert!(!out.results[0].total_exact);
        }
        assert_eq!(
            count(&f.state, args("select * from t"))
                .await
                .unwrap()
                .total,
            Some(12_346)
        );
        {
            let mut s = entry.session.lock().await;
            let mut out = QueryOutcome::default();
            s.execute("ROLLBACK", 0, &mut out).await.unwrap();
        }
        assert_eq!(
            count(&f.state, args("select * from t"))
                .await
                .unwrap()
                .total,
            Some(12_345)
        );
    }

    /// The command counts only reads: a write, a locking read or a
    /// statement it can't place is refused, and nothing runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn count_refuses_anything_but_a_read() {
        let f = fixture("refuse", 3);
        for sql in [
            "delete from t",
            "insert into t (name) values ('x') returning id",
            "update t set name = 'x'",
        ] {
            let e = count(&f.state, args(sql)).await.unwrap_err();
            assert!(matches!(e, CommandError::BadRequest(_)), "{sql}: {e:?}");
        }
        let e = count(&f.state, args("select 1; delete from t").with_statement(1))
            .await
            .unwrap_err();
        assert!(matches!(e, CommandError::BadRequest(_)));
        let e = count(&f.state, args("select 1; select 2").with_statement(7))
            .await
            .unwrap_err();
        assert!(matches!(e, CommandError::BadRequest(_)));
        // Nothing was deleted.
        assert_eq!(
            count(&f.state, args("select * from t"))
                .await
                .unwrap()
                .total,
            Some(3)
        );
    }

    /// The counted total reaches the run's history entry.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_total_reaches_the_history() {
        let f = fixture("history", 42);
        let h = dbine_core::HistoryEntry {
            connection_id: "c".into(),
            sql: "select * from t".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            rows: Some(10),
            ..Default::default()
        };
        let id = f
            .state
            .store
            .record_run_end(Some(&h), None)
            .unwrap()
            .unwrap();
        let mut a = args("select * from t");
        a.history_id = Some(id);
        a.shown_total = Some(10);
        assert_eq!(count(&f.state, a).await.unwrap().total, Some(42));
        assert_eq!(
            f.state.store.list_history(None, None, 1).unwrap()[0].rows,
            Some(42)
        );
    }

    impl CountArgs {
        fn with_statement(mut self, i: usize) -> Self {
            self.statement = Some(i);
            self
        }
    }

    /// End to end on PostgreSQL (the `dbine-test-postgres` container, or
    /// `DBINE_TEST_POSTGRES_URL`): the editor's read stops at the cap by a
    /// cursor and the next statement runs; the count gives the total by
    /// the wrap and by reading again; inside an open transaction, under
    /// the savepoint, a refused wrap leaves the transaction open and the
    /// count still right.
    ///
    /// ```sh
    /// cargo test -p dbine --lib -- --ignored postgres_stops_at_the_cap
    /// ```
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn postgres_stops_at_the_cap_and_counts_on_click() {
        let url = std::env::var("DBINE_TEST_POSTGRES_URL")
            .unwrap_or_else(|_| "postgres://postgres:pw@localhost:25010/postgres".into());
        let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
        let (auth, hostpart) = rest.rsplit_once('@').unwrap();
        let (user, pass) = auth.split_once(':').unwrap();
        let (hostport, db) = hostpart.split_once('/').unwrap();
        let (host, port) = hostport.rsplit_once(':').unwrap();
        let cfg = ConnectionConfig {
            driver: "postgres".into(),
            host: host.into(),
            port: port.parse().unwrap(),
            database: db.into(),
            username: Some(user.into()),
            password: Some(pass.into()),
            options: [("sslmode".to_string(), "disable".to_string())].into(),
            ..Default::default()
        };
        let pg = d("postgres");
        let mut s = pg.connect(&cfg, None).await.unwrap();
        let s = &mut *s;
        let mut out = QueryOutcome::default();
        s.execute(
            "DROP TABLE IF EXISTS rowcap_pg_app;
             CREATE TABLE rowcap_pg_app (id int PRIMARY KEY, name text);
             INSERT INTO rowcap_pg_app SELECT g, 'row ' || g FROM generate_series(1, 12345) g;",
            0,
            &mut out,
        )
        .await
        .unwrap();
        let sql = "select * from rowcap_pg_app order by id;\nselect count(*) from rowcap_pg_app";
        let out = query::run_editor_units(pg, s, sql, 5_000, true).await;
        let r = &out.results[0];
        assert_eq!(
            (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
            (5_000, 5_000, true, false)
        );
        // Cells come as the server's text (the simple protocol).
        assert_eq!(r.rows[4_999][0], serde_json::json!("5000"));
        assert_eq!(out.results[1].rows[0][0], serde_json::json!("12345"));
        let unarmed = query::run_editor_units(pg, s, sql, 5_000, false).await;
        assert_eq!(unarmed.results[0].rows, r.rows);
        assert_eq!(unarmed.results[0].total_rows, 12_345);

        let unit = unit_of(pg, sql, Some(0)).unwrap();
        let wrap = count_sql(pg, &unit.text, Some(&cols(&["id", "name"])));
        let no = AtomicBool::new(false);
        let n = count_on(s, &unit.text, 0, wrap.as_deref(), false, &no).await;
        assert_eq!(n.unwrap(), 12_345);
        let n = count_on(s, &unit.text, 0, None, false, &no).await;
        assert_eq!(n.unwrap(), 12_345);

        // Inside an open transaction.
        let mut out = QueryOutcome::default();
        s.execute(
            "BEGIN; INSERT INTO rowcap_pg_app VALUES (0, 'new')",
            0,
            &mut out,
        )
        .await
        .unwrap();
        let out = query::run_editor_units(pg, s, &unit.text, 100, true).await;
        assert!(!out.results[0].total_exact);
        assert_eq!(guard(pg, s).await, Guard::Savepoint);
        let mut out = QueryOutcome::default();
        s.execute(SAVEPOINT, 0, &mut out).await.unwrap();
        // A wrap the server refuses: undone, the rows read again instead.
        let n = count_on(s, &unit.text, 0, Some("select nonsense"), true, &no).await;
        assert_eq!(n.unwrap(), 12_346);
        release_savepoint(s).await;
        assert_eq!(
            s.transaction_state().await.unwrap(),
            Some(TxState::Open),
            "the user's transaction survives"
        );
        let mut out = QueryOutcome::default();
        s.execute("SELECT 1", 10, &mut out).await.unwrap();
        assert_eq!(out.results[0].total_rows, 1);
        let mut out = QueryOutcome::default();
        s.execute("ROLLBACK; DROP TABLE rowcap_pg_app", 0, &mut out)
            .await
            .unwrap();
    }
}
