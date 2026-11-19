//! Relay managed-stream pure subset — F3-Relay.
//!
//! Ports the routing, JSON-equality, chunk-matching and stream-accumulation logic
//! of `agent/relay_llm.py` (`_api_mode`, `_relay_operation_name`, `_relay_metadata`,
//! `_canonical_json`/`_json_equal`, `_response_model_name`, ManagedLlmStream's
//! chunk-matching state machine, `AnthropicStreamAccumulator`) and
//! `agent/chat_completion_helpers_relay.py` (`RelayChatAccumulator`), plus the two
//! helpers that accumulator reaches through:
//! `agent/chat_completion_helpers_tool_calls.py` (`_ToolCallAccumulator`),
//! `session_rules/turns.py` (`flatten_message_text`) and
//! `agent/reasoning_summaries.py` (`separate_glued_reasoning_blocks`).
//!
//! No network, no async runtime, no session/DB access: everything here is a pure
//! transform over JSON payloads. The accumulators are the seam a future Relay
//! Transport composes on top. Byte-parity is enforced by
//! `tests/relay_codec_parity.rs` against fixtures recorded from the pinned Python.
//!
//! Deliberately out of scope (PARTIAL — see `migration/gen_relay_codec_fixtures.py`
//! for the recorded gaps): ManagedLlmStream's event-loop lifecycle (runtime leases,
//! logical scopes, aclose timeouts, unmanaged branch, `_prime_completed_response`
//! priming) and `_provider_stream`'s provider-callback plumbing stay Python-owned;
//! `_jsonable`'s SDK-object branches (pydantic `model_dump`, `vars`, `str` fallback)
//! run before the JSON boundary and are unreachable over `Value`; the
//! `_provider_request` codec round-trip overlay is not part of the accumulator
//! subset; `_namespace` chunk-adapter wrapping is a Python presentation detail, so
//! unmatched chunks are delivered unchanged here; Python `repr` fallbacks for
//! non-scalar delta fragments and `json.loads` NaN/Infinity acceptance are not
//! reproduced — fixtures stay on wire-representable payloads.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::py_json_dumps;

/// `api_mode -> (Relay operation name, codec class name on ``relay.codecs``)` from
/// `agent/relay_llm.py::_RELAY_PROTOCOL_BY_API_MODE`.
const RELAY_PROTOCOL_BY_API_MODE: [(&str, &str, &str); 3] = [
    (
        "chat_completions",
        "openai.chat_completions",
        "OpenAIChatCodec",
    ),
    (
        "codex_responses",
        "openai.responses",
        "OpenAIResponsesCodec",
    ),
    (
        "anthropic_messages",
        "anthropic.messages",
        "AnthropicMessagesCodec",
    ),
];

const NON_TEXT_PART_TYPES: [&str; 5] =
    ["image", "image_url", "input_image", "audio", "input_audio"];
const TEXT_KEYS: [&str; 5] = [
    "text",
    "content",
    "input_text",
    "output_text",
    "summary_text",
];

// ---------------------------------------------------------------------------
// Small total JSON helpers (no panics on malformed input).
// ---------------------------------------------------------------------------

fn json_truthy(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Number(n)) => !n.as_f64().is_some_and(|f| f == 0.0),
        Some(Value::Bool(true)) => true,
    }
}

/// Python `str()` over a JSON scalar: strings pass through, `True`/`False` render
/// capitalized, numbers render decimal. Arrays/objects fall back to a JSON dumps
/// rendering (Python's `repr` uses single quotes; that path is outside the pure
/// slice — wire deltas are scalars for every field this module feeds it).
fn py_str_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        other => py_json_dumps(other),
    }
}

/// Python `str(x or "")`: falsy values (null, false, 0, "", [], {}) render as "".
fn py_str_or_empty(v: Option<&Value>) -> String {
    match v {
        Some(v) if json_truthy(Some(v)) => py_str_value(v),
        _ => String::new(),
    }
}

/// `_jsonable_dict` (`agent/relay_llm.py`): the JSON-object projection; anything
/// else becomes `{}`. Over `Value` inputs `_jsonable` is the identity (its
/// SDK-object branches run before the JSON boundary on the Python side).
pub fn jsonable_dict(value: &Value) -> Value {
    match value {
        Value::Object(m) => Value::Object(m.clone()),
        _ => Value::Object(Map::new()),
    }
}

