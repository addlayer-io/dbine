//! What a run changes: the statements the editor asks about before running
//! on a production connection (docs/script-execution.md). A driver answers
//! through [`crate::Session::script_changes`] with the allowlist its
//! read-only mode uses; when it gives no answer, the app uses
//! [`default_changes`], where anything it can't tell is a read asks.

use serde::{Deserialize, Serialize};

use crate::read_only;
use crate::sql::{
    name_tokens, statement_segments, ScriptDialect, ScriptStatement, StatementKind, TokenKind,
};
use crate::Language;

/// A statement of a run that changes data or structure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// What makes it a change, as the dialog shows it: the statement's verb
    /// (`INSERT`, `SET`, `DELETE /idx`…).
    pub keyword: String,
    /// Byte offsets of the statement in the text sent.
    pub start: usize,
    pub end: usize,
    /// 1-based line of `start`.
    pub line: u32,
}

impl Change {
    /// The statement at `text[start..end]`, its line counted in
    /// `text[..start]`.
    pub fn at(text: &str, keyword: impl Into<String>, start: usize, end: usize) -> Change {
        let line = 1 + text.as_bytes()[..start.min(text.len())]
            .iter()
            .filter(|&&c| c == b'\n')
            .count() as u32;
        Change {
            keyword: keyword.into(),
            start,
            end,
            line,
        }
    }
}

/// What a run of `units` (the driver's own split) changes when its session
/// doesn't say. Client commands never; then, by language:
/// - SQL and CQL: the read-only guard ([`read_only::first_write_in`]) on each
///   statement of each unit that writes ([`statement_segments`]: a T-SQL
///   batch lists every statement that changes something), except transaction
///   control alone ([`changes_nothing`]), declarations and session options
///   ([`quiet_statement`]);
/// - DAX: any unit but a query (`EVALUATE`, `DEFINE`);
/// - any other language: every unit but transaction control alone, since
///   nothing here can tell a read.
pub fn default_changes(
    language: Language,
    dialect: &ScriptDialect,
    units: &[ScriptStatement],
) -> Vec<Change> {
    let mut out = Vec::new();
    for u in units
        .iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
    {
        let at = |keyword: String, s: usize, e: usize| Change {
            keyword,
            start: u.start + s,
            end: u.start + e,
            line: u.line
                + u.text.as_bytes()[..s]
                    .iter()
                    .filter(|&&c| c == b'\n')
                    .count() as u32,
        };
        match language {
            Language::Sql | Language::Cql => {
                // The write check first, on the whole unit. A T-SQL batch is
                // read statement by statement even when the guard takes it for
                // a read: a reserved verb it doesn't know (`SELECT 1` ⏎ `OPEN
                // MASTER KEY …`) starts a statement of its own.
                let unit_write = read_only::first_write_in(&u.text, dialect);
                if unit_write.is_none() && !dialect.tsql_blocks {
                    continue;
                }
                // Text the server could read another way: the unit asks whole.
                if let Some(w) = unit_write
                    .as_ref()
                    .filter(|w| *w == "CR" || w.starts_with("U+"))
                {
                    out.push(at(w.clone(), 0, u.text.len()));
                    continue;
                }
                // An Oracle block is code that runs as a whole: no statement
                // inside it is skipped (`BEGIN snapshot; END;` calls a procedure).
                // (SQL*Plus commands are units of their own too, not blocks.)
                let plsql_block = u.kind == StatementKind::Block
                    && dialect.plsql_blocks
                    && crate::sql::leading_keyword(&u.text, dialect)
                        .is_some_and(|k| k == "begin" || k == "declare");
                if let Some(w) = unit_write.as_ref().filter(|_| plsql_block) {
                    out.push(at(w.clone(), 0, u.text.len()));
                    continue;
                }
                let (mut found, mut explained) = (Vec::new(), false);
                for (s, e) in statement_segments(&u.text, dialect) {
                    statement_changes(&u.text, s, e, dialect, &mut found, &mut explained);
                }
                // A write no statement accounts for: the unit asks whole.
                if let Some(w) = unit_write.filter(|_| found.is_empty() && !explained) {
                    out.push(at(w, 0, u.text.len()));
                }
                out.extend(found.into_iter().map(|(kw, s, e)| at(kw, s, e)));
            }
            Language::Dax => {
                if let Some(kw) = read_only::dax_first_write(std::slice::from_ref(u)) {
                    out.push(at(kw, 0, u.text.len()));
                }
            }
            _ => {
                if !changes_nothing(&u.text, dialect) {
                    out.push(at(first_word(&u.text), 0, u.text.len()));
                }
            }
        }
    }
    out
}

/// The words a transaction-control statement may have after its verb
/// (`COMMIT WORK`, `ROLLBACK TO SAVEPOINT a`, `START TRANSACTION READ ONLY`,
/// `BEGIN IMMEDIATE`…).
const TX_WORDS: &[&str] = &[
    "work",
    "tran",
    "transaction",
    "to",
    "savepoint",
    "and",
    "no",
    "chain",
    "release",
    "deferred",
    "immediate",
    "exclusive",
    "isolation",
    "level",
    "read",
    "write",
    "only",
    "committed",
    "uncommitted",
    "repeatable",
    "serializable",
    "with",
    "consistent",
    "snapshot",
    "deferrable",
    "not",
    "distributed",
];

/// Words after which a transaction-control statement takes a name
/// (`COMMIT TRAN t1`, `ROLLBACK TO SAVEPOINT a`, `SAVEPOINT a`, `RELEASE a`).
const NAMED_AFTER: &[&str] = &["tran", "transaction", "savepoint", "to", "release"];

