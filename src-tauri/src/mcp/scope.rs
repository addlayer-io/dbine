//! An agent step limited to some databases of a connection
//! (docs/scheduled-tasks.md, "Connections and databases"). The `database`
//! argument only picks the session; on many engines the code run in it can
//! still name another database (`otra.tabla` on MySQL, `otra.dbo.tabla`
//! on SQL Server, `USE otra`, `SELECT 3` on Redis). [`check`] reads the
//! code as the engine resolves names and says whether it keeps to the
//! step's databases, names one outside them (refused), or can't be read
//! with confidence: dynamic code, object names inside strings, a database
//! link, a name it can't place, or an engine whose code DBine doesn't read
//! for this. That last kind waits for the user's approval whatever the
//! approval setting, and with DBine closed it doesn't run.
//!
//! It reads tokens (`dbine_driver::sql`), not a full grammar: what it
//! can't place goes to the user rather than through. Comments the server
//! runs (MySQL's and MariaDB's versioned ones) are read as code.

use dbine_driver::sql::{
    code_tokens, expose_versioned, name_tokens, split_script, NameToken, ScriptDialect, TokenKind,
};
use dbine_driver::{DriverInfo, Language};
use std::collections::HashSet;

/// What code names, against the step's databases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Only the step's databases, or none by name.
    Inside,
    /// A database the step doesn't list, as written.
    Outside(String),
    /// DBine can't tell: the user approves it first.
    Unsure,
}

/// Whether `code`, run on a connection of `info`'s engine, keeps to
/// `allowed` (the step's databases, as the engine lists them; not empty).
pub(crate) fn check(
    info: &DriverInfo,
    dialect: &ScriptDialect,
    allowed: &[String],
    code: &str,
) -> Scope {
    let mut found = Found::default();
    match reader(info) {
        Reader::Isolated => {}
        Reader::Unknown => found.unsure(),
        Reader::Sql(rules) if rules.use_lines => {
            for unit in use_line_units(code) {
                sql(unit, dialect, allowed, &rules, &mut found);
            }
        }
        Reader::Sql(rules) => sql(code, dialect, allowed, &rules, &mut found),
        Reader::Redis => redis(code, allowed, &mut found),
        Reader::Mongo => mongo(code, allowed, &mut found),
        Reader::Cypher => cypher(code, dialect, allowed, &mut found),
        Reader::Flux => flux(code, allowed, &mut found),
    }
    found.scope()
}

/// How an engine's code names databases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reader {
    /// Code never reaches another database (DAX, Cosmos DB, OrientDB):
    /// the `database` argument is the boundary.
    Isolated,
    Sql(Rules),
    /// `SELECT n`, `MOVE`, `COPY … DB n`, `SWAPDB`; scripts can't be read.
    Redis,
    /// `use otra`; anything else that names a database can't be read.
    Mongo,
    /// Neo4j's `USE otra` and database commands.
    Cypher,
    /// InfluxDB 2's `bucket: "…"`.
    Flux,
    /// DBine doesn't read this engine's code for databases.
    Unknown,
}

/// Where the database goes in a qualified name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Naming {
    /// `db.object`: MySQL, ClickHouse, Cassandra's keyspaces, and the
    /// engines whose databases are schemas (Oracle, SAP HANA).
    Db,
    /// `db.schema.object` (and `db..object` where `dotdot`): SQL Server,
    /// Snowflake, Databricks and Trino catalogs, PostgreSQL (where three
    /// parts only name the current database; another one needs dblink).
    DbSchema,
    /// DuckDB: `db.object` and `db.schema.object` both.
    Duck,
    /// Dremio: the space or source first, at any depth.
    Root,
}

/// How unquoted names compare with the step's databases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fold {
    /// As written.
    None,
    /// Upper case (Oracle, Snowflake, SAP HANA, Netezza).
    Upper,
    /// Lower case (PostgreSQL, Cassandra, Databricks, Trino).
    Lower,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rules {
    naming: Naming,
    fold: Fold,
    /// `db..object` (SQL Server, Sybase, Netezza, Snowflake, InfluxQL).
    dotdot: bool,
    /// `pkg.proc(…)` may be a package (Oracle): a two-part call isn't
    /// a database's for sure.
    packages: bool,
    /// `object@link` reaches another database (Oracle).
    links: bool,
    /// `` `project.dataset.table` `` is one quoted name (BigQuery).
    split_quoted: bool,
    /// `USE x` alone picks a schema, not a database (Trino, Databricks).
    use_picks_schema: bool,
    /// Words followed by a database's name (`DATABASE x`; `SCHEMA x` where
    /// schemas are the databases; `KEYSPACE x`).
    db_words: &'static [&'static str],
    /// A `USE db` line is a statement of its own, with no `;` (InfluxQL).
    use_lines: bool,
}

const DB_WORDS: &[&str] = &["database", "catalog"];
const DB_SCHEMA_WORDS: &[&str] = &["database", "catalog", "schema"];
const KEYSPACE_WORDS: &[&str] = &["keyspace", "database", "schema"];

fn rules(naming: Naming, fold: Fold) -> Rules {
    Rules {
        naming,
        fold,
        dotdot: false,
        packages: false,
        links: false,
        split_quoted: false,
        use_picks_schema: false,
        use_lines: false,
        db_words: if naming == Naming::Db {
            DB_SCHEMA_WORDS
        } else {
            DB_WORDS
        },
    }
}

