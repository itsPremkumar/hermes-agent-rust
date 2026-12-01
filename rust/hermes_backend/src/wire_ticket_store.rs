// Shared one-use ticket store for the Rust native gateway.
//
// This module fixes the ticket-store sharing problem. `live_control_socket::ControlState`
// constructs a PRIVATE `TicketStore`, while `wire_gateway_bindings::build_ticket_gate` builds
// a `live_ticket_gate::TicketGate` from an injected `Arc<TicketStore>`. If those are two
// different stores, every grant minted by the `session-ticket` control verb is unknown at
// the `/api/ws` upgrade and the gate fails closed for legitimate clients. This module owns
// exactly ONE `Arc<TicketStore>` and exposes it so the same store is used on both paths.
//
// Everything is injected: the `Arc<TicketStore>`, the served-profile roster, the expected
// scope/purpose and the clock all come from the caller. Nothing here reads an env var, a
// home path, argv, a process table, a clock or a socket. Under multiplexing the caller binds
// the owning profile scope before collecting the roster (gateway/AGENTS.md § Profile scope).
//
// Ticket values are never echoed. `mint` returns a payload-free `TicketStoreError`;
// `redeem_for_upgrade` returns `live_ticket_gate::TicketAdmission` (a bound profile on
// success, a payload-free `TicketRefusal` on refusal). No log or error path sees a ticket.
//
// INERT until the host adds `pub mod wire_ticket_store;` to lib.rs, edits `ControlState` /
// `ControlListener::bind` to accept the injected Arc, and passes the same Arc to the WS gate
// (see the report accompanying this file for the exact minimal parent edit).

#![deny(warnings)]

use std::sync::Arc;

use crate::gateway_control::ControlFacts;
use crate::gateway_tickets::{TicketFacts, TicketMatchKind, TicketScope};
use crate::live_control_socket::{DEFAULT_MAX_ENTRIES, TicketStore, TicketStoreError};
use crate::live_ticket_gate::{TicketAdmission, TicketGate, control_scope};

// --------------------------------------------------------------------------- #
// The shared store
// --------------------------------------------------------------------------- #

// One bounded, one-use `TicketStore` wrapped in an `Arc` so the control listener (mint) and
// the WS gate (redeem) share the SAME entry set and the SAME bounded consumed set. A replay
// is refused by that consumed set even after the entry has been removed -- there is no
// second redemption path and no way to silently fall back to a fresh store.
pub struct SharedTicketStore {
    inner: Arc<TicketStore>,
}

impl SharedTicketStore {
    // The default bound, matching `ControlState::new` / `TicketStore::default`.
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_MAX_ENTRIES)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Arc::new(TicketStore::new(capacity)),
        }
    }

    // Adopt an Arc the host already created, so control and WS wiring can share it even if
    // the Arc was built elsewhere. This never constructs a second store.
    pub fn from_arc(inner: Arc<TicketStore>) -> Self {
        Self { inner }
    }

    // The injected Arc accessor. Pass the returned Arc to BOTH
    // `ControlState::with_store(facts, control, arc)` (parent-owned edit) and
    // `wire_gateway_bindings::build_ticket_gate(arc, ...)`. Cloning the Arc keeps the store.
    pub fn arc(&self) -> Arc<TicketStore> {
        Arc::clone(&self.inner)
    }

    // Borrowing accessor for callers that only need to read the store (`len`, `is_empty`).
    pub fn store(&self) -> &Arc<TicketStore> {
        &self.inner
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    // Mint one control-socket grant into the shared store. `facts` are the injected
    // `ControlFacts` the control listener already holds. The mint binding facts select
    // `TicketMatchKind::Mint` explicitly: `TicketFacts::default()` is `Redeem`, so relying
    // on the default would silently turn a grant into a redemption check. The ticket value
    // is never logged or embedded in the returned error.
    pub fn mint(
        &self,
        ticket: &str,
        facts: &ControlFacts,
        now: f64,
    ) -> Result<(), TicketStoreError> {
        self.inner.mint(ticket, &mint_facts_from_control(facts), now)
    }

    // Build a `TicketGate` that redeems from THIS store. The caller supplies the bound
    // roster, expected scope/purpose and injected clock; the store is always the shared Arc.
    pub fn ticket_gate(
        &self,
        served_profiles: Vec<String>,
        expected_scope: TicketScope,
        expected_purpose: impl Into<String>,
        now: f64,
    ) -> TicketGate {
        TicketGate::new(
            Arc::clone(&self.inner),
            served_profiles,
            expected_scope,
            expected_purpose,
            now,
        )
    }

    // Redeem one ticket at the WS upgrade and return the SAME `TicketAdmission` shape as
    // `live_ticket_gate`. Delegating to `TicketGate::admit` reuses its exact refusal
    // vocabulary, unambiguous `hermes-gateway-ticket.` prefix handling, unbound-profile
    // check (which does not spend the grant) and one-use consumed set. Unknown, consumed,
    // expired, wrong-profile and wrong-scope offers all fail closed with no ticket echo.
    pub fn redeem_for_upgrade(
        &self,
        subprotocol: Option<&str>,
        query_ticket: Option<&str>,
        requested_profile: Option<&str>,
        served_profiles: &[String],
        expected_scope: TicketScope,
        expected_purpose: &str,
        now: f64,
    ) -> TicketAdmission {
        let gate = self.ticket_gate(
            served_profiles.to_vec(),
            expected_scope,
            expected_purpose,
            now,
        );
        gate.admit(subprotocol, query_ticket, requested_profile)
    }

    // ControlState-compatible seeding helper. The parent builds `ControlState` from injected
    // `ControlFacts`; pass those SAME facts here to obtain the one store the listener must
    // mint into. The returned Arc is what the parent-owned `ControlState::with_store` and
    // `build_ticket_gate` both take, so control and WS share it. No ticket is minted at seed
    // time -- the `session-ticket` verb mints through `mint()` above. `facts` is deliberately
    // accepted so the seam is explicit: no roster, home, clock or profile identity is inferred
    // here, and the store itself is roster-free (binding checks receive the roster per call).
    // The parent MUST change `ControlListener::bind` to accept this Arc (it currently makes
    // a private `TicketStore` in `ControlState::with_capacity`); this module cannot edit it.
    pub fn seed_store_for_control(_facts: &ControlFacts, capacity: usize) -> SharedTicketStore {
        SharedTicketStore::with_capacity(capacity)
    }
}

