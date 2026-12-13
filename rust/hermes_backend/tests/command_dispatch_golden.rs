//! Slice 1 Part B — recorded golden + freshness for `command.dispatch`.
//!
//! Replays `migration/fixtures/command_dispatch.json`, a sanitized recorded
//! fixture generated from the real [`command_dispatch`] mapping (no secrets, no
//! side effects, no real `~/.hermes`, no temp/copy state.db — registry + executor
//! are injected in-memory). Freshness re-derives the document in-memory and
//! asserts it is byte-identical to the committed fixture (regenerate, never
//! hand-edit). Not a source-reading test: it checks observable output, not code.
//!
//! Regenerate:
//!   `migration/gen_command_dispatch_fixtures.py`
//!   (or `REGENERATE_COMMAND_DISPATCH_FIXTURE=1 cargo test -p hermes_backend --test command_dispatch_golden`)

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_transport::GatewayRpcResponse;
use hermes_backend::live_slash_runtime::{CommandSpec, SlashError, SlashFacts, SlashRuntime};
use hermes_backend::wire_gateway_bindings::{COMMAND_DISPATCH_METHOD, command_dispatch};
use serde_json::{Value, json};

const FIXTURE_ENV: &str = "REGENERATE_COMMAND_DISPATCH_FIXTURE";

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/command_dispatch.json")
}

fn registry() -> BTreeMap<String, CommandSpec> {
    let mut registry = BTreeMap::new();
    registry.insert("echo".to_string(), CommandSpec::any());
    registry.insert("status".to_string(), CommandSpec::any());
    registry.insert(
        "whoami".to_string(),
        CommandSpec::for_capability("session:read"),
    );
    registry
}

fn facts() -> SlashFacts {
    SlashFacts {
        capabilities: BTreeSet::new(),
        actor_profile: Some("default".to_string()),
    }
}

fn ok_runtime() -> SlashRuntime {
    SlashRuntime::new("default", registry(), |name, args, _profile| {
        Ok(json!({ "ran": name, "args": args }))
    })
}

fn failing_runtime() -> SlashRuntime {
    SlashRuntime::new("default", registry(), |_name, _args, _profile| {
        Err(SlashError::ExecutorFailed)
    })
}

fn case(
    name: &str,
    req_name: &str,
    arg: &str,
    facts: &SlashFacts,
    runtime: &SlashRuntime,
) -> Value {
    let response: GatewayRpcResponse = command_dispatch(runtime, &json!(1), req_name, arg, facts);
    json!({
        "name": name,
        "request": { "name": req_name, "arg": arg },
        "response": serde_json::to_value(&response).unwrap_or(Value::Null),
    })
}

/// Deterministic, secret-free recorded document. Re-derivable in-memory.
fn golden_document() -> Value {
    let runtime = ok_runtime();
    let failing = failing_runtime();
    let base = facts();
    let foreign = SlashFacts {
        capabilities: BTreeSet::new(),
        actor_profile: Some("other".to_string()),
    };
    let cases = vec![
        case("executed_bare", "status", "", &base, &runtime),
        case(
            "executed_with_args",
            "echo",
            "hello \"two words\"",
            &base,
            &runtime,
        ),
        case(
            "unknown_unsupported_command",
            "not-a-command",
            "",
            &base,
            &runtime,
        ),
        case(
            "malformed_invalid_params",
            "echo",
            "\"unterminated",
            &base,
            &runtime,
        ),
        case("profile_mismatch", "echo", "x", &foreign, &runtime),
        case(
            "permission_denied_capability",
            "whoami",
            "",
            &base,
            &runtime,
        ),
        case("executor_failed", "echo", "x", &base, &failing),
    ];
    json!({
        "schema": "hermes-command-dispatch-v1",
        "method": COMMAND_DISPATCH_METHOD,
        "source": "hermes_backend::wire_gateway_bindings::command_dispatch (live SlashRuntime; injected registry + in-memory executor)",
        "partial": "No secrets; no side effects; no real ~/.hermes; no state.db; temp/copy only; injected facts; closed no-secret SlashResult.",
        "profile": "default",
        "refusal_vocabulary": {
            "unknown": "unsupported_command",
            "malformed": "invalid_params",
            "profile": "profile_mismatch",
            "capability": "permission_denied"
        },
        "honesty": "executed:true only when a real SlashRuntime::execute returned Ok; dispatched reflects whether the executor ran; no fabricated success",
        "cases": cases,
    })
}

#[test]
fn replay_recorded_golden_byte_exact() {
    let path = fixture_path();
    let text = fs::read_to_string(&path).expect("command.dispatch fixture exists");
    let recorded: Value = serde_json::from_str(&text).expect("fixture is JSON");
    assert_eq!(
        recorded["schema"].as_str(),
        Some("hermes-command-dispatch-v1")
    );
    assert_eq!(recorded["method"].as_str(), Some(COMMAND_DISPATCH_METHOD));
    // no secrets anywhere in the recorded artifact
    let raw = serde_json::to_string(&recorded).unwrap_or_default();
    assert!(!raw.contains("sk-"), "no secrets in recorded fixture");
    assert!(!raw.to_lowercase().contains("api_key"));
    // every recorded case is re-derivable + byte-exact
    let regenerated = golden_document();
    assert_eq!(
        regenerated, recorded,
        "committed fixture is stale; regenerate"
    );
}

#[test]
fn freshness_regenerate_matches_committed() {
    let regenerated_text =
        serde_json::to_string_pretty(&golden_document()).unwrap_or_default() + "\n";
    let path = fixture_path();
    if std::env::var(FIXTURE_ENV).is_ok() {
        fs::write(&path, &regenerated_text).expect("write fixture");
    }
    let committed = fs::read_to_string(&path).expect("fixture exists");
    assert_eq!(
        committed.trim(),
        regenerated_text.trim(),
        "regenerated document differs from committed fixture; run gen_command_dispatch_fixtures.py"
    );
}

#[test]
fn recorded_cases_carry_honest_mapping() {
    let doc = golden_document();
    let cases = doc["cases"].as_array().expect("cases");
    let find = |n: &str| {
        cases
            .iter()
            .find(|c| c["name"].as_str() == Some(n))
            .unwrap_or_else(|| panic!("case {n}"))
    };
    // executed honest
    let exec = &find("executed_with_args")["response"];
    assert_eq!(exec["result"]["executed"], json!(true));
    assert_eq!(exec["result"]["dispatched"], json!(true));
    assert!(exec["error"].is_null());
    // refusals honest + named
    let unknown = &find("unknown_unsupported_command")["response"];
    assert_eq!(unknown["error"]["message"], json!("unsupported_command"));
    assert!(!unknown.to_string().contains("\"executed\":true"));
    let malformed = &find("malformed_invalid_params")["response"];
    assert_eq!(malformed["error"]["message"], json!("invalid_params"));
    let profile = &find("profile_mismatch")["response"];
    assert_eq!(profile["error"]["message"], json!("profile_mismatch"));
    let capability = &find("permission_denied_capability")["response"];
    assert_eq!(capability["error"]["message"], json!("permission_denied"));
    // executor failure honest
    let failed = &find("executor_failed")["response"];
    assert_eq!(failed["error"]["data"]["dispatched"], json!(true));
    assert_eq!(failed["error"]["data"]["executed"], json!(false));
    assert!(!failed.to_string().contains("\"executed\":true"));
}
