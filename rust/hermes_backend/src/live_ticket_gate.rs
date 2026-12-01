// Live one-use ticket gate for the native gateway's WS upgrade.
//
// This is the missing half of the control-socket mint path: `live_control_socket`
// mints a grant into its bounded `TicketStore`, and this module redeems exactly
// that grant when a stock client upgrades `/api/ws`. The stock client carries the
// grant in the `hermes-gateway-ticket.<ticket>` Sec-WebSocket-Protocol token (or,
// for URL-dialing clients, in `?ticket=`), so no URL/environment seam is needed.
//
// Everything is injected: the `Arc<TicketStore>` is the SAME store the control
// listener mints into, the served-profile roster is the caller's already-bound
// profile scope, and the clock is a caller-supplied fact. This module never
// reads an env var, a home path, argv, a process table, a clock, or a socket.
// Under multiplexing the caller must bind the owning profile scope before it
// collects the roster (gateway/AGENTS.md § Profile scope).
//
// Ticket values are never echoed: every refusal is a payload-free enum whose
// strings come from a closed vocabulary, and no log/error path sees the ticket.
//
// INERT until the host adds `pub mod live_ticket_gate;` to lib.rs and wires the
// gate into the upgrade path (see the report accompanying this file).

#![deny(warnings)]

// Shared with the mint side. The gate must never construct its own store: a
// private store would make every control-socket grant unknown here.
use std::sync::Arc;

use crate::gateway_attach::GATEWAY_WS_TICKET_PREFIX;
use crate::gateway_control::ControlFacts;
use crate::gateway_tickets::{TicketFacts, TicketMatchKind, TicketScope};
use crate::gateway_transport::UpgradeReject;
use crate::live_control_socket::{TicketStore, TicketStoreError};

// --------------------------------------------------------------------------- #
// Refusal vocabulary (no payload can carry a ticket value)
// --------------------------------------------------------------------------- #

// Every way admission can fail closed. All variants are payload-free so a
// ticket string can never ride along in a refusal, a log line or a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketRefusal {
    // No ticket token was offered in the subprotocol or the query string.
    Missing,
    // The offered ticket shape was ambiguous or empty (e.g. two ticket tokens).
    Malformed,
    // The store has no such entry.
    Unknown,
    // The entry was already redeemed; replays are refused by the store's
    // bounded consumed set even after the entry has been removed.
    Consumed,
    // The grant outlived its TTL.
    Expired,
    // The requested profile does not match the grant's binding. The store
    // reports purpose mismatches through the same binding verdict.
    WrongProfile,
    // The grant's scope is not the scope this listener expects.
    Scope,
    // The requested profile is not in this listener's bound roster.
    Unbound,
    // The store itself was unavailable; fail closed, never fall back.
    StoreUnavailable,
}

impl TicketRefusal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Missing => "missing_ticket",
            Self::Malformed => "malformed_ticket",
            Self::Unknown => "unknown_ticket",
            Self::Consumed => "consumed_ticket",
            Self::Expired => "expired_ticket",
            Self::WrongProfile => "wrong_profile",
            Self::Scope => "wrong_scope",
            Self::Unbound => "unbound_profile",
            Self::StoreUnavailable => "store_unavailable",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::Missing => "refused: no session ticket presented",
            Self::Malformed => "refused: ambiguous session ticket",
            Self::Unknown => "refused: unknown session ticket",
            Self::Consumed => "refused: session ticket already redeemed",
            Self::Expired => "refused: session ticket expired",
            Self::WrongProfile => "refused: session ticket profile mismatch",
            Self::Scope => "refused: session ticket scope mismatch",
            Self::Unbound => "refused: profile is not bound to this listener",
            Self::StoreUnavailable => "refused: ticket store unavailable",
        }
    }
}

impl std::fmt::Display for TicketRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for TicketRefusal {}

// --------------------------------------------------------------------------- #
// Admission outcome
// --------------------------------------------------------------------------- #

// The one outcome of a ticket check. A successful admission carries only the
// bound profile and the enforced scope -- never the ticket itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketAdmission {
    Admit { profile: String, scope: TicketScope },
    Refused(TicketRefusal),
}

