//! Pure ACP ↔ OpenAI message/tool bridge decisions (F4).
//!
//! Port of the CPU-bound, no-I/O bridge shared by Hermes' ACP clients
//! (`agent/acp_openai_bridge.py`). ACP has no OpenAI `tools`/`tool_calls` channel, so tool schemas
//! travel INTO the prompt as text ([`render_tool_bridge_sections`]) and calls are parsed back OUT
//! of the response text ([`extract_tool_calls_from_text`]). A one-shot ACP completion is reshaped
//! as OpenAI stream chunks ([`completion_to_stream_chunks`]). Every read is injected as a literal
//! fact — no network, environment, filesystem, clock, config, agent, LLM or secret is consulted.
//!
//! # What is ported (all seven real helpers, with source citations)
//!
//! * [`completion_to_stream_chunks`] — `agent/acp_openai_bridge.py:49-77`, verbatim branch order:
//!   the data chunk carries the assistant delta (with synthesised tool-call deltas), the trailing
//!   chunk carries usage alone, and response-level attributes are copied across. The copy source
//!   is injected as the ordered [`AcpBridgeFacts::completion_attr_keys`] list so key order stays
//!   deterministic even when serde_json is built without `preserve_order`.
//! * [`build_openai_tool_call`] — `:80-85`: `id` and `call_id` are the same string,
//!   `response_item_id` is null, `type` is `"function"`, and `function` carries `name`/`arguments`.
//! * [`named_function`] — `_named_function` at `:88-92`: `(fn, name.strip())` only when
//!   `container["function"]` is a dict with a non-blank string name.
//! * [`tool_specs_from_openai_tools`] — `:95-107`: flatten to `{name, description, parameters}`,
//!   skipping malformed entries and anything outside the allowlist. `None` allowlist means forward
//!   everything; an empty allowlist forwards nothing.
//! * [`render_tool_bridge_sections`] — `:110-120`: the contract+schemas section is emitted only
//!   when specs exist; the choice-hint section only when a choice was supplied.
//! * [`parse_tool_call`] — `_parse_tool_call` at `:123-139`: one `<tool_call>` JSON body becomes a
//!   tool call; a missing/blank `id` synthesises `acp_call_<ordinal>` and a non-string `arguments`
//!   is JSON-dumped.
//! * [`extract_tool_calls_from_text`] — `:142-176`: XML blocks win; a bare-JSON scan is a fallback
//!   only when no block parsed; consumed spans are merged and stripped from the visible text.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * The OpenAI/Pydantic object wrapper is represented by plain typed values (`OpenAiToolCall`,
//!   `StreamChunksVerdict`). The caller that attaches these to a live completion is Python-only.
//! * [`py_json_dumps_utf8`] is the `json.dumps(..., ensure_ascii=False)` subset with sorted keys and
//!   `", "` / `": "` separators. Fixtures keep dict keys already sorted, where this matches
//!   Python's insertion-order dump; non-alphabetical insertion order and Python's float `repr`
//!   edge cases (`1e+20`) are out of scope. This mirrors `scripted_prelude::py_json_dumps`.
//! * `json.loads` is `serde_json::from_str`: Python's permissive inputs (`NaN`, duplicate keys,
//!   control characters) are rejected rather than parsed. `str.strip()`/`str.is_empty()` use Rust's
//!   Unicode whitespace set, which differs from Python's on `\x1c`-`\x1f` and `\x85`.
//! * A missing/empty `choices` array or a missing `build_call` yields a benign empty/default value
//!   rather than the Python `IndexError`/`TypeError`; no fixture exercises those crash paths.

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

/// The exact prompt contract text (`agent/acp_openai_bridge.py:25-29`).
pub const TOOL_CALL_CONTRACT: &str = concat!(
    "Available tools (OpenAI function schema). ",
    "When using a tool, emit ONLY <tool_call>{...}</tool_call> with one JSON object ",
    "containing id/type/function{name,arguments}. arguments must be a JSON string."
);

/// `TOOL_CALL_BLOCK_RE` (`:20`) with the DOTALL flag expressed inline for Rust's regex crate.
const TOOL_CALL_BLOCK_PATTERN: &str = r"(?s)<tool_call>\s*(\{.*?\})\s*</tool_call>";
/// `TOOL_CALL_JSON_RE` (`:21-23`), also DOTALL.
const TOOL_CALL_JSON_PATTERN: &str = r#"(?s)\{\s*"id"\s*:\s*"[^"]+"\s*,\s*"type"\s*:\s*"function"\s*,\s*"function"\s*:\s*\{.*?\}\s*\}"#;

