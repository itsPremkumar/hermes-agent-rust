//! Pure decision core for cron SCHEDULER LIFECYCLE / SAFETY.
//!
//! Rust port of the decision layers of:
//!
//! * `cron/lifecycle_guard.py` â€” gateway lifecycle command refusal and the
//!   SIGTERM-respawn hardening (`contains_gateway_lifecycle_command`,
//!   `contains_host_interpreter_kill`, `_targets_gateway_pid`, the bounded
//!   referenced-script walk and `check_gateway_lifecycle`).
//! * `cron/scheduler_tick.py::tick` / `_tick_admitted`, `cron/scheduler.py`
//!   (`_get_lock_paths`, `_acquire_tick_lock`, `_submit_with_guard`,
//!   `_launch_external_cron_worker`) and `cron/scheduler_gateway_gate.py` â€”
//!   per-home tick admission, at-most-once slot accounting, headless refusal
//!   and child-spawn environment scoping.
//! * `cron/AGENTS.md` and root `AGENTS.md` (HX002/HX005) â€” the ticker binds
//!   each served profile's scope for the whole tick; an unbound read of a
//!   secondary profile leaks launch credentials, so it is refused outright.
//! * `cron/jobs.py` / `cron/missed_runs.py` / `cron/jobs_time.py` â€” misfire
//!   classification, catch-up windows and the pinned-timezone repair rule.
//! * `rust/hermes_backend/src/cron_runtime.rs` â€” the EXISTING live scheduler
//!   skeleton. This module is additive and does NOT duplicate its due-scan or
//!   delivery state machine. See "Binding verdicts" below.
//!
//! # Purity
//!
//! No clock, environment, filesystem, config, store, socket, process or thread
//! read. Every fact (lock state, gateway discovery state, parsed command
//! shape, profile scopes, ledger hits, offsets, child env contents) is
//! injected by the caller. Nothing here spawns a worker, signals a process or
//! advances a schedule.
//!
//! # Binding verdicts to `cron_runtime.rs`
//!
//! The live scheduler owns the clock, store and delivery sink. A real host
//! binds these verdicts at the existing seams, never by importing this module
//! into the tick loop's hot path:
//!
//! * [`tick_admission`] gates `cron_runtime::run_tick` / `evaluate_tick`: only
//!   `admit` may open the store; every other verdict returns the tick's zero
//!   without touching `next_run_at` or the executions ledger.
//! * [`slot_claim_verdict`] gates each `DeliveryPlan` produced by
//!   `run_tick`: only `claim_and_fire` / `manual_admit` may reach the sink;
//!   `duplicate_completed`, `restore_once`, `hold_in_flight` and
//!   `skip_catch_up_off` are fail-closed drops with a diagnostic.
//! * [`lifecycle_command_verdict`] gates job creation and command execution
//!   before any cron spec is persisted (the Python `check_gateway_lifecycle`
//!   door) and before a terminal tool runs a command.
//! * [`misfire_verdict`] supplies the `lateness` class and the DST-adjusted
//!   slot to the tick's pre-run advance; the repair action tells the host
//!   whether `cron_runtime`'s deliberately-unported timezone repair may run.
//! * [`spawn_env_verdict`] gates `_launch_external_cron_worker` equivalent:
//!   only `spawn` may create a child, and only with the pinned, scrubbed env.
//!
//! Fixtures: `migration/fixtures/gateway_cron_lifecycle.json` (generator
//! `migration/gen_gateway_cron_lifecycle_fixtures.py`).

use serde::Serialize;
use serde_json::Value;

// --------------------------------------------------------------------------- #
// Pinned Python defaults (asserted against the sources by the generator)
// --------------------------------------------------------------------------- #

/// `cron/scheduler.py::_get_lock_paths`: `<home>/cron/.tick.lock`.
pub const TICK_LOCK_DIR: &str = "cron";
pub const TICK_LOCK_FILE: &str = ".tick.lock";
/// `cron/scheduler_gateway_gate._HEADLESS_PROBE_TIMEOUT_S`.
pub const HEADLESS_PROBE_TIMEOUT_S: f64 = 5.0;
/// Branch A's optional Windows launcher suffixes (`lifecycle_guard.py`).
pub const LAUNCHER_SUFFIXES: [&str; 5] = ["exe", "cmd", "bat", "com", "ps1"];
/// Branch A: `hermes gateway <verb>`; `start` is deliberately excluded (a
/// sibling-profile start from inside a gateway is benign).
pub const HERMES_GATEWAY_BLOCK_VERBS: [&str; 3] = ["restart", "stop", "uninstall"];
/// Branch A2: `hermes -p <profile> gateway <verb>` (self-target only).
pub const PROFILE_FLAG_BLOCK_VERBS: [&str; 2] = ["restart", "stop"];
/// Branch B: launchctl verbs paired with a `hermes[.-]gateway` label.
pub const LAUNCHCTL_LIFECYCLE_VERBS: [&str; 10] = [
    "kickstart",
    "unload",
    "load",
    "stop",
    "restart",
    "submit",
    "bootstrap",
    "bootout",
    "remove",
    "disable",
];
/// `_LAUNCHCTL_LIFECYCLE_VERBS_RE`: the order-independent companion (verb
/// anywhere AND label anywhere); note `kill` here, absent from the main regex.
pub const LAUNCHCTL_SPLIT_VERBS: [&str; 9] = [
    "kickstart",
    "unload",
    "load",
    "stop",
    "restart",
    "bootout",
    "kill",
    "disable",
    "remove",
];
/// `contains_launchctl_submit_command`: label-independent, because a NEW
/// keepalive job's label is attacker-chosen (laundered restart, #62891).
pub const LAUNCHCTL_NEW_JOB_VERBS: [&str; 2] = ["submit", "bootstrap"];
/// Branch C: `systemctl <verb> â€¦ hermes[.-]gateway` (here `start` IS included).
pub const SYSTEMCTL_BLOCK_VERBS: [&str; 3] = ["restart", "stop", "start"];
/// Branch D: process killers paired with both `hermes` and `gateway` tokens.
pub const PROCESS_KILL_VERBS: [&str; 4] = ["kill", "pkill", "taskkill", "stop-process"];
/// Branch E: killers aimed at the interpreter image hosting the gateway.
pub const NAME_KILLERS: [&str; 4] = ["killall", "pkill", "stop-process", "taskkill"];
/// Branch E: name-derived PID feeds (`pgrep python | xargs kill`).
pub const NAME_ENUMERATORS: [&str; 3] = ["get-process", "pgrep", "pidof"];
/// `_NONLETHAL_KILL_SIGNALS`: signal 0 / SIGUSR2 probes signal nothing lethal.
pub const NONLETHAL_SIGNALS: [&str; 2] = ["0", "USR2"];
/// `cron/worker_bootstrap.py::WORKER_MARKER`.
pub const WORKER_MARKER: &str = "_HERMES_CRON_WORKER_BOOT";
/// Presence vars popped from the worker env (`_launch_external_cron_worker`).
pub const PRESENCE_VARS: [&str; 3] = [
    "HERMES_INTERACTIVE",
    "HERMES_GATEWAY_SESSION",
    "HERMES_EXEC_ASK",
];
/// `_LifecycleScanBudget` whole-walk caps.
pub const MAX_SCAN_BYTES: usize = 1024 * 1024;
pub const MAX_SCAN_LINES: usize = 16_384;
pub const MAX_SCAN_LINE_BYTES: usize = 64 * 1024;
pub const MAX_SCAN_PATHS: usize = 1024;
pub const MAX_SCAN_REMOTE_READS: usize = 64;
pub const MAX_SCAN_DEPTH: usize = 8;
/// `cron/jobs.py` grace/lateness defaults (milliseconds).
pub const LATE_TOLERANCE_MS: i64 = 300_000;
pub const MIN_GRACE_MS: i64 = 120_000;
pub const MAX_GRACE_MS: i64 = 7_200_000;
pub const ONESHOT_GRACE_MS: i64 = 120_000;
/// `cron/executions.HANDOFF_ADOPTION_GRACE_SECONDS`.
pub const HANDOFF_ADOPTION_GRACE_S: f64 = 30.0;

