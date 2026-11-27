//! Pure decision core for untrusted-skill handling and the JIT user-message projection.
//!
//! Source of truth (all read, never imported at runtime):
//!   * `tools/skills_guard.py` â€” `_resolve_trust_level`, `_determine_verdict`, `INSTALL_POLICY`,
//!     `should_allow_install`, `_check_structure` (symlink escape / broken symlink), the
//!     community doc-note demotion and the scanner version.
//!   * `agent/skill_commands.py` â€” `append_user_instruction`, `published_scopes_signature`,
//!     `_skill_dirs_signature`, `get_skill_commands`, `reload_skills`,
//!     `build_skill_invocation_message` / `_build_skill_message`.
//!   * `session_rules/turns.py` â€” the exact scaffold markers.
//!   * `skills/AGENTS.md` / root `AGENTS.md` / `agent/AGENTS.md` â€” authoring hardlines and the
//!     prompt-cache invariant (skills ride a USER message; toolsets and the system prompt are
//!     byte-stable mid-conversation; compression is the only sanctioned cache break).
//!
//! # Purity / partiality contract
//!
//! No filesystem, environment, clock, config, network or process-global state is read. Every
//! input is an injected fact, so the Python mirror in `migration/gen_gateway_skill_guard_fixtures.py`
//! replays the same cases byte-for-byte. The *scanning* itself (regex threat patterns, file
//! walks, preprocessing) stays in Python; this module consumes its findings. The activation
//! gates are reused from [`hermes_core::skill_frontmatter`] rather than reimplemented.
//!
//! Two invariants are enforced here, not merely documented:
//!   * a skill-scope signature change refetches command maps/catalogs only â€” it NEVER
//!     invalidates a conversation's cached system prompt (`prefix_stable` is always true);
//!   * the only cache boundary a skill owns is the per-invocation USER message, registered
//!     only when the static scaffold is a strict byte-prefix of the built message.

use std::collections::{BTreeMap, BTreeSet};

use hermes_core::skill_frontmatter::{ActivationGate, is_activated};
use serde::Serialize;
use serde_json::Value;

/// `tools/skills_guard.py::SCANNER_VERSION` â€” pinned for fixture provenance.
pub const SCANNER_VERSION: &str = "skills-guard-v16";
/// `agent/skill_commands.py::_MAX_WATCHED_SCOPES`.
pub const MAX_WATCHED_SCOPES: usize = 32;
/// `agent/skill_utils.py::SKILL_PROMPT_DESC_LIMIT` (skills/AGENTS.md hardline).
pub const SKILL_DESC_LIMIT: usize = 60;
/// Skills are injected as a user row, never into the system prompt.
pub const SKILL_ROLE: &str = "user";

/// `session_rules/turns.py::_SKILL_INVOCATION_PREFIX`.
pub const INVOCATION_PREFIX: &str = "[IMPORTANT: The user has invoked the ";
/// `session_rules/turns.py::_SINGLE_SKILL_MARKER`.
pub const SINGLE_SKILL_MARKER: &str = "The full skill content is loaded below.]";
/// `session_rules/turns.py::_SINGLE_SKILL_INSTRUCTION`.
pub const INSTRUCTION_MARKER: &str =
    "The user has provided the following instruction alongside the skill invocation: ";
/// `session_rules/turns.py::_RUNTIME_NOTE`.
pub const RUNTIME_NOTE_MARKER: &str = "\n\n[Runtime note:";

