//! Pure decision core for the system / diagnostics / agent JSON-RPC family (batch D).
//!
//! This module owns a table-driven dispatch for twelve methods that do not belong to any
//! existing single core:
//!
//! * `gateway.ping`, `client.capabilities` — already served by [`crate::gateway_transport`];
//! * `runtime.describe`, `commands.catalog` — already served by [`crate::gateway_boot`];
//! * `setup.runtime_check`, `model.options` — already served by [`crate::gateway_desktop`];
//! * `diagnostics.status`, `agent.status`, `completion.status` — read-only projections of
//!   injected facts, owned here;
//! * `logs.tail`, `update.check`, `agent.stop` — side-effecting / host-backed verbs, owned
//!   by the caller and fail-closed here.
//!
//! Like the rest of the backend, this is a **decision core only**. It opens no socket, reads
//! no clock, environment, config file, profile home, credential store or state.db, spawns no
//! child and starts no turn. Every value is injected in [`RpcFactsD`]; the wire envelope comes
//! from [`crate::gateway_transport`]. Nothing here invents a version string, commit, model row
//! or catalog entry: a missing fact is a typed `-32000` refusal, never a fabricated result.
//!
//! # Delegation branch vs built-in branch (the parent chooses)
//!
//! For the six methods already owned by the canonical cores there are two supported branches:
//!
//! 1. **Thin delegation seam.** Fill the matching slot in [`DelegatesD`] (or one of the three
//!    backing closures in [`RpcFactsD`] for the side-effecting verbs) with a closure that calls
//!    the canonical dispatcher — e.g. `|req| crate::gateway_boot::dispatch(&boot_facts,
//!    req).response`. `dispatch_d` calls the closure first and returns its response verbatim.
//!    The parent can therefore keep one canonical core as the single source of truth.
//! 2. **Built-in from injected facts.** Leave the slot empty. The built-in handler calls those
//!    same canonical dispatchers with the injected [`crate::gateway_transport::GatewayFacts`],
//!    [`crate::gateway_boot::BootFacts`] or [`crate::gateway_desktop::DesktopFacts`]. No decision
//!    logic is duplicated here; only the wiring is.
//!
//! Both branches produce identical wire shapes. The parent picks by injecting (or not injecting)
//! the closures; only side-effecting verbs have no built-in implementation at all.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! * `logs.tail`, `update.check` and `agent.stop` never read a log file, contact an update
//!   service or signal a process. Without an injected closure they answer `-32000` (fail closed).
//! * `diagnostics.status`, `agent.status` and `completion.status` project injected facts only;
//!   they run no health probe, subscription or turn inspection. A completion status is checked
//!   against the canonical [`crate::gateway_turn::COMPLETION_STATUSES`] vocabulary.
//! * `diagnostics.status` refuses when neither an injected version nor an injected commit is
//!   available — this core never manufactures an identity stamp.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::gateway_boot::{BootFacts, dispatch as boot_dispatch};
use crate::gateway_desktop::{DesktopFacts, dispatch as desktop_dispatch};
use crate::gateway_transport::{
    GatewayFacts, GatewayRpcRequest, GatewayRpcResponse, JSONRPC_INVALID_PARAMS,
    dispatch as transport_dispatch, error_envelope, method_not_found_envelope, success_envelope,
};
use crate::gateway_turn::COMPLETION_STATUSES;

// ---------------------------------------------------------------------------
// Method names (table keys, not if-chains)
// ---------------------------------------------------------------------------

