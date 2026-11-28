//! Pure provider-auth / credential-rotation / secret-scope decision core for the
//! gateway backend. Rust port of the deterministic decisions in
//! `agent/credential_pool.py`, `agent/credential_pool_errors.py`,
//! `hermes_cli/config_env_routing.py`, `hermes_cli/config_credential_values.py`
//! and `agent/secret_scope.py` (fixtures: `migration/fixtures/gateway_auth.json`).
//!
//! # Purity contract
//!
//! No environment reads, filesystem I/O, clock, store, socket, threads, config
//! reads or real secret values. Every input arrives through [`AuthFacts`]; the
//! only "time" is an injected `now_seconds`. A token is never an input or an
//! output: [`CredentialFact::token_prefix`] is an opaque format prefix used only
//! for auth-type inference, and every id in a verdict is an opaque row id.
//!
//! # Reuse, not duplication
//!
//! Auth-type inference, strategy validation and the cooldown TTL ladder already
//! live in `hermes_providers::credentials` (ported from the same Python source).
//! This module calls that core directly; it does not re-implement those rules.
//!
//! # PARTIAL — what stays Python-owned
//!
//! * Seeding from auth.json/.env, persistence and the token refresh POST (I/O).
//! * The full regex pattern redactor (`agent.redact::redact_sensitive_text`):
//!   only its deterministic known-secret pass is ported. A `PatternPassRequired`
//!   verdict tells the host to apply the pattern pass before emitting a diagnostic.
//! * `random` selection has no RNG here: the caller injects `random_pick_index`.
//! * `_GLOBAL_ENV_*`/home-pinning and the contextvar scope mechanics live in
//!   `agent.secret_scope`; [`binding_verdict`] is the strictly fail-closed
//!   credential-binding reduction, not a replacement for that reader.
//!
//! # Fail-closed rule
//!
//! An absent, invalid, terminal, cooling-down, expired or cross-profile
//! credential is NEVER selected and its value is NEVER in a verdict. The worst
//! a verdict reports is an opaque id in `denied`.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Python `credential_pool.CREDENTIAL_PERSIST_FAILED_REASON` plus the upstream
/// `_TERMINAL_AUTH_REASONS`: a terminal credential never re-enters rotation.
const TERMINAL_REASONS: [&str; 7] = [
    "token_invalidated",
    "token_revoked",
    "invalid_token",
    "invalid_grant",
    "unauthorized_client",
    "refresh_token_reused",
    "credential_persist_failed",
];
/// Python `credential_pool_errors._MIN_KNOWN_SECRET_LEN`.
const MIN_KNOWN_SECRET_LEN: usize = 8;
/// Opaque prefixes that tell the host a pattern redaction pass is still due.
const SECRET_PREFIXES: [&str; 4] = ["sk-", "xox", "ghp_", "Bearer "];

/// One injected pool row. No token/secret value is represented — only metadata
/// and an opaque format prefix (e.g. `sk-ant-oat`) for auth-type inference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialFact {
    /// Opaque row id, never a secret.
    pub id: String,
    /// Runtime provider id used for the strategy config lookup.
    pub provider: String,
    /// Opaque token shape prefix, e.g. `sk-ant-oat` or `""`.
    pub token_prefix: String,
    /// Stored auth type (`None`/empty → `api_key` after normalization).
    pub auth_type: Option<String>,
    /// `entry.priority`: lower is preferred on the `fill_first`/`round_robin` path.
    pub priority: i64,
    /// `entry.request_count`: the `least_used` baseline.
    pub request_count: i64,
    /// `entry.last_status`: `"ok"`, `"exhausted"`, `"dead"` (or `""`).
    pub status: String,
    /// `entry.last_error_code`, used for the TTL ladder.
    pub error_code: Option<i64>,
    /// Classified failure reason (`billing`, terminal reasons, ...).
    pub failure_reason: Option<String>,
    /// Injected epoch seconds from Python `_exhausted_until` (no clock here).
    pub exhausted_until: Option<i64>,
    /// Injected epoch seconds at which this credential expires.
    pub expires_at: Option<i64>,
    /// Profile that owns this credential (never inferred from the environment).
    pub owner_profile: String,
    /// Fail-closed validity of the row's material; `false` is never selected.
    pub valid: bool,
    /// Injected `is_stale_credential_error(...)` verdict.
    pub stale: bool,
}

