//! Phase 2 gateway: pure server→client JSON-RPC `event` frame builders.
//!
//! This module is a decision/wire-shape layer only. It reads no socket, clock, environment,
//! filesystem, process or session state: every fact is injected by the caller. It mirrors the
//! shapes that the real TUI gateway emits, read from these sources (no code was copied by
//! execution — this is a typed Rust port of their wire contract):
//!
//! * `tui_gateway/ws.py` (≈657-663) — the WebSocket first frame:
//!   `{"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{
//!   "skin":…,"change_events":True,"heartbeat":True,"replay_epoch":…,
//!   **({"session_authority": True} if authority_connection is not None else {})}}}`.
//!   `tui_gateway/entry.py` (≈371-375) is the stdio variant: no `heartbeat`, no
//!   `session_authority`. `session_authority: true` is the load-bearing canonical-wire
//!   advertisement (`apps/shared/src/node/gateway-client.ts` ≈212-218, `902-922`, and
//!   `apps/desktop/src/api/client.ts` ≈593).
//! * `tui_gateway/contracts/events.py` — `GatewayReadyPayload`, `SkinPayload`,
//!   `MessageStartPayload`, `MessageDeltaPayload` / `StreamDeltaPayload`,
//!   `MessageCompletePayload`, `TurnStatus`; rendered in
//!   `apps/shared/src/gateway-contract.generated.ts` (≈5032, 5903, 5941, 5949, 5971).
//! * `tui_gateway/server.py::event_frame` (≈575-578) — params order `type`, `session_id`,
//!   `payload`, then `event_replay._stamp_event` appends per-session `seq` starting at 1
//!   (`tui_gateway/event_replay.py` ≈72-93).
//! * `gateway/session_events.py::publish` (≈75-91) — canonical params order: owner stamps
//!   (`authority_epoch`, `execution_generation`, `admission_id`), `type`, `session_id`,
//!   `payload`, `replay_epoch`, `seq`. `session.updated` receipts are producer-owned
//!   (`gateway/session_mutations.py` ≈352): e.g. `{session_id, revision, operation, title}`
//!   (captured in `apps/desktop/src/lib/execution-authority.frames.json` ≈265-274).
//! * `tui_gateway/methods_prompt.py` (message rows carry `id`/`role`/`content`, e.g. ≈42-53,
//!   ≈396) and `apps/shared/src/gateway-events.ts` (≈56-83, `GatewayEvent` params envelope).
//!
//! Caveats (deliberate, documented for the caller): the Python emitters build plain dicts, so
//! object key order here follows the *emitters*, not necessarily the Pydantic model order (the
//! generated `GatewayReadyPayload` lists `replay_epoch` before `heartbeat`; `ws.py` writes
//! `heartbeat` first). `session.created` has no Python emitter in this tree — it uses the
//! `session.updated` receipt shape for symmetry and is a Phase-2 Rust addition. The optional
//! `message` identity (`id`/`role`/`content`) is a Rust payload extension: the current Python
//! turn payloads do not carry it; it is included only when the caller supplies it. The skin
//! builder assumes a resolved skin; `change_watcher.resolve_skin`'s `{}` failure case is not
//! represented. No real I/O happens anywhere in this module.

use serde::Serialize;
use serde_json::{Map, Value};

/// JSON-RPC version on every frame (`server.py::_event_frame`).
pub const JSONRPC_VERSION: &str = "2.0";
/// JSON-RPC method used by every server→client notification.
pub const EVENT_METHOD: &str = "event";

pub const GATEWAY_READY: &str = "gateway.ready";
pub const MESSAGE_START: &str = "message.start";
pub const MESSAGE_DELTA: &str = "message.delta";
pub const MESSAGE_COMPLETE: &str = "message.complete";
pub const SESSION_CREATED: &str = "session.created";
pub const SESSION_UPDATED: &str = "session.updated";

/// Transport that will carry the ready frame. Only the WebSocket owner can advertise
/// `session_authority` (`tui_gateway/ws.py` ≈651/661); stdio (`entry.py`) never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ReadyTransport {
    Stdio,
    WebSocket,
}

