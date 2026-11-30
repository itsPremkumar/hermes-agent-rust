//! The agent turn loop: call the model, execute requested tools, feed results
//! back, repeat until the model produces a final answer or the cap is hit.
//!
//! Rust counterpart of `agent/conversation_loop.py::run_conversation`. The per-call
//! phases are ports of the named Python phase modules (each fn names its owner):
//!
//! * preflight compression gate — `agent/turn_preflight_gate.py::run_preflight_gate`
//!   + `agent/turn_preflight.py::run_preflight_compression`
//! * overflow recovery — `agent/turn_overflow.py::recover_from_overflow`
//! * truncation recovery — `agent/turn_truncation.py::recover_from_truncation`
//! * request assembly (deterministic subset) — `agent/turn_request_assembly.py`
//!
//! Provider calls stay behind [`ChatClient`]; the summarizer/session service stays
//! behind [`CompactionEngine`]; user-facing side effects stay behind [`EventSink`].
//! Parity contract: `migration/fixtures/turn_loop_phases.json`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{BackendError, Result};
use crate::gateway_events::{
    EventContext, MessageCompletePayload, MessageDeltaPayload, TurnStatus, message_complete,
    message_delta,
};
use crate::live_compaction::{CompactionLlm, LlmCompaction, Thresholds, TokenCounter};
use crate::llm::{
    ChatResponse, Choice, LlmClient, Message, ToolCall, ToolSpec, canonicalize_tool_call_arguments,
    estimate_tokens_rough, normalize_finish_reason, repair_tool_call_arguments,
    serialized_messages_bytes,
};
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

    /// Additive streaming variant. `on_delta` is called zero or more times with
    /// incremental text **before** the returned response resolves. The default
    /// keeps the non-streaming behaviour and emits nothing, so every existing
    /// `complete`-only implementation (tests, recorded clients) stays valid.
    fn complete_stream<F>(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_delta: &mut F,
    ) -> impl std::future::Future<Output = Result<ChatResponse>>
    where
        F: FnMut(&str),
    {
        let _ = on_delta;
        self.complete(model, messages, tools)
    }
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

    // `complete_stream` is a public RPITIT seam whose returned future intentionally
    // carries no `+ Send` bound (unlike `complete`). Rewriting it as `async fn`
    // changes how that opaque future's auto-trait bounds are expressed, which can
    // break downstream callers; keep the explicit `impl Future` signature.
    #[allow(clippy::manual_async_fn)]
    fn complete_stream<F>(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_delta: &mut F,
    ) -> impl std::future::Future<Output = Result<ChatResponse>>
    where
        F: FnMut(&str),
    {
        async move {
            let full = LlmClient::chat_stream(self, model, messages, tools, on_delta).await?;
            // The transport exposes only the assembled text on a stream, not
            // tool calls / finish reason. Never invent a finish reason: the
            // streamed answer is an assistant text row with an unknown reason.
            Ok(ChatResponse {
                choices: vec![Choice {
                    message: Message::text("assistant", &full),
                    finish_reason: None,
                }],
            })
        }
    }
}

#[derive(Debug)]
pub struct TurnOutcome {
    pub total_messages: usize,
    pub finish_reason: Option<String>,
}

// ─── Side-effect seam ──────────────────────────────────────────────────────────────────────
//
// The Python phases surface warnings/status/persistence through `agent._emit_status`,
// `agent._persist_session` and friends. The port routes them through one sink; the
// recorded fixture event arrays are the parity contract for the contract-level kinds
// (tests drop the verbose console `vprint`/`print` kinds, which are not contract).

/// Side-effect sink for the ported phases. Every method mirrors one Python
/// `agent._*` call and records the same event shape the fixture generator records.
pub trait EventSink {
    fn event(&mut self, _event: Value) {}
    fn refund_budget(&mut self) {
        self.event(json!("budget.refund"));
    }
    fn persist(&mut self, messages_len: usize) {
        self.event(json!(["persist", messages_len]));
    }
    fn flush_status(&mut self) {
        self.event(json!(["flush"]));
    }
    fn status(&mut self, msg: &str) {
        self.event(json!(["status", msg]));
    }
    fn diagnostic_status(&mut self, msg: &str) {
        self.event(json!(["diagnostic", msg]));
    }
    fn buffer_status(&mut self, msg: &str) {
        self.event(json!(["buffer_status", msg]));
    }
    fn buffer_diagnostic(&mut self, msg: &str) {
        self.event(json!(["buffer_diagnostic", msg]));
    }
    fn vprint(&mut self, msg: &str) {
        self.event(json!(["vprint", msg]));
    }
    fn buffer_vprint(&mut self, msg: &str) {
        self.event(json!(["buffer_vprint", msg]));
    }
    fn warn_overflow_blocked(&mut self, reason: &str, tokens: usize, threshold: usize) {
        self.event(json!(["warn_overflow_blocked", reason, tokens, threshold]));
    }
    fn warn_uncompressed_overflow(&mut self, tokens: usize, ctx: usize) {
        self.event(json!(["warn_uncompressed_overflow", tokens, ctx]));
    }
    fn clear_overflow_warn(&mut self) {
        self.event(json!(["clear_overflow_warn"]));
    }
    fn compress_context(
        &mut self,
        trigger: &str,
        approx_tokens: usize,
        overflow_reason: Option<&str>,
    ) {
        self.event(json!([
            "compress_context",
            trigger,
            approx_tokens,
            overflow_reason
        ]));
    }
    fn cleanup_task_resources(&mut self, task_id: &str) {
        self.event(json!(["cleanup", task_id]));
    }

    /// Canonical `message.delta` observation with the allocated seq. The host
    /// may route these frames to a WebSocket writer or ignore them and use the
    /// injected delta callback instead; either way the wire shape is identical
    /// to `gateway_events::message_delta`.
    fn message_delta(&mut self, ctx: &EventContext, text: &str) {
        self.event(
            message_delta(
                ctx,
                &MessageDeltaPayload {
                    text: Some(text.to_string()),
                    ..MessageDeltaPayload::default()
                },
                None,
            )
            .to_wire(),
        );
    }

    /// Canonical `message.complete` observation. The turn calls this at most
    /// once, never on an error path (no fabricated completion).
    fn message_complete(&mut self, ctx: &EventContext, text: &str) {
        self.event(
            message_complete(
                ctx,
                &MessageCompletePayload {
                    text: Value::String(text.to_string()),
                    status: Some(TurnStatus::Complete),
                    ..MessageCompletePayload::default()
                },
                None,
            )
            .to_wire(),
        );
    }
}

/// Production sink: the CLI loop discards phase chatter.
pub struct NullSink;
impl EventSink for NullSink {}

// ─── Compaction seam ───────────────────────────────────────────────────────────────────────

/// The summarizer/session service the phases call into. Mirrors the duck-typed
/// `agent.context_compressor` + `agent._compress_context` surface; the real engine
/// arrives with the provider/session phase, tests replay recorded engine behavior.
pub trait CompactionEngine {
    /// `compressor.threshold_tokens`.
    fn threshold_tokens(&self) -> usize;
    /// `compressor.context_length`.
    fn context_length(&self) -> usize;
    /// `compressor.should_compress(tokens)`.
    fn should_compress(&self, request_tokens: usize) -> bool;
    /// `compressor.should_compress_info(tokens) -> (should, reason)`; `None` when the
    /// engine predates the hook (Python `getattr(compressor, "should_compress_info", None)`).
    fn should_compress_info(&self, request_tokens: usize) -> Option<(bool, Option<String>)> {
        let _ = request_tokens;
        None
    }
    /// `compressor.should_defer_preflight_to_real_usage(tokens)`.
    fn defer_preflight(&self, request_tokens: usize) -> bool {
        let _ = request_tokens;
        false
    }
    /// `compressor.get_active_compression_failure_cooldown()`.
    fn active_cooldown(&self) -> Option<u64> {
        None
    }
    /// `agent._compress_context(...)`; `None` = the SAME list object came back (the pass
    /// no-oped — a temporary defer when the lock/transient signals are active).
    fn compress(
        &self,
        messages: Vec<Value>,
        trigger: &str,
        approx_tokens: usize,
        overflow_reason: Option<&str>,
    ) -> Option<Vec<Value>>;
    /// `context_compression_timed_out(agent)` (read after the compress call, like Python).
    fn compression_timed_out(&self) -> bool {
        false
    }
    /// `compression_skipped_due_to_lock(agent)`.
    fn lock_skip_active(&self) -> bool {
        false
    }
    /// `compression_blocked_transiently(agent)`.
    fn transient_block_active(&self) -> bool {
        false
    }
    /// `_maybe_grow_local_window`: `Some(new_window)` when a managed local runtime granted one.
    fn grow_window(&self, request_tokens: usize) -> Option<usize> {
        let _ = request_tokens;
        None
    }
    /// `compressor.update_model(...)` after a grown or provider-reported window.
    fn update_context_length(&self, new_length: usize);
    /// `agent._try_strip_image_parts_from_tool_messages` (the 413 last resort).
    fn strip_images_from_tool_messages(&self, api_messages: &[Value]) -> bool {
        let _ = api_messages;
        false
    }
    /// The model's known real max output tokens
    /// (`agent/turn_truncation.py::_model_output_limit`).
    fn model_output_limit(&self) -> Option<usize> {
        None
    }
}

/// Default engine for callers without a summarizer yet: never compresses, so overflow
/// recovery fails closed exactly like Python's incompressible-session contract.
pub struct NoCompaction;

impl CompactionEngine for NoCompaction {
    fn threshold_tokens(&self) -> usize {
        0
    }
    fn context_length(&self) -> usize {
        0
    }
    fn should_compress(&self, _request_tokens: usize) -> bool {
        false
    }
    fn compress(
        &self,
        _messages: Vec<Value>,
        _trigger: &str,
        _approx_tokens: usize,
        _overflow_reason: Option<&str>,
    ) -> Option<Vec<Value>> {
        None
    }
    fn update_context_length(&self, _new_length: usize) {}
}

// ─── Shared copy ───────────────────────────────────────────────────────────────────────────

/// Python `f"{n:,}"`.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let bytes = digits.as_bytes();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, b) in bytes.iter().enumerate() {
        out.push(*b as char);
        let rest = digits.len() - idx - 1;
        if rest > 0 && rest % 3 == 0 {
            out.push(',');
        }
    }
    out
}

/// Owner: `agent/model_metadata.py::MINIMUM_CONTEXT_LENGTH`.
const MINIMUM_CONTEXT_LENGTH: usize = 64_000;

/// Owner: `agent/conversation_loop.py::_COMPRESSION_TIMEOUT_FINAL_RESPONSE`.
const COMPRESSION_TIMEOUT_FINAL_RESPONSE: &str = "Context compression timed out without reducing this conversation. No messages were dropped. Start a fresh session with /new, or check auxiliary.compression before retrying /compress.";

/// Owner: `agent/conversation_compression.py::PRE_API_COMPRESSION_STATUS_TEMPLATE`.
const PRE_API_COMPRESSION_STATUS: &str = "📦 Pre-API compression: ~{tokens} tokens near the context/output limit. Compacting before the next model call.";

/// Owner: `agent/conversation_compression.py::COMPRESSION_RETRY_MESSAGES_STATUS_TEMPLATE`.
const COMPRESSION_RETRY_MESSAGES_STATUS: &str =
    "🗜️ Compressed {before} → {after} messages, retrying...";

/// Owner: `agent/conversation_compression.py::COMPRESSION_RETRY_TOO_LARGE_STATUS_TEMPLATE`.
const COMPRESSION_RETRY_TOO_LARGE_STATUS: &str =
    "🗜️ Context too large (~{tokens} tokens) — compressing ({attempt}/{cap})...";

/// Owner: `agent/conversation_loop.py::_compression_deferred_result` (lock copy).
const COMPRESSION_DEFERRED_LOCK: &str = "Context compression is already running for this session. Please retry in a moment — your next message will be processed once the concurrent compression finishes.";

/// Owner: `agent/conversation_loop.py::_compression_deferred_result` (transient copy).
const COMPRESSION_DEFERRED_TRANSIENT: &str = "Context compression is temporarily paused after a recent failed attempt. Please retry in a moment — compression will resume automatically (or run /compress to force a retry now).";

/// Owner: `agent/turn_failure_copy.py::_ONE_OFF_COPY["payload_too_large"]`.
fn payload_too_large_copy(model: &str) -> String {
    format!(
        "This conversation (including attachments) has grown too large to send to {model}, and \
         Hermes couldn't shrink it enough automatically. Start a new session with /new (your \
         history is kept), or try /compress once more."
    )
}

/// Owner: `agent/turn_failure_copy.py::_FAILURE_CODE_COPY["context_overflow"]`.
fn context_overflow_copy(model: &str) -> String {
    format!(
        "This conversation has grown too long for {model} to read, and Hermes couldn't shrink \
         it enough automatically. Start a new session with /new (your history is kept), or try \
         /compress once more. Switching to a model with a bigger context window also works."
    )
}

/// Owner: `agent/turn_failure_copy.py::_ONE_OFF_COPY["server_context_rejection"]`.
fn server_context_rejection_copy(model: &str, tokens: usize, window: usize) -> String {
    format!(
        "The model server rejected this request as too large, but this conversation is only \
         about {tokens} tokens — well under the {window}-token window Hermes knows for \
         {model} — so shrinking it would not help. Another request on the same server (for \
         example a background memory review from an earlier session) was probably holding its \
         capacity, or the server runs {model} with a smaller window than Hermes assumes. Wait a \
         moment and send /retry; if it keeps happening, check the server's context setting.",
        tokens = thousands(tokens),
        window = thousands(window),
    )
}

// ─── Error-payload parsers (overflow classification) ───────────────────────────────────────
//
// Ports of `agent/model_metadata.py`'s deterministic parsers. The Python versions are
// regex tables; these are hand-rolled scanners over the lowercased message (this crate
// takes no regex dependency). Pattern order mirrors the Python source; the recorded
// `overflow_classify` fixture section is the parity contract.

/// Skip an optional `is`/`of`/`:` separator (the shared tail of the window-pattern
/// scanners in `parse_context_limit_from_error`).
fn skip_optional_separator(text: &str, mut idx: usize) -> usize {
    idx = skip_ws(text, idx);
    let word_len = if text[idx..].starts_with("is") || text[idx..].starts_with("of") {
        2
    } else if text.as_bytes().get(idx) == Some(&b':') {
        1
    } else {
        0
    };
    skip_ws(text, idx + word_len)
}

fn digits_from(text: &str, start: usize, min_len: usize) -> Option<(u64, usize)> {
    let bytes = text.as_bytes();
    let mut idx = start;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx - start < min_len {
        return None;
    }
    text.get(start..idx)
        .and_then(|s| s.parse::<u64>().ok())
        .map(|v| (v, idx))
}

fn skip_ws(text: &str, mut start: usize) -> usize {
    let bytes = text.as_bytes();
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    start
}

fn in_sane_range(value: u64) -> bool {
    (1024..=10_000_000).contains(&value)
}

