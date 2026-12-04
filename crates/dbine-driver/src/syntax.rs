//! "Verificar sintaxis" ([`crate::Session::check_syntax`]): the server
//! parses a text without running any of it, and each statement it rejects
//! comes back as a [`SyntaxIssue`] of a [`SyntaxReport`], which also lists
//! the statements it parsed. How each engine parses without running
//! is in docs/engine-support.md, "Syntax check".

use crate::error::{Error, Result};
use crate::model::ScriptError;
use crate::sql::{leading_keyword, ScriptDialect, ScriptStatement, StatementKind};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// A statement the server's parser rejected (`Session::check_syntax`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxIssue {
    /// The unit's position in `Driver::split_script(sql)`.
    pub statement_index: usize,
    /// Byte offset of the error in that unit's `text`, when the engine says
    /// where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    /// The engine's message, as it gave it.
    pub message: String,
}

/// What [`crate::Session::check_syntax`] answers: the statements the
/// server's parser rejected, and which units it really parsed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxReport {
    pub issues: Vec<SyntaxIssue>,
    /// The positions in `Driver::split_script(sql)` of the units the server
    /// parsed, in order. The others weren't sent: DDL where parsing could
    /// run it, a parse-mode switch, a client command, a block. Empty from a
    /// host older than this field: unknown, so none reads as verified.
    #[serde(default)]
    pub checked: Vec<usize>,
    /// Units the check left out on purpose, each with why: the app shows
    /// them as not verified with that reason. Empty from a host older than
    /// this field.
    #[serde(default)]
    pub skipped: Vec<SkippedUnit>,
}

/// A unit the check didn't send, and why ("no se verificó: …").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedUnit {
    /// The unit's position in `Driver::split_script(sql)`.
    pub statement_index: usize,
    /// Why, in Spanish like every backend message (the app translates it).
    pub reason: String,
}

impl SyntaxReport {
    /// Unit `index` was parsed; `issue` is what the parse found
    /// ([`issue_from`]'s answer).
    pub fn parsed(&mut self, index: usize, issue: Option<SyntaxIssue>) {
        self.checked.push(index);
        self.issues.extend(issue);
    }

    /// Unit `index` isn't sent, for `reason`.
    pub fn skip(&mut self, index: usize, reason: impl Into<String>) {
        self.skipped.push(SkippedUnit {
            statement_index: index,
            reason: reason.into(),
        });
    }

    /// Whether unit `index` may still be sent; past `deadline` it's skipped
    /// for time instead (and so is every later one).
    pub fn in_time(&mut self, deadline: Deadline, index: usize) -> bool {
        if deadline.passed() {
            self.skip(index, OUT_OF_TIME);
            return false;
        }
        true
    }
}

/// How long a check keeps sending statements, one round trip each. The
/// ones left when it runs out come back skipped for time, so a slow link
/// gives the statements checked so far instead of a failed check.
pub const TIME_BUDGET: Duration = Duration::from_secs(30);

/// The reason of a statement left out because [`TIME_BUDGET`] ran out.
pub const OUT_OF_TIME: &str = "se acabó el tiempo de la verificación";

/// When a check stops sending statements ([`SyntaxReport::in_time`]).
#[derive(Debug, Clone, Copy)]
pub struct Deadline(Instant);

impl Deadline {
    /// [`TIME_BUDGET`] from now: where every driver's check starts.
    pub fn start() -> Self {
        Self::after(TIME_BUDGET)
    }

    pub fn after(budget: Duration) -> Self {
        Self(Instant::now() + budget)
    }

    pub fn passed(self) -> bool {
        Instant::now() >= self.0
    }
}

/// The statements engines parse without running when they only prepare or
/// plan them: queries and DML. DDL is left to the local parser (on some
/// engines, parsing DDL runs it).
pub const READS_AND_DML: &[&str] = &["select", "with", "insert", "update", "delete", "merge"];

