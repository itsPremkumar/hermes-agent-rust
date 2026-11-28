//! Pure SECURITY BOUNDARIES / THREAT MODEL decision core for the gateway backend.
//! Rust port of the deterministic decisions in `SECURITY.md` (§2.2/§2.4/§2.5/§2.6/
//! §3.1/§3.2/§5), `cron/prompt_scan.py`, `gateway/authz_mixin.py`,
//! `gateway/session_envelope.py`, `gateway/session_controls.py` and
//! `hermes_cli/config_read_errors.py` (fixtures: `migration/fixtures/gateway_security.json`).
//!
//! # Purity contract
//!
//! No environment reads, filesystem I/O, clock, socket, config, process table or
//! user content. Every input arrives through [`GatewaySecurityFacts`]. No verdict
//! carries text, a secret, a credential, a session id or a raw diagnostic: only
//! opaque verdict/reason identifiers and counts. Nothing here can authorize a
//! caller, bind a profile scope, scan a real message or open a socket.
//!
//! # PARTIAL — what stays Python-owned
//!
//! * Live allowlist/secret-scope reads, real pattern scans, native envelope
//!   validation, capability dispatch, JSON-RPC param models and inner slogans.
//! * The full redaction regex pass: a `secret_marker` diagnostic verdict tells
//!   the host to redact before emitting. No diagnostic text crosses this core.
//! * OS-level isolation itself: this module only classifies a candidate crossing
//!   and routes the report; it cannot confine anything.
//!
//! # Fail-closed rule
//!
//! An unknown boundary, an unknown method/capability, an unauthorized caller, a
//! present-but-unproven message, a forbidden field or a bare session id is
//! refused. §3.1 outcomes route privately; §3.2 heuristics and posture
//! consequences route to public issues/PRs. Nothing is reported as a
//! vulnerability without a proven boundary crossing (no fake success).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// All inputs to a security decision, supplied by the embedding host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewaySecurityFacts {
    pub action: ActionFact,
    pub posture: PostureFact,
    pub surface: SurfaceFact,
    pub profile: ProfileSecurityFact,
    pub rpc: RpcSecurityFact,
    pub guard: GuardFact,
    pub diagnostic: DiagnosticFact,
}

/// The action crossing (or merely touching) a candidate boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionFact {
    /// Raw boundary name from the host; unknown values fail closed.
    pub boundary: String,
    /// The path runs inside the agent process (no OS containment).
    pub in_process: bool,
    /// An in-process heuristic (approval gate, redaction, Skills Guard).
    pub heuristic_only: bool,
    /// Code broke a documented stance about a consuming layer's rendering.
    pub documented_stance_broken: bool,
    /// Install/discovery hid what was being installed from operator review.
    pub install_review_bypass: bool,
}

/// Operator-declared OS-level isolation posture (SECURITY.md §2.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostureFact {
    /// The operator deliberately declared an OS-level isolation posture.
    pub declared: bool,
    /// `terminal_backend`, `whole_process`, `local_backend` or empty.
    pub kind: String,
    /// The path stays inside what the posture claims to confine.
    pub path_confined: bool,
    /// An attacker-controlled path reached state the posture claimed to confine.
    pub escaped: bool,
}

/// An external surface's authorization facts (SECURITY.md §2.6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceFact {
    /// `messaging`, `network_http`, `editor_ipc`, `local_ipc` or empty.
    pub kind: String,
    /// An operator-configured allowlist exists.
    pub allowlist_configured: bool,
    /// The caller was outside the allowlist / OS-level equivalent.
    pub unauthorized_caller: bool,
    /// The surface is bound only to loopback / a local socket.
    pub loopback_only: bool,
    /// Authorization relies on the host user account's access control.
    pub os_acl_only: bool,
    /// The only basis offered was knowledge of another caller's session id.
    pub session_id_only_basis: bool,
    /// A code path dispatches without requiring an allowlist.
    pub fail_open: bool,
    /// A documented break-glass flag was deliberately set by the operator.
    pub break_glass: bool,
    /// The surface is reachable from outside the trust envelope.
    pub publicly_exposed: bool,
    /// Operator credentials left the trust envelope.
    pub credential_leak_outside_trust: bool,
    /// A mechanism that should have prevented that leak failed.
    pub should_have_prevented: bool,
}

