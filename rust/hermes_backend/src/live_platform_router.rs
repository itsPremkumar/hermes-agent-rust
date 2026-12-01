// Live ingress -> turn -> egress router for the Rust native gateway.
//
// This is the missing connection between a platform adapter's admitted ingress and the
// gateway turn/egress path. It owns no socket, no LLM and no clock:
//
// - Adapters are injected as `Rc<dyn PlatformAdapter>`, keyed by a normalized platform
//   id. The four live shells (`live_telegram`, `live_discord_adapter`,
//   `live_slack_adapter`, `live_matrix_adapter`) implement that seam here by mapping
//   their own verdicts onto one closed vocabulary. A host may implement the same trait
//   for any further adapter without touching this file.
// - `ingress` calls the adapter's admission method, maps Admit / Route / Ignored /
//   Refused, carries chat/thread identity, prompt text, receiving and turn profile and
//   an opaque dedupe key, and refuses an unbound profile, a wrong-bot stamp or a
//   duplicate before any turn is scheduled.
// - `egress` calls the adapter's dispatch ONLY when the reply's profile stamp equals the
//   receiving adapter's bound profile. `Route` changes where the turn RUNS, never which
//   bot may DELIVER (`gateway/AGENTS.md` section "Profile scope": the receiving bot is
//   the delivery bot), so a foreign-profile reply can never reach another bot's adapter.
// - The turn is an injected `Fn(RoutedIngress) -> Result<String, RouterRefusal>` seam,
//   which a host binds to `prompt.submit` (`gateway_server.rs`) and tests replace with a
//   counter. No credentials, home, env or profile-global read happens here.
//
// No error or refusal carries a raw event, prompt, chat id, token or config value:
// `RouterRefusal` is a closed set of static sentences. Dedupe keys are opaque routing
// identifiers, never logs. This module logs nothing.
//
// Host wiring: add `pub mod live_platform_router;` to `src/lib.rs`, register the
// constructed adapters, bind the turn seam to the gateway's `prompt.submit` path and
// call `run_turn` from the owning profile's bound activity scope. Until then the module
// is inert: no branch constructs a router or opens a transport.

#![deny(warnings)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

use serde_json::Value;

use crate::live_discord_adapter::{
    DiscordAdapter, DiscordError, IngressVerdict as DiscordIngress,
    OutboundMessage as DiscordOutbound, OutboundVerdict as DiscordOutboundVerdict,
};
use crate::live_matrix_adapter::{
    DispatchVerdict as MatrixDispatchVerdict, IngressVerdict as MatrixIngress, MatrixAdapter,
    MatrixRefusal, OutboundMessage as MatrixOutbound,
};
use crate::live_slack_adapter::{
    DispatchVerdict as SlackDispatchVerdict, IngressVerdict as SlackIngress,
    OutboundIntent as SlackIntent, OutboundMessage as SlackOutbound, SlackAdapter, SlackError,
};
use crate::live_telegram::{
    IngressVerdict as TelegramIngress, OutboundMessage as TelegramOutbound, TelegramAdapter,
    TelegramError,
};

// --------------------------------------------------------------------------- //
// Closed error vocabulary (static sentences only)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterRefusal {
    InvalidPlatform,
    UnknownPlatform,
    UnboundProfile,
    WrongBot,
    Duplicate,
    MalformedIngress,
    AdapterRefused,
    DispatchRefused,
    AlreadyRegistered,
    NoTurnSeam,
}

impl RouterRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidPlatform => "invalid_platform",
            Self::UnknownPlatform => "unknown_platform",
            Self::UnboundProfile => "unbound_profile",
            Self::WrongBot => "wrong_bot",
            Self::Duplicate => "duplicate",
            Self::MalformedIngress => "malformed_ingress",
            Self::AdapterRefused => "adapter_refused",
            Self::DispatchRefused => "dispatch_refused",
            Self::AlreadyRegistered => "already_registered",
            Self::NoTurnSeam => "no_turn_seam",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::InvalidPlatform => "refused: platform id is empty",
            Self::UnknownPlatform => "refused: no adapter is registered for this platform",
            Self::UnboundProfile => "refused: receiving profile is unbound",
            Self::WrongBot => "refused: reply profile differs from the receiving bot",
            Self::Duplicate => "refused: ingress event was already claimed",
            Self::MalformedIngress => "refused: admitted ingress has no stable identity",
            Self::AdapterRefused => "refused: platform adapter denied ingress",
            Self::DispatchRefused => "refused: platform adapter denied egress",
            Self::AlreadyRegistered => "refused: platform is already registered",
            Self::NoTurnSeam => "refused: no turn seam is bound",
        }
    }
}

