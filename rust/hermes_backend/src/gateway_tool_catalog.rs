//! Pure TOOL SCHEMA / REGISTRY GATING decision core for the gateway backend.
//! Rust port of the deterministic decisions in `tools/registry.py`,
//! `model_tools.py`, `toolsets.py`, `tools/tool_search_catalog.py`,
//! `tools/schema_sanitizer.py`, `gateway/session_policy.py` and
//! `tui_gateway/agent_factory.py` (fixtures:
//! `migration/fixtures/gateway_tool_catalog.json`).
//!
//! # Purity contract
//!
//! No environment reads, filesystem I/O, clock, config reads, registry mutation,
//! network, schema bytes or handlers. Every input arrives through
//! [`ToolCatalogFacts`]; every name in a verdict is an opaque identifier. A
//! verdict never carries a JSON-schema body or a callable, and this module never
//! dispatches a tool.
//!
//! # Reuse, not duplication
//!
//! The LIVE tool registry is `crate::tools::Registry`: it owns handler
//! registration and dispatch (`names`, `specs`, `call`) and is reused, not duplicated.
//! The byte-exact schema catalog is the generated `hermes_contracts::tool_schemas`
//! mirror. This module is the *decision* layer only: which schemas are exposed,
//! which toolsets a session carries, which check_fn verdicts are reused, how
//! names are ordered and how collisions/failed gates are refused. Its parity test
//! checks the mirror names against the fixture and the live registry for
//! collision-free names; the runtime wiring belongs to the embedding host.
//!
//! # PARTIAL â€” what stays Python-owned
//!
//! * Real `check_fn` probes, their contextvars and thread pool; only the TTL,
//!   grace and fail-closed *decision* is ported.
//! * Tool discovery import-time side effects, MCP refresh, config writers,
//!   `hermes tools` enable/disable persistence and tool_search BM25 ranking.
//! * The dynamic schema rewriter bodies and the schema sanitizer's tree walk;
//!   their effect is a boolean fact and the normalized name is the identity.
//!
//! # Fail-closed rule
//!
//! An unknown session source, a client-surface toolset a source does not carry,
//! an unknown toolset, a reserved/foreign name collision, a malformed schema and
//! an unavailable `check_fn` all produce a refusal with no model-visible tools.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// check_fn results are cached for ~30 s so `hermes tools enable` lands quickly.
pub const CHECK_FN_TTL_SECONDS: f64 = 30.0;
/// A failure within this window of the last success is treated as a flake.
pub const CHECK_FN_FAILURE_GRACE_SECONDS: f64 = 60.0;
/// A grace-served True is only reused for this long.
pub const CHECK_FN_GRACE_REUSE_SECONDS: f64 = 5.0;
/// Profile-dimensional cap on both check_fn caches.
pub const CHECK_FN_CACHE_MAX: usize = 512;
/// A probe that never answers is counted unavailable after this budget.
pub const CHECK_FN_PROBE_TIMEOUT_SECONDS: f64 = 10.0;
/// A catalog listing line is the tool's first sentence clipped to this cap.
pub const CATALOG_SUMMARY_MAX_CHARS: usize = 80;
/// Toolsets that exist because of the CLIENT, never because of a process env var.
pub const CLIENT_SURFACE_TOOLSETS: &[&str] = &["catalog", "desktop_ui", "project"];
/// Reserved bridge names: a user/plugin/MCP tool may not take them.
pub const BRIDGE_TOOL_NAMES: &[&str] = &["tool_call", "tool_describe", "tool_search"];
/// The default bundle every platform's base toolset inherits (`_HERMES_CORE_TOOLS`).
pub const CORE_TOOLS: &[&str] = &[
    "web_search",
    "web_extract",
    "terminal",
    "process_manage",
    "read_file",
    "write_file",
    "patch",
    "search_files",
    "vision_analyze",
    "image_generate",
    "skills_list",
    "skill_view",
    "skill_manage",
    "browser_exec",
    "browser_cdp",
    "browser_dialog",
    "browser_vault",
    "text_to_speech",
    "todo_list",
    "memory",
    "session_search",
    "clarify",
    "execute_code",
    "delegate_task",
    "cronjob_manage",
    "kanban_show",
    "kanban_list",
    "kanban_complete",
    "kanban_block",
    "kanban_request_review",
    "kanban_request_changes",
    "kanban_heartbeat",
    "kanban_comment",
    "kanban_create",
    "kanban_link",
    "kanban_unblock",
    "kanban_attach",
    "kanban_attach_url",
    "kanban_attachments",
    "computer_use",
    "manage_connections",
];

