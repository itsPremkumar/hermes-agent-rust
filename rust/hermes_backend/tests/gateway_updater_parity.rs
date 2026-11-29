// Byte-for-byte replay of the pure updater / distribution decision core against
// the fixture recorded by `migration/gen_gateway_updater_fixtures.py` from the
// real Python sources (ast-pinned constants + a deterministic mirror).
//
// The test reads only the committed fixture. It never reads env, config, a
// repository, a receipt directory, the clock, a store, a socket, a process
// table or a secret. Every fact is injected by the fixture and every verdict is
// checked to carry no command blob, archive path or credential field.
//
// Wiring note: this test needs `pub mod gateway_updater;` in
// `rust/hermes_backend/src/lib.rs` (added by the integrating parent). No alias
// is required: the module exports `decide`, `UpdaterFacts` and the typed
// verdict structs under their own names.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_updater::{UpdaterFacts, decide};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_updater.json");
    let text = fs::read_to_string(&path).expect("gateway_updater fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

// Recursively assert no verdict field names a side-effect carrier: this core
// decides commands but never carries a subprocess blob, path or secret value.
fn assert_no_side_effect_carriers(value: &Value, id: &str) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let key = key.as_str();
                assert!(
                    !matches!(
                        key,
                        "access_token"
                            | "refresh_token"
                            | "token"
                            | "api_key"
                            | "password"
                            | "client_secret"
                            | "secret_value"
                            | "credential"
                            | "api_key_value"
                            | "zip_path"
                            | "archive_path"
                            | "subprocess"
                            | "stdout"
                            | "stderr"
                    ),
                    "verdict field {key} carries a side-effect carrier in {id}"
                );
                assert_no_side_effect_carriers(child, id);
            }
        }
        Value::Array(items) => {
            for child in items {
                assert_no_side_effect_carriers(child, id);
            }
        }
        _ => {}
    }
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-updater-v1"));
    assert_eq!(cases(&doc).len(), 73);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock")
    );
    assert!(
        doc["source"]
            .as_array()
            .expect("source array")
            .iter()
            .any(|entry| { entry.as_str().unwrap_or("").contains("NOT duplicated here") })
    );

    let constants = &doc["constants"];
    let stages = constants["pipeline_stages"].as_array().expect("stages");
    assert_eq!(
        stages
            .iter()
            .map(|value| value.as_str().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec![
            "plan", "snapshot", "apply", "deps", "build", "restart", "verify", "report"
        ]
    );
    assert_eq!(constants["exit_interrupted"].as_i64(), Some(130));
    assert_eq!(constants["zip_branch"].as_str(), Some("main"));
    assert_eq!(
        constants["frozen_handoff"].as_array().map(Vec::len),
        Some(8)
    );
    assert_eq!(
        constants["frozen_obligations"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(
        constants["frozen_env"].as_str(),
        Some("HERMES_UPDATE_POST_SWAP")
    );
    assert_eq!(
        constants["receipt_directory"].as_str(),
        Some("logs/update_receipts")
    );
    assert_eq!(
        constants["steward_methods"]["apt-termux"].as_str(),
        Some("apt")
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: UpdaterFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
        // A pure core: replaying the same facts twice is identical.
        assert_eq!(
            serde_json::to_value(decide(&facts)).expect("verdict serializes"),
            got,
            "determinism for {id}"
        );
    }
}

#[test]
fn no_verdict_ever_carries_a_side_effect_blob() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        assert_no_side_effect_carriers(&case["expected"], id);
    }
}

#[test]
fn installer_selection_obeys_admission_and_zip_preconditions() {
    let doc = fixture();
    let by_id = |id: &str| &find_case(&doc, id)["expected"];

    assert_eq!(
        by_id("install_git_default")["installer"]["mode"].as_str(),
        Some("git")
    );
    assert_eq!(
        by_id("install_git_default")["installer"]["channel"].as_str(),
        Some("stable")
    );
    assert_eq!(
        by_id("install_commit_build_refused")["installer"]["reason"].as_str(),
        Some("commit_build")
    );
    assert_eq!(
        by_id("install_steward_docker")["installer"]["command"].as_str(),
        Some("docker pull nousresearch/hermes-agent:latest")
    );
    assert_eq!(
        by_id("install_steward_apt_termux")["installer"]["command"].as_str(),
        Some("pkg upgrade hermes-agent")
    );
    assert_eq!(
        by_id("install_steward_desktop")["installer"]["command"].as_str(),
        Some("Manage updates from within the desktop app")
    );
    assert_eq!(
        by_id("install_owning_redirect_refused")["installer"]["reason"].as_str(),
        Some("owning_install_redirect")
    );
    assert_eq!(
        by_id("channel_main_fork")["installer"]["channel"].as_str(),
        Some("main")
    );
    assert_eq!(
        by_id("channel_stamp_canary")["installer"]["channel"].as_str(),
        Some("canary")
    );
    assert_eq!(
        by_id("channel_invalid_refused")["installer"]["reason"].as_str(),
        Some("channel_invalid")
    );

    let zip = &by_id("zip_windows_git_failure")["installer"];
    assert_eq!(zip["mode"].as_str(), Some("zip"));
    assert_eq!(zip["reason"].as_str(), Some("windows_git_file_io_broken"));
    for id in [
        "zip_dep_failure_not_git",
        "zip_both_failures_refused",
        "zip_dirty_tree_refused",
        "zip_unreadable_tree_refused",
        "zip_partially_moved_tree_refused",
        "zip_no_archive_refused",
        "zip_non_windows_refused",
        "zip_custom_branch_refused",
        "dirty_tree_refused_before_git",
    ] {
        assert_eq!(
            by_id(id)["installer"]["mode"].as_str(),
            Some("refused"),
            "{id}"
        );
    }
    assert_eq!(
        by_id("zip_custom_branch_refused")["installer"]["reason"].as_str(),
        Some("zip_branch_unsupported")
    );
    assert_eq!(
        by_id("zip_default_branch_ok")["installer"]["mode"].as_str(),
        Some("zip")
    );
}

