//! Native Hermes backend CLI.
//!
//!   hermes_backend version
//!   hermes_backend tools
//!   hermes_backend sessions
//!   hermes_backend model
//!   hermes_backend doctor
//!   hermes_backend config get <key>
//!   hermes_backend --config-path <file> config set <key> <value>
//!   hermes_backend --config-path <file> config unset <key>
//!   hermes_backend logs [<log-file>]
//!   hermes_backend plugins list [--plain]
//!   hermes_backend usage
//!   hermes_backend insights
//!   hermes_backend prompt-size
//!   hermes_backend completion [bash|zsh|fish]
//!   hermes_backend verify
//!   hermes_backend checkpoints list
//!   hermes_backend profile list
//!   hermes_backend monitoring status
//!   hermes_backend memory-graph stats
//!   hermes_backend lsp status
//!   hermes_backend egress status
//!   hermes_backend security status
//!   hermes_backend auth status
//!   hermes_backend backup list
//!   hermes_backend bundles list
//!   hermes_backend hooks list
//!   hermes_backend skin list
//!   hermes_backend vault list
//!   hermes_backend webhook list
//!   hermes_backend pairing list
//!   hermes_backend connectors list
//!   hermes_backend cron list
//!   hermes_backend mcp list
//!   hermes_backend worktree list
//!   hermes_backend curator status
//!   hermes_backend memory pending
//!   hermes_backend journey list
//!   hermes_backend debug
//!   hermes_backend acp --check
//!   hermes_backend approvals suggest
//!   hermes_backend dump
//!   hermes_backend fallback list
//!   hermes_backend project list
//!   hermes_backend skills list
//!   hermes_backend gateway status
//!   hermes_backend proxy status
//!   hermes_backend computer-use status
//!   hermes_backend moa list
//!   hermes_backend dashboard --status
//!   hermes_backend update --check
//!   hermes_backend uninstall --gui-summary
//!   hermes_backend migrate xai
//!   hermes_backend codex-runtime migrate --dry-run
//!   hermes_backend kanban list
//!   hermes_backend learning list
//!   hermes_backend peer list
//!   hermes_backend pets list
//!   hermes_backend portal info
//!   hermes_backend slack manifest
//!   hermes_backend serve --status
//!   hermes_backend serve-platforms [--profile <id>]
//!   hermes_backend serve-control --port 8792
//!   hermes_backend send --list
//!   hermes_backend secrets bitwarden|onepassword status
//!   hermes_backend verify --detect-only
//!   hermes_backend checkpoints status
//!   hermes_backend acp --version
//!   hermes_backend profile show
//!   hermes_backend sessions list
//!   hermes_backend slash <command> [args...]
//!   hermes_backend help
//!   hermes_backend run --prompt "hello"
//!
//! The remaining catalogued commands are dispatcher-level surfaces only.
//! `clipboard image`, `console`, `import`, `pause` and `resume` render injected
//! facts for a read-only projection; `browser`, `chat`, `desktop`, `gui`,
//! `login`, `logout`, `setup`, `whatsapp` and `whatsapp-cloud` are status-only
//! (`NotImplemented`, no output, no side effects). They carry no clap flags
//! because this binary never performs their live actions.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

// Monotonic-enough ms wall stamp for injected host facts. Every capability shell rejects
// backwards movement, so all bindings built for one boot share this single read.
fn host_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

// Plain-u64 reading of the shared formatter for injected facts that need a clock.
// The stamp carries a `T` separator, so only digits are kept before parsing; a
// malformed stamp fails closed to 0 and never panics. No environment is read.
fn host_stamp_ms() -> u64 {
    hermes_backend::time::now_millis_stamp()
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .parse::<u64>()
        .unwrap_or(0)
}

// Resolve a named profile's home from the injected launch root. Unknown/empty stays at the
// root so the binding remains fail-closed rather than inventing a path.
fn config_root_for_profile(root: &Path, profile: &str) -> PathBuf {
    if profile.is_empty() || profile == "default" {
        return root.to_path_buf();
    }
    root.join("profiles").join(profile)
}

use clap::{Parser, Subcommand};
use tracing::Level;

use hermes_backend::cli::{self, CliContext};
use hermes_backend::llm::{system_prompt, user_message};
use hermes_backend::{
    Config, LlmClient, Message, Registry, Result, SessionStore, ToolContext, final_answer,
    new_session_id, run_turn, valid_session_id,
};

