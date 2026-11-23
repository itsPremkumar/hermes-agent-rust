//! F8 gateway attach — pure eligibility, target and state decisions over injected facts.
//!
//! Rust port of the *decision cores* behind `hermes gateway attach` (no API is invented):
//!
//! * [`attach_verdict`] — `hermes_cli/gateway_runtime_attach.py::attach_gateway` (which receipt
//!   wins: the ensured one when starting or recovering, otherwise the discovered one), composed
//!   with `hermes_cli/gateway_runtime.py::attachable` (a ready owner, or a restart's draining
//!   wait, with an endpoint), `hermes_cli/gateway_runtime_attach.py::failure_message` (the
//!   `gateway <state>: <reason>` state verdict) and `gateway_client.py::connect_gateway`'s
//!   `refuse_restart_wait` policy.
//! * [`reattach_allowed`] — the `not start and recover and not attachable(receipt)` branch of
//!   the real `attach_gateway`: only a plain attach with `recover` re-ensures an unready owner.
//! * [`attach_target`] — `hermes_cli/gateway_client.py::gateway_ws_target` (scheme mapping and
//!   the single ticket subprotocol) plus `hermes_cli/gateway_runtime.py::control_home_for`
//!   (a served profile's ticket is minted by the multiplexer's control home).
//! * [`start_action`] / [`state_verdict`] — `gateway/runtime_contract.py::next_start_action`,
//!   the OS-probe-free owner-state verdict.
//! * [`service_session_warning`] — `hermes_cli/gateway_runtime_attach.py::
//!   windows_service_session`: the elevated Windows session-0 warning. Both OS probes are
//!   injected facts; no environment or process state is read here.
//!
//! This is deliberately a **pure decision layer**: no threads, clocks, environment, filesystem,
//! network, sockets or processes. In particular it never infers process identity from argv or an
//! ambient variable — a real caller binds the owning profile scope before collecting these facts
//! (see `gateway/AGENTS.md` § Profile scope).
//!
//! Fixtures: `migration/fixtures/gateway_attach.json` (generator
//! `migration/gen_gateway_attach_fixtures.py`).

/// `gateway_runtime_attach.DISCOVER_TIMEOUT` — a plain attach's control-socket budget.
pub const DISCOVER_TIMEOUT: f64 = 5.0;
/// `gateway.drain_control.RESTART_WAIT_REASON`.
pub const RESTART_WAIT_REASON: &str = "restart_wait";
/// `gateway.session_contract.CANONICAL_GATEWAY_PROTOCOL` (re-exported by `gateway_client`).
pub const GATEWAY_WS_PROTOCOL: &str = "hermes-gateway-v1";
/// `gateway_client.GATEWAY_WS_TICKET_PREFIX`.
pub const GATEWAY_WS_TICKET_PREFIX: &str = "hermes-gateway-ticket.";
/// `gateway_runtime_attach.CLIENT_LAUNCH_ENV` — names only; scrubbing stays with the caller.
pub const CLIENT_LAUNCH_ENV: [&str; 14] = [
    "HERMES_MODEL",
    "HERMES_INFERENCE_MODEL",
    "HERMES_TUI_PROVIDER",
    "HERMES_INFERENCE_PROVIDER",
    "HERMES_TUI_TOOLSETS",
    "HERMES_TUI_SKILLS",
    "HERMES_CWD",
    "TERMINAL_CWD",
    "HERMES_YOLO",
    "HERMES_ACCEPT_HOOKS",
    "HERMES_TUI_CHECKPOINTS",
    "HERMES_TUI_PASS_SESSION_ID",
    "HERMES_KANBAN_BOARD",
    "HERMES_TUI_CLIENT_ENV",
];
/// `gateway_runtime_attach.SERVICE_SESSION_START_WARNING`.
pub const SERVICE_SESSION_START_WARNING: &str = "warning: this is an elevated Windows session-0 login (e.g. an administrator OpenSSH login); unless a registered Hermes Scheduled Task starts it, a gateway started here refuses the user's normal Hermes windows (gateway_other_session). Start Hermes from a normal (non-administrator) window on this machine's desktop, then attach without --start";