fn reader(info: &DriverInfo) -> Reader {
    let sql = |r: Rules| Reader::Sql(r);
    match info.language {
        Language::Dax => Reader::Isolated,
        Language::Cql => sql(Rules {
            db_words: KEYSPACE_WORDS,
            ..rules(Naming::Db, Fold::Lower)
        }),
        Language::Redis if matches!(info.id, "redis" | "valkey" | "dragonfly") => Reader::Redis,
        Language::Json if matches!(info.id, "mongodb" | "ferretdb" | "documentdb") => Reader::Mongo,
        Language::Cypher if info.id == "neo4j" => Reader::Cypher,
        Language::Flux => Reader::Flux,
        Language::Sql => match info.dialect {
            "mysql" | "clickhouse" | "tdengine" | "teradata" | "hive" | "sparksql" => {
                sql(rules(Naming::Db, Fold::None))
            }
            "oracle" => sql(Rules {
                packages: true,
                links: true,
                ..rules(Naming::Db, Fold::Upper)
            }),
            "bigquery" => sql(Rules {
                split_quoted: true,
                ..rules(Naming::Db, Fold::None)
            }),
            "postgres" => sql(rules(Naming::DbSchema, Fold::Lower)),
            "mssql" | "sybase" => sql(Rules {
                dotdot: true,
                ..rules(Naming::DbSchema, Fold::None)
            }),
            "influxql" => sql(Rules {
                dotdot: true,
                use_lines: true,
                ..rules(Naming::DbSchema, Fold::None)
            }),
            "snowflake" | "netezza" => sql(Rules {
                dotdot: true,
                ..rules(Naming::DbSchema, Fold::Upper)
            }),
            "databricks" => sql(Rules {
                use_picks_schema: true,
                ..rules(Naming::DbSchema, Fold::Lower)
            }),
            // Athena: Glue databases, `catalog.db.table` at most.
            "trino" if !info.has_schemas => sql(rules(Naming::Db, Fold::Lower)),
            "trino" => sql(Rules {
                use_picks_schema: true,
                ..rules(Naming::DbSchema, Fold::Lower)
            }),
            "spanner" | "vertica" | "influxdb3" => sql(rules(Naming::DbSchema, Fold::None)),
            "dremio" => sql(rules(Naming::Root, Fold::None)),
            "cosmos" | "orientdb" => Reader::Isolated,
            "standard" => match info.id {
                "duckdb" | "duckdb_files" => sql(rules(Naming::Duck, Fold::None)),
                "hana" => sql(rules(Naming::Db, Fold::Upper)),
                _ if info.has_schemas => sql(rules(Naming::DbSchema, Fold::None)),
                _ => sql(rules(Naming::Db, Fold::None)),
            },
            _ => Reader::Unknown,
        },
        _ => Reader::Unknown,
    }
}

/// What the reading found: a database outside the step wins over doubt.
#[derive(Default)]
struct Found {
    outside: Option<String>,
    unsure: bool,
}

impl Found {
    fn outside(&mut self, db: &str) {
        if self.outside.is_none() {
            self.outside = Some(db.to_string());
        }
    }

    fn unsure(&mut self) {
        self.unsure = true;
    }

    fn scope(self) -> Scope {
        match (self.outside, self.unsure) {
            (Some(db), _) => Scope::Outside(db),
            (None, true) => Scope::Unsure,
            (None, false) => Scope::Inside,
        }
    }
}

/// One part of a dotted name: `""` between the dots of `db..object`,
/// `"*"` for `x.*`.
#[derive(Debug, Clone, Copy)]
struct Part<'a> {
    text: &'a str,
    quoted: bool,
}

/// `a.b.c` from its first token (`head`) to its last (`last`).
struct Chain<'a> {
    parts: Vec<Part<'a>>,
    head: usize,
    last: usize,
}

/// Where a name stands: in an object's place (after `FROM`, `JOIN`,
/// `INTO`, `TABLE`, `USE`… or a call) or in an expression's, where its
/// first part may be a table or an alias.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Object,
    Expression,
    /// After a `,` or a `(` the reader can't place (nothing before says
    /// what the list holds): read as both.
    Unresolved,
}

/// Words after which a name is an expression's (a column, `alias.column`).
const EXPRESSION_WORDS: &[&str] = &[
    "select",
    "where",
    "and",
    "or",
    "not",
    "by",
    "when",
    "then",
    "else",
    "case",
    "set",
    "having",
    "returning",
    "is",
    "in",
    "between",
    "distinct",
    "ilike",
    "rlike",
    "regexp",
    "similar",
    "escape",
    "all",
    "any",
    "some",
    "exists",
    "over",
    "partition",
    "values",
    "return",
    "print",
    "if",
    "elseif",
    "elsif",
    "while",
    "qualify",
    "interval",
    "top",
    "limit",
    "offset",
    "collate",
    "nulls",
    "prior",
    "filter",
    "within",
    "row",
    "rows",
    "range",
    "preceding",
    "following",
    "unbounded",
    "current",
    "separator",
    "output",
    "default",
    "check",
    "mod",
    "div",
    "xor",
    "group",
    "order",
    "union",
    "intersect",
    "except",
    "minus",
    "window",
    "connect",
    "high_priority",
    "sql_small_result",
    "sql_big_result",
    "sql_buffer_result",
    "sql_no_cache",
    "sql_cache",
    "sql_calc_found_rows",
];

/// Words that end a `FROM a, b` list without starting an expression.
const LIST_ENDS: &[&str] = &["end", "begin", "pivot", "unpivot", "on", "like"];

/// Words a `,` list of objects starts after (`FROM a, b`, `DROP TABLE a, b`).
const LIST_STARTS: &[&str] = &[
    "from",
    "join",
    "straight_join",
    "update",
    "table",
    "tables",
    "view",
    "truncate",
    "into",
    "delete",
];

/// Words a FROM clause's tables start after (`UPDATE a JOIN b` too): a `,`
/// at that level starts another table, also after a join's `ON` or
/// `USING` condition, until one of [`FROM_ENDS`].
const FROM_STARTS: &[&str] = &["from", "join", "straight_join", "update"];

/// The clause words that end a FROM clause's tables.
const FROM_ENDS: &[&str] = &[
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "fetch",
    "union",
    "intersect",
    "except",
    "minus",
    "window",
    "qualify",
    "set",
    "values",
    "returning",
    "select",
    "into",
    "prewhere",
    "settings",
    "format",
    "connect",
    "start",
    "duplicate",
];

/// Words that start a statement at the top level.
const STATEMENT_WORDS: &[&str] = &[
    "select", "with", "insert", "update", "delete", "merge", "create", "alter", "drop", "grant",
    "revoke", "deny", "truncate", "use", "exec", "execute", "declare", "show", "describe", "desc",
    "exchange", "rename", "lock", "call", "copy", "explain",
];

/// Of those, the ones that start a statement only as its first word, not
/// in the middle of a T-SQL batch (`ORDER BY a DESC`, `FROM t WITH
/// (NOLOCK)`, `USE INDEX`, `RENAME TO`, `LOCK IN SHARE MODE`, a table
/// aliased `show`). InfluxQL's `USE db` line, a statement with no `;`, is
/// cut off before reading ([`use_line_units`]).
const ONLY_FIRST: &[&str] = &[
    "with", "use", "show", "describe", "desc", "explain", "exchange", "rename", "lock", "call",
    "copy",
];

/// InfluxQL's units as its driver cuts them (`units` in
/// crates/drivers/influxdb/src/v1.rs): statements end at `;`, and a line
/// that starts with `USE` ends at its line.
fn use_line_units(code: &str) -> Vec<&str> {
    let mut units = Vec::new();
    let mut queue: std::collections::VecDeque<&str> = split_script(code, &ScriptDialect::generic())
        .into_iter()
        .map(|u| &code[u.start..u.end])
        .collect();
    while let Some(u) = queue.pop_front() {
        let first = u.split(char::is_whitespace).next().unwrap_or_default();
        match u.find('\n') {
            Some(nl) if first.eq_ignore_ascii_case("use") => {
                units.push(&u[..nl]);
                // The rest from its first token, as the splitter leaves
                // comments and blank lines out of a unit.
                let rest = &u[nl + 1..];
                if let Some(next) = split_script(rest, &ScriptDialect::generic()).first() {
                    queue.push_front(&rest[next.start..]);
                }
            }
            _ => units.push(u),
        }
    }
    units
}

