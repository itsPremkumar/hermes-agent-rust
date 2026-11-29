// F9 - pure decision core for UPDATER / DISTRIBUTION.
//
// Rust port of the deterministic decisions pinned in
// `migration/fixtures/gateway_updater.json` (generator:
// `migration/gen_gateway_updater_fixtures.py`, which reads the real Python
// sources through `ast` and mirrors them). Sources:
// `hermes_cli/update_cmd.py` (stage marks, snapshot, git-only ZIP trigger),
// `hermes_cli/update_cmd_zip.py` (dirty-tree refusal, preserved graft set),
// `hermes_cli/update_channel.py` / `update_contract.py` / `update_owning_install.py`
// (channel and installer admission), `update_receipt.py` / `update_completion.py` /
// `update_finish.py` (follow-ups, exit and receipt vocabulary),
// `update_fleet_scope.py` / `update_serve_obligations.py` / `update_cmd_fleet.py`
// (per-kind restart obligations) and the FROZEN compat surface
// `update_handoff.py` / `update_serve_obligations.py` against
// `tests/compat/old_updater_surface.json`.
//
// Purity contract: no env, filesystem, clock, catalog, config, store, socket,
// process, network or secret read. Every observation arrives through
// `UpdaterFacts`; no verdict here spawns a child, writes a receipt, swaps a tree
// or advances an update. Ordering is deterministic: every emitted vector is
// deduplicated and sorted, and the precedence ladder is a fixed sequence.
//
// Complement, NOT duplication: `gateway_lifecycle.rs::update_gate_verdict` owns
// the one-shot git/dep/snapshot/rollback/verify gate and the per-platform
// service-manager command selection. This module decides the adjacent
// orchestration questions (installer strategy, frozen-surface compatibility,
// stage progression, restart obligations per kind, post-commit settlement).
//
// PARTIAL - what stays Python-owned: the git/zip subprocesses and archive
// extraction, venv/PM sync, lock and custody handling, process scans, the
// contextvar receipt, the hand-off child interpreter and the durable reminders.
// Those produce the injected facts; this module only decides.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Source-pinned defaults (see the fixture generator's ast asserts)
// ---------------------------------------------------------------------------

pub const PIPELINE_STAGES: [&str; 8] = [
    "plan", "snapshot", "apply", "deps", "build", "restart", "verify", "report",
];
pub const CHANNEL_MAIN: &str = "main";
pub const CHANNEL_STABLE: &str = "stable";
pub const CHANNEL_CANARY: &str = "canary";
pub const CHANNELS: [&str; 3] = [CHANNEL_MAIN, CHANNEL_STABLE, CHANNEL_CANARY];
pub const ZIP_BRANCH: &str = "main";
pub const RECEIPT_DIRECTORY: &str = "logs/update_receipts";
pub const EXIT_INTERRUPTED: i64 = 130;
pub const TAIL_FOLLOWUPS: [&str; 7] = [
    "dependencies",
    "launchers",
    "build",
    "maintenance",
    "profile_sync",
    "config_migration",
    "completion",
];
pub const BUILD_FOLLOWUPS: [&str; 3] = ["launchers", "build", "completion"];
pub const FROZEN_HANDOFF: [&str; 8] = [
    "POST_SWAP_ENV",
    "continue_update_in_fresh_interpreter",
    "is_post_swap_child",
    "post_swap_child_env",
    "post_swap_command",
    "post_swap_python",
    "read_handoff",
    "write_handoff",
];
pub const FROZEN_OBLIGATIONS: [&str; 3] = [
    "defer_manual_serve",
    "retain_receipt_manual_serves",
    "warn_pending_manual_serves",
];
pub const FROZEN_ENV: &str = "HERMES_UPDATE_POST_SWAP";
pub const STEWARD_METHODS: [(&str, &str); 3] =
    [("docker", "docker"), ("nix", "nix"), ("apt-termux", "apt")];
