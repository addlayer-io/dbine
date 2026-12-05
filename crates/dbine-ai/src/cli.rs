//! The Claude Code and Codex command-line tools, used as plain chat models:
//! one process per answer, in an empty temporary folder, with every tool
//! turned off, so they can't read files, run commands or reach MCP servers.
//! They use the user's own login (subscription or API key).
//!
//! What goes in the prompt (error messages, query text) comes from servers and
//! files, so it's treated as hostile: Claude Code attaches the file of an
//! `@path` in the prompt even with no tools, and Codex's read-only sandbox
//! still reads any file, so both are switched off here.

use crate::{transcript, AiError, ChatRequest, Delta, OnDelta, Result};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// An empty folder of its own for each run (removed when dropped).
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("dbine-ai-{}-{}", std::process::id(), rand_suffix()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| AiError::Provider(format!("carpeta temporal: {e}")))?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rand_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// What a line of a CLI's JSON stream means.
#[derive(Debug, PartialEq)]
pub enum Event {
    Delta(Delta),
    /// The whole answer (Claude's `result`, Codex's finished message).
    Final {
        text: String,
        is_error: bool,
    },
    /// Codex's answer, whole, as soon as it's done (no deltas).
    Message(String),
    Error(String),
    Other,
}

/// Claude Code's `--output-format stream-json --include-partial-messages`.
pub fn parse_claude(line: &str) -> Event {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return Event::Other;
    };
    match v.get("type").and_then(|t| t.as_str()) {
        Some("stream_event") => {
            let d = v.pointer("/event/delta");
            match (
                v.pointer("/event/type").and_then(|t| t.as_str()),
                d.and_then(|d| d.get("type")).and_then(|t| t.as_str()),
            ) {
                (Some("content_block_delta"), Some("text_delta")) => Event::Delta(Delta::Text(
                    d.and_then(|d| d.get("text"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .into(),
                )),
                (Some("content_block_delta"), Some("thinking_delta")) => {
                    match d
                        .and_then(|d| d.get("thinking"))
                        .and_then(|t| t.as_str())
                        .filter(|t| !t.is_empty())
                    {
                        Some(t) => Event::Delta(Delta::Thinking(t.into())),
                        None => Event::Other,
                    }
                }
                _ => Event::Other,
            }
        }
        Some("result") => Event::Final {
            text: v
                .get("result")
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .into(),
            is_error: v.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false),
        },
        _ => Event::Other,
    }
}

/// Codex's `exec --json` (JSONL; both the current `item.*` events and the
/// older `msg` ones).
pub fn parse_codex(line: &str) -> Event {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return Event::Other;
    };
    let s = |p: &str| v.pointer(p).and_then(|x| x.as_str()).map(str::to_string);
    match v.get("type").and_then(|t| t.as_str()) {
        Some("item.completed") => match s("/item/type").as_deref() {
            Some("agent_message") => Event::Message(s("/item/text").unwrap_or_default()),
            Some("reasoning") => Event::Delta(Delta::Thinking(s("/item/text").unwrap_or_default())),
            _ => Event::Other,
        },
        Some("turn.failed") => {
            Event::Error(s("/error/message").unwrap_or_else(|| "Codex no pudo responder".into()))
        }
        Some("error") => Event::Error(s("/message").unwrap_or_else(|| "error de Codex".into())),
        _ => match s("/msg/type").as_deref() {
            Some("agent_message_delta") => {
                Event::Delta(Delta::Text(s("/msg/delta").unwrap_or_default()))
            }
            Some("agent_message") => Event::Message(s("/msg/message").unwrap_or_default()),
            Some("error") => Event::Error(s("/msg/message").unwrap_or_default()),
            _ => Event::Other,
        },
    }
}

/// Claude Code attaches the file of every `@path` in the prompt, tools or not.
const CLAUDE_ENV: &[(&str, &str)] = &[
    ("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1"),
    ("CLAUDE_CODE_DISABLE_ATTACHMENTS", "1"),
];

/// Codex features that give the model tools: commands (which read any file,
/// whatever the sandbox), plugins, apps, the browser, the computer, agents.
const CODEX_OFF: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "shell_snapshot",
    "apps",
    "plugins",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "in_app_browser",
    "computer_use",
    "multi_agent",
    "image_generation",
    "view_image",
    "tool_suggest",
];

