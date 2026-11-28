// Gateway memory boundary — a pure decision core for the built-in MEMORY.md /
// USER.md store and the prompt-cache boundary it crosses.
//
// This module COMPLEMENTS, and never duplicates, two existing pure cores:
// * `hermes_core::memory_model` owns entry parsing (`parse_sections`), injection
//   rendering (`format_injection`), flush classification and atomic batching.
//   Those per-entry decisions are not re-implemented here.
// * `gateway_compaction::boundary_verdict` owns the post-commit cache decision.
//   This module decides whether a MEMORY CHANGE may reach that boundary at all.
// * `hermes_core::skill_curator` owns curator usage/archival; unrelated.
//
// The real Python sources are `tools/memory_tool_store.py` (MemoryStore),
// `agent/memory_provider.py` (profile-bound provider lifecycle),
// `agent/system_prompt.py::_memory_parts`, `agent/prompt_cache_boundary.py`,
// `agent/conversation_compression.py` (`_rebuild_system_prompt_at_boundary` and
// the commit site), and the profile/cache invariants in the root AGENTS.md and
// agent/AGENTS.md. Fixtures are generated with `ast` asserts plus a Python
// mirror by `migration/gen_gateway_memory_fixtures.py`.
//
// Purity contract: no filesystem, environment, clock, thread, lock, DB, socket
// or LLM read. Every fact — including profile stamps, boundary registration,
// char counts and prompt fingerprints — is injected by the host. The verdicts
// are decisions the host must execute; they never claim a write or a rebuild
// happened. A foreign profile or an unregistered boundary always fails closed.
//
// PARTIAL by design: threat scanning, BOM decoding, file locking, backups,
// provider plugins and summary generation stay Python-owned. `boundary_registered`
// is a host-supplied assertion that the memory block slot was declared at a
// stable boundary; this machine cannot verify a live registry and refuses when
// the assertion is absent.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

// Python defaults, asserted by the fixture generator against the real sources.
pub const MEMORY_CHAR_LIMIT: usize = 2200;
pub const USER_CHAR_LIMIT: usize = 1375;
pub const MAX_CONSOLIDATION_FAILURES_PER_TURN: usize = 3;
pub const ENTRY_DELIMITER: &str = "\n§\n";
pub const MEMORY_HEADER: &str = "MEMORY (your personal notes)";
pub const USER_HEADER: &str = "USER PROFILE (who the user is)";
pub const COMPRESSION_REASON: &str = "compression";
// `hermes_cli/observability/shared_metrics_contract.py::CACHE_BREAK_CAUSES`.
// A memory revision is deliberately NOT one of these causes.
pub const CACHE_BREAK_CAUSES: [&str; 6] = [
    "cache_expired",
    "compression",
    "model_switch",
    "provider_reported_miss",
    "system_prompt_rebuild",
    "toolset_change",
];

// -- shared injected-JSON helpers (Python-equivalent defaults) --

fn field_bool(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn field_usize(value: &Value, key: &str, default: usize) -> usize {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
}

fn field_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn field_opt_str(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn field_strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn canonical_section(section: &str) -> &'static str {
    if section == "user" { "user" } else { "memory" }
}

pub fn default_limit(section: &str) -> usize {
    if canonical_section(section) == "user" {
        USER_CHAR_LIMIT
    } else {
        MEMORY_CHAR_LIMIT
    }
}

pub fn header_for(section: &str) -> &'static str {
    if canonical_section(section) == "user" {
        USER_HEADER
    } else {
        MEMORY_HEADER
    }
}

// -- section parsing / normalization ----------------------------------------

// Inputs of the load-time normalization decision. `has_bom` records whether a
// leading U+FEFF survived decoding; the real reader uses `utf-8-sig`, which
// strips it, so a true fact here models the older/foreign writer case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionFacts {
    pub section: String,
    pub raw: String,
    pub has_bom: bool,
    // 0 means "use the Python default for this section".
    pub char_limit: usize,
}

