//! The `syntax` rule: each engine's own grammar (sqlparser) reads the
//! statements DBine is sure it can trust it with, and what it can't read is
//! underlined. Engines whose SQL the parser doesn't follow get no check
//! (docs/engine-support.md, "Syntax check").

use super::sql::{tokens, Tok};
use super::Finding;
use dbine_driver::sql::{split_script, ScriptDialect, ScriptStatement, StatementKind};
use sqlparser::dialect::{
    BigQueryDialect, ClickHouseDialect, DatabricksDialect, Dialect, DuckDbDialect, HiveDialect,
    MsSqlDialect, MySqlDialect, OracleDialect, PostgreSqlDialect, RedshiftSqlDialect,
    SQLiteDialect, SnowflakeDialect, SparkSqlDialect, TeradataDialect,
};
use sqlparser::parser::{Parser, ParserError, ParserOptions};
use std::ops::Range;

/// The sqlparser grammar an engine's SQL is read with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Grammar {
    Postgres,
    Redshift,
    MySql,
    MsSql,
    Sqlite,
    Snowflake,
    BigQuery,
    ClickHouse,
    DuckDb,
    Hive,
    Databricks,
    Spark,
    Oracle,
    Teradata,
}

/// The engines (`DriverInfo::id`) checked while typing, with their grammar.
/// Any other engine gets no local check: Denodo, CrateDB and H2 speak
/// PostgreSQL's protocol with their own SQL; Databend, GreptimeDB and
/// Manticore MySQL's; Sybase ASE and SQL Anywhere are T-SQL variants the
/// parser doesn't follow; Timeplus is streaming SQL; the rest have no
/// grammar in the parser.
pub const ENGINES: &[(&str, Grammar)] = &[
    ("postgres", Grammar::Postgres),
    ("cockroachdb", Grammar::Postgres),
    ("greenplum", Grammar::Postgres),
    ("yugabytedb", Grammar::Postgres),
    ("timescaledb", Grammar::Postgres),
    ("kingbase", Grammar::Postgres),
    ("alloydb", Grammar::Postgres),
    ("cloudsql_postgres", Grammar::Postgres),
    ("aurora_postgres", Grammar::Postgres),
    ("edb", Grammar::Postgres),
    ("fujitsu", Grammar::Postgres),
    ("opengauss", Grammar::Postgres),
    ("cloudberry", Grammar::Postgres),
    ("greengage", Grammar::Postgres),
    ("yellowbrick", Grammar::Postgres),
    ("risingwave", Grammar::Postgres),
    ("materialize", Grammar::Postgres),
    ("dsql", Grammar::Postgres),
    ("redshift", Grammar::Redshift),
    ("mysql", Grammar::MySql),
    ("mariadb", Grammar::MySql),
    ("aurora-mysql", Grammar::MySql),
    ("cloudsql-mysql", Grammar::MySql),
    ("tidb", Grammar::MySql),
    ("oceanbase", Grammar::MySql),
    ("singlestore", Grammar::MySql),
    ("starrocks", Grammar::MySql),
    ("doris", Grammar::MySql),
    ("velodb", Grammar::MySql),
    ("sqlserver", Grammar::MsSql),
    ("azuresql", Grammar::MsSql),
    ("fabric", Grammar::MsSql),
    ("babelfish", Grammar::MsSql),
    ("sqlite", Grammar::Sqlite),
    ("libsql", Grammar::Sqlite),
    ("snowflake", Grammar::Snowflake),
    ("bigquery", Grammar::BigQuery),
    ("clickhouse", Grammar::ClickHouse),
    ("duckdb", Grammar::DuckDb),
    ("duckdb_files", Grammar::DuckDb),
    ("hive", Grammar::Hive),
    ("impala", Grammar::Hive),
    ("cloudera", Grammar::Hive),
    ("databricks", Grammar::Databricks),
    ("azure_databricks", Grammar::Databricks),
    ("spark", Grammar::Spark),
    ("kyuubi", Grammar::Spark),
    ("oracle", Grammar::Oracle),
    ("teradata", Grammar::Teradata),
];