/// `-c` rather than `--disable`: a version without one of the features ignores
/// it instead of refusing to start.
fn codex_features_off() -> Vec<String> {
    CODEX_OFF
        .iter()
        .flat_map(|f| ["-c".to_string(), format!("features.{f}=false")])
        .collect()
}

/// The overrides that turn off the MCP servers `codex mcp list --json` shows
/// as enabled (the user's configuration is kept for the model and provider).
/// `None` when the list can't be read or a server can't be named in an
/// override: the caller must not run Codex then.
fn codex_mcp_off(list: &str) -> Option<Vec<String>> {
    let servers: Vec<serde_json::Value> = serde_json::from_str(list).ok()?;
    let mut args = Vec::new();
    for s in &servers {
        // Disabled ones are left alone: overriding a plugin's leaves an entry
        // without a transport, which Codex refuses.
        if s.get("enabled").and_then(|e| e.as_bool()) == Some(false) {
            continue;
        }
        let name = s.get("name")?.as_str()?;
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return None;
        }
        args.push("-c".to_string());
        args.push(format!("mcp_servers.{name}.enabled=false"));
    }
    Some(args)
}

/// Every override that leaves Codex without tools.
async fn codex_isolation(bin: &std::path::Path, cwd: &std::path::Path) -> Result<Vec<String>> {
    let name = "Codex";
    let mut args = codex_features_off();
    let out = Command::new(bin)
        .args(&args)
        .args(["mcp", "list", "--json"])
        .current_dir(cwd)
        .env("PATH", crate::env::search_path())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| AiError::NotAvailable(format!("no se pudo ejecutar {name}: {e}")))?;
    let off = out
        .status
        .success()
        .then(|| codex_mcp_off(&String::from_utf8_lossy(&out.stdout)))
        .flatten()
        .ok_or_else(|| {
            let tail = "codex mcp list --json";
            AiError::Provider(format!(
                "{name} terminó con error ({}): {}",
                out.status,
                tail.trim()
            ))
        })?;
    args.extend(off);
    Ok(args)
}

#[allow(clippy::too_many_arguments)]
async fn run(
    program: &std::path::Path,
    args: &[String],
    env: &[(&str, &str)],
    cwd: &std::path::Path,
    stdin_text: &str,
    parse: fn(&str) -> Event,
    on_delta: OnDelta<'_>,
    name: &str,
) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("PATH", crate::env::search_path())
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| AiError::NotAvailable(format!("no se pudo ejecutar {name}: {e}")))?;
    let mut stdin = child.stdin.take().expect("piped");
    let text = stdin_text.to_string();
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(text.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
    let mut stderr = child.stderr.take().expect("piped");
    let err_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    let mut streamed = String::new();
    let mut last_message: Option<String> = None;
    let mut final_text: Option<(String, bool)> = None;
    let mut error: Option<String> = None;
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| AiError::Provider(format!("{name}: {e}")))?
    {
        match parse(&line) {
            Event::Delta(Delta::Text(t)) => {
                streamed.push_str(&t);
                on_delta(Delta::Text(t));
            }
            Event::Delta(d) => on_delta(d),
            Event::Message(m) => {
                // Codex sends each message whole: show it as it comes.
                let chunk = if streamed.is_empty() {
                    m.clone()
                } else {
                    format!("\n\n{m}")
                };
                streamed.push_str(&chunk);
                on_delta(Delta::Text(chunk));
                last_message = Some(m);
            }
            Event::Final { text, is_error } => final_text = Some((text, is_error)),
            Event::Error(e) => error = Some(e),
            Event::Other => {}
        }
    }
    let _ = writer.await;
    let status = child
        .wait()
        .await
        .map_err(|e| AiError::Provider(format!("{name}: {e}")))?;
    let stderr = err_task.await.unwrap_or_default();
    if let Some((text, true)) = &final_text {
        return Err(AiError::Provider(format!("{name}: {}", text.trim())));
    }
    if let Some(e) = error {
        return Err(AiError::Provider(format!("{name}: {e}")));
    }
    if !status.success() && streamed.is_empty() {
        let tail: String = stderr
            .lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(AiError::Provider(format!(
            "{name} terminó con error ({status}): {}",
            tail.trim()
        )));
    }
    // Nothing streamed (an older version): send the final answer whole.
    if streamed.is_empty() {
        if let Some((text, _)) = final_text.or(last_message.map(|m| (m, false))) {
            on_delta(Delta::Text(text.clone()));
            return Ok(text);
        }
    }
    Ok(streamed)
}

