//! `dbine compare`: two schemas, each a live database, a snapshot, a
//! scripts folder or either of those at a git revision (point 7's sides),
//! read as expected (`--source`) → actual (`--target`). It reports what was
//! added, removed and changed; writes the HTML or Markdown report, the
//! script that makes the target like the source (in the target's driver,
//! whatever the target is), and applies it to a live target. A production
//! target asks for `--yes-production`.

use super::args::{CompareCmd, SideArg};
use super::labels::{labels, Section};
use super::{connections, one_line, Outcome, DIFFERENCES, ERROR, OK};
use crate::commands::compare::{
    production_gate, run_sync, script_file_text, sync_plan, sync_script_for, RunArgs,
};
use crate::commands::compare_report::{build_report, labels_of, render_html, render_markdown};
use crate::commands::compare_sources::{load_side, write_atomic, SideKind, SideSpec};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::state::SavedConnection;
use dbine_core::StateStore;
use dbine_schema::compare::Status;
use serde_json::json;
use std::path::Path;

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::BadRequest(msg.into())
}

/// A project by id, exact name, or name in any case (when only one has it).
fn project(store: &StateStore, text: &str) -> CommandResult<String> {
    let all = store.list_projects()?;
    if let Some(p) = all.iter().find(|p| p.id == text) {
        return Ok(p.id.clone());
    }
    let lower = text.to_lowercase();
    let exact: Vec<_> = all.iter().filter(|p| p.name == text).collect();
    let found: Vec<_> = if exact.is_empty() {
        all.iter()
            .filter(|p| p.name.to_lowercase() == lower)
            .collect()
    } else {
        exact
    };
    match found.as_slice() {
        [one] => Ok(one.id.clone()),
        [] if all.is_empty() => Err(CommandError::NotFound(format!(
            "no existe el proyecto «{text}»: DBine no tiene proyectos"
        ))),
        [] => Err(CommandError::NotFound(format!(
            "no existe el proyecto «{text}». Proyectos: {}",
            all.iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        many => Err(bad(format!(
            "hay {} proyectos con el nombre «{text}»: usá su id ({})",
            many.len(),
            many.iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// A side to load, and its saved connection when it's a live one (a
/// DBine Enterprise one is refused).
fn side_spec(
    store: &StateStore,
    side: &SideArg,
) -> CommandResult<(SideSpec, Option<SavedConnection>)> {
    Ok(match side {
        SideArg::Conn {
            connection,
            database,
        } => {
            let conn = connections::resolve(store, connection)?;
            (
                SideSpec::Live {
                    connection_id: conn.id.clone(),
                    database: database.clone(),
                    schemas: Vec::new(),
                },
                Some(conn),
            )
        }
        SideArg::Snapshot { path } => (SideSpec::Snapshot { path: path.clone() }, None),
        SideArg::Folder { path } => (SideSpec::Folder { path: path.clone() }, None),
        SideArg::Git {
            project: p,
            rev,
            path,
        } => (
            SideSpec::Git {
                project_id: project(store, p)?,
                rev: rev.clone(),
                path: path.clone(),
            },
            None,
        ),
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum ReportAs {
    Html,
    Markdown,
}

/// HTML for `.html`/`.htm`, Markdown for `.md`/`.markdown`.
fn report_as(path: &str) -> Option<ReportAs> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => Some(ReportAs::Html),
        "md" | "markdown" => Some(ReportAs::Markdown),
        _ => None,
    }
}

/// An item's status for the JSON, and its line of the summary (one whole
/// text per status, so each one is translated whole).
fn status_line(s: Status, kind: &str, key: &str) -> (&'static str, String) {
    // From a model, a snapshot or a repository: one line each, whatever it holds.
    let (kind, key) = (one_line(kind), one_line(key));
    match s {
        Status::OnlyRight => ("added", format!("  agregado en el destino: {kind} {key}")),
        Status::OnlyLeft => ("removed", format!("  quitado del destino: {kind} {key}")),
        _ => ("changed", format!("  cambiado en el destino: {kind} {key}")),
    }
}

pub(crate) async fn run(state: &AppState, cmd: CompareCmd) -> CommandResult<Outcome> {
    // What can be refused is refused before anything loads.
    if cmd.apply && !matches!(cmd.target, SideArg::Conn { .. }) {
        return Err(bad(
            "--apply solo escribe en una base en vivo (--target conn:…)",
        ));
    }
    let report_kind = match &cmd.report {
        Some(path) => Some(report_as(path).ok_or_else(|| {
            bad("--report tiene que ser un archivo .html o .md (.htm y .markdown también)")
        })?),
        None => None,
    };
    let (src_spec, src_conn) = side_spec(&state.store, &cmd.source)?;
    let (tgt_spec, tgt_conn) = side_spec(&state.store, &cmd.target)?;
    let mut warnings = Vec::new();
    if cmd.apply && cmd.atomic {
        // The target is live (checked above): its driver says what --atomic can do.
        let driver = crate::commands::schema::driver_of(
            state,
            &tgt_conn.as_ref().map(|c| c.id.clone()).unwrap_or_default(),
        )?;
        let engine = driver.info().name;
        if !driver.supports_manual_transactions() {
            return Err(bad(format!(
                "{engine} no admite transacciones manuales: --atomic no está disponible para esta conexión"
            )));
        }
        if !driver.rename_spec().is_some_and(|s| s.transactional) {
            warnings.push(format!(
                "en {engine} cada sentencia de estructura se confirma sola: --atomic no puede deshacer las anteriores si una falla"
            ));
        }
    }
    let mut live: Vec<String> = Vec::new();
    for c in src_conn.iter().chain(tgt_conn.iter()) {
        if !live.contains(&c.id) {
            live.push(c.id.clone());
        }
    }
    connections::ready(state, &live).await?;
    let src = load_side(state, &src_spec).await?;
    let tgt = load_side(state, &tgt_spec).await?;
    warnings.extend(src.warnings.iter().cloned());
    warnings.extend(tgt.warnings.iter().cloned());

    let texts = labels_of(&labels(
        &crate::tasks::i18n::ui_language(state),
        Section::CompareReport,
    ));
    let report = build_report(
        &src.model,
        &tgt.model,
        src.origin.clone(),
        tgt.origin.clone(),
        cmd.options,
        src.warnings.iter().chain(&tgt.warnings).cloned().collect(),
        &texts,
    );
    let count = |s: Status| report.items.iter().filter(|i| i.status == s).count();
    let (added, removed, changed) = (
        count(Status::OnlyRight),
        count(Status::OnlyLeft),
        count(Status::Changed),
    );
    let differences = report.items.len();
    let mut lines = vec![format!(
        "Se compara {} (origen) con {} (destino).",
        one_line(&src.origin.label),
        one_line(&tgt.origin.label)
    )];
    for origin in [&src.origin, &tgt.origin] {
        if let (SideKind::Git, Some(commit)) = (origin.kind, &origin.commit) {
            lines.push(format!("Revisión: {}", one_line(commit)));
        }
    }
    lines.push(format!(
        "En el destino: iguales {}, agregados {added}, quitados {removed}, cambiados {changed}.",
        report.equal
    ));
    let mut items = Vec::new();
    for it in &report.items {
        let (status, line) = status_line(it.status, &it.kind, &it.key);
        lines.push(line);
        items.push(json!({"kind": it.kind, "key": it.key, "status": status}));
    }
    let mut o = Outcome::default();
    if let (Some(path), Some(kind)) = (&cmd.report, report_kind) {
        let text = match kind {
            ReportAs::Html => render_html(&report, &texts),
            ReportAs::Markdown => render_markdown(&report, &texts),
        };
        write_atomic(Path::new(path), &text)?;
        lines.push(format!("Reporte guardado en {}", one_line(path)));
        o.data.insert("report".into(), path.as_str().into());
    }
    let mut exit = if cmd.fail_on_diff && differences > 0 {
        DIFFERENCES
    } else {
        OK
    };
    if cmd.script.is_some() || cmd.apply {
        let driver = dbine_drivers::find(&tgt.origin.driver).ok_or_else(|| {
            bad(format!(
                "esta versión no incluye el driver '{}'",
                tgt.origin.driver
            ))
        })?;
        let target_schemas = match &tgt_spec {
            SideSpec::Live { schemas, .. } => schemas.clone(),
            _ => Vec::new(),
        };
        let plan = sync_plan(
            &src.model,
            &tgt.model,
            &cmd.options,
            cmd.include_drops,
            &target_schemas,
        );
        let script = sync_script_for(driver.as_ref(), &plan)?;
        if let Some(path) = &cmd.script {
            let text = script_file_text(
                driver.as_ref(),
                &script,
                plan.only_target,
                cmd.include_drops,
            );
            write_atomic(Path::new(path), &text)?;
            lines.push(match script.statements.len() {
                1 => format!("Script de sincronización guardado en {path} (1 sentencia)"),
                n => format!("Script de sincronización guardado en {path} ({n} sentencias)"),
            });
            o.data.insert(
                "script".into(),
                json!({"path": path, "statements": script.statements.len(), "warnings": script.warnings}),
            );
        }
        if cmd.apply && !script.statements.is_empty() {
            let (conn, database) = match (&tgt_conn, &cmd.target) {
                (Some(c), SideArg::Conn { database, .. }) => (c, database.clone()),
                _ => {
                    return Err(bad(
                        "--apply solo escribe en una base en vivo (--target conn:…)",
                    ))
                }
            };
            let args = RunArgs {
                connection_id: conn.id.clone(),
                database: database.clone(),
                statements: script.statements.clone(),
                run_id: "cli".into(),
                atomic: cmd.atomic,
                close_database: None,
                confirm_production: cmd.yes_production,
                // The database's project environment too, as in the app.
                production: crate::commands::projects::production_of(
                    &state.store,
                    conn,
                    &database,
                )?
                .is_some(),
            };
            if let Some(items) = production_gate(driver.as_ref(), &conn.tags, &args) {
                let mut msg = format!(
                    "«{}» es de producción: agregá --yes-production para aplicar estas {} sentencias",
                    conn.name,
                    items.len()
                );
                for i in &items {
                    msg.push('\n');
                    msg.push_str(&if i.destructive {
                        format!(
                            "  {}. {} (destructiva: borra datos o la estructura)",
                            i.index + 1,
                            i.keyword
                        )
                    } else {
                        format!("  {}. {}", i.index + 1, i.keyword)
                    });
                }
                return Err(bad(msg));
            }
            let ran = run_sync(
                state,
                "cli:apply",
                &conn.id,
                &database,
                &script.statements,
                cmd.atomic,
                &|_| {},
            )
            .await?;
            lines.push(match ran.done {
                1 => "Se aplicó 1 sentencia en el destino.".to_string(),
                n => format!("Se aplicaron {n} sentencias en el destino."),
            });
            if let Some((i, why)) = &ran.failed {
                lines.push(format!("falló la sentencia {}: {why}", i + 1));
                if ran.rolled_back {
                    lines.push("Se deshizo todo: el destino quedó como estaba.".into());
                }
                exit = ERROR;
            }
            o.data.insert(
                "applied".into(),
                json!({
                    "done": ran.done,
                    "failed": ran.failed.as_ref().map(|(i, m)| json!({"index": i, "message": m})),
                    "rolled_back": ran.rolled_back,
                }),
            );
        } else if cmd.apply {
            lines.push("No hay nada que aplicar en el destino.".into());
            o.data.insert(
                "applied".into(),
                json!({"done": 0, "failed": null, "rolled_back": false}),
            );
        }
    }
    o.lines = lines;
    o.warnings = warnings;
    o.exit = exit;
    o.data.insert(
        "source".into(),
        serde_json::to_value(&src.origin).unwrap_or_default(),
    );
    o.data.insert(
        "target".into(),
        serde_json::to_value(&tgt.origin).unwrap_or_default(),
    );
    o.data.insert("differences".into(), differences.into());
    o.data.insert("added".into(), added.into());
    o.data.insert("removed".into(), removed.into());
    o.data.insert("changed".into(), changed.into());
    o.data.insert("equal".into(), report.equal.into());
    o.data.insert("items".into(), items.into());
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{cli, json_of, world, World};
    use crate::commands::compare_sources::{
        content_hash, save_snapshot, SnapshotSaveArgs, SnapshotSource,
    };
    use dbine_schema::scope::{ObjectKey, Pick, Scope};
    use dbine_schema::snapshot::{FileEntry, Snapshot};
    use serde_json::json;

    /// "a" has a table and a column more than "b"; `b_tags` are b's tags.
    fn ab(name: &str, b_tags: &[&str]) -> World {
        world(
            name,
            &[
                (
                    "a",
                    "base a",
                    "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT); CREATE TABLE extra (x INTEGER); INSERT INTO people (name) VALUES ('ana');",
                    &[],
                ),
                (
                    "b",
                    "base b",
                    "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL);",
                    b_tags,
                ),
            ],
        )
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

    /// `dbine snapshot` of `conn` into the world's folder.
    fn snapshot_of(w: &World, conn: &str, name: &str) -> std::path::PathBuf {
        let p = w.dir.join(format!("{name}.dbine-schema.json"));
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "snapshot",
                "--connection",
                conn,
                "--out",
                p.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "{err}");
        p
    }

    /// An object's name can't start a line of its own in the summary.
    #[test]
    fn names_are_shown_on_one_line() {
        let (_, line) = super::status_line(
            dbine_schema::compare::Status::OnlyLeft,
            "table",
            "x\n  agregado en el destino: table falsa\u{1b}[2J",
        );
        assert!(
            !line[1..].contains('\n') && !line.contains('\u{1b}'),
            "{line}"
        );
        assert!(line.contains("x\\n  agregado"), "{line}");
    }

    #[test]
    fn compare_two_live_databases() {
        let w = ab("compare-live", &[]);
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "compare", "--source", "conn:a", "--target", "conn:b", "--json",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let j = json_of(&out);
        assert_eq!(j["differences"], 2);
        assert_eq!(
            (
                j["removed"].clone(),
                j["changed"].clone(),
                j["added"].clone()
            ),
            (json!(1), json!(1), json!(0))
        );
        let items = j["items"].as_array().unwrap();
        assert!(
            items.iter().any(|i| i["kind"] == "table"
                && i["status"] == "removed"
                && i["key"].as_str().unwrap().contains("extra")),
            "{items:?}"
        );
        assert!(
            items
                .iter()
                .any(|i| i["status"] == "changed" && i["key"].as_str().unwrap().contains("people")),
            "{items:?}"
        );
        assert_eq!(j["source"]["kind"], "live");
        // Human: the counts and one line per object.
        let (code, out, _, _) = cli(
            &w.state,
            &["compare", "--source", "conn:a", "--target", "conn:b"],
        );
        assert_eq!(code, 0);
        assert!(
            out.contains("quitados 1") && out.contains("  quitado del destino: table "),
            "{out}"
        );
        // Nothing changed in either.
        assert!(!has_table(&w, "b", "extra"));
    }

    #[test]
    fn fail_on_diff_exits_1_and_0_when_equal() {
        let w = ab("compare-fail", &[]);
        let (code, out, _, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "conn:a",
                "--target",
                "conn:b",
                "--fail-on-diff",
                "--json",
            ],
        );
        assert_eq!(code, 1);
        let j = json_of(&out);
        assert_eq!(
            (j["exit"].clone(), j["ok"].clone()),
            (json!(1), json!(true))
        );
        let (code, out, _, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "conn:a",
                "--target",
                "conn:a",
                "--fail-on-diff",
                "--json",
            ],
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(json_of(&out)["differences"], 0);
    }

    #[test]
    fn scope_hides_what_the_snapshot_never_took() {
        let w = ab("compare-scope", &[]);
        let p = w.dir.join("people.dbine-schema.json");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let loaded = crate::commands::compare::load_model(
                &w.state,
                crate::commands::compare::LoadArgs {
                    connection_id: "b".into(),
                    database: String::new(),
                    schemas: Vec::new(),
                },
            )
            .await
            .unwrap();
            let people = loaded
                .model
                .tables
                .iter()
                .find(|t| t.name == "people")
                .unwrap();
            save_snapshot(
                &w.state,
                SnapshotSaveArgs {
                    path: p.to_string_lossy().into(),
                    source: SnapshotSource::Model {
                        model: loaded.model.clone(),
                        database: String::new(),
                        engine_version: None,
                        scope: Some(Scope {
                            schemas: Pick::All,
                            kinds: Pick::All,
                            objects: Pick::Only(vec![ObjectKey {
                                schema: people.schema.clone(),
                                kind: "table".into(),
                                name: "people".into(),
                            }]),
                        }),
                        managed: false,
                    },
                },
            )
            .await
            .unwrap();
        });
        drop(rt);
        rusqlite::Connection::open(w.file("b"))
            .unwrap()
            .execute_batch("CREATE TABLE t9 (x INTEGER);")
            .unwrap();
        let side = format!("snapshot:{}", p.display());
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                &side,
                "--target",
                "conn:b",
                "--fail-on-diff",
                "--json",
            ],
        );
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(json_of(&out)["differences"], 0);
    }

    #[test]
    fn snapshot_target_gets_a_script_in_its_driver() {
        let w = ab("compare-script", &[]);
        let b = snapshot_of(&w, "b", "b");
        let target = format!("snapshot:{}", b.display());
        let script = w.dir.join("s.sql");
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "conn:a",
                "--target",
                &target,
                "--script",
                script.to_str().unwrap(),
                "--json",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let text = std::fs::read_to_string(&script).unwrap();
        assert!(
            text.contains("CREATE TABLE") && text.contains("extra"),
            "{text}"
        );
        assert_eq!(json_of(&out)["script"]["path"], script.to_str().unwrap());
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "compare", "--source", "conn:a", "--target", &target, "--apply",
            ],
        );
        assert_eq!(code, 2);
        assert!(err.contains("--apply"), "{err}");
    }

    #[test]
    fn apply_on_production_needs_the_flag() {
        let w = ab("compare-apply", &["prod"]);
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "compare", "--source", "conn:a", "--target", "conn:b", "--apply",
            ],
        );
        assert_eq!(code, 2);
        assert!(
            err.contains("--yes-production") && err.contains("CREATE"),
            "{err}"
        );
        assert!(!has_table(&w, "b", "extra"), "nothing ran");
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "conn:a",
                "--target",
                "conn:b",
                "--apply",
                "--yes-production",
                "--json",
            ],
        );
        assert_eq!(code, 0, "{out}{err}");
        let j = json_of(&out);
        assert_eq!(j["applied"]["failed"], serde_json::Value::Null);
        assert!(has_table(&w, "b", "extra"));
        let (code, out, _, _) = cli(
            &w.state,
            &[
                "compare", "--source", "conn:a", "--target", "conn:b", "--json",
            ],
        );
        assert_eq!(code, 0);
        assert_eq!(json_of(&out)["differences"], 0, "{out}");
    }

    /// A target bound to a project environment that asks before running is
    /// production, as in the app.
    #[test]
    fn apply_on_a_confirm_run_environment_needs_the_flag() {
        let w = ab("compare-apply-env", &[]);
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
                            connection_id: "b".into(),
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
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "compare", "--source", "conn:a", "--target", "conn:b", "--apply",
            ],
        );
        assert_eq!(code, 2);
        assert!(err.contains("--yes-production"), "{err}");
        assert!(!has_table(&w, "b", "extra"), "nothing ran");
    }

    #[test]
    fn apply_atomic_on_sqlite() {
        let w = ab("compare-atomic", &[]);
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "compare", "--source", "conn:a", "--target", "conn:b", "--apply", "--atomic",
                "--json",
            ],
        );
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(
            json_of(&out)["warnings"],
            json!([]),
            "SQLite's DDL is transactional"
        );
        assert!(has_table(&w, "b", "extra"));
    }

    #[test]
    fn report_in_the_ui_language() {
        let w = ab("compare-report", &[]);
        w.state
            .store
            .set_setting("ui.language", Some(&json!("en")))
            .unwrap();
        let r = w.dir.join("r.md");
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "conn:a",
                "--target",
                "conn:b",
                "--report",
                r.to_str().unwrap(),
                "--json",
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert_eq!(json_of(&out)["report"], r.to_str().unwrap());
        let en: serde_json::Value =
            serde_json::from_str(include_str!("../../../web/src/locales/en/compare.json")).unwrap();
        let title = en["report"]["title"].as_str().unwrap();
        assert!(std::fs::read_to_string(&r).unwrap().contains(title));
        // HTML too, without external resources.
        let h = w.dir.join("r.html");
        let (code, _, _, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "conn:a",
                "--target",
                "conn:b",
                "--report",
                h.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0);
        let html = std::fs::read_to_string(&h).unwrap();
        assert!(html.contains(title) && !html.contains("http://") && !html.contains("https://"));
    }

    #[test]
    fn report_extension_is_checked_first() {
        let w = ab("compare-ext", &[]);
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "conn:nada",
                "--target",
                "conn:b",
                "--report",
                "r.pdf",
            ],
        );
        assert_eq!(code, 2);
        assert!(
            err.contains("--report") && !err.contains("no existe"),
            "{err}"
        );
    }

    #[test]
    fn enterprise_and_unknown_sides_are_refused() {
        let w = ab("compare-ent", &[]);
        let mut c = w.state.store.get_connection("a").unwrap().unwrap();
        c.id = "ent".into();
        c.name = "empresa".into();
        w.state.store.set_managed_connections(&[c]).unwrap();
        let (code, _, err, _) = cli(
            &w.state,
            &["compare", "--source", "conn:empresa", "--target", "conn:b"],
        );
        assert_eq!(code, 2);
        assert!(err.contains("DBine Enterprise"), "{err}");
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "git:nada:x.dbine-schema.json",
                "--target",
                "conn:b",
            ],
        );
        assert_eq!(code, 2);
        assert!(err.contains("proyecto"), "{err}");
    }

    #[test]
    fn git_side_records_the_commit() {
        if crate::commands::git_cli::git_path().is_err() {
            eprintln!("git not installed; skipping");
            return;
        }
        let w = ab("compare-git", &[]);
        let repo = w.dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let snap = snapshot_of(&w, "b", "b");
        std::fs::copy(&snap, repo.join("b.dbine-schema.json")).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["add", "b.dbine-schema.json"]);
        git(&["commit", "--quiet", "-m", "esquema"]);
        let head = git(&["rev-parse", "HEAD"]).trim().to_string();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(crate::commands::projects::link(
            &w.state.store,
            crate::commands::projects::LinkArgs {
                path: repo.to_string_lossy().into(),
                name: Some("esquemas".into()),
                init: false,
                binding: None,
            },
        ))
        .unwrap();
        drop(rt);
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "git:esquemas@HEAD:b.dbine-schema.json",
                "--target",
                "conn:b",
                "--json",
            ],
        );
        assert_eq!(code, 0, "{out}{err}");
        let j = json_of(&out);
        assert_eq!(j["source"]["commit"], head.as_str());
        assert_eq!(head.len(), 40);
        assert_eq!(j["differences"], 0);
        // A revision that would be an option to git is refused before git sees it.
        let (code, _, _, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "git:esquemas@--output=x:b.dbine-schema.json",
                "--target",
                "conn:b",
            ],
        );
        assert_eq!(code, 2);
        assert!(!repo.join("x").exists());
        // By the project's name in another case too.
        let (code, out, _, _) = cli(
            &w.state,
            &[
                "compare",
                "--source",
                "git:ESQUEMAS:b.dbine-schema.json",
                "--target",
                "conn:b",
                "--json",
            ],
        );
        assert_eq!(code, 0, "{out}");
    }

    #[test]
    fn folder_side_warns_about_hand_edits() {
        let w = ab("compare-folder", &[]);
        let snap = snapshot_of(&w, "a", "a");
        let folder = w.dir.join("scripts");
        std::fs::create_dir_all(folder.join("tablas")).unwrap();
        let script = b"CREATE TABLE extra (x INTEGER);\n";
        std::fs::write(folder.join("tablas/extra.sql"), script).unwrap();
        let mut model = Snapshot::read(&snap).unwrap();
        model.files = vec![FileEntry {
            path: "tablas/extra.sql".into(),
            sha256: content_hash(script),
            order: 1,
            object: None,
        }];
        std::fs::write(folder.join("model.dbine-schema.json"), model.to_json()).unwrap();
        let side = format!("folder:{}", folder.display());
        let (code, out, _, _) = cli(
            &w.state,
            &["compare", "--source", &side, "--target", "conn:a", "--json"],
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(json_of(&out)["warnings"], json!([]));
        let mut edited = script.to_vec();
        edited.push(b' ');
        std::fs::write(folder.join("tablas/extra.sql"), edited).unwrap();
        let (code, out, err, _) = cli(
            &w.state,
            &["compare", "--source", &side, "--target", "conn:a", "--json"],
        );
        assert_eq!(code, 0, "{out}{err}");
        let j = json_of(&out);
        assert!(
            j["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap().contains("editado a mano")),
            "{j}"
        );
        // Human: the warning goes to stderr.
        let (_, _, err, _) = cli(
            &w.state,
            &["compare", "--source", &side, "--target", "conn:a"],
        );
        assert!(err.contains("editado a mano"), "{err}");
    }

    mod live {
        use super::super::super::testing::{cli, json_of, live_run, live_state};
        use crate::state::AppState;

        /// Two databases of its own on "live": the source with a column and a
        /// table more. Applied with --atomic, the target ends up equal; both
        /// are dropped at the end.
        fn apply_between_databases(
            state: &AppState,
            drop: &str,
            extra: &[&str],
        ) -> serde_json::Value {
            for db in ["cli_p09_src", "cli_p09_dst"] {
                live_run(state, "", &drop.replace("{db}", db));
                assert_eq!(live_run(state, "", &format!("CREATE DATABASE {db}")), 0);
            }
            assert_eq!(
                live_run(
                    state,
                    "cli_p09_src",
                    "CREATE TABLE t (a int, b int); CREATE TABLE extra (x int)"
                ),
                0
            );
            assert_eq!(live_run(state, "cli_p09_dst", "CREATE TABLE t (a int)"), 0);
            let mut args = vec![
                "compare",
                "--source",
                "conn:live/cli_p09_src",
                "--target",
                "conn:live/cli_p09_dst",
                "--apply",
                "--atomic",
                "--json",
            ];
            args.extend_from_slice(extra);
            let (code, out, err, _) = cli(state, &args);
            let applied = if out.is_empty() {
                serde_json::json!({"err": err})
            } else {
                json_of(&out)
            };
            let mut again = vec![
                "compare",
                "--source",
                "conn:live/cli_p09_src",
                "--target",
                "conn:live/cli_p09_dst",
                "--fail-on-diff",
            ];
            again.extend_from_slice(extra);
            let (equal, eq_out, eq_err, _) = cli(state, &again);
            for db in ["cli_p09_src", "cli_p09_dst"] {
                live_run(state, "", &drop.replace("{db}", db));
            }
            assert_eq!(code, 0, "{applied}");
            assert_eq!(
                equal, 0,
                "the target is like the source: {applied}\n{eq_out}{eq_err}"
            );
            applied
        }

        #[test]
        #[ignore = "needs dbine-test-postgres"]
        fn cli_compare_apply_live_postgres() {
            let state = live_state(
                "DBINE_TEST_POSTGRES_URL",
                "postgres://postgres:pw@localhost:25010/postgres",
                "postgres",
            );
            let j =
                apply_between_databases(&state, "DROP DATABASE IF EXISTS {db} WITH (FORCE)", &[]);
            assert_eq!(j["warnings"], serde_json::json!([]), "{j}");
            assert_eq!(j["applied"]["rolled_back"], false);
        }

        #[test]
        #[ignore = "needs dbine-test-mysql"]
        fn cli_compare_apply_live_mysql() {
            let state = live_state(
                "DBINE_TEST_MYSQL_URL",
                "mysql://root:pw@localhost:25011",
                "mysql",
            );
            let j = apply_between_databases(
                &state,
                "DROP DATABASE IF EXISTS {db}",
                &["--ignore-schema"],
            );
            let warning = j["warnings"][0].as_str().unwrap_or_default();
            assert!(warning.contains("--atomic"), "{j}");
        }
    }
}