impl Grammar {
    pub const ALL: [Grammar; 14] = [
        Grammar::Postgres,
        Grammar::Redshift,
        Grammar::MySql,
        Grammar::MsSql,
        Grammar::Sqlite,
        Grammar::Snowflake,
        Grammar::BigQuery,
        Grammar::ClickHouse,
        Grammar::DuckDb,
        Grammar::Hive,
        Grammar::Databricks,
        Grammar::Spark,
        Grammar::Oracle,
        Grammar::Teradata,
    ];

    /// The grammar of an engine (`DriverInfo::id`); `None`: no local syntax
    /// check.
    pub fn for_engine(id: &str) -> Option<Grammar> {
        ENGINES.iter().find(|(e, _)| *e == id).map(|(_, g)| *g)
    }

    pub fn slug(self) -> &'static str {
        match self {
            Grammar::Postgres => "postgres",
            Grammar::Redshift => "redshift",
            Grammar::MySql => "mysql",
            Grammar::MsSql => "mssql",
            Grammar::Sqlite => "sqlite",
            Grammar::Snowflake => "snowflake",
            Grammar::BigQuery => "bigquery",
            Grammar::ClickHouse => "clickhouse",
            Grammar::DuckDb => "duckdb",
            Grammar::Hive => "hive",
            Grammar::Databricks => "databricks",
            Grammar::Spark => "spark",
            Grammar::Oracle => "oracle",
            Grammar::Teradata => "teradata",
        }
    }

    pub(super) fn dialect(self) -> &'static dyn Dialect {
        match self {
            Grammar::Postgres => &PostgreSqlDialect {},
            Grammar::Redshift => &RedshiftSqlDialect {},
            Grammar::MySql => &MySqlDialect {},
            Grammar::MsSql => &MsSqlDialect {},
            Grammar::Sqlite => &SQLiteDialect {},
            Grammar::Snowflake => &SnowflakeDialect,
            Grammar::BigQuery => &BigQueryDialect,
            Grammar::ClickHouse => &ClickHouseDialect {},
            Grammar::DuckDb => &DuckDbDialect,
            Grammar::Hive => &HiveDialect {},
            Grammar::Databricks => &DatabricksDialect,
            Grammar::Spark => &SparkSqlDialect,
            Grammar::Oracle => &OracleDialect,
            Grammar::Teradata => &TeradataDialect,
        }
    }

    /// The parser's defaults; T-SQL runs statements one after the other
    /// without `;`.
    pub(super) fn options(self) -> ParserOptions {
        let o = ParserOptions::default();
        match self {
            Grammar::MsSql => ParserOptions {
                require_semicolon_stmt_delimiter: false,
                ..o
            },
            _ => o,
        }
    }
}

/// A statement longer than this isn't parsed.
pub(super) const MAX_STATEMENT: usize = 256 * 1024;
/// The statements the parser reads in full on every grammar…
pub(super) const FIRST_WORDS: &[&str] = &["select", "insert", "update", "delete", "with"];
/// …and the DDL it reads: CREATE, ALTER or DROP of a table, view or index.
pub(super) const DDL_VERBS: &[&str] = &["create", "alter", "drop"];
pub(super) const DDL_OBJECTS: &[&str] = &["table", "view", "index"];
/// Words between CREATE and the object (`CREATE OR REPLACE VIEW`,
/// `CREATE UNIQUE INDEX`, `CREATE TEMP TABLE`).
pub(super) const CREATE_MODIFIERS: &[&str] =
    &["or", "replace", "alter", "temp", "temporary", "unique"];
