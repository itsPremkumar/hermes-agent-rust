//! Pure context-compression *planning* over injected facts — the no-LLM subset
//! of `agent/context_compressor.py` (F4-Context). This module decides WHAT to
//! keep and WHERE to cut; it never generates a summary, never calls a model and
//! never touches the live loop or prompt cache.
//!
//! # Purity contract
//!
//! Every price and message flag is an injected argument — there is no filesystem,
//! environment, clock, config or network read. [`tail_protection_span`],
//! [`select_compression_boundary`] and [`prune_old_tool_results`] are byte-for-byte
//! ports of the cited Python helpers with the per-row token pricer replaced by
//! [`CompressionMessage::token_estimate`]. Deterministic inputs give deterministic
//! outputs; the parity fixtures record those outputs from the pinned Python
//! counterparts (`migration/gen_compression_plan_fixtures.py`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * No summary generation (the `auxiliary` compression LLM) and no live-loop /
//!   cache-break integration. Compression remains the sole sanctioned cache
//!   break in the Python agent; this module only plans the cut.
//! * Token prices are injected, not computed (no model config, thinking charge,
//!   native-anthropic pricer or image-token provider).
//! * No image retirement, pressure demotion or skill-view guard passes — those
//!   need wire content, a context window and a model config.

use std::collections::HashSet;
use std::ops::Range;

/// `agent/context_compressor.py::_MAX_TAIL_MESSAGE_FLOOR` (line 1068).
pub const MAX_TAIL_MESSAGE_FLOOR: usize = 8;
/// `agent/context_compressor.py::_PRUNE_MIN_CHARS` (line 779).
pub const PRUNE_MIN_CHARS: usize = 200;

/// OpenAI message roles used by the compression walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

impl MessageRole {
    /// The exact wire string used in Python (`msg.get("role")`).
    pub fn as_str(self) -> &'static str {
        match self {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        }
    }

    /// Parse a role string; unknown values fall back to `System` (the Python
    /// helpers only special-case "user"/"assistant"/"tool").
    pub fn parse(value: &str) -> Self {
        match value {
            "user" => MessageRole::User,
            "assistant" => MessageRole::Assistant,
            "tool" => MessageRole::Tool,
            _ => MessageRole::System,
        }
    }
}

/// One message reduced to the facts the pure planner needs. All fields are
/// injected by the caller; `is_tool_result` is the injected equivalent of the
/// Python `msg.get("role") == "tool"` check (set equal in normal transcripts,
/// overridable for assistant rows carrying a tool-result envelope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressionMessage {
    /// Stable identity, emitted verbatim (never synthesized here).
    pub id: String,
    pub role: MessageRole,
    /// Injected token price — the walk's `price(i)`.
    pub token_estimate: usize,
    /// Whether this row is a tool result (pass 1 / pass 2 pruning candidate).
    pub is_tool_result: bool,
    /// Assistant row carrying `tool_calls` (backward tool-group alignment).
    pub is_tool_call: bool,
    /// Character length of the tool-result body, for `_PRUNE_MIN_CHARS`.
    pub content_chars: usize,
    /// Injected duplicate key for byte-identical tool outputs (pass 1 dedup).
    pub dedup_key: Option<String>,
}

impl CompressionMessage {
    /// Build from a fixture/injected JSON value without panicking.
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        let role = MessageRole::parse(value.get("role")?.as_str()?);
        let token_estimate = usize::try_from(value.get("token_estimate")?.as_u64()?).ok()?;
        let is_tool_result = value.get("is_tool_result")?.as_bool()?;
        let is_tool_call = value.get("is_tool_call")?.as_bool()?;
        let content_chars = usize::try_from(value.get("content_chars")?.as_u64()?).ok()?;
        let dedup_key = value
            .get("dedup_key")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        Some(Self {
            id,
            role,
            token_estimate,
            is_tool_result,
            is_tool_call,
            content_chars,
            dedup_key,
        })
    }
}

/// Injected tunables for [`prune_old_tool_results`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrunePolicy {
    /// `protect_tail_count` (protect_last_n; run_agent default is 20).
    pub protect_tail_count: usize,
    /// `_MAX_TAIL_MESSAGE_FLOOR` cap applied to the count floor.
    pub max_tail_message_floor: usize,
    /// `_PRUNE_MIN_CHARS` demotion threshold.
    pub min_prune_chars: usize,
}

impl Default for PrunePolicy {
    fn default() -> Self {
        Self {
            protect_tail_count: 20,
            max_tail_message_floor: MAX_TAIL_MESSAGE_FLOOR,
            min_prune_chars: PRUNE_MIN_CHARS,
        }
    }
}

