//! Byte-equal replay of the recorded auxiliary-routing fixtures
//! (`migration/fixtures/auxiliary.json`, written by `gen_auxiliary_fixtures.py`)
//! plus fail-closed checks for the pure transport seam.

use std::fs;
use std::path::PathBuf;

use hermes_providers::auxiliary::{
    AuxCompletion, AuxResponse, AuxRoute, AuxTask, AuxTransport, NoAuxTransport, RouteSource,
    SinkAuxTransport, build_aux_request, parse_aux_completion, resolve_aux_route,
};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/auxiliary.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_auxiliary_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn wire(value: &Value) -> String {
    serde_json::to_string(value).expect("serializable")
}

#[test]
fn route_precedence_parity() {
    for case in fixtures()["routes"].as_array().expect("array") {
        let task = AuxTask::parse(case["task"].as_str().expect("string"));
        let route = resolve_aux_route(task, &case["config"]);
        assert_eq!(
            wire(&route.to_value()),
            wire(&case["expected"]),
            "case={case}"
        );
    }
}

#[test]
fn request_funnel_parity() {
    for case in fixtures()["requests"].as_array().expect("array") {
        let task = AuxTask::parse(case["task"].as_str().expect("string"));
        let route: AuxRoute = resolve_aux_route(task.clone(), &case["config"]);
        let request = build_aux_request(task, &case["messages"], &case["tools"], &route);
        assert_eq!(wire(&request), wire(&case["expected"]), "case={case}");
    }
}

#[test]
fn injected_completion_parity() {
    for case in fixtures()["completions"].as_array().expect("array") {
        let response = AuxResponse {
            status: case["response"]["status"].as_u64().expect("u64") as u16,
            body: case["response"]["body"].clone(),
        };
        let parsed = parse_aux_completion(&response);
        assert_eq!(
            wire(&parsed.to_value()),
            wire(&case["expected"]),
            "case={case}"
        );

        // The replay transport must produce the same typed result from the same
        // injected response, then fail closed once its queue is exhausted.
        let route = resolve_aux_route(AuxTask::Compression, &json!({}));
        let request = build_aux_request(
            AuxTask::Compression,
            &json!([{"role": "user", "content": "x"}]),
            &json!([]),
            &route,
        );
        let sink = SinkAuxTransport::once(response);
        assert_eq!(
            wire(&sink.complete(&route, &request).to_value()),
            wire(&case["expected"])
        );
        assert_eq!(sink.complete(&route, &request), AuxCompletion::Failed);
    }
}

#[test]
fn fail_closed_defaults() {
    // No transport never produces a completion.
    let route = resolve_aux_route(AuxTask::Curator, &json!({}));
    let request = build_aux_request(
        AuxTask::Curator,
        &json!([{"role": "user", "content": "x"}]),
        &json!([]),
        &route,
    );
    assert_eq!(
        NoAuxTransport.complete(&route, &request),
        AuxCompletion::Failed
    );

    // An unresolved route carries no facts and must fail closed at the funnel.
    assert_eq!(route.source, RouteSource::Unresolved);
    assert_eq!(route.provider, None);
    assert_eq!(route.model, None);
    assert_eq!(route.base_url, None);
    assert_eq!(request["provider"], Value::Null);
    assert_eq!(request["model"], Value::Null);
    assert_eq!(request["base_url"], Value::Null);

    // Non-200 and empty-body responses never yield a completion.
    for response in [
        AuxResponse {
            status: 500,
            body: json!({"error": "boom"}),
        },
        AuxResponse {
            status: 200,
            body: json!({"choices": []}),
        },
    ] {
        let sink = SinkAuxTransport::once(response);
        assert_eq!(sink.complete(&route, &request), AuxCompletion::Failed);
    }
}

#[test]
fn task_name_aliases_are_stable() {
    assert_eq!(AuxTask::parse("title").as_str(), "title_generation");
    assert_eq!(
        AuxTask::parse("title_generation").as_str(),
        "title_generation"
    );
    assert_eq!(AuxTask::parse("embedding").as_str(), "embeddings");
    assert_eq!(AuxTask::parse("embeddings").as_str(), "embeddings");
}
