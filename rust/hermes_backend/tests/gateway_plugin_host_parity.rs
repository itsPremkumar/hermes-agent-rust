//! F8-Plugin — byte/field parity for the plugin host / loader / API decision core.
//!
//! Replays `migration/fixtures/gateway_plugin_host.json` (generated from the pinned Python
//! sources by `migration/gen_gateway_plugin_host_fixtures.py`). No module is loaded, no plugin
//! executed and no filesystem/env/clock/network/process state is read: every input is an
//! injected fact and every result is a plain serializable verdict.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_plugin_host::{
    HOST_DEGRADED_HOOKS, HOST_OBJECT_BASES, HOST_PROCESS_ENV, HOST_REMOTE_FACADES,
    HOST_SKIPPED_CTX_METHODS, HOST_UNSUPPORTED_CTX_METHODS, PluginHostFacts, RESTART_BUDGET,
    RESTART_WINDOW_SECS, TXN_PHASES, VALID_PLUGIN_KINDS, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_plugin_host.json");
    let text = fs::read_to_string(&path).expect("gateway_plugin_host fixture exists");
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

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-gateway-plugin-host-v1")
    );
    assert_eq!(cases(&doc).len(), 43);
    assert!(
        doc["partial"]
            .as_str()
            .expect("partial")
            .contains("no module loading"),
    );

    for case in cases(&doc) {
        let name = case["id"].as_str().expect("case id");
        let facts = PluginHostFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(&actual, &case["expected"], "verdict for {name}");
    }
}

#[test]
fn pinned_vocabulary_matches_the_recorded_contract() {
    let doc = fixture();
    assert_eq!(doc["host_process_env"].as_str(), Some(HOST_PROCESS_ENV));
    assert_eq!(doc["restart_budget"].as_u64(), Some(RESTART_BUDGET as u64));
    assert_eq!(
        doc["restart_window_secs"].as_u64(),
        Some(RESTART_WINDOW_SECS as u64)
    );
    assert_eq!(
        doc["valid_plugin_kinds"]
            .as_array()
            .expect("valid kinds")
            .iter()
            .map(|value| value.as_str().expect("kind string"))
            .collect::<Vec<_>>(),
        VALID_PLUGIN_KINDS
    );
    assert_eq!(
        doc["transaction_phases"]
            .as_array()
            .expect("phases")
            .iter()
            .map(|value| value.as_str().expect("phase string"))
            .collect::<Vec<_>>(),
        TXN_PHASES
    );

    let recorded = |key: &str| -> BTreeSet<String> {
        doc[key]
            .as_array()
            .expect(key)
            .iter()
            .map(|value| value.as_str().expect("string").to_string())
            .collect()
    };
    let pinned = |entries: &[&str]| -> BTreeSet<String> {
        entries.iter().map(|entry| (*entry).to_string()).collect()
    };
    assert_eq!(
        recorded("unsupported_ctx_methods"),
        pinned(HOST_UNSUPPORTED_CTX_METHODS)
    );
    assert_eq!(
        recorded("skipped_ctx_methods"),
        pinned(HOST_SKIPPED_CTX_METHODS)
    );
    assert_eq!(recorded("ctx_facades"), pinned(HOST_REMOTE_FACADES));
    assert_eq!(recorded("object_bases"), pinned(HOST_OBJECT_BASES));
    assert_eq!(recorded("degraded_hooks"), pinned(HOST_DEGRADED_HOOKS));
}

#[test]
fn ids_are_unique_and_every_verdict_has_the_typed_shape() {
    let doc = fixture();
    let ids: BTreeSet<&str> = cases(&doc)
        .iter()
        .map(|case| case["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids.len(), cases(&doc).len());

    let keys = [
        "kind",
        "enable",
        "isolation",
        "entrypoint",
        "ctx",
        "secret",
        "boundary",
        "transaction",
    ];
    for case in cases(&doc) {
        for key in keys {
            assert!(
                case["expected"][key].is_object(),
                "{} has {key}",
                case["id"]
            );
        }
        assert!(case["expected"]["fail_closed"].is_boolean());
        assert!(case["expected"]["reasons"].is_array());
    }
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 7);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        10
    );
}

