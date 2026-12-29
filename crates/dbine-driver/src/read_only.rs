//! Read-only connections: a decorator that refuses any statement that
//! isn't a read before it reaches the server. A statement passes only when
//! its first keyword is a read and no word inside it writes or changes the
//! session: a T-SQL batch needs no `;` between statements (`SELECT 1 DELETE
//! FROM t`), a CTE can modify data (`WITH … DELETE`), `SELECT … INTO`
//! creates a table, and functions like `set_config` or `xp_cmdshell` act
//! from inside a SELECT. Drivers also set a server-side read-only mode where
//! the engine has one; the statements that would switch it off (`SET`,
//! `set_config`) are refused here. Only SQL drivers are wrapped; the others
//! enforce read-only themselves (see `ConnectionConfig::read_only`).

use crate::error::{Error, Result};
use crate::model::{ColumnInfo, DbObject, ObjectRef, QueryOutcome, TxState};
use crate::sql::{
    expose_versioned, name_tokens, split_script, strip_comments, BatchLine, ScriptDialect,
    StatementKind, TokenKind,
};
use crate::Session;
use async_trait::async_trait;
use std::sync::Arc;

const READ_KEYWORDS: &[&str] = &[
    "select", "with", "show", "explain", "describe", "desc", "values", "table", "pragma", "use",
    "list", "count", "print", "match", "traverse",
];

/// Leads whose second word is part of the read, not a write: `SHOW CREATE
/// TABLE t` (MySQL). Every other word is still checked: a T-SQL batch needs
/// no `;`, so whatever follows the lead runs too.
const SHOW_CREATE: &[&str] = &["show"];

/// T-SQL's reads. Any other word that starts a batch runs as a procedure
/// call (`SHOW`, `DESC`… aren't statements there).
const TSQL_READS: &[&str] = &["select", "with", "use", "print"];

/// Words that write, change structure or run other code wherever they
/// appear in a statement.
const WRITE_WORDS: &[&str] = &[
    "insert",
    "update",
    "delete",
    "merge",
    "upsert",
    "replace",
    "into",
    "drop",
    "create",
    "alter",
    "truncate",
    "rename",
    "grant",
    "revoke",
    "deny",
    "exec",
    "execute",
    "call",
    "dbcc",
    "reconfigure",
    "shutdown",
    "kill",
    "bulk",
    "openrowset",
    "opendatasource",
    "openquery",
    "setuser",
    "revert",
    // T-SQL statements that change state after a read in the same batch.
    "backup",
    "restore",
    "dump",
    "writetext",
    "updatetext",
    "receive",
    "commit",
    "rollback",
    "checkpoint",
    // Holds the session (and the locks a read-only batch took) for as long as it says.
    "waitfor",
];

/// T-SQL / Sybase table hints that take or keep locks other sessions wait
/// on (`WITH (UPDLOCK)`, `FROM t HOLDLOCK`): the read-only wrapper runs
/// the batch in a transaction, which would hold them until it ends.
const LOCK_HINTS: &[&str] = &[
    "tablock",
    "tablockx",
    "xlock",
    "updlock",
    "holdlock",
    "serializable",
    "repeatableread",
    "paglock",
    "rowlock",
];

/// Write words only when the next word says so (`ENABLE TRIGGER`, `SEND ON
/// CONVERSATION`, `SAVE TRANSACTION`), so columns named `enable` or `save`
/// still read.
const WRITE_PAIRS: &[(&str, &[&str])] = &[
    ("enable", &["trigger"]),
    ("disable", &["trigger"]),
    ("send", &["on"]),
    ("save", &["tran", "transaction"]),
    // Service Broker and signatures: `MOVE CONVERSATION`, `GET CONVERSATION
    // GROUP`, `ADD SIGNATURE`, `ADD SENSITIVITY CLASSIFICATION`.
    ("move", &["conversation"]),
    ("get", &["conversation"]),
    (
        "add",
        &["signature", "countersignature", "counter", "sensitivity"],
    ),
    ("end", &["conversation"]),
    // Row locks: `LOCK IN SHARE MODE`, `FOR SHARE` / `FOR KEY SHARE` / `FOR NO KEY UPDATE`.
    ("lock", &["in"]),
    ("for", &["share", "key", "no"]),
];

/// Write words that are also read-only functions (`REPLACE(s, a, b)`,
/// MySQL's `INSERT(s, pos, len, new)` and `TRUNCATE(x, d)`). No engine's
/// statement takes a `(` right after these words.
const READ_FUNCTIONS: &[&str] = &["replace", "insert", "truncate"];

/// Functions with side effects, called from a read: session settings,
/// other sessions, files, sequences, dynamic SQL and other servers.
const WRITE_FUNCTIONS: &[&str] = &[
    "set_config",
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_promote",
    "pg_switch_wal",
    "pg_create_restore_point",
    "pg_file_write",
    "pg_file_rename",
    "pg_file_unlink",
    "pg_file_sync",
    "pg_logical_emit_message",
    "pg_create_logical_replication_slot",
    "pg_create_physical_replication_slot",
    "pg_drop_replication_slot",
    "pg_stat_reset",
    "pg_stat_reset_shared",
    "pg_stat_reset_single_table_counters",
    "pg_stat_reset_single_function_counters",
    "pg_stat_statements_reset",
    "lo_import",
    "lo_export",
    "lo_unlink",
    "lo_create",
    "lo_creat",
    "lo_from_bytea",
    "lo_put",
    "lo_truncate",
    "setval",
    "nextval",
    "dblink",
    "dblink_exec",
    "dblink_open",
    "dblink_send_query",
    "dblink_connect",
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "cursor_to_xml",
    "load_file",
    "sys_exec",
    "sys_eval",
    "pg_notify",
    "pg_logical_slot_get_changes",
    "pg_logical_slot_get_binary_changes",
    "pg_replication_slot_advance",
    "load_extension",
    "writefile",
    "fts3_tokenizer",
    "system$abort_session",
    "system$abort_transaction",
    "system$cancel_all_queries",
    "system$cancel_query",
    "system$user_task_cancel_ongoing_executions",
    // Locks other sessions block on.
    "pg_advisory_lock",
    "pg_advisory_lock_shared",
    "pg_try_advisory_lock",
    "pg_try_advisory_lock_shared",
    "pg_advisory_xact_lock",
    "pg_advisory_xact_lock_shared",
    "pg_try_advisory_xact_lock",
    "pg_try_advisory_xact_lock_shared",
    "get_lock",
    "sp_getapplock",
    // Sequences advanced from a read (Firebird's generators).
    "gen_id",
];

/// Prefixes of procedures and packages that act outside the query: SQL
/// Server's `sp_` / `xp_`, Oracle's `UTL_` (files, network) and `DBMS_`
/// (except the read-only packages in [`READ_PACKAGES`]).
const WRITE_PREFIXES: &[&str] = &["sp_", "xp_", "utl_", "dbms_"];
const READ_PACKAGES: &[&str] = &[
    "dbms_metadata",
    "dbms_xplan",
    "dbms_lob",
    "dbms_random",
    "dbms_utility",
    "dbms_assert",
];

/// SQLite pragmas that read and take an argument (`PRAGMA table_info(t)`).
const READ_PRAGMAS: &[&str] = &[
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
    "foreign_key_check",
    "integrity_check",
    "quick_check",
    "database_list",
    "collation_list",
    "function_list",
    "module_list",
    "pragma_list",
    "compile_options",
];
const WRITE_PRAGMAS: &[&str] = &[
    "optimize",
    "wal_checkpoint",
    "incremental_vacuum",
    "shrink_memory",
];

/// Words that switch an estimated plan into running the script (SQL
/// Server's `SET SHOWPLAN_XML OFF`, Sybase's `SET NOEXEC OFF`).
const PLAN_MODE_WORDS: &[&str] = &[
    "showplan_xml",
    "showplan_all",
    "showplan_text",
    "noexec",
    "fmtonly",
    "parseonly",
];

pub struct ReadOnlySession {
    inner: Box<dyn Session>,
    dialect: ScriptDialect,
    /// T-SQL: the engine has no read-only mode the session can't undo, so
    /// each run also goes in a transaction that is always rolled back.
    roll_back: bool,
}

impl ReadOnlySession {
    /// Checks statements split on `;` and `GO` lines (any dialect's quotes
    /// and comments). Prefer [`Self::with_dialect`].
    pub fn new(inner: Box<dyn Session>) -> Self {
        Self::with_dialect(
            inner,
            ScriptDialect {
                batch: BatchLine::Go,
                ..ScriptDialect::generic()
            },
        )
    }

    /// Checks statements split as the driver's dialect says
    /// ([`crate::Driver::script_dialect`]), statement by statement.
    pub fn with_dialect(inner: Box<dyn Session>, dialect: ScriptDialect) -> Self {
        let roll_back = dialect.tsql_blocks;
        Self {
            inner,
            dialect: checked_as(dialect),
            roll_back,
        }
    }

    /// The text read exactly as the session's server reads it now: its
    /// effective dialect ([`Session::effective_script_dialect`], runtime
    /// modes included), else the driver's.
    /// An error asking the session how it reads (a host that answers
    /// something else than "not supported") refuses the text: it may be
    /// splitting with a mode the driver's dialect doesn't know.
    async fn first_write(&mut self, sql: &str) -> Result<Option<String>> {
        let dialect = match self.inner.effective_script_dialect().await? {
            Some(d) => checked_as(d),
            None => self.dialect,
        };
        Ok(first_write_for(sql, &dialect))
    }
}

/// A driver's dialect as the read-only check splits with it: statement by
/// statement, and on `GO` lines where the dialect has no batch line.
fn checked_as(dialect: ScriptDialect) -> ScriptDialect {
    let mut d = dialect.statements();
    if d.batch == BatchLine::None {
        d.batch = BatchLine::Go;
    }
    d
}

/// The first statement that isn't a read, if any, when the engine is NOT
/// known: the text is read every way the engines DBine talks to read
/// quotes, escapes and comments ([`READINGS`]) and refused when any reading
/// finds a write. Only a fallback: it refuses reads that one engine's
/// strings make look like writes elsewhere (`'C:\' AND a = 'delete'`).
/// Whoever knows the driver checks with [`first_write_for`].
pub fn first_write(sql: &str) -> Option<String> {
    READINGS.iter().find_map(|d| first_write_in(sql, d))
}

/// The first statement of `sql` that isn't a read, split and read exactly
/// as the engine does: `dialect` is the session's effective dialect
/// ([`crate::Session::effective_script_dialect`], which includes the
/// server's runtime modes, such as PostgreSQL's
/// `standard_conforming_strings` or MySQL's `NO_BACKSLASH_ESCAPES`), else
/// the driver's ([`crate::Driver::script_dialect`]). The check every caller
/// that knows the driver uses; it reads quotes, escapes and comments the way
/// the driver's own splitter does, so no unit it runs goes unchecked.
pub fn first_write_for(sql: &str, dialect: &ScriptDialect) -> Option<String> {
    first_write_in(sql, dialect)
}

/// How `session`, of `driver`, reads a script right now: its effective
/// dialect ([`Session::effective_script_dialect`], runtime modes included),
/// else the driver's. An error means the session can't tell: whoever checks
/// a text with it refuses the text.
pub async fn session_dialect(
    driver: &dyn crate::Driver,
    session: &mut dyn Session,
) -> Result<ScriptDialect> {
    Ok(session
        .effective_script_dialect()
        .await?
        .unwrap_or_else(|| driver.script_dialect()))
}

/// [`first_write_for`] where no session is at hand to say which mode it
/// reads in (a check before connecting, an approval stored for later runs):
/// the text read with every dialect a session of `driver` can use
/// ([`crate::Driver::script_dialects`], runtime modes included), refused
/// when any of them finds a write.
pub fn first_write_for_driver(driver: &dyn crate::Driver, sql: &str) -> Option<String> {
    driver
        .script_dialects()
        .iter()
        .find_map(|d| first_write_for(sql, d))
}

/// A dialect as the engine-blind fallback ([`first_write`]) reads with it:
/// statement by statement, on `GO` lines where it has no batch line of its
/// own, and without T-SQL's rule that any other lead runs a procedure (it
/// would refuse every other engine's `SHOW`, `EXPLAIN`, `VALUES`…; splitting
/// a T-SQL body finer only adds units to check).
pub const fn fallback_form(d: ScriptDialect) -> ScriptDialect {
    let mut d = d.statements();
    if matches!(d.batch, BatchLine::None) {
        d.batch = BatchLine::Go;
    }
    d.tsql_blocks = false;
    d
}