impl Default for CredentialFact {
    fn default() -> Self {
        Self {
            id: String::new(),
            provider: String::new(),
            token_prefix: String::new(),
            auth_type: None,
            priority: 0,
            request_count: 0,
            status: "ok".to_string(),
            error_code: None,
            failure_reason: None,
            exhausted_until: None,
            expires_at: None,
            owner_profile: String::new(),
            valid: true,
            stale: false,
        }
    }
}

/// The profile scope the caller serves. A credential owned by another profile
/// is never usable here; a launch-profile credential is refused outright when
/// the caller serves a routed secondary profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopeFact {
    /// Profile this activity serves (`""` = no stamp → fail closed).
    pub served_profile: String,
    /// The process's launch profile (the only profile `os.environ` holds values for).
    pub launch_profile: String,
    /// `serves_routed_profile()`: this task runs for a profile other than launch.
    pub routed: bool,
    /// Caller stamps whose scope may be read (children inherit via `copy_context`).
    pub inherited_profiles: Vec<String>,
}

/// Inputs to the env-var routing decision. `key` is a name/path, never a value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvRoutingFact {
    /// Config key or env var name (e.g. `client_secret`, `OPENAI_API_KEY`).
    pub key: String,
    /// From `OPTIONAL_ENV_VARS.password=True` / `_is_secret_config_key`.
    pub is_secret: bool,
    /// Explicit env name supplied by the host; `None` = derive from an env-shaped key.
    pub env_name: Option<String>,
}

/// Inputs to the diagnostic-redaction decision. Known secrets are opaque.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RedactionFact {
    /// Text about to be logged/persisted.
    pub diagnostic: String,
    /// Values to mask verbatim before the host's pattern pass (never emitted).
    pub known_secrets: Vec<String>,
}

/// All inputs to a gateway-auth decision, supplied by the embedding host.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthFacts {
    /// Provider whose `credential_pool_strategies.<provider>` selects the strategy.
    pub provider: String,
    /// Injected config view (the real config/backend loader stays Python-owned).
    pub strategy_config: Option<Value>,
    /// Selectable pool rows (loaded/persisted by the host, never by this module).
    pub candidates: Vec<CredentialFact>,
    /// Scope of the activity asking for a credential.
    pub scope: ScopeFact,
    /// Injected epoch seconds; the module never reads a clock.
    pub now_seconds: i64,
    /// Injected RNG outcome for `random` strategy (no RNG in Rust).
    pub random_pick_index: Option<usize>,
    /// Whether the pool has <= 1 non-DEAD row (caps transient TTLs).
    pub sole_credential: bool,
    /// Credential to assess for rotation/binding; `None` fails closed.
    pub target: Option<CredentialFact>,
    /// Env-var routing inputs.
    pub env: EnvRoutingFact,
    /// Diagnostic-redaction inputs.
    pub diagnostic: RedactionFact,
}

/// Normalized auth type (Python `AUTH_TYPE_OAUTH` / `AUTH_TYPE_API_KEY` or a
/// stored plugin-defined type, passed through unchanged).
pub fn normalize_auth_type(facts: &CredentialFact) -> String {
    hermes_providers::credentials::normalize_pool_auth_type(
        &facts.provider,
        Some(facts.token_prefix.as_str()),
        facts.auth_type.as_deref(),
    )
}

/// Strategy name after validation and the `fill_first` fallback.
pub fn pool_strategy(facts: &AuthFacts) -> String {
    hermes_providers::credentials::pool_strategy(facts.strategy_config.as_ref(), &facts.provider)
}

/// Cooldown seconds from the existing `hermes_providers::credentials` core.
pub fn cooldown_ttl(facts: &AuthFacts, credential: &CredentialFact) -> i64 {
    hermes_providers::credentials::exhausted_ttl(
        credential.error_code,
        facts.sole_credential,
        credential.failure_reason.as_deref(),
    )
}

/// Result of the credential selection decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionVerdict {
    /// An in-scope, selectable credential was chosen.
    Selected,
    /// Usable credentials existed but were all owned by another profile.
    ScopeDenied,
    /// Every candidate was missing, exhausted, cooling down or expired.
    NoUsableCredential,
    /// Only invalid credentials were present; nothing is handed out.
    InvalidCredential,
}

