//! F8 safe-worker policy — parity for the pure bind / fork / read decisions.
//!
//! Replays `migration/fixtures/safe_worker_policy.json` (generated from the real
//! `agent.safe_worker_policy` helpers by `gen_safe_worker_policy_fixtures.py`).
//! Nothing here reads the environment, the process table, a clock, the filesystem
//! or the network, and no subprocess is spawned: every input is an injected fact.

use std::fs;
use std::path::PathBuf;

use hermes_backend::safe_worker_policy::{
    BindKind, ConfigShape, FlagValue, RUNTIME_IMPORTS, WorkerFacts, WorkerVerdict, bind_verdict,
    current_policy_verdict, has_config_snapshot, safe_worker_enabled,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/safe_worker_policy.json");
    let text = fs::read_to_string(&path).expect("safe_worker_policy fixture exists");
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

fn flag_from(raw: &str) -> FlagValue {
    match raw {
        "bool:true" => FlagValue::Bool(true),
        "bool:false" => FlagValue::Bool(false),
        "non_bool" => FlagValue::NonBool,
        other => panic!("unknown flag fact: {other}"),
    }
}

fn facts_from(case: &Value) -> WorkerFacts {
    let raw = &case["facts"];
    let bind_kind = match raw["bind_kind"].as_str() {
        Some("bypass") => BindKind::Bypass,
        Some("ordinary") => BindKind::Ordinary,
        other => panic!("unknown bind kind: {other:?}"),
    };
    let config_shape = match raw["config_shape"].as_str() {
        Some("object") => ConfigShape::Object,
        Some("non_object") => ConfigShape::NonObject,
        other => panic!("unknown config shape: {other:?}"),
    };
    WorkerFacts {
        bind_kind,
        requested_safe_mode: flag_from(raw["requested_safe_mode"].as_str().expect("safe mode")),
        requested_ignore_user_config: flag_from(
            raw["requested_ignore_user_config"]
                .as_str()
                .expect("ignore flag"),
        ),
        config_shape,
        config_serializable: raw["config_serializable"].as_bool().expect("bool"),
        policy_already_bound: raw["policy_already_bound"].as_bool().expect("bool"),
        imported_runtime_modules: raw["imported_runtime_modules"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().expect("module string").to_string())
                    .collect()
            })
            .unwrap_or_default(),
        policy_in_effect: raw["policy_in_effect"].as_bool().expect("bool"),
        policy_safe_mode: raw["policy_safe_mode"].as_bool().expect("bool"),
        policy_pid: raw["policy_pid"].as_i64().expect("pid"),
        current_pid: raw["current_pid"].as_i64().expect("pid"),
    }
}

fn verdict_from(raw: &Value) -> WorkerVerdict {
    let name = raw.as_str().expect("verdict string");
    [
        WorkerVerdict::BoundOrdinary,
        WorkerVerdict::BoundBypass,
        WorkerVerdict::Readable,
        WorkerVerdict::InvalidFlagType,
        WorkerVerdict::InvalidConfigType,
        WorkerVerdict::NonFiniteConfig,
        WorkerVerdict::BypassNeedsFlag,
        WorkerVerdict::AlreadyBound,
        WorkerVerdict::RuntimeImportsPresent,
        WorkerVerdict::CrossFork,
    ]
    .into_iter()
    .find(|verdict| verdict.as_str() == name)
    .unwrap_or_else(|| panic!("unknown verdict: {name}"))
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 24);
    assert_eq!(doc["schema"].as_str(), Some("hermes-safe-worker-policy-v1"));
    assert_eq!(
        doc["source"].as_str(),
        Some(
            "agent.safe_worker_policy::_bind* + _current_policy + safe_worker_enabled + worker_config_snapshot"
        )
    );

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);
        let expected = &case["expected"];

        assert_eq!(
            bind_verdict(&facts),
            verdict_from(&expected["bind"]),
            "bind verdict for {id}"
        );
        assert_eq!(
            current_policy_verdict(&facts),
            verdict_from(&expected["fork"]),
            "fork verdict for {id}"
        );
        assert_eq!(
            safe_worker_enabled(&facts),
            expected["enabled"].as_bool().expect("enabled bool"),
            "enabled for {id}"
        );
        assert_eq!(
            has_config_snapshot(&facts),
            expected["snapshot"].as_bool().expect("snapshot bool"),
            "snapshot for {id}"
        );
    }
}