/// T-SQL control flow and procedural statements: a batch holding one is
/// left alone (T-SQL needs no `;`, so they glue to the statement before).
pub(super) const TSQL_PROCEDURAL: &[&str] = &[
    "if",
    "while",
    "declare",
    "exec",
    "execute",
    "print",
    "raiserror",
    "throw",
    "goto",
    "return",
    "waitfor",
    "try",
    "catch",
    "cursor",
    "open",
    "close",
    "deallocate",
    "use",
    "break",
    "continue",
];
/// T-SQL `SET` options (`SET NOCOUNT ON`), which the parser doesn't read.
pub(super) const TSQL_SET_OPTIONS: &[&str] = &[
    "nocount",
    "xact_abort",
    "ansi_nulls",
    "ansi_padding",
    "ansi_warnings",
    "quoted_identifier",
    "transaction",
    "identity_insert",
    "rowcount",
    "lock_timeout",
    "deadlock_priority",
    "dateformat",
    "datefirst",
    "language",
    "statistics",
    "showplan_xml",
    "showplan_all",
    "showplan_text",
    "noexec",
    "parseonly",
    "fmtonly",
    "arithabort",
    "concat_null_yields_null",
    "numeric_roundabort",
    "textsize",
    "implicit_transactions",
    "context_info",
    "forceplan",
];

/// Rule 2 ("only when sure"): whether the parser is trusted with this unit.
/// A plain statement the dialect's splitter cut: a query or DML, or CREATE,
/// ALTER or DROP of a table, view or index; never a block (BEGIN), T-SQL
/// control flow or `SET` option, or a MySQL versioned comment (the server
/// runs its content, the parser reads it as a comment).
pub(super) fn sure(unit: &ScriptStatement, d: &ScriptDialect, g: Grammar) -> bool {
    if unit.kind != StatementKind::Sql || unit.text.len() > MAX_STATEMENT {
        return false;
    }
    if g == Grammar::MySql && (unit.text.contains("/*!") || unit.text.contains("/*M!")) {
        return false;
    }
    let t = tokens(&unit.text, 0, d);
    let Some(first) = t.first() else {
        return false;
    };
    let plain = if first.is_any(FIRST_WORDS) {
        true
    } else if first.is_any(DDL_VERBS) {
        let mut i = 1;
        if first.is("create") {
            while t.get(i).is_some_and(|w| w.is_any(CREATE_MODIFIERS)) {
                i += 1;
            }
        }
        t.get(i).is_some_and(|w| w.is_any(DDL_OBJECTS))
    } else {
        false
    };
    if !plain || t.iter().any(|w| w.is("begin")) {
        return false;
    }
    if g == Grammar::MsSql {
        let set_option = |w: &[Tok]| {
            w[0].is("set") && (w[1].text.starts_with('@') || w[1].is_any(TSQL_SET_OPTIONS))
        };
        if t.iter().any(|w| w.is_any(TSQL_PROCEDURAL)) || t.windows(2).any(set_option) {
            return false;
        }
    }
    true
}

/// `{{name}}` placeholders (1–64 characters, no braces or line breaks)
/// masked with an identifier of the same byte length (`p___…`), so offsets
/// don't move; and the masked ranges.
pub(super) fn mask_placeholders(text: &str) -> (String, Vec<Range<usize>>) {
    let mut out = String::with_capacity(text.len());
    let mut masks = Vec::new();
    let mut i = 0;
    while let Some(open) = text[i..].find("{{").map(|p| i + p) {
        let name = &text[open + 2..];
        let len = name
            .char_indices()
            .take_while(|(_, c)| !matches!(c, '{' | '}' | '\n' | '\r'))
            .take(65)
            .count();
        let bytes: usize = name.chars().take(len).map(char::len_utf8).sum();
        if (1..=64).contains(&len) && name[bytes..].starts_with("}}") {
            let end = open + 2 + bytes + 2;
            out.push_str(&text[i..open]);
            out.push('p');
            out.extend(std::iter::repeat_n('_', end - open - 1));
            masks.push(open..end);
            i = end;
        } else {
            out.push_str(&text[i..open + 1]);
            i = open + 1;
        }
    }
    out.push_str(&text[i..]);
    (out, masks)
}

/// A lint run parses at most this much text (the statements after it go
/// unchecked).
pub(super) const MAX_CHECKED: usize = 4 * 1024 * 1024;