// ---- injected fact shape ----------------------------------------------------

/// One tool call of an injected completion message (`message.tool_calls[i]`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolCallInput {
    pub id: Value,
    pub kind: Value,
    pub function: FunctionInput,
}

/// `tool_call.function` of an injected completion message.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FunctionInput {
    pub name: Value,
    pub arguments: Value,
}

/// An injected completion message. Optional attributes are `Null`, which is what the Python
/// `getattr(..., None)` reads see when the attribute is absent.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MessageInput {
    pub content: Value,
    pub tool_calls: Vec<ToolCallInput>,
    pub reasoning_content: Value,
    pub reasoning: Value,
}

/// An injected `completion.choices[i]`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChoiceInput {
    pub message: MessageInput,
    pub finish_reason: Value,
}

/// The injected one-shot ACP completion.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompletionFact {
    pub choices: Vec<ChoiceInput>,
    pub model: Value,
    pub usage: Value,
}

/// Inputs of [`build_openai_tool_call`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BuildCallFact {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

/// All reads the seven helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpBridgeFacts {
    /// The raw injected completion object, kept so response-level extras can be looked up by key.
    pub completion_source: Value,
    pub completion: CompletionFact,
    /// Ordered keys of `vars(completion)` — the copy loop at `:74-76` skips
    /// `choices`/`usage`/`model` and copies everything else in this order.
    pub completion_attr_keys: Vec<String>,
    pub build_call: BuildCallFact,
    /// Container handed to `_named_function`.
    pub named_container: Value,
    /// OpenAI `tools` list handed to the prompt-side helpers.
    pub tools: Vec<Value>,
    /// `None` means "no allowlist" (forward everything); `Some(_)` means filter by these names.
    pub allowlist: Option<Vec<String>>,
    /// `tool_choice`; `Value::Null` is Python's `None` (no hint section).
    pub tool_choice: Value,
    pub raw_json: String,
    pub ordinal: i64,
    /// `None` represents a non-string input to `extract_tool_calls_from_text` (Python returns
    /// `([], "")` for it); `Some(text)` is the injected text.
    pub text: Option<String>,
}

fn parse_function_input(value: &Value) -> FunctionInput {
    FunctionInput {
        name: value.get("name").cloned().unwrap_or(Value::Null),
        arguments: value.get("arguments").cloned().unwrap_or(Value::Null),
    }
}

fn parse_tool_call_input(value: &Value) -> ToolCallInput {
    ToolCallInput {
        id: value.get("id").cloned().unwrap_or(Value::Null),
        kind: value
            .get("type")
            .cloned()
            .unwrap_or_else(|| Value::String("function".to_string())),
        function: value
            .get("function")
            .map(parse_function_input)
            .unwrap_or_default(),
    }
}

fn parse_message(value: &Value) -> MessageInput {
    MessageInput {
        content: value.get("content").cloned().unwrap_or(Value::Null),
        tool_calls: value
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(parse_tool_call_input).collect())
            .unwrap_or_default(),
        reasoning_content: value
            .get("reasoning_content")
            .cloned()
            .unwrap_or(Value::Null),
        reasoning: value.get("reasoning").cloned().unwrap_or(Value::Null),
    }
}

fn parse_choice(value: &Value) -> ChoiceInput {
    ChoiceInput {
        message: value.get("message").map(parse_message).unwrap_or_default(),
        finish_reason: value.get("finish_reason").cloned().unwrap_or(Value::Null),
    }
}

fn parse_completion(value: &Value) -> CompletionFact {
    CompletionFact {
        choices: value
            .get("choices")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(parse_choice).collect())
            .unwrap_or_default(),
        model: value.get("model").cloned().unwrap_or(Value::Null),
        usage: value.get("usage").cloned().unwrap_or(Value::Null),
    }
}

/// Python's `str(value)` for the allowlist coercion (`str(n).strip()` at `:99`).
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        other => py_json_dumps_utf8(other),
    }
}

