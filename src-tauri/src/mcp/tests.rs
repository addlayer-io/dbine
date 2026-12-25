//! The server end to end: a real HTTP listener on a free port, a temporary
//! SQLite database as the connection, and an HTTP client speaking MCP.

use super::*;
use dbine_core::StateStore;
use dbine_driver::ConnectionConfig;
use serde_json::{json, Value};

fn conn(level: Option<&str>, tags: &[&str], read_only: bool) -> SavedConnection {
    SavedConnection {
        id: "c".into(),
        name: "c".into(),
        color: None,
        config: ConnectionConfig {
            driver: "sqlite".into(),
            read_only,
            ..Default::default()
        },
        save_password: false,
        folder_id: None,
        tags: tags.iter().map(|t| t.to_string()).collect(),
        mcp_level: level.map(Into::into),
        updated_at: String::new(),
    }
}

#[test]
fn mcp_effective_level_resolution() {
    use McpLevel::*;
    // The default applies without an override; the override wins.
    assert_eq!(
        effective_level(&conn(None, &[], false), Schema).level,
        Schema
    );
    assert_eq!(effective_level(&conn(None, &[], false), Read).level, Read);
    assert_eq!(
        effective_level(&conn(Some("disabled"), &[], false), Read).level,
        Disabled
    );
    assert_eq!(
        effective_level(&conn(Some("read"), &[], false), Schema).level,
        Read
    );
    assert_eq!(
        effective_level(&conn(Some("garbage"), &[], false), Schema).level,
        Schema
    );
    // prod (any case) and read-only cap at read, and say why.
    let prod = effective_level(&conn(Some("write"), &["PROD"], false), Schema);
    assert_eq!(
        prod,
        Effective {
            level: Read,
            cap: Some(Cap::Prod)
        }
    );
    let ro = effective_level(&conn(None, &[], true), Write);
    assert_eq!(
        ro,
        Effective {
            level: Read,
            cap: Some(Cap::ReadOnly)
        }
    );
    // Below the cap nothing changes.
    assert_eq!(
        effective_level(&conn(Some("schema"), &["prod"], true), Read),
        Effective {
            level: Schema,
            cap: None
        }
    );
    // Write is effective where no cap applies, from the override or the default.
    assert_eq!(
        effective_level(&conn(Some("write"), &[], false), Schema),
        Effective {
            level: Write,
            cap: None
        }
    );
    assert_eq!(effective_level(&conn(None, &[], false), Write).level, Write);
    assert_eq!(
        effective_level(&conn(None, &["prod"], false), Write),
        Effective {
            level: Read,
            cap: Some(Cap::Prod)
        }
    );
    // Every production tag caps, any case and spacing; a look-alike doesn't.
    for tag in ["production", " PRD ", "Producción"] {
        assert_eq!(
            effective_level(&conn(Some("write"), &[tag], false), Schema).cap,
            Some(Cap::Prod),
            "{tag}"
        );
    }
    assert_eq!(
        effective_level(&conn(Some("write"), &["preprod"], false), Schema).cap,
        None
    );
    assert!(check_override(Some("write")).is_ok() && check_level(Write).is_ok());
    assert!(check_override(Some("nope")).is_err());
    assert!(check_override(Some("read")).is_ok() && check_override(None).is_ok());
}

