//! `dbine run`: a script on a saved connection, as a scheduled script step
//! runs it (`commands::query::run_unattended`), or all or nothing with
//! `--atomic`. On a production connection (its tags) a script that changes
//! something runs only with `--yes-production`, by point 6's classification.
//! It never prints a result row: counts, server messages, errors, and the
//! destructive statements with what became of each.

use super::args::RunCmd;
use super::atomic::{self, Undo, Undone};
use super::{connections, read_text, Outcome, ERROR, OK};
use crate::commands::projects::{production_of, Production};
use crate::commands::query::{
    confirm_items, destructive, run_changes, run_unattended, run_unattended_atomic, script_units,
    RunMode, Utf16,
};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use crate::tasks::SCRIPT_MAX_ROWS;
use dbine_driver::sql::{ScriptStatement, UnsafeStatement};
use dbine_driver::QueryOutcome;
use serde::Serialize;
use serde_json::json;

/// What became of a destructive statement.
#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Fate {
    Ran,
    Failed,
    NotRun,
    /// It ran, then `--atomic` rolled it back with the rest.
    RolledBack,
    /// The driver got the whole script and something failed: which
    /// statement did isn't known.
    Unknown,
}

impl DestructiveItem {
    /// Its line of the summary (one whole text per fate, so each one is
    /// translated whole).
    fn line(&self) -> String {
        let (l, s) = (self.line, &self.statement);
        match self.status {
            Fate::Ran => format!("  línea {l}: {s} — ejecutada"),
            Fate::Failed => format!("  línea {l}: {s} — falló"),
            Fate::NotRun => format!("  línea {l}: {s} — no se ejecutó"),
            Fate::RolledBack => format!("  línea {l}: {s} — deshecha"),
            Fate::Unknown => format!("  línea {l}: {s} — sin confirmar"),
        }
    }
}

#[derive(Serialize, Debug, PartialEq)]
pub(crate) struct DestructiveItem {
    pub keyword: String,
    pub line: u32,
    /// Its first line, at most 120 characters.
    pub statement: String,
    pub status: Fate,
}

const STATEMENT_CHARS: usize = 120;

fn first_line(sql: &str, start: usize, end: usize) -> String {
    let text = sql.get(start..end.min(sql.len())).unwrap_or_default();
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() > STATEMENT_CHARS {
        let cut: String = line.chars().take(STATEMENT_CHARS - 1).collect();
        format!("{cut}…")
    } else {
        line.to_string()
    }
}

/// Each destructive statement's fate. `units: None` (the driver got the
/// whole script): Ran when nothing failed, else Unknown. Otherwise its unit
/// is the one that holds its start; the run stopped at the first error's
/// unit `s` (it doesn't go on after an error): before `s` it ran, `s`
/// failed, after `s` it didn't run. In an `--atomic` run that was rolled
/// back, `undo` says whether what ran was undone, committed, or not known.
pub(crate) fn destructive_report(
    units: Option<&[ScriptStatement]>,
    found: &[UnsafeStatement],
    sql: &str,
    out: &QueryOutcome,
    undo: Option<&Undo>,
) -> Vec<DestructiveItem> {
    let first_error = out.errors.iter().filter_map(|e| e.statement).min();
    found
        .iter()
        .map(|d| {
            let unit = units.and_then(|units| {
                units
                    .iter()
                    .position(|u| u.start <= d.start && d.start < u.end.max(u.start + 1))
            });
            let mut status = if out.errors.is_empty() {
                Fate::Ran
            } else {
                match (unit, first_error) {
                    (Some(u), Some(s)) if u < s => Fate::Ran,
                    (Some(u), Some(s)) if u == s => Fate::Failed,
                    (Some(_), Some(_)) => Fate::NotRun,
                    _ => Fate::Unknown,
                }
            };
            if let (Fate::Ran, Some(undo)) = (status, undo) {
                status = match unit.map(|u| undo.of(u)) {
                    Some(Undone::Yes) => Fate::RolledBack,
                    Some(Undone::No) => Fate::Ran,
                    Some(Undone::Unsure) | None => Fate::Unknown,
                };
            }
            DestructiveItem {
                keyword: d.keyword.clone(),
                line: d.line,
                statement: first_line(sql, d.start, d.end),
                status,
            }
        })
        .collect()
}