impl AcpBridgeFacts {
    /// Parse injected facts from a JSON object. Every field has the Python default of its source
    /// expression: `None` allowlist / choice / non-string text, empty tool list and keys, empty
    /// JSON string, ordinal 1. Unknown or absent fields take those defaults rather than failing.
    pub fn from_value(value: &Value) -> Option<Self> {
        if !value.is_object() {
            return None;
        }
        let completion_source = value.get("completion").cloned().unwrap_or(Value::Null);
        let completion = parse_completion(&completion_source);
        let completion_attr_keys = value
            .get("completion_attr_keys")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let build_call = value
            .get("build_call")
            .map(|v| BuildCallFact {
                call_id: v
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                name: v
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                arguments: v
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
            .unwrap_or_default();
        let named_container = value.get("named_container").cloned().unwrap_or(Value::Null);
        let tools = value
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let allowlist = match value.get("allowlist") {
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .map(|item| py_str(item).trim().to_string())
                    .collect(),
            ),
            _ => None,
        };
        let tool_choice = value.get("tool_choice").cloned().unwrap_or(Value::Null);
        let raw_json = value
            .get("raw_json")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let ordinal = value.get("ordinal").and_then(Value::as_i64).unwrap_or(1);
        let text = value
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string);
        Some(Self {
            completion_source,
            completion,
            completion_attr_keys,
            build_call,
            named_container,
            tools,
            allowlist,
            tool_choice,
            raw_json,
            ordinal,
            text,
        })
    }
}

// ---- Python-compatible JSON dump (ensure_ascii=False, sorted keys) ----------

fn dump_string(value: &str, out: &mut String) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn format_float(value: f64) -> String {
    let mut text = value.to_string();
    if !text.contains('.') && !text.contains('e') && !text.contains('E') {
        text.push_str(".0");
    }
    text
}

fn dump_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                out.push_str(&integer.to_string());
            } else if let Some(unsigned) = number.as_u64() {
                out.push_str(&unsigned.to_string());
            } else if let Some(float) = number.as_f64() {
                out.push_str(&format_float(float));
            }
        }
        Value::String(text) => dump_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                dump_string(key, out);
                out.push_str(": ");
                dump_value(item, out);
            }
            out.push('}');
        }
    }
}

/// The `json.dumps(..., ensure_ascii=False)` subset used by the bridge (`:117`, `:119`, `:135`).
pub fn py_json_dumps_utf8(value: &Value) -> String {
    let mut out = String::new();
    dump_value(value, &mut out);
    out
}

/// Python truthiness of an injected value (`message.content or None` at `:65`).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

// ---- output values ----------------------------------------------------------

/// `tool_call.function` of a stream delta (`getattr` defaults preserved as `Null`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FunctionDelta {
    pub name: Value,
    pub arguments: Value,
}

/// One entry of `delta.tool_calls` (`:56-63`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolCallDelta {
    pub index: usize,
    pub id: Value,
    #[serde(rename = "type")]
    pub kind: Value,
    pub function: FunctionDelta,
}

/// The assistant delta of the data chunk (`:64-67`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StreamDelta {
    pub role: &'static str,
    pub content: Value,
    pub tool_calls: Option<Vec<ToolCallDelta>>,
    pub reasoning_content: Value,
    pub reasoning: Value,
}

/// A `choices[i]` of either stream chunk.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChunkChoice {
    pub index: usize,
    pub delta: StreamDelta,
    pub finish_reason: Value,
}

/// A data chunk (`:68-71`) or the trailing usage chunk (`:72`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChunkFact {
    pub choices: Vec<ChunkChoice>,
    pub model: Value,
    pub usage: Value,
}

/// The `StreamChunks` value: two chunks plus the copied response-level attributes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StreamChunksVerdict {
    pub chunks: Vec<ChunkFact>,
    pub extras: Vec<(String, Value)>,
}

/// `build_openai_tool_call`'s OpenAI-compatible value (`:80-85`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenAiToolCall {
    pub id: String,
    pub call_id: String,
    pub response_item_id: Option<String>,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

/// A successful `_named_function` result: the function body and the stripped name.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NamedFunctionResult {
    pub function: Value,
    pub name: String,
}

/// A flattened `{name, description, parameters}` spec (`:106`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpecFact {
    pub name: String,
    pub description: Value,
    pub parameters: Value,
}

/// `extract_tool_calls_from_text`'s `(calls, cleaned_text)` pair.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExtractResult {
    pub calls: Vec<OpenAiToolCall>,
    pub cleaned_text: String,
}

/// The aggregate of all seven real helpers over one injected fact row. `Serialize` is derived so a
/// parity test can compare the whole verdict with the recorded Python expectation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AcpBridgeVerdict {
    pub completion_to_stream_chunks: StreamChunksVerdict,
    pub build_openai_tool_call: OpenAiToolCall,
    pub named_function: Option<NamedFunctionResult>,
    pub tool_specs: Vec<ToolSpecFact>,
    pub render_sections: Vec<String>,
    pub parse_tool_call: Option<OpenAiToolCall>,
    pub extract_tool_calls: ExtractResult,
}