/// `gateway.runtime_contract.RuntimeState`; `Invalid` is the Rust sentinel for a value outside
/// that Python `Literal` (where `next_start_action` raises `ValueError`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RuntimeState {
    #[default]
    Absent,
    Starting,
    Ready,
    Draining,
    Incompatible,
    Inaccessible,
    Conflict,
    Invalid,
}

impl RuntimeState {
    /// The Python literal spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Draining => "draining",
            Self::Incompatible => "incompatible",
            Self::Inaccessible => "inaccessible",
            Self::Conflict => "conflict",
            Self::Invalid => "invalid",
        }
    }

    /// Parse an injected state; unknown spellings become `Invalid` (fail closed).
    pub fn from_wire(value: &str) -> Self {
        match value {
            "absent" => Self::Absent,
            "starting" => Self::Starting,
            "ready" => Self::Ready,
            "draining" => Self::Draining,
            "incompatible" => Self::Incompatible,
            "inaccessible" => Self::Inaccessible,
            "conflict" => Self::Conflict,
            _ => Self::Invalid,
        }
    }
}

/// `gateway.runtime_contract.next_start_action`'s outcome vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartAction {
    WaitUpdate,
    Attach,
    WaitOwner,
    RejectVersion,
    RejectAccess,
    RejectConflict,
    WaitService,
    StartService,
    SpawnUnmanaged,
    InvalidState,
}

impl StartAction {
    /// The exact string the Python helper returns.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WaitUpdate => "wait-update",
            Self::Attach => "attach",
            Self::WaitOwner => "wait-owner",
            Self::RejectVersion => "reject-version",
            Self::RejectAccess => "reject-access",
            Self::RejectConflict => "reject-conflict",
            Self::WaitService => "wait-service",
            Self::StartService => "start-service",
            Self::SpawnUnmanaged => "spawn-unmanaged",
            Self::InvalidState => "invalid_state",
        }
    }
}

/// The fields of a `GatewayDiscovery` the attach helpers actually read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiptFacts {
    pub state: RuntimeState,
    pub reason_code: Option<String>,
    pub detail: Option<String>,
    /// `receipt.endpoint is not None` — every other endpoint field is dial-target data.
    pub endpoint_present: bool,
    pub api_origin: String,
    pub control_home: Option<String>,
}

/// Every external fact the attach decisions read. No field comes from the environment, a
/// clock, a filesystem, a socket, a process table or argv.
#[derive(Debug, Clone, Default)]
pub struct AttachFacts {
    pub home: String,
    pub start: bool,
    pub recover: bool,
    pub timeout_seconds: f64,
    /// `discover_gateway_endpoint` result (a plain attach's initial probe).
    pub discovered: ReceiptFacts,
    /// `ensure_gateway_runtime` result (used when starting or re-attaching).
    pub ensured: ReceiptFacts,
    /// The ticket the injected mint returned (set only for an attachable owner).
    pub ticket: Option<String>,
    /// `connect_gateway`'s `outside_restart_wait()` policy: a draining restart wait is refused.
    pub refuse_restart_wait: bool,

    // `gateway.runtime_contract.RuntimeObservation` for [`start_action`].
    pub observation_state: RuntimeState,
    pub installed_service: bool,
    pub service_may_start: bool,
    pub update_paused: bool,

    // `windows_service_session`'s two injected OS probes.
    pub windows_session_id: i32,
    pub process_elevated: bool,
    pub session_facts_readable: bool,
}