fn contains(allowed: &[&str], value: &str) -> bool {
    allowed.contains(&value)
}

// --------------------------------------------------------------------------- #
// Family 1 â€” tick admission
// --------------------------------------------------------------------------- #

/// Everything one tick admission reads. No field is derived from the
/// environment, clock or filesystem â€” the host injects the observed state.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TickAdmissionFacts {
    /// A profile scope is bound for this tick (HX002/HX005). Unbound means a
    /// secondary read would fall back to the launch profile's env.
    pub profile_bound: bool,
    /// The bound profile's id (opaque; never a home path or secret).
    pub bound_profile: String,
    /// The owning home resolved by the bound scope.
    pub home: String,
    /// `home` is the bound profile's home (multiplex binding is authoritative).
    pub home_matches_bound: bool,
    /// `<home>/cron/.tick.lock` exists and can be locked.
    pub lock_present: bool,
    /// Another ticker (or manual tick) holds the lock.
    pub lock_contended: bool,
    /// `tick(headless=True)` â€” the system-crontab surface.
    pub headless: bool,
    /// Gateway discovery: `ready`, `absent`, `starting`, `draining`,
    /// `inaccessible`, `incompatible`, or `explicit_remote`.
    pub gateway_state: String,
    /// The due set contains at least one agent (`not no_agent`) job.
    pub has_agent_jobs: bool,
    /// `gateway.multiplex_profiles`: gates adapters, NOT the tick set.
    pub multiplex_active: bool,
    /// A different live gateway owns this home; the host gateway stands down.
    pub other_gateway_owns_home: bool,
    /// Boot fingerprint differs from disk and a fresher gateway holds the lock.
    pub stale_code: bool,
    /// `agent.estop.check_paused("cron")` â€” the operator ESTOP.
    pub estop_paused: bool,
    /// `can_dispatch()` â€” false while the gateway drains existing work.
    pub can_dispatch: bool,
    /// The cron store is known unwritable (advance/claim would fail).
    pub store_unwritable: bool,
}

impl TickAdmissionFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            profile_bound: bool_field(raw, "profile_bound"),
            bound_profile: string_field(raw, "bound_profile"),
            home: string_field(raw, "home"),
            home_matches_bound: bool_field(raw, "home_matches_bound"),
            lock_present: bool_field(raw, "lock_present"),
            lock_contended: bool_field(raw, "lock_contended"),
            headless: bool_field(raw, "headless"),
            gateway_state: string_field(raw, "gateway_state"),
            has_agent_jobs: bool_field(raw, "has_agent_jobs"),
            multiplex_active: bool_field(raw, "multiplex_active"),
            other_gateway_owns_home: bool_field(raw, "other_gateway_owns_home"),
            stale_code: bool_field(raw, "stale_code"),
            estop_paused: bool_field(raw, "estop_paused"),
            can_dispatch: bool_field(raw, "can_dispatch"),
            store_unwritable: bool_field(raw, "store_unwritable"),
        }
    }
}

/// The admission verdict. Every refusal has `admit = false` and forbids
/// spawning; a headless refusal HOLDS agent jobs (stamps `last_fire_error`,
/// leaves the due instant untouched) rather than booking a failed run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TickAdmissionVerdict {
    /// `admit | unbound | home_literal | scope_mismatch | stale_code |
    /// no_lock | lock_contended | estop | dispatch_paused | stand_down |
    /// headless_no_gateway | store_unwritable`
    pub decision: &'static str,
    pub admit: bool,
    pub hold_agent_jobs: bool,
    pub spawn_forbidden: bool,
}