/// The SESSION's source. `desktop` is the GUI family (`gui` in `session_policy`);
/// `unknown` fails closed. Capability is never inferred from `HERMES_DESKTOP`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSource {
    #[default]
    Unknown,
    Cli,
    Tui,
    #[serde(alias = "gui")]
    Desktop,
    Gateway,
    Web,
    Acp,
    Tool,
    Oneshot,
}

/// Identity and surface facts for one registered tool (no handler, no schema body).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolFact {
    pub name: String,
    pub toolset: String,
    pub is_core: bool,
}

/// Shape flags for schema generation/normalization; never the schema bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SchemaFact {
    pub schema_is_object: bool,
    pub parameters_present: bool,
    pub parameters_is_object: bool,
    pub properties_is_object: bool,
    pub required_is_array: bool,
    pub string_typed_nodes: bool,
    pub dynamic_override: bool,
}

/// Pre-computed check_fn cache state; the host supplies verdicts and ages, this
/// core only decides reuse/grace/fail-closed (it never runs a probe or reads a clock).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckFnFact {
    pub has_check_fn: bool,
    pub uncached: bool,
    pub scope_resolved: bool,
    pub probe_ok: bool,
    pub probe_raised: bool,
    pub probe_timed_out: bool,
    pub cached_verdict: Option<bool>,
    pub cached_age_s: f64,
    pub last_good_age_s: Option<f64>,
    pub ever_good: bool,
}

/// One toolset definition. `tools` is the static set; `includes` names other
/// toolsets; `platforms` non-empty means a session-source-gated toolset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsetFact {
    pub name: String,
    pub known: bool,
    pub is_bundle: bool,
    pub is_posture: bool,
    pub disabled: bool,
    pub tools: Vec<String>,
    pub includes: Vec<String>,
    pub platforms: Vec<String>,
}

/// A registration attempt, reduced to the facts collision resolution needs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegistrationFact {
    pub name: String,
    pub toolset: String,
    pub existing_toolset: Option<String>,
    // Informational: plugin ownership alone never grants an override; the
    // operator opt-in below is required for a cross-toolset replacement.
    pub is_plugin_owner: bool,
    pub override_requested: bool,
    pub operator_opt_in: bool,
    pub is_alias: bool,
    pub alias_existing_target: Option<String>,
}

/// Session-scoped capability inputs. `env_desktop` is present ONLY so the core
/// can prove it is ignored: a desktop client on a remote backend has no env var.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionFact {
    pub source: SessionSource,
    pub env_desktop: bool,
    pub disabled_toolsets: Vec<String>,
    pub explicit_toolsets: Vec<String>,
}

/// All inputs to one tool-catalog decision, supplied by the embedding host.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCatalogFacts {
    pub tool: ToolFact,
    pub schema: SchemaFact,
    pub check_fn: CheckFnFact,
    pub toolset: ToolsetFact,
    pub registration: RegistrationFact,
    pub session: SessionFact,
    pub toolsets: Vec<ToolsetFact>,
    pub requested_names: Vec<String>,
}

/// Outcome of schema generation/normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaVerdict {
    RefusedMalformed,
    Sanitized,
    NormalizedWithOverride,
    Normalized,
}

/// Outcome of a check_fn TTL/grace decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckFnVerdict {
    NotRequired,
    UncachedAvailable,
    UncachedUnavailable,
    CachedAvailable,
    CachedUnavailable,
    Available,
    GraceServed,
    Unavailable,
}

/// Outcome of toolset enable/disable resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolsetVerdict {
    Enabled,
    Disabled,
    DisabledNonCoreOnly,
    RefusedUnknown,
}

/// Why a session source was granted or refused client-surface toolsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityReason {
    None,
    NotAvailableOnThisSurface,
    UnknownSource,
}

/// Overall capability outcome for the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityVerdict {
    Allowed,
    Refused,
}

