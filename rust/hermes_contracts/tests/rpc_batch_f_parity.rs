//! F6-RPC-F gate: the new read-only handlers must reproduce the Python golden
//! wire shapes byte-for-byte, every implemented name must exist in the frozen
//! 262-method catalog and be registered as a context-free handler, and every
//! other catalog method must stay `NotImplemented`.

use std::fs;

use hermes_contracts::rpc_dispatch::{
    DispatchOutcome, HANDLERS, Handler, RpcContext, RpcRequest, dispatch, dispatch_with_context,
    is_known_method,
};
use hermes_contracts::rpc_methods::METHODS;
use serde_json::{Value, json};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../migration/fixtures/contracts"
);

const IMPLEMENTED: &[&str] = &[
    "bot_relay.outbox.drain",
    "bot_relay.roster.sync",
    "free_tier.challenge_result",
    "free_tier.provision",
    "subscription.resume",
    "wake.pause",
    "wake.resume",
    "wake.stop",
    "shared_metrics.desktop_daily",
    "shared_metrics.desktop_dislike",
    "shared_metrics.desktop_feature_use",
    "shared_metrics.desktop_friction",
    "shared_metrics.desktop_onboarding",
    "shared_metrics.slash_command",
    "shared_metrics.update_run",
];

fn fixture(name: &str) -> String {
    fs::read_to_string(format!("{FIXTURES}/{name}")).expect("fixture file")
}

fn golden() -> Value {
    serde_json::from_str(&fixture("rpc_batch_f.json")).expect("fixture is JSON")
}

fn request(method: &str) -> RpcRequest {
    RpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(7)),
        method: method.to_string(),
        params: None,
    }
}

fn handled_bytes(req: &RpcRequest) -> String {
    match dispatch(req) {
        DispatchOutcome::Handled(value) => {
            serde_json::to_string(&value).expect("result is serializable")
        }
        other => panic!("{} was not handled: {other:?}", req.method),
    }
}

#[test]
fn implemented_methods_are_catalogued_and_registered_as_plain_handlers() {
    let names: Vec<String> = serde_json::from_str(&fixture("method_names.json")).expect("catalog");
    assert_eq!(names.len(), 262, "catalog size drifted");

    for name in IMPLEMENTED {
        assert!(
            names.iter().any(|catalog| catalog == name),
            "{name} absent from the pinned catalog"
        );
        assert!(is_known_method(name), "{name} fails is_known_method");
        assert!(
            HANDLERS.iter().any(|(registered, handler)| {
                *registered == *name && matches!(handler, Handler::Plain(_))
            }),
            "{name} is not registered as a context-free handler"
        );
    }
}

#[test]
fn every_result_is_byte_identical_to_the_python_golden() {
    let expected = golden();
    for name in IMPLEMENTED {
        let payload = expected.get(name).expect("method has a golden payload");
        let expected = serde_json::to_string(payload).expect("golden payload is serializable");
        assert_eq!(
            handled_bytes(&request(name)),
            expected,
            "{name} result drifted"
        );
    }
}

#[test]
fn context_entry_point_serves_the_same_static_results() {
    let expected = golden();
    let ctx = RpcContext::default();
    for name in IMPLEMENTED {
        let payload = expected.get(name).expect("golden payload");
        let expected = serde_json::to_string(payload).expect("serializable");
        match dispatch_with_context(&request(name), &ctx) {
            DispatchOutcome::Handled(value) => assert_eq!(
                serde_json::to_string(&value).expect("serializable"),
                expected,
                "{name} differs on the context-aware entry point"
            ),
            other => panic!("{name} was not handled: {other:?}"),
        }
    }
}

#[test]
fn other_catalog_methods_stay_not_implemented() {
    for name in METHODS {
        if HANDLERS.iter().any(|(registered, _)| registered == name) {
            continue;
        }
        let req = request(name);
        let expected = DispatchOutcome::NotImplemented((*name).to_string());
        assert_eq!(dispatch(&req), expected, "{name} unexpectedly served");
        assert_eq!(
            dispatch_with_context(&req, &RpcContext::default()),
            expected,
            "{name} unexpectedly served with a context"
        );
    }
}