/// Context limit quoted in a provider error. Owner:
/// `agent/model_metadata.py::parse_context_limit_from_error`.
pub fn parse_context_limit_from_error(error_lower: &str) -> Option<u64> {
    let has_output_word = error_lower.contains("output limit")
        || error_lower.contains("output tokens")
        || error_lower.contains("output token");
    if has_output_word && !error_lower.contains("context") {
        return None;
    }
    // Patterns 1-2: "max_model_len N" / "maximum model length N".
    for anchor in ["max_model_len", "maximum model length"] {
        let mut from = 0usize;
        while let Some(pos) = error_lower[from..].find(anchor) {
            let idx = skip_ws(error_lower, from + pos + anchor.len());
            let idx = skip_optional_separator(error_lower, idx);
            if let Some((value, _)) = digits_from(error_lower, idx, 4) {
                if in_sane_range(value) {
                    return Some(value);
                }
            }
            from += pos + anchor.len();
        }
    }
    // Pattern 3: `(?:max(?:imum)?|limit)\s*(?:context\s*)?(?:length|size|window)?\s*(?:is|of|:)?\s*(\d{4,})`.
    if let Some((value, _)) = scan_max_limit_prefix(error_lower, 4)
        && in_sane_range(value)
    {
        return Some(value);
    }
    // Pattern 4: `context\s*(?:length|size|window)\s*(?:is|of|:)?\s*(\d{4,})`.
    if let Some((value, _)) = scan_context_word(error_lower, 4)
        && in_sane_range(value)
    {
        return Some(value);
    }
    // Pattern 5: `(\d{4,})\s*(?:token)?\s*(?:context|limit)`.
    if let Some((value, _)) = scan_digits_before_anchor(error_lower, 4, &["context", "limit"])
        && in_sane_range(value)
    {
        return Some(value);
    }
    // Pattern 6: `>\s*(\d{4,})\s*(?:max|limit|token)`.
    if let Some((value, _)) = scan_gt_then_digits(error_lower, 4)
        && in_sane_range(value)
    {
        return Some(value);
    }
    // Pattern 7: `(\d{4,})\s*(?:max(?:imum)?)\b`.
    if let Some((value, _)) = scan_digits_before_anchor(error_lower, 4, &["maximum", "max"])
        && in_sane_range(value)
    {
        return Some(value);
    }
    // Pattern 8: `supports?\s+(?:only\s+)?up\s+to\s+(\d{4,})`.
    let mut from = 0usize;
    while let Some(pos) = error_lower[from..].find("support") {
        let mut idx = from + pos + "support".len();
        if error_lower[idx..].starts_with('s') {
            idx += 1; // "supports"
        }
        idx = skip_ws(error_lower, idx);
        if error_lower[idx..].starts_with("only") {
            idx = skip_ws(error_lower, idx + 4);
        }
        idx = skip_ws(error_lower, idx);
        if error_lower[idx..].starts_with("up") {
            idx = skip_ws(error_lower, idx + 2);
            if error_lower[idx..].starts_with("to") {
                idx = skip_ws(error_lower, idx + 2);
                if let Some((value, _)) = digits_from(error_lower, idx, 4)
                    && in_sane_range(value)
                {
                    return Some(value);
                }
            }
        }
        from += pos + 1;
    }
    None
}

/// Owner: the third pattern in `parse_context_limit_from_error`.
fn scan_max_limit_prefix(text: &str, min_digits: usize) -> Option<(u64, usize)> {
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let anchor_len = if text[idx..].starts_with("maximum") {
            Some(7)
        } else if text[idx..].starts_with("limit") {
            Some(5)
        } else if text[idx..].starts_with("max") {
            Some(3)
        } else {
            None
        };
        if let Some(len) = anchor_len {
            let mut probe = skip_ws(text, idx + len);
            if text[probe..].starts_with("context") {
                probe = skip_ws(text, probe + "context".len());
            }
            for word in ["length", "size", "window"] {
                if text[probe..].starts_with(word) {
                    probe = skip_ws(text, probe + word.len());
                    break;
                }
            }
            let probe = skip_optional_separator(text, probe);
            if let Some((value, _)) = digits_from(text, probe, min_digits) {
                return Some((value, probe));
            }
        }
        idx += utf8_len(bytes[idx]);
    }
    None
}

/// Owner: the fourth pattern in `parse_context_limit_from_error`.
fn scan_context_word(text: &str, min_digits: usize) -> Option<(u64, usize)> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("context") {
        let mut probe = skip_ws(text, from + pos + "context".len());
        for word in ["length", "size", "window"] {
            if text[probe..].starts_with(word) {
                probe = skip_ws(text, probe + word.len());
                break;
            }
        }
        let probe = skip_optional_separator(text, probe);
        if let Some((value, _)) = digits_from(text, probe, min_digits) {
            return Some((value, probe));
        }
        from += pos + "context".len();
    }
    None
}

/// Scan a digit run, optional whitespace, an optional `token(s)` tail, then an anchor.
fn scan_digits_before_anchor(
    text: &str,
    min_digits: usize,
    anchors: &[&str],
) -> Option<(u64, usize)> {
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx].is_ascii_digit()
            && let Some((value, end)) = digits_from(text, idx, min_digits)
        {
            let mut probe = skip_ws(text, end);
            for tail in ["tokens", "token"] {
                if text[probe..].starts_with(tail) {
                    probe = skip_ws(text, probe + tail.len());
                    break;
                }
            }
            probe = skip_ws(text, probe);
            for anchor in anchors {
                if text[probe..].starts_with(anchor) {
                    let after = probe + anchor.len();
                    let boundary = bytes
                        .get(after)
                        .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
                    if boundary {
                        return Some((value, idx));
                    }
                }
            }
            idx = end;
            continue;
        }
        idx += utf8_len(bytes[idx]);
    }
    None
}

/// Scan `>` + digits + whitespace + max/limit/token.
fn scan_gt_then_digits(text: &str, min_digits: usize) -> Option<(u64, usize)> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find('>') {
        let probe = skip_ws(text, from + pos + 1);
        if let Some((value, end)) = digits_from(text, probe, min_digits) {
            let tail = skip_ws(text, end);
            if ["max", "limit", "token"]
                .iter()
                .any(|a| text[tail..].starts_with(a))
            {
                return Some((value, probe));
            }
        }
        from += pos + 1;
    }
    None
}

fn utf8_len(b: u8) -> usize {
    match b {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// Owner: `agent/model_metadata.py::_COMPLETION_SPLIT_RE` + `_completion_split_budget`.
fn completion_split_budget(error_lower: &str) -> Option<u64> {
    let mut from = 0usize;
    while let Some(pos) = error_lower[from..].find('(') {
        let abs = from + pos;
        let mut probe = abs + 1;
        let Some((prompt_tokens, after)) = digits_from(error_lower, probe, 1) else {
            from += pos + 1;
            continue;
        };
        probe = skip_ws(error_lower, after);
        if error_lower[probe..].starts_with("tokens") {
            probe = skip_ws(error_lower, probe + "tokens".len());
        }
        if !error_lower[probe..].starts_with("in ") {
            from += pos + 1;
            continue;
        }
        probe += "in ".len();
        let Some(scope) = ["the messages", "your prompt", "the prompt"]
            .iter()
            .find(|s| error_lower[probe..].starts_with(**s))
        else {
            from += pos + 1;
            continue;
        };
        probe = skip_ws(error_lower, probe + scope.len());
        if !matches!(error_lower.as_bytes().get(probe), Some(b';') | Some(b',')) {
            from += pos + 1;
            continue;
        }
        probe = skip_ws(error_lower, probe + 1);
        let Some((_completion, after)) = digits_from(error_lower, probe, 1) else {
            from += pos + 1;
            continue;
        };
        probe = skip_ws(error_lower, after);
        if error_lower[probe..].starts_with("tokens") {
            probe = skip_ws(error_lower, probe + "tokens".len());
        }
        if !["in the completion)", "for the completion)"]
            .iter()
            .any(|s| error_lower[probe..].starts_with(*s))
        {
            from += pos + 1;
            continue;
        }
        let window = find_after_digits(error_lower, "maximum context length is ", 1)?;
        let available = window.saturating_sub(prompt_tokens);
        return if available >= 1 {
            Some(available)
        } else {
            None
        };
    }
    None
}

/// First digit run of `min_len`+ digits after `anchor` (leftmost occurrence).
fn find_after_digits(text: &str, anchor: &str, min_len: usize) -> Option<u64> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find(anchor) {
        let probe = from + pos + anchor.len();
        if let Some((value, _)) = digits_from(text, probe, min_len) {
            return Some(value);
        }
        from += pos + 1;
    }
    None
}

/// Phrase groups gating the output-cap parsers. Owner:
/// `agent/model_metadata.py::_PARSEABLE_OUTPUT_CAP_SIGNALS` / `_OUTPUT_CAP_SIGNALS` /
/// `_INPUT_OVERFLOW_SIGNALS`.
const PARSEABLE_OUTPUT_CAP_SIGNALS: [&[&str]; 12] = [
    &["max_tokens", "available_tokens"],
    &["max_tokens", "available tokens"],
    &["in the output", "maximum context length"],
    &["maximum context length", "requested", "output tokens"],
    &["maximum context length", "in the completion"],
    &["maximum context length", "for the completion"],
    &["range of max_tokens should be"],
    &["exceeds model", "maximum output tokens"],
    &["output limit"],
    &["max_tokens", "maximum allowed number of output tokens"],
    &["max_tokens is too large", "supports at most"],
    &[
        "tokens from the input messages",
        "tokens for the completion",
    ],
];

const OUTPUT_CAP_SIGNALS: [&[&str]; 13] = [
    &["range of max_tokens should be"],
    &["available_tokens"],
    &["available tokens"],
    &["in the output", "maximum context length"],
    &["requested", "output tokens"],
    &["should be"],
    &["less than or equal"],
    &["must be"],
    &["exceeds model", "maximum output tokens"],
    &["output limit"],
    &["maximum allowed number of output tokens"],
    &["max_tokens is too large", "supports at most"],
    &[
        "tokens from the input messages",
        "tokens for the completion",
    ],
];

const INPUT_OVERFLOW_SIGNALS: [&str; 7] = [
    "prompt is too long",
    "prompt too long",
    "input is too long",
    "input token",
    "prompt length",
    "prompt contains",
    "reduce the length",
];

fn any_phrase_group(text: &str, groups: &[&[&str]]) -> bool {
    groups
        .iter()
        .any(|group| group.iter().all(|phrase| text.contains(phrase)))
}

/// `(window, input_tokens)` from SGLang's wording. Owner:
/// `agent/model_metadata.py::_sglang_window_and_input`.
fn sglang_window_and_input(error_lower: &str) -> Option<(u64, u64)> {
    let window = find_after_digits(error_lower, "maximum context length of ", 1)?;
    let input_tokens = find_before_digits(error_lower, "tokens from the input messages", 1)?;
    Some((window, input_tokens))
}

/// Digit run immediately before `anchor` (Python `(\d+)\s*anchor`: whitespace may sit
/// between the figure and the phrase).
fn find_before_digits(text: &str, anchor: &str, min_len: usize) -> Option<u64> {
    let pos = text.find(anchor)?;
    let prefix = text[..pos].trim_end();
    let bytes = prefix.as_bytes();
    let digits_start = bytes
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |p| p + 1);
    if bytes.len() - digits_start < min_len {
        return None;
    }
    prefix[digits_start..].parse::<u64>().ok()
}

/// Available OUTPUT tokens from a "max_tokens too large" error. Owner:
/// `agent/model_metadata.py::parse_available_output_tokens_from_error`.
pub fn parse_available_output_tokens_from_error(error_lower: &str) -> Option<u64> {
    if !any_phrase_group(error_lower, &PARSEABLE_OUTPUT_CAP_SIGNALS) {
        return None;
    }
    // Direct cap figures, most specific first (Python pattern order).
    let scanners: [fn(&str) -> Option<u64>; 9] = [
        scan_exceeds_model_max_output,
        scan_anthropic_max_tokens_gt,
        scan_range_of_max_tokens,
        scan_available_tokens,
        scan_available_spaced_tokens,
        scan_output_limit_of,
        scan_supports_at_most,
        scan_limited_to,
        scan_trailing_equals,
    ];
    for scanner in scanners {
        if let Some(value) = scanner(error_lower)
            && value >= 1
        {
            return Some(value);
        }
    }
    // OpenRouter/Nous: "maximum context length is N … (A of text input, B of tool input, C in the output)".
    if let Some(window) = find_after_digits(error_lower, "maximum context length is ", 1)
        && let Some((text_in, tool_in)) = scan_openrouter_parts(error_lower)
    {
        let available = window.saturating_sub(text_in).saturating_sub(tool_in);
        if available >= 1 {
            return Some(available);
        }
    }
    if let Some(available) = completion_split_budget(error_lower) {
        return Some(available);
    }
    // LM Studio / llama.cpp: window in tokens, prompt in CHARACTERS (~3 chars/token).
    let ctx_tok = window_before_word(error_lower, "maximum context length is ", "token");
    let chars = window_before_word(error_lower, "prompt contains ", "character");
    if let (Some(window), Some(chars)) = (ctx_tok, chars) {
        let reserved = (chars + 2).div_ceil(3);
        let available = window.saturating_sub(reserved);
        if available >= 1 {
            return Some(available);
        }
    }
    if let Some((window, input_tokens)) = sglang_window_and_input(error_lower)
        && window >= input_tokens
        && window - input_tokens >= 1
    {
        return Some(window - input_tokens);
    }
    // vLLM: window - prompt (both in tokens); "at least N input tokens" halving rule.
    let ctx_tok = ctx_tok.or(find_after_digits(
        error_lower,
        "maximum context length is ",
        1,
    ));
    let vllm_input = vllm_prompt_tokens(error_lower);
    if let (Some(window), Some((input_tokens, at_least))) = (ctx_tok, vllm_input) {
        let available = window.saturating_sub(input_tokens);
        if at_least
            && let Some(requested) = find_after_digits(error_lower, "requested ", 1)
            && available >= requested - 1
        {
            // The budget is derived from the constraint, not measured.
            return Some(std::cmp::max(1, requested / 2));
        }
        if available >= 1 {
            return Some(available);
        }
    }
    None
}

/// Digit run after `anchor`, then whitespace, then `word`.
fn window_before_word(text: &str, anchor: &str, word: &str) -> Option<u64> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find(anchor) {
        if let Some((value, end)) = digits_from(text, from + pos + anchor.len(), 1) {
            let after = skip_ws(text, end);
            if text[after..].starts_with(word) {
                return Some(value);
            }
        }
        from += pos + 1;
    }
    None
}

/// vLLM prompt figure: `prompt contains (at least )?(\d+) input tokens` → (value, at_least).
fn vllm_prompt_tokens(text: &str) -> Option<(u64, bool)> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("prompt contains") {
        let mut probe = skip_ws(text, from + pos + "prompt contains".len());
        let at_least = text[probe..].starts_with("at least");
        if at_least {
            probe = skip_ws(text, probe + "at least".len());
        }
        if let Some((value, end)) = digits_from(text, probe, 1) {
            let after = skip_ws(text, end);
            if text[after..].starts_with("input tokens") {
                return Some((value, at_least));
            }
        }
        from += pos + 1;
    }
    None
}

fn scan_exceeds_model_max_output(text: &str) -> Option<u64> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("exceeds model") {
        let mut probe = from + pos + "exceeds model".len();
        if text[probe..].starts_with("'s") {
            probe += 2;
        }
        probe = skip_ws(text, probe);
        if text[probe..].starts_with("maximum output tokens") {
            probe = skip_ws(text, probe + "maximum output tokens".len());
            if text[probe..].starts_with('(') {
                probe = skip_ws(text, probe + 1);
            }
            if let Some((value, _)) = digits_from(text, probe, 1) {
                return Some(value);
            }
        }
        from += pos + 1;
    }
    None
}

fn scan_anthropic_max_tokens_gt(text: &str) -> Option<u64> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("max_tokens") {
        let mut probe = skip_ws(text, from + pos + "max_tokens".len());
        if text[probe..].starts_with(':')
            && let Some((_requested, after)) = digits_from(text, skip_ws(text, probe + 1), 1)
        {
            probe = skip_ws(text, after);
            if text[probe..].starts_with('>')
                && let Some((cap, after)) = digits_from(text, skip_ws(text, probe + 1), 1)
            {
                probe = skip_ws(text, after);
                if text[probe..].starts_with(',') {
                    probe = skip_ws(text, probe + 1);
                }
                if text[probe..].starts_with("which is the maximum allowed number of output tokens")
                {
                    return Some(cap);
                }
            }
        }
        from += pos + 1;
    }
    None
}

fn scan_range_of_max_tokens(text: &str) -> Option<u64> {
    let pos = text.find("range of max_tokens should be")?;
    let mut probe = skip_ws(text, pos + "range of max_tokens should be".len());
    if text[probe..].starts_with('[') {
        probe = skip_ws(text, probe + 1);
        if let Some((_lo, after)) = digits_from(text, probe, 1) {
            probe = skip_ws(text, after);
            if text[probe..].starts_with(',')
                && let Some((hi, _)) = digits_from(text, skip_ws(text, probe + 1), 1)
            {
                return Some(hi);
            }
        }
    }
    None
}

fn scan_available_tokens(text: &str) -> Option<u64> {
    find_after_digits(text, "available_tokens:", 1).or(find_after_digits(
        text,
        "available_tokens ",
        1,
    ))
}

