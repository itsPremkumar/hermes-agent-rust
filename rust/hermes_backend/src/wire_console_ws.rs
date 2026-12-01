#![deny(warnings)]

// Dashboard console WebSocket bridge: one fail-closed seam that forwards REAL
// chat-stream event frames to one web console socket.
//
// The gateway already has the whole wire stack: `gateway_transport` encodes an
// unmasked server text frame, `gateway_server::write_event` / `write_event_sync`
// render one `gateway_events::GatewayEvent` and hand the bytes to the connection's
// single writer channel, and the REST/upgrade path binds the owning profile before
// any event can be emitted. This module adds only the console-specific glue the
// parent wires into that WS path: an attached session, its bound profile, and an
// injected frame sink.
//
// Invariants:
// - Every fact is injected. No socket, env var, home derivation, config file,
//   secret store, clock, profile global or session lookup is read here. The sink
//   is an infallible `Fn(Value)` supplied by the host (it is the writer channel's
//   send half); the bridge decides admission BEFORE it is ever called.
// - The bridge FABRICATES NOTHING. It holds no turn and builds no event. There is
//   no `message.start` / `message.delta` / `message.complete` generated on a timer
//   or on attach: the only frames that can reach the sink are whole JSON-RPC frames
//   handed to `emit_frame` by a live turn. Before `attach` (no active session/turn)
//   the binding is absent, so nothing can be routed at all.
// - Canonical frame names and envelope keys come from `gateway_events` constants.
//   No second spelling of `message.delta` or the `event` method is introduced.
// - A frame is only forwarded when it is a canonical console event AND its
//   `params.session_id` equals the attached session. A foreign session frame is
//   refused on the bridge, never handed to a socket owned by another session.
// - Every refusal is a payload-free `WireRefusal`. No session id, profile name,
//   payload text, token or sink error can ride along in a refusal, a log or a
//   formatted string.
//
// INERT until the parent adds `pub mod wire_console_ws;` to lib.rs and constructs
// a bridge from the gateway_server WS path. Nothing here runs at import time.

use std::fmt;
use std::rc::Rc;

use serde_json::Value;

// --------------------------------------------------------------------------- #
// Canonical console frame names (re-exported from the pure wire core)
// --------------------------------------------------------------------------- #

pub const EVENT_MESSAGE_START: &str = crate::gateway_events::MESSAGE_START;
pub const EVENT_MESSAGE_DELTA: &str = crate::gateway_events::MESSAGE_DELTA;
pub const EVENT_MESSAGE_COMPLETE: &str = crate::gateway_events::MESSAGE_COMPLETE;
pub const EVENT_SESSION_CREATED: &str = crate::gateway_events::SESSION_CREATED;
pub const EVENT_SESSION_UPDATED: &str = crate::gateway_events::SESSION_UPDATED;

// `gateway.ready` is deliberately absent: it is a sessionless broadcast and a
// console socket is always scoped to one session, so it is never routed here.
const CONSOLE_EVENT_TYPES: &[&str] = &[
    EVENT_MESSAGE_START,
    EVENT_MESSAGE_DELTA,
    EVENT_MESSAGE_COMPLETE,
    EVENT_SESSION_CREATED,
    EVENT_SESSION_UPDATED,
];

// --------------------------------------------------------------------------- #
// Closed refusal vocabulary (static sentences only)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireRefusal {
    /// No session is attached; there is no active turn to route a frame for.
    Unbound,
    /// The session id is empty, malformed or path-bearing.
    InvalidSession,
    /// The profile id is empty or not a valid, ownable scope.
    InvalidProfile,
    /// The frame addresses a session other than the attached one.
    ForeignSession,
    /// The frame is not a canonical console event notification.
    NonConsoleFrame,
}

impl WireRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unbound => "console_unbound",
            Self::InvalidSession => "console_invalid_session",
            Self::InvalidProfile => "console_invalid_profile",
            Self::ForeignSession => "console_foreign_session",
            Self::NonConsoleFrame => "console_non_console_frame",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Unbound => "refused: no console session is attached",
            Self::InvalidSession => "refused: console session id is invalid",
            Self::InvalidProfile => "refused: console profile scope is invalid",
            Self::ForeignSession => "refused: frame belongs to another session",
            Self::NonConsoleFrame => "refused: frame is not a console event",
        }
    }
}

impl fmt::Display for WireRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for WireRefusal {}

// --------------------------------------------------------------------------- #
// Pure routing helper
// --------------------------------------------------------------------------- #

// The three outcomes of inspecting one frame for a given session. Kept typed so
// `is_console_frame` stays a pure predicate while `emit_frame` can still report
// WHY a frame was rejected without retaining any of its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameVerdict {
    Console,
    ForeignSession,
    NonConsole,
}

