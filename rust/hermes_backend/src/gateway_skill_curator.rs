//! Pure decision core for the skill curator / bundles / hub surface (F8-Ops).
//!
//! Source of truth (all read via `ast` by the fixture generator, never imported at runtime):
//!   * `agent/curator.py` — `should_run_now`, `apply_automatic_transitions` and the
//!     `curator:` defaults; `agent/idle_schedule.py` — `interval_due` first-sight seeding.
//!   * `agent/skill_bundles.py` — content-digest signature, alphabetical duplicate-slug
//!     resolution and the rule that a bundle wins over a same-named skill in slash dispatch.
//!   * `agent/skill_utils.py` — tier precedence / shadowing / ambiguity, disabled-name
//!     resolution and `ESSENTIAL_SKILLS`; `agent/skill_commands.py` — slash-key and disabled
//!     member filters; `cli.py` — bundle-wins dispatch.
//!   * `tools/skills_hub_*.py` — `TRUST_RANK` / `_dedupe_by_trust`, per-source
//!     `trust_level_for`, and `check_for_skill_updates` status precedence.
//!   * `skills/AGENTS.md`, root `AGENTS.md`, `agent/AGENTS.md` — authoring hardlines and the
//!     prompt-cache invariant (skills ride a USER message; the system prompt and toolsets are
//!     byte-stable mid-conversation; compression is the only sanctioned cache break).
//!
//! # Purity / reuse contract
//!
//! No filesystem, environment, clock, config-file, network or process-global state is read. Every
//! input is an injected fact, so the Python mirror in `migration/gen_gateway_skill_curator_fixtures.py`
//! replays the same cases byte-for-byte. Scanning, hashing, YAML/file walks, ISO parsing and the
//! live scheduler stay in Python; this module consumes their findings.
//!
//! This module **composes rather than duplicates** two existing pure cores:
//!   * [`hermes_core::skill_curator`] owns stale/archive thresholds, classification, curation
//!     decisions and merge deduplication — called here with injected facts.
//!   * [`crate::gateway_skill_guard`] owns install trust levels and the install policy — called
//!     here for hub install/update decisions.
//!
//! Two invariants are enforced here, not merely documented: a catalog churn (bundle signature,
//! skill catalog, hub update or explicit reload) refetches command maps/catalogs only and NEVER
//! invalidates a stored system prompt; and skill content is injected as a user row, so the
//! toolsets and the cached prefix stay byte-stable.

use std::collections::{BTreeMap, BTreeSet};

use hermes_core::skill_curator::{
    CuratorConfig, DEFAULT_ARCHIVE_AFTER_DAYS, DEFAULT_INTERVAL_HOURS, DEFAULT_MIN_IDLE_HOURS,
    DEFAULT_STALE_AFTER_DAYS, MIN_SIMILARITY_MILLI, SimilarityFact, SkillUsage, UsageSource,
    classify_staleness, curator_config, plan_curation, plan_merge_with_threshold,
};
use serde::Serialize;
use serde_json::Value;

use crate::gateway_skill_guard::{ScanVerdict, TRUSTED_REPOS, TrustLevel, install_decision};

/// `agent/curator.py` seed summary, pinned by the fixture generator.
pub const SEED_SUMMARY: &str = "deferred first run — curator seeded, will run after one interval; use `hermes curator run --dry-run` to preview now";
/// `agent/skill_utils.py::ESSENTIAL_SKILLS` — never disableable.
pub const ESSENTIAL_SKILL: &str = "hermes-agent";
/// `agent/skill_utils.py` precedence tiers (lower wins).
pub const TIER_PROJECT: u8 = 0;
pub const TIER_LOCAL: u8 = 1;
pub const TIER_CREATE_DIR: u8 = 2;
pub const TIER_EXTERNAL: u8 = 3;
/// Milliseconds in one hour (integer time; no float clock arithmetic).
const HOUR_MS: i64 = 3_600_000;

fn string(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn optional_string(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.is_empty())
}

fn string_array(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key).map(string_array).unwrap_or_default()
}

fn boolean(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn float(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn integer(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn unsigned(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn optional_integer(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

// --------------------------------------------------------------------------- //
// Facts (all injected; no live reads)
// --------------------------------------------------------------------------- //

/// `should_run_now` / `interval_due` inputs. `last_run_ms` is the caller's parsed
/// `state["last_run_at"]` (`None` = first sight, which seeds and defers).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IntervalFacts {
    pub enabled: bool,
    pub paused: bool,
    pub last_run_ms: Option<i64>,
    pub now_ms: i64,
    /// Caller's idle check (`should_run_now` leaves idleness to its caller).
    pub idle_hours: f64,
}

impl Default for IntervalFacts {
    fn default() -> Self {
        Self {
            enabled: true,
            paused: false,
            last_run_ms: None,
            now_ms: 0,
            idle_hours: 0.0,
        }
    }
}

impl IntervalFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            enabled: raw.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            paused: boolean(raw, "paused"),
            last_run_ms: optional_integer(raw, "last_run_ms"),
            now_ms: integer(raw, "now_ms"),
            idle_hours: float(raw, "idle_hours"),
        }
    }
}

/// One row fed to `hermes_core::skill_curator::SkillUsage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageFact {
    pub name: String,
    pub last_used_ms: i64,
    pub use_count: u64,
    pub source: String,
}

