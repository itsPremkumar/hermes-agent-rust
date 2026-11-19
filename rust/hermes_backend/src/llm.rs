//! OpenAI-compatible chat-completions client.
//!
//! The wire shapes here intentionally match the Python agent's transports so
//! providers, tool schemas, and message envelopes stay compatible.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{BackendError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn text(role: &str, text: &str) -> Self {
        Self {
            role: role.to_string(),
            content: Some(Value::String(text.to_string())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn tool(tool_call_id: String, output: String) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(Value::String(output)),
            tool_calls: None,
            tool_call_id: Some(tool_call_id),
        }
    }

    /// Best-effort plain text of a message content field.
    pub fn text_content(&self) -> &str {
        match &self.content {
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FunctionSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl ToolSpec {
    pub fn new(name: &str, description: &str, parameters: Value) -> Self {
        Self {
            kind: "function".to_string(),
            function: FunctionSpec {
                name: name.to_string(),
                description: description.to_string(),
                parameters,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ChatResponse {
    pub choices: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
pub struct Choice {
    pub message: Message,
    pub finish_reason: Option<String>,
}

pub struct LlmClient {
    /// The native binary now uses the parity-verified transport from
    /// `hermes_providers` rather than its own hand-rolled HTTP code.
    transport: hermes_providers::Transport,
}

impl LlmClient {
    pub fn new(base_url: &str, api_key: &str) -> Result<Self> {
        Self::with_mode(
            base_url,
            api_key,
            hermes_providers::ApiMode::ChatCompletions,
        )
    }

    /// Build a client for an explicit wire dialect. The backend's `Config`
    /// derives the mode from the configured model/endpoint (F3.8).
    pub fn with_mode(
        base_url: &str,
        api_key: &str,
        mode: hermes_providers::ApiMode,
    ) -> Result<Self> {
        let provider = match mode {
            hermes_providers::ApiMode::ChatCompletions => "openai",
            hermes_providers::ApiMode::AnthropicMessages => "anthropic",
        };
        let transport = hermes_providers::Transport::new(base_url, api_key, "", provider)
            .map_err(|e| BackendError::Llm(format!("client build failed: {e}")))?
            .with_api_mode(mode);
        Ok(Self { transport })
    }

    /// Async chat seam (F4.4): lets the turn loop be exercised against recorded
    /// responses without network or credentials.
    pub fn complete(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> impl std::future::Future<Output = Result<ChatResponse>> + Send {
        self.chat(model, messages, tools)
    }

    pub async fn chat(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<ChatResponse> {
        let values: Vec<Value> = messages
            .iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<_, _>>()?;
        let specs: Vec<Value> = tools
            .iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<_, _>>()?;
        let response = self
            .transport
            .with_model(model)
            .chat(&values, Some(&specs))
            .await
            .map_err(|e| BackendError::Llm(e.to_string()))?;
        Ok(serde_json::from_value(response)?)
    }
}

/// Build the canonical system prompt for the Rust backend core.
pub fn system_prompt() -> String {
    "You are Hermes, a helpful AI agent. Use the provided tools when they help \
     answer the user. Be concise and accurate."
        .to_string()
}

/// A minimal user message envelope used by the CLI (kept separate from the
/// transport so richer multimodal content can be added later).
pub fn user_message(text: &str) -> Message {
    Message::text("user", text)
}

/// Empty JSON object schema for tools that take no arguments.
pub fn empty_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_serialization_matches_openai_shape() {
        let m = Message::text("user", "hello");
        let v = serde_json::to_value(&m).expect("serializable");
        assert_eq!(v["role"], "user");
        assert_eq!(v["content"], "hello");
        assert!(v.get("tool_calls").is_none());
    }

    #[test]
    fn tool_message_carries_call_id() {
        let m = Message::tool("call_1".to_string(), "ok".to_string());
        assert_eq!(m.tool_call_id.as_deref(), Some("call_1"));
    }
}