impl Default for SharedTicketStore {
    fn default() -> Self {
        Self::new()
    }
}

// Translate injected `ControlFacts` into the store's mint binding facts. A mint MUST select
// `TicketMatchKind::Mint` explicitly: `TicketFacts::default()` selects `Redeem`, and the
// store also re-selects `Mint` before running the pure matcher. `control_scope` mirrors the
// control verb's spelling (omitted => `profile`, unknown => `Invalid`, rejected by the core).
// This is the ControlState-compatible seeding function used by `SharedTicketStore::mint`.
pub fn mint_facts_from_control(facts: &ControlFacts) -> TicketFacts {
    TicketFacts {
        match_kind: TicketMatchKind::Mint,
        served_profiles: facts.ticket_served_profiles.clone(),
        mint_profile_id: facts.ticket_profile_id.clone(),
        mint_purpose: facts.ticket_purpose.clone(),
        mint_subject_present: !facts.ticket_subject.is_empty(),
        mint_scope: control_scope(facts),
        mint_capacity_available: facts.ticket_capacity_available,
        ..TicketFacts::default()
    }
}

// --------------------------------------------------------------------------- #
// Unit tests (all inputs injected; no socket, clock read or env/home access)
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    use crate::gateway_attach::GATEWAY_WS_TICKET_PREFIX;
    use crate::live_ticket_gate::TicketRefusal;

    const TICKET: &str = "hgt-shared-store-9f8e7d6c5b4a3210";

    fn control_facts(profile: &str) -> ControlFacts {
        ControlFacts {
            ticket_served_profiles: vec!["alice".to_string(), "bob".to_string()],
            ticket_profile_id: profile.to_string(),
            ticket_purpose: "interactive".to_string(),
            ticket_subject: "uid:501".to_string(),
            ticket_scope: "host".to_string(),
            ticket_scope_present: true,
            ticket_capacity_available: true,
            ..ControlFacts::default()
        }
    }

    fn served() -> Vec<String> {
        vec!["alice".to_string(), "bob".to_string()]
    }

    fn protocol(ticket: &str) -> String {
        format!("hermes-gateway-v1, {GATEWAY_WS_TICKET_PREFIX}{ticket}")
    }

    fn redeem(
        store: &SharedTicketStore,
        subprotocol: Option<&str>,
        query_ticket: Option<&str>,
        profile: Option<&str>,
    ) -> TicketAdmission {
        store.redeem_for_upgrade(
            subprotocol,
            query_ticket,
            profile,
            &served(),
            TicketScope::Host,
            "interactive",
            1001.0,
        )
    }

    // 1. A minted grant is redeemed exactly once through the shared store.
    #[test]
    fn mint_then_redeem_is_one_use() {
        let store = SharedTicketStore::new();
        store
            .mint(TICKET, &control_facts("alice"), 1000.0)
            .expect("mint succeeds");
        assert_eq!(store.len(), 1);
        assert!(!store.is_empty());

        let admission = redeem(&store, Some(&protocol(TICKET)), None, None);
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

    // 2. A replay is refused by the shared consumed set, even after the entry is gone.
    #[test]
    fn replay_is_refused() {
        let store = SharedTicketStore::new();
        store
            .mint(TICKET, &control_facts("alice"), 1000.0)
            .expect("mint succeeds");
        let proto = protocol(TICKET);
        assert!(redeem(&store, Some(&proto), None, None).is_admitted());
        let replay = redeem(&store, Some(&proto), None, None);
        assert_eq!(
            replay,
            TicketAdmission::Refused(TicketRefusal::Consumed)
        );
        assert_eq!(replay.refusal(), Some(TicketRefusal::Consumed));
        assert_eq!(store.len(), 0);
    }

    // 3. Two gates built from the SAME injected Arc share one store: a grant minted once is
    // redeemable by either gate, and a redemption by one is visible to the other.
    #[test]
    fn two_gates_share_the_one_store() {
        let shared = SharedTicketStore::new();
        let arc = shared.arc();
        let gate_a = TicketGate::new(
            Arc::clone(&arc),
            served(),
            TicketScope::Host,
            "interactive",
            1001.0,
        );
        let gate_b = TicketGate::new(
            Arc::clone(&arc),
            served(),
            TicketScope::Host,
            "interactive",
            1001.0,
        );

        // A grant minted through the wrapper lives in the Arc both gates hold.
        shared
            .mint(TICKET, &control_facts("alice"), 1000.0)
            .expect("mint succeeds");
        assert_eq!(arc.len(), 1);
        let proto = protocol(TICKET);
        assert!(gate_a.admit(Some(&proto), None, None).is_admitted());

        // The second gate sees the consumed set: the same ticket is a replay there too.
        assert_eq!(
            gate_b.admit(Some(&proto), None, None),
            TicketAdmission::Refused(TicketRefusal::Consumed)
        );

        // A fresh grant minted after both gates exist is redeemable via the other gate.
        let second = "hgt-shared-store-second";
        shared
            .mint(second, &control_facts("bob"), 1000.0)
            .expect("mint succeeds");
        assert_eq!(gate_b.admit(None, Some(second), None).profile(), Some("bob"));
        assert_eq!(shared.len(), 0);
    }

    // 4. A wrong profile is refused without spending the grant; an unbound name is refused
    // before redemption; an unknown ticket is refused with the entry left intact.
    #[test]
    fn wrong_profile_and_unknown_ticket_fail_closed() {
        let store = SharedTicketStore::new();
        store
            .mint(TICKET, &control_facts("alice"), 1000.0)
            .expect("mint succeeds");

        assert_eq!(
            redeem(&store, Some(&protocol(TICKET)), None, Some("bob")),
            TicketAdmission::Refused(TicketRefusal::WrongProfile)
        );
        assert_eq!(
            redeem(&store, Some(&protocol(TICKET)), None, Some("ghost")),
            TicketAdmission::Refused(TicketRefusal::Unbound)
        );
        assert_eq!(store.len(), 1, "refusals must not spend the grant");

        // The unspent grant is still redeemable for its own profile.
        assert!(redeem(&store, None, Some(TICKET), None).is_admitted());
        assert_eq!(store.len(), 0);
    }

    // 5. No presented ticket value, secret-shaped or otherwise, appears in any refusal or
    // mint error, and the seeding helper selects the Mint match kind explicitly.
    #[test]
    fn no_secret_value_appears_and_seeding_selects_mint() {
        let facts = control_facts("alice");
        let mint_facts = mint_facts_from_control(&facts);
        assert_eq!(mint_facts.match_kind, TicketMatchKind::Mint);

        let store = SharedTicketStore::seed_store_for_control(&facts, 4);
        assert!(store.is_empty());
        store.mint(TICKET, &facts, 1000.0).expect("mint succeeds");

        let secret = "sk-LIVE-SHARED-STORE-SECRET";
        let refusal = redeem(&store, None, Some(secret), None);
        assert_eq!(refusal, TicketAdmission::Refused(TicketRefusal::Unknown));
        let code = refusal.refusal().expect("refusal");
        let rendered = format!(
            "{refusal:?} {code:?} {} {} {}",
            code.as_str(),
            code.message(),
            code
        );
        assert!(!rendered.contains(secret));
        assert!(!rendered.contains(TICKET));

        // A mint refused for a bad binding is also payload-free.
        let bad = control_facts("ghost");
        let err = store.mint("hgt-shared-store-bad", &bad, 1000.0).unwrap_err();
        assert!(!format!("{err:?} {err}").contains("hgt-shared-store-bad"));
        assert_eq!(store.len(), 1);
    }
}
