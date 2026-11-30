//! Live token streaming bridge: connect `LlmClient` text deltas to canonical gateway frames.
//!
//! The current turn path (`gateway_server::handle_prompt_submit`) runs the whole answer through
//! `agent_loop::run_turn` first and only then emits `message.delta` frames by chunking the final
//! text. This module owns the *live* half: it accepts an injected frame writer (the WebSocket
//! send half), a bound session/profile and a seq seed, hands the LLM streaming client a plain
//! `FnMut(&str)` callback, and turns each incremental delta into a canonical `message.delta`
//! event plus one terminal `message.complete` event.
//!
//! Wire shapes are **not** reimplemented here. Every frame is built by the pure cores in
//! [`crate::gateway_events`] (`EventContext`, `message_delta`, `message_complete`) and the frame
//! plan in [`crate::gateway_turn`] fixes the order `message.start` → `message.delta`* →
//! `message.complete`. The only new decisions are stateful (when to emit, when to refuse), and
//! those are factored into small pure helpers ([`delta_disposition`], [`finish_disposition`],
//! [`allocate_seq`]) that are unit-tested without a socket.
//!
//! The streaming callback contract comes from `hermes_providers::Transport::chat_stream`
//! (`rust/hermes_providers/src/transport.rs:323`): `on_delta: &mut F where F: FnMut(&str)`. Because
//! that callback cannot return a result, failures are recorded on the bridge (typed, stringless)
//! and surfaced by [`StreamBridge::on_delta`] / [`StreamBridge::finish`] / [`StreamBridge::last_error`].
//!
//! Fail-closed rules: an unbound session/profile, an invalid or overflowing seq, a byte cap
//! breach and a send failure each produce a typed [`StreamRefusal`], poison the bridge, and never
//! fabricate a `message.complete`. No error or log string ever carries a token or prompt: the
//! delta text is used only as the legitimate `payload.text` of an emitted frame.

use std::marker::PhantomData;

use serde::Serialize;
use serde_json::Value;

use crate::gateway_events::{
    EventContext, MessageCompletePayload, MessageDeltaPayload, TurnStatus, message_complete,
    message_delta,
};

/// Canonical event names, mirrored from the pure wire core so callers need no second import.
pub const EVENT_MESSAGE_DELTA: &str = crate::gateway_events::MESSAGE_DELTA;
pub const EVENT_MESSAGE_COMPLETE: &str = crate::gateway_events::MESSAGE_COMPLETE;

// --------------------------------------------------------------------------- #
// Pure decisions (no socket, clock, environment or session lookup)
// --------------------------------------------------------------------------- #

/// Every reason a live stream refuses to emit a frame. Deliberately stringless: a refusal is a
/// code, never a repr of the token or the prompt that triggered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamRefusal {
    /// No session id was bound, so a session-scoped event cannot be addressed.
    NoSession,
    /// No profile was bound (a stream is always owned by one profile).
    NoProfile,
    /// The seq seed is zero; session event seq starts at one.
    InvalidFirstSeq,
    /// The next seq would overflow `u64` (or the source is exhausted).
    SeqOverflow,
    /// Emitting this delta would exceed the injected total-byte cap.
    CapExceeded,
    /// The frame writer rejected the frame.
    SendFailed,
    /// A delta or finish arrived after the terminal frame was emitted.
    AlreadyFinished,
}

impl StreamRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoSession => "no_session",
            Self::NoProfile => "no_profile",
            Self::InvalidFirstSeq => "invalid_first_seq",
            Self::SeqOverflow => "seq_overflow",
            Self::CapExceeded => "cap_exceeded",
            Self::SendFailed => "send_failed",
            Self::AlreadyFinished => "already_finished",
        }
    }
}

/// Pure decision for one incoming delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaDisposition {
    /// Emit a `message.delta` frame for this text.
    Emit,
    /// An empty delta: skip it without consuming a seq or poisoning the stream.
    Coalesce,
    /// Refuse with a typed reason.
    Refuse(StreamRefusal),
}

/// Allocate the next monotonic event seq from the last one handed out. `first` is the seq used
/// when nothing has been emitted yet; zero is refused so the wire never carries a null stamp.
pub fn allocate_seq(last: Option<u64>, first: u64) -> Option<u64> {
    match last {
        None => (first != 0).then_some(first),
        Some(last) => last.checked_add(1),
    }
}

