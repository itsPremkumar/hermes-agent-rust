// Pure decision core for PROCESS LIFECYCLE / CHILD ENV / SHUTDOWN.
//
// Rust port of the decision layers of (all read from real Python via ast):
//
// * gateway/status.py::_gateway_command_subcommand and its strict wrappers
//   looks_like_gateway_command_line / looks_like_gateway_runtime_command_line
//   plus profile_flag_value -- the CANONICAL process-identity matchers.
// * hermes_cli/gateway_supervised_restart.py -- externally-supervised handoff
//   (SIGUSR1 drain + fresh supervised PID, never stop + foreground) and the
//   systemd-any-unit restart refusal.
// * tools/environments/local.py::served_profile_child_env / strip_launch_profile_env
//   / _is_routed_home / _carry_bridge_markers -- child env construction with an
//   explicit profile scope and credential / launch-residue / gate-env stripping.
// * gateway/run_shutdown.py::_stop_impl and its _stop_* phases plus
//   gateway/run_shutdown_session_end.py -- shutdown ordering and flush duties.
// * hermes_cli/update_cmd.py and update_cmd_zip.py -- snapshot / apply /
//   rollback / verify gates and the Windows ZIP-fallback preconditions.
// * hermes_cli/gateway_runtime_service.py::discover_existing_gateway_service
//   and hermes_cli/main_dashboard.py::_systemd_restart_commands -- service
//   manager command selection per platform, with the profile's HERMES_HOME.
// * root AGENTS.md (HX001/HX003) and hermes_cli/AGENTS.md -- never infer process
//   identity from argv substrings; bind the owning profile scope for child
//   spawns; service installs carry the profile's HERMES_HOME explicitly.
//
// Purity: no clock, environment, filesystem, config, store, socket, process or
// thread read. Every fact is injected by the caller; no verdict here signals a
// process, spawns a child, writes a file or advances an update. Fail closed on
// an unbound profile or an ambiguous process identity.
//
// Live wiring is left to the parent: the host binds these verdicts at the
// existing seams (gateway.py restart dispatch, local.py spawn sites,
// run_shutdown.py::_stop_impl, update_cmd.py stage doors, and
// gateway_runtime_service.py::discover_existing_gateway_service).

use serde::Serialize;
use serde_json::Value;

// --------------------------------------------------------------------------- //
// Pinned Python defaults (asserted against the sources by the generator)
// --------------------------------------------------------------------------- //

// gateway_supervised_restart.SUPERVISED_REPLACEMENT_VERIFY_TIMEOUT (seconds).
pub const SUPERVISED_REPLACEMENT_VERIFY_TIMEOUT_S: f64 = 15.0;
// update_cmd_zip._ZIP_PRESERVED_TOP_LEVEL, sorted for a deterministic wire shape.
pub const ZIP_PRESERVED_TOP_LEVEL: [&str; 5] = [".env", ".git", ".venv", "node_modules", "venv"];
// update_cmd_zip._ZIP_PRESERVED_NESTED, sorted by key; values in source order.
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
// gateway/run_shutdown.py::_stop_impl phase order (watchdog armed before try).
pub const SHUTDOWN_PHASES: [&str; 8] = [
    "_stop_begin_teardown",
    "_stop_drain_active_work",
    "_stop_interrupt_remaining_work",
    "settle_gateway_runtime",
    "_stop_finalize_agents_and_adapters",
    "_stop_release_runtime_state",
    "_stop_quiesce_and_close_session_dbs",
    "_stop_persist_exit_state",
];
// _drain_work_counts docstring tuple: the five work classes the drain waits on.
pub const DRAIN_WORK_KINDS: [&str; 5] = ["agents", "cron", "api", "deferred", "delegations"];
// gateway_runtime_service.discover_existing_gateway_service platform -> backend.
pub const SERVICE_PLATFORMS: [(&str, &str); 4] = [
    ("android", "_no_supervisor"),
    ("darwin", "_launchd"),
    ("linux", "_systemd"),
    ("win32", "_windows"),
];
// gateway.status._gateway_command_subcommand accepted entrypoint tokens.
pub const IDENTITY_ENTRYPOINTS: [&str; 8] = [
    "desktop-gateway.py",
    "gateway.run",
    "gateway/run.py",
    "hermes",
    "hermes-gateway",
    "hermes-gateway.exe",
    "hermes.exe",
    "hermes_cli.main",
];
pub const PROFILE_FLAGS: [&str; 2] = ["-p", "--profile"];
pub const GATEWAY_IDENTITY_VERBS: [&str; 2] = ["run", "restart"];
// Root AGENTS.md / hermes_cli AGENTS.md invariant markers.
pub const ROOT_HX003: &str = "HX003";
pub const SCOPE_BIND_PHRASE: &str = "child spawns) binds the owning profile scope";
pub const SERVICE_HOME_PHRASE: &str =
    "profile's `HERMES_HOME` (and `HOME` for the service user) explicitly";

