//! F8 bot-chain / relay routing — pure decisions and decision cores.
//!
//! Source of truth: `agent.bot_chain`. The real module is deliberately
//! stateful and side-effectful: a process-global `_CHAINS` dict, a thread lock,
//! `time.monotonic`, a config read through `_settings`, a `ContextVar`-like
//! agent attribute (`_bot_chain_session`) and two late imports
//! (`is_machinery_display_kind`, `NO_REPLY_MARKER`). Nothing here reads an
//! environment variable, a clock, the filesystem, the network, a thread lock,
//! a config file or a secret: every observation is supplied as an injected
//! [`BotChainFacts`] value.
//!
//! Honest mapping to the real helpers:
//! * [`hops`] mirrors `_hops`: a positive non-bool int on the author envelope,
//!   otherwise zero (the model cannot forge a higher hop by writing a bool).
//! * [`new_state`] mirrors `_new_state`; [`envelope`] mirrors
//!   `Admission.envelope` (hop 1 is implicit and left out).
//! * [`bound_key`] mirrors `_bound_key`'s *pure* part: when the agent's session
//!   id moved and the previous key owns a chain that the new key does not, the
//!   chain is carried over. Writing `agent._bot_chain_session` stays with the
//!   host. When `session_id` is empty Python falls back to `id(agent)`, a
//!   non-deterministic value that is never injected; this port treats `""` as
//!   a literal key (documented PARTIAL).
//! * [`carry_chain`] mirrors `carry_chain`'s decision: a no-op without both
//!   ids or when they are equal; otherwise the old state moves to the new key,
//!   and is *dropped* if the new key already owns a chain (`setdefault`).
//! * [`turn_start`] mirrors the decision core of `on_turn_start`: the
//!   `_turn_origin` and `enabled` early returns, the stale sweep, then the
//!   bot / machinery-wake / human-reset branches and their exact hop/sent/
//!   no-reply transitions. `NO_REPLY_MARKER` and the machinery predicate are
//!   injected facts.
//! * [`admit_send`] mirrors the decision core of `admit_send`: the disabled
//!   early return, hop derivation, `max_hops` refusal, then the per-recipient
//!   reply-to-reply / duplicate / admit branches and the `notify_only` and
//!   `sent` updates. The SHA-256 body digest is computed by the generator and
//!   injected as an opaque fact — this crate never hashes and only compares
//!   `(recipient, digest)` ask pairs.
//! * [`release`] mirrors `Admission.release`: pop the recipient's ask, discard
//!   it from the chain, and restore `sent` to `prior_sent` only when no ask of
//!   the call went out and `sent == hop`.
//!
//! PARTIAL by design: the mutating context managers, the lock, the config
//! loader, `id(agent)` fallback, hash computation and the real machinery /
//! marker imports are not ported. Fixtures: `migration/gen_bot_chain_fixtures.py`;
//! replay: `rust/hermes_backend/tests/bot_chain_parity.rs`.

#![forbid(unsafe_code)]

use std::cmp;
use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

/// The real `tools.bot_mode_probe.NO_REPLY_MARKER` wire value.
pub const NO_REPLY_MARKER: &str = "[no reply needed]";

/// Refusal text emitted by `admit_send` for a reply to a notify-only message.
pub const NO_REPLY_REFUSAL: &str = "That bot sent you a reply that needs no answer, so this exchange is over. Do not message them again in this turn; tell your user what you learned instead.";
/// Refusal text emitted by `admit_send` for a repeated identical ask.
pub const DUPLICATE_REFUSAL: &str = "You already sent this exact message to that bot in this exchange, so it was not sent again. Wait for their answer or say something new.";

/// Injected `gateway.bot_loop_guard.BotLoopGuardSettings` values.
#[derive(Debug, Clone, PartialEq)]
pub struct BotChainSettings {
    pub enabled: bool,
    pub max_hops: i64,
    pub cooldown_seconds: f64,
    pub bot_replies_expect_reply: bool,
}

impl Default for BotChainSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_hops: 4,
            cooldown_seconds: 600.0,
            bot_replies_expect_reply: false,
        }
    }
}

