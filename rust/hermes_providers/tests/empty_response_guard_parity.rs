//! F3 empty-response-guard — byte-parity replay of the pure guard decisions
//! against fixtures recorded from the pinned Python
//! (`migration/gen_empty_response_guard_fixtures.py`). The generator drives the
//! real `agent.empty_response_guard.py` functions with injected facts; this file
//! replays the same facts through the `hermes_providers::empty_response_guard`
//! helpers, including the retry/abort gate transcribed from
//! `agent/turn_empty_response.py::_retry_empty`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::empty_response_guard::{
    CanonicalUsage, EmptyAttempt, GuardFacts, Usd, cost_threshold, deterministic_empty,
    empty_retry_budget, guard_enabled, record_attempt, resolve_guard_settings, retry_verdict,
    streak_cost_usd, zero_output,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/empty_response_guard.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_empty_response_guard_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn parse_usd(value: Option<&Value>) -> Option<Usd> {
    value.and_then(Value::as_str).and_then(Usd::parse)
}

/// `None` means canonical usage was absent (Python `_normalized_usage` failed).
fn canonical_usage(value: Option<&Value>) -> Option<CanonicalUsage> {
    let value = value?;
    if value.is_null() {
        return None;
    }
    let token = |key: &str| value.get(key).and_then(Value::as_i64);
    Some(CanonicalUsage {
        output_tokens: token("output_tokens"),
        prompt_tokens: token("prompt_tokens"),
        reasoning_tokens: token("reasoning_tokens"),
    })
}

/// Rebuild the injected facts the Python generator fed into the real helpers.
fn facts_for(case: &Value) -> GuardFacts {
    let mut facts = GuardFacts {
        enabled: guard_enabled(case.get("enabled_attr")),
        threshold: cost_threshold(case.get("threshold_attr")),
        attempts: Vec::new(),
        streak_cost: None,
        retries: 0,
        attempt_cost: parse_usd(case.get("attempt_cost")),
        empty_candidate: case["empty_candidate"]
            .as_bool()
            .expect("empty_candidate bool"),
    };
    let reset_after = case
        .get("reset_after")
        .and_then(Value::as_u64)
        .map(|index| index as usize);
    for (index, raw) in case["attempts"]
        .as_array()
        .expect("attempts array")
        .iter()
        .enumerate()
    {
        if reset_after == Some(index) {
            // An existing counter-reset site (turn start / compaction / ...).
            facts.retries = 0;
        }
        let attempt = EmptyAttempt {
            model: raw["model"].as_str().unwrap_or("").to_string(),
            provider: raw["provider"].as_str().unwrap_or("").to_string(),
            finish_reason: raw["finish_reason"].as_str().unwrap_or("").to_string(),
            usage_present: raw["usage_present"].as_bool().expect("usage_present bool"),
            zero_output: raw["zero_output"].as_bool().expect("zero_output bool"),
            observed_generation: raw["observed_generation"]
                .as_bool()
                .expect("observed_generation bool"),
        };
        record_attempt(&mut facts, attempt, parse_usd(raw.get("cost")));
        facts.retries += 1;
    }
    facts.retries = case["retries"].as_u64().expect("retries") as u32;
    facts
}

/// Every recorded case: settings, attribute fallbacks, zero-output evidence,
/// deterministic-empty verdict, retry budget, accumulated streak cost and the
/// composite retry/abort verdict must all agree with the pinned Python.
#[test]
fn cases_match_python() {
    let doc = fixture();
    let cases = doc["cases"].as_array().expect("cases array");
    assert_eq!(cases.len(), 25);

    for case in cases {
        let name = case["name"].as_str().unwrap_or("");
        let expected = &case["expected"];
        let facts = facts_for(case);

        let settings = resolve_guard_settings(case.get("section"));
        assert_eq!(
            settings.enabled,
            expected["settings"]["enabled"]
                .as_bool()
                .expect("settings.enabled"),
            "{name}: resolved enabled"
        );
        assert_eq!(
            settings.threshold.to_decimal_string(),
            expected["settings"]["threshold"].as_str().unwrap_or(""),
            "{name}: resolved threshold"
        );

        assert_eq!(
            facts.enabled,
            expected["guard_enabled"].as_bool().expect("guard_enabled"),
            "{name}: agent enabled fallback"
        );
        assert_eq!(
            facts.threshold.to_decimal_string(),
            expected["cost_threshold"].as_str().unwrap_or(""),
            "{name}: agent threshold fallback"
        );

        let evidence = zero_output(canonical_usage(case.get("zero_usage")).as_ref());
        assert_eq!(
            evidence.usage_present,
            expected["zero_output"][0].as_bool().expect("usage_present"),
            "{name}: usage present"
        );
        assert_eq!(
            evidence.zero_output,
            expected["zero_output"][1].as_bool().expect("zero_output"),
            "{name}: zero output"
        );

        assert_eq!(
            deterministic_empty(&facts),
            expected["deterministic_empty"]
                .as_bool()
                .expect("deterministic_empty"),
            "{name}: deterministic empty"
        );
        assert_eq!(
            empty_retry_budget(&facts),
            expected["retry_budget"].as_u64().expect("retry_budget") as u32,
            "{name}: retry budget"
        );

        match streak_cost_usd(&facts) {
            Some(cost) => assert_eq!(
                cost.to_decimal_string(),
                expected["streak_cost"].as_str().unwrap_or(""),
                "{name}: streak cost"
            ),
            None => assert!(
                expected["streak_cost"].is_null(),
                "{name}: expected streak cost must be null"
            ),
        }

        let verdict = retry_verdict(&facts);
        let verdict_kind = expected["verdict"].as_str().unwrap_or("");
        assert_eq!(verdict.as_str(), verdict_kind, "{name}: retry verdict");
        assert_eq!(
            verdict.budget(),
            expected["verdict_budget"].as_u64().expect("verdict_budget") as u32,
            "{name}: verdict budget"
        );
        assert_eq!(
            verdict.retries(),
            matches!(verdict_kind, "retry_full" | "retry_reduced"),
            "{name}: Python retry gate"
        );
    }
}