fn py_json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) > 0x7f => {
                for u in c.encode_utf16(&mut [0u16; 2]) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => out.push_str(&py_json_escape(s)),
        Value::Array(a) => {
            out.push('[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&py_json_escape(key));
                out.push(':');
                write_canonical(&m[*key], out);
            }
            out.push('}');
        }
    }
}

/// `_canonical_json` (`agent/relay_llm.py`): `json.dumps(value, sort_keys=True,
/// separators=(",", ":"))` with Python's default ASCII escaping. Floats needing
/// exotic `repr` forms (e.g. `1e+30`) are outside the fixture surface.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

/// `_json_equal`: structural equality under canonical (sorted-key, compact) JSON.
pub fn json_equal(left: &Value, right: &Value) -> bool {
    canonical_json(left) == canonical_json(right)
}

// ---------------------------------------------------------------------------
// Routing (`agent/relay_llm.py::_api_mode`, `_relay_operation_name`, `_relay_metadata`)
// ---------------------------------------------------------------------------

/// `_api_mode`: `str((metadata or {}).get("api_mode") or "")`.
pub fn api_mode(metadata: Option<&Value>) -> String {
    metadata
        .and_then(|m| m.get("api_mode"))
        .filter(|v| json_truthy(Some(v)))
        .map(py_str_value)
        .unwrap_or_default()
}

fn relay_protocol(mode: &str) -> Option<(&'static str, &'static str)> {
    RELAY_PROTOCOL_BY_API_MODE
        .iter()
        .find(|(known, _, _)| *known == mode)
        .map(|(_, operation, codec)| (*operation, *codec))
}

/// `_relay_operation_name`: Relay's canonical operation name when Hermes knows the
/// API mode; otherwise the physical provider name.
pub fn relay_operation_name(provider_name: &str, metadata: Option<&Value>) -> String {
    match relay_protocol(&api_mode(metadata)) {
        Some((operation, _)) => operation.to_string(),
        None => provider_name.to_string(),
    }
}

/// The codec class name paired with `api_mode` on `relay.codecs` (second half of
/// `_RELAY_PROTOCOL_BY_API_MODE`; Python reads it in `_codec`).
pub fn relay_codec_class(mode: &str) -> Option<&'static str> {
    relay_protocol(mode).map(|(_, codec)| codec)
}

/// `_relay_metadata`: preserve the physical provider on the managed call's metadata
/// (`setdefault` — an existing `hermes.provider` key wins even when falsy).
pub fn relay_metadata(provider_name: &str, metadata: Option<&Value>) -> Value {
    let mut out = match metadata.map(jsonable_dict) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    out.entry("hermes.provider".to_string())
        .or_insert_with(|| Value::String(provider_name.to_string()));
    Value::Object(out)
}