#[test]
fn mcp_token_hashing_and_verification() {
    let t = new_token();
    assert!(t.starts_with("dbine_") && t.len() == 6 + 64);
    assert_ne!(t, new_token());
    let h = hash_token(&t);
    assert_eq!(h.len(), 64);
    assert!(!h.contains(&t[6..]));
    assert!(verify_token(&t, &h));
    assert!(!verify_token(&new_token(), &h));
    assert!(!verify_token(&t, ""));
    // The known SHA-256 of "abc".
    assert_eq!(
        hash_token("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

struct Server {
    rt: McpRuntime,
    url: String,
    http: reqwest::Client,
    dir: std::path::PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn server() -> Server {
    // A counter too: tests start in parallel within the clock's resolution.
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dbine-mcp-test-{}-{}-{n}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("t.sqlite");
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch("CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL); INSERT INTO people (name) VALUES ('ana'), ('beto');")
            .unwrap();
    }
    let state = AppState::new(StateStore::open_in_memory().unwrap());
    let mut schema = conn(None, &[], false);
    schema.config.host = db.to_string_lossy().into_owned();
    schema.id = "schema-conn".into();
    schema.name = "solo esquema".into();
    let mut read = schema.clone();
    read.id = "read-conn".into();
    read.name = "lectura".into();
    read.mcp_level = Some("read".into());
    let mut hidden = schema.clone();
    hidden.id = "hidden-conn".into();
    hidden.name = "oculta".into();
    hidden.mcp_level = Some("disabled".into());
    for c in [&schema, &read, &hidden] {
        state.store.save_connection(c).unwrap();
    }
    let rt = McpRuntime::with_log(state, activity::ActivityLog::in_memory());
    let running = rt.start(0, false).unwrap();
    let url = format!("http://127.0.0.1:{}/mcp", running.port);
    *rt.inner.server.lock().unwrap() = Some(running);
    Server {
        rt,
        url,
        http: reqwest::Client::new(),
        dir,
    }
}

impl Server {
    async fn post(&self, token: &str, body: Value) -> reqwest::Response {
        self.http
            .post(&self.url)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn rpc(&self, token: &str, method: &str, params: Value) -> Value {
        let r = self
            .post(
                token,
                json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }),
            )
            .await;
        assert_eq!(r.status(), 200);
        r.json().await.unwrap()
    }

    async fn call(&self, token: &str, tool: &str, args: Value) -> (String, bool) {
        let v = self
            .rpc(
                token,
                "tools/call",
                json!({ "name": tool, "arguments": args }),
            )
            .await;
        let r = &v["result"];
        (
            r["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            r["isError"].as_bool().unwrap(),
        )
    }
}

#[tokio::test]
async fn mcp_server_end_to_end() {
    let s = server().await;
    let (claude, token) = s.rt.inner.create_client("Claude Code").unwrap();
    // Whether SQLite enforces reads on the server or they need the user's
    // approval, they run here without a dialog (the routing has its own tests).
    s.rt.inner
        .approvals
        .approve_all_for(&claude.id, approvals::ApprovalKind::Read);

    // initialize → tools/list
    let init = s.rpc(&token, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } })).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    let note = s
        .post(
            &token,
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
    assert_eq!(note.status(), 202);
    let tools = s.rpc(&token, "tools/list", json!({})).await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"run_query") && names.contains(&"describe_object"));

    // Only the visible connections, without paths.
    let (list, err) = s.call(&token, "list_connections", json!({})).await;
    assert!(!err, "{list}");
    assert!(
        list.contains("solo esquema") && list.contains("lectura") && !list.contains("oculta"),
        "{list}"
    );
    assert!(!list.contains("t.sqlite"), "{list}");

    // Structure works at the schema level.
    let (objects, err) = s
        .call(
            &token,
            "list_objects",
            json!({ "connection": "solo esquema", "database": "" }),
        )
        .await;
    assert!(!err && objects.contains("people"), "{objects}");
    let (desc, err) = s
        .call(
            &token,
            "describe_object",
            json!({ "connection": "solo esquema", "database": "", "object": "people" }),
        )
        .await;
    assert!(
        !err && desc.contains("name") && desc.contains("NOT NULL"),
        "{desc}"
    );

    // The schema level can't run queries.
    let (msg, err) = s.call(&token, "run_query", json!({ "connection": "solo esquema", "database": "", "query": "select * from people" })).await;
    assert!(err && msg.contains("lectura"), "{msg}");
    // A disabled connection isn't there at all.
    let (_, err) = s
        .call(
            &token,
            "list_objects",
            json!({ "connection": "oculta", "database": "" }),
        )
        .await;
    assert!(err);

    // The read level can, and writes are refused.
    let (rows, err) = s.call(&token, "run_query", json!({ "connection": "lectura", "database": "", "query": "select name from people order by id" })).await;
    assert!(
        !err && rows.contains("ana") && rows.contains("beto"),
        "{rows}"
    );
    let (rows, err) = s.call(&token, "run_query", json!({ "connection": "lectura", "database": "", "query": "select name from people order by id", "max_rows": 1 })).await;
    assert!(
        !err && rows.contains("ana") && !rows.contains("beto"),
        "{rows}"
    );
    let (msg, err) = s
        .call(
            &token,
            "run_query",
            json!({ "connection": "lectura", "database": "", "query": "delete from people" }),
        )
        .await;
    assert!(err && msg.contains("DELETE"), "{msg}");
    let (sample, err) = s
        .call(
            &token,
            "sample_rows",
            json!({ "connection": "lectura", "database": "", "object": "people", "limit": 5 }),
        )
        .await;
    assert!(!err && sample.contains("beto"), "{sample}");
    let (plan, err) = s.call(&token, "explain", json!({ "connection": "lectura", "database": "", "query": "select * from people where id = 1" })).await;
    assert!(!err && !plan.is_empty(), "{plan}");

    // Every call is in the log, with the client's name.
    let log =
        s.rt.inner
            .activity
            .list(Some("Claude Code"), Some("lectura"), 100)
            .unwrap();
    assert!(log.iter().any(|e| e.tool == "run_query:refused" && !e.ok));
    // A read says whether the server enforced it or it was approved.
    let read = |e: &&activity::ActivityEntry| {
        e.tool == "run_query:enforced" || e.tool == "run_query:auto_approved"
    };
    assert!(
        log.iter().filter(read).any(|e| e.ok && e.rows == Some(2)),
        "{log:?}"
    );

    // Wrong token → 401; revoked token → 401.
    let r = s
        .post(
            "dbine_wrong",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }),
        )
        .await;
    assert_eq!(r.status(), 401);
    let (c2, t2) = s.rt.inner.create_client("Codex").unwrap();
    assert_eq!(
        s.post(&t2, json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
            .await
            .status(),
        200
    );
    s.rt.inner.revoke_client(&c2.id).unwrap();
    assert_eq!(
        s.post(&t2, json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
            .await
            .status(),
        401
    );

    // A browser origin → 403, even with a good token.
    let r = s
        .http
        .post(&s.url)
        .bearer_auth(&token)
        .header("origin", "https://example.com")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
}

/// A write sent to the read tools is logged under its own step, `refused`,
/// so the session's notebook keeps it as text instead of a runnable cell.
/// A read that fails, or that the connection's level doesn't allow, isn't.
#[tokio::test]
async fn mcp_write_refused_by_a_read_tool_is_logged_as_refused() {
    let s = server().await;
    let (claude, token) = s.rt.inner.create_client("Claude Code").unwrap();
    s.rt.inner
        .approvals
        .approve_all_for(&claude.id, approvals::ApprovalKind::Read);
    let calls = [
        ("run_query", "lectura", "delete from people"),
        ("explain", "lectura", "update people set name = 'x'"),
        ("run_query", "lectura", "select * from nope"),
        ("run_query", "solo esquema", "select * from people"),
    ];
    for (tool, connection, query) in calls {
        let (msg, err) = s
            .call(
                &token,
                tool,
                json!({ "connection": connection, "database": "", "query": query }),
            )
            .await;
        assert!(err, "{tool} {query}: {msg}");
    }

    let log =
        s.rt.inner
            .activity
            .list(Some("Claude Code"), None, 100)
            .unwrap();
    let entry = |code: &str| {
        log.iter()
            .find(|e| e.code.as_deref() == Some(code))
            .unwrap_or_else(|| panic!("{code} not logged: {log:?}"))
    };
    let refused = entry("delete from people");
    assert_eq!(refused.tool, "run_query:refused");
    assert!(
        !refused.ok
            && refused
                .error
                .as_deref()
                .is_some_and(|e| e.contains("DELETE"))
    );
    let refused = entry("update people set name = 'x'");
    assert_eq!(refused.tool, "explain:refused");
    assert!(
        !refused.ok
            && refused
                .error
                .as_deref()
                .is_some_and(|e| e.contains("UPDATE"))
    );
    let failed = entry("select * from nope");
    assert!(
        !failed.ok && !failed.tool.ends_with(":refused"),
        "{failed:?}"
    );
    let not_allowed = entry("select * from people");
    assert!(
        !not_allowed.ok && not_allowed.tool == "run_query",
        "{not_allowed:?}"
    );

    // Nothing was written.
    let (rows, err) = s.call(&token, "run_query", json!({ "connection": "lectura", "database": "", "query": "select count(*) as n from people" })).await;
    assert!(!err && rows.contains('2'), "{rows}");
}

/// Answer the next write request with `decision` once it's pending.
async fn answer_next(rt: &McpRuntime, decision: approvals::Decision) {
    for _ in 0..400 {
        if let Some(r) = rt.inner.approvals.pending().first() {
            rt.inner.approvals.answer(&r.id, decision).unwrap();
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("no write request came");
}

#[tokio::test]
async fn mcp_write_needs_the_level_and_the_users_approval() {
    use approvals::Decision;
    let s = server().await;
    let (claude, token) = s.rt.inner.create_client("Claude Code").unwrap();
    let mut w = load_connection(&s, "read-conn");
    w.id = "write-conn".into();
    w.name = "escritura".into();
    w.mcp_level = Some("write".into());
    s.rt.inner.state.store.save_connection(&w).unwrap();
    let mut prod = w.clone();
    prod.id = "prod-conn".into();
    prod.name = "produccion".into();
    prod.tags = vec!["Producción".into()];
    s.rt.inner.state.store.save_connection(&prod).unwrap();
    s.rt.inner
        .approvals
        .approve_all_for(&claude.id, approvals::ApprovalKind::Read);
    let args = |conn: &str, code: &str| json!({ "connection": conn, "database": "", "code": code });

    // Below write (and on prod, capped at read) it's refused without asking.
    let (msg, err) = s
        .call(&token, "execute", args("lectura", "delete from people"))
        .await;
    assert!(err && msg.contains("escritura"), "{msg}");
    let (msg, err) = s
        .call(&token, "execute", args("produccion", "delete from people"))
        .await;
    assert!(err && msg.contains("«Producción»"), "{msg}");
    assert!(s.rt.inner.approvals.pending().is_empty());
    // The read tools keep refusing writes at the write level.
    let (msg, err) = s
        .call(
            &token,
            "run_query",
            json!({ "connection": "escritura", "database": "", "query": "delete from people" }),
        )
        .await;
    assert!(err && msg.contains("DELETE"), "{msg}");

    // Rejected: nothing runs.
    let (r, _) = tokio::join!(
        s.call(&token, "execute", args("escritura", "delete from people")),
        answer_next(&s.rt, Decision::Reject)
    );
    assert!(r.1 && r.0.contains("Rechazado"), "{}", r.0);
    let (rows, _) = s.call(&token, "run_query", json!({ "connection": "escritura", "database": "", "query": "select count(*) as n from people" })).await;
    assert!(rows.contains("\n2\n"), "{rows}");

    // Approved: it runs and says how many rows changed.
    let (r, _) = tokio::join!(
        s.call(
            &token,
            "execute",
            args("escritura", "insert into people (name) values ('carla')")
        ),
        answer_next(&s.rt, Decision::Approve)
    );
    assert!(
        !r.1 && r.0.contains("Aprobado") && r.0.contains("1 rows affected"),
        "{}",
        r.0
    );
    let req_seen =
        s.rt.inner
            .activity
            .list(Some("Claude Code"), Some("escritura"), 100)
            .unwrap();
    assert!(req_seen.iter().any(|e| e.tool == "execute:request"));
    assert!(req_seen
        .iter()
        .any(|e| e.tool == "execute:rejected" && !e.ok));
    assert!(req_seen
        .iter()
        .any(|e| e.tool == "execute:approved" && e.ok && e.rows == Some(1)));
    // The log keeps each call's whole code: what the session's notebook shows.
    let approved = req_seen
        .iter()
        .find(|e| e.tool == "execute:approved")
        .unwrap();
    assert_eq!(
        approved.code.as_deref(),
        Some("insert into people (name) values ('carla')")
    );
    let read = req_seen
        .iter()
        .find(|e| e.tool.starts_with("run_query:") && e.ok)
        .unwrap();
    assert_eq!(
        read.code.as_deref(),
        Some("select count(*) as n from people")
    );
    // All of it, so far, is one session of Claude Code's.
    let sessions =
        s.rt.inner
            .activity
            .sessions(Some("Claude Code"), None, 10)
            .unwrap();
    assert_eq!(sessions.len(), 1, "{sessions:#?}");
    assert!(sessions[0].writes >= 1 && sessions[0].rejected >= 1 && sessions[0].reads >= 1);
    assert!(sessions[0].connections.contains(&"escritura".to_string()));
    let calls =
        s.rt.inner
            .activity
            .calls("Claude Code", sessions[0].first_id, sessions[0].last_id)
            .unwrap();
    assert!(calls.windows(2).all(|w| w[0].id < w[1].id), "oldest first");
    assert!(calls
        .iter()
        .any(|e| e.tool == "execute:rejected" && e.code.as_deref() == Some("delete from people")));

    // Approve all: the next one runs without asking, until it's removed.
    let (r, _) = tokio::join!(
        s.call(
            &token,
            "execute",
            args("escritura", "update people set name = upper(name)")
        ),
        answer_next(&s.rt, Decision::ApproveAll)
    );
    assert!(!r.1, "{}", r.0);
    assert!(s
        .rt
        .inner
        .approvals
        .approves_all(&claude.id, approvals::ApprovalKind::Write));
    let (r, err) = s
        .call(
            &token,
            "execute",
            args("escritura", "delete from people where name = 'CARLA'"),
        )
        .await;
    assert!(!err && r.contains("1 rows affected"), "{r}");
    assert!(s
        .rt
        .inner
        .activity
        .list(Some("Claude Code"), None, 100)
        .unwrap()
        .iter()
        .any(|e| e.tool == "execute:auto_approved"));
    // Revoking the client ends approve-all.
    s.rt.inner.revoke_client(&claude.id).unwrap();
    assert!(!s
        .rt
        .inner
        .approvals
        .approves_all(&claude.id, approvals::ApprovalKind::Write));
    assert!(!s
        .rt
        .inner
        .approvals
        .approves_all(&claude.id, approvals::ApprovalKind::Read));
}

/// A read the engine can't enforce: an MCP client's waits for the user in
/// DBine's dialog (kind `read`, logged as a request); rejected or approved,
/// the answer comes back. The assistant's was approved in the chat.
#[tokio::test]
async fn mcp_unenforced_read_asks_the_user() {
    use super::reads::How;
    use super::tools::{approve_read, Who};
    use approvals::{ApprovalKind, Decision};
    let s = server().await;
    let (claude, _) = s.rt.inner.create_client("Claude Code").unwrap();
    let conn = load_connection(&s, "read-conn");
    let args = json!({ "connection": "lectura", "database": "", "query": "select * from people" });
    let inner = &s.rt.inner;

    let ask = || {
        approve_read(
            inner,
            Who::Mcp(&claude),
            "run_query",
            &args,
            &conn,
            "",
            "select * from people",
            false,
        )
    };
    let (r, _) = tokio::join!(ask(), async {
        for _ in 0..400 {
            if let Some(p) = inner.approvals.pending().first() {
                assert_eq!(p.kind, ApprovalKind::Read);
                assert_eq!(p.code, "select * from people");
                assert_eq!(p.connection, "lectura");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        answer_next(&s.rt, Decision::Reject).await
    });
    let refused = r.unwrap_err();
    assert_eq!(refused.phase, "rejected");
    assert!(refused.message.contains("Rechazado"), "{}", refused.message);
    let log = inner.activity.list(Some("Claude Code"), None, 100).unwrap();
    assert!(log.iter().any(|e| e.tool == "run_query:request"), "{log:?}");

    let (r, _) = tokio::join!(ask(), answer_next(&s.rt, Decision::Approve));
    assert_eq!(r.unwrap(), How::Approved);
    // Approving every read doesn't approve writes.
    let (r, _) = tokio::join!(ask(), answer_next(&s.rt, Decision::ApproveAll));
    assert_eq!(r.unwrap(), How::Approved);
    assert!(inner.approvals.approves_all(&claude.id, ApprovalKind::Read));
    assert!(!inner
        .approvals
        .approves_all(&claude.id, ApprovalKind::Write));
    assert_eq!(ask().await.unwrap(), How::AutoApproved);

    // DBine's assistant: approved in the chat, nothing pending here.
    assert_eq!(
        approve_read(
            inner,
            Who::Chat { approved: true },
            "run_query",
            &args,
            &conn,
            "",
            "select 1",
            false,
        )
        .await
        .unwrap(),
        How::ApprovedInChat
    );
    assert!(inner.approvals.pending().is_empty());
}

fn load_connection(s: &Server, id: &str) -> SavedConnection {
    s.rt.inner
        .state
        .store
        .list_connections()
        .unwrap()
        .into_iter()
        .find(|c| c.id == id)
        .unwrap()
}

/// DBine's own assistant (a local model): on its connection, whatever MCP's
/// level for it says (even hidden from MCP); rows only with "datos"; no
/// write on a read-only connection; every call logged as "Asistente de DBine".
#[tokio::test]
async fn assistant_reads_its_connection_at_the_chats_level() {
    let s = server().await;
    let hidden =
        s.rt.inner
            .state
            .store
            .list_connections()
            .unwrap()
            .into_iter()
            .find(|c| c.name == "oculta")
            .unwrap();
    let inner = &s.rt.inner;
    let (desc, err) = super::tools::assistant_call(
        inner,
        &hidden,
        "describe_object",
        &json!({ "database": "", "object": "people" }),
        false,
        true,
    )
    .await
    .parts();
    assert!(!err && desc.contains("name"), "{desc}");
    let (usage, err) = super::tools::assistant_call(
        inner,
        &hidden,
        "index_usage",
        &json!({ "database": "", "object": "people" }),
        false,
        true,
    )
    .await
    .parts();
    assert!(!err && usage.contains("indexes of people"), "{usage}");
    let (msg, err) = super::tools::assistant_call(
        inner,
        &hidden,
        "run_query",
        &json!({ "database": "", "query": "select name from people" }),
        false,
        true,
    )
    .await
    .parts();
    assert!(
        err && msg.contains("lectura"),
        "no rows without «datos»: {msg}"
    );
    let (rows, err) = super::tools::assistant_call(
        inner,
        &hidden,
        "run_query",
        &json!({ "database": "", "query": "select name from people order by id" }),
        true,
        true,
    )
    .await
    .parts();
    assert!(!err && rows.contains("ana"), "{rows}");
    let (msg, err) = super::tools::assistant_call(
        inner,
        &hidden,
        "run_query",
        &json!({ "database": "", "query": "delete from people" }),
        true,
        true,
    )
    .await
    .parts();
    assert!(err && msg.contains("DELETE"), "{msg}");
    // A read-only connection never takes the assistant's write.
    let mut read_only = hidden.clone();
    read_only.config.read_only = true;
    let (msg, err) = super::tools::assistant_call(
        inner,
        &read_only,
        "execute",
        &json!({ "database": "", "code": "delete from people" }),
        true,
        true,
    )
    .await
    .parts();
    assert!(err && msg.contains("solo lectura"), "{msg}");
    let log = inner
        .activity
        .list(Some("Asistente de DBine"), None, 100)
        .unwrap();
    assert!(log.len() >= 5, "{log:?}");
}

/// index_usage without an object sums up the whole database.
#[tokio::test]
async fn index_usage_overview_of_a_database() {
    let s = server().await;
    let conn =
        s.rt.inner
            .state
            .store
            .list_connections()
            .unwrap()
            .into_iter()
            .find(|c| c.name == "lectura")
            .unwrap();
    let (text, err) = super::tools::assistant_call(
        &s.rt.inner,
        &conn,
        "index_usage",
        &json!({ "database": "" }),
        true,
        true,
    )
    .await
    .parts();
    assert!(
        !err && text.contains("tables read") && text.contains("UNUSED"),
        "{text}"
    );
}

/// Neo4j through `run_query` and `explain`, against a live Neo4j 2025.10+
/// (`DBINE_TEST_NEO4J_2025_URL`, `user:pass@host:port`; the neo4j crate's
/// tests/vectors.rs says how to run a temporary one): a `CYPHER 25` read
/// that calls Neo4j's own functions, Cypher 25's vector functions among
/// them, runs at once in the READ access mode the server enforces (logged
/// `run_query:enforced`), asking nobody; a write is refused there and
/// writes nothing. Its nodes go at the end, passed or not.
#[tokio::test]
#[ignore = "needs Neo4j 2025: DBINE_TEST_NEO4J_2025_URL"]
async fn mcp_neo4j_cypher25_vector_reads_are_enforced_live() {
    use futures_util::FutureExt;
    let Ok(url) = std::env::var("DBINE_TEST_NEO4J_2025_URL") else {
        eprintln!("DBINE_TEST_NEO4J_2025_URL not set; skipping");
        return;
    };
    let (auth, hp) = url.rsplit_once('@').unwrap();
    let (user, pass) = auth.split_once(':').unwrap();
    let (host, port) = hp.rsplit_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: "neo4j".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        ..Default::default()
    };
    let s = server().await;
    let mut neo = conn(Some("read"), &[], false);
    neo.id = "neo4j-conn".into();
    neo.name = "grafo".into();
    neo.config = cfg.clone();
    s.rt.inner.state.store.save_connection(&neo).unwrap();
    s.rt.inner.state.typed_secrets.insert(
        neo.id.clone(),
        [("password".to_string(), pass.to_string())].into(),
    );
    let direct = ConnectionConfig {
        password: Some(pass.into()),
        ..cfg.clone()
    };
    let exec = |q: &'static str| {
        let c = direct.clone();
        async move {
            let mut s = dbine_drivers::open_session(&c, None).await.unwrap();
            let mut out = dbine_driver::QueryOutcome::default();
            s.execute(q, 10, &mut out).await.unwrap();
            out
        }
    };
    let cleanup = "MATCH (n) WHERE n:DbineMcpVec OR n:DbineMcpProbe DETACH DELETE n";
    exec(cleanup).await;
    let body = std::panic::AssertUnwindSafe(async {
        exec("CYPHER 25 CREATE (:DbineMcpVec {id: 1, e: vector([1, 0, 0], 3, FLOAT32)}), (:DbineMcpVec {id: 2, e: vector([0, 1, 0], 3, FLOAT32)})").await;
        let (_, token) = s.rt.inner.create_client("Claude Code").unwrap();
        s.rpc(&token, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } })).await;
        let call = |tool: &'static str, q: &'static str| {
            let token = token.clone();
            let s = &s;
            async move {
                // Asking the user would wait for an answer: it mustn't.
                tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    s.call(&token, tool, json!({ "connection": "grafo", "database": "", "query": q })),
                )
                .await
                .unwrap_or_else(|_| panic!("{tool} waited (an approval?): {q}"))
            }
        };
        let q = "CYPHER 25 MATCH (n:DbineMcpVec) RETURN n.id AS id, vector_distance(n.e, vector([1, 0, 0], 3, FLOAT32), EUCLIDEAN) AS d, vector_dimension_count(n.e) AS dims, vector_norm(n.e, EUCLIDEAN) AS norm, vector.similarity.cosine(n.e, [1.0, 0.0, 0.0]) AS sim ORDER BY d LIMIT 1";
        let (r, err) = call("run_query", q).await;
        assert!(!err, "{r}");
        assert!(!r.contains("Aprobado"), "{r}");
        eprintln!("neo4j run_query: {r}");
        let log = s.rt.inner.activity.list(Some("Claude Code"), None, 100).unwrap();
        assert!(
            log.iter().any(|e| e.tool == "run_query:enforced" && e.ok),
            "{log:?}"
        );
        assert!(s.rt.inner.approvals.pending().is_empty());
        // The vector index search, the same way.
        exec("CREATE VECTOR INDEX dbine_mcp_vec IF NOT EXISTS FOR (n:DbineMcpVec) ON n.e OPTIONS {indexConfig: {`vector.dimensions`: 3, `vector.similarity_function`: 'cosine'}}").await;
        exec("CALL db.awaitIndexes(60)").await;
        let (r, err) = call(
            "run_query",
            "CYPHER 25 CALL db.index.vector.queryNodes('dbine_mcp_vec', 1, vector([0, 1, 0], 3, FLOAT32)) YIELD node, score RETURN node.id AS id, score",
        )
        .await;
        assert!(!err, "{r}");
        // Its estimated plan, too.
        let (r, err) = call("explain", q).await;
        assert!(!err, "{r}");
        // A write is refused on the enforced path and writes nothing.
        let (r, err) = call("run_query", "CREATE (:DbineMcpProbe)").await;
        assert!(err, "{r}");
        let out = exec("MATCH (n:DbineMcpProbe) RETURN count(n) AS n").await;
        assert_eq!(out.results[0].rows[0][0], json!(0));
    })
    .catch_unwind()
    .await;
    exec(cleanup).await;
    exec("DROP INDEX dbine_mcp_vec IF EXISTS").await;
    if let Err(e) = body {
        std::panic::resume_unwind(e);
    }
}