/// `tools/skills_guard.py::TRUSTED_REPOS` (exact match or a skill path inside the repo).
pub const TRUSTED_REPOS: &[&str] = &[
    "openai/skills",
    "anthropics/skills",
    "huggingface/skills",
    "NVIDIA/skills",
    "wandb/skills",
    "qdrant/skills",
    "pinecone-io/skills",
    "makenotion/skills",
    "Airtable/skills",
    "Shopify/Shopify-AI-Toolkit",
];
/// `tools/skills_guard.py::_SOURCE_PREFIX_ALIASES` (stripped before trust resolution).
pub const SOURCE_PREFIX_ALIASES: &[&str] = &["skills-sh/", "skills.sh/", "skils-sh/", "skils.sh/"];
/// `tools/skills_guard.py::_DOC_NOTE_IDS` (high/critical findings demoted for community `.md`).
pub const DOC_NOTE_IDS: &[&str] = &["sudo_usage", "bind_all_interfaces"];
/// `tests/skills/test_authoring_standards.py::MARKETING` (skills/AGENTS.md rule 1).
pub const MARKETING_WORDS: &[&str] = &[
    "powerful",
    "comprehensive",
    "seamless",
    "revolutionary",
    "cutting-edge",
    "state-of-the-art",
];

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

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn boolean(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn string_map(v: &Value, key: &str) -> BTreeMap<String, String> {
    v.get(key)
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(k, value)| value.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

// --------------------------------------------------------------------------- //
// Vocabulary
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustLevel {
    Builtin,
    Trusted,
    Community,
    #[serde(rename = "agent-created")]
    AgentCreated,
}

impl TrustLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Trusted => "trusted",
            Self::Community => "community",
            Self::AgentCreated => "agent-created",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "builtin" => Self::Builtin,
            "trusted" => Self::Trusted,
            "agent-created" => Self::AgentCreated,
            _ => Self::Community,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanVerdict {
    Safe,
    Caution,
    Dangerous,
}

impl ScanVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Caution => "caution",
            Self::Dangerous => "dangerous",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "caution" => Self::Caution,
            "dangerous" => Self::Dangerous,
            _ => Self::Safe,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "critical" => Self::Critical,
            "high" => Self::High,
            "medium" => Self::Medium,
            _ => Self::Low,
        }
    }

    /// `tools/skills_guard.py::_SEVERITY_ORDER` (missing values rank last).
    pub fn rank(self) -> u8 {
        match self {
            Self::Critical => 0,
            Self::High => 1,
            Self::Medium => 2,
            Self::Low => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallDecision {
    Allow,
    Ask,
    Block,
}

impl InstallDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Block => "block",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PathVerdict {
    Inside,
    SymlinkEscape,
    TraversalEscape,
    BrokenSymlink,
    MalformedPath,
}

impl PathVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inside => "inside",
            Self::SymlinkEscape => "symlink_escape",
            Self::TraversalEscape => "traversal_escape",
            Self::BrokenSymlink => "broken_symlink",
            Self::MalformedPath => "malformed_path",
        }
    }
}

// --------------------------------------------------------------------------- //
// Facts (all injected; no live reads)
// --------------------------------------------------------------------------- //

/// One finding from the Python `skills_guard` scan. `severity` is already the scanner's
/// post-demotion value for non-community sources; the community doc-note demotion is applied
/// here so the trust decision is everything at once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingFact {
    pub pattern_id: String,
    pub severity: Severity,
    pub category: String,
    pub file: String,
}

impl FindingFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            pattern_id: string(raw, "pattern_id"),
            severity: Severity::parse(&string(raw, "severity")),
            category: string(raw, "category"),
            file: string(raw, "file"),
        }
    }
}

/// The small, purely checkable subset of SKILL.md frontmatter hardlines
/// (`skills/AGENTS.md` rule 1 + `tests/skills/test_authoring_standards.py`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FrontmatterFacts {
    /// False when the leading `---` fence has no closing fence (Python `({}, original)`).
    pub has_fence: bool,
    pub name: String,
    /// Directory name the declared `name:` must match when non-empty.
    pub dir_name: String,
    pub description: String,
    /// All of name/description/version/author/license/platforms present.
    pub required_fields_present: bool,
    /// `metadata.hermes.tags` or top-level `tags` present.
    pub has_tags: bool,
    pub platforms: Vec<String>,
    pub environments: Vec<String>,
    pub requires_apps: Vec<String>,
}

impl FrontmatterFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            has_fence: boolean(raw, "has_fence"),
            name: string(raw, "name"),
            dir_name: string(raw, "dir_name"),
            description: string(raw, "description"),
            required_fields_present: boolean(raw, "required_fields_present"),
            has_tags: boolean(raw, "has_tags"),
            platforms: strings(raw, "platforms"),
            environments: strings(raw, "environments"),
            requires_apps: strings(raw, "requires_apps"),
        }
    }
}

/// Path facts for one candidate inside a skill. `symlinks` maps a slash-joined path relative
/// to the skill root to its target (POSIX or drive-absolute path; empty means unresolvable).
/// `broken` names paths whose `Path.resolve()` raised `OSError` in Python.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PathFacts {
    pub skill_root: String,
    pub relative_path: String,
    pub symlinks: BTreeMap<String, String>,
    pub broken: Vec<String>,
}