/// The `Sql`/`Batch` units whose `leading_keyword` is in `keywords` (empty:
/// any), with their index.
pub fn units_to_check<'a>(
    units: &'a [ScriptStatement],
    dialect: &ScriptDialect,
    keywords: &[&str],
) -> Vec<(usize, &'a ScriptStatement)> {
    units
        .iter()
        .enumerate()
        .filter(|(_, u)| matches!(u.kind, StatementKind::Sql | StatementKind::Batch))
        .filter(|(_, u)| {
            keywords.is_empty()
                || leading_keyword(&u.text, dialect).is_some_and(|k| keywords.contains(&k.as_str()))
        })
        .collect()
}

/// What a failed check of unit `index` (whose text is `text`, sent after
/// `prefix` bytes of the driver's own) gives: `Ok(Some)` for a syntax error
/// (`is_syntax`), `Ok(None)` for another statement error (`Statement`, or
/// `Query` read as `ScriptError::new(msg)`: an unknown name, a permission),
/// `Err` for anything else (the connection, a cancel). The offset moves back
/// by `prefix` and is dropped when it falls outside `text`; without one,
/// `line` (1-based, of the sent text) gives the start of that line.
pub fn issue_from(
    index: usize,
    text: &str,
    prefix: usize,
    err: Error,
    is_syntax: impl Fn(&ScriptError) -> bool,
) -> Result<Option<SyntaxIssue>> {
    let e = match err {
        Error::Statement(e) => *e,
        Error::Query(msg) => ScriptError::new(msg),
        other => return Err(other),
    };
    if !is_syntax(&e) {
        return Ok(None);
    }
    let offset = match e.offset {
        Some(at) => at.checked_sub(prefix).filter(|&at| at <= text.len()),
        None => e.line.and_then(|l| line_start(text, l)),
    };
    Ok(Some(SyntaxIssue {
        statement_index: index,
        offset,
        message: e.message,
    }))
}