impl fmt::Display for RouterRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for RouterRefusal {}

// --------------------------------------------------------------------------- //
// Normalized adapter seam
// --------------------------------------------------------------------------- //

// One admitted event in adapter-independent terms. `profile` is the canonical turn
// profile (it may differ from the receiving adapter's bound profile on a Route);
// `dedupe_key` is an opaque id suitable for a router-level claim, never a payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterAdmission {
    pub chat_id: String,
    pub thread_id: String,
    pub reply_to: String,
    pub text: String,
    pub profile: String,
    pub command: String,
    pub dedupe_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterIngress {
    // `routed` is true for a Telegram-style Route: admitted, but the canonical identity
    // runs the turn under a served profile other than the receiving bot's bound profile.
    Admitted {
        admission: AdapterAdmission,
        routed: bool,
    },
    Ignored,
    Refused(RouterRefusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterDispatch {
    Sent { sent: usize },
    Refused(RouterRefusal),
}

// Implemented by each live shell below; a host can implement it for any other adapter.
pub trait PlatformAdapter {
    fn bound_profile(&self) -> &str;
    fn handle(&self, raw: &Value) -> AdapterIngress;
    fn deliver(&self, reply: &RoutedReply) -> AdapterDispatch;
}

// --------------------------------------------------------------------------- //
// Routed payloads handed to the turn and back to egress
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedAdmission {
    pub platform: String,
    pub receiving_profile: String,
    pub turn_profile: String,
    pub routed: bool,
    pub chat_id: String,
    pub thread_id: String,
    pub reply_to: String,
    pub text: String,
    pub command: String,
    pub dedupe_key: String,
}

impl RoutedAdmission {
    // Build an egress reply stamped with the RECEIVING profile. Using `turn_profile`
    // here would address another bot and is the exact wrong-bot delivery this router
    // exists to prevent.
    pub fn reply(&self, text: impl Into<String>) -> RoutedReply {
        RoutedReply {
            platform: self.platform.clone(),
            chat_id: self.chat_id.clone(),
            thread_id: self.thread_id.clone(),
            reply_to: self.reply_to.clone(),
            text: text.into(),
            profile: self.receiving_profile.clone(),
        }
    }
}

// Short-lived router verdict: keeping Admitted inline avoids an allocation on the
// routing hot path and matches the existing pattern-match sites across crates.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutedIngress {
    Admitted(RoutedAdmission),
    Ignored,
    Refused(RouterRefusal),
}

impl RoutedIngress {
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admitted(_))
    }

    pub fn admission(&self) -> Option<&RoutedAdmission> {
        match self {
            Self::Admitted(admission) => Some(admission),
            Self::Ignored | Self::Refused(_) => None,
        }
    }

    pub fn refusal(&self) -> Option<RouterRefusal> {
        match self {
            Self::Refused(refusal) => Some(*refusal),
            Self::Admitted(_) | Self::Ignored => None,
        }
    }

    pub fn reply(&self, text: impl Into<String>) -> Option<RoutedReply> {
        self.admission().map(|admission| admission.reply(text))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedReply {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: String,
    pub reply_to: String,
    pub text: String,
    // Receiving profile stamp; the egress guard requires this to match the adapter.
    pub profile: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchResult {
    Sent { sent: usize },
    Refused(RouterRefusal),
}

impl DispatchResult {
    pub fn is_sent(&self) -> bool {
        matches!(self, Self::Sent { .. })
    }

    pub fn refusal(&self) -> Option<RouterRefusal> {
        match self {
            Self::Refused(refusal) => Some(*refusal),
            Self::Sent { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    Sent { answer: String, sent: usize },
    Ignored,
    Refused(RouterRefusal),
}

// --------------------------------------------------------------------------- //
// Pure helpers (no I/O; raw ids are compared, never emitted)
// --------------------------------------------------------------------------- //

fn platform_key(platform: &str) -> Option<String> {
    let key = platform.trim().to_ascii_lowercase();
    if key.is_empty() { None } else { Some(key) }
}

fn string_field(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn int_key(raw: &Value, key: &str) -> String {
    match raw.get(key).and_then(Value::as_i64) {
        Some(value) if value > 0 => value.to_string(),
        _ => String::new(),
    }
}

fn composite_key(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('|');
        }
        out.push_str(part);
    }
    out
}

fn from_telegram_error(error: TelegramError) -> RouterRefusal {
    match error {
        TelegramError::WrongBot | TelegramError::WrongBotAddress => RouterRefusal::WrongBot,
        TelegramError::UnboundProfile => RouterRefusal::UnboundProfile,
        TelegramError::Duplicate => RouterRefusal::Duplicate,
        _ => RouterRefusal::AdapterRefused,
    }
}

fn from_discord_error(error: DiscordError) -> RouterRefusal {
    match error {
        DiscordError::WrongBot => RouterRefusal::WrongBot,
        DiscordError::UnboundProfile => RouterRefusal::UnboundProfile,
        _ => RouterRefusal::AdapterRefused,
    }
}

fn from_slack_error(error: SlackError) -> RouterRefusal {
    match error {
        SlackError::WrongBot => RouterRefusal::WrongBot,
        SlackError::UnboundProfile => RouterRefusal::UnboundProfile,
        _ => RouterRefusal::AdapterRefused,
    }
}

fn from_matrix_refusal(refusal: MatrixRefusal) -> RouterRefusal {
    match refusal {
        MatrixRefusal::WrongBot => RouterRefusal::WrongBot,
        MatrixRefusal::UnboundProfile
        | MatrixRefusal::UnservedProfile
        | MatrixRefusal::ForeignAdapter => RouterRefusal::UnboundProfile,
        MatrixRefusal::DuplicateEvent => RouterRefusal::Duplicate,
        _ => RouterRefusal::AdapterRefused,
    }
}

fn refused_dispatch() -> AdapterDispatch {
    AdapterDispatch::Refused(RouterRefusal::DispatchRefused)
}

// --------------------------------------------------------------------------- //
// The four live shells, normalized onto the seam
// --------------------------------------------------------------------------- //

impl PlatformAdapter for TelegramAdapter {
    fn bound_profile(&self) -> &str {
        self.profile()
    }

    fn handle(&self, raw: &Value) -> AdapterIngress {
        let (ingress, routed) = match self.handle_update(raw) {
            TelegramIngress::Admit(ingress) => (ingress, false),
            TelegramIngress::Route(ingress) => (ingress, true),
            TelegramIngress::Ignored => return AdapterIngress::Ignored,
            TelegramIngress::Refused(error) => {
                return AdapterIngress::Refused(from_telegram_error(error));
            }
        };
        let update = int_key(raw, "update_id");
        AdapterIngress::Admitted {
            admission: AdapterAdmission {
                dedupe_key: composite_key(&[
                    &update,
                    &ingress.callback_id,
                    &ingress.query_id,
                    &ingress.chat_id,
                ]),
                chat_id: ingress.chat_id,
                thread_id: ingress.thread_id,
                reply_to: ingress.reply_anchor,
                text: ingress.text,
                profile: ingress.profile,
                command: ingress.command,
            },
            routed,
        }
    }

    fn deliver(&self, reply: &RoutedReply) -> AdapterDispatch {
        let mut message = TelegramOutbound::new(
            reply.chat_id.as_str(),
            reply.text.as_str(),
            reply.profile.as_str(),
        );
        message.thread_id = reply.thread_id.clone();
        message.reply_to = reply.reply_to.clone();
        match self.dispatch(&message) {
            result if result.is_sent() => AdapterDispatch::Sent { sent: result.sent },
            _ => refused_dispatch(),
        }
    }
}

impl PlatformAdapter for DiscordAdapter {
    fn bound_profile(&self) -> &str {
        self.profile()
    }

    fn handle(&self, raw: &Value) -> AdapterIngress {
        match self.handle_event(raw) {
            DiscordIngress::Admitted(event) => {
                let key = composite_key(&[&event.message_id, &event.channel_id, &event.thread_id]);
                AdapterIngress::Admitted {
                    admission: AdapterAdmission {
                        dedupe_key: key,
                        chat_id: event.channel_id,
                        thread_id: event.thread_id,
                        reply_to: String::new(),
                        text: event.text,
                        profile: self.profile().to_string(),
                        command: event.command,
                    },
                    routed: false,
                }
            }
            DiscordIngress::Ignored => AdapterIngress::Ignored,
            DiscordIngress::Refused(error) => AdapterIngress::Refused(from_discord_error(error)),
        }
    }

    fn deliver(&self, reply: &RoutedReply) -> AdapterDispatch {
        let mut message = DiscordOutbound::text(reply.chat_id.as_str(), reply.text.as_str());
        message.profile = reply.profile.clone();
        message.thread_id = reply.thread_id.clone();
        match self.dispatch(&message) {
            result if result.verdict == DiscordOutboundVerdict::Admitted => {
                AdapterDispatch::Sent { sent: result.sent }
            }
            _ => refused_dispatch(),
        }
    }
}

impl PlatformAdapter for SlackAdapter {
    fn bound_profile(&self) -> &str {
        self.profile()
    }

    fn handle(&self, raw: &Value) -> AdapterIngress {
        match self.handle_event(raw) {
            SlackIngress::Admit(event) => {
                let stamp = {
                    let first = string_field(raw, "event_ts");
                    if first.is_empty() {
                        string_field(raw, "ts")
                    } else {
                        first
                    }
                };
                let key = composite_key(&[&stamp, &event.channel_id, &event.thread_ts]);
                AdapterIngress::Admitted {
                    admission: AdapterAdmission {
                        dedupe_key: key,
                        chat_id: event.channel_id,
                        thread_id: event.thread_ts,
                        reply_to: String::new(),
                        text: event.text,
                        profile: self.profile().to_string(),
                        command: event.command,
                    },
                    routed: false,
                }
            }
            SlackIngress::Ignored => AdapterIngress::Ignored,
            SlackIngress::Refused(error) => AdapterIngress::Refused(from_slack_error(error)),
        }
    }

    fn deliver(&self, reply: &RoutedReply) -> AdapterDispatch {
        let message = SlackOutbound {
            target: reply.chat_id.clone(),
            text: reply.text.clone(),
            thread_ts: reply.thread_id.clone(),
            profile: reply.profile.clone(),
            intent: SlackIntent::Post,
        };
        match self.dispatch(&message) {
            result if result.verdict == SlackDispatchVerdict::Sent => {
                AdapterDispatch::Sent { sent: result.sent }
            }
            _ => refused_dispatch(),
        }
    }
}

impl PlatformAdapter for MatrixAdapter {
    fn bound_profile(&self) -> &str {
        self.profile()
    }

    fn handle(&self, raw: &Value) -> AdapterIngress {
        match self.handle_event(raw) {
            MatrixIngress::Admit(admission) => {
                let key = composite_key(&[&admission.event_id, &admission.room_id]);
                AdapterIngress::Admitted {
                    admission: AdapterAdmission {
                        dedupe_key: key,
                        chat_id: admission.room_id,
                        thread_id: admission.thread_id.unwrap_or_default(),
                        reply_to: admission.reply_to_event_id.unwrap_or_default(),
                        text: admission.prompt,
                        profile: admission.profile,
                        command: admission.command.unwrap_or_default(),
                    },
                    routed: false,
                }
            }
            MatrixIngress::Invite { .. } | MatrixIngress::Ignored => AdapterIngress::Ignored,
            MatrixIngress::Refused(refusal) => {
                AdapterIngress::Refused(from_matrix_refusal(refusal))
            }
        }
    }

    fn deliver(&self, reply: &RoutedReply) -> AdapterDispatch {
        let message = MatrixOutbound {
            target: reply.chat_id.clone(),
            text: reply.text.clone(),
            profile: reply.profile.clone(),
            thread_id: reply.thread_id.clone(),
            reply_to_event_id: reply.reply_to.clone(),
            ..MatrixOutbound::default()
        };
        match self.dispatch(&message) {
            result if result.verdict == MatrixDispatchVerdict::Admitted => {
                AdapterDispatch::Sent { sent: result.sent }
            }
            _ => refused_dispatch(),
        }
    }
}

// --------------------------------------------------------------------------- //
// The router
// --------------------------------------------------------------------------- //

pub type TurnSeam = dyn Fn(RoutedIngress) -> Result<String, RouterRefusal>;

pub struct PlatformRouter {
    adapters: BTreeMap<String, Rc<dyn PlatformAdapter>>,
    seen: RefCell<BTreeSet<String>>,
    turn: Option<Rc<TurnSeam>>,
}

impl fmt::Debug for PlatformRouter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformRouter")
            .field("platforms", &self.platforms())
            .field("claims", &self.seen.borrow().len())
            .field("turn_bound", &self.turn.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for PlatformRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformRouter {
    pub fn new() -> Self {
        Self {
            adapters: BTreeMap::new(),
            seen: RefCell::new(BTreeSet::new()),
            turn: None,
        }
    }

    pub fn with_turn<F>(turn: F) -> Self
    where
        F: Fn(RoutedIngress) -> Result<String, RouterRefusal> + 'static,
    {
        let mut router = Self::new();
        router.set_turn(turn);
        router
    }

    pub fn set_turn<F>(&mut self, turn: F)
    where
        F: Fn(RoutedIngress) -> Result<String, RouterRefusal> + 'static,
    {
        self.turn = Some(Rc::new(turn));
    }

    // Collision refusal leaves the already-registered adapter untouched.
    pub fn register(
        &mut self,
        platform: impl AsRef<str>,
        adapter: Rc<dyn PlatformAdapter>,
    ) -> Result<(), RouterRefusal> {
        let key = platform_key(platform.as_ref()).ok_or(RouterRefusal::InvalidPlatform)?;
        if self.adapters.contains_key(&key) {
            return Err(RouterRefusal::AlreadyRegistered);
        }
        self.adapters.insert(key, adapter);
        Ok(())
    }

    // Sorted by construction: no hash-map iteration leaks into host behaviour.
    pub fn platforms(&self) -> Vec<String> {
        self.adapters.keys().cloned().collect()
    }

    pub fn has_platform(&self, platform: &str) -> bool {
        platform_key(platform).is_some_and(|key| self.adapters.contains_key(&key))
    }

    pub fn ingress(&self, platform: &str, raw: &Value) -> RoutedIngress {
        let key = match platform_key(platform) {
            Some(key) => key,
            None => return RoutedIngress::Refused(RouterRefusal::InvalidPlatform),
        };
        let adapter = match self.adapters.get(&key) {
            Some(adapter) => adapter,
            None => return RoutedIngress::Refused(RouterRefusal::UnknownPlatform),
        };
        let receiving = adapter.bound_profile().trim().to_string();
        if receiving.is_empty() {
            return RoutedIngress::Refused(RouterRefusal::UnboundProfile);
        }
        match adapter.handle(raw) {
            AdapterIngress::Ignored => RoutedIngress::Ignored,
            AdapterIngress::Refused(refusal) => RoutedIngress::Refused(refusal),
            AdapterIngress::Admitted { admission, routed } => {
                if admission.dedupe_key.trim().is_empty() {
                    return RoutedIngress::Refused(RouterRefusal::MalformedIngress);
                }
                let claim = format!("{}|{}", key, admission.dedupe_key);
                if self.seen.borrow().contains(&claim) {
                    return RoutedIngress::Refused(RouterRefusal::Duplicate);
                }
                self.seen.borrow_mut().insert(claim.clone());
                let turn_profile = if admission.profile.trim().is_empty() {
                    receiving.clone()
                } else {
                    admission.profile
                };
                RoutedIngress::Admitted(RoutedAdmission {
                    platform: key,
                    receiving_profile: receiving,
                    turn_profile,
                    routed,
                    chat_id: admission.chat_id,
                    thread_id: admission.thread_id,
                    reply_to: admission.reply_to,
                    text: admission.text,
                    command: admission.command,
                    dedupe_key: claim,
                })
            }
        }
    }

    // The no-wrong-bot gate. A reply is dispatched only through the adapter that
    // RECEIVED the event, and only under that adapter's own bound profile.
    pub fn egress(&self, platform: &str, reply: &RoutedReply) -> DispatchResult {
        let key = match platform_key(platform) {
            Some(key) => key,
            None => return DispatchResult::Refused(RouterRefusal::InvalidPlatform),
        };
        let adapter = match self.adapters.get(&key) {
            Some(adapter) => adapter,
            None => return DispatchResult::Refused(RouterRefusal::UnknownPlatform),
        };
        let stamp = reply.platform.trim();
        if !stamp.is_empty() && platform_key(stamp).as_deref() != Some(key.as_str()) {
            return DispatchResult::Refused(RouterRefusal::WrongBot);
        }
        let bound = adapter.bound_profile().trim();
        if bound.is_empty() || reply.profile.trim().is_empty() {
            return DispatchResult::Refused(RouterRefusal::UnboundProfile);
        }
        if reply.profile.trim() != bound {
            return DispatchResult::Refused(RouterRefusal::WrongBot);
        }
        match adapter.deliver(reply) {
            AdapterDispatch::Sent { sent } => DispatchResult::Sent { sent },
            AdapterDispatch::Refused(refusal) => DispatchResult::Refused(refusal),
        }
    }

    // The whole path in one call: admit once, invoke the turn seam exactly once on an
    // admitted event, then egress through the receiving adapter. A host that drives
    // `prompt.submit` itself can call ingress/egress directly instead.
    pub fn run_turn(&self, platform: &str, raw: &Value) -> TurnOutcome {
        let ingress = self.ingress(platform, raw);
        let admitted = match &ingress {
            RoutedIngress::Admitted(admitted) => admitted.clone(),
            RoutedIngress::Ignored => return TurnOutcome::Ignored,
            RoutedIngress::Refused(refusal) => return TurnOutcome::Refused(*refusal),
        };
        let turn = match self.turn.as_ref() {
            Some(turn) => turn,
            None => return TurnOutcome::Refused(RouterRefusal::NoTurnSeam),
        };
        let answer = match turn(ingress) {
            Ok(answer) => answer,
            Err(refusal) => return TurnOutcome::Refused(refusal),
        };
        let reply = admitted.reply(answer.clone());
        match self.egress(&admitted.platform, &reply) {
            DispatchResult::Sent { sent } => TurnOutcome::Sent { answer, sent },
            DispatchResult::Refused(refusal) => TurnOutcome::Refused(refusal),
        }
    }
}

// --------------------------------------------------------------------------- //
// Unit tests (no LLM, no socket, no profile home)
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FakeVerdict {
        Admit,
        Ignored,
        Refused,
        WrongBot,
    }

    #[derive(Debug)]
    struct FakeAdapter {
        profile: String,
        verdict: FakeVerdict,
        handles: RefCell<usize>,
        sends: RefCell<usize>,
        last_reply: RefCell<Option<RoutedReply>>,
    }

    impl FakeAdapter {
        fn new(profile: &str, verdict: FakeVerdict) -> Self {
            Self {
                profile: profile.to_string(),
                verdict,
                handles: RefCell::new(0),
                sends: RefCell::new(0),
                last_reply: RefCell::new(None),
            }
        }
    }

    impl PlatformAdapter for FakeAdapter {
        fn bound_profile(&self) -> &str {
            &self.profile
        }

        fn handle(&self, _raw: &Value) -> AdapterIngress {
            *self.handles.borrow_mut() += 1;
            match self.verdict {
                FakeVerdict::Admit => AdapterIngress::Admitted {
                    admission: AdapterAdmission {
                        chat_id: "chat-1".to_string(),
                        thread_id: "thread-1".to_string(),
                        reply_to: String::new(),
                        text: format!("admitted-by-{}", self.profile),
                        profile: self.profile.clone(),
                        command: String::new(),
                        dedupe_key: "evt-1".to_string(),
                    },
                    routed: false,
                },
                FakeVerdict::Ignored => AdapterIngress::Ignored,
                FakeVerdict::Refused => AdapterIngress::Refused(RouterRefusal::AdapterRefused),
                FakeVerdict::WrongBot => AdapterIngress::Refused(RouterRefusal::WrongBot),
            }
        }

        fn deliver(&self, reply: &RoutedReply) -> AdapterDispatch {
            *self.sends.borrow_mut() += 1;
            *self.last_reply.borrow_mut() = Some(reply.clone());
            AdapterDispatch::Sent { sent: 1 }
        }
    }

    fn reply(profile: &str) -> RoutedReply {
        RoutedReply {
            platform: "telegram".to_string(),
            chat_id: "chat-1".to_string(),
            thread_id: "thread-1".to_string(),
            reply_to: String::new(),
            text: "answer".to_string(),
            profile: profile.to_string(),
        }
    }

    #[test]
    fn routes_to_the_registered_adapter_only() {
        let telegram = Rc::new(FakeAdapter::new("alice", FakeVerdict::Admit));
        let discord = Rc::new(FakeAdapter::new("bob", FakeVerdict::Admit));
        let mut router = PlatformRouter::new();
        router.register("telegram", telegram.clone()).unwrap();
        router.register("discord", discord.clone()).unwrap();

        let ingress = router.ingress("discord", &json!({}));
        let admitted = ingress.admission().expect("discord event must be admitted");
        assert_eq!(admitted.platform, "discord");
        assert_eq!(admitted.text, "admitted-by-bob");
        assert_eq!(admitted.chat_id, "chat-1");
        assert_eq!(admitted.thread_id, "thread-1");
        assert_eq!(admitted.receiving_profile, "bob");
        assert_eq!(admitted.turn_profile, "bob");
        assert_eq!(*telegram.handles.borrow(), 0);
        assert_eq!(*discord.handles.borrow(), 1);
    }

    #[test]
    fn route_preserves_receiving_bot_for_egress() {
        let adapter = Rc::new(FakeAdapter::new("alice", FakeVerdict::Admit));
        let mut router = PlatformRouter::new();
        router.register("telegram", adapter).unwrap();
        let ingress = router.ingress("telegram", &json!({}));
        let admitted = ingress.admission().unwrap();
        let routed = RoutedAdmission {
            turn_profile: "satellite".to_string(),
            routed: true,
            ..admitted.clone()
        };
        let reply = routed.reply("answer");
        assert_eq!(reply.profile, "alice");
        assert_eq!(routed.turn_profile, "satellite");
    }

    #[test]
    fn unknown_platform_is_refused() {
        let router = PlatformRouter::new();
        assert_eq!(
            router.ingress("nobody", &json!({})).refusal(),
            Some(RouterRefusal::UnknownPlatform)
        );
        assert_eq!(
            router.egress("nobody", &reply("alice")).refusal(),
            Some(RouterRefusal::UnknownPlatform)
        );
        assert_eq!(
            router.ingress(" ", &json!({})).refusal(),
            Some(RouterRefusal::InvalidPlatform)
        );
    }

    #[test]
    fn wrong_bot_egress_is_refused_before_dispatch() {
        let adapter = Rc::new(FakeAdapter::new("alice", FakeVerdict::Admit));
        let mut router = PlatformRouter::new();
        router.register("telegram", adapter.clone()).unwrap();
        assert!(router.ingress("telegram", &json!({})).is_admitted());

        let foreign = reply("bob");
        assert_eq!(
            router.egress("telegram", &foreign).refusal(),
            Some(RouterRefusal::WrongBot)
        );
        let foreign_adapter = RoutedReply {
            platform: "slack".to_string(),
            ..reply("alice")
        };
        assert_eq!(
            router.egress("telegram", &foreign_adapter).refusal(),
            Some(RouterRefusal::WrongBot)
        );
        assert_eq!(*adapter.sends.borrow(), 0);

        let own = reply("alice");
        assert!(router.egress("telegram", &own).is_sent());
        assert_eq!(*adapter.sends.borrow(), 1);
    }

    #[test]
    fn adapter_wrong_bot_verdict_is_refused() {
        let adapter = Rc::new(FakeAdapter::new("alice", FakeVerdict::WrongBot));
        let mut router = PlatformRouter::new();
        router.register("slack", adapter).unwrap();
        assert_eq!(
            router.ingress("slack", &json!({})).refusal(),
            Some(RouterRefusal::WrongBot)
        );
    }

    #[test]
    fn duplicate_ingress_is_refused() {
        let adapter = Rc::new(FakeAdapter::new("alice", FakeVerdict::Admit));
        let mut router = PlatformRouter::new();
        router.register("telegram", adapter).unwrap();
        assert!(router.ingress("telegram", &json!({})).is_admitted());
        assert_eq!(
            router.ingress("telegram", &json!({})).refusal(),
            Some(RouterRefusal::Duplicate)
        );
    }

    #[test]
    fn turn_seam_runs_exactly_once() {
        let calls = Rc::new(RefCell::new(0usize));
        let counter = Rc::clone(&calls);
        let router = PlatformRouter::with_turn(move |ingress| {
            *counter.borrow_mut() += 1;
            assert!(ingress.is_admitted());
            Ok("seam-answer".to_string())
        });
        let adapter = Rc::new(FakeAdapter::new("alice", FakeVerdict::Admit));
        let mut router = router;
        router.register("telegram", adapter.clone()).unwrap();

        assert_eq!(
            router.run_turn("telegram", &json!({})),
            TurnOutcome::Sent {
                answer: "seam-answer".to_string(),
                sent: 1,
            }
        );
        assert_eq!(*calls.borrow(), 1);
        assert_eq!(*adapter.sends.borrow(), 1);
        assert_eq!(
            adapter
                .last_reply
                .borrow()
                .as_ref()
                .map(|r| r.text.as_str()),
            Some("seam-answer")
        );
    }

    #[test]
    fn ignored_ingress_skips_the_turn_seam() {
        let calls = Rc::new(RefCell::new(0usize));
        let counter = Rc::clone(&calls);
        let router = PlatformRouter::with_turn(move |_| {
            *counter.borrow_mut() += 1;
            Ok("never".to_string())
        });
        let adapter = Rc::new(FakeAdapter::new("alice", FakeVerdict::Ignored));
        let mut router = router;
        router.register("telegram", adapter).unwrap();
        assert_eq!(
            router.run_turn("telegram", &json!({})),
            TurnOutcome::Ignored
        );
        assert_eq!(*calls.borrow(), 0);
    }

    #[test]
    fn ordering_is_deterministic_and_collisions_refuse() {
        let mut router = PlatformRouter::new();
        for platform in ["slack", "discord", "telegram"] {
            router
                .register(
                    platform,
                    Rc::new(FakeAdapter::new("alice", FakeVerdict::Admit)),
                )
                .unwrap();
        }
        assert_eq!(router.platforms(), vec!["discord", "slack", "telegram"]);
        assert!(router.has_platform("Telegram"));
        assert_eq!(
            router.register(
                "telegram",
                Rc::new(FakeAdapter::new("bob", FakeVerdict::Admit))
            ),
            Err(RouterRefusal::AlreadyRegistered)
        );
        assert_eq!(
            router.register("", Rc::new(FakeAdapter::new("bob", FakeVerdict::Admit))),
            Err(RouterRefusal::InvalidPlatform)
        );
        assert_eq!(router.platforms(), vec!["discord", "slack", "telegram"]);
    }

    #[test]
    fn errors_never_carry_the_raw_payload_or_a_secret() {
        let secret = "sk-router-secret-9f4c2a";
        let adapter = Rc::new(FakeAdapter::new("alice", FakeVerdict::Refused));
        let mut router = PlatformRouter::new();
        router.register("telegram", adapter).unwrap();

        let verdict = router.ingress(
            "telegram",
            &json!({ "token": secret, "text": "private message body" }),
        );
        let refusal = verdict.refusal().expect("refusal expected");
        for rendered in [
            refusal.as_str().to_string(),
            refusal.message().to_string(),
            refusal.to_string(),
            format!("{verdict:?}"),
        ] {
            assert!(!rendered.contains(secret));
            assert!(!rendered.contains("private message body"));
        }
        assert_eq!(refusal, RouterRefusal::AdapterRefused);
    }
}