impl UsageFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            last_used_ms: integer(raw, "last_used_ms"),
            use_count: unsigned(raw, "use_count"),
            source: string(raw, "source"),
        }
    }

    fn to_core(&self) -> SkillUsage {
        SkillUsage {
            name: self.name.clone(),
            last_used_ms: self.last_used_ms,
            use_count: self.use_count,
            source: UsageSource::parse(&self.source),
        }
    }
}

/// One injected `(path, content digest)` pair, mirroring `_bundles_sig` / `bundle_content_hash`.
/// The caller hashes; this core only orders and compares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DigestEntryFact {
    pub path: String,
    pub digest: String,
}

impl DigestEntryFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            path: string(raw, "path"),
            digest: string(raw, "digest"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DigestFacts {
    pub entries: Vec<DigestEntryFact>,
    /// Signature the cached scan was built at; empty means "not scanned yet".
    pub cached_signature: String,
}

impl DigestFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            entries: raw
                .get("entries")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(DigestEntryFact::from_value).collect())
                .unwrap_or_default(),
            cached_signature: string(raw, "cached_signature"),
        }
    }
}

/// One hub search result before deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubMetaFact {
    pub identifier: String,
    pub trust: String,
    pub source: String,
}

impl HubMetaFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            identifier: string(raw, "identifier"),
            trust: string(raw, "trust"),
            source: string(raw, "source"),
        }
    }
}

/// One parsed bundle YAML plus its resolved members (availability is injected).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleMemberFact {
    pub identifier: String,
    pub canonical_name: String,
    pub available: bool,
}

impl BundleMemberFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            identifier: string(raw, "identifier"),
            canonical_name: string(raw, "canonical_name"),
            available: boolean(raw, "available"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleFact {
    pub name: String,
    pub slug: String,
    pub path: String,
    /// False for a malformed YAML/entry that `_load_bundle_file` would skip.
    pub valid: bool,
    pub members: Vec<BundleMemberFact>,
}

impl BundleFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            slug: string(raw, "slug"),
            path: string(raw, "path"),
            valid: boolean(raw, "valid"),
            members: raw
                .get("members")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(BundleMemberFact::from_value).collect())
                .unwrap_or_default(),
        }
    }
}

/// One scanned catalog entry for `resolve_skill_catalog` shadowing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogEntryFact {
    pub name: String,
    pub tier: u8,
    pub root: String,
    /// Resolved realpath or content digest, used by `provably_same_skill`.
    pub identity: String,
    pub is_skill_md: bool,
    pub depth: usize,
    pub path: String,
    /// Relative-path alias that resolves to this entry (ambiguous status only).
    pub load_name: Option<String>,
}

impl CatalogEntryFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            tier: unsigned(raw, "tier") as u8,
            root: string(raw, "root"),
            identity: string(raw, "identity"),
            is_skill_md: boolean(raw, "is_skill_md"),
            depth: unsigned(raw, "depth") as usize,
            path: string(raw, "path"),
            load_name: optional_string(raw, "load_name"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DisableFacts {
    /// `skills.disabled` (global).
    pub global: Vec<String>,
    /// `skills.platform_disabled` keyed by platform.
    pub by_platform: BTreeMap<String, Vec<String>>,
    pub platform: String,
    /// Extra names that can never be disabled; `ESSENTIAL_SKILL` is always included.
    pub essential: Vec<String>,
}

impl DisableFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            global: strings(raw, "global"),
            by_platform: raw
                .get("by_platform")
                .and_then(Value::as_object)
                .map(|object| {
                    object
                        .iter()
                        .map(|(key, value)| (key.clone(), string_array(value)))
                        .collect()
                })
                .unwrap_or_default(),
            platform: string(raw, "platform"),
            essential: strings(raw, "essential"),
        }
    }
}

/// One installed hub skill for update-status and install-policy decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubEntryFact {
    pub name: String,
    pub identifier: String,
    pub source: String,
    /// Trust recorded in `lock.json` (or the official index entry).
    pub index_trust: String,
    pub recorded_revision: Option<String>,
    pub current_revision: Option<String>,
    pub recorded_hash: String,
    pub upstream_hash: Option<String>,
    pub install_valid: bool,
    pub orphaned: bool,
    pub adapter_available: bool,
    pub force: bool,
    /// Scanner verdict from `gateway_skill_guard`, injected.
    pub scan_verdict: String,
    pub finding_count: u64,
}

