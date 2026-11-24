//! Pure session init/resume decisions over injected facts.
//!
//! `agent/agent_init_session.py` has exactly four real defs (found by grep, no invented helpers):
//! `_publish_session_id` (:8-24), `writer_interface` (:27-31), `stand_in_interface` (:34-43) and
//! `agent_interface` (:46-48). Their branch order and literals are ported here. Every fact is
//! injected — no filesystem, environment, clock, config, plugin, network, agent or LLM read.
//! Source citations and the exact Python functions executed are in
//! `migration/gen_agent_init_session_fixtures.py`.
//!
//! # What is ported (with source citations)
//!
//! * [`writer_interface`] — the real `store is not None and persistence is not None and not
//!   persistence.read_only` guard (:27-31). The persistence object is represented by an injected
//!   opaque handle label; `None` means the object was `None`.
//! * [`stand_in_interface`] — the real `sys.modules.get("hermes_state")` / `isinstance` / read-only
//!   guards and the `_store` return (:34-43); every impure read is an injected fact.
//! * [`agent_interface`] — the real composition `writer_interface(getattr(agent, "persistence",
//!   None), getattr(agent, "_session_db", None))` (:46-48).
//! * [`publish_route`] — the decision core of `_publish_session_id` (:8-24): a ContextVar bridge
//!   first, then the legacy `HERMES_SESSION_ID` env fallback, suppressed for a delegated child.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! `_publish_session_id` writes a real ContextVar and `os.environ`; `stand_in_interface` imports a
//! real module from `sys.modules` and performs a real `isinstance` check. Rust replays only their
//! *decision cores* from injected booleans/handle labels — no ContextVar, environment write or
//! module import happens here. The session id value is always the injected
//! [`SessionInitFacts::session_id`], so the verdict records the route rather than duplicating the
//! value. The handles are opaque labels, not live persistence/store objects.

use serde_json::Value;

/// The real route `_publish_session_id` takes (:8-24), as a JSON string for fixture replay.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub enum PublishRoute {
    /// `set_current_session_id(session_id)` succeeded (ContextVar bridge).
    #[serde(rename = "contextvar")]
    ContextVar,
    /// Bridge failed, caller is not a delegated child: `os.environ["HERMES_SESSION_ID"]` is set.
    #[serde(rename = "env_fallback")]
    EnvFallback,
    /// Bridge failed and `is_delegated_child_context()` returned true: publish nothing.
    #[serde(rename = "none")]
    None,
}

/// Every read the four helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInitFacts {
    /// The `session_id` argument of `_publish_session_id` (:8).
    pub session_id: String,
    /// Whether `from gateway.session_context import set_current_session_id` and the call succeed
    /// (:14-16). `false` sends the helper into its `except` branch.
    pub contextvar_bridge_ok: bool,
    /// Whether `is_delegated_child_context()` can be imported and called (:18-20). When `false`,
    /// the inner `except` sets `delegated_child = False`.
    pub delegation_check_ok: bool,
    /// The result of `is_delegated_child_context()` when `delegation_check_ok` (:20).
    pub delegated_child: bool,
    /// Opaque label of the `persistence` argument of `writer_interface` (:27); `None` means the
    /// argument was `None`.
    pub persistence_handle: Option<String>,
    /// `persistence.read_only` (:31).
    pub persistence_read_only: bool,
    /// Whether the `store` argument of `writer_interface` is not `None` (:31).
    pub store_present: bool,
    /// Whether `sys.modules.get("hermes_state")` returned a module (:40).
    pub hermes_state_imported: bool,
    /// Whether `isinstance(session_db, stand_in._SessionDB)` (:41).
    pub session_db_is_session_db: bool,
    /// `session_db.read_only` (:41).
    pub session_db_read_only: bool,
    /// Opaque label of `session_db._store` (:43); `None` means the handle was `None`.
    pub session_db_store_handle: Option<String>,
    /// Opaque label of `getattr(agent, "persistence", None)` (:48).
    pub agent_persistence_handle: Option<String>,
    /// `agent.persistence.read_only` as consumed by `writer_interface` (:31).
    pub agent_persistence_read_only: bool,
    /// Whether `getattr(agent, "_session_db", None)` is not `None` (:48).
    pub agent_session_db_present: bool,
}