fn scan_available_spaced_tokens(text: &str) -> Option<u64> {
    // `available\s+tokens[:\s]+(\d+)` — "available" NOT followed by `_`.
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("available") {
        let mut probe = skip_ws(text, from + pos + "available".len());
        if text[probe..].starts_with('_') {
            from += pos + 1;
            continue;
        }
        probe = skip_ws(text, probe);
        if text[probe..].starts_with("tokens") {
            probe = skip_ws(text, probe + "tokens".len());
            probe = skip_ws(text, probe);
            if text[probe..].starts_with(':') {
                probe = skip_ws(text, probe + 1);
            }
            probe = skip_ws(text, probe);
            if let Some((value, _)) = digits_from(text, probe, 1) {
                return Some(value);
            }
        }
        from += pos + 1;
    }
    None
}

fn scan_output_limit_of(text: &str) -> Option<u64> {
    // `output limit (?:of|is)\s*(\d+)` — of/is only, no colon.
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("output limit") {
        let probe = skip_ws(text, from + pos + "output limit".len());
        let word_len = if text[probe..].starts_with("of") || text[probe..].starts_with("is") {
            2
        } else {
            0
        };
        let probe = skip_ws(text, probe + word_len);
        if let Some((value, _)) = digits_from(text, probe, 1) {
            return Some(value);
        }
        from += pos + 1;
    }
    None
}

fn scan_supports_at_most(text: &str) -> Option<u64> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find("supports at most") {
        let mut probe = skip_ws(text, from + pos + "supports at most".len());
        if let Some((value, end)) = digits_from(text, probe, 1) {
            probe = skip_ws(text, end);
            if text[probe..].starts_with("completion") {
                probe = skip_ws(text, probe + "completion".len());
                probe = skip_ws(text, probe);
            }
            if text[probe..].starts_with("tokens") {
                return Some(value);
            }
        }
        from += pos + 1;
    }
    None
}

fn scan_limited_to(text: &str) -> Option<u64> {
    for prefix in [
        "max_tokens is limited to",
        "max_completion_tokens is limited to",
    ] {
        if let Some(value) = find_after_digits(text, prefix, 1) {
            return Some(value);
        }
    }
    None
}

/// `=\s*(\d+)\s*$` — end-anchored.
fn scan_trailing_equals(text: &str) -> Option<u64> {
    let trimmed_end = text.trim_end();
    let bytes = trimmed_end.as_bytes();
    let mut idx = bytes.len();
    while idx > 0 && bytes[idx - 1].is_ascii_digit() {
        idx -= 1;
    }
    if idx == bytes.len() {
        return None;
    }
    let value = trimmed_end[idx..].parse::<u64>().ok()?;
    let mut before = idx;
    while before > 0 && bytes[before - 1].is_ascii_whitespace() {
        before -= 1;
    }
    (before > 0 && bytes[before - 1] == b'=').then_some(value)
}

fn scan_openrouter_parts(text: &str) -> Option<(u64, u64)> {
    let open = text.find('(')?;
    let close = text[open..].find(')')? + open;
    let inner = &text[open + 1..close];
    let text_in = inner
        .find(" of text input")
        .and_then(|pos| preceding_number(&inner[..pos]));
    let tool_in = inner
        .find(" of tool input")
        .and_then(|pos| preceding_number(&inner[..pos]));
    Some((text_in?, tool_in?))
}

fn preceding_number(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let start = bytes
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |p| p + 1);
    if start >= bytes.len() {
        return None;
    }
    text[start..].parse::<u64>().ok()
}

/// 413 detected from message text (proxies embed the status or re-wrap Anthropic's
/// `request_too_large` without one). Owner:
/// `agent/error_classifier.py::_PAYLOAD_TOO_LARGE_PATTERNS`.
const PAYLOAD_TOO_LARGE_PATTERNS: [&str; 5] = [
    "request entity too large",
    "payload too large",
    "error code: 413",
    "request_too_large",
    "request exceeds the maximum size",
];

/// Context-overflow wordings. Owner:
/// `agent/error_classifier.py::_CONTEXT_OVERFLOW_PATTERNS` (the full list).
const CONTEXT_OVERFLOW_PATTERNS: [&str; 27] = [
    "context length",
    "context size",
    "maximum context",
    "token limit",
    "too many tokens",
    "reduce the length",
    "exceeds the limit",
    "context window",
    "prompt is too long",
    "prompt exceeds max length",
    "max_tokens",
    "maximum number of tokens",
    "exceeds the max_model_len",
    "max_model_len",
    "prompt length",
    "input is too long",
    "maximum model length",
    "context length exceeded",
    "truncating input",
    "slot context",
    "n_ctx_slot",
    "超过最大长度",
    "上下文长度",
    "tokens in request more than max tokens allowed",
    "max input token",
    "input token",
    "exceeds the maximum number of input tokens",
];

/// True when the message reports the request body over a BYTE-size cap (a 400 that is
/// really a 413). Documented subset of
/// `agent/error_classifier.py::_is_byte_size_limit_message`: subject + overflow verb,
/// no token count, via phrase checks for the recorded wordings.
fn is_byte_size_limit_message(msg_lower: &str) -> bool {
    let overflow_verb = msg_lower.contains("exceed")
        || msg_lower.contains("too large")
        || msg_lower.contains("too big");
    if !overflow_verb || msg_lower.contains("tokens") || msg_lower.contains("token ") {
        return false;
    }
    msg_lower.contains("request size")
        || msg_lower.contains("body size")
        || msg_lower.contains("payload size")
        || msg_lower.contains("request body too large")
        || msg_lower.contains("payload too large")
}

/// The overflow-relevant slice of the error classifier: which provider errors are
/// compression-recoverable. Owner: `agent/error_classifier.py` status handlers
/// (`413 → payload_too_large`, the 400 tail's byte-cap + `_CONTEXT_OVERFLOW_PATTERNS`
/// stages, `_OVERFLOW_AS_5XX_RULES` on 5xx) — the full classifier (plugin/profile
/// hooks, billing/auth/multimodal verdicts, the generic-400 large-session heuristic)
/// stays Python-owned; `hermes_providers::classifier` carries its own parity slice.
pub fn overflow_reason_for(status: Option<i64>, error_msg: &str) -> Option<&'static str> {
    let msg = error_msg.to_lowercase();
    if status == Some(413) || PAYLOAD_TOO_LARGE_PATTERNS.iter().any(|p| msg.contains(p)) {
        return Some("payload_too_large");
    }
    if is_byte_size_limit_message(&msg) {
        return Some("payload_too_large");
    }
    let overflow_wording = CONTEXT_OVERFLOW_PATTERNS.iter().any(|p| msg.contains(p));
    match status {
        Some(400) | None => {
            if overflow_wording {
                return Some("context_overflow");
            }
            None
        }
        Some(500) | Some(502) | Some(503) | Some(529) => {
            // `_OVERFLOW_AS_5XX_RULES`: overflow wording beats the server-error verdict.
            if overflow_wording {
                return Some("context_overflow");
            }
            None
        }
        _ => None,
    }
}

/// Yes/no sibling of the parser for unparseable wordings. Owner:
/// `agent/model_metadata.py::is_output_cap_error`.
pub fn is_output_cap_error(error_lower: &str) -> bool {
    if completion_split_budget(error_lower).is_some() {
        return true;
    }
    let sglang = sglang_window_and_input(error_lower);
    let mentions_cap = [
        "max_tokens",
        "max_output_tokens",
        "max_completion_tokens",
        "tokens for the completion",
    ]
    .iter()
    .any(|p| error_lower.contains(p));
    mentions_cap
        && any_phrase_group(error_lower, &OUTPUT_CAP_SIGNALS)
        && !INPUT_OVERFLOW_SIGNALS
            .iter()
            .any(|p| error_lower.contains(p))
        && !sglang.is_some_and(|(window, input_tokens)| input_tokens >= window)
}

/// Provider-reported limit LOWER than the current window, else None. Owner:
/// `agent/model_metadata.py::get_context_length_from_provider_error`.
pub fn get_context_length_from_provider_error(error_msg: &str, current: usize) -> Option<u64> {
    let parsed = parse_context_limit_from_error(&error_msg.to_lowercase())?;
    if (parsed as usize) < current {
        Some(parsed)
    } else {
        None
    }
}

/// Documented subset of `agent/model_metadata.py::is_local_endpoint` +
/// `agent/process_transport.py::is_local_server`: loopback, unqualified and `.local`
/// hostnames only — the shared-slot rejection path only fires for those.
pub fn is_local_server(base_url: &str) -> bool {
    let rest = base_url
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    let authority = rest.split('/').next().unwrap_or("");
    // Strip any userinfo, then the port.
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port
        .rsplit_once(':')
        .map_or(host_port, |(host, _)| host)
        .trim_start_matches('[')
        .trim_end_matches(']');
    if host.is_empty() {
        return false;
    }
    host == "127.0.0.1"
        || host == "localhost"
        || host == "::1"
        || host.ends_with(".local")
        || (!host.contains('.') && !host.contains(':'))
}