// Wire-shape pins: key order is the Rust struct field order, which is the
// serde JSON order replayed byte-for-byte by the parity test.
pub const IDENTITY_FACT_KEYS_FIELDS: [&str; 15] = [
    "text_present",
    "subcommand",
    "inline_source",
    "inline_bootstrap",
    "osascript_wrapper",
    "gateway_dedicated_entrypoint",
    "hermes_entrypoint",
    "gateway_token",
    "profile_flag_present",
    "profile_flag_named",
    "current_profile",
    "help_flag",
    "pid_start_time_verified",
    "home_assignment_matches",
    "profile_bound",
];
pub const HANDOFF_FACT_KEYS_FIELDS: [&str; 13] = [
    "pid_valid",
    "externally_supervised",
    "supervisor_self_declared",
    "argv_marker",
    "systemd_owned_any_unit",
    "sigusr1_delivered",
    "old_pid_exited",
    "fresh_pid_registered",
    "fresh_pid_is_old",
    "still_working",
    "force",
    "detach",
    "profile_bound",
];
pub const CHILD_FACT_KEYS_FIELDS: [&str; 14] = [
    "profile_bound",
    "target_home_set",
    "routed_home",
    "multiplex_active",
    "inherit_credentials",
    "hermes_home_pinned",
    "tmpdir_follows_home",
    "launch_residue_stripped",
    "secrets_scrubbed",
    "bridge_markers_stripped",
    "gate_env_stripped",
    "target_secrets_overlaid",
    "bootstrap_tokens_restored",
    "base_is_launch_environ",
];
pub const SHUTDOWN_FACT_KEYS_FIELDS: [&str; 16] = [
    "watchdog_armed",
    "resume_pending_marked",
    "drain_complete",
    "drain_timed_out",
    "remaining_interrupted",
    "runtime_settled",
    "transcripts_flushed",
    "sessions_finalized",
    "pending_messages_flushed",
    "overflow_fifo_flushed",
    "adapters_torn_down",
    "session_dbs_closed",
    "runtime_status_flushed",
    "profile_scope_bound",
    "restart_requested",
    "signal_initiated",
];
pub const UPDATE_FACT_KEYS_FIELDS: [&str; 15] = [
    "git_failed",
    "dep_install_failed",
    "windows",
    "checkout_untouched",
    "dirty_tree",
    "snapshot_id_present",
    "backup_mode_off",
    "all_profiles_snapshotted",
    "head_moved",
    "unexpected_branch",
    "syntax_error_in_pulled_code",
    "rollback_succeeded",
    "verify_fleet_ok",
    "restart_pending",
    "post_commit_failure",
];
pub const SERVICE_FACT_KEYS_FIELDS: [&str; 14] = [
    "platform",
    "s6_running",
    "systemd_unit_present",
    "systemd_main_pid_verified",
    "user_scope",
    "sudo_available",
    "launchd_domain_resolved",
    "launchd_plist_present",
    "launchd_job_loaded",
    "windows_task_present",
    "windows_startup_entry",
    "profile_home_pinned",
    "service_user_resolvable",
    "profile_bound",
];

fn contains(allowed: &[&str], value: &str) -> bool {
    allowed.contains(&value)
}

// --------------------------------------------------------------------------- //
// Family 1 - canonical process identity matchers
// --------------------------------------------------------------------------- //

// The host performs the quote-aware token walk of _gateway_command_subcommand
// (inline-source peel, osascript refusal, dedicated entrypoints, --profile
// strip) and injects the resulting SHAPE. Nothing here re-parses text, so no
// argv substring can launder an identity.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProcessIdentityFacts {
    pub text_present: bool,
    // Canonical subcommand answer: "run", "restart", "stop", ..., or "".
    pub subcommand: String,
    // command_line_runs_inline_source(...).
    pub inline_source: bool,
    // inline_bootstrap_argv(...) resolved this process's OWN argv.
    pub inline_bootstrap: bool,
    // The launchd osascript wrapper owns the real gateway as its child.
    pub osascript_wrapper: bool,
    // gateway/run.py, -m gateway.run, desktop-gateway.py, hermes-gateway(.exe).
    pub gateway_dedicated_entrypoint: bool,
    // hermes / hermes.exe / hermes_cli.main / hermes_cli/main.py.
    pub hermes_entrypoint: bool,
    pub gateway_token: bool,
    pub profile_flag_present: bool,
    pub profile_flag_named: String,
    pub current_profile: String,
    pub help_flag: bool,
    // (pid, start_time) or canonical matcher corroborates liveness.
    pub pid_start_time_verified: bool,
    pub home_assignment_matches: bool,
    // A profile scope is bound for this observation (HX002/HX003).
    pub profile_bound: bool,
}

