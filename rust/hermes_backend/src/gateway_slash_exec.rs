//! Pure decision core for SLASH COMMAND DISCOVERY + LOCAL EXECUTION.
//!
//! Source of truth (all read with `ast` by `migration/gen_gateway_slash_exec_fixtures.py`:
//! never imported at runtime):
//!   * `gateway/session_discovery.py` — the `session:read` + exact-profile gate for both
//!     discovery RPCs, `profile_mismatch`, off-loop discovery.
//!   * `gateway/session_commands.py` — alias resolution, quick/plugin/skill routing, the reviewed
//!     read/control sets, `REFUSAL_HINTS`, mid-turn/busy delegation, local source checks.
//!   * `gateway/run_busy.py` — `_PLAIN_COMMANDS` / `_IDLE_COMMANDS` mid-run policy.
//!   * `gateway/run_inbound_hooks.py` — 30 s sanitized-env exec, redaction, process-group kill,
//!     slash access policy and plugin handler dispatch.
//!   * `gateway/slash_access.py` — the always-allowed user floor and admin gating.
//!   * `tui_gateway/command_discovery.py` + `tui_gateway/AGENTS.md` — catalog projection, hidden
//!     commands, TUI extras, completion limit and the reviewed-handler contract.
//!   * `apps/desktop/src/lib/desktop-slash-registry.json` + `desktop-slash-commands.ts` — desktop
//!     dispositions; extension commands must never be dropped by palette curation.
//!   * `tools/environments/local.py` + `local_env_policy.py` — `_HERMES_FORCE_` unwrapping and the
//!     secret scrub applied to the runner's child env.
//!
//! # Purity / partiality contract
//!
//! No filesystem, environment, clock, config, network, plugin, skill-file or process state is
//! read. Every input is an injected fact, so the Python mirror replays the same cases byte-for-byte.
//! Command output, skill message rendering, catalog loading and actual process spawning stay live;
//! this module decides only the projection, the gate and the route. Its subprocess env plan reuses
//! `gateway_tool_exec::project_env`, the one native scrub implementation.
//!
//! Two invariants are enforced here, not merely documented:
//!   * discovery never implies execution — a catalog row alone can only yield
//!     `unsupported_command`, and a capability mismatch always fails closed;
//!   * a caller-supplied source, routing, credential or platform field is refused before any
//!     alias resolution or dispatch, and no legacy/slash-worker fallback is ever synthesized.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;

pub use crate::gateway_tool_exec::FORCE_ENV_PREFIX;
use crate::gateway_tool_exec::{EnvEntry, ToolExecFacts, project_env};

/// `gateway/run_inbound_hooks.py::_EXEC_QUICK_COMMAND_TIMEOUT`.
pub const EXEC_QUICK_COMMAND_TIMEOUT_S: u64 = 30;
/// `tui_gateway/command_discovery.py::_SLASH_COMPLETION_LIMIT`.
pub const SLASH_COMPLETION_LIMIT: usize = 30;
pub const DISCOVERY_CAPABILITY: &str = "session:read";
pub const CONTROL_CAPABILITY: &str = "session:control";
pub const SUBMIT_CAPABILITY: &str = "session:submit";

/// `gateway/session_commands.py` reviewed handlers (the canonical subset in `tui_gateway/AGENTS.md`).
pub const REVIEWED_READ: &[&str] = &["help", "commands", "status", "context", "version", "whoami"];
pub const REVIEWED_CONTROL: &[&str] = &["title"];
/// `gateway/slash_access.py::_ALWAYS_ALLOWED_FOR_USERS`.
pub const ALWAYS_ALLOWED_FOR_USERS: &[&str] = &["help", "whoami"];
/// `gateway/run_busy.py::_PLAIN_COMMANDS` — the mid-run dispatch allowlist (pinned in full).
pub const PLAIN_MID_TURN: &[&str] = &[
    "status",
    "context",
    "restart",
    "approve",
    "deny",
    "pause",
    "discard",
    "agents",
    "bg",
    "btw",
    "kanban",
    "subgoal",
    "heartbeat",
    "busy",
    "yolo",
    "verbose",
    "footer",
    "help",
    "commands",
    "profile",
    "login",
    "update",
    "version",
    "autoprune",
];
/// `gateway/run_busy.py::_IDLE_COMMANDS` — refused while a turn runs (pinned in full).
pub const IDLE_ONLY: &[&str] = &[
    "topic",
    "whoami",
    "platform",
    "stop",
    "reasoning",
    "memory",
    "skills",
    "fast",
    "approvals",
    "model",
    "codex-runtime",
    "personality",
    "suggestions",
    "save",
    "retry",
    "sethome",
    "compress",
    "usage",
    "topup",
    "insights",
    "reload-mcp",
    "reload-skills",
    "bundles",
    "debug",
    "title",
    "resume",
    "sessions",
    "branch",
    "rollback",
    "diff",
    "goal",
    "loop",
    "refine",
    "review",
    "voice",
    "curator",
];
/// `tui_gateway/command_discovery.py::_TUI_HIDDEN`.
pub const TUI_HIDDEN: &[&str] = &["sethome", "set-home", "commands", "approve", "deny"];
/// `tui_gateway/command_discovery.py::_TUI_EXTRA` — (name, description, category).
pub const TUI_EXTRA: &[(&str, &str, &str)] = &[
    ("/density", "Toggle compact display mode", "TUI"),
    ("/logs", "Show recent gateway log lines", "TUI"),
    (
        "/mouse",
        "Set mouse tracking preset [on|off|toggle|wheel|buttons|all]",
        "TUI",
    ),
    ("/sessions", "Switch between live TUI sessions", "TUI"),
];
/// `gateway/session_commands.py::REFUSAL_HINTS` — client-local commands with a terminal hint.
pub const REFUSAL_HINTS: &[(&str, &str)] = &[
    (
        "export",
        "Run `hermes profile export [name] -o <file>` in a terminal.",
    ),
    (
        "import",
        "Run `hermes profile import <archive> [--name <name>]` in a terminal.",
    ),
    (
        "snapshot",
        "Run `hermes backup --quick` in a terminal (restore: `hermes --cli`, then /snapshot restore).",
    ),
    (
        "handoff",
        "Hand off from the classic CLI: `hermes --cli --resume <session>`, then /handoff <platform>.",
    ),
    (
        "hatch",
        "Generate a pet from the classic CLI (`hermes --cli`, then /hatch), or use /pet to pick one.",
    ),
    (
        "worktree",
        "Start in a fresh worktree with `hermes -w`, or use the classic CLI (`hermes --cli`).",
    ),
    (
        "palette",
        "Type / to search commands (the composer completes and filters them).",
    ),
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
fn count(v: &Value, key: &str) -> usize {
    v.get(key).and_then(Value::as_u64).unwrap_or_default() as usize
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
fn entries<T>(v: &Value, key: &str, parse: fn(&Value) -> T) -> Vec<T> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|array| array.iter().map(parse).collect())
        .unwrap_or_default()
}
fn lower(value: &str) -> String {
    value.to_ascii_lowercase()
}
fn trim_home(home: &str) -> &str {
    home.trim_end_matches(['/', '\\'])
}