impl SectionFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            section: field_str(value, "section"),
            raw: field_str(value, "raw"),
            has_bom: field_bool(value, "has_bom", false),
            char_limit: field_usize(value, "char_limit", 0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionVerdict {
    pub section: String,
    pub header: String,
    pub entries: Vec<String>,
    // Order-preserving first-wins dedupe: duplicates dropped, first kept.
    pub duplicates_dropped: usize,
    // `len(ENTRY_DELIMITER.join(entries))`; no truncation is ever invented.
    pub chars: usize,
    pub limit: usize,
    // Load only warns; it never trims a user's memories.
    pub over_cap: bool,
    pub empty: bool,
}

impl SectionVerdict {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("serialize SectionVerdict")
    }
}

// `MemoryStore._parse_entries` + `load_from_disk` dedupe + `_char_count`.
pub fn normalize_section(facts: &SectionFacts) -> SectionVerdict {
    let section = canonical_section(&facts.section).to_string();
    let raw = if facts.has_bom {
        facts.raw.strip_prefix('\u{feff}').unwrap_or(&facts.raw)
    } else {
        facts.raw.as_str()
    };
    let mut entries: Vec<String> = Vec::new();
    let mut duplicates_dropped = 0usize;
    for piece in raw.split(ENTRY_DELIMITER) {
        let text = piece.trim();
        if text.is_empty() {
            continue;
        }
        if entries.iter().any(|entry| entry.as_str() == text) {
            duplicates_dropped += 1;
            continue;
        }
        entries.push(text.to_string());
    }
    let limit = if facts.char_limit == 0 {
        default_limit(&section)
    } else {
        facts.char_limit
    };
    let chars = entries.join(ENTRY_DELIMITER).chars().count();
    SectionVerdict {
        section,
        header: header_for(&facts.section).to_string(),
        entries,
        duplicates_dropped,
        chars,
        limit,
        over_cap: chars > limit,
        empty: false,
    }
    .with_empty()
}

impl SectionVerdict {
    fn with_empty(mut self) -> Self {
        self.empty = self.entries.is_empty();
        self
    }
}

// -- read / write eligibility ------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFacts {
    pub section: String,
    pub host_feature_enabled: bool,
    pub target_enabled: bool,
    pub profile_ok: bool,
    pub scope_bound: bool,
    pub multiplex_active: bool,
    // The file exists and decoded strictly (`_read_raw_checked`).
    pub read_ok: bool,
}

impl ReadFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            section: field_str(value, "section"),
            host_feature_enabled: field_bool(value, "host_feature_enabled", false),
            target_enabled: field_bool(value, "target_enabled", false),
            profile_ok: field_bool(value, "profile_ok", false),
            scope_bound: field_bool(value, "scope_bound", false),
            multiplex_active: field_bool(value, "multiplex_active", false),
            read_ok: field_bool(value, "read_ok", false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadDecision {
    DeniedHosted,
    DeniedForeignProfile,
    DeniedUnscoped,
    DeniedTarget,
    EmptyFallback,
    Loaded,
}

impl ReadDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeniedHosted => "denied_hosted",
            Self::DeniedForeignProfile => "denied_foreign_profile",
            Self::DeniedUnscoped => "denied_unscoped",
            Self::DeniedTarget => "denied_target",
            Self::EmptyFallback => "empty_fallback",
            Self::Loaded => "loaded",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadVerdict {
    pub decision: ReadDecision,
    pub reason: String,
}

impl ReadVerdict {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("serialize ReadVerdict")
    }
}

