//! Byte-equal replay of the additive F4 core cases in
//! `migration/fixtures/aux_hooks.json` (written by `gen_aux_hooks_fixtures.py`).
//! Every fact is injected: no event bus, registry, clock, env, filesystem, network or
//! credentials are touched. The F3 categories in the same fixture belong to
//! `hermes_providers::aux_hooks` and are intentionally not replayed here.

use std::fs;
use std::path::PathBuf;

use hermes_core::aux_hooks::{
    AuxHookFacts, aux_hook_verdict, build_base, close_loop_aux, dispatch, events_for,
    main_loop_api_request_allowed, post_payload, pre_metrics,
};
use serde::Serialize;
use serde_json::Value;

fn core_cases() -> Vec<Value> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/aux_hooks.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_hooks_fixtures.py");
    let data: Value = serde_json::from_str(&text).expect("fixture is JSON");
    data["core_aux_hooks"]
        .as_array()
        .expect("core_aux_hooks is an array")
        .clone()
}

fn case_facts(case: &Value) -> AuxHookFacts {
    AuxHookFacts::from_value(&case["facts"]).expect("facts parse")
}

fn assert_json<T: Serialize>(label: &str, got: T, want: &Value, context: &str) {
    let actual = serde_json::to_value(got).expect("serializable");
    assert_eq!(&actual, want, "{label} — {context}");
}

#[test]
fn core_aux_hook_gating_and_dispatch_parity() {
    for case in core_cases() {
        let context = format!("case={}", case["name"]);
        let facts = case_facts(&case);
        let verdict = aux_hook_verdict(&facts);
        let expected = &case["expected"];

        assert_json("verdict", verdict, &expected["verdict"], &context);
        assert_eq!(
            main_loop_api_request_allowed(verdict),
            expected["main_loop_api_request_allowed"]
                .as_bool()
                .expect("bool"),
            "main-loop API-request invariant — {context}"
        );
        assert_json(
            "events",
            events_for(&facts, verdict),
            &expected["events"],
            &context,
        );
        assert_json(
            "dispatch",
            dispatch(&facts, verdict),
            &expected["dispatch"],
            &context,
        );
        assert_eq!(
            close_loop_aux(facts.open_loop_pair),
            expected["closed"].as_bool().expect("bool"),
            "idempotent close — {context}"
        );
    }
}

#[test]
fn core_aux_hook_payload_parity() {
    for case in core_cases() {
        let context = format!("case={}", case["name"]);
        let facts = case_facts(&case);
        let expected = &case["expected"];

        assert_json("base", build_base(&facts), &expected["base"], &context);
        assert_json("pre", pre_metrics(&facts), &expected["pre"], &context);
        assert_json("post", post_payload(&facts), &expected["post"], &context);
        assert_eq!(
            facts
                .kwargs
                .get("messages")
                .or_else(|| facts.kwargs.get("input"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            expected["message_count"].as_u64().expect("uint") as usize,
            "message_count — {context}"
        );
        assert_eq!(
            hermes_core::aux_hooks::system_prompt(
                &hermes_core::aux_hooks::pre_messages(&facts.kwargs),
                &facts.kwargs,
            ),
            expected["system_prompt"].as_str().expect("str"),
            "system_prompt — {context}"
        );
    }
}

#[test]
fn core_aux_hook_fact_defaults_match_python() {
    let cases = core_cases();
    let defaults = cases
        .iter()
        .find(|case| case["name"].as_str() == Some("gating_no_subscribers_defaults"))
        .expect("defaults case recorded");
    let facts = case_facts(defaults);
    assert!(!facts.pre_subscriber && !facts.post_subscriber);
    assert!(facts.lookup_ok && !facts.observer_raises);
    assert!(facts.metadata.is_object() && facts.metadata.as_object().is_some_and(|m| m.is_empty()));
    assert!(facts.kwargs.is_object());
    assert!(facts.response.is_object());
    assert!(facts.usage.is_none() && facts.normalized_usage.is_none());
    assert!(facts.normalized_message.is_null() && facts.normalized_finish_reason.is_none());
    assert_eq!(facts.error_type, "");
    assert_eq!(facts.error_message, "");
    assert_eq!(aux_hook_verdict(&facts).as_str(), "suppress");
}
