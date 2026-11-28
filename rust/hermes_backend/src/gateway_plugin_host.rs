//! Pure decision core for the plugin host / loader / published-API boundary.
//!
//! Source of truth (all read with `ast` by `migration/gen_gateway_plugin_host_fixtures.py`,
//! never imported at runtime):
//!   * `hermes_cli/plugin_host.py` — parent-side host lifecycle, `ctx` replay and the
//!     `HOST_UNSUPPORTED_CTX_METHODS` / skipped / reserved-method refusal, the restart budget,
//!     generation stamping and the secret-scope handoff into the child environment.
//!   * `hermes_cli/plugin_isolation.py` — `isolation_mode` / `in_process_import_refusal`,
//!     `HOST_UNSUPPORTED_CTX_METHODS`, `HOST_SKIPPED_CTX_METHODS`, `HOST_REMOTE_FACADES`,
//!     `HOST_OBJECT_BASES`, `HOST_DEGRADED_HOOKS` and `HERMES_PLUGIN_HOST_PROCESS`.
//!   * `hermes_cli/plugins_manifest.py` — `_VALID_PLUGIN_KINDS`, `_manifest_kind` and
//!     `_detect_kind_from_source` (undeclared providers are auto-detected, unknown kinds
//!     are warned and coerced to `standalone`).
//!   * `plugins/plugin_loader.py` — `load_plugin_module` import-safety and the
//!     `_PLUGIN_NAME_RE` directory-name guard.
//!   * `hermes_cli/plugins_load_guard.py` — the frozen registrar surface guarded after an
//!     abandoned load.
//!   * `hermes_cli/plugins_transaction.py` — the staged publish phases and their rollback.
//!   * `hermes_cli/plugin_validate_private_imports.py` / `scripts/boundary_lint.py` /
//!     `hermes_cli/data/plugin_api.json` — the published-API test and the boundary baseline.
//!   * `plugins/AGENTS.md` — "plugins never touch core" and the host invariants.
//!
//! This is deliberately **additive** to `plugin_host.rs`, which freezes the manifest/catalog
//! contract. Nothing here re-parses a manifest or replays the catalog/install-plan; it consumes
//! injected facts and returns typed verdicts only.
//!
//! # Purity / partiality contract
//!
//! No filesystem, environment, clock, config, network, subprocess, process-global or plugin
//! state is read. Every input is an injected fact, so the Python mirror replays the same cases
//! byte-for-byte. No plugin module is loaded or executed. A boundary violation or an import of
//! an unpublished core name always fails closed.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ── Pinned vocabulary (asserted against the Python sources by the generator) ────────────────

/// `plugin_isolation.py::ISOLATION_IN_PROCESS`.
pub const ISOLATION_IN_PROCESS: &str = "in_process";
/// `plugin_isolation.py::ISOLATION_HOST`.
pub const ISOLATION_HOST: &str = "host";
/// `plugin_isolation.py::HOST_PROCESS_ENV` — a host never spawns a host.
pub const HOST_PROCESS_ENV: &str = "HERMES_PLUGIN_HOST_PROCESS";

/// `plugins_manifest.py::_VALID_PLUGIN_KINDS`, sorted for deterministic comparison.
pub const VALID_PLUGIN_KINDS: &[&str] = &[
    "backend",
    "exclusive",
    "model-provider",
    "platform",
    "standalone",
];
/// `plugins_manifest.py::_detect_kind_from_source` can only yield these two kinds.
pub const DETECTABLE_KINDS: &[&str] = &["exclusive", "model-provider"];