#[test]
fn stage_gates_fail_closed_on_dirty_tree_and_missing_snapshot() {
    let doc = fixture();
    let by_id = |id: &str| &find_case(&doc, id)["expected"];

    for (id, reason) in [
        ("stage_plan_missing", "plan_missing"),
        ("stage_snapshot_missing", "snapshot_missing"),
        ("stage_missing_snapshot_id", "missing_snapshot"),
        ("stage_partial_snapshot", "partial_snapshot"),
        (
            "stage_skipped_without_optout",
            "snapshot_skipped_without_optout",
        ),
        ("stage_failed_apply", "stage_failed"),
        ("stage_unknown", "unknown_stage"),
        ("stage_out_of_order", "stage_out_of_order"),
        ("stage_duplicate", "stage_out_of_order"),
    ] {
        assert_eq!(by_id(id)["verdict"].as_str(), Some("blocked"), "{id}");
        assert_eq!(by_id(id)["fail_closed"].as_bool(), Some(true), "{id}");
        assert_eq!(
            by_id(id)["stage_gate"]["reason"].as_str(),
            Some(reason),
            "{id}"
        );
    }
    assert_eq!(
        by_id("stage_next_apply")["stage_gate"]["next_stage"].as_str(),
        Some("apply")
    );
    assert_eq!(
        by_id("stage_backup_off_skipped")["stage_gate"]["next_stage"].as_str(),
        Some("apply")
    );
    assert_eq!(
        by_id("stage_deps_skipped_allowed")["stage_gate"]["next_stage"].as_str(),
        Some("build")
    );
    assert_eq!(
        by_id("stage_all_complete")["stage_gate"]["reason"].as_str(),
        Some("complete")
    );
    assert_eq!(
        by_id("dirty_tree_refused_before_git")["stage"].as_str(),
        Some("apply")
    );
}

