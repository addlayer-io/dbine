//! What the drivers return: explorer objects and query results. Serialized
//! as-is to the UI (snake_case fields, mirrored by hand in
//! `web/src/api/types.ts`).

use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// An object in the explorer. `kind` is one of the driver's
/// [`crate::ObjectKindInfo::id`]s (see [`crate::kinds`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbObject {
    pub kind: String,
    /// `None` on engines without schemas.
    pub schema: Option<String>,
    pub name: String,
    /// The owner of a dependent object (a trigger's table…).
    #[serde(default)]
    pub parent: Option<String>,
}

/// A schema of the session's database, listed even when it holds no
/// objects (see [`crate::Session::list_schemas`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaInfo {
    pub name: String,
    /// Built into the engine (`sys`, `INFORMATION_SCHEMA`, `pg_catalog`,
    /// `db_owner`…): the explorer hides it while it has no objects.
    #[serde(default)]
    pub system: bool,
}

/// Which object a call is about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRef {
    pub kind: String,
    pub schema: Option<String>,
    pub name: String,
}

impl ObjectRef {
    pub fn schema(&self) -> Option<&str> {
        self.schema.as_deref().filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    pub auto_increment: bool,
    pub default_value: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResultColumn {
    pub name: String,
    /// Engine type name when the driver knows it ("" otherwise), with the
    /// dimension for vectors (`vector(1536)`, `VECTOR(3, FLOAT32)`…) when the
    /// engine reports it.
    pub type_name: String,
    /// Set when the column holds vectors (embeddings): its cells are a JSON
    /// array of numbers as text, whole ([`crate::vector`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<crate::vector::VectorMeta>,
}

impl ResultColumn {
    pub fn new(name: impl Into<String>, type_name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            type_name: type_name.into(),
            vector: None,
        }
    }

    /// The column holds vectors.
    pub fn with_vector(mut self, meta: crate::vector::VectorMeta) -> Self {
        self.vector = Some(meta);
        self
    }
}

/// One statement's outcome: a result set (`columns` not empty) and/or a
/// count of affected rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatementResult {
    pub columns: Vec<ResultColumn>,
    /// Cells as JSON: null, bool, number (only when it fits a JS number
    /// exactly), or string (decimals, dates, binary as 0x…).
    pub rows: Vec<Vec<serde_json::Value>>,
    /// Rows the statement returned, including those dropped past the limit.
    pub total_rows: u64,
    /// More rows than the limit came back; only the first ones are in `rows`.
    pub truncated: bool,
    pub rows_affected: Option<u64>,
    /// Which statement of the script produced it (0-based, as
    /// [`crate::sql::split_script`] numbers them). Set by the app when it
    /// runs a script statement by statement; `None` when the driver got the
    /// whole script at once.
    #[serde(default)]
    pub statement: Option<usize>,
    /// Where that statement starts in the script that ran, and its line
    /// (1-based). Set by the app with `statement`.
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub line: Option<u32>,
    /// The engine's completion tag ("INSERT 0 3", "Table created",
    /// "CREATE TABLE"…), when the driver has it.
    #[serde(default)]
    pub tag: Option<String>,
    /// How long the statement took. Set by the app when it runs a script
    /// statement by statement, unless the driver set it.
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    /// Per row of `rows`, in their order, the exact values of key columns
    /// whose cells can't give them back: an object of column → value as
    /// the driver's scripts take it, or null where the cells do. MongoDB's
    /// compound `_id`, which a cell shows as relaxed JSON (an ObjectId as
    /// its hex), goes here in Extended JSON. The grid finds a row by these
    /// (edits, deletes, the value viewer), never by the cell's text. Only
    /// a driver's own read of a result sets it, and only where the values
    /// are the rows' real keys; whatever moves, adds or drops rows leaves
    /// it out. Never shown, exported or stored. `None`: no such column (and
    /// an older driver).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_keys: Option<Vec<serde_json::Value>>,
    /// `total_rows` is the result's whole count. `false`: the run stopped
    /// reading at the display cap ([`QueryOutcome::stop_at_cap`]), so the
    /// result has more rows than `total_rows` says and the UI shows "5.000+"
    /// (a count on demand gives the total). Left out of the wire when true,
    /// which is also what older peers' payloads mean.
    #[serde(default = "exact", skip_serializing_if = "is_exact")]
    pub total_exact: bool,
}

fn exact() -> bool {
    true
}

fn is_exact(v: &bool) -> bool {
    *v
}

impl Default for StatementResult {
    fn default() -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
            total_rows: 0,
            truncated: false,
            rows_affected: None,
            statement: None,
            offset: None,
            line: None,
            tag: None,
            elapsed_ms: None,
            row_keys: None,
            total_exact: true,
        }
    }
}

/// How serious a [`Message`] is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageLevel {
    /// PRINT, NOTICE, DBMS_OUTPUT, "(3 rows affected)"…
    #[default]
    Info,
    /// A server warning (SHOW WARNINGS, PostgreSQL WARNING, SQL Server
    /// severity 10 warnings…).
    Warning,
    /// A statement failed (also in [`QueryOutcome::errors`]).
    Error,
}

/// One server or client message of a run, in the order it arrived.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub level: MessageLevel,
    pub text: String,
    /// The script statement it came from (see [`StatementResult::statement`]).
    #[serde(default)]
    pub statement: Option<usize>,
    /// The engine's code (SQL Server message number, SQLSTATE, ORA-nnnnn…).
    #[serde(default)]
    pub code: Option<String>,
    /// 1-based line in the script, when the engine says where.
    #[serde(default)]
    pub line: Option<u32>,
}

/// A failed statement, with what the engine says about where and why.
/// Drivers return it as [`crate::Error::Statement`]; `offset` and `line`
/// are then relative to the text the driver got, and the app moves them to
/// the script and fills `statement`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptError {
    pub message: String,
    /// The engine's error code: SQL Server's message number, MySQL's error
    /// number, `ORA-00942`, `Neo.ClientError…`.
    #[serde(default)]
    pub code: Option<String>,
    /// The SQLSTATE, when the engine has one.
    #[serde(default)]
    pub sqlstate: Option<String>,
    /// Which statement of the script failed (set by the app).
    #[serde(default)]
    pub statement: Option<usize>,
    /// Where it failed: byte offset (into the driver's text; the app turns
    /// it into an offset of the script the UI sent).
    #[serde(default)]
    pub offset: Option<usize>,
    /// 1-based line (same convention as `offset`).
    #[serde(default)]
    pub line: Option<u32>,
    /// The script can't go on after it, even when it continues on errors
    /// (SQL Server severity 20 and up, a lost connection…).
    #[serde(default)]
    pub fatal: bool,
}

