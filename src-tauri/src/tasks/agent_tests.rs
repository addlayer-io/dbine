//! The agent step with a scripted model (commands/ai_loop.rs `fake`): the
//! connections it may use, the limits, the approvals on and off, with
//! DBine open or closed, its outputs and its alert.

use super::*;
use crate::commands::ai_loop::fake::Scripted;
use crate::mcp::approvals::Decision;
use crate::state::AppState;
use dbine_core::state::SavedConnection;
use dbine_core::tasks::{kinds, Notify, RunStatus, ScheduledTask, Step, TaskRun};
use dbine_core::StateStore;
use dbine_driver::ConnectionConfig;
use serde_json::json;

impl Model for Scripted {
    fn answer<'a>(
        &'a self,
        req: &'a ChatRequest,
        _cancel: &'a Cancel,
    ) -> BoxFut<'a, Result<String, AiError>> {
        Box::pin(self.answer(req))
    }
}

/// A model that never answers (the time limit's test).
struct Silent;

impl Model for Silent {
    fn answer<'a>(
        &'a self,
        _req: &'a ChatRequest,
        _cancel: &'a Cancel,
    ) -> BoxFut<'a, Result<String, AiError>> {
        Box::pin(std::future::pending())
    }
}

struct World {
    state: AppState,
    mcp: Arc<Inner>,
    dir: std::path::PathBuf,
    task: String,
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(envs) = TEST_ENV.lock().unwrap().as_mut() {
            envs.remove(&self.task);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Three SQLite files as connections: "ventas" and "stock" (tagged
/// `prod`), which the steps use, and "rrhh", which none does.
fn world(name: &str) -> World {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("dbine-agent-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // On disk, like the app's: the open app's lock sits next to it.
    let state = AppState::new(StateStore::open(&dir.join("dbine-state.sqlite")).unwrap());
    for (id, tags) in [
        ("ventas", vec![]),
        ("stock", vec!["prod".to_string()]),
        ("rrhh", vec![]),
    ] {
        let file = dir.join(format!("{id}.sqlite"));
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch(
                "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL); \
                 INSERT INTO people (name) VALUES ('ana'), ('beto');",
            )
            .unwrap();
        state
            .store
            .save_connection(&SavedConnection {
                id: id.into(),
                name: id.into(),
                color: None,
                config: ConnectionConfig {
                    driver: "sqlite".into(),
                    host: file.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags,
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
    }
    let mcp = McpRuntime::with_log(state.clone(), ActivityLog::in_memory())
        .inner
        .clone();
    World {
        state,
        mcp,
        dir,
        task: format!("agent-{name}-{n}"),
    }
}

impl World {
    /// The task, with `script` as the model's answers.
    fn script(&self, model: Arc<dyn Model>, interactive: bool) {
        TEST_ENV
            .lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(
                self.task.clone(),
                TestEnv {
                    model,
                    mcp: self.mcp.clone(),
                    interactive,
                },
            );
    }

    fn task(&self, steps: Vec<Step>) -> ScheduledTask {
        ScheduledTask {
            id: self.task.clone(),
            name: "Control diario".into(),
            enabled: true,
            steps,
            notify: Notify::Never,
            ..Default::default()
        }
    }

    fn agent(&self, extra: Value) -> Step {
        let mut config = json!({
            "provider": "ollama",
            "prompt": "Revisá la tabla people el {date}.",
            "connections": [
                { "connection_id": "ventas", "databases": [] },
                { "connection_id": "stock" }
            ],
            "folder": self.dir.join("out").to_string_lossy(),
            "file_name": "informe",
        });
        for (k, v) in extra.as_object().unwrap() {
            config[k] = v.clone();
        }
        Step {
            id: "ag".into(),
            kind: kinds::AI_AGENT.into(),
            name: "Revisión".into(),
            config,
            ..Default::default()
        }
    }

    async fn run(&self, steps: Vec<Step>) -> TaskRun {
        super::super::run_task(&self.state, None, &self.task(steps), "manual").await
    }

    fn count(&self, conn: &str) -> i64 {
        rusqlite::Connection::open(self.dir.join(format!("{conn}.sqlite")))
            .unwrap()
            .query_row("SELECT count(*) FROM people", [], |r| r.get(0))
            .unwrap()
    }

    fn log(&self) -> Vec<ActivityEntry> {
        self.mcp
            .activity
            .list(Some("Tarea «Control diario»"), None, 100)
            .unwrap()
    }
}

fn tool(name: &str, args: Value) -> String {
    format!(
        "<tool>{}</tool>",
        json!({ "name": name, "arguments": args })
    )
}

/// Reads the step's connections; another connection, or a database the
/// step doesn't list, is refused; the report and the outputs say it all.
#[tokio::test]
async fn agent_step_reads_only_its_connections() {
    let w = world("scope");
    let model = Arc::new(Scripted::new(&[
        &tool("list_connections", json!({})),
        &tool(
            "run_query",
            json!({ "connection": "ventas", "database": "", "query": "select count(*) as n from people" }),
        ),
        &tool(
            "describe_object",
            json!({ "connection": "rrhh", "database": "", "object": "people" }),
        ),
        "Hay 2 personas en ventas.",
    ]));
    w.script(model.clone(), false);
    let run = w.run(vec![w.agent(json!({}))]).await;
    assert_eq!(run.status, RunStatus::Ok, "{run:#?}");
    let step = &run.steps[0];
    assert_eq!(step.outputs["answer"], "Hay 2 personas en ventas.");
    assert_eq!(step.outputs["calls"], "3");
    assert_eq!(step.outputs["refused"], "0");
    assert!(step.alert.is_none());
    let report = std::fs::read_to_string(&step.outputs["file"]).unwrap();
    assert!(step.outputs["file"].ends_with("informe.md"));
    assert!(report.contains("Hay 2 personas en ventas."), "{report}");
    assert!(report.contains("| 2 | run_query | ventas |"), "{report}");
    assert!(
        report.contains("| 3 | describe_object | rrhh |"),
        "{report}"
    );
    // What the model got: only its connections, and a refusal for the other.
    let seen = model.seen.lock().unwrap();
    let after = |n: usize| seen[n].messages.last().unwrap().content.clone();
    assert!(
        after(1).contains("ventas") && after(1).contains("stock") && !after(1).contains("rrhh")
    );
    assert!(
        after(2).contains("<result>") && after(2).contains('2'),
        "{}",
        after(2)
    );
    assert!(after(3).contains("<error>") && after(3).contains("no es una de las de este paso"));
    // Its instructions and the task, with the variables filled in.
    assert!(seen[0].system.contains("raise_alert") && !seen[0].system.contains("- execute"));
    assert!(seen[0].messages[0]
        .content
        .contains("Revisá la tabla people el 20"));
    drop(seen);
    // A session of its own in the activity log, under the task's name.
    let log = w.log();
    assert!(log
        .iter()
        .any(|e| e.tool == AGENT_START && e.summary == "Revisión"));
    assert!(log.iter().any(|e| e.tool.starts_with("run_query:") && e.ok));
    assert!(log.iter().any(|e| e.tool == "describe_object" && !e.ok));
}

/// A database the step doesn't list is refused, and list_databases shows
/// only the listed ones.
#[tokio::test]
async fn agent_step_keeps_to_its_databases() {
    let w = world("dbs");
    let model = Arc::new(Scripted::new(&[
        &tool(
            "list_objects",
            json!({ "connection": "ventas", "database": "otra" }),
        ),
        "listo",
    ]));
    w.script(model.clone(), false);
    let step =
        w.agent(json!({ "connections": [{ "connection_id": "ventas", "databases": ["main"] }] }));
    let run = w.run(vec![step]).await;
    assert_eq!(run.status, RunStatus::Ok, "{run:#?}");
    let seen = model.seen.lock().unwrap();
    let answer = &seen[1].messages.last().unwrap().content;
    assert!(
        answer.contains("<error>") && answer.contains("«otra»"),
        "{answer}"
    );
}

/// The call limit and the time limit fail the step; a provider error too.
#[tokio::test]
async fn agent_step_limits_fail_the_step() {
    let w = world("limits");
    let ask = tool("list_connections", json!({}));
    let ask2 = tool("list_databases", json!({ "connection": "ventas" }));
    let ask3 = tool(
        "list_objects",
        json!({ "connection": "ventas", "database": "" }),
    );
    w.script(Arc::new(Scripted::new(&[&ask, &ask2, &ask3])), false);
    let run = w.run(vec![w.agent(json!({ "max_calls": 2 }))]).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert!(
        run.steps[0].summary.contains("más de 2 llamadas"),
        "{}",
        run.steps[0].summary
    );

    w.script(Arc::new(Silent), false);
    let run = w.run(vec![w.agent(json!({ "test_limit_ms": 200 }))]).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert!(
        run.steps[0].summary.contains("no terminó"),
        "{}",
        run.steps[0].summary
    );

    // The script runs out: the provider failed.
    w.script(Arc::new(Scripted::new(&[])), false);
    let run = w.run(vec![w.agent(json!({}))]).await;
    assert!(
        run.steps[0].summary.contains("proveedor de IA"),
        "{}",
        run.steps[0].summary
    );
    // A step without a prompt or connections doesn't start.
    let run = w.run(vec![w.agent(json!({ "connections": [] }))]).await;
    assert!(run.steps[0].summary.contains("al menos una conexión"));
}

/// With the approval setting on and DBine closed, a write is refused at
/// once: the model is told, the step lists it, nothing changes. Off, the
/// same write runs. A `prod` connection never takes it.
#[tokio::test]
async fn agent_step_writes_follow_the_setting_headless() {
    let w = world("headless");
    let write = tool(
        "execute",
        json!({ "connection": "ventas", "database": "", "code": "delete from people" }),
    );
    let prod = tool(
        "execute",
        json!({ "connection": "stock", "database": "", "code": "delete from people" }),
    );
    let model = Arc::new(Scripted::new(&[&write, &prod, "No pude borrar."]));
    w.script(model.clone(), false);
    let step = w.agent(json!({ "allow_writes": true }));
    let run = w.run(vec![step.clone()]).await;
    assert_eq!(run.status, RunStatus::Ok, "{run:#?}");
    let done = &run.steps[0];
    assert_eq!(done.outputs["refused"], "1");
    assert_eq!(done.messages.len(), 1);
    assert!(
        done.messages[0].contains("execute") && done.messages[0].contains("DBine está cerrado")
    );
    assert_eq!(w.count("ventas"), 2);
    assert_eq!(w.count("stock"), 2);
    {
        let seen = model.seen.lock().unwrap();
        assert!(seen[1]
            .messages
            .last()
            .unwrap()
            .content
            .contains("DBine está cerrado"));
        assert!(seen[2].messages.last().unwrap().content.contains("prod"));
        assert!(seen[0].system.contains("- execute"));
    }
    assert!(w.log().iter().any(|e| e.tool == "execute:no_user"));
    let report = std::fs::read_to_string(&done.outputs["file"]).unwrap();
    assert!(report.contains("no se ejecutó"), "{report}");

    // Off: it runs without asking.
    crate::mcp::policy::set(&w.state.store, false, false).unwrap();
    w.script(Arc::new(Scripted::new(&[&write, "Borré todo."])), false);
    let run = w.run(vec![step]).await;
    assert_eq!(run.steps[0].outputs["refused"], "0", "{run:#?}");
    assert_eq!(w.count("ventas"), 0);
    assert!(w
        .log()
        .iter()
        .any(|e| e.tool == "execute:no_approval" && e.ok));
}

/// Without "Permitir cambios" there's no execute, whatever the setting.
#[tokio::test]
async fn agent_step_reads_only_unless_the_step_allows_changes() {
    let w = world("readonly");
    crate::mcp::policy::set(&w.state.store, false, false).unwrap();
    let write = tool(
        "execute",
        json!({ "connection": "ventas", "database": "", "code": "delete from people" }),
    );
    // Not offered, so the request is the final answer: no call ran.
    w.script(Arc::new(Scripted::new(&[&write])), false);
    let run = w.run(vec![w.agent(json!({}))]).await;
    assert_eq!(run.steps[0].outputs["calls"], "0", "{run:#?}");
    assert_eq!(w.count("ventas"), 2);
    // Even a call that reaches the tools is refused.
    let caller = TaskCaller {
        task: "x".into(),
        client: McpClient {
            id: "task:x".into(),
            name: "Tarea «x»".into(),
            token_hash: String::new(),
            created_at: String::new(),
            last_used_at: None,
        },
        connections: vec![TaskScope {
            connection_id: "ventas".into(),
            databases: vec![],
        }],
        level: McpLevel::Read,
        rows: true,
        interactive: false,
        wait: Duration::from_secs(1),
        on_request: None,
    };
    let out = crate::mcp::tools::task_call(
        &w.mcp,
        &caller,
        "execute",
        &json!({ "connection": "ventas", "database": "", "code": "delete from people" }),
    )
    .await;
    assert!(
        out.failed && out.text.contains("Permitir cambios"),
        "{out:?}"
    );
    assert_eq!(w.count("ventas"), 2);
}

/// With DBine open and the setting on, a write waits for the user in
/// DBine's dialog (as the task's request) and runs once approved.
#[tokio::test]
async fn agent_step_asks_in_dbine_when_it_is_open() {
    let w = world("open");
    let write = tool(
        "execute",
        json!({ "connection": "ventas", "database": "", "code": "delete from people where name = 'ana'" }),
    );
    w.script(Arc::new(Scripted::new(&[&write, "Borré a ana."])), true);
    let mcp = w.mcp.clone();
    let answer = async move {
        for _ in 0..500 {
            if let Some(r) = mcp.approvals.pending().first() {
                assert_eq!(r.origin, crate::mcp::approvals::Origin::Task);
                assert_eq!(r.task.as_deref(), Some("Control diario"));
                assert_eq!(r.client, "Tarea «Control diario»");
                assert_eq!(r.timeout_secs, 120);
                mcp.approvals.answer(&r.id, Decision::Approve).unwrap();
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no request came");
    };
    let (run, _) = tokio::join!(
        w.run(vec![w.agent(
            json!({ "allow_writes": true, "approval_minutes": 2 })
        )]),
        answer
    );
    assert_eq!(run.steps[0].outputs["refused"], "0", "{run:#?}");
    assert_eq!(w.count("ventas"), 1);
    let log = w.log();
    assert!(log.iter().any(|e| e.tool == "execute:request"));
    assert!(log.iter().any(|e| e.tool == "execute:approved" && e.ok));
}

/// A remote model without "Permitir enviar datos al proveedor" gets the
/// structure only: no data tools, and a read of rows is refused.
#[tokio::test]
async fn agent_step_remote_model_gets_metadata_only() {
    let w = world("remote");
    let read = tool(
        "run_query",
        json!({ "connection": "ventas", "database": "", "query": "select name from people" }),
    );
    let c: Config =
        serde_json::from_value(json!({ "provider": "claude_code", "connections": [] })).unwrap();
    assert!(!offered(&c).contains(&"run_query") && offered(&c).contains(&"describe_object"));
    assert!(instructions("t", &c, &offered(&c), "es").contains("structure only"));
    assert!(instructions("t", &c, &offered(&c), "es").contains("Write the answer in Spanish."));
    let opted: Config = serde_json::from_value(
        json!({ "provider": "claude_code", "allow_data": true, "connections": [] }),
    )
    .unwrap();
    assert!(offered(&opted).contains(&"run_query"));
    // Asked anyway (not offered): it isn't a call, so nothing is read.
    w.script(Arc::new(Scripted::new(&[&read])), false);
    let run = w
        .run(vec![w.agent(json!({ "provider": "claude_code" }))])
        .await;
    assert_eq!(run.steps[0].outputs["calls"], "0", "{run:#?}");
}

/// A remote model's write (approvals off, so it runs) gets only whether it
/// worked unless the step lets it see data: an engine error quoting a
/// row's value stays in the activity log.
#[tokio::test]
async fn agent_step_remote_model_gets_no_write_details() {
    let w = world("remote-write");
    crate::mcp::policy::set(&w.state.store, false, false).unwrap();
    // SQLite's error names the file it couldn't open: a row's value here.
    let leak = tool(
        "execute",
        json!({ "connection": "ventas", "database": "", "code": "attach database '/dbine-no-such-dir/' || (select name from people where id = 1) as z" }),
    );
    let insert = tool(
        "execute",
        json!({ "connection": "ventas", "database": "", "code": "insert into people (name) values ('eva')" }),
    );
    for (allow_data, details) in [(false, false), (true, true)] {
        let model = Arc::new(Scripted::new(&[&leak, &insert, "listo"]));
        w.script(model.clone(), false);
        let step = w.agent(json!({
            "provider": "claude_code",
            "allow_writes": true,
            "allow_data": allow_data
        }));
        let run = w.run(vec![step]).await;
        assert_eq!(run.status, RunStatus::Ok, "{run:#?}");
        let seen = model.seen.lock().unwrap();
        let failed = &seen[1].messages.last().unwrap().content;
        let worked = &seen[2].messages.last().unwrap().content;
        assert!(failed.contains("<error>"), "{failed}");
        assert_eq!(failed.contains("ana"), details, "{failed}");
        assert!(worked.contains("<result>"), "{worked}");
        assert_eq!(worked.contains("1 rows affected"), details, "{worked}");
    }
    assert!(w.log().iter().any(|e| e.tool == "execute:no_approval"
        && e.error.as_deref().is_some_and(|x| x.contains("ana"))));
}

/// `raise_alert` sets the step's alert: a later "Solo si hay alertas" step
/// runs, and reads the agent's outputs, but not its answer in SQL.
#[tokio::test]
async fn agent_step_alert_and_outputs_reach_later_steps() {
    let w = world("alert");
    w.script(
        Arc::new(Scripted::new(&[
            &tool("raise_alert", json!({ "reason": "faltan filas en ventas" })),
            "Faltan filas.",
        ])),
        false,
    );
    let later = Step {
        id: "s2".into(),
        kind: kinds::RUN_SCRIPT.into(),
        config: json!({
            "connection_id": "rrhh",
            "database": "",
            "sql": "insert into people (name) values ('{steps.1.calls}|{steps.1.answer}')",
            "when": "alert"
        }),
        ..Default::default()
    };
    let mut task = w.task(vec![w.agent(json!({})), later]);
    // The script writes: approved as the user would when saving.
    task.approved_writes =
        super::super::task_fingerprint(&super::super::write_scope(&w.state, &task), &task);
    let run = super::super::run_task(&w.state, None, &task, "manual").await;
    assert_eq!(run.status, RunStatus::Ok, "{run:#?}");
    assert_eq!(
        run.steps[0].alert.as_deref(),
        Some("El agente avisó: faltan filas en ventas")
    );
    let report = std::fs::read_to_string(&run.steps[0].outputs["file"]).unwrap();
    assert!(report.contains("faltan filas en ventas"), "{report}");
    // The later step ran; `calls` went into its SQL, the answer didn't.
    let name: String = rusqlite::Connection::open(w.dir.join("rrhh.sqlite"))
        .unwrap()
        .query_row(
            "SELECT name FROM people ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(name, "1|{steps.1.answer}");
}

#[test]
fn an_agents_answer_is_database_text() {
    let mut vars = Vars::new();
    for (k, v) in [
        ("steps.1.answer", "x"),
        ("steps.1.file", "/tmp/a.md"),
        ("results", "r"),
        ("date", "2026-12-01"),
    ] {
        vars.insert(k.into(), v.into());
    }
    let kept = super::super::without_db_text(&vars);
    assert!(kept.contains_key("steps.1.file") && kept.contains_key("date"));
    assert!(!kept.contains_key("steps.1.answer") && !kept.contains_key("results"));
}

/// The app's side of the approvals a scheduled run asks for (mcp/relay.rs),
/// on the same store as the run, answering each request with `decision`.
fn open_dbine(w: &World, decision: Decision) -> tokio::task::JoinHandle<()> {
    use crate::mcp::relay;
    let app = McpRuntime::with_log(w.state.clone(), ActivityLog::in_memory())
        .inner
        .clone();
    // Open before the run starts: its lock, held until it's aborted.
    let lock = relay::GuiLock::try_take(&relay::lock_path(&app.state.store).unwrap())
        .unwrap()
        .unwrap();
    tokio::spawn(async move {
        let _open = lock;
        let mut shown = relay::Shown::new();
        loop {
            let now = chrono::Utc::now().timestamp_millis();
            relay::serve_once(&app, &mut shown, now);
            for r in app.approvals.pending() {
                assert_eq!(r.origin, crate::mcp::approvals::Origin::Task);
                assert_eq!(r.task.as_deref(), Some("Control diario"));
                let _ = app.approvals.answer(&r.id, decision);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
}

/// A run of the OS scheduler (a process apart, with no window) while
/// DBine is open: a change waits for the user's answer in DBine, through the
/// state store; approved it runs, rejected it doesn't; no key is left.
#[tokio::test]
async fn agent_step_scheduled_run_asks_the_open_dbine() {
    use crate::mcp::relay::{ANSWER_PREFIX, REQUEST_PREFIX};
    let w = world("relay");
    let delete = |who: &str| {
        tool(
            "execute",
            json!({ "connection": "ventas", "database": "", "code": format!("delete from people where name = '{who}'") }),
        )
    };
    let step = w.agent(json!({ "allow_writes": true, "approval_minutes": 1 }));

    let app = open_dbine(&w, Decision::Approve);
    w.script(
        Arc::new(Scripted::new(&[&delete("ana"), "Borré a ana."])),
        false,
    );
    let run = w.run(vec![step.clone()]).await;
    // Closed (its lock freed) before the next one opens.
    app.abort();
    let _ = app.await;
    assert_eq!(run.steps[0].outputs["refused"], "0", "{run:#?}");
    assert_eq!(w.count("ventas"), 1);
    let log = w.log();
    assert!(log.iter().any(|e| e.tool == "execute:request"), "{log:?}");
    assert!(log.iter().any(|e| e.tool == "execute:approved" && e.ok));

    let app = open_dbine(&w, Decision::Reject);
    let model = Arc::new(Scripted::new(&[&delete("beto"), "No pude."]));
    w.script(model.clone(), false);
    let run = w.run(vec![step]).await;
    // Closed (its lock freed) before the next one opens.
    app.abort();
    let _ = app.await;
    assert_eq!(run.steps[0].outputs["refused"], "1", "{run:#?}");
    assert_eq!(w.count("ventas"), 1);
    assert!(model.seen.lock().unwrap()[1]
        .messages
        .last()
        .unwrap()
        .content
        .contains("Rechazado"));
    assert!(w.log().iter().any(|e| e.tool == "execute:rejected"));
    for prefix in [REQUEST_PREFIX, ANSWER_PREFIX] {
        assert!(w.state.store.local_settings(prefix).unwrap().is_empty());
    }
}

/// DBine closed (its lock freed, as when it quits or crashes): refused at
/// once, without writing a request.
#[tokio::test]
async fn agent_step_scheduled_run_with_dbine_closed_refuses_at_once() {
    use crate::mcp::relay::{lock_path, GuiLock, REQUEST_PREFIX};
    let w = world("closed");
    let lock = lock_path(&w.state.store).unwrap();
    drop(GuiLock::try_take(&lock).unwrap().unwrap());
    let write = tool(
        "execute",
        json!({ "connection": "ventas", "database": "", "code": "delete from people" }),
    );
    w.script(Arc::new(Scripted::new(&[&write, "No pude."])), false);
    let started = std::time::Instant::now();
    let run = w.run(vec![w.agent(json!({ "allow_writes": true }))]).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(run.steps[0].outputs["refused"], "1", "{run:#?}");
    assert_eq!(w.count("ventas"), 2);
    assert!(w.log().iter().any(|e| e.tool == "execute:no_user"));
    assert!(w
        .state
        .store
        .local_settings(REQUEST_PREFIX)
        .unwrap()
        .is_empty());
}