#[test]
fn bind_guard_order_and_vocabulary_match_python() {
    let doc = fixture();

    let clean = facts_from(find_case(&doc, "ordinary_clean_bind"));
    assert_eq!(bind_verdict(&clean), WorkerVerdict::BoundOrdinary);
    assert!(bind_verdict(&clean).is_allowed());

    let bypass = facts_from(find_case(&doc, "bypass_safe_mode_only"));
    assert_eq!(bind_verdict(&bypass), WorkerVerdict::BoundBypass);

    // The ordinary entry point never inspects the flags; the bypass does.
    let ignored = facts_from(find_case(&doc, "ordinary_non_bool_flags_are_ignored"));
    assert_eq!(bind_verdict(&ignored), WorkerVerdict::BoundOrdinary);
    let bad_flag = facts_from(find_case(&doc, "bypass_non_bool_safe_mode"));
    assert_eq!(bind_verdict(&bad_flag), WorkerVerdict::InvalidFlagType);
    let no_flag = facts_from(find_case(&doc, "bypass_no_flags_refused"));
    assert_eq!(bind_verdict(&no_flag), WorkerVerdict::BypassNeedsFlag);

    // Earlier guards win over later ones, in `_bind`'s source order.
    for (id, expected) in [
        (
            "bypass_no_flags_beats_already_bound",
            WorkerVerdict::BypassNeedsFlag,
        ),
        (
            "non_object_config_beats_already_bound",
            WorkerVerdict::InvalidConfigType,
        ),
        (
            "non_finite_config_beats_already_bound",
            WorkerVerdict::NonFiniteConfig,
        ),
        (
            "already_bound_beats_runtime_import",
            WorkerVerdict::AlreadyBound,
        ),
        (
            "ordinary_non_object_config",
            WorkerVerdict::InvalidConfigType,
        ),
        ("ordinary_non_finite_config", WorkerVerdict::NonFiniteConfig),
        ("ordinary_already_bound", WorkerVerdict::AlreadyBound),
        (
            "ordinary_runtime_import_blocks",
            WorkerVerdict::RuntimeImportsPresent,
        ),
    ] {
        assert_eq!(
            bind_verdict(&facts_from(find_case(&doc, id))),
            expected,
            "{id}"
        );
    }

    for verdict in [
        WorkerVerdict::InvalidFlagType,
        WorkerVerdict::InvalidConfigType,
        WorkerVerdict::NonFiniteConfig,
        WorkerVerdict::BypassNeedsFlag,
        WorkerVerdict::AlreadyBound,
        WorkerVerdict::RuntimeImportsPresent,
        WorkerVerdict::CrossFork,
    ] {
        assert!(!verdict.is_allowed());
    }
    assert_eq!(WorkerVerdict::BoundOrdinary.as_str(), "bound_ordinary");
    assert_eq!(WorkerVerdict::CrossFork.as_str(), "cross_fork");
}

#[test]
fn runtime_import_set_matches_the_real_module() {
    // Pinned set from `agent.safe_worker_policy._RUNTIME_IMPORTS`; a new runtime
    // import in Python fails the fixture freshness test, so this must agree.
    let real_set = [
        "run_agent",
        "model_tools",
        "hermes_cli.config",
        "hermes_cli.env_loader",
        "hermes_cli.plugins",
        "providers",
        "agent.agent_init",
    ];
    assert_eq!(RUNTIME_IMPORTS.len(), real_set.len());
    for name in real_set {
        assert!(
            RUNTIME_IMPORTS.contains(&name),
            "missing runtime import {name}"
        );
    }

    let inert = facts_from(find_case(&fixture(), "unrelated_import_is_inert"));
    assert_eq!(bind_verdict(&inert), WorkerVerdict::BoundOrdinary);
    let blocked = facts_from(find_case(&fixture(), "multiple_runtime_imports_block"));
    assert_eq!(bind_verdict(&blocked), WorkerVerdict::RuntimeImportsPresent);
}

#[test]
fn read_helpers_fail_closed_when_the_policy_crossed_a_fork() {
    let doc = fixture();
    let fork = facts_from(find_case(&doc, "cross_fork_record_unreadable"));
    assert_eq!(current_policy_verdict(&fork), WorkerVerdict::CrossFork);
    assert!(!safe_worker_enabled(&fork));
    assert!(!has_config_snapshot(&fork));

    let enabled = facts_from(find_case(&doc, "bypass_safe_mode_only"));
    assert_eq!(current_policy_verdict(&enabled), WorkerVerdict::Readable);
    assert!(safe_worker_enabled(&enabled));
    assert!(has_config_snapshot(&enabled));

    let snapshot = facts_from(find_case(&doc, "snapshot_without_safe_mode"));
    assert!(!safe_worker_enabled(&snapshot));
    assert!(has_config_snapshot(&snapshot));
}