impl ScriptError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Default::default()
        }
    }
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
    pub fn with_sqlstate(mut self, sqlstate: impl Into<String>) -> Self {
        self.sqlstate = Some(sqlstate.into());
        self
    }
    /// Byte offset of the error in the text the driver ran.
    pub fn at_offset(mut self, offset: usize) -> Self {
        self.offset = Some(offset);
        self
    }
    /// 1-based line of the error in the text the driver ran.
    pub fn at_line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }
    pub fn fatal(mut self) -> Self {
        self.fatal = true;
        self
    }
}

/// Whether the session is inside a transaction (see
/// [`crate::Session::transaction_state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TxState {
    /// No transaction open: autocommit, or nothing ran since the last
    /// commit / rollback.
    Idle,
    /// A transaction is open, with changes not yet committed.
    Open,
    /// A transaction is open but failed: only a rollback ends it
    /// (PostgreSQL's "current transaction is aborted").
    Failed,
}

/// Receives the messages of a run as they arrive (see
/// [`QueryOutcome::message_sink`]), so the UI shows them live.
#[derive(Clone)]
pub struct MessageSinkRef(pub Arc<dyn Fn(&Message) + Send + Sync>);

impl std::fmt::Debug for MessageSinkRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MessageSink")
    }
}

/// A statement ended inside one `execute` call of a driver that splits the
/// script itself (`Whole`): what it produced, for the editor's live
/// progress (see [`QueryOutcome::progress_sink`]). `offset` and `line` are
/// its place in the text the driver got.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatementEnd {
    pub statement: usize,
    pub offset: usize,
    pub line: u32,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub results: Vec<StatementResult>,
    #[serde(default)]
    pub log: Vec<Message>,
    #[serde(default)]
    pub errors: Vec<ScriptError>,
}

/// Receives each [`StatementEnd`] of a run (see
/// [`QueryOutcome::progress_sink`]).
#[derive(Clone)]
pub struct ProgressSinkRef(pub Arc<dyn Fn(&StatementEnd) + Send + Sync>);

impl std::fmt::Debug for ProgressSinkRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProgressSink")
    }
}

/// Everything a script produced.
///
/// A driver's `execute` stops at a failing statement: the results before it
/// stay and the `Err` says what failed. When the app runs a script
/// statement by statement (see [`crate::Driver::script_mode`]) it may go on
/// after an error: every failure is then in `errors`, in order, and
/// `error` keeps the first one's text (what older UIs show).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueryOutcome {
    pub results: Vec<StatementResult>,
    /// Server messages (PRINT, notices, warnings…) as plain text. Drivers
    /// add them with [`Self::info`] / [`Self::warning`] / [`Self::message`]
    /// (which also fill `log`); text pushed here directly still works and
    /// joins `log` as `Info` (see [`Self::adopt_plain_messages`]).
    pub messages: Vec<String>,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    /// Execution plans, when the run asked for them ([`crate::Session::explain`]).
    #[serde(default)]
    pub plans: Vec<Plan>,
    /// Every message with its level and statement, errors included, in the
    /// order they happened. Empty in outcomes of drivers built before it:
    /// read `messages` and `error` then.
    #[serde(default)]
    pub log: Vec<Message>,
    /// Every statement that failed, in order.
    #[serde(default)]
    pub errors: Vec<ScriptError>,
    /// The session's transaction after the run, when the driver tracks it
    /// ([`crate::Session::transaction_state`]); set by the app.
    #[serde(default)]
    pub transaction: Option<TxState>,
    /// The session's database after the run, set by the driver when a
    /// statement switched it (T-SQL / MySQL `USE`, Mongo `use db`…): the
    /// editor tab then follows it on the same session. `None`: unchanged,
    /// or the driver doesn't track it (also what older hosts send).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// Gets each message as it's added (set by the app, never by drivers).
    #[serde(skip)]
    pub message_sink: Option<MessageSinkRef>,
    /// Editor runs of a driver that splits the script itself (`Whole`):
    /// `Some(true)` goes on after a failed statement, as the engine's shell
    /// does, recording each failure with [`Self::push_error`]. `None` or
    /// `Some(false)`: stop at the first (every caller but the editor). Set
    /// by the app, never by drivers.
    #[serde(skip)]
    pub continue_on_error: Option<bool>,
    /// Gets each statement as it ends, on such drivers' editor runs (set
    /// by the app, never by drivers).
    #[serde(skip)]
    pub progress_sink: Option<ProgressSinkRef>,
    /// The script statement running now: messages added without one get
    /// it. Set by the app.
    #[serde(skip)]
    pub current_statement: Option<usize>,
    /// How many of `messages` are already in `log`.
    #[serde(skip)]
    pub logged: usize,
    /// Where rows go instead of `rows` (exports): set by the app, never by
    /// drivers. Drivers don't notice: `begin_result` / `push_row` route
    /// through it, so every engine streams to a file without buffering.
    #[serde(skip)]
    pub sink: Option<RowSinkRef>,
    /// First error the sink returned; rows after it are dropped.
    #[serde(skip)]
    pub sink_error: Option<String>,
    /// Result sets before this outcome's first one (see [`Self::fork`]).
    #[serde(skip)]
    pub sink_base: usize,
    /// An interactive read with a display cap: the first row past
    /// `max_rows` ends the result ([`Self::push_row`] returns `false` and
    /// marks the total as not exact) instead of reading the rest only to
    /// count it. Set by the app (and the plugin host, from the call), only
    /// for statements that only read; never by drivers, and never with a
    /// sink. A driver that keeps reading anyway still gets today's exact
    /// total.
    #[serde(skip)]
    pub stop_at_cap: bool,
}

/// Receives the rows of a run as they arrive (see [`QueryOutcome::sink`]).
pub trait RowSink: Send {
    /// Result set `index` (0-based, in this run) starts.
    fn begin(&mut self, index: usize, columns: &[ResultColumn]) -> std::io::Result<()>;
    fn row(&mut self, index: usize, row: &[serde_json::Value]) -> std::io::Result<()>;
}

/// A shared [`RowSink`] (the outcome is `Clone`/`Debug`; sinks aren't).
#[derive(Clone)]
pub struct RowSinkRef(pub Arc<Mutex<dyn RowSink>>);

impl std::fmt::Debug for RowSinkRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RowSink")
    }
}

/// One statement's execution plan as a tree of operators, the way SSMS
/// draws it: the root is the statement's last operator (the one returning
/// rows), children feed it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Plan {
    /// The statement the plan is for.
    pub statement: String,
    pub root: PlanNode,
    /// Actual figures (the statement ran) or estimates only.
    pub actual: bool,
    /// The engine's own plan, as it came: "showplan_xml", "json", "text"…
    pub raw_format: String,
    pub raw: String,
}

