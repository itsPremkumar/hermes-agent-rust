//! Pure gateway runtime ticket / discovery decisions over injected facts.
//!
//! Rust port of the *decision cores* behind `hermes gateway tickets`:
//!
//! * [`ticket_verdict`] — `hermes_cli/gateway_runtime_tickets.py::_reply`: the request -> reply
//!   code/message/expires decision (line shape, `id`, `purpose`, interactive-vs-profile, and the
//!   mint outcome). The profile-home probe and the `mint` callable are injected facts.
//! * [`ticket_matches`] — `gateway/runtime_bootstrap.py::TicketStore.mint` / `TicketStore.redeem`:
//!   the grant binding check and the single-use matching / expiry / profile-purpose match. The
//!   monotonic clock, token generator and entry store are injected facts.
//! * [`discovery_verdict`] — `hermes_cli/gateway_runtime_discovery.py::_identify_response` and
//!   `missing_owner_state`, plus `hermes_cli/gateway_runtime_tickets.py::_gateway_lacks`: the
//!   control-reply validity, owner-reservation state and served-set verdicts. Sockets, locks,
//!   clocks and process identity are injected facts.
//!
//! This module is deliberately a **pure decision layer**: no threads, clocks, environment,
//! filesystem, network, sockets or processes. In particular it never infers process identity from
//! argv or from an ambient environment variable — a real caller binds the owning profile scope
//! before collecting these facts (see `gateway/AGENTS.md` § Profile scope).
//!
//! Fixtures: `migration/fixtures/gateway_tickets.json` (generator
//! `migration/gen_gateway_tickets_fixtures.py`).

/// `gateway_runtime_tickets.TICKETS_PROTOCOL`.
pub const TICKETS_PROTOCOL: u32 = 1;
/// `gateway_runtime_tickets.MAX_REQUEST_LINE_BYTES` (LF/CRLF excluded).
pub const MAX_REQUEST_LINE_BYTES: usize = 64 * 1024;
/// `gateway.runtime_bootstrap.TicketStore.TTL_SECONDS`.
pub const TICKET_TTL_SECONDS: u64 = 30;
/// `gateway_runtime_tickets.TICKET_PURPOSES` — the purposes a client may request.
pub const TICKET_PURPOSES: [&str; 4] = [
    "native-http",
    "native-profile-create",
    "native-profile-registry",
    "interactive",
];
/// Keys of `gateway.runtime_bootstrap._PURPOSE_CAPABILITIES` — the purposes a store may mint.
pub const STORE_PURPOSES: [&str; 6] = [
    "interactive",
    "native-http",
    "native-profile-create",
    "native-profile-registry",
    "exposure",
    "worker-adoption",
];
/// `gateway_runtime_tickets.PROFILE_NOT_SERVED`.
pub const PROFILE_NOT_SERVED: &str = "profile_not_served";
/// `TicketStore.redeem` refuses ticket strings longer than this (Python `len`, not bytes).
pub const MAX_TICKET_CHARS: usize = 256;

/// How `_reply` classified the request line before its field checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TicketRequestShape {
    /// `line is None`: the line exceeded `MAX_REQUEST_LINE_BYTES` and was dropped unread.
    #[default]
    LineTooLong,
    /// `json.loads` raised (malformed JSON or excessive nesting).
    NotJson,
    /// Valid JSON but not a dict.
    NotObject,
    /// A JSON object: use the remaining request facts.
    Object,
}

/// The `id` field as `_reply` sees it (a bool or any other type is rejected).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TicketRequestId {
    #[default]
    Absent,
    Invalid,
    Int(i64),
    Text(String),
}

/// The result of `_profile_home(name)` for a requested `profile`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ProfileHomeResolution {
    /// No `profile` key in the request.
    #[default]
    Absent,
    /// Non-string value or `validate_profile_name` raised `ValueError`.
    Invalid,
    /// A valid name, but no such profile on this host (`_profile_home` returned `None`).
    Missing,
    /// The resolved profile home (injected as a string; no path/fs read here).
    Resolved(String),
}

/// The outcome of the injected `mint(purpose, profile_home)` callable in `_reply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MintOutcome {
    Success(String),
    Unavailable {
        reason: String,
        detail: Option<String>,
    },
}

impl Default for MintOutcome {
    fn default() -> Self {
        Self::Unavailable {
            reason: String::new(),
            detail: None,
        }
    }
}

/// Which `TicketStore` decision `ticket_matches` computes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TicketMatchKind {
    /// The `mint` binding check.
    Mint,
    /// The `redeem` single-use matching / expiry check.
    #[default]
    Redeem,
}