/// Every `syntax` finding of `script` (units through [`sure`], until
/// `MAX_CHECKED` bytes were parsed).
pub(super) fn check(script: &str, d: &ScriptDialect, g: Grammar, out: &mut Vec<Finding>) {
    let mut budget = MAX_CHECKED;
    for unit in split_script(script, &d.statements()) {
        if !sure(&unit, d, g) {
            continue;
        }
        let Some(left) = budget.checked_sub(unit.text.len()) else {
            break;
        };
        budget = left;
        let (text, masks) = mask_placeholders(&unit.text);
        let parsed = Parser::new(g.dialect())
            .with_options(g.options())
            .try_with_sql(&text)
            .and_then(|mut p| p.parse_statements());
        let Err(e) = parsed else {
            continue;
        };
        let Some((at, detail)) = place(&text, &e) else {
            continue;
        };
        let r = token_at(&unit.text, at);
        // An error on a placeholder's mask or a parameter marker: the
        // parser doesn't know what the app puts there.
        if masks.iter().any(|m| m.start < r.end && r.start < m.end)
            || matches!(
                unit.text.as_bytes().get(r.start),
                Some(b'?' | b':' | b'@' | b'$')
            )
        {
            continue;
        }
        let near = &unit.text[r.clone()];
        let near = match near.char_indices().nth(40) {
            Some((cut, _)) => format!("{}…", &near[..cut]),
            None => near.to_string(),
        };
        out.push(
            Finding::new("syntax", unit.start + r.start, unit.start + r.end)
                .param("near", near)
                .param("detail", detail),
        );
    }
}

/// Where the parser stopped (`None`: the end) and its message without the
/// location; `None` when the error says nothing sure (a recursion limit, a
/// construct the parser says it doesn't support).
pub(super) fn place(text: &str, e: &ParserError) -> Option<(Option<usize>, String)> {
    let msg = match e {
        ParserError::RecursionLimitExceeded => return None,
        ParserError::TokenizerError(m) | ParserError::ParserError(m) => m,
    };
    if msg.to_ascii_lowercase().contains("not supported") {
        return None;
    }
    // "… at Line: L, Column: C" (1-based; C counts characters).
    let located = msg.rfind(" at Line: ").and_then(|p| {
        let (l, c) = msg[p + " at Line: ".len()..].split_once(", Column: ")?;
        Some((p, l.parse::<usize>().ok()?, c.parse::<usize>().ok()?))
    });
    let Some((suffix, line, column)) = located else {
        return Some((None, msg.clone()));
    };
    let detail = msg[..suffix].to_string();
    let found = detail
        .rfind("found: ")
        .map(|p| &detail[p + "found: ".len()..]);
    if found == Some("EOF") {
        return Some((None, detail));
    }
    let Some(loc) = byte_at(text, line, column) else {
        return Some((None, detail));
    };
    // The token it names, at or before where it points (it may point at the
    // next one: `select a, from t` names `from` at `t`).
    let named = found
        .filter(|f| !f.is_empty())
        .and_then(|f| last_word_at_or_before(text, f, loc));
    Some((Some(named.unwrap_or(loc)), detail))
}

/// The byte offset of 1-based `line` and character `column` (`None` past
/// the end).
fn byte_at(text: &str, line: usize, column: usize) -> Option<usize> {
    let start = if line <= 1 {
        0
    } else {
        text.match_indices('\n').nth(line - 2)?.0 + 1
    };
    text[start..]
        .char_indices()
        .nth(column.saturating_sub(1))
        .map(|(at, _)| start + at)
}