impl TicketAdmission {
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admit { .. })
    }

    pub fn profile(&self) -> Option<&str> {
        match self {
            Self::Admit { profile, .. } => Some(profile.as_str()),
            Self::Refused(_) => None,
        }
    }

    pub fn scope(&self) -> Option<TicketScope> {
        match self {
            Self::Admit { scope, .. } => Some(*scope),
            Self::Refused(_) => None,
        }
    }

    pub fn refusal(&self) -> Option<TicketRefusal> {
        match self {
            Self::Admit { .. } => None,
            Self::Refused(refusal) => Some(*refusal),
        }
    }
}

// Optional wiring helper: turn a refusal into the existing typed upgrade
// rejection so the upgrade path never has to build a response from a ticket
// string. A host that adds a dedicated `UpgradeReject::TicketDenied` variant
// should prefer it; the fallback below is already credential-free.
pub fn upgrade_reject(refusal: TicketRefusal) -> UpgradeReject {
    match refusal {
        TicketRefusal::Missing => UpgradeReject::MissingTicket,
        _ => UpgradeReject::InvalidHeader("sec-websocket-protocol"),
    }
}

// --------------------------------------------------------------------------- #
// The gate
// --------------------------------------------------------------------------- #

// Redeems control-socket grants at the WS upgrade boundary.
//
// Injected facts, all owned by the caller:
// - `store`: the shared bounded store the control listener mints into;
// - `served_profiles`: the bound profile roster for this listener;
// - `expected_scope`: the scope this listener admits (host for the stock
//   interactive socket, profile for a single-profile listener);
// - `expected_purpose`: the purpose this endpoint accepts (interactive for
//   the native WS upgrade);
// - `now`: the caller's monotonic/wall clock, on the same basis the control
//   listener used when it minted the grant.
pub struct TicketGate {
    store: Arc<TicketStore>,
    served_profiles: Vec<String>,
    expected_scope: TicketScope,
    expected_purpose: String,
    now: f64,
}

impl TicketGate {
    pub fn new(
        store: Arc<TicketStore>,
        served_profiles: Vec<String>,
        expected_scope: TicketScope,
        expected_purpose: impl Into<String>,
        now: f64,
    ) -> Self {
        Self {
            store,
            served_profiles,
            expected_scope,
            expected_purpose: expected_purpose.into(),
            now,
        }
    }

    pub fn store(&self) -> &Arc<TicketStore> {
        &self.store
    }

    pub fn served_profiles(&self) -> &[String] {
        &self.served_profiles
    }

    pub fn expected_scope(&self) -> TicketScope {
        self.expected_scope
    }

    pub fn expected_purpose(&self) -> &str {
        &self.expected_purpose
    }

    pub fn now(&self) -> f64 {
        self.now
    }

    // Derive a gate with a different injected clock fact (the caller owns the
    // clock, so this never reads one).
    pub fn with_now(&self, now: f64) -> Self {
        Self {
            store: Arc::clone(&self.store),
            served_profiles: self.served_profiles.clone(),
            expected_scope: self.expected_scope,
            expected_purpose: self.expected_purpose.clone(),
            now,
        }
    }

    // Redeem one offered ticket. The ticket comes from the
    // `hermes-gateway-ticket.` subprotocol token, or from `?ticket=`; an
    // ambiguous offer fails closed. A replay is refused by the store's
    // consumed set -- there is no second redemption path.
    pub fn admit(
        &self,
        subprotocol: Option<&str>,
        query_ticket: Option<&str>,
        requested_profile: Option<&str>,
    ) -> TicketAdmission {
        let ticket = match offered_ticket(subprotocol, query_ticket) {
            Ok(ticket) => ticket,
            Err(refusal) => return TicketAdmission::Refused(refusal),
        };
        let Some(ticket) = ticket else {
            return TicketAdmission::Refused(TicketRefusal::Missing);
        };
        // An explicit but unbound name is never downgraded to the launch
        // profile. Refuse before redeeming so the grant is not spent.
        if let Some(profile) = requested_profile {
            if profile.is_empty() || !self.served_profiles.iter().any(|served| served == profile) {
                return TicketAdmission::Refused(TicketRefusal::Unbound);
            }
        }
        let grant = match self.store.redeem(
            ticket,
            requested_profile,
            &self.expected_purpose,
            Some(scope_label(self.expected_scope)),
            &self.served_profiles,
            self.now,
        ) {
            Ok(grant) => grant,
            Err(code) => {
                return TicketAdmission::Refused(refusal_for(code));
            }
        };
        TicketAdmission::Admit {
            profile: grant.profile_id,
            scope: self.expected_scope,
        }
    }
}

