//! Native CLI command dispatcher (F5-REAL-CLI).
//!
//! The Rust backend serves only commands it can genuinely run: `version`,
//! `status`, `tools`, `sessions`, `config get/set/unset`, `model`, `doctor`,
//! `help`, `logs`, `plugins list`, `usage`, `insights`, `prompt-size`,
//! `completion`, `verify`, `checkpoints list`, `profile list`,
//! `monitoring status`, `memory-graph stats`, `lsp status`, `egress status`,
//! `security status`, `auth status`, `backup list`, `bundles list`,
//! `hooks list`, `skin list`, `vault list`, `webhook list`, `pairing list`,
//! `connectors list`, `cron list`, `mcp list`, `worktree list`,
//! `curator status`, `memory pending`, `journey list`, `debug`,
//! `acp --check`, `approvals suggest`, `dump`, `fallback list`,
//! `project list`, `skills list`, `gateway status`, `proxy status`,
//! `computer-use status`, `moa list`, `dashboard --status`, `update --check`,
//! `uninstall --gui-summary`, `migrate xai`, `codex-runtime migrate --dry-run`,
//! `kanban list`, `learning list`, `peer list`, `pets list`, `portal info`,
//! `slack manifest`, `serve --status`, `send --list`,
//! `secrets bitwarden/onepassword status`, `verify --detect-only`,
//! `checkpoints status`, `acp --version`, `profile show` and `sessions list`.
//! Every other command is either reported as `NotImplemented` (when it appears
//! in the mirrored CLI catalog) or rejected with a typed error (when unknown).
//! We never fabricate output for a command we cannot actually run.
//!
//! The remaining catalogued top-level commands are served read-only or reported
//! as status-only. `clipboard image`, `console`, `import`, `pause` and `resume`
//! render caller-supplied facts for their read-only projection (never writing a
//! clipboard file, extracting a backup or touching the ESTOP sentinel);
//! `codex-runtime migrate --dry-run`, `computer-use status`, `memory-graph stats`
//! and bare `prompt-size` keep their existing fact/computed forms. The genuinely
//! live-only commands — `browser`, `chat`, `desktop`, `gui`, `login`, `logout`,
//! `setup`, `whatsapp` and `whatsapp-cloud` — are status-only: every invocation
//! returns `NotImplemented` with no output and no side effects, even when facts
//! are injected. We never open a browser, run a chat/REPL, install or launch a
//! GUI, change credentials, run setup or pair a messaging channel from here.
//!
//! Slash commands (`hermes slash <name> ...`) are dispatched by `cmd_slash`.
//! A curated set of read-only, status/help/catalog-style commands renders exact
//! caller-supplied lines from `CliContext::injected_facts` under a `slash:<name>`
//! key, and only in the bare `/name` form. A missing key, an extra argument or
//! an unlisted command is honest `NotImplemented` with no output — we never
//! fabricate a report or error merely because the caller supplied no facts.
//! Genuinely stateful or interactive slash commands — `steer`, `compress`,
//! `chat`, `login`, `browser`, `gui`, `setup` and the rest — stay status-only
//! with or without injected facts: no REPL, prompt mutation, credential change
//! or GUI launch is ever performed from here.
//!
//! Commands whose state lives outside the injected home (monitoring, security,
//! LSP, egress, memory-graph, verify, auth, backup, bundles, hooks, skin,
//! vault, webhook, pairing, connectors, cron, mcp, worktree, curator, memory,
//! journey, debug, acp, approvals, dump, fallback, project, skills, gateway,
//! proxy, computer-use, moa, dashboard, update, uninstall, migrate,
//! codex-runtime, clipboard image, console, import, pause, resume,
//! kanban, learning, peer, pets, portal, slack, serve, send,
//! secrets, checkpoints status, acp --version, profile show, sessions list)
//! render only caller-supplied facts; absent facts are a typed error, never
//! invented data. `checkpoints list`, `profile list` and `sessions list` read
//! real directory entries from the injected home only.
//!
//! Catalog data comes from the generated fixtures under `migration/fixtures`,
//! embedded at compile time so the library and binary targets need no extra
//! dependency on `hermes_contracts` (it is only a dev-dependency of this crate).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;
use thiserror::Error;

use crate::BackendError;