/// Outcome of a tool-name registration collision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionVerdict {
    Accepted,
    OverwrittenSameToolset,
    OverriddenWithOptIn,
    RejectedCrossToolset,
    RejectedReservedName,
    AliasOverwritten,
}

/// The final fail-closed admission decision for the composed catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionVerdict {
    Allowed,
    RefusedNoCapability,
    RefusedUnknownToolset,
    RefusedNameCollision,
    RefusedMalformedSchema,
    RefusedUnavailable,
}

/// Typed schema decision. `function_name` is the registry identity, never a schema field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchemaDecision {
    pub verdict: SchemaVerdict,
    pub function_name: String,
}

/// Typed check_fn decision. `expires_in_s` bounds how long a filtered list may be reused.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckFnDecision {
    pub verdict: CheckFnVerdict,
    pub available: bool,
    pub expires_in_s: Option<f64>,
    pub warn_core_drop: bool,
}

/// Typed toolset decision; `tools` is sorted and unique.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolsetDecision {
    pub verdict: ToolsetVerdict,
    pub tools: Vec<String>,
}

/// Typed session-surface capability decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapabilityDecision {
    pub verdict: CapabilityVerdict,
    pub reason: CapabilityReason,
    pub granted_toolsets: Vec<String>,
    pub refused_toolsets: Vec<String>,
}

/// Typed registration collision decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CollisionDecision {
    pub verdict: CollisionVerdict,
}

/// Typed model-visible ordering decision (sorted, de-duplicated names).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrderingDecision {
    pub model_visible: Vec<String>,
    pub duplicates_dropped: usize,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolCatalogVerdict {
    pub schema: SchemaDecision,
    pub check_fn: CheckFnDecision,
    pub toolset: ToolsetDecision,
    pub capability: CapabilityDecision,
    pub collision: CollisionDecision,
    pub ordering: OrderingDecision,
    pub resolution: Vec<String>,
    pub admission: AdmissionVerdict,
}

/// Reject malformed registrations at registration time; force the registry
/// identity onto the emitted function block. The sanitizer's structural effect
/// (missing `properties`/`required`, string-typed nodes) is recorded as a verdict.
pub fn schema_decision(fact: &SchemaFact, name: &str) -> SchemaDecision {
    if !fact.schema_is_object || (fact.parameters_present && !fact.parameters_is_object) {
        return SchemaDecision {
            verdict: SchemaVerdict::RefusedMalformed,
            function_name: name.to_string(),
        };
    }
    let verdict = if fact.parameters_present
        && (!fact.properties_is_object || !fact.required_is_array || fact.string_typed_nodes)
    {
        SchemaVerdict::Sanitized
    } else if fact.dynamic_override {
        SchemaVerdict::NormalizedWithOverride
    } else {
        SchemaVerdict::Normalized
    };
    SchemaDecision {
        verdict,
        function_name: name.to_string(),
    }
}