/// An operator. Every figure is optional: engines report different ones.
/// Costs are in the engine's own units; the UI turns `self_cost` into a
/// share of the root's `total_cost`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanNode {
    /// Operator ("Clustered Index Seek", "Hash Join", "Seq Scan"…).
    pub op: String,
    /// Refinement of the operator (logical op, join type, access type…).
    #[serde(default)]
    pub detail: String,
    /// Table / index it reads, if any.
    #[serde(default)]
    pub object: Option<String>,
    /// Cost of this operator and everything below it.
    #[serde(default)]
    pub total_cost: Option<f64>,
    /// Cost of this operator alone; when `None` the UI derives it from
    /// `total_cost` minus the children's.
    #[serde(default)]
    pub self_cost: Option<f64>,
    /// Estimated rows **per execution** (as engines report them).
    #[serde(default)]
    pub est_rows: Option<f64>,
    /// Actual rows **in total**, over all executions.
    #[serde(default)]
    pub actual_rows: Option<f64>,
    /// How many times it ran (loops / executions).
    #[serde(default)]
    pub executions: Option<f64>,
    /// Time spent in this operator **and everything below it**, in total
    /// over all executions (not per loop), in milliseconds. Engines that
    /// report each operator's own time give the sum of its subtree here and
    /// their own figure in `self_ms`.
    #[serde(default)]
    pub actual_ms: Option<f64>,
    /// Time spent in this operator alone, in total, in milliseconds, for
    /// engines that report it per operator (SQL Server batch mode, DuckDB,
    /// Trino, Snowflake…). When `None` the UI derives it from `actual_ms`
    /// minus the children's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_ms: Option<f64>,
    /// Things worth a warning icon (missing index, spill, implicit
    /// conversion, no join predicate…).
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Everything else, for the properties panel.
    #[serde(default)]
    pub props: Vec<(String, String)>,
    #[serde(default)]
    pub children: Vec<PlanNode>,
}

impl QueryOutcome {
    /// An empty outcome that continues this one: drivers that fill a local
    /// outcome (on a blocking thread, per statement…) must start it with
    /// `fork` and hand it back with [`Self::merge`], so rows still reach the
    /// sink with the right result-set numbers.
    pub fn fork(&self) -> QueryOutcome {
        QueryOutcome {
            sink: self.sink.clone(),
            sink_base: self.sink_base + self.results.len(),
            message_sink: self.message_sink.clone(),
            continue_on_error: self.continue_on_error,
            progress_sink: self.progress_sink.clone(),
            current_statement: self.current_statement,
            stop_at_cap: self.stop_at_cap,
            ..Default::default()
        }
    }

    /// Take back what a [`Self::fork`] collected.
    pub fn merge(&mut self, child: QueryOutcome) {
        let sink_error = child.sink_error.clone();
        self.absorb(child);
        if self.sink_error.is_none() {
            self.sink_error = sink_error;
        }
    }

    /// Add `other`'s results, messages, plans, log and errors after this
    /// outcome's (its `error`, `elapsed_ms` and `transaction` are left to the
    /// caller). `other` may come from an older driver (no `log`) or over the
    /// wire (its `logged` count is lost): plain messages join `log` as `Info`
    /// unless `log` already has its messages. Its log entries and errors
    /// without a statement get the running one.
    pub fn absorb(&mut self, mut other: QueryOutcome) {
        self.adopt_plain_messages();
        // `messages[..logged]` are the log's non-error entries, in order
        // ([`Self::message`] adopts earlier plain ones first): count them,
        // as the count itself doesn't cross the wire. Older hosts send no
        // log, so all their messages are plain.
        other.logged = other
            .log
            .iter()
            .filter(|m| m.level != MessageLevel::Error)
            .count()
            .min(other.messages.len());
        let statement = other.current_statement.or(self.current_statement);
        for m in &mut other.log {
            m.statement = m.statement.or(statement);
        }
        for e in &mut other.errors {
            e.statement = e.statement.or(statement);
        }
        // Its plain messages reach our live sink as they join the log.
        other.message_sink = self.message_sink.clone();
        other.current_statement = statement;
        other.adopt_plain_messages();
        if other.database.is_some() {
            self.database = other.database.take();
        }
        self.results.extend(other.results);
        self.messages.extend(other.messages);
        self.logged = self.messages.len();
        self.plans.extend(other.plans);
        self.log.extend(other.log);
        self.errors.extend(other.errors);
    }

    /// Add a message: to `log` (stamped with the running statement), to
    /// `messages` unless it's an error, and to the live sink.
    pub fn message(&mut self, mut m: Message) {
        self.adopt_plain_messages();
        if m.statement.is_none() {
            m.statement = self.current_statement;
        }
        if m.level != MessageLevel::Error {
            self.messages.push(m.text.clone());
            self.logged = self.messages.len();
        }
        if let Some(sink) = &self.message_sink {
            (sink.0)(&m);
        }
        self.log.push(m);
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.message(Message {
            level: MessageLevel::Info,
            text: text.into(),
            ..Default::default()
        });
    }

    pub fn warning(&mut self, text: impl Into<String>) {
        self.message(Message {
            level: MessageLevel::Warning,
            text: text.into(),
            ..Default::default()
        });
    }

    /// Record a failed statement: in `errors`, in `log` as an error, and in
    /// `error` when it's the first.
    pub fn push_error(&mut self, mut e: ScriptError) {
        if e.statement.is_none() {
            e.statement = self.current_statement;
        }
        self.message(Message {
            level: MessageLevel::Error,
            text: e.message.clone(),
            statement: e.statement,
            code: e.code.clone(),
            line: e.line,
        });
        if self.error.is_none() {
            self.error = Some(e.message.clone());
        }
        self.errors.push(e);
    }

    /// Messages pushed straight to `messages` (drivers written before
    /// `log`) join `log` as `Info`, stamped with the running statement.
    pub fn adopt_plain_messages(&mut self) {
        while self.logged < self.messages.len() {
            let m = Message {
                level: MessageLevel::Info,
                text: self.messages[self.logged].clone(),
                statement: self.current_statement,
                ..Default::default()
            };
            self.logged += 1;
            if let Some(sink) = &self.message_sink {
                (sink.0)(&m);
            }
            self.log.push(m);
        }
    }

    /// Start a new result set with these columns.
    pub fn begin_result(&mut self, columns: Vec<ResultColumn>) {
        if let Some(sink) = &self.sink {
            let index = self.sink_base + self.results.len();
            if self.sink_error.is_none() {
                if let Err(e) = sink.0.lock().expect("sink").begin(index, &columns) {
                    self.sink_error = Some(e.to_string());
                }
            }
        }
        self.results.push(StatementResult {
            columns,
            ..Default::default()
        });
    }