/// Immutable snapshot of the catalogs the dispatcher is allowed to read.
struct Catalog {
    /// 75 top-level `hermes <command>` names (`cli_catalog.json::subcommands`).
    subcommands: Vec<String>,
    /// Names from `cli_catalog.json::commands` (slash-command registry).
    command_names: Vec<String>,
    /// The mirrored 105-command slash registry. Describes the contract only;
    /// nothing here is executable in the Rust backend.
    slash_commands: Vec<SlashCommand>,
    /// 1,141 known config key paths and their mirrored JSON type
    /// (`config_keys.json`).
    config_keys: Vec<(String, String)>,
    /// `(name, status, version, source)` of the bundled plugins recorded in
    /// `cli_batch_b.json::bundled_plugins`. This is the deterministic part of
    /// `plugins list` — user plugins are never invented from the real home.
    plugins: Vec<(String, String, String, String)>,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let cli: Value =
            serde_json::from_str(include_str!("../../../migration/fixtures/cli_catalog.json"))
                .expect("mirrored cli_catalog.json must be valid JSON");
        let subcommands = cli["subcommands"]
            .as_array()
            .expect("cli_catalog.json.subcommands is an array")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let slash_commands: Vec<SlashCommand> = cli["commands"]
            .as_array()
            .expect("cli_catalog.json.commands is an array")
            .iter()
            .filter_map(|entry| {
                Some(SlashCommand {
                    name: entry.get("name")?.as_str()?.to_string(),
                    description: entry
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    category: entry
                        .get("category")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    aliases: entry
                        .get("aliases")
                        .and_then(Value::as_array)
                        .map(|aliases| {
                            aliases
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    args_hint: entry
                        .get("args_hint")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    cli_only: entry
                        .get("cli_only")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    gateway_only: entry
                        .get("gateway_only")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    gateway_config_gate: entry
                        .get("gateway_config_gate")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            })
            .collect();
        let command_names = slash_commands
            .iter()
            .map(|command| command.name.clone())
            .collect();

        let keys: Value =
            serde_json::from_str(include_str!("../../../migration/fixtures/config_keys.json"))
                .expect("mirrored config_keys.json must be valid JSON");
        let config_keys = keys
            .as_array()
            .expect("config_keys.json is an array")
            .iter()
            .filter_map(|entry| {
                let path = entry.get("path")?.as_str()?;
                let kind = entry.get("type")?.as_str()?;
                Some((path.to_string(), kind.to_string()))
            })
            .collect();

        let batch_b: Value =
            serde_json::from_str(include_str!("../../../migration/fixtures/cli_batch_b.json"))
                .expect("mirrored cli_batch_b.json must be valid JSON");
        let plugins = batch_b["bundled_plugins"]
            .as_array()
            .expect("cli_batch_b.json.bundled_plugins is an array")
            .iter()
            .filter_map(|entry| {
                Some((
                    entry.get("name")?.as_str()?.to_string(),
                    entry.get("status")?.as_str()?.to_string(),
                    entry.get("version")?.as_str()?.to_string(),
                    entry.get("source")?.as_str()?.to_string(),
                ))
            })
            .collect();

        Catalog {
            subcommands,
            command_names,
            slash_commands,
            config_keys,
            plugins,
        }
    })
}

/// One slash command from the mirrored registry (`cli_catalog.json::commands`).
/// Mirrors the contract fields of Python's `hermes_cli.commands.CommandDef` that
/// `gen_cli_catalog.py` records; no executor, no REPL, no side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// Canonical name without a leading slash.
    pub name: String,
    pub description: String,
    /// `Session | Configuration | Tools & Skills | Info | Exit`.
    pub category: String,
    pub aliases: Vec<String>,
    pub args_hint: String,
    pub cli_only: bool,
    pub gateway_only: bool,
    /// Config dotpath whose truthiness opens this command to the gateway.
    pub gateway_config_gate: Option<String>,
}

impl SlashCommand {
    /// True when `name` is one of this command's alternative names.
    pub fn is_alias(&self, name: &str) -> bool {
        self.aliases.iter().any(|alias| alias == name)
    }
}

/// Resolve a canonical slash-command name or alias (leading slash optional,
/// case-insensitive). Mirrors Python's `hermes_cli.commands.resolve_command`.
pub fn resolve_slash(name_or_alias: &str) -> Option<&'static SlashCommand> {
    let key = name_or_alias.trim_start_matches('/').to_ascii_lowercase();
    catalog()
        .slash_commands
        .iter()
        .find(|command| command.name.as_str() == key.as_str() || command.is_alias(&key))
}

/// All mirrored slash commands in one registry category, in catalog order.
pub fn slash_commands_by_category(category: &str) -> Vec<&'static SlashCommand> {
    catalog()
        .slash_commands
        .iter()
        .filter(|command| command.category.as_str() == category)
        .collect()
}

/// Commands the gateway would advertise with the config gate open or closed.
/// Mirrors Python's `_is_gateway_available`: a command is visible when it is
/// not CLI-only, or when it carries a config gate that is currently open.
pub fn gateway_visible_commands(config_gate_open: bool) -> Vec<&'static SlashCommand> {
    catalog()
        .slash_commands
        .iter()
        .filter(|command| {
            !command.cli_only || (config_gate_open && command.gateway_config_gate.is_some())
        })
        .collect()
}

/// How a dispatch call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeKind {
    /// Real backend data was produced; `CommandOutcome::lines` is the output.
    Served,
    /// The command exists in the mirrored catalog but the Rust backend cannot
    /// serve it yet. `lines` is empty — no fabricated output.
    NotImplemented,
}

/// Result of serving one CLI command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    pub kind: OutcomeKind,
    /// Canonical command name this outcome describes.
    pub command: String,
    /// Machine-readable output lines (empty for `NotImplemented`).
    pub lines: Vec<String>,
}

impl CommandOutcome {
    fn served(command: &str, lines: Vec<String>) -> Self {
        Self {
            kind: OutcomeKind::Served,
            command: command.to_string(),
            lines,
        }
    }

    fn not_implemented(command: &str) -> Self {
        Self {
            kind: OutcomeKind::NotImplemented,
            command: command.to_string(),
            lines: Vec::new(),
        }
    }

    pub fn is_not_implemented(&self) -> bool {
        self.kind == OutcomeKind::NotImplemented
    }

