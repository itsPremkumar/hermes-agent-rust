//! F10 gateway-slash-exec — parity for the slash discovery/execution decision core.
//!
//! Replays `migration/fixtures/gateway_slash_exec.json` (generated from the pinned Python sources
//! by `gen_gateway_slash_exec_fixtures.py`). No filesystem, env, clock, network, plugin or process
//! state is read: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_slash_exec::{
    CatalogSource, EXEC_QUICK_COMMAND_TIMEOUT_S, ExecutionRoute, FORCE_ENV_PREFIX, SlashFacts,
    decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_slash_exec.json");
    let text = fs::read_to_string(&path).expect("gateway slash exec fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["name"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-slash-exec-v1"));
    assert!(
        doc["partial"]
            .as_str()
            .expect("partial")
            .contains("injected facts")
    );
    assert_eq!(
        doc["exec_timeout_s"].as_u64(),
        Some(EXEC_QUICK_COMMAND_TIMEOUT_S)
    );
    assert_eq!(doc["force_env_prefix"].as_str(), Some(FORCE_ENV_PREFIX));
    assert_eq!(doc["reviewed_read"].as_array().expect("read").len(), 6);
    assert_eq!(doc["reviewed_control"][0].as_str(), Some("title"));
    assert_eq!(cases(&doc).len(), 47);

    for case in cases(&doc) {
        let name = case["name"].as_str().expect("case name");
        let facts = SlashFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(&actual, &case["expected"], "verdict for {name}");
    }
}

#[test]
fn catalog_extension_rows_are_never_suppressed_by_desktop_curation() {
    let doc = fixture();
    let case = find_case(&doc, "catalog_quick_plugin_skill_bundle_extensions_flow");
    let facts = SlashFacts::from_value(&case["input"]);
    let verdict = decide(&facts);
    let plugin = verdict
        .catalog
        .rows
        .iter()
        .find(|row| row.name == "/ship-it")
        .expect("plugin row");
    assert_eq!(plugin.source, CatalogSource::Plugin);
    assert!(plugin.extension && plugin.discoverable);
    assert!(verdict.discovery.rows.contains(&"/ship-it".to_string()));
    assert!(
        verdict
            .discovery
            .suggestions
            .contains(&"/ship-it".to_string())
    );

    let bundle = verdict
        .catalog
        .rows
        .iter()
        .find(|row| row.source == CatalogSource::Bundle)
        .expect("bundle row");
    assert!(bundle.extension && bundle.discoverable);
    assert_eq!(
        case["expected"]["execution"]["route"].as_str(),
        Some("local_exec")
    );
}

#[test]
fn discovery_requires_read_and_exact_profile_before_any_projection() {
    let doc = fixture();
    for name in [
        "discovery_profile_actor_mismatch",
        "discovery_capability_missing",
        "discovery_invalid_params",
        "discovery_missing_session_refused",
        "discovery_foreign_profile_refused",
    ] {
        let case = find_case(&doc, name);
        let verdict = decide(&SlashFacts::from_value(&case["input"]));
        assert!(!verdict.discovery.allowed, "{name}");
        assert!(verdict.fail_closed, "{name}");
        assert!(verdict.discovery.rows.is_empty(), "{name}");
        assert!(verdict.discovery.completion_items.is_empty(), "{name}");
    }
    let owned = find_case(&doc, "discovery_own_named_profile_accepted");
    let verdict = decide(&SlashFacts::from_value(&owned["input"]));
    assert!(verdict.discovery.allowed);
    assert!(!verdict.fail_closed);
}

#[test]
fn reviewed_reads_alias_resolution_and_busy_refusal() {
    let doc = fixture();
    let alias = find_case(&doc, "exec_help_alias_local_read");
    let verdict = decide(&SlashFacts::from_value(&alias["input"]));
    assert_eq!(verdict.execution.route, ExecutionRoute::LocalExec);
    assert!(verdict.execution.alias_used);
    assert_eq!(verdict.execution.output, "Available commands:");

    let skill_alias = find_case(&doc, "exec_quick_alias_to_skill_merges_args");
    let verdict = decide(&SlashFacts::from_value(&skill_alias["input"]));
    assert_eq!(verdict.execution.route, ExecutionRoute::Skill);
    assert_eq!(verdict.execution.arg, "explain");
    assert!(verdict.execution.skill.is_some());

    let plain = find_case(&doc, "exec_status_mid_turn_plain_allowed");
    let verdict = decide(&SlashFacts::from_value(&plain["input"]));
    assert_eq!(verdict.execution.route, ExecutionRoute::LocalExec);
    assert!(!verdict.execution.busy_rejected);

    let idle_only = find_case(&doc, "exec_whoami_mid_turn_idle_only_busy");
    let verdict = decide(&SlashFacts::from_value(&idle_only["input"]));
    assert_eq!(verdict.execution.route, ExecutionRoute::Busy);
    assert!(verdict.execution.busy_rejected);

    let drain = find_case(&doc, "exec_drain_rejects_plain_read");
    let verdict = decide(&SlashFacts::from_value(&drain["input"]));
    assert_eq!(verdict.execution.detail, "drain");
}