/// Pure tick admission, first failing gate wins. Order mirrors
/// `_tick_admitted` plus the profile-scope and headless invariants:
/// scope binding, home binding, stale-code yield, per-home lock, ESTOP/drain,
/// ownership stand-down, headless gateway gate, store health, then admit.
///
/// Fail-closed on an unbound profile or a missing lock: neither may reach the
/// store. A headless tick never spawns a gateway, even when jobs are held.
pub fn tick_admission(facts: &TickAdmissionFacts) -> TickAdmissionVerdict {
    let refuse = |decision: &'static str, hold: bool| TickAdmissionVerdict {
        decision,
        admit: false,
        hold_agent_jobs: hold,
        spawn_forbidden: true,
    };

    if !facts.profile_bound || facts.bound_profile.is_empty() {
        return refuse("unbound", false);
    }
    // Never a `~/.hermes/...` literal: the root AGENTS.md HX001 forbids it and
    // `get_hermes_home()` is profile-aware. An injected literal is refused.
    if facts.home.is_empty() || facts.home.starts_with("~/.hermes") {
        return refuse("home_literal", false);
    }
    if facts.multiplex_active && !facts.home_matches_bound {
        return refuse("scope_mismatch", false);
    }
    if facts.stale_code {
        return refuse("stale_code", false);
    }
    // Per-home tick lock: a missing lock is NOT "another ticker holds it" â€”
    // that is the #87644 failure mode that made a scheduler look healthy while
    // no job ever ran.
    if !facts.lock_present {
        return refuse("no_lock", false);
    }
    if facts.lock_contended {
        return refuse("lock_contended", false);
    }
    if facts.estop_paused {
        return refuse("estop", false);
    }
    if !facts.can_dispatch {
        return refuse("dispatch_paused", false);
    }
    if facts.other_gateway_owns_home {
        return refuse("stand_down", false);
    }
    // Headless: only agent jobs need a gateway; a no_agent-only due set still
    // runs (the gate filters, not the whole tick). Anything short of `ready`
    // is held, never spawned. An explicit remote URL never spawns either.
    if facts.headless
        && facts.has_agent_jobs
        && !matches!(facts.gateway_state.as_str(), "ready" | "explicit_remote")
    {
        return refuse("headless_no_gateway", true);
    }
    if facts.store_unwritable {
        return refuse("store_unwritable", false);
    }
    TickAdmissionVerdict {
        decision: "admit",
        admit: true,
        hold_agent_jobs: false,
        spawn_forbidden: false,
    }
}

// --------------------------------------------------------------------------- #
// Family 2 â€” occurrence slot claim / duplicate-delivery refusal
// --------------------------------------------------------------------------- #

/// The exact-occurrence facts one slot decision reads. Every external fact
/// (ledger, running set, machine stamps, store writability) is injected.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SlotClaimFacts {
    /// A `pending_slot` stamp is present on the record (#107485).
    pub pending_slot_present: bool,
    /// The stamping owner's claim may still be live (another gateway mid-dispatch).
    pub pending_owner_live: bool,
    /// The stamp was written by THIS machine.
    pub pending_by_this_machine: bool,
    /// This process has a live run registered under the home-keyed inflight key.
    pub in_flight_here: bool,
    /// The executions ledger already holds this `scheduled_instant`.
    pub completed_in_ledger: bool,
    /// The occurrence carries an exact canonical UTC identity (false for naive
    /// or off-schedule runs, which cannot be deduplicated).
    pub exact_occurrence_id: bool,
    /// A run-now trigger (occurrence is "now", not the stored slot).
    pub manual_run: bool,
    /// cron/interval job (vs a one-shot with its own fire claim).
    pub recurring: bool,
    /// `next_run_at` was advanced and `pending_slot` stamped in the same save,
    /// BEFORE dispatch (the at-most-once guarantee).
    pub advance_persisted: bool,
    /// The store refused the advance/save.
    pub store_unwritable: bool,
    /// Catch-up is allowed for this job (job override, else `catch_up_missed`).
    pub catch_up: bool,
    /// The occurrence is inside the grace window (not a past-grace miss).
    pub within_grace: bool,
}

impl SlotClaimFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            pending_slot_present: bool_field(raw, "pending_slot_present"),
            pending_owner_live: bool_field(raw, "pending_owner_live"),
            pending_by_this_machine: bool_field(raw, "pending_by_this_machine"),
            in_flight_here: bool_field(raw, "in_flight_here"),
            completed_in_ledger: bool_field(raw, "completed_in_ledger"),
            exact_occurrence_id: bool_field(raw, "exact_occurrence_id"),
            manual_run: bool_field(raw, "manual_run"),
            recurring: bool_field(raw, "recurring"),
            advance_persisted: bool_field(raw, "advance_persisted"),
            store_unwritable: bool_field(raw, "store_unwritable"),
            catch_up: bool_field(raw, "catch_up"),
            within_grace: bool_field(raw, "within_grace"),
        }
    }
}

/// The slot verdict. Every refusal has `may_fire = false`; the only state
/// mutation a verdict can request is `restore_slot` (restore a dead-owned
/// pending instant ONCE) or `advance_required` (the pre-run advance).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlotClaimVerdict {
    /// `claim_and_fire | manual_admit | restore_once | hold_in_flight |
    /// hold_live_owner | duplicate_completed | refuse_missing_id |
    /// drop_unwritable | refuse_no_advance | skip_catch_up_off | skip_in_flight`
    pub decision: &'static str,
    pub may_fire: bool,
    pub restore_slot: bool,
    pub advance_required: bool,
}

/// Pure occurrence-slot decision. Gate order mirrors `plan_delivery` plus the
/// dispatch guard in `cron_runtime.rs`: exact occurrence identity, the
/// completed-ledger duplicate gate, pending-slot ownership (in-flight / live
/// owner / dead-owner restore-once), at-most-once advance, the in-flight
/// dedup guard and finally the catch-up policy.
pub fn slot_claim_verdict(facts: &SlotClaimFacts) -> SlotClaimVerdict {
    let refuse = |decision: &'static str| SlotClaimVerdict {
        decision,
        may_fire: false,
        restore_slot: false,
        advance_required: false,
    };

    if facts.manual_run {
        // A run-now occurrence is "now", not the stored slot; it carries no
        // exact identity and never advances the recurring schedule.
        return SlotClaimVerdict {
            decision: "manual_admit",
            may_fire: !facts.completed_in_ledger && !facts.in_flight_here,
            restore_slot: false,
            advance_required: false,
        };
    }
    if !facts.exact_occurrence_id {
        return refuse("refuse_missing_id");
    }
    if facts.completed_in_ledger {
        return refuse("duplicate_completed");
    }
    if facts.pending_slot_present {
        if facts.in_flight_here {
            return refuse("hold_in_flight");
        }
        if !facts.pending_by_this_machine && facts.pending_owner_live {
            return refuse("hold_live_owner");
        }
        // Dead owner (or our own unclaimed stamp): restore the instant ONCE,
        // then let the ordinary late / fast-forward policy handle it.
        return SlotClaimVerdict {
            decision: "restore_once",
            may_fire: false,
            restore_slot: true,
            advance_required: false,
        };
    }
    if facts.store_unwritable && facts.recurring {
        // No durable advance -> a crash mid-run would re-fire: drop the slot
        // rather than fire without the at-most-once guarantee.
        return refuse("drop_unwritable");
    }
    if !facts.advance_persisted {
        return refuse("refuse_no_advance");
    }
    if facts.in_flight_here {
        return refuse("skip_in_flight");
    }
    if !facts.within_grace && !facts.catch_up {
        // `cron.catch_up_missed: false` / `grace_minutes: 0`: skip the past-grace
        // miss with a logged reason, never silently drop the slot.
        return refuse("skip_catch_up_off");
    }
    SlotClaimVerdict {
        decision: "claim_and_fire",
        may_fire: true,
        restore_slot: false,
        advance_required: true,
    }
}

