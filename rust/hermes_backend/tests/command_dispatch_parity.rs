//! Slice 1 Part B — `command.dispatch` RPC wired to the live slash runtime.
//!
//! `command.dispatch` `{name,arg}` is a MUTATING method served by `hermes_backend`
//! (NOT by `hermes_contracts::rpc_dispatch`; `write_methods_remain_unimplemented`
//! keeps `command.dispatch` `NotImplemented` in the deterministic contract layer).
//!
//! Honest mapping of the closed [`SlashResult`]:
//!   * `SlashResult::Executed { output }` -> JSON-RPC `result`, `dispatched:true`,
//!     `executed:true`, verbatim `output`, `canonical`, `args`. `executed:true` is
//!     emitted ONLY when a real [`SlashRuntime::execute`] ran and returned `Ok`.
//!   * `SlashResult::Refused(SlashRefusal)` -> typed JSON-RPC error, message =
//!     [`SlashRefusal::as_str`]: `unknown->unsupported_command`, `malformed->invalid_params`
//!     (+ JSONRPC_INVALID_PARAMS), `profile->profile_mismatch`, `capability->permission_denied`.
//!     `dispatched:false`, `executed:false`. The executor is NOT called.
//!   * `SlashResult::Failed(SlashError)` -> typed JSON-RPC error, static message,
//!     `dispatched:true`, `executed:false`. No executor text/secret echoed.
//!
//! No command text, argument, profile name, secret or executor error string is
//! ever echoed in a refusal or failure. No secrets, no side effects, no real
//! `~/.hermes`, no recorded state: registry + executor are injected in-memory.
//! `SlashFacts` here mirrors the bound-profile construction `gateway_server` uses.

use std::collections::{BTreeMap, BTreeSet};

use hermes_backend::live_slash_runtime::{
    CommandDispatchTarget, CommandSpec, SlashError, SlashFacts, SlashRefusal, SlashResult,
    SlashRuntime, command_dispatch_admission,
};
use hermes_backend::wire_gateway_bindings::{COMMAND_DISPATCH_METHOD, command_dispatch};
use serde_json::{Value, json};

fn id() -> Value {
    json!(7)
}

fn registry() -> BTreeMap<String, CommandSpec> {
    let mut registry = BTreeMap::new();
    registry.insert("echo".to_string(), CommandSpec::any());
    registry.insert("status".to_string(), CommandSpec::any());
    registry.insert(
        "whoami".to_string(),
        CommandSpec::for_capability("session:read"),
    );
    registry.insert("admin".to_string(), CommandSpec::for_profile("root"));
    registry
}

fn facts_for_profile(profile: &str) -> SlashFacts {
    SlashFacts {
        capabilities: BTreeSet::new(),
        actor_profile: (!profile.trim().is_empty()).then(|| profile.to_string()),
    }
}

fn runtime() -> SlashRuntime {
    SlashRuntime::new("default", registry(), |name, args, _profile| {
        Ok(json!({ "ran": name, "args": args }))
    })
}

fn failing_runtime() -> SlashRuntime {
    SlashRuntime::new("default", registry(), |_name, _args, _profile| {
        // Executor captures a secret internally; it must never reach the wire.
        Err(SlashError::ExecutorFailed)
    })
}

fn wire(response: &hermes_backend::gateway_transport::GatewayRpcResponse) -> String {
    serde_json::to_string(response).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// method identity + not-in-contracts
// ---------------------------------------------------------------------------

#[test]
fn method_name_is_command_dispatch() {
    assert_eq!(COMMAND_DISPATCH_METHOD, "command.dispatch");
}

#[test]
fn command_dispatch_is_not_registered_in_deterministic_contracts() {
    // Mutating method: NOT served by hermes_contracts::rpc_dispatch.
    // NB: `rpc_dispatch::RpcRequest` is a DISTINCT wire type from `hermes_contracts::RpcRequest`.
    let req = hermes_contracts::rpc_dispatch::RpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: "command.dispatch".to_string(),
        params: Some(json!({"name": "status"})),
    };
    let outcome = hermes_contracts::rpc_dispatch::dispatch(&req);
    assert_eq!(
        outcome,
        hermes_contracts::rpc_dispatch::DispatchOutcome::NotImplemented(
            "command.dispatch".to_string()
        ),
        "command.dispatch must stay NotImplemented in deterministic contracts"
    );
}

