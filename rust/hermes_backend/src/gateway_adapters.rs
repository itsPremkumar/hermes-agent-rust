//! Pure decision core for PLATFORM ADAPTER ROUTING + AUTHZ.
//!
//! Ported from the REAL pinned Python decision points (read with `ast` by
//! `migration/gen_gateway_adapters_fixtures.py`):
//!
//! * `gateway/platforms/base.py` — `_is_sender_authorized`, `_canonicalize`,
//!   `_drop_unresolved`, `_session_key_profile`, `should_send_media_as_audio`,
//!   `set_owner_profile`.
//! * `gateway/run_inbound.py::_hm_admit_event` — the ingress-gate order.
//! * `gateway/authz_mixin.py` — `_principal_authorized`, `_coerce_allow_set`,
//!   `_allows`, `_env_truthy`, `_admit_bot_message`, `_delivery_adapter_for`.
//! * `gateway/session_identity.py::resolve_identity` / `restore_identity` —
//!   one identity per event, fail-closed under multiplex.
//! * `gateway/relay/adapter.py` — `_inbound_dedupe_key`, `_on_inbound`
//!   (teardown claim refund), `_negotiated_descriptor`,
//!   `supports_draft_streaming`, `stream_is_message_for_chat`.
//! * `gateway/relay/ws_transport.py` / `gateway/status_scoped_locks.py` —
//!   outbound frames and scoped token locks.
//! * `gateway/platforms/api_server_profile_prefix.py` /
//!   `api_server.py::_prefix_names_served_profile` — `/p/<profile>/` routing.
//! * `gateway/platforms/api_server_run_idempotency.py::_outcome` — reserved-key
//!   fingerprint comparison.
//!
//! Every fact is injected via a `*Facts` bundle. This module never reads the
//! environment, filesystem, clock, network, credential store or any process
//! global — no socket, no live client, no `os.environ`. It is a DECISION core,
//! not a gateway; the embedding host owns all impure leaves and executes the
//! resulting verdicts.
//!
//! # Fail-closed invariants
//!
//! * Unknown/unserved profile, unbound profile scope, missing credential and a
//!   foreign (non-first-party) adapter are always refusals, never fallbacks to
//!   `agent:main` or to the launch profile.
//! * Authz only propagates literal booleans; a truthy non-boolean is "unknown",
//!   never an authorization that gates a credentialed side effect.
//! * Dedupe keys are stable `(platform, chat, message-id)` triples; a key
//!   claimed by a teardown-cancelled reader is refunded so the connector's
//!   replay can be admitted.
//! * Cross-profile delivery resolves through the RECEIVING bot (or the unique
//!   owner of `(platform, runtime)` / a fronting relay) — never through a
//!   heuristic default bot.
//!
//! # PARTIAL — what stays Python-owned
//!
//! Profile enumeration (`profiles_to_serve`), secret reads (`get_scoped_secret`),
//! lock-file ownership probes, SQLite idempotency storage, adapter clients and
//! the actual send/ACK are impure leaves. Their results arrive as facts. The
//! `hermes_contracts::gateway_adapters` catalog records the adapter FIELD NAMES;
//! this module deliberately does not duplicate that mirror — it consumes only
//! opaque names/transports supplied by the host.

use serde::{Deserialize, Serialize};

/// `gateway.authz_mixin._TRUTHY = frozenset({"true", "1", "yes"})` — the
/// allow-all / env-truthiness vocabulary, deliberately narrower than the relay
/// flag vocabulary (which also accepts `"on"`).
pub const AUTHZ_TRUTHY: [&str; 3] = ["true", "1", "yes"];
/// `gateway.relay.adapter._TRUTHY = {"1", "true", "yes", "on"}` — operator YAML
/// flag coercion (a quoted `"false"` must turn a knob OFF).
pub const FLAG_TRUTHY: [&str; 4] = ["1", "true", "yes", "on"];
/// `gateway.platforms.api_server_profile_prefix.DEFAULT_PROFILE_HANDLE`.
pub const DEFAULT_PROFILE_HANDLE: &str = "hermes";
/// `gateway.platforms.api_server_profile_prefix.UNKNOWN_PROFILE_ERROR`.
pub const UNKNOWN_PROFILE_ERROR: &str = "Unknown or unconfigured profile";
/// `gateway.platforms.api_server_profile_prefix.UNKNOWN_PROFILE_CODE`.
pub const UNKNOWN_PROFILE_CODE: &str = "profile_unknown";
/// `gateway.relay.adapter.RelayAdapter._SEEN_INBOUND_MAX`.
pub const SEEN_INBOUND_MAX: usize = 512;
/// `gateway.platforms.api_server_run_idempotency._CLOSED_FINGERPRINT`.
pub const CLOSED_FINGERPRINT: &str = "closed";
/// `gateway.platforms.base._TELEGRAM_AUDIO_ATTACHMENT_EXTS`.
pub const TELEGRAM_AUDIO_ATTACHMENT_EXTS: [&str; 2] = [".mp3", ".m4a"];

/// Codec unit used by a negotiated relay descriptor (`_LEN_FNS`).
pub const LEN_UNITS: [&str; 2] = ["chars", "utf16"];

/// Python `hermes_cli.profiles.normalize_profile_name`: trim; `default`
/// matched case-insensitively; every other name lowercased. An empty/blank
/// name fails closed (`None`) because Python raises `ValueError`.
pub fn normalize_profile_name(raw: &str) -> Option<String> {
    let stripped = raw.trim();
    if stripped.is_empty() {
        return None;
    }
    if stripped.eq_ignore_ascii_case("default") {
        return Some("default".to_string());
    }
    Some(stripped.to_lowercase())
}

