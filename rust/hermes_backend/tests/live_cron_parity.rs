//! Pure policy tests for the live cron scheduler seams (`rust/hermes_backend/src/live_cron.rs`).
//!
//! Every case injects literal facts: no clock, env, filesystem, DB, timer, socket, process or
//! network read. The tests cover profile-scoped due selection, the admission-before-claim
//! ordering, the slot-fact derivation the live loop feeds to `slot_claim_verdict`, and the
//! fail-closed sinks. They mirror the pinned verdicts of `gateway_cron_lifecycle` and the pure
//! due scan of `cron_runtime` without duplicating either implementation.

use std::collections::HashSet;

use hermes_backend::cron_runtime::DeliveryPlan;
use hermes_backend::gateway_cron_lifecycle::{slot_claim_verdict, tick_admission};
use hermes_backend::live_cron::{
    CronSink, DispatchDecision, NO_CRON_BACKEND, NoCronSink, RecordingSink, SlotFactInputs,
    bound_admission_facts, dispatch_decision, job_to_fire, jobs_for_profile, select_due_jobs,
    slot_facts_for_plan,
};
use hermes_core::cron_model::ScheduleKind;
use hermes_core::cron_store::{JobRecord, Json, LedgerRow, parse_iso};

const SLOT: &str = "2026-06-15T12:00:00+00:00";
const NOW: &str = "2026-06-15T12:30:00+00:00";
const FUTURE: &str = "2026-06-15T13:00:00+00:00";

fn now_ms() -> i64 {
    parse_iso(NOW).expect("aware now").epoch_ms
}

fn slot_ms() -> i64 {
    parse_iso(SLOT).expect("aware slot").epoch_ms
}

fn job(id: &str, profile: &str, next: &str, enabled: bool) -> JobRecord {
    let mut record = JobRecord::empty();
    record.set("id", Json::str(id));
    record.set("name", Json::str(id));
    record.set("enabled", Json::Bool(enabled));
    record.set(
        "schedule",
        Json::Obj(vec![
            ("kind".to_string(), Json::str("cron")),
            ("expr".to_string(), Json::str("0 * * * *")),
        ]),
    );
    record.set("next_run_at", Json::str(next));
    if !profile.is_empty() {
        record.set("profile", Json::str(profile));
    }
    record
}

fn plan(job_id: &str, lateness: &'static str) -> DeliveryPlan {
    DeliveryPlan {
        job_id: job_id.to_string(),
        name: job_id.to_string(),
        scheduled_instant: Some(SLOT.to_string()),
        lateness,
        manual: false,
        prompt: String::new(),
    }
}

fn ids(records: &[JobRecord]) -> Vec<&str> {
    records.iter().map(|record| record.id()).collect()
}

#[test]
fn due_selection_is_profile_scoped_and_deterministic() {
    let jobs = vec![
        job("b_other", "other", SLOT, true),
        job("a_mine", "alice", SLOT, true),
        job("z_future", "alice", FUTURE, true),
        job("c_disabled", "alice", SLOT, false),
        job("d_wildcard", "", SLOT, true),
    ];
    let grace_ms = 600_000;

    let scoped = jobs_for_profile(&jobs, "alice");
    assert_eq!(scoped.len(), 4, "one foreign-scope job is dropped");
    assert!(!scoped.iter().any(|record| record.id() == "b_other"));

    let due = select_due_jobs(&jobs, now_ms(), grace_ms, "alice");
    // `due_occurrences` sorts by (profile, id, due_ms): "" sorts before "alice".
    assert_eq!(ids(&due), vec!["d_wildcard", "a_mine"]);
    assert!(!due.iter().any(|record| record.id() == "z_future"));
    assert!(!due.iter().any(|record| record.id() == "c_disabled"));

    // Reversed input still yields the same deterministic order.
    let mut reversed = jobs.clone();
    reversed.reverse();
    let due_reversed = select_due_jobs(&reversed, now_ms(), grace_ms, "alice");
    assert_eq!(ids(&due_reversed), ids(&due));

    // A different bound scope sees the other job and still not the foreign one.
    let other = select_due_jobs(&jobs, now_ms(), grace_ms, "other");
    assert_eq!(ids(&other), vec!["d_wildcard", "b_other"]);
}