impl BotChainSettings {
    /// Build settings from a JSON object, defaulting exactly as Python's
    /// frozen `BotLoopGuardSettings` dataclass does.
    pub fn from_value(raw: &Value) -> Self {
        let defaults = Self::default();
        Self {
            enabled: raw["enabled"].as_bool().unwrap_or(defaults.enabled),
            max_hops: raw["max_hops"].as_i64().unwrap_or(defaults.max_hops),
            cooldown_seconds: raw["cooldown_seconds"]
                .as_f64()
                .unwrap_or(defaults.cooldown_seconds),
            bot_replies_expect_reply: raw["bot_replies_expect_reply"]
                .as_bool()
                .unwrap_or(defaults.bot_replies_expect_reply),
        }
    }
}

/// The turn author envelope as the real helpers read it. `hops = None` covers
/// both a missing field and a bool (Python's `_hops` rejects bools).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorFact {
    pub is_bot: bool,
    pub id: Option<String>,
    pub hops: Option<i64>,
}

impl AuthorFact {
    /// Parse an injected author dict. Optional fields default to `None` /
    /// `false`, matching `.get()` on the Python dict.
    pub fn from_value(raw: &Value) -> Self {
        Self {
            is_bot: raw["is_bot"].as_bool().unwrap_or(false),
            id: raw["id"].as_str().map(str::to_string),
            // `as_i64` returns None for a JSON bool, exactly like Python's
            // `isinstance(value, int) and not isinstance(value, bool)`.
            hops: raw["hops"].as_i64(),
        }
    }
}

/// Injected agent attributes: `session_id`, `_bot_chain_session`,
/// `_turn_origin` and `_turn_author`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentFact {
    pub session_id: String,
    pub bound_session: Option<String>,
    pub turn_origin: bool,
    pub turn_author: Option<AuthorFact>,
}

impl AgentFact {
    /// Parse injected agent attributes. `session_id = ""` mirrors a missing
    /// attribute before Python's `id(agent)` fallback (never injected).
    pub fn from_value(raw: &Value) -> Self {
        let turn_author = match raw.get("turn_author") {
            Some(value) if !value.is_null() => Some(AuthorFact::from_value(value)),
            _ => None,
        };
        Self {
            session_id: raw["session_id"].as_str().unwrap_or("").to_string(),
            bound_session: raw["bound_session"].as_str().map(str::to_string),
            turn_origin: raw["turn_origin"].as_bool().unwrap_or(false),
            turn_author,
        }
    }
}

/// One `(recipient, body-digest)` reservation. Python stores these in a set;
/// fixtures record them sorted so replay is byte-deterministic.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AskFact {
    pub recipient: String,
    pub digest: String,
}

// Python stores each ask as a bare `(recipient, digest)` tuple in a set.
impl Serialize for AskFact {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (&self.recipient, &self.digest).serialize(serializer)
    }
}

/// One injected `_CHAINS` entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChainFact {
    pub key: String,
    pub hops: i64,
    pub sent: i64,
    pub asks: Vec<AskFact>,
    pub no_reply_from: Option<String>,
    pub updated: f64,
}

/// `_CHAINS`, keyed by session id. A `BTreeMap` gives the same deterministic
/// key order Python's fixture normalization sorts to.
pub type ChainMap = BTreeMap<String, ChainFact>;

