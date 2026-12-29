//! A statement's text without its values: what to show of other users'
//! statements where the engine keeps them as they were written.

use super::{name_tokens, ScriptDialect, TokenKind};

/// `sql` with each string and number as `?`, a list of them as one, the
/// comments out and the spaces collapsed. Two runs that only differ in their
/// values give the same text. A parameter (`$1`) stays where the dialect has
/// them, and a password goes even where the engine takes it as a name.
pub fn without_values(sql: &str, dialect: &ScriptDialect) -> String {
    let mut out = String::with_capacity(sql.len().min(4096));
    let mut end = 0;
    let (mut before_last, mut last) = ("", "");
    for t in name_tokens(sql, dialect) {
        let raw = &sql[t.start..t.end];
        let value = match t.kind {
            TokenKind::String => true,
            // A number is a word that starts with a digit.
            TokenKind::Name if raw.starts_with(|c: char| c.is_ascii_digit()) => {
                !(dialect.dollar_quotes && last == "$" && t.start == end)
            }
            TokenKind::Name => is_money(raw, dialect) || is_password(before_last, last, raw),
            TokenKind::Punct => false,
        };
        (before_last, last) = (last, raw);
        let gap = t.start > end && !out.is_empty();
        end = t.end;
        if !value {
            if gap {
                out.push(' ');
            }
            out.push_str(raw);
            continue;
        }
        // `1.5` and `'a' 'b'` are one value, and so is the list `1, 2`.
        if let Some(before) = out
            .trim_end()
            .strip_suffix(['.', ','])
            .map(str::trim_end)
            .or(Some(out.trim_end()))
            .filter(|b| b.ends_with('?'))
        {
            out.truncate(before.len());
            continue;
        }
        if gap {
            out.push(' ');
        }
        out.push('?');
    }
    // The rows of a VALUES.
    for rows in ["(?), (?)", "(?),(?)"] {
        while out.contains(rows) {
            out = out.replace(rows, "(?)");
        }
    }
    out
}

/// Transact-SQL's `$5`.
fn is_money(raw: &str, dialect: &ScriptDialect) -> bool {
    dialect.bracket_idents
        && !dialect.dollar_quotes
        && raw
            .strip_prefix('$')
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether a name is the password of the statement: `IDENTIFIED BY secret`,
/// `PASSWORD "secret"`, `PASSWORD = "secret"`.
fn is_password(before_last: &str, last: &str, raw: &str) -> bool {
    let is = |t: &str, word: &str| t.eq_ignore_ascii_case(word);
    (is(before_last, "IDENTIFIED") && is(last, "BY"))
        || (raw.starts_with(['"', '`'])
            && (is(last, "PASSWORD") || (last == "=" && is(before_last, "PASSWORD"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generic(sql: &str) -> String {
        without_values(sql, &ScriptDialect::generic())
    }

    #[test]
    fn values_go_and_names_stay() {
        assert_eq!(
            generic("SELECT t1.a, \"col 2\"\n FROM t1 -- ana's 5\n WHERE a = 'o''b' AND b>=1.5 /* 7 */ LIMIT 10"),
            "SELECT t1.a, \"col 2\" FROM t1 WHERE a = ? AND b>=? LIMIT ?"
        );
    }

    #[test]
    fn a_list_of_any_length_reads_the_same() {
        let one = generic("SELECT 1 FROM t WHERE a IN (1)");
        assert_eq!(one, "SELECT ? FROM t WHERE a IN (?)");
        assert_eq!(one, generic("SELECT 2 FROM t WHERE a IN (1, 22,\n 'x')"));
        assert_eq!(
            generic("INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')"),
            "INSERT INTO t VALUES (?)"
        );
    }

    #[test]
    fn an_apostrophe_in_a_comment_leaves_no_value_in() {
        for d in [
            ScriptDialect::tsql(),
            ScriptDialect::postgres(),
            ScriptDialect::generic(),
        ] {
            assert_eq!(
                without_values(
                    "SELECT a -- ana's\nFROM t /* it's */ WHERE b = 'secret'",
                    &d
                ),
                "SELECT a FROM t WHERE b = ?"
            );
        }
        assert_eq!(
            without_values(
                "SELECT [o'c 1] FROM t2 WHERE n = N'O''Hara 5' AND x > 1.5e3 AND y = @p1",
                &ScriptDialect::tsql()
            ),
            "SELECT [o'c 1] FROM t2 WHERE n = N? AND x > ? AND y = @p1"
        );
    }

    #[test]
    fn parameters_stay_and_passwords_go() {
        let pg = |sql| without_values(sql, &ScriptDialect::postgres());
        assert_eq!(
            pg("SELECT a FROM t WHERE b = $1 AND c = $12 LIMIT 5"),
            "SELECT a FROM t WHERE b = $1 AND c = $12 LIMIT ?"
        );
        assert_eq!(
            pg("CREATE ROLE ana PASSWORD 'secret'"),
            "CREATE ROLE ana PASSWORD ?"
        );
        assert_eq!(
            generic("CREATE USER ana IDENTIFIED BY secret QUOTA 5 ON users"),
            "CREATE USER ana IDENTIFIED BY ? QUOTA ? ON users"
        );
        assert_eq!(
            generic("ALTER USER ana identified by \"secret\""),
            "ALTER USER ana identified by ?"
        );
        assert_eq!(
            generic("ALTER USER ana WITH (PASSWORD = \"secret\")"),
            "ALTER USER ana WITH (PASSWORD = ?)"
        );
        // Money, not a parameter.
        assert_eq!(
            without_values("SELECT $5.20, a FROM t", &ScriptDialect::tsql()),
            "SELECT ?, a FROM t"
        );
    }

    #[test]
    fn a_text_cut_inside_a_string_shows_none_of_it() {
        assert_eq!(
            generic("SELECT a FROM t WHERE b = 'secre"),
            "SELECT a FROM t WHERE b = ?"
        );
    }

    #[test]
    fn the_dialects_own_strings_are_values_too() {
        let mysql = without_values(r#"SELECT "it\"s" FROM `t 1`"#, &ScriptDialect::mysql());
        assert_eq!(mysql, "SELECT ? FROM `t 1`");
        let triple = ScriptDialect {
            backslash_escapes: true,
            triple_quotes: true,
            ..ScriptDialect::generic()
        };
        assert_eq!(
            without_values("SELECT '''it's secret''' AS x", &triple),
            "SELECT ? AS x"
        );
    }
}