/// What a parenthesized query starts with: there `FROM` lists objects;
/// inside a call (`EXTRACT(YEAR FROM o.fecha)`) it doesn't.
const QUERY_WORDS: &[&str] = &["select", "with", "delete", "update", "insert", "values"];

/// DuckDB's own catalogs and schemas: `main.t` is the database's own.
const DUCK_SCHEMAS: &[&str] = &["main", "information_schema", "pg_catalog", "temp", "system"];

/// Words that run code DBine can't read, or reach another database or
/// server by a name in a string, wherever they appear.
const UNSURE_WORDS: &[&str] = &[
    "prepare",
    "immediate",
    "attach",
    "detach",
    "dbcc",
    "federated",
    "spider",
    "sp_executesql",
    "sp_sqlexec",
    "sp_msforeachdb",
    "sp_msforeachtable",
    "sp_msforeach_worker",
    "openquery",
    "openrowset",
    "opendatasource",
    "dbms_sql",
    "dbms_xmlgen",
    "dbms_xmlquery",
    "sqlite_scan",
    "sqlite_attach",
];

/// The same, as the start of a word (`dblink_exec`, `dictGetString`,
/// `SYSTEM$CLUSTERING_INFORMATION`, DuckDB's `postgres_scan`…).
const UNSURE_PREFIXES: &[&str] = &[
    "dblink",
    "xp_",
    "system$",
    "dictget",
    "joinget",
    "postgres_",
    "mysql_",
];

/// Functions that take a database, a table or a query as a string
/// (ClickHouse's table functions and engines, DuckDB's `query`, Snowflake's
/// `IDENTIFIER` and `GET_DDL`): only when called.
const UNSURE_CALLS: &[&str] = &[
    "remote",
    "remotesecure",
    "cluster",
    "clusterallreplicas",
    "merge",
    "dictionary",
    "dicthas",
    "dictisin",
    "hascolumnintable",
    "mysql",
    "postgresql",
    "mongodb",
    "sqlite",
    "odbc",
    "jdbc",
    "clickhouse",
    "distributed",
    "buffer",
    "materializedmysql",
    "materializedpostgresql",
    "query",
    "query_table",
    "identifier",
    "get_ddl",
    "exec",
    "execute",
];

/// Words after `DATABASE` that aren't a database's name.
const NOT_A_NAME: &[&str] = &[
    "scoped",
    "current",
    "default",
    "from",
    "where",
    "as",
    "and",
    "or",
    "on",
    "set",
    "to",
    "in",
    "is",
    "not",
    "like",
    "between",
    "order",
    "group",
    "by",
    "having",
    "limit",
    "offset",
    "fetch",
    "asc",
    "desc",
    "nulls",
    "union",
    "except",
    "intersect",
    "minus",
    "then",
    "else",
    "end",
    "when",
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "cross",
    "full",
    "natural",
    "using",
    "into",
    "values",
    "returning",
    "window",
    "qualify",
    "with",
    "owner",
    "options",
];

/// The step's databases, and how the engine compares unquoted names.
struct Allowed<'a> {
    list: &'a [String],
    fold: Fold,
}

impl Allowed<'_> {
    fn has(&self, name: &str, quoted: bool) -> bool {
        let name = match (quoted, self.fold) {
            (true, _) | (false, Fold::None) => name.to_string(),
            (false, Fold::Upper) => name.to_uppercase(),
            (false, Fold::Lower) => name.to_lowercase(),
        };
        self.list.contains(&name)
    }
}

fn is_punct(t: Option<&NameToken<'_>>, p: &str) -> bool {
    t.is_some_and(|t| t.kind == TokenKind::Punct && t.text == p)
}

fn is_name(t: Option<&NameToken<'_>>) -> bool {
    t.is_some_and(|t| t.kind == TokenKind::Name)
}

fn quoted(code: &str, t: &NameToken<'_>) -> bool {
    matches!(code.as_bytes().get(t.start), Some(b'"' | b'`' | b'['))
}

/// Unquoted names in lower case; `None` for quoted ones and the rest.
fn words(code: &str, toks: &[NameToken<'_>]) -> Vec<Option<String>> {
    toks.iter()
        .map(|t| {
            (t.kind == TokenKind::Name && !quoted(code, t)).then(|| t.text.to_ascii_lowercase())
        })
        .collect()
}

fn push_part<'a>(parts: &mut Vec<Part<'a>>, code: &str, t: &NameToken<'a>, split: bool) {
    let q = quoted(code, t);
    if split && q && t.text.contains('.') {
        parts.extend(t.text.split('.').map(|text| Part { text, quoted: true }));
    } else {
        parts.push(Part {
            text: t.text,
            quoted: q,
        });
    }
}

/// The dotted name that starts at the name `i`.
fn chain<'a>(toks: &[NameToken<'a>], code: &str, i: usize, r: &Rules) -> Chain<'a> {
    let mut parts = Vec::new();
    push_part(&mut parts, code, &toks[i], r.split_quoted);
    let mut j = i;
    while is_punct(toks.get(j + 1), ".") {
        let next = toks.get(j + 2);
        if is_name(next) {
            push_part(&mut parts, code, &toks[j + 2], r.split_quoted);
            j += 2;
        } else if r.dotdot && is_punct(next, ".") && is_name(toks.get(j + 3)) {
            parts.push(Part {
                text: "",
                quoted: false,
            });
            push_part(&mut parts, code, &toks[j + 3], r.split_quoted);
            j += 3;
        } else if is_punct(next, "*") {
            parts.push(Part {
                text: "*",
                quoted: false,
            });
            j += 2;
            break;
        } else {
            break;
        }
    }
    Chain {
        parts,
        head: i,
        last: j,
    }
}

/// Where the database is in a name of `n` parts, and whether more parts
/// come before it (a catalog, a project or a linked server).
fn db_part(naming: Naming, n: usize, place: Place) -> Option<(usize, bool)> {
    let column = usize::from(place == Place::Expression);
    match naming {
        Naming::Root => (n >= 2 + column).then_some((0, false)),
        Naming::Duck if place == Place::Object && n == 2 => Some((0, false)),
        _ => {
            let depth = if naming == Naming::Db { 2 } else { 3 } + column;
            (n >= depth).then(|| (n - depth, n > depth))
        }
    }
}