/// Decide whether a delta may be emitted. Checks run coarsest-first and never look at content
/// beyond `is_empty()`/`len()`; the text itself is only copied into a frame when the verdict is
/// [`DeltaDisposition::Emit`].
pub fn delta_disposition(
    session_bound: bool,
    profile_bound: bool,
    finished: bool,
    poison: Option<StreamRefusal>,
    bytes_used: usize,
    byte_cap: usize,
    delta: &str,
) -> DeltaDisposition {
    if let Some(reason) = poison {
        return DeltaDisposition::Refuse(reason);
    }
    if finished {
        return DeltaDisposition::Refuse(StreamRefusal::AlreadyFinished);
    }
    if !session_bound {
        return DeltaDisposition::Refuse(StreamRefusal::NoSession);
    }
    if !profile_bound {
        return DeltaDisposition::Refuse(StreamRefusal::NoProfile);
    }
    if delta.is_empty() {
        return DeltaDisposition::Coalesce;
    }
    if delta.len() > byte_cap.saturating_sub(bytes_used) {
        return DeltaDisposition::Refuse(StreamRefusal::CapExceeded);
    }
    DeltaDisposition::Emit
}

/// Decide whether the terminal `message.complete` may be emitted. A poisoned or already-finished
/// bridge never gets a second completion.
pub fn finish_disposition(
    session_bound: bool,
    profile_bound: bool,
    finished: bool,
    poison: Option<StreamRefusal>,
) -> Result<(), StreamRefusal> {
    if let Some(reason) = poison {
        return Err(reason);
    }
    if finished {
        return Err(StreamRefusal::AlreadyFinished);
    }
    if !session_bound {
        return Err(StreamRefusal::NoSession);
    }
    if !profile_bound {
        return Err(StreamRefusal::NoProfile);
    }
    Ok(())
}

// --------------------------------------------------------------------------- #
// Injected facts and observable state
// --------------------------------------------------------------------------- #

/// Everything bound at construction. A default config fails closed (`first_seq == 0`, no session
/// or profile), matching the other decision modules in this crate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamConfig {
    /// Session every emitted event is addressed to; required.
    pub session_id: Option<String>,
    /// Owning profile home/id; required for binding, not written on the canonical wire.
    pub profile: Option<String>,
    /// Seq stamped on the first emitted event (subsequent frames increment it).
    pub first_seq: u64,
    /// Maximum total delta text bytes this bridge may emit.
    pub byte_cap: usize,
    /// Optional canonical `turn_id` carried on delta/complete payloads.
    pub turn_id: Option<String>,
    /// Replay epoch stamped on every event.
    pub replay_epoch: Option<String>,
    /// Admission id stamped on every event.
    pub admission_id: Option<String>,
}

/// Read-only view of the bridge, handy for tests and telemetry without exposing the writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamTelemetry {
    pub session_id: Option<String>,
    pub profile: Option<String>,
    pub delta_frames: usize,
    pub emitted_bytes: usize,
    pub last_seq: Option<u64>,
    pub first_token_latency_ms: Option<u128>,
    pub finished: bool,
    pub poison: Option<StreamRefusal>,
}

// --------------------------------------------------------------------------- #
// The bridge
// --------------------------------------------------------------------------- #

/// Owns one live stream for one bound session/profile.
///
/// `S` is the frame writer (`FnMut(Value) -> Result<(), E> + Send`): it receives fully rendered
/// JSON-RPC event frames from the pure wire core. `C` is a monotonic millisecond clock
/// (`Fn() -> u128 + Send`) used only for first-token latency. `E` is the writer's error type and
/// is discarded on failure so no error text can leak back into the stream.
pub struct StreamBridge<S, C, E> {
    sender: S,
    clock: C,
    config: StreamConfig,
    seq: Option<u64>,
    delta_frames: usize,
    emitted_bytes: usize,
    started_at: u128,
    first_token_at: Option<u128>,
    finished: bool,
    poison: Option<StreamRefusal>,
    last_error: Option<StreamRefusal>,
    phantom: PhantomData<fn() -> E>,
}