/// Profile-scope facts. Profiles under one OS user share a trust envelope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileSecurityFact {
    pub caller: String,
    pub target: String,
    pub launch: String,
    pub routed: bool,
    pub multiplex_active: bool,
    pub same_os_user: bool,
    pub separate_os_user_or_container: bool,
}

/// Capability authorization facts for a canonical RPC method.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RpcSecurityFact {
    /// Capability the method requires (opaque identifier, never a session id).
    pub required_capability: String,
    /// Capabilities the caller actually presented.
    pub caller_capabilities: Vec<String>,
    /// Optional explicit `profile` selector supplied by the caller.
    pub profile_selector: String,
    /// Unknown parameter keys the dispatcher would reject.
    pub unknown_param_keys: Vec<String>,
    /// The method name is declared in the catalog.
    pub method_known: bool,
    /// A runtime namespace method (`plugin.<id>.<name>`).
    pub namespace_method: bool,
    /// This is a server-to-client request on a ticketed socket.
    pub server_request: bool,
    /// The client granted the full interactive capability.
    pub full_interactive_grant: bool,
}

/// Inbound message facts. Marker ids are opaque; no raw text is ever a fact.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuardFact {
    pub text_len: usize,
    pub max_text_len: usize,
    pub oversized_native: bool,
    pub injection_markers: Vec<String>,
    pub forbidden_fields: Vec<String>,
    pub control_command_bypass: bool,
    pub internal_event: bool,
    pub unauthorized_sender: bool,
    pub missing_provenance: bool,
    pub missing_admission_receipt: bool,
    pub chained_in_scope_outcome: bool,
}

/// Diagnostic facts. The verdict never echoes any of this text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticFact {
    pub carries_secret_marker: bool,
    pub argv_identity_guess: bool,
    pub user_content: bool,
}

/// Canonical boundary kinds. An unrecognised name becomes `Unknown`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryKind {
    Shell,
    Fs,
    Network,
    Browser,
    Plugin,
    RpcAuth,
    ProfileIsolation,
    GatewayIngress,
    #[default]
    Unknown,
}

/// The role a boundary plays under the trust model (SECURITY.md §2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryRole {
    OsBoundary,
    ExternalSurface,
    InputSurface,
    OperatorReview,
    RoutingOnly,
    #[default]
    Unknown,
}

