//! F4-Tools batches F + G — byte-parity replay of the native `cronjob_manage`,
//! `skill_view`, `skill_manage` and `skills_list` handlers against outputs
//! recorded from the pinned Python.
//!
//! Every side effect is injected: cron store reads/writes and skill catalog /
//! file writes come from a fake `CommandSink` (never a scheduler and never the
//! real user home). The one handler-local guard (missing job_id) is replayed
//! with the fail-closed `Registry::builtin`, exactly like the Python run that
//! never reached a service seam.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/cron_skills.json");
    let text = fs::read_to_string(&path).expect("cron_skills fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn registry(sink: CommandSink) -> Registry {
    Registry::builtin_with_sink(
        ToolContext {
            allowed_root: std::env::temp_dir(),
            home: std::env::temp_dir(),
            read_max_chars: 100_000,
        },
        sink,
    )
}

fn builtin() -> Registry {
    Registry::builtin(ToolContext {
        allowed_root: std::env::temp_dir(),
        home: std::env::temp_dir(),
        read_max_chars: 100_000,
    })
}

#[test]
fn cron_and_skill_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case").to_string();
        let tool = case["tool"].as_str().unwrap_or("");
        let arguments = serde_json::to_string(&case["args"]).expect("args serialize");

        let reg = if case["sink_result"].is_null() {
            builtin()
        } else {
            let expected_tool = tool.to_string();
            let raw = case["sink_result"].clone();
            let sink_name = name.clone();
            registry(Arc::new(move |request: &SinkRequest| {
                assert_eq!(request.tool, expected_tool, "case={sink_name} sink tool");
                Ok(raw.clone())
            }))
        };
        let actual = reg
            .call(tool, &arguments)
            .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));

        assert_eq!(
            actual,
            case["expected"].as_str().unwrap_or(""),
            "case={name}"
        );
    }
}

#[test]
fn pinned_schemas_match_recorded_bytes() {
    let fixture = fixture();
    let specs = registry(Arc::new(|_request: &SinkRequest| Ok(Value::Null))).specs();
    let mut names = Vec::new();
    for spec in &specs {
        if let Some(pinned) = fixture["schemas"].get(&spec.function.name) {
            names.push(spec.function.name.clone());
            assert_eq!(
                spec.function.description,
                pinned["description"].as_str().unwrap_or(""),
                "{} description",
                spec.function.name
            );
            assert_eq!(
                serde_json::to_string(&spec.function.parameters).expect("params serialize"),
                serde_json::to_string(&pinned["parameters"]).expect("pinned params serialize"),
                "{} parameters",
                spec.function.name
            );
        }
    }
    names.sort();
    assert_eq!(
        names,
        vec![
            "cronjob_manage",
            "skill_manage",
            "skill_view",
            "skills_list"
        ]
    );
}

#[test]
fn cronjob_alias_and_missing_action_are_handled_locally() {
    // `cronjob` is the legacy alias for the registered `cronjob_manage`; the
    // missing-action refusal precedes the sink just like Python's `cronjob()`.
    let result = builtin()
        .call("cronjob", r#"{}"#)
        .expect("missing action is a JSON result");
    assert_eq!(
        result,
        r#"{"error": "job_id is required for action ''", "success": false}"#
    );
    let result = builtin()
        .call("cronjob", r#"{"action":"RUN"}"#)
        .expect("missing job_id is a JSON result");
    assert_eq!(
        result,
        r#"{"error": "job_id is required for action 'run'", "success": false}"#
    );
}

#[test]
fn production_registry_fails_closed_without_a_sink() {
    // No scheduler, no skill store and no real ~/.hermes is touched: the
    // built-in registry has no executor, so every side-effecting call errors.
    let reg = builtin();
    for (tool, arguments) in [
        ("cronjob_manage", r#"{"action":"list"}"#),
        ("skill_view", r#"{"name":"anything"}"#),
        ("skill_manage", r#"{"operations":[]}"#),
        ("skills_list", r#"{}"#),
    ] {
        assert!(
            reg.call(tool, arguments).is_err(),
            "{tool} must fail closed without a sink"
        );
    }
}
