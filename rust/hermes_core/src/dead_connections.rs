//! Pure dead-connection detection / classification decisions over injected facts.
//!
//! `agent/agent_runtime_helpers_dead_connections.py` has exactly three real defs (found by grep,
//! no invented helpers): `_socket_is_dead` (:13-25), `_count_dead_pool_sockets` (:28-31) and
//! `cleanup_dead_connections` (:34-93). Their decision layers are ported here:
//!
//! * [`socket_is_dead`] — the real peek classification (:16-22): `recv(...) == b""` and a plain
//!   `OSError` are dead; a non-empty peek and `BlockingIOError` (a subclass of `OSError`, caught
//!   first) are healthy.
//! * [`count_dead_pool_sockets`] — the real `sum(1 for sock in ... if _socket_is_dead(sock))`
//!   (:31) over injected outcomes.
//! * [`cleanup_dead_connections`] — the real client selection (:48-58), best-effort probe loop
//!   (:60-70), no-dead guard (:71-72), warning aggregation (:74-80) and cleanup dispatch (:82-93).
//!
//! Every read is injected. No real socket, pool walk, agent method, logger, clock, env, filesystem,
//! network, config or LLM is touched. Fixtures and source citations are in
//! `migration/gen_dead_connections_fixtures.py`.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! The side effects themselves are absent: `setblocking(False)` / the `finally: setblocking(True)`
//! (:17, :23-25), the actual `recv` syscall with `MSG_PEEK | MSG_DONTWAIT` (:18), the
//! `logger.debug` / `logger.warning` delivery (:69, :76-80, :92) and the two agent cleanup hooks
//! `agent._replace_primary_openai_client` / `agent._close_cached_request_openai_client` (:85, :89).
//! Their arguments and outcomes are injected or reported in [`DeadConnVerdict`], never executed.
//! The `BlockingIOError`-before-`OSError` catch order is preserved explicitly by
//! [`SocketOutcome::WouldBlock`] being distinct from [`SocketOutcome::Error`].

use serde_json::Value;

/// Outcome of one injected non-blocking `recv(1, MSG_PEEK | MSG_DONTWAIT)` peek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketOutcome {
    /// `recv` returned `b""` — the peer FIN was received (CLOSE-WAIT): dead (:18).
    Eof,
    /// `recv` returned non-empty bytes: healthy (:18).
    Data,
    /// `BlockingIOError` — no data available: healthy (:19-20). Caught before `OSError`.
    WouldBlock,
    /// Any other `OSError` — dead (:21-22).
    Error,
}

impl SocketOutcome {
    /// Parse the fixture label (`eof` / `data` / `would_block` / `error`).
    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "eof" => Some(Self::Eof),
            "data" => Some(Self::Data),
            "would_block" => Some(Self::WouldBlock),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// Decision core of the real `_socket_is_dead` (:13-25): one injected peek outcome → health.
pub fn socket_is_dead(outcome: SocketOutcome) -> bool {
    match outcome {
        SocketOutcome::Eof | SocketOutcome::Error => true,
        SocketOutcome::Data | SocketOutcome::WouldBlock => false,
    }
}

/// Decision core of the real `_count_dead_pool_sockets` (:28-31): count injected dead peeks.
pub fn count_dead_pool_sockets(outcomes: &[SocketOutcome]) -> usize {
    outcomes
        .iter()
        .filter(|outcome| socket_is_dead(**outcome))
        .count()
}

/// The label the real helper gives each client (:54, :56), used for the warning text and the
/// cleanup dispatch. Serialized as the exact Python string for fixture replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ClientLabel {
    #[serde(rename = "primary")]
    Primary,
    #[serde(rename = "request")]
    Request,
}

impl ClientLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Request => "request",
        }
    }
}

/// Injected result of one client's `_count_dead_pool_sockets` probe (:63).
#[derive(Debug, Clone, PartialEq)]
pub enum ProbeResult {
    /// `_iter_pool_sockets(client)` yielded these peek outcomes; probe succeeded.
    Sockets(Vec<SocketOutcome>),
    /// The probe raised — best-effort branch (:66-69): debug log and skip this client.
    Raised,
}

/// Every read the three helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct DeadConnFacts {
    /// `getattr(agent, "client", None) is not None` (:48, :53).
    pub has_primary: bool,
    /// `cache` is a dict and `cache.get("client") is not None` (:49-50).
    pub has_request_client: bool,
    /// `request_client is primary` (:55) — a true value skips the request client entirely.
    pub request_is_primary: bool,
    /// Probe outcome for the primary client (:63), used only when `has_primary`.
    pub primary_probe: ProbeResult,
    /// Probe outcome for the request client (:63), used only when the request client is built.
    pub request_probe: ProbeResult,
    /// Whether `agent._replace_primary_openai_client(...)` raised (:84-85, :90-92).
    pub primary_cleanup_raises: bool,
    /// Whether `agent._close_cached_request_openai_client(...)` raised (:86-89, :90-92).
    pub request_cleanup_raises: bool,
}

