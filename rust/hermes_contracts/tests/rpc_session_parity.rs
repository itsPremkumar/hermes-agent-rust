//! F6-RPC-A gate: the real session/agent handlers must reproduce the Python
//! golden wire shapes byte-for-byte, every implemented name must exist in the
//! frozen 262-method catalog, empty contexts must yield the exact Python "none"
//! shapes, session-scoped misses must yield Python's 4001 error, and every
//! other catalogued session/agent method must stay `NotImplemented`.

use std::fs;

use hermes_contracts::rpc_dispatch::{
    ActiveSessionItem, AgentProcessRow, DispatchOutcome, HANDLERS, Handler, MostRecentSession,
    RpcContext, RpcRequest, RpcResponse, SESSION_NOT_FOUND_CODE, SessionListRow, SessionStatusFact,
    dispatch, dispatch_with_context, is_known_method,
};
use hermes_contracts::rpc_methods::METHODS;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../migration/fixtures/contracts"
);

const IMPLEMENTED: &[&str] = &[
    "session.list",
    "session.active_list",
    "session.most_recent",
    "session.status",
    "agents.list",
];

fn fixture(name: &str) -> String {
    fs::read_to_string(format!("{FIXTURES}/{name}")).expect("fixture file")
}

fn golden(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).expect("fixture is JSON")
}

fn request(method: &str, params: Option<Value>) -> RpcRequest {
    RpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(7)),
        method: method.to_string(),
        params,
    }
}

fn rows<T: DeserializeOwned>(value: &Value, key: &str) -> Vec<T> {
    value[key]
        .as_array()
        .expect("row array")
        .iter()
        .cloned()
        .map(serde_json::from_value)
        .collect::<Result<Vec<_>, _>>()
        .expect("row parses into the mirrored Rust contract")
}

fn handled_bytes(req: &RpcRequest, ctx: &RpcContext) -> String {
    match dispatch_with_context(req, ctx) {
        DispatchOutcome::Handled(value) => {
            serde_json::to_string(&value).expect("result is serializable")
        }
        other => panic!("{} was not handled: {other:?}", req.method),
    }
}

#[test]
fn implemented_session_methods_are_catalogued_and_registered() {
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
                *registered == *name && matches!(handler, Handler::WithContext(_))
            }),
            "{name} is not registered as a context-aware handler"
        );
    }
}

#[test]
fn session_list_row_preserves_python_field_order_and_alias() {
    let value = golden("rpc_session_list_result.json");
    let row: SessionListRow = serde_json::from_value(value["sessions"][1].clone()).expect("row");
    let actual = serde_json::to_string(&row).expect("serializable");
    let expected = serde_json::to_string(&value["sessions"][1]).expect("serializable");
    assert_eq!(actual, expected, "SessionListRow wire shape drifted");
    assert!(actual.contains("\"_lineage_root_id\""));
}

#[test]
fn session_list_matches_python_golden_and_empty_shape() {
    let text = fixture("rpc_session_list_result.json");
    let value: Value = serde_json::from_str(&text).expect("golden parses");
    let ctx = RpcContext {
        session_summaries: rows::<SessionListRow>(&value, "sessions"),
        ..RpcContext::default()
    };
    assert_eq!(
        handled_bytes(&request("session.list", None), &ctx),
        text,
        "session.list result drifted"
    );

    let empty = fixture("rpc_session_list_empty.json");
    assert_eq!(
        handled_bytes(&request("session.list", None), &RpcContext::default()),
        empty,
        "session.list empty result drifted"
    );
}

#[test]
fn session_active_list_matches_python_golden_and_empty_shape() {
    let text = fixture("rpc_session_active_list_result.json");
    let value: Value = serde_json::from_str(&text).expect("golden parses");
    let ctx = RpcContext {
        active_sessions: rows::<ActiveSessionItem>(&value, "sessions"),
        ..RpcContext::default()
    };
    assert_eq!(
        handled_bytes(&request("session.active_list", None), &ctx),
        text,
        "session.active_list result drifted"
    );

    let empty = fixture("rpc_session_active_list_empty.json");
    assert_eq!(
        handled_bytes(
            &request("session.active_list", None),
            &RpcContext::default()
        ),
        empty,
        "session.active_list empty result drifted"
    );
}