/// The approval setting (Settings › AI) off: an MCP client's writes and
/// unenforced reads run without asking, logged as such; the levels and the
/// read-only and `prod` caps still apply. Back on, they ask again.
#[tokio::test]
async fn mcp_approval_setting_off_runs_without_asking() {
    use super::reads::How;
    use super::tools::{approve_read, Who};
    let s = server().await;
    let inner = &s.rt.inner;
    let (claude, token) = inner.create_client("Claude Code").unwrap();
    let mut w = load_connection(&s, "read-conn");
    w.id = "write-conn".into();
    w.name = "escritura".into();
    w.mcp_level = Some("write".into());
    inner.state.store.save_connection(&w).unwrap();
    let mut prod = w.clone();
    prod.id = "prod-conn".into();
    prod.name = "produccion".into();
    prod.tags = vec!["prod".into()];
    inner.state.store.save_connection(&prod).unwrap();
    assert!(policy::required(&inner.state), "on by default");
    policy::set(&inner.state.store, false, false).unwrap();
    let args = |conn: &str, code: &str| json!({ "connection": conn, "database": "", "code": code });

    // A write runs at once: nothing pending, logged as run without asking.
    let (r, err) = s
        .call(
            &token,
            "execute",
            args("escritura", "insert into people (name) values ('dani')"),
        )
        .await;
    assert!(
        !err && r.contains("sin pedir aprobación") && r.contains("1 rows affected"),
        "{r}"
    );
    assert!(inner.approvals.pending().is_empty());
    let log = inner.activity.list(Some("Claude Code"), None, 100).unwrap();
    assert!(
        log.iter()
            .any(|e| e.tool == "execute:no_approval" && e.ok && e.rows == Some(1)),
        "{log:?}"
    );
    assert!(!log.iter().any(|e| e.tool == "execute:request"));
    // The level and the caps still apply.
    let (msg, err) = s
        .call(&token, "execute", args("lectura", "delete from people"))
        .await;
    assert!(err && msg.contains("escritura"), "{msg}");
    let (msg, err) = s
        .call(&token, "execute", args("produccion", "delete from people"))
        .await;
    assert!(err && msg.contains("prod"), "{msg}");
    // An unenforced read doesn't ask either.
    let conn = load_connection(&s, "read-conn");
    let q = json!({ "connection": "lectura", "database": "", "query": "select 1" });
    let read = || {
        approve_read(
            inner,
            Who::Mcp(&claude),
            "run_query",
            &q,
            &conn,
            "",
            "select 1",
            false,
        )
    };
    assert_eq!(read().await.unwrap(), How::Unasked);
    assert_eq!(How::Unasked.phase(), "no_approval");
    assert!(inner.approvals.pending().is_empty());

    // Back on: the write waits for the user again.
    policy::set(&inner.state.store, false, true).unwrap();
    let (r, _) = tokio::join!(
        s.call(&token, "execute", args("escritura", "delete from people")),
        answer_next(&s.rt, approvals::Decision::Reject)
    );
    assert!(r.1 && r.0.contains("Rechazado"), "{}", r.0);
    let (r, _) = tokio::join!(read(), answer_next(&s.rt, approvals::Decision::Approve));
    assert_eq!(r.unwrap(), How::Approved);
}