/// The dialects [`first_write`] reads with, each in [`fallback_form`]: every
/// dialect a driver's session can read with ([`crate::Driver::script_dialects`],
/// runtime modes included; a test in `dbine-drivers` checks each is here),
/// and the engine families' presets.
pub fn fallback_readings() -> &'static [ScriptDialect] {
    READINGS
}

const READINGS: &[ScriptDialect] = {
    const G: ScriptDialect = ScriptDialect::generic();
    const MYSQL: ScriptDialect = ScriptDialect::mysql();
    &[
        fallback_form(G),
        // `//` line comments (Snowflake, DuckDB's division read both ways).
        fallback_form(ScriptDialect {
            slash_comments: true,
            ..G
        }),
        // Backslash escapes in '…', "…" and `…`.
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            backtick_backslash: true,
            ..G
        }),
        // …and `#` comments and triple-quoted strings (BigQuery, Spanner).
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            backtick_backslash: true,
            hash_comments: true,
            triple_quotes: true,
            ..G
        }),
        // …and nested comments and heredocs (ClickHouse, Timeplus).
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            backtick_backslash: true,
            hash_comments: true,
            nested_comments: true,
            dollar_quotes: true,
            ..G
        }),
        // Backslash escapes, no backtick names (Cosmos DB).
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            backtick_idents: false,
            ..G
        }),
        // '…' as written, "…" with `\"` (DynamoDB's PartiQL and JSON).
        fallback_form(ScriptDialect {
            dquote_backslash: true,
            backtick_idents: false,
            ..G
        }),
        // MySQL, and its sql_mode: without backslash escapes
        // (NO_BACKSLASH_ESCAPES), "…" names (ANSI_QUOTES), both.
        fallback_form(MYSQL),
        fallback_form(ScriptDialect {
            backslash_escapes: false,
            ..MYSQL
        }),
        fallback_form(ScriptDialect {
            dquote_idents: true,
            ..MYSQL
        }),
        fallback_form(ScriptDialect {
            backslash_escapes: false,
            dquote_idents: true,
            ..MYSQL
        }),
        // Snowflake: `//`, `$$`, backslash escapes, "…" doubled.
        fallback_form(ScriptDialect {
            slash_comments: true,
            dollar_quotes: true,
            plain_dollar_quotes: true,
            backslash_escapes: true,
            dquote_idents: true,
            backtick_idents: false,
            ..G
        }),
        // PostgreSQL, and with backslash escapes in '…'
        // (standard_conforming_strings off, Redshift).
        fallback_form(ScriptDialect::postgres()),
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            dquote_idents: true,
            ..ScriptDialect::postgres()
        }),
        // SQL Server, Sybase: [names], nested comments.
        fallback_form(ScriptDialect::tsql()),
        // Oracle: q'[…]', `/` lines.
        fallback_form(ScriptDialect::oracle()),
        // Db2: nested comments, `--#SET TERMINATOR`.
        fallback_form(ScriptDialect::db2()),
        // Firebird: `SET TERM`.
        fallback_form(ScriptDialect::firebird()),
        // The other drivers' own dialects, each under the first driver that
        // has it (`dbine-drivers`' `the_fallback_reads_with_every_drivers_
        // dialects` lists any that's missing).
        // keyspaces.
        fallback_form(ScriptDialect {
            backtick_idents: false,
            compound_blocks: false,
            dollar_quotes: true,
            plain_dollar_quotes: true,
            slash_comments: true,
            ..G
        }),
        // avatica.
        fallback_form(ScriptDialect {
            backtick_idents: false,
            compound_blocks: false,
            ..G
        }),
        // drill.
        fallback_form(ScriptDialect {
            compound_blocks: false,
            slash_comments: true,
            ..G
        }),
        // hive.
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            compound_blocks: false,
            ..G
        }),
        // dbase.
        fallback_form(ScriptDialect {
            backtick_idents: false,
            bracket_idents: true,
            ..G
        }),
        // flightsql.
        fallback_form(ScriptDialect {
            backtick_idents: false,
            compound_blocks: false,
            dollar_quotes: true,
            ..G
        }),
        // azure_databricks.
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            ..G
        }),
        // clickhouse.
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            backtick_backslash: true,
            compound_blocks: false,
            dollar_quotes: true,
            hash_comments: true,
            nested_comments: true,
            ..G
        }),
        // dremio.
        fallback_form(ScriptDialect {
            backtick_idents: false,
            slash_comments: true,
            ..G
        }),
        // ksqldb.
        fallback_form(ScriptDialect {
            compound_blocks: false,
            ..G
        }),
        // libsql.
        fallback_form(ScriptDialect {
            bracket_idents: true,
            ..G
        }),
        // manticore.
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            compound_blocks: false,
            dash_comment_space: true,
            hash_comments: true,
            ..G
        }),
        // manticore.
        fallback_form(ScriptDialect {
            compound_blocks: false,
            dash_comment_space: true,
            hash_comments: true,
            ..G
        }),
        // manticore.
        fallback_form(ScriptDialect {
            backslash_escapes: true,
            compound_blocks: false,
            dash_comment_space: true,
            dquote_idents: true,
            hash_comments: true,
            ..G
        }),
        // manticore.
        fallback_form(ScriptDialect {
            compound_blocks: false,
            dash_comment_space: true,
            dquote_idents: true,
            hash_comments: true,
            ..G
        }),
        // presto.
        fallback_form(ScriptDialect {
            backtick_idents: false,
            ..G
        }),
        // sqream.
        fallback_form(ScriptDialect {
            dollar_quotes: true,
            ..G
        }),
    ]
};

/// The first statement of `sql` (split as `dialect` says) that isn't a read.
/// MySQL's versioned comments (`/*!50000 delete … */`) are read as the code
/// they are. MySQL's `--` rule (a comment only with a space after it, so
/// `select 1--1; delete …` is two statements) comes with the MySQL dialect
/// ([`ScriptDialect::dash_comment_space`]); elsewhere `--` is a comment, as
/// the server reads it.
pub fn first_write_in(sql: &str, dialect: &ScriptDialect) -> Option<String> {
    if has_lone_cr(sql) {
        return Some("CR".into());
    }
    if let Some(c) = ambiguous_space(sql) {
        return Some(format!("U+{:04X}", c as u32));
    }
    writes_in(&expose_versioned(sql, dialect), dialect)
}

/// DAX ([`crate::Language::Dax`]): whether one unit of a script, as the
/// driver's own splitter cut it ([`crate::Driver::split_script`]), is a
/// query: its first word, after whitespace and comments (`//`, `--`,
/// `/* */`), is `DEFINE` or `EVALUATE`. The query APIs run only DAX
/// queries, which can't change a model; any other unit is something the
/// driver either runs as one of its own commands (model permissions, a
/// rename) or refuses.
pub fn dax_is_query(unit: &str) -> bool {
    let word = dax_first_word(unit);
    word.eq_ignore_ascii_case("define") || word.eq_ignore_ascii_case("evaluate")
}

/// The first unit of a DAX script (as [`dax_is_query`] reads each unit)
/// that isn't a query: its first word (`"…"` when it has none), or `None`
/// when every unit is a query. What scheduled tasks, headless notebooks and
/// "Ejecutar en varias bases…" treat as a write.
pub fn dax_first_write(units: &[crate::sql::ScriptStatement]) -> Option<String> {
    units
        .iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
        .find(|u| !dax_is_query(&u.text))
        .map(|u| match dax_first_word(&u.text) {
            "" => "…".to_string(),
            w => w.to_ascii_uppercase(),
        })
}