/// A parenthesis level of a statement.
#[derive(Default)]
struct Frame {
    /// Its first word.
    lead: Option<String>,
    /// A `JOIN` or `USING` came: `ON` starts a condition.
    joined: bool,
    /// A `,` continues a list of objects.
    objects: bool,
    /// In a FROM clause's tables ([`FROM_STARTS`]): a `,` starts another
    /// table, also after a join's condition.
    from: bool,
    /// A `,` continues a list of expressions (the select list, `BY`, a
    /// call's arguments, `IN (…)`): the reader knows what it lists.
    exprs: bool,
    /// The parenthesis opens where tables go (`FROM (a, b)`, `JOIN (…)`).
    tables: bool,
}

/// The `(` at `i` opens a level: where tables go, or a list of expressions
/// (a call, `IN (…)`, `VALUES (…)`), or, at a statement's start, a list the
/// reader can't tell.
fn open(toks: &[NameToken<'_>], words: &[Option<String>], i: usize, parent: &Frame) -> Frame {
    let before = i.checked_sub(1).map(|p| &toks[p]);
    let punct = |p: &str| before.is_some_and(|b| b.kind == TokenKind::Punct && b.text == p);
    let tables = if punct("(") {
        parent.tables
    } else if punct(",") {
        parent.from
    } else {
        i > 0
            && matches!(
                words[i - 1].as_deref(),
                Some("from" | "join" | "straight_join")
            )
    };
    Frame {
        tables,
        from: tables,
        exprs: !tables && before.is_some() && !punct(";"),
        ..Frame::default()
    }
}

/// The token before the name at `i`, past an `IF [NOT] EXISTS` (`DROP
/// TABLE IF EXISTS a`): what says where the name stands.
fn before_name(words: &[Option<String>], i: usize) -> Option<usize> {
    let word = |k: usize| words.get(k).and_then(|w| w.as_deref());
    let p = i.checked_sub(1)?;
    if word(p) != Some("exists") {
        return Some(p);
    }
    match (
        p.checked_sub(1).and_then(word),
        p.checked_sub(2).and_then(word),
    ) {
        (Some("if"), _) => p.checked_sub(2),
        (Some("not"), Some("if")) => p.checked_sub(3),
        _ => Some(p),
    }
}

fn sql(raw: &str, dialect: &ScriptDialect, allowed: &[String], r: &Rules, found: &mut Found) {
    let allowed = Allowed {
        list: allowed,
        fold: r.fold,
    };
    // MySQL's and MariaDB's versioned comments (`/*!50000 … */`) may run on
    // the server: read as code, as the approval and the read-only guard
    // read them, so a name in one still counts. Offsets don't move. Whether
    // the server runs a block depends on its version and kind (`/*M!` only
    // on MariaDB, other engines never), and words in a block it skips
    // change how the code it runs reads: any block opened goes to the user.
    let text = expose_versioned(raw, dialect);
    let code: &str = &text;
    let toks = code_tokens(code, dialect);
    if code != raw || !versioned_clean(raw, code, &toks, dialect) {
        found.unsure();
    }
    let words = words(code, &toks);
    let word = |i: usize| words.get(i).and_then(|w| w.as_deref());
    // The names and the names used other than first in a dotted name
    // (tables, aliases, columns): an expression's `x.col` may start with
    // one of them.
    let mut chains = Vec::new();
    let mut local = HashSet::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i].kind != TokenKind::Name {
            i += 1;
            continue;
        }
        let c = chain(&toks, code, i, r);
        let from = usize::from(c.parts.len() > 1);
        local.extend(c.parts[from..].iter().map(|p| p.text.to_lowercase()));
        i = c.last + 1;
        chains.push(c);
    }
    words_with_databases(code, &toks, &words, r, &allowed, found);
    let mut frames = vec![Frame::default()];
    let mut next = chains.iter().peekable();
    for (i, t) in toks.iter().enumerate() {
        match t.kind {
            TokenKind::Punct => {
                match t.text {
                    "(" => {
                        let f = open(&toks, &words, i, frames.last().expect("a frame"));
                        frames.push(f);
                    }
                    ")" if frames.len() > 1 => {
                        frames.pop();
                    }
                    ";" if frames.len() == 1 => frames[0] = Frame::default(),
                    _ => {}
                }
                if r.links
                    && t.text == "@"
                    && i > 0
                    && toks[i - 1].kind == TokenKind::Name
                    && toks[i - 1].end == t.start
                {
                    found.unsure();
                }
                continue;
            }
            TokenKind::String => {
                // A body DBine can't read (`DO $$ … $$`, a routine in
                // another language), or MySQL's ANSI_QUOTES `"db".table`.
                let dotted =
                    is_punct(toks.get(i + 1), ".") || (i > 0 && is_punct(toks.get(i - 1), "."));
                if t.text.starts_with('$') || (t.text.starts_with('"') && dotted) {
                    found.unsure();
                }
                continue;
            }
            TokenKind::Name => {}
        }
        let Some(c) = next.next_if(|c| c.head == i) else {
            continue;
        };
        let prev = i.checked_sub(1).map(|p| &toks[p]);
        // `@var.x`, `x:path.y`, `(row).field`, a number.
        let skip = prev.is_some_and(|p| {
            p.kind == TokenKind::Punct
                && (p.text == "@"
                    || p.text == "."
                    || (p.text == ":" && !(i >= 2 && is_punct(toks.get(i - 2), ":"))))
        }) || c.parts[0].text.starts_with(|ch: char| ch.is_ascii_digit());
        let lead0 = frames[0].lead.clone();
        let w = word(i);
        if c.parts.len() == 1 {
            if let Some(w) = w {
                let top = frames.len() == 1;
                let first = frames[0].lead.is_none();
                let f = frames.last_mut().expect("a frame");
                if f.lead.is_none() {
                    f.lead = Some(w.to_string());
                }
                let starts = STATEMENT_WORDS.contains(&w) && (first || !ONLY_FIRST.contains(&w));
                if top && starts {
                    frames[0] = Frame {
                        lead: Some(w.to_string()),
                        ..Frame::default()
                    };
                }
                let f = frames.last_mut().expect("a frame");
                if matches!(w, "join" | "using" | "straight_join") {
                    f.joined = true;
                }
                if EXPRESSION_WORDS.contains(&w) || LIST_ENDS.contains(&w) {
                    f.objects = false;
                    f.exprs = true;
                }
                if FROM_ENDS.contains(&w) {
                    f.from = false;
                }
                // ClickHouse's `ARRAY JOIN a, b` lists arrays, not tables.
                if w == "join" && i > 0 && word(i - 1) == Some("array") {
                    f.objects = false;
                    f.from = false;
                    f.exprs = true;
                }
            }
        }
        if skip {
            continue;
        }
        let place = place(&toks, &words, i, &frames, lead0.as_deref());
        let after = toks.get(c.last + 1);
        let call = is_punct(after, "(");
        // `a.x = 1`: an assignment or a comparison.
        let compared = after.is_some_and(|t| {
            t.kind == TokenKind::Punct
                && matches!(t.text, "=" | "<" | ">" | "!")
                && !is_punct(toks.get(c.last + 2), ">")
        });
        let place = if compared { Place::Expression } else { place };
        let shown = lead0.as_deref() == Some("show")
            && i > 0
            && matches!(word(i - 1), Some("from" | "in" | "on"))
            && !matches!(
                w,
                Some("database" | "schema" | "catalog" | "table" | "view" | "keyspace" | "account")
            );
        if shown {
            container(c, r, &allowed, found);
        } else if c.parts.len() > 1 {
            judge(c, place, call, r, &allowed, &local, found);
        }
        if place == Place::Object && !compared {
            let after = before_name(&words, i).and_then(word);
            let f = frames.last_mut().expect("a frame");
            // `FROM (a, b)`: the parenthesis' first table.
            let opens =
                is_punct(prev, "(") && f.tables && !w.is_some_and(|w| QUERY_WORDS.contains(&w));
            let starts = opens || after.is_some_and(|p| LIST_STARTS.contains(&p));
            let continues = (f.objects || f.from) && is_punct(prev, ",");
            if starts || continues {
                f.objects = true;
            }
            if opens || after.is_some_and(|p| FROM_STARTS.contains(&p)) {
                f.from = true;
            }
        }
    }
}