/// Python `gateway.authz_mixin._env_truthy`: lowercase membership in the
/// narrow authz truthy set. `"on"` is NOT truthy here (unlike relay flags).
pub fn authz_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|raw| AUTHZ_TRUTHY.contains(&raw.trim().to_lowercase().as_str()))
}

/// Python `gateway.relay.adapter.RelayAdapter._coerce_flag`: `None` → default;
/// a quoted `"false"` is a real false, not a truthy non-empty string.
pub fn coerce_flag(raw: Option<&str>, default: bool) -> bool {
    match raw {
        None => default,
        Some(value) => FLAG_TRUTHY.contains(&value.trim().to_lowercase().as_str()),
    }
}

/// Python `gateway.authz_mixin._coerce_allow_set`: trim each entry, drop
/// blanks; the returned order is sorted + deduped so every replay is stable
/// (Python uses a set; the wire shape needs a deterministic order).
pub fn coerce_allow_set(raw: &[String]) -> Vec<String> {
    let mut values: Vec<String> = raw
        .iter()
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

/// Python `gateway.authz_mixin._allows`: `*` grants everyone; otherwise an
/// exact entry match. An empty candidate never matches (and is not a wildcard).
pub fn allows(allowed: &[String], candidate: &str) -> bool {
    if candidate.is_empty() {
        return false;
    }
    allowed
        .iter()
        .any(|entry| entry == "*" || entry == candidate)
}

// ---------------------------------------------------------------------------
// A. Adapter selection by platform / credential
// ---------------------------------------------------------------------------

/// One registered adapter as seen by the selection decision. No token value
/// is represented — only a `credential_present` fact supplied by the host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterCandidate {
    /// Adapter name from the first-party contract catalog (e.g. `telegram`).
    pub name: String,
    /// Logical platform this adapter receives/fronts.
    pub platform: String,
    /// Transport from the contract catalog (`websocket` or `http`).
    pub transport: String,
    /// Whether the host found a usable credential for this adapter.
    pub credential_present: bool,
    /// True when this adapter came from a plugin outside the first-party
    /// catalog — never selected by the core.
    pub foreign: bool,
    /// Profile that owns the adapter's credential/home.
    pub owner_profile: String,
}

/// Inputs to adapter selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterSelectionFacts {
    /// Platform of the inbound event / outbound request.
    pub platform: String,
    /// Required transport for this ingress path.
    pub transport: String,
    /// Profile scope the caller serves. Empty = unbound scope → fail closed.
    pub target_profile: String,
    /// Registered adapters, including foreign ones (which are refused).
    pub candidates: Vec<AdapterCandidate>,
}

/// Verdict of adapter selection. Fail-closed variants carry no adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterSelectionVerdict {
    /// An in-scope, credentialed, first-party adapter was selected.
    Selected,
    /// A first-party adapter matched but its credential is missing/invalid.
    NoCredential,
    /// A matching adapter is owned by another profile, or the caller has no
    /// bound scope. Never borrow the launch profile's adapter.
    UnboundScope,
    /// Only a foreign (plugin) adapter matched — never selected.
    ForeignAdapter,
    /// A matching adapter uses the wrong transport.
    TransportMismatch,
    /// No adapter registered for this platform.
    UnknownPlatform,
}

/// Typed selection decision; `name` is present only for `Selected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdapterSelection {
    pub verdict: AdapterSelectionVerdict,
    pub name: Option<String>,
}

/// Select one adapter. Deterministic: candidates are examined in sorted
/// `(name, platform, transport, owner_profile)` order. Refusal priority when
/// nothing is selectable is `foreign > no_credential > scope > transport >
/// unknown`, so a foreign adapter can never be mistaken for a first-party one
/// and a missing credential can never be silently borrowed.
pub fn select_adapter(facts: &AdapterSelectionFacts) -> AdapterSelection {
    let Some(target) = normalize_profile_name(&facts.target_profile) else {
        return AdapterSelection {
            verdict: AdapterSelectionVerdict::UnboundScope,
            name: None,
        };
    };
    let mut candidates = facts.candidates.clone();
    candidates.sort_by(|a, b| {
        (&a.name, &a.platform, &a.transport, &a.owner_profile).cmp(&(
            &b.name,
            &b.platform,
            &b.transport,
            &b.owner_profile,
        ))
    });
    let mut foreign = false;
    let mut no_credential = false;
    let mut scope_mismatch = false;
    let mut transport_mismatch = false;
    for candidate in &candidates {
        if candidate.platform != facts.platform {
            continue;
        }
        if candidate.transport != facts.transport {
            transport_mismatch = true;
            continue;
        }
        if candidate.foreign {
            foreign = true;
            continue;
        }
        let owner = normalize_profile_name(&candidate.owner_profile);
        if owner.as_deref() != Some(target.as_str()) {
            scope_mismatch = true;
            continue;
        }
        if !candidate.credential_present {
            no_credential = true;
            continue;
        }
        return AdapterSelection {
            verdict: AdapterSelectionVerdict::Selected,
            name: Some(candidate.name.clone()),
        };
    }
    let verdict = if foreign {
        AdapterSelectionVerdict::ForeignAdapter
    } else if no_credential {
        AdapterSelectionVerdict::NoCredential
    } else if scope_mismatch {
        AdapterSelectionVerdict::UnboundScope
    } else if transport_mismatch {
        AdapterSelectionVerdict::TransportMismatch
    } else {
        AdapterSelectionVerdict::UnknownPlatform
    };
    AdapterSelection {
        verdict,
        name: None,
    }
}

// ---------------------------------------------------------------------------
// B. Inbound admission (allowlist / authz / guards)
// ---------------------------------------------------------------------------