/// The word a DAX unit starts with (letters, digits, `_`), past whitespace
/// and comments; empty when it starts with anything else.
fn dax_first_word(unit: &str) -> &str {
    let mut s = unit;
    loop {
        let t = s.trim_start();
        if let Some(rest) = t.strip_prefix("//").or_else(|| t.strip_prefix("--")) {
            s = rest.find('\n').map_or("", |i| &rest[i..]);
        } else if let Some(rest) = t.strip_prefix("/*") {
            // An unclosed block comment runs to the end.
            s = rest.find("*/").map_or("", |i| &rest[i + 2..]);
        } else {
            s = t;
            break;
        }
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    &s[..end]
}

/// A space-like character some servers may read as whitespace between
/// statements while the guard reads it as part of a word (NBSP, the
/// Unicode spaces, line and paragraph separators, BOM): refused.
fn ambiguous_space(sql: &str) -> Option<char> {
    sql.chars().find(|&c| is_ambiguous_space(c))
}

/// One of the characters [`first_write_in`] refuses as an ambiguous space.
pub(crate) fn is_ambiguous_space(c: char) -> bool {
    matches!(
        c,
        '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200b}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// A carriage return not followed by a line feed. PostgreSQL ends a `--`
/// comment there and MySQL doesn't, so where a comment ends would depend on
/// the server: such SQL is refused rather than guessed.
fn has_lone_cr(sql: &str) -> bool {
    let b = sql.as_bytes();
    b.iter()
        .enumerate()
        .any(|(i, &c)| c == b'\r' && b.get(i + 1) != Some(&b'\n'))
}

fn writes_in(sql: &str, dialect: &ScriptDialect) -> Option<String> {
    statements(sql, dialect)
        .into_iter()
        .find_map(|stmt| statement_write(&stmt, dialect))
}

fn statements(sql: &str, dialect: &ScriptDialect) -> Vec<String> {
    split_script(sql, &dialect.statements())
        .into_iter()
        .filter(|s| s.kind != StatementKind::ClientCommand)
        .map(|s| s.text)
        .collect()
}

/// What makes `stmt` a write: its first keyword, or a word inside it.
fn statement_write(stmt: &str, dialect: &ScriptDialect) -> Option<String> {
    let kw = match leading(stmt, dialect) {
        Leading::Nothing => return None,
        // `[dbo].[proc]` or `"proc"` alone runs the procedure (T-SQL), and
        // anything else that isn't a word can't be told apart: refused.
        Leading::Other(c) => return Some(c.to_string()),
        Leading::Word(kw) => kw,
    };
    if dialect.tsql_blocks && !TSQL_READS.contains(&kw.as_str()) {
        return Some(kw.to_uppercase());
    }
    if !READ_KEYWORDS.contains(&kw.as_str()) {
        return Some(kw.to_uppercase());
    }
    hidden_write(stmt, &kw, dialect)
}

/// A word anywhere in `text` that writes, changes the session or runs code
/// ([`hidden_write`]): for the production check, which reads a statement's
/// own verb itself (`SET NOCOUNT ON`, `DECLARE @d …`) and asks whether the
/// rest hides a write.
pub(crate) fn hidden_write_in(text: &str, dialect: &ScriptDialect) -> Option<String> {
    let first = first_keyword(text, dialect).unwrap_or_default();
    hidden_write(text, &first, dialect)
}

/// A word of `stmt` (not its first) that writes, changes the session or
/// runs code: see [`WRITE_WORDS`], [`WRITE_FUNCTIONS`], [`WRITE_PREFIXES`].
fn hidden_write(stmt: &str, first: &str, dialect: &ScriptDialect) -> Option<String> {
    let toks = name_tokens(stmt, dialect);
    let bytes = stmt.as_bytes();
    let bare = |i: usize| {
        toks[i].kind == TokenKind::Name && !matches!(bytes[toks[i].start], b'"' | b'`' | b'[')
    };
    let is_call = |i: usize| {
        toks.get(i + 1)
            .is_some_and(|t| t.kind == TokenKind::Punct && t.text == "(")
    };
    let lower = |i: usize| toks[i].text.to_ascii_lowercase();
    if first == "pragma" {
        // `PRAGMA [schema.]x = y` and `PRAGMA x(y)` set x, except the reads.
        let mut i = toks
            .iter()
            .position(|t| t.kind == TokenKind::Name && !t.text.eq_ignore_ascii_case("pragma"))?;
        if toks.get(i + 1).is_some_and(|t| t.text == ".")
            && toks.get(i + 2).is_some_and(|t| t.kind == TokenKind::Name)
        {
            i += 2;
        }
        let name = lower(i);
        let assigns = toks
            .iter()
            .any(|t| t.kind == TokenKind::Punct && t.text == "=");
        let with_arg = is_call(i) && !READ_PRAGMAS.contains(&name.as_str());
        if assigns || with_arg || WRITE_PRAGMAS.contains(&name.as_str()) {
            return Some("PRAGMA".into());
        }
    }
    for i in 0..toks.len() {
        if toks[i].kind != TokenKind::Name {
            continue;
        }
        let w = lower(i);
        if i == 1 && w == "create" && SHOW_CREATE.contains(&first) {
            continue;
        }
        // PostgreSQL's `U&"…"` names spell a function with escapes
        // (`U&"\0073et_config"`): what it names can't be checked here.
        if bare(i)
            && w == "u"
            && toks
                .get(i + 1)
                .is_some_and(|t| t.text == "&" && t.start == toks[i].end)
            && toks.get(i + 2).is_some_and(|t| {
                t.start == toks[i + 1].end && matches!(bytes[t.start], b'"' | b'\'')
            })
        {
            return Some("U&".into());
        }
        if bare(i) {
            if let Some((_, next)) = WRITE_PAIRS.iter().find(|(word, _)| *word == w) {
                if toks.get(i + 1).is_some_and(|t| {
                    t.kind == TokenKind::Name
                        && next.contains(&t.text.to_ascii_lowercase().as_str())
                }) {
                    return Some(w.to_uppercase());
                }
            }
        }
        // MySQL's `SELECT … INTO @var` only sets a session variable.
        let into_variable = w == "into" && toks.get(i + 1).is_some_and(|t| t.text == "@");
        if bare(i)
            && WRITE_WORDS.contains(&w.as_str())
            && !(READ_FUNCTIONS.contains(&w.as_str()) && is_call(i))
            && !into_variable
        {
            return Some(w.to_uppercase());
        }
        // Lock hints, as bare words (`[rowlock]` is a column).
        if bare(i) && LOCK_HINTS.contains(&w.as_str()) {
            return Some(w.to_uppercase());
        }
        // Sequences advanced without a call: `NEXT VALUE FOR s` (SQL Server,
        // DB2, Firebird, HANA, H2), `s.NEXTVAL` (Oracle, HANA) and `NEXTVAL
        // FOR s` (DB2).
        let next_is = |k: usize, word: &str| {
            toks.get(i + k)
                .is_some_and(|t| t.kind == TokenKind::Name && t.text.eq_ignore_ascii_case(word))
        };
        if bare(i) && w == "next" && next_is(1, "value") && next_is(2, "for") {
            return Some("NEXT VALUE FOR".into());
        }
        if bare(i) && w == "nextval" && ((i > 0 && toks[i - 1].text == ".") || next_is(1, "for")) {
            return Some("NEXTVAL".into());
        }
        // `SET` outside `CHARACTER SET` changes the session (T-SQL batches).
        if bare(i)
            && w == "set"
            && !(i > 0 && matches!(lower(i - 1).as_str(), "character" | "char"))
        {
            return Some("SET".into());
        }
        if is_call(i) && WRITE_FUNCTIONS.contains(&w.as_str()) {
            return Some(w.to_uppercase());
        }
        // A call or a package member (`xp_cmdshell(…)`, `utl_http.request`),
        // not a column that happens to start the same way.
        let called = is_call(i)
            || toks
                .get(i + 1)
                .is_some_and(|t| t.kind == TokenKind::Punct && t.text == ".");
        if called
            && WRITE_PREFIXES.iter().any(|p| w.starts_with(p))
            && !READ_PACKAGES.contains(&w.as_str())
        {
            return Some(w.to_uppercase());
        }
    }
    None
}

/// Why an estimated plan of `sql` could run something: a statement that
/// changes the plan mode or the session, or a write next to other
/// statements (a single write is only planned, not run).
fn unsafe_to_plan(sql: &str, dialect: &ScriptDialect) -> Option<String> {
    if has_lone_cr(sql) {
        return Some("CR".into());
    }
    if let Some(c) = ambiguous_space(sql) {
        return Some(format!("U+{:04X}", c as u32));
    }
    let sql = expose_versioned(sql, dialect);
    let stmts = statements(&sql, dialect);
    for stmt in &stmts {
        let kw = first_keyword(stmt, dialect);
        if matches!(
            kw.as_deref(),
            Some("set" | "reset" | "begin" | "commit" | "rollback" | "start")
        ) {
            return kw.map(|k| k.to_uppercase());
        }
        let toks = name_tokens(stmt, dialect);
        if let Some(w) = plan_word(&toks) {
            return Some(w);
        }
        if toks.iter().enumerate().any(|(i, t)| {
            t.kind == TokenKind::Name
                && WRITE_FUNCTIONS.contains(&t.text.to_ascii_lowercase().as_str())
                && toks.get(i + 1).is_some_and(|n| n.text == "(")
        }) {
            return Some("FUNCTION".into());
        }
    }
    if stmts.len() > 1 {
        return stmts.iter().find_map(|s| statement_write(s, dialect));
    }
    None
}

/// The first parse-mode word (`PLAN_MODE_WORDS`: SHOWPLAN_*, NOEXEC,
/// FMTONLY, PARSEONLY) of `sql` outside strings and comments (versioned
/// comments read as code), uppercase. A check that parses without running
/// (`Session::check_syntax`) must never send one: it would switch the
/// session back to running statements.
pub fn plan_mode_word(sql: &str, dialect: &ScriptDialect) -> Option<String> {
    plan_word(&name_tokens(&expose_versioned(sql, dialect), dialect))
}

/// The words that switch SQL Server's parse mode, as a server that folds
/// case reads them (`SHOWPLAN` covers every `SHOWPLAN_*`).
const PARSE_MODE_WORDS: &[&str] = &["PARSEONLY", "NOEXEC", "FMTONLY", "SHOWPLAN"];

/// Why `sql` must not reach a check that parses under a session mode (SQL
/// Server's `SET PARSEONLY`), as "no se verificó" says it; `None`: it may.
/// The server must never be able to switch the mode off and run what
/// follows, and it would if it read the text differently from DBine. So the
/// text is left out when:
/// - a parse-mode word appears anywhere in it, strings and comments
///   included, in any letter case, Unicode case folding too (`ſ` is an `S`
///   to a server that ignores case), with any character but printable
///   ASCII between its letters (the server skips some invisible ones);
/// - a carriage return without a line feed, or a space-like Unicode
///   character, could make the server end a comment or a word where DBine
///   doesn't.
pub fn parse_mode_switch(sql: &str, dialect: &ScriptDialect) -> Option<String> {
    if has_lone_cr(sql) {
        return Some("tiene un retorno de carro sin salto de línea".into());
    }
    if let Some(c) = ambiguous_space(sql) {
        let code = format!("U+{:04X}", c as u32);
        return Some(format!("tiene un espacio Unicode ambiguo ({code})"));
    }
    let word = plan_mode_word(sql, dialect).or_else(|| {
        // Uppercased, then without anything but printable ASCII: SQL Server
        // skips some invisible characters inside a keyword (U+034F, U+200D,
        // U+2060, U+FE0F…), so `PARSE<any of them>ONLY` must match too.
        let folded: String = sql
            .chars()
            .flat_map(char::to_uppercase)
            .filter(|c| c.is_ascii_graphic() || *c == ' ')
            .collect();
        PARSE_MODE_WORDS
            .iter()
            .find(|w| folded.contains(*w))
            .map(|w| w.to_string())
    })?;
    Some(format!(
        "menciona {word}, que cambiaría el modo de análisis del servidor"
    ))
}

fn plan_word(toks: &[crate::sql::NameToken]) -> Option<String> {
    toks.iter()
        .find(|t| {
            t.kind == TokenKind::Name
                && PLAN_MODE_WORDS.contains(&t.text.to_ascii_lowercase().as_str())
        })
        .map(|t| t.text.to_uppercase())
}

fn first_keyword(stmt: &str, dialect: &ScriptDialect) -> Option<String> {
    match leading(stmt, dialect) {
        Leading::Word(w) => Some(w),
        _ => None,
    }
}

/// How a statement starts, comments and opening parentheses (`(SELECT …)
/// UNION …`) aside.
enum Leading {
    /// Only comments or spaces: no statement.
    Nothing,
    Word(String),
    /// A quote, a bracket or any other character.
    Other(char),
}

fn leading(stmt: &str, dialect: &ScriptDialect) -> Leading {
    let s = strip_comments(stmt, dialect, false);
    let s = s.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
    // The whole first word: `print_x` or `select1` is a procedure's name
    // (T-SQL runs it), not PRINT or SELECT.
    let word: String = s
        .chars()
        .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '@'))
        .collect();
    match s.chars().next() {
        None => Leading::Nothing,
        Some(c) if c.is_ascii_alphabetic() => Leading::Word(word.to_lowercase()),
        Some(c) => Leading::Other(c),
    }
}

#[async_trait]
impl Session for ReadOnlySession {
    async fn server_version(&mut self) -> Result<String> {
        self.inner.server_version().await
    }
    async fn effective_script_dialect(&mut self) -> Result<Option<ScriptDialect>> {
        self.inner.effective_script_dialect().await
    }
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        self.inner.list_databases().await
    }
    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        self.inner.list_objects().await
    }
    async fn list_schemas(&mut self) -> Result<Option<Vec<crate::SchemaInfo>>> {
        self.inner.list_schemas().await
    }
    async fn list_objects_page(&mut self, query: &crate::ObjectQuery) -> Result<crate::ObjectPage> {
        self.inner.list_objects_page(query).await
    }
    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        self.inner.columns(obj).await
    }
    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        self.inner.definition(obj).await
    }
    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        self.inner.browse_query(obj, limit)
    }
    async fn execute(&mut self, sql: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        if let Some(kw) = self.first_write(sql).await? {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó una sentencia {kw}. Solo se permiten lecturas (SELECT, WITH, SHOW, EXPLAIN…)."
            )));
        }
        if !self.roll_back {
            return self.inner.execute(sql, max_rows, out).await;
        }
        // Implicit transactions: whatever the batch changes is undone. The
        // lock hints that would keep locks for the whole batch and WAITFOR
        // are refused above; no `SET LOCK_TIMEOUT` is sent first, since it
        // would stay on the user's session after the batch.
        match self.inner.set_autocommit(false).await {
            Ok(()) => {}
            Err(Error::Unsupported(_)) => return self.inner.execute(sql, max_rows, out).await,
            Err(e) => return Err(e),
        }
        let ran = self.inner.execute(sql, max_rows, out).await;
        let undone = self.inner.rollback().await;
        let restored = self.inner.set_autocommit(true).await;
        ran?;
        undone?;
        restored
    }
    /// The values travel bound, never as text, so the statement is checked
    /// with each one as `NULL`; it runs as [`Self::execute`] runs a text
    /// (T-SQL: in a transaction that is always rolled back).
    ///
    /// The check reads `NULL` where the driver writes its own placeholder.
    /// That is the same for `?`, `?N`, `@PN` and `:N`, but not where `$`
    /// opens and closes dollar-quoted strings (PostgreSQL, DuckDB and the
    /// like, whose placeholders are `$N`): `$a$ … $a` followed by `$1`
    /// closes the quote on the server (`$a$1`) and not for the check, so
    /// what follows would hide inside it. Those dialects are refused here
    /// (`Unsupported`), and the caller sends the values as literals, which
    /// the check reads whole.
    async fn execute_bound(
        &mut self,
        statement: &crate::params::BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if self.dialect.dollar_quotes {
            return Err(Error::Unsupported(
                "en solo lectura este motor recibe los valores como literales".into(),
            ));
        }
        if let Some(kw) = self
            .first_write(&statement.render(|_| "NULL".into()))
            .await?
        {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó una sentencia {kw}. Solo se permiten lecturas (SELECT, WITH, SHOW, EXPLAIN…)."
            )));
        }
        if !self.roll_back {
            return self.inner.execute_bound(statement, max_rows, out).await;
        }
        match self.inner.set_autocommit(false).await {
            Ok(()) => {}
            Err(Error::Unsupported(_)) => {
                return self.inner.execute_bound(statement, max_rows, out).await
            }
            Err(e) => return Err(e),
        }
        let ran = self.inner.execute_bound(statement, max_rows, out).await;
        let undone = self.inner.rollback().await;
        let restored = self.inner.set_autocommit(true).await;
        ran?;
        undone?;
        restored
    }
    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if let Some(kw) = self.first_write(statement).await? {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó una sentencia {kw}. Solo se permiten lecturas (SELECT, WITH, SHOW, EXPLAIN…)."
            )));
        }
        self.inner.run_read_only(statement, max_rows, out).await
    }
    async fn explain(
        &mut self,
        sql: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        // An actual plan runs the script. An estimated one runs nothing,
        // unless the script turns plan mode off or holds more statements.
        if analyze {
            if let Some(kw) = self.first_write(sql).await? {
                return Err(Error::Query(format!(
                    "Conexión de solo lectura: el plan real ejecutaría una sentencia {kw}. Pedí el plan estimado."
                )));
            }
        } else if let Some(kw) = unsafe_to_plan(sql, &self.dialect) {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: el plan estimado no admite {kw} ni varias sentencias que escriban. Pedí el plan de una sola consulta."
            )));
        }
        self.inner.explain(sql, analyze, max_rows, out).await
    }
    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.inner.interrupter()
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.inner.tls_pin_seen()
    }
    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        self.inner.transaction_state().await
    }
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<crate::Change>>> {
        self.inner.script_changes(text).await
    }
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        self.inner.set_autocommit(on).await
    }
    async fn commit(&mut self) -> Result<()> {
        self.inner.commit().await
    }
    async fn rollback(&mut self) -> Result<()> {
        self.inner.rollback().await
    }
    async fn database_schema(&mut self) -> Result<Vec<crate::TableSchema>> {
        self.inner.database_schema().await
    }
    async fn create_database(&mut self, _name: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden crear bases.".into(),
        ))
    }
    async fn create_database_with(
        &mut self,
        _name: &str,
        _options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden crear bases.".into(),
        ))
    }
    async fn database_properties(&mut self, database: &str) -> Result<crate::DatabaseProperties> {
        self.inner.database_properties(database).await
    }
    async fn alter_database(
        &mut self,
        _database: &str,
        _changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden modificar las propiedades de una base.".into(),
        ))
    }
    async fn create_database_choices(&mut self) -> Result<Vec<crate::FieldChoices>> {
        self.inner.create_database_choices().await
    }
    async fn drop_database(&mut self, _name: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden borrar bases.".into(),
        ))
    }
    async fn monitor(&mut self) -> Result<crate::MonitorSnapshot> {
        self.inner.monitor().await
    }
    async fn blocking(&mut self) -> Result<Vec<crate::BlockedSession>> {
        self.inner.blocking().await
    }
    async fn principals(&mut self) -> Result<Vec<crate::Principal>> {
        self.inner.principals().await
    }
    async fn grants(&mut self, principal: &str) -> Result<Vec<crate::Grant>> {
        self.inner.grants(principal).await
    }
    async fn privileges(&mut self) -> Result<Vec<crate::Privilege>> {
        self.inner.privileges().await
    }
    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<crate::BackupEntry>> {
        self.inner.backups(database).await
    }
    async fn kill_session(&mut self, _id: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden terminar sesiones.".into(),
        ))
    }
    async fn processes(&mut self) -> Result<Vec<crate::ServerProcess>> {
        self.inner.processes().await
    }
    // Reads of the engine's own views: the estimated time works on a
    // read-only connection too.
    async fn own_process_id(&mut self) -> Result<Option<String>> {
        self.inner.own_process_id().await
    }
    async fn statement_progress(&mut self, id: &str) -> Result<Option<crate::StatementProgress>> {
        self.inner.statement_progress(id).await
    }
    async fn statement_stats(&mut self, sql: &str) -> Result<Option<crate::StatementStats>> {
        self.inner.statement_stats(sql).await
    }
    // Reads of the engine's statistics; the script is only text.
    async fn top_statements(
        &mut self,
        opts: &crate::TopStatementsOptions,
    ) -> Result<crate::TopStatements> {
        self.inner.top_statements(opts).await
    }
    async fn statement_plan(
        &mut self,
        which: &crate::StatementPlanRef,
    ) -> Result<crate::StatementPlan> {
        self.inner.statement_plan(which).await
    }
    async fn plan_force_script(
        &mut self,
        which: &crate::StatementPlanRef,
        force: bool,
    ) -> Result<String> {
        self.inner.plan_force_script(which, force).await
    }

    async fn server_settings(&mut self, database: Option<&str>) -> Result<crate::ServerSettings> {
        self.inner.server_settings(database).await
    }
    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden cancelar consultas de otras sesiones.".into(),
        ))
    }
    async fn jobs(&mut self) -> Result<crate::JobList> {
        self.inner.jobs().await
    }
    async fn job_detail(&mut self, id: &str) -> Result<crate::JobDetail> {
        self.inner.job_detail(id).await
    }
    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<crate::JobRun>> {
        self.inner.job_runs(id, limit).await
    }
    async fn job_script(&mut self, id: &str) -> Result<String> {
        self.inner.job_script(id).await
    }
    async fn function_catalog(&mut self) -> Result<Vec<crate::FunctionInfo>> {
        self.inner.function_catalog().await
    }
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<crate::RoutineSignature>> {
        self.inner.routine_parameters(routine).await
    }
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<crate::LookupRow>> {
        // A read: the inner driver builds the SELECT.
        self.inner
            .lookup_rows(table, key_columns, label_column, search, limit)
            .await
    }
    async fn scheduler_info(&mut self) -> Result<crate::SchedulerInfo> {
        self.inner.scheduler_info().await
    }
    async fn scheduler_items(&mut self, kind: &str) -> Result<crate::SchedulerList> {
        self.inner.scheduler_items(kind).await
    }
    async fn scheduler_form(&mut self, kind: &str, id: Option<&str>) -> Result<crate::ObjectForm> {
        let mut form = self.inner.scheduler_form(kind, id).await?;
        form.read_only = true;
        form.notes.push(
            "Conexión de solo lectura: se puede ver y generar el script, pero no guardar.".into(),
        );
        Ok(form)
    }
    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &crate::FormValues,
    ) -> Result<String> {
        self.inner.scheduler_script(kind, id, values).await
    }
    async fn scheduler_save(
        &mut self,
        _kind: &str,
        _id: Option<&str>,
        _values: &crate::FormValues,
    ) -> Result<Option<String>> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden crear ni cambiar objetos del planificador."
                .into(),
        ))
    }
    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        self.inner.scheduler_delete_script(kind, id).await
    }
    async fn scheduler_delete(&mut self, _kind: &str, _id: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden borrar objetos del planificador.".into(),
        ))
    }
    async fn scheduler_action_form(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
    ) -> Result<crate::ObjectForm> {
        self.inner.scheduler_action_form(kind, id, action).await
    }
    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &crate::FormValues,
    ) -> Result<String> {
        self.inner
            .scheduler_action_script(kind, id, action, values)
            .await
    }
    async fn scheduler_action(
        &mut self,
        _kind: &str,
        _id: &str,
        _action: &str,
        _values: &crate::FormValues,
    ) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden ejecutar acciones del planificador.".into(),
        ))
    }
    async fn run_job_from(&mut self, _id: &str, _step: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden ejecutar jobs del servidor.".into(),
        ))
    }
    async fn clear_job_history(&mut self, _id: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se puede borrar el historial de un job.".into(),
        ))
    }
    async fn scheduler_logs(&mut self) -> Result<Vec<crate::MonitorTable>> {
        self.inner.scheduler_logs().await
    }
    async fn run_job(&mut self, _id: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden ejecutar jobs del servidor.".into(),
        ))
    }
    async fn stop_job(&mut self, _id: &str) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden detener jobs del servidor.".into(),
        ))
    }
    async fn set_job_enabled(&mut self, _id: &str, _enabled: bool) -> Result<()> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden habilitar ni deshabilitar jobs del servidor."
                .into(),
        ))
    }
    /// Profiles without changing server settings.
    async fn profiler_start(
        &mut self,
        opts: &crate::ProfilerOptions,
    ) -> Result<crate::ProfilerStarted> {
        let opts = crate::ProfilerOptions {
            change_server: false,
            ..opts.clone()
        };
        self.inner.profiler_start(&opts).await
    }
    async fn profiler_poll(&mut self) -> Result<Vec<crate::ProfiledStatement>> {
        self.inner.profiler_poll().await
    }
    async fn profiler_stop(&mut self) -> Result<()> {
        self.inner.profiler_stop().await
    }
    async fn read_batches(
        &mut self,
        spec: &crate::ReadSpec,
        sink: crate::BatchSinkRef,
    ) -> Result<u64> {
        self.inner.read_batches(spec, sink).await
    }
    async fn bulk_load(
        &mut self,
        _spec: &crate::LoadSpec,
        _columns: &[crate::TransferColumn],
        _source: &mut dyn crate::BatchSource,
        _progress: crate::transfer::Progress<'_>,
    ) -> Result<u64> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden cargar datos.".into(),
        ))
    }
    /// The wrapped session: a driver's native copy only reads from it.
    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        self.inner.as_any()
    }
    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        self.inner.key_range(table, column).await
    }
    async fn delta_summary(&mut self, spec: &crate::DeltaSpec) -> Result<Vec<crate::BucketSum>> {
        self.inner.delta_summary(spec).await
    }
    async fn delta_apply(
        &mut self,
        _spec: &crate::DeltaSpec,
        _buckets: &[i64],
        _columns: &[crate::TransferColumn],
        _source: &mut dyn crate::BatchSource,
        _progress: crate::transfer::Progress<'_>,
    ) -> Result<crate::DeltaResult> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden cargar datos.".into(),
        ))
    }
    async fn write_rows(
        &mut self,
        _spec: &crate::WriteSpec,
        _columns: &[crate::TransferColumn],
        _source: &mut dyn crate::BatchSource,
        _progress: crate::transfer::Progress<'_>,
    ) -> Result<crate::WriteResult> {
        Err(Error::Query(
            "Conexión de solo lectura: no se pueden cargar datos.".into(),
        ))
    }
    /// The server's answer; the UI hides writes of read-only connections itself.
    async fn permissions(&mut self, database: Option<&str>) -> Result<crate::Permissions> {
        self.inner.permissions(database).await
    }
    async fn health_checks(&mut self, database: &str) -> Result<Vec<crate::health::HealthCheck>> {
        self.inner.health_checks(database).await
    }
    async fn row_estimates(&mut self) -> Result<Vec<crate::stats::RowEstimate>> {
        self.inner.row_estimates().await
    }
    async fn object_comments(&mut self) -> Result<Vec<crate::stats::ObjectComment>> {
        self.inner.object_comments().await
    }
    async fn search_code(
        &mut self,
        query: &crate::search::CodeSearch,
    ) -> Result<Option<crate::search::CodeSearchReport>> {
        self.inner.search_code(query).await
    }
    async fn search_values(
        &mut self,
        search: &crate::value_search::ValueSearch,
    ) -> Result<Option<crate::value_search::ValueSearchReport>> {
        self.inner.search_values(search).await
    }
    async fn index_usage(&mut self, table: &ObjectRef) -> Result<Option<crate::IndexUsageReport>> {
        self.inner.index_usage(table).await
    }
    /// A read of one cell by its key (a `SELECT`, or the engine's own key
    /// read): nothing to guard.
    async fn cell_value(
        &mut self,
        req: &crate::cell::CellRequest,
    ) -> Result<crate::cell::CellValue> {
        self.inner.cell_value(req).await
    }
    /// The check only parses: prepare- and plan-based engines have no mode
    /// to switch back, and the one that parses under a session mode (SQL
    /// Server's `SET PARSEONLY`) leaves out, with its reason, every batch
    /// that trips [`parse_mode_switch`], with its own split of the text
    /// (which only the driver knows), and checks the rest. So the whole
    /// text goes through, rather than refusing it for one statement.
    async fn check_syntax(&mut self, sql: &str) -> Result<crate::syntax::SyntaxReport> {
        self.inner.check_syntax(sql).await
    }
    async fn dependents(
        &mut self,
        target: &crate::DependencyTarget,
        scan: &crate::DependencyScan,
    ) -> Result<crate::DependencyReport> {
        self.inner.dependents(target, scan).await
    }

    async fn references(
        &mut self,
        target: &crate::DependencyTarget,
        scan: &crate::DependencyScan,
    ) -> Result<crate::DependencyReport> {
        self.inner.references(target, scan).await
    }

    async fn job_dependents(
        &mut self,
        database: &str,
        target: &crate::DependencyTarget,
        scan: &crate::DependencyScan,
    ) -> Result<crate::DependencyReport> {
        self.inner.job_dependents(database, target, scan).await
    }

    async fn job_references(
        &mut self,
        database: &str,
        job_id: &str,
        scan: &crate::DependencyScan,
    ) -> Result<crate::DependencyReport> {
        self.inner.job_references(database, job_id, scan).await
    }

    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &crate::dependencies::LineageScope,
        scan: &crate::DependencyScan,
    ) -> Result<crate::dependencies::LineageGraph> {
        self.inner.lineage_graph(database, scope, scan).await
    }
}