fn console_frame_verdict(frame: &Value, session_id: &str) -> FrameVerdict {
    if session_id.is_empty() {
        return FrameVerdict::NonConsole;
    }
    let Some(fields) = frame.as_object() else {
        return FrameVerdict::NonConsole;
    };
    if fields.get("jsonrpc").and_then(Value::as_str) != Some(crate::gateway_events::JSONRPC_VERSION)
    {
        return FrameVerdict::NonConsole;
    }
    if fields.get("method").and_then(Value::as_str) != Some(crate::gateway_events::EVENT_METHOD) {
        return FrameVerdict::NonConsole;
    }
    let Some(params) = fields.get("params").and_then(Value::as_object) else {
        return FrameVerdict::NonConsole;
    };
    let Some(event_type) = params.get("type").and_then(Value::as_str) else {
        return FrameVerdict::NonConsole;
    };
    if !CONSOLE_EVENT_TYPES.contains(&event_type) {
        return FrameVerdict::NonConsole;
    }
    if params.get("session_id").and_then(Value::as_str) != Some(session_id) {
        return FrameVerdict::ForeignSession;
    }
    FrameVerdict::Console
}

/// Pure routing predicate: true only when `frame` is a canonical console event
/// notification addressed to `session_id`. Reads no state and never mutates.
pub fn is_console_frame(frame: &Value, session_id: &str) -> bool {
    console_frame_verdict(frame, session_id) == FrameVerdict::Console
}

// --------------------------------------------------------------------------- #
// The bridge
// --------------------------------------------------------------------------- #

// The host binds this to the connection's writer (its `Fn(Value)` send half).
// Infallible by contract: admission is decided before the sink is called, and a
// closed writer is the host's concern, not a source of error text in this module.
pub type FrameSink = Rc<dyn Fn(Value)>;

// One attached console binding. Both values are host-injected; neither is
// generated, derived or read from ambient state here.
struct Attachment {
    session_id: String,
    profile: String,
}

/// Owns at most one console attachment for one injected frame sink.
///
/// Constructing a bridge attaches nothing: the host calls `attach` when a turn
/// becomes active on its connection and `detach` when that turn ends. The bridge
/// does not start, time or synthesize a turn itself.
pub struct ConsoleWsBridge {
    sink: FrameSink,
    attachment: Option<Attachment>,
}

impl ConsoleWsBridge {
    pub fn new(sink: FrameSink) -> Self {
        Self {
            sink,
            attachment: None,
        }
    }

    /// Bind one session and its owning profile scope. Both ids are validated
    /// against the canonical, path-safe forms used elsewhere in the gateway, so
    /// an unbound connection or an escaping id cannot open a console stream.
    pub fn attach(&mut self, session_id: &str, profile: &str) -> Result<(), WireRefusal> {
        if !crate::session::valid_session_id(session_id) {
            return Err(WireRefusal::InvalidSession);
        }
        if !crate::gateway_profile_scope::valid_profile_id(profile) {
            return Err(WireRefusal::InvalidProfile);
        }
        self.attachment = Some(Attachment {
            session_id: session_id.to_string(),
            profile: profile.to_string(),
        });
        Ok(())
    }

    /// Forward one already-rendered JSON-RPC frame to the sink. Refuses when no
    /// session is attached, when the frame is not a canonical console event, or
    /// when it addresses a different session. Nothing is built or echoed here.
    pub fn emit_frame(&self, frame: Value) -> Result<(), WireRefusal> {
        let Some(attachment) = self.attachment.as_ref() else {
            return Err(WireRefusal::Unbound);
        };
        match console_frame_verdict(&frame, attachment.session_id.as_str()) {
            FrameVerdict::Console => {
                (self.sink)(frame);
                Ok(())
            }
            FrameVerdict::ForeignSession => Err(WireRefusal::ForeignSession),
            FrameVerdict::NonConsole => Err(WireRefusal::NonConsoleFrame),
        }
    }

    /// End the active turn attachment. Idempotent; a later `emit_frame` refuses
    /// until a new `attach` succeeds.
    pub fn detach(&mut self) {
        self.attachment = None;
    }

    pub fn is_attached(&self) -> bool {
        self.attachment.is_some()
    }

    pub fn attached_session(&self) -> Option<&str> {
        self.attachment
            .as_ref()
            .map(|attachment| attachment.session_id.as_str())
    }

    pub fn bound_profile(&self) -> Option<&str> {
        self.attachment
            .as_ref()
            .map(|attachment| attachment.profile.as_str())
    }
}