/// Whether the comments of `raw` the server runs as code read the same
/// opened (`exposed` is `raw` through [`expose_versioned`], `toks` its
/// tokens): every block ends where the server ends it, after version
/// digits the server reads the same way, and no other kind is left closed
/// (TiDB's `/*T! … */`, one inside another comment).
fn versioned_clean(
    raw: &str,
    exposed: &str,
    toks: &[NameToken<'_>],
    dialect: &ScriptDialect,
) -> bool {
    let e = exposed.as_bytes();
    let in_token = |at: usize| {
        let k = toks.partition_point(|t| t.end <= at);
        toks.get(k).is_some_and(|t| t.start <= at)
    };
    let left_closed = exposed.match_indices("/*").any(|(at, _)| {
        let marker = match e.get(at + 2) {
            Some(b'!') => true,
            Some(c) if c.is_ascii_alphabetic() => e.get(at + 3) == Some(&b'!'),
            _ => false,
        };
        marker && !in_token(at)
    });
    if left_closed {
        return false;
    }
    // `expose_versioned` blanks only each block's marker with its version
    // digits, and its `*/`.
    let r = raw.as_bytes();
    let mut body = None;
    let mut i = 0;
    while i < r.len() {
        if r[i] == e[i] {
            i += 1;
            continue;
        }
        if r[i..].starts_with(b"*/") {
            let Some(from) = body.take() else {
                return false;
            };
            if !reads_to_its_end(&exposed[from..i], dialect) {
                return false;
            }
            i += 2;
            continue;
        }
        if body.is_some() {
            return false;
        }
        let marker = if r[i..].starts_with(b"/*M!") { 4 } else { 3 };
        let mut j = i + marker;
        while j < r.len() && r[j] != e[j] && !r[j..].starts_with(b"*/") {
            j += 1;
        }
        // The server reads five or six digits (`/*!50000`, `/*M!100101`),
        // then the text: digits glued to a name read otherwise there.
        let digits = j - i - marker;
        let apart = r.get(j).is_none_or(u8::is_ascii_whitespace) || r[j..].starts_with(b"*/");
        if digits != 0 && !(matches!(digits, 5 | 6) && apart) {
            return false;
        }
        body = Some(j);
        i = j;
    }
    // A block without its `*/`.
    body.is_none()
}

/// Whether reading `text` (a versioned comment's) ends outside any string,
/// quoted name or comment, as where the server ends the block: a word put
/// after it reads as a word.
fn reads_to_its_end(text: &str, dialect: &ScriptDialect) -> bool {
    const END: &str = "dbine_block_end";
    let probe = format!("{text} {END}");
    name_tokens(&probe, dialect)
        .last()
        .is_some_and(|t| t.kind == TokenKind::Name && t.start == text.len() + 1 && t.text == END)
}

/// Where the name at `i` stands, by what comes before it.
fn place(
    toks: &[NameToken<'_>],
    words: &[Option<String>],
    i: usize,
    frames: &[Frame],
    lead0: Option<&str>,
) -> Place {
    use Place::{Expression, Object, Unresolved};
    let Some(p) = before_name(words, i) else {
        return Object;
    };
    let word = |k: usize| words.get(k).and_then(|w| w.as_deref());
    let before = |k: usize, w: &str| k >= 1 && word(k - 1) == Some(w);
    let frame = frames.last().expect("a frame");
    let prev = &toks[p];
    match prev.kind {
        TokenKind::Punct => match prev.text {
            "," if frame.objects || frame.from => Object,
            // `FROM (a JOIN b)`, `FROM ((a, b))`
            "(" if frame.tables => Object,
            "," | "(" if !frame.exprs => Unresolved,
            _ => Expression,
        },
        TokenKind::String => Object,
        TokenKind::Name => match word(p) {
            None => Object,
            Some(w) if w.starts_with(|c: char| c.is_ascii_digit()) => Expression,
            Some("on") if frame.joined => Expression,
            Some("like") if lead0 != Some("create") => Expression,
            Some("with") if before(p, "start") => Expression,
            Some("join") if before(p, "array") => Expression,
            // ClickHouse's `EXCHANGE TABLES a AND b`.
            Some("and") if lead0 == Some("exchange") => Object,
            Some("from")
                if frames.len() > 1
                    && !frame
                        .lead
                        .as_deref()
                        .is_some_and(|l| QUERY_WORDS.contains(&l)) =>
            {
                Expression
            }
            Some(w) if EXPRESSION_WORDS.contains(&w) => Expression,
            Some(_) => Object,
        },
    }
}

/// A dotted name against the step's databases.
fn judge(
    c: &Chain<'_>,
    place: Place,
    call: bool,
    r: &Rules,
    allowed: &Allowed<'_>,
    local: &HashSet<String>,
    found: &mut Found,
) {
    let n = c.parts.len();
    // A function is an object, wherever it's called.
    let place = if call { Place::Object } else { place };
    if place == Place::Unresolved {
        // A column (`alias.column`, `db.table.column`), and an object whose
        // database can't be ruled out: one not the step's goes to the user.
        judge(c, Place::Expression, false, r, allowed, local, found);
        if let Some((at, before)) = db_part(r.naming, n, Place::Object) {
            let part = c.parts[at];
            let own = allowed.has(part.text, part.quoted)
                || (r.naming == Naming::Duck
                    && n == 2
                    && DUCK_SCHEMAS.contains(&part.text.to_lowercase().as_str()));
            if !part.text.is_empty() && part.text != "*" && (before || !own) {
                found.unsure();
            }
        }
        return;
    }
    let Some((at, before)) = db_part(r.naming, n, place) else {
        return;
    };
    let part = c.parts[at];
    if part.text.is_empty() || part.text == "*" {
        return;
    }
    if allowed.has(part.text, part.quoted) {
        // `catalog.db.table`, `server.db.schema.table`: not this server's
        // database for sure.
        if before {
            found.unsure();
        }
        return;
    }
    let is_local = local.contains(&part.text.to_lowercase());
    if place == Place::Expression {
        if !is_local {
            found.unsure();
        }
        return;
    }
    let schema = r.naming == Naming::Duck && n == 2 && !call;
    if schema {
        if !DUCK_SCHEMAS.contains(&part.text.to_lowercase().as_str()) {
            found.unsure();
        }
        return;
    }
    // A package (Oracle), or a table's or alias's name in an object's
    // place: it can't be told from a database.
    if (call && r.packages && n == 2) || is_local {
        found.unsure();
        return;
    }
    found.outside(part.text);
}

/// `SHOW TABLES FROM x`, `SHOW MEASUREMENTS ON x`: `x` may be a
/// database, a schema or a table.
fn container(c: &Chain<'_>, r: &Rules, allowed: &Allowed<'_>, found: &mut Found) {
    let first = c.parts[0];
    if allowed.has(first.text, first.quoted) {
        return;
    }
    match c.parts.len() {
        1 => found.unsure(),
        2 if r.naming != Naming::Db => found.unsure(),
        _ => found.outside(first.text),
    }
}

/// `USE x`, `DATABASE x`, `CURRENT_SCHEMA = x`, and the words that run
/// code DBine can't read.
fn words_with_databases(
    code: &str,
    toks: &[NameToken<'_>],
    words: &[Option<String>],
    r: &Rules,
    allowed: &Allowed<'_>,
    found: &mut Found,
) {
    let word = |k: usize| words.get(k).and_then(|w| w.as_deref());
    let has_routine = words
        .iter()
        .any(|w| matches!(w.as_deref(), Some("function" | "procedure")));
    // The database named at `j`, if any.
    let named = |j: usize, found: &mut Found| -> Option<usize> {
        if !is_name(toks.get(j)) {
            if toks.get(j).is_some_and(|t| t.kind == TokenKind::String) {
                found.unsure();
            }
            return None;
        }
        let c = chain(toks, code, j, r);
        if is_punct(toks.get(c.last + 1), "(") {
            found.unsure();
            return Some(c.last);
        }
        let first = c.parts[0];
        if !allowed.has(first.text, first.quoted) {
            found.outside(first.text);
        }
        Some(c.last)
    };
    for i in 0..toks.len() {
        let Some(w) = word(i) else { continue };
        if i > 0 && is_punct(toks.get(i - 1), ".") {
            continue;
        }
        let next = toks.get(i + 1);
        let called = is_punct(next, "(");
        if UNSURE_WORDS.contains(&w)
            || UNSURE_PREFIXES.iter().any(|p| w.starts_with(p))
            || (called && UNSURE_CALLS.contains(&w))
        {
            found.unsure();
        }
        match w {
            "use" => {
                let mut j = i + 1;
                if matches!(word(j), Some("index" | "key")) {
                    continue;
                }
                let kind = word(j).filter(|k| {
                    matches!(
                        *k,
                        "database"
                            | "schema"
                            | "catalog"
                            | "namespace"
                            | "keyspace"
                            | "role"
                            | "warehouse"
                            | "secondary"
                    )
                });
                if kind.is_some() {
                    j += 1;
                }
                if matches!(kind, Some("role" | "warehouse" | "secondary")) {
                    continue;
                }
                let one = is_name(toks.get(j)) && chain(toks, code, j, r).parts.len() == 1;
                let schema = matches!(kind, Some("schema" | "namespace"))
                    || (kind.is_none() && r.use_picks_schema);
                if !(schema && one) {
                    named(j, found);
                }
            }
            w if r.db_words.contains(&w) => {
                let mut j = i + 1;
                while matches!(word(j), Some("if" | "not" | "exists")) {
                    j += 1;
                }
                if is_punct(toks.get(j), ":") || is_punct(toks.get(j), "(") {
                    continue;
                }
                match word(j) {
                    Some("link") => {
                        found.unsure();
                        continue;
                    }
                    Some("authorization") => j += 1,
                    Some(n) if NOT_A_NAME.contains(&n) => continue,
                    _ => {}
                }
                if let Some(last) = named(j, found) {
                    // `CREATE DATABASE x CLONE y`
                    if word(last + 1) == Some("clone") {
                        named(last + 2, found);
                    }
                }
            }
            "current_schema" if is_punct(next, "=") => {
                named(i + 2, found);
            }
            "exec" | "execute" => {
                let dynamic = match next {
                    Some(n) if n.kind == TokenKind::String => true,
                    Some(n) if n.kind == TokenKind::Punct => {
                        matches!(n.text, "(" | "@" | ":")
                    }
                    _ => matches!(word(i + 1), Some(x) if x == "immediate" || x == "as"
                        || x.starts_with("sp_") || x.starts_with("xp_")),
                };
                if dynamic {
                    found.unsure();
                }
            }
            "table" if called => {
                let arg = toks.get(i + 2);
                let by_name = arg.is_some_and(|a| {
                    a.kind == TokenKind::String
                        || a.text.starts_with('$')
                        || (a.kind == TokenKind::Punct && matches!(a.text, ":" | "@" | "?"))
                });
                if by_name {
                    found.unsure();
                }
            }
            // PostgreSQL's foreign data: another database behind a name.
            "foreign" if matches!(word(i + 1), Some("table" | "schema" | "data")) => found.unsure(),
            "server" if i > 0 && matches!(word(i - 1), Some("create" | "alter")) => found.unsure(),
            "mapping" if i > 0 && word(i - 1) == Some("user") => found.unsure(),
            "connection" if is_punct(next, "=") => found.unsure(),
            "copy" if word(i + 1) == Some("from") && word(i + 2) == Some("database") => {
                found.unsure()
            }
            // A routine whose body is a string: code DBine doesn't read.
            "as" if has_routine && next.is_some_and(|n| n.kind == TokenKind::String) => {
                found.unsure()
            }
            _ => {}
        }
    }
}

/// Redis: one command per line, read as the driver reads it
/// ([`redis_args`]); databases are `db0`, `db1`…
fn redis(code: &str, allowed: &[String], found: &mut Found) {
    let index = |a: &str| a.strip_prefix("db").unwrap_or(a).parse::<i64>().ok();
    let db = |arg: Option<&[u8]>, found: &mut Found| match arg
        .and_then(|a| std::str::from_utf8(a).ok())
        .and_then(|a| a.parse::<i64>().ok())
    {
        Some(n) if allowed.iter().any(|a| index(a) == Some(n)) => {}
        Some(n) => found.outside(&format!("db{n}")),
        None => found.unsure(),
    };
    for raw in code.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        // A line the driver doesn't parse: it runs nothing of the script.
        let Some((args, _)) = redis_args(line) else {
            found.unsure();
            continue;
        };
        let Some(cmd) = args.first() else { continue };
        let arg = |k: usize| args.get(k).map(Vec::as_slice);
        match String::from_utf8_lossy(cmd).to_ascii_uppercase().as_str() {
            "SELECT" => db(arg(1), found),
            "MOVE" => db(arg(2), found),
            "SWAPDB" => {
                db(arg(1), found);
                db(arg(2), found);
            }
            // `COPY source destination [DB n] [REPLACE]`
            "COPY" => {
                for (k, a) in args.iter().enumerate().skip(3) {
                    if a.eq_ignore_ascii_case(b"db") {
                        db(arg(k + 1), found);
                    }
                }
            }
            // The connection's state from scratch, database 0 with it.
            "RESET" => db(Some(b"0"), found),
            // Scripts and functions can select another database; FLUSHALL
            // empties every one.
            "EVAL" | "EVALSHA" | "EVAL_RO" | "EVALSHA_RO" | "FCALL" | "FCALL_RO" | "FUNCTION"
            | "SCRIPT" | "MIGRATE" | "FLUSHALL" => found.unsure(),
            _ => {}
        }
    }
}

/// A line's arguments as the Redis driver reads them before it sends the
/// command (crates/drivers/redis/src/command.rs, `parse_args`; the driver
/// crate isn't in the release app): `redis-cli` quoting, `"…"` with
/// backslash escapes (`\x41` too), `'…'` with only `\'`, and `#` where an
/// argument starts comments out the rest. With the range from the first
/// argument to the end of the last; `None` where the driver refuses the
/// line (an open quote, a closing one not followed by a blank).
fn redis_args(line: &str) -> Option<(Vec<Vec<u8>>, std::ops::Range<usize>)> {
    let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
    let b = line.as_bytes();
    let mut args = Vec::new();
    let (mut from, mut to) = (0, 0);
    let mut i = 0;
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] == b'#' {
            return Some((args, from..to));
        }
        if args.is_empty() {
            from = i;
        }
        let mut cur = Vec::new();
        let mut quote: Option<u8> = None;
        loop {
            if i >= b.len() {
                if quote.is_some() {
                    return None;
                }
                break;
            }
            let c = b[i];
            match quote {
                Some(b'"') => match c {
                    b'\\' if i + 1 < b.len() => {
                        let n = b[i + 1];
                        if n == b'x'
                            && i + 3 < b.len()
                            && b[i + 2].is_ascii_hexdigit()
                            && b[i + 3].is_ascii_hexdigit()
                        {
                            cur.push(hex(b[i + 2]) * 16 + hex(b[i + 3]));
                            i += 4;
                            continue;
                        }
                        cur.push(match n {
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'b' => 8,
                            b'a' => 7,
                            other => other,
                        });
                        i += 2;
                        continue;
                    }
                    b'"' => {
                        quote = None;
                        if i + 1 < b.len() && !b[i + 1].is_ascii_whitespace() {
                            return None;
                        }
                    }
                    _ => cur.push(c),
                },
                Some(_) => match c {
                    b'\\' if i + 1 < b.len() && b[i + 1] == b'\'' => {
                        cur.push(b'\'');
                        i += 2;
                        continue;
                    }
                    b'\'' => {
                        quote = None;
                        if i + 1 < b.len() && !b[i + 1].is_ascii_whitespace() {
                            return None;
                        }
                    }
                    _ => cur.push(c),
                },
                None => match c {
                    b'"' | b'\'' => quote = Some(c),
                    c if c.is_ascii_whitespace() => break,
                    _ => cur.push(c),
                },
            }
            i += 1;
        }
        args.push(cur);
        to = i;
    }
}