/// Print a served outcome; a `NotImplemented` outcome is reported, never faked.
fn emit(outcome: cli::CommandOutcome) {
    if outcome.is_not_implemented() {
        eprintln!("not implemented: {}", outcome.command);
        return;
    }
    for line in outcome.lines {
        println!("{line}");
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "hermes-backend",
    version,
    about = "Rust backend core for Hermes Agent",
    // The `Help` variant below is our own dispatcher command; clap's implicit
    // `help` subcommand would collide with it and panic on every invocation.
    disable_help_subcommand = true
)]
struct Cli {
    /// Explicit config file for native config writes. Never derived from the
    /// home directory; without it `config set`/`unset` refuse to run.
    #[arg(long, global = true)]
    config_path: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show build and configuration information.
    Version,
    /// List registered native tools with their descriptions.
    Tools,
    /// List persisted sessions.
    Sessions {
        #[command(subcommand)]
        action: Option<SessionsAction>,
    },
    /// Show the configured model (no mirrored model catalog yet).
    Model,
    /// Report checks the native backend actually performs.
    Doctor,
    /// Read or change configuration. Writes need `--config-path`.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// List log files under the injected home, or print one log file.
    Logs {
        /// Bare file name inside the home's `logs` directory.
        name: Option<String>,
    },
    /// Inspect the bundled plugin catalog.
    Plugins {
        #[command(subcommand)]
        action: PluginAction,
    },
    /// Show caller-supplied usage facts (no data is invented).
    Usage,
    /// Show caller-supplied insight lines (no data is invented).
    Insights,
    /// Report the tool-schema byte breakdown (pure calculation).
    PromptSize,
    /// Generate a shell completion script from the mirrored CLI catalog.
    Completion {
        #[arg(default_value = "bash")]
        shell: String,
    },
    /// Render caller-supplied verification facts (no data is invented).
    Verify {
        /// Only detect and print the project's run recipe; run nothing.
        #[arg(long)]
        detect_only: bool,
    },
    /// List persisted checkpoints under the injected home.
    Checkpoints {
        #[command(subcommand)]
        action: CheckpointAction,
    },
    /// List live profiles under the injected home, or show one from injected facts.
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Render caller-supplied monitoring status facts (no data is invented).
    Monitoring {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied memory-graph stats facts (no data is invented).
    MemoryGraph {
        #[command(subcommand)]
        action: StatsAction,
    },
    /// Render caller-supplied LSP status facts (no data is invented).
    Lsp {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied egress status facts (no data is invented).
    Egress {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied security status facts (no data is invented).
    Security {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied auth status facts (no data is invented).
    Auth {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied backup listing facts (no data is invented).
    Backup {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied skill bundle listing facts (no data is invented).
    Bundles {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied hook listing facts (no data is invented).
    Hooks {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied skin listing facts (no data is invented).
    Skin {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied vault listing facts (no data is invented).
    Vault {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied webhook listing facts (no data is invented).
    Webhook {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied pairing listing facts (no data is invented).
    Pairing {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied connector listing facts (no data is invented).
    Connectors {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied cron listing facts (no data is invented).
    Cron {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied MCP server listing facts (no data is invented).
    Mcp {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied worktree listing facts (no data is invented).
    Worktree {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied curator status facts (no data is invented).
    Curator {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied pending memory write facts (no data is invented).
    Memory {
        #[command(subcommand)]
        action: PendingAction,
    },
    /// Render caller-supplied journey listing facts (no data is invented).
    Journey {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied debug report facts (no data is invented).
    Debug,
    /// Render caller-supplied ACP dependency-check facts (read-only).
    Acp {
        /// Verify ACP dependencies and adapter imports, then exit.
        #[arg(long)]
        check: bool,
        /// Print the ACP protocol version and exit (read-only).
        #[arg(long)]
        version: bool,
    },
    /// Render caller-supplied approval-suggestion facts (read-only; no writes).
    Approvals {
        #[command(subcommand)]
        action: SuggestAction,
    },
    /// Render caller-supplied setup-summary facts (read-only).
    Dump,
    /// Render caller-supplied fallback-chain listing facts (read-only).
    Fallback {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied project listing facts (read-only).
    Project {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied installed-skills listing facts (read-only).
    Skills {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied gateway status facts (read-only).
    Gateway {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Run the Phase-1 Rust gateway listener on /api/ws (read-only boot methods).
    ServeGateway {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8792)]
        port: u16,
        #[arg(long)]
        ticket_required: bool,
    },
    /// Opt-in bootstrap of the live platform clients. Admits no platform by
    /// default: this CLI has no scoped secret seam, so no token provider is
    /// fabricated and ingress wiring stays with the parent host.
    ServePlatforms {
        /// Bound profile used to stamp an adapter; defaults to `default`.
        #[arg(long)]
        profile: Option<String>,
    },
    /// Run the live control socket and print its discovery descriptor as JSON.
    /// All advertised facts come from these flags plus the injected config home.
    ServeControl {
        /// Advertised HTTP origin host; never used to derive the home directory.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Bind/advertised port. Zero is refused so discovery cannot be bogus.
        #[arg(long, default_value_t = 8792)]
        port: u16,
        /// Explicit profile id; defaults to the launch profile.
        #[arg(long)]
        profile: Option<String>,
        /// Instance id advertised to attaching clients.
        #[arg(long)]
        instance: Option<String>,
        /// Full WS endpoint URL; derived from host/port when omitted.
        #[arg(long)]
        endpoint: Option<String>,
    },
    /// Render a gateway-transport serve plan from injected facts (read-only).
    GatewayTransport {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long)]
        ticket_required: bool,
    },
    /// Render caller-supplied proxy status facts (read-only).
    Proxy {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied Computer Use driver status facts (read-only).
    ComputerUse {
        #[command(subcommand)]
        action: StatusAction,
    },
    /// Render caller-supplied MoA model-slot listing facts (read-only).
    Moa {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied dashboard process status facts (read-only).
    Dashboard {
        /// Report running dashboard/web-server processes and exit.
        #[arg(long)]
        status: bool,
    },
    /// Render caller-supplied update-availability facts (read-only).
    Update {
        /// Check whether an update is available without installing anything.
        #[arg(long)]
        check: bool,
    },
    /// Render caller-supplied uninstall artifact-summary facts (read-only).
    Uninstall {
        /// Print a JSON summary of installed GUI/agent artifacts and exit.
        #[arg(long)]
        gui_summary: bool,
    },
    /// Render caller-supplied xAI model migration scan facts (read-only).
    Migrate {
        #[command(subcommand)]
        action: MigrateAction,
    },
    /// Render caller-supplied codex-runtime dry-run migration facts (read-only).
    CodexRuntime {
        #[command(subcommand)]
        action: CodexRuntimeAction,
    },
    /// Render caller-supplied kanban task listing facts (read-only).
    Kanban {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied learning-journey listing facts (read-only).
    Learning {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied peer listing facts (read-only).
    Peer {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied pets gallery listing facts (read-only).
    Pets {
        #[command(subcommand)]
        action: ListAction,
    },
    /// Render caller-supplied Portal info facts (read-only).
    Portal {
        #[command(subcommand)]
        action: InfoAction,
    },
    /// Render caller-supplied Slack manifest facts (read-only; no --write).
    Slack {
        #[command(subcommand)]
        action: ManifestAction,
    },
    /// Render caller-supplied web-server process status facts (read-only).
    Serve {
        /// List running Hermes web server processes and exit.
        #[arg(long)]
        status: bool,
    },
    /// Render caller-supplied messaging target listing facts (read-only).
    Send {
        /// List available send targets instead of sending a message.
        #[arg(short, long)]
        list: bool,
    },
    /// Render caller-supplied secret-source status facts (read-only).
    Secrets {
        #[command(subcommand)]
        action: SecretsAction,
    },
    /// Describe a mirrored slash command (contract only; never executed —
    /// the Rust backend has no REPL).
    Slash {
        /// Canonical slash command name or alias (leading slash optional).
        command: String,
        /// Optional arguments (forwarded for the contract label only).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List native commands and the ones served by this backend.
    Help,
    /// Run one user turn through the agent loop.
    Run {
        #[arg(short, long)]
        prompt: String,
        /// Optional session id (auto-generated when omitted).
        #[arg(long)]
        session: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Read a mirrored config key (read-only).
    Get { key: String },
    /// Set a mirrored config key in the injected config file.
    Set { key: String, value: String },
    /// Remove a mirrored config key from the injected config file.
    Unset { key: String },
}

#[derive(Debug, Subcommand)]
enum PluginAction {
    /// List bundled plugins in the native machine-readable plain format.
    List {
        /// Explicitly request the plain format (the backend's machine output).
        #[arg(long)]
        plain: bool,
    },
}

/// The only listing subcommand the native backend serves for checkpoints and
/// profiles. Restore/create/prune variants stay unimplemented.
#[derive(Debug, Subcommand)]
enum ListAction {
    /// List the available entries.
    List,
}

/// The only subcommand the native backend serves for status-style commands.
#[derive(Debug, Subcommand)]
enum StatusAction {
    /// Show caller-supplied status facts.
    Status,
}

/// The only subcommand the native backend serves for the memory graph.
#[derive(Debug, Subcommand)]
enum StatsAction {
    /// Show caller-supplied statistics facts.
    Stats,
}

/// The only subcommand the native backend serves for pending memory writes.
#[derive(Debug, Subcommand)]
enum PendingAction {
    /// Show caller-supplied pending memory write facts.
    Pending,
}

/// The only read-only subcommand the native backend serves for approvals.
#[derive(Debug, Subcommand)]
enum SuggestAction {
    /// Propose command allowlist entries from past approvals (no writes).
    Suggest,
}

/// The only migration target the native backend serves. Its real-CLI default
/// is a dry-run scan; the write-bearing `--apply` variant stays unimplemented.
#[derive(Debug, Subcommand)]
enum MigrateAction {
    /// Report caller-supplied xAI model migration facts (no config writes).
    Xai,
}

/// Only the read-only dry-run migration report is served. Without `--dry-run`
/// the real CLI writes `config.toml`, so that variant is forwarded to the
/// dispatcher as `NotImplemented` and never touches a config file.
#[derive(Debug, Subcommand)]
enum CodexRuntimeAction {
    /// Regenerate the hermes-managed block; only `--dry-run` is served.
    Migrate {
        /// Report what would be written without touching config.toml.
        #[arg(long)]
        dry_run: bool,
    },
}

/// The only subcommand served for `portal`. `login`, `open` and the default
/// setup flow are not read-only, so they stay unimplemented.
#[derive(Debug, Subcommand)]
enum InfoAction {
    /// Show caller-supplied Portal auth and Tool Gateway routing facts.
    Info,
}

/// The only subcommand served for `slack`. The `--write` flag of the real CLI
/// writes a manifest file; only the plain stdout variant renders injected facts.
#[derive(Debug, Subcommand)]
enum ManifestAction {
    /// Show caller-supplied Slack app manifest facts (no file is written).
    Manifest,
}

/// The only read-only `sessions` variant; the bare invocation lists by default.
#[derive(Debug, Subcommand)]
enum SessionsAction {
    /// List recent sessions.
    List,
}

/// The read-only `checkpoints` variants. Restore/prune stay unimplemented.
#[derive(Debug, Subcommand)]
enum CheckpointAction {
    /// List checkpoints under the injected home.
    List,
    /// Alias for `list`.
    Status,
}

/// The read-only `profile` variants. Mutating variants stay unimplemented.
#[derive(Debug, Subcommand)]
enum ProfileAction {
    /// List live profiles under the injected home.
    List,
    /// Show one profile's details from injected facts.
    Show,
    /// Alias for `show`.
    Info,
}

/// The two external secret sources whose read-only `status` is served.
#[derive(Debug, Subcommand)]
enum SecretsAction {
    /// Bitwarden Secrets Manager integration.
    #[command(alias = "bw")]
    Bitwarden {
        #[command(subcommand)]
        action: SecretStatusAction,
    },
    /// 1Password (op:// references) integration.
    #[command(aliases = ["op", "1password"])]
    Onepassword {
        #[command(subcommand)]
        action: SecretStatusAction,
    },
}

/// The only read-only subcommand of each secret source. Setup/enable variants
/// stay unimplemented.
#[derive(Debug, Subcommand)]
enum SecretStatusAction {
    /// Show the source's config and validation status.
    Status,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(Level::INFO)
        .with_target(false)
        .init();

    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let parsed_cli = Cli::parse();
    let config = Config::from_env()?;
    let root = std::env::current_dir()?;
    // Boot the durable persistence guards through the host wire helper. `open`
    // only creates/verifies its private tables; no `claim_generation` probe is
    // attempted because that CAS mutates durable state and would change boot
    // behaviour. The handle stays unused until a host turn path binds it.
    let _persistence_guards = hermes_backend::wire_gateway_bindings::build_persistence_guards(
        config.home.join("guards.db"),
    );
    let context = ToolContext {
        allowed_root: root,
        home: config.home.clone(),
        read_max_chars: 100_000,
    };
    // One hub for the process: the CLI path has no viewer, so mutating commands fail closed; the
    // gateway path advertises capability and binds a session before each turn.
    let approval = hermes_backend::gateway_approval::ApprovalHub::new();
    let registry = Registry::builtin_with_sink(
        context.clone(),
        hermes_backend::native_exec::executor(context.allowed_root.clone(), approval.clone()),
    );
    let tool_specs: Vec<(String, String)> = registry
        .specs()
        .into_iter()
        .map(|spec| (spec.function.name, spec.function.description))
        .collect();
    let cli_ctx = CliContext {
        home: config.home.clone(),
        profile: config.profile.clone(),
        model: config.model.clone(),
        max_turns: config.max_turns,
        tool_count: tool_specs.len(),
        config_path: parsed_cli.config_path.clone(),
        tool_specs: tool_specs.clone(),
        usage_facts: None,
        insights_facts: None,
        injected_facts: None,
    };

    match parsed_cli.command {
        Command::Version => emit(cli::dispatch("version", &[], &cli_ctx)?),
        Command::Tools => emit(cli::dispatch("tools", &[], &cli_ctx)?),
        Command::Sessions { action } => {
            let args: Vec<String> = match action {
                Some(SessionsAction::List) => vec!["list".into()],
                None => Vec::new(),
            };
            emit(cli::dispatch("sessions", &args, &cli_ctx)?)
        }
        Command::Model => emit(cli::dispatch("model", &[], &cli_ctx)?),
        Command::Doctor => emit(cli::dispatch("doctor", &[], &cli_ctx)?),
        Command::Config { action } => match action {
            ConfigAction::Get { key } => emit(cli::dispatch(
                "config",
                &["get".to_string(), key],
                &cli_ctx,
            )?),
            ConfigAction::Set { key, value } => emit(cli::dispatch(
                "config",
                &["set".to_string(), key, value],
                &cli_ctx,
            )?),
            ConfigAction::Unset { key } => emit(cli::dispatch(
                "config",
                &["unset".to_string(), key],
                &cli_ctx,
            )?),
        },
        Command::Help => emit(cli::dispatch("help", &[], &cli_ctx)?),
        Command::Logs { name } => {
            let args: Vec<String> = name.into_iter().collect();
            emit(cli::dispatch("logs", &args, &cli_ctx)?)
        }
        Command::Plugins { action } => match action {
            PluginAction::List { plain } => {
                let mut args = vec!["list".to_string()];
                if plain {
                    args.push("--plain".to_string());
                }
                emit(cli::dispatch("plugins", &args, &cli_ctx)?)
            }
        },
        Command::Usage => emit(cli::dispatch("usage", &[], &cli_ctx)?),
        Command::Insights => emit(cli::dispatch("insights", &[], &cli_ctx)?),
        Command::PromptSize => emit(cli::dispatch("prompt-size", &[], &cli_ctx)?),
        Command::Completion { shell } => emit(cli::dispatch("completion", &[shell], &cli_ctx)?),
        Command::Verify { detect_only } => {
            let args: Vec<String> = if detect_only {
                vec!["--detect-only".into()]
            } else {
                Vec::new()
            };
            emit(cli::dispatch("verify", &args, &cli_ctx)?)
        }
        Command::Checkpoints { action } => {
            let sub = match action {
                CheckpointAction::List => "list",
                CheckpointAction::Status => "status",
            };
            emit(cli::dispatch("checkpoints", &[sub.into()], &cli_ctx)?)
        }
        Command::Profile { action } => {
            let sub = match action {
                ProfileAction::List => "list",
                ProfileAction::Show => "show",
                ProfileAction::Info => "info",
            };
            emit(cli::dispatch("profile", &[sub.into()], &cli_ctx)?)
        }
        Command::Monitoring { action } => match action {
            StatusAction::Status => {
                emit(cli::dispatch("monitoring", &["status".into()], &cli_ctx)?)
            }
        },
        Command::MemoryGraph { action } => match action {
            StatsAction::Stats => emit(cli::dispatch("memory-graph", &["stats".into()], &cli_ctx)?),
        },
        Command::Lsp { action } => match action {
            StatusAction::Status => emit(cli::dispatch("lsp", &["status".into()], &cli_ctx)?),
        },
        Command::Egress { action } => match action {
            StatusAction::Status => emit(cli::dispatch("egress", &["status".into()], &cli_ctx)?),
        },
        Command::Security { action } => match action {
            StatusAction::Status => emit(cli::dispatch("security", &["status".into()], &cli_ctx)?),
        },
        Command::Auth { action } => match action {
            StatusAction::Status => emit(cli::dispatch("auth", &["status".into()], &cli_ctx)?),
        },
        Command::Backup { action } => match action {
            ListAction::List => emit(cli::dispatch("backup", &["list".into()], &cli_ctx)?),
        },
        Command::Bundles { action } => match action {
            ListAction::List => emit(cli::dispatch("bundles", &["list".into()], &cli_ctx)?),
        },
        Command::Hooks { action } => match action {
            ListAction::List => emit(cli::dispatch("hooks", &["list".into()], &cli_ctx)?),
        },
        Command::Skin { action } => match action {
            ListAction::List => emit(cli::dispatch("skin", &["list".into()], &cli_ctx)?),
        },
        Command::Vault { action } => match action {
            ListAction::List => emit(cli::dispatch("vault", &["list".into()], &cli_ctx)?),
        },
        Command::Webhook { action } => match action {
            ListAction::List => emit(cli::dispatch("webhook", &["list".into()], &cli_ctx)?),
        },
        Command::Pairing { action } => match action {
            ListAction::List => emit(cli::dispatch("pairing", &["list".into()], &cli_ctx)?),
        },
        Command::Connectors { action } => match action {
            ListAction::List => emit(cli::dispatch("connectors", &["list".into()], &cli_ctx)?),
        },
        Command::Cron { action } => match action {
            ListAction::List => emit(cli::dispatch("cron", &["list".into()], &cli_ctx)?),
        },
        Command::Mcp { action } => match action {
            ListAction::List => emit(cli::dispatch("mcp", &["list".into()], &cli_ctx)?),
        },
        Command::Worktree { action } => match action {
            ListAction::List => emit(cli::dispatch("worktree", &["list".into()], &cli_ctx)?),
        },
        Command::Curator { action } => match action {
            StatusAction::Status => emit(cli::dispatch("curator", &["status".into()], &cli_ctx)?),
        },
        Command::Memory { action } => match action {
            PendingAction::Pending => emit(cli::dispatch("memory", &["pending".into()], &cli_ctx)?),
        },
        Command::Journey { action } => match action {
            ListAction::List => emit(cli::dispatch("journey", &["list".into()], &cli_ctx)?),
        },
        Command::Debug => emit(cli::dispatch("debug", &[], &cli_ctx)?),
        Command::Acp { check, version } => {
            let args: Vec<String> = if check {
                vec!["--check".into()]
            } else if version {
                vec!["--version".into()]
            } else {
                Vec::new()
            };
            emit(cli::dispatch("acp", &args, &cli_ctx)?)
        }
        Command::Approvals { action } => match action {
            SuggestAction::Suggest => {
                emit(cli::dispatch("approvals", &["suggest".into()], &cli_ctx)?)
            }
        },
        Command::Dump => emit(cli::dispatch("dump", &[], &cli_ctx)?),
        Command::Fallback { action } => match action {
            ListAction::List => emit(cli::dispatch("fallback", &["list".into()], &cli_ctx)?),
        },
        Command::Project { action } => match action {
            ListAction::List => emit(cli::dispatch("project", &["list".into()], &cli_ctx)?),
        },
        Command::Skills { action } => match action {
            ListAction::List => emit(cli::dispatch("skills", &["list".into()], &cli_ctx)?),
        },
        Command::Gateway { action } => match action {
            StatusAction::Status => emit(cli::dispatch("gateway", &["status".into()], &cli_ctx)?),
        },
        Command::ServeGateway {
            host,
            port,
            ticket_required,
        } => {
            use hermes_backend::gateway_server::serve;
            use hermes_backend::gateway_transport::{
                GatewayFacts, ServePlanFacts, build_serve_plan,
            };
            let plan = build_serve_plan(&ServePlanFacts {
                host,
                port,
                ticket_required,
                allow_wildcard_bind: false,
            })
            .map_err(|reason| hermes_backend::BackendError::Config(format!("{reason:?}")))?;
            let facts = GatewayFacts {
                pong: true,
                per_session_exclusive_submit: true,
                desktop_local: true,
                config_get: vec![
                    hermes_backend::gateway_transport::ConfigGetFact {
                        key: "model".to_string(),
                        result: serde_json::Value::String(config.model.clone()),
                    },
                    hermes_backend::gateway_transport::ConfigGetFact {
                        key: "profile".to_string(),
                        result: config
                            .profile
                            .as_ref()
                            .map(|profile| serde_json::Value::String(profile.clone()))
                            .unwrap_or(serde_json::Value::Null),
                    },
                ],
                toolsets: vec![hermes_backend::gateway_transport::ToolsetFact {
                    name: "core".to_string(),
                    description: "Native Hermes tool registry".to_string(),
                    tool_count: tool_specs.len(),
                    enabled: true,
                    tools: Some(tool_specs.iter().map(|(name, _)| name.clone()).collect()),
                }],
                sessions: Vec::new(),
                ..GatewayFacts::default()
            };
            use hermes_backend::gateway_boot::{
                BootFacts, ConfigFullFacts, RuntimeDescribeFacts, SetupStatusFacts, WakeStartFacts,
            };
            use hermes_backend::gateway_server::TurnRuntime;
            let profile = config.profile.clone().unwrap_or_default();
            let boot_facts = BootFacts {
                runtime: RuntimeDescribeFacts {
                    instance_id: "rust-gateway".to_string(),
                    profile_id: profile.clone(),
                    authority_epoch: 1,
                    capabilities: vec!["session_authority".to_string(), "config_full".to_string()],
                    session_create_sources: vec!["cli".to_string(), "tui".to_string()],
                    session_create_parameters: vec![
                        "session_id".to_string(),
                        "request_id".to_string(),
                        "source".to_string(),
                        "client_env".to_string(),
                    ],
                    session_authority: true,
                    model: config.model.clone(),
                    toolsets: vec!["core".to_string()],
                    ..RuntimeDescribeFacts::default()
                },
                setup: SetupStatusFacts {
                    profile: profile.clone(),
                    profile_exists: true,
                    record_present: true,
                    provider_configured: config.has_credentials(),
                    ready: true,
                    inference_provider: "openai".to_string(),
                    ..SetupStatusFacts::default()
                },
                config_full: ConfigFullFacts {
                    config: serde_json::json!({
                        "model": config.model,
                        "max_turns": config.max_turns,
                        "base_url": config.base_url,
                        "profile": profile,
                    }),
                },
                wake: WakeStartFacts {
                    available: false,
                    hint: "wake detection is not wired in the Rust gateway".to_string(),
                    ..WakeStartFacts::default()
                },
                ..BootFacts::default()
            };
            let turn = TurnRuntime {
                base_url: config.base_url.clone(),
                api_key: config.api_key.clone(),
                model: config.model.clone(),
                api_mode: config.api_mode(),
                max_turns: config.max_turns,
                registry: Arc::new({
                    // The wire builder owns web gating, MCP collision checks and the
                    // profile-bound gate. No live transport/spawn/seam is injected here,
                    // so every optional capability stays on its fail-closed stub; the
                    // sink keeps the existing approval-gated executor for non-web routes.
                    // `web_opt_in` is false: this CLI exposes no explicit web flag or
                    // config field, and no environment is read to invent one.
                    let allowed_root = std::env::current_dir()?;
                    let bound_profile = config
                        .profile
                        .clone()
                        .unwrap_or_else(|| "default".to_string());
                    let sink = hermes_backend::native_exec::executor_with_approval(
                        allowed_root.clone(),
                        approval.clone(),
                        hermes_backend::native_exec::ApprovalExecConfig::enabled(),
                    );
                    let base = Registry::builtin_with_live_runners(
                        ToolContext {
                            allowed_root: allowed_root.clone(),
                            home: config.home.clone(),
                            read_max_chars: 100_000,
                        },
                        sink.clone(),
                        None,
                        None,
                        None,
                        None,
                    );
                    let facts = hermes_backend::wire_tool_session::ToolRuntimeFacts {
                        bound_profile,
                        allowed_root,
                        home: config.home.clone(),
                        read_max_chars: 100_000,
                        web_opt_in: false,
                        ..hermes_backend::wire_tool_session::ToolRuntimeFacts::default()
                    };
                    hermes_backend::wire_tool_session::build_tool_runtime(facts, base, sink)
                        .map_err(|reason| {
                            hermes_backend::BackendError::Config(format!("{reason:?}"))
                        })?
                }),
            };
            // Bind the served profile explicitly. An invalid *explicit* name fails closed;
            // the launch profile (None) may have no named-profile marker on a clean install,
            // so keep the root home in that case rather than inventing one.
            let scope = hermes_backend::live_profile_scope::ProfileScope::new(config.home.clone());
            let bundle = match scope.bind_store_bundle(config.profile.as_deref()) {
                Ok(bundle) => bundle,
                Err(_reason) if config.profile.is_none() => {
                    hermes_backend::live_profile_scope::StoreBundle {
                        home: config.home.clone(),
                        state_db_path: config.home.join("state.db"),
                        sessions_dir: config.sessions_dir(),
                        config_path: config.home.join("config.yaml"),
                        secrets_path: config.home.join(".env"),
                    }
                }
                Err(reason) => {
                    return Err(hermes_backend::BackendError::Config(format!("{reason:?}")));
                }
            };
            let store = std::sync::Arc::new(hermes_backend::SessionStore::with_sqlite(
                bundle.sessions_dir.clone(),
                bundle.state_db_path.clone(),
            )?);
            use hermes_backend::gateway_desktop::{
                DesktopFacts, ModelOptionsFacts, ProviderRowFact, RuntimeCheckFacts,
            };
            let profile = config
                .profile
                .clone()
                .unwrap_or_else(|| "default".to_string());
            let desktop_facts = DesktopFacts {
                runtime_check: RuntimeCheckFacts {
                    profile: profile.clone(),
                    profile_exists: true,
                    startup_provider: "openai".to_string(),
                    cfg_model_provider: "openai".to_string(),
                    model: config.model.clone(),
                    provider: "openai".to_string(),
                    source: "startup".to_string(),
                    provider_configured: config.has_credentials(),
                    credentials_present: config.has_credentials(),
                    ..RuntimeCheckFacts::default()
                },
                model_options: ModelOptionsFacts {
                    providers: vec![ProviderRowFact {
                        slug: "openai".to_string(),
                        name: "OpenAI".to_string(),
                        models: vec![config.model.clone()],
                        is_current: true,
                        explicit: true,
                        row: serde_json::json!({
                            "slug": "openai",
                            "name": "OpenAI",
                            "models": [config.model.clone()],
                            "configured": true,
                        }),
                        ..ProviderRowFact::default()
                    }],
                    current_model: config.model.clone(),
                    current_provider: "openai".to_string(),
                    ..ModelOptionsFacts::default()
                },
                ..DesktopFacts::default()
            };
            use hermes_backend::gateway_rest::{
                RestConfigFacts, RestDefaultsFacts, RestFacts, RestStatusFacts,
            };
            let rest_facts = RestFacts {
                config: RestConfigFacts {
                    config: serde_json::json!({
                        "model": config.model,
                        "profile": config.profile.clone().unwrap_or_else(|| "default".to_string()),
                        "agent": { "max_turns": config.max_turns },
                    }),
                    defaults: serde_json::json!({}),
                },
                defaults: RestDefaultsFacts {
                    defaults: serde_json::json!({}),
                },
                // The listener is live, so its own gateway state is a real runtime fact, not
                // a fabricated health answer. Counts come from the store the turn loop owns.
                status: RestStatusFacts {
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    release_date: String::new(),
                    config_version: 0,
                    latest_config_version: 0,
                    can_update_hermes: false,
                    gateway_running: true,
                    gateway_state: "running".to_string(),
                    active_sessions: store.list().map(|rows| rows.len() as i64).unwrap_or(0),
                    active_agents: 0,
                    gateway_busy: false,
                    gateway_drainable: true,
                    import_keep_host: 1,
                    auth_required: ticket_required,
                    nous_session_valid: false,
                },
                ..RestFacts::default()
            };
            // Bind the profile-scoped session authority + delivery ledger through the
            // wire helper (it opens/verifies both stores at profile-derived paths). On
            // refusal keep the original fail-closed literals so boot never invents a
            // store path or a delivery capability.
            let (authority_binding, delivery_binding) =
                match hermes_backend::wire_tool_session::build_session_bindings(
                    &config.home,
                    &profile,
                    host_now_ms(),
                ) {
                    Ok(bindings) => (Some(bindings.authority), Some(bindings.delivery)),
                    Err(_) => (
                        Some(hermes_backend::gateway_server::AuthoritySpec {
                            path: config.home.join("session_authority.db"),
                            profile: profile.clone(),
                            sessions: store.list().unwrap_or_default(),
                            now_ms: host_now_ms(),
                        }),
                        Some(hermes_backend::gateway_server::DeliverySpec {
                            path: config.home.join("delivery_ledger.db"),
                            facts: hermes_backend::live_delivery_ledger::DeliveryFacts {
                                now_ms: host_now_ms(),
                                profile: profile.clone(),
                                owner: hermes_backend::gateway_delivery::OwnerStampFacts {
                                    pid: std::process::id() as i64,
                                    started_at: Some(host_now_ms()),
                                },
                                alive_owners: Vec::new(),
                                deliverable_platforms: Vec::new(),
                                deliverable_targets: Vec::new(),
                                dead_target_ids: Vec::new(),
                            },
                            binding: hermes_backend::gateway_server::DeliveryBinding::default(),
                        }),
                    ),
                };
            serve(
                plan,
                facts,
                boot_facts,
                desktop_facts,
                rest_facts,
                hermes_backend::gateway_server::ServeExtras {
                    turn: Some(turn),
                    turn_stream: Some(hermes_backend::gateway_server::LiveTurnBinding {
                        replay_epoch: Some("rust-gateway".to_string()),
                        ..hermes_backend::gateway_server::LiveTurnBinding::default()
                    }),
                    store: store.clone(),
                    approval,
                    config_write: hermes_backend::config_write_service::ConfigWriteService::new(
                        config.home.clone(),
                    ),
                    cron: Some(std::sync::Arc::new(
                        hermes_backend::gateway_cron_api::CronRuntime::new(
                            profile.clone(),
                            std::sync::Arc::new(hermes_backend::live_cron::CronStore::new(
                                hermes_core::cron_store::JobStore::new(
                                    hermes_core::cron_store::CronStorePaths::for_home(&config.home),
                                ),
                            )),
                            hermes_backend::gateway_cron_api::CronRuntimeConfig::enabled_for_home(
                                config.home.to_string_lossy().into_owned(),
                            ),
                        ),
                    )),
                    authority: authority_binding,
                    delivery: delivery_binding,
                    config_writer: Some(hermes_backend::gateway_server::LiveConfigWriterBinding {
                        root: config.home.clone(),
                        allowed_keys: vec![
                            "model".to_string(),
                            "agent.max_turns".to_string(),
                            "agent.max_tokens".to_string(),
                        ],
                        now_ms: host_now_ms(),
                        config_read: std::sync::Arc::new(|path| {
                            std::fs::read_to_string(path).map_err(|error| error.to_string())
                        }),
                        yaml_write: std::sync::Arc::new(|path, bytes| {
                            let text =
                                std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
                            hermes_config::yaml_edit::atomic_write(path, text)
                                .map_err(|error| error.to_string())
                        }),
                        env_set: {
                            let root = config.home.clone();
                            std::sync::Arc::new(move |key, value, profile| {
                                let home = config_root_for_profile(&root, profile);
                                hermes_backend::live_env_writer::EnvWriter::new(
                                    home,
                                    if profile.is_empty() {
                                        None
                                    } else {
                                        Some(profile.to_string())
                                    },
                                )
                                .set_secret(key, value)
                                .map_err(|error| error.to_string())
                            })
                        },
                        secret_predicate: None,
                    }),
                    profile_scope: Some(hermes_backend::live_profile_scope::ProfileScope::new(
                        config.home.clone(),
                    )),
                    ticket_gate: None,
                    dashboard_rest: None,
                    skill_injector: None,
                    slash_runtime: None,
                },
            )
            .await?;
        }
        Command::ServePlatforms { profile } => {
            use hermes_backend::wire_platform_clients::{PlatformBootstrapFacts, bootstrap};
            let bound_profile = profile.unwrap_or_else(|| "default".to_string());
            // Fail closed: no explicit platform ids and no scoped token provider are
            // injected here, so the bootstrap registers nothing. The parent host owns
            // ingress and must supply real `PlatformClientSpec`s to admit a platform.
            let facts = PlatformBootstrapFacts {
                bound_profile,
                allowed_platforms: Vec::new(),
                ..PlatformBootstrapFacts::default()
            };
            let router = bootstrap(facts)
                .map_err(|reason| hermes_backend::BackendError::Config(format!("{reason:?}")))?;
            println!("registered platforms: {}", router.platforms().join(","));
            // The router is local to this command: wiring it into a shared host state
            // (and starting poll loops) stays with the parent, which owns the ingress.
        }
        Command::ServeControl {
            host,
            port,
            profile,
            instance,
            endpoint,
        } => {
            use hermes_backend::gateway_control::{ControlFacts, RequestShape, control_verb_names};
            use hermes_backend::live_control_socket::{ControlState, control_bind_for_home};
            use hermes_backend::live_control_spawn::spawn_control_listener;

            if port == 0 {
                return Err(hermes_backend::BackendError::Config(
                    "control listener needs a non-zero port for discovery".to_string(),
                ));
            }
            let home = config.home.clone();
            let profile_id = profile
                .or_else(|| config.profile.clone())
                .unwrap_or_else(|| "default".to_string());
            let instance_id = instance.unwrap_or_else(|| "rust-gateway".to_string());
            let ws_url = endpoint.unwrap_or_else(|| format!("ws://{host}:{port}/api/ws"));
            let api_origin = format!("http://{host}:{port}");
            let home_label = home.to_string_lossy().into_owned();
            let now_s = host_stamp_ms() as f64 / 1000.0;
            let pid = std::process::id() as i64;
            let served = vec![profile_id.clone()];
            let capabilities = vec!["session_authority".to_string(), "config_full".to_string()];
            let facts = ControlFacts {
                // Request-envelope fields are overlaid per line by the core. Only
                // host facts it cannot derive itself are injected here.
                request_shape: RequestShape::Object,
                supported_verbs: control_verb_names()
                    .into_iter()
                    .map(|name| name.to_string())
                    .collect(),
                // std sockets expose no peer credential, so ticket minting stays
                // fail-closed; no subject is fabricated here.
                peer_subject: None,
                authority_available: true,
                kind: "gateway".to_string(),
                pid,
                start_time: now_s,
                hermes_home: home_label.clone(),
                served_profiles: served.clone(),
                gateway_running: true,
                gateway_state: "running".to_string(),
                status_profile_id: profile_id.clone(),
                status_instance_id: instance_id.clone(),
                status_capabilities: capabilities.clone(),
                answered_at: now_s,
                answering_pid: pid,
                status_served_profiles: served.clone(),
                requested_home: home_label.clone(),
                resolve_state: "ready".to_string(),
                resolve_attachable: true,
                resolve_control: Some("self".to_string()),
                endpoint_present: true,
                endpoint_profile_id: profile_id.clone(),
                endpoint_instance_id: instance_id.clone(),
                endpoint_api_origin: api_origin,
                endpoint_capabilities: capabilities,
                endpoint_control_home: Some(home_label),
                endpoint_ws_url: ws_url,
                store_instance_id: instance_id,
                ticket_served_profiles: served,
                ticket_capacity_available: true,
                ..ControlFacts::default()
            };
            let bind = control_bind_for_home(&home, port);
            let state = Arc::new(ControlState::new(facts.clone(), bind.label()));
            let stop = Arc::new(AtomicBool::new(false));
            let _handle = spawn_control_listener(home, facts, state.clone(), stop.clone(), port)
                .map_err(|err| hermes_backend::BackendError::Config(err.to_string()))?;
            println!("{}", serde_json::to_string(state.discovery_descriptor())?);
            // No signal crate is available; the injected flag is the graceful stop
            // path. An OS Ctrl+C ends the process without holding any disk state.
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        Command::GatewayTransport {
            host,
            port,
            ticket_required,
        } => {
            use hermes_backend::gateway_transport::{ServePlanFacts, build_serve_plan};
            match build_serve_plan(&ServePlanFacts {
                host,
                port,
                ticket_required,
                allow_wildcard_bind: false,
            }) {
                Ok(plan) => println!(
                    "{} -> {} require_ticket={}",
                    plan.bind_addr, plan.advertised_host, plan.require_ticket
                ),
                Err(reason) => eprintln!("refused: {reason:?}"),
            }
        }
        Command::Proxy { action } => match action {
            StatusAction::Status => emit(cli::dispatch("proxy", &["status".into()], &cli_ctx)?),
        },
        Command::ComputerUse { action } => match action {
            StatusAction::Status => {
                emit(cli::dispatch("computer-use", &["status".into()], &cli_ctx)?)
            }
        },
        Command::Moa { action } => match action {
            ListAction::List => emit(cli::dispatch("moa", &["list".into()], &cli_ctx)?),
        },
        Command::Dashboard { status } => {
            let args: Vec<String> = if status {
                vec!["--status".into()]
            } else {
                Vec::new()
            };
            emit(cli::dispatch("dashboard", &args, &cli_ctx)?)
        }
        Command::Update { check } => {
            let args: Vec<String> = if check {
                vec!["--check".into()]
            } else {
                Vec::new()
            };
            emit(cli::dispatch("update", &args, &cli_ctx)?)
        }
        Command::Uninstall { gui_summary } => {
            let args: Vec<String> = if gui_summary {
                vec!["--gui-summary".into()]
            } else {
                Vec::new()
            };
            emit(cli::dispatch("uninstall", &args, &cli_ctx)?)
        }
        Command::Migrate { action } => match action {
            MigrateAction::Xai => emit(cli::dispatch("migrate", &["xai".into()], &cli_ctx)?),
        },
        Command::CodexRuntime { action } => match action {
            CodexRuntimeAction::Migrate { dry_run } => {
                let args: Vec<String> = if dry_run {
                    vec!["migrate".into(), "--dry-run".into()]
                } else {
                    vec!["migrate".into()]
                };
                emit(cli::dispatch("codex-runtime", &args, &cli_ctx)?)
            }
        },
        Command::Kanban { action } => match action {
            ListAction::List => emit(cli::dispatch("kanban", &["list".into()], &cli_ctx)?),
        },
        Command::Learning { action } => match action {
            ListAction::List => emit(cli::dispatch("learning", &["list".into()], &cli_ctx)?),
        },
        Command::Peer { action } => match action {
            ListAction::List => emit(cli::dispatch("peer", &["list".into()], &cli_ctx)?),
        },
        Command::Pets { action } => match action {
            ListAction::List => emit(cli::dispatch("pets", &["list".into()], &cli_ctx)?),
        },
        Command::Portal { action } => match action {
            InfoAction::Info => emit(cli::dispatch("portal", &["info".into()], &cli_ctx)?),
        },
        Command::Slack { action } => match action {
            ManifestAction::Manifest => {
                emit(cli::dispatch("slack", &["manifest".into()], &cli_ctx)?)
            }
        },
        Command::Serve { status } => {
            let args: Vec<String> = if status {
                vec!["--status".into()]
            } else {
                Vec::new()
            };
            emit(cli::dispatch("serve", &args, &cli_ctx)?)
        }
        Command::Send { list } => {
            let args: Vec<String> = if list {
                vec!["--list".into()]
            } else {
                Vec::new()
            };
            emit(cli::dispatch("send", &args, &cli_ctx)?)
        }
        Command::Secrets { action } => match action {
            SecretsAction::Bitwarden { action } => match action {
                SecretStatusAction::Status => emit(cli::dispatch(
                    "secrets",
                    &["bitwarden".into(), "status".into()],
                    &cli_ctx,
                )?),
            },
            SecretsAction::Onepassword { action } => match action {
                SecretStatusAction::Status => emit(cli::dispatch(
                    "secrets",
                    &["onepassword".into(), "status".into()],
                    &cli_ctx,
                )?),
            },
        },
        Command::Slash { command, args } => {
            let mut forwarded = Vec::with_capacity(args.len() + 1);
            forwarded.push(command);
            forwarded.extend(args);
            emit(cli::dispatch("slash", &forwarded, &cli_ctx)?)
        }
        Command::Run { prompt, session } => {
            let id = session.unwrap_or_else(new_session_id);
            if !valid_session_id(&id) {
                return Err(hermes_backend::BackendError::Session(format!(
                    "invalid session id: {id}"
                )));
            }

            let mut messages: Vec<Message> = vec![
                Message::text("system", &system_prompt()),
                user_message(&prompt),
            ];

            let finish = if config.has_credentials() {
                let client =
                    LlmClient::with_mode(&config.base_url, &config.api_key, config.api_mode())?;
                let outcome = run_turn(
                    &client,
                    &config.model,
                    &registry,
                    &mut messages,
                    config.max_turns,
                )
                .await?;
                outcome.finish_reason
            } else {
                tracing::warn!(
                    "OPENAI_API_KEY is unset; running offline (no LLM calls). \
                     Tools are still registered and sessions are persisted."
                );
                None
            };

            if let Some(answer) = final_answer(&messages) {
                println!("{answer}");
            }
            if let Some(reason) = finish {
                println!("[finish_reason: {reason}]");
            }

            let store = SessionStore::new(config.sessions_dir())?;
            let path: PathBuf = store.save(&id, &messages)?;
            println!("session: {}", path.display());
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clap adds an implicit `help` subcommand by default; with our own `Help`
    /// variant that collision panicked on *every* invocation of the binary.
    #[test]
    fn help_subcommand_is_ours_and_does_not_panic() {
        let parsed = Cli::try_parse_from(["hermes-backend", "help"]).expect("help parses");
        assert!(matches!(parsed.command, Command::Help));
        assert!(Cli::try_parse_from(["hermes-backend", "--help"]).is_err());
    }
}