// --------------------------------------------------------------------------- #
// Family 3 â€” lifecycle command refusal (SIGTERM-respawn hardening)
// --------------------------------------------------------------------------- #

/// Parsed command facts. The host performs the real regex/shlex/script walk
/// (in `cron.lifecycle_guard`) and injects the resulting shape; this module
/// only decides which operation is unsafe and why. No text is re-parsed here.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LifecycleFacts {
    pub text_present: bool,
    /// Branch A verb after `hermes [suffix] gateway`; empty when absent.
    pub hermes_gateway_verb: String,
    /// The `hermes` token is a real command, not a path component/word tail.
    pub hermes_gateway_word_boundary_ok: bool,
    /// Branch A2: verb after `hermes -p <name> gateway`.
    pub profile_flag_verb: String,
    pub profile_flag_named: String,
    pub current_profile: String,
    /// Branch B: launchctl verb and label facts.
    pub launchctl_verb: String,
    pub gateway_label_present: bool,
    pub gateway_label_in_same_span: bool,
    /// Label-independent `launchctl submit` / `bootstrap`.
    pub launchctl_new_job_verb: String,
    /// Branch C: systemctl verb plus a `hermes[.-]gateway` unit.
    pub systemctl_verb: String,
    pub systemctl_gateway_unit: bool,
    /// Branch D: killer plus both `hermes` and `gateway` tokens.
    pub killer_verb: String,
    pub hermes_token: bool,
    pub gateway_token: bool,
    /// Branch E: host-interpreter kills and name-derived PID feeds.
    pub name_killer: String,
    pub name_killer_targets_interpreter: bool,
    pub pid_enumerator: String,
    pub pid_enumerator_targets_interpreter: bool,
    pub kill_verb_present: bool,
    pub gateway_pid_killed: bool,
    /// Only when the command runs in the gateway's PID namespace.
    pub gateway_pid_supplied: bool,
    /// Non-lethal probes (signal 0 / SIGUSR2) and -WhatIf previews signal nothing.
    pub nonlethal_signal_only: bool,
    pub whatif_preview: bool,
    /// `taskkill /S <other-host>` acts on another machine.
    pub remote_taskkill: bool,
    /// Provably inert heredoc body (quoted delimiter, data-sink consumer).
    pub inert_heredoc_body: bool,
    /// Data-sink arguments were safely masked (grep/sqlite3 patterns as DATA).
    pub data_sink_masked: bool,
    /// Fail-closed reasons from the bounded referenced-script walk.
    pub scan_budget_exhausted: bool,
    pub cloud_placeholder_script: bool,
    pub unreadable_executed_script: bool,
    pub depth_exceeded_executed: bool,
}

impl LifecycleFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            text_present: bool_field(raw, "text_present"),
            hermes_gateway_verb: string_field(raw, "hermes_gateway_verb"),
            hermes_gateway_word_boundary_ok: bool_field(raw, "hermes_gateway_word_boundary_ok"),
            profile_flag_verb: string_field(raw, "profile_flag_verb"),
            profile_flag_named: string_field(raw, "profile_flag_named"),
            current_profile: string_field(raw, "current_profile"),
            launchctl_verb: string_field(raw, "launchctl_verb"),
            gateway_label_present: bool_field(raw, "gateway_label_present"),
            gateway_label_in_same_span: bool_field(raw, "gateway_label_in_same_span"),
            launchctl_new_job_verb: string_field(raw, "launchctl_new_job_verb"),
            systemctl_verb: string_field(raw, "systemctl_verb"),
            systemctl_gateway_unit: bool_field(raw, "systemctl_gateway_unit"),
            killer_verb: string_field(raw, "killer_verb"),
            hermes_token: bool_field(raw, "hermes_token"),
            gateway_token: bool_field(raw, "gateway_token"),
            name_killer: string_field(raw, "name_killer"),
            name_killer_targets_interpreter: bool_field(raw, "name_killer_targets_interpreter"),
            pid_enumerator: string_field(raw, "pid_enumerator"),
            pid_enumerator_targets_interpreter: bool_field(
                raw,
                "pid_enumerator_targets_interpreter",
            ),
            kill_verb_present: bool_field(raw, "kill_verb_present"),
            gateway_pid_killed: bool_field(raw, "gateway_pid_killed"),
            gateway_pid_supplied: bool_field(raw, "gateway_pid_supplied"),
            nonlethal_signal_only: bool_field(raw, "nonlethal_signal_only"),
            whatif_preview: bool_field(raw, "whatif_preview"),
            remote_taskkill: bool_field(raw, "remote_taskkill"),
            inert_heredoc_body: bool_field(raw, "inert_heredoc_body"),
            data_sink_masked: bool_field(raw, "data_sink_masked"),
            scan_budget_exhausted: bool_field(raw, "scan_budget_exhausted"),
            cloud_placeholder_script: bool_field(raw, "cloud_placeholder_script"),
            unreadable_executed_script: bool_field(raw, "unreadable_executed_script"),
            depth_exceeded_executed: bool_field(raw, "depth_exceeded_executed"),
        }
    }
}

/// Refusal verdict: which branch fired, why, and whether the SIGTERM-respawn
/// foot-gun is present. `refuse_unscannable` is a fail-closed refusal for a
/// reason OTHER than a lifecycle command (budget/cloud/size/depth/device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LifecycleVerdict {
    /// `allow | blocked | refuse_unscannable`
    pub decision: &'static str,
    /// `"" | hermes_gateway | profile_flag_self_stop | launchctl_gateway |
    /// launchctl_new_job | systemctl_gateway | process_kill_gateway |
    /// host_interpreter_kill | name_derived_pid_feed | gateway_pid_kill |
    /// budget | cloud | unreadable | depth`
    pub branch: &'static str,
    pub reason: &'static str,
    /// Canonical blocked operation, empty when allowed.
    pub blocked_verb: String,
    pub sigterm_respawn_risk: bool,
}