/// MongoDB: every `use x` the shell reads as a switch ([`mongo_read`]:
/// wherever a unit starts, after a `;`, a call or a comment on the same
/// line too); what else can name a database (`$out` or `$merge` into one,
/// admin commands, a `db` field) goes to the user, and so does code DBine
/// can't read as the shell does.
fn mongo(code: &str, allowed: &[String], found: &mut Found) {
    match mongo_read(code) {
        Some(read) => {
            for db in &read.uses {
                if !allowed.iter().any(|a| a == db) {
                    found.outside(db);
                }
            }
            if read.db_field {
                found.unsure();
            }
        }
        None => found.unsure(),
    }
    let lower = code.to_ascii_lowercase();
    let unsure = [
        "getsiblingdb",
        "getdb",
        "getmongo",
        "admincommand",
        "copydb",
        "clonecollection",
        "applyops",
        "$db",
        "connect(",
        "mongo(",
        "db:",
        "\"db\"",
        "'db'",
    ];
    if unsure.iter().any(|m| lower.contains(m)) {
        found.unsure();
    }
}

/// What MongoDB code holds for [`mongo`].
#[derive(Debug, Default, PartialEq)]
struct MongoRead {
    /// Each `use`'s database, as the shell takes it.
    uses: Vec<String>,
    /// A field named `db` or `$db`, however it's written.
    db_field: bool,
}