pub const METHOD_GATEWAY_PING: &str = "gateway.ping";
pub const METHOD_RUNTIME_DESCRIBE: &str = "runtime.describe";
pub const METHOD_SETUP_RUNTIME_CHECK: &str = "setup.runtime_check";
pub const METHOD_MODEL_OPTIONS: &str = "model.options";
pub const METHOD_COMMANDS_CATALOG: &str = "commands.catalog";
pub const METHOD_CLIENT_CAPABILITIES: &str = "client.capabilities";
pub const METHOD_DIAGNOSTICS_STATUS: &str = "diagnostics.status";
pub const METHOD_LOGS_TAIL: &str = "logs.tail";
pub const METHOD_UPDATE_CHECK: &str = "update.check";
pub const METHOD_AGENT_STATUS: &str = "agent.status";
pub const METHOD_AGENT_STOP: &str = "agent.stop";
pub const METHOD_COMPLETION_STATUS: &str = "completion.status";

/// Every method this module owns, in dispatch-table order. A listener gates its branch on this
/// list before falling through to the boot/desktop/transport tables.
pub const METHOD_NAMES_D: &[&str] = &[
    METHOD_GATEWAY_PING,
    METHOD_RUNTIME_DESCRIBE,
    METHOD_SETUP_RUNTIME_CHECK,
    METHOD_MODEL_OPTIONS,
    METHOD_COMMANDS_CATALOG,
    METHOD_CLIENT_CAPABILITIES,
    METHOD_DIAGNOSTICS_STATUS,
    METHOD_LOGS_TAIL,
    METHOD_UPDATE_CHECK,
    METHOD_AGENT_STATUS,
    METHOD_AGENT_STOP,
    METHOD_COMPLETION_STATUS,
];

/// Server-error code used for every fail-closed "no backing" refusal in this module.
pub const RPC_D_NO_BACKING: i32 = -32000;

// ---------------------------------------------------------------------------
// Injected facts
// ---------------------------------------------------------------------------

/// A caller-owned backing closure. It receives the already-validated request and returns a
/// ready-to-frame JSON-RPC response (success or typed error); nothing is re-decided here.
pub type DelegateFn = dyn Fn(&GatewayRpcRequest) -> GatewayRpcResponse;
pub type Delegate = Option<Box<DelegateFn>>;

/// Thin delegation seam for the six methods already owned by the canonical cores. Each field
/// maps one-to-one to a method in [`METHOD_NAMES_D`]; `None` selects the built-in fact branch.
#[derive(Default)]
pub struct DelegatesD {
    pub gateway_ping: Delegate,
    pub runtime_describe: Delegate,
    pub setup_runtime_check: Delegate,
    pub model_options: Delegate,
    pub commands_catalog: Delegate,
    pub client_capabilities: Delegate,
}

/// System identity facts. Version and commit are never synthesised by this core: empty values
/// make `diagnostics.status` refuse instead of echoing a placeholder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemFactsD {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub display_version: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub profile: String,
}

/// Read-only `diagnostics.status` facts. `None` in [`RpcFactsD`] means no backing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticsFactsD {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub gateway_state: String,
    #[serde(default)]
    pub issues: Vec<String>,
}

/// Read-only `agent.status` facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatusFactsD {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub state: String,
}

/// Read-only `completion.status` facts. `status` must be one of
/// [`crate::gateway_turn::COMPLETION_STATUSES`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionStatusFactsD {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub finish_reason: String,
}