/// Pure lifecycle refusal. Gate order follows the real choke point:
/// inert-data masking, Branch A (`hermes gateway`, `start` excluded), A2
/// (self-targeting profile flag only), B (label-anchored launchctl, then the
/// label-independent `submit`/`bootstrap`), C (systemctl), D (kill of a
/// hermes+gateway process), E (host-interpreter kills, name-derived PID feeds,
/// literal gateway PID), then fail-closed unscannable refusals.
///
/// Non-lethal signal probes, -WhatIf previews and remote taskkills signal
/// nothing and are allowed; sibling-profile restarts remain allowed because
/// self-targeting cannot be proven without a profile identity.
pub fn lifecycle_command_verdict(facts: &LifecycleFacts) -> LifecycleVerdict {
    let allow = || LifecycleVerdict {
        decision: "allow",
        branch: "",
        reason: "no_lifecycle_operation",
        blocked_verb: String::new(),
        sigterm_respawn_risk: false,
    };
    let block = |branch: &'static str, reason: &'static str, verb: &str| LifecycleVerdict {
        decision: "blocked",
        branch,
        reason,
        blocked_verb: verb.to_string(),
        sigterm_respawn_risk: true,
    };
    let refuse = |branch: &'static str, reason: &'static str| LifecycleVerdict {
        decision: "refuse_unscannable",
        branch,
        reason,
        blocked_verb: String::new(),
        sigterm_respawn_risk: false,
    };

    if !facts.text_present {
        return allow();
    }
    // Provably inert data is masked before every scan: a runbook line inside
    // a quoted heredoc, or a `grep 'hermes gateway restart'` pattern, is text
    // this shell will never execute.
    if facts.inert_heredoc_body || facts.data_sink_masked {
        return allow();
    }

    // Branch A. `start` is excluded: starting a sibling gateway from inside a
    // gateway is benign. The word-boundary guard keeps a path component or a
    // word tail (`docs/hermes gateway restart-notes.md`) from matching.
    if facts.hermes_gateway_word_boundary_ok
        && contains(&HERMES_GATEWAY_BLOCK_VERBS, &facts.hermes_gateway_verb)
    {
        return block(
            "hermes_gateway",
            "self_restart_respawn_loop",
            &facts.hermes_gateway_verb,
        );
    }

    // Branch A2: only a self-targeting `-p <profile>` (the running profile)
    // is the same foot-gun; a sibling restart is a legitimate fleet op.
    if contains(&PROFILE_FLAG_BLOCK_VERBS, &facts.profile_flag_verb)
        && !facts.profile_flag_named.is_empty()
        && !facts.current_profile.is_empty()
        && facts
            .profile_flag_named
            .trim()
            .eq_ignore_ascii_case(facts.current_profile.trim())
    {
        return block(
            "profile_flag_self_stop",
            "self_targeting_profile_stop",
            &facts.profile_flag_verb,
        );
    }

    // Branch B (label-independent first): `submit`/`bootstrap` register a NEW
    // keepalive job wrapping an arbitrary helper â€” a laundered restart.
    if contains(&LAUNCHCTL_NEW_JOB_VERBS, &facts.launchctl_new_job_verb) {
        return block(
            "launchctl_new_job",
            "persistent_keepalive_job",
            &facts.launchctl_new_job_verb,
        );
    }
    if facts.gateway_label_present && contains(&LAUNCHCTL_LIFECYCLE_VERBS, &facts.launchctl_verb) {
        return block(
            "launchctl_gateway",
            if facts.gateway_label_in_same_span {
                "label_anchored_lifecycle"
            } else {
                "split_label_verb_anywhere"
            },
            &facts.launchctl_verb,
        );
    }
    // The order-independent companion catches a loop that built the label in
    // an earlier `;`-segment (verb anywhere AND label anywhere).
    if facts.gateway_label_present && contains(&LAUNCHCTL_SPLIT_VERBS, &facts.launchctl_verb) {
        return block(
            "launchctl_gateway",
            "split_label_verb_anywhere",
            &facts.launchctl_verb,
        );
    }

    // Branch C: systemctl on a hermes-gateway unit. Here `start` IS blocked â€”
    // it can also drive the supervised service into a respawn cycle.
    if facts.systemctl_gateway_unit && contains(&SYSTEMCTL_BLOCK_VERBS, &facts.systemctl_verb) {
        return block(
            "systemctl_gateway",
            "supervised_unit_lifecycle",
            &facts.systemctl_verb,
        );
    }

    // Non-lethal probes and previews signal nothing; a remote taskkill acts on
    // another machine. These exempt only the kill family, not A/B/C.
    let kill_is_nonlethal =
        facts.nonlethal_signal_only || facts.whatif_preview || facts.remote_taskkill;
    if !kill_is_nonlethal {
        if contains(&PROCESS_KILL_VERBS, &facts.killer_verb)
            && facts.hermes_token
            && facts.gateway_token
        {
            return block(
                "process_kill_gateway",
                "hermes_gateway_process_kill",
                &facts.killer_verb,
            );
        }
        if contains(&NAME_KILLERS, &facts.name_killer) && facts.name_killer_targets_interpreter {
            return block(
                "host_interpreter_kill",
                "kills_gateway_hosting_interpreter",
                &facts.name_killer,
            );
        }
        if facts.kill_verb_present
            && contains(&NAME_ENUMERATORS, &facts.pid_enumerator)
            && facts.pid_enumerator_targets_interpreter
        {
            return block(
                "name_derived_pid_feed",
                "enumerator_feeds_name_kill",
                &facts.pid_enumerator,
            );
        }
        if facts.gateway_pid_supplied && facts.gateway_pid_killed {
            return block("gateway_pid_kill", "literal_gateway_pid", "kill");
        }
    }

    // Fail-closed refusals: an executed script we cannot scan could hide a
    // lifecycle command. These are NOT a proven command block, so callers can
    // name the real remedy instead of claiming a dangerous command.
    if facts.scan_budget_exhausted {
        return refuse("budget", "scan_budget_exhausted");
    }
    if facts.cloud_placeholder_script {
        return refuse("cloud", "cloud_placeholder_not_opened");
    }
    if facts.unreadable_executed_script {
        return refuse("unreadable", "executed_script_unscannable");
    }
    if facts.depth_exceeded_executed {
        return refuse("depth", "script_walk_depth_exceeded");
    }
    allow()
}