fn ask_from_value(raw: &Value) -> AskFact {
    let empty: &[Value] = &[];
    let mut parts = raw.as_array().map(Vec::as_slice).unwrap_or(empty).iter();
    AskFact {
        recipient: parts
            .next()
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        digest: parts
            .next()
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}

fn asks_from_value(raw: &Value) -> Vec<AskFact> {
    let mut asks: Vec<AskFact> = raw
        .as_array()
        .map(|values| values.iter().map(ask_from_value).collect())
        .unwrap_or_default();
    asks.sort();
    asks
}

fn chain_from_value(raw: &Value) -> ChainFact {
    ChainFact {
        key: raw["key"].as_str().unwrap_or("").to_string(),
        hops: raw["hops"].as_i64().unwrap_or(0),
        sent: raw["sent"].as_i64().unwrap_or(0),
        asks: asks_from_value(&raw["asks"]),
        no_reply_from: raw["no_reply_from"].as_str().map(str::to_string),
        updated: raw["updated"].as_f64().unwrap_or(0.0),
    }
}

pub fn chain_map_from_value(raw: &Value) -> ChainMap {
    let mut chains = ChainMap::new();
    if let Some(values) = raw.as_array() {
        for value in values {
            let chain = chain_from_value(value);
            chains.insert(chain.key.clone(), chain);
        }
    }
    chains
}

/// Deterministic, sorted view of a chain map (asks sorted within each chain).
pub fn chains_value(chains: &ChainMap) -> Vec<ChainFact> {
    let mut view: Vec<ChainFact> = chains.values().cloned().collect();
    for chain in &mut view {
        chain.asks.sort();
    }
    view
}

/// Injected `Admission` facts used by [`release`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleaseFact {
    pub recipient: Option<String>,
    pub key: String,
    pub asks: Vec<AskFact>,
    pub prior_sent: i64,
    pub hop: i64,
}

impl ReleaseFact {
    /// Parse injected admission fields; absent values match the dataclass
    /// defaults (`recipient = None`, empty asks, zero counters).
    pub fn from_value(raw: &Value) -> Self {
        Self {
            recipient: raw["recipient"].as_str().map(str::to_string),
            key: raw["key"].as_str().unwrap_or("").to_string(),
            asks: asks_from_value(&raw["asks"]),
            prior_sent: raw["prior_sent"].as_i64().unwrap_or(0),
            hop: raw["hop"].as_i64().unwrap_or(0),
        }
    }
}

/// Every observation the bot-chain decisions need.
#[derive(Debug, Clone, PartialEq)]
pub struct BotChainFacts {
    pub settings: BotChainSettings,
    pub now: f64,
    pub agent: AgentFact,
    pub chains: ChainMap,
    pub display_kind: Option<String>,
    pub user_message: Option<String>,
    pub recipients: Vec<String>,
    pub body: String,
    pub body_digest: String,
    pub marker: String,
    pub machinery_kinds: Vec<String>,
    pub old_session_id: String,
    pub new_session_id: String,
    pub release: ReleaseFact,
    pub envelope_hop: i64,
}

impl BotChainFacts {
    /// Build facts from a fixture `facts` object. Optional fields fall back to
    /// the same defaults the real helpers use (`None`, empty collections,
    /// zero, and the real `NO_REPLY_MARKER`).
    pub fn from_value(raw: &Value) -> Self {
        let strings = |key: &str| -> Vec<String> {
            raw[key]
                .as_array()
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            settings: BotChainSettings::from_value(&raw["settings"]),
            now: raw["now"].as_f64().unwrap_or(0.0),
            agent: AgentFact::from_value(&raw["agent"]),
            chains: chain_map_from_value(&raw["chains"]),
            display_kind: raw["display_kind"].as_str().map(str::to_string),
            user_message: raw["user_message"].as_str().map(str::to_string),
            recipients: strings("recipients"),
            body: raw["body"].as_str().unwrap_or("").to_string(),
            body_digest: raw["body_digest"].as_str().unwrap_or("").to_string(),
            marker: raw["marker"]
                .as_str()
                .unwrap_or(NO_REPLY_MARKER)
                .to_string(),
            machinery_kinds: strings("machinery_kinds"),
            old_session_id: raw["old_session_id"].as_str().unwrap_or("").to_string(),
            new_session_id: raw["new_session_id"].as_str().unwrap_or("").to_string(),
            release: ReleaseFact::from_value(&raw["release"]),
            envelope_hop: raw["envelope_hop"].as_i64().unwrap_or(0),
        }
    }
}

/// Pure port of `_hops`: a positive, non-bool int, else zero.
pub fn hops(author: Option<&AuthorFact>) -> i64 {
    match author.and_then(|value| value.hops) {
        Some(value) if value > 0 => value,
        _ => 0,
    }
}

/// The wire envelope produced by `Admission.envelope`: hop 1 is the implicit
/// default receivers assume, so it is omitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Envelope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hops: Option<i64>,
}

