//! Pure curator / learning-loop *decision* slice over injected usage facts.
//!
//! This is the F8-Skill "curator runtime" subset. It ports the deterministic
//! half of `agent/curator.py::apply_automatic_transitions` (the inactivity
//! thresholds and active/stale/archived transitions) and the config-threshold
//! logic of `agent/curator.py::get_*` / `hermes_cli/config_defaults.py`
//! (`curator:` defaults), plus a tiny deduplication planner for the merge
//! suggestions the LLM consolidation pass produces.
//!
//! # Purity contract
//!
//! No filesystem reads, no clock, no environment reads, no config file loads,
//! no LLM calls, no scheduling and no skill writes. Every fact is a function
//! argument: [`SkillUsage`] rows, `now_ms`, an injected `config: &Value`, and
//! injected similarity facts for [`plan_merge`]. The functions only *decide*;
//! a caller that owns the filesystem performs any archive/write.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * The LLM review fork (`CURATOR_REVIEW_PROMPT`), `skill_manage` writes,
//!   `agent/curator_backup.py` snapshots and the ledger.
//! * `should_run_now` / `.curator_state` scheduling. `interval_hours` is parsed
//!   for config parity and exposed on [`CuratorConfig`], but it only gates *when*
//!   the Python curator runs, not how a skill is classified — without a
//!   scheduler and a `last_run_at` fact there is nothing to compare it to here.
//! * Cron-referenced / locked / disabled-name protection, `prune_builtins`,
//!   `created_at` anchoring and `.curator_state` first-sight seeding. A
//!   `last_used_ms <= 0` row is treated as "unanchored" and deferred (Keep).
//! * Real text similarity: [`plan_merge`] only ranks *injected* similarity
//!   facts; it never reads or analyses a SKILL.md.

use std::collections::BTreeSet;

use serde_json::{Value, json};

/// Milliseconds in a day / hour (integer time, no float clock arithmetic).
const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;

/// Defaults from `hermes_cli/config_defaults.py` (curator section, lines
/// 1450-1453) and `agent/curator.py` line 30.
pub const DEFAULT_STALE_AFTER_DAYS: f64 = 14.0;
pub const DEFAULT_ARCHIVE_AFTER_DAYS: f64 = 30.0;
pub const DEFAULT_MIN_IDLE_HOURS: f64 = 2.0;
pub const DEFAULT_INTERVAL_HOURS: f64 = 168.0; // 24 * 7
/// Minimum injected similarity (0..=1000) for a merge suggestion.
pub const MIN_SIMILARITY_MILLI: u32 = 500;

/// Provenance of a usage fact, mirroring `tools/skill_usage.py::created_by`.
/// Only `Agent` is curator-managed (`is_curator_managed`); `Learn` is a
/// learning-signal marker, not a management opt-in (skill_usage.py line 536).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSource {
    Agent,
    Bundled,
    Installed,
    Learn,
    Unknown,
}

impl UsageSource {
    /// Parse an injected provenance string; anything unrecognised is `Unknown`.
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "agent" => Self::Agent,
            "bundled" => Self::Bundled,
            "installed" => Self::Installed,
            "learn" => Self::Learn,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Bundled => "bundled",
            Self::Installed => "installed",
            Self::Learn => "learn",
            Self::Unknown => "unknown",
        }
    }

    /// `created_by: agent` is the curator-management opt-in.
    fn is_managed(&self) -> bool {
        matches!(self, Self::Agent)
    }
}

/// One usage fact, injected by the caller (never read from `.usage.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillUsage {
    pub name: String,
    /// Epoch-milliseconds of last real activity. `<= 0` means "no anchor".
    pub last_used_ms: i64,
    pub use_count: u64,
    pub source: UsageSource,
}