/// TTL cache, failure grace and fail-closed mirror of `_check_fn_cached`.
/// A raised, timed-out or False probe with no recent success is unavailable; a
/// failure inside the grace window serves the last-good True without caching it.
pub fn check_fn_decision(fact: &CheckFnFact, is_core: bool) -> CheckFnDecision {
    if !fact.has_check_fn {
        return CheckFnDecision {
            verdict: CheckFnVerdict::NotRequired,
            available: true,
            expires_in_s: None,
            warn_core_drop: false,
        };
    }
    if fact.uncached || !fact.scope_resolved {
        // Unresolved profile identity bypasses both cache layers; the probe
        // answers for its own caller and a failure is fail-closed.
        let ok = fact.probe_ok && !fact.probe_raised && !fact.probe_timed_out;
        return CheckFnDecision {
            verdict: if ok {
                CheckFnVerdict::UncachedAvailable
            } else {
                CheckFnVerdict::UncachedUnavailable
            },
            available: ok,
            expires_in_s: None,
            warn_core_drop: false,
        };
    }
    match fact.cached_verdict {
        Some(cached) if fact.cached_age_s < CHECK_FN_TTL_SECONDS => {
            return CheckFnDecision {
                verdict: if cached {
                    CheckFnVerdict::CachedAvailable
                } else {
                    CheckFnVerdict::CachedUnavailable
                },
                available: cached,
                expires_in_s: Some(CHECK_FN_TTL_SECONDS - fact.cached_age_s),
                warn_core_drop: false,
            };
        }
        _ => {}
    }
    let failed = fact.probe_raised || fact.probe_timed_out || !fact.probe_ok;
    if !failed {
        return CheckFnDecision {
            verdict: CheckFnVerdict::Available,
            available: true,
            expires_in_s: Some(CHECK_FN_TTL_SECONDS),
            warn_core_drop: false,
        };
    }
    match fact.last_good_age_s {
        Some(last_good) if last_good < CHECK_FN_FAILURE_GRACE_SECONDS => {
            return CheckFnDecision {
                verdict: CheckFnVerdict::GraceServed,
                available: true,
                expires_in_s: Some(
                    CHECK_FN_GRACE_REUSE_SECONDS.min(CHECK_FN_FAILURE_GRACE_SECONDS - last_good),
                ),
                warn_core_drop: false,
            };
        }
        _ => {}
    }
    CheckFnDecision {
        verdict: CheckFnVerdict::Unavailable,
        available: false,
        expires_in_s: Some(CHECK_FN_TTL_SECONDS),
        warn_core_drop: is_core && fact.ever_good,
    }
}

fn walk_toolsets(
    toolsets: &[ToolsetFact],
    current: &str,
    visited: &BTreeSet<String>,
    out: &mut BTreeSet<String>,
) {
    if current == "all" || current == "*" {
        for spec in toolsets {
            if spec.platforms.is_empty() {
                walk_toolsets(toolsets, &spec.name, visited, out);
            }
        }
        return;
    }
    if visited.contains(current) {
        return; // include cycle: the tools are collected through another path
    }
    let Some(spec) = toolsets.iter().find(|item| item.name == current) else {
        return;
    };
    let mut next = visited.clone();
    next.insert(current.to_string());
    for tool in &spec.tools {
        out.insert(tool.clone());
    }
    for included in &spec.includes {
        walk_toolsets(toolsets, included, &next, out);
    }
}

/// Sorted recursive toolset resolution. An include cycle contributes nothing;
/// a `all`/`*` pick skips session-platform-gated toolsets. Order-independent.
pub fn resolve_toolset(toolsets: &[ToolsetFact], name: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    walk_toolsets(toolsets, name, &BTreeSet::new(), &mut out);
    out.into_iter().collect()
}

/// One toolset's enable/disable verdict. Disabling a core+extras bundle strips
/// only its non-core delta, so a shared core tool never disappears.
pub fn toolset_decision(
    fact: &ToolsetFact,
    session_disabled: &[String],
    core: &[&str],
) -> ToolsetDecision {
    if !fact.known {
        return ToolsetDecision {
            verdict: ToolsetVerdict::RefusedUnknown,
            tools: Vec::new(),
        };
    }
    let disabled = fact.disabled || session_disabled.iter().any(|name| name == &fact.name);
    let mut tools: BTreeSet<String> = fact.tools.iter().cloned().collect();
    if disabled {
        if fact.is_bundle || fact.is_posture {
            tools.retain(|tool| !core.contains(&tool.as_str()));
            return ToolsetDecision {
                verdict: ToolsetVerdict::DisabledNonCoreOnly,
                tools: tools.into_iter().collect(),
            };
        }
        return ToolsetDecision {
            verdict: ToolsetVerdict::Disabled,
            tools: Vec::new(),
        };
    }
    ToolsetDecision {
        verdict: ToolsetVerdict::Enabled,
        tools: tools.into_iter().collect(),
    }
}

