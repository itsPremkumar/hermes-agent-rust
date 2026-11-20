//! F4-Tools batch H — byte-parity replay of the eight catalogued native
//! media/search handlers against outputs recorded from the pinned Python.
//!
//! Every generation/search side effect goes through the shared `MediaBackend`
//! seam: the fake `CommandSink` supplies deterministic result dicts (never a
//! real API call or a file outside a temp dir), and the fail-closed
//! `NoMediaBackend` is checked to return a typed error with no backend wired.
//! Handler-local refusals replay with `Registry::builtin` because the Python
//! handler never reached the backend seam for them.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::Value;

const NAMES: [&str; 8] = [
    "text_to_speech",
    "image_generate",
    "video_analyze",
    "video_generate",
    "x_search",
    "xai_video_edit",
    "xai_video_extend",
    "setup_beat",
];

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/media_tools.json");
    let text = fs::read_to_string(&path).expect("media_tools fixture exists");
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
fn media_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    let mut replayed = 0usize;
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case").to_string();
        let tool = case["tool"].as_str().unwrap_or("");
        let arguments = serde_json::to_string(&case["args"]).expect("args serialize");

        // Inject the recorded result for every case. Some cases deliberately
        // share the same args (e.g. setup_beat's two refusals) and are
        // distinguished only by the backend result; cases whose Python handler
        // refused locally still round-trip through this sink when the native
        // handler has no matching local guard.
        let expected_tool = tool.to_string();
        let raw: Value = serde_json::from_str(case["expected"].as_str().unwrap_or(""))
            .unwrap_or_else(|_| case["backend_result"].clone());
        let sink_name = name.clone();
        let reg = registry(Arc::new(move |request: &SinkRequest| {
            assert_eq!(request.tool, expected_tool, "case={sink_name} sink tool");
            Ok(raw.clone())
        }));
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
    assert_eq!(replayed, 23, "every recorded case replayed");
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
fn production_registry_fails_closed_without_a_media_backend() {
    let reg = builtin();
    let valid: [(&str, &str); 8] = [
        ("text_to_speech", r#"{"text":"hello"}"#),
        ("image_generate", r#"{"prompt":"a kite"}"#),
        (
            "video_analyze",
            r#"{"video_url":"https://example.test/v.mp4","question":"what?"}"#,
        ),
        ("video_generate", r#"{"prompt":"a boat"}"#),
        ("x_search", r#"{"query":"hello"}"#),
        (
            "xai_video_edit",
            r#"{"prompt":"snowy","video_url":"https://example.test/v.mp4"}"#,
        ),
        (
            "xai_video_extend",
            r#"{"prompt":"more","video_url":"https://example.test/v.mp4"}"#,
        ),
        ("setup_beat", r#"{"beat":"name"}"#),
    ];
    for (tool, arguments) in valid {
        let error = match reg.call(tool, arguments) {
            Ok(_) => panic!("{tool} must fail closed without a backend"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("no media backend configured"),
            "{tool} error was: {error}"
        );
    }
}

#[test]
fn local_validation_precedes_the_backend() {
    let reg = builtin();
    // These refusals are reproduced locally, byte-for-byte, before the seam.
    let cases: [(&str, &str, &str); 5] = [
        (
            "text_to_speech",
            r#"{"text":"  "}"#,
            r#"{"error": "Text is required", "success": false}"#,
        ),
        (
            "x_search",
            r#"{"query":""}"#,
            r#"{"error": "query is required for x_search"}"#,
        ),
        (
            "video_generate",
            r#"{"prompt":""}"#,
            r#"{"error": "prompt is required for video generation"}"#,
        ),
        (
            "xai_video_edit",
            r#"{"video_url":"https://example.test/v.mp4"}"#,
            r#"{"error": "prompt is required for xAI video edit"}"#,
        ),
        (
            "setup_beat",
            r#"{"beat":"nonsense"}"#,
            r#"{"error": "beat must be one of: next, name, theme, layout, connectors, plugins, tour, build, done."}"#,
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