fn scope_label(scope: TicketScope) -> &'static str {
    match scope {
        TicketScope::Profile => "profile",
        TicketScope::Host => "host",
        TicketScope::Invalid => "invalid",
    }
}

fn refusal_for(code: TicketStoreError) -> TicketRefusal {
    match code {
        TicketStoreError::InvalidTicket => TicketRefusal::Unknown,
        TicketStoreError::ReplayRejected => TicketRefusal::Consumed,
        TicketStoreError::ExpiredTicket => TicketRefusal::Expired,
        // The store reports both a profile and a purpose mismatch with the
        // single BindingRejected verdict; a bound requested profile makes the
        // binding refusal a wrong-profile refusal here.
        TicketStoreError::BindingRejected => TicketRefusal::WrongProfile,
        TicketStoreError::WrongFamily => TicketRefusal::Scope,
        TicketStoreError::StoreUnavailable | TicketStoreError::CapacityExhausted => {
            TicketRefusal::StoreUnavailable
        }
    }
}

// Pick the single offered ticket. The canonical protocol token is ignored;
// any token carrying the ticket prefix is a credential. Two ticket tokens,
// an empty token, or two different values across token and query fail closed.
fn offered_ticket<'a>(
    subprotocol: Option<&'a str>,
    query_ticket: Option<&'a str>,
) -> Result<Option<&'a str>, TicketRefusal> {
    let mut from_protocol: Option<&'a str> = None;
    if let Some(raw) = subprotocol {
        for token in raw.split(',') {
            let token = token.trim();
            if let Some(ticket) = token.strip_prefix(GATEWAY_WS_TICKET_PREFIX) {
                if ticket.is_empty() || from_protocol.is_some() {
                    return Err(TicketRefusal::Malformed);
                }
                from_protocol = Some(ticket);
            }
        }
    }
    let from_query = query_ticket
        .map(str::trim)
        .filter(|ticket| !ticket.is_empty())
        .map(|ticket| {
            ticket
                .strip_prefix(GATEWAY_WS_TICKET_PREFIX)
                .unwrap_or(ticket)
        });
    match (from_protocol, from_query) {
        (Some(protocol), Some(query)) if protocol != query => Err(TicketRefusal::Malformed),
        (Some(protocol), _) => Ok(Some(protocol)),
        (_, Some(query)) => Ok(Some(query)),
        (None, None) => Ok(None),
    }
}

// --------------------------------------------------------------------------- #
// Mint-seam helper
// --------------------------------------------------------------------------- #

// Translate the `session-ticket` control verb's facts into the store's mint
// API. `TicketFacts::default()` selects `Redeem`; a mint MUST be explicit or
// the grant check silently becomes a redemption check. This helper sets
// `TicketMatchKind::Mint` itself, and the store sets it again before the pure
// matcher runs.
pub fn mint_request_facts(facts: &ControlFacts) -> TicketFacts {
    let mut mint_facts = TicketFacts {
        served_profiles: facts.ticket_served_profiles.clone(),
        mint_profile_id: facts.ticket_profile_id.clone(),
        mint_purpose: facts.ticket_purpose.clone(),
        mint_subject_present: !facts.ticket_subject.is_empty(),
        mint_scope: control_scope(facts),
        mint_capacity_available: facts.ticket_capacity_available,
        ..TicketFacts::default()
    };
    // Explicit: `TicketFacts::default()` is Redeem. Never rely on the default.
    mint_facts.match_kind = TicketMatchKind::Mint;
    mint_facts
}

// Mint one control-socket grant into the shared store. Returns the store's
// typed refusal; the ticket string is supplied by the control listener and is
// never logged or embedded in an error.
pub fn mint_request(
    store: &TicketStore,
    ticket: &str,
    facts: &ControlFacts,
    now: f64,
) -> Result<(), TicketStoreError> {
    store.mint(ticket, &mint_request_facts(facts), now)
}