impl HubEntryFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            identifier: string(raw, "identifier"),
            source: string(raw, "source"),
            index_trust: string(raw, "index_trust"),
            recorded_revision: optional_string(raw, "recorded_revision"),
            current_revision: optional_string(raw, "current_revision"),
            recorded_hash: string(raw, "recorded_hash"),
            upstream_hash: optional_string(raw, "upstream_hash"),
            install_valid: raw
                .get("install_valid")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            orphaned: boolean(raw, "orphaned"),
            adapter_available: raw
                .get("adapter_available")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            force: boolean(raw, "force"),
            scan_verdict: string(raw, "scan_verdict"),
            finding_count: unsigned(raw, "finding_count"),
        }
    }
}

/// One injected similarity fact for `hermes_core::skill_curator::plan_merge_with_threshold`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeCandidateFact {
    pub source: String,
    pub target: String,
    pub score_milli: u64,
}

impl MergeCandidateFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            source: string(raw, "source"),
            target: string(raw, "target"),
            score_milli: unsigned(raw, "score_milli"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CacheFacts {
    /// Skill catalog set/signature changed independently of the bundle signature.
    pub skill_catalog_changed: bool,
    /// Explicit reload (e.g. `/reload-skills`).
    pub force_reload: bool,
}

impl CacheFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            skill_catalog_changed: boolean(raw, "skill_catalog_changed"),
            force_reload: boolean(raw, "force_reload"),
        }
    }
}

/// Everything the core needs for one decide call.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CuratorFacts {
    pub interval: IntervalFacts,
    pub usages: Vec<UsageFact>,
    /// Injected `curator:` config section.
    pub config: Value,
    /// Injected current clock for usage classification (no live clock read).
    pub now_ms: i64,
    pub digest: DigestFacts,
    pub bundles: Vec<BundleFact>,
    /// Skill slash-command keys (without the leading `/`) for bundle shadowing.
    pub skill_keys: Vec<String>,
    /// User-typed commands to resolve, in input order.
    pub commands: Vec<String>,
    pub catalog: Vec<CatalogEntryFact>,
    pub disabled: DisableFacts,
    pub hub: Vec<HubEntryFact>,
    pub merge_candidates: Vec<MergeCandidateFact>,
    pub cache: CacheFacts,
}

impl CuratorFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            interval: raw
                .get("interval")
                .map(IntervalFacts::from_value)
                .unwrap_or_default(),
            usages: raw
                .get("usages")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(UsageFact::from_value).collect())
                .unwrap_or_default(),
            config: raw.get("config").cloned().unwrap_or_else(|| Value::Null),
            now_ms: integer(raw, "now_ms"),
            digest: raw
                .get("digest")
                .map(DigestFacts::from_value)
                .unwrap_or_default(),
            bundles: raw
                .get("bundles")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(BundleFact::from_value).collect())
                .unwrap_or_default(),
            skill_keys: strings(raw, "skill_keys"),
            commands: strings(raw, "commands"),
            catalog: raw
                .get("catalog")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(CatalogEntryFact::from_value).collect())
                .unwrap_or_default(),
            disabled: raw
                .get("disabled")
                .map(DisableFacts::from_value)
                .unwrap_or_default(),
            hub: raw
                .get("hub")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(HubEntryFact::from_value).collect())
                .unwrap_or_default(),
            merge_candidates: raw
                .get("merge_candidates")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(MergeCandidateFact::from_value).collect())
                .unwrap_or_default(),
            cache: raw
                .get("cache")
                .map(CacheFacts::from_value)
                .unwrap_or_default(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts
// --------------------------------------------------------------------------- //

/// The four resolved `curator:` thresholds (from the reused pure core).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigView {
    pub stale_after_days: f64,
    pub archive_after_days: f64,
    pub min_idle_hours: f64,
    pub interval_hours: f64,
}

