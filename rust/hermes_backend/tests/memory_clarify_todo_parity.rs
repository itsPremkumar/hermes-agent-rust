//! F4-Tools batch F — byte-parity replay of the native `memory` / `clarify` /
//! `todo_list` handlers against outputs recorded from the pinned Python.
//!
//! Every side effect is injected: memory writes only inside a temp `ToolContext.home`,
//! clarify answers come from a fake `CommandSink` (never a human), and the todo list
//! lives in a Registry-owned store. No real user home is read or written.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/memory_clarify_todo.json");
    let text = fs::read_to_string(&path).expect("memory_clarify_todo fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn temp_root(case: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hermes_mct_parity_{}_{case}", std::process::id()));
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

fn noop_sink() -> CommandSink {
    Arc::new(|_request: &SinkRequest| Ok(Value::Null))
}

fn seed_memory_files(root: &Path, files: Option<&Value>) {
    let memories = root.join("memories");
    fs::create_dir_all(&memories).expect("create memories dir");
    if let Some(files) = files {
        for (name, content) in files.as_object().expect("initial_files is an object") {
            fs::write(
                memories.join(name),
                content.as_str().expect("file content is a string"),
            )
            .expect("seed memory file");
        }
    }
}

fn assert_memory_files(root: &Path, expected: Option<&Value>) {
    let Some(expected) = expected else {
        return;
    };
    let memories = root.join("memories");
    let mut actual = std::collections::BTreeMap::new();
    if let Ok(entries) = fs::read_dir(&memories) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                actual.insert(
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read_to_string(entry.path()).expect("read memory file"),
                );
            }
        }
    }
    let expected_map: std::collections::BTreeMap<String, String> = expected
        .as_object()
        .expect("final_files is an object")
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().unwrap_or("").to_string()))
        .collect();
    assert_eq!(actual, expected_map, "final memory files");
}

#[test]
fn memory_clarify_todo_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case").to_string();
        let tool = case["tool"].as_str().unwrap_or("");

        match tool {
            "memory" => {
                let root = temp_root(&name);
                seed_memory_files(&root, case.get("initial_files"));
                let arguments = serde_json::to_string(&case["args"]).expect("args serialize");
                let actual = registry(&root, noop_sink())
                    .call(tool, &arguments)
                    .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));
                assert_eq!(
                    actual,
                    case["expected"].as_str().unwrap_or(""),
                    "case={name}"
                );
                assert_memory_files(&root, case.get("final_files"));
                let _ = fs::remove_dir_all(&root);
            }
            "clarify" => {
                let root = temp_root(&name);
                let questions = case["questions"].clone();
                let arguments = serde_json::to_string(&json!({"questions": questions}))
                    .expect("args serialize");
                let actual = if case["reply"].is_null() {
                    // Python recorded this with callback=None: production's no-executor
                    // registry is the matching "cannot prompt here" path.
                    Registry::builtin(ToolContext {
                        allowed_root: root.clone(),
                        home: root.clone(),
                        read_max_chars: 100_000,
                    })
                } else {
                    let reply = case["reply"].clone();
                    let expected_shown = case["expected_shown"].clone();
                    let sink_name = name.clone();
                    let sink: CommandSink = Arc::new(move |request: &SinkRequest| {
                        assert_eq!(request.tool, "clarify", "case={sink_name}");
                        assert_eq!(
                            &request.args, &expected_shown,
                            "case={sink_name} shown questions"
                        );
                        Ok(reply.clone())
                    });
                    registry(&root, sink)
                }
                .call(tool, &arguments)
                .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));
                assert_eq!(
                    actual,
                    case["expected"].as_str().unwrap_or(""),
                    "case={name}"
                );
                let _ = fs::remove_dir_all(&root);
            }
            "todo_list" => {
                let root = temp_root(&name);
                let reg = registry(&root, noop_sink());
                for step in case["steps"].as_array().expect("steps is an array") {
                    let step_name = format!("{name}/{}", step["args"]);
                    let arguments = serde_json::to_string(&step["args"]).expect("args serialize");
                    let actual = reg.call(tool, &arguments).unwrap_or_else(|error| {
                        panic!("case={step_name} tool call failed: {error}")
                    });
                    assert_eq!(
                        actual,
                        step["expected"].as_str().unwrap_or(""),
                        "case={step_name}"
                    );
                }
                let _ = fs::remove_dir_all(&root);
            }
            other => panic!("unexpected tool {other}"),
        }
    }
}

#[test]
fn pinned_schemas_match_recorded_bytes() {
    let fixture = fixture();
    let root = temp_root("schemas");
    let specs = registry(&root, noop_sink()).specs();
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
    assert_eq!(names, vec!["clarify", "memory", "todo_list"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn memory_handles_user_target_and_rejects_bad_target() {
    let root = temp_root("memory_user_target");
    seed_memory_files(
        &root,
        Some(&json!({"USER.md": "Name: Ada\n§\nRole: engineer"})),
    );
    let reg = registry(&root, noop_sink());
    let read_back = reg
        .call(
            "memory",
            r#"{"target":"user","operations":[{"action":"add","content":"Likes tea"}]}"#,
        )
        .expect("user store write");
    assert!(read_back.contains("\"target\": \"user\""), "{read_back}");
    assert!(read_back.contains("\"entry_count\": 3"), "{read_back}");
    assert_eq!(
        fs::read_to_string(root.join("memories/USER.md")).expect("USER.md exists"),
        "Name: Ada\n§\nRole: engineer\n§\nLikes tea"
    );
    assert!(
        reg.call("memory", r#"{"target":"bogus","operations":[]}"#)
            .expect("target error is a JSON result")
            .contains("Invalid memory target 'bogus'")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clarify_validation_precedes_the_absent_callback() {
    let root = temp_root("clarify_validation");
    let reg = Registry::builtin(ToolContext {
        allowed_root: root.clone(),
        home: root.clone(),
        read_max_chars: 100_000,
    });
    assert_eq!(
        reg.call("clarify", r#"{"questions":[]}"#)
            .expect("validation error is a JSON result"),
        r#"{"error": "questions must be a non-empty array. Pass questions=[{question, choices?, multi_select?}]; a single question is a one-entry array."}"#
    );
    assert_eq!(
        reg.call("clarify", r#"{"questions":[{"question":"Ok?"}]}"#)
            .expect("unavailable is a JSON result"),
        r#"{"error": "Clarify tool is not available in this execution context."}"#
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn todo_store_is_per_registry_not_process_global() {
    let root = temp_root("todo_isolation");
    let first = registry(&root, noop_sink());
    let second = registry(&root, noop_sink());
    first
        .call(
            "todo_list",
            r#"{"todos":[{"id":"1","content":"Only in A","status":"pending"}]}"#,
        )
        .expect("write A");
    let empty = second.call("todo_list", "{}").expect("read B");
    assert!(
        empty.contains("\"todos\": []") && empty.contains("\"revision\": 0"),
        "{empty}"
    );
    let _ = fs::remove_dir_all(&root);
}