/// Pure port of `Admission.envelope`.
pub fn envelope(hop: i64) -> Envelope {
    Envelope {
        hops: (hop > 1).then_some(hop),
    }
}

/// A fresh `_new_state(now)` entry. Its `key` is filled by the caller.
pub fn new_state(now: f64) -> ChainFact {
    ChainFact {
        key: String::new(),
        hops: 0,
        sent: 0,
        asks: Vec::new(),
        no_reply_from: None,
        updated: now,
    }
}

/// Pure part of `_bound_key`: carry the chain from a moved session id when the
/// new key has no chain of its own. The `agent._bot_chain_session` write stays
/// with the host.
fn bound_key(agent: &AgentFact, chains: &mut ChainMap) -> String {
    let key = agent.session_id.clone();
    if let Some(previous) = agent.bound_session.as_deref() {
        if !previous.is_empty()
            && previous != key
            && chains.contains_key(previous)
            && !chains.contains_key(&key)
        {
            if let Some(state) = chains.remove(previous) {
                chains.insert(key.clone(), state);
            }
        }
    }
    key
}

/// Drop chains idle longer than `cooldown_seconds` (strict `>`).
fn sweep_stale(chains: &mut ChainMap, now: f64, cooldown_seconds: f64) {
    let stale: Vec<String> = chains
        .iter()
        .filter(|(_, state)| now - state.updated > cooldown_seconds)
        .map(|(key, _)| key.clone())
        .collect();
    for key in stale {
        chains.remove(&key);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CarryOutcome {
    pub moved: bool,
    pub chains: Vec<ChainFact>,
}

/// Decision core of `carry_chain`: move a chain to the session id a compression
/// rotation handed the conversation, never overwriting an existing chain.
pub fn carry_chain(facts: &BotChainFacts) -> CarryOutcome {
    let mut chains = facts.chains.clone();
    let old = facts.old_session_id.as_str();
    let new = facts.new_session_id.as_str();
    if old.is_empty() || new.is_empty() || old == new {
        return CarryOutcome {
            moved: false,
            chains: chains_value(&chains),
        };
    }
    let moved = match chains.remove(old) {
        Some(mut state) => {
            if !chains.contains_key(new) {
                // The recorder derives `key` from the map key (Python's state
                // dict has no such field), so the moved row must carry the new id.
                state.key = new.to_string();
                chains.insert(new.to_string(), state);
            }
            true
        }
        None => false,
    };
    CarryOutcome {
        moved,
        chains: chains_value(&chains),
    }
}

/// Stable names for every string-valued decision outcome. `Fork` .. `Idle`
/// are `on_turn_start` branches; `MaxHops` / `Admitted` are `admit_send`'s
/// whole-call verdicts. `Disabled` is shared by both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BotChainVerdict {
    /// `_turn_origin` was set: a fork shares the session id but is not the conversation.
    Fork,
    /// `gateway.bot_loop_guard.enabled` is false.
    Disabled,
    /// A bot-authored turn runs at its envelope hop (or one past our count).
    BotTurn,
    /// A completion wake increments hop and sent when the chain has sent more.
    Machinery,
    /// A person spoke: the chain is deleted.
    Human,
    /// No chain existed and this was not a bot or machinery turn.
    Idle,
    /// The call already reached `max_hops`; nothing was sent.
    MaxHops,
    /// The call was evaluated recipient by recipient.
    Admitted,
}

impl BotChainVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fork => "fork",
            Self::Disabled => "disabled",
            Self::BotTurn => "bot_turn",
            Self::Machinery => "machinery",
            Self::Human => "human",
            Self::Idle => "idle",
            Self::MaxHops => "max_hops",
            Self::Admitted => "admitted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnStartOutcome {
    pub decision: BotChainVerdict,
    pub chains: Vec<ChainFact>,
    pub state: Option<ChainFact>,
}

fn turn_outcome(decision: BotChainVerdict, chains: &ChainMap, key: &str) -> TurnStartOutcome {
    TurnStartOutcome {
        decision,
        chains: chains_value(chains),
        state: chains.get(key).cloned(),
    }
}

fn is_machinery(facts: &BotChainFacts) -> bool {
    match facts.display_kind.as_deref() {
        Some(kind) => facts.machinery_kinds.iter().any(|value| value == kind),
        None => false,
    }
}

