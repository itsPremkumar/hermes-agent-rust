//! Byte-for-byte replay of the SUBAGENT / DELEGATION LIFECYCLE decision core against the
//! outcomes recorded from the pinned Python in
//! `migration/fixtures/gateway_delegation.json` (generator
//! `migration/gen_gateway_delegation_fixtures.py`, Python freshness guard
//! `migration/test_gateway_delegation_parity.py`).
//!
//! Every case feeds injected facts into one pure decision — spawn authorization, run mode,
//! lineage spine, heartbeat/stall verdict, result adoption, child credential scope — and compares
//! the serialized verdict against the recorded expectation. Nothing here spawns a child, reads a
//! clock/env var, opens a socket/store or writes to `~/.hermes`.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, from_value, to_value};

#[allow(unused_imports)]
use hermes_backend::gateway_delegation::{
    AdoptionFacts, AdoptionNote, ControlAction, ControlDecision, CredentialFacts,
    CredentialRefusal, DEFAULT_MAX_CONCURRENT_CHILDREN, DEFAULT_MAX_SPAWN_DEPTH,
    DELEGATED_CHILD_ENV_MARKER, DelegationFacts, GatewayMode, HEARTBEAT_INTERVAL_S, LineageFacts,
    LineageRecord, LineageRefusal, MIN_SPAWN_DEPTH, Role, RunMode, RunModeFacts, STALE_CYCLES_IDLE,
    STALE_CYCLES_IN_TOOL, STALE_IDLE_SECONDS, STALE_IN_TOOL_SECONDS, STALL_GRACE_SECONDS,
    SUBAGENT_SNAPSHOT_FIELDS, SpawnFacts, SpawnRefusal, StallAction, StallFacts, StallPhase,
    TAIL_BYTES, adopt_child_result, credential_scope, decide, resolve_lineage, select_run_mode,
    spawn_authorization, stall_verdict,
};

fn fixture() -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_delegation.json");
    let text = fs::read_to_string(&path).expect("gateway_delegation fixture exists");
    let doc: Value = serde_json::from_str(&text).expect("fixture is JSON");
    doc.get("cases")
        .and_then(Value::as_array)
        .expect("fixture has a cases array")
        .to_vec()
}

fn case_named(name: &str) -> Value {
    fixture()
        .into_iter()
        .find(|case| must(case, "name").as_str() == Some(name))
        .unwrap_or_else(|| panic!("fixture case {name} missing"))
}

fn must<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture key {key} missing"))
}

fn str_of(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("expected string, got {value:?}"))
}

/// Canonicalize a JSON value by recursively sorting object keys. `serde_json` is built with
/// `preserve_order`, so struct field order must not affect the comparison.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, Value> = BTreeMap::new();
            for (key, val) in map {
                sorted.insert(key.as_str(), canonical(val));
            }
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(key, val)| (key.to_string(), val))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// Replay one fixture case's injected facts through the matching pure decision.
fn verdict_of(case: &Value) -> Value {
    let kind = str_of(must(case, "kind"));
    let facts = must(case, "facts");
    let verdict = match kind {
        "spawn" => to_value(spawn_authorization(
            &from_value::<SpawnFacts>(facts.clone()).expect("spawn facts"),
        )),
        "run_mode" => to_value(select_run_mode(
            &from_value::<RunModeFacts>(facts.clone()).expect("run_mode facts"),
        )),
        "lineage" => to_value(resolve_lineage(
            &from_value::<LineageFacts>(facts.clone()).expect("lineage facts"),
        )),
        "stall" => to_value(stall_verdict(
            &from_value::<StallFacts>(facts.clone()).expect("stall facts"),
        )),
        "adoption" => to_value(adopt_child_result(
            &from_value::<AdoptionFacts>(facts.clone()).expect("adoption facts"),
        )),
        "credential" => to_value(credential_scope(
            &from_value::<CredentialFacts>(facts.clone()).expect("credential facts"),
        )),
        other => panic!("case: unknown kind {other}"),
    };
    verdict.expect("verdict serializes")
}