/// Byte offset where 1-based `line` of `text` starts.
fn line_start(text: &str, line: u32) -> Option<usize> {
    if line == 0 {
        return None;
    }
    if line == 1 {
        return Some(0);
    }
    text.match_indices('\n')
        .nth(line as usize - 2)
        .map(|(at, _)| at + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::split_script;

    #[test]
    fn units_to_check_keeps_the_asked_statements() {
        let g = ScriptDialect::generic();
        let u = split_script(
            "select 1;\ncreate table t (x int);\n-- nota\nupdate t set x = 1",
            &g,
        );
        let idx = |k: &[&str]| {
            units_to_check(&u, &g, k)
                .iter()
                .map(|(i, _)| *i)
                .collect::<Vec<_>>()
        };
        assert_eq!(idx(READS_AND_DML), [0, 2]);
        assert_eq!(idx(&[]), [0, 1, 2]);
    }

    #[test]
    fn issue_from_moves_the_offset_back_by_the_prefix() {
        let is = |e: &ScriptError| e.sqlstate.as_deref() == Some("42601");
        let err = |off| {
            Error::Statement(Box::new(
                ScriptError::new("syntax error at or near \"FORM\"")
                    .with_sqlstate("42601")
                    .at_offset(off),
            ))
        };
        assert_eq!(
            issue_from(2, "SELECT * FORM t", 12, err(21), is).unwrap(),
            Some(SyntaxIssue {
                statement_index: 2,
                offset: Some(9),
                message: "syntax error at or near \"FORM\"".into()
            })
        );
        // Before the text, and past its end.
        assert_eq!(
            issue_from(2, "SELECT * FORM t", 12, err(5), is)
                .unwrap()
                .unwrap()
                .offset,
            None
        );
        assert_eq!(
            issue_from(2, "SELECT * FORM t", 12, err(40), is)
                .unwrap()
                .unwrap()
                .offset,
            None
        );
        let line = Error::Statement(Box::new(
            ScriptError::new("m").with_sqlstate("42601").at_line(2),
        ));
        assert_eq!(
            issue_from(0, "SELECT *\nFORM t", 0, line, is)
                .unwrap()
                .unwrap()
                .offset,
            Some(9)
        );
    }

    #[test]
    fn other_errors_are_not_issues_but_failures() {
        let is = |e: &ScriptError| e.sqlstate.as_deref() == Some("42601");
        let missing = Error::Statement(Box::new(
            ScriptError::new("no existe").with_sqlstate("42P01"),
        ));
        assert_eq!(issue_from(0, "x", 0, missing, is).unwrap(), None);
        assert_eq!(
            issue_from(0, "x", 0, Error::Query("permiso".into()), is).unwrap(),
            None
        );
        assert!(matches!(
            issue_from(0, "x", 0, Error::Connect("caída".into()), is),
            Err(Error::Connect(_))
        ));
    }

    #[test]
    fn a_report_lists_what_was_parsed() {
        let mut r = SyntaxReport::default();
        r.parsed(0, None);
        let issue = SyntaxIssue {
            statement_index: 2,
            offset: None,
            message: "m".into(),
        };
        r.parsed(2, Some(issue.clone()));
        assert_eq!((r.checked, r.issues), (vec![0, 2], vec![issue]));
    }

    #[test]
    fn a_report_lists_what_was_skipped_and_why() {
        let mut r = SyntaxReport::default();
        r.skip(2, "motivo");
        assert_eq!(
            r.skipped,
            [SkippedUnit {
                statement_index: 2,
                reason: "motivo".into()
            }]
        );
        assert!(r.checked.is_empty());
    }

    /// Past the deadline nothing more is sent: the rest reads as not
    /// verified (time), the statements already checked stay.
    #[test]
    fn past_the_deadline_the_rest_is_skipped_for_time() {
        let mut r = SyntaxReport::default();
        assert!(r.in_time(Deadline::after(Duration::from_secs(60)), 0));
        assert!(!r.in_time(Deadline::after(Duration::ZERO), 1));
        assert_eq!(
            r.skipped,
            [SkippedUnit {
                statement_index: 1,
                reason: OUT_OF_TIME.into()
            }]
        );
        assert!(Deadline::start().0 > std::time::Instant::now());
    }

    /// A host older than `checked` answers without it: nothing reads as
    /// verified. An older app reads a newer report too.
    #[test]
    fn a_report_reads_without_checked_and_with_extra_fields() {
        let old: SyntaxReport =
            serde_json::from_str(r#"{"issues":[{"statement_index":1,"message":"m"}]}"#).unwrap();
        assert_eq!((old.issues.len(), old.checked), (1, vec![]));
        assert!(old.skipped.is_empty());
        let new = SyntaxReport {
            issues: vec![],
            checked: vec![0, 1],
            skipped: vec![SkippedUnit {
                statement_index: 2,
                reason: "r".into(),
            }],
        };
        #[derive(Deserialize)]
        struct Older {
            issues: Vec<SyntaxIssue>,
        }
        let o: Older = serde_json::from_value(serde_json::to_value(&new).unwrap()).unwrap();
        assert!(o.issues.is_empty());
    }

    #[test]
    fn an_issue_reads_with_missing_and_extra_fields() {
        let a: SyntaxIssue =
            serde_json::from_str(r#"{"statement_index":1,"message":"m"}"#).unwrap();
        assert_eq!(a.offset, None);
        let b: SyntaxIssue = serde_json::from_str(
            r#"{"statement_index":1,"offset":3,"message":"m","line":2,"severity":"error"}"#,
        )
        .unwrap();
        assert_eq!(b.offset, Some(3));
        assert!(serde_json::to_value(&a).unwrap().get("offset").is_none());
        #[derive(Deserialize)]
        struct Older {
            statement_index: usize,
            message: String,
        }
        let o: Older = serde_json::from_value(serde_json::to_value(&b).unwrap()).unwrap();
        assert_eq!((o.statement_index, o.message.as_str()), (1, "m"));
    }
}