/// `plugin_isolation.py::HOST_UNSUPPORTED_CTX_METHODS` keys, sorted.
pub const HOST_UNSUPPORTED_CTX_METHODS: &[&str] = &[
    "apost_message",
    "fork_session",
    "post_message",
    "register_approval_transport",
    "register_browser_page_backend",
    "register_dashboard_auth_provider",
    "register_login_backend",
    "register_platform",
    "register_platform_handler",
    "register_slack_action_handler",
    "register_telegram_handler",
];
/// `plugin_isolation.py::HOST_SKIPPED_CTX_METHODS` keys.
pub const HOST_SKIPPED_CTX_METHODS: &[&str] = &["register_cli_command"];
/// `plugin_isolation.py::HOST_REMOTE_FACADES`, sorted.
pub const HOST_REMOTE_FACADES: &[&str] = &[
    "delegation_backends",
    "llm",
    "platform_actions",
    "state",
    "subagent_lifecycle",
];
/// `plugin_isolation.py::HOST_OBJECT_BASES` keys, sorted.
pub const HOST_OBJECT_BASES: &[&str] = &[
    "register_browser_provider",
    "register_context_engine",
    "register_context_reference",
    "register_delegation_provider",
    "register_image_gen_provider",
    "register_memory_provider",
    "register_secret_source",
    "register_terminal_environment_provider",
    "register_transcription_provider",
    "register_tts_provider",
    "register_video_gen_provider",
    "register_web_search_provider",
];
/// `plugin_isolation.py::HOST_DEGRADED_HOOKS` keys.
pub const HOST_DEGRADED_HOOKS: &[&str] = &["pre_gateway_dispatch"];
/// Refused by `plugin_host.py::_serve_ctx` in addition to the isolation tables.
pub const HOST_CTX_RESERVED: &[&str] = &["on_unload", "spawn_task"];
/// `plugin_host.py::_RESTART_BUDGET` / `_RESTART_WINDOW_SECS`.
pub const RESTART_BUDGET: u32 = 3;
pub const RESTART_WINDOW_SECS: u32 = 600;

/// `plugins_transaction.py::update_plugin` publication order. Every refusal stops before
/// `publish`; each completed mutating phase has a deterministic rollback step.
pub const TXN_PHASES: &[&str] = &[
    "stage",
    "carry_user_files",
    "read_manifest",
    "surface_gate",
    "name_check",
    "manifest_version",
    "scan",
    "copy_examples",
    "dependencies",
    "digest_check",
    "publish",
    "verify",
];

fn contains(haystack: &[&str], needle: &str) -> bool {
    haystack.contains(&needle)
}