/// Client-surface capability is a property of the SESSION source, never of an
/// environment variable. GUI/desktop carries the whole client surface; TUI
/// carries `project` only; gateway/web/CLI/ACP carry none. An explicit surface
/// toolset a source lacks is refused rather than silently stripped.
pub fn capability_decision(fact: &SessionFact) -> CapabilityDecision {
    let _ = fact.env_desktop; // deliberately ignored: HERMES_DESKTOP=1 is not "a GUI is watching"
    if fact.source == SessionSource::Unknown {
        return CapabilityDecision {
            verdict: CapabilityVerdict::Refused,
            reason: CapabilityReason::UnknownSource,
            granted_toolsets: Vec::new(),
            refused_toolsets: Vec::new(),
        };
    }
    let mut granted: BTreeSet<String> = match fact.source {
        SessionSource::Desktop => CLIENT_SURFACE_TOOLSETS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        SessionSource::Tui => BTreeSet::from(["project".to_string()]),
        _ => BTreeSet::new(),
    };
    let mut refused: BTreeSet<String> = BTreeSet::new();
    for name in &fact.explicit_toolsets {
        if CLIENT_SURFACE_TOOLSETS.contains(&name.as_str()) && !granted.contains(name) {
            refused.insert(name.clone());
        }
    }
    if !refused.is_empty() {
        return CapabilityDecision {
            verdict: CapabilityVerdict::Refused,
            reason: CapabilityReason::NotAvailableOnThisSurface,
            granted_toolsets: Vec::new(),
            refused_toolsets: refused.into_iter().collect(),
        };
    }
    // desktop_ui is the client's own control surface: never removed by disabled_toolsets.
    for name in &fact.disabled_toolsets {
        if name != "desktop_ui" {
            granted.remove(name);
        }
    }
    CapabilityDecision {
        verdict: CapabilityVerdict::Allowed,
        reason: CapabilityReason::None,
        granted_toolsets: granted.into_iter().collect(),
        refused_toolsets: Vec::new(),
    }
}

/// Reserved bridge names are never assignable; same-toolset re-registration
/// overwrites; a cross-toolset shadow needs override AND the operator opt-in.
pub fn collision_decision(fact: &RegistrationFact) -> CollisionDecision {
    let verdict = if !fact.is_alias && BRIDGE_TOOL_NAMES.contains(&fact.name.as_str()) {
        CollisionVerdict::RejectedReservedName
    } else if fact.is_alias {
        match &fact.alias_existing_target {
            Some(target) if target != &fact.toolset => CollisionVerdict::AliasOverwritten,
            _ => CollisionVerdict::Accepted,
        }
    } else {
        match &fact.existing_toolset {
            None => CollisionVerdict::Accepted,
            Some(existing) if existing == &fact.toolset => CollisionVerdict::OverwrittenSameToolset,
            Some(_) if fact.override_requested && fact.operator_opt_in => {
                CollisionVerdict::OverriddenWithOptIn
            }
            Some(_) => CollisionVerdict::RejectedCrossToolset,
        }
    };
    CollisionDecision { verdict }
}

/// Sorted unique names are the model-visible list: duplicate names make some
/// providers reject the whole request with HTTP 400.
pub fn ordering_decision(names: &[String]) -> OrderingDecision {
    let seen: BTreeSet<String> = names.iter().cloned().collect();
    OrderingDecision {
        model_visible: seen.iter().cloned().collect(),
        duplicates_dropped: names.len() - seen.len(),
    }
}

