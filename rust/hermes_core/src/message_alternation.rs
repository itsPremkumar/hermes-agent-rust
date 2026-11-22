//! Pure strict-role-alternation / tool-round validation and message-metadata sanitation (F4).
//!
//! The CPU-bound, no-I/O subset of the message-flow invariants in `agent/AGENTS.md`
//! § Message-flow invariants. Every fact is injected: no filesystem, environment, clock,
//! config, network, lock, agent or DB read, no LLM call.
//!
//! # What is ported (with source citations)
//!
//! There is no Python function literally named `validate_alternation`, `pair_tool_results`,
//! `is_legal_steer_injection` or `sanitize_metadata`. Each is a pure composition of the REAL
//! helpers below, inlined with the same rules rather than inventing a new rule:
//!
//! * [`validate_alternation`] — the pass rules of
//!   `session_rules/turns.py:1193-1216` (`_merge_consecutive_assistants`),
//!   `:1304-1352` (`_merge_consecutive_users`), `:1219-1261` (`_drop_stray_tool_results`),
//!   `:1264-1301` (`_prune_unanswered_tool_calls`), orchestrated by `repair_message_sequence`
//!   (`:1403`); the user/steer same-role rule also follows
//!   `agent/moa_alternation.py:32-50` (`merge_same_role_messages`). `system`/unknown rows are
//!   skipped exactly as `agent/message_sanitization.py:834-846` (`_anthropic_thinking_fate`)
//!   skips them.
//! * [`pair_tool_results`] — the positional pairing of
//!   `agent/agent_runtime_helpers.py:2463-2534` (`_pair_tool_calls_positionally`), the global
//!   orphan view of `:2331-2354` (`_classify_tool_call_orphans`), the per-assistant check of
//!   `agent/message_sanitization.py:809-822` (`_orphaned_tool_calls`) and the effective id rule
//!   of `session_rules/turns.py:895-903` (`coalesce_tool_call_id`).
//! * [`is_legal_steer_injection`] — `agent/turn_iteration_prep.py:284-295`
//!   (`_inject_steer_after_newest_tool_result`) plus `agent/prompt_builder.py:578-592`
//!   (`format_steer_marker`, `steer_user_row`, `STEER_DISPLAY_KIND`): a standalone user row after
//!   a tool run is the ONLY legal synthetic user (the `/steer` exception).
//! * [`sanitize_metadata`] — `agent/message_metadata.py:183-187` (`without_persistence_fields`),
//!   `:69-71` (`data_use_requirement`), `:150-158` (`stamped_reasoning_tokens`),
//!   `:103-105`/`:87-95` (`typed_ask_text`, `withheld_prompt`),
//!   `session_rules/turns.py:233-237` (`_display_metadata_str`),
//!   `agent/message_sanitization.py:49-59` (`coerce_tool_name`), `:338-348`
//!   (`normalize_finish_reason`) and `:34-40` (`_sanitize_surrogates`).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * The full alias expansion of `tool_call_id_variants` / `tool_result_id_variants`
//!   (`response_item_id` and sibling aliases) is reduced to `coalesce_tool_call_id`'s primary
//!   key (split on `|`). Fixture ids stay in that supported subset.
//! * `codex_interim` exemptions of the consecutive-assistant merge need a finish_reason fact
//!   the injected model does not carry; those rows are treated as ordinary assistants.
//! * Surrogate repair is a no-op for valid Rust `String` (U+D800..DFFF cannot exist in UTF-8),
//!   so `content_surrogates_repaired` is always false — mirrors the note in
//!   `prompt_cache_boundary.rs` about `errors="replace"`.
//! * No in-place mutation: the Python helpers edit dicts and pop markers; here every result is
//!   a fresh value. Stripping keys is reported, not applied to a caller-owned object.

use std::collections::BTreeSet;

use serde_json::Value;

/// OpenAI-format role literals (`agent/AGENTS.md:48`). Unknown roles are skipped by the
/// alternation walk, matching `_anthropic_thinking_fate` (`message_sanitization.py:834-846`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
    Unknown,
}

impl MessageRole {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "system" => Self::System,
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "tool" => Self::Tool,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
            Self::Unknown => "unknown",
        }
    }
}

/// One injected message fact: the fields the real alternation/pairing helpers actually read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageFact {
    pub role: MessageRole,
    /// `role=tool`: the coalesced `tool_call_id` answering an assistant call.
    pub call_id: Option<String>,
    /// `role=assistant`: the effective pairing ids of the declared `tool_calls`, in order.
    pub tool_calls: Vec<String>,
    /// A `/steer` user row (`display_kind == "steer"`), the only synthetic-user exception.
    pub is_steer: bool,
}