#[cfg(test)]
mod tests {
    use super::{first_write, first_write_for};

    /// MySQL's `TRUNCATE(x, d)` rounds a number: a read, like `INSERT(…)` and
    /// `REPLACE(…)`. The statement still writes.
    /// T-SQL needs no `;`: a Service Broker or signature statement after a
    /// read in the same batch runs too.
    #[test]
    fn broker_and_signature_statements_after_a_read_write() {
        use super::first_write_in;
        use crate::sql::ScriptDialect;
        let ms = ScriptDialect::tsql();
        for s in [
            "SELECT 1\nADD SIGNATURE TO dbo.p BY CERTIFICATE c",
            "PRINT 'x'\nMOVE CONVERSATION @h TO @g",
            "SELECT 1 GET CONVERSATION GROUP @g FROM q",
            "SELECT 1\nADD SENSITIVITY CLASSIFICATION TO dbo.t.c WITH (LABEL = 'x')",
        ] {
            assert!(first_write_in(s, &ms).is_some(), "{s}");
        }
        assert_eq!(first_write_in("SELECT [add], move, get FROM t", &ms), None);
    }

    #[test]
    fn the_truncate_function_reads() {
        use super::first_write_in;
        use crate::sql::ScriptDialect;
        let my = ScriptDialect::for_hint("mysql");
        assert_eq!(
            first_write_in("SELECT TRUNCATE(price, 2) FROM t", &my),
            None
        );
        assert_eq!(
            first_write_in("TRUNCATE TABLE t", &my).as_deref(),
            Some("TRUNCATE")
        );
        assert_eq!(
            first_write_in("SELECT 1\nTRUNCATE TABLE t", &ScriptDialect::tsql()).as_deref(),
            Some("TRUNCATE")
        );
    }