#[test]
fn capability_and_source_gates_fail_closed_without_legacy_fallback() {
    let doc = fixture();
    for name in [
        "exec_title_query_needs_control",
        "exec_skill_without_submit_capability",
        "exec_caller_supplied_source_refused",
        "exec_unregistered_source_refused",
        "exec_profile_mismatch_refused",
        "exec_missing_read_capability_refused",
        "exec_plugin_slash_access_denied",
        "exec_quick_alias_cycle_refused",
        "exec_dispatch_name_with_arg_invalid",
        "exec_empty_command_invalid",
        "exec_invalid_params_refused",
        "exec_unsupported_quick_type",
        "exec_quick_exec_without_cwd_refused",
    ] {
        let case = find_case(&doc, name);
        let verdict = decide(&SlashFacts::from_value(&case["input"]));
        assert!(verdict.execution.refusal != "none", "{name}");
        assert!(verdict.execution.fail_closed, "{name}");
        assert!(verdict.fail_closed, "{name}");
        assert!(verdict.execution.result_type.is_empty(), "{name}");
        assert!(verdict.execution.runner.is_none(), "{name}");
        assert!(!verdict.execution.detail.contains("legacy"), "{name}");
    }

    let plugin = find_case(&doc, "exec_plugin_command_runs_in_runner");
    let verdict = decide(&SlashFacts::from_value(&plugin["input"]));
    assert_eq!(verdict.execution.route, ExecutionRoute::RunnerExec);
    let runner = verdict.execution.runner.expect("plugin runner directive");
    assert_eq!(runner.kind, "plugin");
    assert_eq!(runner.timeout_s, EXEC_QUICK_COMMAND_TIMEOUT_S);
    assert!(runner.slash_access_checked);
}

#[test]
fn exec_env_is_sanitized_and_deterministic_for_every_case() {
    let doc = fixture();
    for case in cases(&doc) {
        let name = case["name"].as_str().expect("case name");
        let facts = SlashFacts::from_value(&case["input"]);
        let plan = decide(&facts).exec_env;
        assert_eq!(plan.timeout_s, EXEC_QUICK_COMMAND_TIMEOUT_S, "{name}");
        assert!(plan.redact_output, "{name}");
        assert!(plan.own_process_group, "{name}");
        assert_eq!(plan.force_prefix, FORCE_ENV_PREFIX, "{name}");
        assert_eq!(plan.dropped, {
            let mut dropped = plan.dropped.clone();
            dropped.sort();
            dropped.dedup();
            dropped
        });
        for entry in &plan.kept {
            assert!(!entry.key.starts_with(FORCE_ENV_PREFIX), "{name}");
            assert_eq!(entry.key, entry.key.to_ascii_uppercase(), "{name}");
        }
    }
    let case = find_case(&doc, "exec_env_scrubs_secrets_and_unwraps_trusted_force");
    let verdict = decide(&SlashFacts::from_value(&case["input"]));
    let keys: Vec<&str> = verdict
        .exec_env
        .kept
        .iter()
        .map(|entry| entry.key.as_str())
        .collect();
    assert_eq!(keys, vec!["PATH", "TEAM_VAR"]);
    assert!(
        verdict
            .exec_env
            .dropped
            .contains(&"OPENAI_API_KEY".to_string())
    );
    assert!(
        verdict
            .exec_env
            .dropped
            .contains(&"_HERMES_FORCE_TEAM_VAR".to_string())
    );

    let base = find_case(&doc, "exec_env_base_force_never_unwraps");
    let verdict = decide(&SlashFacts::from_value(&base["input"]));
    assert!(verdict.exec_env.kept.is_empty());
}
