//! F4-Tools batch I — byte-parity replay of the thirteen catalogued native
//! browser_cdp / desktop_ui / project handlers against outputs recorded from
//! the pinned Python.
//!
//! Every pane/CDP/store side effect goes through the shared `DesktopUiBackend`
//! seam: the fake `CommandSink` supplies deterministic bridge results (never a
//! live CDP endpoint, desktop pane, projects DB or user home), and the
//! fail-closed `NoDesktopUiBackend` is checked to return a typed error with no
//! bridge wired. Handler-local refusals replay through the same sink because
//! the native handler reproduces them before touching the seam. The fixture is
//! `migration/fixtures/desktop_ui_tools.json`.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::Value;

const NAMES: [&str; 13] = [
    "browser_cdp",
    "browser_dialog",
    "annotate_preview",
    "close_terminal",
    "desktop_preview",
    "desktop_project",
    "drive_preview",
    "focus_pane",
    "gui_tour",
    "read_terminal",
    "read_window_below",
    "set_theme",
    "show_tip",
];

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/desktop_ui_tools.json");
    let text = fs::read_to_string(&path).expect("desktop_ui_tools fixture exists");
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
fn desktop_ui_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    let mut replayed = 0usize;
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case").to_string();
        let tool = case["tool"].as_str().unwrap_or("").to_string();
        let arguments = serde_json::to_string(&case["args"]).expect("args serialize");
        let raw = case["backend_result"].clone();
        let expected_tool = tool.clone();
        let sink_name = name.clone();
        let reg = registry(Arc::new(move |request: &SinkRequest| {
            assert_eq!(request.tool, expected_tool, "case={sink_name} sink tool");
            Ok(raw.clone())
        }));
        let actual = reg
            .call(&tool, &arguments)
            .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));
        assert_eq!(
            actual,
            case["expected"].as_str().unwrap_or(""),
            "case={name}"
        );
        replayed += 1;
    }
    assert_eq!(replayed, 51, "every recorded case replayed");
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
fn production_registry_fails_closed_without_a_desktop_bridge() {
    let reg = builtin();
    let valid: [(&str, &str); 13] = [
        ("browser_cdp", r#"{"method":"Target.getTargets"}"#),
        ("browser_dialog", r#"{"action":"accept"}"#),
        ("annotate_preview", r#"{"action":"add","ref":"btn-x"}"#),
        ("close_terminal", r#"{"process_id":"proc_x"}"#),
        (
            "desktop_preview",
            r#"{"action":"open","url":"https://example.test"}"#,
        ),
        ("desktop_project", r#"{"action":"list"}"#),
        ("drive_preview", r#"{"action":"elements"}"#),
        ("focus_pane", r#"{"pane":"chat"}"#),
        ("gui_tour", r#"{"action":"targets"}"#),
        ("read_terminal", r#"{}"#),
        ("read_window_below", r#"{}"#),
        ("set_theme", r#"{"mode":"dark"}"#),
        ("show_tip", r##"{"text":"hi","selector":"#x"}"##),
    ];
    for (tool, arguments) in valid {
        let error = match reg.call(tool, arguments) {
            Ok(_) => panic!("{tool} must fail closed without a bridge"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("no desktop UI bridge configured"),
            "{tool} error was: {error}"
        );
    }
}

#[test]
fn local_validation_precedes_the_bridge() {
    let reg = builtin();
    let cases: [(&str, &str, &str); 6] = [
        (
            "browser_cdp",
            r#"{"method":""}"#,
            r#"{"error": "'method' is required (e.g. 'Target.getTargets')", "cdp_docs": "https://chromedevtools.github.io/devtools-protocol/"}"#,
        ),
        (
            "annotate_preview",
            r#"{"action":"nope"}"#,
            r#"{"error": "action must be one of: add, hold, remove, clear."}"#,
        ),
        (
            "close_terminal",
            r#"{"process_id":"  "}"#,
            r#"{"error": "process_id is required (the background process whose tab to close)."}"#,
        ),
        (
            "focus_pane",
            r#"{"pane":"nope"}"#,
            r#"{"error": "pane must be one of: chat, files, terminal, review, sessions."}"#,
        ),
        (
            "show_tip",
            r##"{"text":"  ","selector":"#x"}"##,
            "{\"error\": \"tip needs text — the one line the bubble says.\"}",
        ),
        (
            "desktop_project",
            r#"{"action":"nope"}"#,
            r#"{"success": false, "error": "action must be one of: create, switch, list."}"#,
        ),
    ];
    for (tool, arguments, expected) in cases {
        assert_eq!(
            reg.call(tool, arguments)
                .unwrap_or_else(|error| panic!("{tool} local refusal failed: {error}")),
            expected,
            "{tool}"
        );
    }
}