pub(crate) async fn run(state: &AppState, cmd: RunCmd) -> CommandResult<Outcome> {
    let conn = connections::resolve(&state.store, &cmd.connection)?;
    let sql = read_text(&cmd.file, "--file")?;
    if sql.trim().is_empty() {
        return Err(CommandError::BadRequest("el script está vacío".into()));
    }
    let driver = crate::commands::schema::driver_of(state, &conn.id)?;
    let engine = driver.info().name;
    let mut warnings = Vec::new();
    if cmd.atomic {
        if !driver.supports_manual_transactions() {
            return Err(CommandError::BadRequest(format!(
                "{engine} no admite transacciones manuales: --atomic no está disponible para esta conexión"
            )));
        }
        // What it can't keep in one transaction is refused before anything runs.
        if let Some(why) = atomic::refusal(driver.as_ref(), &sql) {
            return Err(CommandError::BadRequest(why));
        }
        if !driver.rename_spec().is_some_and(|s| s.transactional) {
            warnings.push(format!(
                "en {engine} cada sentencia de estructura (CREATE, ALTER, DROP…) confirma la transacción: con --atomic, lo anterior a ella no se deshace"
            ));
        }
    }
    connections::ready(state, std::slice::from_ref(&conn.id)).await?;
    // Production (the connection's tags, or the database's project
    // environment, as the app decides it): what the script changes, asked
    // before anything runs.
    if let Some(why) = production_of(&state.store, &conn, &cmd.database)? {
        if !cmd.yes_production {
            const KEY: &str = "cli:classify";
            let entry = state
                .dedicated_session(KEY, &conn.id, &cmd.database, true)
                .await?;
            let changes = {
                let mut session = entry.session.lock().await;
                run_changes(driver.as_ref(), session.as_mut(), &sql).await
            };
            state.sessions.remove(KEY);
            let items = confirm_items(
                &changes,
                &destructive(driver.as_ref(), &sql),
                &Utf16::new(&sql),
            );
            if !items.is_empty() {
                let mut msg = match &why {
                    Production::Tag(tag) => format!(
                        "«{}» es de producción (etiqueta «{tag}»): el script cambia datos o estructura y no se ejecutó. Agregá --yes-production para ejecutarlo.",
                        conn.name
                    ),
                    Production::Environment {
                        project,
                        environment,
                    } => format!(
                        "«{}» es de producción para el proyecto «{project}» (su entorno «{environment}» pide confirmar): el script cambia datos o estructura y no se ejecutó. Agregá --yes-production para ejecutarlo.",
                        conn.name
                    ),
                };
                for i in &items {
                    msg.push('\n');
                    msg.push_str(&if i.destructive {
                        format!("línea {}: {} (destructiva)", i.line, i.keyword)
                    } else {
                        format!("línea {}: {}", i.line, i.keyword)
                    });
                }
                return Err(CommandError::BadRequest(msg));
            }
        }
    }
    let units = script_units(RunMode::Auto, driver.as_ref(), &sql);
    let found = destructive(driver.as_ref(), &sql);
    const KEY: &str = "cli:run";
    let ddl_too = driver.rename_spec().is_some_and(|s| s.transactional);
    let mut undo = None;
    let (out, committed) = if cmd.atomic {
        let r = run_unattended_atomic(state, KEY, &conn.id, &cmd.database, &sql, SCRIPT_MAX_ROWS)
            .await?;
        if let (false, Some(units)) = (r.committed, &units) {
            let failed_at = r.out.errors.iter().filter_map(|e| e.statement).min();
            undo = Some(Undo::new(
                units,
                &driver.script_dialect(),
                r.in_transaction,
                failed_at,
                ddl_too,
            ));
        }
        (r.out, Some(r.committed))
    } else {
        let out = run_unattended(
            state,
            KEY,
            &conn.id,
            &cmd.database,
            &sql,
            Some(false),
            SCRIPT_MAX_ROWS,
        )
        .await?;
        (out, None)
    };
    let report = destructive_report(units.as_deref(), &found, &sql, &out, undo.as_ref());
    // What the rollback undid: all, part (something committed), or not known.
    let undone = match (committed, &undo) {
        (Some(false), Some(u)) => Some(u.overall()),
        (Some(false), None) if ddl_too => Some(Undone::Yes),
        (Some(false), None) => Some(Undone::Unsure),
        _ => None,
    };
    Ok(outcome(&out, report, committed, undone, warnings))
}