fn has_digit_run_4plus(text: &str) -> bool {
    let mut run = 0usize;
    for b in text.as_bytes() {
        if b.is_ascii_digit() {
            run += 1;
            if run >= 4 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

// ─── Preflight gate ────────────────────────────────────────────────────────────────────────

/// Agent-side inputs of the preflight gate. Owner:
/// `agent/turn_preflight_gate.py::run_preflight_gate` (loop locals + agent attrs).
#[derive(Debug, Deserialize)]
pub struct PreflightGateInput {
    pub request_pressure_tokens: usize,
    pub api_call_count: i64,
    pub compression_attempts: i64,
    pub max_compression_attempts: i64,
    pub compression_enabled: bool,
    pub provider_overflow_recovery_pending: bool,
    pub preflight_compression_blocked: bool,
    pub last_preflight_pressure: Option<usize>,
    pub ollama_num_ctx: Option<i64>,
    pub has_tools: bool,
    pub messages_len: usize,
    pub model: String,
    pub session_id: String,
}

/// Outcome of the preflight gate. Owner:
/// `agent/turn_preflight.py::PreflightGateVerdict` (``action`` semantics identical:
/// fallthrough = make the API call, continue = re-measure after a refunded pass,
/// break = turn ends, return = `result` is the turn result).
#[derive(Debug, Serialize, PartialEq)]
pub struct PreflightGateVerdict {
    pub action: String,
    pub api_call_count: i64,
    pub compression_attempts: i64,
    pub messages_len: usize,
    pub final_response: Option<String>,
    pub failed: bool,
    pub turn_exit_reason: Option<String>,
    pub compression_timeout_exhausted: bool,
    pub preflight_compression_blocked: bool,
    pub provider_overflow_recovery_pending: bool,
    pub last_preflight_pressure: Option<usize>,
    pub result: Option<Value>,
    /// Replacement message list when the gate rebuilt or appended rows
    /// (compared via `messages_len` in the fixture; carried for the loop).
    #[serde(skip)]
    pub messages: Option<Vec<Value>>,
}

/// Another immediate summary only if still over threshold AND the previous pass cut
/// tokens by >5%. Owner:
/// `agent/turn_context.py::_compression_warrants_another_preflight_pass`.
fn compression_warrants_another_preflight_pass(
    orig_tokens: usize,
    new_tokens: usize,
    threshold_tokens: usize,
) -> bool {
    new_tokens >= threshold_tokens && orig_tokens > 0 && new_tokens < orig_tokens * 95 / 100
}

/// Pre-API guard chain in the original order. Owner:
/// `agent/turn_preflight_gate.py::run_preflight_gate` +
/// `agent/turn_preflight.py::run_preflight_compression`.
pub fn run_preflight_gate(
    input: &PreflightGateInput,
    messages: Vec<Value>,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
) -> PreflightGateVerdict {
    let mut v = PreflightGateVerdict {
        action: "fallthrough".to_string(),
        api_call_count: input.api_call_count,
        compression_attempts: input.compression_attempts,
        messages_len: input.messages_len,
        final_response: None,
        failed: false,
        turn_exit_reason: None,
        compression_timeout_exhausted: false,
        preflight_compression_blocked: input.preflight_compression_blocked,
        provider_overflow_recovery_pending: input.provider_overflow_recovery_pending,
        last_preflight_pressure: None,
        result: None,
        messages: None,
    };

    // Ollama runtime-context floor.
    // Owner: `agent/conversation_loop.py::_ollama_context_limit_error`.
    if let Some(runtime_ctx) = input.ollama_num_ctx
        && input.has_tools
        && runtime_ctx > 0
        && (runtime_ctx as usize) < MINIMUM_CONTEXT_LENGTH
    {
        v.final_response = Some(ollama_context_error(&input.model, runtime_ctx as usize));
        v.failed = true;
        v.turn_exit_reason = Some("ollama_runtime_context_too_small".to_string());
        sink.diagnostic_status("❌ Ollama runtime context is too small for Hermes tool use");
        v.api_call_count -= 1;
        sink.refund_budget();
        v.messages_len += 1;
        v.action = "break".to_string();
        return v;
    }

    let pressure = input.request_pressure_tokens;
    let threshold = engine.threshold_tokens();
    let provider_overflow_preflight =
        input.provider_overflow_recovery_pending && (threshold == 0 || pressure >= threshold);
    if input.provider_overflow_recovery_pending && !provider_overflow_preflight {
        v.provider_overflow_recovery_pending = false;
    }
    if let Some(last) = input.last_preflight_pressure
        && pressure >= threshold
        && !compression_warrants_another_preflight_pass(last, pressure, threshold)
    {
        v.preflight_compression_blocked = true;
    }
    run_preflight_compression(
        input,
        messages,
        engine,
        sink,
        provider_overflow_preflight,
        v,
    )
}

/// The compression chain. Owner: `agent/turn_preflight.py::run_preflight_compression`.
fn run_preflight_compression(
    input: &PreflightGateInput,
    messages: Vec<Value>,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
    provider_overflow_preflight: bool,
    mut v: PreflightGateVerdict,
) -> PreflightGateVerdict {
    let pressure = input.request_pressure_tokens;
    let threshold = engine.threshold_tokens();
    let eligible = input.compression_enabled
        && input.messages_len > 1
        && input.compression_attempts < input.max_compression_attempts;
    // `ensure_compression_feasibility_checked` is a session-service probe (reads the
    // aux route from config); below MINIMUM_CONTEXT_LENGTH it is a no-op and the
    // fixture pressures stay below it. Documented gap: the probe is not ported.
    let cooldown = engine.active_cooldown();

    if eligible
        && !v.preflight_compression_blocked
        && !engine.defer_preflight(pressure)
        && cooldown.is_none()
        && engine.should_compress(pressure)
    {
        // Managed local runtime: grow the context window before compressing (last resort).
        if let Some(grown) = engine.grow_window(pressure) {
            engine.update_context_length(grown);
            sink.buffer_status(&format!(
                "📈 Context window grown to {}K (local model; conversation continues uncompressed)",
                grown / 1024
            ));
            v.api_call_count -= 1;
            sink.refund_budget();
            v.action = "continue".to_string();
            return v;
        }
        v.compression_attempts += 1;
        sink.clear_overflow_warn();
        sink.status(&PRE_API_COMPRESSION_STATUS.replace("{tokens}", &thousands(pressure)));
        v.last_preflight_pressure = Some(pressure);
        sink.compress_context("pre_api", pressure, None);
        let compressed = engine.compress(messages, "pre_api", pressure, None);
        if engine.compression_timed_out() {
            // Progress-aware timeout: never reached the provider — refund and stop.
            // Python rebound v.messages BEFORE the timeout check, so the committed
            // pass still replaces the list.
            if let Some(new_messages) = compressed {
                v.messages_len = new_messages.len();
                v.messages = Some(new_messages);
            }
            v.api_call_count -= 1;
            sink.refund_budget();
            v.final_response = Some(COMPRESSION_TIMEOUT_FINAL_RESPONSE.to_string());
            v.failed = true;
            v.compression_timeout_exhausted = true;
            v.turn_exit_reason = Some("context_compression_timeout".to_string());
            v.action = "break".to_string();
            return v;
        }
        match compressed {
            None if engine.lock_skip_active() || engine.transient_block_active() => {
                // Temporary DEFER (lock held / cooldown), not evidence about
                // compressibility: refund the attempt and proceed.
                v.compression_attempts -= 1;
                v.last_preflight_pressure = None;
            }
            maybe_new => {
                if let Some(new_messages) = maybe_new {
                    v.messages_len = new_messages.len();
                    v.messages = Some(new_messages);
                }
                v.api_call_count -= 1;
                sink.refund_budget();
                // `_should_skip_model_call_for_reference_handoff` is not ported: it keys
                // on compaction-summary row shapes the fixtures avoid (documented gap).
                v.action = "continue".to_string();
                return v;
            }
        }
    } else if provider_overflow_preflight && cooldown.is_some() {
        // Provider proved the request cannot fit and the compressor is unavailable:
        // don't resend; let the next user turn retry after cooldown.
        sink.persist(v.messages_len);
        sink.flush_status();
        v.action = "return".to_string();
        v.result = Some(deferred_result(input, COMPRESSION_DEFERRED_TRANSIENT));
        return v;
    } else if provider_overflow_preflight
        && v.compression_attempts >= input.max_compression_attempts
    {
        return provider_overflow_exhausted(input, sink, v);
    } else if eligible && !engine.defer_preflight(pressure) && cooldown.is_some() {
        // Summary-LLM cooldown blocks compression: deduped warning only when over
        // threshold (reason None below it).
        if let Some((_, Some(reason))) = engine.should_compress_info(pressure) {
            sink.warn_overflow_blocked(&reason, pressure, threshold);
        }
    } else if !input.compression_enabled && input.messages_len > 1 {
        // Uncompressed session guard: warn (deduped) when the request exceeds the window.
        let ctx_len = engine.context_length();
        if ctx_len > 0 && pressure > ctx_len {
            sink.warn_uncompressed_overflow(pressure, ctx_len);
        }
    }

    if provider_overflow_preflight {
        // Any other gate blocking the forced preflight must fail closed.
        return provider_overflow_exhausted(input, sink, v);
    }
    v
}

/// Fail closed when a rebuilt request is still too large after recovery. Owner:
/// `agent/conversation_loop.py::_provider_overflow_exhausted_result`.
fn provider_overflow_exhausted(
    input: &PreflightGateInput,
    sink: &mut impl EventSink,
    mut v: PreflightGateVerdict,
) -> PreflightGateVerdict {
    sink.flush_status();
    sink.persist(v.messages_len);
    let final_response = context_overflow_copy(&input.model);
    v.action = "return".to_string();
    v.result = Some(json!({
        "final_response": final_response,
        "completed": false,
        "api_calls": v.api_call_count,
        "error": final_response,
        "partial": true,
        "failed": true,
        "compression_exhausted": true,
        "turn_exit_reason": "context_compression_exhausted",
        "failure_reason": "context_overflow",
        "failure_retryable": false,
    }));
    v
}

/// Soft turn result for a transiently-deferred compression. Owner:
/// `agent/conversation_loop.py::_compression_deferred_result`.
fn deferred_result(input: &PreflightGateInput, final_response: &str) -> Value {
    json!({
        "final_response": final_response,
        "completed": false,
        "api_calls": input.api_call_count,
        "error": final_response,
        "partial": true,
        "failed": false,
        "compression_deferred": true,
        "session_id": input.session_id,
    })
}

/// Owner: `agent/conversation_loop.py::_ollama_context_limit_error` (copy template).
fn ollama_context_error(model: &str, runtime_ctx: usize) -> String {
    format!(
        "Ollama loaded `{model}` with only {tokens} tokens of runtime context, but Hermes \
         needs at least {minimum} tokens for reliable tool use.\n\n\
         Increase the Ollama context for this model and restart/reload the model before trying \
         again. A known-good starting point is 65,536 tokens. In Hermes config, set \
         `model.ollama_num_ctx: 65536` (and `model.context_length: 65536` if you also override \
         the displayed model context). If you manage the model through an Ollama Modelfile, set \
         `PARAMETER num_ctx 65536` there instead.",
        tokens = thousands(runtime_ctx),
        minimum = thousands(MINIMUM_CONTEXT_LENGTH),
    )
}

// ─── Overflow recovery ladder ──────────────────────────────────────────────────────────────

/// Inputs of the overflow phase. Owner: `agent/turn_overflow.py::recover_from_overflow`
/// (`request_tokens`/`approx_tokens` are Python-estimator-owned figures, recorded).
#[derive(Debug, Deserialize)]
pub struct OverflowInput {
    pub error: String,
    pub status: Option<i64>,
    pub compression_attempts: i64,
    pub max_compression_attempts: i64,
    pub api_call_count: i64,
    pub context_length: usize,
    pub base_url: String,
    pub wrapped_output_cap_budget: Option<i64>,
    pub request_tokens: usize,
    pub approx_tokens: usize,
    pub max_tokens: usize,
    pub model: String,
    pub session_id: String,
    pub messages: Vec<Value>,
}

/// Outcome of the overflow phase. Owner: `agent/turn_overflow.py::OverflowVerdict`.
#[derive(Debug, Serialize)]
pub struct OverflowVerdict {
    pub action: String,
    pub compression_attempts: i64,
    pub provider_overflow_recovery_pending: bool,
    pub is_context_length_error: bool,
    /// Post-compression re-estimate; the rough message estimator is Python-owned, so
    /// this stays at the input figure (documented gap — compare excluded in fixtures).
    pub approx_tokens: usize,
    #[serde(skip)]
    pub messages: Vec<Value>,
    pub messages_len: usize,
    pub result: Option<Value>,
    pub restart_with_compressed_messages: bool,
    pub restart_with_length_continuation: bool,
    pub ephemeral_max_output_tokens: Option<usize>,
    pub compressor_context_length: usize,
    pub saved_context_length: Option<usize>,
}

/// Terminal partial/failed result of the overflow ladder. Owner:
/// `agent/turn_overflow.py::_Recovery.fail_turn` (+ `stamp_failure`).
fn overflow_fail_result(
    final_response: &str,
    api_calls: i64,
    compression_exhausted: bool,
    reason: &str,
    retryable: bool,
    turn_exit_reason: Option<&str>,
) -> Value {
    let mut result = json!({
        "final_response": final_response,
        "completed": false,
        "api_calls": api_calls,
        "error": final_response,
        "partial": true,
        "failed": true,
    });
    let Some(map) = result.as_object_mut() else {
        return result;
    };
    if compression_exhausted {
        map.insert("compression_exhausted".to_string(), Value::Bool(true));
    }
    map.insert(
        "failure_reason".to_string(),
        Value::String(reason.to_string()),
    );
    map.insert("failure_retryable".to_string(), Value::Bool(retryable));
    if let Some(exit) = turn_exit_reason {
        map.insert(
            "turn_exit_reason".to_string(),
            Value::String(exit.to_string()),
        );
    }
    result
}

/// Soft deferred result. Owner: `agent/conversation_loop.py::_compression_deferred_result`.
fn overflow_deferred_result(session_id: &str, api_calls: i64, final_response: &str) -> Value {
    json!({
        "final_response": final_response,
        "completed": false,
        "api_calls": api_calls,
        "error": final_response,
        "partial": true,
        "failed": false,
        "compression_deferred": true,
        "session_id": session_id,
    })
}

/// 413 payload-too-large and context-length recovery. Owner:
/// `agent/turn_overflow.py::recover_from_overflow` (order is load-bearing: 413 checked
/// BEFORE the generic 4xx handler, context-length errors BEFORE non-retryable 4xx).
pub fn recover_from_overflow(
    input: &OverflowInput,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
) -> OverflowVerdict {
    let mut st = OverflowVerdict {
        action: "fallthrough".to_string(),
        compression_attempts: input.compression_attempts,
        provider_overflow_recovery_pending: false,
        is_context_length_error: false,
        approx_tokens: input.approx_tokens,
        messages: input.messages.clone(),
        messages_len: input.messages.len(),
        result: None,
        restart_with_compressed_messages: false,
        restart_with_length_continuation: false,
        ephemeral_max_output_tokens: None,
        compressor_context_length: engine.context_length(),
        saved_context_length: None,
    };
    let error_lower = input.error.to_lowercase();
    let reason = overflow_reason_for(input.status, &input.error).unwrap_or("");

    if reason == "payload_too_large" {
        return recover_payload_too_large(input, engine, sink, &mut st);
    }
    // Relay-wrapped output-cap 429s (parsed by the caller) go to the clamp, not
    // failover or generic retries.
    st.is_context_length_error =
        reason == "context_overflow" || input.wrapped_output_cap_budget.is_some();
    if st.is_context_length_error {
        return recover_context_length(input, engine, sink, error_lower, st);
    }
    st
}

/// Bump `compression_attempts`; the terminal verdict once the cap is exceeded. Owner:
/// `agent/turn_overflow.py::_Recovery.count_attempt`.
fn count_attempt(
    input: &OverflowInput,
    sink: &mut impl EventSink,
    st: &mut OverflowVerdict,
    payload_too_large: bool,
) -> Option<Value> {
    st.compression_attempts += 1;
    if st.compression_attempts <= input.max_compression_attempts {
        return None;
    }
    sink.flush_status();
    sink.persist(st.messages_len);
    let copy = if payload_too_large {
        payload_too_large_copy(&input.model)
    } else {
        context_overflow_copy(&input.model)
    };
    Some(overflow_fail_result(
        &copy,
        input.api_call_count,
        true,
        "context_overflow",
        false,
        None,
    ))
}

/// One compression pass. Owner: `agent/turn_overflow.py::_Recovery.compress` (the
/// summary-failure cooldown is bypassed because the provider proved the request doesn't fit).
fn overflow_compress(
    input: &OverflowInput,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
    st: &mut OverflowVerdict,
    overflow_reason: &str,
) -> Option<Value> {
    sink.compress_context("overflow", input.request_tokens, Some(overflow_reason));
    let compressed = engine.compress(
        st.messages.clone(),
        "overflow",
        input.request_tokens,
        Some(overflow_reason),
    );
    if compressed.is_none() && (engine.lock_skip_active() || engine.transient_block_active()) {
        // Lock-skip / transient-block no-op is a temporary DEFER, not evidence about
        // compressibility: refund the attempt and end the turn softly.
        st.compression_attempts -= 1;
        let copy = if engine.lock_skip_active() {
            COMPRESSION_DEFERRED_LOCK
        } else {
            COMPRESSION_DEFERRED_TRANSIENT
        };
        sink.flush_status();
        sink.persist(st.messages_len);
        return Some(overflow_deferred_result(
            &input.session_id,
            input.api_call_count,
            copy,
        ));
    }
    if let Some(new_messages) = compressed {
        st.messages_len = new_messages.len();
        st.messages = new_messages;
    }
    None
}

/// Status line for a committed compression pass. Owner:
/// `agent/turn_overflow.py::_Recovery.compress_scored_by_tokens` (the token-scored
/// branch is Python-estimator-owned and not ported).
fn score_compress_progress(sink: &mut impl EventSink, before: usize, after: usize) {
    if after < before {
        sink.buffer_diagnostic(
            &COMPRESSION_RETRY_MESSAGES_STATUS
                .replace("{before}", &before.to_string())
                .replace("{after}", &after.to_string()),
        );
    }
}

/// 413: compress and retry; progress scored in payload BYTES — never the byte-blind
/// token estimate (#88960/#47339). Owner: `agent/turn_overflow.py::_recover_payload_too_large`.
fn recover_payload_too_large(
    input: &OverflowInput,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
    st: &mut OverflowVerdict,
) -> OverflowVerdict {
    if let Some(result) = count_attempt(input, sink, st, true) {
        st.action = "return".to_string();
        st.result = Some(result);
        return st.clone_verdict();
    }
    sink.buffer_diagnostic(&format!(
        "⚠️  Request payload too large — compression attempt {}/{}...",
        st.compression_attempts, input.max_compression_attempts
    ));

    let original_len = st.messages.len();
    let original_bytes = serialized_messages_bytes(&st.messages);
    if let Some(result) = overflow_compress(input, engine, sink, st, "payload_too_large") {
        st.action = "return".to_string();
        st.result = Some(result);
        return st.clone_verdict();
    }
    let new_bytes = serialized_messages_bytes(&st.messages);
    if st.messages_len < original_len || (new_bytes > 0 && new_bytes * 20 < original_bytes * 19) {
        if st.messages_len < original_len {
            sink.buffer_diagnostic(
                &COMPRESSION_RETRY_MESSAGES_STATUS
                    .replace("{before}", &original_len.to_string())
                    .replace("{after}", &st.messages_len.to_string()),
            );
        } else {
            sink.buffer_diagnostic(&format!(
                "🗜️ Compressed {} → {} payload bytes, retrying...",
                thousands(original_bytes),
                thousands(new_bytes)
            ));
        }
        // Python sleeps 2s between compression retries; the port restarts immediately
        // (the sleep is transport politeness, not decision logic).
        st.action = "break".to_string();
        st.restart_with_compressed_messages = true;
        return st.clone_verdict();
    }
    if engine.strip_images_from_tool_messages(&st.messages) {
        sink.buffer_diagnostic(
            "📐 Compression could not reduce the request further — removed retained vision payloads and retrying...",
        );
        st.action = "continue".to_string();
        return st.clone_verdict();
    }
    sink.flush_status();
    sink.persist(st.messages_len);
    st.action = "return".to_string();
    st.result = Some(overflow_fail_result(
        &payload_too_large_copy(&input.model),
        input.api_call_count,
        true,
        "context_overflow",
        false,
        None,
    ));
    st.clone_verdict()
}

impl OverflowVerdict {
    fn clone_verdict(&self) -> OverflowVerdict {
        OverflowVerdict {
            action: self.action.clone(),
            compression_attempts: self.compression_attempts,
            provider_overflow_recovery_pending: self.provider_overflow_recovery_pending,
            is_context_length_error: self.is_context_length_error,
            approx_tokens: self.approx_tokens,
            messages: self.messages.clone(),
            messages_len: self.messages_len,
            result: self.result.clone(),
            restart_with_compressed_messages: self.restart_with_compressed_messages,
            restart_with_length_continuation: self.restart_with_length_continuation,
            ephemeral_max_output_tokens: self.ephemeral_max_output_tokens,
            compressor_context_length: self.compressor_context_length,
            saved_context_length: self.saved_context_length,
        }
    }
}

/// Context-length recovery. Owner: `agent/turn_overflow.py::_recover_context_length`
/// (+ `_clamp_output_cap`, `_adopt_provider_context_limit`).
fn recover_context_length(
    input: &OverflowInput,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
    error_lower: String,
    mut st: OverflowVerdict,
) -> OverflowVerdict {
    let old_ctx = engine.context_length();
    if let Some(available_out) = parse_available_output_tokens_from_error(&error_lower) {
        return clamp_output_cap(input, engine, sink, st, available_out, old_ctx);
    }
    if is_output_cap_error(&error_lower) {
        // Output-cap error with unparseable budget: compression can't help (input
        // already fits) and would death-loop on the same 400. Fail fast.
        sink.flush_status();
        sink.persist(st.messages_len);
        let copy = "The requested output length exceeds the provider's output cap for this \
                    model, and the error did not state the allowed limit.";
        st.action = "return".to_string();
        st.result = Some(overflow_fail_result(
            copy,
            input.api_call_count,
            false,
            "context_overflow",
            false,
            None,
        ));
        return st.clone_verdict();
    }

    // Adopt the provider-reported window only when the server quotes a real limit.
    // Owner: `agent/turn_overflow.py::_adopt_provider_context_limit`.
    let mut adopted: Option<usize> = None;
    if let Some(reported) = parse_context_limit_from_error(&error_lower)
        && (reported as usize) < old_ctx
    {
        engine.update_context_length(reported as usize);
        st.compressor_context_length = reported as usize;
        st.saved_context_length = Some(reported as usize);
        adopted = Some(reported as usize);
    }

    // A rejection the transcript cannot explain (#114644): the request sits far below
    // the window on a single-slot local server — compressing would destroy history.
    let window = engine.context_length();
    let request_tokens = input.request_tokens + input.max_tokens;
    if is_local_server(&input.base_url)
        && !has_digit_run_4plus(&input.error)
        && window > 0
        && request_tokens * 2 < window
    {
        sink.flush_status();
        sink.persist(st.messages_len);
        st.action = "return".to_string();
        st.result = Some(overflow_fail_result(
            &server_context_rejection_copy(&input.model, request_tokens, window),
            input.api_call_count,
            false,
            "server_error",
            true,
            None,
        ));
        return st.clone_verdict();
    }

    if let Some(result) = count_attempt(input, sink, &mut st, false) {
        st.action = "return".to_string();
        st.result = Some(result);
        return st.clone_verdict();
    }
    sink.buffer_diagnostic(
        &COMPRESSION_RETRY_TOO_LARGE_STATUS
            .replace("{tokens}", &thousands(st.approx_tokens))
            .replace("{attempt}", &st.compression_attempts.to_string())
            .replace("{cap}", &input.max_compression_attempts.to_string()),
    );

    // compress_scored_by_tokens(request_tokens, fail_on_timeout=true): re-measure after
    // compression. Token-scored progress is Python-estimator-owned; the port scores the
    // message count (same-count compressions are engine-internal and invisible here —
    // documented gap).
    let original_len = st.messages_len;
    sink.compress_context("overflow", input.request_tokens, Some("context_overflow"));
    let compressed = engine.compress(
        st.messages.clone(),
        "overflow",
        input.request_tokens,
        Some("context_overflow"),
    );
    if engine.compression_timed_out() {
        sink.flush_status();
        sink.persist(st.messages_len);
        st.action = "return".to_string();
        st.result = Some(overflow_fail_result(
            COMPRESSION_TIMEOUT_FINAL_RESPONSE,
            input.api_call_count,
            true,
            "context_overflow",
            false,
            Some("context_compression_timeout"),
        ));
        return st.clone_verdict();
    }
    if compressed.is_none() && (engine.lock_skip_active() || engine.transient_block_active()) {
        st.compression_attempts -= 1;
        let copy = if engine.lock_skip_active() {
            COMPRESSION_DEFERRED_LOCK
        } else {
            COMPRESSION_DEFERRED_TRANSIENT
        };
        sink.flush_status();
        sink.persist(st.messages_len);
        st.action = "return".to_string();
        st.result = Some(overflow_deferred_result(
            &input.session_id,
            input.api_call_count,
            copy,
        ));
        return st.clone_verdict();
    }
    if let Some(new_messages) = compressed {
        st.messages_len = new_messages.len();
        st.messages = new_messages;
    }
    score_compress_progress(sink, original_len, st.messages_len);
    let shrank = st.messages_len < original_len;
    if shrank || adopted.is_some_and(|new_ctx| new_ctx < old_ctx) {
        st.provider_overflow_recovery_pending = true;
        st.action = "break".to_string();
        st.restart_with_compressed_messages = true;
        return st.clone_verdict();
    }
    // Can't compress further and already at minimum tier.
    sink.flush_status();
    sink.persist(st.messages_len);
    st.action = "return".to_string();
    st.result = Some(overflow_fail_result(
        &context_overflow_copy(&input.model),
        input.api_call_count,
        true,
        "context_overflow",
        false,
        None,
    ));
    st.clone_verdict()
}

/// Output-cap clamp. Owner: `agent/turn_overflow.py::_clamp_output_cap`.
fn clamp_output_cap(
    input: &OverflowInput,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
    mut st: OverflowVerdict,
    available_out: u64,
    old_ctx: usize,
) -> OverflowVerdict {
    let request_input_estimate = input.request_tokens;
    let local_available_out = old_ctx as i64 - request_input_estimate as i64;
    let safe_out = if local_available_out > 0 {
        std::cmp::max(
            1,
            std::cmp::min(available_out as i64, local_available_out) - 64,
        )
    } else {
        std::cmp::max(1, available_out as i64 - 64)
    };
    st.ephemeral_max_output_tokens = Some(usize::try_from(safe_out).unwrap_or(1));
    sink.buffer_vprint(&format!(
        "⚠️  Output cap too large for current prompt — retrying with max_tokens={} \
         (provider_available={}, estimated_request_tokens={}; context_length unchanged at {})",
        thousands(usize::try_from(safe_out).unwrap_or(1)),
        thousands(available_out as usize),
        thousands(request_input_estimate),
        thousands(old_ctx)
    ));
    if let Some(result) = count_attempt(input, sink, &mut st, false) {
        st.action = "return".to_string();
        st.result = Some(result);
        return st.clone_verdict();
    }
    let original_len = st.messages_len;
    if let Some(result) = overflow_compress(input, engine, sink, &mut st, "context_overflow") {
        st.action = "return".to_string();
        st.result = Some(result);
        return st.clone_verdict();
    }
    score_compress_progress(sink, original_len, st.messages_len);
    st.action = "break".to_string();
    st.restart_with_compressed_messages = true;
    st.clone_verdict()
}

// ─── Truncation recovery ladder ────────────────────────────────────────────────────────────

/// Inputs of the truncation phase. Owner:
/// `agent/turn_truncation.py::recover_from_truncation`.
#[derive(Debug, Deserialize)]
pub struct TruncationInput {
    pub response_content: Option<String>,
    pub has_tool_calls: bool,
    pub response_id: String,
    pub finish_reason: String,
    pub usage_prompt_tokens: Option<usize>,
    pub context_length: usize,
    pub api_mode: String,
    pub length_continue_retries: i64,
    pub truncated_response_parts: Vec<Value>,
    pub truncated_tool_call_retries: i64,
    pub api_kwargs: Value,
    pub messages: Vec<Value>,
    pub max_tokens: usize,
    pub api_call_count: i64,
    pub normalized_response_is_none: bool,
}

/// Outcome of the truncation phase. Owner: `agent/turn_truncation.py::TruncationVerdict`.
#[derive(Debug, Serialize)]
pub struct TruncationVerdict {
    pub action: String,
    #[serde(skip)]
    pub messages: Vec<Value>,
    pub length_continue_retries: i64,
    pub truncated_response_parts: Vec<Value>,
    pub truncated_tool_call_retries: i64,
    pub result: Option<Value>,
    /// Rollback list for the return-with-rollback exit (Python passes
    /// ``result_messages``); not part of the compared result payload.
    #[serde(skip)]
    pub result_messages: Option<Vec<Value>>,
    pub ephemeral_max_output_tokens: Option<usize>,
    pub ephemeral_reasoning_off: bool,
}

/// Below this many free tokens the prompt itself filled the window. Owner:
/// `agent/turn_truncation.py::_MIN_CONTINUATION_HEADROOM`.
const MIN_CONTINUATION_HEADROOM: usize = 512;

/// `(prompt_tokens, context_length)` when the prompt left less than the headroom in the
/// window. Owner: `agent/turn_truncation.py::_prompt_filled_window`.
fn prompt_filled_window(
    usage_prompt: Option<usize>,
    context_length: usize,
) -> Option<(usize, usize)> {
    let prompt = usage_prompt?;
    if context_length == 0 || context_length.saturating_sub(prompt) >= MIN_CONTINUATION_HEADROOM {
        return None;
    }
    Some((prompt, context_length))
}

/// Output budget for truncation retry `n` (1-based): `base·2ⁿ`, never below the failed
/// request's cap, at most `max(32768, 2×cap)`, never above the model's known output
/// limit. Owner: `agent/turn_truncation.py::boosted_output_cap`.
pub fn boosted_output_cap(
    requested_cap: Option<usize>,
    n: i64,
    base: Option<usize>,
    max_tokens: usize,
    model_output_limit: Option<usize>,
) -> usize {
    let base = base
        .filter(|b| *b != 0)
        .or(Some(max_tokens).filter(|b| *b != 0))
        .unwrap_or_else(|| requested_cap.unwrap_or(4096));
    let anchor = requested_cap.unwrap_or(base);
    if let Some(limit) = model_output_limit
        && anchor >= limit
    {
        return anchor; // already at the model ceiling: doubling cannot help
    }
    let factor = 2u64.saturating_pow(n.max(0) as u32);
    let boost = std::cmp::min(
        std::cmp::max(
            (base as u64).saturating_mul(factor),
            requested_cap.unwrap_or(0) as u64,
        ),
        std::cmp::max(32768u64, (anchor as u64).saturating_mul(2)),
    );
    let boost = usize::try_from(boost).unwrap_or(usize::MAX);
    match model_output_limit {
        Some(limit) => std::cmp::min(boost, limit),
        None => boost,
    }
}

/// Join continuation fragments, deduping only interrupted-stream seams. Owner:
/// `agent/conversation_loop.py::_join_truncated_parts`.
pub fn join_truncated_parts(parts: &[(String, bool)]) -> String {
    let mut joined = String::new();
    let mut previous_was_partial_stub = false;
    for (part, is_partial_stub) in parts {
        let mut part = part.as_str();
        if previous_was_partial_stub && !joined.is_empty() && !part.is_empty() {
            let tail_start = joined
                .char_indices()
                .rev()
                .nth(part.len() - 1)
                .map_or(0, |(i, _)| i);
            let tail = &joined[tail_start..];
            let overlap = continuation_overlap_length(tail, part);
            part = &part[part
                .chars()
                .take(overlap)
                .map(char::len_utf8)
                .sum::<usize>()..];
        }
        if !joined.is_empty()
            && !joined.ends_with(char::is_whitespace)
            && !part.is_empty()
            && !part.starts_with(char::is_whitespace)
        {
            joined.push('\n');
        }
        joined.push_str(part);
        previous_was_partial_stub = *is_partial_stub;
    }
    joined
}

/// Longest continuation prefix that repeats the previous suffix. Owner:
/// `agent/conversation_loop.py::_continuation_overlap_length`.
pub fn continuation_overlap_length(previous: &str, continuation: &str) -> usize {
    const MIN_CONTINUATION_OVERLAP: usize = 32;
    let previous: Vec<char> = previous.chars().collect();
    let continuation: Vec<char> = continuation.chars().collect();
    if previous.len() < MIN_CONTINUATION_OVERLAP || continuation.len() < MIN_CONTINUATION_OVERLAP {
        return 0;
    }
    let mut prefix_lengths = vec![0usize; continuation.len()];
    let mut matched = 0usize;
    for index in 1..continuation.len() {
        while matched > 0 && continuation[index] != continuation[matched] {
            matched = prefix_lengths[matched - 1];
        }
        if continuation[index] == continuation[matched] {
            matched += 1;
            prefix_lengths[index] = matched;
        }
    }
    matched = 0usize;
    let last_index = previous.len() - 1;
    for (index, ch) in previous.iter().enumerate() {
        while matched > 0 && *ch != continuation[matched] {
            matched = prefix_lengths[matched - 1];
        }
        if *ch == continuation[matched] {
            matched += 1;
            if matched == continuation.len() {
                if index == last_index {
                    return matched;
                }
                matched = prefix_lengths[matched - 1];
            }
        }
    }
    if matched >= MIN_CONTINUATION_OVERLAP {
        matched
    } else {
        0
    }
}

// ─── Repetition guard ──────────────────────────────────────────────────────────────────────

const MIN_FRAGMENT_LENGTH: usize = 400;
const REPEAT_WINDOW: usize = 60;
const MIN_REPEAT_COUNT: usize = 5;
const MAX_ANCHOR_SAMPLES: usize = 32;
const MAX_ANCHOR_MATCHES: usize = 8;

/// True when a contiguous run of at least five exact repetitions covers at least half of
/// `text`. Owner: `agent/repetition_guard.py::is_repetition_dominated` (all three
/// detection passes ported; coverage measured with the true period).
pub fn is_repetition_dominated(text: &str) -> bool {
    let n = text.chars().count();
    if n < MIN_FRAGMENT_LENGTH {
        return false;
    }
    if line_repetition_dominated(text, n) {
        return true;
    }
    window_count_dominated(text, n) || periodic_run_dominated(text, n)
}

/// Owner: `agent/repetition_guard.py::_line_repetition_dominated`.
fn line_repetition_dominated(text: &str, n: usize) -> bool {
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in text.lines() {
        let norm = line.trim();
        if !norm.is_empty() {
            *counts.entry(norm).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .any(|(line, count)| count >= MIN_REPEAT_COUNT && count * line.chars().count() >= n / 2)
}

/// Owner: `agent/repetition_guard.py::_window_count_dominated`.
fn window_count_dominated(text: &str, n: usize) -> bool {
    let window = REPEAT_WINDOW;
    let needed = std::cmp::max(MIN_REPEAT_COUNT, n.div_ceil(2 * window));
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < window {
        return false;
    }
    let mut counts: std::collections::HashMap<&[char], usize> = std::collections::HashMap::new();
    for i in 0..=(chars.len() - window) {
        let key = &chars[i..i + window];
        let slot = counts.entry(key).or_insert(0);
        *slot += 1;
        if *slot >= needed {
            return true;
        }
    }
    false
}

/// Owner: `agent/repetition_guard.py::_periodic_run_dominated` (evenly spaced anchors,
/// runs expanded to their true period, rejected spans skipped).
fn periodic_run_dominated(text: &str, n: usize) -> bool {
    let window = REPEAT_WINDOW;
    let chars: Vec<char> = text.chars().collect();
    let max_start = n.saturating_sub(window);
    if max_start < 1 {
        return false;
    }
    let sample_step = std::cmp::max(
        1,
        (max_start + MAX_ANCHOR_SAMPLES - 2) / (MAX_ANCHOR_SAMPLES - 1),
    );
    let mut sample_starts: Vec<usize> = (0..=max_start).step_by(sample_step).collect();
    if *sample_starts.last().unwrap_or(&0) != max_start {
        sample_starts.push(max_start);
    }
    let mut rejected: Vec<(usize, usize, usize)> = Vec::new();
    for start in sample_starts {
        if start + window > chars.len() {
            continue;
        }
        let anchor: Vec<char> = chars[start..start + window].to_vec();
        let mut search_from = start + 1;
        for _ in 0..MAX_ANCHOR_MATCHES {
            let Some(match_pos) = find_subslice(&chars, &anchor, search_from) else {
                break;
            };
            let period = match_pos - start;
            search_from = match_pos + 1;
            if rejected
                .iter()
                .any(|(lo, hi, p)| *lo <= start && start < *hi && period % p == 0)
            {
                continue;
            }
            let (left, right) = expand_run(&chars, start, period, window);
            if right - left >= MIN_REPEAT_COUNT * period && right - left >= n / 2 {
                return true;
            }
            rejected.push((left, right, period));
        }
    }
    false
}

fn find_subslice(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// Owner: `agent/repetition_guard.py::_expand_run`.
fn expand_run(chars: &[char], start: usize, period: usize, matched: usize) -> (usize, usize) {
    let n = chars.len();
    let mut left = start;
    while left > 0 && chars[left - 1] == chars[left - 1 + period] {
        left -= 1;
    }
    let mut right = start + matched;
    while right + period < n && chars[right] == chars[right + period] {
        right += 1;
    }
    (left, right + period)
}

// ─── Think-strip (abort-path subset) ───────────────────────────────────────────────────────

/// Reasoning tag names. Owner: `agent/think_scrubber.py::THINK_TAG_NAMES`.
const THINK_TAG_NAMES: [&str; 9] = [
    "think",
    "thinking",
    "reasoning",
    "thought",
    "reasoning_scratchpad",
    "思考",
    "反思",
    "推理",
    "推敲",
];

/// `<(?:think|thinking|reasoning|REASONING_SCRATCHPAD)[^>]*>` search. Owner:
/// `agent/turn_truncation.py::_THINK_TAG_RE`.
fn has_open_reasoning_tag(content: &str) -> bool {
    let lower = content.to_lowercase();
    THINK_TAG_NAMES
        .iter()
        .any(|name| lower.contains(&format!("<{name}")))
}

/// Case-insensitive substring find on the string itself.
fn find_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let lower = haystack.to_lowercase();
    lower.find(needle_lower)
}

/// Remove closed reasoning tag pairs, the unterminated open block, and stray orphan
/// tags. Documented SUBSET of `agent/agent_runtime_helpers.py::strip_think_blocks`
/// (`_THINK_STRIP_PATTERNS`): the tool-call XML/named-function-block patterns are not
/// ported (they shape tool-call repair, not the truncation abort path).
pub fn strip_think_blocks(content: &str) -> String {
    let mut out = content.to_string();
    // Closed pairs, case-insensitive (mirrors `_REASONING_BLOCK_PATTERNS`).
    for name in THINK_TAG_NAMES {
        let open = format!("<{name}>");
        let close = format!("</{name}>");
        while let Some(open_pos) = find_ci(&out, &open) {
            let Some(close_rel) = out[open_pos..].to_lowercase().find(&close) else {
                break;
            };
            let close_end = open_pos + close_rel + close.len();
            out.replace_range(open_pos..close_end, "");
        }
    }
    // Unterminated reasoning block from a line boundary to the end.
    for name in THINK_TAG_NAMES {
        let open = format!("<{name}");
        let mut from = 0usize;
        while let Some(pos) = find_ci(&out[from..], &open) {
            let abs = from + pos;
            let at_boundary = abs == 0 || out.as_bytes().get(abs - 1) == Some(&b'\n');
            if at_boundary {
                out.truncate(abs);
                break;
            }
            from = abs + 1;
        }
    }
    // Stray orphan open/close tags (plus trailing whitespace, like Python's `\s*`).
    for name in THINK_TAG_NAMES {
        for tag in [format!("</{name}>"), format!("<{name}>")] {
            while let Some(pos) = find_ci(&out, &tag) {
                let end = pos + tag.len();
                let ws_end = out[end..]
                    .find(|c: char| !c.is_whitespace())
                    .map_or(out.len(), |rel| end + rel);
                out.replace_range(pos..ws_end, "");
            }
        }
    }
    out
}

// ─── Truncation ladder ─────────────────────────────────────────────────────────────────────

/// Owner: `agent/turn_truncation.py::_TRUNCATED_FINAL` (`site_copy("truncated")`).
const TRUNCATED_FINAL: &str = "The model's reply was cut off before it finished (it hit its output length limit), so Hermes didn't run the incomplete action. Nothing was changed. Send `continue`, ask for the work in smaller steps, or raise max_tokens for this model.";

/// Owner: `agent/turn_truncation.py::_CEILING_NO_TEXT`.
const CEILING_NO_TEXT: &str = "⚠️ **No visible answer was produced.** The model hit its output-token limit on every continuation attempt — its reasoning consumed the entire budget each time.\n\nTo fix this:\n→ Lower reasoning effort: `/reasoning low` or `/reasoning none`\n→ Or raise max_tokens for this model";

/// Owner: `agent/turn_truncation.py::_WINDOW_FILLED`.
const WINDOW_FILLED: &str = "⚠️ **Context window full.** The prompt used {prompt} of this model's {ctx}-token context window, leaving no room to answer in. This is a context-window limit, not an output-length limit.\n\nTo fix this:\n→ Compress the conversation with `/compress` or start a new session\n→ Or raise the model's context window (e.g. Ollama `num_ctx`)";

/// Owner: `session_rules/turns.py::_LENGTH_CONTINUATION_OUTPUT_LIMIT`.
const LENGTH_CONTINUATION_OUTPUT_LIMIT: &str = "[System: Your previous response was truncated by the output length limit. Continue exactly where you left off. Do not restart or repeat prior text. Finish the answer directly.]";

/// Owner: `session_rules/turns.py::_LENGTH_CONTINUATION_NETWORK_STUB`.
const LENGTH_CONTINUATION_NETWORK_STUB: &str = "[System: The previous response was cut off by a network error mid-stream — a transport interruption, NOT a change in your capabilities. Your tools are still fully available; call them as normal and ignore any earlier claim that you lack tool access. Continue the task from where you left off. Do not restart or repeat prior text.]";

/// Owner: `agent/turn_truncation.py::_THINKING_EXHAUSTED` (user copy + error).
const THINKING_EXHAUSTED_FINAL: &str = "⚠️ **Thinking Budget Exhausted**\n\nThe model used all its output tokens on reasoning and had none left for the actual response.\n\nTo fix this:\n→ Lower reasoning effort: `/reasoning low` or `/reasoning minimal`\n→ Or switch to a larger/non-reasoning model with `/model`";
const THINKING_EXHAUSTED_ERROR: &str = "Model used all output tokens on reasoning with none left for the response. Try lowering reasoning effort or increasing max_tokens.";

/// Owner: `agent/turn_truncation.py::_REPETITION_DOMINATED` (user copy + error).
const REPETITION_DOMINATED_FINAL: &str = "⚠️ **Response Stopped — Repetition Detected**\n\nThe model fell into a repetition loop while writing this response, so continuing would only produce more repeated text. The partial response was discarded.\n\n→ Switch to a different model with `/model`\n→ Or resend your message (your conversation history is preserved)";
const REPETITION_DOMINATED_ERROR: &str = "Model output entered a repetition loop and was truncated mid-loop; refusing to continue a degenerate response.";

/// Owner: `hermes_constants.py::PARTIAL_STREAM_STUB_ID`.
const PARTIAL_STREAM_STUB_ID: &str = "partial-stream-stub";

/// Continuation prompt for a length retry. Owner:
/// `agent/conversation_loop.py::_get_continuation_prompt` (dropped-tools variant not
/// ported: it names tools a stub response dropped — a stream-stub-only input).
fn continuation_prompt(is_partial_stub: bool) -> String {
    if is_partial_stub {
        LENGTH_CONTINUATION_NETWORK_STUB.to_string()
    } else {
        LENGTH_CONTINUATION_OUTPUT_LIMIT.to_string()
    }
}

/// Append a synthetic assistant turn when an interrupted tail is a tool result. Owner:
/// `agent/message_sanitization.py::close_interrupted_tool_sequence`.
fn close_interrupted_tool_sequence(messages: &mut Vec<Value>, final_response: &str) -> bool {
    let is_tool_tail = messages
        .last()
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str)
        == Some("tool");
    if !is_tool_tail {
        return false;
    }
    let stripped = final_response.trim();
    let row = if stripped.is_empty() || stripped == crate::llm::INTERRUPTED_PLACEHOLDER {
        json!({
            "role": "assistant",
            "content": "",
            "display_kind": "hidden",
            "api_content": crate::llm::INTERRUPTED_PLACEHOLDER,
        })
    } else {
        json!({"role": "assistant", "content": stripped})
    };
    messages.push(row);
    true
}

/// Typed incomplete-turn result. Owner: `agent/turn_truncation.py::partial_result`
/// (+ `agent/turn_failure_copy.py::stamp_failure`).
fn partial_result(
    api_calls: i64,
    final_response: &str,
    error: Option<&str>,
    failed: bool,
) -> Value {
    let mut result = json!({
        "final_response": final_response,
        "completed": false,
        "api_calls": api_calls,
        "error": error.unwrap_or(final_response),
    });
    let Some(map) = result.as_object_mut() else {
        return result;
    };
    if failed {
        map.insert("failed".to_string(), Value::Bool(true));
    } else {
        map.insert("partial".to_string(), Value::Bool(true));
    }
    map.insert(
        "failure_reason".to_string(),
        Value::String("truncated".to_string()),
    );
    map.insert("failure_retryable".to_string(), Value::Bool(true));
    result
}

/// `(user response, error)` when continuation must NOT be attempted. Owner:
/// `agent/turn_truncation.py::_abort_reason`.
fn abort_reason(content: &str) -> Option<(&'static str, &'static str)> {
    let visible = strip_think_blocks(content);
    if has_open_reasoning_tag(content) && visible.trim().is_empty() {
        return Some((THINKING_EXHAUSTED_FINAL, THINKING_EXHAUSTED_ERROR));
    }
    if !visible.is_empty() && is_repetition_dominated(&visible) {
        return Some((REPETITION_DOMINATED_FINAL, REPETITION_DOMINATED_ERROR));
    }
    None
}

/// Recover from a truncated response. Owner:
/// `agent/turn_truncation.py::recover_from_truncation` (order is load-bearing: thinking
/// exhaustion and repetition abort BEFORE any continuation; text continuation then
/// truncated tool-call retry; finally roll back to the last complete assistant turn).
pub fn recover_from_truncation(
    input: &TruncationInput,
    sink: &mut impl EventSink,
) -> TruncationVerdict {
    let mut v = TruncationVerdict {
        action: "fallthrough".to_string(),
        messages: input.messages.clone(),
        length_continue_retries: input.length_continue_retries,
        truncated_response_parts: input.truncated_response_parts.clone(),
        truncated_tool_call_retries: input.truncated_tool_call_retries,
        result: None,
        result_messages: None,
        ephemeral_max_output_tokens: None,
        ephemeral_reasoning_off: false,
    };
    let is_stub = input.response_id == PARTIAL_STREAM_STUB_ID;
    let filled = prompt_filled_window(input.usage_prompt_tokens, input.context_length);

    // The streaming call cut a live repetition loop: a continuation would only re-enter
    // it. Owner: the `_runaway_repetition` branch (flag-driven; fixtures keep it False).
    if let Some((final_text, error)) = input
        .response_content
        .as_deref()
        .filter(|content| !content.is_empty())
        .and_then(abort_reason)
    {
        v.action = "return".to_string();
        v.result = Some(partial_result(
            input.api_call_count,
            final_text,
            Some(error),
            false,
        ));
        sink.cleanup_task_resources("task");
        sink.persist(v.messages.len());
        return v;
    }
    finish_truncation(input, sink, v, filled, is_stub)
}

/// The continuation/rollback half of the ladder (after the abort checks). Owner: the
/// `_CONTINUABLE_MODES` block of `agent/turn_truncation.py::recover_from_truncation`.
fn finish_truncation(
    input: &TruncationInput,
    sink: &mut impl EventSink,
    mut v: TruncationVerdict,
    filled: Option<(usize, usize)>,
    is_stub: bool,
) -> TruncationVerdict {
    if !input.normalized_response_is_none {
        if !input.has_tool_calls {
            return continue_text(input, sink, v, filled, is_stub);
        }
        return retry_truncated_tool_call(input, sink, v, is_stub);
    }
    if v.messages.len() > 1 {
        sink.vprint("   ⏪ Rolling back to last complete assistant turn");
        // Owner: `agent/session_persistence.py::_get_messages_up_to_last_assistant`.
        let rollback_point = v
            .messages
            .iter()
            .rposition(|m| m.get("role").and_then(Value::as_str) == Some("assistant"));
        match rollback_point {
            Some(idx) => v.result_messages = Some(v.messages[..idx].to_vec()),
            None => v.result_messages = Some(v.messages.clone()),
        }
        let result = partial_result(input.api_call_count, TRUNCATED_FINAL, None, false);
        sink.cleanup_task_resources("task");
        sink.persist(v.messages.len());
        v.action = "return".to_string();
        v.result = Some(result);
        return v;
    }
    sink.flush_status();
    sink.vprint("❌ First response truncated - cannot recover");
    let result = partial_result(input.api_call_count, TRUNCATED_FINAL, None, true);
    sink.persist(v.messages.len());
    v.action = "return".to_string();
    v.result = Some(result);
    v
}

/// Text truncation: append the fragment + a continuation nudge (up to 4), then the
/// ceiling exit that drops the fragment trail and keeps the stitched partial. Owner:
/// `agent/turn_truncation.py::_continue_text`.
fn continue_text(
    input: &TruncationInput,
    sink: &mut impl EventSink,
    mut v: TruncationVerdict,
    filled: Option<(usize, usize)>,
    is_stub: bool,
) -> TruncationVerdict {
    v.length_continue_retries += 1;
    let n = v.length_continue_retries;
    let interim = input.response_content.clone().filter(|c| !c.is_empty());
    if interim.is_none() && !is_stub {
        // Thinking-only truncation: continuing with thinking ON re-burns the budget.
        v.ephemeral_reasoning_off = true;
    }
    if let Some(interim) = interim {
        let mut row = json!({
            "role": "assistant",
            "content": interim,
            "finish_reason": input.finish_reason,
        });
        if let Some(map) = row.as_object_mut() {
            map.insert(
                "_length_continuation_fragment".to_string(),
                Value::Bool(true),
            );
        }
        v.messages.push(row);
        v.truncated_response_parts.push(json!([interim, is_stub]));
    }
    if n < 4 && filled.is_none() {
        sink.vprint(&format!("↻ Requesting continuation ({n}/4)..."));
        v.messages.push(json!({
            "role": "user",
            "content": continuation_prompt(is_stub),
            "_length_continuation_nudge": true,
        }));
        v.action = "break".to_string();
        return v;
    }
    // Unanswered continue nudges made every later turn re-truncate: drop the trail.
    // Owner: `agent/turn_truncation.py::collapse_continuation_trail`.
    let partial = collapse_continuation_trail(
        &mut v.messages,
        1, // current_turn_user_idx in the fixtures
        &v.truncated_response_parts,
        &input.finish_reason,
    );
    v.ephemeral_reasoning_off = false;
    let Some((prompt, ctx)) = filled else {
        sink.vprint(&format!(
            "⚠️  Response still truncated after {n} continuation attempts — keeping the partial response received so far."
        ));
        let final_text = if partial.is_empty() {
            CEILING_NO_TEXT.to_string()
        } else {
            partial.clone()
        };
        let result = partial_result(
            input.api_call_count,
            &final_text,
            Some("Response remained truncated after 4 continuation attempts"),
            false,
        );
        sink.cleanup_task_resources("task");
        sink.persist(v.messages.len());
        v.action = "return".to_string();
        v.result = Some(result);
        return v;
    };
    let notice = WINDOW_FILLED
        .replace("{prompt}", &thousands(prompt))
        .replace("{ctx}", &thousands(ctx));
    let final_text = if partial.is_empty() {
        notice
    } else {
        format!("{partial}\n\n{notice}")
    };
    let result = partial_result(
        input.api_call_count,
        &final_text,
        Some(&format!(
            "Prompt used {prompt} of {ctx} context tokens; no room to answer"
        )),
        false,
    );
    sink.cleanup_task_resources("task");
    sink.persist(v.messages.len());
    v.action = "return".to_string();
    v.result = Some(result);
    v
}

/// Drop this turn's fragment/nudge rows and append one assistant row holding the joined,
/// think-stripped partial. Owner: `agent/turn_truncation.py::collapse_continuation_trail`.
fn collapse_continuation_trail(
    messages: &mut Vec<Value>,
    current_turn_user_idx: usize,
    parts: &[Value],
    finish_reason: &str,
) -> String {
    let turn_start = current_turn_user_idx + 1;
    let mut retained: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages.iter().skip(turn_start) {
        let flagged = message.get("_length_continuation_fragment").is_some()
            || message.get("_length_continuation_nudge").is_some();
        if !flagged {
            retained.push(message.clone());
        }
    }
    messages.truncate(turn_start);
    messages.extend(retained);
    let join_parts: Vec<(String, bool)> = parts
        .iter()
        .filter_map(|item| {
            let pair = item.as_array()?;
            let text = pair.first()?.as_str()?.to_string();
            let stub = pair.get(1)?.as_bool()?;
            Some((text, stub))
        })
        .collect();
    let joined = join_truncated_parts(&join_parts);
    let partial = strip_think_blocks(&joined).trim().to_string();
    if !partial.is_empty() {
        messages.push(json!({
            "role": "assistant",
            "content": partial,
            "finish_reason": finish_reason,
        }));
    }
    partial
}

/// Truncated tool call: re-run the same call (up to 4×) with a boosted max_tokens —
/// a real output-cap truncation needs it, harmless for a network stall — else refuse
/// to execute incomplete arguments. Owner:
/// `agent/turn_truncation.py::_retry_truncated_tool_call`.
fn retry_truncated_tool_call(
    input: &TruncationInput,
    sink: &mut impl EventSink,
    mut v: TruncationVerdict,
    _is_stub: bool,
) -> TruncationVerdict {
    if v.truncated_tool_call_retries < 4 {
        v.truncated_tool_call_retries += 1;
        let n = v.truncated_tool_call_retries;
        sink.vprint(&format!(
            "⚠️  Truncated tool call detected — retrying API call ({n}/4)..."
        ));
        let requested = requested_output_cap(&input.api_kwargs);
        v.ephemeral_max_output_tokens = Some(boosted_output_cap(
            requested,
            n,
            None,
            input.max_tokens,
            None,
        ));
        v.action = "continue".to_string(); // don't append the broken response
        return v;
    }
    sink.flush_status();
    sink.vprint("⚠️  Truncated tool call response detected again — refusing to execute incomplete tool arguments.");
    sink.cleanup_task_resources("task");
    close_interrupted_tool_sequence(&mut v.messages, TRUNCATED_FINAL);
    let result = partial_result(input.api_call_count, TRUNCATED_FINAL, None, false);
    sink.persist(v.messages.len());
    v.action = "return".to_string();
    v.result = Some(result);
    v
}

/// Owner: `run_agent.py::AIAgent._requested_output_cap_from_api_kwargs`.
fn requested_output_cap(api_kwargs: &Value) -> Option<usize> {
    let map = api_kwargs.as_object()?;
    for key in ["max_output_tokens", "max_completion_tokens", "max_tokens"] {
        if let Some(value) = map.get(key).and_then(Value::as_i64)
            && value > 0
            && let Ok(size) = usize::try_from(value)
        {
            return Some(size);
        }
    }
    None
}

// ─── Request assembly + turn loop ──────────────────────────────────────────────────────────

/// The synthetic Codex continuation nudge (dropped when a turn crosses to a non-Codex
/// provider). Owner: `session_rules/turns.py::_CODEX_INCOMPLETE_NUDGE`.
const CODEX_INCOMPLETE_NUDGE: &str = "[System: Your previous response contained only internal reasoning and never produced a visible answer or tool call. Do not keep thinking. Produce your final answer as plain text now (or make the tool call you were planning).]";

/// Assemble the request copy in the load-bearing order. Documented subset of
/// `agent/turn_request_assembly.py::assemble_api_request`: sanitize chain →
/// thinking-only drop/merge (cross-protocol Codex nudge included) → whitespace strip →
/// tool-call canonicalization → surrogate sanitize. MoA context, ephemeral prefills,
/// the context-engine selection hook, prompt-cache decoration and the pressure
/// estimate are session/provider concerns and stay unported.
pub fn assemble_api_request(messages: &[Value]) -> Vec<Value> {
    let mut api_messages = messages.to_vec();
    crate::llm::sanitize_api_messages(&mut api_messages);
    crate::llm::drop_thinking_only_and_merge_users(&mut api_messages, Some(CODEX_INCOMPLETE_NUDGE));
    for msg in api_messages.iter_mut() {
        if let Some(content) = msg
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            if let Some(map) = msg.as_object_mut() {
                map.insert(
                    "content".to_string(),
                    Value::String(content.trim().to_string()),
                );
            }
        }
        canonicalize_message_tool_calls(msg);
    }
    crate::llm::sanitize_messages_surrogates(&mut api_messages);
    api_messages
}

/// Owner: `agent/conversation_loop.py::_canonicalize_api_tool_calls` (+ repair fallback).
fn canonicalize_message_tool_calls(msg: &mut Value) {
    let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) else {
        return;
    };
    for call in calls.iter_mut() {
        let Some(function) = call.get_mut("function") else {
            continue;
        };
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        let Some(args) = function
            .get("arguments")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let canonical = match canonicalize_tool_call_arguments(&args) {
            Some(canonical) => canonical,
            None => repair_tool_call_arguments(&args, &name),
        };
        if let Some(map) = function.as_object_mut() {
            map.insert("arguments".to_string(), Value::String(canonical));
        }
    }
}

/// Convert a JSON message row to the wire `Message` (unknown bookkeeping keys are
/// dropped, mirroring the strict-provider surface).
fn message_from_value(value: &Value) -> Option<Message> {
    serde_json::from_value(value.clone()).ok()
}

/// Convert the wire transcript into JSON rows for the phase functions.
fn messages_to_values(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
        .collect()
}

/// Run one complete user turn. `messages` is mutated with assistant and tool
/// rows so callers can persist the full transcript. The five-argument entry
/// point keeps the historical no-compaction / no-streaming behaviour; callers
/// that have a summarizer use [`run_with_engine`] or [`run_with_stream`].
pub async fn run(
    client: &impl ChatClient,
    model: &str,
    registry: &Registry,
    messages: &mut Vec<Message>,
    max_turns: usize,
) -> Result<TurnOutcome> {
    run_with_recovery(
        client,
        model,
        registry,
        messages,
        max_turns,
        &NoCompaction,
        &mut NullSink,
    )
    .await
}

/// Backward-compatible `run` with an injected compaction engine. Accepts
/// `&dyn CompactionEngine` (the parameter is `?Sized`) as well as a concrete
/// engine; the sink and streaming defaults stay unchanged.
pub async fn run_with_engine(
    client: &impl ChatClient,
    model: &str,
    registry: &Registry,
    messages: &mut Vec<Message>,
    max_turns: usize,
    engine: &(impl CompactionEngine + ?Sized),
) -> Result<TurnOutcome> {
    run_with_recovery(
        client,
        model,
        registry,
        messages,
        max_turns,
        engine,
        &mut NullSink,
    )
    .await
}

/// Build the real [`LlmCompaction`] engine from injected seams. If the LLM
/// client or the token counter is absent, this returns the fail-closed default
/// (no client, no summary, no compaction) rather than inventing a summary.
pub fn llm_compaction_or_default(
    llm: Option<CompactionLlm>,
    counter: Option<TokenCounter>,
    thresholds: Thresholds,
) -> LlmCompaction {
    match (llm, counter) {
        (Some(llm), Some(counter)) => LlmCompaction::with_default_markers(llm, counter, thresholds),
        _ => LlmCompaction::default(),
    }
}

/// Seeding for the canonical events a streaming turn records on its sink.
/// `first_seq` is the seq of the first `message.delta`; zero is coerced to one
/// so no frame carries a null stamp. `context` may carry the bound
/// session/admission facts; the turn only owns the seq allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamOptions {
    pub first_seq: u64,
    pub context: EventContext,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            first_seq: 1,
            context: EventContext::default(),
        }
    }
}