/// DBine's assistant writes on its tab's connection: with the setting on
/// only what the user approved in the chat runs; off, it runs without
/// asking; a read-only or `prod` connection never takes it; a remote model
/// gets counts, never the rows a write returns.
#[tokio::test]
async fn assistant_writes_follow_the_approval_setting() {
    use super::tools::assistant_call;
    let s = server().await;
    let inner = &s.rt.inner;
    let conn = load_connection(&s, "schema-conn");
    let write = |code: &str| json!({ "database": "", "code": code });
    let count = || async {
        let (rows, _) = assistant_call(
            inner,
            &conn,
            "run_query",
            &json!({ "database": "", "query": "select count(*) as n from people" }),
            true,
            true,
        )
        .await
        .parts();
        rows
    };

    // On: approved in the chat, it runs.
    let (r, err) = assistant_call(
        inner,
        &conn,
        "execute",
        &write("insert into people (name) values ('eva')"),
        true,
        true,
    )
    .await
    .parts();
    assert!(!err && r.contains("1 rows affected"), "{r}");
    assert!(count().await.contains("\n3\n"));
    // On, but not approved (never happens: the chat asks first): nothing runs.
    let (r, err) = assistant_call(
        inner,
        &conn,
        "execute",
        &write("delete from people"),
        true,
        false,
    )
    .await
    .parts();
    assert!(err && r.contains("Rechazado"), "{r}");
    assert!(count().await.contains("\n3\n"));
    // The user rejected it in the chat: logged, not run.
    crate::mcp::write::assistant_rejected(inner, &conn, &write("delete from people"));

    // Off: it runs without asking, and a remote model gets only the counts.
    policy::set(&inner.state.store, false, false).unwrap();
    let (r, err) = assistant_call(
        inner,
        &conn,
        "execute",
        &write("insert into people (name) values ('zed') returning name"),
        false,
        false,
    )
    .await
    .parts();
    assert!(
        !err && r.contains("sin pedir aprobación") && !r.contains("zed"),
        "{r}"
    );
    assert!(count().await.contains("\n4\n"));
    // A `prod` connection: refused whatever the setting.
    let mut prod = conn.clone();
    prod.tags = vec!["prod".into()];
    let (r, err) = assistant_call(
        inner,
        &prod,
        "execute",
        &write("delete from people"),
        true,
        false,
    )
    .await
    .parts();
    assert!(err && r.contains("prod"), "{r}");
    assert!(count().await.contains("\n4\n"));

    let log = inner
        .activity
        .list(Some("Asistente de DBine"), None, 100)
        .unwrap();
    for step in [
        "execute:approved_in_chat",
        "execute:rejected",
        "execute:no_approval",
    ] {
        assert!(log.iter().any(|e| e.tool == step), "{step}: {log:?}");
    }
}