impl MessageFact {
    pub fn from_value(value: &Value) -> Option<Self> {
        let role = MessageRole::parse(value.get("role")?.as_str()?);
        let call_id = value
            .get("call_id")
            .and_then(Value::as_str)
            .and_then(pairing_key);
        let tool_calls = value
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|calls| {
                calls
                    .iter()
                    .filter_map(|tc| match tc {
                        Value::String(text) => pairing_key(text),
                        Value::Object(_) => pairing_key(
                            tc.get("call_id")
                                .and_then(Value::as_str)
                                .or_else(|| tc.get("id").and_then(Value::as_str))
                                .unwrap_or(""),
                        ),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let is_steer = value
            .get("is_steer")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| value.get("display_kind").and_then(Value::as_str) == Some("steer"));
        Some(Self {
            role,
            call_id,
            tool_calls,
            is_steer,
        })
    }
}

/// `coalesce_tool_call_id` (`session_rules/turns.py:895-903`): the authoritative pairing half of
/// an id. Composite Responses ids (`call_x|fc_y`) collide on the part before `|`.
pub fn pairing_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let primary = trimmed.split('|').next().unwrap_or(trimmed).trim();
    Some(if primary.is_empty() {
        trimmed.to_string()
    } else {
        primary.to_string()
    })
}

/// Violation codes, named after the Python passes that own each rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolationCode {
    /// `_merge_consecutive_users` — two non-steer user rows in a row.
    ConsecutiveUser,
    /// `_merge_consecutive_assistants` — two assistant rows in a row.
    ConsecutiveAssistant,
    /// `_drop_stray_tool_results` — a tool result with no open assistant call run.
    OrphanToolResult,
    /// `_prune_unanswered_tool_calls` — a declared call with no result in its run.
    UnansweredToolCall,
    /// Strict-alternation invariant — a synthetic user row outside `assistant -> tool -> user`.
    SyntheticUserMidLoop,
}

impl ViolationCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConsecutiveUser => "consecutive_user",
            Self::ConsecutiveAssistant => "consecutive_assistant",
            Self::OrphanToolResult => "orphan_tool_result",
            Self::UnansweredToolCall => "unanswered_tool_call",
            Self::SyntheticUserMidLoop => "synthetic_user_mid_loop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub code: ViolationCode,
    /// Index of the offending row (the declaring assistant for `UnansweredToolCall`).
    pub index: usize,
}

fn flush_unanswered(
    out: &mut Vec<Violation>,
    declared: &[String],
    answered: &BTreeSet<String>,
    at: usize,
) {
    for _id in declared.iter().filter(|id| !answered.contains(*id)) {
        out.push(Violation {
            code: ViolationCode::UnansweredToolCall,
            index: at,
        });
    }
}

/// Pure strict-alternation validation. Returns violation codes in `(index, code)` order; one
/// `UnansweredToolCall` is emitted per undeclared result, mirroring the per-call stub pass of
/// `_pair_tool_calls_positionally` (`agent_runtime_helpers.py:2488-2498`).
pub fn validate_alternation(messages: &[MessageFact]) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut roles_before: Vec<MessageRole> = Vec::new();
    let mut prev: Option<MessageRole> = None;
    let mut prev_was_steer = false;
    let mut declared: Vec<String> = Vec::new();
    let mut answered: BTreeSet<String> = BTreeSet::new();
    let mut declared_at = 0usize;

    for (index, message) in messages.iter().enumerate() {
        match message.role {
            MessageRole::System | MessageRole::Unknown => continue,
            MessageRole::Assistant => {
                flush_unanswered(&mut out, &declared, &answered, declared_at);
                declared.clear();
                answered.clear();
                if prev == Some(MessageRole::Assistant) {
                    out.push(Violation {
                        code: ViolationCode::ConsecutiveAssistant,
                        index,
                    });
                }
                for call in &message.tool_calls {
                    if !declared.contains(call) {
                        declared.push(call.to_string());
                    }
                }
                declared_at = index;
                prev = Some(MessageRole::Assistant);
                prev_was_steer = false;
                roles_before.push(MessageRole::Assistant);
            }
            MessageRole::Tool => {
                let known = message
                    .call_id
                    .as_ref()
                    .map(|id| declared.contains(id))
                    .unwrap_or(false);
                if known {
                    if let Some(id) = message.call_id.as_ref() {
                        answered.insert(id.to_string());
                    }
                } else {
                    out.push(Violation {
                        code: ViolationCode::OrphanToolResult,
                        index,
                    });
                }
                prev = Some(MessageRole::Tool);
                prev_was_steer = false;
                roles_before.push(MessageRole::Tool);
            }
            MessageRole::User => {
                flush_unanswered(&mut out, &declared, &answered, declared_at);
                declared.clear();
                answered.clear();
                if message.is_steer {
                    if !is_legal_steer_injection(&roles_before) {
                        out.push(Violation {
                            code: ViolationCode::SyntheticUserMidLoop,
                            index,
                        });
                    }
                } else if prev == Some(MessageRole::User) && !prev_was_steer {
                    out.push(Violation {
                        code: ViolationCode::ConsecutiveUser,
                        index,
                    });
                }
                prev = Some(MessageRole::User);
                prev_was_steer = message.is_steer;
                roles_before.push(MessageRole::User);
            }
        }
    }
    flush_unanswered(&mut out, &declared, &answered, declared_at);
    out.sort_by(|a, b| (a.index, a.code.as_str()).cmp(&(b.index, b.code.as_str())));
    out
}

