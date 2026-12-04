//! "Verificar sintaxis" on SQL Server: `SET PARSEONLY ON`, then each batch
//! of the text as its own batch. The server only parses it, compiling and
//! running nothing (DDL included), so every error it answers is the
//! parser's. A probe first checks the server honours the switch, and a
//! batch that could turn PARSEONLY off and run what follows (it names a
//! parse-mode switch anywhere, or holds a character the server could read
//! differently from DBine: `read_only::parse_mode_switch`) is never sent:
//! it comes back skipped, with why.

use crate::script::script_error;
use crate::{err, is_desync, SqlServerSession};
use dbine_driver::read_only::parse_mode_switch;
use dbine_driver::sql::{split_script, ScriptDialect, ScriptStatement};
use dbine_driver::syntax::{issue_from, units_to_check, Deadline};
use dbine_driver::{Error, Result, SyntaxReport};
use futures::TryStreamExt;
use tiberius::{MessageItem, ServerMessage};

/// Under PARSEONLY it gives no row; a row means the server ran it.
pub(crate) const PROBE: &str = "SELECT 1 AS dbine_parse_only_probe";
/// [`PROBE`]'s column: its own row, not a plan's, says statements run.
pub(crate) const PROBE_COLUMN: &str = "dbine_parse_only_probe";

const NOT_HONOURED: &str =
    "este servidor no respeta SET PARSEONLY: no se verifica la sintaxis en el servidor";

/// The batches sent, and those left out with why: every batch that could
/// switch PARSEONLY off ([`parse_mode_switch`]) is left out.
pub(crate) type Split<'a> = (Vec<(usize, &'a ScriptStatement)>, Vec<(usize, String)>);

pub(crate) fn to_check<'a>(units: &'a [ScriptStatement], d: &ScriptDialect) -> Split<'a> {
    let mut sent = Vec::new();
    let mut skipped = Vec::new();
    for (i, u) in units_to_check(units, d, &[]) {
        match parse_mode_switch(&u.text, d) {
            Some(why) => skipped.push((i, why)),
            None => sent.push((i, u)),
        }
    }
    (sent, skipped)
}

/// Byte offset in `batch` of the error at 1-based `line`: the token the
/// message quotes (`near 'X'`, `near the keyword 'X'`, case-insensitive),
/// as a whole word on that line, else the line's first non-blank
/// character.
pub(crate) fn near_offset(batch: &str, line: Option<u32>, message: &str) -> Option<usize> {
    let line = line? as usize;
    let start = match line {
        0 => return None,
        1 => 0,
        n => batch.match_indices('\n').nth(n - 2)?.0 + 1,
    };
    let text = batch[start..].split('\n').next().unwrap_or("");
    let quoted = near_token(message).and_then(|t| find_word(text, t));
    let at = quoted.or_else(|| text.find(|c: char| !c.is_whitespace()));
    Some(start + at.unwrap_or(0))
}

/// The `X` of `near 'X'` or `near the keyword 'X'`.
fn near_token(message: &str) -> Option<&str> {
    let lower = message.to_ascii_lowercase();
    let lead = ["near the keyword '", "near '"]
        .iter()
        .find_map(|l| lower.find(l).map(|at| at + l.len()))?;
    let rest = &message[lead..];
    let token = &rest[..rest.find('\'')?];
    (!token.is_empty()).then_some(token)
}

/// Where `word` is in `text` (ASCII case-insensitive), not inside a longer
/// name.
fn find_word(text: &str, word: &str) -> Option<usize> {
    let name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$');
    text.char_indices().map(|(at, _)| at).find(|&at| {
        let Some(found) = text.get(at..at + word.len()) else {
            return false;
        };
        found.eq_ignore_ascii_case(word)
            && !(word.starts_with(name) && text[..at].ends_with(name))
            && !(word.ends_with(name) && text[at + word.len()..].starts_with(name))
    })
}

/// Whether the connection runs statements again after a check or a plan:
/// `SET … OFF` went through (`off`) and the probe after it ran as a
/// statement (`probe`: [`probe_runs`], `None` when it failed).
pub(crate) fn reset_confirmed(off: bool, probe: Option<bool>) -> bool {
    off && probe == Some(true)
}

/// What the server answered to one batch under PARSEONLY.
#[derive(Default)]
struct Answer {
    errors: Vec<ServerMessage>,
    /// A result set or a row count: what only running gives.
    ran: bool,
    /// Each result set's column names.
    sets: Vec<Vec<String>>,
    /// Rows, in every set.
    rows: usize,
}

/// The probe ran as a statement: one result set, [`PROBE_COLUMN`]'s, with
/// its row, and no error. Under PARSEONLY nothing comes back; under
/// SHOWPLAN the plan's row does, in a column of its own; under STATISTICS
/// XML the plan comes as one more set.
fn probe_runs(a: &Answer) -> bool {
    a.errors.is_empty() && a.rows > 0 && a.sets == [vec![PROBE_COLUMN.to_string()]]
}