#[test]
fn session_most_recent_matches_python_golden_and_none_shape() {
    let text = fixture("rpc_session_most_recent_result.json");
    let value: Value = serde_json::from_str(&text).expect("golden parses");
    let ctx = RpcContext {
        most_recent: Some(serde_json::from_value(value).expect("most-recent row")),
        ..RpcContext::default()
    };
    assert_eq!(
        handled_bytes(&request("session.most_recent", None), &ctx),
        text,
        "session.most_recent result drifted"
    );

    let empty = fixture("rpc_session_most_recent_empty.json");
    assert_eq!(
        handled_bytes(
            &request("session.most_recent", None),
            &RpcContext::default()
        ),
        empty,
        "session.most_recent none result drifted"
    );
}

#[test]
fn session_status_matches_python_golden() {
    let text = fixture("rpc_session_status_result.json");
    let value: Value = serde_json::from_str(&text).expect("golden parses");
    let ctx = RpcContext {
        session_statuses: vec![SessionStatusFact {
            session_id: "20261118_101530_ab12cd".to_string(),
            output: value["output"].as_str().expect("output").to_string(),
        }],
        ..RpcContext::default()
    };
    let req = request(
        "session.status",
        Some(json!({ "session_id": "20261118_101530_ab12cd" })),
    );
    assert_eq!(
        handled_bytes(&req, &ctx),
        text,
        "session.status result drifted"
    );
}

#[test]
fn missing_session_returns_python_4001_error_wire() {
    let req = request(
        "session.status",
        Some(json!({ "session_id": "not-a-live-session" })),
    );
    let outcome = dispatch_with_context(&req, &RpcContext::default());
    match &outcome {
        DispatchOutcome::Error(error) => {
            assert_eq!(error.code, SESSION_NOT_FOUND_CODE);
            assert_eq!(error.message, "session not found");
            assert!(error.data.is_none(), "Python _err omits data here");
        }
        other => panic!("expected a Python-domain error, got {other:?}"),
    }
    let response = RpcResponse::from_outcome(&req, outcome);
    assert_eq!(
        serde_json::to_string(&response).expect("serializable"),
        fixture("rpc_session_not_found_error.json"),
        "session-not-found error envelope drifted"
    );
}

#[test]
fn agents_list_matches_python_golden_and_empty_shape() {
    let text = fixture("rpc_agents_list_result.json");
    let value: Value = serde_json::from_str(&text).expect("golden parses");
    let ctx = RpcContext {
        agent_processes: rows::<AgentProcessRow>(&value, "processes"),
        ..RpcContext::default()
    };
    assert_eq!(
        handled_bytes(&request("agents.list", None), &ctx),
        text,
        "agents.list result drifted"
    );

    let empty = fixture("rpc_agents_list_empty.json");
    assert_eq!(
        handled_bytes(&request("agents.list", None), &RpcContext::default()),
        empty,
        "agents.list empty result drifted"
    );
}

#[test]
fn context_methods_report_not_implemented_without_a_context() {
    for name in IMPLEMENTED {
        assert_eq!(
            dispatch(&request(name, None)),
            DispatchOutcome::NotImplemented((*name).to_string()),
            "{name} must not fabricate facts through the catalog-only entry point"
        );
    }
}

#[test]
fn other_session_methods_stay_not_implemented() {
    for name in METHODS {
        if !name.starts_with("session.") && !name.starts_with("agents.") {
            continue;
        }
        if HANDLERS.iter().any(|(registered, _)| registered == name) {
            continue;
        }
        let req = request(name, None);
        let expected = DispatchOutcome::NotImplemented((*name).to_string());
        assert_eq!(dispatch(&req), expected, "{name} unexpectedly served");
        assert_eq!(
            dispatch_with_context(&req, &RpcContext::default()),
            expected,
            "{name} unexpectedly served with a context"
        );
    }
}

#[test]
fn most_recent_row_is_an_exact_python_contract_mirror() {
    let value = golden("rpc_session_most_recent_result.json");
    let row: MostRecentSession = serde_json::from_value(value.clone()).expect("row");
    assert_eq!(
        serde_json::to_string(&row).expect("serializable"),
        serde_json::to_string(&value).expect("serializable")
    );
}