impl SkillUsage {
    /// Parse a usage row; `None` only for a missing/non-string `name`.
    pub fn from_json(value: &Value) -> Option<Self> {
        let name = value.get("name")?.as_str()?.to_string();
        let last_used_ms = value
            .get("last_used_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let use_count = value.get("use_count").and_then(Value::as_u64).unwrap_or(0);
        let source = value.get("source").and_then(Value::as_str).unwrap_or("");
        Some(Self {
            name,
            last_used_ms,
            use_count,
            source: UsageSource::parse(source),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "last_used_ms": self.last_used_ms,
            "use_count": self.use_count,
            "source": self.source.as_str(),
        })
    }
}

/// Lifecycle bucket ported from `tools/skill_usage.py` state names (line 35).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Staleness {
    Active,
    Stale,
    Archived,
}

impl Staleness {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stale => "stale",
            Self::Archived => "archived",
        }
    }
}

/// The four injected `curator:` thresholds, parsed with Python's fallbacks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CuratorConfig {
    pub stale_after_days: f64,
    pub archive_after_days: f64,
    pub min_idle_hours: f64,
    /// Parsed for parity only; scheduling is out of scope (see module docs).
    pub interval_hours: f64,
}

impl CuratorConfig {
    pub fn to_json(&self) -> Value {
        json!({
            "stale_after_days": self.stale_after_days,
            "archive_after_days": self.archive_after_days,
            "min_idle_hours": self.min_idle_hours,
            "interval_hours": self.interval_hours,
        })
    }
}

/// `agent/curator.py::_config_number` + `_bounded_count` (lines 98-134): a
/// count key below 1 falls back to its default; a float key is simply cast.
fn config_number(config: &Value, key: &str, default: f64, floor_one: bool) -> f64 {
    let raw = match config.get(key) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.parse::<f64>().ok(),
        _ => None,
    };
    let value = raw.unwrap_or(default);
    if !value.is_finite() || (floor_one && value < 1.0) {
        return default;
    }
    value
}

/// Parse the injected config `Value` into the four thresholds.
pub fn curator_config(config: &Value) -> CuratorConfig {
    let mut parsed = CuratorConfig {
        stale_after_days: config_number(config, "stale_after_days", DEFAULT_STALE_AFTER_DAYS, true),
        archive_after_days: config_number(
            config,
            "archive_after_days",
            DEFAULT_ARCHIVE_AFTER_DAYS,
            true,
        ),
        min_idle_hours: config_number(config, "min_idle_hours", DEFAULT_MIN_IDLE_HOURS, false),
        interval_hours: config_number(config, "interval_hours", DEFAULT_INTERVAL_HOURS, true),
    };
    // Inverted thresholds would make every skill archive immediately; keep the
    // archive cutoff at or beyond the stale cutoff.
    if parsed.archive_after_days < parsed.stale_after_days {
        parsed.archive_after_days = parsed.stale_after_days;
    }
    parsed
}

/// Core classifier, shared by [`classify_staleness`] and [`plan_curation`].
fn classify_with(usage: &SkillUsage, now_ms: i64, config: &CuratorConfig) -> Staleness {
    // First sight with no activity anchor: seed the clock and defer (matches
    // `apply_automatic_transitions` lines 223-227).
    if usage.last_used_ms <= 0 {
        return Staleness::Active;
    }
    let idle_ms = now_ms.saturating_sub(usage.last_used_ms);
    let min_idle_ms = (config.min_idle_hours * HOUR_MS as f64) as i64;
    if idle_ms < min_idle_ms.max(0) {
        return Staleness::Active;
    }
    let idle_days = idle_ms as f64 / DAY_MS as f64;
    // use_count == 0 is absence of evidence, not staleness: never age out a
    // never-used skill younger than stale_after_days (curator.py lines 239-244).
    if usage.use_count == 0 && idle_days < config.stale_after_days {
        return Staleness::Active;
    }
    if idle_days >= config.archive_after_days {
        return Staleness::Archived;
    }
    if idle_days >= config.stale_after_days {
        return Staleness::Stale;
    }
    Staleness::Active
}

/// Pure staleness classification from injected facts and config.
pub fn classify_staleness(usage: &SkillUsage, now_ms: i64, config: &Value) -> Staleness {
    classify_with(usage, now_ms, &curator_config(config))
}

