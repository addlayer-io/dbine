//! Which statements only read the server's own catalog: what DBine asks to
//! fill its explorer and its Monitor, and what other tools ask for the same.
//! The engines don't say who sent a statement, and some drop its comments,
//! so it's told by what it reads. When in doubt it isn't one: a statement of
//! the user's must never be missing from the costly queries.

use dbine_driver::sql::{name_tokens, NameToken, ScriptDialect, TokenKind};
use std::collections::HashSet;

/// Whether every table `text` reads is the engine's catalog. `family` is the
/// driver's dialect name ([`dbine_driver::DriverInfo::dialect`]).
pub fn only_catalog(text: &str, family: &str, dialect: &ScriptDialect) -> bool {
    let mut text = text.trim_start();
    // SQL Server keeps the parameters before the statement: `(@a int)SELECT …`.
    if text.starts_with("(@") {
        match end_of_group(text) {
            Some(end) => text = text[end..].trim_start(),
            None => return false,
        }
    }
    let toks: Vec<Tok> = name_tokens(text, dialect)
        .iter()
        .map(|t| Tok::of(t, text))
        .collect();
    let Some(first) = toks.first() else {
        return false;
    };
    if first.is("show") || (first.is("set") && !toks.iter().any(|t| t.is("select"))) {
        return true;
    }
    if !first.is("select") && !first.is("with") {
        return false;
    }
    // A write inside a WITH, or a SELECT that makes a table.
    if toks.iter().any(|t| {
        ["insert", "update", "delete", "merge", "into"]
            .iter()
            .any(|w| t.is(w))
    }) {
        return false;
    }
    let ctes = ctes(&toks);
    let mut seen = false;
    // Whether each open parenthesis holds a query: `extract(day FROM x)`
    // reads no table.
    let mut query = vec![true];
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        if t.punct('(') {
            query.push(
                toks.get(i + 1)
                    .is_some_and(|n| n.is("select") || n.is("with") || n.punct('(')),
            );
        } else if t.punct(')') && query.len() > 1 {
            query.pop();
        }
        let from =
            t.is("from") && query.last() == Some(&true) && !(i > 0 && toks[i - 1].is("distinct"));
        if !from && !t.is("join") && !t.is("apply") {
            i += 1;
            continue;
        }
        i += 1;
        // The tables of a FROM, separated by commas.
        loop {
            while toks.get(i).is_some_and(|t| t.is("lateral") || t.is("only")) {
                i += 1;
            }
            let Some(name) = toks.get(i).filter(|t| t.name) else {
                // A subquery, whose own FROM is looked at on its turn.
                break;
            };
            let mut path = vec![name.text.clone()];
            i += 1;
            while toks.get(i).is_some_and(|t| t.punct('.')) {
                match toks.get(i + 1) {
                    Some(n) if n.name => {
                        path.push(n.text.clone());
                        i += 2;
                    }
                    // `master..sysprocesses`
                    Some(n) if n.punct('.') => i += 1,
                    _ => return false,
                }
            }
            let call = toks.get(i).is_some_and(|t| t.punct('('));
            if is_catalog(&path, family) {
                seen = true;
            } else if !(path.len() == 1 && (call || ctes.contains(&path[0]))) {
                return false;
            }
            if call {
                match close(&toks, i) {
                    // Its arguments may hold a query.
                    Some(end) if !toks[i..end].iter().any(|t| t.is("select")) => i = end,
                    _ => return false,
                }
            }
            // Its alias, with its columns or without.
            if toks.get(i).is_some_and(|t| t.is("as")) {
                i += 1;
            }
            if toks.get(i).is_some_and(|t| t.name && !t.is_clause()) {
                i += 1;
                if toks.get(i).is_some_and(|t| t.punct('(')) {
                    match close(&toks, i) {
                        Some(end) => i = end,
                        None => return false,
                    }
                }
            }
            if !toks.get(i).is_some_and(|t| t.punct(',')) {
                break;
            }
            i += 1;
        }
    }
    // Without a table: `SELECT pg_get_viewdef($1)`, `SELECT @@version`.
    seen || (!toks.iter().any(|t| t.is("from")) && asks_server(&toks, family))
}

struct Tok {
    text: String,
    name: bool,
    quoted: bool,
}