    /// Exact machine output: every line followed by `\n`, matching `println!`.
    /// Empty for an unimplemented command.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

/// Typed failures from the CLI dispatcher.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CliError {
    #[error("unknown command: {0}")]
    UnknownCommand(String),
    #[error("unknown config key: {0}")]
    UnknownConfigKey(String),
    #[error("'{command}' expects {expected}")]
    MissingArgument { command: String, expected: String },
    /// Config writes require an explicitly injected path. Deriving one from
    /// `home` would write the user's real `~/.hermes`, which is forbidden.
    #[error("no config path injected; refusing to touch the real home")]
    NoConfigPath,
    /// `usage` needs caller-supplied facts; we never synthesise billing data.
    #[error("no usage facts injected; refusing to fabricate a usage report")]
    NoUsageFacts,
    /// `insights` needs caller-supplied facts; we never synthesise analytics.
    #[error("no insights facts injected; refusing to fabricate an insights report")]
    NoInsightsFacts,
    /// Status/list commands whose state lives outside the injected home need
    /// caller-supplied facts; we never synthesise runtime/security state.
    #[error("no {0} facts injected; refusing to fabricate output")]
    NoFacts(String),
    #[error("unsupported completion shell: {0}")]
    UnsupportedShell(String),
    #[error("invalid log file name: {0}")]
    InvalidLogName(String),
    #[error("log file not found: {0}")]
    LogNotFound(String),
    #[error("I/O error: {0}")]
    Io(String),
}

impl From<std::io::Error> for CliError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

// Let binaries using `crate::Result` propagate dispatcher errors with `?`.
impl From<CliError> for BackendError {
    fn from(err: CliError) -> Self {
        BackendError::Config(err.to_string())
    }
}

pub type Result<T> = std::result::Result<T, CliError>;

/// Everything the dispatcher needs, and nothing it should invent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliContext {
    pub home: PathBuf,
    pub profile: Option<String>,
    pub model: String,
    pub max_turns: usize,
    pub tool_count: usize,
    /// Explicit config file for `config set`/`unset`. `None` means refused —
    /// the dispatcher never derives a path from `home`.
    pub config_path: Option<PathBuf>,
    /// Native `(name, description)` pairs backing the full `tools` listing.
    pub tool_specs: Vec<(String, String)>,
    /// Caller-supplied `(label, value)` facts backing `usage`. `None` refuses —
    /// the dispatcher never invents billing numbers.
    pub usage_facts: Option<Vec<(String, String)>>,
    /// Caller-supplied, already-rendered lines backing `insights`. `None`
    /// refuses — the dispatcher never invents analytics.
    pub insights_facts: Option<Vec<String>>,
    /// Caller-supplied, already-rendered lines for commands whose state lives
    /// outside the injected home (`verify`, `monitoring status`,
    /// `memory-graph stats`, `lsp status`, `egress status`, `security status`,
    /// `auth status`, `backup list`, `bundles list`, `hooks list`, `skin list`,
    /// `vault list`, `webhook list`, `pairing list`, `connectors list`,
    /// `cron list`, `mcp list`, `worktree list`, `curator status`,
    /// `memory pending`, `journey list`, `debug`, `acp --check`,
    /// `approvals suggest`, `dump`, `fallback list`, `project list`,
    /// `skills list`, `gateway status`, `proxy status`,
    /// `computer-use status`, `moa list`, `dashboard --status`,
    /// `update --check`, `uninstall --gui-summary`, `migrate xai`,
    /// `codex-runtime migrate --dry-run`, `kanban list`, `learning list`,
    /// `peer list`, `pets list`, `portal info`, `slack manifest`,
    /// `serve --status`, `send --list`, `secrets bitwarden/onepassword status`,
    /// `verify --detect-only`, `acp --version`, `profile show`,
    /// `clipboard image`, `console`, `import`, `pause`, `resume`), keyed by
    /// canonical command name. A missing key refuses — the dispatcher never
    /// invents process, monitoring, credential or listing state.
    pub injected_facts: Option<BTreeMap<String, Vec<String>>>,
}