pub const UPDATE_COMMANDS: [(&str, &str); 2] = [
    ("docker", "docker pull nousresearch/hermes-agent:latest"),
    ("apt", "pkg upgrade hermes-agent"),
];
pub const NIX_UPDATE_MSG: &str = "Update Hermes through the Nix source that installed it (e.g. nix profile upgrade, or update your flake input and rebuild with nixos-rebuild or home-manager switch)";
pub const DESKTOP_UPDATE_COMMAND: &str = "Manage updates from within the desktop app";
pub const PACKAGE_PAYLOADS: [&str; 3] = ["bundled", "light", "runtime"];
pub const PACKAGE_MECHANISMS: [&str; 3] = ["electron-updater", "app-installer", "microsoft-store"];
pub const SUPERVISOR_OWNED_SERVE_BACKENDS: [&str; 6] = [
    "desktop",
    "desktop-ssh",
    "launchd",
    "service",
    "systemd",
    "windows-service",
];
pub const ZIP_PRESERVED_TOP_LEVEL: [&str; 5] = [".env", ".git", ".venv", "node_modules", "venv"];
pub const ZIP_PRESERVED_NESTED: [(&str, &[&str]); 4] = [
    (
        "apps",
        &[
            "desktop/release",
            "desktop/dist",
            "desktop/dist-webapp",
            "desktop/build",
        ],
    ),
    ("hermes_cli", &["web_dist"]),
    ("scripts", &["whatsapp-bridge/node_modules"]),
    ("ui-tui", &["dist", "packages/hermes-ink/dist"]),
];

fn default_true() -> bool {
    true
}

fn s(value: &str) -> String {
    value.to_string()
}

fn sorted_unique(values: Vec<String>) -> Vec<String> {
    let mut out = values;
    out.sort();
    out.dedup();
    out
}

fn in_list(needle: &str, table: &[&str]) -> bool {
    table.contains(&needle)
}