impl ReadyTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::WebSocket => "websocket",
        }
    }

    /// Fixture spelling; unknown spellings fail closed to stdio (no authority advertisement).
    pub fn from_wire(value: &str) -> Self {
        match value {
            "websocket" | "ws" => Self::WebSocket,
            _ => Self::Stdio,
        }
    }
}

/// Injected facts behind the `session_authority` decision. The real condition is
/// `authority_connection is not None` on a WebSocket (`tui_gateway/ws.py` ≈651, 661).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AuthorityFacts {
    pub transport: ReadyTransport,
    pub authority_connection: bool,
}

/// True only when a WebSocket socket is bound to a session authority. This is the flag the
/// client reads to select the canonical wire (`gateway-client.ts` ≈213-217): a false/omitted
/// advertisement keeps the older listener protocol.
pub fn session_authority_enabled(facts: &AuthorityFacts) -> bool {
    facts.transport == ReadyTransport::WebSocket && facts.authority_connection
}

/// All facts the ready frame and its verdict read. Nothing here is looked up at runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayReadyFacts {
    pub transport: ReadyTransport,
    pub authority_connection: bool,
    pub change_events: bool,
    pub heartbeat_capable: bool,
    pub skin_name: String,
    pub replay_epoch: String,
}

/// The ready-frame decisions: which optional payload keys appear, and which wire the client
/// negotiates. `as_str` is a stable machine-readable label for fixtures/telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GatewayReadyVerdict {
    pub session_authority: bool,
    pub heartbeat: bool,
    pub change_events: bool,
}

impl GatewayReadyVerdict {
    pub fn as_str(&self) -> &'static str {
        match (self.session_authority, self.heartbeat) {
            (true, _) => "canonical",
            (false, true) => "negotiated",
            (false, false) => "legacy",
        }
    }
}

/// Pure decision over injected facts: authority + heartbeat are WebSocket-only; `change_events`
/// is passed through (both real emitters set it true).
pub fn gateway_ready_verdict(facts: &GatewayReadyFacts) -> GatewayReadyVerdict {
    GatewayReadyVerdict {
        session_authority: session_authority_enabled(&AuthorityFacts {
            transport: facts.transport,
            authority_connection: facts.authority_connection,
        }),
        heartbeat: facts.transport == ReadyTransport::WebSocket && facts.heartbeat_capable,
        change_events: facts.change_events,
    }
}

/// Ordered `SkinPayload` (`change_watcher.skin_payload` ≈27-34): empty palettes/maps/strings are
/// the resolved defaults kept in field order. The generated contract also names `description`
/// but the emitter never writes it, so it is absent here on purpose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SkinPayload {
    pub name: String,
    pub colors: Vec<(String, String)>,
    pub light_colors: Vec<(String, String)>,
    pub dark_colors: Vec<(String, String)>,
    pub branding: Vec<(String, String)>,
    pub banner_logo: String,
    pub banner_hero: String,
    pub tool_prefix: String,
    pub help_header: String,
    pub custom_css: String,
}

impl SkinPayload {
    /// Wire object in emitter key order (serde_json's `preserve_order` keeps insertion order).
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert("name".into(), Value::String(self.name.clone()));
        out.insert("colors".into(), string_map(&self.colors));
        out.insert("light_colors".into(), string_map(&self.light_colors));
        out.insert("dark_colors".into(), string_map(&self.dark_colors));
        out.insert("branding".into(), string_map(&self.branding));
        out.insert(
            "banner_logo".into(),
            Value::String(self.banner_logo.clone()),
        );
        out.insert(
            "banner_hero".into(),
            Value::String(self.banner_hero.clone()),
        );
        out.insert(
            "tool_prefix".into(),
            Value::String(self.tool_prefix.clone()),
        );
        out.insert(
            "help_header".into(),
            Value::String(self.help_header.clone()),
        );
        out.insert("customCSS".into(), Value::String(self.custom_css.clone()));
        Value::Object(out)
    }
}

fn string_map(entries: &[(String, String)]) -> Value {
    let mut out = Map::new();
    for (key, value) in entries {
        out.insert(key.clone(), Value::String(value.clone()));
    }
    Value::Object(out)
}