fn carries_no_reply(facts: &BotChainFacts, author: &AuthorFact) -> bool {
    facts
        .user_message
        .as_deref()
        .unwrap_or("")
        .contains(facts.marker.as_str())
        && author.id.is_some()
}

/// Decision core of `on_turn_start`.
pub fn turn_start(facts: &BotChainFacts) -> TurnStartOutcome {
    let literal_key = facts.agent.session_id.as_str();
    if facts.agent.turn_origin {
        return turn_outcome(BotChainVerdict::Fork, &facts.chains, literal_key);
    }
    if !facts.settings.enabled {
        return turn_outcome(BotChainVerdict::Disabled, &facts.chains, literal_key);
    }

    let mut chains = facts.chains.clone();
    let key = bound_key(&facts.agent, &mut chains);
    sweep_stale(&mut chains, facts.now, facts.settings.cooldown_seconds);

    let author_is_bot = facts
        .agent
        .turn_author
        .as_ref()
        .map(|author| author.is_bot)
        .unwrap_or(false);
    let existing = chains.get(&key).cloned();

    let decision = match (author_is_bot, existing) {
        (true, state) => {
            let mut state = state.unwrap_or_else(|| new_state(facts.now));
            if let Some(author) = facts.agent.turn_author.as_ref() {
                state.hops = cmp::max(state.hops + 1, hops(Some(author)));
                state.no_reply_from = if carries_no_reply(facts, author) {
                    Some(author.id.clone().unwrap_or_default())
                } else {
                    None
                };
            }
            state.sent = cmp::max(state.sent, state.hops);
            state.updated = facts.now;
            state.key = key.clone();
            chains.insert(key.clone(), state);
            BotChainVerdict::BotTurn
        }
        (false, Some(mut state)) if is_machinery(facts) => {
            if state.sent > state.hops {
                state.hops = state.sent + 1;
                state.sent = state.hops;
            }
            state.no_reply_from = None;
            state.updated = facts.now;
            state.key = key.clone();
            chains.insert(key.clone(), state);
            BotChainVerdict::Machinery
        }
        (false, Some(_)) => {
            chains.remove(&key);
            BotChainVerdict::Human
        }
        (false, None) => BotChainVerdict::Idle,
    };

    turn_outcome(decision, &chains, &key)
}

/// The exact refusal text for one recipient, keyed by recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecipientRefusal {
    pub recipient: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SendOutcome {
    pub verdict: BotChainVerdict,
    pub refusal: Option<String>,
    pub hop: i64,
    pub key: String,
    pub prior_sent: i64,
    pub refused: Vec<RecipientRefusal>,
    pub notify_only: Vec<String>,
    pub asks: Vec<AskFact>,
    pub sent: Option<i64>,
    pub chains: Vec<ChainFact>,
}

fn empty_send(verdict: BotChainVerdict, chains: &ChainMap) -> SendOutcome {
    SendOutcome {
        verdict,
        refusal: None,
        hop: 0,
        key: String::new(),
        prior_sent: 0,
        refused: Vec::new(),
        notify_only: Vec::new(),
        asks: Vec::new(),
        sent: None,
        chains: chains_value(chains),
    }
}

/// `admit_send`'s whole-call refusal text, with the injected cap interpolated.
pub fn max_hops_refusal(max_hops: i64) -> String {
    format!(
        "This bot-to-bot exchange already reached its limit of {max_hops} messages (gateway.bot_loop_guard.max_hops), so nothing was sent. Do not retry; finish your turn and tell your user where it stands."
    )
}