// --------------------------------------------------------------------------- //
// Vocabulary
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogSource {
    Builtin,
    Quick,
    Plugin,
    Skill,
    Bundle,
    #[default]
    Unknown,
}
impl CatalogSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Quick => "quick",
            Self::Plugin => "plugin",
            Self::Skill => "skill",
            Self::Bundle => "bundle",
            Self::Unknown => "unknown",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "builtin" => Self::Builtin,
            "quick" => Self::Quick,
            "plugin" => Self::Plugin,
            "skill" => Self::Skill,
            "bundle" => Self::Bundle,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickKind {
    Alias,
    Exec,
    #[default]
    Other,
}
impl QuickKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alias => "alias",
            Self::Exec => "exec",
            Self::Other => "other",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "alias" => Self::Alias,
            "exec" => Self::Exec,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopDisposition {
    #[default]
    Exec,
    Unavailable,
    Hidden,
    Action,
    Picker,
    Rpc,
}
impl DesktopDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exec => "exec",
            Self::Unavailable => "unavailable",
            Self::Hidden => "hidden",
            Self::Action => "action",
            Self::Picker => "picker",
            Self::Rpc => "rpc",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "unavailable" => Self::Unavailable,
            "hidden" => Self::Hidden,
            "action" => Self::Action,
            "picker" => Self::Picker,
            "rpc" => Self::Rpc,
            _ => Self::Exec,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionRoute {
    LocalExec,
    Skill,
    RunnerExec,
    UnsupportedCommand,
    PermissionDenied,
    ProfileMismatch,
    InvalidParams,
    Busy,
    CwdUnavailable,
}
impl ExecutionRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalExec => "local_exec",
            Self::Skill => "skill",
            Self::RunnerExec => "runner_exec",
            Self::UnsupportedCommand => "unsupported_command",
            Self::PermissionDenied => "permission_denied",
            Self::ProfileMismatch => "profile_mismatch",
            Self::InvalidParams => "invalid_params",
            Self::Busy => "busy",
            Self::CwdUnavailable => "cwd_unavailable",
        }
    }
    fn refused(self) -> bool {
        !matches!(self, Self::LocalExec | Self::Skill | Self::RunnerExec)
    }
}

