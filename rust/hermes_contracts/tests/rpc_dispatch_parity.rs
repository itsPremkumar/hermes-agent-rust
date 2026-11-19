//! F6-RPC-dispatch parity gate: the dispatcher's typed wire shapes must
//! round-trip the golden fixtures byte-for-byte, recognize every catalog
//! method, and emit the exact -32601 "method not found" error shape.

use hermes_contracts::rpc_dispatch::{
    DispatchOutcome, HANDLERS, METHOD_NOT_FOUND_CODE, RpcRequest, RpcResponse, dispatch,
    is_known_method,
};
use hermes_contracts::rpc_methods::METHODS;
use serde_json::Value;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../migration/fixtures/contracts"
);

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES}/{name}")).expect("fixture file")
}

#[test]
fn request_golden_roundtrip() {
    let text = fixture("rpc_request.json");
    let request: RpcRequest = serde_json::from_str(&text).expect("request parses");
    assert_eq!(
        serde_json::to_string(&request).expect("serializable"),
        text,
        "request envelope drifted"
    );
}

#[test]
fn response_golden_roundtrip() {
    let text = fixture("rpc_response.json");
    let response: RpcResponse = serde_json::from_str(&text).expect("response parses");
    assert_eq!(
        serde_json::to_string(&response).expect("serializable"),
        text,
        "response envelope drifted"
    );
}

#[test]
fn error_golden_roundtrip() {
    let text = fixture("rpc_error.json");
    let response: RpcResponse = serde_json::from_str(&text).expect("error parses");
    assert_eq!(
        serde_json::to_string(&response).expect("serializable"),
        text,
        "error envelope drifted"
    );
}

#[test]
fn every_catalog_method_recognized() {
    let names: Vec<String> =
        serde_json::from_str(&fixture("method_names.json")).expect("method list");
    assert_eq!(names.len(), 262, "catalog size drifted");
    assert_eq!(METHODS.len(), names.len(), "generated catalog drifted");
    for name in &names {
        assert!(
            is_known_method(name),
            "catalog method {name} not recognized"
        );
    }
}

#[test]
fn unknown_method_gives_exact_error_shape() {
    let request = RpcRequest {
        jsonrpc: "2.0".to_string(),
        id: None,
        method: "no.such.method".to_string(),
        params: None,
    };
    assert_eq!(dispatch(&request), DispatchOutcome::UnknownMethod);

    let response = RpcResponse::from_outcome(&request, DispatchOutcome::UnknownMethod);
    assert_eq!(
        response.error.as_ref().expect("error").code,
        METHOD_NOT_FOUND_CODE
    );
    assert_eq!(
        serde_json::to_string(&response).expect("serializable"),
        fixture("rpc_error.json"),
        "-32601 error envelope drifted"
    );
}

#[test]
fn unregistered_methods_have_no_fabricated_handlers() {
    for name in METHODS {
        if HANDLERS.iter().any(|(registered, _)| registered == name) {
            continue; // Registered methods have real handlers (see rpc_handlers_parity.rs).
        }
        let request = RpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(Value::Null),
            method: (*name).to_string(),
            params: None,
        };
        assert_eq!(
            dispatch(&request),
            DispatchOutcome::NotImplemented((*name).to_string()),
            "{name} unexpectedly produced a fabricated result"
        );
    }
}
