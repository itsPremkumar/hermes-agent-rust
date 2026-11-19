//! The agent turn loop: call the model, execute requested tools, feed results
//! back, repeat until the model produces a final answer or the cap is hit.
//!
//! This is the Rust counterpart of `agent/conversation_loop.py::run_conversation`.

use crate::error::{BackendError, Result};
use crate::llm::{ChatResponse, LlmClient, Message, ToolCall, ToolSpec};
use crate::tools::Registry;

/// Async chat seam for the turn loop. The real `LlmClient` implements it; tests
/// replay recorded responses without network or credentials (F4.4).
pub trait ChatClient {
    fn complete(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> impl std::future::Future<Output = Result<ChatResponse>> + Send;
}

impl ChatClient for LlmClient {
    fn complete(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> impl std::future::Future<Output = Result<ChatResponse>> + Send {
        LlmClient::complete(self, model, messages, tools)
    }
}

#[derive(Debug)]
pub struct TurnOutcome {
    pub total_messages: usize,
    pub finish_reason: Option<String>,
}

/// Run one complete user turn. `messages` is mutated with assistant and tool
/// rows so callers can persist the full transcript.
pub async fn run(
    client: &impl ChatClient,
    model: &str,
    registry: &Registry,
    messages: &mut Vec<Message>,
    max_turns: usize,
) -> Result<TurnOutcome> {
    if max_turns == 0 {
        return Err(BackendError::Llm(
            "max_turns must be at least 1".to_string(),
        ));
    }

    for _ in 0..max_turns {
        let specs: Vec<ToolSpec> = registry.specs();
        let response = client.complete(model, messages, &specs).await?;
        let choice = response
            .choices
            .first()
            .ok_or_else(|| BackendError::Llm("response contained no choices".to_string()))?;

        let assistant = choice.message.clone();
        let calls: Vec<ToolCall> = assistant.tool_calls.clone().unwrap_or_default();
        let finish_reason = choice.finish_reason.clone();
        let has_tool_calls = !calls.is_empty();

        messages.push(assistant);
        if !has_tool_calls {
            return Ok(TurnOutcome {
                total_messages: messages.len(),
                finish_reason,
            });
        }

        for call in calls {
            let output = match registry.call(&call.function.name, &call.function.arguments) {
                Ok(value) => value,
                Err(err) => {
                    let text = format!("{err}");
                    format!(
                        "[TOOL_ERROR] {}",
                        hermes_core::short_error_text(&text, "tool error", 500)
                    )
                }
            };
            messages.push(Message::tool(call.id, output));
        }
    }

    Err(BackendError::Llm(format!(
        "max turns ({max_turns}) exceeded without a final answer"
    )))
}

/// The last assistant text in a transcript, if any.
pub fn final_answer(messages: &[Message]) -> Option<&str> {
    messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant" && !m.text_content().is_empty())
        .map(Message::text_content)
}
