//! Byte-equal replay of recorded Python Anthropic thinking-rejection fixtures.
//!
//! Fixture source: `migration/gen_anthropic_thinking_replay_fixtures.py` records
//! the pinned Python's 12 real helpers into
//! `migration/fixtures/anthropic_thinking_replay.json`. The module is imported
//! by path (not yet re-exported from the crate root), so this suite needs no
//! `lib.rs` change to be written.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use hermes_providers::anthropic_thinking_replay::{
    Binding, CarryDecision, PersistDecision, RejectedState, RememberResult, ReplayFacts,
    ReplayVerdict, StripResult, apply_rejected_thinking_suppression, bind,
    carry_rejected_thinking_to_session, evaluate, fingerprint, mirrored_readable_thinking, persist,
    rejected, rejected_thinking_fingerprints, remember_rejected_thinking,
    session_rejected_thinking, strip_rejected_thinking, tracks_rejected_thinking,
};
use serde_json::{Value, json};

const FP_A: &str = "975c5330601ebbfc1573e5e68a7803e8fed11756a6cf8fdb006d9d3e0d88f24a";
const FP_B: &str = "4988e23e69d7743e9250ae59e3d10157390b862ed6b1a3f22cfce7164d07c72a";
const FP_C: &str = "02a621e75cc48f37c011546411bcbadb284cc607889bfbfae45031fba2f35b01";

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/anthropic_thinking_replay.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_anthropic_thinking_replay_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn expected_binding(value: &Value) -> Binding {
    Binding {
        session_id: value["session_id"].as_str().map(str::to_string),
        rejected: strings(&value["rejected"]),
        compressor_shared: value["compressor_shared"].as_bool().expect("bool"),
    }
}

fn expected_persist(value: &Value) -> PersistDecision {
    PersistDecision {
        write: value["write"].as_bool().expect("bool"),
        session_id: value["session_id"].as_str().map(str::to_string),
        config: value.get("config").filter(|item| !item.is_null()).cloned(),
    }
}

fn expected_verdict(case: &Value) -> ReplayVerdict {
    let exp = &case["expected"];
    let carry = &exp["carry"];
    ReplayVerdict {
        fingerprint: exp["fingerprint"].as_str().map(str::to_string),
        tracks_rejected_thinking: exp["tracks_rejected_thinking"].as_bool().expect("bool"),
        rejected_fingerprints: strings(&exp["rejected_fingerprints"]),
        session_rejected_thinking: strings(&exp["session_rejected_thinking"]),
        bind: expected_binding(&exp["bind"]),
        rejected: RejectedState {
            session_id: exp["rejected"]["session_id"].as_str().map(str::to_string),
            rejected: strings(&exp["rejected"]["rejected"]),
            binding: expected_binding(&exp["rejected"]["binding"]),
        },
        persist: expected_persist(&exp["persist"]),
        mirrored_readable_thinking: exp["mirrored_readable_thinking"]
            .as_str()
            .map(str::to_string),
        strip: exp["strip"]
            .as_array()
            .expect("array")
            .iter()
            .map(|item| StripResult {
                removed: item["removed"].as_u64().expect("usize") as usize,
                message: item["message"].clone(),
            })
            .collect(),
        apply_suppression: exp["apply_suppression"].as_u64().expect("int") as usize,
        remember: RememberResult {
            current: strings(&exp["remember"]["current"]),
            removed: exp["remember"]["removed"].as_u64().expect("int") as usize,
            anchor_cleared: exp["remember"]["anchor_cleared"].as_bool().expect("bool"),
            persist: expected_persist(&exp["remember"]["persist"]),
        },
        carry: CarryDecision {
            carried: carry["carried"].as_bool().expect("bool"),
            rejected: strings(&carry["rejected"]),
            binding: carry
                .get("binding")
                .filter(|item| !item.is_null())
                .map(expected_binding),
            persist: expected_persist(&carry["persist"]),
        },
    }
}

fn bind_set(facts: &ReplayFacts) -> BTreeSet<String> {
    facts.bind_rejected.iter().cloned().collect()
}

fn strip_set(facts: &ReplayFacts) -> BTreeSet<String> {
    facts
        .strip_rejected
        .as_ref()
        .map(|items| items.iter().cloned().collect())
        .unwrap_or_default()
}

#[test]
fn verdict_parity() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    assert!((15..=25).contains(&cases.len()));
    for case in cases {
        let facts = ReplayFacts::from_value(&case["facts"]);
        assert_eq!(evaluate(&facts), expected_verdict(case), "case={case}");
    }
}