/// The sole synthetic-user exception (`agent/AGENTS.md:64-68`): a standalone user row after an
/// `assistant(tool_calls) -> tool` run. `prev_roles` are the significant roles before the steer;
/// the trailing contiguous tool run must be preceded by an assistant. With no tool row the steer
/// is rejected (and the real helper re-queues it for later delivery).
pub fn is_legal_steer_injection(prev_roles: &[MessageRole]) -> bool {
    let trailing_tools = prev_roles
        .iter()
        .rev()
        .take_while(|role| **role == MessageRole::Tool)
        .count();
    if trailing_tools == 0 || trailing_tools == prev_roles.len() {
        return false;
    }
    matches!(
        prev_roles.get(prev_roles.len() - trailing_tools - 1),
        Some(MessageRole::Assistant)
    )
}

/// Positional tool-call/tool-result pairing over injected facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolPairing {
    /// `(effective call id, index of the answering tool row)`, in message order.
    pub paired: Vec<(String, usize)>,
    /// Indices of tool rows answering no open call (`_drop_stray_tool_results`).
    pub orphan_results: Vec<usize>,
    /// Declared call ids never answered in their run (`_prune_unanswered_tool_calls`).
    pub missing_calls: Vec<String>,
}

fn record_missing(pairing: &mut ToolPairing, declared: &[String], consumed: &BTreeSet<String>) {
    for id in declared.iter().filter(|id| !consumed.contains(*id)) {
        pairing.missing_calls.push(id.to_string());
    }
}

/// Pair declared calls to the tool rows immediately following them, mirroring the strict
/// positional rule of `_pair_tool_calls_positionally` (`agent_runtime_helpers.py:2463-2534`).
pub fn pair_tool_results(messages: &[MessageFact]) -> ToolPairing {
    let mut pairing = ToolPairing::default();
    let mut declared: Vec<String> = Vec::new();
    let mut consumed: BTreeSet<String> = BTreeSet::new();

    for (index, message) in messages.iter().enumerate() {
        match message.role {
            MessageRole::System | MessageRole::Unknown => continue,
            MessageRole::Assistant => {
                record_missing(&mut pairing, &declared, &consumed);
                declared.clear();
                consumed.clear();
                for call in &message.tool_calls {
                    if !declared.contains(call) {
                        declared.push(call.to_string());
                    }
                }
            }
            MessageRole::Tool => {
                let matched = message
                    .call_id
                    .as_ref()
                    .filter(|id| declared.contains(id) && !consumed.contains(*id));
                match matched {
                    Some(id) => {
                        consumed.insert(id.to_string());
                        pairing.paired.push((id.to_string(), index));
                    }
                    None => pairing.orphan_results.push(index),
                }
            }
            MessageRole::User => {
                record_missing(&mut pairing, &declared, &consumed);
                declared.clear();
                consumed.clear();
            }
        }
    }
    record_missing(&mut pairing, &declared, &consumed);
    pairing
}

/// `message_metadata.py:48-56` — persistence-only keys stripped from every wire copy by
/// `without_persistence_fields`. Sorted for deterministic fixture replay.
pub const PERSISTENCE_ONLY_FIELDS: [&str; 16] = [
    "_absorbed_message_uids",
    "_canonical_row",
    "_db_row_snapshot",
    "_merged_durable_rows",
    "_merged_turn_prefix",
    "_restored_from_store",
    "_retired_durable_rows",
    "_row_id",
    "_submit_row_session_id",
    "_tool_call_uid",
    "_tool_call_uids",
    "_unnamed_durable_rows",
    "display_kind",
    "display_metadata",
    "message_uid",
    "timestamp",
];

/// `coerce_tool_name` (`message_sanitization.py:49-59`) — replayed names must match
/// `^[A-Za-z0-9_-]{1,64}$`; invalid runs collapse to `_`, then the result is trimmed/truncated.
pub fn coerce_tool_name(name: Option<&str>) -> String {
    const FALLBACK: &str = "invalid_tool_call";
    let Some(raw) = name else {
        return FALLBACK.to_string();
    };
    let bytes = raw.as_bytes();
    if (1..=64).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return raw.to_string();
    }

    let mut mapped = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            mapped.push(ch);
        } else {
            mapped.push('_');
        }
    }
    let mut collapsed = String::new();
    let mut previous_underscore = false;
    for ch in mapped.chars() {
        if ch == '_' {
            if !previous_underscore {
                collapsed.push('_');
            }
            previous_underscore = true;
        } else {
            collapsed.push(ch);
            previous_underscore = false;
        }
    }
    let coerced: String = collapsed.trim_matches('_').chars().take(64).collect();
    if coerced.is_empty() {
        FALLBACK.to_string()
    } else {
        coerced
    }
}