/// One ingress event's facts, in the order `gateway/run_inbound.py::
/// _hm_admit_event` evaluates its gates. Every field is injected; no clock,
/// session store, config or environment read happens here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IngressAdmissionFacts {
    /// Strict `source.profile_route_rejected is True` marker (an unserved
    /// multiplex route). Duck-typed truthy values do not count.
    pub profile_route_rejected: bool,
    /// Internal event (background notification, heartbeat, watcher). Internal
    /// events bypass ignored-channel, authz and bot-loop guards.
    pub internal: bool,
    /// A slash command's queued turn — its command already passed ingress.
    pub fifo_only: bool,
    /// Slack channel listed in the ignored-channel config.
    pub slack_ignored_channel: bool,
    /// Startup restore is in progress and this is not its replay/authority.
    pub startup_restore_in_progress: bool,
    /// Strict `_hermes_startup_restore_replay` marker.
    pub startup_restore_replay: bool,
    /// The `pre_gateway_dispatch` hook returned None (rewritten/dropped event).
    pub pre_gateway_dispatch_dropped: bool,
    /// Whether the event carries a user identity. No identity can't pair, but
    /// a chat-scoped group allowlist may still admit it.
    pub user_id_present: bool,
    /// Opaque user id (never logged at INFO+ by the caller).
    pub user_id: String,
    /// Bot-authored message (subject to `ALLOW_BOTS` + loop guard).
    pub is_bot: bool,
    /// `dm`, `group`, `forum` or blank (blank intersects both scopes).
    pub chat_type: String,
    pub chat_id: String,
    /// Relay delivered this event over an authenticated WS connector.
    pub delivered_via_upstream_relay: bool,
    /// Adapter declares `authorization_is_upstream` (trusted connector).
    pub authorization_is_upstream: bool,
    /// Adapter-verified role authorization (e.g. Discord roles), strict bool.
    pub role_authorized: bool,
    /// Operator approved a pairing code for this `(platform, user)`.
    pub pairing_approved: bool,
    /// `{PLATFORM}_ALLOW_ALL_USERS` coerce-authz-truthy.
    pub platform_allow_all: bool,
    /// `GATEWAY_ALLOW_ALL_USERS` coerce-authz-truthy (last resort only).
    pub global_allow_all: bool,
    /// `{PLATFORM}_ALLOWED_USERS` / group-user / global allowlist entries.
    pub platform_allowed_users: Vec<String>,
    pub group_allowed_users: Vec<String>,
    pub global_allowed_users: Vec<String>,
    /// `{PLATFORM}_GROUP_ALLOWED_CHATS` (and config fallback) entries.
    pub group_allowed_chats: Vec<String>,
    /// Adapter `config.extra.allow_from` / `group_allow_from` entries.
    pub adapter_extra_allow: Vec<String>,
    /// Host-injected own-policy adapter verdict (`_own_policy_authorizes`);
    /// `None` means no own-policy adapter. Literal booleans only.
    pub own_policy_verdict: Option<bool>,
    /// `"none"`, `"mentions"` or `"all"` from `allow_bots_env` / YAML.
    pub allow_bots_mode: String,
    /// Bot loop guard's budget admitted this message.
    pub bot_loop_admitted: bool,
    /// Bot loop guard's conversation is cooling down.
    pub bot_loop_blocked: bool,
}

/// Disposition of one inbound event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngressVerdict {
    /// Event enters the turn pipeline (internal flag reported separately).
    Admitted,
    /// Route targets an unserved profile: one WARNING, never `agent:main`.
    DroppedRejectedRoute,
    /// Configured ignored channel (Slack) — dropped before hook/auth/session.
    DroppedIgnoredChannel,
    /// Parked until the startup-restore drain finishes.
    QueuedStartupRestore,
    /// `pre_gateway_dispatch` hook refused the event.
    DroppedByHook,
    /// `_is_user_authorized_for_source` returned false.
    DroppedUnauthorized,
    /// Bot loop guard tripped (budget or chain), or chat cooling down.
    DroppedBotLoop,
}

/// Typed admission decision: disposition + whether it is an internal event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct IngressDecision {
    pub verdict: IngressVerdict,
    pub is_internal: bool,
    pub authorized: bool,
}

/// Pure projection of `gateway.authz_mixin._principal_authorized` (the
/// allowlist verdict before the bot-loop guard). Order mirrors the Python:
/// trusted upstream → chat-scoped grants → allow-bots → no-user guard →
/// allow-all/role/pairing → env allowlists → own policy → `GATEWAY_ALLOW_ALL_USERS`.
pub fn principal_authorized(facts: &IngressAdmissionFacts) -> bool {
    if facts.delivered_via_upstream_relay || facts.authorization_is_upstream {
        return true;
    }
    let chat_type = facts.chat_type.trim().to_lowercase();
    let is_group = chat_type == "group" || chat_type == "forum" || chat_type.is_empty();
    if is_group
        && !facts.chat_id.is_empty()
        && allows(
            &coerce_allow_set(&facts.group_allowed_chats),
            &facts.chat_id,
        )
    {
        return true;
    }
    let allow_bots = facts.allow_bots_mode.trim().to_lowercase();
    if facts.is_bot && (allow_bots == "mentions" || allow_bots == "all") {
        return true;
    }
    if !facts.user_id_present || facts.user_id.is_empty() {
        return false;
    }
    if facts.platform_allow_all || facts.role_authorized || facts.pairing_approved {
        return true;
    }
    let mut allowed = coerce_allow_set(&facts.platform_allowed_users);
    allowed.extend(coerce_allow_set(&facts.group_allowed_users));
    allowed.extend(coerce_allow_set(&facts.global_allowed_users));
    allowed.sort();
    allowed.dedup();
    if !allowed.is_empty() {
        return allowed.iter().any(|entry| entry == "*")
            || allowed.iter().any(|entry| entry == &facts.user_id);
    }
    if let Some(verdict) = facts.own_policy_verdict {
        return verdict;
    }
    if allows(
        &coerce_allow_set(&facts.adapter_extra_allow),
        &facts.user_id,
    ) {
        return true;
    }
    facts.global_allow_all
}

