//! F4.6 — byte-parity replay of the native `patch` / `search_files` handlers
//! against outputs recorded from the pinned Python `tools.file_tools` wrappers.
//! All inputs are recreated in unique temp directories; no user state is read.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use hermes_backend::{Registry, ToolContext};
use serde_json::{Map, Value};

static CASE_ID: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/patch_search.json");
    let text = fs::read_to_string(&path).expect("patch_search fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn temp_root() -> PathBuf {
    let id = CASE_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hermes_patch_search_parity_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        id
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Normalize the four path encodings the pinned Python emits: JSON-escaped
/// backslashes, JSON-escaped forward slashes, raw backslashes and raw forward
/// slashes. Longest forms are replaced first so placeholders never overlap.
fn normalize(s: &str, root: &Path) -> String {
    let raw = root.to_string_lossy().into_owned();
    let forward = raw.replace('\\', "/");
    let raw_quoted = serde_json::to_string(&raw).unwrap_or_default();
    let forward_quoted = serde_json::to_string(&forward).unwrap_or_default();
    let mut forms = vec![
        raw_quoted.trim_matches('"').to_string(),
        forward_quoted.trim_matches('"').to_string(),
        raw,
        forward,
    ];
    forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
    let mut out = s.to_string();
    for form in forms {
        out = out.replace(&form, "<TMP>");
    }
    out
}

fn substitute(s: &str, root: &Path) -> String {
    s.replace("<TMP>", &root.to_string_lossy())
}

#[test]
fn patch_search_outputs_match_python_byte_for_byte() {
    for case in fixture() {
        let name = case["name"].as_str().unwrap_or("case");
        let tool = case["tool"].as_str().unwrap_or("");
        let root = temp_root();

        if let Some(files) = case["files"].as_object() {
            for (relative, content) in files {
                let target = root.join(
                    relative
                        .as_str()
                        .replace('/', std::path::MAIN_SEPARATOR_STR),
                );
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("create temp parent");
                }
                fs::write(&target, content.as_str().unwrap_or("").as_bytes())
                    .expect("seed temp file");
            }
        }

        let mut args = Map::new();
        if let Some(recorded) = case["args"].as_object() {
            for (key, value) in recorded {
                let value = match value {
                    Value::String(text) => Value::String(substitute(text, &root)),
                    other => other.clone(),
                };
                args.insert(key.clone(), value);
            }
        }
        let arguments = serde_json::to_string(&Value::Object(args)).expect("args serialize");

        let registry = Registry::builtin(ToolContext {
            allowed_root: root.clone(),
            home: root.clone(),
            read_max_chars: 100_000,
        });
        let actual = registry
            .call(tool, &arguments)
            .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));
        let actual = normalize(&actual, &root);
        let expected = normalize(case["expected"].as_str().unwrap_or(""), &root);
        assert_eq!(actual, expected, "case={name}");

        if root.is_dir() {
            let _ = fs::remove_dir_all(&root);
        }
    }
}

#[test]
fn patch_and_search_reject_workspace_escape() {
    let root = temp_root();
    let registry = Registry::builtin(ToolContext {
        allowed_root: root.clone(),
        home: root.clone(),
        read_max_chars: 100_000,
    });
    assert!(
        registry
            .call(
                "patch",
                r#"{"path":"../../escape.txt","old_string":"a","new_string":"b"}"#
            )
            .is_err()
    );
    assert!(
        registry
            .call("search_files", r#"{"pattern":"x","path":"../../"}"#)
            .is_err()
    );
    if root.is_dir() {
        let _ = fs::remove_dir_all(&root);
    }
}