/// Result of the rotation-eligibility decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RotationVerdict {
    /// No credential was supplied for assessment.
    Absent,
    /// Material is invalid; it cannot be rotated or used.
    Invalid,
    /// Terminal status/reason (`dead`, revoked, persist failure): never rotates.
    DeadTerminal,
    /// Still inside the exhaustion cooldown.
    CoolingDown,
    /// Expired (TTL or explicit `expires_at`): rotation is due; not selectable.
    Expired,
    /// A stale-credential error marked the row for refresh.
    RefreshDue,
    /// No rotation is due.
    Healthy,
}

/// Profile-binding verdict, strictly fail-closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingVerdict {
    /// Owned by the profile being served.
    Own,
    /// Owned by a profile whose scope this caller inherited.
    Inherited,
    /// A launch-profile credential was about to serve a routed secondary: denied.
    LaunchProfileLeak,
    /// Owned by an unrelated profile: denied.
    CrossProfile,
    /// Owner or served profile has no stamp: denied.
    Unscoped,
}

/// Where a config/env key is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvDestination {
    /// `.env` (secrets only, or a bare UPPER_SNAKE env-setting key).
    Dotenv,
    /// `config.yaml` (non-secret dotted/nested setting).
    ConfigYaml,
    /// Refused: a secret with no derivable env name must not reach config.yaml.
    Refused,
}

/// Why a key was routed where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvRouteReason {
    /// Secret names never go to config.yaml (`.env = SECRETS ONLY`).
    SecretOnly,
    /// `is_env_setting_key`: bare UPPER_SNAKE env-var setting.
    EnvSettingShape,
    /// Ordinary non-secret config key.
    ConfigSetting,
    /// Secret-shaped key with neither an explicit name nor an env shape.
    MissingEnvName,
}

/// Outcome of the known-secret redaction pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactionVerdict {
    /// At least one known secret was masked.
    Redacted,
    /// No known secret matched, but an opaque secret prefix was seen: the host
    /// must still apply `agent.redact::redact_sensitive_text`.
    PatternPassRequired,
    /// Nothing to redact by the rules this pure core owns.
    Clean,
}

/// Typed verdict of the selection decision. Contains opaque ids only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectionDecision {
    pub verdict: SelectionVerdict,
    pub selected_id: Option<String>,
    pub auth_type: String,
    pub strategy: String,
    /// Opaque ids of selectable, in-scope candidates, sorted lexicographically.
    pub considered: Vec<String>,
    /// Opaque ids of otherwise-usable candidates denied by scope, sorted.
    pub denied: Vec<String>,
}

/// Typed verdict of the rotation decision. Never carries token material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RotationDecision {
    pub verdict: RotationVerdict,
    pub eligible: bool,
    pub ttl_seconds: i64,
}

/// Typed verdict of the env-routing decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvRouteDecision {
    pub destination: EnvDestination,
    pub reason: EnvRouteReason,
    pub env_name: Option<String>,
}

/// Typed verdict of the diagnostic-redaction decision. The redacted text is
/// guaranteed not to contain any injected known secret of length >= 8.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RedactionDecision {
    pub verdict: RedactionVerdict,
    pub redacted_diagnostic: String,
    pub replaced_count: usize,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayAuthVerdict {
    pub selection: SelectionDecision,
    pub rotation: RotationDecision,
    pub binding: BindingVerdict,
    pub env_route: EnvRouteDecision,
    pub redaction: RedactionDecision,
}

/// Profile-scope binding: a launch-profile credential must never serve a routed
/// secondary profile, and an unstamped owner/caller is always denied.
pub fn binding_verdict(owner_profile: &str, scope: &ScopeFact) -> BindingVerdict {
    if owner_profile.is_empty() || scope.served_profile.is_empty() {
        return BindingVerdict::Unscoped;
    }
    if owner_profile == scope.served_profile {
        return BindingVerdict::Own;
    }
    if scope
        .inherited_profiles
        .iter()
        .any(|profile| profile == owner_profile)
    {
        return BindingVerdict::Inherited;
    }
    if scope.routed && owner_profile == scope.launch_profile {
        return BindingVerdict::LaunchProfileLeak;
    }
    BindingVerdict::CrossProfile
}