/// The summary: counts, the server's messages, the destructive statements
/// and the errors. Never a row of a result.
fn outcome(
    out: &QueryOutcome,
    report: Vec<DestructiveItem>,
    committed: Option<bool>,
    undone: Option<Undone>,
    warnings: Vec<String>,
) -> Outcome {
    let statements = out.results.len() as u64;
    let affected: u64 = out.results.iter().filter_map(|r| r.rows_affected).sum();
    let mut lines = vec![if statements == 1 {
        format!("Se ejecutó 1 sentencia (filas afectadas en total: {affected}).")
    } else {
        format!("Se ejecutaron {statements} sentencias (filas afectadas en total: {affected}).")
    }];
    let messages: Vec<String> = out.log.iter().map(|m| m.text.clone()).collect();
    lines.extend(messages.iter().cloned());
    if !report.is_empty() {
        lines.push("Sentencias destructivas del script:".into());
        lines.extend(report.iter().map(DestructiveItem::line));
    }
    match (committed, undone) {
        (Some(true), _) => {
            lines.push("Transacción confirmada: el script se aplicó entero.".into())
        }
        (Some(false), Some(Undone::Yes)) => {
            lines.push("Transacción deshecha: el script no se aplicó.".into())
        }
        (Some(false), Some(Undone::No)) => lines.push(
            "Transacción deshecha, pero parte del script quedó aplicada: el motor confirmó algunas sentencias por su cuenta.".into(),
        ),
        (Some(false), _) => lines.push(
            "Transacción deshecha, pero no se puede asegurar que todo el script se haya deshecho.".into(),
        ),
        _ => {}
    }
    let errors: Vec<serde_json::Value> = out
        .errors
        .iter()
        .map(|e| json!({"line": e.line, "message": e.message}))
        .collect();
    for e in &out.errors {
        lines.push(match e.line {
            Some(l) => format!("línea {l}: {}", e.message),
            None => e.message.clone(),
        });
    }
    let mut o = Outcome {
        lines,
        warnings,
        exit: if out.errors.is_empty() { OK } else { ERROR },
        ..Default::default()
    };
    o.data.insert("statements".into(), statements.into());
    o.data.insert("affected".into(), affected.into());
    o.data.insert("errors".into(), errors.into());
    o.data.insert("messages".into(), messages.into());
    o.data.insert(
        "destructive".into(),
        serde_json::to_value(&report).unwrap_or_default(),
    );
    o.data.insert("atomic".into(), committed.is_some().into());
    if let Some(c) = committed {
        o.data.insert("committed".into(), c.into());
    }
    if let Some(u) = undone {
        let what = match u {
            Undone::Yes => "all",
            Undone::No => "part",
            Undone::Unsure => "unknown",
        };
        o.data.insert("undone".into(), what.into());
    }
    o
}

#[cfg(test)]
mod tests {
    use super::super::testing::{cli, json_of, world, World};
    use super::*;
    use dbine_core::state::SavedConnection;
    use dbine_driver::{ConnectionConfig, ScriptError};

    fn w(name: &str) -> World {
        world(
            name,
            &[
                (
                    "p",
                    "Ventas",
                    "CREATE TABLE t(a INTEGER); INSERT INTO t VALUES (1);",
                    &["Producción"],
                ),
                (
                    "p2",
                    "Ventas 2",
                    "CREATE TABLE t(a INTEGER); INSERT INTO t VALUES (1);",
                    &["PRD"],
                ),
                (
                    "d",
                    "Desarrollo",
                    "CREATE TABLE t(a INTEGER); INSERT INTO t VALUES (1);",
                    &[],
                ),
            ],
        )
    }