impl PathFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            skill_root: string(raw, "skill_root"),
            relative_path: string(raw, "relative_path"),
            symlinks: string_map(raw, "symlinks"),
            broken: strings(raw, "broken"),
        }
    }
}

/// Injected facts for [`hermes_core::skill_frontmatter::is_activated`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ActivationFacts {
    pub platform: String,
    pub env_keys: Vec<String>,
    pub available_app: String,
}

impl ActivationFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            platform: string(raw, "platform"),
            env_keys: strings(raw, "env_keys"),
            available_app: string(raw, "available_app"),
        }
    }
}

/// One published skill scope (a resolved `(home, project)` pair and its current dir signature).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeFact {
    pub home: String,
    pub project: Option<String>,
    pub dirs_signature: Option<String>,
}

impl ScopeFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            home: string(raw, "home"),
            project: optional_string(raw, "project"),
            dirs_signature: optional_string(raw, "dirs_signature"),
        }
    }
}

/// One row of `published_scopes_signature()` (ambient row first, then sorted scopes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeRow {
    pub home: String,
    pub project: Option<String>,
    pub dirs_signature: Option<String>,
}

/// Facts behind both the scope signature and the reload-necessity decision. `published` maps
/// `scope_key(home, project)` to the signature a cached command map was scanned at.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SignatureFacts {
    pub ambient_signature: Option<String>,
    pub scopes: Vec<ScopeFact>,
    pub published: BTreeMap<String, String>,
    pub explicit_reload: bool,
}

impl SignatureFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            ambient_signature: optional_string(raw, "ambient_signature"),
            scopes: raw
                .get("scopes")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(ScopeFact::from_value).collect())
                .unwrap_or_default(),
            published: string_map(raw, "published"),
            explicit_reload: boolean(raw, "explicit_reload"),
        }
    }
}

/// The already-rendered static scaffold blocks of a skill invocation (activation note, body,
/// directory footer, injected config, setup note, supporting-file list). Content preprocessing
/// is live work; only the cache-boundary construction is decided here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProjectionFacts {
    pub skill_name: String,
    pub scaffold_blocks: Vec<String>,
    pub instruction: String,
    pub runtime_note: String,
}

impl ProjectionFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            skill_name: string(raw, "skill_name"),
            scaffold_blocks: strings(raw, "scaffold_blocks"),
            instruction: string(raw, "instruction"),
            runtime_note: string(raw, "runtime_note"),
        }
    }
}

/// Everything the core needs for one decide call.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SkillGuardFacts {
    pub name: String,
    pub source: String,
    pub trust_override: Option<TrustLevel>,
    pub force: bool,
    pub findings: Vec<FindingFact>,
    pub frontmatter: FrontmatterFacts,
    pub path: PathFacts,
    pub activation: ActivationFacts,
    pub signature: SignatureFacts,
    pub projection: ProjectionFacts,
}