/// The real outcome vocabulary of the ported attach decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachVerdict {
    /// An attachable owner: the client mints and dials (the ticket is an injected fact).
    Attach {
        ticket: Option<String>,
        message: String,
    },
    /// `attachable(receipt)` was false; the client shows [`failure_message`]'s verdict.
    NotAttachable {
        message: String,
    },
    /// Attachable, but the caller refuses a restart's after-turn wait (`connect_gateway`).
    RestartWaitRefused {
        message: String,
    },
    /// `next_start_action` verdicts for an unready owner.
    WaitUpdate,
    WaitOwner,
    WaitService,
    StartService,
    SpawnUnmanaged,
    RejectVersion,
    RejectAccess,
    RejectConflict,
    /// Python's `next_start_action` raises `ValueError` for an unknown state.
    InvalidState,
}

impl AttachVerdict {
    /// Stable machine-readable code (the Python action strings where one exists).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Attach { .. } => "attach",
            Self::NotAttachable { .. } => "not_attachable",
            Self::RestartWaitRefused { .. } => "restart_wait_refused",
            Self::WaitUpdate => "wait-update",
            Self::WaitOwner => "wait-owner",
            Self::WaitService => "wait-service",
            Self::StartService => "start-service",
            Self::SpawnUnmanaged => "spawn-unmanaged",
            Self::RejectVersion => "reject-version",
            Self::RejectAccess => "reject-access",
            Self::RejectConflict => "reject-conflict",
            Self::InvalidState => "invalid_state",
        }
    }

    /// The client-visible state verdict, empty for outcomes without one.
    pub fn message(&self) -> String {
        match self {
            Self::Attach { message, .. }
            | Self::NotAttachable { message }
            | Self::RestartWaitRefused { message } => message.clone(),
            _ => String::new(),
        }
    }
}

/// The dial target: canonical WebSocket URL, its two subprotocols, and the control home that
/// mints the ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachTarget {
    pub url: String,
    pub subprotocols: [String; 2],
    pub control_home: String,
}

/// Port of `gateway_runtime.attachable`: a ready owner, or a restart's draining after-turn wait,
/// still owns its turns — but only with an endpoint to dial.
pub fn attachable(receipt: &ReceiptFacts) -> bool {
    if !receipt.endpoint_present {
        return false;
    }
    receipt.state == RuntimeState::Ready
        || (receipt.state == RuntimeState::Draining
            && receipt.reason_code.as_deref() == Some(RESTART_WAIT_REASON))
}

/// The `attach_gateway` re-ensure branch: a plain attach (not `--start`) with `recover` retries
/// whenever the discovered owner is not attachable.
pub fn reattach_allowed(facts: &AttachFacts) -> bool {
    !facts.start && facts.recover && !attachable(&facts.discovered)
}

/// Which receipt `attach_gateway` ends with: the ensured one when starting or re-attaching,
/// otherwise the one discovery returned.
pub fn final_receipt(facts: &AttachFacts) -> &ReceiptFacts {
    if facts.start || reattach_allowed(facts) {
        &facts.ensured
    } else {
        &facts.discovered
    }
}

/// Port of `gateway_runtime_attach.failure_message`: `gateway <state>: <reason>`, then the
/// detail (raw for `runtime_exited`, otherwise one prefixed verdict line per stripped line).
pub fn failure_message(receipt: &ReceiptFacts) -> String {
    let state = receipt.state.as_str();
    let reason = receipt
        .reason_code
        .as_deref()
        .filter(|reason| !reason.is_empty())
        .unwrap_or("not ready");
    let head = format!("gateway {state}: {reason}");
    let Some(detail) = receipt
        .detail
        .as_deref()
        .filter(|detail| !detail.is_empty())
    else {
        return head;
    };
    if receipt.reason_code.as_deref() == Some("runtime_exited") {
        return format!("{head}\n{detail}");
    }
    let mut lines = vec![head];
    for line in detail
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        lines.push(format!("gateway {state}: {line}"));
    }
    lines.join("\n")
}

/// [`failure_message`] for the receipt the real attach ended with.
pub fn attach_message(facts: &AttachFacts) -> String {
    failure_message(final_receipt(facts))
}