fn author_id(author: Option<&AuthorFact>) -> String {
    match author {
        Some(value) if value.is_bot => value.id.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

/// Decision core of `admit_send`.
pub fn admit_send(facts: &BotChainFacts) -> SendOutcome {
    if !facts.settings.enabled {
        return empty_send(BotChainVerdict::Disabled, &facts.chains);
    }

    let author = facts.agent.turn_author.as_ref();
    let sender = author_id(author);
    let mut chains = facts.chains.clone();
    let key = bound_key(&facts.agent, &mut chains);
    let mut state = chains
        .get(&key)
        .cloned()
        .unwrap_or_else(|| new_state(facts.now));
    state.key = key.clone();

    let bot_turn = state.hops > 0;
    let hop = if bot_turn { state.sent + 1 } else { 1 };
    if hop > facts.settings.max_hops {
        // Python `setdefault` installed the state before this early return.
        chains.insert(key.clone(), state);
        let mut outcome = empty_send(BotChainVerdict::MaxHops, &chains);
        outcome.refusal = Some(max_hops_refusal(facts.settings.max_hops));
        return outcome;
    }

    let prior_sent = state.sent;
    let mut refused = Vec::new();
    let mut notify_only = Vec::new();
    let mut asks = Vec::new();
    for recipient in &facts.recipients {
        let ask = AskFact {
            recipient: recipient.clone(),
            digest: facts.body_digest.clone(),
        };
        let replying = !sender.is_empty() && recipient == &sender;
        if replying && state.no_reply_from.as_deref() == Some(sender.as_str()) {
            refused.push(RecipientRefusal {
                recipient: recipient.clone(),
                reason: NO_REPLY_REFUSAL.to_string(),
            });
        } else if bot_turn && state.asks.contains(&ask) {
            refused.push(RecipientRefusal {
                recipient: recipient.clone(),
                reason: DUPLICATE_REFUSAL.to_string(),
            });
        } else {
            state.asks.push(ask.clone());
            asks.push(ask);
            if replying && !facts.settings.bot_replies_expect_reply {
                notify_only.push(recipient.clone());
            }
        }
    }

    if !asks.is_empty() {
        state.sent = cmp::max(state.sent, hop);
    }
    state.updated = facts.now;
    state.asks.sort();

    refused.sort_by(|left, right| left.recipient.cmp(&right.recipient));
    notify_only.sort();
    asks.sort();

    let sent = state.sent;
    chains.insert(key.clone(), state);
    SendOutcome {
        verdict: BotChainVerdict::Admitted,
        refusal: None,
        hop,
        key,
        prior_sent,
        refused,
        notify_only,
        asks,
        sent: Some(sent),
        chains: chains_value(&chains),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReleaseOutcome {
    /// Whether `self.asks.pop(recipient)` found an ask (even if no chain state).
    pub ask_popped: bool,
    /// Whether `state["sent"]` was rolled back to `prior_sent`.
    pub sent_restored: bool,
    /// Remaining asks of the call, sorted.
    pub asks: Vec<AskFact>,
    /// The chain's `sent` after the release, when a chain existed.
    pub sent: Option<i64>,
    pub chains: Vec<ChainFact>,
}

fn release_outcome(
    facts: &BotChainFacts,
    remaining: Vec<AskFact>,
    chains: &ChainMap,
    popped: bool,
    restored: bool,
) -> ReleaseOutcome {
    let mut asks = remaining;
    asks.sort();
    ReleaseOutcome {
        ask_popped: popped,
        sent_restored: restored,
        asks,
        sent: chains.get(&facts.release.key).map(|state| state.sent),
        chains: chains_value(chains),
    }
}

/// Decision core of `Admission.release`.
pub fn release(facts: &BotChainFacts) -> ReleaseOutcome {
    let mut remaining = facts.release.asks.clone();
    let recipient = match facts.release.recipient.as_deref() {
        Some(value) => value,
        None => {
            return release_outcome(facts, remaining, &facts.chains, false, false);
        }
    };
    let position = remaining.iter().position(|ask| ask.recipient == recipient);
    let ask = match position {
        Some(index) => remaining.remove(index),
        None => {
            return release_outcome(facts, remaining, &facts.chains, false, false);
        }
    };

    let mut chains = facts.chains.clone();
    let Some(state) = chains.get_mut(&facts.release.key) else {
        return release_outcome(facts, remaining, &chains, true, false);
    };
    state.asks.retain(|candidate| candidate != &ask);
    let restored = if remaining.is_empty() && state.sent == facts.release.hop {
        state.sent = facts.release.prior_sent;
        true
    } else {
        false
    };

    release_outcome(facts, remaining, &chains, true, restored)
}