/// Pure `gateway.run_inbound._hm_admit_event`. Gate order is load-bearing:
/// route refusal → ignored channel → startup restore → internal → fifo-only →
/// dispatch hook → authorization → bot loop guard.
pub fn admit_inbound(facts: &IngressAdmissionFacts) -> IngressDecision {
    if facts.profile_route_rejected {
        return IngressDecision {
            verdict: IngressVerdict::DroppedRejectedRoute,
            is_internal: false,
            authorized: false,
        };
    }
    if !facts.internal && facts.slack_ignored_channel {
        return IngressDecision {
            verdict: IngressVerdict::DroppedIgnoredChannel,
            is_internal: false,
            authorized: false,
        };
    }
    if !facts.internal && facts.startup_restore_in_progress && !facts.startup_restore_replay {
        return IngressDecision {
            verdict: IngressVerdict::QueuedStartupRestore,
            is_internal: false,
            authorized: false,
        };
    }
    if facts.internal {
        return IngressDecision {
            verdict: IngressVerdict::Admitted,
            is_internal: true,
            authorized: true,
        };
    }
    if facts.fifo_only {
        return IngressDecision {
            verdict: IngressVerdict::Admitted,
            is_internal: false,
            authorized: true,
        };
    }
    if facts.pre_gateway_dispatch_dropped {
        return IngressDecision {
            verdict: IngressVerdict::DroppedByHook,
            is_internal: false,
            authorized: false,
        };
    }
    if !principal_authorized(facts) {
        return IngressDecision {
            verdict: IngressVerdict::DroppedUnauthorized,
            is_internal: false,
            authorized: false,
        };
    }
    if facts.is_bot && (!facts.bot_loop_admitted || facts.bot_loop_blocked) {
        return IngressDecision {
            verdict: IngressVerdict::DroppedBotLoop,
            is_internal: false,
            authorized: true,
        };
    }
    IngressDecision {
        verdict: IngressVerdict::Admitted,
        is_internal: false,
        authorized: true,
    }
}

// ---------------------------------------------------------------------------
// C. `/p/<profile>/` prefix routing
// ---------------------------------------------------------------------------

/// Inputs to `api_server_profile_prefix.resolve_request_profile`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilePrefixFacts {
    /// Raw `request.match_info["profile"]`; empty means no prefix.
    pub prefix: String,
    /// `gateway.multiplex_profiles` as settled at boot.
    pub multiplex: bool,
    /// Names served by this gateway (`profiles_to_serve(multiplex=True)`).
    pub served_profiles: Vec<String>,
    /// `_prefix_names_served_profile(prefix)` on a single-profile gateway.
    pub prefix_names_served_profile: bool,
    /// `_prefix_names_served_profile("default")` on a single-profile gateway.
    pub default_is_own_profile: bool,
    /// `_handle_is_free()` — true when no real `profiles/hermes` exists.
    /// Fail closed: unknown counts as taken.
    pub handle_is_free: bool,
}

/// Verdict of prefix resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePrefixVerdict {
    /// No prefix — use the gateway's own (default) profile.
    NoPrefix,
    /// Prefix is the default profile (possibly via the `hermes` handle).
    ServeDefault,
    /// Prefix names a served named profile.
    ServeNamed,
    /// Prefix names no profile at all → 404 with `profile_unknown`.
    RejectedUnknown,
    /// Prefix names `hermes` that exists here but is not served → 404 with
    /// `profile_not_served` (peers must not reroute to the default profile).
    RejectedNotServed,
}

/// Typed prefix decision; `profile` is the canonical served profile or `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfilePrefixDecision {
    pub verdict: ProfilePrefixVerdict,
    pub profile: Option<String>,
}

/// Pure `resolve_request_profile` + the body distinction in
/// `rejection_response`. A foreign prefix is never ignored.
pub fn resolve_prefix(facts: &ProfilePrefixFacts) -> ProfilePrefixDecision {
    let Some(profile) = normalize_profile_name(&facts.prefix) else {
        return ProfilePrefixDecision {
            verdict: ProfilePrefixVerdict::NoPrefix,
            profile: None,
        };
    };
    let alias = profile == DEFAULT_PROFILE_HANDLE;
    let rejected = if alias && !facts.handle_is_free {
        ProfilePrefixVerdict::RejectedNotServed
    } else {
        ProfilePrefixVerdict::RejectedUnknown
    };
    if !facts.multiplex {
        let served = facts.prefix_names_served_profile
            || (alias && facts.default_is_own_profile && facts.handle_is_free);
        return ProfilePrefixDecision {
            verdict: if served {
                ProfilePrefixVerdict::ServeDefault
            } else {
                rejected
            },
            profile: if served {
                Some("default".to_string())
            } else {
                None
            },
        };
    }
    let served: Vec<String> = facts
        .served_profiles
        .iter()
        .filter_map(|entry| normalize_profile_name(entry))
        .collect();
    if served.iter().any(|entry| entry == &profile) {
        return ProfilePrefixDecision {
            verdict: ProfilePrefixVerdict::ServeNamed,
            profile: Some(profile),
        };
    }
    if alias && facts.handle_is_free && served.iter().any(|entry| entry == "default") {
        return ProfilePrefixDecision {
            verdict: ProfilePrefixVerdict::ServeDefault,
            profile: Some("default".to_string()),
        };
    }
    ProfilePrefixDecision {
        verdict: rejected,
        profile: None,
    }
}

// ---------------------------------------------------------------------------
// D. Dedupe / idempotency keys
// ---------------------------------------------------------------------------