/// Serve one command from a fixed context.
pub fn dispatch(command: &str, args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    match command {
        "version" => Ok(cmd_version(ctx)),
        "status" => Ok(cmd_status(ctx)),
        "tools" => Ok(cmd_tools(ctx)),
        "sessions" => cmd_sessions(args, ctx),
        "model" => Ok(cmd_model(args, ctx)),
        "doctor" => Ok(cmd_doctor(ctx)),
        "help" => Ok(cmd_help()),
        "slash" => cmd_slash(args, ctx),
        "config" => cmd_config(args, ctx),
        "logs" => cmd_logs(args, ctx),
        "plugins" => cmd_plugins(args),
        "usage" => cmd_usage(ctx),
        "insights" => cmd_insights(ctx),
        "prompt-size" => cmd_prompt_size(args, ctx),
        "completion" => cmd_completion(args),
        "verify" => cmd_verify(args, ctx),
        "checkpoints" => cmd_checkpoints(args, ctx),
        "profile" => cmd_profile(args, ctx),
        "monitoring" => cmd_sub_fact("monitoring", "status", args, ctx),
        "memory-graph" => cmd_sub_fact("memory-graph", "stats", args, ctx),
        "clipboard" => cmd_sub_fact("clipboard", "image", args, ctx),
        "lsp" => cmd_sub_fact("lsp", "status", args, ctx),
        "egress" => cmd_sub_fact("egress", "status", args, ctx),
        "security" => cmd_sub_fact("security", "status", args, ctx),
        "auth" => cmd_sub_fact("auth", "status", args, ctx),
        "backup" => cmd_sub_fact("backup", "list", args, ctx),
        "bundles" => cmd_sub_fact("bundles", "list", args, ctx),
        "hooks" => cmd_sub_fact("hooks", "list", args, ctx),
        "skin" => cmd_sub_fact("skin", "list", args, ctx),
        "vault" => cmd_sub_fact("vault", "list", args, ctx),
        "webhook" => cmd_sub_fact("webhook", "list", args, ctx),
        "pairing" => cmd_sub_fact("pairing", "list", args, ctx),
        "connectors" => cmd_sub_fact("connectors", "list", args, ctx),
        "cron" => cmd_sub_fact("cron", "list", args, ctx),
        "mcp" => cmd_sub_fact("mcp", "list", args, ctx),
        "worktree" => cmd_sub_fact("worktree", "list", args, ctx),
        "curator" => cmd_sub_fact("curator", "status", args, ctx),
        "memory" => cmd_sub_fact("memory", "pending", args, ctx),
        "journey" => cmd_sub_fact("journey", "list", args, ctx),
        "debug" => cmd_bare_fact("debug", args, ctx),
        "acp" => cmd_acp(args, ctx),
        "approvals" => cmd_sub_fact("approvals", "suggest", args, ctx),
        "dump" => cmd_bare_fact("dump", args, ctx),
        "fallback" => cmd_sub_fact("fallback", "list", args, ctx),
        "project" => cmd_sub_fact("project", "list", args, ctx),
        "skills" => cmd_sub_fact("skills", "list", args, ctx),
        "gateway" => cmd_sub_fact("gateway", "status", args, ctx),
        "proxy" => cmd_sub_fact("proxy", "status", args, ctx),
        "computer-use" => cmd_sub_fact("computer-use", "status", args, ctx),
        "moa" => cmd_sub_fact("moa", "list", args, ctx),
        "dashboard" => cmd_sub_fact("dashboard", "--status", args, ctx),
        "update" => cmd_sub_fact("update", "--check", args, ctx),
        "uninstall" => cmd_sub_fact("uninstall", "--gui-summary", args, ctx),
        "migrate" => cmd_sub_fact("migrate", "xai", args, ctx),
        "codex-runtime" => cmd_codex_runtime(args, ctx),
        "kanban" => cmd_sub_fact("kanban", "list", args, ctx),
        "learning" => cmd_sub_fact("learning", "list", args, ctx),
        "peer" => cmd_sub_fact("peer", "list", args, ctx),
        "pets" => cmd_sub_fact("pets", "list", args, ctx),
        "portal" => cmd_sub_fact("portal", "info", args, ctx),
        "slack" => cmd_sub_fact("slack", "manifest", args, ctx),
        "serve" => cmd_sub_fact("serve", "--status", args, ctx),
        "send" => cmd_sub_fact("send", "--list", args, ctx),
        "secrets" => cmd_secrets(args, ctx),
        // Read-only projections of commands whose real invocation writes state.
        // A bare call renders caller-supplied facts; every argument variant is
        // `NotImplemented`, so no clipboard file, backup archive or ESTOP
        // sentinel is ever touched (see the module docs).
        "console" | "import" | "pause" | "resume" => cmd_bare_fact(command, args, ctx),
        // Live-only commands: login/logout auth flows, browser, chat/REPL,
        // setup, GUI build/launch and messaging pairing. None is executed;
        // every invocation is a status-only `NotImplemented`, with or without
        // injected facts.
        "browser" | "chat" | "desktop" | "gui" | "login" | "logout" | "setup" | "whatsapp"
        | "whatsapp-cloud" => Ok(cmd_status_only(command, args)),
        other if is_catalogued(other) => Ok(CommandOutcome::not_implemented(other)),
        other => Err(CliError::UnknownCommand(other.to_string())),
    }
}

/// True when `name` is a mirrored top-level subcommand or slash-command name.
/// Aliases are not catalog names; use [`resolve_slash`] for alias-aware lookup.
pub fn is_catalogued(command: &str) -> bool {
    let cat = catalog();
    cat.subcommands.iter().any(|c| c == command) || cat.command_names.iter().any(|c| c == command)
}

/// Read-only slash commands served from injected facts in their bare `/name`
/// form. Each maps to a `slash:<name>` key in `CliContext::injected_facts`.
/// Every other entry in the mirrored 105-command registry is status-only.
const SLASH_FACT_COMMANDS: &[&str] = &[
    "bundles",
    "commands",
    "config",
    "context",
    "debug",
    "help",
    "insights",
    "memory",
    "model",
    "platforms",
    "plugins",
    "profile",
    "sessions",
    "skills",
    "status",
    "toolsets",
    "tools",
    "usage",
    "version",
    "whoami",
];

/// The injected-facts key for a read-only slash command, namespaced so a slash
/// projection is never confused with a top-level command's facts.
fn slash_facts_key(canonical: &str) -> Option<String> {
    SLASH_FACT_COMMANDS
        .contains(&canonical)
        .then(|| format!("slash:{canonical}"))
}

/// Caller-supplied lines for a read-only slash command's bare invocation. An
/// extra argument or a missing facts key yields `None`, which the caller turns
/// into an honest status-only outcome — never an invented report.
fn slash_fact_lines<'a>(
    args: &[String],
    canonical: &str,
    ctx: &'a CliContext,
) -> Option<&'a [String]> {
    if args.len() != 1 {
        return None;
    }
    let key = slash_facts_key(canonical)?;
    ctx.injected_facts
        .as_ref()
        .and_then(|facts| facts.get(&key))
        .map(Vec::as_slice)
}

