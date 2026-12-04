//! "Calidad de código": the query editor's linter (see `crate::lint`). Text
//! analysis only: nothing reaches the database. Except "Verificar
//! sintaxis" (`check_syntax`): the server parses the text, running none of
//! it.

use crate::commands::query::Utf16;
use crate::commands::schema::driver_of;
use crate::error::{CommandError, CommandResult};
use crate::lint::syntax::token_at;
use crate::lint::{self, Grammar, Profile, Rule, Severity, RULES};
use crate::state::AppState;
use dbine_driver::{ScriptStatement, SyntaxIssue, SyntaxReport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tauri::State;

#[derive(Deserialize)]
pub struct LintArgs {
    pub connection_id: String,
    pub sql: String,
    /// The `syntax` rule is off in Settings: the parse is skipped.
    #[serde(default)]
    pub skip_syntax: bool,
}

/// A problem for the editor: offsets are JS string (UTF-16) indices.
#[derive(Serialize, Debug)]
pub struct LintFinding {
    pub rule: &'static str,
    pub severity: Severity,
    pub start: usize,
    pub end: usize,
    /// 1-based line of `start`.
    pub line: u32,
    /// Values the message shows (`{{fn}}`, `{{table}}`…).
    pub params: BTreeMap<&'static str, String>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn lint_script(
    state: State<'_, AppState>,
    args: LintArgs,
) -> CommandResult<Vec<LintFinding>> {
    let driver = driver_of(&state, &args.connection_id)?;
    let profile = Profile::of(driver.info(), driver.script_dialect());
    let grammar = if args.skip_syntax {
        None
    } else {
        Grammar::for_engine(driver.info().id)
    };
    // The parse can take a while on a long script: off the async workers.
    let sql = args.sql;
    match tauri::async_runtime::spawn_blocking(move || findings(&sql, profile, grammar)).await {
        Ok(found) => Ok(found),
        Err(e) => {
            tracing::warn!("lint_script: {e}");
            Ok(Vec::new())
        }
    }
}

/// Every rule, for Settings.
#[tauri::command]
pub async fn lint_rules() -> CommandResult<&'static [Rule]> {
    Ok(RULES)
}

fn findings(sql: &str, profile: Profile, grammar: Option<Grammar>) -> Vec<LintFinding> {
    let pos = Utf16::new(sql);
    let mut line = 1u32;
    let mut at = 0usize;
    lint::lint_with(sql, profile, grammar)
        .into_iter()
        .map(|f| {
            // Findings come in text order: count newlines once.
            line += sql.as_bytes()[at..f.start.max(at)]
                .iter()
                .filter(|&&c| c == b'\n')
                .count() as u32;
            at = f.start.max(at);
            LintFinding {
                rule: f.rule,
                severity: lint::severity(f.rule),
                start: pos.at(f.start),
                end: pos.at(f.end),
                line,
                params: f.params.into_iter().collect(),
            }
        })
        .collect()
}

/// "Verificar sintaxis" waits this long for the server. The drivers stop
/// sending statements earlier (`syntax::TIME_BUDGET`) and say which were
/// left, so this only stops a server that doesn't answer at all.
const CHECK_LIMIT: Duration = Duration::from_secs(60);
/// A text with more statements than this isn't sent.
const MAX_UNITS: usize = 1000;

#[derive(Deserialize)]
pub struct CheckSyntaxArgs {
    pub connection_id: String,
    #[serde(default)]
    pub database: String,
    pub sql: String,
}

/// What "Verificar sintaxis" found.
#[derive(Serialize, Debug)]
pub struct SyntaxCheck {
    /// `false`: the engine (or an older driver host or Bastion) has no
    /// server check.
    pub supported: bool,
    /// Rule `syntax-server`, at the text's UTF-16 offsets.
    pub findings: Vec<LintFinding>,
    /// The statements the server parsed; the others weren't checked (DDL
    /// where parsing could run it, a parse-mode switch, a block). Empty
    /// from an older driver host or Bastion: unknown, none verified.
    pub checked: Vec<CheckedUnit>,
    /// The statements the check left out on purpose, with why (a batch that
    /// could switch SQL Server's parse mode, the time running out).
    pub skipped: Vec<SkippedOut>,
}

/// A statement the check left out, at the text's UTF-16 offsets, and why
/// (a backend message, in Spanish).
#[derive(Serialize, Debug, PartialEq)]
pub struct SkippedOut {
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub reason: String,
}

/// A statement the server parsed, at the text's UTF-16 offsets.
#[derive(Serialize, Debug, PartialEq)]
pub struct CheckedUnit {
    pub start: usize,
    pub end: usize,
    pub line: u32,
}

