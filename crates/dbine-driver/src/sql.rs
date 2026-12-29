//! Helpers for SQL drivers: identifier quoting, `SELECT` of the first rows,
//! a `CREATE TABLE` from a column list.

use crate::model::ColumnInfo;

mod script;
mod values;
pub(crate) use script::statement_segments;
pub use script::{
    code_tokens, destructive_statements, expose_versioned, leading_keyword, name_tokens,
    split_script, strip_comments, unsafe_dml, unsafe_statements, BatchLine, NameToken,
    ScriptDefaults, ScriptDialect, ScriptMode, ScriptStatement, StatementKind, TokenKind,
    UnsafeStatement, GO_COUNT_ERROR,
};
pub use values::without_values;

/// How a dialect quotes identifiers.
///
/// It stays out of the wire (no serde): drivers and the app each pick it
/// from the dialect, so a new variant never reaches a peer that doesn't
/// know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quote {
    /// `"name"`: ANSI (PostgreSQL, SQLite, Oracle, DB2, Trino, DuckDB…).
    Double,
    /// `` `name` `` with a backtick doubled: MySQL family, Hive, Spark,
    /// Drill. A backslash in the name stays as it is.
    Backtick,
    /// `[name]`: SQL Server, Sybase.
    Bracket,
    /// `` `name` `` where a backslash escapes, as in the dialect's strings:
    /// ClickHouse and GoogleSQL (BigQuery, Spanner). A backslash goes as
    /// `\\` and a backtick as `` \` ``; doubling a backtick isn't an escape
    /// in GoogleSQL, and a name ending in a lone `\` would swallow its
    /// closing quote. [`Quote::backtick_for`] picks it from the dialect.
    BacktickBackslash,
}

impl Quote {
    /// The backtick quote of `dialect` (a `DriverInfo::dialect`):
    /// [`Quote::BacktickBackslash`] where quoted names read backslash
    /// escapes (ClickHouse, BigQuery, Spanner), else [`Quote::Backtick`].
    pub fn backtick_for(dialect: &str) -> Quote {
        if matches!(dialect, "clickhouse" | "bigquery" | "spanner") {
            Quote::BacktickBackslash
        } else {
            Quote::Backtick
        }
    }
}

/// How a dialect limits a `SELECT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// `LIMIT n` at the end.
    Limit,
    /// `SELECT TOP (n)`.
    Top,
    /// `FETCH FIRST n ROWS ONLY` (Oracle 12c+, DB2).
    FetchFirst,
}

pub fn quote_ident(q: Quote, name: &str) -> String {
    match q {
        Quote::Double => format!("\"{}\"", name.replace('"', "\"\"")),
        Quote::Backtick => format!("`{}`", name.replace('`', "``")),
        Quote::Bracket => format!("[{}]", name.replace(']', "]]")),
        Quote::BacktickBackslash => {
            format!("`{}`", name.replace('\\', "\\\\").replace('`', "\\`"))
        }
    }
}

/// [`quote_ident`] with [`Quote::BacktickBackslash`]: `` `name` `` for
/// dialects where a backslash escapes inside backticks (BigQuery, Spanner,
/// ClickHouse).
pub fn quote_ident_backslash(name: &str) -> String {
    quote_ident(Quote::BacktickBackslash, name)
}

pub fn qualified_name(q: Quote, schema: Option<&str>, name: &str) -> String {
    match schema {
        Some(s) if !s.is_empty() => format!("{}.{}", quote_ident(q, s), quote_ident(q, name)),
        _ => quote_ident(q, name),
    }
}

/// `SELECT` of the first `limit` rows of a table or view.
pub fn select_top(q: Quote, l: Limit, schema: Option<&str>, name: &str, limit: u32) -> String {
    let t = qualified_name(q, schema, name);
    match l {
        Limit::Limit => format!("SELECT *\nFROM {t}\nLIMIT {limit}"),
        Limit::Top => format!("SELECT TOP ({limit}) *\nFROM {t}"),
        Limit::FetchFirst => format!("SELECT *\nFROM {t}\nFETCH FIRST {limit} ROWS ONLY"),
    }
}

/// A plain `CREATE TABLE` from the column list, for engines that don't
/// hand one out. Keys, defaults and nullability; no indexes or foreign keys.
pub fn create_table_from_columns(
    q: Quote,
    schema: Option<&str>,
    name: &str,
    cols: &[ColumnInfo],
) -> String {
    let mut lines: Vec<String> = cols
        .iter()
        .map(|c| {
            let mut l = format!("    {} {}", quote_ident(q, &c.name), c.data_type);
            if let Some(d) = &c.default_value {
                l.push_str(&format!(" DEFAULT {d}"));
            }
            l.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
            l
        })
        .collect();
    let pk: Vec<String> = cols
        .iter()
        .filter(|c| c.primary_key)
        .map(|c| quote_ident(q, &c.name))
        .collect();
    if !pk.is_empty() {
        lines.push(format!("    PRIMARY KEY ({})", pk.join(", ")));
    }
    format!(
        "CREATE TABLE {} (\n{}\n);",
        qualified_name(q, schema, name),
        lines.join(",\n")
    )
}

