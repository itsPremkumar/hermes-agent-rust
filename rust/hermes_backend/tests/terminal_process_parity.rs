//! F4-Tools batch A — byte-parity replay of the native `terminal` /
//! `process_manage` handlers against outputs recorded from the pinned Python.
//!
//! Execution is injected: the sink returns the fixture's raw result dict, so no
//! subprocess is spawned and no user state is read. Production's `Registry::builtin`
//! intentionally has no executor and is asserted to fail closed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/terminal_process.json");
    let text = fs::read_to_string(&path).expect("terminal_process fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn temp_root(case: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hermes_tp_parity_{}_{case}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn registry_with(raw: Value, root: &Path) -> Registry {
    let sink: CommandSink = Arc::new(move |_request: &SinkRequest| Ok(raw.clone()));
    Registry::builtin_with_sink(
        ToolContext {
            allowed_root: root.to_path_buf(),
            home: root.to_path_buf(),
            read_max_chars: 100_000,
        },
        sink,
    )
}

#[test]
fn terminal_process_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case");
        let tool = case["tool"].as_str().unwrap_or("");
        let arguments = serde_json::to_string(&case["args"]).expect("args serialize");
        let root = temp_root(name);

        let actual = registry_with(case["raw"].clone(), &root)
            .call(tool, &arguments)
            .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));
        let expected = case["expected"].as_str().unwrap_or("");
        assert_eq!(actual, expected, "case={name}");

        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn pinned_schemas_match_recorded_bytes() {
    let fixture = fixture();
    let root = temp_root("schemas");
    let specs = registry_with(Value::Null, &root).specs();
    for name in ["terminal", "process_manage"] {
        let spec = specs
            .iter()
            .find(|spec| spec.function.name == name)
            .unwrap_or_else(|| panic!("{name} is registered"));
        let pinned = &fixture["schemas"][name];
        assert_eq!(
            spec.function.description,
            pinned["description"].as_str().unwrap_or(""),
            "{name} description"
        );
        assert_eq!(
            serde_json::to_string(&spec.function.parameters).expect("params serialize"),
            serde_json::to_string(&pinned["parameters"]).expect("pinned params serialize"),
            "{name} parameters"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn terminal_rejects_workspace_escape() {
    let root = temp_root("escape");
    let registry = registry_with(json!({"output": "x", "returncode": 0}), &root);
    assert!(
        registry
            .call("terminal", r#"{"command":"echo hi","workdir":"../../etc"}"#)
            .is_err()
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn terminal_invalid_command_uses_python_error_shape() {
    let root = temp_root("invalid_command");
    let registry = registry_with(json!({"output": "", "returncode": 0}), &root);
    assert_eq!(
        registry
            .call("terminal", r#"{"command":42}"#)
            .expect("invalid command is a JSON result, not an error"),
        r#"{"output": "", "exit_code": -1, "error": "Invalid command: expected string, got int", "status": "error"}"#
    );
    assert_eq!(
        registry
            .call("terminal", "{}")
            .expect("missing command is a JSON result"),
        r#"{"output": "", "exit_code": -1, "error": "Invalid command: expected string, got NoneType", "status": "error"}"#
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn process_manage_validates_action_and_session_id() {
    let root = temp_root("validation");
    let registry = registry_with(json!({"processes": []}), &root);
    assert_eq!(
        registry
            .call("process_manage", r#"{"action":"poll"}"#)
            .expect("missing session_id is a JSON result"),
        r#"{"error": "session_id is required for poll"}"#
    );
    assert_eq!(
        registry
            .call("process_manage", r#"{"action":"nope"}"#)
            .expect("invalid action is a JSON result"),
        r#"{"error": "Unknown process action: nope. Use: list, poll, log, wait, kill, write, submit, close, handoff"}"#
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn builtin_registry_fails_closed_without_an_executor() {
    let root = temp_root("no_executor");
    let registry = Registry::builtin(ToolContext {
        allowed_root: root.clone(),
        home: root.clone(),
        read_max_chars: 100_000,
    });
    let error = registry
        .call("terminal", r#"{"command":"echo hi"}"#)
        .expect_err("no executor configured");
    assert!(
        error.to_string().contains("no command executor configured"),
        "unexpected error: {error}"
    );
    assert!(
        registry
            .call("process_manage", r#"{"action":"list"}"#)
            .is_err()
    );
    let _ = fs::remove_dir_all(&root);
}