impl AcpBridgeVerdict {
    pub fn from_facts(facts: &AcpBridgeFacts) -> Self {
        Self {
            completion_to_stream_chunks: completion_to_stream_chunks(facts),
            build_openai_tool_call: build_openai_tool_call(
                &facts.build_call.call_id,
                &facts.build_call.name,
                &facts.build_call.arguments,
            ),
            named_function: named_function(&facts.named_container),
            tool_specs: tool_specs_from_openai_tools(&facts.tools, facts.allowlist.as_deref()),
            render_sections: render_tool_bridge_sections(facts),
            parse_tool_call: parse_tool_call(&facts.raw_json, facts.ordinal),
            extract_tool_calls: extract_tool_calls_from_text(facts.text.as_deref()),
        }
    }
}

// ---- the seven real helpers -------------------------------------------------

/// `completion_to_stream_chunks` (`:49-77`): the data chunk, the usage chunk and the response-level
/// extras copied from the ordered injected attribute keys (`:74-76`).
pub fn completion_to_stream_chunks(facts: &AcpBridgeFacts) -> StreamChunksVerdict {
    let completion = &facts.completion;
    let choice = completion.choices.first();
    let (message, finish_reason) = match choice {
        Some(choice) => (Some(&choice.message), choice.finish_reason.clone()),
        None => (None, Value::Null),
    };

    let mut delta = StreamDelta {
        role: "assistant",
        content: Value::Null,
        tool_calls: None,
        reasoning_content: Value::Null,
        reasoning: Value::Null,
    };
    if let Some(message) = message {
        // `:65` — `message.content or None`.
        delta.content = if py_truthy(&message.content) {
            message.content.clone()
        } else {
            Value::Null
        };
        // `:55-63` — deltas only when `message.tool_calls` is truthy.
        if !message.tool_calls.is_empty() {
            let mut deltas = Vec::with_capacity(message.tool_calls.len());
            for (index, tool_call) in message.tool_calls.iter().enumerate() {
                deltas.push(ToolCallDelta {
                    index,
                    id: tool_call.id.clone(),
                    kind: tool_call.kind.clone(),
                    function: FunctionDelta {
                        name: tool_call.function.name.clone(),
                        arguments: tool_call.function.arguments.clone(),
                    },
                });
            }
            delta.tool_calls = Some(deltas);
        }
        delta.reasoning_content = message.reasoning_content.clone();
        delta.reasoning = message.reasoning.clone();
    }

    let data_chunk = ChunkFact {
        choices: vec![ChunkChoice {
            index: 0,
            delta,
            finish_reason,
        }],
        model: completion.model.clone(),
        usage: Value::Null,
    };
    let usage_chunk = ChunkFact {
        choices: Vec::new(),
        model: completion.model.clone(),
        usage: completion.usage.clone(),
    };

    let mut extras = Vec::new();
    for key in &facts.completion_attr_keys {
        if key == "choices" || key == "usage" || key == "model" {
            continue;
        }
        if let Some(value) = facts.completion_source.get(key.as_str()) {
            extras.push((key.clone(), value.clone()));
        }
    }

    StreamChunksVerdict {
        chunks: vec![data_chunk, usage_chunk],
        extras,
    }
}

/// `build_openai_tool_call` (`:80-85`).
pub fn build_openai_tool_call(call_id: &str, name: &str, arguments: &str) -> OpenAiToolCall {
    OpenAiToolCall {
        id: call_id.to_string(),
        call_id: call_id.to_string(),
        response_item_id: None,
        kind: "function",
        function: ToolCallFunction {
            name: name.to_string(),
            arguments: arguments.to_string(),
        },
    }
}

/// `_named_function` (`:88-92`): `(fn, name.strip())` only for a dict `function` with a non-blank
/// string name.
pub fn named_function(container: &Value) -> Option<NamedFunctionResult> {
    let function = container.get("function")?;
    if !function.is_object() {
        return None;
    }
    let name = function.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    Some(NamedFunctionResult {
        function: function.clone(),
        name: name.to_string(),
    })
}

/// `tool_specs_from_openai_tools` (`:95-107`), including the `allowlist` filter at `:99-104`.
pub fn tool_specs_from_openai_tools(
    tools: &[Value],
    allowlist: Option<&[String]>,
) -> Vec<ToolSpecFact> {
    let mut specs = Vec::new();
    for tool in tools {
        let Some(named) = named_function(tool) else {
            continue;
        };
        if let Some(allowed) = allowlist {
            if !allowed.iter().any(|name| name == &named.name) {
                continue;
            }
        }
        specs.push(ToolSpecFact {
            name: named.name,
            description: named
                .function
                .get("description")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
            parameters: named
                .function
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new())),
        });
    }
    specs
}