impl<S, C, E> StreamBridge<S, C, E>
where
    S: FnMut(Value) -> Result<(), E> + Send,
    C: Fn() -> u128 + Send,
{
    /// Bind a bridge. The clock is read once here to establish the latency origin.
    pub fn new(sender: S, clock: C, config: StreamConfig) -> Self {
        let started_at = clock();
        Self {
            sender,
            clock,
            config,
            seq: None,
            delta_frames: 0,
            emitted_bytes: 0,
            started_at,
            first_token_at: None,
            finished: false,
            poison: None,
            last_error: None,
            phantom: PhantomData,
        }
    }

    /// Adapter for `hermes_providers::Transport::chat_stream`'s `&mut F where F: FnMut(&str)`.
    /// The provider callback is infallible, so failures are recorded on the bridge instead.
    pub fn callback(&mut self) -> impl FnMut(&str) + '_ {
        move |delta: &str| {
            let _ = self.on_delta(delta);
        }
    }

    /// Feed one incremental delta. Empty deltas are coalesced; every accepted delta consumes one
    /// seq and emits one canonical `message.delta` frame.
    pub fn on_delta(&mut self, delta: &str) -> Result<(), StreamRefusal> {
        let disposition = delta_disposition(
            self.session_bound(),
            self.profile_bound(),
            self.finished,
            self.poison,
            self.emitted_bytes,
            self.config.byte_cap,
            delta,
        );
        match disposition {
            DeltaDisposition::Coalesce => {
                self.last_error = None;
                Ok(())
            }
            DeltaDisposition::Refuse(reason) => self.fail(reason),
            DeltaDisposition::Emit => self.emit_delta(delta),
        }
    }

    /// Emit the single terminal `message.complete` with the full answer text. A poisoned bridge
    /// refuses (no fake completion); a finished bridge refuses a second completion.
    pub fn finish(&mut self, full_text: &str) -> Result<(), StreamRefusal> {
        if let Err(reason) = finish_disposition(
            self.session_bound(),
            self.profile_bound(),
            self.finished,
            self.poison,
        ) {
            return self.fail(reason);
        }
        let Some(seq) = allocate_seq(self.seq, self.config.first_seq) else {
            return self.fail(StreamRefusal::SeqOverflow);
        };
        let ctx = self.context(seq);
        let event = message_complete(
            &ctx,
            &MessageCompletePayload {
                text: Value::String(full_text.to_owned()),
                status: Some(TurnStatus::Complete),
                ..MessageCompletePayload::default()
            },
            None,
        );
        if let Err(error) = (self.sender)(event.to_wire()) {
            drop(error);
            return self.fail(StreamRefusal::SendFailed);
        }
        self.seq = Some(seq);
        self.finished = true;
        self.last_error = None;
        Ok(())
    }

    /// Last refusal recorded by the infallible [`StreamBridge::callback`], cleared on success.
    pub fn last_error(&self) -> Option<StreamRefusal> {
        self.last_error
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Milliseconds from construction to the first emitted delta, if any.
    pub fn first_token_latency_ms(&self) -> Option<u128> {
        self.first_token_at
            .map(|at| at.saturating_sub(self.started_at))
    }

    pub fn telemetry(&self) -> StreamTelemetry {
        StreamTelemetry {
            session_id: self.config.session_id.clone(),
            profile: self.config.profile.clone(),
            delta_frames: self.delta_frames,
            emitted_bytes: self.emitted_bytes,
            last_seq: self.seq,
            first_token_latency_ms: self.first_token_latency_ms(),
            finished: self.finished,
            poison: self.poison,
        }
    }

    fn emit_delta(&mut self, delta: &str) -> Result<(), StreamRefusal> {
        let Some(seq) = allocate_seq(self.seq, self.config.first_seq) else {
            return self.fail(StreamRefusal::SeqOverflow);
        };
        let ctx = self.context(seq);
        let event = message_delta(
            &ctx,
            &MessageDeltaPayload {
                text: Some(delta.to_owned()),
                turn_id: self.config.turn_id.clone(),
                ..MessageDeltaPayload::default()
            },
            None,
        );
        if let Err(error) = (self.sender)(event.to_wire()) {
            drop(error);
            return self.fail(StreamRefusal::SendFailed);
        }
        self.seq = Some(seq);
        self.delta_frames += 1;
        self.emitted_bytes = self.emitted_bytes.saturating_add(delta.len());
        if self.first_token_at.is_none() {
            self.first_token_at = Some((self.clock)());
        }
        self.last_error = None;
        Ok(())
    }

    fn context(&self, seq: u64) -> EventContext {
        EventContext {
            session_id: self.config.session_id.clone(),
            seq: Some(seq),
            replay_epoch: self.config.replay_epoch.clone(),
            authority_epoch: None,
            execution_generation: None,
            admission_id: self.config.admission_id.clone(),
        }
    }

    fn session_bound(&self) -> bool {
        self.config
            .session_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
    }

    fn profile_bound(&self) -> bool {
        self.config
            .profile
            .as_deref()
            .is_some_and(|id| !id.is_empty())
    }

    fn fail(&mut self, reason: StreamRefusal) -> Result<(), StreamRefusal> {
        self.poison = Some(reason);
        self.last_error = Some(reason);
        Err(reason)
    }
}