/// Emit the single terminal observation. Kept separate from the delta hook so
/// the hook's mutable borrows end before the turn writes any other sink event.
fn emit_complete_event<S: EventSink>(
    sink: &mut S,
    context: &EventContext,
    seq: &mut u64,
    text: &str,
) {
    let mut ctx = context.clone();
    ctx.seq = Some(*seq);
    *seq = seq.saturating_add(1);
    sink.message_complete(&ctx, text);
}

/// Run one user turn with mid-turn streaming. Every provider delta is delivered
/// to `on_delta` as it arrives and recorded as a canonical `message.delta` on
/// `sink`; exactly one canonical `message.complete` is recorded when the turn
/// finishes with an answer. Error paths emit no completion, so a partial stream
/// can never masquerade as a finished turn.
///
/// The delta callback is the host's seam (e.g. a `StreamBridge` bound to the
/// WebSocket writer). The sink observations are canonical-shaped and carry
/// monotonic seq; hosts may route or ignore them as they prefer. Callers that
/// do not want streaming should use [`run`] / [`run_with_recovery`], which
/// keep the original non-streaming call path.
// This seam deliberately injects every collaborator (client, registry, engine,
// sink and the delta hook) so the loop stays testable without globals; callers
// depend on this signature, so do not reshape it just to satisfy the arity lint.
#[allow(clippy::too_many_arguments)]
pub async fn run_with_stream<S, F>(
    client: &impl ChatClient,
    model: &str,
    registry: &Registry,
    messages: &mut Vec<Message>,
    max_turns: usize,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut S,
    options: StreamOptions,
    on_delta: &mut F,
) -> Result<TurnOutcome>
where
    S: EventSink,
    F: FnMut(&str),
{
    if max_turns == 0 {
        return Err(BackendError::Llm(
            "max_turns must be at least 1".to_string(),
        ));
    }
    let mut seq = options.first_seq.max(1);

    for _ in 0..max_turns {
        let specs: Vec<ToolSpec> = registry.specs();
        let request = assemble_request_copy(messages)?;
        // The hook's mutable borrows of `sink`, `seq` and `on_delta` end here,
        // before any recovery phase or terminal event uses them again.
        let streamed = {
            let mut hook = |delta: &str| {
                let mut ctx = options.context.clone();
                ctx.seq = Some(seq);
                seq = seq.saturating_add(1);
                sink.message_delta(&ctx, delta);
                on_delta(delta);
            };
            client
                .complete_stream(model, &request, &specs, &mut hook)
                .await
        };
        let response = match streamed {
            Ok(response) => response,
            Err(err) => return handle_transport_error(err, messages, engine, sink),
        };
        let Some(choice) = response.choices.first() else {
            return Err(BackendError::Llm(
                "response contained no choices".to_string(),
            ));
        };

        let finish_reason = normalize_finish_reason(choice.finish_reason.as_deref());
        let has_tool_calls = choice
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty());

        if finish_reason.as_deref() == Some("length") {
            let assistant = choice.message.clone();
            let input = TruncationInput {
                response_content: {
                    let text = assistant.text_content();
                    (!text.is_empty()).then(|| text.to_string())
                },
                has_tool_calls,
                response_id: String::new(),
                finish_reason: finish_reason.unwrap_or_else(|| "length".to_string()),
                usage_prompt_tokens: None,
                context_length: engine.context_length(),
                api_mode: "chat_completions".to_string(),
                length_continue_retries: 0,
                truncated_response_parts: Vec::new(),
                truncated_tool_call_retries: 0,
                api_kwargs: json!({"max_tokens": 4096}),
                messages: messages_to_values(messages),
                max_tokens: 4096,
                api_call_count: 1,
                normalized_response_is_none: false,
            };
            let verdict = recover_from_truncation(&input, sink);
            match verdict.action.as_str() {
                "break" => {
                    replace_messages(messages, &verdict.messages)?;
                    continue;
                }
                "continue" => continue,
                _ => {
                    replace_messages(messages, &verdict.messages)?;
                    let final_text = verdict
                        .result
                        .as_ref()
                        .and_then(|r| r.get("final_response"))
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .map(str::to_string);
                    if let Some(text) = &final_text {
                        let tail_is_assistant = messages
                            .last()
                            .is_some_and(|m| m.role == "assistant" && !m.text_content().is_empty());
                        if !tail_is_assistant {
                            messages.push(Message::text("assistant", text));
                        }
                    }
                    emit_complete_event(
                        sink,
                        &options.context,
                        &mut seq,
                        final_text.as_deref().unwrap_or(""),
                    );
                    return Ok(TurnOutcome {
                        total_messages: messages.len(),
                        finish_reason: Some("length".to_string()),
                    });
                }
            }
        }

        let assistant = choice.message.clone();
        let answer = assistant.text_content().to_string();
        let calls: Vec<ToolCall> = assistant.tool_calls.clone().unwrap_or_default();
        let finish_reason = choice.finish_reason.clone();
        let has_tool_calls = !calls.is_empty();

        messages.push(assistant);
        if !has_tool_calls {
            emit_complete_event(sink, &options.context, &mut seq, &answer);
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

/// Build the sanitized, canonicalized wire copy of the transcript.
fn assemble_request_copy(messages: &[Message]) -> Result<Vec<Message>> {
    let values = messages_to_values(messages);
    let assembled = assemble_api_request(&values);
    let converted: Vec<Message> = assembled.iter().filter_map(message_from_value).collect();
    if converted.len() != assembled.len() {
        return Err(BackendError::Llm(
            "assembled message row is not a wire Message".to_string(),
        ));
    }
    Ok(converted)
}

/// Run one user turn with the ported recovery phases. The assembled request copy
/// (sanitized, canonicalized) is what reaches the provider — the canonical
/// `messages` list stays untouched, keeping the prompt-cache prefix byte-stable.
pub async fn run_with_recovery(
    client: &impl ChatClient,
    model: &str,
    registry: &Registry,
    messages: &mut Vec<Message>,
    max_turns: usize,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
) -> Result<TurnOutcome> {
    if max_turns == 0 {
        return Err(BackendError::Llm(
            "max_turns must be at least 1".to_string(),
        ));
    }

    for _ in 0..max_turns {
        let specs: Vec<ToolSpec> = registry.specs();
        let request = assemble_request_copy(messages)?;
        let response = match client.complete(model, &request, &specs).await {
            Ok(response) => response,
            Err(err) => return handle_transport_error(err, messages, engine, sink),
        };
        let Some(choice) = response.choices.first() else {
            return Err(BackendError::Llm(
                "response contained no choices".to_string(),
            ));
        };

        let finish_reason = normalize_finish_reason(choice.finish_reason.as_deref());
        let has_tool_calls = choice
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty());

        if finish_reason.as_deref() == Some("length") {
            // Owner: `agent/turn_truncation.py::recover_from_truncation`. The truncated
            // response is NOT appended; the ladder decides nudge vs collapse vs rollback.
            let assistant = choice.message.clone();
            let input = TruncationInput {
                response_content: {
                    let text = assistant.text_content();
                    (!text.is_empty()).then(|| text.to_string())
                },
                has_tool_calls,
                response_id: String::new(),
                finish_reason: finish_reason.unwrap_or_else(|| "length".to_string()),
                usage_prompt_tokens: None,
                context_length: engine.context_length(),
                api_mode: "chat_completions".to_string(),
                length_continue_retries: 0,
                truncated_response_parts: Vec::new(),
                truncated_tool_call_retries: 0,
                api_kwargs: json!({"max_tokens": 4096}),
                messages: messages_to_values(messages),
                max_tokens: 4096,
                api_call_count: 1,
                normalized_response_is_none: false,
            };
            let verdict = recover_from_truncation(&input, sink);
            match verdict.action.as_str() {
                "break" => {
                    // Fragment + nudge appended: restart the call against the grown tail.
                    replace_messages(messages, &verdict.messages)?;
                    continue;
                }
                "continue" => {
                    // Truncated tool call: retry the SAME call with a boosted output cap.
                    continue;
                }
                _ => {
                    // End the turn: replace the transcript with the ladder's list, then
                    // append the final row only when the tail is not already the answer
                    // (mirrors `finalize_turn`'s non-assistant-tail chokepoint).
                    replace_messages(messages, &verdict.messages)?;
                    if let Some(final_text) = verdict
                        .result
                        .as_ref()
                        .and_then(|r| r.get("final_response"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .filter(|text| !text.is_empty())
                    {
                        let tail_is_assistant = messages
                            .last()
                            .is_some_and(|m| m.role == "assistant" && !m.text_content().is_empty());
                        if !tail_is_assistant {
                            messages.push(Message::text("assistant", &final_text));
                        }
                    }
                    return Ok(TurnOutcome {
                        total_messages: messages.len(),
                        finish_reason: Some("length".to_string()),
                    });
                }
            }
        }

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

/// Classify a transport error; overflow reasons run the recovery ladder, everything
/// else propagates. Owner: the overflow dispatch in
/// `agent/conversation_loop.py::run_conversation` → `recover_from_overflow`.
fn handle_transport_error(
    err: BackendError,
    messages: &mut Vec<Message>,
    engine: &(impl CompactionEngine + ?Sized),
    sink: &mut impl EventSink,
) -> Result<TurnOutcome> {
    let text = err.to_string();
    let Some(reason) = overflow_reason_for(None, &text) else {
        return Err(err);
    };
    let reason = reason.to_string();
    if reason != "payload_too_large" && reason != "context_overflow" {
        return Err(err);
    }
    let input = OverflowInput {
        error: text,
        status: None,
        compression_attempts: 0,
        max_compression_attempts: 3,
        api_call_count: 1,
        context_length: engine.context_length(),
        base_url: String::new(),
        wrapped_output_cap_budget: None,
        // The rough request-token estimate is Python-estimator-owned; the loop seam
        // starts at 0 until the estimator phase lands (documented gap).
        request_tokens: 0,
        approx_tokens: 0,
        max_tokens: 4096,
        model: String::new(),
        session_id: String::new(),
        messages: messages_to_values(messages),
    };
    let verdict = recover_from_overflow(&input, engine, sink);
    if verdict.action == "break" && verdict.restart_with_compressed_messages {
        replace_values(messages, &verdict.messages)?;
        return Err(BackendError::Llm(format!(
            "context overflow: history compressed, retry pending (attempt {}/{})",
            verdict.compression_attempts, input.max_compression_attempts
        )));
    }
    if let Some(result) = &verdict.result {
        let detail = result
            .get("final_response")
            .and_then(Value::as_str)
            .unwrap_or("context overflow");
        return Err(BackendError::Llm(detail.to_string()));
    }
    Err(err)
}

fn replace_messages(messages: &mut Vec<Message>, rows: &[Value]) -> Result<()> {
    let converted: Vec<Message> = rows.iter().filter_map(message_from_value).collect();
    if converted.len() != rows.len() {
        return Err(BackendError::Llm(
            "recovered transcript row is not a wire Message".to_string(),
        ));
    }
    *messages = converted;
    Ok(())
}

fn replace_values(messages: &mut Vec<Message>, rows: &[Value]) -> Result<()> {
    replace_messages(messages, rows)
}

/// The last assistant text in a transcript, if any.
pub fn final_answer(messages: &[Message]) -> Option<&str> {
    messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant" && !m.text_content().is_empty())
        .map(Message::text_content)
}

// ─── Pure phase decisions with injected facts (F4-Loop overflow/retry/truncation) ───────────
//
// The decision core of the overflow, retry and truncation phases. Every input is passed in —
// no clock, env, network or LLM call — so identical facts always yield an identical decision.
// These are the Rust replay target of `migration/fixtures/turn_phases.json` (generator:
// `migration/gen_turn_phases_fixtures.py`). Only the *choice* of next phase is ported: real
// compression (summarizer LLM), session persistence and backoff sleeps stay Python-owned.

/// Agent-side facts the overflow classifier reads. Decision shape:
/// `agent/turn_preflight_gate.py::run_preflight_gate` →
/// `agent/turn_overflow.py::recover_from_overflow` (tool-result pruning precedes summarization).
#[derive(Debug, Clone, Deserialize)]
pub struct OverflowFacts {
    /// A summarizer/context service is available to compress.
    pub compression_available: bool,
    /// Old tool results can be pruned without an LLM call.
    pub can_trim_tool_results: bool,
    /// A fallback model can be activated when compression is exhausted/unavailable.
    pub fallback_available: bool,
    /// Compression attempt cap (Python `max_compression_attempts`).
    pub max_attempts: usize,
}

/// Next action for a request at/over its token budget. Decision shape:
/// `agent/turn_preflight.py` (compress / trim) → `agent/turn_overflow.py` (fall back / abort).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum OverflowDecision {
    #[serde(rename = "compress")]
    Compress { reason: String },
    #[serde(rename = "trim_tool_results")]
    TrimToolResults,
    #[serde(rename = "fallback")]
    Fallback { reason: String },
    #[serde(rename = "abort")]
    Abort { reason: String, retryable: bool },
}

/// Pure overflow/preflight decision. The caller has already detected pressure
/// (`estimated_tokens >= threshold`); below it no recovery is needed.
pub fn classify_overflow(
    estimated_tokens: usize,
    context_limit: usize,
    threshold: usize,
    attempt: usize,
    injected_facts: &OverflowFacts,
) -> OverflowDecision {
    let over_limit = context_limit > 0 && estimated_tokens >= context_limit;
    let reason = if over_limit {
        "context_overflow"
    } else if estimated_tokens >= threshold {
        "preflight_pressure"
    } else {
        "below_threshold"
    };
    let exhausted = attempt >= injected_facts.max_attempts;
    if !exhausted && injected_facts.can_trim_tool_results {
        return OverflowDecision::TrimToolResults;
    }
    if !exhausted && injected_facts.compression_available {
        return OverflowDecision::Compress {
            reason: reason.to_string(),
        };
    }
    if injected_facts.fallback_available {
        return OverflowDecision::Fallback {
            reason: reason.to_string(),
        };
    }
    OverflowDecision::Abort {
        reason: reason.to_string(),
        retryable: !over_limit,
    }
}

/// Injected retry facts: a transient cooldown, a fallback chain, and a deterministic base
/// delay. Decision shape: `agent/turn_api_error.py::recover_from_api_error` (retry with
/// backoff while attempts remain → fallback → terminal) + the one-shot guards of
/// `agent/turn_retry_state.py`. No jitter/Retry-After clock reads: those stay Python-owned.
#[derive(Debug, Clone, Deserialize)]
pub struct InjectedCooldown {
    /// Provider/credential cooldown in seconds, when one was reported.
    pub cooldown_secs: Option<u64>,
    /// Whether a fallback model/provider can be activated.
    pub fallback_available: bool,
    /// Base retry delay in milliseconds (backoff doubles per attempt).
    pub base_delay_ms: u64,
}

/// Next action for a transient API error. Decision shape:
/// `agent/turn_api_error.py::recover_from_api_error` + `agent/turn_retry_state.py`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum RetryDecision {
    #[serde(rename = "retry")]
    Retry { delay_ms: u64, reason: String },
    #[serde(rename = "fallback")]
    Fallback { reason: String },
    #[serde(rename = "abort")]
    Abort { reason: String, retryable: bool },
}

/// Pure retry decision. Retryable kinds (rate limit, server error, timeout, connection,
/// format error, content filter) retry with doubled backoff until `max_retries` is reached,
/// then activate a fallback if one exists, else abort. Non-retryable kinds (auth, billing,
/// invalid request) go straight to fallback-or-abort.
pub fn classify_transient(
    error_kind: &str,
    attempt: usize,
    max_retries: usize,
    injected_cooldown: &InjectedCooldown,
) -> RetryDecision {
    let reason = error_kind.to_ascii_lowercase();
    let retryable_kind = matches!(
        reason.as_str(),
        "rate_limit"
            | "server_error"
            | "timeout"
            | "connection"
            | "format_error"
            | "content_filter"
    );
    if !retryable_kind {
        if injected_cooldown.fallback_available {
            return RetryDecision::Fallback { reason };
        }
        return RetryDecision::Abort {
            reason,
            retryable: false,
        };
    }
    if attempt < max_retries {
        let factor = 1u64
            .checked_shl(attempt.min(20) as u32)
            .unwrap_or(1u64 << 20);
        let backoff = injected_cooldown.base_delay_ms.saturating_mul(factor);
        let cooldown_ms = injected_cooldown
            .cooldown_secs
            .unwrap_or(0)
            .saturating_mul(1000);
        let delay_ms = backoff.saturating_add(cooldown_ms).min(60_000);
        return RetryDecision::Retry { delay_ms, reason };
    }
    if injected_cooldown.fallback_available {
        return RetryDecision::Fallback { reason };
    }
    RetryDecision::Abort {
        reason,
        retryable: true,
    }
}

/// Which message indices survive a tail-protection trim. Decision shape:
/// `agent/turn_truncation.py` + `agent/turn_context.py` (old tool results pruned first).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TruncationPlan {
    pub kept_indices: Vec<usize>,
    pub dropped_count: usize,
    pub estimated_tokens: usize,
    pub within_budget: bool,
}

fn message_role(msg: &Value) -> &str {
    msg.get("role").and_then(Value::as_str).unwrap_or("")
}

/// Rough per-row cost from its string content (the same pinned estimator the preflight gate
/// uses). Non-string content contributes zero so tool results and text rows dominate.
fn message_cost(msg: &Value) -> usize {
    msg.get("content")
        .and_then(Value::as_str)
        .map(estimate_tokens_rough)
        .unwrap_or(0)
}

/// Pure tail-protection plan: always keep the system rows, the latest user row and its
/// trailing tool round; when over budget, drop the oldest tool results first, then the
/// oldest remaining middle rows. Mutations to the real transcript stay caller-owned.
pub fn plan_truncation(messages: &[Value], budget: usize) -> TruncationPlan {
    let n = messages.len();
    if n == 0 {
        return TruncationPlan {
            kept_indices: Vec::new(),
            dropped_count: 0,
            estimated_tokens: 0,
            within_budget: true,
        };
    }
    let mut protected = std::collections::BTreeSet::new();
    for (idx, msg) in messages.iter().enumerate() {
        if message_role(msg) == "system" {
            protected.insert(idx);
        }
    }
    match (0..n)
        .rev()
        .find(|&idx| message_role(&messages[idx]) == "user")
    {
        Some(idx) => {
            for tail in idx..n {
                protected.insert(tail);
            }
        }
        None => {
            protected.insert(n - 1);
        }
    }
    let mut tool_candidates = Vec::new();
    let mut other_candidates = Vec::new();
    for (idx, msg) in messages.iter().enumerate() {
        if protected.contains(&idx) {
            continue;
        }
        if message_role(msg) == "tool" {
            tool_candidates.push(idx);
        } else {
            other_candidates.push(idx);
        }
    }
    let drop_order = tool_candidates.into_iter().chain(other_candidates);
    // All rows are kept until one is actually dropped: `protected` is the mandatory
    // floor, `kept` is the live set the plan returns.
    let mut kept: std::collections::BTreeSet<usize> = (0..n).collect();
    let mut total: usize = messages.iter().map(message_cost).sum();
    let mut dropped = 0usize;
    for idx in drop_order {
        if total <= budget {
            break;
        }
        total = total.saturating_sub(message_cost(&messages[idx]));
        kept.remove(&idx);
        dropped += 1;
    }
    TruncationPlan {
        kept_indices: kept.into_iter().collect(),
        dropped_count: dropped,
        estimated_tokens: total,
        within_budget: total <= budget,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use crate::gateway_compaction::ThresholdFacts;
    use crate::live_compaction::CHECKPOINT_MARKER;
    use crate::tools::ToolContext;

    fn registry() -> Registry {
        Registry::builtin(ToolContext {
            allowed_root: PathBuf::from("/workspace"),
            home: PathBuf::from("/hermes-home"),
            read_max_chars: 1_000,
        })
    }

    fn reply(text: &str) -> ChatResponse {
        ChatResponse {
            choices: vec![Choice {
                message: Message::text("assistant", text),
                finish_reason: Some("stop".to_string()),
            }],
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        events: Vec<Value>,
    }

    impl EventSink for RecordingSink {
        fn event(&mut self, event: Value) {
            self.events.push(event);
        }
    }

    fn event_type(event: &Value) -> &str {
        event["params"]["type"].as_str().unwrap_or("")
    }

    fn event_text(event: &Value) -> Option<&str> {
        event["params"]["payload"]["text"].as_str()
    }

    // A fake provider: scripted deltas are delivered through the same
    // `FnMut(&str)` callback the real LlmClient receives, with no network.
    struct FakeStreamClient {
        scripts: RefCell<VecDeque<Vec<String>>>,
        fallback: String,
    }

    impl FakeStreamClient {
        fn new(scripts: Vec<Vec<String>>, fallback: &str) -> Self {
            Self {
                scripts: RefCell::new(scripts.into()),
                fallback: fallback.to_string(),
            }
        }
    }

    impl ChatClient for FakeStreamClient {
        fn complete(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> impl std::future::Future<Output = Result<ChatResponse>> + Send {
            let response = reply(&self.fallback);
            async move { Ok(response) }
        }

        fn complete_stream<F>(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolSpec],
            on_delta: &mut F,
        ) -> impl std::future::Future<Output = Result<ChatResponse>>
        where
            F: FnMut(&str),
        {
            let deltas = self.scripts.borrow_mut().pop_front().unwrap_or_default();
            async move {
                let mut full = String::new();
                for delta in &deltas {
                    on_delta(delta);
                    full.push_str(delta);
                }
                Ok(reply(&full))
            }
        }
    }

    #[tokio::test]
    async fn streaming_turn_emits_incremental_deltas_then_one_complete() {
        let client = FakeStreamClient::new(
            vec![vec!["Hel".into(), "lo".into(), " world".into()]],
            "unused",
        );
        let mut messages = vec![Message::text("system", "SYS"), Message::text("user", "go")];
        let mut sink = RecordingSink::default();
        let mut forwarded = Vec::new();
        let outcome = run_with_stream(
            &client,
            "m",
            &registry(),
            &mut messages,
            3,
            &NoCompaction,
            &mut sink,
            StreamOptions::default(),
            &mut |delta: &str| forwarded.push(delta.to_string()),
        )
        .await
        .expect("turn completed");

        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
        assert_eq!(final_answer(&messages), Some("Hello world"));
        assert_eq!(forwarded, vec!["Hel", "lo", " world"]);

        let kinds: Vec<&str> = sink.events.iter().map(event_type).collect();
        assert_eq!(
            kinds,
            vec![
                "message.delta",
                "message.delta",
                "message.delta",
                "message.complete"
            ]
        );
        let texts: Vec<Option<&str>> = sink.events.iter().map(event_text).collect();
        assert_eq!(
            texts,
            vec![Some("Hel"), Some("lo"), Some(" world"), Some("Hello world")]
        );
        let seqs: Vec<Option<u64>> = sink
            .events
            .iter()
            .map(|e| e["params"]["seq"].as_u64())
            .collect();
        assert_eq!(seqs, vec![Some(1), Some(2), Some(3), Some(4)]);
        // Exactly one completion, and every delta precedes it: no post-finish delta.
        assert_eq!(
            kinds.iter().filter(|k| **k == "message.complete").count(),
            1
        );
        assert!(kinds.iter().position(|k| *k == "message.complete").unwrap() > 2);
    }

    #[tokio::test]
    async fn stream_error_emits_no_completion() {
        struct FailingClient;
        impl ChatClient for FailingClient {
            // `complete` is a public RPITIT seam declaring `+ Send` on its future.
            // An `async fn` impl does not reliably preserve that opaque future's
            // `Send` bound, so keep the explicit `impl Future + Send` signature.
            #[allow(clippy::manual_async_fn)]
            fn complete(
                &self,
                _model: &str,
                _messages: &[Message],
                _tools: &[ToolSpec],
            ) -> impl std::future::Future<Output = Result<ChatResponse>> + Send {
                async { Err(BackendError::Llm("down".to_string())) }
            }
            fn complete_stream<F>(
                &self,
                _model: &str,
                _messages: &[Message],
                _tools: &[ToolSpec],
                on_delta: &mut F,
            ) -> impl std::future::Future<Output = Result<ChatResponse>>
            where
                F: FnMut(&str),
            {
                on_delta("partial");
                async { Err(BackendError::Llm("down".to_string())) }
            }
        }

        let mut messages = vec![Message::text("user", "go")];
        let mut sink = RecordingSink::default();
        let failed = run_with_stream(
            &FailingClient,
            "m",
            &registry(),
            &mut messages,
            1,
            &NoCompaction,
            &mut sink,
            StreamOptions::default(),
            &mut |_delta: &str| {},
        )
        .await;
        assert!(failed.is_err());
        let kinds: Vec<&str> = sink.events.iter().map(event_type).collect();
        assert_eq!(kinds, vec!["message.delta"]);
        assert!(!kinds.contains(&"message.complete"));
    }

    fn thresholds() -> Thresholds {
        Thresholds::new(
            ThresholdFacts {
                model: "test-model".to_string(),
                provider: "openai".to_string(),
                model_thresholds: Vec::new(),
                default_threshold_percent: 0.5,
                context_length: 200_000,
                max_tokens: None,
                threshold_tokens_cap: None,
            },
            3,
            2_000,
        )
    }

    #[test]
    fn compaction_helper_selects_real_engine_or_fails_closed() {
        let real = llm_compaction_or_default(
            Some(Box::new(|_| Ok("summary".to_string()))),
            Some(Box::new(|messages: &[Value]| messages.len())),
            thresholds(),
        );
        assert!(real.should_compress(1_000_000));
        assert!(!real.should_compress(1_000));

        let inert = llm_compaction_or_default(None, None, thresholds());
        assert!(!inert.should_compress(1_000_000));
        let messages = vec![
            json!({"role": "system", "content": "SYS"}),
            json!({"role": "user", "content": "question"}),
        ];
        assert!(inert.compress(messages, "auto", 1_000_000, None).is_none());
    }

    #[tokio::test]
    async fn streamless_run_accepts_dyn_compaction_engine() {
        let engine: &dyn CompactionEngine = &NoCompaction;
        let client = FakeStreamClient::new(vec![], "ok");
        let mut messages = vec![Message::text("system", "SYS"), Message::text("user", "go")];
        let outcome = run_with_engine(&client, "m", &registry(), &mut messages, 2, engine)
            .await
            .expect("turn completed");
        assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
        assert_eq!(final_answer(&messages), Some("ok"));
    }

    #[test]
    fn llm_error_never_fabricates_a_summary() {
        let engine = llm_compaction_or_default(
            Some(Box::new(|_| Err("provider down".to_string()))),
            Some(Box::new(|messages: &[Value]| messages.len())),
            thresholds(),
        );
        let mut messages = vec![json!({"role": "system", "content": "SYS KEEP-ME"})];
        for i in 0..10 {
            messages.push(json!({
                "role": if i % 2 == 0 { "user" } else { "assistant" },
                "content": format!("turn {i}"),
            }));
        }
        let compacted = engine.compress(messages.clone(), "auto", 150_000, None);
        assert!(compacted.is_none());
        let blob: String = messages
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(!blob.contains(CHECKPOINT_MARKER));
    }
}
