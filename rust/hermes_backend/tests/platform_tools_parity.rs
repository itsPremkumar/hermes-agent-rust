//! F4-Tools final batch — byte-parity replay of the eleven catalogued native
//! platform handlers against outputs recorded from the pinned Python.
//!
//! Every platform side effect goes through the shared `PlatformToolBackend`
//! seam: the fake `CommandSink` supplies deterministic result dicts (never a
//! live Discord/Feishu client, catalog store, gateway connector or reaction
//! session), and the fail-closed `NoPlatformToolBackend` is checked to return a
//! typed error with no backend wired. Handler-local refusals replay through the
//! same sink because the native handler reproduces them before touching the
//! seam. The fixture is `migration/fixtures/platform_tools.json`.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::Value;

const NAMES: [&str; 11] = [
    "computer_use",
    "discord",
    "discord_admin",
    "feishu_doc_read",
    "feishu_drive_add_comment",
    "feishu_drive_list_comment_replies",
    "feishu_drive_list_comments",
    "feishu_drive_reply_comment",
    "manage_catalog",
    "manage_connections",
    "react_to_message",
];

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/platform_tools.json");
    let text = fs::read_to_string(&path).expect("platform_tools fixture exists");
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
fn platform_outputs_match_python_byte_for_byte() {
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
    assert_eq!(replayed, 26, "every recorded case replayed");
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
fn production_registry_fails_closed_without_a_platform_backend() {
    let reg = builtin();
    let valid: [(&str, &str); 11] = [
        ("computer_use", r##"{"action":"screenshot"}"##),
        (
            "discord",
            r##"{"action":"fetch_messages","channel_id":"ch-1"}"##,
        ),
        ("discord_admin", r##"{"action":"list_guilds"}"##),
        ("feishu_doc_read", r##"{"doc_token":"doc-1"}"##),
        (
            "feishu_drive_add_comment",
            r##"{"file_token":"f-1","content":"hi"}"##,
        ),
        (
            "feishu_drive_list_comment_replies",
            r##"{"file_token":"f-1","comment_id":"c-1"}"##,
        ),
        ("feishu_drive_list_comments", r##"{"file_token":"f-1"}"##),
        (
            "feishu_drive_reply_comment",
            r##"{"file_token":"f-1","comment_id":"c-1","content":"hi"}"##,
        ),
        ("manage_catalog", r##"{"action":"search"}"##),
        ("manage_connections", r##"{"action":"status"}"##),
        ("react_to_message", r##"{"emoji":"hi"}"##),
    ];
    for (tool, arguments) in valid {
        let error = match reg.call(tool, arguments) {
            Ok(_) => panic!("{tool} must fail closed without a platform backend"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("no platform backend configured"),
            "{tool} error was: {error}"
        );
    }
}

#[test]
fn local_validation_precedes_the_platform_backend() {
    // Local refusals return a tool-error string even with no backend wired,
    // proving they are decided before the seam is touched.
    let reg = builtin();
    let cases: [(&str, &str, &str); 4] = [
        (
            "feishu_doc_read",
            r##"{"doc_token":"  "}"##,
            r#"{"error": "doc_token is required"}"#,
        ),
        (
            "feishu_drive_list_comments",
            r##"{"file_token":""}"##,
            r#"{"error": "file_token is required"}"#,
        ),
        (
            "manage_catalog",
            r##"{"action":"search","kind":"nope"}"##,
            r#"{"error": "kind must be one of plugin, skill."}"#,
        ),
        (
            "manage_connections",
            r##"{"connectors":123}"##,
            r#"{"error": "'connectors' must be a list of names or {name, mcp} objects."}"#,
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
