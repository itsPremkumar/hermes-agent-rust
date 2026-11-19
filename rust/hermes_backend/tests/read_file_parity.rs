//! F4.2 — byte-parity replay of the native `read_file` handler against outputs
//! recorded from the pinned Python `tools.file_tools.read_file_tool`.
//! All inputs are recreated in unique temp directories; no user state is read.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use hermes_backend::{Registry, ToolContext};
use serde_json::Value;

static CASE_ID: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> Vec<Value> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/read_file.json");
    let text = fs::read_to_string(&path).expect("read_file fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn temp_root() -> PathBuf {
    let id = CASE_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hermes_read_parity_{}_{}_{}",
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

#[test]
fn read_file_outputs_match_python_byte_for_byte() {
    for case in fixture() {
        let name = case["name"].as_str().unwrap_or("case");
        let root = temp_root();
        let rel = case["rel_path"].as_str().unwrap_or("file.txt");
        let target = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create temp parent");
        }
        if let Some(content) = case["content"].as_str() {
            fs::write(&target, content).expect("write temp file");
        }

        let registry = Registry::builtin(ToolContext {
            allowed_root: root.clone(),
            home: root.clone(),
            read_max_chars: case["max_chars"].as_u64().unwrap_or(100_000) as usize,
        });
        let args = serde_json::json!({
            "path": target.to_string_lossy(),
            "offset": case["offset"].as_u64().unwrap_or(1),
            "limit": case["limit"].as_u64().unwrap_or(2000),
        })
        .to_string();

        let actual = registry
            .call("read_file", &args)
            .expect("read_file succeeded");
        if case["content"].is_null() {
            // The missing-file message embeds an OS-specific temp path. Compare
            // every other field byte-for-byte and check the path shape only.
            let got: Value = serde_json::from_str(&actual).expect("actual is JSON");
            let want: Value = serde_json::from_str(case["expected"].as_str().unwrap_or(""))
                .expect("expected is JSON");
            let mut got_cmp = got.clone();
            let mut want_cmp = want.clone();
            if let Some(obj) = got_cmp.as_object_mut() {
                obj.remove("error");
            }
            if let Some(obj) = want_cmp.as_object_mut() {
                obj.remove("error");
            }
            assert_eq!(got_cmp, want_cmp, "case={name}");
            let err = got["error"].as_str().unwrap_or("");
            assert!(
                err.starts_with("File not found: ") && err.ends_with("missing.txt"),
                "case={name} error={err}"
            );
        } else {
            assert_eq!(
                actual,
                case["expected"].as_str().unwrap_or(""),
                "case={name}"
            );
        }
        cleanup(&root);
    }
}

fn cleanup(path: &Path) {
    if path.is_dir() {
        let _ = fs::remove_dir_all(path);
    }
}
