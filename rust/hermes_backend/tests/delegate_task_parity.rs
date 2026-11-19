//! F4-Tools batch G — byte-parity replay of the native `delegate_task` handler
//! against outputs recorded from the pinned Python.
//!
//! Child spawning is fully injected: the fake `CommandSink` receives the
//! validated task list and returns the recorded per-child entries, so no real
//! subagent is ever spawned. Refusal cases are replayed against a sink that
//! panics if reached, proving validation refuses before the runner runs. The
//! production registry is asserted to fail closed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/delegate_task.json");
    let text = fs::read_to_string(&path).expect("delegate_task fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn temp_root(case: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hermes_dt_parity_{}_{case}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn registry(root: &Path, sink: CommandSink) -> Registry {
    Registry::builtin_with_sink(
        ToolContext {
            allowed_root: root.to_path_buf(),
            home: root.to_path_buf(),
            read_max_chars: 100_000,
        },
        sink,
    )
}

/// A sink for refusal cases: validation must refuse before any child runner
/// runs, so reaching the seam at all is a failure.
fn unreachable_sink() -> CommandSink {
    Arc::new(|request: &SinkRequest| {
        panic!(
            "delegate_task reached the child runner for refusal args: {}",
            request.args
        )
    })
}

#[test]
fn delegate_task_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case").to_string();
        let root = temp_root(&name);
        let arguments = serde_json::to_string(&case["args"]).expect("args serialize");
        let sink: CommandSink = if case.get("kind").and_then(Value::as_str) == Some("spawn") {
            let runner_tasks = case["runner_tasks"].clone();
            let payload = case["runner_payload"].clone();
            Arc::new(move |request: &SinkRequest| {
                assert_eq!(request.tool, "delegate_task");
                assert_eq!(
                    &request.args, &runner_tasks,
                    "the runner must receive the validated task list"
                );
                Ok(payload.clone())
            })
        } else {
            unreachable_sink()
        };
        let actual = registry(&root, sink)
            .call("delegate_task", &arguments)
            .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));
        assert_eq!(
            actual,
            case["expected"].as_str().unwrap_or(""),
            "case={name}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn pinned_schema_matches_recorded_bytes() {
    let fixture = fixture();
    let root = temp_root("schema");
    let pinned = &fixture["schema"]["wire"]["function"];
    let spec = registry(&root, unreachable_sink())
        .specs()
        .into_iter()
        .find(|spec| spec.function.name == "delegate_task")
        .expect("delegate_task is registered");
    assert_eq!(
        spec.function.description,
        pinned["description"].as_str().unwrap_or("")
    );
    assert_eq!(
        serde_json::to_string(&spec.function.parameters).expect("params serialize"),
        serde_json::to_string(&pinned["parameters"]).expect("pinned params serialize")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn spawn_fails_closed_in_production() {
    let fixture = fixture();
    let spawn_case = fixture["cases"]
        .as_array()
        .expect("cases is an array")
        .iter()
        .find(|case| case.get("kind").and_then(Value::as_str) == Some("spawn"))
        .expect("fixture has a spawn case")
        .clone();
    let root = temp_root("fail_closed");
    let registry = Registry::builtin(ToolContext {
        allowed_root: root.clone(),
        home: root.clone(),
        read_max_chars: 100_000,
    });
    let error = registry
        .call(
            "delegate_task",
            &serde_json::to_string(&spawn_case["args"]).expect("args serialize"),
        )
        .expect_err("no child runner is configured in production");
    assert!(
        error.to_string().contains("no child runner configured"),
        "unexpected error: {error}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn control_actions_never_reach_the_runner() {
    let fixture = fixture();
    let root = temp_root("control");
    let registry = registry(&root, unreachable_sink());
    // Live control against an empty registry is answered synchronously.
    let listed = registry
        .call("delegate_task", r#"{"action":"list"}"#)
        .expect("list is a JSON result");
    assert!(listed.contains("\"count\": 0"), "{listed}");
    // Control actions and unknown actions are refusals, byte-equal to Python.
    for action in ["steer", "stop", "continue", " Bogus "] {
        let arguments =
            serde_json::to_string(&json!({ "action": action })).expect("args serialize");
        let actual = registry
            .call("delegate_task", &arguments)
            .expect("control refusal is a JSON result");
        let recorded = fixture["cases"]
            .as_array()
            .expect("cases is an array")
            .iter()
            .find(|case| {
                case["args"]
                    .as_object()
                    .is_some_and(|args| args.get("action").and_then(Value::as_str) == Some(action))
            })
            .map(|case| case["expected"].as_str().unwrap_or("").to_string());
        assert_eq!(
            actual,
            recorded.unwrap_or_default(),
            "action={action} must match the recorded refusal"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hidden_task_fields_are_stripped_before_the_runner() {
    let fixture = fixture();
    let case = fixture["cases"]
        .as_array()
        .expect("cases is an array")
        .iter()
        .find(|case| case["name"] == "spawn_hidden_fields_stripped")
        .expect("hidden-fields case exists")
        .clone();
    let root = temp_root("hidden_fields");
    let runner_tasks = case["runner_tasks"].clone();
    let payload = case["runner_payload"].clone();
    let sink: CommandSink = Arc::new(move |request: &SinkRequest| {
        assert_eq!(&request.args, &runner_tasks, "acp fields must be stripped");
        Ok(payload.clone())
    });
    let actual = registry(&root, sink)
        .call(
            "delegate_task",
            &serde_json::to_string(&case["args"]).expect("args serialize"),
        )
        .expect("spawn succeeds");
    assert_eq!(actual, case["expected"].as_str().unwrap_or(""));
    let _ = fs::remove_dir_all(&root);
}