    /// Add a row to the current result set, keeping at most `max_rows`.
    ///
    /// Returns whether to keep reading. It is always `true` unless the run
    /// stops at the cap ([`Self::stop_at_cap`]): then the first row past
    /// `max_rows` isn't kept or counted, the total is marked as not exact,
    /// and it returns `false`, so the driver can end the result there
    /// (close its cursor) and go on with the next statement. A driver that
    /// ignores it and reads on gets today's exact total.
    pub fn push_row(&mut self, row: Vec<serde_json::Value>, max_rows: usize) -> bool {
        if self.results.is_empty() {
            self.begin_result(Vec::new());
        }
        let index = self.sink_base + self.results.len() - 1;
        let r = self.results.last_mut().expect("a result set");
        if let Some(sink) = &self.sink {
            r.total_rows += 1;
            if self.sink_error.is_none() {
                if let Err(e) = sink.0.lock().expect("sink").row(index, &row) {
                    self.sink_error = Some(e.to_string());
                }
            }
            return true;
        }
        if r.rows.len() < max_rows {
            r.total_rows += 1;
            r.rows.push(row);
            return true;
        }
        self.past_cap()
    }

    /// Whether the next row of the current result set would be kept (or
    /// goes to a sink). When it wouldn't, a driver may count it with
    /// [`Self::count_row`] without converting its cells.
    pub fn wants_row(&self, max_rows: usize) -> bool {
        self.sink.is_some() || self.results.last().is_none_or(|r| r.rows.len() < max_rows)
    }

    /// Count a row of the current result set without keeping it: for one
    /// [`Self::wants_row`] said no to. Returns whether to keep reading, as
    /// [`Self::push_row`] does.
    pub fn count_row(&mut self) -> bool {
        if self.results.is_empty() {
            self.begin_result(Vec::new());
        }
        if self.sink.is_some() {
            if let Some(r) = self.results.last_mut() {
                r.total_rows += 1;
            }
            return true;
        }
        self.past_cap()
    }

    /// A row past the cap of the current result set, not kept.
    fn past_cap(&mut self) -> bool {
        let stop = self.stop_at_cap;
        let r = self.results.last_mut().expect("a result set");
        r.truncated = true;
        if !stop {
            r.total_rows += 1;
            return true;
        }
        if r.total_exact && r.total_rows == r.rows.len() as u64 {
            // The first row past the cap: the result ends here.
            r.total_exact = false;
            return false;
        }
        if !r.total_exact {
            // The driver read on past the stop: count the row held back,
            // and the total is exact again (as today's full read).
            r.total_rows += 1;
            r.total_exact = true;
        }
        r.total_rows += 1;
        false
    }

    /// Record a statement that returned no rows.
    pub fn push_affected(&mut self, n: u64) {
        self.results.push(StatementResult {
            rows_affected: Some(n),
            ..Default::default()
        });
    }
}

/// Integers past ±2^53 go as strings so JS doesn't round them.
pub fn json_i64(v: i64) -> serde_json::Value {
    const MAX_SAFE: i64 = (1 << 53) - 1;
    if (-MAX_SAFE..=MAX_SAFE).contains(&v) {
        v.into()
    } else {
        v.to_string().into()
    }
}

pub fn json_u64(v: u64) -> serde_json::Value {
    match i64::try_from(v) {
        Ok(i) => json_i64(i),
        Err(_) => v.to_string().into(),
    }
}

pub fn json_f64(v: f64) -> serde_json::Value {
    serde_json::Number::from_f64(v).map_or_else(|| v.to_string().into(), serde_json::Value::Number)
}

thread_local! {
    static SCOPE: std::cell::Cell<ValueScope> = const {
        std::cell::Cell::new(ValueScope {
            whole: false,
            cap: None,
        })
    };
}

/// Whether this thread converts cells whole: a row sink takes them (an
/// export, a database script, a copy, a compare…), so no display cap
/// applies ([`json_bytes`]' 1 KiB, a driver's cap on long text). The grid
/// keeps the caps; what a sink writes or compares never gets a value cut
/// short (issue #240). Set by [`whole_values`] and [`values_up_to`], and on
/// a thread of its own by [`WholeValues`] or [`ValueScope::enter`].
pub fn values_whole() -> bool {
    SCOPE.with(|s| s.get().whole)
}

/// The byte limit binary values are cut at while cells convert whole for
/// the value viewer ([`values_up_to`]); `None`: no limit. Only binary has
/// it: a driver's text cap is lifted whole, and the viewer's read cuts the
/// one text it asked for itself.
pub fn binary_cap() -> Option<usize> {
    SCOPE.with(|s| s.get().cap)
}

/// What [`values_whole`] and [`binary_cap`] say on this thread, to set on
/// another: a driver that converts rows on a thread of its own
/// (`spawn_blocking`) takes it with [`ValueScope::current`] where the run
/// started and enters it on that thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ValueScope {
    pub whole: bool,
    pub cap: Option<usize>,
}

impl ValueScope {
    /// This thread's scope.
    pub fn current() -> Self {
        SCOPE.with(|s| s.get())
    }

    /// This scope on this thread while the guard lives; the one it had comes
    /// back on drop.
    #[must_use]
    pub fn enter(self) -> ValueScopeGuard {
        ValueScopeGuard(SCOPE.with(|s| s.replace(self)))
    }
}

/// Puts back the scope a thread had before [`ValueScope::enter`].
pub struct ValueScopeGuard(ValueScope);

impl Drop for ValueScopeGuard {
    fn drop(&mut self) {
        SCOPE.with(|s| s.set(self.0));
    }
}

/// While alive, this thread converts cells whole (or not); the setting it
/// had comes back on drop. Only [`values_whole`] changes: a
/// [`binary_cap`] stays as it was.
pub struct WholeValues(bool);

impl WholeValues {
    pub fn set(on: bool) -> Self {
        WholeValues(SCOPE.with(|s| {
            let mut scope = s.get();
            let was = std::mem::replace(&mut scope.whole, on);
            s.set(scope);
            was
        }))
    }
}

impl Drop for WholeValues {
    fn drop(&mut self) {
        SCOPE.with(|s| {
            let mut scope = s.get();
            scope.whole = self.0;
            s.set(scope);
        });
    }
}