#[test]
fn each_helper_parity() {
    for case in fixture().as_array().expect("fixture is an array") {
        let facts = ReplayFacts::from_value(&case["facts"]);
        let expected = expected_verdict(case);
        let redacted = facts.mirror_redacted.as_deref();
        let redacted_forced = facts.mirror_redacted_forced.as_deref();

        assert_eq!(
            facts.fingerprint_block.as_ref().and_then(fingerprint),
            expected.fingerprint,
            "case={case}"
        );
        assert_eq!(
            tracks_rejected_thinking(facts.api_mode.as_deref(), &facts.route),
            expected.tracks_rejected_thinking,
            "case={case}"
        );
        let persisted = rejected_thinking_fingerprints(
            facts.session_id.as_deref(),
            facts.persisted_raw.as_ref(),
        );
        assert_eq!(
            persisted.iter().cloned().collect::<Vec<_>>(),
            expected.rejected_fingerprints,
            "case={case}"
        );
        let session_set = session_rejected_thinking(
            facts.cached.as_ref(),
            facts.session_id.as_deref(),
            &persisted,
        );
        assert_eq!(
            session_set.iter().cloned().collect::<Vec<_>>(),
            expected.session_rejected_thinking,
            "case={case}"
        );
        assert_eq!(
            bind(
                facts.session_id.as_deref(),
                &bind_set(&facts),
                facts.has_compressor
            ),
            expected.bind,
            "case={case}"
        );
        assert_eq!(
            rejected(
                facts.session_id.as_deref(),
                facts.cached.as_ref(),
                &persisted,
                facts.has_compressor
            ),
            expected.rejected,
            "case={case}"
        );
        assert_eq!(
            persist(
                facts.persist_disabled,
                facts.session_id.as_deref(),
                facts.patcher_available,
                &bind_set(&facts)
            ),
            expected.persist,
            "case={case}"
        );
        let first_carrier = facts
            .messages
            .first()
            .map(|item| item.carrier.as_slice())
            .unwrap_or(&[]);
        assert_eq!(
            mirrored_readable_thinking(first_carrier),
            expected.mirrored_readable_thinking,
            "case={case}"
        );

        let strip_fps = strip_set(&facts);
        let strip_rejected = facts.strip_rejected.as_ref().map(|_| &strip_fps);
        let mut strip_work = facts.messages.clone();
        let strip: Vec<StripResult> = strip_work
            .iter_mut()
            .map(|item| StripResult {
                removed: strip_rejected_thinking(
                    &mut item.message,
                    strip_rejected,
                    &item.carrier,
                    redacted,
                    redacted_forced,
                ),
                message: item.message.clone(),
            })
            .collect();
        assert_eq!(strip, expected.strip, "case={case}");

        let mut apply_work = facts.messages.clone();
        assert_eq!(
            apply_rejected_thinking_suppression(
                expected.tracks_rejected_thinking,
                &session_set,
                &mut apply_work,
                redacted,
                redacted_forced,
            ),
            expected.apply_suppression,
            "case={case}"
        );
        let mut remember_work = facts.messages.clone();
        assert_eq!(
            remember_rejected_thinking(
                &mut remember_work,
                &session_set,
                facts.persist_disabled,
                facts.session_id.as_deref(),
                facts.patcher_available,
                redacted,
                redacted_forced,
            ),
            expected.remember,
            "case={case}"
        );
        let carry_current = session_rejected_thinking(
            facts.old_cached.as_ref(),
            facts.session_id.as_deref(),
            &persisted,
        );
        assert_eq!(
            carry_rejected_thinking_to_session(
                facts.old_session_id.as_deref(),
                facts.old_cached.as_ref(),
                facts.old_persisted_raw.as_ref(),
                &carry_current,
                facts.session_id.as_deref(),
                facts.persist_disabled,
                facts.patcher_available,
                facts.has_compressor,
            ),
            expected.carry,
            "case={case}"
        );
    }
}