impl ProcessIdentityFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            text_present: bool_field(raw, "text_present"),
            subcommand: string_field(raw, "subcommand"),
            inline_source: bool_field(raw, "inline_source"),
            inline_bootstrap: bool_field(raw, "inline_bootstrap"),
            osascript_wrapper: bool_field(raw, "osascript_wrapper"),
            gateway_dedicated_entrypoint: bool_field(raw, "gateway_dedicated_entrypoint"),
            hermes_entrypoint: bool_field(raw, "hermes_entrypoint"),
            gateway_token: bool_field(raw, "gateway_token"),
            profile_flag_present: bool_field(raw, "profile_flag_present"),
            profile_flag_named: string_field(raw, "profile_flag_named"),
            current_profile: string_field(raw, "current_profile"),
            help_flag: bool_field(raw, "help_flag"),
            pid_start_time_verified: bool_field(raw, "pid_start_time_verified"),
            home_assignment_matches: bool_field(raw, "home_assignment_matches"),
            profile_bound: bool_field(raw, "profile_bound"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProcessIdentityVerdict {
    // run | runtime | non_gateway | refuse_ambiguous
    pub decision: &'static str,
    // gateway_run | gateway_runtime | other | ambiguous
    pub identity: &'static str,
    pub reason: &'static str,
    pub is_gateway: bool,
    pub hosting_runtime: bool,
}

// Pure canonical-identity verdict. Gate order mirrors the matcher: no text,
// then fail-closed ambiguity checks (a wrapper whose child owns the identity,
// an inline program whose trailing argv is data, a profile flag we cannot bind,
// a conflicting profile claim, a bare "gateway" word, a help probe), then the
// strict `run` answer, the wider runtime answer, and finally non-gateway.
pub fn process_identity_verdict(facts: &ProcessIdentityFacts) -> ProcessIdentityVerdict {
    let result = |decision, identity, reason, is_gateway, hosting_runtime| ProcessIdentityVerdict {
        decision,
        identity,
        reason,
        is_gateway,
        hosting_runtime,
    };
    if !facts.text_present {
        return result("non_gateway", "other", "no_command_line", false, false);
    }
    // The osascript/JXA wrapper's child is the gateway; the wrapper is not.
    if facts.osascript_wrapper {
        return result(
            "refuse_ambiguous",
            "ambiguous",
            "osascript_wrapper_child",
            false,
            false,
        );
    }
    // `python -c <src> ... -m hermes_cli.main gateway run`: trailing argv is the
    // inline program's DATA, unless the inline source bootstraps this process.
    if facts.inline_source && !facts.inline_bootstrap {
        return result(
            "refuse_ambiguous",
            "ambiguous",
            "inline_source_argv_is_data",
            false,
            false,
        );
    }
    // HX003: never infer identity from a substring. A profile flag we cannot
    // bind, or a flag that contradicts the home assignment, is ambiguous.
    if facts.profile_flag_present && !facts.profile_bound {
        return result(
            "refuse_ambiguous",
            "ambiguous",
            "profile_flag_unbound",
            false,
            false,
        );
    }
    if facts.profile_flag_present
        && !facts.profile_flag_named.is_empty()
        && !facts.current_profile.is_empty()
        && !facts
            .profile_flag_named
            .trim()
            .eq_ignore_ascii_case(facts.current_profile.trim())
        && facts.home_assignment_matches
    {
        return result(
            "refuse_ambiguous",
            "ambiguous",
            "profile_home_conflict",
            false,
            false,
        );
    }
    if !facts.hermes_entrypoint && !facts.gateway_dedicated_entrypoint && facts.gateway_token {
        return result(
            "refuse_ambiguous",
            "ambiguous",
            "bare_gateway_token",
            false,
            false,
        );
    }
    if facts.help_flag && !facts.subcommand.is_empty() {
        return result(
            "refuse_ambiguous",
            "ambiguous",
            "help_probe_not_identity",
            false,
            false,
        );
    }
    // Dedicated entrypoints carry no subcommand: they are always a gateway run.
    if facts.gateway_dedicated_entrypoint {
        return result("run", "gateway_run", "dedicated_entrypoint", true, true);
    }
    if facts.subcommand == "run" {
        return result("run", "gateway_run", "canonical_run", true, true);
    }
    if contains(&GATEWAY_IDENTITY_VERBS, &facts.subcommand) {
        return result(
            "runtime",
            "gateway_runtime",
            "runtime_hosting_verb",
            false,
            true,
        );
    }
    result("non_gateway", "other", "no_gateway_identity", false, false)
}

// --------------------------------------------------------------------------- //
// Family 2 - supervised restart handoff
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RestartHandoffFacts {
    pub pid_valid: bool,
    // identify(supervisor) != manual, or the --external-supervisor argv marker.
    pub externally_supervised: bool,
    pub supervisor_self_declared: bool,
    pub argv_marker: bool,
    // MainPID-verified systemd ownership under ANY unit name.
    pub systemd_owned_any_unit: bool,
    pub sigusr1_delivered: bool,
    pub old_pid_exited: bool,
    pub fresh_pid_registered: bool,
    pub fresh_pid_is_old: bool,
    // leave_restart_pending(...): the old gateway is still draining.
    pub still_working: bool,
    pub force: bool,
    pub detach: bool,
    pub profile_bound: bool,
}

impl RestartHandoffFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            pid_valid: bool_field(raw, "pid_valid"),
            externally_supervised: bool_field(raw, "externally_supervised"),
            supervisor_self_declared: bool_field(raw, "supervisor_self_declared"),
            argv_marker: bool_field(raw, "argv_marker"),
            systemd_owned_any_unit: bool_field(raw, "systemd_owned_any_unit"),
            sigusr1_delivered: bool_field(raw, "sigusr1_delivered"),
            old_pid_exited: bool_field(raw, "old_pid_exited"),
            fresh_pid_registered: bool_field(raw, "fresh_pid_registered"),
            fresh_pid_is_old: bool_field(raw, "fresh_pid_is_old"),
            still_working: bool_field(raw, "still_working"),
            force: bool_field(raw, "force"),
            detach: bool_field(raw, "detach"),
            profile_bound: bool_field(raw, "profile_bound"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestartHandoffVerdict {
    // refuse_unbound | refuse_invalid_pid | refuse_service_managed |
    // handoff_pending | refuse_handoff_failed | handoff_verified |
    // sigusr1_handoff | manual_stop_foreground
    pub decision: &'static str,
    pub handoff: bool,
    pub spawn_foreground: bool,
    // "" | SIGUSR1
    pub signal: &'static str,
    pub reason: &'static str,
}

// Pure restart handoff decision. A supervisor-owned gateway is handed back via
// SIGUSR1 and verified by a FRESH supervised PID; the bare exit is never
// success. On either failure branch we refuse (exit 1), never fall through to
// SIGTERM + foreground run_gateway, which would stamp this CLI's PID and wedge
// every KeepAlive respawn. Systemd ownership under any unit name is refused
// outright; an unbound profile or invalid PID fails closed.
pub fn restart_handoff_verdict(facts: &RestartHandoffFacts) -> RestartHandoffVerdict {
    let result = |decision, handoff, spawn_foreground, signal, reason| RestartHandoffVerdict {
        decision,
        handoff,
        spawn_foreground,
        signal,
        reason,
    };
    if !facts.pid_valid {
        return result("refuse_invalid_pid", false, false, "", "pid_not_checkable");
    }
    if !facts.profile_bound {
        return result(
            "refuse_unbound",
            false,
            false,
            "",
            "restart_without_profile_scope",
        );
    }
    if facts.systemd_owned_any_unit {
        return result(
            "refuse_service_managed",
            false,
            false,
            "",
            "restart_through_unit",
        );
    }
    if facts.externally_supervised {
        if !facts.sigusr1_delivered {
            if facts.still_working {
                return result(
                    "handoff_pending",
                    true,
                    false,
                    "SIGUSR1",
                    "old_gateway_still_draining",
                );
            }
            return result(
                "refuse_handoff_failed",
                true,
                false,
                "SIGUSR1",
                "sigusr1_not_delivered",
            );
        }
        if facts.fresh_pid_registered && !facts.fresh_pid_is_old {
            return result(
                "handoff_verified",
                true,
                false,
                "SIGUSR1",
                "fresh_supervised_pid",
            );
        }
        if facts.still_working {
            return result(
                "handoff_pending",
                true,
                false,
                "SIGUSR1",
                "supervisor_relaunch_pending",
            );
        }
        return result(
            "refuse_handoff_failed",
            true,
            false,
            "SIGUSR1",
            "supervisor_did_not_relaunch",
        );
    }
    result("manual_stop_foreground", false, true, "", "manual_fallback")
}

// --------------------------------------------------------------------------- //
// Family 3 - child env construction with profile scope
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ChildEnvFacts {
    pub profile_bound: bool,
    pub target_home_set: bool,
    // target != get_routing_process_hermes_home().
    pub routed_home: bool,
    pub multiplex_active: bool,
    pub inherit_credentials: bool,
    pub hermes_home_pinned: bool,
    // apply_scratch_tmp_env follows the served home.
    pub tmpdir_follows_home: bool,
    // strip_launch_profile_env removed the launch .env / TERMINAL_* residue.
    pub launch_residue_stripped: bool,
    // _scrub_credentials(inherit_credentials=False) removed every provider key.
    pub secrets_scrubbed: bool,
    // YAML-bridge markers kept only for the own-profile child.
    pub bridge_markers_stripped: bool,
    // strip_profile_gate_env removed inherited authorization gates.
    pub gate_env_stripped: bool,
    // The TARGET profile's own secrets were overlaid (never a sibling's).
    pub target_secrets_overlaid: bool,
    // Bootstrap tokens restored for an own-profile credentialed child.
    pub bootstrap_tokens_restored: bool,
    // base is None -> the snapshot came from the launch environ.
    pub base_is_launch_environ: bool,
}

impl ChildEnvFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            profile_bound: bool_field(raw, "profile_bound"),
            target_home_set: bool_field(raw, "target_home_set"),
            routed_home: bool_field(raw, "routed_home"),
            multiplex_active: bool_field(raw, "multiplex_active"),
            inherit_credentials: bool_field(raw, "inherit_credentials"),
            hermes_home_pinned: bool_field(raw, "hermes_home_pinned"),
            tmpdir_follows_home: bool_field(raw, "tmpdir_follows_home"),
            launch_residue_stripped: bool_field(raw, "launch_residue_stripped"),
            secrets_scrubbed: bool_field(raw, "secrets_scrubbed"),
            bridge_markers_stripped: bool_field(raw, "bridge_markers_stripped"),
            gate_env_stripped: bool_field(raw, "gate_env_stripped"),
            target_secrets_overlaid: bool_field(raw, "target_secrets_overlaid"),
            bootstrap_tokens_restored: bool_field(raw, "bootstrap_tokens_restored"),
            base_is_launch_environ: bool_field(raw, "base_is_launch_environ"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChildEnvVerdict {
    // refuse_unbound | refuse_home_pin | refuse_launch_residue |
    // refuse_secret_scrub | refuse_gate_env | refuse_credential_source |
    // refuse_bootstrap_token | spawn_scoped | spawn_own_profile
    pub decision: &'static str,
    pub spawn: bool,
    pub reason: &'static str,
}

// Pure child-env decision, mirroring served_profile_child_env. A routed child
// drops the launch profile's residue, scrubs EVERY credential regardless of
// provenance, drops inherited gate env and bridge markers, and pins the target
// home (with TMPDIR). A credentialed child needs the target's own scope (or an
// explicit target home); under multiplex neither means UnscopedSecretError.
pub fn child_env_verdict(facts: &ChildEnvFacts) -> ChildEnvVerdict {
    let result = |decision, spawn, reason| ChildEnvVerdict {
        decision,
        spawn,
        reason,
    };
    // Fail closed: minting with the launch environ under multiplex signs in as
    // the wrong profile. The binding must exist OR an explicit target home.
    if facts.multiplex_active
        && facts.inherit_credentials
        && !facts.target_home_set
        && (!facts.profile_bound || !facts.target_secrets_overlaid)
    {
        return result(
            "refuse_unbound",
            false,
            "no_target_no_scope_under_multiplex",
        );
    }
    if !facts.hermes_home_pinned || !facts.tmpdir_follows_home {
        return result("refuse_home_pin", false, "target_home_not_pinned");
    }
    if facts.routed_home {
        if !facts.launch_residue_stripped {
            return result("refuse_launch_residue", false, "launch_env_residue");
        }
        if !facts.secrets_scrubbed {
            return result("refuse_secret_scrub", false, "unprovenance_scrub_missing");
        }
        if !facts.gate_env_stripped || !facts.bridge_markers_stripped {
            return result("refuse_gate_env", false, "inherited_gate_or_bridge_marker");
        }
        if facts.inherit_credentials && !facts.target_secrets_overlaid {
            return result(
                "refuse_credential_source",
                false,
                "target_secrets_not_overlaid",
            );
        }
        return result("spawn_scoped", true, "routed_profile_env_scoped");
    }
    if facts.inherit_credentials {
        if !facts.target_secrets_overlaid && !facts.profile_bound {
            return result("refuse_credential_source", false, "no_credential_scope");
        }
        if !facts.bootstrap_tokens_restored && facts.base_is_launch_environ {
            return result("refuse_bootstrap_token", false, "bootstrap_token_missing");
        }
    }
    result("spawn_own_profile", true, "own_profile_env")
}

// --------------------------------------------------------------------------- //
// Family 4 - shutdown ordering and flush obligations
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ShutdownFacts {
    pub watchdog_armed: bool,
    // Marked BEFORE the drain wait, so a service-manager kill is recoverable.
    pub resume_pending_marked: bool,
    pub drain_complete: bool,
    pub drain_timed_out: bool,
    pub remaining_interrupted: bool,
    pub runtime_settled: bool,
    pub transcripts_flushed: bool,
    pub sessions_finalized: bool,
    pub pending_messages_flushed: bool,
    pub overflow_fifo_flushed: bool,
    pub adapters_torn_down: bool,
    pub session_dbs_closed: bool,
    pub runtime_status_flushed: bool,
    // Finalize/exit run under the owning profile's scope, never the launch one.
    pub profile_scope_bound: bool,
    pub restart_requested: bool,
    pub signal_initiated: bool,
}

impl ShutdownFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            watchdog_armed: bool_field(raw, "watchdog_armed"),
            resume_pending_marked: bool_field(raw, "resume_pending_marked"),
            drain_complete: bool_field(raw, "drain_complete"),
            drain_timed_out: bool_field(raw, "drain_timed_out"),
            remaining_interrupted: bool_field(raw, "remaining_interrupted"),
            runtime_settled: bool_field(raw, "runtime_settled"),
            transcripts_flushed: bool_field(raw, "transcripts_flushed"),
            sessions_finalized: bool_field(raw, "sessions_finalized"),
            pending_messages_flushed: bool_field(raw, "pending_messages_flushed"),
            overflow_fifo_flushed: bool_field(raw, "overflow_fifo_flushed"),
            adapters_torn_down: bool_field(raw, "adapters_torn_down"),
            session_dbs_closed: bool_field(raw, "session_dbs_closed"),
            runtime_status_flushed: bool_field(raw, "runtime_status_flushed"),
            profile_scope_bound: bool_field(raw, "profile_scope_bound"),
            restart_requested: bool_field(raw, "restart_requested"),
            signal_initiated: bool_field(raw, "signal_initiated"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShutdownVerdict {
    // refuse_unbound | arm_watchdog | mark_resume_pending | drain_active_work |
    // interrupt_remaining_work | settle_runtime | finalize_agents |
    // release_runtime_state | close_session_dbs | persist_exit_state | exit_ready
    pub decision: &'static str,
    pub next_phase: &'static str,
    pub flush_required: bool,
    pub may_exit: bool,
    // -1 while not ready; 1 for signal-initiated shutdown without restart; else 0.
    pub exit_code: i64,
}

// Pure shutdown phase gate: the FIRST unmet obligation is the next phase. The
// order is exactly _stop_impl (watchdog, resume-pending mark, bounded drain,
// conditional interrupt, settle, finalize+flush, release, close DBs, persist
// status). A finalize that is not bound to the owning profile fails closed;
// no exit is allowed until every flush is observable.
pub fn shutdown_verdict(facts: &ShutdownFacts) -> ShutdownVerdict {
    let result = |decision, next_phase, flush_required, reason_code| ShutdownVerdict {
        decision,
        next_phase,
        flush_required,
        may_exit: false,
        exit_code: reason_code,
    };
    if !facts.profile_scope_bound {
        return result("refuse_unbound", "none", false, -1);
    }
    if !facts.watchdog_armed {
        return result("arm_watchdog", "_stop_impl", false, -1);
    }
    if !facts.resume_pending_marked {
        return result("mark_resume_pending", "_stop_drain_active_work", false, -1);
    }
    if !facts.drain_complete {
        return result("drain_active_work", "_stop_drain_active_work", false, -1);
    }
    if facts.drain_timed_out && !facts.remaining_interrupted {
        return result(
            "interrupt_remaining_work",
            "_stop_interrupt_remaining_work",
            false,
            -1,
        );
    }
    if !facts.runtime_settled {
        return result("settle_runtime", "settle_gateway_runtime", false, -1);
    }
    if !facts.transcripts_flushed || !facts.sessions_finalized {
        return result(
            "finalize_agents",
            "_stop_finalize_agents_and_adapters",
            true,
            -1,
        );
    }
    if !facts.pending_messages_flushed || !facts.overflow_fifo_flushed || !facts.adapters_torn_down
    {
        return result(
            "release_runtime_state",
            "_stop_release_runtime_state",
            true,
            -1,
        );
    }
    if !facts.session_dbs_closed {
        return result(
            "close_session_dbs",
            "_stop_quiesce_and_close_session_dbs",
            true,
            -1,
        );
    }
    if !facts.runtime_status_flushed {
        return result("persist_exit_state", "_stop_persist_exit_state", true, -1);
    }
    ShutdownVerdict {
        decision: "exit_ready",
        next_phase: "stop_return",
        flush_required: false,
        may_exit: true,
        exit_code: if facts.signal_initiated && !facts.restart_requested {
            1
        } else {
            0
        },
    }
}

// --------------------------------------------------------------------------- //
// Family 5 - update snapshot / apply / rollback / verify gates
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct UpdateGateFacts {
    pub git_failed: bool,
    pub dep_install_failed: bool,
    pub windows: bool,
    // git reported an untouched checkout (no user bytes to bury).
    pub checkout_untouched: bool,
    pub dirty_tree: bool,
    pub snapshot_id_present: bool,
    // updates.pre_update_backup: off / --no-backup (stage skipped, not failed).
    pub backup_mode_off: bool,
    // One identical file set for EVERY profile, never partial or tiered.
    pub all_profiles_snapshotted: bool,
    pub head_moved: bool,
    pub unexpected_branch: bool,
    pub syntax_error_in_pulled_code: bool,
    pub rollback_succeeded: bool,
    pub verify_fleet_ok: bool,
    pub restart_pending: bool,
    pub post_commit_failure: bool,
}

impl UpdateGateFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            git_failed: bool_field(raw, "git_failed"),
            dep_install_failed: bool_field(raw, "dep_install_failed"),
            windows: bool_field(raw, "windows"),
            checkout_untouched: bool_field(raw, "checkout_untouched"),
            dirty_tree: bool_field(raw, "dirty_tree"),
            snapshot_id_present: bool_field(raw, "snapshot_id_present"),
            backup_mode_off: bool_field(raw, "backup_mode_off"),
            all_profiles_snapshotted: bool_field(raw, "all_profiles_snapshotted"),
            head_moved: bool_field(raw, "head_moved"),
            unexpected_branch: bool_field(raw, "unexpected_branch"),
            syntax_error_in_pulled_code: bool_field(raw, "syntax_error_in_pulled_code"),
            rollback_succeeded: bool_field(raw, "rollback_succeeded"),
            verify_fleet_ok: bool_field(raw, "verify_fleet_ok"),
            restart_pending: bool_field(raw, "restart_pending"),
            post_commit_failure: bool_field(raw, "post_commit_failure"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateGateVerdict {
    // refuse_dirty_tree | refuse_zip_fallback | zip_fallback | refuse_snapshot |
    // refuse_partial_snapshot | refuse_unexpected_branch | refuse_head_unchanged |
    // rolled_back | refuse_rollback_failed | verify_failed | restart_pending |
    // update_verified
    pub decision: &'static str,
    pub stage: &'static str,
    pub may_proceed: bool,
    pub rollback: bool,
    pub reason: &'static str,
}

// Pure update gate. The ZIP fallback fires only when git itself failed on
// Windows from an untouched checkout; a dependency-install failure or a dirty
// tree can never justify clobbering top-level entries. Snapshots are all-or-
// nothing (backup off is a SKIPPED stage). A syntax error in pulled code rolls
// back before any restart; fleet verification runs on the success path only,
// and a post-commit failure is owed a follow-up with exit 0.
pub fn update_gate_verdict(facts: &UpdateGateFacts) -> UpdateGateVerdict {
    let result = |decision, stage, may_proceed, rollback, reason| UpdateGateVerdict {
        decision,
        stage,
        may_proceed,
        rollback,
        reason,
    };
    if facts.dirty_tree && !facts.checkout_untouched {
        return result(
            "refuse_dirty_tree",
            "snapshot",
            false,
            false,
            "unknown_dirtiness",
        );
    }
    if facts.git_failed || facts.dep_install_failed {
        if facts.git_failed
            && facts.windows
            && facts.checkout_untouched
            && !facts.dep_install_failed
        {
            return result(
                "zip_fallback",
                "apply",
                true,
                false,
                "windows_git_file_io_broken",
            );
        }
        return result(
            "refuse_zip_fallback",
            "apply",
            false,
            false,
            "zip_preconditions_unmet",
        );
    }
    if !facts.snapshot_id_present && !facts.backup_mode_off {
        return result(
            "refuse_snapshot",
            "snapshot",
            false,
            false,
            "requested_backup_missing",
        );
    }
    if !facts.all_profiles_snapshotted && !facts.backup_mode_off {
        return result(
            "refuse_partial_snapshot",
            "snapshot",
            false,
            false,
            "partial_snapshot",
        );
    }
    if facts.unexpected_branch {
        return result(
            "refuse_unexpected_branch",
            "apply",
            false,
            false,
            "branch_not_pinned",
        );
    }
    if !facts.head_moved {
        return result(
            "refuse_head_unchanged",
            "apply",
            false,
            false,
            "code_did_not_move",
        );
    }
    if facts.syntax_error_in_pulled_code {
        if facts.rollback_succeeded {
            return result(
                "rolled_back",
                "rollback",
                false,
                true,
                "pre_pull_sha_restored",
            );
        }
        return result(
            "refuse_rollback_failed",
            "rollback",
            false,
            true,
            "broken_tree_not_restored",
        );
    }
    if !facts.verify_fleet_ok {
        return result(
            "verify_failed",
            "verify",
            true,
            false,
            "post_commit_followup_owed",
        );
    }
    if facts.restart_pending {
        return result(
            "restart_pending",
            "verify",
            true,
            false,
            "fleet_restart_followup_owed",
        );
    }
    if facts.post_commit_failure {
        return result(
            "verify_failed",
            "report",
            true,
            false,
            "post_commit_followup_owed",
        );
    }
    result("update_verified", "report", true, false, "verified")
}

// --------------------------------------------------------------------------- //
// Family 6 - service-manager command selection per platform
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ServiceCommandFacts {
    // linux | darwin | win32 | android | other.
    pub platform: String,
    pub s6_running: bool,
    pub systemd_unit_present: bool,
    // MainPID verified; a bare .service cgroup proves nothing.
    pub systemd_main_pid_verified: bool,
    pub user_scope: bool,
    pub sudo_available: bool,
    pub launchd_domain_resolved: bool,
    pub launchd_plist_present: bool,
    pub launchd_job_loaded: bool,
    pub windows_task_present: bool,
    pub windows_startup_entry: bool,
    // HERMES_HOME (and HOME for the service user) carried explicitly.
    pub profile_home_pinned: bool,
    pub service_user_resolvable: bool,
    pub profile_bound: bool,
}

impl ServiceCommandFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            platform: string_field(raw, "platform"),
            s6_running: bool_field(raw, "s6_running"),
            systemd_unit_present: bool_field(raw, "systemd_unit_present"),
            systemd_main_pid_verified: bool_field(raw, "systemd_main_pid_verified"),
            user_scope: bool_field(raw, "user_scope"),
            sudo_available: bool_field(raw, "sudo_available"),
            launchd_domain_resolved: bool_field(raw, "launchd_domain_resolved"),
            launchd_plist_present: bool_field(raw, "launchd_plist_present"),
            launchd_job_loaded: bool_field(raw, "launchd_job_loaded"),
            windows_task_present: bool_field(raw, "windows_task_present"),
            windows_startup_entry: bool_field(raw, "windows_startup_entry"),
            profile_home_pinned: bool_field(raw, "profile_home_pinned"),
            service_user_resolvable: bool_field(raw, "service_user_resolvable"),
            profile_bound: bool_field(raw, "profile_bound"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceCommandVerdict {
    // refuse_unbound | refuse_home_unpinned | refuse_unverified_owner |
    // refuse_unsupported_platform | s6_start | systemd_restart |
    // launchctl_kickstart | launchctl_bootstrap | schtasks_run | no_supervisor
    pub decision: &'static str,
    pub backend: &'static str,
    // Canonical command template; the host injects the unit/label/task name.
    pub command: &'static str,
    pub may_start: bool,
    pub reason: &'static str,
}

// Pure service-manager selection. The platform table is the one in
// discover_existing_gateway_service (s6 wins before the platform map). A
// supervisor starts with an empty environment, so an unpinned profile home or
// an unresolvable service user fails closed. systemd ownership is by verified
// MainPID, never a bare .service cgroup; launchd resolves gui/<uid> then
// user/<uid>, never a ~/Library/LaunchAgents glob; Windows uses Scheduled Task,
// with the Startup-folder entry as an unmanaged start.
pub fn service_command_verdict(facts: &ServiceCommandFacts) -> ServiceCommandVerdict {
    let result = |decision, backend, command, may_start, reason| ServiceCommandVerdict {
        decision,
        backend,
        command,
        may_start,
        reason,
    };
    if !facts.profile_bound {
        return result(
            "refuse_unbound",
            "none",
            "",
            false,
            "service_without_profile_scope",
        );
    }
    if !facts.profile_home_pinned || !facts.service_user_resolvable {
        return result(
            "refuse_home_unpinned",
            "none",
            "",
            false,
            "empty_supervisor_environment",
        );
    }
    if facts.s6_running {
        return result("s6_start", "s6", "s6 start", true, "s6_supervisor");
    }
    match facts.platform.as_str() {
        "linux" => {
            if !facts.systemd_unit_present {
                return result("no_supervisor", "none", "", true, "unmanaged_start");
            }
            if !facts.systemd_main_pid_verified {
                return result(
                    "refuse_unverified_owner",
                    "systemd",
                    "",
                    false,
                    "main_pid_not_verified",
                );
            }
            let command = if facts.user_scope {
                "systemctl --user restart"
            } else if facts.sudo_available {
                "sudo -n systemctl restart"
            } else {
                "systemctl restart"
            };
            result(
                "systemd_restart",
                "systemd",
                command,
                true,
                "verified_unit_owner",
            )
        }
        "darwin" => {
            if facts.launchd_domain_resolved && facts.launchd_job_loaded {
                result(
                    "launchctl_kickstart",
                    "launchd",
                    "launchctl kickstart",
                    true,
                    "resolved_domain",
                )
            } else if facts.launchd_plist_present && facts.launchd_domain_resolved {
                result(
                    "launchctl_bootstrap",
                    "launchd",
                    "launchctl bootstrap",
                    true,
                    "load_new_job",
                )
            } else {
                result("no_supervisor", "none", "", true, "unmanaged_start")
            }
        }
        "win32" => {
            if facts.windows_task_present {
                result(
                    "schtasks_run",
                    "windows",
                    "schtasks.exe /Run /TN",
                    true,
                    "scheduled_task",
                )
            } else if facts.windows_startup_entry {
                result(
                    "no_supervisor",
                    "none",
                    "",
                    true,
                    "startup_folder_no_manager",
                )
            } else {
                result("no_supervisor", "none", "", true, "unmanaged_start")
            }
        }
        "android" => result("no_supervisor", "none", "", true, "no_supervisor_platform"),
        _ => result(
            "refuse_unsupported_platform",
            "none",
            "",
            false,
            "platform_not_in_table",
        ),
    }
}

// --------------------------------------------------------------------------- //
// Wire helpers
// --------------------------------------------------------------------------- //

fn string_field(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn bool_field(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

// --------------------------------------------------------------------------- //
// Unit tests (no fixtures, no I/O)
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_identity_fails_closed() {
        let facts = ProcessIdentityFacts {
            text_present: true,
            inline_source: true,
            subcommand: "run".to_string(),
            gateway_dedicated_entrypoint: true,
            ..ProcessIdentityFacts::default()
        };
        let verdict = process_identity_verdict(&facts);
        assert_eq!(verdict.decision, "refuse_ambiguous");
        assert!(!verdict.is_gateway);
    }

    #[test]
    fn bare_gateway_word_is_never_an_identity() {
        let facts = ProcessIdentityFacts {
            text_present: true,
            gateway_token: true,
            ..ProcessIdentityFacts::default()
        };
        assert_eq!(
            process_identity_verdict(&facts).decision,
            "refuse_ambiguous"
        );
    }

    #[test]
    fn canonical_run_is_a_gateway() {
        let facts = ProcessIdentityFacts {
            text_present: true,
            hermes_entrypoint: true,
            subcommand: "run".to_string(),
            profile_bound: true,
            ..ProcessIdentityFacts::default()
        };
        let verdict = process_identity_verdict(&facts);
        assert_eq!(verdict.decision, "run");
        assert!(verdict.is_gateway && verdict.hosting_runtime);
    }

    #[test]
    fn supervised_restart_never_spawns_foreground() {
        let facts = RestartHandoffFacts {
            pid_valid: true,
            profile_bound: true,
            externally_supervised: true,
            sigusr1_delivered: true,
            fresh_pid_registered: true,
            ..RestartHandoffFacts::default()
        };
        let verdict = restart_handoff_verdict(&facts);
        assert_eq!(verdict.decision, "handoff_verified");
        assert!(!verdict.spawn_foreground);
        assert_eq!(verdict.signal, "SIGUSR1");
    }

    #[test]
    fn failed_handoff_never_falls_back_to_foreground() {
        let facts = RestartHandoffFacts {
            pid_valid: true,
            profile_bound: true,
            externally_supervised: true,
            argv_marker: true,
            ..RestartHandoffFacts::default()
        };
        let verdict = restart_handoff_verdict(&facts);
        assert_eq!(verdict.decision, "refuse_handoff_failed");
        assert!(!verdict.spawn_foreground);
    }

    #[test]
    fn unbound_restart_is_refused() {
        let facts = RestartHandoffFacts {
            pid_valid: true,
            ..RestartHandoffFacts::default()
        };
        assert_eq!(restart_handoff_verdict(&facts).decision, "refuse_unbound");
    }

    #[test]
    fn multiplex_child_without_scope_fails_closed() {
        let facts = ChildEnvFacts {
            multiplex_active: true,
            inherit_credentials: true,
            base_is_launch_environ: true,
            ..ChildEnvFacts::default()
        };
        assert_eq!(child_env_verdict(&facts).decision, "refuse_unbound");
    }

    #[test]
    fn routed_child_requires_full_scrub() {
        let facts = ChildEnvFacts {
            profile_bound: true,
            target_home_set: true,
            routed_home: true,
            multiplex_active: true,
            hermes_home_pinned: true,
            tmpdir_follows_home: true,
            launch_residue_stripped: true,
            secrets_scrubbed: false,
            bridge_markers_stripped: true,
            gate_env_stripped: true,
            ..ChildEnvFacts::default()
        };
        assert_eq!(child_env_verdict(&facts).decision, "refuse_secret_scrub");
    }

    #[test]
    fn shutdown_waits_for_every_flush() {
        let facts = ShutdownFacts {
            profile_scope_bound: true,
            watchdog_armed: true,
            resume_pending_marked: true,
            drain_complete: true,
            runtime_settled: true,
            transcripts_flushed: true,
            sessions_finalized: true,
            pending_messages_flushed: true,
            overflow_fifo_flushed: true,
            adapters_torn_down: true,
            session_dbs_closed: true,
            runtime_status_flushed: false,
            ..ShutdownFacts::default()
        };
        assert_eq!(shutdown_verdict(&facts).decision, "persist_exit_state");
    }

    #[test]
    fn zip_fallback_requires_git_failure_and_clean_tree() {
        let facts = UpdateGateFacts {
            git_failed: true,
            windows: true,
            checkout_untouched: true,
            ..UpdateGateFacts::default()
        };
        assert_eq!(update_gate_verdict(&facts).decision, "zip_fallback");
    }

    #[test]
    fn dependency_install_failure_never_triggers_zip_fallback() {
        let facts = UpdateGateFacts {
            git_failed: false,
            dep_install_failed: true,
            windows: true,
            checkout_untouched: true,
            ..UpdateGateFacts::default()
        };
        assert_eq!(update_gate_verdict(&facts).decision, "refuse_zip_fallback");
    }

    #[test]
    fn partial_snapshot_is_refused() {
        let facts = UpdateGateFacts {
            git_failed: false,
            snapshot_id_present: true,
            all_profiles_snapshotted: false,
            head_moved: true,
            ..UpdateGateFacts::default()
        };
        assert_eq!(
            update_gate_verdict(&facts).decision,
            "refuse_partial_snapshot"
        );
    }

    #[test]
    fn unpinned_service_home_fails_closed() {
        let facts = ServiceCommandFacts {
            platform: "linux".to_string(),
            profile_bound: true,
            profile_home_pinned: false,
            ..ServiceCommandFacts::default()
        };
        assert_eq!(
            service_command_verdict(&facts).decision,
            "refuse_home_unpinned"
        );
    }

    #[test]
    fn systemd_requires_verified_main_pid() {
        let facts = ServiceCommandFacts {
            platform: "linux".to_string(),
            profile_bound: true,
            profile_home_pinned: true,
            service_user_resolvable: true,
            systemd_unit_present: true,
            systemd_main_pid_verified: false,
            ..ServiceCommandFacts::default()
        };
        assert_eq!(
            service_command_verdict(&facts).decision,
            "refuse_unverified_owner"
        );
    }

    #[test]
    fn platform_table_selects_launchd() {
        let facts = ServiceCommandFacts {
            platform: "darwin".to_string(),
            profile_bound: true,
            profile_home_pinned: true,
            service_user_resolvable: true,
            launchd_domain_resolved: true,
            launchd_job_loaded: true,
            ..ServiceCommandFacts::default()
        };
        let verdict = service_command_verdict(&facts);
        assert_eq!(verdict.decision, "launchctl_kickstart");
        assert_eq!(verdict.backend, "launchd");
    }
}