/// A grant's scope: `gateway.runtime_bootstrap._SCOPES`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TicketScope {
    #[default]
    Profile,
    Host,
    /// Not one of `_SCOPES` — always rejected by `mint`.
    Invalid,
}

/// Which discovery decision `discovery_verdict` computes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiscoveryCheck {
    /// `gateway_runtime_discovery._identify_response`.
    #[default]
    IdentifyResponse,
    /// `gateway_runtime_tickets._gateway_lacks`.
    GatewayLacks,
    /// `gateway_runtime_discovery.missing_owner_state`.
    MissingOwner,
}

/// Every external fact the three decisions read. No field is derived from the environment, a
/// clock, a filesystem, a socket, a process table or argv.
#[derive(Debug, Clone, Default)]
pub struct TicketFacts {
    // --- `gateway_runtime_tickets._reply` -----------------------------------------------------
    pub request_shape: TicketRequestShape,
    pub request_id: TicketRequestId,
    pub purpose: Option<String>,
    pub profile: ProfileHomeResolution,
    pub mint: MintOutcome,

    // --- `gateway.runtime_bootstrap.TicketStore` ----------------------------------------------
    pub match_kind: TicketMatchKind,
    pub served_profiles: Vec<String>,
    pub mint_profile_id: String,
    pub mint_purpose: String,
    pub mint_subject_present: bool,
    pub mint_scope: TicketScope,
    pub mint_capacity_available: bool,
    pub redeem_ticket: Option<String>,
    pub redeem_entry_exists: bool,
    pub redeem_expires_at: f64,
    pub redeem_now: f64,
    pub redeem_grant_profile: String,
    pub redeem_grant_purpose: String,
    pub redeem_profile: Option<String>,
    pub redeem_purpose: String,

    // --- discovery verdicts -------------------------------------------------------------------
    pub discovery_check: DiscoveryCheck,
    pub identify_is_object: bool,
    pub identify_ok_true: bool,
    pub identify_protocol_one: bool,
    pub identify_id_one: bool,
    pub identify_result_is_object: bool,
    pub query_ok: bool,
    pub identify_instance_matches: bool,
    pub identify_state_ready: bool,
    pub identify_served_is_list: bool,
    /// `served_profiles[*].profile_id` — `None` for a non-dict entry or a missing field.
    pub identify_served_ids: Vec<Option<String>>,
    pub endpoint_profile_id: String,
    pub requested_home: String,
    pub lock_private_ok: bool,
    pub lock_active: bool,
}

/// The real outcome vocabulary of the ported helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketVerdict {
    /// `_reply` minted a ticket (`{"ok": true, ...}`).
    Ok { ticket: String, expires_in: u64 },
    /// `_reply` refused the request shape / `id` / profile.
    InvalidRequest { message: String },
    /// `_reply`: `purpose` is not in `TICKET_PURPOSES`.
    UnsupportedPurpose,
    /// `_reply`: the requested profile does not exist on this host.
    UnknownProfile,
    /// `_reply`: the mint raised `TicketUnavailable(PROFILE_NOT_SERVED)`.
    ProfileNotServed,
    /// `_reply`: the mint raised any other `TicketUnavailable`.
    TicketUnavailable {
        reason: String,
        detail: Option<String>,
    },
    /// `TicketStore.mint` accepted the binding, or `redeem` returned the grant.
    Accepted,
    /// `redeem`: non-string, over-long or unknown ticket.
    InvalidTicket,
    /// `redeem`: `expires <= now` (the entry is consumed).
    ExpiredTicket,
    /// `mint` / `redeem`: profile, purpose, subject or scope binding mismatch.
    BindingRejected,
    /// `mint`: the entry map is at `MAX_ENTRIES`.
    CapacityExhausted,
    /// `_identify_response` accepted the control reply.
    ValidIdentify,
    /// `_identify_response` rejected the control reply.
    InvalidControlResponse,
    /// `_gateway_lacks`: a ready same-instance gateway serves the endpoint but not the home.
    GatewayLacks,
    /// `_gateway_lacks`: any doubt — the refusal stays the generic `ticket_unavailable`.
    GatewayServes,
    /// `missing_owner_state`: a reservation before PID/control publication exists.
    Starting,
    /// `missing_owner_state`: no owner.
    Absent,
    /// `missing_owner_state`: the lock could not be validated.
    Inaccessible,
}