fn probe_from_value(value: Option<&Value>) -> ProbeResult {
    match value {
        Some(Value::String(label)) if label == "raised" => ProbeResult::Raised,
        Some(Value::Object(map)) if map.get("type").and_then(Value::as_str) == Some("raised") => {
            ProbeResult::Raised
        }
        Some(Value::Object(map)) => {
            let sockets = map
                .get("sockets")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(Value::as_str)
                        .filter_map(SocketOutcome::from_label)
                        .collect()
                })
                .unwrap_or_default();
            ProbeResult::Sockets(sockets)
        }
        _ => ProbeResult::Sockets(Vec::new()),
    }
}

impl DeadConnFacts {
    /// Parse a fixture row's `facts` object. Missing / wrong-typed keys take literal defaults; no
    /// panicking parse is used on a production path.
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| matches!(value.get(key), Some(Value::Bool(flag)) if *flag);
        Some(Self {
            has_primary: bool_field("has_primary"),
            has_request_client: bool_field("has_request_client"),
            request_is_primary: bool_field("request_is_primary"),
            primary_probe: probe_from_value(value.get("primary_probe")),
            request_probe: probe_from_value(value.get("request_probe")),
            primary_cleanup_raises: bool_field("primary_cleanup_raises"),
            request_cleanup_raises: bool_field("request_cleanup_raises"),
        })
    }
}

/// Every observable decision of the real `cleanup_dead_connections` (:34-93).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DeadConnVerdict {
    /// The clients built at :52-58, in order (observed via the pool walk).
    pub clients: Vec<ClientLabel>,
    /// Labels whose probe raised (:66-69), in order.
    pub probe_errors: Vec<ClientLabel>,
    /// `total_dead`, the `%d` of the warning at :74-77.
    pub total_dead: usize,
    /// `", ".join(labels)`, the `%s` of the warning at :75-80.
    pub labels: String,
    /// Whether the `Found %d dead connection(s)...` warning fired (:76-80).
    pub warning_logged: bool,
    /// Cleanup hooks dispatched at :82-89, in order.
    pub cleanups: Vec<ClientLabel>,
    /// Labels whose cleanup hook raised (:90-92), in order.
    pub cleanup_errors: Vec<ClientLabel>,
    /// The function's return value (:58, :72, :93).
    pub returned: bool,
}

fn not_cleaned(clients: Vec<ClientLabel>, probe_errors: Vec<ClientLabel>) -> DeadConnVerdict {
    DeadConnVerdict {
        clients,
        probe_errors,
        total_dead: 0,
        labels: String::new(),
        warning_logged: false,
        cleanups: Vec::new(),
        cleanup_errors: Vec::new(),
        returned: false,
    }
}

fn probe_for(facts: &DeadConnFacts, label: ClientLabel) -> &ProbeResult {
    match label {
        ClientLabel::Primary => &facts.primary_probe,
        ClientLabel::Request => &facts.request_probe,
    }
}

/// The full pure verdict over the injected dead-connection facts.
pub fn cleanup_dead_connections(facts: &DeadConnFacts) -> DeadConnVerdict {
    // :48-58 — build the client list: primary first, then a distinct cached request client.
    let mut clients = Vec::new();
    if facts.has_primary {
        clients.push(ClientLabel::Primary);
    }
    if facts.has_request_client && !facts.request_is_primary {
        clients.push(ClientLabel::Request);
    }
    if clients.is_empty() {
        return not_cleaned(clients, Vec::new());
    }

    // :60-70 — best-effort probe; one client's failure must not skip the other.
    let mut dead: Vec<(ClientLabel, usize)> = Vec::new();
    let mut probe_errors = Vec::new();
    for label in &clients {
        match probe_for(facts, *label) {
            ProbeResult::Raised => probe_errors.push(*label),
            ProbeResult::Sockets(outcomes) => {
                let count = count_dead_pool_sockets(outcomes);
                if count != 0 {
                    dead.push((*label, count));
                }
            }
        }
    }
    if dead.is_empty() {
        return not_cleaned(clients, probe_errors);
    }

    // :74-80 — aggregate for the warning.
    let total_dead = dead.iter().map(|(_label, count)| *count).sum();
    let labels = dead
        .iter()
        .map(|(label, _count)| label.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    // :82-92 — dispatch one cleanup hook per dead client; a hook failure does not stop the rest.
    let mut cleanups = Vec::new();
    let mut cleanup_errors = Vec::new();
    for (label, _count) in &dead {
        cleanups.push(*label);
        let raises = match label {
            ClientLabel::Primary => facts.primary_cleanup_raises,
            ClientLabel::Request => facts.request_cleanup_raises,
        };
        if raises {
            cleanup_errors.push(*label);
        }
    }

    DeadConnVerdict {
        clients,
        probe_errors,
        total_dead,
        labels,
        warning_logged: true,
        cleanups,
        cleanup_errors,
        returned: true,
    }
}