// `load_from_disk` / `_read_file`. Read-only callers get [] on an unreadable
// file; the strict gates are the host feature, the target flag and profile
// scope. A multiplexed unbound read is denied, never served from the launch home.
pub fn read_eligibility(facts: &ReadFacts) -> ReadVerdict {
    let (decision, reason) = if !facts.host_feature_enabled {
        (ReadDecision::DeniedHosted, "hosted_memory_unavailable")
    } else if !facts.profile_ok {
        (ReadDecision::DeniedForeignProfile, "foreign_profile")
    } else if facts.multiplex_active && !facts.scope_bound {
        (ReadDecision::DeniedUnscoped, "unscoped_multiplex_read")
    } else if !facts.target_enabled {
        (ReadDecision::DeniedTarget, "target_disabled")
    } else if !facts.read_ok {
        (ReadDecision::EmptyFallback, "read_failed_read_only")
    } else {
        (ReadDecision::Loaded, "loaded")
    };
    ReadVerdict {
        decision,
        reason: reason.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFacts {
    pub section: String,
    pub host_feature_enabled: bool,
    pub target_enabled: bool,
    pub profile_ok: bool,
    pub scope_bound: bool,
    pub multiplex_active: bool,
    pub read_ok: bool,
    pub threat_hit: bool,
    // An entry exceeds the whole-file limit (free-form external text).
    pub oversized_drift: bool,
    // The batch would grow the store (remove-only and lone duplicate adds do not).
    pub grows: bool,
    pub final_chars: usize,
    // 0 means "use the Python default for this section".
    pub char_limit: usize,
    pub would_empty: bool,
    // A one-op `remove` is the deliberate way to delete the last entry.
    pub single_remove: bool,
    pub commit: bool,
    pub consolidation_failures: usize,
}

impl WriteFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            section: field_str(value, "section"),
            host_feature_enabled: field_bool(value, "host_feature_enabled", false),
            target_enabled: field_bool(value, "target_enabled", false),
            profile_ok: field_bool(value, "profile_ok", false),
            scope_bound: field_bool(value, "scope_bound", false),
            multiplex_active: field_bool(value, "multiplex_active", false),
            read_ok: field_bool(value, "read_ok", false),
            threat_hit: field_bool(value, "threat_hit", false),
            oversized_drift: field_bool(value, "oversized_drift", false),
            grows: field_bool(value, "grows", false),
            final_chars: field_usize(value, "final_chars", 0),
            char_limit: field_usize(value, "char_limit", 0),
            would_empty: field_bool(value, "would_empty", false),
            single_remove: field_bool(value, "single_remove", false),
            commit: field_bool(value, "commit", false),
            consolidation_failures: field_usize(value, "consolidation_failures", 0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteDecision {
    DeniedHosted,
    DeniedForeignProfile,
    DeniedUnscoped,
    DeniedTarget,
    ThreatBlocked,
    DeniedUnreadable,
    DriftRefused,
    WouldEmpty,
    OverBudget,
    TerminalRetryCap,
    DryRunOk,
    Committed,
}

impl WriteDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeniedHosted => "denied_hosted",
            Self::DeniedForeignProfile => "denied_foreign_profile",
            Self::DeniedUnscoped => "denied_unscoped",
            Self::DeniedTarget => "denied_target",
            Self::ThreatBlocked => "threat_blocked",
            Self::DeniedUnreadable => "denied_unreadable",
            Self::DriftRefused => "drift_refused",
            Self::WouldEmpty => "would_empty",
            Self::OverBudget => "over_budget",
            Self::TerminalRetryCap => "terminal_retry_cap",
            Self::DryRunOk => "dry_run_ok",
            Self::Committed => "committed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteVerdict {
    pub decision: WriteDecision,
    pub failure_class: String,
    pub changed: bool,
    // True only after the per-turn retry cap is exceeded: a TERMINAL result
    // that tells the model to stop looping memory calls.
    pub terminal: bool,
}

impl WriteVerdict {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("serialize WriteVerdict")
    }
}

// `MemoryStore._batch` / `_mutate` gates, in source order. The final budget is
// checked on the batch result only, so a batch may free and add in one call.
pub fn write_eligibility(facts: &WriteFacts) -> WriteVerdict {
    let refusal: Option<(WriteDecision, &str)> = if !facts.host_feature_enabled {
        Some((WriteDecision::DeniedHosted, "hosted"))
    } else if !facts.profile_ok {
        Some((WriteDecision::DeniedForeignProfile, "foreign_profile"))
    } else if facts.multiplex_active && !facts.scope_bound {
        Some((WriteDecision::DeniedUnscoped, "unscoped"))
    } else if !facts.target_enabled {
        Some((WriteDecision::DeniedTarget, "target_disabled"))
    } else if facts.threat_hit {
        Some((WriteDecision::ThreatBlocked, "scan_blocked"))
    } else if !facts.read_ok {
        Some((WriteDecision::DeniedUnreadable, "read_failed"))
    } else if facts.oversized_drift && facts.grows {
        Some((WriteDecision::DriftRefused, "drift"))
    } else if facts.would_empty && !facts.single_remove {
        Some((WriteDecision::WouldEmpty, "would_empty"))
    } else {
        let limit = if facts.char_limit == 0 {
            default_limit(&facts.section)
        } else {
            facts.char_limit
        };
        if facts.grows && facts.final_chars > limit {
            Some((WriteDecision::OverBudget, "over_budget"))
        } else {
            None
        }
    };

    match refusal {
        Some((_decision, _class))
            if facts.consolidation_failures >= MAX_CONSOLIDATION_FAILURES_PER_TURN =>
        {
            WriteVerdict {
                decision: WriteDecision::TerminalRetryCap,
                failure_class: "retry_cap".to_string(),
                changed: false,
                terminal: true,
            }
        }
        Some((decision, class)) => WriteVerdict {
            decision,
            failure_class: class.to_string(),
            changed: false,
            terminal: false,
        },
        None => WriteVerdict {
            decision: if facts.commit {
                WriteDecision::Committed
            } else {
                WriteDecision::DryRunOk
            },
            failure_class: "none".to_string(),
            changed: facts.commit,
            terminal: false,
        },
    }
}

// -- profile-scope binding ---------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileFacts {
    pub multiplex_active: bool,
    pub owner_profile: String,
    pub caller_profile: Option<String>,
    pub scope_bound: bool,
    pub current_home_matches_owner: bool,
    pub inherited_profiles: Vec<String>,
}