// ── Facts (injected, serde-deserializable) ──────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginFact {
    pub name: String,
    pub kind: String,
    pub kind_declared: bool,
    pub detected_kind: String,
    pub source: String,
    pub enabled: bool,
    pub disabled: bool,
    pub removed: bool,
    pub allow_removed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IsolationFact {
    pub mode: String,
    pub host_process: bool,
    pub routed_to_host: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EntrypointFact {
    pub name: String,
    pub module_name: String,
    pub entry: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CtxFact {
    pub snapshot_methods: Vec<String>,
    pub called_method: String,
    pub written_fields: Vec<String>,
    pub registration_kind: String,
    pub registration_method: String,
    pub registration_name: String,
    pub capability: String,
    pub granted_capabilities: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretFact {
    pub multiplex_active: bool,
    pub bound_profile: String,
    pub caller_profile: String,
    pub inherited_profiles: Vec<String>,
    pub requested_key: String,
    pub available_keys: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportFact {
    pub module: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoundaryFact {
    pub published_entries: Vec<String>,
    pub imports: Vec<ImportFact>,
    pub core_files_touched: Vec<String>,
    pub baseline_count: u32,
    pub observed_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransactionFact {
    pub operation: String,
    pub phases_done: Vec<String>,
    pub failure_phase: String,
    pub target_exists: bool,
    pub dependency_change: bool,
    pub interactive: bool,
    pub require_consent: bool,
    pub assume_consent: bool,
    pub pinned: bool,
    pub explicit_ref: bool,
    pub checkout_owned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginHostFacts {
    pub plugin: PluginFact,
    pub isolation: IsolationFact,
    pub entrypoint: EntrypointFact,
    pub ctx: CtxFact,
    pub secret: SecretFact,
    pub boundary: BoundaryFact,
    pub transaction: TransactionFact,
}

impl PluginHostFacts {
    /// Build facts from a fixture value; absent or mistyped fields fall back to the Python
    /// defaults (empty / false / zero). No I/O and no panics.
    pub fn from_value(value: &Value) -> Self {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }
}

// ── Verdicts (typed, serialized byte-exactly into fixtures) ─────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindVerdict {
    pub normalized: String,
    pub valid: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnableVerdict {
    pub active: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IsolationVerdict {
    pub resolved_mode: String,
    pub user_code_host_required: bool,
    pub import_allowed: bool,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntrypointVerdict {
    pub name_valid: bool,
    pub module_valid: bool,
    pub entry_valid: bool,
    pub resolved: bool,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CtxVerdict {
    pub snapshot_count: usize,
    pub method: String,
    pub method_class: String,
    pub method_allowed: bool,
    pub frozen_violations: Vec<String>,
    pub registration_allowed: bool,
    pub registration_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretVerdict {
    pub verdict: String,
    pub key_available: bool,
    pub handoff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoundaryVerdict {
    pub allowed: bool,
    pub denied_imports: Vec<String>,
    pub core_touch_refusal: bool,
    pub lint_regression: bool,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransactionVerdict {
    pub phases: Vec<String>,
    pub rollback: Vec<String>,
    pub committed: bool,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginHostVerdict {
    pub kind: KindVerdict,
    pub enable: EnableVerdict,
    pub isolation: IsolationVerdict,
    pub entrypoint: EntrypointVerdict,
    pub ctx: CtxVerdict,
    pub secret: SecretVerdict,
    pub boundary: BoundaryVerdict,
    pub transaction: TransactionVerdict,
    pub fail_closed: bool,
    pub reasons: Vec<String>,
}

// ── Pure helpers ─────────────────────────────────────────────────────────────────────────────

/// `plugins/plugin_loader.py::_PLUGIN_NAME_RE`: `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`.
pub fn valid_plugin_name(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
}

fn valid_identifier(part: &str) -> bool {
    let bytes = part.as_bytes();
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
}

fn valid_module_name(raw: &str) -> bool {
    !raw.is_empty() && raw.split('.').all(valid_identifier)
}

fn valid_entry(raw: &str) -> bool {
    if raw.is_empty() {
        return true;
    }
    match raw.split_once(':') {
        Some((module, attr)) => {
            !module.is_empty()
                && (module.ends_with(".py") || valid_module_name(module))
                && valid_identifier(attr)
        }
        None => false,
    }
}

fn normalize_isolation(raw: &str, host_process: bool) -> String {
    if host_process {
        // A host never spawns a host: plugin code is already outside Hermes there.
        return ISOLATION_IN_PROCESS.to_string();
    }
    let mode = raw.trim().to_lowercase().replace('-', "_");
    if mode == ISOLATION_HOST || mode == ISOLATION_IN_PROCESS {
        mode
    } else {
        ISOLATION_IN_PROCESS.to_string()
    }
}

fn normalize_kind(fact: &PluginFact) -> (String, String) {
    if !fact.kind_declared {
        if contains(DETECTABLE_KINDS, fact.detected_kind.trim()) {
            return (
                fact.detected_kind.trim().to_string(),
                "auto_detected".to_string(),
            );
        }
        return ("standalone".to_string(), "defaulted".to_string());
    }
    let declared = fact.kind.trim().to_lowercase();
    if contains(VALID_PLUGIN_KINDS, &declared) {
        (declared, "declared".to_string())
    } else {
        ("standalone".to_string(), "unknown_defaulted".to_string())
    }
}

fn classify_method(method: &str, snapshot: &[String], in_host: bool) -> (String, bool) {
    if method.is_empty()
        || method.starts_with('_')
        || !snapshot.iter().any(|name| name.as_str() == method)
    {
        return ("not_snapshot".to_string(), false);
    }
    if contains(HOST_CTX_RESERVED, method) {
        return ("host_refused".to_string(), false);
    }
    if contains(HOST_UNSUPPORTED_CTX_METHODS, method) {
        return (
            if in_host {
                "unsupported".to_string()
            } else {
                "public".to_string()
            },
            !in_host,
        );
    }
    if contains(HOST_SKIPPED_CTX_METHODS, method) {
        return (
            if in_host {
                "skipped".to_string()
            } else {
                "public".to_string()
            },
            true,
        );
    }
    if contains(HOST_DEGRADED_HOOKS, method) {
        return ("degraded".to_string(), true);
    }
    ("public".to_string(), true)
}

/// `plugin_validate_private_imports.py::_private_target`: a module entry allows the module and its
/// non-underscore names; `module:Name` allows exactly one name; everything else is unpublished.
pub fn api_import_allowed(module: &str, name: &str, published: &BTreeSet<String>) -> bool {
    if name.is_empty() {
        return published.contains(module);
    }
    if published.contains(&format!("{module}.{name}")) {
        return true;
    }
    if published.contains(&format!("{module}:{name}")) {
        return true;
    }
    published.contains(module) && !name.starts_with('_')
}

fn rollback_step(phase: &str) -> Option<&'static str> {
    match phase {
        "publish" => Some("restore_target"),
        "dependencies" => Some("restore_venv"),
        "carry_user_files" => Some("drop_carried_files"),
        "stage" => Some("discard_staged"),
        _ => None,
    }
}

// ── The single pure decision ─────────────────────────────────────────────────────────────────

pub fn decide(facts: &PluginHostFacts) -> PluginHostVerdict {
    let mut reasons: BTreeSet<String> = BTreeSet::new();

    // 1. Kind registration / validation. Unknown kinds are coerced to `standalone`, never trusted.
    let (kind_name, kind_reason) = normalize_kind(&facts.plugin);
    let kind = KindVerdict {
        valid: kind_reason != "unknown_defaulted",
        normalized: kind_name,
        reason: kind_reason,
    };
    if !kind.valid {
        reasons.insert("kind:unknown_defaulted".to_string());
    }

    // 2. Enable / disable gates. The catalog remove-list refuses every surface unless the
    // installer-owned record carries `allow_removed`; an explicit disable always wins.
    let (enable_active, enable_reason) = if facts.plugin.removed && !facts.plugin.allow_removed {
        (false, "removed_refused")
    } else if facts.plugin.disabled {
        (false, "disabled")
    } else if facts.plugin.enabled {
        (true, "enabled")
    } else {
        (false, "inactive")
    };
    let enable = EnableVerdict {
        active: enable_active,
        reason: enable_reason.to_string(),
    };
    if !enable.active {
        reasons.insert(format!("enable:{}", enable.reason));
    }

    // 3. Isolation mode and import-safety. Bundled code always passes; user code in `host`
    // mode must route to the host or refuse in Hermes.
    let resolved_mode = normalize_isolation(&facts.isolation.mode, facts.isolation.host_process);
    let host_required = resolved_mode == ISOLATION_HOST;
    let user_code = facts.plugin.source != "bundled";
    let isolation_refusal = if user_code && host_required {
        "in_process_user_import_refused".to_string()
    } else {
        String::new()
    };
    let isolation = IsolationVerdict {
        resolved_mode: resolved_mode.clone(),
        user_code_host_required: host_required,
        import_allowed: isolation_refusal.is_empty(),
        refusal: isolation_refusal,
    };
    if !isolation.import_allowed {
        reasons.insert("isolation:import_refused".to_string());
    }

    // 4. Entrypoint resolution: safe directory name, dotted module, `file.py:attr` entry, and a
    // host-routed import when user code is pinned to the host.
    let name_valid = valid_plugin_name(&facts.entrypoint.name);
    let module_valid = valid_module_name(&facts.entrypoint.module_name);
    let entry_valid = valid_entry(&facts.entrypoint.entry);
    let mut entry_refusals: Vec<String> = Vec::new();
    if !name_valid {
        entry_refusals.push("invalid_plugin_name".to_string());
    }
    if !module_valid {
        entry_refusals.push("invalid_module_name".to_string());
    }
    if !entry_valid {
        entry_refusals.push("invalid_entrypoint".to_string());
    }
    if host_required && user_code && !facts.isolation.routed_to_host {
        entry_refusals.push("unrouted_user_import".to_string());
    }
    let entrypoint = EntrypointVerdict {
        name_valid,
        module_valid,
        entry_valid,
        resolved: entry_refusals.is_empty(),
        refusal: entry_refusals.join(","),
    };
    if !entrypoint.resolved {
        reasons.insert(format!("entrypoint:{}", entrypoint.refusal));
    }

    // 5. Frozen `ctx` snapshot and registrar enforcement. Only names in the frozen snapshot
    // may be reached; private/reserved names are refused and violations are reported sorted.
    let in_host = host_required;
    let (method_class, method_allowed) = classify_method(
        &facts.ctx.called_method,
        &facts.ctx.snapshot_methods,
        in_host,
    );
    let frozen: BTreeSet<String> = facts
        .ctx
        .written_fields
        .iter()
        .filter(|field| {
            field.starts_with('_')
                || contains(HOST_CTX_RESERVED, field.as_str())
                || !facts
                    .ctx
                    .snapshot_methods
                    .iter()
                    .any(|name| name.as_str() == field.as_str())
        })
        .cloned()
        .collect();
    let frozen_violations: Vec<String> = frozen.into_iter().collect();

    let known_registration = matches!(
        facts.ctx.registration_kind.as_str(),
        "tool" | "command" | "hook" | "provider" | "locale"
    );
    let (registration_allowed, registration_reason) = if facts.ctx.registration_method.is_empty() {
        (false, "no_registration".to_string())
    } else if !known_registration {
        (false, "unknown_registration_kind".to_string())
    } else if !facts
        .ctx
        .snapshot_methods
        .iter()
        .any(|name| name.as_str() == facts.ctx.registration_method.as_str())
    {
        (false, "not_in_snapshot".to_string())
    } else {
        let (class, _allowed) = classify_method(
            &facts.ctx.registration_method,
            &facts.ctx.snapshot_methods,
            in_host,
        );
        match class.as_str() {
            "not_snapshot" | "host_refused" | "unsupported" => {
                (false, "method_unsupported".to_string())
            }
            "skipped" => (false, "skipped_in_host".to_string()),
            "degraded" => (false, "degraded_in_host".to_string()),
            _ if facts.ctx.registration_kind == "tool"
                && facts.ctx.capability == "tools.override"
                && !facts
                    .ctx
                    .granted_capabilities
                    .iter()
                    .any(|capability| capability.as_str() == "tools.override") =>
            {
                (false, "capability_not_granted".to_string())
            }
            _ if facts.ctx.registration_kind == "provider"
                && !contains(HOST_OBJECT_BASES, facts.ctx.registration_method.as_str()) =>
            {
                (false, "no_object_base".to_string())
            }
            _ => (true, "registered".to_string()),
        }
    };
    let ctx = CtxVerdict {
        snapshot_count: facts.ctx.snapshot_methods.len(),
        method: facts.ctx.called_method.clone(),
        method_class,
        method_allowed,
        frozen_violations,
        registration_allowed,
        registration_reason: registration_reason.clone(),
    };
    if !ctx.method_allowed {
        reasons.insert(format!("ctx:{}", ctx.method_class));
    }
    if !ctx.frozen_violations.is_empty() {
        reasons.insert("ctx:frozen_fields".to_string());
    }
    if !ctx.registration_allowed {
        reasons.insert(format!("registration:{}", registration_reason));
    }

    // 6. Secret-scope handoff: never hand a plugin a secret outside its own bound scope.
    let bound = !facts.secret.bound_profile.is_empty();
    let caller = !facts.secret.caller_profile.is_empty();
    let cross_profile = bound
        && caller
        && facts.secret.bound_profile != facts.secret.caller_profile
        && !facts
            .secret
            .inherited_profiles
            .iter()
            .any(|profile| profile.as_str() == facts.secret.caller_profile.as_str());
    let (secret_verdict, key_available, handoff) = if cross_profile {
        ("cross_profile_denied", false, "refused")
    } else if facts.secret.multiplex_active && !bound {
        ("unscoped", false, "refused")
    } else if !facts.secret.multiplex_active && !bound {
        ("multiplex_inactive", false, "refused")
    } else {
        let hit = facts
            .secret
            .available_keys
            .iter()
            .any(|key| key.as_str() == facts.secret.requested_key.as_str());
        ("granted", hit, "profile_scope")
    };
    let secret = SecretVerdict {
        verdict: secret_verdict.to_string(),
        key_available,
        handoff: handoff.to_string(),
    };
    if handoff == "refused" {
        reasons.insert(format!("secret:{}", secret.verdict));
    }

    // 7. Boundary lint / published API: a plugin touching core files or importing an
    // unpublished core name is refused, and a baseline regression fails the check.
    let published: BTreeSet<String> = facts.boundary.published_entries.iter().cloned().collect();
    let denied: BTreeSet<String> = facts
        .boundary
        .imports
        .iter()
        .filter(|import| !api_import_allowed(&import.module, &import.name, &published))
        .map(|import| {
            if import.name.is_empty() {
                import.module.clone()
            } else {
                format!("{}.{}", import.module, import.name)
            }
        })
        .collect();
    let denied_imports: Vec<String> = denied.into_iter().collect();
    let core_touch_refusal = !facts.boundary.core_files_touched.is_empty();
    let lint_regression = facts.boundary.observed_count > facts.boundary.baseline_count;
    let boundary_refusal = if core_touch_refusal {
        "core_file_touch".to_string()
    } else if lint_regression {
        "lint_regression".to_string()
    } else {
        denied_imports.first().cloned().unwrap_or_default()
    };
    let boundary = BoundaryVerdict {
        allowed: denied_imports.is_empty() && !core_touch_refusal && !lint_regression,
        denied_imports,
        core_touch_refusal,
        lint_regression,
        refusal: boundary_refusal.clone(),
    };
    if !boundary.allowed {
        reasons.insert(format!("boundary:{}", boundary_refusal));
    }

    // 8. Install / uninstall transaction phases and deterministic rollback. The live tree is
    // only committed when every phase completed and no refusal gate fired.
    let mut txn_refusal = String::new();
    if facts.transaction.pinned
        && !facts.transaction.explicit_ref
        && facts.transaction.operation == "update"
    {
        txn_refusal = "pinned_refusal".to_string();
    } else if !facts.transaction.checkout_owned {
        txn_refusal = "no_owned_checkout".to_string();
    } else if facts.transaction.dependency_change
        && !facts.transaction.interactive
        && !facts.transaction.assume_consent
    {
        txn_refusal = "dependency_consent_required".to_string();
    } else if facts.transaction.require_consent
        && !facts.transaction.assume_consent
        && !facts.transaction.interactive
        && facts.transaction.target_exists
    {
        txn_refusal = "active_replacement_consent_required".to_string();
    } else if !facts.transaction.failure_phase.is_empty() {
        txn_refusal = format!("phase_failed:{}", facts.transaction.failure_phase);
    }

    let stop_at = if txn_refusal.starts_with("phase_failed:") {
        let failed = txn_refusal.strip_prefix("phase_failed:").unwrap_or("");
        TXN_PHASES
            .iter()
            .position(|phase| *phase == failed)
            .unwrap_or(0)
            + 1
    } else if txn_refusal.is_empty() {
        TXN_PHASES.len()
    } else {
        0
    };
    let done: BTreeSet<&str> = facts
        .transaction
        .phases_done
        .iter()
        .map(String::as_str)
        .collect();
    // Only recorded phases that ran before the refusal are real; the fixed phase order makes
    // the result deterministic regardless of the order facts arrived in.
    let phases: Vec<String> = TXN_PHASES
        .iter()
        .enumerate()
        .filter(|(index, phase)| *index < stop_at && done.contains(*phase))
        .map(|(_, phase)| (*phase).to_string())
        .collect();
    let mut rollback: Vec<String> = phases
        .iter()
        .rev()
        .filter_map(|phase| rollback_step(phase).map(str::to_string))
        .collect();
    if rollback.is_empty() && phases.iter().any(|phase| phase == "stage") {
        rollback.push("discard_staged".to_string());
    }
    let committed = txn_refusal.is_empty()
        && facts.transaction.failure_phase.is_empty()
        && phases.len() == TXN_PHASES.len();
    let transaction = TransactionVerdict {
        phases,
        rollback,
        committed,
        refusal: txn_refusal,
    };
    if !transaction.committed {
        reasons.insert(format!("transaction:{}", transaction.refusal));
    }

    PluginHostVerdict {
        kind,
        enable,
        isolation,
        entrypoint,
        ctx,
        secret,
        boundary,
        transaction,
        fail_closed: !reasons.is_empty(),
        reasons: reasons.into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plugin_name_guard_matches_the_loader_regex() {
        assert!(valid_plugin_name("demo"));
        assert!(valid_plugin_name("a-b_c9"));
        assert!(valid_plugin_name(&"a".repeat(64)));
        assert!(!valid_plugin_name(""));
        assert!(!valid_plugin_name("../evil"));
        assert!(!valid_plugin_name(".hidden"));
        assert!(!valid_plugin_name("with space"));
        assert!(!valid_plugin_name(&"a".repeat(65)));
    }

    #[test]
    fn published_api_entries_are_exact_and_underscore_names_fail_closed() {
        let published: BTreeSet<String> = [
            "hermes_cli.config".to_string(),
            "hermes_cli.plugins:PluginContext".to_string(),
        ]
        .into_iter()
        .collect();
        assert!(api_import_allowed(
            "hermes_cli.config",
            "load_config",
            &published
        ));
        assert!(api_import_allowed(
            "hermes_cli.plugins",
            "PluginContext",
            &published
        ));
        assert!(!api_import_allowed(
            "hermes_cli.config",
            "_private",
            &published
        ));
        assert!(!api_import_allowed(
            "gateway.run",
            "run_gateway",
            &published
        ));
    }

    #[test]
    fn isolation_resolution_never_spawns_a_nested_host() {
        assert_eq!(normalize_isolation("host", false), ISOLATION_HOST);
        assert_eq!(normalize_isolation("HOST", false), ISOLATION_HOST);
        assert_eq!(normalize_isolation("bogus", false), ISOLATION_IN_PROCESS);
        assert_eq!(normalize_isolation("host", true), ISOLATION_IN_PROCESS);
    }

    #[test]
    fn undecided_facts_do_not_panic_and_fail_closed() {
        let verdict = decide(&PluginHostFacts::default());
        assert!(verdict.fail_closed);
        assert!(
            verdict
                .reasons
                .iter()
                .any(|reason| reason.starts_with("enable:"))
        );
        assert!(
            verdict
                .reasons
                .iter()
                .any(|reason| reason.starts_with("secret:"))
        );
    }

    #[test]
    fn from_value_tolerates_missing_fields_and_uses_defaults() {
        let recovered = PluginHostFacts::from_value(&json!({"plugin": {"name": "probe"}}));
        assert_eq!(recovered.plugin.name, "probe");
        assert!(!recovered.plugin.enabled);
        assert!(recovered.boundary.published_entries.is_empty());
    }
}