/// `normalize_finish_reason` (`message_sanitization.py:338-348`) — fold wire aliases to the
/// lowercase OpenAI contract value; non-strings/empty pass through (here: `None`).
pub fn normalize_finish_reason(raw: Option<&str>) -> Option<String> {
    let value = raw?;
    if value.is_empty() {
        return Some(String::new());
    }
    let lowered = value.to_lowercase();
    Some(match lowered.as_str() {
        "max_tokens" => "length".to_string(),
        "end" => "stop".to_string(),
        "function_call" => "tool_calls".to_string(),
        _ => lowered,
    })
}

/// Pure metadata extraction plus sanitization over one injected raw message dict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedMetadata {
    /// Sorted persistence-only keys present on the row (`without_persistence_fields`).
    pub stripped_keys: Vec<String>,
    /// Remaining top-level keys, sorted.
    pub remaining_keys: Vec<String>,
    /// True when a shallow copy would be needed (`!stripped_keys.is_empty()`).
    pub needed_copy: bool,
    /// Top-level `display_kind`, extracted before the strip (e.g. `"steer"`).
    pub display_kind: Option<String>,
    /// `display_metadata.typed_ask` when it is a string (`typed_ask_text`).
    pub typed_ask: Option<String>,
    /// Whether `display_metadata.withheld_prompt` is a string (`withheld_prompt_text`).
    pub withheld_prompt_present: bool,
    /// Sorted, deduplicated top-level `data_use` requirements (`data_use_requirement`).
    pub data_use: Vec<String>,
    /// Positive request/row reasoning-token stamp, else 0 (`stamped_reasoning_tokens`).
    pub reasoning_tokens: i64,
    /// Coerced replay names for each `tool_calls[i].function.name`, in order.
    pub coerced_tool_names: Vec<String>,
    /// Normalized top-level `finish_reason`.
    pub normalized_finish_reason: Option<String>,
    /// Always false: valid UTF-8 cannot contain the lone surrogates U+D800..DFFF.
    pub content_surrogates_repaired: bool,
}

fn positive_int(value: Option<&Value>) -> i64 {
    value
        .and_then(Value::as_i64)
        .filter(|number| *number > 0)
        .unwrap_or(0)
}

pub fn sanitize_metadata(message: &Value) -> SanitizedMetadata {
    let mut stripped_keys = Vec::new();
    let mut remaining_keys = Vec::new();
    if let Some(object) = message.as_object() {
        for key in object.keys() {
            if PERSISTENCE_ONLY_FIELDS.contains(&key.as_str()) {
                stripped_keys.push(key.clone());
            } else {
                remaining_keys.push(key.clone());
            }
        }
    }
    stripped_keys.sort();
    remaining_keys.sort();

    let display = message.get("display_metadata").and_then(Value::as_object);
    let display_kind = message
        .get("display_kind")
        .and_then(Value::as_str)
        .map(str::to_string);
    let typed_ask = display
        .and_then(|meta| meta.get("typed_ask"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let withheld_prompt_present = display
        .and_then(|meta| meta.get("withheld_prompt"))
        .and_then(Value::as_str)
        .is_some();
    let mut data_use: Vec<String> = message
        .get("data_use")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    data_use.sort();
    data_use.dedup();

    let reasoning_tokens = {
        let request = positive_int(message.get("_replayed_reasoning_tokens"));
        if request > 0 {
            request
        } else {
            positive_int(display.and_then(|meta| meta.get("reasoning_tokens")))
        }
    };

    let coerced_tool_names: Vec<String> = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|calls| {
            calls
                .iter()
                .filter_map(|call| {
                    call.get("function")
                        .and_then(|function| function.get("name"))
                        .and_then(Value::as_str)
                })
                .map(|name| coerce_tool_name(Some(name)))
                .collect()
        })
        .unwrap_or_default();

    SanitizedMetadata {
        needed_copy: !stripped_keys.is_empty(),
        stripped_keys,
        remaining_keys,
        display_kind,
        typed_ask,
        withheld_prompt_present,
        data_use,
        reasoning_tokens,
        coerced_tool_names,
        normalized_finish_reason: normalize_finish_reason(
            message.get("finish_reason").and_then(Value::as_str),
        ),
        content_surrogates_repaired: false,
    }
}