/// `_response_model_name`: a provider-reported model name when one is available.
pub fn response_model_name(response: &Value) -> Option<String> {
    let value = match response {
        Value::Object(m) => m.get("model").cloned(),
        // Python also reads `.model` off attribute objects; over JSON the key read
        // is the only reachable form.
        _ => None,
    };
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// ManagedLlmStream chunk-matching ledger (`agent/relay_llm.py::__next__`)
// ---------------------------------------------------------------------------

/// One consumer delivery out of `ManagedLlmStream.__next__`'s matching block.
#[derive(Debug, Clone, PartialEq)]
pub enum ChunkResolution {
    /// A recorded raw provider chunk matched the relay chunk and is replayed verbatim.
    Raw(Value),
    /// No raw source matched: the relay-transformed chunk goes through the chunk
    /// adapter. `_namespace` wrapping is a Python presentation detail, so the pure
    /// core delivers the chunk unchanged.
    Transformed(Value),
}

/// Pure core of `ManagedLlmStream`'s chunk bookkeeping: the recorded
/// `(encoded, raw)` provider chunks plus the `output_modified` /
/// `delivered_unmatched` flags the consumer-facing behavior hangs on.
///
/// Python records `encoded_chunk = _jsonable(chunk)`; over JSON payloads that
/// encoding is the identity, so `record` stores the payload itself.
#[derive(Debug, Default, Clone)]
pub struct ManagedStreamLedger {
    raw_chunks: Vec<(Value, Value)>,
    output_modified: bool,
    delivered_unmatched: bool,
}

impl ManagedStreamLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// `_provider_stream`: record one raw provider chunk for identity replay.
    pub fn record(&mut self, raw: Value) {
        self.raw_chunks.push((raw.clone(), raw));
    }

    /// `__next__`'s matching block: scan the recorded raw chunks for a JSON-equal
    /// source, replay it verbatim, and drop the consumed prefix (earlier raws stay
    /// unrepresented — Relay filtered them, so a raw replay would duplicate output).
    /// Unmatched chunks latch `delivered_unmatched` and count as modified output.
    pub fn resolve(&mut self, chunk: &Value) -> ChunkResolution {
        for (index, (encoded, raw)) in self.raw_chunks.iter().enumerate() {
            if json_equal(chunk, encoded) {
                if index > 0 {
                    self.output_modified = true;
                }
                let raw = raw.clone();
                self.raw_chunks.drain(0..=index);
                return ChunkResolution::Raw(raw);
            }
        }
        self.output_modified = true;
        self.delivered_unmatched = true;
        ChunkResolution::Transformed(chunk.clone())
    }

    /// The `StopAsyncIteration` branch: undelivered raw chunks mean Relay rewrote
    /// or reordered the stream, so the output the consumer saw was modified.
    pub fn finish(&mut self) {
        if !self.raw_chunks.is_empty() {
            self.output_modified = true;
        }
    }

    /// `_preserve_pending_provider_chunks`: hand back every undelivered raw chunk
    /// for the provider-replay fallback (the ledger is emptied, as in Python).
    pub fn pending_raw(&mut self) -> Vec<Value> {
        self.raw_chunks.drain(..).map(|(_, raw)| raw).collect()
    }

    pub fn has_pending(&self) -> bool {
        !self.raw_chunks.is_empty()
    }

    pub fn output_modified(&self) -> bool {
        self.output_modified
    }

    pub fn delivered_unmatched(&self) -> bool {
        self.delivered_unmatched
    }
}

// ---------------------------------------------------------------------------
// Text helpers (session_rules/turns.py, agent/reasoning_summaries.py)
// ---------------------------------------------------------------------------

/// `_text_from_part` (`session_rules/turns.py`): visible text from one message
/// content part; non-text part types and non-string text fields render empty.
fn text_from_part(part: &Value) -> String {
    let Some(m) = part.as_object() else {
        return match part {
            Value::String(s) => s.clone(),
            _ => String::new(),
        };
    };
    let ptype = m
        .get("type")
        .filter(|v| json_truthy(Some(v)))
        .map(py_str_value)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if NON_TEXT_PART_TYPES.contains(&ptype.as_str()) {
        return String::new();
    }
    for key in TEXT_KEYS {
        if let Some(Value::String(text)) = m.get(key) {
            return text.clone();
        }
    }
    String::new()
}

/// `flatten_message_text` (`session_rules/turns.py`): visible text from common
/// chat/Responses message content shapes. The `str()` fallback for non-wire
/// scalars matches Python's rendering for bools and numbers; dict/list reprs are
/// outside the pure slice (see the module PARTIAL notes).
pub fn flatten_message_text(content: &Value, sep: &str) -> String {
    match content {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(text_from_part)
            .filter(|chunk| !chunk.is_empty())
            .collect::<Vec<_>>()
            .join(sep),
        other => {
            let text = text_from_part(other);
            if text.is_empty() {
                py_str_value(other)
            } else {
                text
            }
        }
    }
}

/// `separate_glued_reasoning_blocks` (`agent/reasoning_summaries.py`): return the
/// delta, prefixed with a paragraph break when it glues onto `previous` — a
/// *closed* bold heading butting a non-space-ended previous fragment.
pub fn separate_glued_reasoning_blocks(previous: &str, delta: &Value) -> String {
    let delta = flatten_message_text(delta, "");
    let glued = !previous.is_empty()
        && !delta.is_empty()
        && previous
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
        && delta.starts_with("**")
        && delta[2..].contains("**");
    if glued { format!("\n\n{delta}") } else { delta }
}