impl TicketVerdict {
    /// Stable machine-readable code.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ok { .. } => "ok",
            Self::InvalidRequest { .. } => "invalid_request",
            Self::UnsupportedPurpose => "unsupported_purpose",
            Self::UnknownProfile => "unknown_profile",
            Self::ProfileNotServed => PROFILE_NOT_SERVED,
            Self::TicketUnavailable { .. } => "ticket_unavailable",
            Self::Accepted => "accepted",
            Self::InvalidTicket => "invalid_ticket",
            Self::ExpiredTicket => "expired_ticket",
            Self::BindingRejected => "binding_rejected",
            Self::CapacityExhausted => "capacity_exhausted",
            Self::ValidIdentify => "valid_identify",
            Self::InvalidControlResponse => "invalid_control_response",
            Self::GatewayLacks => "gateway_lacks",
            Self::GatewayServes => "gateway_serves",
            Self::Starting => "starting",
            Self::Absent => "absent",
            Self::Inaccessible => "inaccessible",
        }
    }

    /// The error `message` `_reply` would put in its reply (empty for non-`_reply` verdicts and
    /// for a successful mint).
    pub fn message(&self) -> String {
        match self {
            Self::InvalidRequest { message } => message.clone(),
            Self::UnsupportedPurpose => {
                format!("purpose must be one of: {}", TICKET_PURPOSES.join(", "))
            }
            Self::UnknownProfile => "no such profile on this host".to_string(),
            Self::ProfileNotServed => "the running gateway does not serve this profile".to_string(),
            Self::TicketUnavailable { reason, detail } => {
                let suffix = detail
                    .as_ref()
                    .map(|detail| format!(" ({detail})"))
                    .unwrap_or_default();
                format!("gateway refused the ticket: {reason}{suffix}")
            }
            _ => String::new(),
        }
    }
}

/// Port of `gateway_runtime_tickets._reply` over injected request facts.
///
/// The real check order is preserved: line shape, `id` type, purpose allow-list, the
/// interactive-must-not-name-a-profile rule, profile resolution, then the injected mint outcome.
pub fn ticket_verdict(facts: &TicketFacts) -> TicketVerdict {
    match facts.request_shape {
        TicketRequestShape::LineTooLong => {
            return TicketVerdict::InvalidRequest {
                message: format!("request line is longer than {MAX_REQUEST_LINE_BYTES} bytes"),
            };
        }
        TicketRequestShape::NotJson => {
            return TicketVerdict::InvalidRequest {
                message: "request line is not JSON".to_string(),
            };
        }
        TicketRequestShape::NotObject => {
            return TicketVerdict::InvalidRequest {
                message: "request must be a JSON object".to_string(),
            };
        }
        TicketRequestShape::Object => {}
    }

    if !matches!(
        &facts.request_id,
        TicketRequestId::Int(_) | TicketRequestId::Text(_)
    ) {
        return TicketVerdict::InvalidRequest {
            message: "id must be an integer or a string".to_string(),
        };
    }

    let Some(purpose) = facts.purpose.as_deref() else {
        return TicketVerdict::UnsupportedPurpose;
    };
    if !TICKET_PURPOSES.contains(&purpose) {
        return TicketVerdict::UnsupportedPurpose;
    }

    // Presence of the key is refused before its value is validated.
    if purpose == "interactive" && !matches!(&facts.profile, ProfileHomeResolution::Absent) {
        return TicketVerdict::InvalidRequest {
            message: "an interactive ticket takes no profile: it serves every one".to_string(),
        };
    }
    match &facts.profile {
        ProfileHomeResolution::Absent | ProfileHomeResolution::Resolved(_) => {}
        ProfileHomeResolution::Invalid => {
            return TicketVerdict::InvalidRequest {
                message: "profile must be a profile name".to_string(),
            };
        }
        ProfileHomeResolution::Missing => return TicketVerdict::UnknownProfile,
    }

    match &facts.mint {
        MintOutcome::Success(ticket) => TicketVerdict::Ok {
            ticket: ticket.clone(),
            expires_in: TICKET_TTL_SECONDS,
        },
        MintOutcome::Unavailable { reason, detail } => {
            if reason == PROFILE_NOT_SERVED {
                TicketVerdict::ProfileNotServed
            } else {
                TicketVerdict::TicketUnavailable {
                    reason: reason.clone(),
                    detail: detail.clone(),
                }
            }
        }
    }
}

/// Port of the `TicketStore` binding / matching / expiry decisions, selected by
/// [`TicketFacts::match_kind`].
pub fn ticket_matches(facts: &TicketFacts) -> TicketVerdict {
    match facts.match_kind {
        TicketMatchKind::Mint => mint_binding(facts),
        TicketMatchKind::Redeem => redeem_binding(facts),
    }
}