/// Serve one catalogued slash command. The Rust backend has no REPL, so only a
/// curated read-only subset is served, and only from caller-supplied facts in
/// the bare `/name` form. Every other invocation is `NotImplemented` with no
/// output; a missing or unresolvable name is a typed error.
fn cmd_slash(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    let Some(name) = args.first() else {
        return Err(CliError::MissingArgument {
            command: "slash".to_string(),
            expected: "<command> [args...]".to_string(),
        });
    };
    let Some(command) = resolve_slash(name) else {
        return Err(CliError::UnknownCommand(name.clone()));
    };
    let label = subcommand_label("slash", args);
    match slash_fact_lines(args, &command.name, ctx) {
        Some(lines) => Ok(CommandOutcome::served(&label, lines.to_vec())),
        None => Ok(CommandOutcome::not_implemented(&label)),
    }
}

fn cmd_version(ctx: &CliContext) -> CommandOutcome {
    CommandOutcome::served(
        "version",
        vec![
            format!("hermes-backend {}", env!("CARGO_PKG_VERSION")),
            format!("home: {}", ctx.home.display()),
            format!("model: {}", ctx.model),
            format!("max turns: {}", ctx.max_turns),
            format!("tools: {}", ctx.tool_count),
        ],
    )
}

fn cmd_status(ctx: &CliContext) -> CommandOutcome {
    let profile = ctx.profile.as_deref().unwrap_or("default");
    CommandOutcome::served(
        "status",
        vec![
            format!("home: {}", ctx.home.display()),
            format!("profile: {profile}"),
            format!("model: {}", ctx.model),
            format!("tools: {}", ctx.tool_count),
        ],
    )
}

fn cmd_tools(ctx: &CliContext) -> CommandOutcome {
    // Restore the prior native behaviour: one `name` line plus an indented
    // `description` line for every registered tool. The data is supplied by
    // the caller from the real registry — nothing is invented here.
    if ctx.tool_specs.is_empty() {
        return CommandOutcome::served("tools", vec![format!("tools: {}", ctx.tool_count)]);
    }
    let mut lines = Vec::with_capacity(ctx.tool_specs.len() * 2);
    for (name, description) in &ctx.tool_specs {
        lines.push(name.clone());
        lines.push(format!("  {description}"));
    }
    CommandOutcome::served("tools", lines)
}

fn cmd_sessions(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    // Bare `sessions` lists by default; `sessions list` is the explicit
    // read-only form. Every other variant stays unimplemented.
    if !(args.is_empty() || (args.len() == 1 && args[0] == "list")) {
        return Ok(CommandOutcome::not_implemented(&subcommand_label(
            "sessions", args,
        )));
    }
    let dir = sessions_dir(ctx);
    let mut ids = Vec::new();
    match fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        ids.push(stem.to_string());
                    }
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    ids.sort_unstable();
    Ok(CommandOutcome::served("sessions", ids))
}

fn sessions_dir(ctx: &CliContext) -> PathBuf {
    match &ctx.profile {
        Some(profile) => ctx.home.join("profiles").join(profile).join("sessions"),
        None => ctx.home.join("sessions"),
    }
}

fn cmd_model(args: &[String], ctx: &CliContext) -> CommandOutcome {
    let mut lines = Vec::new();
    if let Some(requested) = args.first() {
        lines.push(format!("requested: {requested}"));
    }
    lines.push(format!("model: {}", ctx.model));
    // No model-metadata catalog is mirrored yet, so the name cannot be
    // validated here. Say so plainly instead of pretending it was checked.
    lines.push(
        "catalog: unavailable (no mirrored model metadata catalog; name not validated)".to_string(),
    );
    CommandOutcome::served("model", lines)
}

fn cmd_doctor(ctx: &CliContext) -> CommandOutcome {
    let mut lines = Vec::new();

    // Check 1: the explicitly injected config path is readable. `None` is a
    // skipped check, never a fabricated "ok".
    match &ctx.config_path {
        Some(path) => match fs::read_to_string(path) {
            Ok(_) => lines.push(format!("config: readable ({})", path.display())),
            Err(err) => lines.push(format!("config: unreadable ({}) - {err}", path.display())),
        },
        None => lines.push("config: no path injected (skipped)".to_string()),
    }

    // Check 2: the profile's sessions directory can actually be created.
    let dir = sessions_dir(ctx);
    match fs::create_dir_all(&dir) {
        Ok(()) => lines.push(format!("sessions: creatable ({})", dir.display())),
        Err(err) => lines.push(format!(
            "sessions: not creatable ({}) - {err}",
            dir.display()
        )),
    }

    // Check 3: the native registry size (no network / credential checks).
    lines.push(format!("tools: {}", ctx.tool_count));

    CommandOutcome::served("doctor", lines)
}

fn cmd_help() -> CommandOutcome {
    let cat = catalog();
    let mut lines = Vec::with_capacity(cat.subcommands.len() + 2);
    lines.push(format!("commands: {}", cat.subcommands.len()));
    lines.extend(cat.subcommands.iter().map(|name| format!("  {name}")));
    lines.push(
        "served natively: version, status, tools, sessions, config get, config set, \
         config unset, model, doctor, help, logs, plugins list, usage, insights, \
         prompt-size, completion, verify, checkpoints list, profile list, \
         monitoring status, memory-graph stats, lsp status, egress status, security status, \
         auth status, backup list, bundles list, hooks list, skin list, vault list, \
         webhook list, pairing list, connectors list, cron list, mcp list, worktree list, \
         curator status, memory pending, journey list, debug, acp --check, approvals suggest, dump, \
          fallback list, project list, skills list, gateway status, proxy status, \
          computer-use status, moa list, dashboard --status, update --check, \
          uninstall --gui-summary, migrate xai, codex-runtime migrate --dry-run, \
          kanban list, learning list, peer list, pets list, portal info, slack manifest, \
          verify --detect-only, checkpoints status, acp --version, profile show, \
          sessions list, serve --status, send --list, \
          secrets bitwarden/onepassword status"
            .to_string(),
    );
    CommandOutcome::served("help", lines)
}