/// `GatewayReadyPayload` wire shape. The struct fields follow `ws.py`'s literal order
/// (skin, change_events, heartbeat, replay_epoch, session_authority). `None` means the key is
/// omitted, matching `ws.py`'s conditional `**{...}` rather than an explicit JSON null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayReadyPayload {
    pub skin: SkinPayload,
    pub change_events: bool,
    pub heartbeat: Option<bool>,
    pub replay_epoch: String,
    pub session_authority: Option<bool>,
}

impl GatewayReadyPayload {
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert("skin".into(), self.skin.to_wire());
        out.insert("change_events".into(), Value::Bool(self.change_events));
        if let Some(heartbeat) = self.heartbeat {
            out.insert("heartbeat".into(), Value::Bool(heartbeat));
        }
        out.insert(
            "replay_epoch".into(),
            Value::String(self.replay_epoch.clone()),
        );
        if let Some(authority) = self.session_authority {
            out.insert("session_authority".into(), Value::Bool(authority));
        }
        Value::Object(out)
    }
}

/// Build the load-bearing first frame using the injected facts and the pure verdict.
pub fn gateway_ready(facts: &GatewayReadyFacts) -> GatewayEvent {
    let verdict = gateway_ready_verdict(facts);
    let payload = GatewayReadyPayload {
        skin: SkinPayload {
            name: facts.skin_name.clone(),
            ..SkinPayload::default()
        },
        change_events: verdict.change_events,
        // entry.py (stdio) omits heartbeat entirely; ws.py always sends it.
        heartbeat: if facts.transport == ReadyTransport::WebSocket {
            Some(verdict.heartbeat)
        } else {
            None
        },
        replay_epoch: facts.replay_epoch.clone(),
        // Only a true advertisement rides the wire; false is omitted like Python's conditional.
        session_authority: verdict.session_authority.then_some(true),
    };
    GatewayEvent::Ready(EventFrame::sessionless(payload.to_wire()))
}

/// Per-session monotonic sequence allocator (`event_replay._stamp_event`): starts at 1, only
/// session-scoped events are stamped. `previous` is the last seq seen for that session.
pub fn frame_seq(previous: Option<u64>, has_session_id: bool) -> Option<u64> {
    if !has_session_id {
        return None;
    }
    Some(previous.unwrap_or(0).saturating_add(1))
}

/// Owner execution stamp spread onto event params by `gateway/session_events.py::publish`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct EventContext {
    pub session_id: Option<String>,
    pub seq: Option<u64>,
    pub replay_epoch: Option<String>,
    pub authority_epoch: Option<i64>,
    pub execution_generation: Option<i64>,
    pub admission_id: Option<String>,
}

impl EventContext {
    /// Session-scoped context; `next_seq` then allocates 1, 2, … like Python.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: Some(session_id.into()),
            ..Self::default()
        }
    }

    /// Session-less broadcast context (no `session_id`, never a `seq`).
    pub fn global() -> Self {
        Self::default()
    }

    /// Allocate and store the next frame seq (no-op for a session-less context).
    pub fn next_seq(&mut self) -> Option<u64> {
        let next = frame_seq(self.seq, self.session_id.is_some());
        self.seq = next;
        next
    }

    fn frame(&self, payload: Value) -> EventFrame {
        EventFrame {
            session_id: self.session_id.clone(),
            seq: self.seq,
            replay_epoch: self.replay_epoch.clone(),
            authority_epoch: self.authority_epoch,
            execution_generation: self.execution_generation,
            admission_id: self.admission_id.clone(),
            payload,
        }
    }
}

/// Params of one `event` notification. The key order is the canonical Python order:
/// owner stamps, `type`, `session_id`, `payload`, `replay_epoch`, `seq`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EventFrame {
    pub session_id: Option<String>,
    pub seq: Option<u64>,
    pub replay_epoch: Option<String>,
    pub authority_epoch: Option<i64>,
    pub execution_generation: Option<i64>,
    pub admission_id: Option<String>,
    pub payload: Value,
}