// --------------------------------------------------------------------------- #
// Family 4 â€” misfire / DST handling verdicts
// --------------------------------------------------------------------------- #

/// Everything a misfire verdict reads. Offsets, transitions and `now` are
/// injected; no clock or timezone database is read here.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MisfireFacts {
    pub scheduled_ms: i64,
    pub now_ms: i64,
    /// Resolved catch-up window in ms (`_compute_grace_seconds`, floored at 120s).
    pub grace_ms: i64,
    /// The slot resolves into the first occurrence of a repeated fall-back hour.
    pub dst_fold_slot: bool,
    /// Length of the repeated wall hour in ms (injected transition fact).
    pub dst_gap_ms: i64,
    /// The job pins its own IANA timezone.
    pub pinned_timezone: bool,
    /// `grace_minutes = 0`, a real "never catch up" value (`0 == False`).
    pub grace_minutes_zero: bool,
    /// `cron.catch_up_missed` (default true) or a job-level `catch_up` override.
    pub catch_up: bool,
    /// A wall-clock predicate reads a due instant as future after an offset
    /// migration (`_repair_timezone_shifted_cron` territory).
    pub timezone_shifted: bool,
}

impl MisfireFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            scheduled_ms: i64_field(raw, "scheduled_ms"),
            now_ms: i64_field(raw, "now_ms"),
            grace_ms: i64_field(raw, "grace_ms"),
            dst_fold_slot: bool_field(raw, "dst_fold_slot"),
            dst_gap_ms: i64_field(raw, "dst_gap_ms"),
            pinned_timezone: bool_field(raw, "pinned_timezone"),
            grace_minutes_zero: bool_field(raw, "grace_minutes_zero"),
            catch_up: bool_field(raw, "catch_up"),
            timezone_shifted: bool_field(raw, "timezone_shifted"),
        }
    }
}

/// The misfire verdict: the lateness class, the DST-adjusted slot, and the
/// timezone-repair action the host may take (the live `cron_runtime.rs` leaves
/// the wall-clock repair unported).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MisfireVerdict {
    /// `hold_not_due | fire | skip_catch_up_off`
    pub decision: &'static str,
    /// `on_time | late | catch_up`.
    pub lateness_class: &'static str,
    pub lateness_ms: i64,
    pub advanced_slot_ms: i64,
    /// Python's `bool and int` expression yields `0`/`1` when the flag is an int, so the wire
    /// shape is numeric, not a JSON boolean.
    pub dst_adjusted: i64,
    /// `none | skip_pinned | reanchor`.
    pub repair_action: &'static str,
}

/// Pure misfire / DST decision, mirroring `_classify_dispatch_lateness`,
/// `compute_next_run`'s strictly-after fold guard and `job_catches_up`.
///
/// A pinned timezone owns the whole path: its repair is skipped (`pinned_no_repair`
/// semantics) because the wall-clock predicate would read a due instant as
/// future and re-anchor past it. An unpinned shifted job may be re-anchored
/// once. DST folds advance the slot before classification; past-grace misses
/// are skipped only when catch-up is off for the job.
pub fn misfire_verdict(facts: &MisfireFacts) -> MisfireVerdict {
    let mut slot = facts.scheduled_ms;
    let dst_adjusted = i64::from(facts.dst_fold_slot && facts.dst_gap_ms > 0);
    if dst_adjusted != 0 {
        // Fold 0 resolves a repeated fall-back hour to its FIRST occurrence;
        // Python's strictly-after guard advances it by the gap.
        slot = slot.saturating_add(facts.dst_gap_ms);
    }
    let repair_action = if facts.timezone_shifted {
        if facts.pinned_timezone {
            "skip_pinned"
        } else {
            "reanchor"
        }
    } else {
        "none"
    };
    let lateness_ms = facts.now_ms.saturating_sub(slot);
    if facts.now_ms < slot {
        return MisfireVerdict {
            decision: "hold_not_due",
            lateness_class: "on_time",
            lateness_ms: 0,
            advanced_slot_ms: slot,
            dst_adjusted,
            repair_action,
        };
    }
    let lateness_class = if lateness_ms > facts.grace_ms {
        "catch_up"
    } else if lateness_ms > LATE_TOLERANCE_MS {
        "late"
    } else {
        "on_time"
    };
    let skip = lateness_class == "catch_up" && (facts.grace_minutes_zero || !facts.catch_up);
    MisfireVerdict {
        decision: if skip { "skip_catch_up_off" } else { "fire" },
        lateness_class,
        lateness_ms,
        advanced_slot_ms: slot,
        dst_adjusted,
        repair_action,
    }
}

// --------------------------------------------------------------------------- #
// Family 5 â€” child spawn env scoping
// --------------------------------------------------------------------------- #

/// The child-spawn facts, mirroring `_launch_external_cron_worker`. Every
/// environment value is injected as a boolean capability, never as a secret.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SpawnEnvFacts {
    /// A headless tick never spawns a gateway or worker.
    pub headless: bool,
    /// `restart_safe_gateway_child_argv(...).mode`: `in_process`, `scoped`,
    /// or `direct`.
    pub dispatch_mode: String,
    /// Multiplexing is active (or the fire is routed to another profile).
    pub multiplex_active: bool,
    pub profile_home: String,
    /// The bound scope's home (the launch profile's home in single-profile mode).
    pub bound_home: String,
    /// The bound profile's id, empty when unbound (HX002/HX005).
    pub bound_profile: String,
    /// `extra={"HERMES_HOME": profile_home}` pins the child to the owning home.
    pub hermes_home_pinned: bool,
    /// `strip_launch_profile_env` removed launch-profile residue.
    pub launch_residue_stripped: bool,
    /// `scrub_secrets=multiplex_active` was applied.
    pub secrets_scrubbed: bool,
    /// `WORKER_MARKER=1` is set on the child.
    pub worker_marker_set: bool,
    /// The checkout and committed `site-packages` are pinned on `PYTHONPATH`.
    pub pythonpath_pinned: bool,
    /// The three presence variables were removed.
    pub presence_vars_removed: bool,
    /// A user D-Bus session exists (needed for a systemd scope).
    pub user_bus_available: bool,
    /// `cron.require_restart_safe_scope` is set.
    pub require_restart_safe_scope: bool,
    /// PM dependency activation failed before the ownership acknowledgement.
    pub activation_failed_before_ack: bool,
}