    /// `run --connection <conn> --file <the script> [extra…]`.
    fn run_script(w: &World, conn: &str, script: &str, extra: &[&str]) -> (i32, String, String) {
        let file = w.dir.join(format!("s-{conn}.sql"));
        std::fs::write(&file, script).unwrap();
        let mut args = vec![
            "run",
            "--connection",
            conn,
            "--file",
            file.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        let (code, out, err, data) = cli(&w.state, &args);
        assert_eq!(data.text(), "");
        (code, out, err)
    }

    fn has_table(w: &World, conn: &str, table: &str) -> bool {
        w.value(
            conn,
            &format!(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = '{table}'"
            ),
        )
        .unwrap()
            == 1
    }

    #[test]
    fn run_on_production_refuses_without_the_flag() {
        let w = w("run-prod");
        let script = "SELECT a FROM t; /* DELETE FROM t; */ UPDATE t SET a = 2 WHERE a = 1";
        for conn in ["p", "p2"] {
            for json in [false, true] {
                let extra: &[&str] = if json { &["--json"] } else { &[] };
                let (code, out, err) = run_script(&w, conn, script, extra);
                assert_eq!(code, 2, "{conn}: {out}{err}");
                let msg = if json {
                    json_of(&out)["error"].as_str().unwrap().to_string()
                } else {
                    err
                };
                assert!(
                    msg.contains("--yes-production") && msg.contains("UPDATE"),
                    "{msg}"
                );
                assert!(
                    !msg.contains("DELETE"),
                    "a commented-out write isn't one: {msg}"
                );
                assert_eq!(w.value(conn, "SELECT a FROM t").unwrap(), 1);
            }
        }
        // A destructive one is marked so.
        let (code, _, err) = run_script(&w, "p", "SELECT 1;\nDELETE FROM t", &[]);
        assert_eq!(code, 2);
        assert!(err.contains("línea 2: DELETE (destructiva)"), "{err}");
        assert_eq!(w.value("p", "SELECT count(*) FROM t").unwrap(), 1);
    }

    /// A database bound to a project environment that asks before running
    /// is production too, as in the app.
    #[test]
    fn run_on_a_confirm_run_environment_needs_the_flag() {
        let w = w("run-prod-env");
        let repo = w.dir.join("proyecto");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join(".dbine.json"),
            r#"{"environments": [{"name": "prod", "confirm_run": true}]}"#,
        )
        .unwrap();
        w.state
            .store
            .save_project(&dbine_core::Project {
                id: "p".into(),
                name: "tienda".into(),
                path: repo.to_string_lossy().into_owned(),
                binding: dbine_core::ProjectBinding {
                    environments: [(
                        "prod".to_string(),
                        dbine_core::ProjectTarget {
                            connection_id: "d".into(),
                            database: String::new(),
                        },
                    )]
                    .into_iter()
                    .collect(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap();
        let (code, _, err) = run_script(&w, "d", "UPDATE t SET a = 2 WHERE a = 1", &[]);
        assert_eq!(code, 2);
        assert!(
            err.contains("--yes-production") && err.contains("«tienda»"),
            "{err}"
        );
        assert_eq!(w.value("d", "SELECT a FROM t").unwrap(), 1);
        let (code, _, err) = run_script(
            &w,
            "d",
            "UPDATE t SET a = 2 WHERE a = 1",
            &["--yes-production"],
        );
        assert_eq!(code, 0, "{err}");
        assert_eq!(w.value("d", "SELECT a FROM t").unwrap(), 2);
    }

    #[test]
    fn run_on_production_reads_run_without_the_flag() {
        let w = w("run-prod-read");
        let (code, out, err) = run_script(&w, "p", "SELECT count(*) FROM t; -- DROP TABLE t", &[]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(has_table(&w, "p", "t"));
    }

    #[test]
    fn run_on_production_with_the_flag_runs() {
        let w = w("run-prod-yes");
        let (code, out, err) = run_script(
            &w,
            "p",
            "UPDATE t SET a = 2 WHERE a = 1",
            &["--yes-production"],
        );
        assert_eq!(code, 0, "{out}{err}");
        assert!(
            out.contains("Se ejecutó 1 sentencia (filas afectadas en total: 1)."),
            "{out}"
        );
        assert_eq!(w.value("p", "SELECT a FROM t").unwrap(), 2);
    }

    #[test]
    fn run_lists_destructive_statements_and_their_fate() {
        let w = w("run-destructive");
        let (code, out, err) = run_script(
            &w,
            "d",
            "CREATE TABLE x(a);\nDROP TABLE x;\nDELETE FROM missing;\nDROP TABLE t;",
            &["--json"],
        );
        assert_eq!(code, 2, "{err}");
        let j = json_of(&out);
        assert_eq!(j["ok"], false);
        let got: Vec<(String, u64, String, String)> = j["destructive"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["keyword"].as_str().unwrap().into(),
                    d["line"].as_u64().unwrap(),
                    d["statement"].as_str().unwrap().into(),
                    d["status"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("DROP".into(), 2, "DROP TABLE x".into(), "ran".into()),
                (
                    "DELETE".into(),
                    3,
                    "DELETE FROM missing".into(),
                    "failed".into()
                ),
                ("DROP".into(), 4, "DROP TABLE t".into(), "not_run".into()),
            ]
        );
        assert_eq!(j["errors"][0]["line"], 3);
        assert!(has_table(&w, "d", "t"));
        // Human: the summary goes to stderr, with each fate.
        let (code, out, err) = run_script(&w, "d", "DROP TABLE t;\nSELECT * FROM missing;", &[]);
        assert_eq!((code, out.as_str()), (2, ""));
        assert!(err.contains("Sentencias destructivas del script:"), "{err}");
        assert!(err.contains("línea 1: DROP TABLE t — ejecutada"), "{err}");
        assert!(err.contains("línea 2: "), "{err}");
    }

    #[test]
    fn destructive_report_without_units() {
        let sql = "DROP TABLE a;\nDELETE FROM b";
        let found = vec![
            UnsafeStatement {
                keyword: "DROP".into(),
                start: 0,
                end: 12,
                line: 1,
            },
            UnsafeStatement {
                keyword: "DELETE".into(),
                start: 14,
                end: sql.len(),
                line: 2,
            },
        ];
        let mut out = QueryOutcome::default();
        let all = |r: &[DestructiveItem], s: Fate| r.iter().all(|d| d.status == s);
        let report = destructive_report(None, &found, sql, &out, None);
        assert!(all(&report, Fate::Ran));
        assert_eq!(report[1].statement, "DELETE FROM b");
        out.push_error(ScriptError::new("x"));
        assert!(all(
            &destructive_report(None, &found, sql, &out, None),
            Fate::Unknown
        ));
        // A long statement is cut.
        let long = format!("DELETE FROM {}", "x".repeat(300));
        let one = [UnsafeStatement {
            keyword: "DELETE".into(),
            start: 0,
            end: long.len(),
            line: 1,
        }];
        let r = destructive_report(None, &one, &long, &QueryOutcome::default(), None);
        assert_eq!(r[0].statement.chars().count(), 120);
        assert!(r[0].statement.ends_with('…'));
    }

    #[test]
    fn run_atomic_rolls_back_on_error() {
        let w = w("run-atomic-fail");
        let (code, out, err) = run_script(
            &w,
            "d",
            "CREATE TABLE y(a); INSERT INTO y VALUES (1); INSERT INTO missing VALUES (1)",
            &["--atomic", "--json"],
        );
        assert_eq!(code, 2, "{err}");
        let j = json_of(&out);
        assert_eq!(j["atomic"], true);
        assert_eq!(j["committed"], false);
        assert!(!has_table(&w, "d", "y"));
    }

    /// Rolled back by --atomic: "deshecha", not "ejecutada".
    #[test]
    fn run_atomic_reports_what_it_rolled_back() {
        let w = w("run-atomic-undone");
        let script = "DROP TABLE t;\nINSERT INTO missing VALUES (1);";
        let (code, out, err) = run_script(&w, "d", script, &["--atomic", "--json"]);
        assert_eq!(code, 2, "{err}");
        let j = json_of(&out);
        assert_eq!(j["destructive"][0]["status"], "rolled_back", "{j}");
        assert_eq!(j["destructive"][0]["keyword"], "DROP");
        assert_eq!(j["undone"], "all");
        assert!(has_table(&w, "d", "t"));
        let (code, out, err) = run_script(&w, "d", script, &["--atomic"]);
        assert_eq!((code, out.as_str()), (2, ""));
        assert!(err.contains("línea 1: DROP TABLE t — deshecha"), "{err}");
        assert!(
            err.contains("Transacción deshecha: el script no se aplicó."),
            "{err}"
        );
        // Without --atomic it ran, and it's gone.
        let (_, out, _) = run_script(&w, "d", script, &["--json"]);
        assert_eq!(json_of(&out)["destructive"][0]["status"], "ran");
        assert!(!has_table(&w, "d", "t"));
    }

    /// Where structure statements commit by themselves, only the data
    /// changes after the last one that ran are rolled back; the session's
    /// word, where it has one, decides first.
    #[test]
    fn rolled_back_data_only_after_the_last_structure_statement() {
        let mysql = dbine_drivers::find("mysql").unwrap();
        let sql = "CREATE TABLE z (x INTEGER);\nDELETE FROM a;\nDROP TABLE c;\nDELETE FROM b;\nINSERT INTO missing VALUES (1);";
        let units = script_units(RunMode::Auto, mysql.as_ref(), sql).unwrap();
        assert_eq!(units.len(), 5);
        let found = destructive(mysql.as_ref(), sql);
        let mut out = QueryOutcome::default();
        let mut e = ScriptError::new("no such table: missing");
        e.statement = Some(4);
        out.push_error(e);
        let fates = |undo: &Undo| -> Vec<(String, Fate)> {
            destructive_report(Some(&units), &found, sql, &out, Some(undo))
                .into_iter()
                .map(|d| (d.keyword, d.status))
                .collect()
        };
        let d = mysql.script_dialect();
        let undo = Undo::new(&units, &d, vec![None; 5], Some(4), false);
        assert_eq!(
            fates(&undo),
            [
                ("DELETE".to_string(), Fate::Ran),
                ("DROP".into(), Fate::Ran),
                ("DELETE".into(), Fate::RolledBack)
            ]
        );
        // The session said the transaction was gone after the last DELETE.
        let undo = Undo::new(
            &units,
            &d,
            vec![None, None, None, Some(false), Some(false)],
            Some(4),
            false,
        );
        assert_eq!(fates(&undo)[2].1, Fate::Ran);
        // Transactional structure: everything that ran is undone.
        let undo = Undo::new(&units, &d, vec![Some(true); 5], Some(4), true);
        assert!(fates(&undo).iter().all(|(_, f)| *f == Fate::RolledBack));
    }

    /// The scripts --atomic can't keep in one transaction are refused
    /// before anything runs.
    #[test]
    fn run_atomic_refuses_what_it_cant_keep_in_a_transaction() {
        let w = w("run-atomic-refused");
        for script in [
            "DROP TABLE t;\nCOMMIT;\nINSERT INTO missing VALUES (1);",
            "VACUUM;",
            "BEGIN;\nDROP TABLE t;",
        ] {
            let (code, _, err) = run_script(&w, "d", script, &["--atomic"]);
            assert_eq!(code, 2, "{script}");
            assert!(err.contains("--atomic no puede con este script"), "{err}");
            assert!(has_table(&w, "d", "t"), "nothing ran: {script}");
        }
    }

    #[test]
    fn run_atomic_commits() {
        let w = w("run-atomic-ok");
        let (code, out, err) = run_script(
            &w,
            "d",
            "CREATE TABLE y(a); INSERT INTO y VALUES (1)",
            &["--atomic", "--json"],
        );
        assert_eq!(code, 0, "{err}");
        let j = json_of(&out);
        assert_eq!(j["committed"], true);
        assert_eq!(j["warnings"], json!([]), "SQLite's DDL is transactional");
        assert_eq!(w.value("d", "SELECT count(*) FROM y").unwrap(), 1);
    }

    #[test]
    fn run_atomic_needs_manual_transactions() {
        let w = w("run-atomic-redis");
        w.state
            .store
            .save_connection(&SavedConnection {
                id: "r".into(),
                name: "cache".into(),
                color: None,
                config: ConnectionConfig {
                    driver: "redis".into(),
                    host: "127.0.0.1".into(),
                    port: 1,
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: Vec::new(),
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        let (code, _, err) = run_script(&w, "r", "SET a 1", &["--atomic"]);
        assert_eq!(code, 2);
        assert!(
            err.contains("--atomic") && err.contains("transacciones manuales"),
            "{err}"
        );
    }

    #[test]
    fn run_prints_no_rows() {
        let w = w("run-rows");
        for extra in [&[][..], &["--json"]] {
            let (code, out, err) = run_script(&w, "d", "SELECT 'centinela-7f3a' AS x", extra);
            assert_eq!(code, 0, "{err}");
            assert!(!out.contains("centinela-7f3a") && !err.contains("centinela-7f3a"));
        }
    }

    #[test]
    fn empty_scripts_are_refused() {
        let w = w("run-empty");
        let (code, _, err) = run_script(&w, "d", "  \n", &[]);
        assert_eq!(code, 2);
        assert!(err.contains("vacío"), "{err}");
    }

    /// docs/engine-support.md lists every engine `--atomic` runs on, and
    /// those whose structure statements are rolled back with the rest.
    #[test]
    fn atomic_engines_match_the_docs() {
        let docs = include_str!("../../../docs/engine-support.md");
        let listed = |head: &str| -> std::collections::BTreeSet<&str> {
            let row = docs
                .lines()
                .find(|l| l.starts_with(head))
                .unwrap_or_else(|| panic!("the row {head}"));
            row.split('|')
                .nth(2)
                .and_then(|cell| cell.rsplit_once(": "))
                .map(|(_, names)| names.trim().split(", ").collect())
                .unwrap_or_default()
        };
        let atomic: Vec<_> = dbine_drivers::all()
            .iter()
            .filter(|d| d.supports_manual_transactions())
            .collect();
        let names = |f: &dyn Fn(&&std::sync::Arc<dyn dbine_driver::Driver>) -> bool| {
            atomic
                .iter()
                .filter(|d| f(d))
                .map(|d| d.info().name)
                .collect::<std::collections::BTreeSet<_>>()
        };
        for (head, want) in [
            ("| `run --atomic` |", names(&|_| true)),
            (
                "| `run --atomic`: structure statements rolled back |",
                names(&|d| d.rename_spec().is_some_and(|s| s.transactional)),
            ),
        ] {
            assert_eq!(
                listed(head),
                want,
                "docs/engine-support.md {head} should list: {}",
                want.iter().copied().collect::<Vec<_>>().join(", ")
            );
        }
    }

    mod live {
        use super::super::super::testing::{cli, json_of, live_state as state_for};
        use crate::state::AppState;
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// `run --connection live --file <sql> --json [extra…]`.
        fn script(state: &AppState, sql: &str, extra: &[&str]) -> (i32, serde_json::Value) {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "dbine-cli-live-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("s.sql");
            std::fs::write(&file, sql).unwrap();
            let mut args = vec![
                "run",
                "--connection",
                "live",
                "--file",
                file.to_str().unwrap(),
                "--json",
            ];
            args.extend_from_slice(extra);
            let (code, out, err, _) = cli(state, &args);
            let _ = std::fs::remove_dir_all(&dir);
            assert!(!out.is_empty(), "{err}");
            (code, json_of(&out))
        }

        const SCRIPT: &str = "CREATE TABLE cli_p09_a(a int); INSERT INTO cli_p09_a VALUES (1); INSERT INTO cli_p09_missing VALUES (1)";

        fn exists(state: &AppState, extra: &[&str]) -> bool {
            script(state, "SELECT count(*) FROM cli_p09_a", extra).0 == 0
        }

        /// The rows of `query` on database `db`, as CSV (`dbine export --out -`).
        fn rows(state: &AppState, db: &str, query: &str) -> String {
            let (code, _, err, data) = cli(
                state,
                &[
                    "export",
                    "--connection",
                    "live",
                    "--database",
                    db,
                    "--query",
                    query,
                    "--out",
                    "-",
                ],
            );
            assert_eq!(code, 0, "{query}: {err}");
            data.text()
        }

        fn statuses(j: &serde_json::Value) -> Vec<(String, String)> {
            j["destructive"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    (
                        d["keyword"].as_str().unwrap_or_default().to_string(),
                        d["status"].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect()
        }

        #[test]
        #[ignore = "needs dbine-test-postgres"]
        fn cli_run_atomic_live_postgres() {
            let state = state_for(
                "DBINE_TEST_POSTGRES_URL",
                "postgres://postgres:pw@localhost:25010/postgres",
                "postgres",
            );
            let (code, j) = script(&state, SCRIPT, &["--atomic"]);
            // What PostgreSQL can't keep in the transaction is refused, and
            // nothing of it runs.
            let (drop_db, _) = script(
                &state,
                "DROP DATABASE IF EXISTS cli_p09_none;\nDELETE FROM cli_p09_b;",
                &["--atomic"],
            );
            let (commit, jc) = script(
                &state,
                "CREATE TABLE cli_p09_b(a int);\nCOMMIT;\nINSERT INTO cli_p09_missing VALUES (1)",
                &["--atomic"],
            );
            let b_left = script(&state, "SELECT count(*) FROM cli_p09_b", &[]).0 == 0;
            // A DELETE that ran inside the transaction is reported undone.
            let (undo_code, ju) = script(
                &state,
                "CREATE TABLE cli_p09_a(a int);\nDELETE FROM cli_p09_a;\nINSERT INTO cli_p09_missing VALUES (1)",
                &["--atomic"],
            );
            let left = exists(&state, &[]);
            script(
                &state,
                "DROP TABLE IF EXISTS cli_p09_a; DROP TABLE IF EXISTS cli_p09_b",
                &[],
            );
            assert_eq!(code, 2, "{j}");
            assert_eq!(j["committed"], false);
            assert_eq!(j["warnings"], serde_json::json!([]));
            assert_eq!(drop_db, 2);
            assert_eq!((commit, b_left), (2, false), "{jc}");
            assert!(
                jc["error"].as_str().unwrap_or_default().contains("COMMIT"),
                "{jc}"
            );
            assert_eq!(undo_code, 2, "{ju}");
            assert_eq!(
                statuses(&ju),
                [("DELETE".to_string(), "rolled_back".to_string())]
            );
            assert_eq!(ju["undone"], "all");
            assert!(!left, "PostgreSQL's DDL is rolled back");
        }

        #[test]
        #[ignore = "needs dbine-test-sqlserver"]
        fn cli_run_atomic_live_sqlserver() {
            let state = state_for(
                "DBINE_TEST_SQLSERVER_URL",
                "mssql://sa:Pw_12345!@localhost:25013",
                "sqlserver",
            );
            // Its own table in tempdb (a database of its own needs the
            // `model` database free, which other suites may hold).
            let db = ["--database", "tempdb"];
            script(&state, "DROP TABLE IF EXISTS cli_p09_a", &[db[0], db[1]]);
            let (refused, jr) = script(
                &state,
                "CREATE DATABASE cli_p09_x\nGO\nSELECT 1\nGO\n",
                &["--atomic", db[0], db[1]],
            );
            let (undo_code, ju) = script(
                &state,
                "CREATE TABLE cli_p09_a (a int)\nGO\nDELETE FROM cli_p09_a\nGO\nINSERT INTO cli_p09_missing VALUES (1)\nGO\n",
                &["--atomic", db[0], db[1]],
            );
            let tables = rows(
                &state,
                "tempdb",
                "SELECT count(*) AS n FROM sys.tables WHERE name = 'cli_p09_a'",
            );
            let x_db = rows(
                &state,
                "",
                "SELECT count(*) AS n FROM sys.databases WHERE name = 'cli_p09_x'",
            );
            // A leading ALTER VIEW, which implicit transactions don't open
            // one for, is rolled back too.
            script(
                &state,
                "CREATE VIEW cli_p09_v AS SELECT 1 AS a",
                &[db[0], db[1]],
            );
            let (view_code, jv) = script(
                &state,
                "ALTER VIEW cli_p09_v AS SELECT 2 AS a\nGO\nINSERT INTO cli_p09_missing VALUES (1)\nGO\n",
                &["--atomic", db[0], db[1]],
            );
            let view = rows(&state, "tempdb", "SELECT a FROM cli_p09_v");
            script(&state, "DROP VIEW IF EXISTS cli_p09_v", &[db[0], db[1]]);
            // A procedure that turns implicit transactions off inside: its
            // INSERT is in the transaction opened before the first statement.
            script(
                &state,
                "CREATE TABLE cli_p09_t (a int)\nGO\nCREATE PROCEDURE cli_p09_p AS BEGIN SET IMPLICIT_TRANSACTIONS OFF; INSERT INTO cli_p09_t VALUES (1); END\nGO\n",
                &[db[0], db[1]],
            );
            let (proc_code, jp) = script(
                &state,
                "EXEC cli_p09_p\nGO\nINSERT INTO cli_p09_missing VALUES (1)\nGO\n",
                &["--atomic", db[0], db[1]],
            );
            let inserted = rows(&state, "tempdb", "SELECT count(*) AS n FROM cli_p09_t");
            // The transaction is open before the first statement runs.
            let (_, jo) = script(
                &state,
                "IF @@TRANCOUNT = 0 RAISERROR('sin transaccion', 16, 1)\nGO\nINSERT INTO cli_p09_missing VALUES (1)\nGO\n",
                &["--atomic", db[0], db[1]],
            );
            script(
                &state,
                "DROP PROCEDURE IF EXISTS cli_p09_p\nGO\nDROP TABLE IF EXISTS cli_p09_t\nGO\n",
                &[db[0], db[1]],
            );
            script(&state, "DROP TABLE IF EXISTS cli_p09_a", &[db[0], db[1]]);
            assert_eq!(refused, 2, "{jr}");
            assert!(
                jr["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("CREATE DATABASE"),
                "{jr}"
            );
            assert_eq!(x_db, "n\n0\n", "nothing ran");
            assert_eq!(undo_code, 2, "{ju}");
            assert_eq!(
                statuses(&ju),
                [("DELETE".to_string(), "rolled_back".to_string())]
            );
            assert_eq!(ju["undone"], "all");
            assert_eq!(tables, "n\n0\n", "SQL Server's DDL is rolled back");
            assert_eq!(view_code, 2, "{jv}");
            assert_eq!(view, "a\n1\n", "the ALTER VIEW was undone");
            assert_eq!(jv["undone"], "all", "{jv}");
            assert_eq!(proc_code, 2, "{jp}");
            assert_eq!(inserted, "n\n0\n", "the procedure's INSERT was undone");
            assert_eq!(jp["undone"], "unknown", "a procedure can commit: {jp}");
            assert!(!jo.to_string().contains("sin transaccion"), "{jo}");
            assert!(jo.to_string().contains("cli_p09_missing"), "{jo}");
        }

        #[test]
        #[ignore = "needs dbine-test-mysql"]
        fn cli_run_atomic_live_mysql() {
            let state = state_for(
                "DBINE_TEST_MYSQL_URL",
                "mysql://root:pw@localhost:25011",
                "mysql",
            );
            // A database of its own, dropped at the end.
            let (code, j) = script(&state, "CREATE DATABASE cli_p09_db", &[]);
            assert_eq!(code, 0, "{j}");
            let db = ["--database", "cli_p09_db"];
            let (code, j) = script(&state, SCRIPT, &["--atomic", db[0], db[1]]);
            let left = exists(&state, &db);
            script(
                &state,
                "CREATE TABLE t (x int); INSERT INTO t VALUES (1);",
                &[db[0], db[1]],
            );
            // MySQL commits before a structure statement, even one that fails.
            let (committed_code, jc) = script(
                &state,
                "UPDATE t SET x = 0;\nDROP TABLE cli_p09_missing;",
                &["--atomic", db[0], db[1]],
            );
            let after_update = rows(&state, "cli_p09_db", "SELECT x FROM t");
            // Only data until the failure: undone.
            let (undone_code, ju) = script(
                &state,
                "DELETE FROM t;\nINSERT INTO cli_p09_missing VALUES (1);",
                &["--atomic", db[0], db[1]],
            );
            let after_delete = rows(&state, "cli_p09_db", "SELECT x FROM t");
            script(&state, "DROP DATABASE cli_p09_db", &[]);
            assert_eq!(code, 2, "{j}");
            assert_eq!(j["committed"], false);
            assert_eq!(j["undone"], "part", "{j}");
            let warning = j["warnings"][0].as_str().unwrap_or_default();
            assert!(warning.contains("--atomic"), "{j}");
            assert!(left, "MySQL commits the CREATE TABLE by itself");
            assert_eq!(committed_code, 2, "{jc}");
            assert_eq!(
                statuses(&jc),
                [
                    ("UPDATE".to_string(), "ran".to_string()),
                    ("DROP".to_string(), "failed".to_string())
                ]
            );
            assert_eq!(jc["undone"], "part");
            assert_eq!(after_update, "x\n0\n", "the UPDATE was committed");
            assert_eq!(undone_code, 2, "{ju}");
            assert_eq!(
                statuses(&ju),
                [("DELETE".to_string(), "rolled_back".to_string())]
            );
            assert_eq!(ju["undone"], "all");
            assert_eq!(after_delete, "x\n0\n", "the DELETE was undone");
        }
    }
}