impl Tok {
    fn of(t: &NameToken<'_>, sql: &str) -> Self {
        let raw = &sql[t.start..t.end];
        Tok {
            text: raw
                .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'))
                .to_lowercase(),
            name: t.kind == TokenKind::Name,
            quoted: raw.starts_with(['"', '`', '[']),
        }
    }

    fn is(&self, word: &str) -> bool {
        self.name && !self.quoted && self.text == word
    }

    fn punct(&self, c: char) -> bool {
        !self.name && self.text.len() == 1 && self.text.starts_with(c)
    }

    /// What can follow a table and isn't its alias.
    fn is_clause(&self) -> bool {
        const CLAUSES: &[&str] = &[
            "where",
            "join",
            "inner",
            "left",
            "right",
            "full",
            "cross",
            "outer",
            "natural",
            "on",
            "using",
            "group",
            "order",
            "having",
            "limit",
            "offset",
            "fetch",
            "union",
            "except",
            "intersect",
            "minus",
            "window",
            "for",
            "with",
            "option",
            "qualify",
            "tablesample",
            "straight_join",
            "start",
            "connect",
        ];
        CLAUSES.iter().any(|w| self.is(w))
    }
}

/// Past the group that opens at the start of `text`.
fn end_of_group(text: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Past the parenthesis that closes the one at `open`.
fn close(toks: &[Tok], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, t) in toks.iter().enumerate().skip(open) {
        if t.punct('(') {
            depth += 1;
        } else if t.punct(')') {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
    }
    None
}

/// The names a WITH gives: `x AS (`, `x (a, b) AS (`, `x AS MATERIALIZED (`.
fn ctes(toks: &[Tok]) -> HashSet<String> {
    let mut out = HashSet::new();
    if !toks.iter().any(|t| t.is("with")) {
        return out;
    }
    for i in 1..toks.len() {
        let before = &toks[i - 1];
        if !toks[i].name || !(before.is("with") || before.is("recursive") || before.punct(',')) {
            continue;
        }
        let mut j = i + 1;
        if toks.get(j).is_some_and(|t| t.punct('(')) {
            match close(toks, j) {
                Some(end) => j = end,
                None => continue,
            }
        }
        if !toks.get(j).is_some_and(|t| t.is("as")) {
            continue;
        }
        j += 1;
        while toks
            .get(j)
            .is_some_and(|t| t.is("not") || t.is("materialized"))
        {
            j += 1;
        }
        if toks.get(j).is_some_and(|t| t.punct('(')) {
            out.insert(toks[i].text.clone());
        }
    }
    out
}

fn is_catalog(path: &[String], family: &str) -> bool {
    let (name, schemas) = path.split_last().expect("a name has a part");
    let own: &[&str] = match family {
        "postgres" => &["pg_catalog", "crdb_internal", "mz_catalog", "mz_internal"],
        "mysql" => &["performance_schema", "mysql", "sys", "__internal_schema"],
        "mssql" => &["sys", "msdb"],
        "oracle" => &["sys"],
        _ => &["sys", "system", "syscat", "sysibm", "sysibmadm", "sysproc"],
    };
    // An extension's view, in the schema it was created in.
    if family == "postgres" && name.starts_with("pg_stat_statements") {
        return true;
    }
    if !schemas.is_empty() {
        return schemas
            .iter()
            .any(|s| s == "information_schema" || own.contains(&s.as_str()));
    }
    match family {
        "postgres" => name.starts_with("pg_") || name.starts_with("svv_"),
        "oracle" => {
            name == "dual"
                || name.starts_with("v$")
                || name.starts_with("gv$")
                || ["dba_", "all_", "user_"].iter().any(|p| {
                    name.strip_prefix(p)
                        .is_some_and(|rest| ORACLE_VIEWS.contains(&rest))
                })
        }
        _ => false,
    }
}

/// The dictionary's views after `DBA_`, `ALL_` or `USER_`: a table of the
/// user's can start the same way (`user_orders`).
const ORACLE_VIEWS: &[&str] = &[
    "arguments",
    "col_comments",
    "cons_columns",
    "constraints",
    "data_files",
    "db_links",
    "dependencies",
    "directories",
    "errors",
    "free_space",
    "ind_columns",
    "ind_expressions",
    "ind_statistics",
    "indexes",
    "mviews",
    "objects",
    "part_tables",
    "procedures",
    "role_privs",
    "roles",
    "scheduler_jobs",
    "scheduler_job_run_details",
    "segments",
    "sequences",
    "source",
    "synonyms",
    "sys_privs",
    "tab_cols",
    "tab_columns",
    "tab_comments",
    "tab_identity_cols",
    "tab_partitions",
    "tab_privs",
    "tab_statistics",
    "tables",
    "tablespaces",
    "triggers",
    "types",
    "users",
    "views",
];

/// A question to the server that names no table.
fn asks_server(toks: &[Tok], family: &str) -> bool {
    match family {
        "postgres" => toks
            .iter()
            .any(|t| t.name && (t.text.starts_with("pg_get_") || t.text == "set_config")),
        "mysql" | "mssql" => {
            toks.iter().any(|t| t.text.starts_with("@@"))
                || toks.windows(2).any(|w| w[0].punct('@') && w[1].punct('@'))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pg(sql: &str) -> bool {
        only_catalog(sql, "postgres", &ScriptDialect::postgres())
    }
    fn my(sql: &str) -> bool {
        only_catalog(sql, "mysql", &ScriptDialect::mysql())
    }
    fn ms(sql: &str) -> bool {
        only_catalog(sql, "mssql", &ScriptDialect::tsql())
    }
    fn ora(sql: &str) -> bool {
        only_catalog(sql, "oracle", &ScriptDialect::oracle())
    }

    #[test]
    fn what_dbine_asks_the_catalog() {
        assert!(pg("WITH tbl AS (SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace) SELECT * FROM tbl t, pg_catalog.pg_index i"));
        assert!(pg("SELECT pg_get_viewdef($1::regclass, $2)"));
        assert!(pg("SELECT x.what FROM ( SELECT p.proname FROM pg_catalog.pg_proc p, unnest(p.proargtypes) AS u(a) ) x"));
        assert!(pg(
            "SELECT extract($1 FROM now()) FROM pg_stat_activity WHERE a IS DISTINCT FROM b"
        ));
        assert!(my(
            "SELECT `TABLE_NAME` FROM `information_schema` . `TABLES` WHERE `TABLE_SCHEMA` = ?"
        ));
        assert!(pg("SELECT count(*) FROM \"public\".pg_stat_statements"));
        assert!(pg("SELECT pg_catalog.set_config($1, $2, $3)"));
        assert!(pg("SET LOCAL search_path TO pg_catalog"));
        assert!(my("SHOW CREATE TABLE `ventas`"));
        assert!(my("SELECT @@SESSION . `sql_mode`"));
        assert!(ms("(@db nvarchar(128), @n decimal(5,2))SELECT s.name FROM sys.objects o JOIN [sys].[schemas] s ON 1 = 1 CROSS APPLY sys.dm_exec_sql_text(o.h) AS t"));
        assert!(ms("SELECT name FROM msdb.dbo.sysjobs"));
        assert!(ora(
            "SELECT owner FROM all_tables t, v$session s WHERE 1 = :1"
        ));
    }

    #[test]
    fn what_reads_a_table_of_the_users_stays() {
        for sql in [
            "SELECT * FROM pedidos",
            "SELECT 1",
            "SELECT pg_sleep($1)",
            "SELECT * FROM pg_class, pedidos",
            "SELECT * FROM pg_class c JOIN ventas.pedidos p ON true",
            "SELECT * FROM pg_class WHERE oid IN (SELECT id FROM pedidos)",
            "WITH x AS (SELECT * FROM pedidos) SELECT * FROM x, pg_class",
            "WITH x AS (DELETE FROM pedidos RETURNING *) SELECT * FROM pg_class",
            "SELECT * INTO copia FROM pg_class",
            "SELECT * FROM generate_series(1, 5)",
            "SELECT * FROM mi_funcion((SELECT max(id) FROM pedidos)), pg_class",
            "SET x = (SELECT max(id) FROM pedidos)",
            "FETCH 5001 FROM dbine_cap",
            "INSERT INTO t SELECT * FROM pg_class",
            "SELECT extract(day FROM creado) FROM pedidos",
            "",
        ] {
            assert!(!pg(sql), "{sql}");
        }
        assert!(!my("SELECT * FROM `ventas` . `sys`"));
        assert!(!ms("SELECT * FROM #temp"));
        assert!(!ms("SELECT * FROM dbo.sysconfig"));
        assert!(!ora("SELECT * FROM user_orders"));
    }
}