impl SpawnEnvFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            headless: bool_field(raw, "headless"),
            dispatch_mode: string_field(raw, "dispatch_mode"),
            multiplex_active: bool_field(raw, "multiplex_active"),
            profile_home: string_field(raw, "profile_home"),
            bound_home: string_field(raw, "bound_home"),
            bound_profile: string_field(raw, "bound_profile"),
            hermes_home_pinned: bool_field(raw, "hermes_home_pinned"),
            launch_residue_stripped: bool_field(raw, "launch_residue_stripped"),
            secrets_scrubbed: bool_field(raw, "secrets_scrubbed"),
            worker_marker_set: bool_field(raw, "worker_marker_set"),
            pythonpath_pinned: bool_field(raw, "pythonpath_pinned"),
            presence_vars_removed: bool_field(raw, "presence_vars_removed"),
            user_bus_available: bool_field(raw, "user_bus_available"),
            require_restart_safe_scope: bool_field(raw, "require_restart_safe_scope"),
            activation_failed_before_ack: bool_field(raw, "activation_failed_before_ack"),
        }
    }
}

/// The spawn verdict. Only `spawn` may create a child; every refusal leaves
/// the durable execution claim untouched and never falls back to in-process
/// execution on an uncertain handoff (that would duplicate side effects).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpawnEnvVerdict {
    /// `spawn | in_process | refuse_headless | refuse_no_user_bus |
    /// refuse_unbound | refuse_env_leak | refuse_worker_boot |
    /// fail_closed_before_ack`
    pub decision: &'static str,
    /// Effective mode: `in_process | scoped | direct | none`.
    pub dispatch_mode: &'static str,
    pub spawn_child: bool,
    pub reason: &'static str,
}

/// Pure child-spawn decision. Gate order: headless refusal (never spawn),
/// in-process mode, missing user bus for a required systemd scope, profile
/// binding, launch-residue/secret scrubbing, self-boot pinning (marker,
/// PYTHONPATH, presence vars), and finally the fatal-before-ack path.
pub fn spawn_env_verdict(facts: &SpawnEnvFacts) -> SpawnEnvVerdict {
    let refuse = |decision: &'static str, reason: &'static str| SpawnEnvVerdict {
        decision,
        dispatch_mode: "none",
        spawn_child: false,
        reason,
    };

    if facts.headless {
        return refuse("refuse_headless", "headless_never_spawns");
    }
    if facts.dispatch_mode == "in_process" {
        return SpawnEnvVerdict {
            decision: "in_process",
            dispatch_mode: "in_process",
            spawn_child: false,
            reason: "managed_topology_not_required",
        };
    }
    if facts.dispatch_mode == "scoped" && !facts.user_bus_available {
        return refuse("refuse_no_user_bus", "systemd_scope_lost_user_bus");
    }
    if facts.multiplex_active
        && (facts.bound_profile.is_empty() || facts.profile_home != facts.bound_home)
    {
        return refuse("refuse_unbound", "child_would_inherit_launch_profile");
    }
    if !facts.hermes_home_pinned || !facts.launch_residue_stripped {
        return refuse("refuse_env_leak", "launch_residue_not_stripped");
    }
    if facts.multiplex_active && !facts.secrets_scrubbed {
        return refuse("refuse_env_leak", "secrets_not_scrubbed");
    }
    if !facts.worker_marker_set || !facts.pythonpath_pinned || !facts.presence_vars_removed {
        return refuse("refuse_worker_boot", "worker_cannot_boot_itself");
    }
    if facts.activation_failed_before_ack {
        return refuse("fail_closed_before_ack", "no_in_process_fallback");
    }
    SpawnEnvVerdict {
        decision: "spawn",
        dispatch_mode: if facts.dispatch_mode == "scoped" {
            "scoped"
        } else {
            "direct"
        },
        spawn_child: true,
        reason: "scrubbed_profile_scoped_child",
    }
}

// --------------------------------------------------------------------------- #
// Wire helpers
// --------------------------------------------------------------------------- #