/// The changes of the statement at `text[s..e]` (byte offsets in `text`):
/// none when it reads, or when it's transaction control or a quiet statement
/// in its own complete form ([`tx_prefix`], [`quiet_prefix`]). Whatever
/// follows that form is a statement of its own, read the same way: a T-SQL
/// batch needs no `;`, so `SET NOCOUNT ON` ⏎ `ADD SIGNATURE …` is two
/// statements, and the second one asks under its own verb. Fails closed: a
/// leftover the read-only guard doesn't take for a read asks.
fn statement_changes(
    text: &str,
    s: usize,
    e: usize,
    dialect: &ScriptDialect,
    found: &mut Vec<(String, usize, usize)>,
    explained: &mut bool,
) {
    let stmt = &text[s..e];
    let Some(kw) = read_only::first_write_in(stmt, dialect) else {
        return;
    };
    // Transaction control alone, or a SQL*Plus remark line.
    if changes_nothing(stmt, dialect) {
        *explained = true;
        return;
    }
    let prefix = quiet_prefix(stmt, dialect).or_else(|| tx_prefix(stmt, dialect));
    let Some(len) = prefix else {
        found.push((kw, s, e));
        return;
    };
    let rest = &stmt[len..];
    let skip = rest.len()
        - rest
            .trim_start_matches(|c: char| c.is_whitespace() || c == ';')
            .len();
    if s + len + skip >= e {
        *explained = true;
        return;
    }
    // What follows the form starts the next statement only with a statement
    // word; anything else means the form went on in a way it doesn't know
    // (`SET @n = NEXT VALUE FOR s`): the whole statement asks.
    let next = Toks::new(&text[s + len + skip..e], dialect).word();
    if next.is_some_and(|w| STATEMENT_WORDS.contains(&w.as_str())) {
        *explained = true;
        statement_changes(text, s + len + skip, e, dialect, found, explained);
    } else {
        found.push((kw, s, e));
    }
}

/// Whether `stmt` is exactly one transaction-control statement (`COMMIT`,
/// `ROLLBACK [TO SAVEPOINT a]`, `BEGIN [TRAN]`, `START TRANSACTION`,
/// `SAVEPOINT a`…) or a SQL*Plus remark line (`PROMPT`, `REM`): it changes
/// nothing by itself, so a production run doesn't ask for it. Anything after
/// that form (`BEGIN TRAN` ⏎ `EXEC('…')`, `COMMIT; DROP TABLE t`,
/// `ROLLBACK` ⏎ `SHUTDOWN`) makes it something else, and so does a block
/// (`BEGIN … END`, `BEGIN BATCH`).
pub fn changes_nothing(stmt: &str, dialect: &ScriptDialect) -> bool {
    let toks = name_tokens(stmt, dialect);
    let Some(first) = toks.first() else {
        return false;
    };
    if first.kind == TokenKind::Name
        && matches!(
            first.text.to_lowercase().as_str(),
            "prompt" | "rem" | "remark"
        )
    {
        return !stmt.trim().contains('\n');
    }
    tx_prefix(stmt, dialect).is_some_and(|len| {
        stmt[len..]
            .trim_matches(|c: char| c.is_whitespace() || c == ';')
            .is_empty()
    })
}

/// The length of the transaction-control statement `stmt` starts with:
/// its verb, the transaction words after it, and a transaction or
/// savepoint name right after `TRAN`, `TRANSACTION`, `SAVEPOINT`, `TO` or
/// `RELEASE` on the same line.
fn tx_prefix(stmt: &str, dialect: &ScriptDialect) -> Option<usize> {
    let mut t = Toks::new(stmt, dialect);
    match t.word()?.as_str() {
        "start" if t.word_at(1).as_deref() == Some("transaction") => t.bump_n(2),
        "commit" | "rollback" | "begin" | "end" | "savepoint" | "release" => t.bump(),
        _ => return None,
    }
    let mut prev = t.last_word();
    while let Some(w) = t.word() {
        if TX_WORDS.contains(&w.as_str()) {
            t.bump();
        } else if NAMED_AFTER.contains(&prev.as_str())
            && !STATEMENT_WORDS.contains(&w.as_str())
            && !t.starts_line()
        {
            t.bump();
            break;
        } else {
            break;
        }
        prev = w;
    }
    Some(t.end())
}

/// Statement words of T-SQL and the other dialects that never name a
/// transaction or a savepoint, nor stand for a value in an expression: the
/// next statement of a batch.
const STATEMENT_WORDS: &[&str] = &[
    "select",
    "insert",
    "update",
    "delete",
    "merge",
    "create",
    "alter",
    "drop",
    "truncate",
    "exec",
    "execute",
    "call",
    "declare",
    "set",
    "print",
    "grant",
    "revoke",
    "deny",
    "begin",
    "end",
    "commit",
    "rollback",
    "save",
    "if",
    "else",
    "while",
    "return",
    "raiserror",
    "throw",
    "shutdown",
    "kill",
    "dbcc",
    "backup",
    "restore",
    "waitfor",
    "checkpoint",
    "reconfigure",
    "bulk",
    "use",
    "go",
    "add",
    "open",
    "close",
    "fetch",
    "deallocate",
    "move",
    "send",
    "receive",
    "get",
    "enable",
    "disable",
    "goto",
    "break",
    "continue",
    "revert",
    "setuser",
    "readtext",
    "writetext",
    "updatetext",
    "with",
];

/// The length of the quiet statement `stmt` starts with, in its own
/// complete form, when the form changes no data or structure: a variable or
/// cursor declaration, a session option (an allow-list of SET forms, see
/// [`Toks::set_form`]), control flow (`IF cond`, `WHILE cond`, `ELSE`,
/// `BEGIN TRY`…, `GOTO`, `BREAK`, `RETURN`), `PRINT expr`, and T-SQL cursor
/// steps (`OPEN c`, `FETCH … FROM c INTO @v`, `CLOSE c`, `DEALLOCATE c`).
/// `None` when the form hides a write ([`read_only::hidden_write_in`]).
fn quiet_prefix(stmt: &str, dialect: &ScriptDialect) -> Option<usize> {
    let mut t = Toks::new(stmt, dialect);
    let first = t.word()?;
    let first_end = t.t[0].end;
    t.bump();
    let tsql = dialect.tsql_blocks;
    let ok = match first.as_str() {
        "declare" if !dialect.plsql_blocks => t.declare(),
        "set" => t.set_form(dialect),
        "print" | "if" | "while" => t.expr(),
        "else" | "break" | "continue" => true,
        "return" => {
            if t.at_operand() {
                t.expr()
            } else {
                true
            }
        }
        "goto" => t.name(),
        "begin" | "end" => {
            let ok = matches!(t.word().as_deref(), Some("try" | "catch"));
            t.bump();
            ok
        }
        "open" | "close" if tsql => {
            !matches!(t.word().as_deref(), Some("master" | "symmetric" | "all")) && t.cursor_name()
        }
        "deallocate" if tsql => t.cursor_name(),
        "fetch" if tsql => t.fetch(),
        _ => false,
    };
    if !ok {
        return None;
    }
    let len = t.end().max(first_end);
    let form = &stmt[first_end..len];
    if read_only::hidden_write_in(form, dialect).is_some() {
        return None;
    }
    Some(len)
}