// ---------------------------------------------------------------------------
// Tool-call delta assembly (agent/chat_completion_helpers_tool_calls.py)
// ---------------------------------------------------------------------------

/// One accumulated tool-call entry (`acc[slot]` in `_ToolCallAccumulator`). Key
/// order in `materialize` mirrors the Python dict: id, type, function,
/// extra_content, then thought_signature once assigned.
#[derive(Debug, Default, Clone)]
struct ToolCallEntry {
    id: String,
    name: Value,
    extra_content: Option<Value>,
    thought_signature: Option<String>,
}

/// `(parts scanned, depth, in_string, escaped, started)` scan state for
/// `_arguments_closed` (structural completion, not strict JSON validity).
type ArgScan = (usize, i64, bool, bool, bool);

/// Mirror of `_ToolCallAccumulator`: assemble streamed tool-call deltas into
/// complete `tool_calls` entries. Ollama-compatible endpoints reuse index 0 for
/// every call in a parallel batch, distinguishing them only by id, so a new id at
/// an already-seen raw index is redirected to a fresh slot — only when a *named*
/// delta says so and, for a same-name delta, once the current call's arguments
/// have structurally closed.
#[derive(Debug, Default)]
struct ToolCallAccumulator {
    acc: BTreeMap<i64, ToolCallEntry>,
    notified: BTreeSet<i64>,
    last_id_at_idx: BTreeMap<i64, Value>,
    active_slot_by_idx: BTreeMap<i64, i64>,
    argument_parts: BTreeMap<i64, Vec<String>>,
    arg_scan: BTreeMap<i64, ArgScan>,
}

impl ToolCallAccumulator {
    /// Whether a fresh id at a reused raw index opens a new call or continues the
    /// current one (`_starts_new_call`). LM Studio and Kimi send a fresh id on
    /// every argument fragment with no name, and some MiniMax routes resend the
    /// same name on each fragment too: only a named delta can start a call, and a
    /// same-name one only once the current call's arguments have closed.
    fn starts_new_call(&mut self, delta: &Value, slot: i64) -> bool {
        let Some(name) = delta
            .get("function")
            .and_then(|f| f.get("name"))
            .filter(|n| json_truthy(Some(n)))
            .cloned()
        else {
            return false;
        };
        let current = self
            .acc
            .get(&slot)
            .map(|e| e.name.clone())
            .unwrap_or(Value::Null);
        if current != name {
            return true;
        }
        self.arguments_closed(slot)
    }