fn cmd_config(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    let Some((sub, rest)) = args.split_first() else {
        return Ok(CommandOutcome::not_implemented("config"));
    };
    match sub.as_str() {
        "get" => {
            let [key] = rest else {
                return Err(CliError::MissingArgument {
                    command: "config get".to_string(),
                    expected: "<key>".to_string(),
                });
            };
            let Some(kind) = mirrored_key_type(key) else {
                return Err(CliError::UnknownConfigKey(key.clone()));
            };
            Ok(CommandOutcome::served(
                "config",
                vec![format!("{key} = <not set> (mirrored type: {kind})")],
            ))
        }
        "set" => {
            let [key, value] = rest else {
                return Err(CliError::MissingArgument {
                    command: "config set".to_string(),
                    expected: "<key> <value>".to_string(),
                });
            };
            require_known_key(key)?;
            let path = ctx.config_path.as_ref().ok_or(CliError::NoConfigPath)?;
            config_write(path, key, value)?;
            Ok(CommandOutcome::served(
                "config",
                vec![format!("set {key} = {value} in {}", path.display())],
            ))
        }
        "unset" => {
            let [key] = rest else {
                return Err(CliError::MissingArgument {
                    command: "config unset".to_string(),
                    expected: "<key>".to_string(),
                });
            };
            require_known_key(key)?;
            let path = ctx.config_path.as_ref().ok_or(CliError::NoConfigPath)?;
            let removed = config_remove(path, key)?;
            let status = if removed { "removed" } else { "not set" };
            Ok(CommandOutcome::served(
                "config",
                vec![format!("unset {key}: {status} in {}", path.display())],
            ))
        }
        other => Ok(CommandOutcome::not_implemented(&format!("config {other}"))),
    }
}

fn mirrored_key_type(key: &str) -> Option<&'static str> {
    catalog()
        .config_keys
        .iter()
        .find(|(path, _)| path == key)
        .map(|(_, kind)| kind.as_str())
}

fn require_known_key(key: &str) -> Result<()> {
    if mirrored_key_type(key).is_some() {
        Ok(())
    } else {
        Err(CliError::UnknownConfigKey(key.to_string()))
    }
}

/// Read a config file as lines. A missing file is an empty store; any other
/// I/O failure is surfaced as a typed error rather than silently ignored.
fn read_config_lines(path: &Path) -> Result<Vec<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text.lines().map(str::to_string).collect()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err.into()),
    }
}

/// Set a dotted key in the injected config file. The native injected store
/// uses one `key: value` pair per line (comments and blank lines preserved);
/// a duplicated key is updated in place, otherwise the line is appended.
fn config_write(path: &Path, key: &str, value: &str) -> Result<()> {
    let mut lines = read_config_lines(path)?;
    let mut found = false;
    for line in &mut lines {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed
            .split_once(':')
            .is_some_and(|(k, _)| k.trim() == key)
        {
            *line = format!("{key}: {value}");
            found = true;
            break;
        }
    }
    if !found {
        lines.push(format!("{key}: {value}"));
    }
    write_config_lines(path, &lines)
}

/// Remove a dotted key from the injected config file. Returns whether a line
/// was actually removed.
fn config_remove(path: &Path, key: &str) -> Result<bool> {
    let lines = read_config_lines(path)?;
    let mut kept = Vec::with_capacity(lines.len());
    let mut removed = false;
    for line in lines {
        let trimmed = line.trim_start();
        let is_target = !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && trimmed
                .split_once(':')
                .is_some_and(|(k, _)| k.trim() == key);
        if is_target {
            removed = true;
        } else {
            kept.push(line);
        }
    }
    if removed {
        write_config_lines(path, &kept)?;
    }
    Ok(removed)
}

fn write_config_lines(path: &Path, lines: &[String]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    fs::write(path, text)?;
    Ok(())
}

/// Log files are read only from the explicitly injected home. Never derive a
/// location from the process environment or the real user's home.
fn logs_dir(ctx: &CliContext) -> PathBuf {
    ctx.home.join("logs")
}

fn cmd_logs(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    let dir = logs_dir(ctx);
    let Some(name) = args.first() else {
        let mut listed = Vec::new();
        match fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("log") {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or_default()
                            .to_string();
                        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or_default();
                        listed.push((name, size));
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        listed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let lines = listed
            .into_iter()
            .map(|(name, size)| format!("{name}  {size}"))
            .collect();
        return Ok(CommandOutcome::served("logs", lines));
    };

    // Only a bare file name is accepted: a caller must never escape the
    // injected home's log directory via separators or `..`.
    if name.contains('/') || name.contains('\\') || name == ".." || name == "." {
        return Err(CliError::InvalidLogName(name.clone()));
    }
    let path = dir.join(name);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(CliError::LogNotFound(name.clone()));
        }
        Err(err) => return Err(err.into()),
    };
    Ok(CommandOutcome::served(
        "logs",
        text.lines().map(str::to_string).collect(),
    ))
}