impl ProfileFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            multiplex_active: field_bool(value, "multiplex_active", false),
            owner_profile: field_str(value, "owner_profile"),
            caller_profile: field_opt_str(value, "caller_profile"),
            scope_bound: field_bool(value, "scope_bound", false),
            current_home_matches_owner: field_bool(value, "current_home_matches_owner", false),
            inherited_profiles: field_strings(value, "inherited_profiles"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileDecision {
    KeepCurrent,
    EnterOwner,
    DeniedForeignProfile,
    DeniedUnscoped,
}

impl ProfileDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KeepCurrent => "keep_current",
            Self::EnterOwner => "enter_owner",
            Self::DeniedForeignProfile => "denied_foreign_profile",
            Self::DeniedUnscoped => "denied_unscoped",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileVerdict {
    pub decision: ProfileDecision,
    pub reason: String,
    pub denied: bool,
    // No memory bytes may be read or written until the host rebinds.
    pub may_serve: bool,
}

impl ProfileVerdict {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("serialize ProfileVerdict")
    }
}

// Strict fail-closed reduction of the provider contract in
// `agent/memory_provider.py` and `_run_release_in_profile_scope`: a stamped
// foreign caller is denied even when a scope for the owner is installed; an
// unbound multiplexed caller is denied; a wrong-home binding is only a request
// to rebind, never a licence to serve the currently bound store.
pub fn profile_scope(facts: &ProfileFacts) -> ProfileVerdict {
    let (decision, reason) = match &facts.caller_profile {
        Some(caller)
            if caller != &facts.owner_profile
                && !facts.inherited_profiles.iter().any(|p| p == caller) =>
        {
            (ProfileDecision::DeniedForeignProfile, "foreign_profile")
        }
        _ if facts.multiplex_active && !facts.scope_bound => {
            (ProfileDecision::DeniedUnscoped, "unscoped_multiplex_caller")
        }
        _ if !facts.current_home_matches_owner => {
            (ProfileDecision::EnterOwner, "home_mismatch_rebind")
        }
        _ => (ProfileDecision::KeepCurrent, "owner_scope_current"),
    };
    ProfileVerdict {
        decision,
        reason: reason.to_string(),
        denied: matches!(
            decision,
            ProfileDecision::DeniedForeignProfile | ProfileDecision::DeniedUnscoped
        ),
        may_serve: !matches!(
            decision,
            ProfileDecision::DeniedForeignProfile
                | ProfileDecision::DeniedUnscoped
                | ProfileDecision::EnterOwner
        ),
    }
}