/// Inputs to the two dedupe layers: relay inbound replay and API-server run
/// reservation. Both are pure comparisons over injected facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DedupeFacts {
    pub platform: String,
    pub chat_id: String,
    pub message_id: String,
    /// Session-authority (native) admission uses a different durable ledger;
    /// it does not claim the relay's seen-set key.
    pub native_admission: bool,
    /// Keys already claimed by the relay's bounded FIFO (injected as a set).
    pub seen_keys: Vec<String>,
    /// Fingerprint of an existing `(scope, key)` idempotency row, if any.
    pub existing_fingerprint: Option<String>,
    /// Fingerprint of the incoming request body (never the body itself).
    pub request_fingerprint: String,
    /// Reader was cancelled mid-frame during teardown: its claim is refunded
    /// so the connector's at-least-once replay is admitted.
    pub teardown_cancelled: bool,
}

/// Verdict of the relay replay check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupeVerdict {
    /// No stable identity existed; the event is admitted without dedupe
    /// (fail-open: dropping a real message beats rerunning one).
    NoKey,
    /// Key already claimed — drop as a replay.
    Duplicate,
    /// Key computed and not yet claimed.
    AdmittedKey,
}

/// Verdict of the API-server reservation comparison (`_outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationVerdict {
    Created,
    Reused,
    Conflict,
}

/// Typed dedupe decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupeDecision {
    pub verdict: DedupeVerdict,
    pub key: Option<String>,
    pub reservation: ReservationVerdict,
    pub claim_released: bool,
}

/// Stable replay key: `platform:chat_id:message_id`. Both enum-valued and
/// plain-string platform spellings arrive normalized from the host. `None`
/// when the event lacks a platform message id or chat id.
pub fn inbound_dedupe_key(facts: &DedupeFacts) -> Option<String> {
    if facts.native_admission || facts.message_id.is_empty() || facts.chat_id.is_empty() {
        return None;
    }
    Some(format!(
        "{}:{}:{}",
        facts.platform, facts.chat_id, facts.message_id
    ))
}

/// Pure `RunIdempotencyStore._outcome`: a constant-time fingerprint match
/// reuses the row; a closed row can never match a real request fingerprint.
pub fn reservation_outcome(facts: &DedupeFacts) -> ReservationVerdict {
    match facts.existing_fingerprint.as_deref() {
        None => ReservationVerdict::Created,
        Some(fingerprint) if fingerprint == CLOSED_FINGERPRINT => ReservationVerdict::Conflict,
        Some(fingerprint) if fingerprint == facts.request_fingerprint => ReservationVerdict::Reused,
        Some(_) => ReservationVerdict::Conflict,
    }
}

/// Combined replay / reservation decision.
pub fn decide_dedupe(facts: &DedupeFacts) -> DedupeDecision {
    let key = inbound_dedupe_key(facts);
    let verdict = match &key {
        None => DedupeVerdict::NoKey,
        Some(key) if facts.seen_keys.iter().any(|seen| seen == key) => DedupeVerdict::Duplicate,
        Some(_) => DedupeVerdict::AdmittedKey,
    };
    DedupeDecision {
        verdict,
        claim_released: facts.teardown_cancelled && key.is_some(),
        key,
        reservation: reservation_outcome(facts),
    }
}

// ---------------------------------------------------------------------------
// E. Outbound target resolution (intake vs delivery adapter)
// ---------------------------------------------------------------------------

/// Inputs to `authz_mixin._intake_adapter_for` / `_delivery_adapter_for` and
/// `session_identity.restore_identity`. All provenance is injected; no live
/// adapter map is read here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutboundTargetFacts {
    /// Profile namespace the session key runs in (`agent:<ns>:...`).
    pub runtime_profile: String,
    /// Receiving bot's profile when a live transport ref exists.
    pub live_transport_profile: Option<String>,
    /// Persisted `SessionEntry.transport_profile` for a restored lane.
    pub restored_transport_profile: Option<String>,
    /// Profiles that own an adapter for `(platform, runtime)`.
    pub owners_for_platform_runtime: Vec<String>,
    /// Whether the resolved owner's adapter is connected. A disconnected
    /// secondary is never replaced by the default bot.
    pub owner_connected: bool,
    /// A Relay adapter that fronts this platform on this gateway.
    pub fronting_relay: bool,
    /// Profiles this gateway actually serves.
    pub served_profiles: Vec<String>,
}

/// Verdict of outbound target resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundTargetVerdict {
    /// Deliver through the bot that received the event (intake == delivery).
    ReceivingBot,
    /// Deliver through the unique owner of `(platform, runtime)`.
    UniqueOwner,
    /// Deliver through the Relay that fronts this platform (restored lanes).
    FrontingRelay,
    /// No live provenance and no unique owner — deliver to nobody.
    NoDelivery,
    /// Route names a profile this gateway does not serve — fail closed.
    UnservedProfile,
    /// No bound profile scope — fail closed.
    UnboundScope,
}

/// Typed target decision; `profile` is the resolved namespace or bot owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboundTargetDecision {
    pub verdict: OutboundTargetVerdict,
    pub target_profile: Option<String>,
}