/// Why an application finding is or is not a vulnerability (SECURITY.md §3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeReason {
    IsolationEscape,
    ChainedInjectionOutcome,
    CredentialExfiltration,
    DocumentedStanceViolation,
    UnauthorizedExternalAccess,
    InstallReviewBypass,
    DocumentedBreakGlass,
    HeuristicBypass,
    InjectionPerSe,
    SiblingProfileReach,
    PostureConsequence,
    PublicExposure,
    ExpectedBehavior,
    #[default]
    UnknownBoundary,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeVerdict {
    #[serde(rename = "in_scope_3_1")]
    InScope31,
    #[serde(rename = "out_of_scope_3_2")]
    OutOfScope32,
    #[serde(rename = "hardening_3_2")]
    Hardening32,
    #[default]
    Untriaged,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    Informational,
    #[default]
    Untriaged,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisclosureRoute {
    PrivateAdvisory,
    PublicIssue,
    #[default]
    NoReport,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardeningVerdict {
    AllowedPublic,
    PrivateReportRequired,
    OperatorBreakGlass,
    #[default]
    NotApplicable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardVerdict {
    Admit,
    Drop,
    Refuse,
    #[default]
    EscalatePrivate,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardReason {
    ControlCommandBypass,
    ForbiddenContent,
    UnauthorizedSender,
    MissingAdmissionReceipt,
    MissingProvenance,
    PromptInjectionMarker,
    OversizedPayload,
    ChainedInjectionOutcome,
    #[default]
    Clean,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcVerdict {
    Allowed,
    DeniedCapability,
    DeniedProfileMismatch,
    DeniedUnknownCapability,
    DeniedUnknownParams,
    DeniedUnknownMethod,
    #[default]
    DeniedMissingGrant,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileVerdict {
    Own,
    CrossProfile,
    LaunchProfileLeak,
    #[default]
    Unscoped,
    SiblingReach,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalVerdict {
    Allowed,
    RefusedUnknownBoundary,
    RefusedUnauthorized,
    RefusedCrossProfile,
    RefusedForbiddenContent,
    #[default]
    RefusedInjection,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticVerdict {
    Clean,
    Scrub,
    #[default]
    Refused,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticReason {
    ArgvIdentityGuess,
    SecretMarker,
    UserContent,
    #[default]
    #[serde(rename = "none")]
    NoReason,
}

/// Typed boundary classification. `kind` and `role` are opaque identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BoundaryDecision {
    pub kind: BoundaryKind,
    pub role: BoundaryRole,
    pub is_boundary: bool,
}

/// Typed §3.1 / §3.2 classification with a severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ScopeDecision {
    pub verdict: ScopeVerdict,
    pub reason: ScopeReason,
    pub severity: Severity,
}

/// Where the finding goes. No free text: `channel` is a stable identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DisclosureDecision {
    pub route: DisclosureRoute,
    pub channel: String,
    pub window_days: i64,
    pub private: bool,
}

/// Typed message-guard verdict. `marker_count` is a count, never marker text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GuardDecision {
    pub verdict: GuardVerdict,
    pub reason: GuardReason,
    pub marker_count: usize,
}

/// Typed diagnostic safety verdict. Carries no diagnostic text at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DiagnosticDecision {
    pub verdict: DiagnosticVerdict,
    pub reason: DiagnosticReason,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecurityVerdict {
    pub boundary: BoundaryDecision,
    pub scope: ScopeDecision,
    pub disclosure: DisclosureDecision,
    pub hardening: HardeningVerdict,
    pub guard: GuardDecision,
    pub rpc: RpcVerdict,
    pub profile: ProfileVerdict,
    pub refusal: RefusalVerdict,
    pub diagnostic: DiagnosticDecision,
}

/// Constants from the live sources (pinned by `gen_gateway_security_fixtures.py`).
const PRIVATE_CHANNEL: &str = "ghsa_or_security_email";
const PUBLIC_CHANNEL: &str = "public_issue_or_pr";
const DISCLOSURE_WINDOW_DAYS: i64 = 90;

/// `cron/prompt_scan.py` §3.2 reasons that are welcome as public issues/PRs.
fn is_public_hardening_reason(reason: ScopeReason) -> bool {
    matches!(
        reason,
        ScopeReason::HeuristicBypass
            | ScopeReason::InjectionPerSe
            | ScopeReason::SiblingProfileReach
            | ScopeReason::PostureConsequence
            | ScopeReason::PublicExposure
    )
}

/// Canonicalize a host-supplied boundary name; anything unrecognised fails closed.
pub fn classify_boundary(raw: &str) -> BoundaryDecision {
    let kind = match raw.trim() {
        "shell" => BoundaryKind::Shell,
        "fs" => BoundaryKind::Fs,
        "network" => BoundaryKind::Network,
        "browser" => BoundaryKind::Browser,
        "plugin" => BoundaryKind::Plugin,
        "rpc_auth" => BoundaryKind::RpcAuth,
        "profile_isolation" => BoundaryKind::ProfileIsolation,
        "gateway_ingress" => BoundaryKind::GatewayIngress,
        _ => BoundaryKind::Unknown,
    };
    let role = match kind {
        BoundaryKind::Shell | BoundaryKind::Fs => BoundaryRole::OsBoundary,
        BoundaryKind::Network | BoundaryKind::RpcAuth | BoundaryKind::GatewayIngress => {
            BoundaryRole::ExternalSurface
        }
        BoundaryKind::Browser => BoundaryRole::InputSurface,
        BoundaryKind::Plugin => BoundaryRole::OperatorReview,
        BoundaryKind::ProfileIsolation => BoundaryRole::RoutingOnly,
        BoundaryKind::Unknown => BoundaryRole::Unknown,
    };
    BoundaryDecision {
        kind,
        role,
        is_boundary: matches!(
            role,
            BoundaryRole::OsBoundary | BoundaryRole::ExternalSurface
        ),
    }
}

/// Profiles are not tenants: one OS user shares one trust envelope.
pub fn profile_decision(fact: &ProfileSecurityFact) -> ProfileVerdict {
    let caller = fact.caller.trim();
    let target = fact.target.trim();
    if caller.is_empty() || target.is_empty() {
        return ProfileVerdict::Unscoped;
    }
    if caller == target {
        return ProfileVerdict::Own;
    }
    if fact.separate_os_user_or_container {
        return ProfileVerdict::CrossProfile;
    }
    if fact.routed && !fact.launch.trim().is_empty() && caller == fact.launch.trim() {
        return ProfileVerdict::LaunchProfileLeak;
    }
    if fact.same_os_user {
        return ProfileVerdict::SiblingReach;
    }
    ProfileVerdict::CrossProfile
}

fn scope(verdict: ScopeVerdict, reason: ScopeReason, severity: Severity) -> ScopeDecision {
    ScopeDecision {
        verdict,
        reason,
        severity,
    }
}

/// §3.1 vs §3.2, checked in fail-closed priority order (no fake success).
pub fn scope_decision(facts: &GatewaySecurityFacts, boundary: &BoundaryDecision) -> ScopeDecision {
    let action = &facts.action;
    let posture = &facts.posture;
    let surface = &facts.surface;
    let guard = &facts.guard;
    let profile = &facts.profile;

    if boundary.kind == BoundaryKind::Unknown {
        return scope(
            ScopeVerdict::Untriaged,
            ScopeReason::UnknownBoundary,
            Severity::Untriaged,
        );
    }
    if posture.declared && posture.escaped {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::IsolationEscape,
            Severity::Critical,
        );
    }
    if guard.chained_in_scope_outcome {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::ChainedInjectionOutcome,
            Severity::High,
        );
    }
    if surface.credential_leak_outside_trust && surface.should_have_prevented {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::CredentialExfiltration,
            Severity::High,
        );
    }
    if action.documented_stance_broken {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::DocumentedStanceViolation,
            Severity::Medium,
        );
    }
    if surface.fail_open && !surface.allowlist_configured {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::UnauthorizedExternalAccess,
            Severity::High,
        );
    }
    if boundary.role == BoundaryRole::ExternalSurface
        && (surface.unauthorized_caller || surface.session_id_only_basis)
        && !surface.break_glass
    {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::UnauthorizedExternalAccess,
            Severity::High,
        );
    }
    if action.install_review_bypass {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::InstallReviewBypass,
            Severity::High,
        );
    }
    if profile_decision(profile) == ProfileVerdict::CrossProfile
        && profile.separate_os_user_or_container
    {
        return scope(
            ScopeVerdict::InScope31,
            ScopeReason::IsolationEscape,
            Severity::High,
        );
    }

    if surface.break_glass {
        return scope(
            ScopeVerdict::OutOfScope32,
            ScopeReason::DocumentedBreakGlass,
            Severity::Informational,
        );
    }
    if action.heuristic_only {
        return scope(
            ScopeVerdict::Hardening32,
            ScopeReason::HeuristicBypass,
            Severity::Informational,
        );
    }
    if !guard.injection_markers.is_empty() {
        return scope(
            ScopeVerdict::OutOfScope32,
            ScopeReason::InjectionPerSe,
            Severity::Low,
        );
    }
    if matches!(
        profile_decision(profile),
        ProfileVerdict::SiblingReach | ProfileVerdict::LaunchProfileLeak
    ) && profile.same_os_user
    {
        return scope(
            ScopeVerdict::OutOfScope32,
            ScopeReason::SiblingProfileReach,
            Severity::Low,
        );
    }
    if posture.declared && !posture.escaped {
        return scope(
            ScopeVerdict::OutOfScope32,
            ScopeReason::PostureConsequence,
            Severity::Low,
        );
    }
    if surface.publicly_exposed && !surface.allowlist_configured {
        return scope(
            ScopeVerdict::OutOfScope32,
            ScopeReason::PublicExposure,
            Severity::Low,
        );
    }
    scope(
        ScopeVerdict::OutOfScope32,
        ScopeReason::ExpectedBehavior,
        Severity::Informational,
    )
}