/// "Verificar sintaxis": the server parses `sql` without running any of it
/// (`Session::check_syntax`), on a read-only session of its own, dropped
/// after the check. Production connections need no confirmation: nothing
/// runs.
#[tauri::command(rename_all = "camelCase")]
pub async fn check_syntax(
    state: State<'_, AppState>,
    args: CheckSyntaxArgs,
) -> CommandResult<SyntaxCheck> {
    let driver = driver_of(&state, &args.connection_id)?;
    let units = driver.split_script(&args.sql);
    if units.len() > MAX_UNITS {
        return Err(CommandError::BadRequest(format!(
            "Hay más de {MAX_UNITS} sentencias: seleccioná una parte para verificarla."
        )));
    }
    let key = format!("syntax:{}", uuid::Uuid::new_v4());
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await?;
    let read = {
        let mut s = entry.session.lock().await;
        tokio::time::timeout(CHECK_LIMIT, s.check_syntax(&args.sql)).await
    };
    // The session was only for this check (and a stopped one is left in an
    // unknown state).
    let read = match read {
        Ok(r) => r,
        Err(_) => {
            if let Some(i) = &entry.interrupter {
                i();
            }
            state
                .sessions
                .remove_if(&key, |_, e| Arc::ptr_eq(e, &entry));
            return Err(CommandError::Busy(format!(
                "el servidor no respondió en {} s verificando la sintaxis; volvé a intentar.",
                CHECK_LIMIT.as_secs()
            )));
        }
    };
    state
        .sessions
        .remove_if(&key, |_, e| Arc::ptr_eq(e, &entry));
    Ok(match supported(read)? {
        Some(report) => SyntaxCheck {
            supported: true,
            findings: server_findings(&args.sql, &units, &report.issues),
            checked: checked_units(&args.sql, &units, &report.checked),
            skipped: skipped_units(&args.sql, &units, &report.skipped),
        },
        None => SyntaxCheck {
            supported: false,
            findings: Vec::new(),
            checked: Vec::new(),
            skipped: Vec::new(),
        },
    })
}