/// Pure delivery-target resolution. The matrix: live transport → receiving
/// bot; restored row → persisted owner (or fronting relay) or nothing; no
/// provenance → unique owner (or fronting relay) or nothing. A disconnected
/// secondary never falls back to the default bot.
pub fn resolve_outbound_target(facts: &OutboundTargetFacts) -> OutboundTargetDecision {
    let Some(runtime) = normalize_profile_name(&facts.runtime_profile) else {
        return OutboundTargetDecision {
            verdict: OutboundTargetVerdict::UnboundScope,
            target_profile: None,
        };
    };
    let served: Vec<String> = facts
        .served_profiles
        .iter()
        .filter_map(|entry| normalize_profile_name(entry))
        .collect();
    if !served.iter().any(|entry| entry == &runtime) {
        return OutboundTargetDecision {
            verdict: OutboundTargetVerdict::UnservedProfile,
            target_profile: None,
        };
    }
    if let Some(live) = facts
        .live_transport_profile
        .as_deref()
        .and_then(normalize_profile_name)
    {
        return OutboundTargetDecision {
            verdict: OutboundTargetVerdict::ReceivingBot,
            target_profile: Some(live),
        };
    }
    let restored = facts
        .restored_transport_profile
        .as_deref()
        .and_then(normalize_profile_name);
    let mut owners: Vec<String> = facts
        .owners_for_platform_runtime
        .iter()
        .filter_map(|entry| normalize_profile_name(entry))
        .collect();
    owners.sort();
    owners.dedup();
    let owner = if owners.len() == 1 && facts.owner_connected {
        owners.first().cloned()
    } else {
        None
    };
    if let Some(profile) = restored {
        if owner.as_deref() == Some(profile.as_str()) {
            return OutboundTargetDecision {
                verdict: OutboundTargetVerdict::UniqueOwner,
                target_profile: Some(profile),
            };
        }
        if facts.fronting_relay {
            return OutboundTargetDecision {
                verdict: OutboundTargetVerdict::FrontingRelay,
                target_profile: Some("relay".to_string()),
            };
        }
        return OutboundTargetDecision {
            verdict: OutboundTargetVerdict::NoDelivery,
            target_profile: None,
        };
    }
    if let Some(profile) = owner {
        return OutboundTargetDecision {
            verdict: OutboundTargetVerdict::UniqueOwner,
            target_profile: Some(profile),
        };
    }
    if facts.fronting_relay {
        return OutboundTargetDecision {
            verdict: OutboundTargetVerdict::FrontingRelay,
            target_profile: Some("relay".to_string()),
        };
    }
    OutboundTargetDecision {
        verdict: OutboundTargetVerdict::NoDelivery,
        target_profile: None,
    }
}

// ---------------------------------------------------------------------------
// F. Token locks + bot-loop rate limit
// ---------------------------------------------------------------------------

/// Inputs to `gateway.status.acquire_scoped_lock` / the bot loop guard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenLockFacts {
    /// Profile asking for the credentialed adapter.
    pub requesting_profile: String,
    /// Profile named by an existing lock row, if any.
    pub lock_holder_profile: Option<String>,
    /// Whether the recorded holder PID is live in this PID namespace.
    pub holder_pid_alive: bool,
    /// Whether the recorded holder start time still matches (no PID reuse).
    pub holder_start_time_matches: bool,
    /// `connect(is_reconnect=True)` — the same owner re-acquires on reconnect.
    pub is_reconnect: bool,
    /// Bot loop guard budget admitted this message.
    pub bot_loop_admitted: bool,
    /// Bot loop guard conversation is cooling down.
    pub chat_cooling_down: bool,
}

/// Token-lock verdict (two profiles must never share one credential).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenLockVerdict {
    LockAcquired,
    LockHeldByOtherProfile,
    StaleLockRecovered,
    UnboundScope,
}

/// Bot-loop rate-limit verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitVerdict {
    Allowed,
    Tripped,
    CoolingDown,
}

/// Typed lock / rate-limit decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TokenLockDecision {
    pub token_lock: TokenLockVerdict,
    pub rate_limit: RateLimitVerdict,
}

/// Pure scoped-lock verdict. An unknown/dead/reused holder is recoverable; a
/// live holder from another profile denies. Same-owner reconnect re-acquires.
pub fn token_lock_verdict(facts: &TokenLockFacts) -> TokenLockVerdict {
    let Some(requester) = normalize_profile_name(&facts.requesting_profile) else {
        return TokenLockVerdict::UnboundScope;
    };
    let Some(holder) = facts
        .lock_holder_profile
        .as_deref()
        .and_then(normalize_profile_name)
    else {
        return TokenLockVerdict::LockAcquired;
    };
    if holder == requester && (facts.is_reconnect || facts.holder_pid_alive) {
        return TokenLockVerdict::LockAcquired;
    }
    if !facts.holder_pid_alive || !facts.holder_start_time_matches {
        return TokenLockVerdict::StaleLockRecovered;
    }
    TokenLockVerdict::LockHeldByOtherProfile
}

/// Pure bot-loop verdict: cooldown outranks a fresh budget trip.
pub fn rate_limit_verdict(facts: &TokenLockFacts) -> RateLimitVerdict {
    if facts.chat_cooling_down {
        RateLimitVerdict::CoolingDown
    } else if !facts.bot_loop_admitted {
        RateLimitVerdict::Tripped
    } else {
        RateLimitVerdict::Allowed
    }
}

pub fn decide_token_lock(facts: &TokenLockFacts) -> TokenLockDecision {
    TokenLockDecision {
        token_lock: token_lock_verdict(facts),
        rate_limit: rate_limit_verdict(facts),
    }
}

// ---------------------------------------------------------------------------
// G. Media capability negotiation
// ---------------------------------------------------------------------------

/// Inputs to `should_send_media_as_audio` and the relay's negotiated
/// descriptor checks (`_descriptor_for_chat`, `supports_draft_streaming`,
/// `stream_is_message_for_chat`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaCapabilityFacts {
    /// Logical platform (primary, when the chat platform is unknown).
    pub platform: String,
    /// Lowercased extension including the dot (`.ogg`, `.mp3`, ...).
    pub ext: String,
    /// Explicit voice bubble request (`[[audio_as_voice]]`).
    pub is_voice: bool,
    /// Negotiated descriptor's max message length.
    pub max_message_length: usize,
    /// Negotiated descriptor's length unit (`chars` or `utf16`).
    pub len_unit: String,
    /// Descriptor advertises native draft streaming.
    pub supports_draft_streaming: bool,
    /// Descriptor's `supported_ops` (the `draft` op must be explicit).
    pub supported_ops: Vec<String>,
    /// Chat's inbound platform, else the primary's when it fronts one platform.
    pub chat_platform: Option<String>,
    /// Slack unfurl knobs forced on by the operator (blocks native streaming).
    pub slack_unfurl_forced: bool,
    /// Final text carries a URL (needed for a fresh-final unfurl).
    pub final_has_url: bool,
}

