//! "Verificar sintaxis" (`Session::check_syntax`) for SQLite, and for
//! libSQL, which speaks its SQL: what is prepared and what a syntax error
//! is.

use dbine_driver::ScriptError;

/// What the check prepares: queries and DML. DDL is never sent, nor a
/// PRAGMA: some act while they're prepared (a flag pragma such as
/// `recursive_triggers` is set then, not when stepped).
pub const CHECKED: &[&str] = &[
    "select", "with", "insert", "update", "delete", "replace", "values",
];

/// A syntax error, as SQLite words it.
pub fn is_syntax(e: &ScriptError) -> bool {
    e.message.contains("syntax error")
        || e.message.starts_with("incomplete input")
        || e.message.starts_with("unrecognized token")
}
