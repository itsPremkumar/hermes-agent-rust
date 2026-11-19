//! F4.4 — turn-loop message-flow invariants with recorded fake responses.
//! No network, no credentials, no user state.

use std::collections::VecDeque;
use std::sync::Mutex;

use hermes_backend::llm::{ChatResponse, Choice, FunctionCall, Message, ToolCall, ToolSpec};
use hermes_backend::{ChatClient, ToolContext, final_answer, run_turn};
use serde_json::json;

struct FakeClient {
    responses: Mutex<VecDeque<ChatResponse>>,
    seen_messages: Mutex<Vec<Vec<Message>>>,
    seen_tools: Mutex<Vec<Vec<ToolSpec>>>,
}

impl FakeClient {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            seen_messages: Mutex::new(Vec::new()),
            seen_tools: Mutex::new(Vec::new()),
        }
    }
}

impl ChatClient for FakeClient {
    fn complete(
        &self,
        _model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> impl std::future::Future<Output = hermes_backend::Result<ChatResponse>> + Send {
        self.seen_messages
            .lock()
            .expect("lock")
            .push(messages.to_vec());
        self.seen_tools.lock().expect("lock").push(tools.to_vec());
        let response = self
            .responses
            .lock()
            .expect("lock")
            .pop_front()
            .expect("recorded response available");
        async move { Ok(response) }
    }
}

fn text_reply(text: &str, reason: &str) -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            message: Message::text("assistant", text),
            finish_reason: Some(reason.to_string()),
        }],
    }
}

fn tool_reply(name: &str, arguments: &str) -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            message: Message {
                role: "assistant".to_string(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_1".to_string(),
                    kind: "function".to_string(),
                    function: FunctionCall {
                        name: name.to_string(),
                        arguments: arguments.to_string(),
                    },
                }]),
                tool_call_id: None,
            },
            finish_reason: Some("tool_calls".to_string()),
        }],
    }
}

fn registry() -> hermes_backend::Registry {
    hermes_backend::Registry::builtin(ToolContext {
        allowed_root: std::env::current_dir().expect("cwd"),
        home: std::path::PathBuf::from("/tmp/hermes"),
        read_max_chars: 100_000,
    })
}

#[tokio::test]
async fn tool_round_produces_canonical_transcript() {
    let client = FakeClient::new(vec![
        tool_reply("echo", r#"{"message":"hi"}"#),
        text_reply("done", "stop"),
    ]);
    let mut messages = vec![
        Message::text("system", "stable system prompt"),
        Message::text("user", "go"),
    ];
    let outcome = run_turn(&client, "m", &registry(), &mut messages, 4)
        .await
        .expect("turn completed");

    assert_eq!(messages.len(), 5);
    assert_eq!(messages[0].content, Some(json!("stable system prompt")));
    assert_eq!(messages[2].role, "assistant");
    assert!(messages[2].tool_calls.is_some());
    assert_eq!(messages[3].role, "tool");
    assert_eq!(messages[3].tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(messages[3].content, Some(json!("hi")));
    assert_eq!(messages[4].content, Some(json!("done")));
    assert_eq!(final_answer(&messages), Some("done"));
    assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
}

#[tokio::test]
async fn prompt_cache_invariant_system_prompt_and_toolset_are_stable() {
    let client = FakeClient::new(vec![
        tool_reply("echo", r#"{"message":"one"}"#),
        tool_reply("echo", r#"{"message":"two"}"#),
        text_reply("final", "stop"),
    ]);
    let mut messages = vec![
        Message::text("system", "byte-stable system prompt"),
        Message::text("user", "go"),
    ];
    run_turn(&client, "m", &registry(), &mut messages, 5)
        .await
        .expect("turn completed");

    let seen = client.seen_messages.lock().expect("lock");
    assert_eq!(seen.len(), 3, "one model call per turn");
    for snapshot in seen.iter() {
        assert_eq!(
            snapshot[0].content,
            Some(json!("byte-stable system prompt"))
        );
    }
    let tools = client.seen_tools.lock().expect("lock");
    assert_eq!(tools.len(), 3);
    for snapshot in tools.iter() {
        assert_eq!(
            *snapshot, tools[0],
            "toolset must not change mid-conversation"
        );
    }
}

#[tokio::test]
async fn max_turns_is_a_typed_error() {
    let client = FakeClient::new(vec![tool_reply("echo", r#"{"message":"loop"}"#)]);
    let mut messages = vec![Message::text("user", "go")];
    let err = run_turn(&client, "m", &registry(), &mut messages, 1)
        .await
        .expect_err("must error");
    assert!(err.to_string().contains("max turns"));
}