impl SkillGuardFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            source: string(raw, "source"),
            trust_override: raw
                .get("trust_override")
                .and_then(Value::as_str)
                .map(TrustLevel::parse),
            force: boolean(raw, "force"),
            findings: raw
                .get("findings")
                .and_then(Value::as_array)
                .map(|array| array.iter().map(FindingFact::from_value).collect())
                .unwrap_or_default(),
            frontmatter: raw
                .get("frontmatter")
                .map(FrontmatterFacts::from_value)
                .unwrap_or_default(),
            path: raw
                .get("path")
                .map(PathFacts::from_value)
                .unwrap_or_default(),
            activation: raw
                .get("activation")
                .map(ActivationFacts::from_value)
                .unwrap_or_default(),
            signature: raw
                .get("signature")
                .map(SignatureFacts::from_value)
                .unwrap_or_default(),
            projection: raw
                .get("projection")
                .map(ProjectionFacts::from_value)
                .unwrap_or_default(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReloadVerdict {
    /// True for an explicit `/reload-skills` or a moved dir signature.
    pub needed: bool,
    /// Sorted `scope_key`s whose command maps must be rebuilt.
    pub scopes_to_rescan: Vec<String>,
    pub explicit: bool,
    /// Always false: command maps/catalogs refetch, but the stored system prompt is never rebuilt.
    pub prefix_invalidated: bool,
    /// Plugin skill projection follows the rescan.
    pub plugin_projection_invalidated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectionVerdict {
    /// Always `"user"` â€” a skill is injected as a user row, never into the system prompt.
    pub role: String,
    pub message: String,
    /// Static scaffold up to and including the instruction marker; empty when no boundary.
    pub stable_prefix: String,
    pub boundary_registered: bool,
    /// Volatile tail after the registered boundary (instruction + optional runtime note).
    pub volatile_tail: String,
    pub system_prompt_mutated: bool,
    pub toolsets_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SkillGuardVerdict {
    pub trust: TrustLevel,
    pub scan_verdict: ScanVerdict,
    /// Findings after the community doc-note demotion, deterministically ordered.
    pub effective_findings: Vec<FindingFact>,
    pub install: InstallDecision,
    pub install_reason: String,
    pub frontmatter_reasons: Vec<String>,
    pub path: PathVerdict,
    pub path_safe: bool,
    pub activation_gates_pass: bool,
    pub activated: bool,
    /// True when an install/frontmatter/path gate tripped (untrusted content is refused).
    pub fail_closed: bool,
    /// Fixed-order machine reasons (`install:*`, `frontmatter:*`, `path:*`, `activation:*`).
    pub reasons: Vec<String>,
    pub signature_rows: Vec<ScopeRow>,
    /// Always true: a skill-scope change never touches the cached system-prompt prefix.
    pub prefix_stable: bool,
    pub system_prompt_cache_invalidated: bool,
    pub toolsets_changed: bool,
    pub reload: ReloadVerdict,
    pub projection: ProjectionVerdict,
}

// --------------------------------------------------------------------------- //
// Decisions
// --------------------------------------------------------------------------- //

/// Port of `_resolve_trust_level`: strip a source-prefix alias, then `agent-created` /
/// `official`, then exact trusted repo or a skill path inside it, else community.
pub fn resolve_trust(source: &str) -> TrustLevel {
    let stripped = SOURCE_PREFIX_ALIASES
        .iter()
        .find(|alias| source.starts_with(**alias))
        .map(|alias| &source[alias.len()..])
        .unwrap_or(source);
    match stripped {
        "agent-created" => TrustLevel::AgentCreated,
        "official" => TrustLevel::Builtin,
        _ if TRUSTED_REPOS
            .iter()
            .any(|repo| stripped == *repo || stripped.starts_with(&format!("{repo}/"))) =>
        {
            TrustLevel::Trusted
        }
        _ => TrustLevel::Community,
    }
}

/// `_community_note` + deterministic ordering. The Python demotion applies only to community
/// sources, to high/critical findings on `.md` files whose pattern is a doc note.
fn effective_findings(trust: TrustLevel, findings: &[FindingFact]) -> Vec<FindingFact> {
    let mut result = findings.to_vec();
    if trust == TrustLevel::Community {
        for finding in &mut result {
            if matches!(finding.severity, Severity::Critical | Severity::High)
                && DOC_NOTE_IDS.contains(&finding.pattern_id.as_str())
                && finding.file.to_ascii_lowercase().ends_with(".md")
            {
                finding.severity = Severity::Medium;
            }
        }
    }
    result.sort_by(|a, b| {
        a.severity
            .rank()
            .cmp(&b.severity.rank())
            .then_with(|| a.pattern_id.cmp(&b.pattern_id))
            .then_with(|| a.file.cmp(&b.file))
    });
    result
}

/// `tools/skills_guard.py::_determine_verdict`.
pub fn determine_verdict(findings: &[FindingFact]) -> ScanVerdict {
    if findings
        .iter()
        .any(|finding| finding.severity == Severity::Critical)
    {
        ScanVerdict::Dangerous
    } else if findings
        .iter()
        .any(|finding| finding.severity == Severity::High)
    {
        ScanVerdict::Caution
    } else {
        ScanVerdict::Safe
    }
}

/// `INSTALL_POLICY` + `should_allow_install` (including the exact reason strings).
pub fn install_decision(
    trust: TrustLevel,
    verdict: ScanVerdict,
    force: bool,
    finding_count: usize,
) -> (InstallDecision, String) {
    let policy = match (trust, verdict) {
        (TrustLevel::Builtin, _) => InstallDecision::Allow,
        (TrustLevel::Trusted, ScanVerdict::Dangerous) => InstallDecision::Block,
        (TrustLevel::Trusted, _) => InstallDecision::Allow,
        (TrustLevel::Community, ScanVerdict::Safe) => InstallDecision::Allow,
        (TrustLevel::Community, _) => InstallDecision::Block,
        (TrustLevel::AgentCreated, ScanVerdict::Dangerous) => InstallDecision::Ask,
        (TrustLevel::AgentCreated, _) => InstallDecision::Allow,
    };
    let hard_block = verdict == ScanVerdict::Dangerous
        && matches!(trust, TrustLevel::Community | TrustLevel::Trusted);
    if policy == InstallDecision::Allow {
        return (
            InstallDecision::Allow,
            format!(
                "Allowed ({} source, {} verdict)",
                trust.as_str(),
                verdict.as_str()
            ),
        );
    }
    if force && !hard_block {
        return (
            InstallDecision::Allow,
            format!(
                "Force-installed despite {} verdict ({} findings)",
                verdict.as_str(),
                finding_count
            ),
        );
    }
    if policy == InstallDecision::Ask {
        return (
            InstallDecision::Ask,
            format!(
                "Requires confirmation ({} source + {} verdict, {} findings)",
                trust.as_str(),
                verdict.as_str(),
                finding_count
            ),
        );
    }
    let reason = format!(
        "Blocked ({} source + {} verdict, {} findings). ",
        trust.as_str(),
        verdict.as_str(),
        finding_count
    );
    (
        InstallDecision::Block,
        reason
            + if hard_block {
                "--force does not override a dangerous verdict."
            } else {
                "Use --force to override."
            },
    )
}

/// Authoring hardlines that can be judged from frontmatter facts alone. Fail closed on any hit.
pub fn validate_frontmatter(facts: &FrontmatterFacts) -> Vec<String> {
    let mut reasons = Vec::new();
    if !facts.has_fence {
        reasons.push("no_frontmatter_fence".to_string());
    }
    if facts.name.is_empty() {
        reasons.push("missing_name".to_string());
    } else if !facts.dir_name.is_empty() && facts.name != facts.dir_name {
        reasons.push("name_mismatch".to_string());
    }
    if !facts.required_fields_present {
        reasons.push("missing_required_fields".to_string());
    }
    if !facts.has_tags {
        reasons.push("missing_tags".to_string());
    }
    if facts.description.is_empty() {
        reasons.push("missing_description".to_string());
    } else {
        if facts.description.chars().count() > SKILL_DESC_LIMIT {
            reasons.push("description_too_long".to_string());
        }
        if !facts.description.trim_end().ends_with('.') {
            reasons.push("description_without_period".to_string());
        }
        if contains_marketing(&facts.description) {
            reasons.push("marketing_description".to_string());
        }
    }
    reasons
}

fn contains_marketing(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    MARKETING_WORDS.iter().any(|word| {
        let mut offset = 0usize;
        while let Some(index) = lower[offset..].find(*word) {
            let start = offset + index;
            let end = start + word.len();
            let before = lower[..start].chars().next_back();
            let after = lower[end..].chars().next();
            if before.is_none_or(|c| !c.is_alphanumeric())
                && after.is_none_or(|c| !c.is_alphanumeric())
            {
                return true;
            }
            offset = end;
        }
        false
    })
}

fn split_parts(path: &str) -> Vec<String> {
    path.split('\\')
        .flat_map(|segment| segment.split('/'))
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_string)
        .collect()
}

fn looks_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
}

fn normalize_from(base: &[String], extra: &[String]) -> Option<Vec<String>> {
    let mut result = base.to_vec();
    for part in extra {
        if part == ".." {
            result.pop()?;
        } else {
            result.push(part.clone());
        }
    }
    Some(result)
}

fn within_root(path: &[String], root: &[String]) -> bool {
    path.len() >= root.len() && path[..root.len()] == root[..]
}

/// Pure `Path.resolve()`-style containment check mirroring `_check_structure`: a symlink whose
/// target leaves the skill root is critical (`symlink_escape`), a broken/circular one is refused
/// too, and an absolute candidate or a `..` past the root is a traversal escape.
pub fn resolve_skill_path(facts: &PathFacts) -> PathVerdict {
    let raw_root = split_parts(&facts.skill_root);
    if raw_root.is_empty() || !looks_absolute(&facts.skill_root) {
        return PathVerdict::MalformedPath;
    }
    let Some(root) = normalize_from(&[], &raw_root) else {
        return PathVerdict::MalformedPath;
    };
    if looks_absolute(&facts.relative_path) {
        return PathVerdict::TraversalEscape;
    }
    let candidate = split_parts(&facts.relative_path);
    if candidate.is_empty() {
        return PathVerdict::MalformedPath;
    }

    let mut current = root.clone();
    let mut hops = 0usize;
    for component in candidate {
        if component == ".." {
            if current.len() <= root.len() {
                return PathVerdict::TraversalEscape;
            }
            current.pop();
            continue;
        }
        let mut probe = current.clone();
        probe.push(component);
        let key = probe[root.len()..].join("/");
        if facts.broken.iter().any(|path| path == &key) {
            return PathVerdict::BrokenSymlink;
        }
        if let Some(target) = facts.symlinks.get(&key) {
            hops += 1;
            if hops > 8 || target.is_empty() {
                return PathVerdict::BrokenSymlink;
            }
            let target_parts = split_parts(target);
            if looks_absolute(target) {
                let Some(resolved) = normalize_from(&[], &target_parts) else {
                    return PathVerdict::MalformedPath;
                };
                if !within_root(&resolved, &root) {
                    return PathVerdict::SymlinkEscape;
                }
                current = resolved;
            } else {
                // A relative symlink target resolves against the link's parent (`current`).
                let Some(resolved) = normalize_from(&current, &target_parts) else {
                    return PathVerdict::SymlinkEscape;
                };
                if !within_root(&resolved, &root) {
                    return PathVerdict::SymlinkEscape;
                }
                current = resolved;
            }
        } else {
            current = probe;
        }
    }
    if within_root(&current, &root) {
        PathVerdict::Inside
    } else {
        PathVerdict::SymlinkEscape
    }
}

/// `scope_key` used by `published_scopes_signature` / the per-key command-map cache.
pub fn scope_key(home: &str, project: &str) -> String {
    format!("{home}\u{1f}{project}")
}

/// Mirror of `published_scopes_signature`: ambient row first, then a sorted, capped set of
/// `(home, project)` scopes. None signatures are preserved (Python keeps the published map).
pub fn scope_signature(facts: &SignatureFacts) -> Vec<ScopeRow> {
    let mut scopes = BTreeSet::new();
    for scope in &facts.scopes {
        if !scope.home.is_empty() {
            scopes.insert((
                scope.home.clone(),
                scope.project.clone().unwrap_or_default(),
            ));
        }
    }
    let mut rows = vec![ScopeRow {
        home: String::new(),
        project: None,
        dirs_signature: facts.ambient_signature.clone(),
    }];
    for (home, project) in scopes.into_iter().take(MAX_WATCHED_SCOPES) {
        let signature = facts
            .scopes
            .iter()
            .find(|scope| {
                scope.home.as_str() == home.as_str()
                    && scope.project.clone().unwrap_or_default().as_str() == project.as_str()
            })
            .and_then(|scope| scope.dirs_signature.clone());
        rows.push(ScopeRow {
            home,
            project: if project.is_empty() {
                None
            } else {
                Some(project)
            },
            dirs_signature: signature,
        });
    }
    rows
}

/// Mirror of `get_skill_commands`' freshness check plus explicit `reload_skills`:
/// `current is None` keeps the published map; a missing/stale scanned signature rescans.
/// Neither path invalidates the cached system prompt.
pub fn reload_decision(facts: &SignatureFacts) -> ReloadVerdict {
    let mut keys: Vec<String> = facts.published.keys().cloned().collect();
    for scope in &facts.scopes {
        let key = scope_key(&scope.home, &scope.project.clone().unwrap_or_default());
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.sort();
    keys.dedup();

    let mut rescan = Vec::new();
    for key in keys {
        if facts.explicit_reload {
            rescan.push(key);
            continue;
        }
        let Some(current) = facts
            .scopes
            .iter()
            .find(|scope| {
                scope_key(&scope.home, &scope.project.clone().unwrap_or_default()).as_str()
                    == key.as_str()
            })
            .and_then(|scope| scope.dirs_signature.clone())
        else {
            // Python returns None when a root cannot be stat'ed -> keep the published map.
            continue;
        };
        match facts.published.get(&key) {
            None => rescan.push(key),
            Some(scanned) if *scanned != current => rescan.push(key),
            Some(_) => {}
        }
    }
    let needed = facts.explicit_reload || !rescan.is_empty();
    ReloadVerdict {
        needed,
        scopes_to_rescan: rescan,
        explicit: facts.explicit_reload,
        prefix_invalidated: false,
        plugin_projection_invalidated: needed,
    }
}

/// Exact single-skill activation note (`build_skill_invocation_message`).
pub fn activation_note(skill_name: &str) -> String {
    format!(
        "{INVOCATION_PREFIX}\"{skill_name}\" skill, indicating they want you to follow its instructions. {SINGLE_SKILL_MARKER}"
    )
}

/// JIT projection at the registered cache boundary, mirroring `append_user_instruction`:
/// `stable_prefix = "\n".join(parts) + "\n" + marker`, the marker + volatile instruction is
/// appended as the next part, and an optional runtime note rides after it. Registration is
/// valid only when the prefix is a strict byte-prefix of the finished message.
pub fn project_skill_message(facts: &ProjectionFacts) -> ProjectionVerdict {
    let mut parts = facts.scaffold_blocks.clone();
    let mut stable_prefix = String::new();
    if !facts.instruction.is_empty() {
        stable_prefix = format!("{}\n{INSTRUCTION_MARKER}", parts.join("\n"));
        parts.push(format!("{INSTRUCTION_MARKER}{}", facts.instruction));
    }
    if !facts.runtime_note.is_empty() {
        parts.push(String::new());
        parts.push(format!("[Runtime note: {}]", facts.runtime_note));
    }
    let message = parts.join("\n");
    let boundary_registered = !stable_prefix.is_empty()
        && message.starts_with(&stable_prefix)
        && message.len() > stable_prefix.len();
    let volatile_tail = if boundary_registered {
        message[stable_prefix.len()..].to_string()
    } else {
        String::new()
    };
    ProjectionVerdict {
        role: SKILL_ROLE.to_string(),
        message,
        stable_prefix,
        boundary_registered,
        volatile_tail,
        system_prompt_mutated: false,
        toolsets_changed: false,
    }
}

/// Compose every sub-decision. Total function: unsafe input never panics, it lands in
/// `fail_closed` with a machine reason.
pub fn decide(facts: &SkillGuardFacts) -> SkillGuardVerdict {
    let trust = facts
        .trust_override
        .unwrap_or_else(|| resolve_trust(&facts.source));
    let findings = effective_findings(trust, &facts.findings);
    let scan_verdict = determine_verdict(&findings);
    let (install, install_reason) =
        install_decision(trust, scan_verdict, facts.force, findings.len());
    let frontmatter_reasons = validate_frontmatter(&facts.frontmatter);
    let path = resolve_skill_path(&facts.path);
    let path_safe = path == PathVerdict::Inside;
    let activation_gates_pass = is_activated(
        &ActivationGate {
            platforms: facts.frontmatter.platforms.clone(),
            env: facts.frontmatter.environments.clone(),
            app: facts.frontmatter.requires_apps.clone(),
        },
        &facts.activation.platform,
        &facts.activation.env_keys,
        &facts.activation.available_app,
    );

    let mut reasons = Vec::new();
    if install != InstallDecision::Allow {
        reasons.push(format!("install:{}", install.as_str()));
    }
    if !frontmatter_reasons.is_empty() {
        reasons.push(format!("frontmatter:{}", frontmatter_reasons.join(",")));
    }
    if !path_safe {
        reasons.push(format!("path:{}", path.as_str()));
    }
    if !activation_gates_pass {
        reasons.push("activation:gates".to_string());
    }
    let fail_closed =
        install != InstallDecision::Allow || !frontmatter_reasons.is_empty() || !path_safe;
    let activated = !fail_closed && activation_gates_pass;

    let signature_rows = scope_signature(&facts.signature);
    let reload = reload_decision(&facts.signature);
    let projection = project_skill_message(&facts.projection);

    SkillGuardVerdict {
        trust,
        scan_verdict,
        effective_findings: findings,
        install,
        install_reason,
        frontmatter_reasons,
        path,
        path_safe,
        activation_gates_pass,
        activated,
        fail_closed,
        reasons,
        signature_rows,
        prefix_stable: true,
        system_prompt_cache_invalidated: false,
        toolsets_changed: false,
        reload,
        projection,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> SkillGuardFacts {
        SkillGuardFacts {
            name: "demo".to_string(),
            source: "official".to_string(),
            frontmatter: FrontmatterFacts {
                has_fence: true,
                name: "demo".to_string(),
                dir_name: "demo".to_string(),
                description: "Do one thing.".to_string(),
                required_fields_present: true,
                has_tags: true,
                ..FrontmatterFacts::default()
            },
            path: PathFacts {
                skill_root: "/home/u/.hermes/skills/demo".to_string(),
                relative_path: "SKILL.md".to_string(),
                ..PathFacts::default()
            },
            activation: ActivationFacts {
                platform: "win32".to_string(),
                ..ActivationFacts::default()
            },
            projection: ProjectionFacts {
                skill_name: "demo".to_string(),
                scaffold_blocks: vec![activation_note("demo"), String::new(), "body".to_string()],
                ..ProjectionFacts::default()
            },
            ..SkillGuardFacts::default()
        }
    }

    #[test]
    fn community_critical_fails_closed() {
        let mut facts = base();
        facts.source = "someone/random".to_string();
        facts.findings = vec![FindingFact {
            pattern_id: "prompt_injection_ignore".to_string(),
            severity: Severity::Critical,
            category: "injection".to_string(),
            file: "SKILL.md".to_string(),
        }];
        let verdict = decide(&facts);
        assert_eq!(verdict.trust, TrustLevel::Community);
        assert_eq!(verdict.scan_verdict, ScanVerdict::Dangerous);
        assert_eq!(verdict.install, InstallDecision::Block);
        assert!(verdict.fail_closed);
        assert!(!verdict.activated);
    }

    #[test]
    fn symlink_escape_fails_closed_even_when_scan_is_clean() {
        let mut facts = base();
        facts.path.symlinks.insert(
            "SKILL.md".to_string(),
            "../../outside/secret.md".to_string(),
        );
        let verdict = decide(&facts);
        assert_eq!(verdict.path, PathVerdict::SymlinkEscape);
        assert!(!verdict.path_safe);
        assert!(verdict.fail_closed);
    }

    #[test]
    fn malformed_frontmatter_fails_closed() {
        let mut facts = base();
        facts.frontmatter.has_fence = false;
        let verdict = decide(&facts);
        assert!(
            verdict
                .frontmatter_reasons
                .contains(&"no_frontmatter_fence".to_string())
        );
        assert!(verdict.fail_closed);
    }

    #[test]
    fn stable_prefix_is_a_strict_byte_prefix_and_boundary_registers() {
        let mut facts = base();
        facts.projection.instruction = "do the thing".to_string();
        let verdict = decide(&facts);
        let projection = verdict.projection;
        assert_eq!(projection.role, "user");
        assert!(projection.boundary_registered);
        assert!(projection.message.starts_with(&projection.stable_prefix));
        assert!(projection.stable_prefix.ends_with(INSTRUCTION_MARKER));
        assert_eq!(projection.volatile_tail, "do the thing");
        assert!(!projection.system_prompt_mutated);
        assert!(!projection.toolsets_changed);
        assert!(verdict.prefix_stable);
    }

    #[test]
    fn scope_change_rescans_without_invalidating_the_cached_prefix() {
        let mut facts = base();
        facts
            .signature
            .published
            .insert(scope_key("home-a", "repo-a"), "sig-old".to_string());
        facts.signature.scopes.push(ScopeFact {
            home: "home-a".to_string(),
            project: Some("repo-a".to_string()),
            dirs_signature: Some("sig-new".to_string()),
        });
        let verdict = decide(&facts);
        assert!(verdict.reload.needed);
        assert_eq!(verdict.reload.scopes_to_rescan.len(), 1);
        assert!(!verdict.reload.prefix_invalidated);
        assert!(!verdict.system_prompt_cache_invalidated);
        assert!(verdict.prefix_stable);
    }

    #[test]
    fn from_value_tolerates_missing_fields() {
        let facts = SkillGuardFacts::from_value(&json!({"source": "official"}));
        let verdict = decide(&facts);
        assert_eq!(verdict.trust, TrustLevel::Builtin);
        assert_eq!(verdict.install, InstallDecision::Allow);
        assert_eq!(verdict.path, PathVerdict::MalformedPath);
    }
}