// -- injection boundary ------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectionFacts {
    // Result of `profile_scope`: false means denied or pending rebind.
    pub profile_ok: bool,
    // Host assertion that the memory slot is a registered stable boundary.
    pub boundary_registered: bool,
    pub target_enabled: bool,
    pub snapshot_frozen: bool,
    pub snapshot_nonempty: bool,
    pub mid_conversation: bool,
    pub memory_revision_changed: bool,
    pub builder_drift_pending: bool,
    pub commit_admitted: bool,
    pub compression: bool,
    pub retain_seeded: bool,
    pub has_cached_prompt: bool,
    pub cached_fingerprint: String,
    pub rebuilt_fingerprint: String,
}

impl InjectionFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            profile_ok: field_bool(value, "profile_ok", false),
            boundary_registered: field_bool(value, "boundary_registered", false),
            target_enabled: field_bool(value, "target_enabled", false),
            snapshot_frozen: field_bool(value, "snapshot_frozen", false),
            snapshot_nonempty: field_bool(value, "snapshot_nonempty", false),
            mid_conversation: field_bool(value, "mid_conversation", false),
            memory_revision_changed: field_bool(value, "memory_revision_changed", false),
            builder_drift_pending: field_bool(value, "builder_drift_pending", false),
            commit_admitted: field_bool(value, "commit_admitted", false),
            compression: field_bool(value, "compression", false),
            retain_seeded: field_bool(value, "retain_seeded", false),
            has_cached_prompt: field_bool(value, "has_cached_prompt", false),
            cached_fingerprint: field_str(value, "cached_fingerprint"),
            rebuilt_fingerprint: field_str(value, "rebuilt_fingerprint"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InjectionAction {
    DeniedForeignProfile,
    DeniedUnregisteredBoundary,
    Skipped,
    FrozenSnapshot,
    DeferredToCompression,
    RebuiltAtCompression,
}

impl InjectionAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeniedForeignProfile => "denied_foreign_profile",
            Self::DeniedUnregisteredBoundary => "denied_unregistered_boundary",
            Self::Skipped => "skipped",
            Self::FrozenSnapshot => "frozen_snapshot",
            Self::DeferredToCompression => "deferred_to_compression",
            Self::RebuiltAtCompression => "rebuilt_at_compression",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectionVerdict {
    pub action: InjectionAction,
    pub reason: String,
    pub injected: bool,
    // A memory revision alone NEVER breaks the cached prefix. Only a drifted
    // rebuild at an admitted compression commit may do that.
    pub cache_break: bool,
    pub preserve_identity: bool,
}

impl InjectionVerdict {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("serialize InjectionVerdict")
    }
}