/// The four deterministic decisions. `Archive` is the stale-threshold move to
/// `.archive/`; `Prune` is a never-used stale skill (candidate for the LLM prune
/// pass); `MergeSuggest` is a formerly-used stale skill (consolidation
/// candidate); `Keep` means no action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CuratorActionKind {
    Keep,
    Archive,
    Prune,
    MergeSuggest,
}

impl CuratorActionKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Archive => "archive",
            Self::Prune => "prune",
            Self::MergeSuggest => "merge_suggest",
        }
    }
}

/// One decision for one usage fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CuratorAction {
    Keep { name: String, staleness: Staleness },
    Archive { name: String, staleness: Staleness },
    Prune { name: String, staleness: Staleness },
    MergeSuggest { name: String, staleness: Staleness },
}

impl CuratorAction {
    pub fn name(&self) -> &str {
        match self {
            Self::Keep { name, .. }
            | Self::Archive { name, .. }
            | Self::Prune { name, .. }
            | Self::MergeSuggest { name, .. } => name,
        }
    }

    pub fn kind(&self) -> CuratorActionKind {
        match self {
            Self::Keep { .. } => CuratorActionKind::Keep,
            Self::Archive { .. } => CuratorActionKind::Archive,
            Self::Prune { .. } => CuratorActionKind::Prune,
            Self::MergeSuggest { .. } => CuratorActionKind::MergeSuggest,
        }
    }

    pub fn staleness(&self) -> Staleness {
        match self {
            Self::Keep { staleness, .. }
            | Self::Archive { staleness, .. }
            | Self::Prune { staleness, .. }
            | Self::MergeSuggest { staleness, .. } => *staleness,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name(),
            "kind": self.kind().as_str(),
            "staleness": self.staleness().as_str(),
        })
    }
}

fn decide(usage: &SkillUsage, staleness: Staleness) -> CuratorAction {
    let name = usage.name.clone();
    if !usage.source.is_managed() {
        return CuratorAction::Keep { name, staleness };
    }
    match staleness {
        Staleness::Active => CuratorAction::Keep { name, staleness },
        Staleness::Archived => CuratorAction::Archive { name, staleness },
        Staleness::Stale if usage.use_count == 0 => CuratorAction::Prune { name, staleness },
        Staleness::Stale => CuratorAction::MergeSuggest { name, staleness },
    }
}

/// Plan curation over injected usage facts. One action per input row, ordered
/// by `(name, kind)` so the output is stable regardless of input order.
pub fn plan_curation(usages: &[SkillUsage], now_ms: i64, config: &Value) -> Vec<CuratorAction> {
    let parsed = curator_config(config);
    let mut actions: Vec<CuratorAction> = usages
        .iter()
        .map(|usage| decide(usage, classify_with(usage, now_ms, &parsed)))
        .collect();
    actions.sort_by(|a, b| {
        a.name()
            .cmp(b.name())
            .then_with(|| a.kind().as_str().cmp(b.kind().as_str()))
    });
    actions
}

/// An injected similarity fact: `source` could be absorbed into `target`.
/// No text is analysed here — the score is supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimilarityFact {
    pub source: String,
    pub target: String,
    pub score_milli: u32,
}

impl SimilarityFact {
    pub fn from_json(value: &Value) -> Option<Self> {
        let source = value.get("source")?.as_str()?.to_string();
        let target = value.get("target")?.as_str()?.to_string();
        let score_milli = value
            .get("score_milli")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        Some(Self {
            source,
            target,
            score_milli,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "target": self.target,
            "score_milli": self.score_milli,
        })
    }
}

/// An accepted merge: absorb `source` into the umbrella `target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeSuggestion {
    pub source: String,
    pub target: String,
    pub score_milli: u32,
}

impl MergeSuggestion {
    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "target": self.target,
            "score_milli": self.score_milli,
        })
    }
}

/// Deterministic deduplication plan over injected similarity facts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeduplicationPlan {
    /// Accepted (source, target) pairs, ordered by `(target, source)`.
    pub merges: Vec<MergeSuggestion>,
    /// Sorted unique umbrella targets of the accepted merges.
    pub umbrellas: Vec<String>,
    /// Sorted unique sources rejected (self-merge, empty name, bad score).
    pub rejected: Vec<String>,
}

