//! F4-Tools batch H — byte-parity replay of the 14 catalogued native `kanban_*`
//! handlers against outputs recorded from the pinned Python.
//!
//! Every board read/write goes through the shared `KanbanStore` seam: the fake
//! `CommandSink` supplies deterministic task/run/comment rows (never a real
//! board file or ~/.hermes), and the fail-closed `NoKanbanStore` is checked to
//! return a typed error with no backend configured. Validation-only cases
//! replay with `Registry::builtin` because the Python handler never reached a
//! board seam for them.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::Value;

const NAMES: [&str; 14] = [
    "kanban_attach",
    "kanban_attach_url",
    "kanban_attachments",
    "kanban_block",
    "kanban_comment",
    "kanban_complete",
    "kanban_create",
    "kanban_heartbeat",
    "kanban_link",
    "kanban_list",
    "kanban_request_changes",
    "kanban_request_review",
    "kanban_show",
    "kanban_unblock",
];

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/kanban.json");
    let text = fs::read_to_string(&path).expect("kanban fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn ctx() -> ToolContext {
    ToolContext {
        allowed_root: std::env::temp_dir(),
        home: std::env::temp_dir(),
        read_max_chars: 100_000,
    }
}

fn registry(sink: CommandSink) -> Registry {
    Registry::builtin_with_sink(ctx(), sink)
}

fn builtin() -> Registry {
    Registry::builtin(ctx())
}

#[test]
fn kanban_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    let mut replayed = 0usize;
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case").to_string();
        let tool = case["tool"].as_str().unwrap_or("");
        let arguments = serde_json::to_string(&case["args"]).expect("args serialize");

        let reg = if case["store_result"].is_null() {
            builtin()
        } else {
            let expected_tool = tool.to_string();
            let raw = case["store_result"].clone();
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
        replayed += 1;
    }
    assert_eq!(replayed, 31, "every recorded case replayed");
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
    let mut expected: Vec<String> = NAMES.iter().map(|name| name.to_string()).collect();
    expected.sort();
    assert_eq!(names, expected);
}

#[test]
fn production_registry_fails_closed_without_a_kanban_store() {
    // No board executor is configured: every side-effecting call must return a
    // typed error instead of creating or touching a board file.
    let reg = builtin();
    let valid: [(&str, &str); 14] = [
        (
            "kanban_attach",
            r#"{"task_id":"t-1","filename":"f","content_base64":"aGVsbG8="}"#,
        ),
        (
            "kanban_attach_url",
            r#"{"task_id":"t-1","url":"https://example.com/x"}"#,
        ),
        ("kanban_attachments", r#"{"task_id":"t-1"}"#),
        ("kanban_block", r#"{"task_id":"t-1","reason":"x"}"#),
        ("kanban_comment", r#"{"task_id":"t-1","body":"x"}"#),
        ("kanban_complete", r#"{"task_id":"t-1","summary":"x"}"#),
        ("kanban_create", r#"{"title":"x","assignee":"y"}"#),
        ("kanban_heartbeat", r#"{"task_id":"t-1"}"#),
        ("kanban_link", r#"{"parent_id":"a","child_id":"b"}"#),
        ("kanban_list", r#"{}"#),
        (
            "kanban_request_changes",
            r#"{"task_id":"t-1","reason":"x"}"#,
        ),
        (
            "kanban_request_review",
            r#"{"task_id":"t-1","summary":"x"}"#,
        ),
        ("kanban_show", r#"{"task_id":"t-1"}"#),
        ("kanban_unblock", r#"{"task_id":"t-1"}"#),
    ];
    for (tool, arguments) in valid {
        let error = match reg.call(tool, arguments) {
            Ok(_) => panic!("{tool} must fail closed without a store"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("no kanban backend configured"),
            "{tool} error was: {error}"
        );
    }
}

#[test]
fn local_validation_precedes_the_store() {
    let reg = builtin();
    // A typo is rejected before the store seam, with the exact Python message.
    let result = reg
        .call("kanban_show", r#"{"task_id":"t-1","bogus":1}"#)
        .expect("unknown params are a JSON result");
    assert_eq!(
        result,
        r#"{"error": "kanban_show: unknown parameter(s): bogus. Valid parameters: board, task_id. Nothing changed."}"#
    );
}