// ---------------------------------------------------------------------------
// Part A reuse: pure admission, no executor
// ---------------------------------------------------------------------------

#[test]
fn reuses_part_a_admission_without_executing() {
    let runtime = runtime();
    let facts = facts_for_profile("default");
    let target = command_dispatch_admission(
        "echo",
        "hello \"two words\"",
        &facts,
        runtime.profile(),
        runtime.registry(),
    );
    assert_eq!(
        target,
        Ok(CommandDispatchTarget {
            canonical: "echo".to_string(),
            args: vec!["hello".to_string(), "two words".to_string()],
        })
    );
}

// ---------------------------------------------------------------------------
// Executed: honest dispatched/executed, verbatim output
// ---------------------------------------------------------------------------

#[test]
fn executed_is_honest_and_maps_slash_result() {
    let response = command_dispatch(
        &runtime(),
        &id(),
        "echo",
        "hello world",
        &facts_for_profile("default"),
    );
    assert!(response.error.is_none(), "{response:?}");
    let result = response.result.clone().expect("result");
    assert_eq!(result["method"], json!("command.dispatch"));
    assert_eq!(result["canonical"], json!("echo"));
    assert_eq!(result["args"], json!(["hello", "world"]));
    assert_eq!(result["dispatched"], json!(true));
    assert_eq!(result["executed"], json!(true));
    assert_eq!(result["output"]["ran"], json!("echo"));
    assert_eq!(result["output"]["args"], json!(["hello", "world"]));
}

#[test]
fn executed_true_only_when_real_execute_ran() {
    // `executed:true` is present ONLY on the Executed path.
    let ok = command_dispatch(
        &runtime(),
        &id(),
        "status",
        "",
        &facts_for_profile("default"),
    );
    assert_eq!(ok.result.as_ref().expect("result")["executed"], json!(true));

    // unknown command: no executor, no executed flag on a result at all.
    let unknown = command_dispatch(&runtime(), &id(), "nope", "", &facts_for_profile("default"));
    assert!(unknown.result.is_none());
    assert!(unknown.error.is_some());
    assert!(!wire(&unknown).contains("\"executed\":true"));

    // executor failure: dispatched but NOT executed.
    let failed = command_dispatch(
        &failing_runtime(),
        &id(),
        "echo",
        "x",
        &facts_for_profile("default"),
    );
    assert!(failed.result.is_none());
    let err = failed.error.as_ref().expect("error");
    assert!(!wire(&failed).contains("\"executed\":true"));
    assert_eq!(err.data.as_ref().expect("data")["executed"], json!(false));
    assert_eq!(err.data.as_ref().expect("data")["dispatched"], json!(true));
}

// ---------------------------------------------------------------------------
// Refusals: exact mapping strings, no echo
// ---------------------------------------------------------------------------

#[test]
fn unknown_maps_to_unsupported_command() {
    let response = command_dispatch(
        &runtime(),
        &id(),
        "definitely-not-a-command",
        "",
        &facts_for_profile("default"),
    );
    let err = response.error.as_ref().expect("error");
    assert!(response.result.is_none());
    assert_eq!(err.message, "unsupported_command");
    assert_eq!(err.data.as_ref().expect("data")["dispatched"], json!(false));
    assert_eq!(err.data.as_ref().expect("data")["executed"], json!(false));
}

#[test]
fn malformed_maps_to_invalid_params() {
    // unterminated quote in `arg` -> SlashRefusal::Malformed -> invalid_params
    let response = command_dispatch(
        &runtime(),
        &id(),
        "echo",
        "\"unterminated",
        &facts_for_profile("default"),
    );
    let err = response.error.as_ref().expect("error");
    assert_eq!(err.message, "invalid_params");
    assert!(!wire(&response).contains("unterminated"));
}

#[test]
fn profile_maps_to_profile_mismatch() {
    // SlashFacts from bound profile; a foreign actor profile -> profile_mismatch.
    let facts = SlashFacts {
        capabilities: BTreeSet::new(),
        actor_profile: Some("other".to_string()),
    };
    let response = command_dispatch(&runtime(), &id(), "echo", "x", &facts);
    assert_eq!(
        response.error.as_ref().expect("error").message,
        "profile_mismatch"
    );
}

#[test]
fn capability_maps_to_permission_denied() {
    // `whoami` requires session:read; bound-profile facts carry no capability.
    let response = command_dispatch(
        &runtime(),
        &id(),
        "whoami",
        "",
        &facts_for_profile("default"),
    );
    assert_eq!(
        response.error.as_ref().expect("error").message,
        "permission_denied"
    );
}