/// Port of `gateway.runtime_contract.next_start_action`.
pub fn start_action(facts: &AttachFacts) -> StartAction {
    if facts.update_paused {
        return StartAction::WaitUpdate;
    }
    match facts.observation_state {
        RuntimeState::Ready => StartAction::Attach,
        RuntimeState::Starting | RuntimeState::Draining => StartAction::WaitOwner,
        RuntimeState::Incompatible => StartAction::RejectVersion,
        RuntimeState::Inaccessible => StartAction::RejectAccess,
        RuntimeState::Conflict => StartAction::RejectConflict,
        RuntimeState::Absent if facts.service_may_start => StartAction::WaitService,
        RuntimeState::Absent if facts.installed_service => StartAction::StartService,
        RuntimeState::Absent => StartAction::SpawnUnmanaged,
        RuntimeState::Invalid => StartAction::InvalidState,
    }
}

fn verdict_for_action(action: StartAction) -> AttachVerdict {
    match action {
        StartAction::WaitUpdate => AttachVerdict::WaitUpdate,
        StartAction::Attach => AttachVerdict::Attach {
            ticket: None,
            message: String::new(),
        },
        StartAction::WaitOwner => AttachVerdict::WaitOwner,
        StartAction::RejectVersion => AttachVerdict::RejectVersion,
        StartAction::RejectAccess => AttachVerdict::RejectAccess,
        StartAction::RejectConflict => AttachVerdict::RejectConflict,
        StartAction::WaitService => AttachVerdict::WaitService,
        StartAction::StartService => AttachVerdict::StartService,
        StartAction::SpawnUnmanaged => AttachVerdict::SpawnUnmanaged,
        StartAction::InvalidState => AttachVerdict::InvalidState,
    }
}

/// The attach decision over the final receipt: attach, refuse a restart wait for a caller that
/// opted out, or report that there is no owner to attach to (with its Python state verdict).
pub fn attach_verdict(facts: &AttachFacts) -> AttachVerdict {
    let receipt = final_receipt(facts);
    if attachable(receipt) {
        if facts.refuse_restart_wait && receipt.state != RuntimeState::Ready {
            return AttachVerdict::RestartWaitRefused {
                message: failure_message(receipt),
            };
        }
        return AttachVerdict::Attach {
            ticket: facts.ticket.clone(),
            message: failure_message(receipt),
        };
    }
    AttachVerdict::NotAttachable {
        message: failure_message(receipt),
    }
}

/// `next_start_action` restated in the attach verdict vocabulary, for callers deciding what to
/// do about an owner that is not attachable.
pub fn state_verdict(facts: &AttachFacts) -> AttachVerdict {
    verdict_for_action(start_action(facts))
}

/// Port of `gateway_client.gateway_ws_target` + `gateway_runtime.control_home_for`. `None` when
/// there is no endpoint or no minted ticket: there is nothing to dial.
pub fn attach_target(facts: &AttachFacts) -> Option<AttachTarget> {
    let receipt = final_receipt(facts);
    if !attachable(receipt) {
        return None;
    }
    let ticket = facts
        .ticket
        .as_deref()
        .filter(|ticket| !ticket.is_empty())?;
    let url = format!(
        "{}/api/ws",
        receipt
            .api_origin
            .replace("https:", "wss:")
            .replace("http:", "ws:")
    );
    let control_home = receipt
        .control_home
        .as_deref()
        .filter(|home| !home.is_empty())
        .unwrap_or(facts.home.as_str());
    Some(AttachTarget {
        url,
        subprotocols: [
            GATEWAY_WS_PROTOCOL.to_string(),
            format!("{GATEWAY_WS_TICKET_PREFIX}{ticket}"),
        ],
        control_home: control_home.to_string(),
    })
}

/// Port of `gateway_runtime_attach.windows_service_session`'s decision core: an unreadable
/// probe, a non-session-0 login, or an unprivileged process all answer `False`.
pub fn service_session_warning(facts: &AttachFacts) -> bool {
    facts.session_facts_readable && facts.windows_session_id == 0 && facts.process_elevated
}