// --------------------------------------------------------------------------- #
// Tests: recording sink, no network
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    fn config(session_id: &str, first_seq: u64, byte_cap: usize) -> StreamConfig {
        StreamConfig {
            session_id: Some(session_id.to_owned()),
            profile: Some("profile-home".to_owned()),
            first_seq,
            byte_cap,
            turn_id: Some("turn-1".to_owned()),
            replay_epoch: Some("rust-gateway".to_owned()),
            admission_id: Some("adm-1".to_owned()),
        }
    }

    fn frames_of(frame: &Value) -> &str {
        frame["params"]["type"].as_str().unwrap_or("")
    }

    fn seq_of(frame: &Value) -> Option<u64> {
        frame["params"]["seq"].as_u64()
    }

    fn text_of(frame: &Value) -> Option<&str> {
        frame["params"]["payload"]["text"].as_str()
    }

    #[test]
    fn incremental_deltas_produce_ordered_canonical_frames() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink);
        let sender = move |frame: Value| -> Result<(), ()> {
            captured.lock().unwrap().push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", 3, 1024));
        assert_eq!(bridge.on_delta("Hel"), Ok(()));
        assert_eq!(bridge.on_delta("lo"), Ok(()));
        assert_eq!(bridge.on_delta(" world"), Ok(()));
        assert_eq!(bridge.finish("Hello world"), Ok(()));

        let frames = sink.lock().unwrap();
        let kinds: Vec<&str> = frames.iter().map(frames_of).collect();
        assert_eq!(
            kinds,
            vec![
                EVENT_MESSAGE_DELTA,
                EVENT_MESSAGE_DELTA,
                EVENT_MESSAGE_DELTA,
                EVENT_MESSAGE_COMPLETE,
            ]
        );
        let seqs: Vec<Option<u64>> = frames.iter().map(seq_of).collect();
        assert_eq!(seqs, vec![Some(3), Some(4), Some(5), Some(6)]);
        let texts: Vec<Option<&str>> = frames.iter().map(text_of).collect();
        assert_eq!(
            texts,
            vec![Some("Hel"), Some("lo"), Some(" world"), Some("Hello world")]
        );
        assert_eq!(frames[0]["params"]["session_id"], "session-1");
        assert_eq!(frames[0]["params"]["payload"]["turn_id"], "turn-1");
        let telemetry = bridge.telemetry();
        assert_eq!(telemetry.delta_frames, 3);
        assert_eq!(telemetry.emitted_bytes, 11);
        assert_eq!(telemetry.last_seq, Some(6));
        assert!(telemetry.finished);
    }

    #[test]
    fn empty_deltas_are_coalesced_without_consuming_seq() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink);
        let sender = move |frame: Value| -> Result<(), ()> {
            captured.lock().unwrap().push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", 1, 1024));
        assert_eq!(bridge.on_delta(""), Ok(()));
        assert_eq!(bridge.on_delta("a"), Ok(()));
        assert_eq!(bridge.on_delta(""), Ok(()));
        assert_eq!(bridge.finish("a"), Ok(()));

        let frames = sink.lock().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(seq_of(&frames[0]), Some(1));
        assert_eq!(seq_of(&frames[1]), Some(2));
        assert_eq!(bridge.telemetry().delta_frames, 1);
    }

    #[test]
    fn finish_emits_complete_exactly_once() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink);
        let sender = move |frame: Value| -> Result<(), ()> {
            captured.lock().unwrap().push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", 1, 1024));
        assert_eq!(bridge.finish("done"), Ok(()));
        assert_eq!(bridge.finish("again"), Err(StreamRefusal::AlreadyFinished));
        let frames = sink.lock().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames_of(&frames[0]), EVENT_MESSAGE_COMPLETE);
        assert_eq!(text_of(&frames[0]), Some("done"));
    }

    #[test]
    fn post_finish_delta_is_refused_and_never_emitted() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink);
        let sender = move |frame: Value| -> Result<(), ()> {
            captured.lock().unwrap().push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", 1, 1024));
        assert_eq!(bridge.finish("done"), Ok(()));
        assert_eq!(bridge.on_delta("late"), Err(StreamRefusal::AlreadyFinished));
        let frames = sink.lock().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames_of(&frames[0]), EVENT_MESSAGE_COMPLETE);
    }

    #[test]
    fn byte_cap_is_enforced_and_poisons_without_fake_completion() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink);
        let sender = move |frame: Value| -> Result<(), ()> {
            captured.lock().unwrap().push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", 1, 4));
        assert_eq!(bridge.on_delta("abc"), Ok(()));
        assert_eq!(bridge.on_delta("de"), Err(StreamRefusal::CapExceeded));
        assert_eq!(bridge.finish("abcde"), Err(StreamRefusal::CapExceeded));
        let frames = sink.lock().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames_of(&frames[0]), EVENT_MESSAGE_DELTA);
        assert!(!bridge.is_finished());
        assert_eq!(bridge.telemetry().poison, Some(StreamRefusal::CapExceeded));
    }

    #[test]
    fn send_error_propagates_without_leaking_token_text() {
        let sender = |_frame: Value| -> Result<(), &'static str> { Err("network failure") };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", 1, 1024));
        assert_eq!(
            bridge.on_delta("secret-token"),
            Err(StreamRefusal::SendFailed)
        );
        assert_eq!(
            bridge.finish("secret-token"),
            Err(StreamRefusal::SendFailed)
        );
        assert_eq!(bridge.last_error(), Some(StreamRefusal::SendFailed));
        let rendered = format!("{:?}", StreamRefusal::SendFailed);
        assert!(!rendered.contains("secret-token"));
        assert_eq!(rendered, "SendFailed");
    }

    #[test]
    fn cross_session_bridges_keep_independent_seq_and_binding() {
        let first = Arc::new(Mutex::new(Vec::new()));
        let second = Arc::new(Mutex::new(Vec::new()));
        let a = Arc::clone(&first);
        let b = Arc::clone(&second);
        let mut bridge_a = StreamBridge::new(
            move |frame: Value| -> Result<(), ()> {
                a.lock().unwrap().push(frame);
                Ok(())
            },
            || 0u128,
            config("session-a", 1, 1024),
        );
        let mut bridge_b = StreamBridge::new(
            move |frame: Value| -> Result<(), ()> {
                b.lock().unwrap().push(frame);
                Ok(())
            },
            || 0u128,
            config("session-b", 1, 1024),
        );
        assert_eq!(bridge_a.on_delta("x"), Ok(()));
        assert_eq!(bridge_a.finish("x"), Ok(()));
        assert_eq!(bridge_b.on_delta("y"), Ok(()));
        assert_eq!(bridge_b.on_delta("z"), Ok(()));
        assert_eq!(bridge_b.finish("yz"), Ok(()));

        let frames_a = first.lock().unwrap();
        let frames_b = second.lock().unwrap();
        assert_eq!(
            frames_a.iter().map(seq_of).collect::<Vec<_>>(),
            vec![Some(1), Some(2)]
        );
        assert_eq!(
            frames_b.iter().map(seq_of).collect::<Vec<_>>(),
            vec![Some(1), Some(2), Some(3)]
        );
        assert!(
            frames_a
                .iter()
                .all(|f| f["params"]["session_id"] == "session-a")
        );
        assert!(
            frames_b
                .iter()
                .all(|f| f["params"]["session_id"] == "session-b")
        );
    }

    #[test]
    fn fails_closed_without_session_or_profile() {
        let mut unbound = StreamBridge::new(
            |_frame: Value| -> Result<(), ()> { Ok(()) },
            || 0u128,
            StreamConfig::default(),
        );
        assert_eq!(unbound.on_delta("x"), Err(StreamRefusal::NoSession));
        assert_eq!(unbound.finish("x"), Err(StreamRefusal::NoSession));

        let mut no_profile = StreamBridge::new(
            |_frame: Value| -> Result<(), ()> { Ok(()) },
            || 0u128,
            StreamConfig {
                session_id: Some("session-1".to_owned()),
                first_seq: 1,
                ..StreamConfig::default()
            },
        );
        assert_eq!(no_profile.on_delta("x"), Err(StreamRefusal::NoProfile));
    }

    #[test]
    fn seq_overflow_is_refused_after_u64_max() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink);
        let sender = move |frame: Value| -> Result<(), ()> {
            captured.lock().unwrap().push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", u64::MAX, 1024));
        assert_eq!(bridge.on_delta("a"), Ok(()));
        assert_eq!(bridge.on_delta("b"), Err(StreamRefusal::SeqOverflow));
        assert_eq!(bridge.finish("ab"), Err(StreamRefusal::SeqOverflow));
        assert_eq!(sink.lock().unwrap().len(), 1);
    }

    #[test]
    fn first_token_latency_uses_injected_clock() {
        let now = Arc::new(AtomicU64::new(10));
        let clock_now = Arc::clone(&now);
        let clock = move || clock_now.load(Ordering::Relaxed) as u128;
        let mut bridge = StreamBridge::new(
            |_frame: Value| -> Result<(), ()> { Ok(()) },
            clock,
            config("session-1", 1, 1024),
        );
        assert_eq!(bridge.first_token_latency_ms(), None);
        now.store(12, Ordering::Relaxed);
        assert_eq!(bridge.on_delta(""), Ok(()));
        assert_eq!(bridge.first_token_latency_ms(), None);
        now.store(25, Ordering::Relaxed);
        assert_eq!(bridge.on_delta("x"), Ok(()));
        assert_eq!(bridge.first_token_latency_ms(), Some(15));
    }

    #[test]
    fn callback_matches_provider_fn_mut_shape() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&sink);
        let sender = move |frame: Value| -> Result<(), ()> {
            captured.lock().unwrap().push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, config("session-1", 1, 1024));
        {
            let mut on_delta = bridge.callback();
            on_delta("a");
            on_delta("");
            on_delta("b");
        }
        assert_eq!(bridge.last_error(), None);
        assert_eq!(bridge.finish("ab"), Ok(()));
        let frames = sink.lock().unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(text_of(&frames[0]), Some("a"));
        assert_eq!(text_of(&frames[1]), Some("b"));
        assert_eq!(frames_of(&frames[2]), EVENT_MESSAGE_COMPLETE);
    }

    #[test]
    fn pure_allocator_and_dispositions_fail_closed() {
        assert_eq!(allocate_seq(None, 0), None);
        assert_eq!(allocate_seq(None, 5), Some(5));
        assert_eq!(allocate_seq(Some(5), 5), Some(6));
        assert_eq!(allocate_seq(Some(u64::MAX), 1), None);
        assert_eq!(
            delta_disposition(true, true, false, None, 0, 4, ""),
            DeltaDisposition::Coalesce
        );
        assert_eq!(
            delta_disposition(true, true, false, None, 3, 5, "ab"),
            DeltaDisposition::Emit
        );
        assert_eq!(
            delta_disposition(true, true, false, None, 3, 4, "abc"),
            DeltaDisposition::Refuse(StreamRefusal::CapExceeded)
        );
        assert_eq!(
            delta_disposition(true, true, true, None, 0, 4, "a"),
            DeltaDisposition::Refuse(StreamRefusal::AlreadyFinished)
        );
        assert_eq!(
            finish_disposition(false, true, false, None),
            Err(StreamRefusal::NoSession)
        );
        assert_eq!(finish_disposition(true, true, false, None), Ok(()));
    }
}