/// MongoDB code read as the driver's shell parser reads it
/// (crates/drivers/mongodb/src/shell.rs; the driver crate isn't in the
/// release app): its strings (escapes decoded), regexes and comments, and
/// the `use` / `show` helpers, which take the rest of their line wherever
/// a unit can start (outside brackets, not after a `.`). `None` where a
/// string or a regex doesn't end or a `use` takes more than a name: the
/// parser refuses that script, and DBine doesn't guess what it meant.
fn mongo_read(code: &str) -> Option<MongoRead> {
    let s: Vec<char> = code.chars().collect();
    let mut out = MongoRead::default();
    let mut depth = 0usize;
    // The last character read, blank space and comments left out.
    let mut last = None;
    // The name or string just read: a `:` after it makes it a field's.
    let mut name: Option<String> = None;
    let mut i = 0;
    while let Some(&c) = s.get(i) {
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && matches!(s.get(i + 1), Some('/' | '*')) {
            i = mongo_comment_end(&s, i);
            continue;
        }
        let (next, read) = match c {
            '"' | '\'' => {
                let (text, end) = mongo_string(&s, i)?;
                (end, Some(text))
            }
            '/' => (mongo_regex_end(&s, i)?, None),
            c if c.is_alphanumeric() || c == '_' || c == '$' => {
                let mut end = i;
                while s
                    .get(end)
                    .is_some_and(|&c| c.is_alphanumeric() || c == '_' || c == '$')
                {
                    end += 1;
                }
                let w: String = s[i..end].iter().collect();
                let helper = depth == 0 && last != Some('.') && (w == "use" || w == "show");
                if let Some((arg, line_end)) = helper.then(|| mongo_helper(&s, end)).flatten() {
                    if w == "use" {
                        if arg.contains(char::is_whitespace) {
                            return None;
                        }
                        out.uses
                            .push(arg.trim_matches(|c| c == '"' || c == '\'').to_string());
                    }
                    i = line_end;
                    last = None;
                    name = None;
                    continue;
                }
                (end, Some(w))
            }
            ':' => {
                let field = name
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case("db") || n.eq_ignore_ascii_case("$db"));
                out.db_field |= field;
                (i + 1, None)
            }
            '(' | '[' | '{' => {
                depth += 1;
                (i + 1, None)
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                (i + 1, None)
            }
            _ => (i + 1, None),
        };
        name = read;
        last = s.get(next - 1).copied();
        i = next;
    }
    Some(out)
}