/// Serialize the fixed-key spec dicts in Python insertion order (`:106`), then the values with
/// [`py_json_dumps_utf8`].
fn specs_json(specs: &[ToolSpecFact]) -> String {
    let mut out = String::from("[");
    for (index, spec) in specs.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push('{');
        out.push_str("\"name\": ");
        dump_string(&spec.name, &mut out);
        out.push_str(", \"description\": ");
        dump_value(&spec.description, &mut out);
        out.push_str(", \"parameters\": ");
        dump_value(&spec.parameters, &mut out);
        out.push('}');
    }
    out.push(']');
    out
}

/// `render_tool_bridge_sections` (`:110-120`): contract + schemas, then an optional choice hint.
pub fn render_tool_bridge_sections(facts: &AcpBridgeFacts) -> Vec<String> {
    let specs = tool_specs_from_openai_tools(&facts.tools, facts.allowlist.as_deref());
    let mut sections = Vec::new();
    if !specs.is_empty() {
        sections.push(format!("{}\n{}", TOOL_CALL_CONTRACT, specs_json(&specs)));
    }
    if !facts.tool_choice.is_null() {
        sections.push(format!(
            "Tool choice hint: {}",
            py_json_dumps_utf8(&facts.tool_choice)
        ));
    }
    sections
}

/// `_parse_tool_call` (`:123-139`): one `<tool_call>` JSON body → tool call, or `None` when
/// malformed. A missing/blank id synthesises `acp_call_<ordinal>` and a non-string `arguments` is
/// JSON-dumped.
pub fn parse_tool_call(raw_json: &str, ordinal: i64) -> Option<OpenAiToolCall> {
    let object: Value = serde_json::from_str(raw_json).ok()?;
    let named = named_function(&object)?;
    let raw_arguments = named
        .function
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::String("{}".to_string()));
    let arguments = match raw_arguments {
        Value::String(text) => text,
        other => py_json_dumps_utf8(&other),
    };
    let call_id = match object.get("id") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
        _ => format!("acp_call_{ordinal}"),
    };
    Some(build_openai_tool_call(&call_id, &named.name, &arguments))
}

/// `extract_tool_calls_from_text` (`:142-176`): XML blocks first, bare JSON as a fallback, with
/// consumed spans merged and removed from the visible text.
pub fn extract_tool_calls_from_text(text: Option<&str>) -> ExtractResult {
    let Some(text) = text else {
        return ExtractResult {
            calls: Vec::new(),
            cleaned_text: String::new(),
        };
    };
    if text.trim().is_empty() {
        return ExtractResult {
            calls: Vec::new(),
            cleaned_text: String::new(),
        };
    }

    let mut extracted: Vec<OpenAiToolCall> = Vec::new();
    let mut consumed: Vec<(usize, usize)> = Vec::new();
    for (pattern, group) in [
        (TOOL_CALL_BLOCK_PATTERN, 1usize),
        (TOOL_CALL_JSON_PATTERN, 0usize),
    ] {
        if let Ok(regex) = Regex::new(pattern) {
            for matched in regex.captures_iter(text) {
                let raw = if group == 1 {
                    matched.get(1).map_or("", |span| span.as_str())
                } else {
                    matched.get(0).map_or("", |span| span.as_str())
                };
                let ordinal = (extracted.len() + 1) as i64;
                if let Some(call) = parse_tool_call(raw, ordinal) {
                    extracted.push(call);
                }
                if let Some(whole) = matched.get(0) {
                    consumed.push((whole.start(), whole.end()));
                }
            }
        }
        if !extracted.is_empty() {
            break;
        }
    }

    if consumed.is_empty() {
        return ExtractResult {
            calls: extracted,
            cleaned_text: text.trim().to_string(),
        };
    }

    consumed.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in consumed {
        match merged.last_mut() {
            None => merged.push((start, end)),
            Some(last) if start > last.1 => merged.push((start, end)),
            Some(last) => {
                if end > last.1 {
                    last.1 = end;
                }
            }
        }
    }

    let mut parts: Vec<&str> = Vec::new();
    let mut cursor = 0usize;
    for (start, end) in merged {
        if cursor < start {
            parts.push(&text[cursor..start]);
        }
        cursor = cursor.max(end);
    }
    if cursor < text.len() {
        parts.push(&text[cursor..]);
    }
    let cleaned = parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    ExtractResult {
        calls: extracted,
        cleaned_text: cleaned,
    }
}