/// The last occurrence of `word` in `text` starting at or before `at`, as a
/// whole token (not inside a longer name).
fn last_word_at_or_before(text: &str, word: &str, at: usize) -> Option<usize> {
    let mut end = (at + word.len()).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let wordy = word.chars().all(is_word);
    while let Some(p) = text[..end].rfind(word) {
        let before = text[..p].chars().next_back();
        let after = text[p + word.len()..].chars().next();
        if !wordy || (!before.is_some_and(is_word) && !after.is_some_and(is_word)) {
            return Some(p);
        }
        end = p + word.len() - 1;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    None
}

/// The token at byte `at` of `text` (`None` or the end: the last token): a
/// run of letters, digits, `_`, `$`, `#`; a quoted string or name up to its
/// closing quote (or the end); else one character.
pub(crate) fn token_at(text: &str, at: Option<usize>) -> Range<usize> {
    let last = || scan_tokens(text).pop().unwrap_or(text.len()..text.len());
    match at.filter(|&a| a < text.len()) {
        None => last(),
        Some(mut a) => {
            while !text.is_char_boundary(a) {
                a -= 1;
            }
            let b = text.as_bytes();
            // Blank: the token after it.
            while a < text.len() && b[a].is_ascii_whitespace() {
                a += 1;
            }
            if a == text.len() {
                return last();
            }
            one_token(text, a)
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#')
}

/// The token that starts at `a` (a word is taken whole, from its start).
fn one_token(text: &str, mut a: usize) -> Range<usize> {
    let c = text[a..].chars().next().unwrap_or(' ');
    if is_word(c) {
        while let Some(p) = text[..a].chars().next_back().filter(|&p| is_word(p)) {
            a -= p.len_utf8();
        }
        let len: usize = text[a..]
            .chars()
            .take_while(|&c| is_word(c))
            .map(char::len_utf8)
            .sum();
        return a..a + len;
    }
    let close = match c {
        '\'' => '\'',
        '"' => '"',
        '`' => '`',
        '[' => ']',
        _ => return a..a + c.len_utf8(),
    };
    // Up to the closing quote; a doubled one is part of the text.
    let mut at = a + c.len_utf8();
    while let Some(p) = text[at..].find(close) {
        let end = at + p + close.len_utf8();
        if close != ']' && text[end..].starts_with(close) {
            at = end + close.len_utf8();
            continue;
        }
        return a..end;
    }
    a..text.len()
}

/// The tokens of `text`, comments and blanks left out.
fn scan_tokens(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut a = 0;
    while a < text.len() {
        let rest = &text[a..];
        let c = rest.chars().next().unwrap_or(' ');
        if c.is_whitespace() {
            a += c.len_utf8();
        } else if rest.starts_with("--") {
            a += rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            a += rest[2..].find("*/").map_or(rest.len(), |p| p + 4);
        } else {
            let r = one_token(text, a);
            a = r.end.max(a + 1);
            out.push(r);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_map_to_their_grammar() {
        use Grammar::*;
        for (id, g) in [
            ("postgres", Postgres),
            ("dsql", Postgres),
            ("materialize", Postgres),
            ("redshift", Redshift),
            ("mysql", MySql),
            ("velodb", MySql),
            ("sqlserver", MsSql),
            ("babelfish", MsSql),
            ("sqlite", Sqlite),
            ("libsql", Sqlite),
            ("snowflake", Snowflake),
            ("bigquery", BigQuery),
            ("clickhouse", ClickHouse),
            ("duckdb", DuckDb),
            ("duckdb_files", DuckDb),
            ("hive", Hive),
            ("impala", Hive),
            ("databricks", Databricks),
            ("spark", Spark),
            ("kyuubi", Spark),
            ("oracle", Oracle),
            ("teradata", Teradata),
        ] {
            assert_eq!(Grammar::for_engine(id), Some(g), "{id}");
        }
        for id in [
            "denodo",
            "cratedb",
            "h2",
            "databend",
            "greptimedb",
            "manticore",
            "sybase",
            "sqlanywhere",
            "timeplus",
            "trino",
            "athena",
            "db2",
            "spanner",
            "hana",
            "firebird",
            "mongodb",
        ] {
            assert_eq!(Grammar::for_engine(id), None, "{id}");
        }
    }

    #[test]
    fn every_mapped_engine_is_a_sql_engine() {
        for (id, _) in ENGINES {
            let d = dbine_drivers::find(id).unwrap_or_else(|| panic!("{id}"));
            assert_eq!(d.info().language, dbine_driver::Language::Sql, "{id}");
        }
        for g in Grammar::ALL {
            assert!(ENGINES.iter().any(|(_, x)| *x == g), "{g:?} has no engine");
        }
    }

    #[test]
    fn tsql_reads_statements_without_semicolons() {
        let g = Grammar::MsSql;
        let n = Parser::new(g.dialect())
            .with_options(g.options())
            .try_with_sql("SELECT 1\nSELECT 2")
            .and_then(|mut p| p.parse_statements())
            .unwrap()
            .len();
        assert_eq!(n, 2);
    }

    fn first(s: &str, d: &ScriptDialect) -> ScriptStatement {
        split_script(s, &d.statements()).remove(0)
    }

    #[test]
    fn only_plain_statements_are_checked() {
        let pg = ScriptDialect::postgres();
        for s in [
            "select 1",
            "WITH a AS (select 1) select * from a",
            "insert into t values (1)",
            "update t set a = 1",
            "delete from t",
            "create table t (a int)",
            "CREATE OR REPLACE VIEW v AS select 1",
            "create unique index i on t (a)",
            "create temp table t (a int)",
            "alter table t add b int",
            "drop view v",
            "drop index i",
        ] {
            assert!(sure(&first(s, &pg), &pg, Grammar::Postgres), "{s}");
        }
        for s in [
            "create function f() returns int as $$ select 1 $$ language sql",
            "create materialized view m as select 1",
            "do $$ begin end $$",
            "begin",
            "merge into t using u on true when matched then delete",
            "explain select 1",
            "set search_path = x",
            "(select 1)",
            "create global temporary table t (a int)",
            "values (1)",
        ] {
            assert!(!sure(&first(s, &pg), &pg, Grammar::Postgres), "{s}");
        }
    }

    #[test]
    fn tsql_control_flow_is_left_alone() {
        let ms = ScriptDialect::tsql();
        for s in [
            "select 1\nif @x = 1 print 'a'",
            "select 1\nset nocount on",
            "select 1\nset @x = 2",
            "select 1\nexec p",
            "SELECT * FROM t WITH (NOLOCK)\nWHILE 1 = 0 BREAK",
            "select 1\nbegin tran",
        ] {
            assert!(!sure(&first(s, &ms), &ms, Grammar::MsSql), "{s}");
        }
        for s in [
            "select 1\nselect 2",
            "update t set nombre = 'x'",
            "SELECT a FROM t ORDER BY a OFFSET 10 ROWS FETCH NEXT 5 ROWS ONLY",
        ] {
            assert!(sure(&first(s, &ms), &ms, Grammar::MsSql), "{s}");
        }
    }

    #[test]
    fn versioned_comments_are_left_alone_on_mysql() {
        let my = ScriptDialect::mysql();
        assert!(!sure(
            &first(
                "CREATE TABLE t (id INT) /*!50100 PARTITION BY HASH(id) */ ENGINE=InnoDB",
                &my
            ),
            &my,
            Grammar::MySql
        ));
        assert!(sure(
            &first("CREATE TABLE t (id INT) /* nota */ ENGINE=InnoDB", &my),
            &my,
            Grammar::MySql
        ));
    }

    #[test]
    fn blocks_client_commands_and_huge_statements_are_not_checked() {
        let my = ScriptDialect::mysql();
        let units = split_script(
            "DELIMITER //\nCREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW BEGIN SET NEW.a = 1; END//",
            &my.statements(),
        );
        assert!(units.iter().all(|u| !sure(u, &my, Grammar::MySql)));
        // A unit's text ends at its last token.
        let big = format!("select 1{}", " +1".repeat(MAX_STATEMENT / 3 + 1));
        let pg = ScriptDialect::postgres();
        assert!(!sure(&first(&big, &pg), &pg, Grammar::Postgres));
    }

    #[test]
    fn placeholders_keep_their_length() {
        let s = "select * from {{tabla}} where a = {{ñ}}";
        let (t, r) = mask_placeholders(s);
        assert_eq!(t.len(), s.len());
        assert_eq!(&t[14..23], "p________");
        assert_eq!(r, vec![14..23, 34..40]);
        assert!(!t.contains("{{"));
    }
}