// The byte-stable-snapshot rule: `format_for_system_prompt` returns the frozen
// load-time block, so a mid-session write changes only the live file. The only
// sanctioned cache break is compression's admitted-commit rebuild; byte-equal
// rebuilds keep the old string object and the KV prefix.
pub fn injection_boundary(facts: &InjectionFacts) -> InjectionVerdict {
    if !facts.profile_ok {
        return InjectionVerdict {
            action: InjectionAction::DeniedForeignProfile,
            reason: "foreign_profile".to_string(),
            injected: false,
            cache_break: false,
            preserve_identity: false,
        };
    }
    if !facts.boundary_registered {
        return InjectionVerdict {
            action: InjectionAction::DeniedUnregisteredBoundary,
            reason: "unregistered_boundary".to_string(),
            injected: false,
            cache_break: false,
            preserve_identity: false,
        };
    }
    let has_block = facts.target_enabled && facts.snapshot_frozen && facts.snapshot_nonempty;
    if !has_block {
        return InjectionVerdict {
            action: InjectionAction::Skipped,
            reason: "no_frozen_block".to_string(),
            injected: false,
            cache_break: false,
            preserve_identity: false,
        };
    }
    if facts.commit_admitted && facts.compression {
        let (reason, cache_break, preserve_identity) = if facts.retain_seeded {
            ("seeded_prompt_retained", false, true)
        } else if facts.has_cached_prompt && facts.cached_fingerprint == facts.rebuilt_fingerprint {
            ("compression_keep_equal", false, true)
        } else {
            ("compression_rebuild", true, false)
        };
        return InjectionVerdict {
            action: InjectionAction::RebuiltAtCompression,
            reason: reason.to_string(),
            injected: true,
            cache_break,
            preserve_identity,
        };
    }
    if facts.builder_drift_pending && facts.mid_conversation {
        return InjectionVerdict {
            action: InjectionAction::DeferredToCompression,
            reason: "drift_deferred_to_compression".to_string(),
            injected: true,
            cache_break: false,
            preserve_identity: true,
        };
    }
    InjectionVerdict {
        action: InjectionAction::FrozenSnapshot,
        reason: if facts.memory_revision_changed {
            "live_write_snapshot_frozen"
        } else {
            "snapshot_unchanged"
        }
        .to_string(),
        injected: true,
        cache_break: false,
        preserve_identity: true,
    }
}

// -- commit ordering relative to compression ---------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFacts {
    pub profile_ok: bool,
    pub boundary_registered: bool,
    pub admitted: bool,
    // Anti-growth / salvage gate at the commit site.
    pub refusal_gate_open: bool,
    pub checkpoint_required: bool,
    pub checkpoint_ready: bool,
    // The evidence snapshot predates compression and cannot be mutated by it.
    pub snapshot_immutable: bool,
    pub memory_flush_ready: bool,
    pub transcript_ready: bool,
    pub session_rebind_ready: bool,
    pub compression: bool,
}

