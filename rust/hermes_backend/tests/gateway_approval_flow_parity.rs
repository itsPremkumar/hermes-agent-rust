//! Byte-for-byte replay of the recorded APPROVAL / PERMISSION FLOW decisions
//! against `migration/fixtures/gateway_approval_flow.json`. Pure: no socket,
//! clock, env, config or store.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_approval_flow::{
    ADMIN_ONLY_PREFIX, ActorFacts, AnswerFacts, AuditFacts, CommandsFacts, NO_REQUESTER,
    PROMPT_METHODS, PromptFacts, RedactionFacts, SECRET_BEARING_METHODS, SECRET_MASK,
    SelectionFacts, actor_verdict, answer_verdict, audit_verdict, commands_verdict, prompt_verdict,
    redaction_verdict, selection_verdict,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_approval_flow.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

#[test]
fn schema_is_pinned() {
    let doc = fixture();
    assert_eq!(doc["schema"], "hermes-gateway-approval-flow-v1");
    assert_eq!(
        doc["case_kinds"],
        serde_json::json!([
            "prompt",
            "actor",
            "commands",
            "escalation",
            "answer",
            "redaction",
            "audit"
        ])
    );
    assert_eq!(doc["sources"].as_array().expect("sources").len(), 13);
    assert_eq!(
        doc["case_kinds"],
        serde_json::to_value([
            "prompt",
            "actor",
            "commands",
            "escalation",
            "answer",
            "redaction",
            "audit"
        ])
        .unwrap()
    );
    assert_eq!(
        doc["cases"][0]["kind"], "prompt",
        "case order is deterministic"
    );
    // The sentinels the parity cases compare against are the module's own constants.
    let actor_cases: Vec<&Value> = doc["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .filter(|case| case["kind"] == "actor")
        .collect();
    assert!(
        actor_cases
            .iter()
            .any(|case| { case["expected"]["refusal"] == Value::String(NO_REQUESTER.to_string()) })
    );
    assert!(actor_cases.iter().any(|case| {
        case["expected"]["refusal"] == Value::String(format!("{ADMIN_ONLY_PREFIX}approve"))
    }));
    assert_eq!(SECRET_MASK, "***");
    assert_eq!(PROMPT_METHODS.len(), 7);
    assert_eq!(SECRET_BEARING_METHODS.len(), 5);
}

#[test]
fn prompt_deadlines_and_secret_bearing_are_pinned() {
    let doc = fixture();
    for case in doc["cases"].as_array().expect("cases") {
        if case["kind"] != "prompt" {
            continue;
        }
        let name = case["name"].as_str().expect("name");
        let verdict = prompt_verdict(&PromptFacts::from_value(&case["input"]));
        assert_eq!(
            serde_json::to_value(verdict).unwrap(),
            case["expected"],
            "{name}"
        );
    }
}

#[test]
fn every_recorded_decision_is_byte_equal() {
    let doc = fixture();
    let cases = doc["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 53);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let kind = case["kind"].as_str().expect("kind");
        let input = &case["input"];
        let verdict = match kind {
            "prompt" => serde_json::to_value(prompt_verdict(&PromptFacts::from_value(input))),
            "actor" => serde_json::to_value(actor_verdict(&ActorFacts::from_value(input))),
            "commands" => serde_json::to_value(commands_verdict(&CommandsFacts::from_value(input))),
            "escalation" => {
                serde_json::to_value(selection_verdict(&SelectionFacts::from_value(input)))
            }
            "answer" => serde_json::to_value(answer_verdict(&AnswerFacts::from_value(input))),
            "redaction" => {
                serde_json::to_value(redaction_verdict(&RedactionFacts::from_value(input)))
            }
            "audit" => serde_json::to_value(audit_verdict(&AuditFacts::from_value(input))),
            other => panic!("unknown case kind {other} in {name}"),
        }
        .expect("serialize");
        assert_eq!(verdict, case["expected"], "{name}");
    }
}