/// T-SQL's `SET` options that take `ON` / `OFF`.
const ON_OFF_OPTIONS: &[&str] = &[
    "nocount",
    "xact_abort",
    "ansi_nulls",
    "ansi_padding",
    "ansi_warnings",
    "arithabort",
    "arithignore",
    "concat_null_yields_null",
    "quoted_identifier",
    "numeric_roundabort",
    "implicit_transactions",
    "cursor_close_on_commit",
    "ansi_null_dflt_on",
    "ansi_null_dflt_off",
    "ansi_defaults",
    "fmtonly",
    "noexec",
    "parseonly",
    "forceplan",
    "showplan_xml",
    "showplan_text",
    "showplan_all",
    "nocount",
    "remote_proc_transactions",
];

/// T-SQL's `SET` options that take one value.
const VALUE_OPTIONS: &[&str] = &[
    "rowcount",
    "textsize",
    "lock_timeout",
    "deadlock_priority",
    "datefirst",
    "dateformat",
    "language",
    "context_info",
    "query_governor_cost_limit",
];

/// SQL*Plus settings (`SET SERVEROUTPUT ON`): the client's, never the data.
const SQLPLUS_SETTINGS: &[&str] = &[
    "serveroutput",
    "serverout",
    "echo",
    "linesize",
    "lines",
    "pagesize",
    "pages",
    "feedback",
    "feed",
    "timing",
    "define",
    "verify",
    "ver",
    "heading",
    "head",
    "termout",
    "term",
    "trimspool",
    "trims",
    "trimout",
    "trim",
    "long",
    "longchunksize",
    "sqlblanklines",
    "autocommit",
    "numwidth",
    "colsep",
    "wrap",
    "arraysize",
    "newpage",
    "null",
    "sqlprompt",
    "time",
    "markup",
    "tab",
    "underline",
    "escape",
    "concat",
    "autotrace",
    "autot",
    "describe",
    "flush",
    "recsep",
    "embedded",
    "numformat",
    "pause",
    "scan",
    "showmode",
    "space",
    "sqlterminator",
    "appinfo",
    "autoprint",
    "blockterminator",
    "cmdsep",
    "exitcommit",
    "sqlcase",
    "sqlcontinue",
    "sqlnumber",
    "sqlprefix",
    "suffix",
    "errorlogging",
];

/// Names a `SET name = value` never takes as a session option: what it
/// sets outlives the session or changes data or structure (MySQL's `SET
/// PASSWORD`, `SET GLOBAL`, `SET PERSIST`, `SET DEFAULT ROLE`, MariaDB's
/// `SET STATEMENT … FOR`, Firebird's `SET GENERATOR` and `SET STATISTICS`,
/// DB2's `SET INTEGRITY`).
const NOT_SESSION_OPTIONS: &[&str] = &[
    "password",
    "global",
    "persist",
    "persist_only",
    "default",
    "statement",
    "generator",
    "statistics",
    "integrity",
    "encryption",
];

/// Word operators of an expression.
const OP_WORDS: &[&str] = &[
    "and", "or", "is", "not", "like", "in", "between", "collate", "escape", "rlike", "regexp",
    "div", "mod", "xor", "ilike", "similar", "to", "distinct", "from", "at", "time", "zone",
];

/// Cursor options between `DECLARE c` and `FOR`.
const CURSOR_OPTIONS: &[&str] = &[
    "cursor",
    "insensitive",
    "asensitive",
    "binary",
    "scroll",
    "no",
    "local",
    "global",
    "forward_only",
    "static",
    "keyset",
    "dynamic",
    "fast_forward",
    "read_only",
    "scroll_locks",
    "optimistic",
    "type_warning",
    "with",
    "without",
    "hold",
];

/// A cursor over a statement's tokens, for the quiet statements' forms.
struct Toks<'a> {
    text: &'a str,
    t: Vec<crate::sql::NameToken<'a>>,
    i: usize,
}