fn cmd_plugins(args: &[String]) -> Result<CommandOutcome> {
    let Some((sub, rest)) = args.split_first() else {
        return Ok(CommandOutcome::not_implemented("plugins"));
    };
    if sub != "list" {
        return Ok(CommandOutcome::not_implemented(&format!("plugins {sub}")));
    }
    if !rest.is_empty() && !(rest.len() == 1 && rest[0] == "--plain") {
        // The rich TTY table and the JSON dump (which also includes user
        // plugins discovered from the real home) are not reproduced here.
        return Ok(CommandOutcome::not_implemented(
            "plugins list --json/--rich",
        ));
    }
    let cat = catalog();
    let mut lines = Vec::with_capacity(cat.plugins.len());
    for (name, status, version, source) in &cat.plugins {
        lines.push(format!("{status:<13}{source:<9}{version:<9}{name}"));
    }
    Ok(CommandOutcome::served("plugins", lines))
}

fn cmd_usage(ctx: &CliContext) -> Result<CommandOutcome> {
    let facts = ctx.usage_facts.as_ref().ok_or(CliError::NoUsageFacts)?;
    let lines = facts
        .iter()
        .map(|(label, value)| format!("{label}: {value}"))
        .collect();
    Ok(CommandOutcome::served("usage", lines))
}

fn cmd_insights(ctx: &CliContext) -> Result<CommandOutcome> {
    let facts = ctx
        .insights_facts
        .as_ref()
        .ok_or(CliError::NoInsightsFacts)?;
    Ok(CommandOutcome::served("insights", facts.clone()))
}

fn cmd_prompt_size(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    // The native calculation only models the default CLI platform. The Python
    // `--platform`/`--json` variants need data we do not mirror, so refuse them
    // honestly instead of silently ignoring the flags.
    if !args.is_empty() {
        return Ok(CommandOutcome::not_implemented(&subcommand_label(
            "prompt-size",
            args,
        )));
    }
    let names: usize = ctx.tool_specs.iter().map(|(name, _)| name.len()).sum();
    let descriptions: usize = ctx.tool_specs.iter().map(|(_, desc)| desc.len()).sum();
    Ok(CommandOutcome::served(
        "prompt-size",
        vec![
            format!("tools: {}", ctx.tool_specs.len()),
            format!("tool names bytes: {names}"),
            format!("tool descriptions bytes: {descriptions}"),
            format!("tool schema bytes: {}", names + descriptions),
            "scope: tool schemas only (system prompt is not available to the dispatcher)"
                .to_string(),
        ],
    ))
}

fn cmd_completion(args: &[String]) -> Result<CommandOutcome> {
    let shell = args.first().map(String::as_str).unwrap_or("bash");
    let commands = &catalog().subcommands;
    let lines =
        match shell {
            "bash" => vec![
                "# native hermes completion (bash)".to_string(),
                format!("_hermes_commands=\"{}\"", commands.join(" ")),
                "complete -W \"$_hermes_commands\" hermes".to_string(),
            ],
            "zsh" => vec![
                "#compdef hermes".to_string(),
                format!("_hermes_commands=({})", commands.join(" ")),
                "_arguments '1: :($_hermes_commands)'".to_string(),
            ],
            "fish" => {
                let mut lines = vec!["complete -c hermes -f".to_string()];
                lines.extend(commands.iter().map(|name| {
                    format!("complete -c hermes -n '__fish_use_subcommand' -a '{name}'")
                }));
                lines
            }
            other => return Err(CliError::UnsupportedShell(other.to_string())),
        };
    Ok(CommandOutcome::served("completion", lines))
}

/// Caller-supplied lines for a command whose state cannot be observed from the
/// injected home. Refuse with a typed error rather than invent runtime data.
fn injected_lines<'a>(ctx: &'a CliContext, key: &str) -> Result<&'a [String]> {
    ctx.injected_facts
        .as_ref()
        .and_then(|facts| facts.get(key))
        .map(|lines| lines.as_slice())
        .ok_or_else(|| CliError::NoFacts(key.to_string()))
}

fn cmd_fact(key: &str, ctx: &CliContext) -> Result<CommandOutcome> {
    Ok(CommandOutcome::served(
        key,
        injected_lines(ctx, key)?.to_vec(),
    ))
}

/// A status/list command where exactly one subcommand is served and its data
/// must be injected. Any other (or missing) subcommand is `NotImplemented`, so
/// an unserved variant never produces fabricated output.
fn cmd_sub_fact(
    command: &str,
    served_sub: &str,
    args: &[String],
    ctx: &CliContext,
) -> Result<CommandOutcome> {
    if args.len() == 1 && args[0] == served_sub {
        return cmd_fact(command, ctx);
    }
    Ok(CommandOutcome::not_implemented(&subcommand_label(
        command, args,
    )))
}

/// Bare `verify` and the read-only `verify --detect-only` render injected
/// facts. The phase-running variants (which build and start the project) stay
/// unimplemented.
fn cmd_verify(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    if args.is_empty() || (args.len() == 1 && args[0] == "--detect-only") {
        return cmd_fact("verify", ctx);
    }
    Ok(CommandOutcome::not_implemented(&subcommand_label(
        "verify", args,
    )))
}