#[test]
fn from_value_defaults_match_python_optional_arguments() {
    let facts = ReplayFacts::from_value(&json!({}));
    assert!(facts.fingerprint_block.is_none());
    assert!(facts.api_mode.is_none());
    assert_eq!(facts.route, "");
    assert!(facts.session_id.is_none());
    assert!(facts.cached.is_none());
    assert!(facts.persisted_raw.is_none());
    assert!(facts.old_session_id.is_none());
    assert!(facts.old_cached.is_none());
    assert!(facts.old_persisted_raw.is_none());
    assert!(!facts.persist_disabled);
    assert!(!facts.patcher_available);
    assert!(!facts.has_compressor);
    assert!(facts.bind_rejected.is_empty());
    assert!(facts.strip_rejected.is_none());
    assert!(facts.messages.is_empty());
    assert!(facts.mirror_redacted.is_none());
    assert!(facts.mirror_redacted_forced.is_none());
    let verdict = evaluate(&facts);
    assert!(verdict.fingerprint.is_none());
    assert!(!verdict.tracks_rejected_thinking);
    assert!(verdict.rejected_fingerprints.is_empty());
    assert!(verdict.session_rejected_thinking.is_empty());
    assert!(verdict.bind.session_id.is_none());
    assert!(!verdict.bind.compressor_shared);
    assert!(!verdict.persist.write);
    assert!(verdict.strip.is_empty());
    assert_eq!(verdict.apply_suppression, 0);
    assert!(verdict.remember.persist.config.is_none());
    assert!(!verdict.carry.carried);

    // Explicit JSON null for optionals behaves like absence; an empty array is
    // NOT null: Python's `strip_rejected=[]` strips none while `None` strips all.
    let facts = ReplayFacts::from_value(&json!({
        "fingerprint_block": null,
        "api_mode": null,
        "route": null,
        "session_id": null,
        "cached": null,
        "persisted_raw": null,
        "strip_rejected": null,
        "bind_rejected": null,
        "messages": null
    }));
    assert!(facts.strip_rejected.is_none());
    assert!(facts.persisted_raw.is_none());
    assert!(facts.messages.is_empty());
    let facts = ReplayFacts::from_value(&json!({"strip_rejected": []}));
    assert_eq!(facts.strip_rejected, Some(Vec::new()));
}

#[test]
fn verdict_serializes_for_consumers() {
    let data = fixture();
    let case = &data[0];
    let verdict = evaluate(&ReplayFacts::from_value(&case["facts"]));
    let wire = serde_json::to_value(&verdict).expect("verdict is serializable");
    assert_eq!(wire["fingerprint"], FP_ONE);
    assert_eq!(wire["tracks_rejected_thinking"], false);
    assert_eq!(wire["persist"]["write"], true);
    assert_eq!(wire["strip"], serde_json::json!([]));
    assert_eq!(wire["carry"]["carried"], false);
}

// Digest of `thinking\0sig-1`, recorded by `fp-thinking-signature`.
const FP_ONE: &str = "a886185c792ea7ea44e6dff0346757676b9938fcf9b3c52a034b532b3e530680";

#[test]
fn real_helper_rules_are_pinned() {
    let think = json!({"type": "thinking", "thinking": "visible-A", "signature": "sig-A"});
    let redacted = json!({"type": "redacted_thinking", "data": "data-C"});
    assert_eq!(fingerprint(&think).as_deref(), Some(FP_A));
    assert_eq!(fingerprint(&redacted).as_deref(), Some(FP_C));
    assert!(fingerprint(&json!({"type": "thinking", "signature": ""})).is_none());
    assert!(fingerprint(&json!({"type": "thinking"})).is_none());
    assert!(fingerprint(&json!({"type": "text", "text": "x"})).is_none());
    assert!(fingerprint(&json!("not-a-block")).is_none());

    assert!(tracks_rejected_thinking(
        Some("anthropic_messages"),
        "native"
    ));
    assert!(tracks_rejected_thinking(
        Some("anthropic_messages"),
        "minimax"
    ));
    assert!(!tracks_rejected_thinking(
        Some("chat_completions"),
        "native"
    ));
    assert!(!tracks_rejected_thinking(
        Some("anthropic_messages"),
        "third_party"
    ));

    let carrier = vec![
        json!({"type": "thinking", "thinking": "A", "signature": "sig-A"}),
        json!({"type": "text", "text": "preamble"}),
        json!({"type": "thinking", "thinking": "B", "signature": "sig-B"}),
    ];
    assert_eq!(
        mirrored_readable_thinking(&carrier).as_deref(),
        Some("A\n\nB")
    );
    assert!(mirrored_readable_thinking(&[]).is_none());

    let set: BTreeSet<String> = [FP_A.to_string()].into_iter().collect();
    let mut message = json!({
        "role": "assistant",
        "reasoning_details": [
            {"type": "thinking", "thinking": "A", "signature": "sig-A"},
            {"type": "thinking", "thinking": "B", "signature": "sig-B"}
        ],
        "reasoning": "A\n\nB"
    });
    let removed = strip_rejected_thinking(&mut message, Some(&set), &carrier, None, None);
    assert_eq!(removed, 1);
    assert_eq!(
        message["reasoning_details"]
            .as_array()
            .expect("array")
            .len(),
        1
    );
    assert!(message.get("reasoning").is_none());
    assert_eq!(
        FP_B,
        "4988e23e69d7743e9250ae59e3d10157390b862ed6b1a3f22cfce7164d07c72a"
    );
}