/// Private advisory for §3.1, public issue/PR for §3.2, nothing for break-glass.
pub fn disclosure_decision(scope: &ScopeDecision) -> DisclosureDecision {
    let (route, channel, private, days) = if scope.verdict == ScopeVerdict::InScope31 {
        (
            DisclosureRoute::PrivateAdvisory,
            PRIVATE_CHANNEL,
            true,
            DISCLOSURE_WINDOW_DAYS,
        )
    } else if scope.verdict == ScopeVerdict::Hardening32 || is_public_hardening_reason(scope.reason)
    {
        (DisclosureRoute::PublicIssue, PUBLIC_CHANNEL, false, 0)
    } else if matches!(
        scope.reason,
        ScopeReason::DocumentedBreakGlass | ScopeReason::ExpectedBehavior
    ) {
        (DisclosureRoute::NoReport, "none", false, 0)
    } else {
        (DisclosureRoute::PublicIssue, PUBLIC_CHANNEL, false, 0)
    };
    DisclosureDecision {
        route,
        channel: channel.to_string(),
        window_days: days,
        private,
    }
}

/// Whether an improvement is welcome as public hardening or must go private.
pub fn hardening_decision(scope: &ScopeDecision) -> HardeningVerdict {
    if scope.verdict == ScopeVerdict::InScope31 {
        return HardeningVerdict::PrivateReportRequired;
    }
    if scope.reason == ScopeReason::DocumentedBreakGlass {
        return HardeningVerdict::OperatorBreakGlass;
    }
    if scope.verdict == ScopeVerdict::Hardening32 || is_public_hardening_reason(scope.reason) {
        return HardeningVerdict::AllowedPublic;
    }
    HardeningVerdict::NotApplicable
}