/// Both `acp --check` and `acp --version` are read-only probes. Any setup flag
/// or subcommand stays unimplemented.
fn cmd_acp(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    cmd_any_sub_fact("acp", &["--check", "--version"], args, ctx)
}

/// A command that serves several distinct read-only invocations, all backed by
/// the same injected-facts key. Any other invocation is `NotImplemented`.
fn cmd_any_sub_fact(
    command: &str,
    served_subs: &[&str],
    args: &[String],
    ctx: &CliContext,
) -> Result<CommandOutcome> {
    if args.len() == 1 && served_subs.iter().any(|sub| args[0] == *sub) {
        return cmd_fact(command, ctx);
    }
    Ok(CommandOutcome::not_implemented(&subcommand_label(
        command, args,
    )))
}

/// Only the read-only `status` of the two external secret sources is served.
/// Every setup / enable / write variant stays `NotImplemented`, so no secret
/// source is ever configured from the dispatcher.
fn cmd_secrets(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    let served = matches!(
        args,
        [backend, status]
            if status.as_str() == "status"
                && matches!(
                    backend.as_str(),
                    "bitwarden" | "bw" | "onepassword" | "op" | "1password"
                )
    );
    if served {
        return cmd_fact("secrets", ctx);
    }
    Ok(CommandOutcome::not_implemented(&subcommand_label(
        "secrets", args,
    )))
}

/// Only the read-only `codex-runtime migrate --dry-run` is served: it reports
/// the projected config without touching `config.toml`. The write-bearing
/// `migrate` variant stays `NotImplemented`, so no config is ever modified.
fn cmd_codex_runtime(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    if args.len() == 2 && args[0] == "migrate" && args[1] == "--dry-run" {
        return cmd_fact("codex-runtime", ctx);
    }
    Ok(CommandOutcome::not_implemented(&subcommand_label(
        "codex-runtime",
        args,
    )))
}

/// A bare command with no subcommand whose data must be injected. Any argument
/// makes it `NotImplemented`, so an unserved variant never fabricates output.
fn cmd_bare_fact(command: &str, args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    if args.is_empty() {
        return cmd_fact(command, ctx);
    }
    Ok(CommandOutcome::not_implemented(&subcommand_label(
        command, args,
    )))
}

/// A catalogued command whose real invocation is live-only: an auth flow, a
/// browser/chat/console REPL, a GUI build/launch, interactive setup or messaging
/// pairing. The native dispatcher exposes only its status — it never performs
/// the action, so every invocation is `NotImplemented` with no output. Injected
/// facts are deliberately ignored: rendering them here would claim a run that
/// never happened.
fn cmd_status_only(command: &str, args: &[String]) -> CommandOutcome {
    CommandOutcome::not_implemented(&subcommand_label(command, args))
}

fn subcommand_label(command: &str, args: &[String]) -> String {
    match args.first() {
        Some(sub) => format!("{command} {sub}"),
        None => command.to_string(),
    }
}

/// Immediate, non-hidden entry names under an injected directory. A missing
/// directory is an empty listing; other I/O failures surface as typed errors.
fn list_dir_names(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    match fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let file_name = entry?.file_name();
                if let Some(name) = file_name.to_str() {
                    if !name.starts_with('.') {
                        names.push(name.to_string());
                    }
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    Ok(names)
}

fn checkpoints_dir(ctx: &CliContext) -> PathBuf {
    match &ctx.profile {
        Some(profile) => ctx.home.join("profiles").join(profile).join("checkpoints"),
        None => ctx.home.join("checkpoints"),
    }
}

fn cmd_checkpoints(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    // Bare `checkpoints` lists by default; `checkpoints list` and the
    // `checkpoints status` alias are the explicit read-only forms.
    if !(args.is_empty() || (args.len() == 1 && (args[0] == "list" || args[0] == "status"))) {
        return Ok(CommandOutcome::not_implemented(&subcommand_label(
            "checkpoints",
            args,
        )));
    }
    let mut names = list_dir_names(&checkpoints_dir(ctx))?;
    names.sort_unstable();
    Ok(CommandOutcome::served("checkpoints", names))
}

/// A profile directory is "live" (enumerable) only when it carries an identity
/// marker — mirrors `hermes_constants.named_profile_has_identity`.
const PROFILE_IDENTITY_MARKERS: &[&str] = &[
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];

fn is_live_profile(dir: &Path) -> bool {
    PROFILE_IDENTITY_MARKERS
        .iter()
        .any(|m| dir.join(m).exists())
}

fn cmd_profile(args: &[String], ctx: &CliContext) -> Result<CommandOutcome> {
    // `profile show`/`profile info` need details that are not derivable from
    // the injected home, so they render only caller-supplied facts.
    if args.len() == 1 && (args[0] == "show" || args[0] == "info") {
        return cmd_fact("profile", ctx);
    }
    if !(args.len() == 1 && args[0] == "list") {
        return Ok(CommandOutcome::not_implemented(&subcommand_label(
            "profile", args,
        )));
    }
    let dir = ctx.home.join("profiles");
    let mut names = Vec::new();
    match fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(name) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
                else {
                    continue;
                };
                if !name.starts_with('.') && is_live_profile(&path) {
                    names.push(name);
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    names.sort_unstable();
    let active = ctx.profile.as_deref();
    let lines = names
        .into_iter()
        .map(|name| {
            if active == Some(name.as_str()) {
                format!("{name} (active)")
            } else {
                name
            }
        })
        .collect();
    Ok(CommandOutcome::served("profile", lines))
}