impl DeduplicationPlan {
    pub fn to_json(&self) -> Value {
        json!({
            "merges": self.merges.iter().map(MergeSuggestion::to_json).collect::<Vec<_>>(),
            "umbrellas": self.umbrellas,
            "rejected": self.rejected,
        })
    }
}

/// Plan merges at a caller-supplied similarity threshold (0..=1000).
pub fn plan_merge_with_threshold(
    candidates: &[SimilarityFact],
    threshold_milli: u32,
) -> DeduplicationPlan {
    let mut accepted: Vec<MergeSuggestion> = Vec::new();
    let mut rejected: BTreeSet<String> = BTreeSet::new();
    for fact in candidates {
        if fact.source.is_empty()
            || fact.target.is_empty()
            || fact.source == fact.target
            || fact.score_milli < threshold_milli
            || fact.score_milli > 1000
        {
            rejected.insert(fact.source.clone());
            continue;
        }
        if let Some(existing) = accepted
            .iter_mut()
            .find(|merge| merge.source == fact.source && merge.target == fact.target)
        {
            if fact.score_milli > existing.score_milli {
                existing.score_milli = fact.score_milli;
            }
            continue;
        }
        accepted.push(MergeSuggestion {
            source: fact.source.clone(),
            target: fact.target.clone(),
            score_milli: fact.score_milli,
        });
    }
    accepted.sort_by(|a, b| {
        a.target
            .cmp(&b.target)
            .then_with(|| a.source.cmp(&b.source))
    });
    let umbrellas: Vec<String> = accepted
        .iter()
        .map(|merge| merge.target.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    DeduplicationPlan {
        merges: accepted,
        umbrellas,
        rejected: rejected.into_iter().collect(),
    }
}

/// Plan merges at [`MIN_SIMILARITY_MILLI`].
pub fn plan_merge(candidates: &[SimilarityFact]) -> DeduplicationPlan {
    plan_merge_with_threshold(candidates, MIN_SIMILARITY_MILLI)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(name: &str, last_used_ms: i64, use_count: u64, source: &str) -> SkillUsage {
        SkillUsage {
            name: name.to_string(),
            last_used_ms,
            use_count,
            source: UsageSource::parse(source),
        }
    }

    #[test]
    fn default_config_matches_python_defaults() {
        let config = curator_config(&serde_json::json!({}));
        assert_eq!(config.stale_after_days, 14.0);
        assert_eq!(config.archive_after_days, 30.0);
        assert_eq!(config.min_idle_hours, 2.0);
        assert_eq!(config.interval_hours, 168.0);
    }

    #[test]
    fn thresholds_classify_and_decide_without_live_state() {
        let now = 100 * DAY_MS;
        let rows = vec![
            usage("fresh", now - DAY_MS, 3, "agent"),
            usage("young-unused", now - 5 * DAY_MS, 0, "agent"),
            usage("stale-used", now - 20 * DAY_MS, 4, "agent"),
            usage("old-unused", now - 20 * DAY_MS, 0, "agent"),
            usage("archived", now - 45 * DAY_MS, 9, "agent"),
            usage("bundled-old", now - 60 * DAY_MS, 2, "bundled"),
        ];
        let actions = plan_curation(&rows, now, &serde_json::json!({}));
        let kinds: Vec<&str> = actions.iter().map(|a| a.kind().as_str()).collect();
        assert_eq!(
            kinds,
            ["archive", "keep", "keep", "prune", "merge_suggest", "keep"]
        );
    }

    #[test]
    fn merge_plan_is_deterministic_and_pure() {
        let facts = vec![
            SimilarityFact {
                source: "a".to_string(),
                target: "u".to_string(),
                score_milli: 900,
            },
            SimilarityFact {
                source: "u".to_string(),
                target: "u".to_string(),
                score_milli: 999,
            },
        ];
        let plan = plan_merge(&facts);
        assert_eq!(plan.merges.len(), 1);
        assert_eq!(plan.umbrellas, ["u"]);
        assert_eq!(plan.rejected, ["u"]);
    }
}