impl EventFrame {
    /// Session-less frame (the ready frame carries neither `session_id` nor `seq`).
    pub fn sessionless(payload: Value) -> Self {
        Self {
            session_id: None,
            seq: None,
            replay_epoch: None,
            authority_epoch: None,
            execution_generation: None,
            admission_id: None,
            payload,
        }
    }

    /// The JSON-RPC `params` object, with Python key order.
    pub fn params(&self, event_type: &str) -> Value {
        let mut out = Map::new();
        if let Some(epoch) = self.authority_epoch {
            out.insert("authority_epoch".into(), Value::from(epoch));
        }
        if let Some(generation) = self.execution_generation {
            out.insert("execution_generation".into(), Value::from(generation));
        }
        if let Some(admission_id) = &self.admission_id {
            out.insert("admission_id".into(), Value::String(admission_id.clone()));
        }
        out.insert("type".into(), Value::String(event_type.to_string()));
        if let Some(session_id) = &self.session_id {
            out.insert("session_id".into(), Value::String(session_id.clone()));
        }
        out.insert("payload".into(), self.payload.clone());
        if let Some(replay_epoch) = &self.replay_epoch {
            out.insert("replay_epoch".into(), Value::String(replay_epoch.clone()));
        }
        if let Some(seq) = self.seq {
            out.insert("seq".into(), Value::from(seq));
        }
        Value::Object(out)
    }

    /// The complete JSON-RPC notification frame (`jsonrpc`/`method`/`params`).
    pub fn to_wire(&self, event_type: &str) -> Value {
        let mut out = Map::new();
        out.insert("jsonrpc".into(), Value::String(JSONRPC_VERSION.into()));
        out.insert("method".into(), Value::String(EVENT_METHOD.into()));
        out.insert("params".into(), self.params(event_type));
        Value::Object(out)
    }
}

/// Message row identity from stored/canonical history (`methods_prompt.py` ≈42-53, ≈396;
/// `ui-tui/src/__tests__/canonicalHistory.test.ts`). Optional payload extension, see module docs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageRef {
    pub id: String,
    pub role: String,
    pub content: Value,
}

impl MessageRef {
    pub fn new(id: impl Into<String>, role: impl Into<String>, content: Value) -> Self {
        Self {
            id: id.into(),
            role: role.into(),
            content,
        }
    }

    /// Object order `id`, `role`, `content` (the history-row shape).
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), Value::String(self.id.clone()));
        out.insert("role".into(), Value::String(self.role.clone()));
        out.insert("content".into(), self.content.clone());
        Value::Object(out)
    }
}

fn attach_message(payload: &mut Value, message: Option<&MessageRef>) {
    if let Some(message) = message {
        if let Value::Object(fields) = payload {
            fields.insert("message".into(), message.to_wire());
        }
    }
}

/// `MessageStartPayload` (`contracts/events.py` ≈135-151). Empty for an ordinary admission;
/// an automation claim adds the async-result card fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MessageStartPayload {
    pub display_kind: Option<String>,
    pub display_text: Option<String>,
    pub notification_category: Option<String>,
    pub text: Option<String>,
    pub turn_id: Option<String>,
}