impl SqlServerSession {
    /// See the module's comment.
    pub(crate) async fn parse_only(&mut self, sql: &str) -> Result<SyntaxReport> {
        if !self.variant.checks_syntax() {
            return Err(Error::Unsupported(
                "este motor no verifica la sintaxis en el servidor".into(),
            ));
        }
        let d = ScriptDialect::tsql();
        let units = split_script(sql, &d);
        let (todo, skipped) = to_check(&units, &d);
        let mut report = SyntaxReport::default();
        for (i, why) in skipped {
            report.skip(i, why);
        }
        if todo.is_empty() {
            return Ok(report);
        }
        self.settle().await?;
        // Until the reset is confirmed the connection may only parse: a call
        // dropped half-way (the app's time limit, a closed tab) or a reset
        // the server refuses leaves this set, and the next call sets the
        // connection straight or replaces it before running anything
        // ([`SqlServerSession::settle`]). Through DBine Enterprise the
        // session outlives the call, so nothing else would.
        self.mode_pending = Some("PARSEONLY");
        // Each SET alone in its batch; one the server refuses: unsupported.
        let on = self.answer("SET PARSEONLY ON").await?;
        let res = if on.errors.is_empty() && !on.ran {
            self.parse_batches(&todo, report).await
        } else {
            Err(Error::Unsupported(NOT_HONOURED.into()))
        };
        // Always switched off, and confirmed.
        let settled = self.settle().await;
        match (res, settled) {
            (Err(e), _) | (Ok(_), Err(e)) => Err(e),
            (Ok(r), Ok(())) => Ok(r),
        }
    }

    /// Before a call uses the connection: when a syntax check or a plan
    /// left its SET option possibly on (`mode_pending`), `SET … OFF` and the
    /// probe, which gives its own row back only when statements run again.
    /// Unless both confirm it, the connection is replaced and the call
    /// fails saying the session's state (an open transaction, #temp tables,
    /// SET) was lost: a COMMIT then never "succeeds" on a fresh connection
    /// with the work gone. A session that can't get a new connection keeps
    /// the mark and fails, never running a statement on one that only
    /// parses or plans.
    pub(crate) async fn settle(&mut self) -> Result<()> {
        let Some(option) = self.mode_pending else {
            return Ok(());
        };
        let off = async {
            self.client
                .simple_query(format!("SET {option} OFF"))
                .await?
                .into_results()
                .await
        }
        .await;
        let probe = match &off {
            Ok(_) => match self.answer(PROBE).await {
                Ok(a) => Some(probe_runs(&a)),
                // `answer` already replaced a broken connection, and said so.
                Err(e) if self.mode_pending.is_none() => return Err(e),
                Err(_) => None,
            },
            Err(e) => {
                tracing::warn!("could not switch {option} off: {e}");
                None
            }
        };
        if reset_confirmed(off.is_ok(), probe) {
            self.mode_pending = None;
            return Ok(());
        }
        tracing::warn!("{option} wasn't confirmed off: opening a new connection");
        Err(self.lost_connection().await)
    }

    async fn parse_batches(
        &mut self,
        todo: &[(usize, &ScriptStatement)],
        mut report: SyntaxReport,
    ) -> Result<SyntaxReport> {
        let deadline = Deadline::start();
        if self.answer(PROBE).await?.ran {
            return Err(Error::Unsupported(NOT_HONOURED.into()));
        }
        for &(i, u) in todo {
            if !report.in_time(deadline, i) {
                continue;
            }
            let a = self.answer(&u.text).await?;
            if a.ran {
                return Err(Error::Unsupported(NOT_HONOURED.into()));
            }
            if a.errors.is_empty() {
                report.parsed(i, None);
            }
            for m in &a.errors {
                let e = script_error(m, 1, &u.text);
                let e = match near_offset(&u.text, e.line, &m.message) {
                    Some(at) => e.at_offset(at),
                    None => e,
                };
                // Under PARSEONLY every error is the parser's.
                let issue = issue_from(i, &u.text, 0, Error::Statement(Box::new(e)), |_| true)?;
                report.parsed(i, issue);
            }
        }
        report.checked.dedup();
        report.skipped.sort_by_key(|u| u.statement_index);
        Ok(report)
    }

