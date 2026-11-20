//! F4-Tools batch D — byte-parity replay of the native `browser_exec`,
//! `browser_vault` and `vision_analyze` handlers against outputs recorded from
//! the pinned Python (see `migration/gen_browser_vision_fixtures.py`).
//!
//! All side effects are injected: the sink returns the fixture's recorded
//! payload (harness run result, timeout/launch signal, page-op result or
//! vision stage pair), so no browser, CDP endpoint, download or model call is
//! touched. Production's `Registry::builtin` intentionally has no runners and
//! is asserted to fail closed for every seam.
//!
//! The recording embeds the generator's throwaway HERMES_HOME (browser
//! workspace paths) and workdir (the credential-file refusal path); the
//! recorded strings are substituted with this test's roots before comparing.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use hermes_backend::tools::{CommandSink, SinkRequest};
use hermes_backend::{Registry, ToolContext};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/browser_vision.json");
    let text = fs::read_to_string(&path).expect("browser_vision fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

struct Roots {
    home: PathBuf,
    workdir: PathBuf,
}

fn temp_roots(_case: &str) -> Roots {
    // No digits in the temp path: the production error classifier matches
    // billing hints like "402" as substrings, so a random numeric pid/nanos
    // suffix can flip the expected message for path-refusal cases.
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let suffix: String = (0..4)
        .map(|shift| char::from(b'a' + ((((n >> (shift * 5)) & 0x1f) % 26) as u8)))
        .collect();
    let base = std::env::temp_dir().join(format!("hermes_bv_parity_case{suffix}"));
    let home = base.join("home");
    let workdir = base.join("workdir");
    fs::create_dir_all(&home)
        .unwrap_or_else(|e| panic!("create temp home {:?}: {e}", home.display()));
    fs::create_dir_all(&workdir)
        .unwrap_or_else(|e| panic!("create temp workdir {:?}: {e}", workdir.display()));
    Roots { home, workdir }
}

impl Drop for Roots {
    fn drop(&mut self) {
        if let Some(base) = self.workdir.parent() {
            let _ = fs::remove_dir_all(base);
        }
    }
}

fn context(roots: &Roots) -> ToolContext {
    ToolContext {
        allowed_root: roots.workdir.clone(),
        home: roots.home.clone(),
        read_max_chars: 100_000,
    }
}

/// The fixture input files the vision cases read, mirroring the generator's
/// workdir. Only the header bytes matter to the native sniff; the recorded
/// post-guard outcomes ride in the sink payloads.
fn write_workdir_files(workdir: &Path) {
    const PNG_HEADER: &[u8] =
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x08\x00\x00\x00\x08";
    fs::write(workdir.join("tiny.png"), PNG_HEADER).expect("write tiny.png");
    fs::write(workdir.join("plain.txt"), b"plain text bytes, not an image")
        .expect("write plain.txt");
    fs::write(workdir.join(".env"), b"SECRET=1\n").expect("write .env");
    fs::write(
        workdir.join("big.png"),
        [PNG_HEADER, b"0123456789abcdef"].concat(),
    )
    .expect("write big.png");
    fs::write(
        workdir.join("tiny.bmp"),
        b"BM\x00\x00\x00\x00not-really-a-bmp",
    )
    .expect("write tiny.bmp");
    for (name, major) in [
        ("heic_brand.img", b"heic".as_slice()),
        ("avif_brand.img", b"avif".as_slice()),
    ] {
        let body = [
            b"ftyp".as_slice(),
            major,
            b"\x00\x00\x00\x00".as_slice(),
            major,
            b"mif1".as_slice(),
        ]
        .concat();
        let size = (body.len() as u32).to_be_bytes();
        fs::write(
            workdir.join(name),
            [size.as_slice(), body.as_slice()].concat(),
        )
        .expect("write brand file");
    }
}

/// The recording embeds the generator's throwaway roots; swap them for ours.
/// The recorded tool results are JSON documents, so their path bytes are
/// backslash-escaped and the substitution matches the escaped form.
fn substitute(expected: &str, meta: &Value, roots: &Roots) -> String {
    fn json_escaped(path: &str) -> String {
        path.replace('\\', "\\\\")
    }
    let home = json_escaped(meta["hermes_home"].as_str().unwrap_or(""));
    let workdir = json_escaped(meta["workdir"].as_str().unwrap_or(""));
    expected
        .replace(&home, &json_escaped(&roots.home.to_string_lossy()))
        .replace(&workdir, &json_escaped(&roots.workdir.to_string_lossy()))
}

fn registry_with(raw: Option<Value>, roots: &Roots) -> Registry {
    let sink: CommandSink = Arc::new(move |_request: &SinkRequest| match &raw {
        Some(value) => Ok(value.clone()),
        None => panic!("case reached a seam without a recorded payload"),
    });
    Registry::builtin_with_sink(context(roots), sink)
}

fn registry_with_named(raw: Option<Value>, roots: &Roots, case: &'static str) -> Registry {
    let sink: CommandSink = Arc::new(move |request: &SinkRequest| match &raw {
        Some(value) => Ok(value.clone()),
        None => panic!(
            "case {case} reached the {:?} seam without a recorded payload",
            request.tool
        ),
    });
    Registry::builtin_with_sink(context(roots), sink)
}

/// Cases whose recorded refusal depends on a cap the fixture patched down
/// (see the fixture meta notes); the guards are exercised separately below
/// against the production thresholds.
const PATCHED_CAP_CASES: [&str; 2] = ["data_url_oversized", "file_oversized"];

#[test]
fn browser_vision_outputs_match_python_byte_for_byte() {
    let fixture = fixture();
    let meta = fixture["meta"].clone();
    for case in fixture["cases"].as_array().expect("cases is an array") {
        let name = case["name"].as_str().unwrap_or("case").to_string();
        let static_name: &'static str = Box::leak(name.clone().into_boxed_str());
        if PATCHED_CAP_CASES.contains(&static_name) {
            continue;
        }
        let tool = case["tool"].as_str().unwrap_or("");
        let arguments = serde_json::to_string(&case["args"]).expect("args serialize");
        let roots = temp_roots(&name);
        write_workdir_files(&roots.workdir);

        let actual = registry_with_named(case.get("raw").cloned(), &roots, static_name)
            .call(tool, &arguments)
            .unwrap_or_else(|error| panic!("case={name} tool call failed: {error}"));
        let expected = substitute(case["expected"].as_str().unwrap_or(""), &meta, &roots);
        assert_eq!(actual, expected, "case={name}");

        drop(roots);
    }
}

#[test]
fn size_cap_guards_match_python_message_bytes() {
    // data: URL ingest cap (50 MB): the guard arithmetic is
    // `(len(payload) * 3) // 4 > cap`, before any decoding.
    let fixture = fixture();
    let recorded = fixture["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|case| case["name"] == "data_url_oversized")
        .expect("data_url_oversized recorded")
        .clone();
    let oversized_payload = "A".repeat(69_905_068);
    let mut args = recorded["args"].clone();
    args["image_url"] = Value::String(format!("data:image/png;base64,{oversized_payload}"));
    let roots = temp_roots("data_url_cap");
    let actual = registry_with(None, &roots)
        .call(
            "vision_analyze",
            &serde_json::to_string(&args).expect("args"),
        )
        .expect("guard result");
    assert_eq!(
        actual,
        recorded["expected"].as_str().unwrap_or(""),
        "data URL cap"
    );
    drop(roots);

    // Host file read cap (250 MB): a sparse file trips the stat check before
    // any bytes are read.
    let recorded = fixture["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|case| case["name"] == "file_oversized")
        .expect("file_oversized recorded")
        .clone();
    let roots = temp_roots("file_cap");
    let sparse = roots.workdir.join("big.png");
    let file = fs::File::create(&sparse).expect("create sparse file");
    file.set_len(250 * 1024 * 1024 + 1)
        .expect("set sparse length");
    drop(file);
    let actual = registry_with(None, &roots)
        .call(
            "vision_analyze",
            &serde_json::to_string(&recorded["args"]).expect("args"),
        )
        .expect("guard result");
    assert_eq!(
        actual,
        recorded["expected"].as_str().unwrap_or(""),
        "file cap"
    );
    drop(roots);
}

#[test]
fn pinned_schemas_match_recorded_bytes() {
    let fixture = fixture();
    let roots = temp_roots("schemas");
    let specs = registry_with(None, &roots).specs();
    // vision_analyze is absent from get_tool_definitions() in the recorded
    // hermetic home (no vision client); its schema is pinned from the
    // VISION_ANALYZE_SCHEMA constant instead (see the fixture meta).
    for (name, pinned) in [
        ("browser_exec", &fixture["schemas"]["browser_exec"]),
        ("browser_vault", &fixture["schemas"]["browser_vault"]),
        ("vision_analyze", &fixture["vision_schema"]),
    ] {
        let spec = specs
            .iter()
            .find(|spec| spec.function.name == name)
            .unwrap_or_else(|| panic!("{name} is registered"));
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
    let _ = fs::remove_dir_all(roots.workdir.parent().expect("base"));
}

#[test]
fn browser_vision_tools_are_registered() {
    let roots = temp_roots("registration");
    let registry = registry_with(None, &roots);
    for name in ["browser_exec", "browser_vault", "vision_analyze"] {
        assert!(registry.names().contains(&name), "{name} is registered");
    }
    drop(roots);
}

#[test]
fn production_registry_answers_pure_surfaces_and_fails_closed_at_seams() {
    let fixture = fixture();
    let meta = fixture["meta"].clone();
    let recorded = fixture["cases"].as_array().expect("cases").clone();
    let by_name = |name: &str| {
        recorded
            .iter()
            .find(|case| case["name"] == name)
            .unwrap_or_else(|| panic!("{name} recorded"))
            .clone()
    };
    let roots = temp_roots("fail_closed");
    write_workdir_files(&roots.workdir);
    let registry = Registry::builtin(context(&roots));

    // Pure, side-effect-free surfaces answer exactly like Python's hermetic
    // shape even without any runner wired (sink-fed cases are excluded; they
    // are covered by the byte-replay test with the fake runner).
    for name in [
        "missing_code",
        "blank_code",
        "non_string_code",
        "blocked_metadata_ip",
        "blocked_metadata_hostname",
        "blocked_secret_url",
        "blocked_secret_url_decoded",
        "invalid_session_name",
        "invalid_session_before_local_refusal",
        "local_without_consent",
    ] {
        let case = by_name(name);
        if case.get("raw").is_some() {
            continue;
        }
        let expected = substitute(case["expected"].as_str().unwrap_or(""), &meta, &roots);
        let actual = registry
            .call(
                case["tool"].as_str().unwrap_or(""),
                &serde_json::to_string(&case["args"]).expect("args"),
            )
            .expect("pure surface is a JSON result");
        assert_eq!(actual, expected, "pure surface {name}");
    }
    for name in [
        "missing_action",
        "unknown_action_bogus",
        "list_empty_store",
        "unlock_unknown_backend",
        "fill_unknown_handle",
        "fill_invalid_target",
    ] {
        let case = by_name(name);
        let expected = substitute(case["expected"].as_str().unwrap_or(""), &meta, &roots);
        let actual = registry
            .call(
                case["tool"].as_str().unwrap_or(""),
                &serde_json::to_string(&case["args"]).expect("args"),
            )
            .expect("pure surface is a JSON result");
        assert_eq!(actual, expected, "pure surface {name}");
    }
    for name in [
        "missing_image_url",
        "blank_image_url",
        "non_string_image_url",
        "unsupported_scheme",
        "data_url_not_base64",
        "data_url_incorrect_padding",
        "data_url_invalid_chars",
        "data_url_not_an_image",
        "data_url_svg_no_rasterizer",
        "http_loopback_blocked",
        "http_metadata_ip_blocked",
        "http_metadata_hostname_blocked",
        "path_not_found",
        "path_credential_env_blocked",
        "path_not_an_image",
        "region_shape_not_a_list",
        "region_shape_bool_entry",
        "png_heic_brand_no_decoder",
        "png_avif_brand_no_decoder",
        "bmp_no_converter",
    ] {
        let case = by_name(name);
        let expected = substitute(case["expected"].as_str().unwrap_or(""), &meta, &roots);
        let actual = registry
            .call(
                case["tool"].as_str().unwrap_or(""),
                &serde_json::to_string(&case["args"]).expect("args"),
            )
            .expect("pure surface is a JSON result");
        assert_eq!(actual, expected, "pure surface {name}");
    }

    // Every seam fails closed with its typed error when no runner is wired.
    for (tool, arguments, seam) in [
        (
            "browser_exec",
            r#"{"code":"print(1)"}"#,
            "browser_exec: no browser runner configured",
        ),
        (
            "browser_vault",
            r#"{"action":"save_login"}"#,
            "browser_vault: no browser runner configured",
        ),
        (
            "vision_analyze",
            r#"{"image_url":"https://example.com/pic.png","question":"q"}"#,
            "vision_analyze: no vision analyzer configured",
        ),
    ] {
        let error = registry
            .call(tool, arguments)
            .expect_err("side-effecting tools must fail closed");
        assert!(
            error.to_string().contains(seam),
            "unexpected error for {tool}: {error}"
        );
    }
    drop(roots);
}

#[test]
fn malformed_sink_payloads_fail_closed_with_typed_errors() {
    let roots = temp_roots("payloads");
    write_workdir_files(&roots.workdir);

    let sink: CommandSink = Arc::new(|_request: &SinkRequest| Ok(json!({"stdout": "x"})));
    let registry = Registry::builtin_with_sink(context(&roots), sink);
    let error = registry
        .call("browser_exec", r#"{"code":"print(1)"}"#)
        .expect_err("a payload without returncode must fail closed");
    assert!(
        error.to_string().contains("no integer 'returncode'"),
        "unexpected error: {error}"
    );

    let sink: CommandSink = Arc::new(|_request: &SinkRequest| Ok(json!("not an object")));
    let registry = Registry::builtin_with_sink(context(&roots), sink);
    let error = registry
        .call(
            "vision_analyze",
            r#"{"image_url":"tiny.png","question":"q"}"#,
        )
        .expect_err("a non-object analyzer payload must fail closed");
    assert!(
        error.to_string().contains("non-object payload"),
        "unexpected error: {error}"
    );
    let error = registry
        .call("browser_vault", r#"{"action":"save_login"}"#)
        .expect_err("a non-object page-op payload must fail closed");
    assert!(
        error.to_string().contains("non-object result"),
        "unexpected error: {error}"
    );
    drop(roots);
}

#[test]
fn python_only_reference_cases_stay_documented() {
    let fixture = fixture();
    let cases = fixture["python_only_cases"]
        .as_array()
        .expect("python_only_cases");
    assert_eq!(cases.len(), 7, "python-only reference cases");
    let mut names: Vec<&str> = cases.iter().filter_map(|c| c["name"].as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 7, "python-only case names are unique");
    for case in cases {
        assert!(
            case.get("why")
                .and_then(Value::as_str)
                .is_some_and(|why| !why.is_empty()),
            "every python-only case documents why: {}",
            case["name"]
        );
    }
}