impl SessionInitFacts {
    /// Parse a fixture row's `facts` object. Missing/wrong-typed keys take literal defaults; no
    /// panicking parse is used on a production path. Opaque handle labels keep empty strings
    /// (`Some("")`) because an empty-labelled handle is still a non-`None` Python object.
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| matches!(value.get(key), Some(Value::Bool(b)) if *b);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let handle = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            session_id: str_field("session_id"),
            contextvar_bridge_ok: bool_field("contextvar_bridge_ok"),
            delegation_check_ok: bool_field("delegation_check_ok"),
            delegated_child: bool_field("delegated_child"),
            persistence_handle: handle("persistence_handle"),
            persistence_read_only: bool_field("persistence_read_only"),
            store_present: bool_field("store_present"),
            hermes_state_imported: bool_field("hermes_state_imported"),
            session_db_is_session_db: bool_field("session_db_is_session_db"),
            session_db_read_only: bool_field("session_db_read_only"),
            session_db_store_handle: handle("session_db_store_handle"),
            agent_persistence_handle: handle("agent_persistence_handle"),
            agent_persistence_read_only: bool_field("agent_persistence_read_only"),
            agent_session_db_present: bool_field("agent_session_db_present"),
        })
    }
}

/// The full pure verdict over the injected session-init facts.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SessionInitVerdict {
    /// Decision core of `_publish_session_id` (:8-24).
    pub publish_route: PublishRoute,
    /// `writer_interface(persistence, store)` (:27-31).
    pub writer_interface: Option<String>,
    /// `stand_in_interface(session_db)` (:34-43).
    pub stand_in_interface: Option<String>,
    /// `agent_interface(agent)` (:46-48).
    pub agent_interface: Option<String>,
}

/// The real `writer_interface` guard (:27-31): the persistence handle when there is a store, a
/// persistence handle, and the handle is writable — otherwise `None`.
pub fn writer_interface(
    persistence: Option<&str>,
    store_present: bool,
    persistence_read_only: bool,
) -> Option<String> {
    if store_present && persistence.is_some() && !persistence_read_only {
        persistence.map(str::to_string)
    } else {
        None
    }
}

/// The real `stand_in_interface` guard (:34-43): `session_db._store` when `hermes_state` is
/// imported, `session_db` is a `_SessionDB` instance and is writable — otherwise `None`.
pub fn stand_in_interface(
    hermes_state_imported: bool,
    session_db_is_session_db: bool,
    session_db_read_only: bool,
    session_db_store_handle: Option<&str>,
) -> Option<String> {
    if !hermes_state_imported || !session_db_is_session_db || session_db_read_only {
        return None;
    }
    session_db_store_handle.map(str::to_string)
}

/// The real `agent_interface` composition (:46-48): `writer_interface` over the agent's
/// `persistence` and `_session_db` attributes.
pub fn agent_interface(facts: &SessionInitFacts) -> Option<String> {
    writer_interface(
        facts.agent_persistence_handle.as_deref(),
        facts.agent_session_db_present,
        facts.agent_persistence_read_only,
    )
}

/// Decision core of the real `_publish_session_id` (:8-24).
///
/// A working ContextVar bridge publishes there. On bridge failure, a delegated child (only when
/// the delegation check itself succeeds) publishes nothing; everyone else takes the legacy env
/// fallback. The inner `except` makes a failed delegation check equivalent to "not delegated".
pub fn publish_route(facts: &SessionInitFacts) -> PublishRoute {
    if facts.contextvar_bridge_ok {
        return PublishRoute::ContextVar;
    }
    let delegated_child = facts.delegation_check_ok && facts.delegated_child;
    if delegated_child {
        PublishRoute::None
    } else {
        PublishRoute::EnvFallback
    }
}

/// The full pure session-init decision, following the source order of the four helpers.
pub fn session_init_verdict(facts: &SessionInitFacts) -> SessionInitVerdict {
    SessionInitVerdict {
        publish_route: publish_route(facts),
        writer_interface: writer_interface(
            facts.persistence_handle.as_deref(),
            facts.store_present,
            facts.persistence_read_only,
        ),
        stand_in_interface: stand_in_interface(
            facts.hermes_state_imported,
            facts.session_db_is_session_db,
            facts.session_db_read_only,
            facts.session_db_store_handle.as_deref(),
        ),
        agent_interface: agent_interface(facts),
    }
}