impl MessageStartPayload {
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        if let Some(value) = &self.display_kind {
            out.insert("display_kind".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.display_text {
            out.insert("display_text".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.notification_category {
            out.insert("notification_category".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.text {
            out.insert("text".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.turn_id {
            out.insert("turn_id".into(), Value::String(value.clone()));
        }
        Value::Object(out)
    }
}

/// `MessageDeltaPayload` (`contracts/events.py` ≈164-178). `text: null` is a real segment
/// boundary, so a provided `None` is serialized as JSON null (not omitted).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MessageDeltaPayload {
    pub text: Option<String>,
    pub rendered: Option<String>,
    pub verbose: Option<bool>,
    pub turn_id: Option<String>,
    pub segment: Option<i64>,
    pub offset: Option<i64>,
}

impl MessageDeltaPayload {
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "text".into(),
            self.text
                .as_ref()
                .map_or(Value::Null, |text| Value::String(text.clone())),
        );
        if let Some(value) = &self.rendered {
            out.insert("rendered".into(), Value::String(value.clone()));
        }
        if let Some(value) = self.verbose {
            out.insert("verbose".into(), Value::Bool(value));
        }
        if let Some(value) = &self.turn_id {
            out.insert("turn_id".into(), Value::String(value.clone()));
        }
        if let Some(value) = self.segment {
            out.insert("segment".into(), Value::from(value));
        }
        if let Some(value) = self.offset {
            out.insert("offset".into(), Value::from(value));
        }
        Value::Object(out)
    }
}

/// `prompt_turn._result_status` / generated `TurnStatus` literal union.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TurnStatus {
    Complete,
    Error,
    Interrupted,
}

impl TurnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Error => "error",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "complete" => Some(Self::Complete),
            "error" => Some(Self::Error),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

/// `MessageCompletePayload` (`contracts/events.py` ≈281-305) plus the three producer-owned
/// keys a canonical `message.complete` carries (`content`, `admission_id`, `outcome` — captured
/// in `apps/desktop/src/lib/execution-authority.frames.json` ≈96-104). The three extras sit
/// directly after `text` to match that captured frame.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MessageCompletePayload {
    pub text: Value,
    pub content: Option<Value>,
    pub admission_id: Option<String>,
    pub outcome: Option<String>,
    pub usage: Option<Value>,
    pub status: Option<TurnStatus>,
    pub reasoning: Option<String>,
    pub warning: Option<String>,
    pub response_previewed: Option<bool>,
    pub response_reused: Option<bool>,
    pub response_transformed: Option<bool>,
    pub billing: Option<Value>,
    pub failure_reason: Option<String>,
    pub rendered: Option<String>,
    pub error: Option<String>,
    pub recoverable: Option<bool>,
    pub error_surface: Option<Value>,
    pub partial: Option<bool>,
    pub persisted_turn: Option<Value>,
}

impl MessageCompletePayload {
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert("text".into(), self.text.clone());
        if let Some(value) = &self.content {
            out.insert("content".into(), value.clone());
        }
        if let Some(value) = &self.admission_id {
            out.insert("admission_id".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.outcome {
            out.insert("outcome".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.usage {
            out.insert("usage".into(), value.clone());
        }
        if let Some(value) = self.status {
            out.insert("status".into(), Value::String(value.as_str().into()));
        }
        if let Some(value) = &self.reasoning {
            out.insert("reasoning".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.warning {
            out.insert("warning".into(), Value::String(value.clone()));
        }
        if let Some(value) = self.response_previewed {
            out.insert("response_previewed".into(), Value::Bool(value));
        }
        if let Some(value) = self.response_reused {
            out.insert("response_reused".into(), Value::Bool(value));
        }
        if let Some(value) = self.response_transformed {
            out.insert("response_transformed".into(), Value::Bool(value));
        }
        if let Some(value) = &self.billing {
            out.insert("billing".into(), value.clone());
        }
        if let Some(value) = &self.failure_reason {
            out.insert("failure_reason".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.rendered {
            out.insert("rendered".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.error {
            out.insert("error".into(), Value::String(value.clone()));
        }
        if let Some(value) = self.recoverable {
            out.insert("recoverable".into(), Value::Bool(value));
        }
        if let Some(value) = &self.error_surface {
            out.insert("error_surface".into(), value.clone());
        }
        if let Some(value) = self.partial {
            out.insert("partial".into(), Value::Bool(value));
        }
        if let Some(value) = &self.persisted_turn {
            out.insert("persisted_turn".into(), value.clone());
        }
        Value::Object(out)
    }
}

/// Committed session mutation receipt published as `session.updated`
/// (`gateway/session_mutations.py` ≈352, captured frame ≈265-274). `session.created` reuses
/// the same shape for symmetry (no Python emitter exists for it — see module caveats).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionReceipt {
    pub session_id: String,
    pub stored_session_id: Option<String>,
    pub revision: Option<i64>,
    pub operation: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
}

impl SessionReceipt {
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert("session_id".into(), Value::String(self.session_id.clone()));
        if let Some(value) = &self.stored_session_id {
            out.insert("stored_session_id".into(), Value::String(value.clone()));
        }
        if let Some(value) = self.revision {
            out.insert("revision".into(), Value::from(value));
        }
        if let Some(value) = &self.operation {
            out.insert("operation".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.title {
            out.insert("title".into(), Value::String(value.clone()));
        }
        if let Some(value) = &self.status {
            out.insert("status".into(), Value::String(value.clone()));
        }
        Value::Object(out)
    }
}

/// Typed server→client event. The variant fixes the `type` string; the frame carries every
/// other injected fact. `Notification` is the escape hatch for the remaining event names.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum GatewayEvent {
    Ready(EventFrame),
    MessageStart(EventFrame),
    MessageDelta(EventFrame),
    MessageComplete(EventFrame),
    SessionCreated(EventFrame),
    SessionUpdated(EventFrame),
    Notification {
        event_type: String,
        frame: EventFrame,
    },
}

impl GatewayEvent {
    /// Stable wire `type` for this event (`apps/shared/src/gateway-events.ts` ≈56-83).
    pub fn as_str(&self) -> &str {
        match self {
            Self::Ready(_) => GATEWAY_READY,
            Self::MessageStart(_) => MESSAGE_START,
            Self::MessageDelta(_) => MESSAGE_DELTA,
            Self::MessageComplete(_) => MESSAGE_COMPLETE,
            Self::SessionCreated(_) => SESSION_CREATED,
            Self::SessionUpdated(_) => SESSION_UPDATED,
            Self::Notification { event_type, .. } => event_type.as_str(),
        }
    }

    pub fn frame(&self) -> &EventFrame {
        match self {
            Self::Ready(frame)
            | Self::MessageStart(frame)
            | Self::MessageDelta(frame)
            | Self::MessageComplete(frame)
            | Self::SessionCreated(frame)
            | Self::SessionUpdated(frame) => frame,
            Self::Notification { frame, .. } => frame,
        }
    }

    /// Full JSON-RPC frame with Python key order (`serde_json` is built with `preserve_order`).
    pub fn to_wire(&self) -> Value {
        self.frame().to_wire(self.as_str())
    }

    /// Only the notification `params` (the shape `event_replay` stores/replays).
    pub fn params(&self) -> Value {
        self.frame().params(self.as_str())
    }
}

/// `message.start` builder.
pub fn message_start(
    ctx: &EventContext,
    payload: &MessageStartPayload,
    message: Option<&MessageRef>,
) -> GatewayEvent {
    let mut body = payload.to_wire();
    attach_message(&mut body, message);
    GatewayEvent::MessageStart(ctx.frame(body))
}

/// `message.delta` builder.
pub fn message_delta(
    ctx: &EventContext,
    payload: &MessageDeltaPayload,
    message: Option<&MessageRef>,
) -> GatewayEvent {
    let mut body = payload.to_wire();
    attach_message(&mut body, message);
    GatewayEvent::MessageDelta(ctx.frame(body))
}

/// `message.complete` builder.
pub fn message_complete(
    ctx: &EventContext,
    payload: &MessageCompletePayload,
    message: Option<&MessageRef>,
) -> GatewayEvent {
    let mut body = payload.to_wire();
    attach_message(&mut body, message);
    GatewayEvent::MessageComplete(ctx.frame(body))
}

/// `session.created` builder (Phase-2 Rust addition; no Python emitter).
pub fn session_created(ctx: &EventContext, receipt: &SessionReceipt) -> GatewayEvent {
    GatewayEvent::SessionCreated(ctx.frame(receipt.to_wire()))
}

/// `session.updated` builder (committed mutation receipt).
pub fn session_updated(ctx: &EventContext, receipt: &SessionReceipt) -> GatewayEvent {
    GatewayEvent::SessionUpdated(ctx.frame(receipt.to_wire()))
}

/// Generic notification envelope for any other event name with an already-shaped payload.
pub fn notification(
    event_type: impl Into<String>,
    ctx: &EventContext,
    payload: Value,
) -> GatewayEvent {
    GatewayEvent::Notification {
        event_type: event_type.into(),
        frame: ctx.frame(payload),
    }
}