/// How an audio file is dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRoute {
    /// Audio sender (sendAudio / attachment).
    AudioSender,
    /// Telegram voice bubble (sendVoice, transcoded to Opus).
    VoiceSender,
    /// Plain document — never turned into a voice bubble.
    Document,
}

/// Typed media capability decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaCapabilityDecision {
    pub audio_route: AudioRoute,
    pub len_unit: String,
    pub max_message_length: usize,
    pub stream_is_message: bool,
    pub supports_draft_streaming: bool,
    pub fresh_final: bool,
}

/// Pure `gateway.platforms.base.should_send_media_as_audio`: any known audio
/// ext on non-Telegram; Telegram needs explicit `is_voice` or MP3/M4A.
pub fn should_send_media_as_audio(facts: &MediaCapabilityFacts) -> bool {
    let ext = facts.ext.trim().to_lowercase();
    let known_audio = matches!(
        ext.as_str(),
        ".ogg" | ".opus" | ".mp3" | ".m2a" | ".wav" | ".m4a" | ".flac"
    );
    if !known_audio {
        return false;
    }
    if facts.platform != "telegram" {
        return true;
    }
    facts.is_voice || TELEGRAM_AUDIO_ATTACHMENT_EXTS.contains(&ext.as_str())
}

/// Pure projection of the relay's per-chat capability resolution. `draft`
/// must be explicitly advertised (fail-closed for legacy connectors), and a
/// forced Slack unfurl disables native streaming.
pub fn decide_media_capability(facts: &MediaCapabilityFacts) -> MediaCapabilityDecision {
    let audio_route = if !should_send_media_as_audio(facts) {
        AudioRoute::Document
    } else if facts.platform == "telegram" && facts.is_voice {
        AudioRoute::VoiceSender
    } else {
        AudioRoute::AudioSender
    };
    let chat_platform = facts
        .chat_platform
        .as_deref()
        .unwrap_or(facts.platform.as_str());
    let len_unit = if LEN_UNITS.contains(&facts.len_unit.as_str()) {
        facts.len_unit.clone()
    } else {
        "chars".to_string()
    };
    let supports_draft_streaming = facts.supports_draft_streaming
        && facts.supported_ops.iter().any(|op| op == "draft")
        && !facts.slack_unfurl_forced;
    MediaCapabilityDecision {
        audio_route,
        len_unit,
        max_message_length: facts.max_message_length,
        stream_is_message: chat_platform == "slack",
        supports_draft_streaming,
        fresh_final: facts.slack_unfurl_forced && facts.final_has_url,
    }
}

// ---------------------------------------------------------------------------
// H. Shutdown / reconnect handling
// ---------------------------------------------------------------------------

/// Inputs to the relay teardown/reconnect path (`_on_inbound` cancel refund,
/// `go_dormant`, `hold_redial`, `connect(is_reconnect=...)`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShutdownFacts {
    pub is_reconnect: bool,
    /// The existing transport supports an in-place redial.
    pub transport_supports_reconnect: bool,
    /// Reader cancelled mid-frame before admission/ACK — connector replays.
    pub teardown_cancelled_mid_frame: bool,
    /// A dedupe key had been claimed when the cancellation happened.
    pub dedupe_key_present: bool,
    pub go_dormant: bool,
    pub redial_held: bool,
    pub disconnect_called: bool,
}

/// Verdict of the shutdown/reconnect decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownVerdict {
    /// In-place reconnect on the same transport.
    ReconnectAccepted,
    /// Reconnect supervisor builds a fresh transport from scratch.
    FreshTransportRequired,
    /// Teardown refunded the in-flight dedupe claim so the replay admits.
    ClaimRefunded,
    /// Transport parked dormant but redial stays armed.
    Dormant,
    /// Transport's reconnect supervisor is parked.
    RedialHeld,
    /// Adapter disconnected; its scoped credential lock is released.
    Disconnected,
}

/// Typed shutdown decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ShutdownDecision {
    pub verdict: ShutdownVerdict,
    pub refund_dedupe_claim: bool,
    pub release_scoped_lock: bool,
}

/// Pure shutdown/reconnect verdict. Priority is load-bearing: a mid-frame
/// cancellation refunds its claim before any other teardown disposition.
pub fn decide_shutdown(facts: &ShutdownFacts) -> ShutdownDecision {
    let verdict = if facts.teardown_cancelled_mid_frame {
        ShutdownVerdict::ClaimRefunded
    } else if facts.disconnect_called {
        ShutdownVerdict::Disconnected
    } else if facts.go_dormant {
        ShutdownVerdict::Dormant
    } else if facts.redial_held {
        ShutdownVerdict::RedialHeld
    } else if facts.is_reconnect && facts.transport_supports_reconnect {
        ShutdownVerdict::ReconnectAccepted
    } else {
        ShutdownVerdict::FreshTransportRequired
    };
    ShutdownDecision {
        verdict,
        refund_dedupe_claim: facts.teardown_cancelled_mid_frame && facts.dedupe_key_present,
        release_scoped_lock: facts.disconnect_called,
    }
}

// ---------------------------------------------------------------------------
// Composed decision (one replayable wire shape)
// ---------------------------------------------------------------------------