impl ConfigView {
    fn from_core(config: &CuratorConfig) -> Self {
        Self {
            stale_after_days: config.stale_after_days,
            archive_after_days: config.archive_after_days,
            min_idle_hours: config.min_idle_hours,
            interval_hours: config.interval_hours,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IntervalVerdict {
    pub eligible: bool,
    /// Fixed vocabulary: disabled, paused, first_sight_seeded, interval_not_due,
    /// idle_not_reached, due.
    pub reason: String,
    /// True when `last_run_ms` was absent (Python seeds and defers one interval).
    pub seeded: bool,
    pub interval_hours: f64,
    pub min_idle_hours: f64,
    pub elapsed_hours: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StalenessRow {
    pub name: String,
    pub staleness: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CurationRow {
    pub name: String,
    pub kind: String,
    pub staleness: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DigestVerdict {
    /// Canonical `path\x1fdigest\x1e...` signature.
    pub signature: String,
    pub changed: bool,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubDedupeRow {
    pub identifier: String,
    pub trust: String,
    pub source: String,
    pub rank: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubDedupeVerdict {
    /// Stable order: trust rank descending, first-wins insertion inside a rank.
    pub rows: Vec<HubDedupeRow>,
    pub identifiers: Vec<String>,
    /// Sorted unique identifiers that lost a lower/equal-trust duplicate.
    pub duplicates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleResolutionRow {
    pub command: String,
    pub resolved_key: Option<String>,
    /// bundle | skill | none — a bundle always wins over a same-named skill.
    pub source: String,
    pub loaded: Vec<String>,
    pub disabled: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleVerdict {
    pub resolutions: Vec<BundleResolutionRow>,
    /// Sorted slugs skipped because an alphabetically earlier bundle already owned them.
    pub duplicate_slugs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogRow {
    pub name: String,
    pub path: String,
    /// unique | ambiguous | shadowed.
    pub status: String,
    pub load_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogVerdict {
    /// Sorted by `(name, path)` so input order never leaks into the verdict.
    pub rows: Vec<CatalogRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DisableVerdict {
    /// Sorted `(global ∪ platform_disabled[platform]) - ESSENTIAL_SKILLS`.
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubUpdateRow {
    pub name: String,
    /// invalid_install | orphaned | unavailable | up_to_date | update_available.
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubInstallRow {
    pub name: String,
    pub trust: String,
    /// allow | ask | block (reused from `gateway_skill_guard`).
    pub decision: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubVerdict {
    pub updates: Vec<HubUpdateRow>,
    pub installs: Vec<HubInstallRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeRow {
    pub source: String,
    pub target: String,
    pub score_milli: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeVerdict {
    pub merges: Vec<MergeRow>,
    pub umbrellas: Vec<String>,
    pub rejected: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CacheVerdict {
    pub catalog_refetched: bool,
    pub command_map_refreshed: bool,
    /// Always false: catalog churn refetches maps only, never the stored prompt.
    pub system_prompt_cache_invalidated: bool,
    pub toolsets_changed: bool,
    /// Always true: a catalog change never touches the cached prefix.
    pub prefix_stable: bool,
    /// Always "user": skill/bundle content rides a user row.
    pub injection_role: String,
    /// Fixed-order machine reasons.
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CuratorVerdict {
    pub interval: IntervalVerdict,
    pub config: ConfigView,
    pub staleness: Vec<StalenessRow>,
    pub curation: Vec<CurationRow>,
    pub digest: DigestVerdict,
    pub hub_dedupe: HubDedupeVerdict,
    pub bundles: BundleVerdict,
    pub catalog: CatalogVerdict,
    pub disabled: DisableVerdict,
    pub hub: HubVerdict,
    pub merge: MergeVerdict,
    pub cache: CacheVerdict,
    pub prefix_stable: bool,
    pub system_prompt_cache_invalidated: bool,
    pub toolsets_changed: bool,
    pub injection_role: String,
}

// --------------------------------------------------------------------------- //
// Decisions
// --------------------------------------------------------------------------- //

/// `agent/curator.py::python_defaults` view, straight from the reused core constants.
pub fn python_defaults() -> ConfigView {
    ConfigView::from_core(&CuratorConfig {
        stale_after_days: DEFAULT_STALE_AFTER_DAYS,
        archive_after_days: DEFAULT_ARCHIVE_AFTER_DAYS,
        min_idle_hours: DEFAULT_MIN_IDLE_HOURS,
        interval_hours: DEFAULT_INTERVAL_HOURS,
    })
}

/// Mirror of `should_run_now` + `interval_due`: disabled, paused and first sight short-circuit;
/// otherwise due once `interval_hours` have elapsed and the caller's idle gate has passed.
pub fn interval_decision(facts: &IntervalFacts, config: &CuratorConfig) -> IntervalVerdict {
    let elapsed = facts
        .last_run_ms
        .map(|last| ((facts.now_ms - last) as f64 / HOUR_MS as f64).max(0.0))
        .unwrap_or(0.0);
    let (eligible, reason) = if !facts.enabled {
        (false, "disabled")
    } else if facts.paused {
        (false, "paused")
    } else if facts.last_run_ms.is_none() {
        (false, "first_sight_seeded")
    } else if elapsed < config.interval_hours {
        (false, "interval_not_due")
    } else if facts.idle_hours < config.min_idle_hours {
        (false, "idle_not_reached")
    } else {
        (true, "due")
    };
    IntervalVerdict {
        eligible,
        reason: reason.to_string(),
        seeded: facts.last_run_ms.is_none(),
        interval_hours: config.interval_hours,
        min_idle_hours: config.min_idle_hours,
        elapsed_hours: elapsed,
    }
}

/// Deterministic `(path, digest)` signature, mirroring `_bundles_sig` (sorted pairs, content
/// digests, never mtimes). Digests are injected; no hashing happens here.
pub fn canonical_signature(entries: &[DigestEntryFact]) -> String {
    let mut pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.digest.as_str()))
        .collect();
    pairs.sort_unstable();
    let mut out = String::new();
    for (index, (path, digest)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push('\x1e');
        }
        out.push_str(path);
        out.push('\x1f');
        out.push_str(digest);
    }
    out
}

fn digest_decision(facts: &DigestFacts) -> DigestVerdict {
    let signature = canonical_signature(&facts.entries);
    DigestVerdict {
        changed: signature != facts.cached_signature,
        signature,
        count: facts.entries.len(),
    }
}

/// `tools/skills_hub_models.py::TRUST_RANK`.
pub fn trust_rank(trust: &str) -> u8 {
    match trust {
        "builtin" => 2,
        "trusted" => 1,
        _ => 0,
    }
}

/// `_dedupe_by_trust` plus `unified_search`'s stable `-TRUST_RANK` sort.
pub fn dedupe_by_trust(results: &[HubMetaFact]) -> HubDedupeVerdict {
    let mut kept: Vec<HubMetaFact> = Vec::new();
    let mut duplicates = BTreeSet::new();
    for result in results {
        if let Some(position) = kept
            .iter()
            .position(|entry| entry.identifier == result.identifier)
        {
            if trust_rank(&result.trust) > trust_rank(&kept[position].trust) {
                kept[position] = result.clone();
            }
            duplicates.insert(result.identifier.clone());
        } else {
            kept.push(result.clone());
        }
    }
    let mut indexed: Vec<(usize, HubMetaFact)> = kept.into_iter().enumerate().collect();
    indexed.sort_by_key(|(index, entry)| (std::cmp::Reverse(trust_rank(&entry.trust)), *index));
    let rows: Vec<HubDedupeRow> = indexed
        .iter()
        .map(|(_, entry)| HubDedupeRow {
            identifier: entry.identifier.clone(),
            trust: entry.trust.clone(),
            source: entry.source.clone(),
            rank: trust_rank(&entry.trust),
        })
        .collect();
    HubDedupeVerdict {
        identifiers: rows.iter().map(|row| row.identifier.clone()).collect(),
        rows,
        duplicates: duplicates.into_iter().collect(),
    }
}

/// `slugify_skill_name`: lower, spaces/underscores to `-`, strip non-word, collapse `-`, trim.
pub fn slugify(name: &str) -> String {
    let mut collapsed = String::new();
    for character in name.to_lowercase().chars() {
        if character == ' ' || character == '_' {
            collapsed.push('-');
        } else if character.is_alphanumeric() || character == '-' {
            collapsed.push(character);
        }
    }
    let mut result = String::new();
    let mut previous_hyphen = false;
    for character in collapsed.chars() {
        if character == '-' {
            if !previous_hyphen {
                result.push(character);
            }
            previous_hyphen = true;
        } else {
            result.push(character);
            previous_hyphen = false;
        }
    }
    result.trim_matches('-').to_string()
}

/// `resolve_slash_key`: exact `/{lower}` first, then `_` → `-` (Telegram rewrite).
fn resolve_slash_key(command: &str, keys: &BTreeSet<String>) -> Option<String> {
    if command.is_empty() {
        return None;
    }
    let exact = format!("/{}", command.to_lowercase());
    if keys.contains(&exact) {
        return Some(exact);
    }
    let normalized = format!("/{}", command.replace('_', "-").to_lowercase());
    if keys.contains(&normalized) {
        Some(normalized)
    } else {
        None
    }
}

fn member_disabled(member: &BundleMemberFact, disabled: &BTreeSet<String>) -> bool {
    if disabled.contains(&member.canonical_name) || disabled.contains(&member.identifier) {
        return true;
    }
    match member.canonical_name.split_once(':') {
        Some((_, tail)) => disabled.contains(tail),
        None => false,
    }
}

/// Bundle shadowing and member filtering. Bundles win over a same-named skill in slash dispatch,
/// duplicate slugs keep the alphabetically first file, and disabled members are re-filtered here
/// because bundle loading bypasses the scan-time disabled filter.
pub fn bundle_decision(facts: &CuratorFacts, disabled: &BTreeSet<String>) -> BundleVerdict {
    let mut by_slug: BTreeMap<String, &BundleFact> = BTreeMap::new();
    let mut duplicate_slugs = BTreeSet::new();
    for bundle in &facts.bundles {
        if !bundle.valid {
            continue;
        }
        let key = format!("/{}", bundle.slug);
        if by_slug.contains_key(&key) {
            duplicate_slugs.insert(bundle.slug.clone());
            continue;
        }
        by_slug.insert(key, bundle);
    }
    let mut keys: BTreeSet<String> = by_slug.keys().cloned().collect();
    keys.extend(
        facts
            .skill_keys
            .iter()
            .map(|key| format!("/{}", key.to_lowercase())),
    );

    let resolutions: Vec<BundleResolutionRow> = facts
        .commands
        .iter()
        .map(|command| {
            let resolved_key = resolve_slash_key(command, &keys);
            let Some(ref key) = resolved_key else {
                return BundleResolutionRow {
                    command: command.clone(),
                    resolved_key: None,
                    source: "none".to_string(),
                    loaded: Vec::new(),
                    disabled: Vec::new(),
                    missing: Vec::new(),
                };
            };
            let Some(bundle) = by_slug.get(key) else {
                return BundleResolutionRow {
                    command: command.clone(),
                    resolved_key: resolved_key.clone(),
                    source: "skill".to_string(),
                    loaded: Vec::new(),
                    disabled: Vec::new(),
                    missing: Vec::new(),
                };
            };
            let mut seen = BTreeSet::new();
            let mut loaded = Vec::new();
            let mut disabled_members = Vec::new();
            let mut missing = Vec::new();
            for member in &bundle.members {
                if member.identifier.is_empty() || !seen.insert(member.identifier.clone()) {
                    continue;
                }
                if !member.available {
                    missing.push(member.identifier.clone());
                } else if member_disabled(member, disabled) {
                    disabled_members.push(member.canonical_name.clone());
                } else {
                    loaded.push(member.canonical_name.clone());
                }
            }
            BundleResolutionRow {
                command: command.clone(),
                resolved_key: resolved_key.clone(),
                source: "bundle".to_string(),
                loaded,
                disabled: disabled_members,
                missing,
            }
        })
        .collect();

    BundleVerdict {
        resolutions,
        duplicate_slugs: duplicate_slugs.into_iter().collect(),
    }
}

fn candidate_rank(entry: &CatalogEntryFact) -> (u8, usize) {
    (if entry.is_skill_md { 0 } else { 1 }, entry.depth)
}

/// `pick_skill_candidate`: lowest tier wins; one tier resolves only a lone candidate or a
/// provably identical same-root copy with a strictly better rank, otherwise it is ambiguous.
fn pick_candidate(indexes: &[usize], entries: &[CatalogEntryFact]) -> Option<usize> {
    let top = indexes.iter().map(|&index| entries[index].tier).min()?;
    let contenders: Vec<usize> = indexes
        .iter()
        .copied()
        .filter(|&index| entries[index].tier == top)
        .collect();
    if contenders.len() > 1 {
        let same_root = contenders
            .iter()
            .all(|&index| entries[index].root == entries[contenders[0]].root);
        let same_identity = contenders
            .iter()
            .all(|&index| entries[index].identity == entries[contenders[0]].identity);
        if same_root && same_identity {
            let mut ranked = contenders.clone();
            ranked.sort_by_key(|&index| candidate_rank(&entries[index]));
            if candidate_rank(&entries[ranked[0]]) != candidate_rank(&entries[ranked[1]]) {
                return Some(ranked[0]);
            }
        }
        return None;
    }
    Some(contenders[0])
}

/// `resolve_skill_catalog` status/load-name annotation, deterministically ordered.
pub fn catalog_decision(entries: &[CatalogEntryFact]) -> CatalogVerdict {
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        groups.entry(entry.name.as_str()).or_default().push(index);
    }
    let winners: BTreeMap<&str, Option<usize>> = groups
        .iter()
        .map(|(name, indexes)| (*name, pick_candidate(indexes, entries)))
        .collect();
    let mut rows: Vec<CatalogRow> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let group = &groups[entry.name.as_str()];
            let higher = group.iter().any(|&other| entries[other].tier < entry.tier);
            let winner = winners[entry.name.as_str()];
            let (status, load_name) = if higher || (winner.is_some() && winner != Some(index)) {
                ("shadowed", None)
            } else if winner == Some(index) {
                ("unique", Some(entry.name.clone()))
            } else {
                ("ambiguous", entry.load_name.clone())
            };
            CatalogRow {
                name: entry.name.clone(),
                path: entry.path.clone(),
                status: status.to_string(),
                load_name,
            }
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
    CatalogVerdict { rows }
}

/// `get_disabled_skill_names`: global ∪ platform list, minus `ESSENTIAL_SKILLS`.
pub fn disable_decision(facts: &DisableFacts) -> DisableVerdict {
    let mut disabled: BTreeSet<String> = facts.global.iter().cloned().collect();
    if let Some(platform) = facts.by_platform.get(&facts.platform) {
        disabled.extend(platform.iter().cloned());
    }
    disabled.insert(ESSENTIAL_SKILL.to_string());
    disabled.extend(facts.essential.iter().cloned());
    let mut essential: BTreeSet<String> = facts.essential.iter().cloned().collect();
    essential.insert(ESSENTIAL_SKILL.to_string());
    DisableVerdict {
        disabled: disabled.difference(&essential).cloned().collect(),
    }
}

/// Per-source trust: GitHub/skills.sh resolve `owner/repo` against `TRUSTED_REPOS`; the official
/// index uses its recorded trust; every other adapter is community.
pub fn hub_trust(entry: &HubEntryFact) -> TrustLevel {
    match entry.source.as_str() {
        "github" | "skills.sh" | "skills-sh" => {
            let parts: Vec<&str> = entry.identifier.splitn(3, '/').collect();
            if parts.len() >= 2 {
                let repo = format!("{}/{}", parts[0], parts[1]);
                if TRUSTED_REPOS.contains(&repo.as_str()) {
                    return TrustLevel::Trusted;
                }
            }
            TrustLevel::Community
        }
        "official" => TrustLevel::parse(&entry.index_trust),
        _ => TrustLevel::Community,
    }
}

/// `check_for_skill_updates` status precedence plus the reused install policy.
pub fn hub_decision(entries: &[HubEntryFact]) -> HubVerdict {
    let mut updates = Vec::new();
    let mut installs = Vec::new();
    for entry in entries {
        let status = if !entry.install_valid {
            "invalid_install"
        } else if entry.orphaned {
            "orphaned"
        } else if !entry.adapter_available {
            "unavailable"
        } else if entry.recorded_revision.is_some()
            && entry.recorded_revision == entry.current_revision
        {
            "up_to_date"
        } else {
            match &entry.upstream_hash {
                None => "unavailable",
                Some(hash) if hash == &entry.recorded_hash => "up_to_date",
                Some(_) => "update_available",
            }
        };
        updates.push(HubUpdateRow {
            name: entry.name.clone(),
            status: status.to_string(),
        });

        let trust = hub_trust(entry);
        let verdict = ScanVerdict::parse(&entry.scan_verdict);
        let (decision, reason) =
            install_decision(trust, verdict, entry.force, entry.finding_count as usize);
        installs.push(HubInstallRow {
            name: entry.name.clone(),
            trust: trust.as_str().to_string(),
            decision: decision.as_str().to_string(),
            reason,
        });
    }
    HubVerdict { updates, installs }
}

/// Merge/dedup planning delegated to `hermes_core::skill_curator` (no reimplementation).
pub fn merge_decision(candidates: &[MergeCandidateFact]) -> MergeVerdict {
    let core: Vec<SimilarityFact> = candidates
        .iter()
        .map(|fact| SimilarityFact {
            source: fact.source.clone(),
            target: fact.target.clone(),
            score_milli: fact.score_milli as u32,
        })
        .collect();
    let plan = plan_merge_with_threshold(&core, MIN_SIMILARITY_MILLI);
    let value = plan.to_json();
    let merges = value["merges"]
        .as_array()
        .map(|array| {
            array
                .iter()
                .map(|row| MergeRow {
                    source: string(row, "source"),
                    target: string(row, "target"),
                    score_milli: unsigned(row, "score_milli"),
                })
                .collect()
        })
        .unwrap_or_default();
    MergeVerdict {
        merges,
        umbrellas: strings(&value, "umbrellas"),
        rejected: strings(&value, "rejected"),
    }
}

/// Catalog churn refetches command maps/catalogs only. The prompt prefix and toolsets never move.
fn cache_decision(facts: &CacheFacts, digest: &DigestVerdict, hub: &HubVerdict) -> CacheVerdict {
    let hub_update = hub
        .updates
        .iter()
        .any(|row| row.status == "update_available");
    let churn = digest.changed || facts.skill_catalog_changed || hub_update || facts.force_reload;
    let mut reasons = Vec::new();
    if digest.changed {
        reasons.push("digest:changed".to_string());
    }
    if facts.skill_catalog_changed {
        reasons.push("catalog:changed".to_string());
    }
    if hub_update {
        reasons.push("hub:update_available".to_string());
    }
    if facts.force_reload {
        reasons.push("reload:forced".to_string());
    }
    CacheVerdict {
        catalog_refetched: churn,
        command_map_refreshed: churn,
        system_prompt_cache_invalidated: false,
        toolsets_changed: false,
        prefix_stable: true,
        injection_role: "user".to_string(),
        reasons,
    }
}

/// Compose every sub-decision. Total function: unsafe input never panics; absent facts fall back
/// to the Python defaults pinned in the reused cores.
pub fn decide(facts: &CuratorFacts) -> CuratorVerdict {
    let config = curator_config(&facts.config);
    let interval = interval_decision(&facts.interval, &config);
    let cores: Vec<SkillUsage> = facts.usages.iter().map(UsageFact::to_core).collect();
    let staleness = cores
        .iter()
        .map(|usage| StalenessRow {
            name: usage.name.clone(),
            staleness: classify_staleness(usage, facts.now_ms, &facts.config)
                .as_str()
                .to_string(),
        })
        .collect();
    let curation = plan_curation(&cores, facts.now_ms, &facts.config)
        .iter()
        .map(|action| {
            let value = action.to_json();
            CurationRow {
                name: string(&value, "name"),
                kind: string(&value, "kind"),
                staleness: string(&value, "staleness"),
            }
        })
        .collect();

    let digest = digest_decision(&facts.digest);
    let disabled = disable_decision(&facts.disabled);
    let disabled_set: BTreeSet<String> = disabled.disabled.iter().cloned().collect();
    let hub_dedupe = dedupe_by_trust(
        &facts
            .hub
            .iter()
            .map(|entry| HubMetaFact {
                identifier: entry.identifier.clone(),
                trust: hub_trust(entry).as_str().to_string(),
                source: entry.source.clone(),
            })
            .collect::<Vec<_>>(),
    );
    let bundles = bundle_decision(facts, &disabled_set);
    let catalog = catalog_decision(&facts.catalog);
    let hub = hub_decision(&facts.hub);
    let merge = merge_decision(&facts.merge_candidates);
    let cache = cache_decision(&facts.cache, &digest, &hub);

    CuratorVerdict {
        interval,
        config: ConfigView::from_core(&config),
        staleness,
        curation,
        digest,
        hub_dedupe,
        bundles,
        catalog,
        disabled,
        hub,
        merge,
        cache,
        prefix_stable: true,
        system_prompt_cache_invalidated: false,
        toolsets_changed: false,
        injection_role: "user".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> CuratorFacts {
        CuratorFacts {
            interval: IntervalFacts {
                enabled: true,
                now_ms: HOUR_MS * 200,
                last_run_ms: Some(0),
                idle_hours: 24.0,
                paused: false,
            },
            config: json!({}),
            ..CuratorFacts::from_value(&json!({}))
        }
    }

    #[test]
    fn python_defaults_match_the_reused_core() {
        let defaults = python_defaults();
        assert_eq!(defaults.stale_after_days, 14.0);
        assert_eq!(defaults.archive_after_days, 30.0);
        assert_eq!(defaults.min_idle_hours, 2.0);
        assert_eq!(defaults.interval_hours, 168.0);
    }

    #[test]
    fn first_sight_seeds_and_defers() {
        let mut facts = base();
        facts.interval.last_run_ms = None;
        let verdict = decide(&facts);
        assert!(!verdict.interval.eligible);
        assert_eq!(verdict.interval.reason, "first_sight_seeded");
        assert!(verdict.interval.seeded);
    }

    #[test]
    fn signature_is_order_independent_and_detects_churn() {
        let entries = vec![
            DigestEntryFact {
                path: "b.yaml".to_string(),
                digest: "2".to_string(),
            },
            DigestEntryFact {
                path: "a.yaml".to_string(),
                digest: "1".to_string(),
            },
        ];
        let signature = canonical_signature(&entries);
        let reversed = canonical_signature(&[entries[1].clone(), entries[0].clone()]);
        assert_eq!(signature, reversed);
        assert!(signature.starts_with("a.yaml\x1f1\x1eb.yaml\x1f2"));
    }

    #[test]
    fn bundle_wins_over_skill_and_duplicate_slug_is_dropped() {
        let mut facts = base();
        facts.bundles.push(BundleFact {
            name: "Deploy".to_string(),
            slug: "deploy".to_string(),
            path: "a.yaml".to_string(),
            valid: true,
            members: vec![],
        });
        facts.bundles.push(BundleFact {
            name: "Deploy2".to_string(),
            slug: "deploy".to_string(),
            path: "b.yaml".to_string(),
            valid: true,
            members: vec![],
        });
        facts.skill_keys.push("deploy".to_string());
        facts.commands.push("deploy".to_string());
        let verdict = decide(&facts);
        assert_eq!(verdict.bundles.resolutions[0].source, "bundle");
        assert_eq!(verdict.bundles.duplicate_slugs, ["deploy"]);
    }

    #[test]
    fn catalog_shadowing_and_essential_disable() {
        let mut facts = base();
        facts.catalog.push(CatalogEntryFact {
            name: "alpha".to_string(),
            tier: TIER_LOCAL,
            root: "/local".to_string(),
            identity: "a".to_string(),
            is_skill_md: true,
            depth: 1,
            path: "/local/alpha/SKILL.md".to_string(),
            load_name: None,
        });
        facts.catalog.push(CatalogEntryFact {
            name: "alpha".to_string(),
            tier: TIER_EXTERNAL,
            root: "/ext".to_string(),
            identity: "b".to_string(),
            is_skill_md: true,
            depth: 1,
            path: "/ext/alpha/SKILL.md".to_string(),
            load_name: None,
        });
        facts.disabled.global.push(ESSENTIAL_SKILL.to_string());
        let verdict = decide(&facts);
        // Rows are sorted by (name, path); "/ext/..." precedes "/local/...", so the
        // higher-tier shadowed entry is first and the winning local entry is second.
        assert_eq!(verdict.catalog.rows[0].status, "shadowed");
        assert_eq!(verdict.catalog.rows[1].status, "unique");
        assert!(verdict.disabled.disabled.is_empty());
    }

    #[test]
    fn cache_churn_never_invalidates_the_prompt() {
        let mut facts = base();
        facts.digest.cached_signature = "stale".to_string();
        let verdict = decide(&facts);
        assert!(verdict.cache.catalog_refetched);
        assert!(!verdict.cache.system_prompt_cache_invalidated);
        assert!(!verdict.cache.toolsets_changed);
        assert!(verdict.prefix_stable);
        assert_eq!(verdict.injection_role, "user");
    }

    #[test]
    fn from_value_tolerates_missing_fields() {
        let facts = CuratorFacts::from_value(&json!({}));
        let verdict = decide(&facts);
        assert!(facts.interval.enabled);
        assert_eq!(verdict.config, python_defaults());
        assert_eq!(verdict.injection_role, "user");
    }
}