impl<'a> Toks<'a> {
    fn new(text: &'a str, dialect: &ScriptDialect) -> Self {
        Toks {
            text,
            t: name_tokens(text, dialect),
            i: 0,
        }
    }
    /// The current token as a lowercase word, if it's a bare name.
    fn word(&self) -> Option<String> {
        self.word_at(0)
    }
    fn word_at(&self, k: usize) -> Option<String> {
        self.t
            .get(self.i + k)
            .filter(|t| {
                t.kind == TokenKind::Name
                    && !matches!(self.text.as_bytes()[t.start], b'"' | b'`' | b'[')
            })
            .map(|t| t.text.to_lowercase())
    }
    fn is_word(&self, w: &str) -> bool {
        self.word().as_deref() == Some(w)
    }
    fn is_punct(&self, p: &str) -> bool {
        self.t
            .get(self.i)
            .is_some_and(|t| t.kind == TokenKind::Punct && t.text == p)
    }
    fn bump(&mut self) {
        self.i += 1;
    }
    fn bump_n(&mut self, n: usize) {
        self.i += n;
    }
    /// The last word taken, lowercase.
    fn last_word(&self) -> String {
        self.i
            .checked_sub(1)
            .and_then(|k| self.t.get(k))
            .map(|t| t.text.to_lowercase())
            .unwrap_or_default()
    }
    /// The current token opens a line.
    fn starts_line(&self) -> bool {
        let Some(t) = self.t.get(self.i) else {
            return false;
        };
        let prev_end = self.i.checked_sub(1).map_or(0, |k| self.t[k].end);
        self.text[prev_end..t.start].contains('\n')
    }
    /// Where what was taken ends (bytes).
    fn end(&self) -> usize {
        self.i
            .checked_sub(1)
            .and_then(|k| self.t.get(k))
            .map_or(0, |t| t.end)
    }
    /// A name (quoted or not, dotted), not a statement word.
    fn name(&mut self) -> bool {
        match self.t.get(self.i) {
            Some(t) if t.kind == TokenKind::Name => {
                if self
                    .word()
                    .is_some_and(|w| STATEMENT_WORDS.contains(&w.as_str()))
                {
                    return false;
                }
                self.bump();
                while self.is_punct(".")
                    && self
                        .t
                        .get(self.i + 1)
                        .is_some_and(|t| t.kind == TokenKind::Name)
                {
                    self.bump_n(2);
                }
                true
            }
            _ => false,
        }
    }
    /// A balanced `( … )` at the current token.
    fn parens(&mut self) -> bool {
        if !self.is_punct("(") {
            return false;
        }
        let mut depth = 0i32;
        while let Some(t) = self.t.get(self.i) {
            if t.kind == TokenKind::Punct && t.text == "(" {
                depth += 1;
            } else if t.kind == TokenKind::Punct && t.text == ")" {
                depth -= 1;
            }
            self.bump();
            if depth == 0 {
                return true;
            }
        }
        false
    }
    /// A variable: `@v`, `@@v`, `@@session.v` (never `@@global.v`).
    fn variable(&mut self) -> bool {
        if !self.is_punct("@") {
            return false;
        }
        self.bump();
        if self.is_punct("@") {
            self.bump();
        }
        let from = self.i;
        if !matches!(self.t.get(self.i), Some(t) if t.kind == TokenKind::Name) {
            return false;
        }
        self.bump();
        while self.is_punct(".")
            && self
                .t
                .get(self.i + 1)
                .is_some_and(|t| t.kind == TokenKind::Name)
        {
            self.bump_n(2);
        }
        !self.t[from..self.i].iter().any(|t| {
            matches!(
                t.text.to_lowercase().as_str(),
                "global" | "persist" | "persist_only"
            )
        })
    }
    /// Whether an operand could start here.
    fn at_operand(&self) -> bool {
        match self.t.get(self.i) {
            Some(t) if t.kind == TokenKind::String => true,
            Some(t) if t.kind == TokenKind::Punct => {
                matches!(t.text, "(" | "@" | "-" | "+" | "~")
            }
            Some(_) => !self
                .word()
                .is_some_and(|w| STATEMENT_WORDS.contains(&w.as_str())),
            None => false,
        }
    }
    /// One operand: a literal, a variable, a name or a call, `( … )`, `CASE
    /// … END`, with unary operators before it.
    fn operand(&mut self) -> bool {
        loop {
            if self.is_punct("-") || self.is_punct("+") || self.is_punct("~") || self.is_punct("!")
            {
                self.bump();
            } else if self.is_word("not") || self.is_word("exists") && !self.next_is("(") {
                self.bump();
            } else {
                break;
            }
        }
        match self.t.get(self.i) {
            Some(t) if t.kind == TokenKind::String => {
                self.bump();
                true
            }
            Some(t) if t.kind == TokenKind::Punct && t.text == "(" => self.parens(),
            Some(t) if t.kind == TokenKind::Punct && t.text == "@" => self.variable(),
            Some(t) if t.kind == TokenKind::Name => {
                if self.is_word("case") {
                    let mut depth = 0;
                    while let Some(w) = self.t.get(self.i) {
                        let w = w.text.to_lowercase();
                        self.bump();
                        if w == "case" {
                            depth += 1;
                        } else if w == "end" {
                            depth -= 1;
                            if depth == 0 {
                                return true;
                            }
                        }
                    }
                    return false;
                }
                // `N'x'` (a T-SQL Unicode string): the prefix and the string.
                if self.is_word("n")
                    && self
                        .t
                        .get(self.i + 1)
                        .is_some_and(|s| s.kind == TokenKind::String && s.start == t.end)
                {
                    self.bump_n(2);
                    return true;
                }
                if !self.name() {
                    return false;
                }
                if self.is_punct("(") {
                    return self.parens();
                }
                true
            }
            _ => false,
        }
    }
    fn next_is(&self, p: &str) -> bool {
        self.t
            .get(self.i + 1)
            .is_some_and(|t| t.kind == TokenKind::Punct && t.text == p)
    }
    /// An expression: operands joined by operators. It ends before a token
    /// that can't continue it.
    fn expr(&mut self) -> bool {
        if !self.operand() {
            return false;
        }
        loop {
            let op_punct = self.t.get(self.i).is_some_and(|t| {
                t.kind == TokenKind::Punct
                    && matches!(
                        t.text,
                        "=" | "<" | ">" | "!" | "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | ":"
                    )
            });
            if op_punct {
                while self.t.get(self.i).is_some_and(|t| {
                    t.kind == TokenKind::Punct
                        && matches!(
                            t.text,
                            "=" | "<"
                                | ">"
                                | "!"
                                | "+"
                                | "-"
                                | "*"
                                | "/"
                                | "%"
                                | "&"
                                | "|"
                                | "^"
                                | ":"
                        )
                }) {
                    self.bump();
                }
                if !self.operand() {
                    return false;
                }
            } else if self.word().is_some_and(|w| OP_WORDS.contains(&w.as_str())) {
                let w = self.word().unwrap_or_default();
                self.bump();
                if w == "is" {
                    if self.is_word("not") {
                        self.bump();
                    }
                    if self.is_word("distinct") {
                        self.bump();
                        if !self.is_word("from") {
                            return false;
                        }
                        self.bump();
                    }
                }
                if w == "not" && !self.at_operand() {
                    continue;
                }
                if !self.operand() {
                    return false;
                }
            } else {
                return true;
            }
        }
    }
    /// `DECLARE`'s declarations: `@v [AS] type [= expr]`, `@t [AS] TABLE
    /// ( … )`, `@c CURSOR`, `name … CURSOR … FOR` (the query after FOR is a
    /// statement of its own), separated by commas.
    fn declare(&mut self) -> bool {
        loop {
            if self.is_punct("@") {
                if !self.variable() {
                    return false;
                }
                if self.is_word("as") {
                    self.bump();
                }
                if self.is_word("table") {
                    self.bump();
                    if !self.parens() {
                        return false;
                    }
                } else if self.is_word("cursor") {
                    self.bump();
                } else {
                    if !self.name() {
                        return false;
                    }
                    if self.is_punct("(") && !self.parens() {
                        return false;
                    }
                    if self.is_punct("=") {
                        self.bump();
                        if !self.expr() {
                            return false;
                        }
                    }
                }
            } else {
                if !self.name() {
                    return false;
                }
                let mut cursor = false;
                while let Some(w) = self.word() {
                    if !CURSOR_OPTIONS.contains(&w.as_str()) {
                        break;
                    }
                    cursor |= w == "cursor";
                    self.bump();
                }
                if !cursor || !self.is_word("for") {
                    return false;
                }
                self.bump();
                return true;
            }
            if self.is_punct(",") {
                self.bump();
            } else {
                return true;
            }
        }
    }
    /// A cursor's name, `GLOBAL` before it allowed.
    fn cursor_name(&mut self) -> bool {
        if self.is_word("global") {
            self.bump();
        }
        if self.is_punct("@") {
            return self.variable();
        }
        self.name()
    }
    /// `FETCH [NEXT | PRIOR | FIRST | LAST | ABSOLUTE n | RELATIVE n] [FROM]
    /// cursor [INTO @v, …]`.
    fn fetch(&mut self) -> bool {
        match self.word().as_deref() {
            Some("next" | "prior" | "first" | "last") => self.bump(),
            Some("absolute" | "relative") => {
                self.bump();
                if !self.operand() {
                    return false;
                }
            }
            _ => {}
        }
        if self.is_word("from") {
            self.bump();
        }
        if !self.cursor_name() {
            return false;
        }
        if self.is_word("into") {
            self.bump();
            loop {
                if !self.variable() {
                    return false;
                }
                if self.is_punct(",") {
                    self.bump();
                } else {
                    break;
                }
            }
        }
        true
    }
    /// A session option's SET, after `SET`: an allow-list of forms.
    /// - T-SQL options: `NOCOUNT ON`, `ANSI_NULLS, QUOTED_IDENTIFIER ON`,
    ///   `STATISTICS IO ON`, `ROWCOUNT 10`, `IDENTITY_INSERT t ON`;
    /// - variables: `@v = expr`, `@v += expr`, `@a := 1, b = 2` (MySQL);
    /// - `TRANSACTION …`, `CONSTRAINTS … DEFERRED`, `ROLE r`, `NAMES x
    ///   [COLLATE y]`, `CHARACTER SET x`, `TIME ZONE x`, `SCHEMA x`, `SESSION
    ///   AUTHORIZATION x`, DB2's `CURRENT SCHEMA = x`;
    /// - SQL*Plus settings, on their own line;
    /// - a session variable, `[SESSION | LOCAL] name {= | TO} value[, …]`,
    ///   unless the name is one that outlives the session or changes data
    ///   ([`NOT_SESSION_OPTIONS`]).
    fn set_form(&mut self, dialect: &ScriptDialect) -> bool {
        let w = self.word().unwrap_or_default();
        if dialect.batch == crate::sql::BatchLine::Slash && SQLPLUS_SETTINGS.contains(&w.as_str()) {
            while self.t.get(self.i).is_some() && !self.starts_line() {
                self.bump();
            }
            return true;
        }
        if w == "session" && self.word_at(1).as_deref() == Some("authorization") {
            self.bump_n(2);
            return self.is_word("default") && {
                self.bump();
                true
            } || self.name()
                || self
                    .t
                    .get(self.i)
                    .is_some_and(|t| t.kind == TokenKind::String)
                    && {
                        self.bump();
                        true
                    };
        }
        if ON_OFF_OPTIONS.contains(&w.as_str()) {
            loop {
                if !self
                    .word()
                    .is_some_and(|w| ON_OFF_OPTIONS.contains(&w.as_str()))
                {
                    return false;
                }
                self.bump();
                if self.is_punct(",") {
                    self.bump();
                } else {
                    break;
                }
            }
            return self.on_off();
        }
        if w == "statistics"
            && matches!(
                self.word_at(1).as_deref(),
                Some("io" | "time" | "xml" | "profile")
            )
        {
            self.bump_n(2);
            return self.on_off();
        }
        if VALUE_OPTIONS.contains(&w.as_str()) {
            self.bump();
            return self.operand();
        }
        if w == "identity_insert" {
            self.bump();
            return self.name() && self.on_off();
        }
        match w.as_str() {
            "transaction" => {
                self.bump();
                while let Some(w) = self.word() {
                    if TX_WORDS.contains(&w.as_str()) || w == "level" {
                        self.bump();
                    } else if w == "name"
                        && self
                            .t
                            .get(self.i + 1)
                            .is_some_and(|t| t.kind == TokenKind::String)
                    {
                        self.bump_n(2);
                    } else {
                        break;
                    }
                }
                return true;
            }
            "constraints" => {
                self.bump();
                if self.is_word("all") {
                    self.bump();
                } else {
                    loop {
                        if !self.name() {
                            return false;
                        }
                        if self.is_punct(",") {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                }
                let ok = matches!(self.word().as_deref(), Some("deferred" | "immediate"));
                self.bump();
                return ok;
            }
            "role" => {
                self.bump();
                return self.names_or_keywords(&["none", "all", "default", "except"]);
            }
            "names" => {
                self.bump();
                if !self.value_word() {
                    return false;
                }
                if self.is_word("collate") {
                    self.bump();
                    return self.value_word();
                }
                return true;
            }
            "charset" => {
                self.bump();
                return self.value_word();
            }
            "character" if self.word_at(1).as_deref() == Some("set") => {
                self.bump_n(2);
                return self.value_word();
            }
            "time" if self.word_at(1).as_deref() == Some("zone") => {
                self.bump_n(2);
                return self.operand();
            }
            "schema" => {
                self.bump();
                if self.is_punct("=") {
                    self.bump();
                }
                return self.operand();
            }
            "current" => {
                self.bump();
                let mut n = 0;
                while n < 3 && self.word().is_some() && !self.is_punct("=") {
                    self.bump();
                    n += 1;
                }
                if self.is_punct("=") {
                    self.bump();
                }
                return n > 0 && self.operand();
            }
            _ => {}
        }
        // Variables and session variables, comma-separated.
        if matches!(w.as_str(), "session" | "local") {
            self.bump();
        }
        loop {
            if self.is_punct("@") {
                if !self.variable() {
                    return false;
                }
                // `=`, `:=` or a compound `+=` …
                let mut op = 0;
                while self.t.get(self.i).is_some_and(|t| {
                    t.kind == TokenKind::Punct
                        && matches!(
                            t.text,
                            "=" | ":" | "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^"
                        )
                }) {
                    self.bump();
                    op += 1;
                }
                if op == 0 || self.t[self.i - 1].text != "=" {
                    return false;
                }
            } else {
                let Some(name) = self.word() else {
                    return false;
                };
                if NOT_SESSION_OPTIONS.contains(&name.as_str()) || !self.name() {
                    return false;
                }
                if self.is_punct("=") || self.is_word("to") {
                    self.bump();
                } else if self.is_punct(":") && self.next_is("=") {
                    self.bump_n(2);
                } else {
                    return false;
                }
            }
            if !self.expr() {
                return false;
            }
            // More values (`search_path TO app, public`) or the next assignment.
            loop {
                if !self.is_punct(",") {
                    return true;
                }
                self.bump();
                let assigns = self.is_punct("@")
                    || self.word().is_some()
                        && self.t.get(self.i + 1).is_some_and(|t| {
                            t.kind == TokenKind::Punct && matches!(t.text, "=" | ":")
                                || t.text.eq_ignore_ascii_case("to")
                        });
                if assigns {
                    break;
                }
                if !self.expr() {
                    return false;
                }
            }
        }
    }
    fn on_off(&mut self) -> bool {
        let ok = matches!(self.word().as_deref(), Some("on" | "off"));
        self.bump();
        ok
    }
    /// A word or a string as a value (`utf8mb4`, `'UTC'`).
    fn value_word(&mut self) -> bool {
        match self.t.get(self.i) {
            Some(t) if t.kind == TokenKind::String => {
                self.bump();
                true
            }
            _ => self.name(),
        }
    }
    /// Names separated by commas, or one of `keywords`.
    fn names_or_keywords(&mut self, keywords: &[&str]) -> bool {
        let mut any = false;
        loop {
            if self.word().is_some_and(|w| keywords.contains(&w.as_str())) {
                self.bump();
            } else if !self.name() {
                return any;
            }
            any = true;
            if self.is_punct(",") {
                self.bump();
            } else if !self.word().is_some_and(|w| keywords.contains(&w.as_str())) {
                return true;
            }
        }
    }
}

/// A unit's first word in uppercase (letters, digits, `_`, `.`), or `…`.
fn first_word(text: &str) -> String {
    let t = text.trim_start();
    let end = t
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
        .unwrap_or(t.len());
    match &t[..end] {
        "" => "…".to_string(),
        w => w.to_uppercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::split_script;

    #[test]
    fn sql_changes_come_from_the_write_guard() {
        let d = ScriptDialect::postgres();
        let s = "select 1;\n-- delete from t\nselect 'drop table x';\ninsert into t values (1);\nwith d as (delete from t returning *) select * from d;\nselect nextval('s');\nselect my_func(1)";
        let c = default_changes(Language::Sql, &d, &split_script(s, &d));
        assert_eq!(
            c.iter()
                .map(|x| (x.keyword.as_str(), x.line))
                .collect::<Vec<_>>(),
            [("INSERT", 4), ("DELETE", 5), ("NEXTVAL", 6)]
        );
        assert_eq!(&s[c[0].start..c[0].end], "insert into t values (1)");
    }

    #[test]
    fn changes_nothing_is_only_transaction_control() {
        let g = ScriptDialect::generic();
        for s in [
            "COMMIT",
            "commit work",
            "COMMIT TRAN t1",
            "ROLLBACK",
            "rollback to savepoint a",
            "SAVEPOINT a",
            "RELEASE SAVEPOINT a",
            "BEGIN",
            "BEGIN TRAN",
            "begin transaction",
            "BEGIN IMMEDIATE",
            "START TRANSACTION",
            "start transaction read only",
            "END",
            "PROMPT Borrando",
            "REM nota",
        ] {
            assert!(changes_nothing(s, &g), "{s}");
        }
        for s in [
            "BEGIN BATCH INSERT INTO t (a) VALUES (1) APPLY BATCH",
            "BEGIN\n  DELETE FROM t;\nEND;",
            "BEGIN TRAN\nDELETE FROM t",
            "COMMIT; DROP TABLE t",
            "BEGIN TRY DELETE FROM t END TRY",
            "SET x = 1",
        ] {
            assert!(!changes_nothing(s, &g), "{s}");
        }
        let m = ScriptDialect::for_hint("mysql");
        let c = default_changes(
            Language::Sql,
            &m,
            &split_script(
                "START TRANSACTION;\nUPDATE t SET a = 1 WHERE id = 2;\nCOMMIT",
                &m,
            ),
        );
        assert_eq!(
            c.iter()
                .map(|x| (x.keyword.as_str(), x.line))
                .collect::<Vec<_>>(),
            [("UPDATE", 2)]
        );
    }

    fn kw(c: Vec<Change>) -> Vec<(String, u32)> {
        c.iter().map(|x| (x.keyword.clone(), x.line)).collect()
    }

    fn sql(d: &ScriptDialect, s: &str) -> Vec<(String, u32)> {
        kw(default_changes(Language::Sql, d, &split_script(s, d)))
    }

    /// A T-SQL batch is one unit: transaction control skips it only when
    /// it's alone, never a write next to it.
    #[test]
    fn transaction_control_next_to_a_write_still_asks() {
        let ms = ScriptDialect::for_hint("mssql");
        for (s, want) in [
            ("BEGIN TRAN\nEXEC('DELETE FROM dbo.Orders')", "EXEC"),
            ("COMMIT\nEXEC('DROP TABLE t')", "EXEC"),
            ("BEGIN TRANSACTION; EXECUTE('UPDATE t SET a=1')", "EXECUTE"),
            ("ROLLBACK\nSHUTDOWN", "SHUTDOWN"),
            ("COMMIT TRAN\nSHUTDOWN", "SHUTDOWN"),
        ] {
            assert!(!changes_nothing(s, &ms), "{s}");
            let c = sql(&ms, s);
            assert!(c.iter().any(|(k, _)| k == want), "{s}: {c:?}");
        }
    }

    /// Every statement of a batch that changes something is listed, not
    /// only the batch's first.
    #[test]
    fn every_change_of_a_batch_is_listed() {
        let ms = ScriptDialect::for_hint("mssql");
        let s = "UPDATE t SET a=1 WHERE id=1\nDROP TABLE u\nTRUNCATE TABLE v";
        let c = default_changes(Language::Sql, &ms, &split_script(s, &ms));
        assert_eq!(
            kw(c.clone()),
            [
                ("UPDATE".to_string(), 1),
                ("DROP".to_string(), 2),
                ("TRUNCATE".to_string(), 3)
            ]
        );
        assert_eq!(&s[c[1].start..c[1].end], "DROP TABLE u");
        assert_eq!(
            sql(&ms, "IF 1 = 1\nBEGIN\n  DROP TABLE t\nEND"),
            [("DROP".to_string(), 3)]
        );
        assert_eq!(
            sql(
                &ms,
                "BEGIN TRY\n  DELETE FROM t WHERE id = 1\nEND TRY\nBEGIN CATCH\nEND CATCH"
            ),
            [("DELETE".to_string(), 2)]
        );
    }

    /// Declaring a variable or setting a session option changes no data or
    /// structure; a setting that outlives the session, or a write hidden in
    /// one, does.
    #[test]
    fn declarations_and_session_options_are_not_changes() {
        let ms = ScriptDialect::for_hint("mssql");
        let my = ScriptDialect::for_hint("mysql");
        let ora = ScriptDialect::oracle();
        let none: Vec<(String, u32)> = Vec::new();
        assert_eq!(
            sql(
                &ms,
                "DECLARE @d date = GETDATE()\nSELECT * FROM t WHERE d > @d"
            ),
            none
        );
        assert_eq!(sql(&ms, "SET NOCOUNT ON\nSELECT * FROM t"), none);
        assert_eq!(sql(&my, "SELECT TRUNCATE(price, 2) FROM t"), none);
        assert_eq!(sql(&ora, "SET SERVEROUTPUT ON"), none);
        assert_eq!(sql(&ms, "SELECT * FROM t\nCOMMIT"), none);
        assert_eq!(
            sql(&ms, "SET NOCOUNT ON\nUPDATE t SET a = 1 WHERE id = 2"),
            [("UPDATE".to_string(), 2)]
        );
        assert_eq!(
            sql(&ms, "SET @n = NEXT VALUE FOR s"),
            [("SET".to_string(), 1)]
        );
        for s in [
            "SET GLOBAL read_only = 1",
            "SET PERSIST max_connections = 10",
            "SET PASSWORD FOR u = 'x'",
            "SET DEFAULT ROLE r TO u",
        ] {
            assert_eq!(sql(&my, s), [("SET".to_string(), 1)], "{s}");
        }
        // An Oracle block is code that runs, even when it starts with DECLARE.
        assert!(!sql(&ora, "DECLARE x NUMBER;\nBEGIN\n  DELETE FROM t;\nEND;\n/").is_empty());
    }

    /// A statement skipped as quiet (DECLARE, SET, PRINT, IF, WHILE,
    /// transaction control) is skipped only in its own complete form: what
    /// follows it in a T-SQL batch is a statement of its own, read the same
    /// way, and its row quotes that statement.
    #[test]
    fn a_quiet_statement_never_swallows_the_next_one() {
        let ms = ScriptDialect::for_hint("mssql");
        for (s, want, line) in [
            (
                "SET NOCOUNT ON\nADD SENSITIVITY CLASSIFICATION TO dbo.t.c WITH (LABEL='x')",
                "ADD",
                2,
            ),
            (
                "DECLARE @x int\nADD SIGNATURE TO dbo.p BY CERTIFICATE c",
                "ADD",
                2,
            ),
            (
                "IF 1=1 ADD SENSITIVITY CLASSIFICATION TO dbo.t.c WITH (LABEL='x')",
                "ADD",
                1,
            ),
            (
                "WHILE 1=0 ADD SIGNATURE TO dbo.p BY CERTIFICATE c",
                "ADD",
                1,
            ),
            ("PRINT 'x'\nMOVE CONVERSATION @h TO @g", "MOVE", 2),
            (
                "SET NOCOUNT ON ADD SENSITIVITY CLASSIFICATION TO dbo.t.c WITH (LABEL = 'x')",
                "ADD",
                1,
            ),
            (
                "SET NOCOUNT ON\nOPEN MASTER KEY DECRYPTION BY PASSWORD = 'x'",
                "OPEN",
                2,
            ),
            ("SET NOCOUNT ON ENABLE TRIGGER trg ON t", "ENABLE", 1),
            ("SET NOCOUNT ON\nDISABLE TRIGGER trg ON t", "DISABLE", 2),
            (
                "SELECT 1\nADD SIGNATURE TO dbo.p BY CERTIFICATE c",
                "ADD",
                2,
            ),
            ("BEGIN TRAN\nMOVE CONVERSATION @h TO @g", "MOVE", 2),
            ("SET @x = 1 GET CONVERSATION GROUP @g FROM q", "GET", 1),
        ] {
            assert_eq!(sql(&ms, s), [(want.to_string(), line)], "{s}");
        }
        let s = "PRINT 'x'\nSEND ON CONVERSATION @h MESSAGE TYPE m ('x')";
        let c = default_changes(Language::Sql, &ms, &split_script(s, &ms));
        assert_eq!(
            (c.len(), c[0].keyword.as_str(), &s[c[0].start..c[0].end]),
            (1, "SEND", "SEND ON CONVERSATION @h MESSAGE TYPE m ('x')")
        );
        // Their complete forms stay quiet, cursors and paging included.
        let none: Vec<(String, u32)> = Vec::new();
        for s in [
            "IF @a = 1 SET @b = 2",
            "IF NOT EXISTS (SELECT 1 FROM t WHERE a IS NOT NULL) PRINT 'none'",
            "DECLARE @t TABLE (id int)\nDECLARE @n nvarchar(max) = N'x', @d decimal(10, 2) = 1.5\nDECLARE c CURSOR FAST_FORWARD FOR SELECT a FROM t\nOPEN c\nFETCH NEXT FROM c INTO @a\nCLOSE c\nDEALLOCATE c",
            "SELECT * FROM t ORDER BY a OFFSET 0 ROWS FETCH NEXT 5 ROWS ONLY",
            "SET ANSI_NULLS, QUOTED_IDENTIFIER ON\nSET TRANSACTION ISOLATION LEVEL READ COMMITTED\nSET DEADLOCK_PRIORITY LOW\nSET STATISTICS IO ON\nSELECT 1",
            "DECLARE @x int SET @x = CASE WHEN 1 = 1 THEN 2 ELSE 3 END SELECT @x",
            "BEGIN TRY\n  SELECT 1\nEND TRY\nBEGIN CATCH\n  PRINT ERROR_MESSAGE()\nEND CATCH",
        ] {
            assert_eq!(sql(&ms, s), none, "{s}");
        }
    }

    /// SET skips a question only in a session option's own form (an
    /// allow-list), never a SET that changes data or structure.
    #[test]
    fn only_session_options_are_quiet_sets() {
        let my = ScriptDialect::for_hint("mysql");
        let pg = ScriptDialect::postgres();
        let ora = ScriptDialect::oracle();
        let db2 = ScriptDialect::for_hint("db2");
        let fb = ScriptDialect::firebird();
        let ms = ScriptDialect::for_hint("mssql");
        for (d, s) in [
            (&fb, "SET GENERATOR g TO 0"),
            (
                &db2,
                "SET INTEGRITY FOR t IMMEDIATE CHECKED FOR EXCEPTION IN t USE t_exc",
            ),
            (&db2, "SET INTEGRITY FOR t OFF"),
            (
                &my,
                "SET STATEMENT max_statement_time=60 FOR REPAIR TABLE t",
            ),
            (
                &my,
                "SET STATEMENT max_statement_time=60 FOR OPTIMIZE TABLE t",
            ),
            (&my, "SET PASSWORD = 'x'"),
            (&my, "SET @@GLOBAL.max_connections = 10"),
            (&fb, "SET STATISTICS INDEX idx_a"),
        ] {
            assert!(!sql(d, s).is_empty(), "{s}");
        }
        let none: Vec<(String, u32)> = Vec::new();
        for (d, s) in [
            (&my, "SET NAMES utf8mb4 COLLATE utf8mb4_bin"),
            (&my, "SET SESSION sql_mode = 'ANSI', @a := 1"),
            (&my, "SET autocommit = 0"),
            (&my, "SET @@SESSION.time_zone = '+00:00'"),
            (&pg, "SET search_path TO app, public"),
            (&pg, "SET LOCAL statement_timeout = '5s'"),
            (&pg, "SET TIME ZONE 'UTC'"),
            (&pg, "SET ROLE reader"),
            (&ora, "SET SERVEROUTPUT ON SIZE UNLIMITED"),
            (&db2, "SET CURRENT SCHEMA = app"),
            (&ms, "SET IDENTITY_INSERT dbo.t ON"),
        ] {
            assert_eq!(sql(d, s), none, "{s}");
        }
    }

    /// An Oracle block is code: a call named like a transaction word
    /// (`snapshot`) asks with the block.
    #[test]
    fn an_oracle_block_asks_as_a_whole() {
        let ora = ScriptDialect::oracle();
        assert_eq!(
            sql(&ora, "BEGIN snapshot; END;\n/"),
            [("BEGIN".to_string(), 1)]
        );
        // SQL*Plus commands are the driver's blocks too: a remark line and a
        // setting still change nothing.
        let units = |s: &str| {
            vec![ScriptStatement {
                text: s.to_string(),
                start: 0,
                end: s.len(),
                line: 1,
                kind: StatementKind::Block,
                repeat: 1,
                error: None,
            }]
        };
        for s in ["PROMPT Borrando filas viejas;", "SET SERVEROUTPUT ON"] {
            assert!(
                default_changes(Language::Sql, &ora, &units(s)).is_empty(),
                "{s}"
            );
        }
    }

    #[test]
    fn other_languages_ask_unless_known_reads() {
        let g = ScriptDialect::generic();
        let kw = |c: Vec<Change>| {
            c.iter()
                .map(|x| (x.keyword.clone(), x.line))
                .collect::<Vec<_>>()
        };
        let dax = split_script("EVALUATE t\n;\nGRANT x", &g);
        assert_eq!(
            kw(default_changes(Language::Dax, &g, &dax)),
            [("GRANT".to_string(), 3)]
        );
        let redis = split_script("GET k;\nSET k v", &g);
        assert_eq!(
            kw(default_changes(Language::Redis, &g, &redis)),
            [("GET".to_string(), 1), ("SET".to_string(), 2)]
        ); // every unit asks
        assert_eq!(Change::at("a\nb\nc", "X", 4, 5).line, 3);
    }
}
