//! F4-Tools batches B + C — byte-parity replay of the native `web_search`,
//! `web_extract`, `execute_code` and `session_search` handlers against outputs
//! recorded from the pinned Python.
//!
//! All side effects are injected: the sink returns the fixture's raw result
//! dict, so no network, subprocess, kernel or DB is touched. Production's
//! `Registry::builtin` intentionally has no executor and is asserted to fail
//! closed for every new tool.
//!
//! None of these four tools takes a filesystem path argument, so
//! `resolve_within_root` has nothing to guard here; the shared output cap in
//! `Registry::call` is exercised by the bounded-output test below.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/web_exec_session.json");
    let text = fs::read_to_string(&path).expect("web_exec_session fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn temp_root(case: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hermes_wes_parity_{}_{case}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn context(root: &Path) -> ToolContext {
    ToolContext {
        allowed_root: root.to_path_buf(),
        home: root.to_path_buf(),
        read_max_chars: 100_000,
    }
}

fn registry_with(raw: Value, root: &Path) -> Registry {
    let sink: CommandSink = Arc::new(move |_request: &SinkRequest| Ok(raw.clone()));
    Registry::builtin_with_sink(context(root), sink)
}

#[test]
fn web_exec_session_outputs_match_python_byte_for_byte() {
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
    for name in [
        "web_search",
        "web_extract",
        "execute_code",
        "session_search",
    ] {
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
fn all_four_tools_are_registered() {
    let root = temp_root("registration");
    let registry = registry_with(Value::Null, &root);
    for name in [
        "web_search",
        "web_extract",
        "execute_code",
        "session_search",
    ] {
        assert!(registry.names().contains(&name), "{name} is registered");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn argument_guards_match_python_error_shapes() {
    let root = temp_root("guards");
    let registry = registry_with(json!({"data": {"web": []}}), &root);

    assert_eq!(
        registry
            .call("web_search", r#"{"query":""}"#)
            .expect("empty query is a JSON result"),
        r#"{"error": "web_search needs a non-empty 'query' string.", "success": false}"#
    );
    assert_eq!(
        registry
            .call("web_extract", r#"{"urls":[]}"#)
            .expect("empty urls is a JSON result"),
        r#"{"error": "Content was inaccessible or not found"}"#
    );
    assert_eq!(
        registry
            .call("execute_code", r#"{"code":"  "}"#)
            .expect("empty code is a JSON result"),
        r#"{"error": "No code provided. execute_code requires a non-empty 'code' parameter containing Python source. To run shell commands, use terminal(command=...) instead."}"#
    );
    assert!(
        registry
            .call("session_search", r#"{"query":""}"#)
            .expect("empty query is a JSON result")
            .contains("a non-empty 'query' is required")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn builtin_registry_fails_closed_without_live_executors() {
    let root = temp_root("no_executor");
    let registry = Registry::builtin(context(&root));
    for (tool, arguments) in [
        ("web_search", r#"{"query":"x"}"#),
        ("web_extract", r#"{"urls":["https://example.com"]}"#),
        ("execute_code", r#"{"code":"print(1)"}"#),
        ("session_search", r#"{"query":"x"}"#),
    ] {
        let error = registry
            .call(tool, arguments)
            .expect_err("side-effecting tools must fail closed");
        assert!(
            error.to_string().contains("no command executor configured"),
            "unexpected error for {tool}: {error}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sink_output_is_bounded_before_model_context() {
    let root = temp_root("bounded");
    let sink: CommandSink = Arc::new(|_request: &SinkRequest| {
        Ok(json!({"success": true, "data": {"web": [{"description": "x".repeat(50_000)}]}}))
    });
    let registry = Registry::builtin_with_sink(context(&root), sink);
    let output = registry
        .call("web_search", r#"{"query":"x"}"#)
        .expect("search succeeds");
    assert_eq!(output.chars().count(), 20_000);
    let _ = fs::remove_dir_all(&root);
}