// --------------------------------------------------------------------------- #
// Unit tests: recording sink only; no socket, clock, env or profile home is read
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    use crate::gateway_events::{
        EventContext, MessageDeltaPayload, MESSAGE_DELTA, message_delta,
    };

    fn recorder() -> (FrameSink, Rc<RefCell<Vec<Value>>>) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink_seen = Rc::clone(&seen);
        let sink: FrameSink = Rc::new(move |frame: Value| sink_seen.borrow_mut().push(frame));
        (sink, seen)
    }

    fn delta_frame(session_id: &str, text: &str) -> Value {
        let context = EventContext::new(session_id);
        message_delta(
            &context,
            &MessageDeltaPayload {
                text: Some(text.to_string()),
                ..MessageDeltaPayload::default()
            },
            None,
        )
        .to_wire()
    }

    #[test]
    fn attach_emit_and_detach() {
        let (sink, seen) = recorder();
        let mut bridge = ConsoleWsBridge::new(sink);

        bridge.attach("s-1", "default").expect("valid attach");
        assert!(bridge.is_attached());
        assert_eq!(bridge.attached_session(), Some("s-1"));
        assert_eq!(bridge.bound_profile(), Some("default"));

        let wire = delta_frame("s-1", "hello");
        bridge.emit_frame(wire.clone()).expect("attached frame forwarded");
        assert_eq!(*seen.borrow(), vec![wire]);

        bridge.detach();
        assert!(!bridge.is_attached());
        assert_eq!(bridge.attached_session(), None);
        assert_eq!(bridge.bound_profile(), None);
        assert_eq!(
            bridge.emit_frame(delta_frame("s-1", "late")),
            Err(WireRefusal::Unbound)
        );
        assert_eq!(seen.borrow().len(), 1);
    }

    #[test]
    fn foreign_and_non_console_frames_are_refused() {
        let (sink, seen) = recorder();
        let mut bridge = ConsoleWsBridge::new(sink);
        bridge.attach("s-1", "work").expect("valid attach");

        assert_eq!(
            bridge.emit_frame(delta_frame("s-2", "not yours")),
            Err(WireRefusal::ForeignSession)
        );
        assert_eq!(
            bridge.emit_frame(json!({"jsonrpc": "2.0", "method": "ping", "id": 1})),
            Err(WireRefusal::NonConsoleFrame)
        );

        let mut unknown = delta_frame("s-1", "x");
        if let Some(params) = unknown.get_mut("params").and_then(Value::as_object_mut) {
            params.insert("type".to_string(), Value::String("made.up".to_string()));
        }
        assert_eq!(
            bridge.emit_frame(unknown),
            Err(WireRefusal::NonConsoleFrame)
        );
        assert!(seen.borrow().is_empty());

        let matched = delta_frame("s-1", "y");
        assert!(is_console_frame(&matched, "s-1"));
        assert!(!is_console_frame(&matched, "s-2"));
        assert_eq!(
            matched["params"]["type"].as_str(),
            Some(MESSAGE_DELTA)
        );
    }

    #[test]
    fn unbound_and_invalid_scope_are_refused() {
        let (sink, seen) = recorder();
        let mut bridge = ConsoleWsBridge::new(sink);

        assert_eq!(
            bridge.emit_frame(delta_frame("s-1", "early")),
            Err(WireRefusal::Unbound)
        );
        assert_eq!(
            bridge.attach("", "default"),
            Err(WireRefusal::InvalidSession)
        );
        assert_eq!(
            bridge.attach("../escape", "default"),
            Err(WireRefusal::InvalidSession)
        );
        assert_eq!(
            bridge.attach("s-1", "Bad Profile!"),
            Err(WireRefusal::InvalidProfile)
        );
        assert!(!bridge.is_attached());
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn no_frame_is_fabricated_before_attach() {
        let (sink, seen) = recorder();
        let bridge = ConsoleWsBridge::new(sink);

        // A freshly constructed bridge never writes a ready/event/complete frame
        // on its own; the sink stays silent until a real frame is emitted.
        assert!(seen.borrow().is_empty());
        assert!(!bridge.is_attached());
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn refusals_never_echo_an_injected_secret() {
        let secret = "sk-CONSOLE-WS-SECRET";
        let (sink, _) = recorder();
        let mut bridge = ConsoleWsBridge::new(sink);

        let session_refusal = bridge
            .attach(secret, "default")
            .expect_err("secret is not a valid session id");
        let profile_refusal = bridge
            .attach("s-1", secret)
            .expect_err("secret is not a valid profile id");
        bridge.attach("s-1", "default").expect("valid attach");
        let foreign_refusal = bridge
            .emit_frame(delta_frame("s-2", secret))
            .expect_err("foreign frame refused");
        let non_console_refusal = bridge
            .emit_frame(json!({"jsonrpc": "2.0", "method": secret, "id": 1}))
            .expect_err("non console frame refused");
        bridge.detach();
        let unbound_refusal = bridge
            .emit_frame(delta_frame("s-1", secret))
            .expect_err("unbound refused");

        for refusal in [
            session_refusal,
            profile_refusal,
            foreign_refusal,
            non_console_refusal,
            unbound_refusal,
        ] {
            let rendered = format!(
                "{:?} {} {} {}",
                refusal,
                refusal,
                refusal.as_str(),
                refusal.message()
            );
            assert!(!rendered.contains(secret), "{rendered}");
        }
    }
}