    /// `_arguments_closed`: brackets balanced outside strings. Scans only
    /// fragments added since the last check (linear over the call).
    fn arguments_closed(&mut self, slot: i64) -> bool {
        let (done, mut depth, mut in_string, mut escaped, mut started) = self
            .arg_scan
            .get(&slot)
            .copied()
            .unwrap_or((0, 0, false, false, false));
        let total = self.argument_parts.get(&slot).map_or(0, Vec::len);
        for part in self
            .argument_parts
            .get(&slot)
            .map(|parts| parts[done.min(total)..].to_vec())
            .unwrap_or_default()
        {
            for ch in part.chars() {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        in_string = false;
                    }
                } else if ch == '"' {
                    in_string = true;
                } else if ch == '{' || ch == '[' {
                    depth += 1;
                    started = true;
                } else if ch == '}' || ch == ']' {
                    depth -= 1;
                }
            }
        }
        self.arg_scan
            .insert(slot, (total, depth, in_string, escaped, started));
        started && depth == 0 && !in_string
    }

    /// `feed`: merge one delta; return the tool name the first time it is complete.
    fn feed(&mut self, delta: &Value) -> Option<Value> {
        let get = |key: &str| delta.get(key);
        // Python keys the per-index dicts by the raw index value; non-int indexes
        // never occur on the wire (a missing/null index degrades to 0 here).
        let raw_idx = get("index").and_then(Value::as_i64).unwrap_or(0);

        let id_value = get("id").cloned().unwrap_or(Value::Null);
        // delta_id = tc_id or "" — falsy ids (null, "", 0) behave as absent.
        let delta_id = if json_truthy(Some(&id_value)) {
            Some(id_value.clone())
        } else {
            None
        };
        // isinstance(tc_id, int) -> str(tc_id) (Poolside sends integer ids; Python
        // bools are ints, so True renders "True").
        let entry_id = match &id_value {
            Value::String(s) if !s.is_empty() => s.clone(),
            Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
            Value::Bool(true) => "True".to_string(),
            _ => String::new(),
        };

        self.active_slot_by_idx.entry(raw_idx).or_insert(raw_idx);
        let redirect = match (&delta_id, self.last_id_at_idx.get(&raw_idx)) {
            (Some(id), Some(last)) => {
                id != last && {
                    let slot = self.active_slot_by_idx[&raw_idx];
                    self.starts_new_call(delta, slot)
                }
            }
            _ => false,
        };
        if redirect {
            let next_slot = self.acc.keys().next_back().copied().unwrap_or(-1) + 1;
            self.active_slot_by_idx.insert(raw_idx, next_slot);
        }
        if let Some(id) = &delta_id {
            self.last_id_at_idx.insert(raw_idx, id.clone());
        }
        let idx = self.active_slot_by_idx[&raw_idx];

        let mut args_fragment = None;
        let entry = self.acc.entry(idx).or_insert_with(|| ToolCallEntry {
            id: entry_id.clone(),
            ..ToolCallEntry::default()
        });
        if !entry_id.is_empty() {
            entry.id = entry_id;
        }
        if let Some(function) = get("function")
            .filter(|f| json_truthy(Some(f)))
            .and_then(Value::as_object)
        {
            // Assignment, not append: names arrive complete and some providers
            // (MiniMax via NVIDIA NIM) resend the full name every chunk.
            if let Some(name) = function.get("name").filter(|n| json_truthy(Some(n))) {
                entry.name = name.clone();
            }
            if let Some(Value::String(args)) = function.get("arguments") {
                if !args.is_empty() {
                    args_fragment = Some(args.clone());
                }
            }
            // Some gateways sign Gemini 3 calls inside ``function``.
            if let Some(Value::String(sig)) = function.get("thought_signature") {
                if !sig.is_empty() {
                    entry.thought_signature = Some(sig.clone());
                }
            }
        }
        if let Some(extra) = get("extra_content").filter(|v| !v.is_null()) {
            entry.extra_content = Some(extra.clone());
        }
        if let Some(args) = args_fragment {
            self.argument_parts.entry(idx).or_default().push(args);
        }

        let name = self
            .acc
            .get(&idx)
            .map(|e| e.name.clone())
            .unwrap_or(Value::Null);
        if json_truthy(Some(&name)) && self.notified.insert(idx) {
            return Some(name);
        }
        None
    }

    /// `materialize`: join buffered argument deltas into each entry's
    /// `arguments`; slot-ordered. Idempotent (the parts are joined on read).
    fn materialize(&self) -> Vec<Value> {
        self.acc
            .iter()
            .map(|(slot, entry)| {
                let arguments = self
                    .argument_parts
                    .get(slot)
                    .map(|parts| parts.concat())
                    .unwrap_or_default();
                let mut function = Map::new();
                function.insert("name".to_string(), entry.name.clone());
                function.insert("arguments".to_string(), Value::String(arguments));
                let mut out = Map::new();
                out.insert("id".to_string(), Value::String(entry.id.clone()));
                out.insert("type".to_string(), Value::String("function".to_string()));
                out.insert("function".to_string(), Value::Object(function));
                out.insert(
                    "extra_content".to_string(),
                    entry.extra_content.clone().unwrap_or(Value::Null),
                );
                if let Some(sig) = &entry.thought_signature {
                    out.insert("thought_signature".to_string(), Value::String(sig.clone()));
                }
                Value::Object(out)
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// RelayChatAccumulator (agent/chat_completion_helpers_relay.py)
// ---------------------------------------------------------------------------

/// Rebuild a chat.completion from Relay's post-intercept chunk dicts. Relay
/// invokes its collector for every post-intercept chunk and then its finalizer as
/// soon as the provider stream ends — concurrently with Hermes' consumer thread —
/// so the finalizer builds Relay's recorded response from collector-observed
/// state only. Sibling of `AnthropicStreamAccumulator`.
#[derive(Debug, Default)]
pub struct RelayChatAccumulator {
    content: Vec<String>,
    reasoning: Vec<String>,
    refusal: Vec<String>, // OpenAI ``delta.refusal`` — a refusal is content, not an empty stream
    reasoning_details: Vec<Value>, // opaque provider records; order preserved verbatim
    tool_calls: ToolCallAccumulator,
    model: Option<Value>,
    usage: Option<Value>,
    finish_reason: Option<Value>,
    role: Value,
}

impl RelayChatAccumulator {
    pub fn new() -> Self {
        Self {
            role: Value::String("assistant".to_string()),
            ..Self::default()
        }
    }

    pub fn observe(&mut self, chunk: &Value) {
        let Some(m) = chunk.as_object() else { return };
        if let Some(model) = m.get("model").filter(|v| json_truthy(Some(v))) {
            self.model = Some(model.clone());
        }
        if let Some(usage) = m.get("usage").filter(|v| json_truthy(Some(v))) {
            self.usage = Some(usage.clone());
        }
        // Hermes never requests n>1: only choices[0] is observed.
        let Some(choice) = m
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return;
        };
        let Some(choice) = choice.as_object() else {
            return;
        };
        if let Some(reason) = choice.get("finish_reason").filter(|v| json_truthy(Some(v))) {
            self.finish_reason = Some(reason.clone());
        }
        let Some(delta) = choice.get("delta").and_then(Value::as_object) else {
            return;
        };
        if let Some(role) = delta.get("role").filter(|v| json_truthy(Some(v))) {
            self.role = role.clone();
        }
        let text = flatten_message_text(delta.get("content").unwrap_or(&Value::Null), "");
        if !text.is_empty() {
            self.content.push(text);
        }
        // Python extends with any truthy value; wire deltas always carry a list
        // (non-list contributions are outside the pure slice).
        if let Some(Value::Array(details)) = delta.get("reasoning_details") {
            self.reasoning_details.extend(details.iter().cloned());
        }
        let reasoning = delta
            .get("reasoning_content")
            .filter(|v| json_truthy(Some(v)))
            .or_else(|| delta.get("reasoning").filter(|v| json_truthy(Some(v))));
        if let Some(reasoning) = reasoning {
            let previous = self.reasoning.last().map(String::as_str).unwrap_or("");
            let block = separate_glued_reasoning_blocks(previous, reasoning);
            self.reasoning.push(block);
        }
        if let Some(Value::String(refusal)) = delta.get("refusal") {
            if !refusal.is_empty() {
                self.refusal.push(refusal.clone());
            }
        }
        if let Some(Value::Array(tool_calls)) = delta.get("tool_calls") {
            for tc_delta in tool_calls {
                self.tool_calls.feed(tc_delta);
            }
        }
    }

    pub fn finalize(&self) -> Value {
        let tool_calls = self.tool_calls.materialize();
        let join_or_null = |parts: &[String]| -> Value {
            if parts.is_empty() {
                Value::Null
            } else {
                Value::String(parts.concat())
            }
        };
        let message = json!({
            "role": self.role.clone(),
            "content": join_or_null(&self.content),
            "reasoning_content": join_or_null(&self.reasoning),
            "refusal": join_or_null(&self.refusal),
            "reasoning_details": if self.reasoning_details.is_empty() {
                Value::Null
            } else {
                Value::Array(self.reasoning_details.clone())
            },
            "tool_calls": if tool_calls.is_empty() {
                Value::Null
            } else {
                Value::Array(tool_calls)
            },
        });
        // "stop" also covers Nous Portal ``lastOne`` usage frames, which carry no finish_reason.
        let finish_reason = self
            .finish_reason
            .clone()
            .filter(|v| json_truthy(Some(v)))
            .unwrap_or_else(|| Value::String("stop".to_string()));
        json!({
            "model": self.model.clone().unwrap_or(Value::Null),
            "usage": self.usage.clone().unwrap_or(Value::Null),
            "choices": [{"message": message, "finish_reason": finish_reason}],
        })
    }
}

// ---------------------------------------------------------------------------
// AnthropicStreamAccumulator (agent/relay_llm.py)
// ---------------------------------------------------------------------------

const APPEND_DELTA_FIELDS: [(&str, &str); 3] = [
    ("text_delta", "text"),
    ("thinking_delta", "thinking"),
    ("signature_delta", "signature"),
];

/// Rebuild an Anthropic Message from post-intercept SSE events. Pure accumulation
/// over injected events — the Transport later feeds it what the wire produces.
#[derive(Debug, Default, Clone)]
pub struct AnthropicStreamAccumulator {
    message: Map<String, Value>,
    blocks: BTreeMap<i64, Map<String, Value>>,
}

impl AnthropicStreamAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// `observe`: dispatch on the event `type`; unknown types and non-dict
    /// payloads are ignored.
    pub fn observe(&mut self, event: &Value) {
        let Some(payload) = event.as_object() else {
            return;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("message_start") => self.on_message_start(payload),
            Some("content_block_start") => self.on_content_block_start(payload),
            Some("content_block_delta") => self.on_content_block_delta(payload),
            Some("message_delta") => self.on_message_delta(payload),
            _ => {}
        }
    }

    fn on_message_start(&mut self, payload: &Map<String, Value>) {
        let Some(message) = payload.get("message").and_then(Value::as_object) else {
            return;
        };
        for key in ["id", "type", "role", "model", "usage"] {
            if let Some(value) = message.get(key) {
                self.message.insert(key.to_string(), value.clone());
            }
        }
    }

    fn on_content_block_start(&mut self, payload: &Map<String, Value>) {
        let Some(index) = payload.get("index").and_then(Value::as_i64) else {
            return;
        };
        let Some(block) = payload.get("content_block").and_then(Value::as_object) else {
            return;
        };
        self.blocks.insert(index, block.clone());
    }

    fn on_content_block_delta(&mut self, payload: &Map<String, Value>) {
        let Some(index) = payload.get("index").and_then(Value::as_i64) else {
            return;
        };
        let Some(delta) = payload.get("delta").and_then(Value::as_object) else {
            return;
        };
        let block = self.blocks.entry(index).or_default();
        let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
        if let Some((_, field)) = APPEND_DELTA_FIELDS
            .iter()
            .find(|(kind, _)| *kind == delta_type)
        {
            let current = py_str_or_empty(block.get(*field));
            let addition = py_str_or_empty(delta.get(*field));
            block.insert(field.to_string(), Value::String(current + &addition));
        } else if delta_type == "input_json_delta" {
            let previous = match block.remove("_partial_json") {
                Some(Value::String(s)) => s,
                Some(other) => py_str_value(&other),
                None => String::new(),
            };
            let addition = py_str_or_empty(delta.get("partial_json"));
            block.insert(
                "_partial_json".to_string(),
                Value::String(previous + &addition),
            );
        } else if delta_type == "citations_delta" && delta.contains_key("citation") {
            // Python's setdefault assumes a missing-or-list slot (a non-list slot
            // would raise); this total port starts a fresh list in that case.
            let citation = delta["citation"].clone();
            let mut citations = match block.get("citations") {
                Some(Value::Array(existing)) => existing.clone(),
                _ => Vec::new(),
            };
            citations.push(citation);
            block.insert("citations".to_string(), Value::Array(citations));
        }
    }

    fn on_message_delta(&mut self, payload: &Map<String, Value>) {
        if let Some(delta) = payload.get("delta").and_then(Value::as_object) {
            for key in ["stop_reason", "stop_sequence", "stop_details"] {
                if let Some(value) = delta.get(key) {
                    self.message.insert(key.to_string(), value.clone());
                }
            }
        }
        if let Some(usage) = payload.get("usage") {
            let merged = match (self.message.get("usage"), usage) {
                (Some(Value::Object(current)), Value::Object(new_usage)) => {
                    let mut out = current.clone();
                    // The SDK's MessageDeltaUsage serializes unset fields as null;
                    // they must not erase message_start's input/cache counts.
                    for (key, value) in new_usage {
                        if !value.is_null() {
                            out.insert(key.clone(), value.clone());
                        }
                    }
                    Value::Object(out)
                }
                _ => usage.clone(),
            };
            self.message.insert("usage".to_string(), merged);
        }
    }

    /// `finalize`: index-ordered blocks with `_partial_json` parsed into `input`
    /// (a fragment that fails to parse stays a string), merged under the message.
    pub fn finalize(&self) -> Value {
        let mut out = self.message.clone();
        let blocks = self
            .blocks
            .values()
            .map(|block| {
                let mut assembled = block.clone();
                if let Some(partial) = assembled.remove("_partial_json") {
                    let input = match &partial {
                        Value::String(s) => {
                            serde_json::from_str::<Value>(s).unwrap_or_else(|_| partial.clone())
                        }
                        other => other.clone(),
                    };
                    assembled.insert("input".to_string(), input);
                }
                Value::Object(assembled)
            })
            .collect::<Vec<_>>();
        out.insert("content".to_string(), Value::Array(blocks));
        Value::Object(out)
    }

    /// `response`: the merged response consumed by Hermes — base fields first,
    /// accumulated message fields overwriting them, blocks as `content` unless a
    /// base carried content and the stream produced none.
    pub fn response(&self, base: Option<&Value>) -> Value {
        let assembled = self.finalize();
        let mut merged = match base.map(jsonable_dict) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        let content = assembled
            .get("content")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        if let Some(fields) = assembled.as_object() {
            for (key, value) in fields {
                if key != "content" {
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
        let content_truthy = content.as_array().is_some_and(|blocks| !blocks.is_empty());
        if content_truthy || !merged.contains_key("content") {
            merged.insert("content".to_string(), content);
        }
        Value::Object(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_table_and_metadata() {
        let metadata = json!({"api_mode": "codex_responses"});
        assert_eq!(
            relay_operation_name("phys", Some(&metadata)),
            "openai.responses"
        );
        assert_eq!(
            relay_codec_class("codex_responses"),
            Some("OpenAIResponsesCodec")
        );
        assert_eq!(relay_operation_name("phys", None), "phys");
        let meta = relay_metadata("phys", Some(&metadata));
        assert_eq!(meta["hermes.provider"], "phys");
        let with_existing = relay_metadata("phys", Some(&json!({"hermes.provider": "kept"})));
        assert_eq!(with_existing["hermes.provider"], "kept");
    }

    #[test]
    fn tool_call_slot_split_and_glue() {
        let mut acc = RelayChatAccumulator::new();
        acc.observe(&json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "call_1", "function": {"name": "f", "arguments": "{\"a\":1}"}},
        ]}}]}));
        acc.observe(&json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "call_2", "function": {"name": "g", "arguments": "{}"}},
        ]}}]}));
        acc.observe(&json!({"choices": [{"delta": {"reasoning_content": "mid"}}]}));
        acc.observe(&json!({"choices": [{"delta": {"reasoning_content": "**H**"}}]}));
        let out = acc.finalize();
        let calls = out["choices"][0]["message"]["tool_calls"]
            .as_array()
            .expect("calls");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1]["function"]["arguments"], "{}");
        assert_eq!(
            out["choices"][0]["message"]["reasoning_content"],
            "mid\n\n**H**"
        );
    }

    #[test]
    fn anthropic_usage_merge_and_partial_json() {
        let mut acc = AnthropicStreamAccumulator::new();
        acc.observe(
            &json!({"type": "message_start", "message": {"id": "m", "usage": {
            "input_tokens": 10, "output_tokens": 1}}}),
        );
        acc.observe(&json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "t", "name": "f", "input": {}}}));
        acc.observe(&json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": "{\"a\": 1}"}}));
        acc.observe(
            &json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
            "usage": {"output_tokens": 5, "input_tokens": null}}),
        );
        let out = acc.finalize();
        assert_eq!(out["usage"]["input_tokens"], 10);
        assert_eq!(out["usage"]["output_tokens"], 5);
        assert_eq!(out["content"][0]["input"], json!({"a": 1}));
    }
}