// The control verb's scope spelling: omitted means `profile`, an unknown
// spelling is `Invalid` and is rejected by the pure mint matcher.
pub fn control_scope(facts: &ControlFacts) -> TicketScope {
    let name = if facts.ticket_scope_present {
        facts.ticket_scope.as_str()
    } else if facts.ticket_scope.is_empty() {
        "profile"
    } else {
        facts.ticket_scope.as_str()
    };
    match name {
        "profile" => TicketScope::Profile,
        "host" => TicketScope::Host,
        _ => TicketScope::Invalid,
    }
}

// --------------------------------------------------------------------------- #
// Unit tests (no socket, no clock read: all facts are injected)
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    const TICKET: &str = "hgt-test-9f8e7d6c5b4a3210";

    fn control_facts() -> ControlFacts {
        ControlFacts {
            ticket_served_profiles: vec![
                "default".to_string(),
                "alice".to_string(),
                "bob".to_string(),
            ],
            ticket_profile_id: "alice".to_string(),
            ticket_purpose: "interactive".to_string(),
            ticket_subject: "uid:501".to_string(),
            ticket_scope: "host".to_string(),
            ticket_scope_present: true,
            ticket_capacity_available: true,
            ..ControlFacts::default()
        }
    }

    fn fixture() -> (Arc<TicketStore>, TicketGate) {
        let store = Arc::new(TicketStore::new(8));
        mint_request(&store, TICKET, &control_facts(), 1000.0).expect("mint succeeds");
        let gate = TicketGate::new(
            Arc::clone(&store),
            vec![
                "default".to_string(),
                "alice".to_string(),
                "bob".to_string(),
            ],
            TicketScope::Host,
            "interactive",
            1001.0,
        );
        (store, gate)
    }

    fn ticket_protocol(ticket: &str) -> String {
        format!("hermes-gateway-v1, hermes-gateway-ticket.{ticket}")
    }

    #[test]
    fn valid_one_use_admission() {
        let (store, gate) = fixture();
        assert_eq!(store.len(), 1);
        let admission = gate.admit(Some(&ticket_protocol(TICKET)), None, None);
        assert_eq!(
            admission,
            TicketAdmission::Admit {
                profile: "alice".to_string(),
                scope: TicketScope::Host,
            }
        );
        assert_eq!(admission.profile(), Some("alice"));
        assert_eq!(admission.scope(), Some(TicketScope::Host));
        assert!(admission.is_admitted());
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn replay_is_rejected() {
        let (store, gate) = fixture();
        let protocol = ticket_protocol(TICKET);
        assert!(gate.admit(Some(&protocol), None, None).is_admitted());
        let replay = gate.admit(Some(&protocol), None, None);
        assert_eq!(replay, TicketAdmission::Refused(TicketRefusal::Consumed));
        assert_eq!(replay.refusal(), Some(TicketRefusal::Consumed));
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn wrong_profile_is_refused_without_spending_the_grant() {
        let (store, gate) = fixture();
        let admission = gate.admit(Some(&ticket_protocol(TICKET)), None, Some("bob"));
        assert_eq!(
            admission,
            TicketAdmission::Refused(TicketRefusal::WrongProfile)
        );
        assert_eq!(store.len(), 1);
        // The unspent grant is still redeemable for its own profile.
        assert!(gate.admit(None, Some(TICKET), None).is_admitted());
    }

    #[test]
    fn unknown_ticket_is_refused() {
        let (store, gate) = fixture();
        let admission = gate.admit(None, Some("hgt-never-minted"), None);
        assert_eq!(admission, TicketAdmission::Refused(TicketRefusal::Unknown));
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn no_ticket_is_refused() {
        let (_, gate) = fixture();
        assert_eq!(
            gate.admit(None, None, None),
            TicketAdmission::Refused(TicketRefusal::Missing)
        );
        assert_eq!(
            gate.admit(Some("hermes-gateway-v1"), Some(""), None),
            TicketAdmission::Refused(TicketRefusal::Missing)
        );
    }

    #[test]
    fn prefix_handling_is_unambiguous() {
        let (store, gate) = fixture();
        // Each offer uses a distinct grant: a redeemed ticket stays consumed
        // even if the same string were minted again.
        let bare = "hgt-prefix-bare";
        let listed = "hgt-prefix-listed";
        let plain_query = "hgt-prefix-query";
        let prefixed_query = "hgt-prefix-prefixed-query";
        let ambiguous = "hgt-prefix-ambiguous";
        for ticket in [bare, listed, plain_query, prefixed_query, ambiguous] {
            mint_request(&store, ticket, &control_facts(), 1000.0).expect("mint succeeds");
        }

        assert!(
            gate.admit(Some(&format!("hermes-gateway-ticket.{bare}")), None, None,)
                .is_admitted()
        );
        assert!(
            gate.admit(Some(&ticket_protocol(listed)), None, None)
                .is_admitted()
        );
        assert!(gate.admit(None, Some(plain_query), None).is_admitted());
        assert!(
            gate.admit(
                None,
                Some(&format!("hermes-gateway-ticket.{prefixed_query}")),
                None,
            )
            .is_admitted()
        );

        assert_eq!(
            gate.admit(
                Some(&format!(
                    "hermes-gateway-v1, hermes-gateway-ticket.{ambiguous}, hermes-gateway-ticket.other"
                )),
                None,
                None,
            ),
            TicketAdmission::Refused(TicketRefusal::Malformed)
        );
        assert!(
            gate.admit(None, Some(ambiguous), None).is_admitted(),
            "the ambiguous offer must not have spent the separate query grant"
        );
    }

    #[test]
    fn scope_and_unbound_roster_fail_closed() {
        let (store, gate) = fixture();
        let profile_gate = TicketGate::new(
            Arc::clone(&store),
            gate.served_profiles().to_vec(),
            TicketScope::Profile,
            "interactive",
            1001.0,
        );
        assert_eq!(
            profile_gate.admit(Some(&ticket_protocol(TICKET)), None, None),
            TicketAdmission::Refused(TicketRefusal::Scope)
        );
        assert_eq!(
            gate.admit(Some(&ticket_protocol(TICKET)), None, Some("ghost")),
            TicketAdmission::Refused(TicketRefusal::Unbound)
        );
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn expiry_and_purpose_are_enforced() {
        let (store, gate) = fixture();
        let late = gate.with_now(2000.0);
        assert_eq!(
            late.admit(Some(&ticket_protocol(TICKET)), None, None),
            TicketAdmission::Refused(TicketRefusal::Expired)
        );
        let other_purpose = TicketGate::new(
            Arc::clone(&store),
            gate.served_profiles().to_vec(),
            TicketScope::Host,
            "native-http",
            1001.0,
        );
        assert_eq!(
            other_purpose.admit(Some(&ticket_protocol(TICKET)), None, None),
            TicketAdmission::Refused(TicketRefusal::WrongProfile)
        );
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn mint_request_selects_the_mint_match_kind() {
        let facts = control_facts();
        assert_eq!(mint_request_facts(&facts).match_kind, TicketMatchKind::Mint);
        assert_eq!(control_scope(&facts), TicketScope::Host);
        let mut profile_scope = facts.clone();
        profile_scope.ticket_scope_present = false;
        profile_scope.ticket_scope.clear();
        assert_eq!(control_scope(&profile_scope), TicketScope::Profile);
        let store = TicketStore::new(4);
        assert!(mint_request(&store, "hgt-minted", &facts, 10.0).is_ok());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn no_ticket_value_appears_in_any_error_or_outcome() {
        let (store, gate) = fixture();
        let protocol = ticket_protocol(TICKET);
        assert!(gate.admit(Some(&protocol), None, None).is_admitted());
        let refusals = [
            TicketRefusal::Missing,
            TicketRefusal::Malformed,
            TicketRefusal::Unknown,
            TicketRefusal::Consumed,
            TicketRefusal::Expired,
            TicketRefusal::WrongProfile,
            TicketRefusal::Scope,
            TicketRefusal::Unbound,
            TicketRefusal::StoreUnavailable,
        ];
        for refusal in refusals {
            assert!(!format!("{refusal:?}").contains(TICKET));
            assert!(!refusal.to_string().contains(TICKET));
            assert!(!refusal.message().contains(TICKET));
            assert!(!refusal.as_str().contains(TICKET));
            let outcome = TicketAdmission::Refused(refusal);
            assert!(!format!("{outcome:?}").contains(TICKET));
            assert!(!upgrade_reject(refusal).message().contains(TICKET));
        }
        let replay = gate.admit(Some(&protocol), None, None);
        assert!(!format!("{replay:?}").contains(TICKET));
        assert_eq!(store.len(), 0);
    }
}
