//! How a script leaves the session's `sql_mode`, as far as reading a script
//! goes (`NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES`). The session reads the mode
//! once when it connects and then follows the user's statements from their
//! text, without asking the server again: a `SELECT @@sql_mode` on the
//! user's connection would reset what the user's next statement reads
//! (`FOUND_ROWS()`, `ROW_COUNT()`, the warnings).
//!
//! `SET NAMES` and `SET CHARACTER SET` don't change `sql_mode`. DBine
//! connects with `utf8mb4`, whose multibyte characters never hold a `\`
//! byte; a read-only session refuses `SET` altogether.

use dbine_driver::sql::{name_tokens, split_script, ScriptDialect, StatementKind, TokenKind};

/// What a script does to the session's string modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModeChange {
    /// Nothing: no statement sets the session's `sql_mode`.
    Keeps,
    /// Sets it to a literal value: (`NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES`).
    To(bool, bool),
    /// Sets it, or may, in a way the text can't tell (an expression, a
    /// variable, `DEFAULT`, a prepared statement, a routine body): the
    /// session reads it again when it next needs it.
    Unknown,
}

/// The string modes a `sql_mode` value turns on: (`NO_BACKSLASH_ESCAPES`,
/// `ANSI_QUOTES`). The combination modes that include `ANSI_QUOTES` count
/// (`ANSI`, and the ones older servers and MariaDB keep); none includes
/// `NO_BACKSLASH_ESCAPES`.
pub(crate) fn string_modes(value: &str) -> (bool, bool) {
    let mut modes = (false, false);
    for m in value.split(',').map(|m| m.trim().to_ascii_uppercase()) {
        match m.as_str() {
            "NO_BACKSLASH_ESCAPES" => modes.0 = true,
            "ANSI_QUOTES" | "ANSI" | "DB2" | "MAXDB" | "MSSQL" | "ORACLE" | "POSTGRESQL" => {
                modes.1 = true
            }
            _ => {}
        }
    }
    modes
}

/// What `sql`, read with `d` (the session's reading before it ran), does
/// to the session's `sql_mode`. Statement by statement; the last one that
/// sets it decides, and one the text can't tell makes it [`ModeChange::Unknown`].
pub(crate) fn change(sql: &str, d: &ScriptDialect) -> ModeChange {
    if !sql.to_ascii_lowercase().contains("sql_mode") {
        return ModeChange::Keeps;
    }
    let mut out = ModeChange::Keeps;
    for u in split_script(sql, d) {
        if u.kind == StatementKind::ClientCommand
            || !u.text.to_ascii_lowercase().contains("sql_mode")
        {
            continue;
        }
        match statement_change(&u.text, d) {
            ModeChange::Keeps => {}
            c => out = c,
        }
    }
    out
}

fn statement_change(stmt: &str, d: &ScriptDialect) -> ModeChange {
    let toks = name_tokens(stmt, d);
    let word = |i: usize| {
        toks.get(i)
            .filter(|t| t.kind == TokenKind::Name)
            .map(|t| t.text.to_ascii_lowercase())
    };
    match word(0).as_deref() {
        Some("set") => {}
        // Reads it: `SELECT @@sql_mode`, `SHOW VARIABLES LIKE 'sql_mode'`.
        Some("select" | "show" | "with" | "explain" | "describe" | "desc") => {
            return ModeChange::Keeps
        }
        // A PREPARE or a routine that sets it later, or anything else.
        _ => return ModeChange::Unknown,
    }
    // `SET STATEMENT sql_mode = … FOR …` (MariaDB): that statement only.
    if word(1).as_deref() == Some("statement") {
        return ModeChange::Keeps;
    }
    let mut out = ModeChange::Keeps;
    let mut i = 1;
    while i < toks.len() {
        // One assignment: up to a comma outside parentheses.
        let start = i;
        let mut depth = 0i32;
        while i < toks.len() {
            let t = &toks[i];
            if t.kind == TokenKind::Punct {
                match t.text {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    "," if depth == 0 => break,
                    _ => {}
                }
            }
            i += 1;
        }
        let part = &toks[start..i];
        i += 1;
        let Some(eq) = part
            .iter()
            .position(|t| t.kind == TokenKind::Punct && t.text == "=")
        else {
            continue;
        };
        let target = &part[..eq];
        // `:=` leaves a `:` before the `=`.
        let target = match target.last() {
            Some(t) if t.kind == TokenKind::Punct && t.text == ":" => &target[..target.len() - 1],
            _ => target,
        };
        // `@@sql_mode`, `@@SESSION.sql_mode`: the `@`s off, however the
        // scanner cut them.
        let names: Vec<String> = target
            .iter()
            .filter(|t| t.kind == TokenKind::Name)
            .map(|t| t.text.trim_start_matches('@').to_ascii_lowercase())
            .collect();
        if names.last().map(String::as_str) != Some("sql_mode") {
            continue;
        }
        // `@sql_mode` is a user variable; `@@sql_mode` the session's.
        let ats = target
            .iter()
            .flat_map(|t| t.text.chars())
            .take_while(|&c| c == '@')
            .count();
        if ats == 1 {
            continue;
        }
        // Another scope than the session's.
        if names[..names.len() - 1]
            .iter()
            .any(|n| matches!(n.as_str(), "global" | "persist" | "persist_only"))
        {
            continue;
        }
        let value = &part[eq + 1..];
        out = match value {
            [v] if v.kind == TokenKind::String => match literal(v.text) {
                Some(text) => {
                    let (nbe, ansi) = string_modes(text);
                    ModeChange::To(nbe, ansi)
                }
                None => ModeChange::Unknown,
            },
            _ => ModeChange::Unknown,
        };
    }
    out
}