/// Split a script on `;` outside quotes and comments, dropping empty
/// statements and comments. For drivers whose server takes one statement
/// per request (HTTP APIs, CQL…). The generic [`split_script`] underneath:
/// '…', "…", `…`, -- and /* */, trigger and routine bodies kept whole.
pub fn split_statements(sql: &str) -> Vec<String> {
    let d = ScriptDialect::generic();
    split_script(sql, &d)
        .into_iter()
        .filter(|s| s.kind != StatementKind::ClientCommand)
        .map(|s| strip_comments(&s.text, &d, false).trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_quoted_per_dialect() {
        assert_eq!(quote_ident(Quote::Bracket, "a]b"), "[a]]b]");
        assert_eq!(quote_ident(Quote::Backtick, "a`b"), "`a``b`");
        assert_eq!(quote_ident(Quote::Double, "a\"b"), "\"a\"\"b\"");
    }

    /// Names a remote client may send (through Bastion every name of a
    /// Session call comes from one).
    const HOSTILE: &[&str] = &[
        "a\\",
        "a`b",
        "a\\`b",
        "a\"b",
        "a]b",
        "a'b",
        "a;b",
        "a--b",
        "a\nb",
        "a*/b",
        "x\\` UNION SELECT 1 --",
    ];

    #[test]
    fn backslash_dialects_escape_the_backslash_and_the_backtick_with_one() {
        let q = |n| quote_ident(Quote::BacktickBackslash, n);
        assert_eq!(q("a\\"), "`a\\\\`");
        assert_eq!(q("a`b"), "`a\\`b`");
        assert_eq!(q("a\\`b"), "`a\\\\\\`b`");
        assert_eq!(q("x\\` UNION SELECT 1 --"), "`x\\\\\\` UNION SELECT 1 --`");
        for n in ["a\"b", "a]b", "a'b", "a;b", "a--b", "a\nb", "a*/b"] {
            assert_eq!(q(n), format!("`{n}`"));
        }
        assert_eq!(quote_ident_backslash("a\\"), q("a\\"));
        assert_eq!(
            qualified_name(Quote::BacktickBackslash, Some("d\\"), "t`"),
            "`d\\\\`.`t\\``"
        );
        assert_eq!(
            select_top(Quote::BacktickBackslash, Limit::Limit, Some("d\\"), "t", 5),
            "SELECT *\nFROM `d\\\\`.`t`\nLIMIT 5"
        );
    }

    /// Each hostile name stays one identifier where the dialect's quoted
    /// names read backslash escapes (ClickHouse, BigQuery, Spanner): the
    /// statement keeps its words, and the name's token is exactly the quoted
    /// text.
    #[test]
    fn a_hostile_name_stays_one_identifier() {
        let d = ScriptDialect {
            backslash_escapes: true,
            backtick_backslash: true,
            ..ScriptDialect::generic()
        };
        for n in HOSTILE {
            let quoted = quote_ident(Quote::BacktickBackslash, n);
            let sql = format!("SELECT * FROM {quoted} WHERE 1 = 1");
            let toks = name_tokens(&sql, &d);
            let words: Vec<&str> = toks.iter().map(|t| &sql[t.start..t.end]).collect();
            assert_eq!(
                words,
                [
                    "SELECT",
                    "*",
                    "FROM",
                    quoted.as_str(),
                    "WHERE",
                    "1",
                    "=",
                    "1"
                ],
                "{n:?}"
            );
            assert_eq!(split_script(&sql, &d).len(), 1, "{n:?}");
        }
    }

    #[test]
    fn the_backtick_of_each_dialect() {
        for d in ["clickhouse", "bigquery", "spanner"] {
            assert_eq!(Quote::backtick_for(d), Quote::BacktickBackslash, "{d}");
        }
        for d in [
            "mysql",
            "hive",
            "sparksql",
            "databricks",
            "drill",
            "tdengine",
        ] {
            assert_eq!(Quote::backtick_for(d), Quote::Backtick, "{d}");
        }
    }

    /// `Quote` never crosses the wire (DriverInfo, the driver manifest, the
    /// plugin protocol): it has no serde implementation, so a variant added
    /// to it can't reach an older app or host that doesn't know it. This
    /// stops compiling if one is derived: both impls of `NotOnTheWire` then
    /// apply and the call is ambiguous.
    #[test]
    fn quote_never_crosses_the_wire() {
        trait NotOnTheWire<A> {
            fn check() {}
        }
        impl<T: ?Sized> NotOnTheWire<()> for T {}
        struct Serializes;
        impl<T: ?Sized + serde::Serialize> NotOnTheWire<Serializes> for T {}
        struct Deserializes;
        impl<T: serde::de::DeserializeOwned> NotOnTheWire<Deserializes> for T {}
        <Quote as NotOnTheWire<_>>::check();
    }

    #[test]
    fn select_top_per_dialect() {
        assert_eq!(
            select_top(Quote::Bracket, Limit::Top, Some("dbo"), "t", 10),
            "SELECT TOP (10) *\nFROM [dbo].[t]"
        );
        assert_eq!(
            select_top(Quote::Double, Limit::Limit, None, "t", 10),
            "SELECT *\nFROM \"t\"\nLIMIT 10"
        );
    }

    #[test]
    fn create_table_quotes_backslash_names_with_one() {
        let c = ColumnInfo {
            name: "c\\".into(),
            data_type: "Int32".into(),
            nullable: false,
            primary_key: true,
            auto_increment: false,
            default_value: None,
        };
        assert_eq!(
            create_table_from_columns(Quote::BacktickBackslash, Some("d"), "t`", &[c]),
            "CREATE TABLE `d`.`t\\`` (\n    `c\\\\` Int32 NOT NULL,\n    PRIMARY KEY (`c\\\\`)\n);"
        );
    }

    #[test]
    fn statements_split_outside_quotes_and_comments() {
        let s = split_statements("select ';' ; -- x;\nselect 2; /* ; */ ;");
        assert_eq!(s, vec!["select ';'", "select 2"]);
    }
}