/// HelixDB through `run_query`, against `dbine-test-helixdb` (`DBINE_TEST_HELIXDB_URL`,
/// default `http://127.0.0.1:25096`; crates/drivers/helixdb/tests/integration.rs says how to run
/// it): a native read batch runs at once as a read the server enforces (logged
/// `run_query:enforced`), asking nobody; a mutation inside a read batch is refused there and
/// writes nothing; Cypher, which HelixDB only plans as a read, asks first. Its nodes go at the
/// end, passed or not.
#[tokio::test]
#[ignore = "needs dbine-test-helixdb"]
async fn mcp_helixdb_native_reads_are_enforced_live() {
    use futures_util::FutureExt;
    let url = std::env::var("DBINE_TEST_HELIXDB_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:25096".into());
    let cfg = ConnectionConfig {
        driver: "helixdb".into(),
        host: url,
        ..Default::default()
    };
    let s = server().await;
    let mut hx = conn(Some("read"), &[], false);
    hx.id = "helixdb-conn".into();
    hx.name = "helix".into();
    hx.config = cfg.clone();
    s.rt.inner.state.store.save_connection(&hx).unwrap();
    let exec = |q: String| {
        let c = cfg.clone();
        async move {
            let mut s = dbine_drivers::open_session(&c, None).await.unwrap();
            let mut out = dbine_driver::QueryOutcome::default();
            s.execute(&q, 10, &mut out).await.unwrap();
            assert!(out.error.is_none(), "{q}: {:?}", out.error);
            out
        }
    };
    const DOC: &str = "dbine_mcp_hx_doc";
    const PROBE: &str = "dbine_mcp_hx_probe";
    let drop = |label: &str| {
        format!(
            "POST /v2/query\n{{\"request_type\":\"write\",\"query\":{{\"write\":{{\"entries\":[{{\"query\":{{\"name\":\"d\",\"root\":{{\"drop\":{{\"input\":{{\"nodes_where\":{{\"predicate\":{{\"eq\":{{\"left\":{{\"property\":\"$label\"}},\"right\":{{\"constant\":{{\"string\":\"{label}\"}}}}}}}}}}}}}}}}}}}}],\"returns\":[\"d\"]}}}}}}"
        )
    };
    let cleanup = || async {
        exec(drop(DOC)).await;
        exec(drop(PROBE)).await;
    };
    cleanup().await;
    let body = std::panic::AssertUnwindSafe(async {
        exec(format!("CREATE (:{DOC} {{title: 'uno'}}), (:{DOC} {{title: 'dos'}})")).await;
        let (_, token) = s.rt.inner.create_client("Claude Code").unwrap();
        s.rpc(&token, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } })).await;
        let call = |q: String| {
            let token = token.clone();
            let s = &s;
            async move {
                // Asking the user would wait for an answer: it mustn't.
                tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    s.call(&token, "run_query", json!({ "connection": "helix", "database": "", "query": q })),
                )
                .await
                .unwrap_or_else(|_| panic!("run_query waited (an approval?): {q}"))
            }
        };
        let label_is = format!(
            "{{\"eq\":{{\"left\":{{\"property\":\"$label\"}},\"right\":{{\"constant\":{{\"string\":\"{DOC}\"}}}}}}}}"
        );
        let read = format!(
            "{{\"request_type\":\"read\",\"query\":{{\"read\":{{\"entries\":[{{\"query\":{{\"name\":\"docs\",\"root\":{{\"value_map\":{{\"input\":{{\"nodes_where\":{{\"predicate\":{label_is}}}}},\"properties\":[\"title\"]}}}}}}}}],\"returns\":[\"docs\"]}}}}}}"
        );
        for q in [read.clone(), format!("POST /v2/query\n{read}")] {
            let (r, err) = call(q).await;
            assert!(!err, "{r}");
            assert!(r.contains("uno") && r.contains("dos"), "{r}");
            assert!(!r.contains("Aprobado"), "{r}");
        }
        let log = s.rt.inner.activity.list(Some("Claude Code"), None, 100).unwrap();
        assert!(
            log.iter().any(|e| e.tool == "run_query:enforced" && e.ok),
            "{log:?}"
        );
        assert!(s.rt.inner.approvals.pending().is_empty());
        // A mutation inside a read batch: refused by the server, nothing written, nobody asked.
        let mutation = format!(
            "{{\"request_type\":\"read\",\"query\":{{\"read\":{{\"entries\":[{{\"query\":{{\"name\":\"w\",\"root\":{{\"add_n\":{{\"label\":\"{PROBE}\",\"properties\":[]}}}}}}}}],\"returns\":[\"w\"]}}}}}}"
        );
        let (r, err) = call(mutation).await;
        assert!(err, "{r}");
        assert!(r.contains("mutation"), "{r}");
        assert!(s.rt.inner.approvals.pending().is_empty());
        let out = exec(format!("MATCH (n:{PROBE}) RETURN count(n) AS c")).await;
        assert_eq!(out.results[0].rows[0][0], json!(0));
        // Cypher asks first: rejected, it doesn't run.
        let ask = s.call(
            &token,
            "run_query",
            json!({ "connection": "helix", "database": "", "query": format!("MATCH (d:{DOC}) RETURN d.title") }),
        );
        let ((r, err), _) = tokio::join!(ask, answer_next(&s.rt, approvals::Decision::Reject));
        assert!(err && r.contains("Rechazado"), "{r}");
    })
    .catch_unwind()
    .await;
    cleanup().await;
    if let Err(e) = body {
        std::panic::resume_unwind(e);
    }
}

