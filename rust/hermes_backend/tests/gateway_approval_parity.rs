//! Public-surface smoke/parity checks for the live server→client request hub.
//!
//! In-memory channels only: no socket, filesystem, environment or ambient clock is read by the
//! test itself. The hub's frame bytes and cancel payload are compared against the pure decision
//! core so the live half cannot drift from `gateway_server_requests`.

use std::time::Duration;

use hermes_backend::gateway_approval::{ApprovalError, ApprovalHub, cancel_notification};
use hermes_backend::gateway_server_requests::{
    is_request_id, request_cancel_payload, request_frame,
};
use serde_json::{Value, json};

fn wait_for_frame(hub: &ApprovalHub) -> Value {
    for _ in 0..100_000 {
        if let Some(frame) = hub.drain_outbox().into_iter().next() {
            return frame;
        }
        std::thread::yield_now();
    }
    panic!("request never queued a frame");
}

#[test]
fn live_frame_matches_the_pure_request_frame() {
    let hub = ApprovalHub::new();
    hub.set_client_capable(true);
    let worker = std::thread::spawn({
        let hub = hub.clone();
        move || {
            hub.request(
                "approval",
                "s1",
                &json!({"choice": "yes"}),
                Duration::from_secs(2),
            )
        }
    });
    let frame = wait_for_frame(&hub);
    let id = frame["id"].as_str().expect("string srq id");
    assert!(is_request_id(id));
    assert_eq!(
        frame,
        request_frame(id, "approval", "s1", &json!({"choice": "yes"}))
    );
    hub.answer(&json!({"jsonrpc": "2.0", "id": id, "result": {"approved": true}}));
    assert_eq!(worker.join().unwrap(), Ok(json!({"approved": true})));
}

#[test]
fn capability_gate_fails_closed_from_the_public_api() {
    let hub = ApprovalHub::new();
    assert!(!hub.client_capable());
    assert_eq!(
        hub.request("clarify", "s1", &json!({}), Duration::from_millis(20)),
        Err(ApprovalError::Incapable)
    );
    assert!(hub.drain_outbox().is_empty());
}

#[test]
fn cancel_notification_uses_the_pure_cancel_payload() {
    let frame = cancel_notification("srq-000000000001", "sudo", "shutdown");
    assert_eq!(frame["jsonrpc"], "2.0");
    assert_eq!(frame["method"], "request.cancel");
    assert_eq!(
        frame["params"],
        request_cancel_payload("srq-000000000001", "sudo", "shutdown")
    );
}