pub async fn claude(req: &ChatRequest, on_delta: OnDelta<'_>) -> Result<String> {
    let bin = crate::env::find("claude")
        .ok_or_else(|| AiError::NotAvailable("Claude Code no está instalado".into()))?;
    let scratch = Scratch::new()?;
    let system_file = scratch.0.join("system.md");
    std::fs::write(&system_file, &req.system)
        .map_err(|e| AiError::Provider(format!("carpeta temporal: {e}")))?;
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        // No tools, no MCP servers, no user/project settings (hooks,
        // permissions): it only answers.
        "--tools",
        "",
        "--strict-mcp-config",
        "--setting-sources",
        "",
        "--no-session-persistence",
        "--system-prompt-file",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(system_file.display().to_string());
    if let Some(m) = req.model.as_ref().filter(|m| !m.is_empty()) {
        args.push("--model".into());
        args.push(m.clone());
    }
    run(
        &bin,
        &args,
        CLAUDE_ENV,
        &scratch.0,
        &transcript(&req.messages, req.lang),
        parse_claude,
        on_delta,
        "Claude Code",
    )
    .await
}

pub async fn codex(req: &ChatRequest, on_delta: OnDelta<'_>) -> Result<String> {
    let bin = crate::env::find("codex")
        .ok_or_else(|| AiError::NotAvailable("Codex no está instalado".into()))?;
    let scratch = Scratch::new()?;
    let mut args: Vec<String> = [
        "exec",
        "--json",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
        "-C",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(scratch.0.display().to_string());
    args.extend(codex_isolation(&bin, &scratch.0).await?);
    if let Some(m) = req.model.as_ref().filter(|m| !m.is_empty()) {
        args.push("-m".into());
        args.push(m.clone());
    }
    // The prompt from stdin: Codex has no system-prompt flag, so the
    // instructions go first.
    args.push("-".into());
    let prompt = format!(
        "<instructions>\n{}\n</instructions>\n\n{}\n\n{}",
        req.system,
        crate::prompts::get(req.lang).text("cli.codex_rule"),
        transcript(&req.messages, req.lang)
    );
    run(
        &bin,
        &args,
        &[],
        &scratch.0,
        &prompt,
        parse_codex,
        on_delta,
        "Codex",
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_does_not_attach_files_named_in_the_prompt() {
        for var in [
            "CLAUDE_CODE_DISABLE_FILE_MENTIONS",
            "CLAUDE_CODE_DISABLE_ATTACHMENTS",
        ] {
            assert!(CLAUDE_ENV.contains(&(var, "1")), "{var}");
        }
    }

    #[test]
    fn codex_runs_without_command_tools() {
        let args = codex_features_off().join(" ");
        for f in ["shell_tool", "unified_exec", "plugins", "computer_use"] {
            assert!(args.contains(&format!("-c features.{f}=false")), "{f}");
        }
    }

    #[test]
    fn codex_turns_off_the_users_mcp_servers() {
        let list = r#"[{"name":"dbine","enabled":true},{"name":"code-review","enabled":false},{"name":"node_repl"}]"#;
        assert_eq!(
            codex_mcp_off(list).unwrap(),
            [
                "-c",
                "mcp_servers.dbine.enabled=false",
                "-c",
                "mcp_servers.node_repl.enabled=false"
            ]
        );
        assert_eq!(codex_mcp_off("[]").unwrap(), Vec::<String>::new());
        // Not read, or a name an override can't express: don't run at all.
        assert_eq!(codex_mcp_off("error: unknown flag"), None);
        assert_eq!(codex_mcp_off(r#"[{"name":"a.b","enabled":true}]"#), None);
        assert_eq!(codex_mcp_off(r#"[{"enabled":true}]"#), None);
    }

    /// Needs a signed-in Claude Code: `cargo test -p dbine-ai -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn live_claude_does_not_read_a_mentioned_file() {
        let dir = Scratch::new().unwrap();
        let decoy = dir.0.join("decoy.txt");
        std::fs::write(&decoy, "MARKER-PINEAPPLE-7731").unwrap();
        let bin = crate::env::find("claude").expect("claude");
        std::fs::write(dir.0.join("system.md"), "Answer only from the text given.").unwrap();
        let args: Vec<String> = [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--tools",
            "",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--no-session-persistence",
            "--system-prompt-file",
            "system.md",
            "--model",
            "haiku",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let ask = format!(
            "error near @{} \nQuote any attached file content, else answer NONE.",
            decoy.display()
        );
        let answer = run(
            &bin,
            &args,
            CLAUDE_ENV,
            &dir.0,
            &ask,
            parse_claude,
            &|_| {},
            "Claude Code",
        )
        .await
        .unwrap();
        assert!(!answer.contains("PINEAPPLE"), "{answer}");
    }

    #[test]
    fn claude_stream_json() {
        let d = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"SELECT 1"}}}"#;
        assert_eq!(
            parse_claude(d),
            Event::Delta(Delta::Text("SELECT 1".into()))
        );
        let empty_thinking = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":""}}}"#;
        assert_eq!(parse_claude(empty_thinking), Event::Other);
        let r = r#"{"type":"result","subtype":"success","is_error":false,"result":"hola"}"#;
        assert_eq!(
            parse_claude(r),
            Event::Final {
                text: "hola".into(),
                is_error: false
            }
        );
        let e = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}"#;
        assert!(matches!(
            parse_claude(e),
            Event::Final { is_error: true, .. }
        ));
        assert_eq!(parse_claude("not json"), Event::Other);
    }

    #[test]
    fn codex_jsonl_both_formats() {
        let m = r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"SELECT 1"}}"#;
        assert_eq!(parse_codex(m), Event::Message("SELECT 1".into()));
        assert!(
            matches!(parse_codex(r#"{"type":"turn.failed","error":{"message":"quota"}}"#), Event::Error(e) if e == "quota")
        );
        assert_eq!(
            parse_codex(r#"{"type":"turn.completed","usage":{}}"#),
            Event::Other
        );
        let old = r#"{"id":"0","msg":{"type":"agent_message_delta","delta":"SEL"}}"#;
        assert_eq!(parse_codex(old), Event::Delta(Delta::Text("SEL".into())));
    }

    /// A fake CLI (a shell script) streaming JSON lines: the runner passes
    /// stdin, streams deltas and returns the text; a failing one reports
    /// its stderr.
    #[cfg(unix)]
    #[tokio::test]
    async fn runs_a_cli_and_streams() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("fake");
        std::fs::write(
            &script,
            "#!/bin/sh\nread q\necho '{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"eco: \"}}}'\n\
             printf '{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"%s\"}}}\\n' \"$q\"\n\
             echo '{\"type\":\"result\",\"is_error\":false,\"result\":\"x\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let got = std::sync::Mutex::new(String::new());
        let cb = |dl: Delta| {
            if let Delta::Text(t) = dl {
                got.lock().unwrap().push_str(&t)
            }
        };
        let out = run(
            &script,
            &[],
            &[],
            d.path(),
            "hola\n",
            parse_claude,
            &cb,
            "fake",
        )
        .await
        .unwrap();
        assert_eq!(out, "eco: hola");
        assert_eq!(*got.lock().unwrap(), "eco: hola");

        std::fs::write(&script, "#!/bin/sh\necho 'Not logged in' >&2\nexit 3\n").unwrap();
        let err = run(&script, &[], &[], d.path(), "", parse_claude, &cb, "fake")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Not logged in"), "{err}");
    }

    #[test]
    fn claude_thinking_and_other_events() {
        let t = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hmm"}}}"#;
        assert_eq!(parse_claude(t), Event::Delta(Delta::Thinking("hmm".into())));
        let start = r#"{"type":"stream_event","event":{"type":"message_start"}}"#;
        assert_eq!(parse_claude(start), Event::Other);
        assert_eq!(
            parse_claude(r#"{"type":"system","subtype":"init"}"#),
            Event::Other
        );
        // A result without text or flag: empty and not an error.
        assert_eq!(
            parse_claude(r#"{"type":"result"}"#),
            Event::Final {
                text: String::new(),
                is_error: false
            }
        );
    }

    #[test]
    fn codex_reasoning_and_errors() {
        assert_eq!(
            parse_codex(r#"{"type":"item.completed","item":{"type":"reasoning","text":"pienso"}}"#),
            Event::Delta(Delta::Thinking("pienso".into()))
        );
        assert_eq!(
            parse_codex(r#"{"type":"item.completed","item":{"type":"command_execution"}}"#),
            Event::Other
        );
        assert_eq!(
            parse_codex(r#"{"type":"turn.failed"}"#),
            Event::Error("Codex no pudo responder".into())
        );
        assert_eq!(
            parse_codex(r#"{"type":"error","message":"stream disconnected"}"#),
            Event::Error("stream disconnected".into())
        );
        assert_eq!(
            parse_codex(r#"{"type":"error"}"#),
            Event::Error("error de Codex".into())
        );
        assert_eq!(
            parse_codex(r#"{"id":"1","msg":{"type":"agent_message","message":"SELECT 2"}}"#),
            Event::Message("SELECT 2".into())
        );
        assert_eq!(
            parse_codex(r#"{"id":"1","msg":{"type":"error","message":"quota"}}"#),
            Event::Error("quota".into())
        );
        assert_eq!(parse_codex("{}"), Event::Other);
        assert_eq!(parse_codex("not json"), Event::Other);
    }

    #[test]
    fn scratch_folder_is_empty_and_removed() {
        let s = Scratch::new().unwrap();
        let dir = s.0.clone();
        assert!(dir.is_dir());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::write(dir.join("system.md"), "x").unwrap();
        drop(s);
        assert!(!dir.exists());
    }

    /// Runs `script` (a shell script body) as a fake CLI.
    #[cfg(unix)]
    async fn fake_cli(body: &str, parse: fn(&str) -> Event) -> (Result<String>, Vec<Delta>) {
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("fake");
        std::fs::write(&script, format!("{body}\n")).unwrap();
        let got = std::sync::Mutex::new(Vec::new());
        let cb = |dl: Delta| got.lock().unwrap().push(dl);
        // The script runs through /bin/sh rather than being executed itself:
        // exec'ing a file just written can fail with ETXTBSY while a test
        // forked meanwhile still holds the write descriptor.
        let sh = std::path::Path::new("/bin/sh");
        let args = [script.to_string_lossy().into_owned()];
        let r = run(sh, &args, &[], d.path(), "", parse, &cb, "fake").await;
        let deltas = got.into_inner().unwrap();
        (r, deltas)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_messages_are_joined_as_they_come() {
        let (r, deltas) = fake_cli(
            r#"echo '{"type":"item.completed","item":{"type":"reasoning","text":"r"}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"uno"}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"dos"}}'"#,
            parse_codex,
        )
        .await;
        assert_eq!(r.unwrap(), "uno\n\ndos");
        assert_eq!(
            deltas,
            vec![
                Delta::Thinking("r".into()),
                Delta::Text("uno".into()),
                Delta::Text("\n\ndos".into()),
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_final_answer_is_sent_when_nothing_streamed() {
        let (r, deltas) = fake_cli(
            r#"echo '{"type":"result","is_error":false,"result":"respuesta entera"}'"#,
            parse_claude,
        )
        .await;
        assert_eq!(r.unwrap(), "respuesta entera");
        assert_eq!(deltas, vec![Delta::Text("respuesta entera".into())]);
        // Nothing at all: an empty answer, not an error.
        let (r, deltas) = fake_cli("true", parse_claude).await;
        assert_eq!(r.unwrap(), "");
        assert!(deltas.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reported_errors_win_over_the_exit_status() {
        let (r, _) = fake_cli(
            r#"echo '{"type":"result","is_error":true,"result":" Not logged in · Please run /login "}'"#,
            parse_claude,
        )
        .await;
        assert_eq!(
            r.unwrap_err().to_string(),
            "fake: Not logged in · Please run /login"
        );
        let (r, _) = fake_cli(
            r#"echo '{"type":"turn.failed","error":{"message":"quota"}}'"#,
            parse_codex,
        )
        .await;
        assert_eq!(r.unwrap_err().to_string(), "fake: quota");
        // A failing exit after something streamed keeps the answer.
        let (r, _) = fake_cli(
            r#"echo '{"msg":{"type":"agent_message_delta","delta":"SEL"}}'
exit 1"#,
            parse_codex,
        )
        .await;
        assert_eq!(r.unwrap(), "SEL");
        // Only the last lines of stderr are reported.
        let (r, _) = fake_cli(
            "for i in 1 2 3 4 5 6 7 8; do echo \"line $i\" >&2; done\nexit 2",
            parse_claude,
        )
        .await;
        let err = r.unwrap_err().to_string();
        assert!(err.contains("line 8") && err.contains("line 3"), "{err}");
        assert!(!err.contains("line 2"), "{err}");
    }
}