    #[test]
    fn dax_units_are_queries_only_by_their_first_word() {
        use super::{dax_first_write, dax_is_query};
        use crate::sql::{ScriptStatement, StatementKind};
        for q in [
            "EVALUATE 'Sales'",
            "evaluate {1}",
            "DEFINE MEASURE 'T'[m] = 1 EVALUATE {[m]}",
            "// name\n-- other\n/* block */ EVALUATE\n'T'",
            "\tEVALUATE\n{1}",
        ] {
            assert!(dax_is_query(q), "{q}");
        }
        for w in [
            "GRANT Read TO \"ana@contoso.com\"",
            "EVALUATEX 'T'",
            "'T'",
            "",
            "// EVALUATE\nRENAME MODEL \"a\" TO \"b\"",
            "/* EVALUATE",
            "-- EVALUATE",
            "\u{a0}REVOKE ALL FROM \"x\"",
        ] {
            assert!(!dax_is_query(w), "{w:?}");
        }
        let unit = |text: &str| ScriptStatement {
            text: text.into(),
            start: 0,
            end: text.len(),
            line: 1,
            kind: StatementKind::Sql,
            repeat: 1,
            error: None,
        };
        assert_eq!(
            dax_first_write(&[unit("EVALUATE {1}"), unit("DEFINE VAR x = 1 EVALUATE {x}")]),
            None
        );
        assert_eq!(
            dax_first_write(&[unit("EVALUATE {1}"), unit("grant Read TO \"a\"")]),
            Some("GRANT".into())
        );
        assert_eq!(dax_first_write(&[unit("{1}")]), Some("…".into()));
    }

    #[test]
    fn reads_pass() {
        assert_eq!(
            first_write("select 1; -- delete\n with x as (select 1) select * from x"),
            None
        );
        assert_eq!(first_write("/* update */ SELECT 'a;delete'"), None);
    }

    /// Payloads where one engine's reading of a quote, an escape or a
    /// comment ends a string (or starts one) where another's doesn't: the
    /// write after the `;` is a statement of its own for some engine, so the
    /// engine-blind check refuses them all. Each was a bypass of the
    /// generic reading (Bastion's check) before.
    #[test]
    fn a_write_hidden_by_one_engines_quotes_is_caught() {
        let w = "DELETE FROM t WHERE TRUE";
        for sql in [
            // `\'`, `\"`, `` \` ``: backslash escapes (MySQL, ClickHouse,
            // BigQuery, Spanner, Databricks, Cosmos DB).
            format!("SELECT 'a\\''; {w}; -- '"),
            format!("SELECT \"a\\\"\"; {w}; -- \""),
            format!("SELECT 1 AS `a\\``; {w}; -- `"),
            "SELECT VALUE 'a\\'' FROM c; DELETE FROM \"c\" WHERE {\"id\": \"1\"} -- '".into(),
            "SELECT * FROM c WHERE c.a = \"a\\\"\"; DELETE FROM \"c\" WHERE {\"id\": \"1\"} -- \""
                .into(),
            // Dollar quotes (PostgreSQL, Snowflake).
            format!("SELECT $$'$$; {w}; -- '"),
            format!("SELECT $a$'$a$; {w}; -- '"),
            // `#` and `//` line comments, MySQL's `--` without a space.
            format!("SELECT 1 # '\n; {w}; -- '"),
            format!("SELECT 1 // '\n; {w}; -- '"),
            format!("SELECT 1--1; {w}"),
            // Nested comments (PostgreSQL, SQL Server, Db2).
            format!("SELECT 1 /* /* */ '; */ ; {w}; -- '"),
            // T-SQL's [names], Oracle's q-quotes.
            format!("SELECT [a']; {w}; --']"),
            format!("SELECT q'[']' FROM dual; {w}; -- ']'"),
            // MySQL with NO_BACKSLASH_ESCAPES, and with ANSI_QUOTES.
            format!("SELECT 'a\\' --1 ; {w} # '"),
            format!("SELECT \"a\\\"; {w}; -- \""),
        ] {
            assert!(first_write(&sql).is_some(), "{sql:?}");
        }
        // Plain reads still pass.
        for sql in [
            "SELECT 'it''s', \"a\"\"b\", `c` FROM t",
            "SELECT 'C:\\temp' AS p FROM t",
            "SELECT $$x$$, 7 // 2, 1 # 2",
        ] {
            assert_eq!(first_write(sql), None, "{sql:?}");
        }
    }

    /// Inside a comment that doesn't nest, `/*` is two plain characters:
    /// in `/* x /*/` the `*/` overlapping it ends the comment, as Oracle,
    /// BigQuery, Cassandra and the others read it, and what follows runs.
    #[test]
    fn a_comment_ends_at_an_overlapping_close() {
        use crate::sql::ScriptDialect;
        let gsql = ScriptDialect {
            backslash_escapes: true,
            backtick_backslash: true,
            hash_comments: true,
            ..ScriptDialect::generic()
        };
        for (sql, d) in [
            (
                "SELECT 1 FROM dual /* x /*/; DELETE FROM t",
                ScriptDialect::oracle(),
            ),
            (
                "SELECT 1 /* x /*/; DELETE FROM ds.t WHERE TRUE; -- */",
                gsql,
            ),
            (
                "SELECT 1 /* x /*/; DELETE FROM t; -- */",
                ScriptDialect::generic(),
            ),
        ] {
            assert_eq!(first_write_for(sql, &d).as_deref(), Some("DELETE"), "{sql}");
        }
        // Where comments nest, the inner `/*` opens one more.
        assert_eq!(
            first_write_for("SELECT 1 /* x /*/ y */ */", &ScriptDialect::postgres()),
            None
        );
    }

    /// Read with the engine's own reading, a backslash in a standard string
    /// is a character and a write word inside a string is text: these reads
    /// pass on PostgreSQL, SQL Server and Oracle.
    #[test]
    fn reads_pass_with_the_engines_own_reading() {
        use crate::sql::ScriptDialect;
        let tsql = ScriptDialect::tsql();
        for d in [ScriptDialect::postgres(), tsql, ScriptDialect::oracle()] {
            for sql in [
                r"SELECT * FROM f WHERE dir = 'C:\Windows\' AND name = 'update.exe'",
                r"SELECT * FROM f WHERE dir = 'C:\' AND action = 'delete'",
                r"SELECT * FROM f WHERE a LIKE '%\_%' ESCAPE '\' AND kind = 'insert'",
            ] {
                assert_eq!(first_write_for(sql, &d), None, "{sql} in {d:?}");
            }
        }
        assert_eq!(
            first_write_for("SELECT * FROM #t WHERE note = '\n please delete \n'", &tsql),
            None
        );
        // Each engine's reads, with its reading and with the fallback.
        let snowflake = ScriptDialect {
            slash_comments: true,
            dollar_quotes: true,
            plain_dollar_quotes: true,
            backslash_escapes: true,
            dquote_idents: true,
            ..ScriptDialect::generic()
        };
        for (sql, d) in [
            ("SHOW TABLES", ScriptDialect::mysql()),
            ("DESCRIBE t", ScriptDialect::mysql()),
            ("EXPLAIN SELECT 1", ScriptDialect::postgres()),
            ("VALUES (1)", ScriptDialect::postgres()),
            ("TABLE t", ScriptDialect::postgres()),
            ("PRAGMA table_info(t)", ScriptDialect::generic()),
            ("MATCH {class: V, as: v} RETURN v", ScriptDialect::generic()),
            ("TRAVERSE out() FROM #12:0", ScriptDialect::generic()),
            ("LIST @stage", snowflake),
        ] {
            assert_eq!(first_write_for(sql, &d), None, "{sql}");
            assert_eq!(first_write(sql), None, "{sql} in the fallback");
        }
    }

    /// With the driver's dialect, its own split counts too.
    #[test]
    fn the_drivers_own_split_counts_too() {
        use crate::sql::ScriptDialect;
        let odd = ScriptDialect {
            hash_comments: true,
            backslash_escapes: true,
            ..ScriptDialect::generic()
        };
        assert!(first_write_for("SELECT 1 # '\nDELETE FROM t", &odd).is_some());
        assert_eq!(first_write_for("SELECT 1 FROM t", &odd), None);
    }

    #[test]
    fn writes_are_caught() {
        assert_eq!(
            first_write("select 1; delete from t").as_deref(),
            Some("DELETE")
        );
        assert_eq!(
            first_write("select 1\nGO\ndrop table t").as_deref(),
            Some("DROP")
        );
        // GO inside a comment doesn't split; GO 2 and GO -- x do.
        assert_eq!(
            first_write("select 1 /*\nGO\n*/\nGO 2\nupdate t set a = 1").as_deref(),
            Some("UPDATE")
        );
        assert_eq!(
            first_write("select 1\nGO -- next\ninsert into t values (1)").as_deref(),
            Some("INSERT")
        );
    }