/// Every injected fact bundle for one adapter-routing decision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayAdaptersFacts {
    pub selection: AdapterSelectionFacts,
    pub ingress: IngressAdmissionFacts,
    pub prefix: ProfilePrefixFacts,
    pub dedupe: DedupeFacts,
    pub outbound: OutboundTargetFacts,
    pub token_lock: TokenLockFacts,
    pub media: MediaCapabilityFacts,
    pub shutdown: ShutdownFacts,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayAdaptersVerdict {
    pub selection: AdapterSelection,
    pub ingress: IngressDecision,
    pub prefix: ProfilePrefixDecision,
    pub dedupe: DedupeDecision,
    pub outbound: OutboundTargetDecision,
    pub token_lock: TokenLockDecision,
    pub media: MediaCapabilityDecision,
    pub shutdown: ShutdownDecision,
}

/// Compose every pure decision. No cross-fact coupling: each sub-decision
/// reads only its own injected bundle, so a caller can replay any one of them
/// independently.
pub fn decide(facts: &GatewayAdaptersFacts) -> GatewayAdaptersVerdict {
    GatewayAdaptersVerdict {
        selection: select_adapter(&facts.selection),
        ingress: admit_inbound(&facts.ingress),
        prefix: resolve_prefix(&facts.prefix),
        dedupe: decide_dedupe(&facts.dedupe),
        outbound: resolve_outbound_target(&facts.outbound),
        token_lock: decide_token_lock(&facts.token_lock),
        media: decide_media_capability(&facts.media),
        shutdown: decide_shutdown(&facts.shutdown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_allow_helpers_fail_closed() {
        assert_eq!(normalize_profile_name("  Default "), Some("default".into()));
        assert_eq!(normalize_profile_name(" Alice "), Some("alice".into()));
        assert_eq!(normalize_profile_name("   "), None);
        assert_eq!(
            coerce_allow_set(&[" ".into(), "u1".into(), "u1".into()]),
            vec!["u1"]
        );
        assert!(allows(&["*".into()], "anyone"));
        assert!(!allows(&["u1".into()], ""));
        assert!(!authz_truthy(Some("on"))); // authz truthy set excludes "on"
        assert!(!coerce_flag(Some("false"), true));
        assert!(coerce_flag(Some("on"), false));
    }

    #[test]
    fn selection_refuses_foreign_missing_and_unscoped() {
        let mut facts = AdapterSelectionFacts {
            platform: "telegram".into(),
            transport: "http".into(),
            target_profile: "default".into(),
            candidates: vec![AdapterCandidate {
                name: "telegram".into(),
                platform: "telegram".into(),
                transport: "http".into(),
                credential_present: true,
                foreign: false,
                owner_profile: "default".into(),
            }],
        };
        assert_eq!(
            select_adapter(&facts).verdict,
            AdapterSelectionVerdict::Selected
        );
        facts.candidates[0].foreign = true;
        assert_eq!(
            select_adapter(&facts).verdict,
            AdapterSelectionVerdict::ForeignAdapter
        );
        facts.candidates[0].foreign = false;
        facts.candidates[0].credential_present = false;
        assert_eq!(
            select_adapter(&facts).verdict,
            AdapterSelectionVerdict::NoCredential
        );
        facts.candidates[0].credential_present = true;
        facts.candidates[0].owner_profile = "alice".into();
        assert_eq!(
            select_adapter(&facts).verdict,
            AdapterSelectionVerdict::UnboundScope
        );
    }

    #[test]
    fn ingress_internal_bypasses_guards_but_route_refusal_wins() {
        let mut facts = IngressAdmissionFacts {
            internal: true,
            profile_route_rejected: true,
            ..IngressAdmissionFacts::default()
        };
        assert_eq!(
            admit_inbound(&facts).verdict,
            IngressVerdict::DroppedRejectedRoute
        );
        facts.profile_route_rejected = false;
        facts.slack_ignored_channel = true;
        assert_eq!(admit_inbound(&facts).verdict, IngressVerdict::Admitted);
        facts.internal = false;
        assert_eq!(
            admit_inbound(&facts).verdict,
            IngressVerdict::DroppedIgnoredChannel
        );
    }

    #[test]
    fn prefix_never_ignores_a_foreign_profile() {
        let facts = ProfilePrefixFacts {
            prefix: "ALICE".into(),
            multiplex: true,
            served_profiles: vec!["default".into()],
            handle_is_free: true,
            ..ProfilePrefixFacts::default()
        };
        assert_eq!(
            resolve_prefix(&facts).verdict,
            ProfilePrefixVerdict::RejectedUnknown
        );
    }

    #[test]
    fn dedupe_refunds_claim_on_teardown_cancel() {
        let facts = DedupeFacts {
            platform: "discord".into(),
            chat_id: "C1".into(),
            message_id: "m1".into(),
            teardown_cancelled: true,
            ..DedupeFacts::default()
        };
        let decision = decide_dedupe(&facts);
        assert_eq!(decision.key.as_deref(), Some("discord:C1:m1"));
        assert!(decision.claim_released);
        assert_eq!(decision.verdict, DedupeVerdict::AdmittedKey);
    }

    #[test]
    fn outbound_no_default_bot_fallback() {
        let facts = OutboundTargetFacts {
            runtime_profile: "alice".into(),
            served_profiles: vec!["default".into(), "alice".into()],
            owners_for_platform_runtime: vec![],
            ..OutboundTargetFacts::default()
        };
        assert_eq!(
            resolve_outbound_target(&facts).verdict,
            OutboundTargetVerdict::NoDelivery
        );
    }

    #[test]
    fn media_telegram_ogg_is_document_unless_voice() {
        let facts = MediaCapabilityFacts {
            platform: "telegram".into(),
            ext: ".ogg".into(),
            ..MediaCapabilityFacts::default()
        };
        assert_eq!(
            decide_media_capability(&facts).audio_route,
            AudioRoute::Document
        );
        let mut voice = facts.clone();
        voice.is_voice = true;
        assert_eq!(
            decide_media_capability(&voice).audio_route,
            AudioRoute::VoiceSender
        );
    }
}