#[test]
fn frozen_surface_and_restart_obligations_are_deterministic() {
    let doc = fixture();
    let by_id = |id: &str| &find_case(&doc, id)["expected"];

    assert_eq!(
        by_id("compat_complete")["compat"]["ok"].as_bool(),
        Some(true)
    );
    assert_eq!(
        by_id("compat_missing_handoff")["verdict"].as_str(),
        Some("refused")
    );
    assert_eq!(
        by_id("compat_missing_handoff")["stage"].as_str(),
        Some("handoff")
    );
    let missing = by_id("compat_missing_sorted")["compat"]["missing"]
        .as_array()
        .expect("missing names");
    let names = missing
        .iter()
        .map(|value| value.as_str().unwrap_or(""))
        .collect::<Vec<_>>();
    assert_eq!(names.first(), Some(&"POST_SWAP_ENV"));
    assert_eq!(names.last(), Some(&"write_handoff"));
    assert!(names.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(
        by_id("compat_extra_names_ignored")["compat"]["ok"].as_bool(),
        Some(true)
    );

    let owned = &by_id("restart_owned_gateway")["restart"];
    assert_eq!(owned["restart"][0].as_str(), Some("gateway:default"));
    assert_eq!(owned["fleet_wide"].as_bool(), Some(true));
    let many = &by_id("restart_fleet_many")["restart"]["restart"];
    assert_eq!(
        many.as_array()
            .expect("restart array")
            .iter()
            .map(|value| value.as_str().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["gateway:alpha", "gateway:beta"]
    );
    let left = &by_id("restart_foreign_checkout_left_alone")["restart"]["left_alone"];
    assert_eq!(left[0].as_str(), Some("gateway:scratch:foreign_checkout"));
    assert_eq!(
        by_id("restart_unknown_home_left_alone")["restart"]["left_alone"][0].as_str(),
        Some("gateway:lost:unknown")
    );
    let drain = &by_id("restart_drain_first")["restart"];
    assert_eq!(
        drain["deferred"][0].as_str(),
        Some("gateway:default:drain_first")
    );
    assert_eq!(drain["drain_required"].as_bool(), Some(true));
    assert_eq!(drain["reason"].as_str(), Some("drain_first"));
    assert_eq!(
        by_id("restart_supervised_sigusr1_pending")["restart"]["deferred"][0].as_str(),
        Some("gateway:srv:sigusr1_pending")
    );
    assert!(
        by_id("restart_supervised_no_pending")["restart"]["deferred"]
            .as_array()
            .expect("deferred")
            .is_empty()
    );
    assert!(
        by_id("restart_dead_gateway_discharged")["restart"]["restart"]
            .as_array()
            .expect("restart")
            .is_empty()
    );
    assert_eq!(
        by_id("restart_manual_serve_deferred")["restart"]["deferred"][0].as_str(),
        Some("serve:default:durable_reminder")
    );
    assert_eq!(
        by_id("restart_manual_serve_owed")["restart"]["deferred"][0].as_str(),
        Some("dashboard:default:reminder_owed")
    );
    assert!(
        by_id("restart_systemd_serve_supervisor_owned")["restart"]["restart"]
            .as_array()
            .expect("restart")
            .is_empty()
    );
    let deduped = by_id("restart_dedupe_and_sort")["restart"]["restart"]
        .as_array()
        .expect("restart");
    assert_eq!(deduped.len(), 2);
}

#[test]
fn post_commit_settlement_stays_a_success_with_an_owed_receipt() {
    let doc = fixture();
    let by_id = |id: &str| &find_case(&doc, id)["expected"];

    let clean = &by_id("settle_clean_success")["receipt"];
    assert_eq!(clean["outcome"].as_str(), Some("success"));
    assert_eq!(clean["exit_code"].as_i64(), Some(0));
    assert_eq!(clean["reason"].as_str(), Some("verified"));
    assert_eq!(
        by_id("settle_clean_success")["verdict"].as_str(),
        Some("proceed")
    );

    let build = &by_id("settle_build_followup_exit_zero")["receipt"];
    assert_eq!(build["exit_code"].as_i64(), Some(0));
    assert_eq!(build["followups"][0].as_str(), Some("build"));
    assert_eq!(build["build_failed"].as_bool(), Some(true));
    assert_eq!(build["tail_owed"].as_bool(), Some(true));
    assert_eq!(
        by_id("settle_build_followup_exit_zero")["verdict"].as_str(),
        Some("owed")
    );

    let tail = &by_id("settle_tail_followup")["receipt"];
    assert_eq!(tail["tail_owed"].as_bool(), Some(true));
    assert_eq!(tail["build_failed"].as_bool(), Some(true));
    let sorted = by_id("settle_followups_sorted")["receipt"]["followups"]
        .as_array()
        .expect("followups");
    let names = sorted
        .iter()
        .map(|value| value.as_str().unwrap_or(""))
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["build", "completion", "maintenance"]);
    assert_eq!(
        by_id("settle_gateway_restart_followup")["receipt"]["followups"][0].as_str(),
        Some("gateway_restart")
    );
    assert_eq!(
        by_id("settle_verify_failure_followup")["receipt"]["followups"][0].as_str(),
        Some("verify")
    );
    let partial = &by_id("settle_user_action_partial")["receipt"];
    assert_eq!(partial["outcome"].as_str(), Some("partial"));
    assert_eq!(partial["exit_code"].as_i64(), Some(1));
    let interrupted = &by_id("settle_interrupted_130")["receipt"];
    assert_eq!(interrupted["outcome"].as_str(), Some("interrupted"));
    assert_eq!(interrupted["exit_code"].as_i64(), Some(130));

    for case in cases(&doc) {
        let receipt = &case["expected"]["receipt"];
        let stages = receipt["stage_names"].as_array().expect("stage_names");
        assert_eq!(stages.len(), 8);
        assert_eq!(receipt["directory"].as_str(), Some("logs/update_receipts"));
    }
}

#[test]
fn overall_precedence_is_a_fixed_ladder() {
    let doc = fixture();
    let by_id = |id: &str| &find_case(&doc, id)["expected"];
    assert_eq!(
        by_id("precedence_admission_beats_compat")["stage"].as_str(),
        Some("admission")
    );
    assert_eq!(
        by_id("precedence_compat_beats_stage")["stage"].as_str(),
        Some("handoff")
    );
    assert_eq!(
        by_id("precedence_stage_beats_settle")["verdict"].as_str(),
        Some("blocked")
    );
    assert_eq!(
        by_id("precedence_owed_after_gate")["stage"].as_str(),
        Some("report")
    );
    assert_eq!(
        by_id("precedence_owed_after_gate")["verdict"].as_str(),
        Some("owed")
    );
}