// ---------------------------------------------------------------------------
// Injected facts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct InstallFacts {
    // linux | darwin | win32 | other.
    pub platform: String,
    pub install_method: String,
    // Non-empty only when a sealed tree belongs to a steward.
    pub sealed_steward: String,
    pub commit_build: bool,
    // An in-tree venv importing another checkout's code; must hand the run back.
    pub owning_install_redirect: bool,
    pub explicit_branch: String,
    pub channel: String,
    pub official_origin: bool,
    pub package_channel: bool,
    pub stamp_channel: String,
    pub stamp_tag: String,
    pub git_failed: bool,
    pub dep_install_failed: bool,
    // Unknown dirtiness (git status could not run) fails closed like a dirty tree.
    pub dirty_tree: bool,
    pub tree_unreadable: bool,
    pub checkout_untouched: bool,
    pub zip_available: bool,
    pub snapshot_id_present: bool,
    pub backup_mode_off: bool,
    pub profiles_total: i64,
    pub profiles_snapshotted: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct CompatFacts {
    pub handoff_present: Vec<String>,
    pub obligations_present: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct StageFact {
    pub name: String,
    pub outcome: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct RuntimeFact {
    // gateway | serve | dashboard | other.
    pub kind: String,
    pub profile: String,
    pub supervisor: String,
    // owned | foreign_home | foreign_checkout | unknown.
    pub ownership: String,
    pub live: bool,
    pub drain_complete: bool,
    pub restart_pending: bool,
    pub deferred: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SettleFacts {
    pub post_commit_failures: Vec<String>,
    pub user_action: bool,
    pub interrupted: bool,
    pub restart_incomplete: bool,
    #[serde(default = "default_true")]
    pub verify_ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct UpdaterFacts {
    pub install: InstallFacts,
    pub compat: CompatFacts,
    pub stages: Vec<StageFact>,
    pub runtimes: Vec<RuntimeFact>,
    pub settle: SettleFacts,
}

fn from_json<T: Default + for<'de> Deserialize<'de>>(raw: &Value, key: &str) -> T {
    raw.get(key)
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

impl UpdaterFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            install: from_json(raw, "install"),
            compat: from_json(raw, "compat"),
            stages: from_json(raw, "stages"),
            runtimes: from_json(raw, "runtimes"),
            settle: from_json(raw, "settle"),
        }
    }
}

// ---------------------------------------------------------------------------
// Typed verdicts (field order is the wire shape)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct InstallerVerdict {
    // git | zip | steward | refused.
    pub mode: String,
    pub command: String,
    pub channel: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StageGateVerdict {
    pub next_stage: String,
    pub allowed: bool,
    pub blocked_stage: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CompatVerdict {
    pub ok: bool,
    pub missing: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RestartVerdict {
    pub restart: Vec<String>,
    pub deferred: Vec<String>,
    pub left_alone: Vec<String>,
    pub drain_required: bool,
    pub fleet_wide: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReceiptVerdict {
    // success | partial | failed | refused | interrupted | running.
    pub outcome: String,
    pub exit_code: i64,
    pub followups: Vec<String>,
    pub tail_owed: bool,
    pub build_failed: bool,
    pub stage_names: Vec<String>,
    pub directory: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpdaterVerdict {
    // proceed | refused | blocked | owed.
    pub verdict: String,
    pub stage: String,
    pub reason: String,
    pub fail_closed: bool,
    pub installer: InstallerVerdict,
    pub stage_gate: StageGateVerdict,
    pub compat: CompatVerdict,
    pub restart: RestartVerdict,
    pub receipt: ReceiptVerdict,
}

// ---------------------------------------------------------------------------
// Pure decisions
// ---------------------------------------------------------------------------

// Shape of `update_channel._CANARY_TAG_RE`; the regex itself stays host-side.
pub fn is_canary_tag(tag: &str) -> bool {
    let value = tag.trim();
    if !value.starts_with('v') || !value.contains("+canary.") {
        return false;
    }
    let mut parts = value[1..].splitn(2, "+canary.");
    let core = parts.next().unwrap_or("");
    let stamp = parts.next().unwrap_or("");
    if core.is_empty()
        || !core.as_bytes()[0].is_ascii_digit()
        || !core
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        || core.matches('.').count() != 2
    {
        return false;
    }
    let bytes = stamp.as_bytes();
    !(bytes.len() != 16
        || !bytes[..8].iter().all(|byte| byte.is_ascii_digit())
        || bytes[8] != b'T'
        || !bytes[9..15].iter().all(|byte| byte.is_ascii_digit())
        || bytes[15] != b'Z'
        || bytes[0] != b'2'
        || bytes[1] != b'0')
}

fn resolve_channel(install: &InstallFacts) -> (String, String) {
    let configured = install.channel.trim();
    let channel = if install.package_channel {
        let baked = install.stamp_channel.trim();
        if !baked.is_empty() {
            s(baked)
        } else if is_canary_tag(&install.stamp_tag) {
            s(CHANNEL_CANARY)
        } else {
            s(CHANNEL_STABLE)
        }
    } else if !configured.is_empty() {
        s(configured)
    } else if install.official_origin {
        s(CHANNEL_STABLE)
    } else {
        s(CHANNEL_MAIN)
    };
    if !in_list(&channel, &CHANNELS) {
        return (channel, s("channel_invalid"));
    }
    (channel, String::new())
}

fn steward_command(steward: &str) -> String {
    let method = STEWARD_METHODS
        .iter()
        .find(|(name, _)| *name == steward)
        .map(|(_, method)| *method);
    match method {
        Some("nix") => s(NIX_UPDATE_MSG),
        Some(other) => UPDATE_COMMANDS
            .iter()
            .find(|(name, _)| *name == other)
            .map(|(_, command)| s(command))
            .unwrap_or_else(|| s("hermes update")),
        None if steward == "desktop-app" => s(DESKTOP_UPDATE_COMMAND),
        None => format!("update via {steward}"),
    }
}

fn refused_installer(channel: &str, reason: &str) -> InstallerVerdict {
    InstallerVerdict {
        mode: s("refused"),
        command: String::new(),
        channel: s(channel),
        reason: s(reason),
    }
}

pub fn installer_decision(install: &InstallFacts) -> InstallerVerdict {
    let (channel, channel_error) = resolve_channel(install);
    if !channel_error.is_empty() {
        return refused_installer(&channel, &channel_error);
    }
    if install.commit_build {
        return refused_installer(&channel, "commit_build");
    }
    let steward = install.sealed_steward.trim();
    if !steward.is_empty() {
        return InstallerVerdict {
            mode: s("steward"),
            command: steward_command(steward),
            channel,
            reason: s("steward_owns_updates"),
        };
    }
    if install.owning_install_redirect {
        return refused_installer(&channel, "owning_install_redirect");
    }
    // Fail closed before any file I/O: unknown dirtiness is not a licence to clobber the tree.
    if install.dirty_tree {
        return refused_installer(&channel, "local_changes_blocked");
    }
    if install.tree_unreadable {
        return refused_installer(&channel, "tree_unreadable");
    }
    if install.git_failed || install.dep_install_failed {
        let eligible = install.git_failed
            && install.platform == "win32"
            && install.checkout_untouched
            && install.zip_available
            && !install.dep_install_failed;
        if !eligible {
            return refused_installer(&channel, "zip_preconditions_unmet");
        }
        let explicit = install.explicit_branch.trim();
        if !explicit.is_empty() && explicit != ZIP_BRANCH {
            return refused_installer(&channel, "zip_branch_unsupported");
        }
        return InstallerVerdict {
            mode: s("zip"),
            command: s("zip"),
            channel,
            reason: s("windows_git_file_io_broken"),
        };
    }
    if install.dep_install_failed {
        return refused_installer(&channel, "dependency_install_failed");
    }
    InstallerVerdict {
        mode: s("git"),
        command: s("git"),
        channel,
        reason: String::new(),
    }
}

pub fn compat_decision(compat: &CompatFacts) -> CompatVerdict {
    let mut required: Vec<String> = FROZEN_HANDOFF.iter().map(|name| s(name)).collect();
    required.extend(FROZEN_OBLIGATIONS.iter().map(|name| s(name)));
    let mut present = compat.handoff_present.clone();
    present.extend(compat.obligations_present.iter().cloned());
    let missing = sorted_unique(
        required
            .into_iter()
            .filter(|name| !present.contains(name))
            .collect(),
    );
    CompatVerdict {
        ok: missing.is_empty(),
        reason: if missing.is_empty() {
            String::new()
        } else {
            s("frozen_surface_incomplete")
        },
        missing,
    }
}

fn gate_block(stage: &str, reason: &str) -> StageGateVerdict {
    StageGateVerdict {
        next_stage: String::new(),
        allowed: false,
        blocked_stage: s(stage),
        reason: s(reason),
    }
}

pub fn stage_gate_decision(stages: &[StageFact], install: &InstallFacts) -> StageGateVerdict {
    let mut recorded: Vec<String> = Vec::new();
    for stage in stages {
        let name = stage.name.as_str();
        let index = match PIPELINE_STAGES.iter().position(|value| *value == name) {
            Some(index) => index,
            None => return gate_block(name, "unknown_stage"),
        };
        let last = recorded.last().and_then(|value| {
            PIPELINE_STAGES
                .iter()
                .position(|item| *item == value.as_str())
        });
        let out_of_order = recorded.iter().any(|value| value == &stage.name)
            || match last {
                Some(last_index) => index <= last_index,
                None => false,
            };
        if out_of_order {
            return gate_block(name, "stage_out_of_order");
        }
        if stage.outcome == "failed" {
            return gate_block(name, "stage_failed");
        }
        recorded.push(stage.name.clone());
    }
    if !recorded.iter().any(|name| name == "plan") {
        return gate_block("plan", "plan_missing");
    }
    if !recorded.iter().any(|name| name == "snapshot") {
        return gate_block("snapshot", "snapshot_missing");
    }
    let snapshot_outcome = stages
        .iter()
        .find(|stage| stage.name == "snapshot")
        .map(|stage| stage.outcome.as_str())
        .unwrap_or("");
    if snapshot_outcome == "skipped" {
        if !install.backup_mode_off {
            return gate_block("snapshot", "snapshot_skipped_without_optout");
        }
    } else {
        if !install.snapshot_id_present {
            return gate_block("snapshot", "missing_snapshot");
        }
        if install.profiles_snapshotted != install.profiles_total {
            return gate_block("snapshot", "partial_snapshot");
        }
    }
    for name in PIPELINE_STAGES {
        if !recorded.iter().any(|value| value == name) {
            return StageGateVerdict {
                next_stage: s(name),
                allowed: true,
                blocked_stage: String::new(),
                reason: String::new(),
            };
        }
    }
    StageGateVerdict {
        next_stage: String::new(),
        allowed: true,
        blocked_stage: String::new(),
        reason: s("complete"),
    }
}

pub fn restart_plan_decision(runtimes: &[RuntimeFact]) -> RestartVerdict {
    let mut restart: Vec<String> = Vec::new();
    let mut deferred: Vec<String> = Vec::new();
    let mut left_alone: Vec<String> = Vec::new();
    for row in runtimes {
        let kind = row.kind.as_str();
        if !matches!(kind, "gateway" | "serve" | "dashboard") {
            continue;
        }
        let token = format!("{}:{}", kind, row.profile);
        if row.ownership != "owned" {
            left_alone.push(format!("{}:{}", token, row.ownership));
            continue;
        }
        if kind == "serve" || kind == "dashboard" {
            if row.supervisor == "manual-serve" {
                let tail = if row.deferred {
                    "durable_reminder"
                } else {
                    "reminder_owed"
                };
                deferred.push(format!("{token}:{tail}"));
            } else if !in_list(&row.supervisor, &SUPERVISOR_OWNED_SERVE_BACKENDS) {
                deferred.push(format!("{token}:unclassified"));
            }
            continue;
        }
        if row.supervisor == "external-supervised" {
            if row.restart_pending {
                deferred.push(format!("{token}:sigusr1_pending"));
            }
            continue;
        }
        if !row.live {
            continue;
        }
        if row.restart_pending && !row.drain_complete {
            deferred.push(format!("{token}:drain_first"));
        } else {
            restart.push(token);
        }
    }
    let restart = sorted_unique(restart);
    let deferred = sorted_unique(deferred);
    let left_alone = sorted_unique(left_alone);
    let drain_required = deferred.iter().any(|value| value.ends_with(":drain_first"));
    let fleet_wide = restart
        .iter()
        .chain(deferred.iter())
        .any(|value| value.starts_with("gateway:"));
    RestartVerdict {
        restart,
        deferred,
        left_alone,
        drain_required,
        fleet_wide,
        reason: if drain_required {
            s("drain_first")
        } else {
            String::new()
        },
    }
}

pub fn settle_decision(settle: &SettleFacts) -> ReceiptVerdict {
    let mut followups = sorted_unique(settle.post_commit_failures.clone());
    if settle.restart_incomplete && !followups.iter().any(|step| step == "gateway_restart") {
        followups.push(s("gateway_restart"));
        followups = sorted_unique(followups);
    }
    if !settle.verify_ok && !followups.iter().any(|step| step == "verify") {
        followups.push(s("verify"));
        followups = sorted_unique(followups);
    }
    let tail_owed = followups.iter().any(|step| in_list(step, &TAIL_FOLLOWUPS));
    let build_failed = followups.iter().any(|step| in_list(step, &BUILD_FOLLOWUPS));
    let (outcome, exit_code, reason) = if settle.interrupted {
        (
            s("interrupted"),
            EXIT_INTERRUPTED,
            s("interrupted_after_commit"),
        )
    } else if settle.user_action {
        (s("partial"), 1, s("user_action_owed"))
    } else if followups.is_empty() {
        (s("success"), 0, s("verified"))
    } else {
        (s("success"), 0, s("post_commit_followup_owed"))
    };
    ReceiptVerdict {
        outcome,
        exit_code,
        followups,
        tail_owed,
        build_failed,
        stage_names: PIPELINE_STAGES.iter().map(|name| s(name)).collect(),
        directory: s(RECEIPT_DIRECTORY),
        reason,
    }
}

// The complete updater decision. Precedence is a fixed ladder, so replay is
// deterministic and every refusal names the stage that owns it.
pub fn decide(facts: &UpdaterFacts) -> UpdaterVerdict {
    let installer = installer_decision(&facts.install);
    let compat = compat_decision(&facts.compat);
    let gate = stage_gate_decision(&facts.stages, &facts.install);
    let restart = restart_plan_decision(&facts.runtimes);
    let receipt = settle_decision(&facts.settle);

    let (verdict, stage, reason) = if installer.mode == "refused" {
        let admission = matches!(
            installer.reason.as_str(),
            "commit_build" | "steward_owns_updates" | "owning_install_redirect" | "channel_invalid"
        );
        (
            s("refused"),
            if admission {
                s("admission")
            } else {
                s("apply")
            },
            installer.reason.clone(),
        )
    } else if !compat.ok {
        (s("refused"), s("handoff"), s("frozen_surface_incomplete"))
    } else if !gate.allowed {
        (
            s("blocked"),
            gate.blocked_stage.clone(),
            gate.reason.clone(),
        )
    } else if receipt.outcome == "interrupted"
        || receipt.outcome == "partial"
        || !receipt.followups.is_empty()
    {
        (s("owed"), s("report"), receipt.reason.clone())
    } else {
        (
            s("proceed"),
            if gate.next_stage.is_empty() {
                s("report")
            } else {
                gate.next_stage.clone()
            },
            s("ready"),
        )
    };
    UpdaterVerdict {
        fail_closed: verdict == "refused" || verdict == "blocked",
        verdict,
        stage,
        reason,
        installer,
        stage_gate: gate,
        compat,
        restart,
        receipt,
    }
}