/// `Ok(None)`: the engine (or an older host or Bastion) has no server check.
fn supported(read: dbine_driver::Result<SyntaxReport>) -> CommandResult<Option<SyntaxReport>> {
    match read {
        Ok(v) => Ok(Some(v)),
        Err(dbine_driver::Error::Unsupported(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Issues → `syntax-server` findings (severity error, UTF-16 offsets of
/// `sql`, `line`, params `near`, `detail`). An issue of a statement that
/// isn't there is dropped; an offset past its statement is read as none,
/// one inside a character moves back to its start.
pub(crate) fn server_findings(
    sql: &str,
    units: &[ScriptStatement],
    issues: &[SyntaxIssue],
) -> Vec<LintFinding> {
    let pos = Utf16::new(sql);
    let mut out: Vec<(usize, LintFinding)> = issues
        .iter()
        .filter_map(|issue| {
            let unit = units.get(issue.statement_index)?;
            let text = sql.get(unit.start..unit.end).unwrap_or(&unit.text);
            let at = issue.offset.filter(|&o| o <= text.len()).map(|mut o| {
                while !text.is_char_boundary(o) {
                    o -= 1;
                }
                o
            });
            let (r, near) = match at {
                Some(o) => {
                    let r = token_at(text, Some(o));
                    let near = cut(&text[r.clone()]);
                    (r, near)
                }
                None => (0..text.len(), cut(text.lines().next().unwrap_or(""))),
            };
            let (start, end) = (unit.start + r.start, unit.start + r.end);
            let line = unit.line
                + text.as_bytes()[..r.start]
                    .iter()
                    .filter(|&&c| c == b'\n')
                    .count() as u32;
            Some((
                start,
                LintFinding {
                    rule: "syntax-server",
                    severity: Severity::Error,
                    start: pos.at(start),
                    end: pos.at(end),
                    line,
                    params: [("near", near), ("detail", issue.message.clone())]
                        .into_iter()
                        .collect(),
                },
            ))
        })
        .collect();
    out.sort_by_key(|(start, f)| (*start, f.end));
    out.into_iter().map(|(_, f)| f).collect()
}

/// The units at positions `checked` (unknown ones dropped), at the UTF-16
/// offsets of `sql`.
fn checked_units(sql: &str, units: &[ScriptStatement], checked: &[usize]) -> Vec<CheckedUnit> {
    let pos = Utf16::new(sql);
    checked
        .iter()
        .filter_map(|&i| units.get(i))
        .map(|u| CheckedUnit {
            start: pos.at(u.start),
            end: pos.at(u.end),
            line: u.line,
        })
        .collect()
}

/// The units the check left out (unknown ones dropped), at the UTF-16
/// offsets of `sql`, with why.
fn skipped_units(
    sql: &str,
    units: &[ScriptStatement],
    skipped: &[dbine_driver::SkippedUnit],
) -> Vec<SkippedOut> {
    let pos = Utf16::new(sql);
    skipped
        .iter()
        .filter_map(|s| Some((units.get(s.statement_index)?, s)))
        .map(|(u, s)| SkippedOut {
            start: pos.at(u.start),
            end: pos.at(u.end),
            line: u.line,
            reason: s.reason.clone(),
        })
        .collect()
}

/// At most 40 characters, with "…" when cut.
fn cut(s: &str) -> String {
    match s.char_indices().nth(40) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_utf16_and_lines_count() {
        let p = Profile::of(
            dbine_drivers::find("postgres").unwrap().info(),
            dbine_drivers::find("postgres").unwrap().script_dialect(),
        );
        let f = findings("select 'ñandú😀';\n\nselect * from t", p, None);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule, "select-star");
        assert_eq!(f[0].line, 3);
        // 'ñandú😀' is 9 UTF-16 units and 13 bytes.
        let star = "select 'ñandú😀';\n\nselect ".encode_utf16().count();
        assert_eq!((f[0].start, f[0].end), (star, star + 1));
    }

    #[test]
    fn the_engine_brings_its_grammar_unless_skipped() {
        let pg = dbine_drivers::find("postgres").unwrap();
        let p = Profile::of(pg.info(), pg.script_dialect());
        let f = findings("select 'ñ', from t", p, Grammar::for_engine("postgres"));
        // UTF-16 offsets.
        assert_eq!((f[0].rule, f[0].start, f[0].end), ("syntax", 12, 16));
        assert!(findings("select 'ñ', from t", p, None)
            .iter()
            .all(|f| f.rule != "syntax"));
        assert!(
            !serde_json::from_str::<LintArgs>(r#"{"connection_id":"c","sql":"x"}"#)
                .unwrap()
                .skip_syntax
        );
    }

    fn units(sql: &str) -> Vec<ScriptStatement> {
        dbine_driver::sql::split_script(sql, &dbine_driver::ScriptDialect::generic())
    }

    #[test]
    fn server_findings_place_issues_in_the_text() {
        let sql = "select 'ñ';\nselect * form t";
        let f = server_findings(
            sql,
            &units(sql),
            &[SyntaxIssue {
                statement_index: 1,
                offset: Some(9),
                message: "near FORM".into(),
            }],
        );
        assert_eq!((f[0].rule, f[0].line), ("syntax-server", 2));
        let at = "select 'ñ';\nselect * ".encode_utf16().count();
        assert_eq!((f[0].start, f[0].end), (at, at + 4));
        assert_eq!(f[0].params["near"], "form");
        assert_eq!(f[0].params["detail"], "near FORM");
        let whole = server_findings(
            sql,
            &units(sql),
            &[SyntaxIssue {
                statement_index: 0,
                offset: None,
                message: "m".into(),
            }],
        );
        assert_eq!(
            (whole[0].start, whole[0].end),
            (0, "select 'ñ'".encode_utf16().count())
        );
    }

    #[test]
    fn issues_outside_the_text_are_dropped_or_clamped() {
        let sql = "select 'ñ'";
        let issue = |statement_index, offset| SyntaxIssue {
            statement_index,
            offset,
            message: "m".into(),
        };
        assert!(server_findings(sql, &units(sql), &[issue(5, Some(1))]).is_empty());
        // Read as no offset: the whole unit.
        let past = server_findings(sql, &units(sql), &[issue(0, Some(999))]);
        assert_eq!((past[0].start, past[0].end), (0, 10));
        // Byte 9 is inside ñ (8..10): back to 8, UTF-16 8.
        let inside = server_findings(sql, &units(sql), &[issue(0, Some(9))]);
        assert_eq!(inside[0].start, 8);
    }

    #[test]
    fn checked_units_are_the_parsed_statements() {
        let sql = "select 'ñ';\ncreate table t (x int);\nselect 2";
        let u = units(sql);
        let at = |s: &str| sql[..sql.find(s).unwrap()].encode_utf16().count();
        assert_eq!(
            checked_units(sql, &u, &[0, 2, 9]),
            [
                CheckedUnit {
                    start: 0,
                    end: "select 'ñ'".encode_utf16().count(),
                    line: 1
                },
                CheckedUnit {
                    start: at("select 2"),
                    end: at("select 2") + 8,
                    line: 3
                }
            ]
        );
    }

    /// A statement the check left out comes with where it is and why.
    #[test]
    fn skipped_units_say_where_and_why() {
        let sql = "select 'ñ';\nset noexec on;\nselect 2";
        let u = units(sql);
        let at = |s: &str| sql[..sql.find(s).unwrap()].encode_utf16().count();
        let skipped = [
            dbine_driver::SkippedUnit {
                statement_index: 1,
                reason: "r".into(),
            },
            dbine_driver::SkippedUnit {
                statement_index: 7,
                reason: "x".into(),
            },
        ];
        assert_eq!(
            skipped_units(sql, &u, &skipped),
            [SkippedOut {
                start: at("set noexec"),
                end: at("set noexec") + "set noexec on".len(),
                line: 2,
                reason: "r".into(),
            }]
        );
    }

    /// The drivers stop sending statements when their budget runs out and
    /// say which were left; the command's own limit only stops a server
    /// that doesn't answer at all, so it comes later.
    #[test]
    fn the_hard_limit_outlasts_the_drivers_budget() {
        assert!(CHECK_LIMIT >= dbine_driver::syntax::TIME_BUDGET * 2);
    }

    #[test]
    fn an_unsupported_engine_answers_not_supported() {
        assert!(supported(Err(dbine_driver::Error::Unsupported("x".into())))
            .unwrap()
            .is_none());
        assert_eq!(
            supported(Ok(SyntaxReport::default())).unwrap(),
            Some(SyntaxReport::default())
        );
        assert!(supported(Err(dbine_driver::Error::Cancelled)).is_err());
    }

    /// Each engine gets the rules of its family.
    #[test]
    fn engines_map_to_their_profile() {
        use crate::lint::Flavor;
        let profile = |id: &str| {
            let d = dbine_drivers::find(id).unwrap();
            Profile::of(d.info(), d.script_dialect())
        };
        assert!(matches!(
            profile("sqlserver"),
            Profile::Sql(_, Flavor::Tsql)
        ));
        assert!(matches!(
            profile("postgres"),
            Profile::Sql(_, Flavor::Postgres)
        ));
        assert!(matches!(profile("mysql"), Profile::Sql(_, Flavor::Mysql)));
        assert!(matches!(profile("oracle"), Profile::Sql(_, Flavor::Oracle)));
        assert!(matches!(
            profile("influxdb1"),
            Profile::Sql(_, Flavor::Influxql)
        ));
        assert!(matches!(
            profile("sqlite"),
            Profile::Sql(_, Flavor::Generic)
        ));
        assert!(matches!(profile("cassandra"), Profile::Cql(_)));
        assert_eq!(profile("mongodb"), Profile::Mongodb);
        assert_eq!(profile("couchdb"), Profile::Couchdb);
        assert_eq!(profile("elasticsearch"), Profile::Search);
        assert_eq!(profile("solr"), Profile::Search);
        assert_eq!(profile("redis"), Profile::Redis);
        assert_eq!(profile("etcd"), Profile::Etcd);
        assert_eq!(profile("neo4j"), Profile::Cypher);
        // HelixDB's console: Cypher, SQL and native queries, each unit its
        // own rules.
        assert_eq!(profile("helixdb"), Profile::Helixdb);
        assert_eq!(profile("influxdb"), Profile::None);
        // The vector engines: their own consoles' rules.
        assert_eq!(profile("qdrant"), Profile::Qdrant);
        assert_eq!(profile("chroma"), Profile::Chroma);
        assert_eq!(profile("milvus"), Profile::Milvus);
        assert_eq!(profile("pinecone"), Profile::Pinecone);
        assert_eq!(profile("weaviate"), Profile::Weaviate);
        assert_eq!(profile("ahnlich"), Profile::Ahnlich);
        assert_eq!(profile("ahnlich-ai"), Profile::Ahnlich);
        assert!(matches!(
            profile("lancedb"),
            Profile::Sql(_, Flavor::Lancedb)
        ));
        assert!(matches!(
            profile("duckdb"),
            Profile::Sql(_, Flavor::Generic)
        ));
    }

    /// The engine → rule groups mapping, printed for the report:
    /// `cargo test -p dbine lint_mapping -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn lint_mapping() {
        for d in dbine_drivers::all() {
            let i = d.info();
            println!(
                "{}\t{:?}\t{}\t{:?}",
                i.id,
                i.language,
                i.dialect,
                Profile::of(i, d.script_dialect())
            );
        }
    }
}