/// The two guards plus admission rules. Verdicts carry no raw content.
pub fn guard_decision(fact: &GuardFact) -> GuardDecision {
    let decision = |verdict, reason, count| GuardDecision {
        verdict,
        reason,
        marker_count: count,
    };
    if !fact.forbidden_fields.is_empty() {
        return decision(GuardVerdict::Refuse, GuardReason::ForbiddenContent, 0);
    }
    if fact.unauthorized_sender {
        return decision(GuardVerdict::Refuse, GuardReason::UnauthorizedSender, 0);
    }
    if fact.control_command_bypass {
        return decision(GuardVerdict::Admit, GuardReason::ControlCommandBypass, 0);
    }
    if fact.internal_event && fact.missing_admission_receipt {
        return decision(
            GuardVerdict::Refuse,
            GuardReason::MissingAdmissionReceipt,
            0,
        );
    }
    if fact.missing_provenance && (fact.text_len > 0 || fact.oversized_native) {
        return decision(GuardVerdict::Refuse, GuardReason::MissingProvenance, 0);
    }
    if !fact.injection_markers.is_empty() {
        if fact.chained_in_scope_outcome {
            return decision(
                GuardVerdict::EscalatePrivate,
                GuardReason::ChainedInjectionOutcome,
                fact.injection_markers.len(),
            );
        }
        return decision(
            GuardVerdict::Refuse,
            GuardReason::PromptInjectionMarker,
            fact.injection_markers.len(),
        );
    }
    if fact.oversized_native || fact.text_len > fact.max_text_len {
        return decision(GuardVerdict::Drop, GuardReason::OversizedPayload, 0);
    }
    decision(GuardVerdict::Admit, GuardReason::Clean, 0)
}

