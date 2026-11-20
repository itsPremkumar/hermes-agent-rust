//! F4-Loop phases A+C — byte-equal replay of the recorded turn-phase fixtures
//! (`migration/fixtures/turn_loop_phases.json`, pinned from the Python phase modules
//! with fake agent doubles; no network, no credentials).
//!
//! The contract-level event kinds are compared in order; the verbose console kinds
//! (`vprint`/`buffer_vprint`/`print`) are Python-log copy and are not part of the
//! replayed contract. `approx_tokens` after compression is re-estimated by the Python
//! rough message estimator (not ported — documented gap), so it is excluded from the
//! overflow-verdict comparison.

use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use hermes_backend::agent_loop::{
    CompactionEngine, EventSink, OverflowInput, PreflightGateInput, TruncationInput,
    boosted_output_cap, continuation_overlap_length, get_context_length_from_provider_error,
    is_output_cap_error, is_repetition_dominated, join_truncated_parts,
    parse_available_output_tokens_from_error, recover_from_overflow, recover_from_truncation,
    run_preflight_gate,
};
use hermes_backend::llm::{
    coerce_tool_name, drop_thinking_only_and_merge_users, estimate_tokens_rough,
    normalize_finish_reason, sanitize_api_messages, serialized_messages_bytes,
    tool_call_id_variants,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/turn_loop_phases.json");
    let text = fs::read_to_string(&path).expect("turn_loop_phases fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

/// Contract-level event kinds (see module doc).
const CONTRACT_KINDS: [&str; 11] = [
    "status",
    "diagnostic",
    "buffer_status",
    "buffer_diagnostic",
    "warn_overflow_blocked",
    "warn_uncompressed_overflow",
    "clear_overflow_warn",
    "compress_context",
    "persist",
    "flush",
    "cleanup",
];

fn contract_events(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|event| {
            if event.is_string() {
                return event.as_str() == Some("budget.refund");
            }
            event
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .is_some_and(|kind| CONTRACT_KINDS.contains(&kind))
        })
        .cloned()
        .collect()
}

#[derive(Default)]
struct RecorderSink {
    events: Vec<Value>,
}

impl EventSink for RecorderSink {
    fn event(&mut self, event: Value) {
        self.events.push(event);
    }
}

/// Duck-typed compressor/session service replayed from the recorded fixture input.
struct FixtureEngine {
    threshold: usize,
    context_length: Cell<usize>,
    should_compress: bool,
    defer_preflight: bool,
    cooldown: Option<u64>,
    info: Option<(bool, Option<String>)>,
    lock_skip: bool,
    transient: bool,
    timed_out: bool,
    compress_noop: bool,
    grow: Option<usize>,
    updates: Rc<Cell<Vec<Value>>>,
}

impl FixtureEngine {
    fn from_input(input: &Value, updates: Rc<Cell<Vec<Value>>>) -> Self {
        let info = input.get("should_compress_info").and_then(|v| {
            v.as_array().map(|pair| {
                (
                    pair.first().and_then(Value::as_bool).unwrap_or(false),
                    pair.get(1).and_then(Value::as_str).map(str::to_string),
                )
            })
        });
        Self {
            threshold: input["threshold_tokens"].as_u64().unwrap_or(0) as usize,
            context_length: Cell::new(input["context_length"].as_u64().unwrap_or(0) as usize),
            should_compress: input["should_compress"].as_bool().unwrap_or(false),
            defer_preflight: input["defer_preflight"].as_bool().unwrap_or(false),
            cooldown: input["cooldown"].as_u64(),
            info,
            lock_skip: input["lock_skip"].as_bool().unwrap_or(false),
            transient: input["transient_block"].as_bool().unwrap_or(false),
            timed_out: input["timed_out"].as_bool().unwrap_or(false),
            compress_noop: input["compress_noop"].as_bool().unwrap_or(false),
            grow: input["grow_window"].as_u64().map(|v| v as usize),
            updates,
        }
    }
}

/// The fake engine's compaction mirrors the generator's `shrink_middle` fake exactly:
/// keep the first and last rows, replace the middle ones with a summary row.
fn shrink_middle(messages: &[Value]) -> Vec<Value> {
    if messages.len() <= 2 {
        return messages.to_vec();
    }
    vec![
        messages[0].clone(),
        json!({"role": "user", "content": "[compacted summary]"}),
        messages[messages.len() - 1].clone(),
    ]
}

impl CompactionEngine for FixtureEngine {
    fn threshold_tokens(&self) -> usize {
        self.threshold
    }
    fn context_length(&self) -> usize {
        self.context_length.get()
    }
    fn should_compress(&self, _request_tokens: usize) -> bool {
        self.should_compress
    }
    fn should_compress_info(&self, _request_tokens: usize) -> Option<(bool, Option<String>)> {
        self.info.clone()
    }
    fn defer_preflight(&self, _request_tokens: usize) -> bool {
        self.defer_preflight
    }
    fn active_cooldown(&self) -> Option<u64> {
        self.cooldown
    }
    fn compress(
        &self,
        messages: Vec<Value>,
        _trigger: &str,
        _approx_tokens: usize,
        _overflow_reason: Option<&str>,
    ) -> Option<Vec<Value>> {
        if self.compress_noop {
            return None;
        }
        Some(shrink_middle(&messages))
    }
    fn compression_timed_out(&self) -> bool {
        self.timed_out
    }
    fn lock_skip_active(&self) -> bool {
        self.lock_skip
    }
    fn transient_block_active(&self) -> bool {
        self.transient
    }
    fn grow_window(&self, _request_tokens: usize) -> Option<usize> {
        self.grow
    }
    fn update_context_length(&self, new_length: usize) {
        self.context_length.set(new_length);
        let mut updates = self.updates.take();
        updates.push(json!({"context_length": new_length}));
        self.updates.set(updates);
    }
}

fn recorded_updates(updates: &Rc<Cell<Vec<Value>>>) -> Vec<Value> {
    updates.take()
}

// ── sanitize chain ─────────────────────────────────────────────────────────────────────────

#[test]
fn sanitize_chain_matches_python() {
    for case in fixture()["sanitize"].as_array().expect("array") {
        let mut messages: Vec<Value> = serde_json::from_value(case["input"].clone()).expect("rows");
        sanitize_api_messages(&mut messages);
        assert_eq!(
            json!(messages),
            case["output"],
            "sanitize case `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            serialized_messages_bytes(&messages),
            case["output_bytes"].as_u64().unwrap_or(0) as usize,
            "sanitize bytes `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

#[test]
fn thinking_drop_matches_python() {
    for case in fixture()["thinking_drop"].as_array().expect("array") {
        let mut messages: Vec<Value> = serde_json::from_value(case["input"].clone()).expect("rows");
        let marker = case["drop_nudge_marker"].as_str();
        drop_thinking_only_and_merge_users(&mut messages, marker);
        assert_eq!(
            json!(messages),
            case["output"],
            "drop/merge case `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

#[test]
fn canonicalize_stage_matches_python() {
    // The load-bearing send-path order recorded for the deterministic subset:
    // whitespace strip → tool-call JSON canonicalization (with repair fallback) →
    // surrogate sanitize (a no-op on valid UTF-8).
    for case in fixture()["canonicalize"].as_array().expect("array") {
        let input: Vec<Value> = serde_json::from_value(case["input"].clone()).expect("rows");
        let mut output: Vec<Value> = Vec::with_capacity(input.len());
        for msg in &input {
            let mut msg = msg.clone();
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
            if let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) {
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
                    let canonical =
                        match hermes_backend::llm::canonicalize_tool_call_arguments(&args) {
                            Some(canonical) => canonical,
                            None => hermes_backend::llm::repair_tool_call_arguments(&args, &name),
                        };
                    if let Some(map) = function.as_object_mut() {
                        map.insert("arguments".to_string(), Value::String(canonical));
                    }
                }
            }
            output.push(msg);
        }
        assert_eq!(
            json!(output),
            case["output"],
            "canonicalize case `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            serialized_messages_bytes(&output),
            case["output_bytes"].as_u64().unwrap_or(0) as usize,
            "canonicalize bytes `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

#[test]
fn text_token_estimate_matches_python() {
    for case in fixture()["estimate"].as_array().expect("array") {
        assert_eq!(
            estimate_tokens_rough(case["text"].as_str().unwrap_or("")),
            case["tokens"].as_u64().unwrap_or(0) as usize,
            "estimate case `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

// ── preflight gate ─────────────────────────────────────────────────────────────────────────

#[test]
fn preflight_gate_verdicts_match_python() {
    for case in fixture()["preflight_gate"].as_array().expect("array") {
        let input: PreflightGateInput =
            serde_json::from_value(case["input"].clone()).expect("preflight input");
        let updates = Rc::new(Cell::new(Vec::new()));
        let engine = FixtureEngine::from_input(&case["input"], Rc::clone(&updates));
        let mut sink = RecorderSink::default();
        // The gate only measures/compacts the list; the recorded verdict carries the
        // resulting length, so representative rows mirror the recorded messages_len.
        let messages: Vec<Value> = (0..input.messages_len)
            .map(|idx| {
                json!({"role": if idx == 0 { "system" } else { "user" }, "content": format!("row {idx}")})
            })
            .collect();
        let verdict = run_preflight_gate(&input, messages, &engine, &mut sink);
        assert_eq!(
            serde_json::to_value(&verdict).expect("serializable"),
            case["verdict"],
            "preflight case `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            contract_events(&sink.events),
            contract_events(case["events"].as_array().expect("events")),
            "preflight events `{}`",
            case["name"].as_str().unwrap_or("")
        );
        // Recorded compressor.update_model calls: context_length sequence.
        let expected: Vec<Value> = case["compressor_updates"]
            .as_array()
            .expect("updates")
            .iter()
            .map(|u| json!({"context_length": u["context_length"]}))
            .collect();
        assert_eq!(
            recorded_updates(&updates),
            expected,
            "preflight compressor updates `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

// ── overflow classification ────────────────────────────────────────────────────────────────

#[test]
fn overflow_parsers_match_python() {
    for case in fixture()["overflow_classify"].as_array().expect("array") {
        let message = case["input"]["message"].as_str().expect("message");
        let status = case["input"]["status"].as_i64();
        let lower = message.to_lowercase();
        let parsed = &case["parsed"];
        // The phase's own contract: which payloads are overflow vs not. Non-overflow
        // reasons (rate_limit, auth, server_error) must classify as None here — the
        // full classifier stays Python-owned (`agent/error_classifier.py`).
        let expected_reason = match case["classified"]["reason"].as_str().unwrap_or("") {
            "payload_too_large" => Some("payload_too_large"),
            "context_overflow" => Some("context_overflow"),
            _ => None,
        };
        assert_eq!(
            hermes_backend::agent_loop::overflow_reason_for(status, message),
            expected_reason,
            "overflow classification `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            parse_available_output_tokens_from_error(&lower).map(|v| v as i64),
            parsed["available_output_tokens"].as_i64(),
            "available output tokens `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            get_context_length_from_provider_error(message, 200_000).map(|v| v as i64),
            parsed["context_limit_vs_200k"].as_i64(),
            "context limit vs 200k `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            get_context_length_from_provider_error(message, 65_536).map(|v| v as i64),
            parsed["context_limit_vs_64k"].as_i64(),
            "context limit vs 64k `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            is_output_cap_error(&lower),
            parsed["is_output_cap"].as_bool().unwrap_or(false),
            "is_output_cap `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

// ── overflow recovery ladder ───────────────────────────────────────────────────────────────

#[test]
fn overflow_ladder_verdicts_match_python() {
    for case in fixture()["overflow_ladder"].as_array().expect("array") {
        let mut input: OverflowInput =
            serde_json::from_value(case["input"].clone()).expect("overflow input");
        input.approx_tokens = case["input"]["approx_tokens"].as_u64().unwrap_or(0) as usize;
        let updates = Rc::new(Cell::new(Vec::new()));
        let engine = FixtureEngine::from_input(&case["input"], Rc::clone(&updates));
        let mut sink = RecorderSink::default();
        let verdict = recover_from_overflow(&input, &engine, &mut sink);

        let mut actual = serde_json::to_value(&verdict).expect("serializable");
        if let Some(map) = actual.as_object_mut() {
            map.remove("approx_tokens");
            map.remove("ephemeral_max_output_tokens");
            map.remove("compressor_context_length");
            map.remove("saved_context_length");
        }
        let mut expected = case["verdict"].clone();
        if let Some(map) = expected.as_object_mut() {
            map.remove("approx_tokens");
        }
        assert_eq!(
            actual,
            expected,
            "overflow verdict `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            contract_events(&sink.events),
            contract_events(case["events"].as_array().expect("events")),
            "overflow events `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            verdict.ephemeral_max_output_tokens,
            case["ephemeral_max_output_tokens"]
                .as_u64()
                .map(|v| v as usize),
            "overflow ephemeral cap `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            verdict.compressor_context_length,
            case["compressor_context_length"].as_u64().unwrap_or(0) as usize,
            "overflow compressor ctx `{}`",
            case["name"].as_str().unwrap_or("")
        );
        let expected_saved = case["saved_context_lengths"]
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row["length"].as_u64())
            .map(|v| v as usize);
        assert_eq!(
            verdict.saved_context_length,
            expected_saved,
            "overflow saved ctx `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

// ── truncation ladder ──────────────────────────────────────────────────────────────────────

#[test]
fn truncation_ladder_verdicts_match_python() {
    for case in fixture()["truncation_ladder"].as_array().expect("array") {
        let input: TruncationInput =
            serde_json::from_value(case["input"].clone()).expect("truncation input");
        let mut sink = RecorderSink::default();
        let verdict = recover_from_truncation(&input, &mut sink);

        let actual = serde_json::to_value(&verdict).expect("serializable");
        let expected = &case["verdict"];
        // messages are skipped in the verdict serialization (they are carried for the
        // loop); compare them separately, byte-exact. The ephemeral fields are
        // recorded at case level, not inside the verdict.
        let mut actual_meta = actual.clone();
        if let Some(map) = actual_meta.as_object_mut() {
            map.remove("ephemeral_max_output_tokens");
            map.remove("ephemeral_reasoning_off");
        }
        let mut expected_meta = expected.clone();
        if let Some(map) = expected_meta.as_object_mut() {
            map.remove("messages");
        }
        assert_eq!(
            actual_meta,
            expected_meta,
            "truncation verdict `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            json!(verdict.messages),
            expected["messages"],
            "truncation messages `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            contract_events(&sink.events),
            contract_events(case["events"].as_array().expect("events")),
            "truncation events `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            verdict.ephemeral_max_output_tokens,
            case["ephemeral_max_output_tokens"]
                .as_u64()
                .map(|v| v as usize),
            "truncation ephemeral cap `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            verdict.ephemeral_reasoning_off,
            case["ephemeral_reasoning_off"].as_bool().unwrap_or(false),
            "truncation reasoning off `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

// ── primitives ─────────────────────────────────────────────────────────────────────────────

#[test]
fn boosted_output_cap_matches_python() {
    for case in fixture()["primitives"]["boosted_output_cap"]
        .as_array()
        .expect("array")
    {
        let requested = case["requested_cap"].as_u64().map(|v| v as usize);
        let base = case["base"].as_u64().map(|v| v as usize);
        let max_tokens = case["max_tokens"].as_u64().unwrap_or(0) as usize;
        let limit = case["model_output_limit"].as_u64().map(|v| v as usize);
        let n = case["n"].as_i64().unwrap_or(1);
        assert_eq!(
            boosted_output_cap(requested, n, base, max_tokens, limit),
            case["result"].as_u64().unwrap_or(0) as usize,
            "boost case requested={requested:?} n={n} base={base:?}"
        );
    }
}

#[test]
fn repetition_guard_matches_python() {
    for case in fixture()["primitives"]["repetition"]
        .as_array()
        .expect("array")
    {
        assert_eq!(
            is_repetition_dominated(case["text"].as_str().unwrap_or("")),
            case["dominated"].as_bool().unwrap_or(false),
            "repetition case `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

#[test]
fn join_parts_matches_python() {
    for case in fixture()["primitives"]["join_parts"]
        .as_array()
        .expect("array")
    {
        let parts: Vec<(String, bool)> = case["parts"]
            .as_array()
            .expect("parts")
            .iter()
            .map(|pair| {
                let pair = pair.as_array().expect("pair array");
                (
                    pair.first()
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    pair.get(1).and_then(Value::as_bool).unwrap_or(false),
                )
            })
            .collect();
        assert_eq!(
            join_truncated_parts(&parts),
            case["joined"].as_str().unwrap_or(""),
            "join case `{}`",
            case["name"].as_str().unwrap_or("")
        );
        assert_eq!(
            continuation_overlap_length(&parts[0].0, &parts[1].0),
            case["overlap"].as_u64().unwrap_or(0) as usize,
            "overlap case `{}`",
            case["name"].as_str().unwrap_or("")
        );
    }
}

#[test]
fn finish_reason_normalization_matches_python() {
    for case in fixture()["primitives"]["normalize_finish_reason"]
        .as_array()
        .expect("array")
    {
        let raw = case["raw"].as_str();
        assert_eq!(
            normalize_finish_reason(raw),
            case["normalized"].as_str().map(str::to_string),
            "finish reason `{raw:?}`"
        );
    }
}

#[test]
fn tool_id_variants_match_python() {
    for case in fixture()["primitives"]["tool_call_id_variants"]
        .as_array()
        .expect("array")
    {
        let variants: Vec<String> = tool_call_id_variants(&case["tc"]).into_iter().collect();
        let expected: Vec<String> = case["variants"]
            .as_array()
            .expect("variants")
            .iter()
            .map(|v| v.as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(variants, expected, "variants for {:?}", case["tc"]);
    }
}

#[test]
fn tool_name_coercion_matches_python() {
    for case in fixture()["primitives"]["coerce_tool_name"]
        .as_array()
        .expect("array")
    {
        let name = case["name"].as_str();
        assert_eq!(
            coerce_tool_name(name),
            case["coerced"].as_str().unwrap_or(""),
            "coerce `{name:?}`"
        );
    }
}