#[test]
fn admission_is_checked_before_the_slot_claim() {
    let claimable = hermes_backend::gateway_cron_lifecycle::SlotClaimFacts {
        exact_occurrence_id: true,
        within_grace: true,
        advance_persisted: true,
        ..Default::default()
    };
    let claim = slot_claim_verdict(&claimable);
    assert!(claim.may_fire, "the slot itself would be claimable");

    // No lock: fail closed at the tick gate, even though the slot is claimable.
    let no_lock = bound_admission_facts("alice", "/homes/alice", false);
    let admission = tick_admission(&no_lock);
    assert_eq!(admission.decision, "no_lock");
    assert_eq!(
        dispatch_decision(&admission, &claim),
        DispatchDecision::TickNotAdmitted("no_lock")
    );

    // Unbound profile: fail closed even with a held lock.
    let unbound = bound_admission_facts("", "/homes/alice", true);
    let admission = tick_admission(&unbound);
    assert_eq!(admission.decision, "unbound");
    assert_eq!(
        dispatch_decision(&admission, &claim),
        DispatchDecision::TickNotAdmitted("unbound")
    );

    // Admitted tick + claimable slot: the only path that reaches the sink.
    let admitted = bound_admission_facts("alice", "/homes/alice", true);
    let admission = tick_admission(&admitted);
    assert!(admission.admit);
    assert_eq!(
        dispatch_decision(&admission, &claim),
        DispatchDecision::Fire
    );

    // Admitted tick but a completed occurrence: the slot gate fires second and refuses.
    let duplicate = hermes_backend::gateway_cron_lifecycle::SlotClaimFacts {
        exact_occurrence_id: true,
        completed_in_ledger: true,
        within_grace: true,
        advance_persisted: true,
        ..Default::default()
    };
    let claim = slot_claim_verdict(&duplicate);
    assert!(!claim.may_fire);
    assert_eq!(claim.decision, "duplicate_completed");
    assert_eq!(
        dispatch_decision(&admission, &claim),
        DispatchDecision::SlotNotClaimable("duplicate_completed")
    );
}

#[test]
fn slot_facts_are_derived_from_injected_facts_only() {
    let record = job("a_mine", "alice", SLOT, true);
    let plan = plan("a_mine", "on_time");
    let empty_in_flight: HashSet<String> = HashSet::new();
    let inputs = SlotFactInputs {
        machine_id: "rust-backend",
        now_ms: now_ms(),
        completed: &[],
        in_flight: &empty_in_flight,
        catch_up_default: true,
        store_unwritable: false,
    };
    let facts = slot_facts_for_plan(&record, &plan, inputs);
    assert!(facts.exact_occurrence_id);
    assert!(facts.recurring);
    assert!(facts.within_grace);
    assert!(facts.advance_persisted);
    assert!(facts.catch_up);
    assert!(!facts.completed_in_ledger);
    assert!(!facts.pending_slot_present);
    assert!(slot_claim_verdict(&facts).may_fire);

    // A completed ledger row for the exact slot flips the duplicate gate.
    let ledger = vec![LedgerRow {
        job_id: "a_mine".to_string(),
        scheduled_instant: Some(SLOT.to_string()),
        claimed_at: Some(NOW.to_string()),
        finished_at: Some(NOW.to_string()),
    }];
    let inputs = SlotFactInputs {
        completed: &ledger,
        ..inputs
    };
    let facts = slot_facts_for_plan(&record, &plan, inputs);
    assert!(facts.completed_in_ledger);
    assert_eq!(slot_claim_verdict(&facts).decision, "duplicate_completed");

    // An in-flight run and an unwritable store each fail closed independently.
    let in_flight: HashSet<String> = ["a_mine".to_string()].into_iter().collect();
    let inputs = SlotFactInputs {
        completed: &[],
        in_flight: &in_flight,
        ..inputs
    };
    assert!(slot_facts_for_plan(&record, &plan, inputs).in_flight_here);
    let inputs = SlotFactInputs {
        in_flight: &empty_in_flight,
        store_unwritable: true,
        ..inputs
    };
    let facts = slot_facts_for_plan(&record, &plan, inputs);
    assert!(!facts.advance_persisted);
    assert_eq!(slot_claim_verdict(&facts).decision, "drop_unwritable");
}

#[test]
fn fired_job_carries_the_exact_occurrence_identity() {
    let record = job("a_mine", "alice", SLOT, true);
    let plan = plan("a_mine", "late");
    let fired = job_to_fire(&record, &plan);
    assert_eq!(fired.id, "a_mine");
    assert_eq!(fired.name, "a_mine");
    assert_eq!(fired.profile, "alice");
    assert_eq!(fired.schedule_kind, ScheduleKind::Cron);
    assert_eq!(fired.schedule, "0 * * * *");
    assert_eq!(fired.next_run_ms, Some(slot_ms()));
}

#[tokio::test]
async fn no_cron_sink_fails_closed() {
    let job = hermes_core::cron_model::CronJob::new("a_mine", "0 * * * *", ScheduleKind::Cron);
    let error = NoCronSink
        .fire(job)
        .await
        .expect_err("no backend must refuse, never fake success");
    assert_eq!(error, NO_CRON_BACKEND);
}

#[tokio::test]
async fn recording_sink_records_and_can_refuse() {
    let job = hermes_core::cron_model::CronJob::new("a_mine", "0 * * * *", ScheduleKind::Cron);
    let sink = RecordingSink::new();
    assert!(sink.fire(job.clone()).await.is_ok());
    assert_eq!(sink.fired_jobs().len(), 1);
    assert_eq!(sink.fired_jobs()[0].id, "a_mine");

    let refusing = RecordingSink::with_failure("no adapter");
    let error = refusing
        .fire(job)
        .await
        .expect_err("injected failure refuses fail-closed");
    assert_eq!(error, "no adapter");
    assert_eq!(
        refusing.recorded_failures(),
        vec![("a_mine".to_string(), "no adapter".to_string())]
    );
    assert!(refusing.fired_jobs().is_empty());
}