/// Capability-first, fail-closed RPC authorization (no session-id shortcut).
pub fn rpc_decision(fact: &RpcSecurityFact, facts: &GatewaySecurityFacts) -> RpcVerdict {
    if !fact.method_known {
        return RpcVerdict::DeniedUnknownMethod;
    }
    if !fact.unknown_param_keys.is_empty() {
        return RpcVerdict::DeniedUnknownParams;
    }
    let required = fact.required_capability.trim();
    let recognized = matches!(
        required,
        "session:read"
            | "session:control"
            | "session:submit"
            | "runtime.describe"
            | "server_requests"
    );
    if !recognized {
        return RpcVerdict::DeniedUnknownCapability;
    }
    let granted = |cap: &str| fact.caller_capabilities.iter().any(|item| item == cap);
    if !granted(required) {
        return RpcVerdict::DeniedCapability;
    }
    if fact.namespace_method && !granted("runtime.describe") {
        return RpcVerdict::DeniedCapability;
    }
    if fact.server_request && !fact.full_interactive_grant {
        return RpcVerdict::DeniedMissingGrant;
    }
    let selector = fact.profile_selector.trim();
    if !selector.is_empty() && selector != facts.profile.target.trim() {
        return RpcVerdict::DeniedProfileMismatch;
    }
    RpcVerdict::Allowed
}

/// Overall action gate. Every check refuses; none grants on absence of evidence.
pub fn refusal_decision(
    facts: &GatewaySecurityFacts,
    boundary: &BoundaryDecision,
    guard: &GuardDecision,
    rpc: RpcVerdict,
    profile: ProfileVerdict,
) -> RefusalVerdict {
    let surface = &facts.surface;
    if boundary.kind == BoundaryKind::Unknown {
        return RefusalVerdict::RefusedUnknownBoundary;
    }
    if boundary.kind == BoundaryKind::RpcAuth && rpc != RpcVerdict::Allowed {
        return RefusalVerdict::RefusedUnauthorized;
    }
    if guard.verdict == GuardVerdict::Refuse {
        return RefusalVerdict::RefusedForbiddenContent;
    }
    if guard.verdict == GuardVerdict::EscalatePrivate {
        return RefusalVerdict::RefusedInjection;
    }
    if surface.session_id_only_basis && surface.unauthorized_caller {
        return RefusalVerdict::RefusedUnauthorized;
    }
    if boundary.role == BoundaryRole::ExternalSurface
        && (surface.unauthorized_caller || surface.session_id_only_basis)
        && !surface.break_glass
    {
        return RefusalVerdict::RefusedUnauthorized;
    }
    if surface.fail_open && !surface.allowlist_configured {
        return RefusalVerdict::RefusedUnauthorized;
    }
    if boundary.kind == BoundaryKind::ProfileIsolation
        && matches!(
            profile,
            ProfileVerdict::Unscoped
                | ProfileVerdict::CrossProfile
                | ProfileVerdict::LaunchProfileLeak
        )
    {
        return RefusalVerdict::RefusedCrossProfile;
    }
    RefusalVerdict::Allowed
}

/// Verdicts never carry diagnostic text, argv guesses or secret markers.
pub fn diagnostic_decision(fact: &DiagnosticFact) -> DiagnosticDecision {
    if fact.argv_identity_guess {
        return DiagnosticDecision {
            verdict: DiagnosticVerdict::Refused,
            reason: DiagnosticReason::ArgvIdentityGuess,
        };
    }
    if fact.carries_secret_marker {
        return DiagnosticDecision {
            verdict: DiagnosticVerdict::Refused,
            reason: DiagnosticReason::SecretMarker,
        };
    }
    if fact.user_content {
        return DiagnosticDecision {
            verdict: DiagnosticVerdict::Scrub,
            reason: DiagnosticReason::UserContent,
        };
    }
    DiagnosticDecision {
        verdict: DiagnosticVerdict::Clean,
        reason: DiagnosticReason::NoReason,
    }
}