#[test]
fn fixture_case_counts_and_defaults_match_python() {
    let cases = fixture();
    assert_eq!(cases.len(), 45);
    let count = |kind: &str| {
        cases
            .iter()
            .filter(|case| str_of(must(case, "kind")) == kind)
            .count()
    };
    assert_eq!(count("spawn"), 8);
    assert_eq!(count("run_mode"), 8);
    assert_eq!(count("lineage"), 9);
    assert_eq!(count("stall"), 6);
    assert_eq!(count("adoption"), 7);
    assert_eq!(count("credential"), 7);
    let names: std::collections::BTreeSet<&str> = cases
        .iter()
        .map(|case| str_of(must(case, "name")))
        .collect();
    assert_eq!(names.len(), cases.len());

    assert_eq!(DEFAULT_MAX_CONCURRENT_CHILDREN, 10);
    assert_eq!(DEFAULT_MAX_SPAWN_DEPTH, 1);
    assert_eq!(MIN_SPAWN_DEPTH, 1);
    assert_eq!(HEARTBEAT_INTERVAL_S, 30);
    assert_eq!(STALE_CYCLES_IDLE, 15);
    assert_eq!(STALE_CYCLES_IN_TOOL, 40);
    assert_eq!(STALE_IDLE_SECONDS, 450.0);
    assert_eq!(STALE_IN_TOOL_SECONDS, 1200.0);
    assert_eq!(STALL_GRACE_SECONDS, 120.0);
    assert_eq!(TAIL_BYTES, 16_384);
    assert_eq!(DELEGATED_CHILD_ENV_MARKER, "HERMES_DELEGATED_CHILD_CONTEXT");
    // Cycles * interval == continuous seconds, on both threshold paths.
    assert_eq!(
        STALE_CYCLES_IDLE as f64 * HEARTBEAT_INTERVAL_S as f64,
        STALE_IDLE_SECONDS
    );
    assert_eq!(
        STALE_CYCLES_IN_TOOL as f64 * HEARTBEAT_INTERVAL_S as f64,
        STALE_IN_TOOL_SECONDS
    );
    for private in [
        "agent",
        "owner_session_id",
        "owner_transport",
        "owner_session_record",
        "accepting_steer_private",
    ] {
        assert!(!SUBAGENT_SNAPSHOT_FIELDS.contains(&private));
    }
}

#[test]
fn fixture_verdicts_match_python_byte_for_byte() {
    let cases = fixture();
    for case in &cases {
        let name = str_of(must(case, "name"));
        let got = verdict_of(case);
        let want = must(case, "expected");
        assert_eq!(
            canonical(&got),
            canonical(want),
            "case {name}: got {got}, want {want}"
        );
    }
}

#[test]
fn spawn_fails_closed_on_slot_exhaustion_and_unbound_profile() {
    let at_capacity = SpawnFacts {
        max_concurrent_children: 1,
        active_slots: ["s1".to_string()].into_iter().collect(),
        slot_key: "s2".to_string(),
        ..Default::default()
    };
    let verdict = spawn_authorization(&at_capacity);
    assert!(!verdict.allowed);
    assert_eq!(verdict.reason, Some(SpawnRefusal::SlotExhausted));
    assert_eq!(verdict.active_slots, vec!["s1".to_string()]);

    // A slot already active is shared, never counted against capacity again.
    let shared = SpawnFacts {
        active_slots: ["c1".to_string()].into_iter().collect(),
        slot_key: "c1".to_string(),
        ..Default::default()
    };
    assert!(spawn_authorization(&shared).allowed);

    let unbound = SpawnFacts {
        profile_home: Some("secondary".to_string()),
        profile_bound: false,
        ..Default::default()
    };
    let verdict = spawn_authorization(&unbound);
    assert!(!verdict.allowed);
    assert_eq!(verdict.reason, Some(SpawnRefusal::ProfileUnbound));
}

#[test]
fn spawn_role_is_depth_derived_not_model_supplied() {
    // Anchor the invariant to the recorded Python outcome rather than hand-built default facts:
    // the default struct deliberately fails closed, so a partial fixture would be misleading.
    for case_name in ["spawn_allowed_leaf", "spawn_allowed_orchestrator"] {
        let case = case_named(case_name);
        let facts: SpawnFacts = from_value(must(&case, "facts").clone()).expect(case_name);
        let verdict = spawn_authorization(&facts);
        assert_eq!(
            to_value(verdict).expect("verdict"),
            must(&case, "expected").clone(),
            "{case_name}"
        );
    }
}

#[test]
fn run_mode_external_and_nested_take_priority() {
    let external = RunModeFacts {
        background_requested: true,
        gateway_mode: GatewayMode::Background,
        external_backend: true,
        ..Default::default()
    };
    assert_eq!(select_run_mode(&external).mode, RunMode::External);
    let nested = RunModeFacts {
        background_requested: true,
        gateway_mode: GatewayMode::Background,
        depth: 1,
        ..Default::default()
    };
    assert_eq!(select_run_mode(&nested).mode, RunMode::Inline);
    let finite = RunModeFacts {
        background_requested: true,
        gateway_mode: GatewayMode::Background,
        oneshot_session: true,
        ..Default::default()
    };
    let verdict = select_run_mode(&finite);
    assert_eq!(verdict.mode, RunMode::Inline);
    assert_eq!(
        verdict.note,
        Some(hermes_backend::gateway_delegation::ModeNote::NoAsync)
    );
}