impl CommitFacts {
    pub fn from_value(value: &Value) -> Self {
        Self {
            profile_ok: field_bool(value, "profile_ok", false),
            boundary_registered: field_bool(value, "boundary_registered", false),
            admitted: field_bool(value, "admitted", false),
            refusal_gate_open: field_bool(value, "refusal_gate_open", false),
            checkpoint_required: field_bool(value, "checkpoint_required", false),
            checkpoint_ready: field_bool(value, "checkpoint_ready", false),
            snapshot_immutable: field_bool(value, "snapshot_immutable", false),
            memory_flush_ready: field_bool(value, "memory_flush_ready", false),
            transcript_ready: field_bool(value, "transcript_ready", false),
            session_rebind_ready: field_bool(value, "session_rebind_ready", false),
            compression: field_bool(value, "compression", false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitDecision {
    Denied,
    Deferred,
    Refused,
    Ordered,
}

impl CommitDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Deferred => "deferred",
            Self::Refused => "refused",
            Self::Ordered => "ordered",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitVerdict {
    pub decision: CommitDecision,
    pub reason: String,
    pub order: Vec<String>,
    pub memory_publish: bool,
}

impl CommitVerdict {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("serialize CommitVerdict")
    }
}

// `_commit_compressed`: refusal gates first, then `commit_memory_session`
// against the immutable pre-compression snapshot, then the transcript commit,
// session rebind, and finally the (only sanctioned) cache-boundary rebuild.
pub fn commit_order(facts: &CommitFacts) -> CommitVerdict {
    let refusal = if !facts.profile_ok {
        Some("foreign_profile")
    } else if !facts.boundary_registered {
        Some("unregistered_boundary")
    } else if !facts.admitted {
        Some("unadmitted")
    } else if !facts.refusal_gate_open {
        Some("refusal_gate")
    } else if facts.checkpoint_required && !facts.checkpoint_ready {
        Some("checkpoint_unavailable")
    } else {
        None
    };
    if let Some(reason) = refusal {
        return CommitVerdict {
            decision: if reason == "unadmitted" {
                CommitDecision::Deferred
            } else if reason == "refusal_gate" || reason == "checkpoint_unavailable" {
                CommitDecision::Refused
            } else {
                CommitDecision::Denied
            },
            reason: reason.to_string(),
            order: Vec::new(),
            memory_publish: false,
        };
    }
    let mut order = vec!["refusal_gates".to_string()];
    let memory_publish = facts.memory_flush_ready && facts.snapshot_immutable;
    if memory_publish {
        order.push("memory_publish".to_string());
    }
    if facts.transcript_ready {
        order.push("transcript_commit".to_string());
    }
    if facts.session_rebind_ready {
        order.push("session_rebind".to_string());
    }
    order.push("cache_boundary".to_string());
    CommitVerdict {
        decision: CommitDecision::Ordered,
        reason: if facts.compression {
            "compression_commit_order"
        } else {
            "boundary_commit_order"
        }
        .to_string(),
        order,
        memory_publish,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(json: &str) -> Value {
        serde_json::from_str(json).expect("valid test JSON")
    }

    #[test]
    fn python_defaults_and_ordering_constants() {
        assert_eq!(MEMORY_CHAR_LIMIT, 2200);
        assert_eq!(USER_CHAR_LIMIT, 1375);
        assert_eq!(MAX_CONSOLIDATION_FAILURES_PER_TURN, 3);
        assert_eq!(ENTRY_DELIMITER, "\n§\n");
        assert_eq!(header_for("user"), USER_HEADER);
        assert_eq!(header_for("memory"), MEMORY_HEADER);
        assert!(!CACHE_BREAK_CAUSES.contains(&"memory_revision"));
    }

    #[test]
    fn normalization_is_bom_aware_stripped_deduped_and_never_truncated() {
        let raw = format!(
            "\u{feff}first{}\n  second  {}\u{feff}first{}third",
            ENTRY_DELIMITER, ENTRY_DELIMITER, ENTRY_DELIMITER
        );
        let facts = SectionFacts {
            section: "user".to_string(),
            raw,
            has_bom: true,
            char_limit: 2,
        };
        let verdict = normalize_section(&facts);
        assert_eq!(verdict.section, "user");
        assert_eq!(verdict.header, USER_HEADER);
        assert_eq!(
            verdict.entries,
            vec!["first", "second", "\u{feff}first", "third"]
        );
        // The third "first" has a glued BOM, so it is a distinct entry.
        assert_eq!(verdict.duplicates_dropped, 0);
        assert!(verdict.over_cap);
        assert!(!verdict.empty);

        let dup = SectionFacts {
            section: "memory".to_string(),
            raw: format!("a{ENTRY_DELIMITER}a{ENTRY_DELIMITER}b"),
            has_bom: false,
            char_limit: 0,
        };
        let verdict = normalize_section(&dup);
        assert_eq!(verdict.entries, vec!["a", "b"]);
        assert_eq!(verdict.duplicates_dropped, 1);
        assert_eq!(verdict.limit, MEMORY_CHAR_LIMIT);
    }

    #[test]
    fn read_and_write_fail_closed_on_foreign_profile_or_unbound_multiplex() {
        let read = ReadFacts::from_value(&value(
            r#"{"host_feature_enabled":true,"target_enabled":true,"profile_ok":false,"read_ok":true}"#,
        ));
        assert_eq!(
            read_eligibility(&read).decision,
            ReadDecision::DeniedForeignProfile
        );

        let write = WriteFacts::from_value(&value(
            r#"{"host_feature_enabled":true,"target_enabled":true,"profile_ok":true,"scope_bound":false,"multiplex_active":true,"read_ok":true}"#,
        ));
        assert_eq!(
            write_eligibility(&write).decision,
            WriteDecision::DeniedUnscoped
        );
    }

    #[test]
    fn write_gates_are_ordered_and_retry_cap_is_terminal() {
        let base = r#"
            {"host_feature_enabled":true,"target_enabled":true,"profile_ok":true,
             "scope_bound":true,"multiplex_active":true,"read_ok":true,"commit":true,
             "grows":true,"final_chars":10,"char_limit":5}
        "#;
        let mut facts = WriteFacts::from_value(&value(base));
        assert_eq!(
            write_eligibility(&facts).decision,
            WriteDecision::OverBudget
        );
        facts.threat_hit = true;
        assert_eq!(
            write_eligibility(&facts).decision,
            WriteDecision::ThreatBlocked
        );
        facts.threat_hit = false;
        facts.consolidation_failures = 3;
        let terminal = write_eligibility(&facts);
        assert_eq!(terminal.decision, WriteDecision::TerminalRetryCap);
        assert!(terminal.terminal);
        assert!(!terminal.changed);
    }

    #[test]
    fn profile_scope_denies_foreign_and_requires_rebind_on_home_mismatch() {
        let foreign = ProfileFacts::from_value(&value(
            r#"{"multiplex_active":true,"owner_profile":"alpha","caller_profile":"beta","scope_bound":true,"current_home_matches_owner":true}"#,
        ));
        let verdict = profile_scope(&foreign);
        assert!(verdict.denied);
        assert_eq!(verdict.decision, ProfileDecision::DeniedForeignProfile);
        assert!(!verdict.may_serve);

        let rebound = ProfileFacts::from_value(&value(
            r#"{"multiplex_active":true,"owner_profile":"alpha","caller_profile":"alpha","scope_bound":true,"current_home_matches_owner":false}"#,
        ));
        assert_eq!(
            profile_scope(&rebound).decision,
            ProfileDecision::EnterOwner
        );
        assert!(!profile_scope(&rebound).may_serve);
    }

    #[test]
    fn memory_revision_never_breaks_the_cached_prefix() {
        let facts = InjectionFacts::from_value(&value(
            r#"{"profile_ok":true,"boundary_registered":true,"target_enabled":true,
                "snapshot_frozen":true,"snapshot_nonempty":true,"mid_conversation":true,
                "memory_revision_changed":true,"commit_admitted":false,"compression":false,
                "has_cached_prompt":true,"cached_fingerprint":"v1","rebuilt_fingerprint":"v1"}"#,
        ));
        let verdict = injection_boundary(&facts);
        assert_eq!(verdict.action, InjectionAction::FrozenSnapshot);
        assert!(verdict.injected);
        assert!(!verdict.cache_break);
        assert!(verdict.preserve_identity);
    }

    #[test]
    fn commit_order_publishes_memory_before_the_transcript_and_cache_boundary() {
        let facts = CommitFacts::from_value(&value(
            r#"{"profile_ok":true,"boundary_registered":true,"admitted":true,
                "refusal_gate_open":true,"snapshot_immutable":true,"memory_flush_ready":true,
                "transcript_ready":true,"session_rebind_ready":true,"compression":true}"#,
        ));
        let verdict = commit_order(&facts);
        assert_eq!(verdict.decision, CommitDecision::Ordered);
        assert!(verdict.memory_publish);
        assert_eq!(
            verdict.order,
            vec![
                "refusal_gates",
                "memory_publish",
                "transcript_commit",
                "session_rebind",
                "cache_boundary"
            ]
        );

        let unadmitted = CommitFacts {
            admitted: false,
            ..facts.clone()
        };
        assert_eq!(commit_order(&unadmitted).decision, CommitDecision::Deferred);
        assert!(!commit_order(&unadmitted).memory_publish);
    }
}