/// `TicketStore.mint`: `profile_id` served, purpose known, non-empty subject, valid scope,
/// `host` only for `interactive`, then capacity.
fn mint_binding(facts: &TicketFacts) -> TicketVerdict {
    let profile_served = facts
        .served_profiles
        .iter()
        .any(|profile| profile == &facts.mint_profile_id);
    let purpose_known = STORE_PURPOSES.contains(&facts.mint_purpose.as_str());
    let host_only_interactive =
        !matches!(facts.mint_scope, TicketScope::Host) || facts.mint_purpose == "interactive";
    if !profile_served
        || !purpose_known
        || !facts.mint_subject_present
        || matches!(facts.mint_scope, TicketScope::Invalid)
        || !host_only_interactive
    {
        return TicketVerdict::BindingRejected;
    }
    if !facts.mint_capacity_available {
        return TicketVerdict::CapacityExhausted;
    }
    TicketVerdict::Accepted
}

/// `TicketStore.redeem`: ticket shape, entry presence, expiry, then the exact profile/purpose
/// binding. A `None` requested profile accepts any grant whose profile is still served.
fn redeem_binding(facts: &TicketFacts) -> TicketVerdict {
    let Some(ticket) = facts.redeem_ticket.as_deref() else {
        return TicketVerdict::InvalidTicket;
    };
    if ticket.chars().count() > MAX_TICKET_CHARS || !facts.redeem_entry_exists {
        return TicketVerdict::InvalidTicket;
    }
    if facts.redeem_expires_at <= facts.redeem_now {
        return TicketVerdict::ExpiredTicket;
    }
    let served = match facts.redeem_profile.as_deref() {
        None => facts
            .served_profiles
            .iter()
            .any(|profile| profile == &facts.redeem_grant_profile),
        Some(profile) => profile == facts.redeem_grant_profile,
    };
    if !served || facts.redeem_grant_purpose != facts.redeem_purpose {
        return TicketVerdict::BindingRejected;
    }
    TicketVerdict::Accepted
}

/// Port of the three pure discovery verdicts, selected by [`TicketFacts::discovery_check`].
pub fn discovery_verdict(facts: &TicketFacts) -> TicketVerdict {
    match facts.discovery_check {
        DiscoveryCheck::IdentifyResponse => identify_response_verdict(facts),
        DiscoveryCheck::GatewayLacks => gateway_lacks_verdict(facts),
        DiscoveryCheck::MissingOwner => missing_owner_verdict(facts),
    }
}

/// `_identify_response`: `ok is true`, `protocol == 1`, `id == 1` and a dict `result`.
fn identify_response_verdict(facts: &TicketFacts) -> TicketVerdict {
    if facts.identify_is_object
        && facts.identify_ok_true
        && facts.identify_protocol_one
        && facts.identify_id_one
        && facts.identify_result_is_object
    {
        TicketVerdict::ValidIdentify
    } else {
        TicketVerdict::InvalidControlResponse
    }
}

/// `_gateway_lacks`: only a ready, same-instance, well-formed served list that has the
/// endpoint's profile and not the requested home answers `True`; every doubt answers `False`.
fn gateway_lacks_verdict(facts: &TicketFacts) -> TicketVerdict {
    if !facts.query_ok
        || !facts.identify_instance_matches
        || !facts.identify_state_ready
        || !facts.identify_served_is_list
    {
        return TicketVerdict::GatewayServes;
    }
    let well_formed = facts
        .identify_served_ids
        .iter()
        .all(|id| id.as_deref().is_some_and(|profile| !profile.is_empty()));
    if !well_formed {
        return TicketVerdict::GatewayServes;
    }
    let endpoint_served = facts
        .identify_served_ids
        .iter()
        .any(|id| id.as_deref() == Some(facts.endpoint_profile_id.as_str()));
    let home_served = facts
        .identify_served_ids
        .iter()
        .any(|id| id.as_deref() == Some(facts.requested_home.as_str()));
    if endpoint_served && !home_served {
        TicketVerdict::GatewayLacks
    } else {
        TicketVerdict::GatewayServes
    }
}

/// `missing_owner_state`: an unvalidatable lock is `inaccessible`; a live reservation is
/// `starting`; otherwise `absent`.
fn missing_owner_verdict(facts: &TicketFacts) -> TicketVerdict {
    if !facts.lock_private_ok {
        TicketVerdict::Inaccessible
    } else if facts.lock_active {
        TicketVerdict::Starting
    } else {
        TicketVerdict::Absent
    }
}