/// Past the `//` comment (its line break too) or the `/* */` one at `i`.
fn mongo_comment_end(s: &[char], mut i: usize) -> usize {
    if s.get(i + 1) == Some(&'/') {
        while let Some(&c) = s.get(i) {
            i += 1;
            if c == '\n' {
                break;
            }
        }
        return i;
    }
    i += 2;
    while i < s.len() && !(s[i] == '*' && s.get(i + 1) == Some(&'/')) {
        i += 1;
    }
    (i + 2).min(s.len())
}

/// The string at `i` (`"…"` or `'…'`, over lines too), decoded, and where
/// it ends; `None` when it doesn't.
fn mongo_string(s: &[char], i: usize) -> Option<(String, usize)> {
    let q = s[i];
    let mut i = i + 1;
    let mut out = String::new();
    loop {
        let c = *s.get(i)?;
        i += 1;
        match c {
            c if c == q => return Some((out, i)),
            '\\' => {
                let e = *s.get(i)?;
                i += 1;
                match e {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    '0' => out.push('\0'),
                    'u' => {
                        let hex: String = s.get(i..i + 4)?.iter().collect();
                        out.push(
                            u32::from_str_radix(&hex, 16)
                                .ok()
                                .and_then(char::from_u32)?,
                        );
                        i += 4;
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
}

/// Where the regex at `i` (`/…/flags`) ends; `None` when it doesn't.
fn mongo_regex_end(s: &[char], i: usize) -> Option<usize> {
    let mut i = i + 1;
    let mut class = false;
    loop {
        let c = *s.get(i)?;
        i += 1;
        match c {
            '\\' if i < s.len() => i += 1,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => break,
            _ => {}
        }
    }
    while s.get(i).is_some_and(char::is_ascii_alphabetic) {
        i += 1;
    }
    Some(i)
}

/// A `use` / `show` helper's argument (the rest of its line, as the shell
/// takes it) and where the line ends, from `i` just past the word; `None`
/// when it isn't one (no blank after the word, or nothing after it).
fn mongo_helper(s: &[char], i: usize) -> Option<(String, usize)> {
    if !s.get(i).is_some_and(|c| c.is_whitespace()) {
        return None;
    }
    let end = s[i..]
        .iter()
        .position(|&c| c == '\n')
        .map_or(s.len(), |n| i + n);
    let rest: String = s[i..end].iter().collect();
    let arg = rest.trim().trim_end_matches(';').trim();
    (!arg.is_empty()).then(|| (arg.to_string(), end))
}

/// Neo4j: `USE x` (also inside `CALL { … }`) and the database commands;
/// APOC runs Cypher from strings and reaches other servers.
fn cypher(code: &str, dialect: &ScriptDialect, allowed: &[String], found: &mut Found) {
    let toks = name_tokens(code, dialect);
    let words = words(code, &toks);
    let has = |name: &str| allowed.iter().any(|a| a.eq_ignore_ascii_case(name));
    for (i, w) in words.iter().enumerate() {
        let Some(w) = w.as_deref() else { continue };
        // A property (`n.database`), not a clause.
        if i > 0 && is_punct(toks.get(i - 1), ".") {
            continue;
        }
        match w {
            "use" | "database" => {
                let mut j = i + 1;
                while matches!(
                    words.get(j).and_then(|w| w.as_deref()),
                    Some("if" | "exists")
                ) {
                    j += 1;
                }
                if w == "use" && words.get(j).and_then(|w| w.as_deref()) == Some("database") {
                    j += 1;
                }
                if !is_name(toks.get(j)) {
                    continue;
                }
                if is_punct(toks.get(j + 1), "(") || is_punct(toks.get(j + 1), ".") {
                    // `USE graph.byName(…)`, a composite's constituent.
                    found.unsure();
                } else if !has(toks[j].text) {
                    found.outside(toks[j].text);
                }
            }
            "apoc" => found.unsure(),
            _ => {}
        }
    }
}

/// InfluxDB 2 (Flux): every read and write names its bucket.
fn flux(code: &str, allowed: &[String], found: &mut Found) {
    let dialect = ScriptDialect {
        slash_comments: true,
        ..ScriptDialect::generic()
    };
    let toks = name_tokens(code, &dialect);
    let words = words(code, &toks);
    for (i, w) in words.iter().enumerate() {
        let Some(w) = w.as_deref() else { continue };
        if !is_punct(toks.get(i + 1), ":") {
            continue;
        }
        match w {
            "bucket" => match toks.get(i + 2) {
                Some(v) if matches!(code.as_bytes().get(v.start), Some(b'"' | b'\'')) => {
                    let name = v.text.trim_matches(['"', '\'']);
                    if !allowed.iter().any(|a| a == name) {
                        found.outside(name);
                    }
                }
                _ => found.unsure(),
            },
            // Another organization or server, or a bucket by its id.
            "bucketid" | "org" | "orgid" | "host" | "token" => found.unsure(),
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;