/// Rotation eligibility: expiry, failure/stale and cooldown, in Python's order.
/// A credential that is due for rotation (`Expired`) is deliberately NOT
/// selectable — the host must refresh it before handing out any secret.
pub fn rotation(fact: Option<&CredentialFact>, facts: &AuthFacts) -> RotationDecision {
    let Some(entry) = fact else {
        return RotationDecision {
            verdict: RotationVerdict::Absent,
            eligible: false,
            ttl_seconds: 0,
        };
    };
    let ttl_seconds = cooldown_ttl(facts, entry);
    let reason = entry.failure_reason.as_deref();
    let verdict = if !entry.valid {
        RotationVerdict::Invalid
    } else if entry.status == "dead" || reason.is_some_and(|r| TERMINAL_REASONS.contains(&r)) {
        RotationVerdict::DeadTerminal
    } else if entry.status == "exhausted"
        && entry
            .exhausted_until
            .is_some_and(|until| until > facts.now_seconds)
    {
        RotationVerdict::CoolingDown
    } else if entry.expires_at.is_some_and(|at| at <= facts.now_seconds) {
        RotationVerdict::Expired
    } else if entry.stale {
        RotationVerdict::RefreshDue
    } else if entry.status == "exhausted" {
        RotationVerdict::Expired
    } else {
        RotationVerdict::Healthy
    };
    RotationDecision {
        verdict,
        eligible: matches!(
            verdict,
            RotationVerdict::Expired | RotationVerdict::RefreshDue
        ),
        ttl_seconds,
    }
}

fn selectable(decision: &RotationDecision) -> bool {
    matches!(
        decision.verdict,
        RotationVerdict::Healthy | RotationVerdict::RefreshDue
    )
}

/// Credential selection by auth type, TTL/rotation state and strategy.
/// Ordering is deterministic: candidates are sorted by `(priority, id)` and
/// reported ids are sorted, so no set/hash iteration order leaks into a verdict.
pub fn select_credential(facts: &AuthFacts) -> SelectionDecision {
    let strategy = pool_strategy(facts);
    let mut ordered: Vec<&CredentialFact> = facts.candidates.iter().collect();
    ordered.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

    let mut considered: Vec<&CredentialFact> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    let mut invalid: Vec<String> = Vec::new();
    for entry in ordered {
        let rotation_decision = rotation(Some(entry), facts);
        if entry.valid && selectable(&rotation_decision) {
            match binding_verdict(&entry.owner_profile, &facts.scope) {
                BindingVerdict::Own | BindingVerdict::Inherited => considered.push(entry),
                _ => denied.push(entry.id.clone()),
            }
        } else if !entry.valid {
            invalid.push(entry.id.clone());
        }
    }
    // `considered` KEEPS the deterministic (priority, id) order used by the
    // strategy pick; only the reported ids are sorted, so no hash/set order
    // leaks into the verdict.
    let mut considered_ids: Vec<String> = considered.iter().map(|entry| entry.id.clone()).collect();
    considered_ids.sort();
    denied.sort();
    invalid.sort();

    let chosen: Option<&&CredentialFact> = if strategy == "least_used" {
        considered.iter().min_by(|a, b| {
            (a.request_count, a.priority, &a.id).cmp(&(b.request_count, b.priority, &b.id))
        })
    } else if strategy == "random" && !considered.is_empty() {
        let index = facts.random_pick_index.unwrap_or(0) % considered.len();
        considered.get(index)
    } else {
        considered.first()
    };
    let chosen = chosen.copied();

    if let Some(entry) = chosen {
        SelectionDecision {
            verdict: SelectionVerdict::Selected,
            selected_id: Some(entry.id.clone()),
            auth_type: normalize_auth_type(entry),
            strategy,
            considered: considered_ids,
            denied,
        }
    } else {
        let verdict = if !denied.is_empty() {
            SelectionVerdict::ScopeDenied
        } else if !invalid.is_empty() {
            SelectionVerdict::InvalidCredential
        } else {
            SelectionVerdict::NoUsableCredential
        };
        SelectionDecision {
            verdict,
            selected_id: None,
            auth_type: String::new(),
            strategy,
            considered: Vec::new(),
            denied,
        }
    }
}

/// Bare `UPPER_SNAKE` env shape (`config_env_routing._ENV_SHAPE_RE`), case-sensitive.
fn is_env_shape(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() => {
            chars.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
        }
        _ => false,
    }
}