impl PrunePolicy {
    /// Build from a fixture/injected JSON value, falling back to defaults per
    /// missing key. No panic on malformed input.
    pub fn from_value(value: &serde_json::Value) -> Self {
        let fallback = Self::default();
        let field = |name: &str| -> Option<usize> {
            value
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
        };
        Self {
            protect_tail_count: field("protect_tail_count").unwrap_or(fallback.protect_tail_count),
            max_tail_message_floor: field("max_tail_message_floor")
                .unwrap_or(fallback.max_tail_message_floor),
            min_prune_chars: field("min_prune_chars").unwrap_or(fallback.min_prune_chars),
        }
    }
}

/// Port of `context_compressor.py::_walk_tail_budget` (lines 3004-3022) with
/// `price(i)` injected as `messages[i].token_estimate`. Returns `(cut_idx,
/// accumulated)`; `cut_idx` is the first protected index.
fn walk_tail_budget(
    messages: &[CompressionMessage],
    head_end: usize,
    ceiling: usize,
    min_tail: usize,
    cut_at_break: bool,
) -> (usize, usize) {
    let n = messages.len();
    let mut accumulated = 0usize;
    let mut cut = n;
    for i in (head_end..n).rev() {
        let msg_tokens = messages[i].token_estimate;
        if accumulated.saturating_add(msg_tokens) > ceiling && (n - i) >= min_tail {
            return (if cut_at_break { i } else { cut }, accumulated);
        }
        accumulated = accumulated.saturating_add(msg_tokens);
        cut = i;
    }
    (cut, accumulated)
}

/// Port of `context_compressor.py::_prune_boundary` (lines 3034-3044): the
/// first index of the protected tail. A positive token budget beats the
/// (floored) message-count floor; `None`/zero uses the count floor only.
fn prune_boundary(
    messages: &[CompressionMessage],
    protect_tail_count: usize,
    protect_tail_tokens: Option<usize>,
    max_floor: usize,
) -> usize {
    let n = messages.len();
    match protect_tail_tokens {
        None | Some(0) => n.saturating_sub(protect_tail_count),
        Some(tokens) => {
            let min_protect = protect_tail_count.min(n).min(max_floor);
            let (boundary, _) = walk_tail_budget(messages, 0, tokens, min_protect, true);
            boundary.min(n - min_protect)
        }
    }
}

/// Port of `context_compressor.py::_align_boundary_forward` (lines 4218-4222):
/// push a cut forward past orphan tool results so a summary never starts on a
/// result whose parent assistant is on the other side of the cut.
fn align_boundary_forward(messages: &[CompressionMessage], idx: usize) -> usize {
    let mut i = idx;
    while i < messages.len() && messages[i].role == MessageRole::Tool {
        i += 1;
    }
    i
}

/// Port of `context_compressor.py::_align_boundary_backward` (lines 4224-4232):
/// pull a cut back before a parent assistant tool-call row so a tool group is
/// never split.
fn align_boundary_backward(messages: &[CompressionMessage], idx: usize) -> usize {
    let n = messages.len();
    if idx == 0 || idx >= n {
        return idx;
    }
    let check = (0..idx)
        .rev()
        .find(|&j| messages[j].role != MessageRole::Tool);
    match check {
        Some(c) if messages[c].role == MessageRole::Assistant && messages[c].is_tool_call => c,
        _ => idx,
    }
}

/// Which trailing messages must be kept verbatim: `start..len(messages)`.
///
/// This is `_prune_boundary` pinned to the capped count floor — with
/// `protect_tail_count >= MAX_TAIL_MESSAGE_FLOOR` the floor becomes
/// `min(len, floor)` — clamped into a valid `Range<usize>`. A positive
/// `protect_tokens` lets the token walk shrink the protected tail below the
/// floor when the newest rows are individually oversized.
pub fn tail_protection_span(
    messages: &[CompressionMessage],
    protect_tokens: usize,
) -> Range<usize> {
    let n = messages.len();
    let start = prune_boundary(
        messages,
        MAX_TAIL_MESSAGE_FLOOR,
        Some(protect_tokens),
        MAX_TAIL_MESSAGE_FLOOR,
    )
    .min(n);
    start..n
}

/// The earliest safe compress-start boundary, or `None` when there is no
/// non-empty compressible middle.
///
/// The protected tail from [`tail_protection_span`] is immutable. Inside the
/// prefix before it, `_walk_tail_budget` with `cut_at_break=False` and a zero
/// count floor picks the smallest whole-row cut whose newest slice fits
/// `target_tokens`. Backward + forward tool-loop alignment then guarantees the
/// cut neither splits a tool group nor starts on an orphan tool result.
///
/// The Python agent runs [`prune_old_tool_results`] before choosing boundaries;
/// this pure layer cannot rewrite bodies, so callers that want the pruned prices
/// must run that pass first and inject the reduced `token_estimate`s. With the
/// same injected price vector the boundary is computed in one deterministic
/// pass and never calls a model.
pub fn select_compression_boundary(
    messages: &[CompressionMessage],
    target_tokens: usize,
    protect_tokens: usize,
) -> Option<usize> {
    let tail_start = tail_protection_span(messages, protect_tokens).start;
    if tail_start == 0 {
        return None;
    }
    let (cut, _) = walk_tail_budget(&messages[..tail_start], 0, target_tokens, 0, false);
    let backward = align_boundary_backward(messages, cut);
    let boundary = align_boundary_forward(messages, backward);
    if boundary == 0 || boundary >= tail_start {
        return None;
    }
    Some(boundary.min(tail_start))
}

