//! Byte-equal replay of recorded Python runtime-path fixtures.
//!
//! Fixture source: `migration/gen_runtime_paths_fixtures.py` records the
//! pinned Python's results into `migration/fixtures/runtime_paths.json`.
//! The Python source of truth is `pm.environments` (the module the frozen
//! `hermes_cli/runtime_paths.py` facade re-exports from) plus
//! `hermes_constants._hermes_root_of`; every impure seam is injected.

use std::fs;
use std::path::PathBuf;

use hermes_providers::runtime_paths::{
    PathFacts, Platform, activation_inputs_dir, dependency_home_root, hermes_root_of,
    install_state_dir, installs_root, platform_default_hermes_home, resolve_paths,
    runtime_facts_path, site_packages, venv_bin_dir, venv_python,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/runtime_paths.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_runtime_paths_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn platform(case: &Value) -> Platform {
    Platform::from_tag(case["platform"].as_str().expect("platform tag"))
}

fn opt_str<'a>(case: &'a Value, key: &str) -> Option<&'a str> {
    case.get(key).and_then(Value::as_str)
}

fn str_field<'a>(case: &'a Value, key: &str) -> &'a str {
    case[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing string {key}"))
}

fn version(case: &Value) -> (u32, u32) {
    match case.get("python_version").and_then(Value::as_array) {
        Some(values) => (
            values[0].as_u64().expect("major") as u32,
            values[1].as_u64().expect("minor") as u32,
        ),
        None => (0, 0), // Windows ignores the version.
    }
}

#[test]
fn platform_default_home_parity() {
    for case in fixture()["platform_default_home"]
        .as_array()
        .expect("array")
    {
        let facts = PathFacts {
            platform: platform(case),
            local_appdata: opt_str(case, "local_appdata").map(str::to_string),
            user_home: str_field(case, "user_home").to_string(),
            data_dir_suffix: str_field(case, "suffix").to_string(),
            ..PathFacts::new()
        };
        assert_eq!(
            platform_default_hermes_home(&facts),
            str_field(case, "expected"),
            "case={case}"
        );
    }
}

#[test]
fn hermes_root_parity() {
    for case in fixture()["hermes_root"].as_array().expect("array") {
        assert_eq!(
            hermes_root_of(
                str_field(case, "native_home"),
                opt_str(case, "env_path"),
                platform(case),
            ),
            str_field(case, "expected"),
            "case={case}"
        );
    }
}

#[test]
fn dependency_home_root_parity() {
    for case in fixture()["dependency_home_root"].as_array().expect("array") {
        let facts = PathFacts {
            platform: platform(case),
            native_home: str_field(case, "native_home").to_string(),
            home_override: opt_str(case, "home_override").map(str::to_string),
            ..PathFacts::new()
        };
        assert_eq!(
            dependency_home_root(&facts),
            str_field(case, "expected"),
            "case={case}"
        );
    }
}

#[test]
fn install_paths_parity() {
    for case in fixture()["install_paths"].as_array().expect("array") {
        let facts = PathFacts {
            platform: platform(case),
            install_home_root: str_field(case, "home_root").to_string(),
            install_key: str_field(case, "install_key").to_string(),
            ..PathFacts::new()
        };
        // Derive installs_root from the recorded install_state_dir (which strips the key),
        // rather than hand-computing from raw home_root — Python normalizes away "." segments.
        let expected_installs_root = str_field(case, "install_state_dir")
            .rsplit_once('\\')
            .map(|(root, _)| root)
            .unwrap_or_else(|| str_field(case, "install_state_dir"));
        assert_eq!(installs_root(&facts), expected_installs_root, "case={case}");
        assert_eq!(
            install_state_dir(&facts),
            str_field(case, "install_state_dir"),
            "case={case}"
        );
        assert_eq!(
            runtime_facts_path(&facts),
            str_field(case, "runtime_facts_path"),
            "case={case}"
        );
        assert_eq!(
            activation_inputs_dir(&facts),
            str_field(case, "activation_inputs_dir"),
            "case={case}"
        );

        let verdict = resolve_paths(&facts);
        assert_eq!(verdict.installs_root, installs_root(&facts), "case={case}");
        assert_eq!(
            verdict.install_state_dir,
            str_field(case, "install_state_dir"),
            "case={case}"
        );
        assert_eq!(
            verdict.runtime_facts_path,
            str_field(case, "runtime_facts_path"),
            "case={case}"
        );
        assert_eq!(
            verdict.activation_inputs_dir,
            str_field(case, "activation_inputs_dir"),
            "case={case}"
        );
    }
}

#[test]
fn venv_layout_parity() {
    for case in fixture()["venv_layout"].as_array().expect("array") {
        let venv = str_field(case, "venv");
        let plat = platform(case);
        let ver = version(case);
        assert_eq!(
            venv_bin_dir(venv, plat),
            str_field(case, "bin_dir"),
            "case={case}"
        );
        assert_eq!(
            venv_python(venv, plat),
            str_field(case, "python"),
            "case={case}"
        );
        assert_eq!(
            site_packages(venv, plat, ver),
            str_field(case, "site_packages"),
            "case={case}"
        );

        let facts = PathFacts {
            platform: plat,
            venv: venv.to_string(),
            python_version: ver,
            ..PathFacts::new()
        };
        let verdict = resolve_paths(&facts);
        assert_eq!(
            verdict.venv_bin_dir,
            str_field(case, "bin_dir"),
            "case={case}"
        );
        assert_eq!(
            verdict.venv_python,
            str_field(case, "python"),
            "case={case}"
        );
        assert_eq!(
            verdict.site_packages,
            str_field(case, "site_packages"),
            "case={case}"
        );
    }
}