#[test]
fn boundary_violations_and_unpublished_api_fail_closed() {
    let doc = fixture();
    for id in [
        "unpublished_import",
        "published_module_underscore_name",
        "core_file_touch",
        "lint_regression",
    ] {
        let expected = &find_case(&doc, id)["expected"];
        assert_eq!(
            expected["boundary"]["allowed"].as_bool(),
            Some(false),
            "{id}"
        );
        assert_eq!(expected["fail_closed"].as_bool(), Some(true), "{id}");
        assert!(
            expected["reasons"]
                .as_array()
                .expect("reasons")
                .iter()
                .any(|reason| reason.as_str().is_some_and(|s| s.starts_with("boundary:"))),
            "{id} records a boundary reason"
        );
    }
    let clean = &find_case(&doc, "clean_bundled_register_tool")["expected"];
    assert_eq!(clean["boundary"]["allowed"].as_bool(), Some(true));
    assert_eq!(clean["fail_closed"].as_bool(), Some(false));
    assert!(clean["reasons"].as_array().expect("reasons").is_empty());
}

#[test]
fn isolation_frozen_ctx_and_secret_refusals_fail_closed() {
    let doc = fixture();
    for id in [
        "host_mode_unrouted_user_import",
        "frozen_fields_refused",
        "unsupported_ctx_method_in_host",
        "tool_override_without_capability",
        "secret_cross_profile",
        "secret_unscoped",
        "secret_multiplex_inactive",
    ] {
        let expected = &find_case(&doc, id)["expected"];
        assert_eq!(expected["fail_closed"].as_bool(), Some(true), "{id}");
    }
    let nested = &find_case(&doc, "host_process_never_spawns_host")["expected"];
    assert_eq!(
        nested["isolation"]["resolved_mode"].as_str(),
        Some("in_process")
    );
    assert_eq!(nested["entrypoint"]["resolved"].as_bool(), Some(true));
    assert_eq!(
        find_case(&doc, "host_mode_unrouted_user_import")["expected"]["isolation"]["refusal"]
            .as_str(),
        Some("in_process_user_import_refused")
    );
    assert_eq!(
        find_case(&doc, "frozen_fields_refused")["expected"]["ctx"]["frozen_violations"]
            .as_array()
            .expect("frozen violations")
            .iter()
            .map(|value| value.as_str().expect("string"))
            .collect::<Vec<_>>(),
        ["_manager", "spawn_task"]
    );
}

#[test]
fn transaction_phases_and_rollback_are_deterministic() {
    let doc = fixture();
    let clean = &find_case(&doc, "txn_clean_commit")["expected"]["transaction"];
    assert_eq!(clean["committed"].as_bool(), Some(true));
    assert_eq!(
        clean["phases"].as_array().expect("phases").len(),
        TXN_PHASES.len()
    );
    assert_eq!(
        clean["rollback"]
            .as_array()
            .expect("rollback")
            .iter()
            .map(|value| value.as_str().expect("string"))
            .collect::<Vec<_>>(),
        [
            "restore_target",
            "restore_venv",
            "drop_carried_files",
            "discard_staged"
        ]
    );

    let failed = &find_case(&doc, "txn_phase_failed_rollback")["expected"]["transaction"];
    assert_eq!(failed["committed"].as_bool(), Some(false));
    assert_eq!(
        failed["refusal"].as_str(),
        Some("phase_failed:digest_check")
    );
    assert_eq!(
        failed["rollback"]
            .as_array()
            .expect("rollback")
            .iter()
            .map(|value| value.as_str().expect("string"))
            .collect::<Vec<_>>(),
        ["restore_venv", "drop_carried_files", "discard_staged"]
    );

    for id in [
        "txn_pinned_refusal",
        "txn_dependency_consent",
        "txn_no_owned_checkout",
    ] {
        let txn = &find_case(&doc, id)["expected"]["transaction"];
        assert_eq!(txn["phases"].as_array().expect("phases").len(), 0, "{id}");
        assert!(
            txn["rollback"].as_array().expect("rollback").is_empty(),
            "{id}"
        );
    }
}