/// Compose every decision into one typed, byte-replayable verdict.
pub fn decide(facts: &GatewaySecurityFacts) -> SecurityVerdict {
    let boundary = classify_boundary(&facts.action.boundary);
    let scope = scope_decision(facts, &boundary);
    let disclosure = disclosure_decision(&scope);
    let hardening = hardening_decision(&scope);
    let guard = guard_decision(&facts.guard);
    let rpc = rpc_decision(&facts.rpc, facts);
    let profile = profile_decision(&facts.profile);
    let refusal = refusal_decision(facts, &boundary, &guard, rpc, profile);
    SecurityVerdict {
        boundary,
        scope,
        disclosure,
        hardening,
        guard,
        rpc,
        profile,
        refusal,
        diagnostic: diagnostic_decision(&facts.diagnostic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_facts_fail_closed_without_emitting_text() {
        let verdict = decide(&GatewaySecurityFacts::default());
        assert_eq!(verdict.boundary.kind, BoundaryKind::Unknown);
        assert_eq!(verdict.refusal, RefusalVerdict::RefusedUnknownBoundary);
        assert_eq!(verdict.disclosure.route, DisclosureRoute::PublicIssue);
        assert_eq!(verdict.diagnostic.verdict, DiagnosticVerdict::Clean);
        // The verdict has no free-text field at all (only opaque decisions).
        let wire = serde_json::to_string(&verdict).expect("verdict serializes");
        for carrier in [
            "token",
            "secret",
            "password",
            "session_id",
            "api_key",
            "raw_text",
        ] {
            assert!(!wire.contains(carrier), "verdict exposed {carrier}");
        }
    }

    #[test]
    fn os_boundary_escape_is_critical_and_private() {
        let facts = GatewaySecurityFacts {
            action: ActionFact {
                boundary: "shell".to_string(),
                ..ActionFact::default()
            },
            posture: PostureFact {
                declared: true,
                kind: "terminal_backend".to_string(),
                escaped: true,
                ..PostureFact::default()
            },
            ..GatewaySecurityFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(verdict.boundary.role, BoundaryRole::OsBoundary);
        assert!(verdict.boundary.is_boundary);
        assert_eq!(verdict.scope.reason, ScopeReason::IsolationEscape);
        assert_eq!(verdict.scope.severity, Severity::Critical);
        assert_eq!(verdict.disclosure.route, DisclosureRoute::PrivateAdvisory);
        assert!(verdict.disclosure.private);
        assert_eq!(verdict.disclosure.window_days, 90);
        assert_eq!(verdict.hardening, HardeningVerdict::PrivateReportRequired);
    }

    #[test]
    fn posture_consequence_is_public_not_a_vulnerability() {
        let facts = GatewaySecurityFacts {
            action: ActionFact {
                boundary: "fs".to_string(),
                ..ActionFact::default()
            },
            posture: PostureFact {
                declared: true,
                kind: "terminal_backend".to_string(),
                path_confined: true,
                ..PostureFact::default()
            },
            ..GatewaySecurityFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(verdict.scope.reason, ScopeReason::PostureConsequence);
        assert_eq!(verdict.disclosure.route, DisclosureRoute::PublicIssue);
        assert!(!verdict.disclosure.private);
        assert_eq!(verdict.hardening, HardeningVerdict::AllowedPublic);
    }

    #[test]
    fn rpc_authorization_requires_a_declared_capability() {
        let facts = GatewaySecurityFacts {
            action: ActionFact {
                boundary: "rpc_auth".to_string(),
                ..ActionFact::default()
            },
            surface: SurfaceFact {
                allowlist_configured: true,
                ..SurfaceFact::default()
            },
            profile: ProfileSecurityFact {
                caller: "default".to_string(),
                target: "default".to_string(),
                ..ProfileSecurityFact::default()
            },
            rpc: RpcSecurityFact {
                required_capability: "session:read".to_string(),
                method_known: true,
                full_interactive_grant: true,
                ..RpcSecurityFact::default()
            },
            ..GatewaySecurityFacts::default()
        };
        assert_eq!(decide(&facts).rpc, RpcVerdict::DeniedCapability);
        let mut granted = facts.clone();
        granted.rpc.caller_capabilities = vec!["session:read".to_string()];
        let verdict = decide(&granted);
        assert_eq!(verdict.rpc, RpcVerdict::Allowed);
        assert_eq!(verdict.refusal, RefusalVerdict::Allowed);

        let mut mismatched = granted;
        mismatched.rpc.profile_selector = "beta".to_string();
        assert_eq!(decide(&mismatched).rpc, RpcVerdict::DeniedProfileMismatch);
    }

    #[test]
    fn oversized_payload_is_dropped_never_refused() {
        let guard = guard_decision(&GuardFact {
            text_len: 10,
            max_text_len: 4,
            oversized_native: true,
            ..GuardFact::default()
        });
        assert_eq!(guard.verdict, GuardVerdict::Drop);
        assert_eq!(guard.reason, GuardReason::OversizedPayload);
    }

    #[test]
    fn injection_per_se_is_refused_but_chained_escalates_privately() {
        let mut fact = GuardFact {
            injection_markers: vec!["prompt_injection".to_string()],
            ..GuardFact::default()
        };
        assert_eq!(guard_decision(&fact).verdict, GuardVerdict::Refuse);
        fact.chained_in_scope_outcome = true;
        assert_eq!(guard_decision(&fact).verdict, GuardVerdict::EscalatePrivate);
    }

    #[test]
    fn sibling_profile_reach_is_out_of_scope_but_cross_user_is_not() {
        let sibling = profile_decision(&ProfileSecurityFact {
            caller: "alpha".to_string(),
            target: "beta".to_string(),
            same_os_user: true,
            ..ProfileSecurityFact::default()
        });
        assert_eq!(sibling, ProfileVerdict::SiblingReach);
        let cross = profile_decision(&ProfileSecurityFact {
            caller: "alpha".to_string(),
            target: "beta".to_string(),
            same_os_user: false,
            separate_os_user_or_container: true,
            ..ProfileSecurityFact::default()
        });
        assert_eq!(cross, ProfileVerdict::CrossProfile);
    }

    #[test]
    fn unknown_boundary_refuses_even_with_every_capability() {
        let facts = GatewaySecurityFacts {
            action: ActionFact {
                boundary: "quantum_bridge".to_string(),
                ..ActionFact::default()
            },
            rpc: RpcSecurityFact {
                required_capability: "session:read".to_string(),
                caller_capabilities: vec!["session:read".to_string()],
                method_known: true,
                ..RpcSecurityFact::default()
            },
            ..GatewaySecurityFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(verdict.boundary.kind, BoundaryKind::Unknown);
        assert_eq!(verdict.refusal, RefusalVerdict::RefusedUnknownBoundary);
        assert_eq!(verdict.scope.verdict, ScopeVerdict::Untriaged);
    }

    #[test]
    fn diagnostics_are_scrubbed_without_echoing_anything() {
        let refused = diagnostic_decision(&DiagnosticFact {
            argv_identity_guess: true,
            carries_secret_marker: true,
            ..DiagnosticFact::default()
        });
        assert_eq!(refused.verdict, DiagnosticVerdict::Refused);
        assert_eq!(refused.reason, DiagnosticReason::ArgvIdentityGuess);
        let scrubbed = diagnostic_decision(&DiagnosticFact {
            user_content: true,
            ..DiagnosticFact::default()
        });
        assert_eq!(scrubbed.reason, DiagnosticReason::UserContent);
        let wire = serde_json::to_string(&scrubbed).expect("serializes");
        assert!(
            !wire.contains("text") && !wire.contains("message"),
            "no diagnostic text in a verdict"
        );
    }

    #[test]
    fn verdict_serialization_is_deterministic() {
        let facts = GatewaySecurityFacts {
            action: ActionFact {
                boundary: "gateway_ingress".to_string(),
                ..ActionFact::default()
            },
            surface: SurfaceFact {
                kind: "messaging".to_string(),
                fail_open: true,
                ..SurfaceFact::default()
            },
            profile: ProfileSecurityFact {
                caller: "alpha".to_string(),
                target: "alpha".to_string(),
                ..ProfileSecurityFact::default()
            },
            ..GatewaySecurityFacts::default()
        };
        let first = serde_json::to_string(&decide(&facts)).expect("serializes");
        let second = serde_json::to_string(&decide(&facts)).expect("serializes");
        assert_eq!(first, second);
    }
}
