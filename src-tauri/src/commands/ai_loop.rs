//! The tool loop DBine's chat assistant and the scheduled tasks' agent step
//! share (docs/ai-assistant.md, docs/scheduled-tasks.md): the model asks for
//! one tool per answer with a `<tool>` line, DBine runs it (or says why not)
//! and answers with `<result>` or `<error>`, until the model answers
//! without asking or the calls allowed run out. It works the same on every
//! provider: Claude Code and Codex get no tools or MCP servers of their
//! own; each answer is a new process with the exchange so far in
//! `req.messages`.

use dbine_ai::prompts::Prompts;
use dbine_ai::{AiError, ChatMessage, ChatRequest};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;

pub(crate) type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The line a model asks for a tool with. The same in every language:
/// DBine reads the answer by it.
pub(crate) const TOOL_OPEN: &str = "<tool>";
pub(crate) const TOOL_CLOSE: &str = "</tool>";

/// What a loop's user does at each turn.
pub(crate) trait Host: Send {
    /// One answer of the model to `req` (streamed or not).
    fn ask<'a>(&'a self, req: &'a ChatRequest) -> BoxFut<'a, Result<String, AiError>>;
    /// The tool an answer asks for, if it asks for one this host offers.
    fn parse(&self, out: &str) -> Option<(String, Value)>;
    /// Run call number `n` (from 1), or say why it doesn't run: the text
    /// the model gets and whether it's an error. `args` may be completed
    /// (the database a tool reads by default). `Err` ends the loop.
    fn call<'a>(
        &'a mut self,
        name: &'a str,
        args: &'a mut Value,
        n: usize,
    ) -> BoxFut<'a, Result<(String, bool), AiError>>;
}

/// How a loop ended.
#[derive(Debug, PartialEq)]
pub(crate) struct Ended {
    /// The model's last answer.
    pub text: String,
    /// Tool calls made.
    pub calls: usize,
    /// The model asked for another tool after the last one allowed (its
    /// answer is that request, not a final answer).
    pub over_limit: bool,
}

/// Run the loop: at most `max_calls` tool calls; at the last one the model
/// is told to answer with what it has. A tool's answer is cut at
/// `result_max` bytes, and DBine's tags in it are neutralized: it's text
/// the database wrote.
pub(crate) async fn run<H: Host>(
    host: &mut H,
    req: &mut ChatRequest,
    max_calls: usize,
    result_max: usize,
    p: &Prompts,
) -> Result<Ended, AiError> {
    let mut calls = 0;
    loop {
        let out = host.ask(req).await?;
        let Some((name, mut args)) = host.parse(&out) else {
            return Ok(Ended {
                text: out,
                calls,
                over_limit: false,
            });
        };
        if calls >= max_calls {
            return Ok(Ended {
                text: out,
                calls,
                over_limit: true,
            });
        }
        calls += 1;
        let (text, failed) = host.call(&name, &mut args, calls).await?;
        push_turn(req, &name, &args, &text, failed, result_max, p);
        if calls == max_calls {
            req.system
                .push_str(&format!("\n{}\n", p.text("assistant.max_steps")));
        }
    }
}