/// Secret names route to `.env` only; a secret with no derivable env name is
/// refused rather than written into `config.yaml`. Non-secret bare UPPER_SNAKE
/// keys are env-var settings (real Python `is_env_setting_key`); other keys are
/// ordinary `config.yaml` settings.
pub fn route_env(fact: &EnvRoutingFact) -> EnvRouteDecision {
    let env_shape = is_env_shape(&fact.key);
    let derived = fact
        .env_name
        .clone()
        .or_else(|| env_shape.then(|| fact.key.clone()));
    if fact.is_secret {
        return match derived {
            Some(name) => EnvRouteDecision {
                destination: EnvDestination::Dotenv,
                reason: EnvRouteReason::SecretOnly,
                env_name: Some(name),
            },
            None => EnvRouteDecision {
                destination: EnvDestination::Refused,
                reason: EnvRouteReason::MissingEnvName,
                env_name: None,
            },
        };
    }
    if env_shape {
        EnvRouteDecision {
            destination: EnvDestination::Dotenv,
            reason: EnvRouteReason::EnvSettingShape,
            env_name: Some(fact.key.clone()),
        }
    } else {
        EnvRouteDecision {
            destination: EnvDestination::ConfigYaml,
            reason: EnvRouteReason::ConfigSetting,
            env_name: None,
        }
    }
}

/// Known-secret mask pass of `redact_error_text`, with deterministic ordering.
/// The full regex pattern pass stays host-side; a `PatternPassRequired` verdict
/// signals that it is still due. No known secret is ever present in the output.
pub fn redact_diagnostic(fact: &RedactionFact) -> RedactionDecision {
    let mut secrets: Vec<String> = fact
        .known_secrets
        .iter()
        .map(|value| value.trim().to_string())
        .filter(|value| value.chars().count() >= MIN_KNOWN_SECRET_LEN)
        .collect();
    secrets.sort_by(|a, b| {
        b.chars()
            .count()
            .cmp(&a.chars().count())
            .then_with(|| a.cmp(b))
    });
    secrets.dedup();

    let mut text = fact.diagnostic.clone();
    let mut replaced_count = 0usize;
    for secret in &secrets {
        let found = text.matches(secret).count();
        if found > 0 {
            text = text.replace(secret, "***");
            replaced_count += found;
        }
    }
    let verdict = if replaced_count > 0 {
        RedactionVerdict::Redacted
    } else if SECRET_PREFIXES
        .iter()
        .any(|prefix| fact.diagnostic.contains(prefix))
    {
        RedactionVerdict::PatternPassRequired
    } else {
        RedactionVerdict::Clean
    };
    RedactionDecision {
        verdict,
        redacted_diagnostic: text,
        replaced_count,
    }
}

/// Deterministic subset of `is_redacted_credential_value`: marker words,
/// `***`/stars and `...`/`…` display shapes. A redacted display value is not a
/// usable credential and must never be written back as one.
pub fn is_redacted_value(value: &str) -> bool {
    let candidate = value.trim().trim_matches(|ch| ch == '"' || ch == '\'');
    let lowered = candidate.to_ascii_lowercase();
    if lowered == "redacted"
        || lowered == "[redacted]"
        || lowered == "<redacted>"
        || lowered == "(redacted)"
        || lowered.starts_with("«redacted")
        || lowered.starts_with("[redacted")
    {
        return true;
    }
    stars_shape(candidate) || ellipsis_shape(candidate)
}

fn stars_shape(candidate: &str) -> bool {
    let stars = candidate.bytes().take_while(|byte| *byte == b'*').count();
    if stars < 3 {
        return false;
    }
    let tail = &candidate[stars..];
    tail.chars().count() <= 4 && !tail.chars().any(char::is_whitespace)
}

fn ellipsis_shape(candidate: &str) -> bool {
    for marker in ["...", "…"] {
        let Some(position) = candidate.find(marker) else {
            continue;
        };
        let tail_start = position + marker.len();
        if candidate[tail_start..].contains(marker) {
            continue;
        }
        let head = &candidate[..position];
        let tail = &candidate[tail_start..];
        if head.chars().count() <= 8
            && !head.chars().any(char::is_whitespace)
            && tail.chars().count() <= 4
            && !tail.chars().any(char::is_whitespace)
        {
            return true;
        }
    }
    false
}