    async fn answer(&mut self, text: &str) -> Result<Answer> {
        let sent = self.client.simple_query_messages(text).await;
        if matches!(&sent, Err(e) if is_desync(e)) {
            drop(sent);
            return Err(self.lost_connection().await);
        }
        let mut stream = sent.map_err(err)?;
        let mut a = Answer::default();
        while let Some(item) = stream.try_next().await.map_err(err)? {
            match item {
                MessageItem::Error(m) => a.errors.push(m),
                MessageItem::Metadata(m) => {
                    a.ran = true;
                    a.sets
                        .push(m.columns().iter().map(|c| c.name().to_string()).collect());
                }
                MessageItem::Row(_) => {
                    a.ran = true;
                    a.rows += 1;
                }
                MessageItem::Done(d) if d.rows.is_some_and(|n| n > 0) => a.ran = true,
                _ => {}
            }
        }
        Ok(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_offset_finds_the_quoted_token_on_its_line() {
        assert_eq!(
            near_offset(
                "SELECT *\nFROM WHERE",
                Some(2),
                "Incorrect syntax near the keyword 'WHERE'."
            ),
            Some(14)
        );
        assert_eq!(
            near_offset("select *\nform t", Some(2), "Incorrect syntax near 'FORM'."),
            Some(9)
        );
        // No `near`: the line's first non-blank character.
        assert_eq!(
            near_offset(
                "SELECT 1\n  x 'abc",
                Some(2),
                "Unclosed quotation mark after the character string 'abc'."
            ),
            Some(11)
        );
        assert_eq!(near_offset("SELECT 1", Some(3), "m"), None);
        // A whole word: `t` is not the `t` of `select`.
        assert_eq!(
            near_offset(
                "select a from t t2 x",
                Some(1),
                "Incorrect syntax near 'x'."
            ),
            Some(19)
        );
    }

    /// A batch that could turn PARSEONLY off and run what follows is never
    /// sent: one naming a parse-mode switch anywhere (a string or a comment
    /// too: the server could end them elsewhere), or holding a lone CR or a
    /// space-like Unicode character. It comes back skipped, with why. DDL
    /// is sent: PARSEONLY never runs it.
    #[test]
    fn parse_mode_switches_are_never_sent() {
        let d = ScriptDialect::tsql();
        let units = split_script(
            "SELECT 1\nGO\nSET PARSEONLY OFF\nSELECT 2\nGO\nset noexec off\nGO\n\
             CREATE TABLE t (x int)\nGO\nSELECT 'parseonly' -- fmtonly\nGO\nset showplan_xml on\nGO\n\
             SELECT 1 --x\rSET PARSEONLY OFF\rDROP TABLE dbo.t\nGO\n\
             SET\u{a0}PARSE\u{a0}ONLY OFF\nGO\nSELECT 2",
            &d,
        );
        let (sent, skipped) = to_check(&units, &d);
        let sent: Vec<usize> = sent.iter().map(|(i, _)| *i).collect();
        assert_eq!(sent, [0, 3, 8]);
        let skipped: Vec<usize> = skipped.iter().map(|(i, _)| *i).collect();
        assert_eq!(skipped, [1, 2, 4, 5, 6, 7]);
    }

    /// The session keeps its connection after a check only when `SET
    /// PARSEONLY OFF` went through and the probe after it gave its row
    /// back; anything else (the reset failed, the probe failed or came back
    /// empty, as it does under PARSEONLY) replaces the connection.
    /// The probe confirms only its own result: one set with its column and
    /// a row. Under SHOWPLAN_XML the server answers with the plan (a row of
    /// another column); under STATISTICS XML the plan comes as one more set.
    #[test]
    fn only_the_probes_own_row_says_statements_run() {
        let a = |sets: &[&[&str]], rows: usize| Answer {
            errors: Vec::new(),
            ran: rows > 0,
            sets: sets
                .iter()
                .map(|s| s.iter().map(|c| c.to_string()).collect())
                .collect(),
            rows,
        };
        assert!(probe_runs(&a(&[&[PROBE_COLUMN]], 1)));
        assert!(!probe_runs(&a(&[], 0)), "PARSEONLY: nothing");
        assert!(
            !probe_runs(&a(&[&["Microsoft SQL Server 2005 XML Showplan"]], 1)),
            "SHOWPLAN_XML: the plan's row"
        );
        assert!(
            !probe_runs(&a(
                &[&[PROBE_COLUMN], &["Microsoft SQL Server 2005 XML Showplan"]],
                2
            )),
            "STATISTICS XML: one more set"
        );
        assert!(!probe_runs(&a(&[&[PROBE_COLUMN]], 0)));
    }

    #[test]
    fn only_a_confirmed_reset_keeps_the_connection() {
        assert!(reset_confirmed(true, Some(true)));
        assert!(!reset_confirmed(true, Some(false)), "still parsing only");
        assert!(!reset_confirmed(true, None), "the probe failed");
        assert!(!reset_confirmed(false, Some(true)), "the reset failed");
        assert!(!reset_confirmed(false, None));
    }
}
