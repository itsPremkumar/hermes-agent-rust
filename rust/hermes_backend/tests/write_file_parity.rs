//! F4.5 — byte-parity replay of the native `write_file` handler against outputs
//! recorded from the pinned Python `tools.file_tools.write_file_tool`.
//! All inputs are recreated in unique temp directories; no user state is read.
//! The two `expect_error` cases are native-only guards with no Python equivalent.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use hermes_backend::{Registry, ToolContext};
use serde_json::{Value, json};

static CASE_ID: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> Vec<Value> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/write_file.json");
    let text = fs::read_to_string(&path).expect("write_file fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn temp_root() -> PathBuf {
    let id = CASE_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hermes_write_parity_{}_{}_{}",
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

/// Replace OS-specific temp paths in a JSON *string* result, matching the
/// generator's `json.dumps(path)[1:-1]` escaping. A no-op for outputs that
/// carry no path (the recorded WriteResult shape), kept for parity with the
/// read_file replay.
fn normalize(s: &str, root: &Path) -> String {
    let raw = root.to_string_lossy();
    let quoted = serde_json::to_string(&*raw).unwrap_or_default();
    let escaped = quoted.trim_matches('"');
    s.replace(escaped, "<TMP>").replace(&*raw, "<TMP>")
}

#[test]
fn write_file_outputs_match_python_byte_for_byte() {
    for case in fixture() {
        let name = case["name"].as_str().unwrap_or("case");
        let root = temp_root();
        let rel = case["rel_path"].as_str().unwrap_or("file.txt");
        let target = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));

        let content = match case["content"].as_str() {
            Some(c) => c.to_string(),
            None => "x".repeat(case["content_len"].as_u64().unwrap_or(1_000_001) as usize),
        };

        if let Some(pre) = case["pre_content"].as_str() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("create temp parent");
            }
            fs::write(&target, pre).expect("seed pre-existing file");
        }

        let registry = Registry::builtin(ToolContext {
            allowed_root: root.clone(),
            home: root.clone(),
            read_max_chars: 100_000,
        });
        let args = json!({"path": target.to_string_lossy(), "content": content}).to_string();
        let result = registry.call("write_file", &args);

        if case["expect_error"].as_bool().unwrap_or(false) {
            let err = result.expect_err("native guard refused the write");
            if name == "path_escape" {
                assert!(
                    err.to_string().contains("escapes the workspace root"),
                    "{name}"
                );
            } else {
                assert!(err.to_string().contains("content too large"), "{name}");
            }
            assert!(!target.exists(), "{name} must not create a file");
            cleanup(&root);
            continue;
        }

        let actual = result.expect("write_file succeeded");
        let actual = normalize(&actual, &root);
        let expected = normalize(case["expected"].as_str().unwrap_or(""), &root);
        assert_eq!(actual, expected, "case={name}");

        // The bytes on disk must be exactly the UTF-8 content requested.
        let on_disk = fs::read(&target).expect("written file exists");
        assert_eq!(
            on_disk,
            case["content"].as_str().unwrap_or("").as_bytes(),
            "case={name}"
        );
        cleanup(&root);
    }
}

fn cleanup(path: &Path) {
    if path.is_dir() {
        let _ = fs::remove_dir_all(path);
    }
}