/// `run` (a run whose rows go to a sink) with cells converted whole on
/// every poll when `on`: [`values_whole`] holds wherever it's polled.
pub fn whole_values<F: std::future::Future>(
    on: bool,
    run: F,
) -> impl std::future::Future<Output = F::Output> {
    WholeRun {
        scope: ValueScope {
            whole: on,
            cap: None,
        },
        run: Box::pin(run),
    }
}

/// `run` with cells converted whole (every driver's text cap lifted, as
/// `whole_values(true, …)`), except binary, cut at `max` bytes (`…` marks
/// the cut): the value viewer's read of one cell, which must stay under the
/// viewer's limit however large the value is.
pub fn values_up_to<F: std::future::Future>(
    max: usize,
    run: F,
) -> impl std::future::Future<Output = F::Output> {
    WholeRun {
        scope: ValueScope {
            whole: true,
            cap: Some(max),
        },
        run: Box::pin(run),
    }
}

struct WholeRun<F> {
    scope: ValueScope,
    run: std::pin::Pin<Box<F>>,
}

impl<F: std::future::Future> std::future::Future for WholeRun<F> {
    type Output = F::Output;
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<F::Output> {
        let _scope = self.scope.enter();
        self.run.as_mut().poll(cx)
    }
}

/// Binary shown as `0x…` hex, cut at 1 KiB ([`values_whole`]: whole, or cut
/// at [`binary_cap`] when the viewer set one).
pub fn json_bytes(b: &[u8]) -> serde_json::Value {
    let max = if values_whole() {
        binary_cap().unwrap_or(usize::MAX)
    } else {
        1024
    };
    json_bytes_upto(b, max)
}

fn json_bytes_upto(b: &[u8], max: usize) -> serde_json::Value {
    let mut s = String::with_capacity(2 + b.len().min(max) * 2);
    s.push_str("0x");
    for byte in b.iter().take(max) {
        use std::fmt::Write;
        let _ = write!(s, "{byte:02X}");
    }
    if b.len() > max {
        s.push('…');
    }
    s.into()
}