// --------------------------------------------------------------------------- //
// Facts (all injected; no live reads)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CatalogEntryFact {
    pub name: String,
    pub source: CatalogSource,
    pub description: String,
    pub category: String,
    pub aliases: Vec<String>,
    /// False for `_TUI_HIDDEN` / `gateway_only` registry rows: desktop metadata exists, but no
    /// catalog row or canonical alias is published.
    pub catalog_visible: bool,
    /// `hidden=` from the Python registry (a popover flag, not a refusal).
    pub hidden: bool,
    pub argument_mode: String,
    pub subcommands: Vec<String>,
}
impl CatalogEntryFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            source: CatalogSource::parse(&string(raw, "source")),
            description: string(raw, "description"),
            category: string(raw, "category"),
            aliases: strings(raw, "aliases"),
            catalog_visible: boolean(raw, "catalog_visible"),
            hidden: boolean(raw, "hidden"),
            argument_mode: string(raw, "argument_mode"),
            subcommands: strings(raw, "subcommands"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QuickFact {
    pub name: String,
    pub kind: QuickKind,
    pub target: String,
    pub command: String,
    pub description: String,
}
impl QuickFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            kind: QuickKind::parse(&string(raw, "kind")),
            target: string(raw, "target"),
            command: string(raw, "command"),
            description: string(raw, "description"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PluginFact {
    pub name: String,
    pub description: String,
    pub registered: bool,
}
impl PluginFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            description: string(raw, "description"),
            registered: boolean(raw, "registered"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SkillFact {
    pub key: String,
    pub name: String,
    pub description: String,
    pub usage: usize,
    pub origin: String,
}
impl SkillFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            key: string(raw, "key"),
            name: string(raw, "name"),
            description: string(raw, "description"),
            usage: count(raw, "usage"),
            origin: string(raw, "origin"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DesktopFact {
    pub name: String,
    pub disposition: DesktopDisposition,
    /// `terminal`, `advanced`, `settings`, `messaging`, `composer-voice` for `unavailable`.
    pub reason: String,
    /// `action` id for curated local commands (Ink/Desktop handle those themselves).
    pub action: String,
}
impl DesktopFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string(raw, "name"),
            disposition: DesktopDisposition::parse(&string(raw, "disposition")),
            reason: string(raw, "reason"),
            action: string(raw, "action"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CatalogFacts {
    pub entries: Vec<CatalogEntryFact>,
    pub quick: Vec<QuickFact>,
    pub plugins: Vec<PluginFact>,
    pub skills: Vec<SkillFact>,
    pub bundles: Vec<SkillFact>,
    pub desktop: Vec<DesktopFact>,
}
impl CatalogFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            entries: entries(raw, "entries", CatalogEntryFact::from_value),
            quick: entries(raw, "quick", QuickFact::from_value),
            plugins: entries(raw, "plugins", PluginFact::from_value),
            skills: entries(raw, "skills", SkillFact::from_value),
            bundles: entries(raw, "bundles", SkillFact::from_value),
            desktop: entries(raw, "desktop", DesktopFact::from_value),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DiscoveryFacts {
    pub capabilities: Vec<String>,
    pub actor_profile: String,
    pub authority_profile: String,
    pub requested_profile: Option<String>,
    /// Pure resolution of a named profile to its home (the live resolver is filesystem-bound).
    pub profile_homes: BTreeMap<String, String>,
    pub session_id: Option<String>,
    pub session_exists: bool,
    pub completion: bool,
    pub text: String,
    /// False when params carry unknown keys or non-string values.
    pub params_valid: bool,
    pub warning: String,
    pub plugin_discovery_error: String,
}
impl DiscoveryFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            capabilities: strings(raw, "capabilities"),
            actor_profile: string(raw, "actor_profile"),
            authority_profile: string(raw, "authority_profile"),
            requested_profile: optional_string(raw, "requested_profile"),
            profile_homes: string_map(raw, "profile_homes"),
            session_id: optional_string(raw, "session_id"),
            session_exists: boolean(raw, "session_exists"),
            completion: boolean(raw, "completion"),
            text: string(raw, "text"),
            params_valid: boolean(raw, "params_valid"),
            warning: string(raw, "warning"),
            plugin_discovery_error: string(raw, "plugin_discovery_error"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ExecutionFacts {
    pub command_text: String,
    pub name: String,
    pub arg: String,
    /// `command.dispatch` (`name`/`arg`) instead of `slash.exec` (`command`).
    pub dispatch: bool,
    pub params_valid: bool,
    pub capabilities: Vec<String>,
    pub actor_profile: String,
    pub authority_profile: String,
    pub requested_profile: Option<String>,
    pub profile_homes: BTreeMap<String, String>,
    /// Only server-registered local sources owned by the actor may dispatch.
    pub source_registered_local: bool,
    /// Caller-supplied `source` / `routing` / credential / platform fields are always refused.
    pub caller_fields: Vec<String>,
    pub execution_state: String,
    /// The registry's mid-run acceptance (`BUSY_ACCEPTED`) for non-plain routes.
    pub mid_turn_allowed: bool,
    pub drain_rejecting: bool,
    pub slash_access_denied: bool,
    pub cwd_available: bool,
    pub skill_keys: Vec<String>,
    pub skill_name: String,
    pub skill_message: String,
    pub skill_display: String,
    pub skill_notice: String,
    pub reviewed_outputs: BTreeMap<String, String>,
}
impl ExecutionFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            command_text: string(raw, "command_text"),
            name: string(raw, "name"),
            arg: string(raw, "arg"),
            dispatch: boolean(raw, "dispatch"),
            params_valid: boolean(raw, "params_valid"),
            capabilities: strings(raw, "capabilities"),
            actor_profile: string(raw, "actor_profile"),
            authority_profile: string(raw, "authority_profile"),
            requested_profile: optional_string(raw, "requested_profile"),
            profile_homes: string_map(raw, "profile_homes"),
            source_registered_local: boolean(raw, "source_registered_local"),
            caller_fields: strings(raw, "caller_fields"),
            execution_state: string(raw, "execution_state"),
            mid_turn_allowed: boolean(raw, "mid_turn_allowed"),
            drain_rejecting: boolean(raw, "drain_rejecting"),
            slash_access_denied: boolean(raw, "slash_access_denied"),
            cwd_available: boolean(raw, "cwd_available"),
            skill_keys: strings(raw, "skill_keys"),
            skill_name: string(raw, "skill_name"),
            skill_message: string(raw, "skill_message"),
            skill_display: string(raw, "skill_display"),
            skill_notice: string(raw, "skill_notice"),
            reviewed_outputs: string_map(raw, "reviewed_outputs"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ExecEnvFacts {
    /// Base env (the gateway process snapshot) — `_HERMES_FORCE_` entries are dropped, never unwrapped.
    pub base: Vec<EnvEntry>,
    /// Trusted extras (session env / operator additions) — force-prefixed entries unwrap here.
    pub extra: Vec<EnvEntry>,
    /// Already-folded names from `_STATIC_PROVIDER_ENV_BLOCKLIST` / plugin strip policy.
    pub strip_keys: Vec<String>,
    pub unwrap_force: bool,
}
impl ExecEnvFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            base: entries(raw, "base", EnvEntry::from_value),
            extra: entries(raw, "extra", EnvEntry::from_value),
            strip_keys: strings(raw, "strip_keys"),
            unwrap_force: boolean(raw, "unwrap_force"),
        }
    }
}

/// `EnvEntry` has no `from_value`; deserialize it directly so the same struct `gateway_tool_exec`
/// consumes is also what the fixture supplies.
impl EnvEntry {
    fn from_value(raw: &Value) -> Self {
        Self {
            key: string(raw, "key"),
            value: string(raw, "value"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SlashFacts {
    pub catalog: CatalogFacts,
    pub discovery: DiscoveryFacts,
    pub execution: ExecutionFacts,
    pub env: ExecEnvFacts,
}
impl SlashFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            catalog: raw
                .get("catalog")
                .map(CatalogFacts::from_value)
                .unwrap_or_default(),
            discovery: raw
                .get("discovery")
                .map(DiscoveryFacts::from_value)
                .unwrap_or_default(),
            execution: raw
                .get("execution")
                .map(ExecutionFacts::from_value)
                .unwrap_or_default(),
            env: raw
                .get("env")
                .map(ExecEnvFacts::from_value)
                .unwrap_or_default(),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogRow {
    pub name: String,
    pub source: CatalogSource,
    pub description: String,
    pub category: String,
    pub hidden: bool,
    pub extension: bool,
    pub discoverable: bool,
    pub desktop: DesktopDisposition,
    pub desktop_reason: String,
    pub action: String,
    pub argument_mode: String,
    pub subcommands: Vec<String>,
    pub usage: usize,
    pub origin: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogVerdict {
    pub rows: Vec<CatalogRow>,
    /// All catalog keys (builtins, quick, plugins, skills) for discovery/completion.
    pub canon: BTreeMap<String, String>,
    /// Registry keys only: `_resolve_alias` stops on these, never on a catalog-only row.
    pub registry_canon: BTreeMap<String, String>,
    pub suggestions: Vec<String>,
    pub skill_count: usize,
    pub plugin_commands: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompletionItem {
    pub text: String,
    pub display: String,
    pub meta: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveryVerdict {
    pub allowed: bool,
    pub refusal: String,
    pub detail: String,
    pub rows: Vec<String>,
    pub suggestions: Vec<String>,
    pub canon: BTreeMap<String, String>,
    pub completion_items: Vec<CompletionItem>,
    pub replace_from: usize,
    pub warning: String,
    pub plugin_discovery_error: String,
    pub skill_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SkillDirective {
    pub name: String,
    pub message: String,
    pub display: String,
    pub notice: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunnerDirective {
    pub kind: String,
    pub name: String,
    pub shell: String,
    pub arg: String,
    pub timeout_s: u64,
    pub cwd_required: bool,
    pub redact_output: bool,
    pub own_process_group: bool,
    pub slash_access_checked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExecutionVerdict {
    pub route: ExecutionRoute,
    pub refusal: String,
    pub detail: String,
    pub capability: String,
    pub name: String,
    pub arg: String,
    pub alias_used: bool,
    pub busy_rejected: bool,
    pub result_type: String,
    pub output: String,
    pub skill: Option<SkillDirective>,
    pub runner: Option<RunnerDirective>,
    pub fail_closed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExecEnvVerdict {
    pub kept: Vec<EnvEntry>,
    pub dropped: Vec<String>,
    pub timeout_s: u64,
    pub redact_output: bool,
    pub own_process_group: bool,
    pub cwd_required: bool,
    pub force_prefix: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlashVerdict {
    pub catalog: CatalogVerdict,
    pub discovery: DiscoveryVerdict,
    pub execution: ExecutionVerdict,
    pub exec_env: ExecEnvVerdict,
    pub fail_closed: bool,
    pub reasons: Vec<String>,
}

// --------------------------------------------------------------------------- //
// Decisions
// --------------------------------------------------------------------------- //

fn profile_matches(
    requested: &Option<String>,
    homes: &BTreeMap<String, String>,
    authority: &str,
) -> bool {
    let Some(name) = requested else {
        return true;
    };
    if name.is_empty() {
        return true;
    }
    let key = if name == "default" {
        "default"
    } else {
        name.as_str()
    };
    homes
        .get(key)
        .map(|home| trim_home(home) == trim_home(authority))
        .unwrap_or(false)
}

fn has_capability(capabilities: &[String], capability: &str) -> bool {
    capabilities.iter().any(|value| value == capability)
}

fn refusal_detail_hint(name: &str) -> String {
    REFUSAL_HINTS
        .iter()
        .find(|(command, _)| *command == name)
        .map(|(_, hint)| (*hint).to_string())
        .unwrap_or_default()
}

/// Mirror of `command_catalog`: builtin registry order, TUI extras, quick names sorted, plugin
/// names sorted (skipping canonical collisions), skills/bundles sorted by key. Desktop curation
/// never suppresses an extension row.
pub fn project_catalog(facts: &CatalogFacts) -> CatalogVerdict {
    let mut rows: Vec<CatalogRow> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut canon: BTreeMap<String, String> = BTreeMap::new();
    let mut registry_canon: BTreeMap<String, String> = BTreeMap::new();
    let mut plugin_commands: BTreeMap<String, String> = BTreeMap::new();

    struct PushArgs {
        name: String,
        source: CatalogSource,
        description: String,
        category: String,
        aliases: Vec<String>,
        visible: bool,
        hidden: bool,
        argument_mode: String,
        subcommands: Vec<String>,
        usage: usize,
        origin: String,
    }

    fn push(
        rows: &mut Vec<CatalogRow>,
        seen: &mut BTreeSet<String>,
        facts: &CatalogFacts,
        registry_canon: &mut BTreeMap<String, String>,
        canon: &mut BTreeMap<String, String>,
        args: PushArgs,
    ) {
        let PushArgs {
            name,
            source,
            description,
            category,
            aliases,
            visible,
            hidden,
            argument_mode,
            subcommands,
            usage,
            origin,
        } = args;
        let extension = !matches!(source, CatalogSource::Builtin);
        let desktop = facts
            .desktop
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(&name));
        let (disposition, reason, action) = match desktop {
            Some(entry) => (
                entry.disposition,
                entry.reason.clone(),
                entry.action.clone(),
            ),
            None => (DesktopDisposition::Exec, String::new(), String::new()),
        };
        let row_hidden = hidden || disposition == DesktopDisposition::Hidden;
        let discoverable = extension || disposition != DesktopDisposition::Unavailable;
        let key = lower(&name);
        if seen.insert(key.clone()) {
            rows.push(CatalogRow {
                name: name.clone(),
                source,
                description,
                category,
                hidden: row_hidden,
                extension,
                discoverable,
                desktop: disposition,
                desktop_reason: reason,
                action,
                argument_mode,
                subcommands,
                usage,
                origin,
            });
        }
        if visible {
            canon.insert(key.clone(), name.clone());
            if source == CatalogSource::Builtin {
                registry_canon.insert(key.clone(), name.clone());
            }
            for alias in aliases {
                let alias = if alias.starts_with('/') {
                    alias.clone()
                } else {
                    format!("/{alias}")
                };
                canon.insert(lower(&alias), name.clone());
                if source == CatalogSource::Builtin {
                    registry_canon.insert(lower(&alias), name.clone());
                }
            }
        }
    }

    for entry in &facts.entries {
        if entry.source != CatalogSource::Builtin || !entry.catalog_visible {
            continue;
        }
        push(
            &mut rows,
            &mut seen,
            facts,
            &mut registry_canon,
            &mut canon,
            PushArgs {
                name: entry.name.clone(),
                source: CatalogSource::Builtin,
                description: entry.description.clone(),
                category: entry.category.clone(),
                aliases: entry.aliases.clone(),
                visible: true,
                hidden: entry.hidden,
                argument_mode: entry.argument_mode.clone(),
                subcommands: entry.subcommands.clone(),
                usage: 0,
                origin: String::new(),
            },
        );
    }
    for (name, description, category) in TUI_EXTRA {
        if canon.contains_key(&lower(name)) {
            continue;
        }
        push(
            &mut rows,
            &mut seen,
            facts,
            &mut registry_canon,
            &mut canon,
            PushArgs {
                name: (*name).to_string(),
                source: CatalogSource::Builtin,
                description: (*description).to_string(),
                category: (*category).to_string(),
                aliases: Vec::new(),
                visible: true,
                hidden: false,
                argument_mode: String::new(),
                subcommands: Vec::new(),
                usage: 0,
                origin: String::new(),
            },
        );
    }

    let mut quick: Vec<&QuickFact> = facts.quick.iter().collect();
    quick.sort_by(|a, b| a.name.cmp(&b.name));
    for entry in quick {
        let description = if !entry.description.is_empty() {
            entry.description.clone()
        } else {
            match entry.kind {
                QuickKind::Exec => format!("exec: {}", entry.command),
                QuickKind::Alias => format!("alias → {}", entry.target),
                QuickKind::Other => "quick command".to_string(),
            }
        };
        push(
            &mut rows,
            &mut seen,
            facts,
            &mut registry_canon,
            &mut canon,
            PushArgs {
                name: format!("/{}", entry.name),
                source: CatalogSource::Quick,
                description,
                category: "User commands".to_string(),
                aliases: Vec::new(),
                visible: true,
                hidden: false,
                argument_mode: String::new(),
                subcommands: Vec::new(),
                usage: 0,
                origin: String::new(),
            },
        );
    }

    let mut plugins: Vec<&PluginFact> = facts.plugins.iter().collect();
    plugins.sort_by(|a, b| a.name.cmp(&b.name));
    for entry in plugins {
        if !entry.registered {
            continue;
        }
        plugin_commands.insert(entry.name.clone(), entry.description.clone());
        let name = format!("/{}", entry.name);
        if canon.contains_key(&lower(&name)) {
            continue;
        }
        push(
            &mut rows,
            &mut seen,
            facts,
            &mut registry_canon,
            &mut canon,
            PushArgs {
                name,
                source: CatalogSource::Plugin,
                description: entry.description.clone(),
                category: "Plugin commands".to_string(),
                aliases: Vec::new(),
                visible: true,
                hidden: false,
                argument_mode: String::new(),
                subcommands: Vec::new(),
                usage: 0,
                origin: String::new(),
            },
        );
    }

    let mut skills: Vec<&SkillFact> = facts.skills.iter().collect();
    skills.sort_by(|a, b| a.key.cmp(&b.key));
    let mut bundles: Vec<&SkillFact> = facts.bundles.iter().collect();
    bundles.sort_by(|a, b| a.key.cmp(&b.key));
    for (source, group) in [
        (CatalogSource::Skill, skills),
        (CatalogSource::Bundle, bundles),
    ] {
        for entry in group {
            push(
                &mut rows,
                &mut seen,
                facts,
                &mut registry_canon,
                &mut canon,
                PushArgs {
                    name: entry.key.clone(),
                    source,
                    description: entry.description.clone(),
                    category: String::new(),
                    aliases: Vec::new(),
                    visible: true,
                    hidden: false,
                    argument_mode: String::new(),
                    subcommands: Vec::new(),
                    usage: entry.usage,
                    origin: entry.origin.clone(),
                },
            );
        }
    }

    let suggestions = rows
        .iter()
        .filter(|row| row.discoverable && !row.hidden)
        .map(|row| row.name.clone())
        .collect();
    let skill_count = rows
        .iter()
        .filter(|row| row.source == CatalogSource::Skill)
        .count();
    CatalogVerdict {
        rows,
        canon,
        registry_canon,
        suggestions,
        skill_count,
        plugin_commands,
    }
}

/// `session_discovery.py::discover_commands` + the desktop `filterDesktopCommandsCatalog` gate.
pub fn discover(facts: &DiscoveryFacts, catalog: &CatalogVerdict) -> DiscoveryVerdict {
    let mut verdict = DiscoveryVerdict {
        allowed: false,
        refusal: "none".to_string(),
        detail: String::new(),
        rows: Vec::new(),
        suggestions: Vec::new(),
        canon: BTreeMap::new(),
        completion_items: Vec::new(),
        replace_from: 0,
        warning: facts.warning.clone(),
        plugin_discovery_error: facts.plugin_discovery_error.clone(),
        skill_count: 0,
    };
    let refuse = |verdict: &mut DiscoveryVerdict, refusal: &str, detail: &str| {
        verdict.refusal = refusal.to_string();
        verdict.detail = detail.to_string();
    };
    if !has_capability(&facts.capabilities, DISCOVERY_CAPABILITY)
        || facts.actor_profile != facts.authority_profile
    {
        refuse(&mut verdict, "permission_denied", "discovery_gate");
        return verdict;
    }
    if !facts.params_valid {
        refuse(&mut verdict, "invalid_params", "params");
        return verdict;
    }
    if facts.session_id.is_some() && !facts.session_exists {
        refuse(&mut verdict, "permission_denied", "session");
        return verdict;
    }
    if !profile_matches(
        &facts.requested_profile,
        &facts.profile_homes,
        &facts.authority_profile,
    ) {
        refuse(&mut verdict, "profile_mismatch", "profile");
        return verdict;
    }

    verdict.allowed = true;
    verdict.rows = catalog
        .rows
        .iter()
        .filter(|row| row.discoverable)
        .map(|row| row.name.clone())
        .collect();
    verdict.suggestions = catalog.suggestions.clone();
    verdict.canon = catalog.canon.clone();
    verdict.skill_count = catalog.skill_count;

    if facts.completion {
        let browsing = facts.text == "/";
        let query = lower(&facts.text);
        let mut commands = Vec::new();
        let mut skills = Vec::new();
        for row in &catalog.rows {
            if !row.discoverable || !lower(&row.name).starts_with(&query) {
                continue;
            }
            if browsing
                && matches!(row.source, CatalogSource::Skill)
                && row.origin == "bundled"
                && row.usage == 0
            {
                continue;
            }
            let item = CompletionItem {
                text: row.name.clone(),
                display: row.name.clone(),
                meta: row.description.clone(),
                kind: if matches!(row.source, CatalogSource::Skill | CatalogSource::Bundle) {
                    "skill".to_string()
                } else {
                    "command".to_string()
                },
            };
            if item.kind == "skill" {
                if skills.len() < SLASH_COMPLETION_LIMIT {
                    skills.push(item);
                }
            } else if commands.len() < SLASH_COMPLETION_LIMIT {
                commands.push(item);
            }
        }
        commands.extend(skills);
        verdict.completion_items = commands;
        verdict.replace_from = match facts.text.rfind(' ') {
            Some(index) => index + 1,
            None => 1,
        };
    }
    verdict
}

/// `text` as `_parse` / `_resolve_alias` split it: leading slash stripped, one whitespace split.
fn split_command(text: &str) -> Option<(String, String)> {
    let stripped = text.trim().trim_start_matches('/');
    if stripped.is_empty() {
        return None;
    }
    let mut parts = stripped.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or_default().to_string();
    let arg = parts.next().unwrap_or_default().trim().to_string();
    if name.is_empty() {
        None
    } else {
        Some((name, arg))
    }
}

fn is_registered_name(facts: &ExecutionFacts, catalog: &CatalogVerdict, name: &str) -> bool {
    let slash = format!("/{}", lower(name));
    catalog.registry_canon.contains_key(&slash)
        || catalog.plugin_commands.contains_key(name)
        || REVIEWED_READ.contains(&lower(name).as_str())
        || REVIEWED_CONTROL.contains(&lower(name).as_str())
        || facts.skill_keys.iter().any(|key| lower(key) == slash)
}

fn rejected(route: ExecutionRoute, detail: &str) -> ExecutionVerdict {
    ExecutionVerdict {
        route,
        refusal: route.as_str().to_string(),
        detail: detail.to_string(),
        capability: String::new(),
        name: String::new(),
        arg: String::new(),
        alias_used: false,
        busy_rejected: false,
        result_type: String::new(),
        output: String::new(),
        skill: None,
        runner: None,
        fail_closed: true,
    }
}

/// `session_commands.py::execute_command` as a pure route. The live handler output and the skill
/// message body are injected facts; nothing here starts a turn or mutates a session.
pub fn execute(
    facts: &ExecutionFacts,
    catalog_facts: &CatalogFacts,
    catalog: &CatalogVerdict,
) -> ExecutionVerdict {
    let (typed_name, mut arg) = if !facts.params_valid {
        return rejected(ExecutionRoute::InvalidParams, "params");
    } else if facts.dispatch {
        let trimmed = facts.name.trim();
        if trimmed.is_empty() || trimmed.split_whitespace().count() != 1 {
            return rejected(ExecutionRoute::InvalidParams, "name");
        }
        match split_command(trimmed) {
            Some(parsed) => parsed,
            None => return rejected(ExecutionRoute::InvalidParams, "name"),
        }
    } else if let Some(parsed) = split_command(&facts.command_text) {
        parsed
    } else {
        return rejected(ExecutionRoute::InvalidParams, "command");
    };

    if !facts.caller_fields.is_empty() {
        return rejected(ExecutionRoute::PermissionDenied, "caller_fields");
    }
    if !facts.source_registered_local {
        return rejected(ExecutionRoute::PermissionDenied, "source");
    }
    if facts.actor_profile != facts.authority_profile {
        return rejected(ExecutionRoute::PermissionDenied, "actor_profile");
    }
    if !profile_matches(
        &facts.requested_profile,
        &facts.profile_homes,
        &facts.authority_profile,
    ) {
        return rejected(ExecutionRoute::ProfileMismatch, "profile");
    }
    if !has_capability(&facts.capabilities, DISCOVERY_CAPABILITY) {
        return rejected(ExecutionRoute::PermissionDenied, "capability:session:read");
    }

    // Quick alias chains, with the exact cycle refusal of `_resolve_alias`. A registry command,
    // skill or registered plugin wins over a same-named quick entry (Python stops at `resolve_command`).
    let quick: BTreeMap<String, &QuickFact> = catalog_facts
        .quick
        .iter()
        .map(|entry| (lower(&entry.name), entry))
        .collect();
    let mut current = typed_name.clone();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut alias_used = false;
    let mut quick_exec: Option<&QuickFact> = None;
    loop {
        let key = lower(&current);
        if is_registered_name(facts, catalog, &current) {
            break;
        }
        let Some(entry) = quick.get(&key).copied() else {
            break;
        };
        if !seen.insert(key) {
            return rejected(ExecutionRoute::InvalidParams, "alias_cycle");
        }
        alias_used = true;
        match entry.kind {
            QuickKind::Alias => {
                let Some((target, target_arg)) = split_command(&entry.target) else {
                    return rejected(ExecutionRoute::InvalidParams, "alias_target");
                };
                current = target;
                arg = [target_arg, arg]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            QuickKind::Exec => {
                quick_exec = Some(entry);
                break;
            }
            QuickKind::Other => {
                return rejected(ExecutionRoute::UnsupportedCommand, "quick_type");
            }
        }
    }
    let canonical = catalog
        .registry_canon
        .get(&format!("/{}", lower(&current)))
        .cloned()
        .unwrap_or_else(|| format!("/{current}"));
    let bare = canonical.trim_start_matches('/').to_string();
    let bare_lower = lower(&bare);
    // A registry alias resolves without a quick hop (`/h` -> `/help`); it is still an alias.
    alias_used = alias_used || bare_lower != lower(&typed_name);

    let mut route = ExecutionRoute::UnsupportedCommand;
    let mut capability = String::new();
    let mut detail = String::new();
    let mut output = String::new();
    let mut skill: Option<SkillDirective> = None;
    let mut runner: Option<RunnerDirective> = None;

    if REVIEWED_READ.contains(&bare_lower.as_str()) {
        route = ExecutionRoute::LocalExec;
        capability = DISCOVERY_CAPABILITY.to_string();
        output = facts
            .reviewed_outputs
            .get(&bare_lower)
            .cloned()
            .unwrap_or_default();
    } else if REVIEWED_CONTROL.contains(&bare_lower.as_str()) {
        route = ExecutionRoute::LocalExec;
        capability = CONTROL_CAPABILITY.to_string();
        output = facts
            .reviewed_outputs
            .get(&bare_lower)
            .cloned()
            .unwrap_or_default();
    } else if facts
        .skill_keys
        .iter()
        .any(|key| lower(key) == format!("/{bare_lower}"))
    {
        route = ExecutionRoute::Skill;
        capability = SUBMIT_CAPABILITY.to_string();
        skill = Some(SkillDirective {
            name: facts.skill_name.clone(),
            message: facts.skill_message.clone(),
            display: facts.skill_display.clone(),
            notice: facts.skill_notice.clone(),
        });
    } else if let Some(entry) = quick_exec {
        route = ExecutionRoute::RunnerExec;
        capability = CONTROL_CAPABILITY.to_string();
        runner = Some(RunnerDirective {
            kind: "exec".to_string(),
            name: lower(&entry.name),
            shell: entry.command.clone(),
            arg: arg.clone(),
            timeout_s: EXEC_QUICK_COMMAND_TIMEOUT_S,
            cwd_required: true,
            redact_output: true,
            own_process_group: true,
            slash_access_checked: true,
        });
    } else if let Some(registered) = catalog
        .plugin_commands
        .keys()
        .find(|name| {
            name.as_str() == bare.as_str() || name.as_str() == bare.replace('_', "-").as_str()
        })
        .cloned()
    {
        route = ExecutionRoute::RunnerExec;
        capability = CONTROL_CAPABILITY.to_string();
        runner = Some(RunnerDirective {
            kind: "plugin".to_string(),
            name: bare.clone(),
            shell: registered,
            arg: arg.clone(),
            timeout_s: EXEC_QUICK_COMMAND_TIMEOUT_S,
            cwd_required: false,
            redact_output: true,
            own_process_group: true,
            slash_access_checked: true,
        });
    } else {
        detail = refusal_detail_hint(&bare_lower);
        if detail.is_empty() {
            detail = "catalog_only".to_string();
        }
    }

    let mut busy_rejected = false;
    if !route.refused() {
        let mid_turn = facts.execution_state != "idle";
        let reject = facts.drain_rejecting
            || (mid_turn
                && if route == ExecutionRoute::LocalExec
                    && REVIEWED_READ.contains(&bare_lower.as_str())
                {
                    !PLAIN_MID_TURN.contains(&bare_lower.as_str())
                } else {
                    !facts.mid_turn_allowed
                });
        if reject {
            busy_rejected = true;
            route = ExecutionRoute::Busy;
            detail = (if facts.drain_rejecting {
                "drain"
            } else {
                "mid_turn"
            })
            .to_string();
            capability.clear();
            skill = None;
            runner = None;
        }
    }
    if !route.refused() && !has_capability(&facts.capabilities, &capability) {
        route = ExecutionRoute::PermissionDenied;
        detail = format!("capability:{capability}");
        capability.clear();
        skill = None;
        runner = None;
    }
    if route == ExecutionRoute::RunnerExec {
        if facts.slash_access_denied {
            route = ExecutionRoute::PermissionDenied;
            detail = "slash_access".to_string();
            runner = None;
        } else if runner.as_ref().is_some_and(|value| value.kind == "exec") {
            if !facts.cwd_available {
                route = ExecutionRoute::CwdUnavailable;
                detail = "cwd".to_string();
                runner = None;
            } else if runner.as_ref().is_some_and(|value| value.shell.is_empty()) {
                route = ExecutionRoute::UnsupportedCommand;
                detail = "no_command".to_string();
                runner = None;
            }
        }
    }

    let result_type = match route {
        ExecutionRoute::LocalExec => "exec".to_string(),
        ExecutionRoute::Skill => "skill".to_string(),
        ExecutionRoute::RunnerExec => "runner_exec".to_string(),
        _ => String::new(),
    };
    if route.refused() {
        output.clear();
        skill = None;
        runner = None;
    }
    ExecutionVerdict {
        route,
        refusal: if matches!(
            route,
            ExecutionRoute::LocalExec | ExecutionRoute::Skill | ExecutionRoute::RunnerExec
        ) {
            "none".to_string()
        } else {
            route.as_str().to_string()
        },
        detail,
        capability,
        name: canonical,
        arg,
        alias_used,
        busy_rejected,
        result_type,
        output,
        skill,
        runner,
        fail_closed: route.refused(),
    }
}

/// Project one env entry through the shared native scrub; a `None` result means it was dropped.
fn project_one(entry: &EnvEntry, strip_keys: &[String], unwrap_force: bool) -> Option<EnvEntry> {
    let mut facts = ToolExecFacts {
        env: vec![entry.clone()],
        ..Default::default()
    };
    facts.env_keys_to_strip = strip_keys.to_vec();
    facts.env_unwrap_force = unwrap_force;
    project_env(&facts).into_iter().next()
}

/// The `build_subprocess_env()` plan used by the runner's quick-command dispatch: base env never
/// unwraps `_HERMES_FORCE_`, trusted extras do; output is folded and stably ordered.
pub fn plan_exec_env(facts: &ExecEnvFacts) -> ExecEnvVerdict {
    let mut kept: BTreeMap<String, String> = BTreeMap::new();
    let mut dropped: BTreeSet<String> = BTreeSet::new();
    for (group, unwrap_force) in [(&facts.base, false), (&facts.extra, facts.unwrap_force)] {
        for entry in group {
            match project_one(entry, &facts.strip_keys, unwrap_force) {
                Some(projected) => {
                    kept.insert(projected.key, projected.value);
                }
                None => {
                    let folded = if unwrap_force
                        && entry.key.to_ascii_uppercase().starts_with(FORCE_ENV_PREFIX)
                    {
                        lower(&entry.key[FORCE_ENV_PREFIX.len()..])
                    } else {
                        lower(&entry.key)
                    };
                    dropped.insert(folded.to_ascii_uppercase());
                }
            }
        }
    }
    ExecEnvVerdict {
        kept: kept
            .into_iter()
            .map(|(key, value)| EnvEntry { key, value })
            .collect(),
        dropped: dropped.into_iter().collect(),
        timeout_s: EXEC_QUICK_COMMAND_TIMEOUT_S,
        redact_output: true,
        own_process_group: true,
        cwd_required: true,
        force_prefix: FORCE_ENV_PREFIX.to_string(),
    }
}

/// Compose the projection, both gates and the env plan. Total function: unsafe input never panics,
/// it lands in `fail_closed` with a machine reason.
pub fn decide(facts: &SlashFacts) -> SlashVerdict {
    let catalog = project_catalog(&facts.catalog);
    let discovery = discover(&facts.discovery, &catalog);
    let execution = execute(&facts.execution, &facts.catalog, &catalog);
    let exec_env = plan_exec_env(&facts.env);
    let mut reasons = Vec::new();
    if discovery.refusal != "none" {
        reasons.push(format!(
            "discovery:{}:{}",
            discovery.refusal, discovery.detail
        ));
    }
    if execution.refusal != "none" {
        reasons.push(format!(
            "execution:{}:{}",
            execution.refusal, execution.detail
        ));
    }
    if !exec_env.dropped.is_empty() {
        reasons.push(format!("env:dropped:{}", exec_env.dropped.len()));
    }
    let fail_closed = discovery.refusal != "none" || execution.refusal != "none";
    SlashVerdict {
        catalog,
        discovery,
        execution,
        exec_env,
        fail_closed,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> SlashFacts {
        let raw = json!({
            "catalog": {
                "entries": [{
                    "name": "/help", "source": "builtin", "description": "Show help",
                    "category": "Info", "aliases": ["/h"], "catalog_visible": true, "hidden": false,
                    "argument_mode": "", "subcommands": []
                }],
                "quick": [], "plugins": [], "skills": [], "bundles": [], "desktop": []
            },
            "discovery": {
                "capabilities": ["session:read"], "actor_profile": "default",
                "authority_profile": "default", "params_valid": true, "text": "/"
            },
            "execution": {
                "command_text": "/h", "params_valid": true, "source_registered_local": true,
                "execution_state": "idle", "cwd_available": true,
                "capabilities": ["session:read"], "actor_profile": "default",
                "authority_profile": "default",
                "reviewed_outputs": {"help": "Available commands"}
            },
            "env": {"base": [], "extra": [], "strip_keys": [], "unwrap_force": true}
        });
        SlashFacts::from_value(&raw)
    }

    #[test]
    fn reviewed_alias_routes_to_local_exec() {
        let verdict = decide(&base());
        assert_eq!(verdict.execution.route, ExecutionRoute::LocalExec);
        assert_eq!(verdict.execution.output, "Available commands");
        assert!(verdict.execution.alias_used);
        assert_eq!(verdict.catalog.canon["/h"], "/help");
        assert!(!verdict.fail_closed);
    }

    #[test]
    fn catalog_presence_alone_never_executes() {
        let mut facts = base();
        facts.execution.command_text = "/worktree".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.execution.route, ExecutionRoute::UnsupportedCommand);
        assert!(verdict.fail_closed);
        assert!(verdict.execution.detail.contains("hermes -w"));
    }

    #[test]
    fn capability_and_profile_mismatch_fail_closed() {
        let mut facts = base();
        facts.discovery.actor_profile = "other".to_string();
        facts.execution.actor_profile = "other".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.discovery.refusal, "permission_denied");
        assert_eq!(verdict.execution.route, ExecutionRoute::PermissionDenied);
        assert!(verdict.fail_closed);
    }

    #[test]
    fn busy_plain_read_runs_but_idle_only_refuses() {
        let mut facts = base();
        facts.execution.execution_state = "running".to_string();
        facts.execution.command_text = "/help".to_string();
        assert_eq!(decide(&facts).execution.route, ExecutionRoute::LocalExec);
        facts.execution.command_text = "/whoami".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.execution.route, ExecutionRoute::Busy);
        assert!(verdict.execution.busy_rejected);
    }

    #[test]
    fn extension_survives_a_registry_unavailable_disposition() {
        let mut facts = base();
        facts.catalog.plugins.push(PluginFact {
            name: "deploy".to_string(),
            description: "Deploy".to_string(),
            registered: true,
        });
        facts.catalog.desktop.push(DesktopFact {
            name: "/deploy".to_string(),
            disposition: DesktopDisposition::Unavailable,
            reason: "terminal".to_string(),
            action: String::new(),
        });
        let verdict = decide(&facts);
        let row = verdict
            .catalog
            .rows
            .iter()
            .find(|row| row.name == "/deploy")
            .expect("plugin row");
        assert!(row.extension && row.discoverable);
        assert_eq!(row.desktop, DesktopDisposition::Unavailable);
        assert!(
            verdict
                .discovery
                .suggestions
                .contains(&"/deploy".to_string())
        );
    }

    #[test]
    fn from_value_tolerates_missing_fields() {
        let verdict = decide(&SlashFacts::from_value(&json!({})));
        assert_eq!(verdict.execution.route, ExecutionRoute::InvalidParams);
        assert!(verdict.fail_closed);
        assert!(verdict.exec_env.kept.is_empty());
    }
}