    #[test]
    fn writes_hidden_inside_a_read_are_caught() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        // A T-SQL batch needs no `;` between statements.
        assert_eq!(
            super::first_write_in("SELECT 1 DELETE FROM dbo.t", &t).as_deref(),
            Some("DELETE")
        );
        assert_eq!(
            super::first_write_in("SELECT 1 DROP TABLE dbo.Orders", &t).as_deref(),
            Some("DROP")
        );
        assert_eq!(
            super::first_write_in("SELECT 1 EXEC xp_cmdshell 'whoami'", &t).as_deref(),
            Some("EXEC")
        );
        assert_eq!(
            super::first_write_in("SELECT 1 SET IMPLICIT_TRANSACTIONS ON", &t).as_deref(),
            Some("SET")
        );
        assert_eq!(
            super::first_write_in("SELECT * INTO dbo.copy FROM dbo.t", &t).as_deref(),
            Some("INTO")
        );
        assert_eq!(
            super::first_write_in("SELECT * FROM OPENQUERY(srv, 'delete from t')", &t).as_deref(),
            Some("OPENQUERY")
        );
        for d in [ScriptDialect::generic(), ScriptDialect::postgres(), t] {
            // Data-modifying CTEs.
            assert_eq!(
                super::first_write_in("WITH c AS (SELECT 1 x) DELETE FROM t", &d).as_deref(),
                Some("DELETE"),
                "{d:?}"
            );
            assert_eq!(
                super::first_write_in(
                    "with d as (delete from t returning 1) select count(*) from d",
                    &d
                )
                .as_deref(),
                Some("DELETE"),
                "{d:?}"
            );
            assert_eq!(
                super::first_write_in("select 1 from t for update", &d).as_deref(),
                Some("UPDATE"),
                "{d:?}"
            );
        }
        let pg = ScriptDialect::postgres();
        // Functions that switch the session's read-only mode off or act elsewhere.
        assert_eq!(
            super::first_write_in(
                "SELECT set_config('default_transaction_read_only','off',false)",
                &pg
            )
            .as_deref(),
            Some("SET_CONFIG")
        );
        assert_eq!(
            super::first_write_in("select pg_catalog.set_config('x','y',false)", &pg).as_deref(),
            Some("SET_CONFIG")
        );
        assert_eq!(
            super::first_write_in("select dblink_exec('dbname=x', 'drop table t')", &pg).as_deref(),
            Some("DBLINK_EXEC")
        );
        assert_eq!(
            super::first_write_in("select pg_terminate_backend(123)", &pg).as_deref(),
            Some("PG_TERMINATE_BACKEND")
        );
        assert_eq!(
            super::first_write_in("select query_to_xml('delete from t', true, false, '')", &pg)
                .as_deref(),
            Some("QUERY_TO_XML")
        );
        let ora = ScriptDialect::oracle();
        assert_eq!(
            super::first_write_in("select utl_http.request('http://x') from dual", &ora).as_deref(),
            Some("UTL_HTTP")
        );
        // MySQL writes files from a SELECT.
        assert_eq!(
            super::first_write_in(
                "select * from t into outfile '/tmp/x'",
                &ScriptDialect::mysql()
            )
            .as_deref(),
            Some("INTO")
        );
    }

    #[test]
    fn ordinary_reads_still_pass() {
        use crate::sql::ScriptDialect;
        for d in [
            ScriptDialect::generic(),
            ScriptDialect::postgres(),
            ScriptDialect::tsql(),
            ScriptDialect::mysql(),
            ScriptDialect::oracle(),
        ] {
            assert_eq!(super::first_write_in("select replace(name, 'a', 'b'), update_date, sp_id, deleted from t where note = 'delete me'", &d), None, "{d:?}");
            assert_eq!(
                super::first_write_in(
                    "with x as (select 1 as a) select * from x order by a desc",
                    &d
                ),
                None,
                "{d:?}"
            );
            assert_eq!(
                super::first_write_in("select \"update\" from t", &d),
                None,
                "{d:?}"
            );
            if !d.tsql_blocks {
                assert_eq!(
                    super::first_write_in("show create table t", &d),
                    None,
                    "{d:?}"
                );
            }
        }
        assert_eq!(
            super::first_write_in(
                "select cast(x as char character set utf8mb4) from t",
                &ScriptDialect::mysql()
            ),
            None
        );
        assert_eq!(
            super::first_write_in(
                "select dbms_metadata.get_ddl('TABLE', 'T') from dual",
                &ScriptDialect::oracle()
            ),
            None
        );
        assert_eq!(
            super::first_write_in(
                "select * from t order by dbms_random.value",
                &ScriptDialect::oracle()
            ),
            None
        );
        assert_eq!(
            super::first_write_in(
                "select t.\"set\", \"call\" as \"exec\" from t",
                &ScriptDialect::oracle()
            ),
            None
        );
        assert_eq!(
            super::first_write_in("select [into], [set] from dbo.t", &ScriptDialect::tsql()),
            None
        );
        assert_eq!(
            super::first_write_in("select * from sys.dm_exec_sessions", &ScriptDialect::tsql()),
            None
        );
        assert_eq!(
            super::first_write_in("select count(*) into @n from t", &ScriptDialect::mysql()),
            None
        );
        let lite = ScriptDialect::generic();
        assert_eq!(super::first_write_in("pragma table_info(t)", &lite), None);
        assert_eq!(
            super::first_write_in("pragma main.table_info(t)", &lite),
            None
        );
        assert_eq!(super::first_write_in("pragma journal_mode", &lite), None);
        assert_eq!(
            super::first_write_in("pragma journal_mode = wal", &lite).as_deref(),
            Some("PRAGMA")
        );
        assert_eq!(
            super::first_write_in("pragma writable_schema(1)", &lite).as_deref(),
            Some("PRAGMA")
        );
    }

    #[test]
    fn tsql_state_changes_and_escaped_names_are_caught() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        for (sql, kw) in [
            ("SELECT 1 DISABLE TRIGGER audit ON dbo.t", "DISABLE"),
            ("SELECT 1 ENABLE TRIGGER ALL ON DATABASE", "ENABLE"),
            ("SELECT 1 BACKUP LOG db TO DISK = 'nul'", "BACKUP"),
            ("SELECT 1 RESTORE DATABASE db FROM DISK = 'x'", "RESTORE"),
            ("SELECT 1 WRITETEXT t.c @p 'x'", "WRITETEXT"),
            ("SELECT 1 UPDATETEXT t.c @p 0 NULL 'x'", "UPDATETEXT"),
            ("SELECT 1 SEND ON CONVERSATION @h (0x01)", "SEND"),
            ("SELECT 1 RECEIVE TOP(1) * FROM q", "RECEIVE"),
            ("SELECT 1 END CONVERSATION @h", "END"),
            ("SELECT 1 SAVE TRANSACTION s", "SAVE"),
            ("SELECT 1 COMMIT", "COMMIT"),
            ("SELECT 1 CHECKPOINT", "CHECKPOINT"),
        ] {
            assert_eq!(super::first_write_in(sql, &t).as_deref(), Some(kw), "{sql}");
        }
        // Columns named like the paired words still read.
        assert_eq!(
            super::first_write_in(
                "select enable, disable, save, send, case when a then 1 end from t",
                &t
            ),
            None
        );
        // PostgreSQL's escaped names can spell a refused function.
        let pg = ScriptDialect::postgres();
        assert_eq!(
            super::first_write_in(
                "select U&\"\\0073et_config\"('default_transaction_read_only','off',false)",
                &pg
            )
            .as_deref(),
            Some("U&")
        );
        assert_eq!(
            super::first_write_in(
                "select u&\"!0073et_config\" UESCAPE '!' ('a','b',false)",
                &pg
            )
            .as_deref(),
            Some("U&")
        );
    }

    /// Records what reaches the driver.
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    #[async_trait::async_trait]
    impl crate::Session for Recorder {
        async fn server_version(&mut self) -> crate::error::Result<String> {
            Ok(String::new())
        }
        async fn list_databases(&mut self) -> crate::error::Result<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&mut self) -> crate::error::Result<Vec<crate::model::DbObject>> {
            Ok(vec![])
        }
        async fn columns(
            &mut self,
            _: &crate::model::ObjectRef,
        ) -> crate::error::Result<Vec<crate::model::ColumnInfo>> {
            Ok(vec![])
        }
        async fn definition(
            &mut self,
            _: &crate::model::ObjectRef,
        ) -> crate::error::Result<Option<String>> {
            Ok(None)
        }
        fn browse_query(&self, _: &crate::model::ObjectRef, _: u32) -> String {
            String::new()
        }
        async fn execute(
            &mut self,
            sql: &str,
            _: usize,
            _: &mut crate::model::QueryOutcome,
        ) -> crate::error::Result<()> {
            self.0.lock().unwrap().push(format!("execute {sql}"));
            Ok(())
        }
        async fn execute_bound(
            &mut self,
            statement: &crate::params::BoundStatement,
            _: usize,
            _: &mut crate::model::QueryOutcome,
        ) -> crate::error::Result<()> {
            let text = statement.render(|i| format!("${}", i + 1));
            self.0.lock().unwrap().push(format!("bound {text}"));
            Ok(())
        }
        async fn set_autocommit(&mut self, on: bool) -> crate::error::Result<()> {
            self.0.lock().unwrap().push(format!("autocommit {on}"));
            Ok(())
        }
        async fn rollback(&mut self) -> crate::error::Result<()> {
            self.0.lock().unwrap().push("rollback".into());
            Ok(())
        }
        async fn jobs(&mut self) -> crate::error::Result<crate::JobList> {
            self.0.lock().unwrap().push("jobs".into());
            Ok(Default::default())
        }
        async fn job_runs(
            &mut self,
            id: &str,
            limit: u32,
        ) -> crate::error::Result<Vec<crate::JobRun>> {
            self.0.lock().unwrap().push(format!("runs {id} {limit}"));
            Ok(vec![])
        }
        async fn run_job(&mut self, id: &str) -> crate::error::Result<()> {
            self.0.lock().unwrap().push(format!("run {id}"));
            Ok(())
        }
        async fn stop_job(&mut self, id: &str) -> crate::error::Result<()> {
            self.0.lock().unwrap().push(format!("stop {id}"));
            Ok(())
        }
        async fn set_job_enabled(&mut self, id: &str, on: bool) -> crate::error::Result<()> {
            self.0.lock().unwrap().push(format!("enable {id} {on}"));
            Ok(())
        }
        async fn routine_parameters(
            &mut self,
            routine: &crate::model::ObjectRef,
        ) -> crate::error::Result<Vec<crate::RoutineSignature>> {
            self.0
                .lock()
                .unwrap()
                .push(format!("routine {}", routine.name));
            Ok(vec![crate::RoutineSignature::default()])
        }
        async fn lookup_rows(
            &mut self,
            table: &crate::model::ObjectRef,
            _: &[String],
            _: Option<&str>,
            _: &str,
            _: u32,
        ) -> crate::error::Result<Vec<crate::LookupRow>> {
            self.0
                .lock()
                .unwrap()
                .push(format!("lookup {}", table.name));
            Ok(vec![crate::LookupRow {
                key: vec![serde_json::json!(1)],
                label: None,
            }])
        }

        async fn cell_value(
            &mut self,
            req: &crate::cell::CellRequest,
        ) -> crate::error::Result<crate::cell::CellValue> {
            self.0.lock().unwrap().push(format!("cell {}", req.column));
            Ok(crate::cell::CellValue {
                found: true,
                ..Default::default()
            })
        }

        async fn check_syntax(
            &mut self,
            sql: &str,
        ) -> crate::error::Result<crate::syntax::SyntaxReport> {
            self.0.lock().unwrap().push(format!("syntax {sql}"));
            Ok(crate::syntax::SyntaxReport {
                issues: vec![crate::syntax::SyntaxIssue {
                    statement_index: 0,
                    offset: None,
                    message: "m".into(),
                }],
                checked: vec![0],
                skipped: vec![],
            })
        }

        async fn search_values(
            &mut self,
            _: &crate::value_search::ValueSearch,
        ) -> crate::error::Result<Option<crate::value_search::ValueSearchReport>> {
            self.0.lock().unwrap().push("search_values".into());
            Ok(Some(crate::value_search::ValueSearchReport {
                scanned: 1,
                ..Default::default()
            }))
        }
    }

    #[test]
    fn routine_parameters_pass_through_read_only() {
        use crate::sql::ScriptDialect;
        use crate::Session;
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            ScriptDialect::tsql(),
        );
        let r = crate::model::ObjectRef {
            kind: "function".into(),
            schema: None,
            name: "f".into(),
        };
        assert_eq!(
            ready(ro.routine_parameters(&r)).unwrap(),
            vec![crate::RoutineSignature::default()]
        );
        assert_eq!(*log.lock().unwrap(), ["routine f"]);
    }

    /// The value viewer's read reaches the driver on a read-only session:
    /// it only reads.
    #[test]
    fn cell_value_passes_through_read_only() {
        use crate::Session;
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::new(Box::new(Recorder(log.clone())));
        let req = crate::cell::hostile_request();
        assert!(ready(ro.cell_value(&req)).unwrap().found);
        assert_eq!(*log.lock().unwrap(), [format!("cell {}", req.column)]);
    }

    #[test]
    fn lookup_rows_pass_through_read_only() {
        use crate::Session;
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::new(Box::new(Recorder(log.clone())));
        let t = crate::model::ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "paises".into(),
        };
        assert_eq!(
            ready(ro.lookup_rows(&t, &["id".into()], None, "", 50))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(*log.lock().unwrap(), ["lookup paises"]);
    }

    fn syntax_recorder() -> (
        super::ReadOnlySession,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            crate::sql::ScriptDialect::tsql(),
        );
        (ro, log)
    }

    #[test]
    fn check_syntax_passes_through_read_only() {
        use crate::Session;
        let (mut ro, log) = syntax_recorder();
        let r = ready(ro.check_syntax("SELECT 1")).unwrap();
        assert_eq!((r.issues.len(), r.checked), (1, vec![0]));
        assert_eq!(*log.lock().unwrap(), ["syntax SELECT 1"]);
    }

    /// The wrapper doesn't refuse a whole text for one statement: the
    /// driver whose check runs under a session mode (SQL Server) leaves out,
    /// with its reason, each batch that trips [`super::parse_mode_switch`],
    /// and checks the rest. Prepare- and plan-based checks have no mode.
    #[test]
    fn check_syntax_leaves_parse_mode_switches_to_the_driver() {
        use crate::Session;
        let (mut ro, log) = syntax_recorder();
        let text = "SELECT 1\nGO\nSET NOEXEC ON\nGO\nSELECT\u{a0}2 -- x\rSELECT 3";
        assert!(ready(ro.check_syntax(text)).is_ok());
        assert_eq!(*log.lock().unwrap(), [format!("syntax {text}")]);
    }

    /// What could make a server checking under `SET PARSEONLY` switch it
    /// off and run the rest: a parse-mode word anywhere (strings, comments
    /// and any letter case included), or a character that could make the
    /// server end a comment or a word where DBine doesn't.
    #[test]
    fn parse_mode_switch_finds_what_could_switch_the_server_back() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        for s in [
            "SELECT 1 --x\rSET PARSEONLY OFF\rDROP TABLE dbo.t",
            "SELECT 1\nSET PARSEONLY OFF\nDROP TABLE dbo.t",
            "SET\u{a0}PARSEONLY\u{a0}OFF\nDROP TABLE dbo.t",
            "SELECT 'x' AS [set parseonly off]",
            "-- fmtonly\nSELECT 1",
            "SET PAR\u{17f}EONLY OFF",
            "set showplan_text on",
            "SET NOEXEC OFF",
        ] {
            assert!(super::parse_mode_switch(s, &t).is_some(), "{s:?}");
        }
        // Invisible characters SQL Server skips inside a keyword: under
        // PARSEONLY, `SET PARSE<c>ONLY OFF` switches it off for each.
        for c in [
            '\u{34f}', '\u{180e}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202c}',
            '\u{2060}', '\u{2061}', '\u{2063}', '\u{fe0f}', '\u{0}', '\u{7}',
        ] {
            let s = format!("SELECT 1\nSET PARSE{c}ONLY OFF\nDROP TABLE dbo.t");
            assert!(
                super::parse_mode_switch(&s, &t).is_some(),
                "U+{:04X}",
                c as u32
            );
        }
        assert_eq!(
            super::parse_mode_switch("SELECT 1\r\nFROM t\nWHERE a = 'b'", &t),
            None
        );
        assert!(super::parse_mode_switch("SET PARSEONLY OFF", &t)
            .unwrap()
            .contains("PARSEONLY"));
    }

    #[test]
    fn plan_mode_word_reads_code_only() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        assert_eq!(
            super::plan_mode_word("SET NOEXEC OFF\nSELECT 1", &t).as_deref(),
            Some("NOEXEC")
        );
        assert_eq!(
            super::plan_mode_word("SELECT 'parseonly' -- fmtonly\n", &t),
            None
        );
        // A versioned comment is code.
        assert_eq!(
            super::plan_mode_word("SELECT 1 /*!50000 parseonly */", &ScriptDialect::mysql())
                .as_deref(),
            Some("PARSEONLY")
        );
    }

    #[test]
    fn value_search_reaches_the_driver() {
        use crate::Session;
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::new(Box::new(Recorder(log.clone())));
        let r = ready(ro.search_values(&Default::default())).unwrap();
        assert_eq!(r.map(|r| r.scanned), Some(1));
        assert_eq!(*log.lock().unwrap(), ["search_values"]);
    }

    #[test]
    fn jobs_are_read_but_never_run_stopped_or_toggled() {
        use crate::sql::ScriptDialect;
        use crate::Session;
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            ScriptDialect::tsql(),
        );
        ready(ro.jobs()).unwrap();
        ready(ro.job_runs("j1", 20)).unwrap();
        assert!(ready(ro.run_job("j1")).is_err());
        assert!(ready(ro.stop_job("j1")).is_err());
        assert!(ready(ro.set_job_enabled("j1", false)).is_err());
        assert_eq!(*log.lock().unwrap(), ["jobs", "runs j1 20"]);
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

    #[test]
    fn tsql_reads_run_in_a_transaction_that_is_rolled_back() {
        use crate::sql::ScriptDialect;
        use crate::Session;
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            ScriptDialect::tsql(),
        );
        ready(ro.execute("SELECT 1", 10, &mut Default::default())).unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            [
                "autocommit false",
                "execute SELECT 1",
                "rollback",
                "autocommit true"
            ]
        );
        // Other dialects keep their own read-only mode: no extra round trips.
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            ScriptDialect::postgres(),
        );
        ready(ro.execute("SELECT 1", 10, &mut Default::default())).unwrap();
        assert_eq!(*log.lock().unwrap(), ["execute SELECT 1"]);
    }

    #[test]
    fn bound_reads_pass_and_bound_writes_are_refused() {
        use crate::params::{BoundPart, BoundStatement, ParamValue};
        use crate::sql::ScriptDialect;
        use crate::Session;
        let bound = |sql: &str| BoundStatement {
            parts: vec![
                BoundPart::Text(sql.into()),
                BoundPart::Param(0),
                BoundPart::Text(" ESCAPE '!'".into()),
            ],
            values: vec![ParamValue::Text("%a'; DROP TABLE t; --%".into())],
        };
        // A read: the values go bound, as the engine takes them.
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            ScriptDialect::mysql(),
        );
        let read = bound("SELECT a FROM t WHERE a LIKE ");
        ready(ro.execute_bound(&read, 10, &mut Default::default())).unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            ["bound SELECT a FROM t WHERE a LIKE $1 ESCAPE '!'"]
        );
        // A write is refused before anything runs.
        let write = bound("DELETE FROM t WHERE a LIKE ");
        let e = ready(ro.execute_bound(&write, 10, &mut Default::default())).unwrap_err();
        assert!(e.to_string().contains("DELETE"), "{e}");
        assert_eq!(log.lock().unwrap().len(), 1);
        // T-SQL: in the transaction that is always rolled back.
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            ScriptDialect::tsql(),
        );
        ready(ro.execute_bound(&read, 10, &mut Default::default())).unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            [
                "autocommit false",
                "bound SELECT a FROM t WHERE a LIKE $1 ESCAPE '!'",
                "rollback",
                "autocommit true"
            ]
        );
    }

    #[test]
    fn dollar_quote_dialects_never_bind_through_the_guard() {
        // `$a$ … $a` then a `$1` placeholder closes the dollar quote on the
        // server (`$a$1`) but not for the guard, which sees each value as
        // `NULL`: the DELETE after it would hide inside the quote.
        use crate::params::{BoundPart, BoundStatement, ParamValue};
        use crate::sql::ScriptDialect;
        use crate::Session;
        let payload = BoundStatement {
            parts: vec![
                BoundPart::Text("SELECT $a$ x $a".into()),
                BoundPart::Param(0),
                BoundPart::Text("; DELETE FROM t; SELECT $a$ y $a$".into()),
            ],
            values: vec![ParamValue::Text("1".into())],
        };
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut ro = super::ReadOnlySession::with_dialect(
            Box::new(Recorder(log.clone())),
            ScriptDialect::postgres(),
        );
        // Unsupported: the caller sends literals, which the guard reads whole.
        let e = ready(ro.execute_bound(&payload, 10, &mut Default::default())).unwrap_err();
        assert!(matches!(e, crate::error::Error::Unsupported(_)), "{e:?}");
        assert!(log.lock().unwrap().is_empty());
    }

    /// Every bypass the security scans found, round after round: none may
    /// pass again, in the dialect it was found in and in the generic MCP check.
    #[test]
    fn every_reported_bypass_stays_closed() {
        use crate::sql::ScriptDialect;
        let (t, pg, my, ora) = (
            ScriptDialect::tsql(),
            ScriptDialect::postgres(),
            ScriptDialect::mysql(),
            ScriptDialect::oracle(),
        );
        let sf = ScriptDialect {
            backslash_escapes: true,
            dquote_idents: true,
            dollar_quotes: true,
            slash_comments: true,
            ..ScriptDialect::generic()
        };
        let cases: &[(&str, &ScriptDialect)] = &[
            // First scan: first-keyword filter.
            ("SELECT 1 DELETE FROM dbo.t", &t),
            ("SELECT 1 DROP TABLE dbo.Orders", &t),
            ("WITH c AS (SELECT 1 x) DELETE FROM dbo.t", &t),
            ("with d as (delete from t returning 1) select count(*) from d", &pg),
            ("SELECT * INTO dbo.copy FROM dbo.t", &t),
            ("SELECT 1 EXEC xp_cmdshell 'whoami'", &t),
            ("SELECT set_config('default_transaction_read_only','off',false)", &pg),
            ("select dblink_exec('dbname=x', 'drop table t')", &pg),
            ("select * from t into outfile '/tmp/x'", &my),
            ("select utl_http.request('http://x') from dual", &ora),
            // Gate on dd3903d: escaped names, T-SQL state changes.
            ("select U&\"\\0073et_config\"('default_transaction_read_only','off',false)", &pg),
            ("SELECT 1 DISABLE TRIGGER audit ON dbo.t", &t),
            ("SELECT 1 BACKUP LOG db TO DISK = 'nul'", &t),
            ("SELECT 1 SEND ON CONVERSATION @h (0x01)", &t),
            ("SELECT 1 COMMIT", &t),
            // Gate on 48b0bf5: statements that don't start with a word.
            ("[dbo].[purge_all]", &t),
            ("\"purge_all\"", &t),
            ("(SELECT set_config('a','b',false))", &pg),
            ("(SELECT 1) DELETE FROM t", &t),
            // Gate on 7e9e50c: read leads that exempted what followed.
            ("SHOW x DELETE FROM t COMMIT", &t),
            ("DESC t UPDATE t SET a = 1", &t),
            ("pragma table_info(t) delete from t", &ScriptDialect::generic()),
            // Gate on 7752c41: partial lead words, CR in comments.
            ("print_cleanup", &t),
            ("select1", &t),
            ("SELECT 1 --x\r, set_config('a','b',false)", &pg),
            // Gate on b350379: a quote after a lone CR in a MySQL comment.
            ("SELECT 1 -- x\r'\n; SET SESSION TRANSACTION READ WRITE; DELETE FROM customers -- '", &my),
            ("SELECT 1 # x\r'\n; DELETE FROM customers # '", &my),
            // Side-effect functions found reviewing the b350379 fix.
            ("select load_extension('/tmp/x.so')", &ScriptDialect::generic()),
            ("select writefile('/tmp/x', 'y')", &ScriptDialect::generic()),
            ("select pg_notify('c', 'x')", &pg),
            ("select * from pg_logical_slot_get_changes('s', null, null)", &pg),
            ("select pg_replication_slot_advance('s', '0/0')", &pg),
            ("SELECT SYSTEM$ABORT_SESSION(1)", &ScriptDialect::generic()),
            ("SELECT SYSTEM$CANCEL_ALL_QUERIES(1)", &ScriptDialect::generic()),
            ("SELECT 1\u{a0}DELETE FROM t", &t),
            // Locks other sessions would wait on.
            ("select pg_advisory_lock(1)", &pg),
            ("select pg_try_advisory_xact_lock(1)", &pg),
            ("select get_lock('x', 10)", &my),
            ("select 1 from t lock in share mode", &my),
            ("select * from t for share", &pg),
            // Release gate: Snowflake's `//` comments hid a quote or a `;`.
            ("SELECT 1 // it's\nDELETE FROM t", &sf),
            ("SELECT 1 // '\n; DELETE FROM t; -- '", &sf),
            // T-SQL lock hints the read-only transaction would hold, and WAITFOR.
            ("SELECT * FROM dbo.t WITH (UPDLOCK)", &t),
            ("SELECT * FROM dbo.t WITH (TABLOCKX, HOLDLOCK)", &t),
            ("SELECT * FROM dbo.t WITH (XLOCK, ROWLOCK)", &t),
            ("SELECT * FROM dbo.t WITH (SERIALIZABLE)", &t),
            ("SELECT * FROM dbo.t (REPEATABLEREAD)", &t),
            ("SELECT * FROM dbo.t WITH (PAGLOCK) WHERE a = 1", &t),
            ("SELECT * FROM t HOLDLOCK", &t),
            ("SELECT * FROM dbo.t WITH (TABLOCK)", &t),
            ("SELECT 1 WAITFOR DELAY '01:00:00'", &t),
            // Sequences advanced without a call.
            ("SELECT NEXT VALUE FOR dbo.seq", &t),
            ("select next value for seq from rdb$database", &ScriptDialect::firebird()),
            ("select seq.nextval from dual", &ora),
            ("SELECT \"S\".NEXTVAL FROM DUMMY", &ScriptDialect::generic()),
            ("values nextval for seq", &ScriptDialect::db2()),
            ("select gen_id(g, 1) from rdb$database", &ScriptDialect::firebird()),
        ];
        for (sql, d) in cases {
            assert!(super::first_write_in(sql, d).is_some(), "{sql:?} in {d:?}");
            assert!(
                super::first_write(sql).is_some(),
                "{sql:?} in the MCP pre-check"
            );
        }
        // Estimated plans: SHOWPLAN turned off by a later batch.
        assert!(super::unsafe_to_plan(
            "SELECT 1\nGO\nSET SHOWPLAN_XML OFF\nGO\nDROP TABLE dbo.orders",
            &t
        )
        .is_some());
    }

    #[test]
    fn lock_hints_sequences_and_slash_comments_leave_plain_reads_alone() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        let sf = ScriptDialect {
            backslash_escapes: true,
            dquote_idents: true,
            dollar_quotes: true,
            slash_comments: true,
            ..ScriptDialect::generic()
        };
        for (sql, d) in [
            ("SELECT * FROM dbo.t WITH (NOLOCK)", &t),
            ("SELECT [rowlock], [updlock] FROM dbo.t", &t),
            ("SELECT next_value, value FROM dbo.t", &t),
            ("select s.currval from dual", &ScriptDialect::oracle()),
            ("SELECT 1 // a comment with it's quote\nFROM t", &sf),
            ("SELECT '//', \"a//b\" FROM t", &sf),
        ] {
            assert_eq!(super::first_write_in(sql, d), None, "{sql}");
        }
        // The MCP pre-check reads `//` both ways: DuckDB's integer division
        // still reads, a statement hidden behind it doesn't.
        assert_eq!(super::first_write("SELECT 7 // 2"), None);
        assert_eq!(
            super::first_write("SELECT 1 // it's\nDELETE FROM t").as_deref(),
            Some("DELETE")
        );
        assert_eq!(
            super::first_write_in("SELECT 1 WITH (UPDLOCK)", &t).as_deref(),
            Some("UPDLOCK")
        );
        assert_eq!(
            super::first_write_in("SELECT NEXT VALUE FOR s", &t).as_deref(),
            Some("NEXT VALUE FOR")
        );
    }

    #[test]
    fn a_lead_is_the_whole_word_and_comments_end_at_cr() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        for sql in ["print_cleanup", "select1", "with_x @a = 1", "usedb"] {
            assert!(super::first_write_in(sql, &t).is_some(), "{sql}");
            assert!(super::first_write(sql).is_some(), "{sql}");
        }
        // A lone CR ends a `--` comment in PostgreSQL but not in MySQL: refused.
        let pg = ScriptDialect::postgres();
        let my = ScriptDialect::mysql();
        assert_eq!(
            super::first_write_in("SELECT 1 --x\r, set_config('a','b',false)", &pg).as_deref(),
            Some("CR")
        );
        assert_eq!(
            super::first_write_in(
                "SELECT 1 -- x\r'\n; SET SESSION TRANSACTION READ WRITE; DELETE FROM t -- '",
                &my
            )
            .as_deref(),
            Some("CR")
        );
        assert_eq!(
            super::first_write_in("SELECT 1 # x\r'\n; DELETE FROM t # '", &my).as_deref(),
            Some("CR")
        );
        assert_eq!(
            super::first_write("select 1 -- c\rdelete from t").as_deref(),
            Some("CR")
        );
        assert!(super::unsafe_to_plan("select 1 -- c\rdelete from t", &pg).is_some());
        // CRLF scripts read as before.
        assert_eq!(
            super::first_write_in("select 1 -- note\r\nfrom t", &pg),
            None
        );
        assert_eq!(
            super::first_write_in("select 1 -- note\r\nfrom t", &my),
            None
        );
    }

    #[test]
    fn read_leads_dont_exempt_what_follows() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        // In T-SQL these leads would run as procedure calls.
        for sql in [
            "SHOW x DELETE FROM t COMMIT",
            "DESCRIBE t",
            "DESC t UPDATE t SET a = 1",
            "PRAGMA x",
            "VALUES (1)",
        ] {
            assert!(super::first_write_in(sql, &t).is_some(), "{sql}");
        }
        assert_eq!(
            super::first_write_in("SELECT 1; USE db; PRINT 'x'", &t),
            None
        );
        // Elsewhere they read, but what follows is still checked.
        let g = ScriptDialect::generic();
        assert_eq!(
            super::first_write("SHOW x DELETE FROM t").as_deref(),
            Some("DELETE")
        );
        assert_eq!(
            super::first_write("DESCRIBE t COMMIT").as_deref(),
            Some("COMMIT")
        );
        assert_eq!(
            super::first_write_in("pragma table_info(t) delete from t", &g).as_deref(),
            Some("DELETE")
        );
        assert_eq!(
            super::first_write_in("show create table t", &ScriptDialect::mysql()),
            None
        );
        assert_eq!(
            super::first_write_in("describe t", &ScriptDialect::mysql()),
            None
        );
    }

    #[test]
    fn statements_that_dont_start_with_a_word_fail_closed() {
        use crate::sql::ScriptDialect;
        let pg = ScriptDialect::postgres();
        let t = ScriptDialect::tsql();
        // Parenthesized reads still read, and their words are checked.
        assert_eq!(
            super::first_write_in("(SELECT 1) UNION (SELECT 2)", &pg),
            None
        );
        assert_eq!(super::first_write_in("((select a from t))", &pg), None);
        assert_eq!(
            super::first_write_in(
                "(SELECT set_config('default_transaction_read_only','off',false))",
                &pg
            )
            .as_deref(),
            Some("SET_CONFIG")
        );
        assert_eq!(
            super::first_write_in("(SELECT 1) DELETE FROM t", &t).as_deref(),
            Some("DELETE")
        );
        // A quoted or bracketed name alone runs a procedure in T-SQL.
        assert_eq!(
            super::first_write_in("[dbo].[purge_all]", &t).as_deref(),
            Some("[")
        );
        assert_eq!(
            super::first_write_in("\"purge_all\"", &t).as_deref(),
            Some("\"")
        );
        assert_eq!(
            super::first_write_in("{call purge_all}", &pg).as_deref(),
            Some("{")
        );
        // Comments alone are no statement.
        assert_eq!(super::first_write_in("select 1; -- the end", &pg), None);
        assert_eq!(super::first_write_in("/* nothing */", &t), None);
        // The MCP pre-check uses the same rule.
        assert_eq!(
            super::first_write("[dbo].[purge_all]").as_deref(),
            Some("[")
        );
    }

    #[test]
    fn estimated_plans_refuse_what_could_run() {
        use crate::sql::ScriptDialect;
        let t = ScriptDialect::tsql();
        // SHOWPLAN turned off by a later batch would run the rest.
        assert!(super::unsafe_to_plan(
            "SELECT 1\nGO\nSET SHOWPLAN_XML OFF\nGO\nDROP TABLE dbo.orders",
            &t
        )
        .is_some());
        assert!(super::unsafe_to_plan("SET NOEXEC OFF", &t).is_some());
        assert!(
            super::unsafe_to_plan("select 1; delete from t", &ScriptDialect::postgres()).is_some()
        );
        assert!(super::unsafe_to_plan(
            "select set_config('a','b',false)",
            &ScriptDialect::postgres()
        )
        .is_some());
        // One statement, even a write, is only planned.
        assert_eq!(
            super::unsafe_to_plan("DELETE FROM dbo.t WHERE id = 1", &t),
            None
        );
        assert_eq!(
            super::unsafe_to_plan(
                "select * from t; select * from u",
                &ScriptDialect::postgres()
            ),
            None
        );
    }

    #[test]
    fn the_driver_dialect_keeps_blocks_and_quotes_whole() {
        use crate::sql::ScriptDialect;
        // A dollar-quoted body is one statement (a DO block is a write).
        let pg = ScriptDialect::postgres();
        assert_eq!(
            super::first_write_in("select $$; delete from t; $$", &pg),
            None
        );
        assert_eq!(
            super::first_write_in("DO $$ begin delete from t; end $$", &pg).as_deref(),
            Some("DO")
        );
        // DELIMITER is the client's: not a write.
        let my = ScriptDialect::mysql();
        assert_eq!(
            super::first_write_in("DELIMITER //\nselect 1//\nDELIMITER ;\nselect 2;", &my),
            None
        );
    }

    #[test]
    fn mysql_comment_quirks_dont_hide_writes() {
        use crate::sql::ScriptDialect;
        for d in [
            ScriptDialect::mysql(),
            ScriptDialect::generic(),
            ScriptDialect::postgres(),
        ] {
            // MySQL runs a versioned comment's content.
            assert_eq!(
                super::first_write_in("select 1; /*!50000 delete from t */;", &d).as_deref(),
                Some("DELETE"),
                "{d:?}"
            );
            assert_eq!(
                super::first_write_in("select 1 /*!; delete from t */", &d).as_deref(),
                Some("DELETE"),
                "{d:?}"
            );
            assert_eq!(
                super::first_write_in("select 1; /*M!100101 drop table t */", &d).as_deref(),
                Some("DROP"),
                "{d:?}"
            );
            // Real comments still hide nothing and block nothing.
            assert_eq!(
                super::first_write_in("select 1 -- ; delete from t\n", &d),
                None,
                "{d:?}"
            );
            assert_eq!(
                super::first_write_in("select /*+ hint */ 1; /* delete */ select 2", &d),
                None,
                "{d:?}"
            );
        }
        // A plain comment that hides a write in PostgreSQL: still caught.
        assert_eq!(
            super::first_write_in("select 1; --x\ndelete from t", &ScriptDialect::postgres())
                .as_deref(),
            Some("DELETE")
        );
        // `--1` isn't a comment in MySQL: the delete after it runs.
        assert_eq!(
            super::first_write_in("select 1--1; delete from t;", &ScriptDialect::mysql())
                .as_deref(),
            Some("DELETE")
        );
        assert_eq!(
            super::first_write_in("select 1 --note; drop\n", &ScriptDialect::mysql()).as_deref(),
            Some("DROP")
        );
    }

    #[test]
    fn mysql_dash_rule_only_applies_to_mysql() {
        use crate::sql::ScriptDialect;
        // Elsewhere `--note` is a comment to the end of the line: a read.
        for d in [
            ScriptDialect::postgres(),
            ScriptDialect::generic(),
            ScriptDialect::tsql(),
            ScriptDialect::oracle(),
        ] {
            assert_eq!(
                super::first_write_in("select 1 --note; drop\n", &d),
                None,
                "{d:?}"
            );
            assert_eq!(
                super::first_write_in("select 1--1; delete from t;", &d),
                None,
                "{d:?}"
            );
            // A write on the next line is still caught.
            assert_eq!(
                super::first_write_in("select 1 --note\n; drop table t", &d).as_deref(),
                Some("DROP"),
                "{d:?}"
            );
        }
    }
}