fn string_field(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn bool_field(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn i64_field(raw: &Value, key: &str) -> i64 {
    raw.get(key).and_then(Value::as_i64).unwrap_or(0)
}

// --------------------------------------------------------------------------- #
// Unit tests (no fixtures, no I/O)
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbound_tick_is_refused_fail_closed() {
        let facts = TickAdmissionFacts {
            home: "/homes/alice".to_string(),
            lock_present: true,
            ..TickAdmissionFacts::default()
        };
        let verdict = tick_admission(&facts);
        assert_eq!(verdict.decision, "unbound");
        assert!(!verdict.admit);
        assert!(verdict.spawn_forbidden);
    }

    #[test]
    fn missing_tick_lock_never_looks_like_contention() {
        let facts = TickAdmissionFacts {
            profile_bound: true,
            bound_profile: "default".to_string(),
            home: "/homes/default".to_string(),
            home_matches_bound: true,
            lock_present: false,
            can_dispatch: true,
            ..TickAdmissionFacts::default()
        };
        assert_eq!(tick_admission(&facts).decision, "no_lock");
    }

    #[test]
    fn headless_holds_agent_jobs_without_spawning() {
        let facts = TickAdmissionFacts {
            profile_bound: true,
            bound_profile: "alice".to_string(),
            home: "/homes/alice".to_string(),
            home_matches_bound: true,
            lock_present: true,
            headless: true,
            gateway_state: "absent".to_string(),
            has_agent_jobs: true,
            can_dispatch: true,
            ..TickAdmissionFacts::default()
        };
        let verdict = tick_admission(&facts);
        assert_eq!(verdict.decision, "headless_no_gateway");
        assert!(verdict.hold_agent_jobs);
        assert!(verdict.spawn_forbidden);
    }

    #[test]
    fn headless_no_agent_jobs_still_admits() {
        let facts = TickAdmissionFacts {
            profile_bound: true,
            bound_profile: "alice".to_string(),
            home: "/homes/alice".to_string(),
            home_matches_bound: true,
            lock_present: true,
            headless: true,
            gateway_state: "absent".to_string(),
            can_dispatch: true,
            ..TickAdmissionFacts::default()
        };
        assert_eq!(tick_admission(&facts).decision, "admit");
    }

    #[test]
    fn completed_occurrence_is_never_redelivered() {
        let facts = SlotClaimFacts {
            exact_occurrence_id: true,
            completed_in_ledger: true,
            advance_persisted: true,
            ..SlotClaimFacts::default()
        };
        assert_eq!(slot_claim_verdict(&facts).decision, "duplicate_completed");
    }

    #[test]
    fn dead_pending_owner_restores_once() {
        let facts = SlotClaimFacts {
            pending_slot_present: true,
            pending_by_this_machine: true,
            exact_occurrence_id: true,
            advance_persisted: true,
            ..SlotClaimFacts::default()
        };
        let verdict = slot_claim_verdict(&facts);
        assert_eq!(verdict.decision, "restore_once");
        assert!(verdict.restore_slot);
        assert!(!verdict.may_fire);
    }

    #[test]
    fn no_durable_advance_is_refused() {
        let facts = SlotClaimFacts {
            exact_occurrence_id: true,
            recurring: true,
            advance_persisted: false,
            ..SlotClaimFacts::default()
        };
        assert_eq!(slot_claim_verdict(&facts).decision, "refuse_no_advance");
    }

    #[test]
    fn hermes_gateway_start_is_allowed_but_stop_is_blocked() {
        let mut facts = LifecycleFacts {
            text_present: true,
            hermes_gateway_word_boundary_ok: true,
            ..LifecycleFacts::default()
        };
        facts.hermes_gateway_verb = "start".to_string();
        assert_eq!(lifecycle_command_verdict(&facts).decision, "allow");
        facts.hermes_gateway_verb = "stop".to_string();
        let verdict = lifecycle_command_verdict(&facts);
        assert_eq!(verdict.decision, "blocked");
        assert_eq!(verdict.branch, "hermes_gateway");
    }

    #[test]
    fn profile_flag_only_blocks_self_target() {
        let mut facts = LifecycleFacts {
            text_present: true,
            profile_flag_verb: "restart".to_string(),
            current_profile: "zeus".to_string(),
            ..LifecycleFacts::default()
        };
        facts.profile_flag_named = "venus".to_string();
        assert_eq!(lifecycle_command_verdict(&facts).decision, "allow");
        facts.profile_flag_named = "zeus".to_string();
        assert_eq!(
            lifecycle_command_verdict(&facts).branch,
            "profile_flag_self_stop"
        );
    }

    #[test]
    fn launchctl_submit_is_label_independent() {
        let facts = LifecycleFacts {
            text_present: true,
            launchctl_new_job_verb: "submit".to_string(),
            ..LifecycleFacts::default()
        };
        assert_eq!(
            lifecycle_command_verdict(&facts).branch,
            "launchctl_new_job"
        );
    }

    #[test]
    fn nonlethal_signal_probe_is_allowed() {
        let facts = LifecycleFacts {
            text_present: true,
            killer_verb: "kill".to_string(),
            hermes_token: true,
            gateway_token: true,
            nonlethal_signal_only: true,
            ..LifecycleFacts::default()
        };
        assert_eq!(lifecycle_command_verdict(&facts).decision, "allow");
    }

    #[test]
    fn budget_exhaustion_fails_closed_without_claiming_a_command() {
        let facts = LifecycleFacts {
            text_present: true,
            scan_budget_exhausted: true,
            ..LifecycleFacts::default()
        };
        let verdict = lifecycle_command_verdict(&facts);
        assert_eq!(verdict.decision, "refuse_unscannable");
        assert_eq!(verdict.branch, "budget");
        assert!(!verdict.sigterm_respawn_risk);
    }

    #[test]
    fn dst_fold_advances_the_slot_before_classification() {
        let facts = MisfireFacts {
            scheduled_ms: 0,
            now_ms: 3_600_000,
            grace_ms: 120_000,
            dst_fold_slot: true,
            dst_gap_ms: 3_600_000,
            ..MisfireFacts::default()
        };
        let verdict = misfire_verdict(&facts);
        assert_eq!(verdict.dst_adjusted, 1);
        assert_eq!(verdict.advanced_slot_ms, 3_600_000);
        assert_eq!(verdict.lateness_class, "on_time");
        assert_eq!(verdict.decision, "fire");
    }

    #[test]
    fn pinned_timezone_skips_the_wall_clock_repair() {
        let facts = MisfireFacts {
            scheduled_ms: 0,
            now_ms: 10_000,
            grace_ms: 120_000,
            pinned_timezone: true,
            timezone_shifted: true,
            ..MisfireFacts::default()
        };
        assert_eq!(misfire_verdict(&facts).repair_action, "skip_pinned");
    }

    #[test]
    fn past_grace_with_catch_up_off_is_skipped() {
        let facts = MisfireFacts {
            scheduled_ms: 0,
            now_ms: 600_000,
            grace_ms: 120_000,
            grace_minutes_zero: true,
            ..MisfireFacts::default()
        };
        let verdict = misfire_verdict(&facts);
        assert_eq!(verdict.lateness_class, "catch_up");
        assert_eq!(verdict.decision, "skip_catch_up_off");
    }

    #[test]
    fn unpinned_child_with_launch_residue_is_refused() {
        let facts = SpawnEnvFacts {
            dispatch_mode: "direct".to_string(),
            hermes_home_pinned: true,
            launch_residue_stripped: false,
            worker_marker_set: true,
            pythonpath_pinned: true,
            presence_vars_removed: true,
            ..SpawnEnvFacts::default()
        };
        assert_eq!(spawn_env_verdict(&facts).decision, "refuse_env_leak");
    }

    #[test]
    fn fully_scoped_child_spawns() {
        let facts = SpawnEnvFacts {
            dispatch_mode: "scoped".to_string(),
            multiplex_active: true,
            profile_home: "/homes/alice".to_string(),
            bound_home: "/homes/alice".to_string(),
            bound_profile: "alice".to_string(),
            hermes_home_pinned: true,
            launch_residue_stripped: true,
            secrets_scrubbed: true,
            worker_marker_set: true,
            pythonpath_pinned: true,
            presence_vars_removed: true,
            user_bus_available: true,
            ..SpawnEnvFacts::default()
        };
        let verdict = spawn_env_verdict(&facts);
        assert_eq!(verdict.decision, "spawn");
        assert_eq!(verdict.dispatch_mode, "scoped");
        assert!(verdict.spawn_child);
    }
}