/// The hex digits of a whole [`json_bytes`] / [`json_spatial_bytes`] value
/// (`0x…`, maybe empty), for a script that writes it back as a binary
/// literal; `None` for anything else, a value cut short (`…`) included.
pub fn json_bytes_hex(v: &serde_json::Value) -> Option<&str> {
    let hex = v.as_str()?.strip_prefix("0x")?;
    (hex.len() % 2 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

/// A spatial value's bytes (WKB, EWKB, MySQL's SRID + WKB, SQL Server's
/// geometry serialization, SpatiaLite / GeoPackage blobs) as `0x…` hex,
/// whole: the results' map view decodes them in the UI, so they aren't cut at
/// 1 KiB like other binary. Past 16 MiB they are cut like binary (`…`), and
/// the map counts them as unreadable. Whole for a sink's run, or cut at
/// [`binary_cap`] for the value viewer.
pub fn json_spatial_bytes(b: &[u8]) -> serde_json::Value {
    let max = if values_whole() {
        binary_cap().unwrap_or(usize::MAX)
    } else {
        16 * 1024 * 1024
    };
    json_bytes_upto(b, max)
}

/// A column type that holds geometries in some engine (`geometry`,
/// `geography`, `POINT`, `ST_GEOMETRY(4326)`, `MULTIPOLYGON`…).
pub fn is_spatial_type(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    let base = n.split(['(', ' ']).next().unwrap_or("");
    matches!(
        base,
        "geometry"
            | "geography"
            | "point"
            | "linestring"
            | "polygon"
            | "multipoint"
            | "multilinestring"
            | "multipolygon"
            | "geometrycollection"
            | "geomcollection"
            | "st_geometry"
            | "st_point"
    )
}

/// A blob that is a SpatiaLite or GeoPackage geometry (by its header and,
/// for SpatiaLite, its markers): SQLite has no spatial column type to go by.
pub fn is_spatial_blob(b: &[u8]) -> bool {
    let spatialite =
        b.len() >= 44 && b[0] == 0x00 && b[1] <= 1 && b[38] == 0x7C && b[b.len() - 1] == 0xFE;
    let geopackage = b.len() >= 8 && b[0] == b'G' && b[1] == b'P' && b[2] == 0;
    spatialite || geopackage
}

#[cfg(test)]
mod tests {
    /// Issue #240: cells are cut for display, whole for a sink's run,
    /// wherever its future is polled.
    #[test]
    fn values_are_whole_only_for_a_sinks_run() {
        let bytes = vec![0x01u8; 2000];
        assert!(json_bytes(&bytes).as_str().unwrap().ends_with('…'));
        {
            let _whole = WholeValues::set(true);
            assert_eq!(json_bytes(&bytes).as_str().unwrap().len(), 2 + 4000);
            {
                let _inner = WholeValues::set(false);
                assert!(!values_whole());
            }
            assert!(values_whole());
        }
        assert!(!values_whole());
        // A future sees it on every poll, and only then.
        let mut polls = 0;
        let probe = std::future::poll_fn(|cx| {
            assert!(values_whole());
            polls += 1;
            if polls < 3 {
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(json_bytes(&bytes))
            }
        });
        let mut run = std::pin::pin!(whole_values(true, probe));
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let v = loop {
            if let std::task::Poll::Ready(v) = std::future::Future::poll(run.as_mut(), &mut cx) {
                break v;
            }
            assert!(!values_whole());
        };
        assert_eq!(v.as_str().unwrap().len(), 2 + 4000);
    }

    use super::*;

    #[test]
    fn schema_info_reads_back_and_defaults_to_user() {
        let s = SchemaInfo {
            name: "ventas".into(),
            system: true,
        };
        let back: SchemaInfo = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        let bare: SchemaInfo =
            serde_json::from_value(serde_json::json!({ "name": "dbo" })).unwrap();
        assert!(!bare.system);
    }

    #[test]
    fn rows_past_the_limit_are_counted_not_kept() {
        let mut o = QueryOutcome::default();
        o.begin_result(vec![]);
        for i in 0..5 {
            o.push_row(vec![i.into()], 3);
        }
        assert_eq!(o.results[0].rows.len(), 3);
        assert_eq!(o.results[0].total_rows, 5);
        assert!(o.results[0].truncated);
    }

    #[test]
    fn a_sink_takes_the_rows_instead_of_memory() {
        struct Count(Vec<(usize, usize)>);
        impl RowSink for Count {
            fn begin(&mut self, index: usize, cols: &[ResultColumn]) -> std::io::Result<()> {
                self.0.push((index, cols.len()));
                Ok(())
            }
            fn row(&mut self, index: usize, _: &[serde_json::Value]) -> std::io::Result<()> {
                self.0.push((index, 99));
                Ok(())
            }
        }
        let sink = Arc::new(Mutex::new(Count(Vec::new())));
        let mut o = QueryOutcome {
            sink: Some(RowSinkRef(sink.clone())),
            ..Default::default()
        };
        o.begin_result(vec![ResultColumn {
            name: "a".into(),
            type_name: String::new(),
            vector: None,
        }]);
        o.push_row(vec![1.into()], 1);
        o.push_row(vec![2.into()], 1);
        assert!(o.results[0].rows.is_empty(), "nothing buffered");
        assert_eq!(o.results[0].total_rows, 2);
        assert!(!o.results[0].truncated);
        assert_eq!(sink.lock().unwrap().0, vec![(0, 1), (0, 99), (0, 99)]);

        // A fork (a driver's local outcome) numbers its result sets after
        // the parent's, and merging brings them back.
        let mut child = o.fork();
        child.begin_result(vec![]);
        child.push_row(vec![3.into()], 1);
        o.merge(child);
        assert_eq!(o.results.len(), 2);
        assert_eq!(sink.lock().unwrap().0[3..], [(1, 0), (1, 99)]);
    }

    /// `push_row` as it was before the cap could stop a run: what every
    /// unarmed run must still produce, byte for byte.
    fn old_push_row(o: &mut QueryOutcome, row: Vec<serde_json::Value>, max_rows: usize) {
        if o.results.is_empty() {
            o.begin_result(Vec::new());
        }
        let r = o.results.last_mut().unwrap();
        r.total_rows += 1;
        if r.rows.len() < max_rows {
            r.rows.push(row);
        } else {
            r.truncated = true;
        }
    }

    fn col(name: &str) -> ResultColumn {
        ResultColumn {
            name: name.into(),
            type_name: String::new(),
            vector: None,
        }
    }

    /// Without `stop_at_cap` nothing changes: every row is counted, `true`
    /// always comes back, and the outcome serializes exactly as before
    /// (no `total_exact` on the wire). `count_row` past the cap gives the
    /// same outcome as converting the row.
    #[test]
    fn unarmed_runs_are_byte_identical() {
        for (rows, cap) in [(0, 5), (3, 5), (5, 5), (6, 5), (12_000, 5_000), (4, 0)] {
            let (mut new, mut old, mut counted) = (
                QueryOutcome::default(),
                QueryOutcome::default(),
                QueryOutcome::default(),
            );
            for o in [&mut new, &mut old, &mut counted] {
                o.begin_result(vec![col("n")]);
            }
            for i in 0..rows {
                assert!(new.push_row(vec![i.into()], cap));
                old_push_row(&mut old, vec![i.into()], cap);
                let more = if counted.wants_row(cap) {
                    counted.push_row(vec![i.into()], cap)
                } else {
                    counted.count_row()
                };
                assert!(more);
            }
            let text = serde_json::to_string(&old).unwrap();
            assert_eq!(
                serde_json::to_string(&new).unwrap(),
                text,
                "{rows} rows, cap {cap}"
            );
            assert_eq!(serde_json::to_string(&counted).unwrap(), text);
            assert!(!text.contains("total_exact"));
        }
    }

    /// Armed, the first row past the cap ends the result: not kept, not
    /// counted, the total marked as not exact and `false` returned. A
    /// result within the cap stays exact. The next result starts over.
    #[test]
    fn armed_runs_stop_at_the_first_row_past_the_cap() {
        let mut o = QueryOutcome {
            stop_at_cap: true,
            ..Default::default()
        };
        o.begin_result(vec![col("n")]);
        let mut read = 0;
        for i in 0..100 {
            read += 1;
            if !o.push_row(vec![i.into()], 3) {
                break;
            }
        }
        assert_eq!(read, 4, "cap + 1 rows read");
        let r = &o.results[0];
        assert_eq!(
            (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
            (3, 3, true, false)
        );
        let v = serde_json::to_value(r).unwrap();
        assert_eq!(v["total_exact"], serde_json::json!(false));
        // Exactly the cap: exact, nothing past it.
        o.begin_result(vec![col("n")]);
        for i in 0..3 {
            assert!(o.push_row(vec![i.into()], 3));
        }
        let r = &o.results[1];
        assert_eq!((r.total_rows, r.truncated, r.total_exact), (3, false, true));
        // `count_row` stops the same way, for a driver that doesn't convert.
        o.begin_result(vec![col("n")]);
        assert!(o.push_row(vec![1.into()], 1));
        assert!(!o.wants_row(1));
        assert!(!o.count_row());
        assert!(!o.results[2].total_exact);
        // A fork (a driver's blocking thread) stops too.
        assert!(o.fork().stop_at_cap);
    }

    /// A driver that ignores the `false` and reads on keeps today's exact
    /// total; a sink (an export) is never stopped.
    #[test]
    fn armed_runs_of_drivers_that_read_on_stay_exact() {
        let mut o = QueryOutcome {
            stop_at_cap: true,
            ..Default::default()
        };
        o.begin_result(vec![col("n")]);
        let mut old = QueryOutcome::default();
        old.begin_result(vec![col("n")]);
        for i in 0..10 {
            o.push_row(vec![i.into()], 3);
            old_push_row(&mut old, vec![i.into()], 3);
        }
        assert_eq!(
            serde_json::to_string(&o).unwrap(),
            serde_json::to_string(&old).unwrap()
        );

        struct Rows(usize);
        impl RowSink for Rows {
            fn begin(&mut self, _: usize, _: &[ResultColumn]) -> std::io::Result<()> {
                Ok(())
            }
            fn row(&mut self, _: usize, _: &[serde_json::Value]) -> std::io::Result<()> {
                self.0 += 1;
                Ok(())
            }
        }
        let rows = Arc::new(std::sync::Mutex::new(Rows(0)));
        let mut o = QueryOutcome {
            stop_at_cap: true,
            sink: Some(RowSinkRef(rows.clone())),
            ..Default::default()
        };
        o.begin_result(vec![col("n")]);
        for i in 0..10 {
            assert!(o.push_row(vec![i.into()], 3));
        }
        assert!(o.wants_row(3));
        assert_eq!((rows.lock().unwrap().0, o.results[0].total_rows), (10, 10));
        assert!(o.results[0].total_exact);
    }

    /// Payloads without `total_exact` (older hosts, the results store's
    /// older runs) read as exact; a default result is exact.
    #[test]
    fn total_exact_defaults_to_true() {
        let r: StatementResult = serde_json::from_value(serde_json::json!({
            "columns": [], "rows": [], "total_rows": 7, "truncated": true, "rows_affected": null
        }))
        .unwrap();
        assert!(r.total_exact);
        assert!(StatementResult::default().total_exact);
        let r: StatementResult = serde_json::from_value(serde_json::json!({
            "columns": [], "rows": [], "total_rows": 7, "truncated": true, "rows_affected": null,
            "total_exact": false
        }))
        .unwrap();
        assert!(!r.total_exact);
    }

    #[test]
    fn outcomes_of_older_drivers_still_read() {
        // What a host published before the script fields sends.
        let old = serde_json::json!({
            "results": [{ "columns": [], "rows": [], "total_rows": 0, "truncated": false, "rows_affected": 3 }],
            "messages": ["hola"],
            "error": "falló",
            "elapsed_ms": 5,
        });
        let o: QueryOutcome = serde_json::from_value(old).unwrap();
        assert_eq!(o.results[0].rows_affected, Some(3));
        assert_eq!(o.results[0].statement, None);
        assert!(o.log.is_empty() && o.errors.is_empty() && o.transaction.is_none());
        // Absorbed (as the plugin client does), its plain messages join the log.
        let mut app = QueryOutcome {
            current_statement: Some(2),
            ..Default::default()
        };
        app.absorb(o);
        assert_eq!(app.messages, vec!["hola"]);
        assert_eq!(
            app.log,
            vec![Message {
                text: "hola".into(),
                statement: Some(2),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn host_outcomes_join_the_running_statement() {
        // A plugin host's outcome: a logged message, then a plain one.
        let mut host = QueryOutcome::default();
        host.messages.push("plain before".into());
        host.info("logged");
        host.messages.push("plain after".into());
        let wire: QueryOutcome =
            serde_json::from_value(serde_json::to_value(&host).unwrap()).unwrap();
        let mut app = QueryOutcome {
            current_statement: Some(3),
            ..Default::default()
        };
        app.absorb(wire);
        let log: Vec<_> = app
            .log
            .iter()
            .map(|m| (m.text.as_str(), m.statement))
            .collect();
        assert_eq!(
            log,
            vec![
                ("plain before", Some(3)),
                ("logged", Some(3)),
                ("plain after", Some(3))
            ]
        );
        assert_eq!(app.messages, vec!["plain before", "logged", "plain after"]);
        // Its errors too.
        let mut host = QueryOutcome::default();
        host.push_error(ScriptError::new("falló"));
        let wire: QueryOutcome =
            serde_json::from_value(serde_json::to_value(&host).unwrap()).unwrap();
        app.absorb(wire);
        assert_eq!(
            (app.errors[0].statement, app.log[3].statement),
            (Some(3), Some(3))
        );
    }

    #[test]
    fn new_fields_round_trip() {
        let mut o = QueryOutcome::default();
        o.results.push(StatementResult {
            statement: Some(1),
            offset: Some(10),
            line: Some(2),
            tag: Some("INSERT 0 1".into()),
            elapsed_ms: Some(4),
            ..Default::default()
        });
        o.warning("cuidado");
        o.push_error(
            ScriptError::new("no existe")
                .with_code("208")
                .with_sqlstate("42S02")
                .at_line(3),
        );
        o.transaction = Some(TxState::Open);
        let v = serde_json::to_value(&o).unwrap();
        assert_eq!(v["log"][0]["level"], "warning");
        assert_eq!(v["log"][1]["level"], "error");
        assert_eq!(v["transaction"], "open");
        let back: QueryOutcome = serde_json::from_value(v).unwrap();
        assert_eq!(back.results[0].tag.as_deref(), Some("INSERT 0 1"));
        assert_eq!(back.errors[0].sqlstate.as_deref(), Some("42S02"));
        assert_eq!(back.error.as_deref(), Some("no existe"));
        // Errors aren't plain messages (older UIs show `error`).
        assert_eq!(back.messages, vec!["cuidado"]);
        // Read back over the wire, nothing is logged twice.
        let mut app = QueryOutcome::default();
        app.absorb(back);
        assert_eq!(app.log.len(), 2);
    }

    #[test]
    fn messages_keep_their_order_and_reach_the_sink() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let mut o = QueryOutcome {
            message_sink: Some(MessageSinkRef(Arc::new(move |m: &Message| {
                s2.lock().unwrap().push(m.text.clone())
            }))),
            current_statement: Some(0),
            ..Default::default()
        };
        o.info("a");
        o.messages.push("b".into()); // an older driver
        o.current_statement = Some(1);
        o.warning("c");
        let mut child = o.fork();
        child.messages.push("d".into());
        child.info("e");
        o.merge(child);
        let texts: Vec<_> = o
            .log
            .iter()
            .map(|m| (m.text.as_str(), m.statement))
            .collect();
        assert_eq!(
            texts,
            vec![
                ("a", Some(0)),
                ("b", Some(1)),
                ("c", Some(1)),
                ("d", Some(1)),
                ("e", Some(1))
            ]
        );
        assert_eq!(o.messages, vec!["a", "b", "c", "d", "e"]);
        assert_eq!(*seen.lock().unwrap(), vec!["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn statement_errors_keep_their_details() {
        let e: crate::Error = ScriptError::new("syntax")
            .with_code("102")
            .at_offset(7)
            .into();
        assert!(e.is_query() && !e.ends_script());
        assert_eq!(e.to_string(), "syntax");
        assert_eq!(e.to_script_error().offset, Some(7));
        assert!(crate::Error::Connect("x".into()).to_script_error().fatal);
        assert!(crate::Error::from(ScriptError::new("x").fatal()).ends_script());
    }

    #[test]
    fn big_integers_become_strings() {
        assert_eq!(json_i64(42), serde_json::json!(42));
        assert_eq!(json_i64(i64::MAX), serde_json::json!("9223372036854775807"));
        assert_eq!(
            json_u64(u64::MAX),
            serde_json::json!("18446744073709551615")
        );
    }

    #[test]
    fn binary_is_hex() {
        assert_eq!(json_bytes(&[0xde, 0xad]), serde_json::json!("0xDEAD"));
    }

    #[test]
    fn spatial_bytes_are_whole() {
        let b = vec![0xabu8; 3000];
        let v = json_spatial_bytes(&b);
        let s = v.as_str().unwrap();
        assert_eq!(s.len(), 2 + 6000);
        assert!(!s.ends_with('…'));
        assert!(json_bytes(&b).as_str().unwrap().ends_with('…'));
    }

    #[test]
    fn spatial_types_and_blobs() {
        for t in [
            "geometry",
            "GEOGRAPHY",
            "POINT",
            "ST_GEOMETRY(4326)",
            "MultiPolygon",
            "geometry(Point,4326)",
        ] {
            assert!(is_spatial_type(t), "{t}");
        }
        for t in ["Udt", "BLOB", "pointer", "varchar(10)", ""] {
            assert!(!is_spatial_type(t), "{t}");
        }
        let mut sl = vec![0u8; 60];
        sl[1] = 1;
        sl[38] = 0x7C;
        sl[59] = 0xFE;
        assert!(is_spatial_blob(&sl));
        assert!(is_spatial_blob(b"GP\x00\x01\xE6\x10\x00\x00\x01"));
        assert!(!is_spatial_blob(&[0xCA, 0xFE]));
    }

    fn ready<T>(f: impl std::future::Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        match f
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        {
            std::task::Poll::Ready(v) => v,
            std::task::Poll::Pending => panic!("pending"),
        }
    }

    /// The value viewer's read: every cap lifted, binary cut at its limit.
    #[test]
    fn binary_is_cut_at_the_viewer_limit() {
        use serde_json::json;
        let (cut, whole, inside) = ready(values_up_to(3, async {
            (
                json_bytes(&[1, 2, 3, 4]),
                json_bytes(&[1, 2, 3]),
                (values_whole(), binary_cap()),
            )
        }));
        assert_eq!(cut, json!("0x010203…"));
        assert_eq!(whole, json!("0x010203"));
        assert_eq!(inside, (true, Some(3)));
        assert_eq!((values_whole(), binary_cap()), (false, None));
        assert!(json_bytes(&[0u8; 1025]).as_str().unwrap().ends_with('…'));
        // A spatial value is binary too: the same limit.
        let spatial = ready(values_up_to(2, async { json_spatial_bytes(&[7, 7, 7]) }));
        assert_eq!(spatial, json!("0x0707…"));
    }

    /// A driver that converts rows on a blocking thread of its own carries
    /// the scope there: the limit holds on that thread too.
    #[test]
    fn a_value_scope_crosses_to_a_blocking_thread() {
        use serde_json::json;
        let got = ready(values_up_to(2, async {
            let s = ValueScope::current();
            std::thread::spawn(move || {
                let _g = s.enter();
                json_bytes(&[9, 9, 9])
            })
            .join()
            .unwrap()
        }));
        assert_eq!(got, json!("0x0909…"));
        // Dropping the guard puts back what the thread had.
        {
            let _g = ValueScope {
                whole: true,
                cap: Some(5),
            }
            .enter();
            assert_eq!((values_whole(), binary_cap()), (true, Some(5)));
        }
        assert_eq!(ValueScope::current(), ValueScope::default());
    }

    #[test]
    fn whole_values_still_lift_every_cap() {
        let v = ready(whole_values(true, async {
            assert_eq!(binary_cap(), None);
            json_bytes(&[0u8; 2000])
        }));
        assert!(!v.as_str().unwrap().ends_with('…'));
        // `WholeValues::set` touches only `whole`: a cap set around it stays.
        let _g = ValueScope {
            whole: false,
            cap: Some(4),
        }
        .enter();
        {
            let _w = WholeValues::set(true);
            assert_eq!(binary_cap(), Some(4));
        }
        assert_eq!(ValueScope::current().cap, Some(4));
    }
}

/// One row changed in the results grid: which row (`key`: its primary key
/// values, or every original value when there's no key) and the new values
/// (`set`). [`crate::Driver::update_script`] turns a list of them into code.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RowChange {
    pub key: Vec<(String, serde_json::Value)>,
    pub set: Vec<(String, serde_json::Value)>,
    /// The whole row as it was (every column of the result), for engines
    /// that rewrite a row whole (ksqlDB tables, TDengine…): the new row is
    /// this with `set` applied. May be empty.
    #[serde(default)]
    pub row: Vec<(String, serde_json::Value)>,
    /// The columns of `set` whose value is bytes the user gave as such (a
    /// file loaded into the cell, as the grid's `0x…`): a driver writes them
    /// as its binary literal whatever the column's type says, an empty `0x`
    /// too ([`Self::marked_bytes`]). A value not listed keeps the driver's
    /// own rule (the column's type, or the grid's form for bytes). Empty
    /// from an older app; an older host ignores it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binary: Vec<String>,
}

impl RowChange {
    /// The hex digits of `v`, the value of `column` in `set`, when the
    /// change marks it as bytes ([`Self::binary`]) and it's a whole `0x…`
    /// (maybe empty); `None` otherwise.
    pub fn marked_bytes<'a>(&self, column: &str, v: &'a serde_json::Value) -> Option<&'a str> {
        if self.binary.iter().any(|c| c == column) {
            json_bytes_hex(v)
        } else {
            None
        }
    }

    /// The row after the change: `row` with `set` applied (columns only in
    /// `set` go at the end). Empty when `row` is.
    pub fn new_row(&self) -> Vec<(String, serde_json::Value)> {
        if self.row.is_empty() {
            return Vec::new();
        }
        let mut out = self.row.clone();
        for (k, v) in &self.set {
            match out.iter_mut().find(|(c, _)| c == k) {
                Some(slot) => slot.1 = v.clone(),
                None => out.push((k.clone(), v.clone())),
            }
        }
        out
    }
}

#[cfg(test)]
mod row_change_tests {
    use super::RowChange;
    use serde_json::json;

    /// The bytes marker travels only when set: an older app's change (no
    /// `binary`) reads as none, and a change without it is written as
    /// before, so an older host reads it as it always did.
    #[test]
    fn the_bytes_marker_is_optional_on_the_wire() {
        let old: RowChange =
            serde_json::from_value(json!({ "key": [["id", 1]], "set": [["b", "0x"]] })).unwrap();
        assert!(old.binary.is_empty());
        assert_eq!(
            serde_json::to_value(&old).unwrap(),
            json!({ "key": [["id", 1]], "set": [["b", "0x"]], "row": [] })
        );
        let marked = RowChange {
            binary: vec!["b".into()],
            ..old.clone()
        };
        let wire = serde_json::to_value(&marked).unwrap();
        assert_eq!(wire["binary"], json!(["b"]));
        assert_eq!(serde_json::from_value::<RowChange>(wire).unwrap(), marked);
    }

    /// A marked column's whole `0x…` is bytes, an empty one too; an
    /// unmarked one, a value cut short or not hex is not.
    #[test]
    fn marked_bytes_are_whole_hex_of_a_marked_column() {
        let ch = RowChange {
            set: vec![
                ("b".into(), json!("0x")),
                ("t".into(), json!("0x00")),
                ("c".into(), json!("0x00…")),
            ],
            binary: vec!["b".into(), "c".into()],
            ..Default::default()
        };
        assert_eq!(ch.marked_bytes("b", &ch.set[0].1), Some(""));
        assert_eq!(ch.marked_bytes("t", &ch.set[1].1), None);
        assert_eq!(ch.marked_bytes("c", &ch.set[2].1), None);
    }
}