#[test]
fn profile_gated_command_requires_matching_profile() {
    let response = command_dispatch(
        &runtime(),
        &id(),
        "admin",
        "",
        &facts_for_profile("default"),
    );
    assert_eq!(
        response.error.as_ref().expect("error").message,
        "profile_mismatch"
    );
}

#[test]
fn refusal_as_str_vocabulary_is_exact() {
    assert_eq!(SlashRefusal::UnknownCommand.as_str(), "unsupported_command");
    assert_eq!(SlashRefusal::Malformed.as_str(), "invalid_params");
    assert_eq!(SlashRefusal::EmptyCommand.as_str(), "invalid_params");
    assert_eq!(SlashRefusal::WrongProfile.as_str(), "profile_mismatch");
    assert_eq!(
        SlashRefusal::MissingCapability.as_str(),
        "permission_denied"
    );
}

// ---------------------------------------------------------------------------
// Failed: closed, no executor text
// ---------------------------------------------------------------------------

#[test]
fn executor_failure_is_closed_and_dispatched_not_executed() {
    let response = command_dispatch(
        &failing_runtime(),
        &id(),
        "echo",
        "x",
        &facts_for_profile("default"),
    );
    let err = response.error.as_ref().expect("error");
    assert!(response.result.is_none());
    assert_eq!(err.data.as_ref().expect("data")["dispatched"], json!(true));
    assert_eq!(err.data.as_ref().expect("data")["executed"], json!(false));
    // static message; no executor detail, no echoed arg
    assert_eq!(err.message, "slash executor failed");
    assert!(!wire(&response).contains("echo"));
}

// ---------------------------------------------------------------------------
// No secret echo
// ---------------------------------------------------------------------------

#[test]
fn no_secret_echo_on_any_outcome() {
    let secret = "sk-LIVE-COMMAND-DISPATCH-SECRET";
    let facts = facts_for_profile("default");

    // unknown command with secret arg
    let unknown = command_dispatch(&runtime(), &id(), "nope", secret, &facts);
    assert!(!wire(&unknown).contains(secret));

    // malformed with secret inside unterminated quote
    let malformed = command_dispatch(&runtime(), &id(), "echo", &format!("\"{secret}"), &facts);
    assert!(!wire(&malformed).contains(secret));

    // unknown command name containing a secret
    let unknown_name = command_dispatch(&runtime(), &id(), secret, "", &facts);
    assert!(!wire(&unknown_name).contains(secret));

    // executor failure
    let failed = command_dispatch(&failing_runtime(), &id(), "echo", secret, &facts);
    assert!(!wire(&failed).contains(secret));

    // profile mismatch with secret-ish profile
    let foreign = SlashFacts {
        capabilities: BTreeSet::new(),
        actor_profile: Some(secret.to_string()),
    };
    let mismatch = command_dispatch(&runtime(), &id(), "echo", "x", &foreign);
    assert!(!wire(&mismatch).contains(secret));
}

// ---------------------------------------------------------------------------
// SlashResult mapping is faithful
// ---------------------------------------------------------------------------

#[test]
fn slash_result_variants_map_to_distinct_wire_outcomes() {
    // The three closed SlashResult variants map to disjoint honest outcomes.
    let executed = command_dispatch(&runtime(), &id(), "echo", "", &facts_for_profile("default"));
    assert!(executed.error.is_none() && executed.result.is_some());

    let refused = command_dispatch(&runtime(), &id(), "nope", "", &facts_for_profile("default"));
    assert!(refused.result.is_none() && refused.error.is_some());
    assert!(!wire(&refused).contains("\"executed\":true"));

    let failed = command_dispatch(
        &failing_runtime(),
        &id(),
        "echo",
        "",
        &facts_for_profile("default"),
    );
    assert!(failed.result.is_none() && failed.error.is_some());
    assert!(!wire(&failed).contains("\"executed\":true"));
}

// reference SlashResult so the import is exercised as documentation
#[test]
fn slash_result_type_is_the_mapped_type() {
    let runtime = runtime();
    let parse = runtime.parse("/echo hi");
    let result: SlashResult = runtime.execute(&parse, &facts_for_profile("default"));
    assert!(result.is_executed());
    assert!(!result.is_refused());
    assert!(!result.is_failed());
}