/// The text of a quoted value with nothing to unescape (mode names have no
/// quote or backslash), else `None`.
fn literal(quoted: &str) -> Option<&str> {
    let q = quoted.chars().next()?;
    if !matches!(q, '\'' | '"') {
        return None;
    }
    let inner = quoted.strip_prefix(q)?.strip_suffix(q)?;
    (!inner.contains(q) && !inner.contains('\\')).then_some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Variant;

    fn d(nbe: bool, ansi: bool) -> ScriptDialect {
        crate::script_dialect_with(Variant::MySql, nbe, ansi)
    }

    #[test]
    fn literal_settings_are_followed_without_asking_the_server() {
        let plain = d(false, false);
        for (sql, want) in [
            (
                "SELECT SQL_CALC_FOUND_ROWS * FROM t LIMIT 1",
                ModeChange::Keeps,
            ),
            ("SELECT @@sql_mode", ModeChange::Keeps),
            ("SHOW VARIABLES LIKE 'sql_mode'", ModeChange::Keeps),
            ("SET NAMES utf8mb4", ModeChange::Keeps),
            ("SET @sql_mode = 'ANSI_QUOTES'", ModeChange::Keeps),
            ("SET GLOBAL sql_mode = 'ANSI_QUOTES'", ModeChange::Keeps),
            ("SET @@GLOBAL.sql_mode = 'ANSI_QUOTES'", ModeChange::Keeps),
            ("SET PERSIST sql_mode = 'ANSI_QUOTES'", ModeChange::Keeps),
            (
                "SET STATEMENT sql_mode = 'NO_BACKSLASH_ESCAPES' FOR SELECT 1",
                ModeChange::Keeps,
            ),
            ("SET sql_mode = ''", ModeChange::To(false, false)),
            (
                "set session sql_mode = 'strict_trans_tables,no_backslash_escapes'",
                ModeChange::To(true, false),
            ),
            ("SET @@sql_mode = 'ANSI'", ModeChange::To(false, true)),
            (
                "SET @@SESSION.sql_mode := \"ANSI_QUOTES\"",
                ModeChange::To(false, true),
            ),
            ("SET LOCAL sql_mode = 'ORACLE'", ModeChange::To(false, true)),
            (
                "SET autocommit = 0, sql_mode = 'NO_BACKSLASH_ESCAPES', @x = 1",
                ModeChange::To(true, false),
            ),
            // The last one decides.
            (
                "SET sql_mode = 'ANSI_QUOTES'; SELECT 1; SET sql_mode = ''",
                ModeChange::To(false, false),
            ),
            // What the text can't tell.
            ("SET sql_mode = DEFAULT", ModeChange::Unknown),
            ("SET sql_mode = @saved", ModeChange::Unknown),
            (
                "SET sql_mode = CONCAT(@@sql_mode, ',ANSI_QUOTES')",
                ModeChange::Unknown,
            ),
            ("SET sql_mode = 4", ModeChange::Unknown),
            (
                "PREPARE s FROM 'SET sql_mode = ''ANSI_QUOTES'''",
                ModeChange::Unknown,
            ),
            (
                "SET sql_mode = 'ANSI_QUOTES'; SET sql_mode = @x",
                ModeChange::Unknown,
            ),
        ] {
            assert_eq!(change(sql, &plain), want, "{sql}");
        }
        // Under ANSI_QUOTES "…" is a name, not a value the text can tell.
        assert_eq!(
            change("SET sql_mode = \"\"", &d(false, true)),
            ModeChange::Unknown
        );
    }

    #[test]
    fn the_servers_list_reads_both_modes() {
        assert_eq!(string_modes(""), (false, false));
        assert_eq!(
            string_modes("STRICT_TRANS_TABLES,NO_BACKSLASH_ESCAPES"),
            (true, false)
        );
        assert_eq!(
            string_modes("REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ANSI"),
            (false, true)
        );
        assert_eq!(
            string_modes("ansi_quotes,no_backslash_escapes"),
            (true, true)
        );
    }
}