/// Everything batch D reads. The three canonical bundles are the exact fact types already
/// consumed by the boot / desktop / transport cores, so a listener can inject its existing
/// facts without translation. Closure fields have no serde representation and are host-bound.
#[derive(Default)]
pub struct RpcFactsD {
    pub transport: GatewayFacts,
    pub boot: BootFacts,
    pub desktop: DesktopFacts,
    pub system: SystemFactsD,
    pub diagnostics: Option<DiagnosticsFactsD>,
    pub agent_status: Option<AgentStatusFactsD>,
    pub completion_status: Option<CompletionStatusFactsD>,
    pub delegates: DelegatesD,
    /// Side-effecting `logs.tail` backing; fail-closed when absent.
    pub logs_tail: Delegate,
    /// Side-effecting `update.check` backing; fail-closed when absent.
    pub update_check: Delegate,
    /// Side-effecting `agent.stop` backing; fail-closed when absent.
    pub agent_stop: Delegate,
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// A typed, non-echoing refusal. Only the method name and a fixed reason are on the wire;
/// request params (which may carry credentials) are never copied into an error message.
fn refusal(request: &GatewayRpcRequest, reason: &str) -> GatewayRpcResponse {
    error_envelope(
        &request.id,
        RPC_D_NO_BACKING,
        &format!("{}: {}", request.method, reason),
    )
}

/// Python-style `.get(key) or fallback` for the injected identity stamps.
fn pick<'a>(primary: &'a str, fallback: &'a str) -> &'a str {
    if primary.is_empty() {
        fallback
    } else {
        primary
    }
}

/// Look up a method's injected backing slot. Returns `None` for methods with no backing slot
/// (the read-only family owned directly by this module).
fn delegate_for<'a>(facts: &'a RpcFactsD, method: &str) -> Option<&'a Delegate> {
    match method {
        METHOD_GATEWAY_PING => Some(&facts.delegates.gateway_ping),
        METHOD_RUNTIME_DESCRIBE => Some(&facts.delegates.runtime_describe),
        METHOD_SETUP_RUNTIME_CHECK => Some(&facts.delegates.setup_runtime_check),
        METHOD_MODEL_OPTIONS => Some(&facts.delegates.model_options),
        METHOD_COMMANDS_CATALOG => Some(&facts.delegates.commands_catalog),
        METHOD_CLIENT_CAPABILITIES => Some(&facts.delegates.client_capabilities),
        METHOD_LOGS_TAIL => Some(&facts.logs_tail),
        METHOD_UPDATE_CHECK => Some(&facts.update_check),
        METHOD_AGENT_STOP => Some(&facts.agent_stop),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Built-in handlers (all produce a ready-to-frame response)
// ---------------------------------------------------------------------------

fn gateway_ping(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    transport_dispatch(&facts.transport, request).response
}

fn client_capabilities(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    transport_dispatch(&facts.transport, request).response
}

fn runtime_describe(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    boot_dispatch(&facts.boot, request).response
}

fn commands_catalog(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    boot_dispatch(&facts.boot, request).response
}

fn setup_runtime_check(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    desktop_dispatch(&facts.desktop, request).response
}

fn model_options(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    desktop_dispatch(&facts.desktop, request).response
}

fn diagnostics_status(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    let Some(d) = facts.diagnostics.as_ref() else {
        return refusal(request, "no injected diagnostics facts");
    };
    let version = pick(&d.version, &facts.system.version);
    let commit = pick(&d.commit, &facts.system.commit);
    let profile = pick(&d.profile, &facts.system.profile);
    if version.is_empty() && commit.is_empty() {
        return refusal(
            request,
            "no injected version or commit; refusing to invent one",
        );
    }
    success_envelope(
        &request.id,
        json!({
            "ok": d.ok,
            "version": version,
            "display_version": &facts.system.display_version,
            "commit": commit,
            "profile": profile,
            "gateway_state": &d.gateway_state,
            "issues": &d.issues,
        }),
    )
}

fn logs_tail(_facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    refusal(
        request,
        "side-effecting logs.tail has no injected backing closure",
    )
}

fn update_check(_facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    refusal(
        request,
        "side-effecting update.check has no injected backing closure",
    )
}

fn agent_status(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    let Some(a) = facts.agent_status.as_ref() else {
        return refusal(request, "no injected agent status facts");
    };
    success_envelope(
        &request.id,
        json!({
            "running": a.running,
            "profile": &a.profile,
            "session_id": &a.session_id,
            "state": &a.state,
        }),
    )
}

fn agent_stop(_facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    refusal(
        request,
        "side-effecting agent.stop has no injected backing closure",
    )
}

fn completion_status(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    let Some(c) = facts.completion_status.as_ref() else {
        return refusal(request, "no injected completion status facts");
    };
    if !COMPLETION_STATUSES.contains(&c.status.as_str()) {
        return error_envelope(
            &request.id,
            JSONRPC_INVALID_PARAMS,
            &format!("Invalid completion status: {}", c.status),
        );
    }
    success_envelope(
        &request.id,
        json!({
            "status": &c.status,
            "session_id": &c.session_id,
            "finish_reason": &c.finish_reason,
        }),
    )
}

// ---------------------------------------------------------------------------
// Method -> handler table and dispatch
// ---------------------------------------------------------------------------

type Handler = fn(&RpcFactsD, &GatewayRpcRequest) -> GatewayRpcResponse;

const D_METHODS: &[(&str, Handler)] = &[
    (METHOD_GATEWAY_PING, gateway_ping),
    (METHOD_RUNTIME_DESCRIBE, runtime_describe),
    (METHOD_SETUP_RUNTIME_CHECK, setup_runtime_check),
    (METHOD_MODEL_OPTIONS, model_options),
    (METHOD_COMMANDS_CATALOG, commands_catalog),
    (METHOD_CLIENT_CAPABILITIES, client_capabilities),
    (METHOD_DIAGNOSTICS_STATUS, diagnostics_status),
    (METHOD_LOGS_TAIL, logs_tail),
    (METHOD_UPDATE_CHECK, update_check),
    (METHOD_AGENT_STATUS, agent_status),
    (METHOD_AGENT_STOP, agent_stop),
    (METHOD_COMPLETION_STATUS, completion_status),
];

/// Dispatch one validated request. An injected backing closure wins when present; otherwise the
/// built-in table decides. A method outside both the table and the seam is a typed `-32601`,
/// never a fabricated result.
pub fn dispatch_d(facts: &RpcFactsD, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    if let Some(slot) = delegate_for(facts, &request.method)
        && let Some(handler) = slot.as_ref()
    {
        return (**handler)(request);
    }
    match D_METHODS.iter().find(|(name, _)| *name == request.method) {
        Some((_, handler)) => handler(facts, request),
        None => method_not_found_envelope(&request.id, &request.method),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_boot::{CommandsCatalogFacts, RuntimeDescribeFacts};
    use crate::gateway_desktop::{ModelOptionsFacts, RuntimeCheckFacts};
    use crate::gateway_transport::JSONRPC_METHOD_NOT_FOUND;
    use serde_json::Value;

    fn req(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: method.to_string(),
            params,
        }
    }

    fn facts() -> RpcFactsD {
        RpcFactsD {
            transport: GatewayFacts {
                pong: true,
                server_requests: vec!["srq-1".to_string()],
                ..Default::default()
            },
            boot: BootFacts {
                runtime: RuntimeDescribeFacts {
                    instance_id: "i-1".to_string(),
                    profile_id: "default".to_string(),
                    authority_epoch: 7,
                    ..Default::default()
                },
                commands: CommandsCatalogFacts::from_value(&json!({
                    "entries": [{
                        "name": "/help",
                        "description": "Help",
                        "category": "Core",
                        "aliases": ["/h"],
                        "args_hint": "",
                        "visible": true
                    }]
                })),
                ..Default::default()
            },
            desktop: DesktopFacts {
                runtime_check: RuntimeCheckFacts {
                    profile_exists: true,
                    provider_configured: true,
                    credentials_present: true,
                    provider: "nous".to_string(),
                    model: "test-model".to_string(),
                    source: "startup".to_string(),
                    ..Default::default()
                },
                model_options: ModelOptionsFacts {
                    current_model: "test-model".to_string(),
                    current_provider: "nous".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            },
            system: SystemFactsD {
                version: "1.2.3".to_string(),
                display_version: "1.2.3+ui".to_string(),
                commit: "abc123".to_string(),
                profile: "default".to_string(),
            },
            diagnostics: Some(DiagnosticsFactsD {
                ok: true,
                version: "1.2.3".to_string(),
                commit: "abc123".to_string(),
                profile: "default".to_string(),
                gateway_state: "running".to_string(),
                issues: Vec::new(),
            }),
            agent_status: Some(AgentStatusFactsD {
                running: true,
                profile: "default".to_string(),
                session_id: "s-1".to_string(),
                state: "idle".to_string(),
            }),
            completion_status: Some(CompletionStatusFactsD {
                status: "complete".to_string(),
                session_id: "s-1".to_string(),
                finish_reason: "stop".to_string(),
            }),
            logs_tail: Some(Box::new(|request| {
                success_envelope(&request.id, json!({"lines": []}))
            })),
            update_check: Some(Box::new(|request| {
                success_envelope(&request.id, json!({"update_available": false}))
            })),
            agent_stop: Some(Box::new(|request| {
                success_envelope(&request.id, json!({"stopped": true}))
            })),
            ..Default::default()
        }
    }

    fn inject_delegate(facts: &mut RpcFactsD, method: &str) {
        let owned = method.to_string();
        let closure: Delegate = Some(Box::new(move |request| {
            success_envelope(&request.id, json!({ "delegated": owned }))
        }));
        match method {
            METHOD_GATEWAY_PING => facts.delegates.gateway_ping = closure,
            METHOD_RUNTIME_DESCRIBE => facts.delegates.runtime_describe = closure,
            METHOD_SETUP_RUNTIME_CHECK => facts.delegates.setup_runtime_check = closure,
            METHOD_MODEL_OPTIONS => facts.delegates.model_options = closure,
            METHOD_COMMANDS_CATALOG => facts.delegates.commands_catalog = closure,
            METHOD_CLIENT_CAPABILITIES => facts.delegates.client_capabilities = closure,
            METHOD_LOGS_TAIL => facts.logs_tail = closure,
            METHOD_UPDATE_CHECK => facts.update_check = closure,
            METHOD_AGENT_STOP => facts.agent_stop = closure,
            other => panic!("no delegate slot for {other}"),
        }
    }

    #[test]
    fn happy_path_per_method() {
        let f = facts();
        for method in METHOD_NAMES_D {
            let response = dispatch_d(&f, &req(method, json!({})));
            assert!(response.error.is_none(), "{method}: {:?}", response.error);
            assert!(response.result.is_some(), "{method}");
        }
    }

    #[test]
    fn fact_driven_results_match_canonical_shapes() {
        let f = facts();
        let ping = dispatch_d(&f, &req(METHOD_GATEWAY_PING, json!({})));
        assert_eq!(ping.result, Some(json!({"ok": true})));

        let describe = dispatch_d(&f, &req(METHOD_RUNTIME_DESCRIBE, json!({})));
        assert_eq!(describe.result.unwrap()["instance_id"], "i-1");

        let check = dispatch_d(&f, &req(METHOD_SETUP_RUNTIME_CHECK, json!({})));
        assert_eq!(check.result.unwrap()["ok"], true);

        let options = dispatch_d(&f, &req(METHOD_MODEL_OPTIONS, json!({})));
        assert_eq!(options.result.unwrap()["model"], "test-model");

        let catalog = dispatch_d(&f, &req(METHOD_COMMANDS_CATALOG, json!({})));
        assert_eq!(catalog.result.unwrap()["pairs"][0][0], "/help");

        let caps = dispatch_d(&f, &req(METHOD_CLIENT_CAPABILITIES, json!({})));
        assert_eq!(caps.result.unwrap()["server_requests"][0], "srq-1");

        let diag = dispatch_d(&f, &req(METHOD_DIAGNOSTICS_STATUS, json!({})));
        let diag = diag.result.unwrap();
        assert_eq!(diag["version"], "1.2.3");
        assert_eq!(diag["display_version"], "1.2.3+ui");
        assert_eq!(diag["gateway_state"], "running");

        let status = dispatch_d(&f, &req(METHOD_AGENT_STATUS, json!({})));
        assert_eq!(status.result.unwrap()["running"], true);

        let completion = dispatch_d(&f, &req(METHOD_COMPLETION_STATUS, json!({})));
        assert_eq!(completion.result.unwrap()["status"], "complete");
    }

    #[test]
    fn missing_facts_are_typed_no_backing_refusals() {
        let f = RpcFactsD::default();
        for method in [
            METHOD_DIAGNOSTICS_STATUS,
            METHOD_AGENT_STATUS,
            METHOD_COMPLETION_STATUS,
        ] {
            let response = dispatch_d(&f, &req(method, json!({})));
            assert_eq!(
                response.error.as_ref().map(|error| error.code),
                Some(RPC_D_NO_BACKING)
            );
            assert!(response.result.is_none());
        }
    }

    #[test]
    fn side_effecting_verbs_refuse_without_a_closure() {
        let f = RpcFactsD::default();
        for method in [METHOD_LOGS_TAIL, METHOD_UPDATE_CHECK, METHOD_AGENT_STOP] {
            let response = dispatch_d(&f, &req(method, json!({"api_key": "supersecret"})));
            assert_eq!(
                response.error.as_ref().map(|error| error.code),
                Some(RPC_D_NO_BACKING)
            );
            assert!(response.result.is_none());
            let wire = serde_json::to_string(&response).unwrap_or_default();
            assert!(!wire.contains("supersecret"), "errors must not echo params");
        }
    }

    #[test]
    fn diagnostics_refuses_without_an_injected_stamp() {
        let f = RpcFactsD {
            diagnostics: Some(DiagnosticsFactsD {
                ok: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let response = dispatch_d(&f, &req(METHOD_DIAGNOSTICS_STATUS, json!({})));
        assert_eq!(
            response.error.as_ref().map(|error| error.code),
            Some(RPC_D_NO_BACKING)
        );
    }

    #[test]
    fn invalid_completion_status_is_invalid_params() {
        let f = RpcFactsD {
            completion_status: Some(CompletionStatusFactsD {
                status: "bogus".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let response = dispatch_d(&f, &req(METHOD_COMPLETION_STATUS, json!({})));
        assert_eq!(
            response.error.as_ref().map(|error| error.code),
            Some(JSONRPC_INVALID_PARAMS)
        );
    }

    #[test]
    fn all_delegate_slots_are_honoured() {
        for method in [
            METHOD_GATEWAY_PING,
            METHOD_RUNTIME_DESCRIBE,
            METHOD_SETUP_RUNTIME_CHECK,
            METHOD_MODEL_OPTIONS,
            METHOD_COMMANDS_CATALOG,
            METHOD_CLIENT_CAPABILITIES,
            METHOD_LOGS_TAIL,
            METHOD_UPDATE_CHECK,
            METHOD_AGENT_STOP,
        ] {
            let mut f = RpcFactsD::default();
            inject_delegate(&mut f, method);
            let response = dispatch_d(&f, &req(method, json!({})));
            assert_eq!(
                response.result,
                Some(json!({ "delegated": method })),
                "{method} delegate must win over the built-in path"
            );
        }
    }

    #[test]
    fn method_table_is_complete_and_unique() {
        // Twelve owned methods, table and public list byte-identical, no duplicates.
        assert_eq!(METHOD_NAMES_D.len(), 12);
        let table: Vec<&str> = D_METHODS.iter().map(|(name, _)| *name).collect();
        assert_eq!(table.as_slice(), METHOD_NAMES_D);
        let mut seen = std::collections::BTreeSet::new();
        for name in METHOD_NAMES_D {
            assert!(seen.insert(*name), "duplicate method: {name}");
        }
        assert!(delegate_for(&RpcFactsD::default(), "bogus.method").is_none());
    }

    #[test]
    fn unowned_method_is_method_not_found() {
        let response = dispatch_d(&RpcFactsD::default(), &req("bogus.method", json!({})));
        assert_eq!(
            response.error.as_ref().map(|error| error.code),
            Some(JSONRPC_METHOD_NOT_FOUND)
        );
        assert!(response.result.is_none());
    }
}