/// Keep flags (in message order) for the deterministic prune passes:
///
/// 1. `_dedupe_tool_results` (lines 3046-3062): keep the newest copy of an
///    identical tool output, mark older copies as pruned.
/// 2. `_demote_tool_result_at` (lines 3064-3093): mark long tool-result bodies
///    strictly before the prune boundary as pruned. Tool-call arguments and the
///    protected tail are never touched.
///
/// `budget` is `protect_tail_tokens` (`None`/`0` -> count-only floor). No model
/// call, no message rewriting — the caller decides how to render a pruned row.
pub fn prune_old_tool_results(
    messages: &[CompressionMessage],
    budget: Option<usize>,
    policy: PrunePolicy,
) -> Vec<bool> {
    let n = messages.len();
    let mut keep = vec![true; n];
    if n == 0 {
        return keep;
    }
    let boundary = prune_boundary(
        messages,
        policy.protect_tail_count,
        budget,
        policy.max_tail_message_floor,
    )
    .min(n);

    // Pass 1: newest duplicate wins (walk newest-first, record seen keys).
    let mut seen: HashSet<&str> = HashSet::new();
    for i in (0..n).rev() {
        let message = &messages[i];
        let is_duplicate = match message.dedup_key.as_deref() {
            Some(key) => {
                message.is_tool_result
                    && message.content_chars >= policy.min_prune_chars
                    && !seen.insert(key)
            }
            None => false,
        };
        if is_duplicate {
            keep[i] = false;
        }
    }

    // Pass 2: demote old, long tool-result bodies before the prune boundary.
    for (i, keep_flag) in keep.iter_mut().enumerate().take(boundary) {
        let message = &messages[i];
        if message.is_tool_result && message.content_chars > policy.min_prune_chars {
            *keep_flag = false;
        }
    }
    keep
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, role: MessageRole, tokens: usize) -> CompressionMessage {
        CompressionMessage {
            id: id.to_string(),
            role,
            token_estimate: tokens,
            is_tool_result: role == MessageRole::Tool,
            is_tool_call: false,
            content_chars: 0,
            dedup_key: None,
        }
    }

    #[test]
    fn empty_inputs_are_safe() {
        let messages: [CompressionMessage; 0] = [];
        assert_eq!(tail_protection_span(&messages, 40), 0..0);
        assert_eq!(select_compression_boundary(&messages, 20, 40), None);
        assert!(prune_old_tool_results(&messages, Some(40), PrunePolicy::default()).is_empty());
    }

    #[test]
    fn forward_alignment_skips_orphan_tool_result() {
        let mut messages = vec![
            msg("m0", MessageRole::User, 5),
            msg("m1", MessageRole::Tool, 5),
            msg("m2", MessageRole::Assistant, 5),
            msg("m3", MessageRole::User, 5),
        ];
        for i in 4..12 {
            messages.push(msg(&format!("m{i}"), MessageRole::User, 5));
        }
        assert_eq!(select_compression_boundary(&messages, 12, 40), Some(2));
    }

    #[test]
    fn backward_alignment_keeps_tool_group_whole() {
        let mut assistant = msg("m1", MessageRole::Assistant, 5);
        assistant.is_tool_call = true;
        let mut messages = vec![
            msg("m0", MessageRole::User, 5),
            assistant,
            msg("m2", MessageRole::Tool, 200),
            msg("m3", MessageRole::Tool, 200),
            msg("m4", MessageRole::Assistant, 5),
            msg("m5", MessageRole::User, 5),
        ];
        for i in 6..14 {
            messages.push(msg(&format!("m{i}"), MessageRole::User, 5));
        }
        assert_eq!(select_compression_boundary(&messages, 12, 40), Some(1));
    }

    #[test]
    fn dedup_and_demote_decisions_are_deterministic() {
        let tool = |id: &str, key: &str| CompressionMessage {
            content_chars: 500,
            dedup_key: Some(key.to_string()),
            ..msg(id, MessageRole::Tool, 100)
        };
        let messages = vec![
            msg("u0", MessageRole::User, 5),
            tool("t1", "SAME"),
            tool("t2", "SAME"),
            msg("u3", MessageRole::User, 5),
        ];
        let flags = prune_old_tool_results(&messages, Some(40), PrunePolicy::default());
        assert_eq!(flags, vec![true, false, true, true]);
    }

    #[test]
    fn role_strings_match_wire_format() {
        assert_eq!(MessageRole::System.as_str(), "system");
        assert_eq!(MessageRole::parse("tool"), MessageRole::Tool);
        assert_eq!(MessageRole::parse("other"), MessageRole::System);
    }
}