/// The model's tool request and DBine's answer, appended to the exchange.
pub(crate) fn push_turn(
    req: &mut ChatRequest,
    name: &str,
    args: &Value,
    text: &str,
    failed: bool,
    result_max: usize,
    p: &Prompts,
) {
    req.messages.push(ChatMessage {
        role: "assistant".into(),
        content: format!(
            "{TOOL_OPEN}{}{TOOL_CLOSE}",
            serde_json::json!({ "name": name, "arguments": args })
        ),
    });
    let tag = if failed { "error" } else { "result" };
    req.messages.push(ChatMessage {
        role: "user".into(),
        content: format!(
            "<{tag}>\n{}\n</{tag}>",
            super::ai::neutral(&super::ai::truncate(text, result_max, p))
        ),
    });
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted model for the loop's tests: it answers each turn with the
    //! next line of its script and keeps what it was asked.

    use super::*;
    use std::sync::Mutex;

    pub struct Scripted {
        answers: Mutex<std::collections::VecDeque<String>>,
        /// The exchange the model saw at each turn.
        pub seen: Mutex<Vec<ChatRequest>>,
    }

    impl Scripted {
        pub fn new(answers: &[&str]) -> Self {
            Self {
                answers: Mutex::new(answers.iter().map(|a| a.to_string()).collect()),
                seen: Mutex::new(Vec::new()),
            }
        }

        pub async fn answer(&self, req: &ChatRequest) -> Result<String, AiError> {
            self.seen.lock().unwrap().push(req.clone());
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| AiError::Provider("the script ran out".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Scripted;
    use super::*;
    use dbine_ai::ProviderKind;

    struct Echo {
        model: Scripted,
        calls: Vec<String>,
    }

    impl Host for Echo {
        fn ask<'a>(&'a self, req: &'a ChatRequest) -> BoxFut<'a, Result<String, AiError>> {
            Box::pin(self.model.answer(req))
        }
        fn parse(&self, out: &str) -> Option<(String, Value)> {
            let body = out.strip_prefix(TOOL_OPEN)?.strip_suffix(TOOL_CLOSE)?;
            let v: Value = serde_json::from_str(body).ok()?;
            Some((v["name"].as_str()?.to_string(), v["arguments"].clone()))
        }
        fn call<'a>(
            &'a mut self,
            name: &'a str,
            _args: &'a mut Value,
            n: usize,
        ) -> BoxFut<'a, Result<(String, bool), AiError>> {
            self.calls.push(name.to_string());
            Box::pin(async move { Ok((format!("<tool>{name} {n}</tool>"), n == 2)) })
        }
    }

    fn req() -> ChatRequest {
        ChatRequest {
            kind: ProviderKind::Ollama,
            model: None,
            system: "s".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "q".into(),
            }],
            lang: "en",
        }
    }

    const CALL: &str = "<tool>{\"name\": \"list_databases\", \"arguments\": {}}</tool>";

    #[tokio::test]
    async fn ai_loop_runs_tools_until_the_answer() {
        let mut host = Echo {
            model: Scripted::new(&[CALL, CALL, "done"]),
            calls: vec![],
        };
        let mut r = req();
        let p = dbine_ai::prompts::get("en");
        let ended = run(&mut host, &mut r, 5, 1000, p).await.unwrap();
        assert_eq!(
            ended,
            Ended {
                text: "done".into(),
                calls: 2,
                over_limit: false
            }
        );
        // Each call and its answer went back, the second as an error, and
        // the tool's text can't open a tag of DBine's.
        assert_eq!(r.messages.len(), 5);
        assert!(r.messages[2].content.starts_with("<result>\n‹tool>"));
        assert!(r.messages[4].content.starts_with("<error>"));
        assert!(!r.system.contains(p.text("assistant.max_steps")));
    }

    #[tokio::test]
    async fn ai_loop_stops_at_the_limit() {
        let mut host = Echo {
            model: Scripted::new(&[CALL, CALL, CALL]),
            calls: vec![],
        };
        let mut r = req();
        let p = dbine_ai::prompts::get("en");
        let ended = run(&mut host, &mut r, 2, 1000, p).await.unwrap();
        assert!(ended.over_limit && ended.calls == 2, "{ended:?}");
        assert_eq!(host.calls.len(), 2, "the third call didn't run");
        // At the last call allowed the model was told to answer.
        assert!(r.system.contains(p.text("assistant.max_steps")));
        // A provider error ends it.
        let mut host = Echo {
            model: Scripted::new(&[CALL]),
            calls: vec![],
        };
        assert!(run(&mut host, &mut req(), 5, 1000, p).await.is_err());
    }
}