/// An agent step that may use only the database `ventas` of a MySQL and a
/// SQL Server connection. The step's caller, with DBine closed.
fn ventas_only(state: &AppState) -> super::tools::TaskCaller {
    use super::tools::{TaskCaller, TaskScope};
    for (id, driver) in [("my", "mysql"), ("ms", "sqlserver")] {
        state
            .store
            .save_connection(&SavedConnection {
                id: id.into(),
                name: id.into(),
                color: None,
                config: ConnectionConfig {
                    driver: driver.into(),
                    // Nothing listens there: what isn't refused fails to connect.
                    host: "127.0.0.1".into(),
                    port: 1,
                    username: Some("u".into()),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
    }
    TaskCaller {
        task: "x".into(),
        client: McpClient {
            id: "task:x".into(),
            name: "Tarea «x»".into(),
            token_hash: String::new(),
            created_at: String::new(),
            last_used_at: None,
        },
        connections: ["my", "ms"]
            .into_iter()
            .map(|c| TaskScope {
                connection_id: c.into(),
                databases: vec!["ventas".into()],
            })
            .collect(),
        level: McpLevel::Write,
        rows: true,
        interactive: false,
        wait: std::time::Duration::from_secs(1),
        on_request: None,
    }
}

/// An agent step limited to `ventas`: SQL naming another database (or
/// switching to it) is refused before anything connects, on MySQL and on
/// SQL Server, for reads and writes; SQL DBine can't read with confidence
/// waits for the user's approval, even with approvals off, so with DBine
/// closed it's refused. Its own database, named or not, goes on.
#[tokio::test]
async fn agent_step_sql_keeps_to_its_databases() {
    use super::tools::task_call;
    let state = AppState::new(StateStore::open_in_memory().unwrap());
    let caller = ventas_only(&state);
    let rt = McpRuntime::with_log(state, activity::ActivityLog::in_memory());
    let inner = &rt.inner;
    // Approvals off: only the step's own rule can stop these.
    policy::set(&inner.state.store, false, false).unwrap();
    let read =
        |conn: &str, sql: &str| json!({ "connection": conn, "database": "ventas", "query": sql });
    let write =
        |conn: &str, sql: &str| json!({ "connection": conn, "database": "ventas", "code": sql });
    for (tool, args) in [
        ("run_query", read("my", "SELECT * FROM rrhh.empleados")),
        (
            "run_query",
            read("my", "select e.* from `rrhh`.empleados e"),
        ),
        ("run_query", read("ms", "SELECT * FROM rrhh.dbo.empleados")),
        ("run_query", read("ms", "SELECT * FROM [rrhh]..[empleados]")),
        ("explain", read("my", "SELECT * FROM rrhh.empleados")),
        ("run_query", read("my", "USE rrhh")),
        ("run_query", read("ms", "USE rrhh; SELECT * FROM empleados")),
        ("execute", write("my", "DELETE FROM rrhh.empleados")),
        (
            "execute",
            write(
                "ms",
                "INSERT INTO ventas.dbo.t SELECT * FROM rrhh.dbo.empleados",
            ),
        ),
        ("execute", write("my", "USE rrhh")),
        ("execute", write("my", "DROP DATABASE rrhh")),
    ] {
        let out = task_call(inner, &caller, tool, &args).await;
        assert!(
            out.failed && !out.refused && out.text.contains("«rrhh»"),
            "{tool} {args}: {out:?}"
        );
    }
    // What DBine can't read goes to the user: nobody to ask, so refused.
    for (tool, args) in [
        // A linked server's database: not this server's.
        (
            "run_query",
            read("ms", "SELECT * FROM otro.ventas.dbo.empleados"),
        ),
        // An alias named like the database, where a table goes.
        (
            "explain",
            read("my", "SELECT * FROM ventas.t AS rrhh, rrhh.empleados"),
        ),
        (
            "execute",
            write("ms", "EXEC sp_executesql N'DELETE FROM rrhh.dbo.empleados'"),
        ),
        (
            "execute",
            write(
                "my",
                "PREPARE s FROM 'DELETE FROM rrhh.empleados'; EXECUTE s",
            ),
        ),
    ] {
        let out = task_call(inner, &caller, tool, &args).await;
        assert!(
            out.failed && out.refused && out.text.contains("DBine está cerrado"),
            "{tool} {args}: {out:?}"
        );
    }
    let log = inner.activity.list(Some("Tarea «x»"), None, 100).unwrap();
    assert!(log.iter().any(|e| e.tool == "run_query:no_user"), "{log:?}");
    assert!(log.iter().any(|e| e.tool == "execute:no_user"), "{log:?}");
    // Its own database, named or not: not refused (here it fails to connect).
    for (tool, args) in [
        ("run_query", read("my", "SELECT * FROM ventas.t")),
        ("run_query", read("my", "SELECT * FROM t")),
        ("run_query", read("ms", "SELECT * FROM ventas.dbo.t")),
        ("run_query", read("ms", "SELECT * FROM dbo.t")),
        ("execute", write("my", "DELETE FROM ventas.t WHERE id = 1")),
        ("execute", write("ms", "DELETE FROM t WHERE id = 1")),
    ] {
        let out = task_call(inner, &caller, tool, &args).await;
        assert!(
            !out.refused && !out.text.contains("no es una de las de este paso"),
            "{tool} {args}: {out:?}"
        );
    }
}

/// A remote model's `execute` (approvals off, so it runs) gets only
/// whether it worked: the counts and an engine error that quotes a row's
/// value stay for the user, in the chat's tool line and the activity log.
/// A local model gets them.
#[tokio::test]
async fn remote_model_gets_only_whether_a_write_worked() {
    use super::tools::assistant_call;
    let s = server().await;
    let inner = &s.rt.inner;
    let conn = load_connection(&s, "schema-conn");
    policy::set(&inner.state.store, false, false).unwrap();
    // SQLite's error names the file it couldn't open: a row's value here.
    let leak = json!({ "database": "", "code": "attach database '/dbine-no-such-dir/' || (select name from people where id = 1) as z" });
    let r = assistant_call(inner, &conn, "execute", &leak, false, false).await;
    assert!(
        r.failed && !r.text.contains("ana") && r.text.contains("Falló"),
        "{r:?}"
    );
    assert!(
        r.withheld.as_deref().is_some_and(|w| w.contains("ana")),
        "{r:?}"
    );
    let log = inner
        .activity
        .list(Some("Asistente de DBine"), None, 100)
        .unwrap();
    assert!(
        log.iter().any(|e| e.tool == "execute:no_approval"
            && e.error.as_deref().is_some_and(|x| x.contains("ana"))),
        "{log:?}"
    );
    let insert = json!({ "database": "", "code": "insert into people (name) values ('eva')" });
    let r = assistant_call(inner, &conn, "execute", &insert, false, false).await;
    assert!(
        !r.failed && !r.text.contains("rows affected") && !r.text.contains("statement"),
        "{r:?}"
    );
    assert!(
        r.withheld
            .as_deref()
            .is_some_and(|w| w.contains("1 rows affected")),
        "{r:?}"
    );
    // A local model gets the error and the counts.
    let r = assistant_call(inner, &conn, "execute", &leak, true, false).await;
    assert!(
        r.failed && r.text.contains("ana") && r.withheld.is_none(),
        "{r:?}"
    );
    let r = assistant_call(inner, &conn, "execute", &insert, true, false).await;
    assert!(!r.failed && r.text.contains("1 rows affected"), "{r:?}");
}

#[tokio::test]
async fn mcp_rows_come_as_text_or_toon() {
    let s = server().await;
    let (c, token) = s.rt.inner.create_client("toon").unwrap();
    s.rt.inner
        .approvals
        .approve_all_for(&c.id, approvals::ApprovalKind::Read);
    let q = |format: Option<&str>, max: u64| {
        let mut a = json!({ "connection": "lectura", "database": "", "max_rows": max,
            "query": "select id, name, 'a, b' as note, null as gone from people order by id" });
        if let Some(f) = format {
            a["format"] = json!(f);
        }
        a
    };
    // The default: the text table, as before.
    let (text, err) = s.call(&token, "run_query", q(None, 100)).await;
    assert!(
        !err && text.contains("id | name | note | gone\n1 | ana | a, b | NULL"),
        "{text}"
    );
    assert!(text.ends_with("(2 rows)"), "{text}");
    // Asked for: TOON, with the same count line and the same cap.
    let (toon, err) = s.call(&token, "run_query", q(Some("toon"), 100)).await;
    assert!(
        !err && toon.contains(
            "rows[2]{id,name,note,gone}:\n  1,ana,\"a, b\",null\n  2,beto,\"a, b\",null\n(2 rows)"
        ),
        "{toon}"
    );
    let (one, _) = s.call(&token, "run_query", q(Some("toon"), 1)).await;
    let (one_text, _) = s.call(&token, "run_query", q(Some("text"), 1)).await;
    assert!(
        one.contains("rows[1]{id,name,note,gone}:\n  1,ana,\"a, b\",null\n"),
        "{one}"
    );
    let last = |s: &str| s.lines().last().unwrap_or_default().to_string();
    assert_eq!(last(&one), last(&one_text), "the same truncation line");
    // The setting makes TOON the default; a call can still ask for text.
    let mut cfg = load_config(&s.rt.inner.state);
    cfg.result_format = ResultFormat::Toon;
    save_config(&s.rt.inner.state, &cfg).unwrap();
    let (rows, _) = s
        .call(
            &token,
            "sample_rows",
            json!({ "connection": "lectura", "database": "", "object": "people" }),
        )
        .await;
    assert!(
        rows.contains("rows[2]{id,name}:\n  1,ana\n  2,beto"),
        "{rows}"
    );
    let (rows, _) = s.call(&token, "run_query", q(Some("text"), 100)).await;
    assert!(rows.contains("id | name"), "{rows}");
    // A format it doesn't know is refused before anything runs.
    let (msg, err) = s.call(&token, "run_query", q(Some("csv"), 100)).await;
    assert!(err && msg.contains("«text» o «toon»"), "{msg}");
    // The tools say so.
    let list = s.rpc(&token, "tools/list", json!({})).await;
    for t in list["result"]["tools"].as_array().unwrap() {
        let has = t["inputSchema"]["properties"]["format"].is_object();
        let rows = matches!(
            t["name"].as_str(),
            Some("sample_rows" | "run_query" | "execute")
        );
        assert_eq!(has, rows, "{}", t["name"]);
        if has {
            let d = t["inputSchema"]["properties"]["format"]["description"]
                .as_str()
                .unwrap();
            assert!(d.contains("rows[N]{col1,col2}:"), "{d}");
        }
    }
}