/// Compose every decision into one typed, byte-replayable verdict.
pub fn decide(facts: &AuthFacts) -> GatewayAuthVerdict {
    let selection = select_credential(facts);
    let rotation_decision = rotation(facts.target.as_ref(), facts);
    let binding = facts
        .target
        .as_ref()
        .map(|entry| binding_verdict(&entry.owner_profile, &facts.scope))
        .unwrap_or(BindingVerdict::Unscoped);
    GatewayAuthVerdict {
        selection,
        rotation: rotation_decision,
        binding,
        env_route: route_env(&facts.env),
        redaction: redact_diagnostic(&facts.diagnostic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_facts_fail_closed_without_emitting_material() {
        let verdict = decide(&AuthFacts::default());
        assert_eq!(
            verdict.selection.verdict,
            SelectionVerdict::NoUsableCredential
        );
        assert!(verdict.selection.selected_id.is_none());
        assert_eq!(verdict.rotation.verdict, RotationVerdict::Absent);
        assert_eq!(verdict.binding, BindingVerdict::Unscoped);
        let wire = serde_json::to_string(&verdict).expect("verdict serializes");
        assert!(!wire.contains("access_token"));
        assert!(!wire.contains("refresh_token"));
    }

    #[test]
    fn launch_profile_credential_never_serves_a_routed_secondary() {
        let mut facts = AuthFacts {
            scope: ScopeFact {
                served_profile: "alpha".to_string(),
                launch_profile: "default".to_string(),
                routed: true,
                inherited_profiles: Vec::new(),
            },
            ..AuthFacts::default()
        };
        facts.candidates.push(CredentialFact {
            id: "launch".to_string(),
            owner_profile: "default".to_string(),
            ..CredentialFact::default()
        });
        facts.target = Some(CredentialFact {
            id: "launch".to_string(),
            owner_profile: "default".to_string(),
            ..CredentialFact::default()
        });
        let verdict = decide(&facts);
        assert_eq!(verdict.selection.verdict, SelectionVerdict::ScopeDenied);
        assert_eq!(verdict.selection.denied, vec!["launch".to_string()]);
        assert_eq!(verdict.binding, BindingVerdict::LaunchProfileLeak);
        assert!(verdict.selection.selected_id.is_none());
    }

    #[test]
    fn expired_credential_is_rotation_due_but_not_selected() {
        let mut facts = AuthFacts {
            now_seconds: 1_800_000_000,
            ..AuthFacts::default()
        };
        let expired = CredentialFact {
            id: "stale-jwt".to_string(),
            expires_at: Some(1_799_999_999),
            ..CredentialFact::default()
        };
        facts.candidates.push(expired.clone());
        facts.target = Some(expired);
        let verdict = decide(&facts);
        assert_eq!(verdict.rotation.verdict, RotationVerdict::Expired);
        assert!(verdict.rotation.eligible);
        assert_eq!(
            verdict.selection.verdict,
            SelectionVerdict::NoUsableCredential
        );
    }

    #[test]
    fn redaction_never_emits_a_known_secret() {
        let decision = redact_diagnostic(&RedactionFact {
            diagnostic: "Invalid API key sk-ant-OPAQUE12345".to_string(),
            known_secrets: vec!["sk-ant-OPAQUE12345".to_string()],
        });
        assert_eq!(decision.verdict, RedactionVerdict::Redacted);
        assert_eq!(decision.redacted_diagnostic, "Invalid API key ***");
        assert!(!decision.redacted_diagnostic.contains("sk-ant-OPAQUE12345"));
    }

    #[test]
    fn reuse_of_existing_credentials_core_and_defaults() {
        let facts = AuthFacts {
            strategy_config: Some(json!({"credential_pool_strategies": {"openai": "BOGUS"}})),
            ..AuthFacts::default()
        };
        assert_eq!(pool_strategy(&facts), "fill_first");
        let oat = CredentialFact {
            provider: "anthropic".to_string(),
            token_prefix: "sk-ant-oat-x".to_string(),
            ..CredentialFact::default()
        };
        assert_eq!(normalize_auth_type(&oat), "oauth");
        assert_eq!(
            cooldown_ttl(
                &facts,
                &CredentialFact {
                    error_code: Some(429),
                    ..CredentialFact::default()
                }
            ),
            3600
        );
        assert!(is_redacted_value("sk-pro...WXYZ"));
        assert!(!is_redacted_value("sk-prod-real-key-1234"));
    }
}