#[test]
fn lineage_list_follows_spine_control_fails_closed_on_foreign_generation() {
    // Anchor the invariant to the recorded Python outcome rather than hand-built default facts:
    // the default struct deliberately fails closed, so a partial fixture would be misleading.
    for case_name in ["list_durable_lineage", "list_foreign_generation"] {
        let case = case_named(case_name);
        let facts: LineageFacts = from_value(must(&case, "facts").clone()).expect(case_name);
        let verdict = resolve_lineage(&facts);
        assert_eq!(
            to_value(verdict).expect("verdict"),
            must(&case, "expected").clone(),
            "{case_name}"
        );
    }
}

#[test]
fn lineage_steer_targets_the_exact_live_record() {
    // Anchor the invariant to the recorded Python outcome rather than hand-built default facts:
    // the default struct deliberately fails closed, so a partial fixture would be misleading.
    let case = case_named("steer_queued");
    let facts: LineageFacts = from_value(must(&case, "facts").clone()).expect("steer_queued");
    let verdict = resolve_lineage(&facts);
    assert_eq!(
        to_value(verdict).expect("verdict"),
        must(&case, "expected").clone()
    );
}

#[test]
fn stall_queued_and_progressing_children_are_not_stalled() {
    // Anchor the invariant to the recorded Python outcome rather than hand-built default facts:
    // the default struct deliberately fails closed, so a partial fixture would be misleading.
    for case_name in [
        "stall_queued_not_stalled",
        "stall_progress_refreshes",
        "stall_idle_fires",
    ] {
        let case = case_named(case_name);
        let facts: StallFacts = from_value(must(&case, "facts").clone()).expect(case_name);
        let verdict = stall_verdict(&facts);
        assert_eq!(
            to_value(verdict).expect("verdict"),
            must(&case, "expected").clone(),
            "{case_name}"
        );
    }
}

#[test]
fn adoption_structured_failure_beats_summary_heuristic() {
    // Anchor the invariant to the recorded Python outcome rather than hand-built default facts:
    // the default struct deliberately fails closed, so a partial fixture would be misleading.
    for case_name in ["adopt_failed", "adopt_max_iterations"] {
        let case = case_named(case_name);
        let facts: AdoptionFacts = from_value(must(&case, "facts").clone()).expect(case_name);
        let verdict = adopt_child_result(&facts);
        assert_eq!(
            to_value(verdict).expect("verdict"),
            must(&case, "expected").clone(),
            "{case_name}"
        );
    }
}

#[test]
fn credential_unbound_multiplex_fails_closed() {
    let unbound = CredentialFacts {
        inherit_credentials: true,
        profile_bound: false,
        multiplex_active: true,
        ..Default::default()
    };
    let verdict = credential_scope(&unbound);
    assert!(!verdict.allowed);
    assert_eq!(verdict.reason, Some(CredentialRefusal::UnboundProfile));
    assert!(!verdict.overlay_target_secrets);

    let routed = CredentialFacts {
        profile_home: Some("secondary".to_string()),
        target_is_launch_profile: false,
        ..Default::default()
    };
    let verdict = credential_scope(&routed);
    assert_eq!(verdict.home, "secondary");
    assert!(verdict.strip_launch_env);
    assert!(verdict.scrub_credentials);
    assert!(!verdict.overlay_target_secrets);

    let custom = CredentialFacts {
        custom_endpoint: true,
        custom_endpoint_registered: false,
        ..Default::default()
    };
    assert!(!credential_scope(&custom).share_parent_pool);
}

#[test]
fn aggregate_decide_matches_each_individual_decision() {
    let facts = DelegationFacts::default();
    let all = decide(&facts);
    assert_eq!(all.spawn, spawn_authorization(&facts.spawn));
    assert_eq!(all.run_mode, select_run_mode(&facts.run_mode));
    assert_eq!(all.lineage, resolve_lineage(&facts.lineage));
    assert_eq!(all.stall, stall_verdict(&facts.stall));
    assert_eq!(all.adoption, adopt_child_result(&facts.adoption));
    assert_eq!(all.credential, credential_scope(&facts.credential));
}