/// Compose every decision into one typed, byte-replayable verdict. Refusals are
/// checked in fail-closed order: capability, toolset, collision, schema, check_fn.
pub fn decide(facts: &ToolCatalogFacts) -> ToolCatalogVerdict {
    let schema = schema_decision(&facts.schema, &facts.tool.name);
    let check_fn = check_fn_decision(&facts.check_fn, facts.tool.is_core);
    let toolset = toolset_decision(&facts.toolset, &facts.session.disabled_toolsets, CORE_TOOLS);
    let capability = capability_decision(&facts.session);
    let collision = collision_decision(&facts.registration);
    let ordering = ordering_decision(&facts.requested_names);
    let resolution = resolve_toolset(&facts.toolsets, &facts.toolset.name);
    let admission = if capability.verdict == CapabilityVerdict::Refused {
        AdmissionVerdict::RefusedNoCapability
    } else if toolset.verdict == ToolsetVerdict::RefusedUnknown {
        AdmissionVerdict::RefusedUnknownToolset
    } else if matches!(
        collision.verdict,
        CollisionVerdict::RejectedCrossToolset | CollisionVerdict::RejectedReservedName
    ) {
        AdmissionVerdict::RefusedNameCollision
    } else if schema.verdict == SchemaVerdict::RefusedMalformed {
        AdmissionVerdict::RefusedMalformedSchema
    } else if !check_fn.available {
        AdmissionVerdict::RefusedUnavailable
    } else {
        AdmissionVerdict::Allowed
    };
    ToolCatalogVerdict {
        schema,
        check_fn,
        toolset,
        capability,
        collision,
        ordering,
        resolution,
        admission,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_identity_and_sanitization() {
        let name = "web_search";
        assert_eq!(
            schema_decision(&SchemaFact::default(), name).verdict,
            SchemaVerdict::RefusedMalformed
        );
        let mut good = SchemaFact {
            schema_is_object: true,
            parameters_present: true,
            parameters_is_object: true,
            properties_is_object: true,
            required_is_array: true,
            ..SchemaFact::default()
        };
        assert_eq!(
            schema_decision(&good, name),
            SchemaDecision {
                verdict: SchemaVerdict::Normalized,
                function_name: name.to_string(),
            }
        );
        good.properties_is_object = false;
        assert_eq!(
            schema_decision(&good, name).verdict,
            SchemaVerdict::Sanitized
        );
    }

    #[test]
    fn desktop_capability_is_not_an_env_gate() {
        let desktop = SessionFact {
            source: SessionSource::Desktop,
            env_desktop: false,
            ..SessionFact::default()
        };
        assert_eq!(
            capability_decision(&desktop).granted_toolsets,
            vec!["catalog", "desktop_ui", "project"]
        );
        let tui = SessionFact {
            source: SessionSource::Tui,
            env_desktop: true,
            ..SessionFact::default()
        };
        assert_eq!(capability_decision(&tui).granted_toolsets, vec!["project"]);
        let explicit = SessionFact {
            explicit_toolsets: vec!["desktop_ui".to_string()],
            ..tui
        };
        assert_eq!(
            capability_decision(&explicit).verdict,
            CapabilityVerdict::Refused
        );
    }

    #[test]
    fn collision_and_ordering_rules() {
        assert_eq!(
            collision_decision(&RegistrationFact {
                name: "tool_search".to_string(),
                ..RegistrationFact::default()
            })
            .verdict,
            CollisionVerdict::RejectedReservedName
        );
        assert_eq!(
            collision_decision(&RegistrationFact {
                existing_toolset: Some("file".to_string()),
                override_requested: true,
                operator_opt_in: true,
                ..RegistrationFact::default()
            })
            .verdict,
            CollisionVerdict::OverriddenWithOptIn
        );
        let ordering = ordering_decision(&["b".to_string(), "a".to_string(), "a".to_string()]);
        assert_eq!(ordering.model_visible, vec!["a", "b"]);
        assert_eq!(ordering.duplicates_dropped, 1);
    }

    #[test]
    fn resolution_is_sorted_cycle_safe_and_skips_platform_gates() {
        let toolsets = vec![
            ToolsetFact {
                name: "web".to_string(),
                tools: vec!["web_search".to_string()],
                includes: vec!["file".to_string()],
                ..ToolsetFact::default()
            },
            ToolsetFact {
                name: "file".to_string(),
                tools: vec!["read_file".to_string()],
                includes: vec!["web".to_string()],
                ..ToolsetFact::default()
            },
            ToolsetFact {
                name: "desktop_ui".to_string(),
                tools: vec!["drive_preview".to_string()],
                platforms: vec!["desktop".to_string()],
                ..ToolsetFact::default()
            },
        ];
        assert_eq!(
            resolve_toolset(&toolsets, "web"),
            vec!["read_file", "web_search"]
        );
        assert_eq!(
            resolve_toolset(&toolsets, "all"),
            vec!["read_file", "web_search"]
        );
        assert_eq!(CHECK_FN_TTL_SECONDS, 30.0);
        assert_eq!(CHECK_FN_FAILURE_GRACE_SECONDS, 60.0);
        assert_eq!(CHECK_FN_GRACE_REUSE_SECONDS, 5.0);
        assert_eq!(CHECK_FN_CACHE_MAX, 512);
        assert_eq!(CHECK_FN_PROBE_TIMEOUT_SECONDS, 10.0);
        assert_eq!(CATALOG_SUMMARY_MAX_CHARS, 80);
    }
}
