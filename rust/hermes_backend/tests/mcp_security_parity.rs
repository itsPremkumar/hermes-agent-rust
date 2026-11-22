//! F8 MCP security — parity for the pure trust / command / env decisions.
//!
//! Replays `migration/fixtures/mcp_security.json` (generated from the real
//! `hermes_cli.mcp_security` helpers by `gen_mcp_security_fixtures.py`). Nothing
//! here reads the environment, the filesystem or the network, and no MCP server
//! is spawned: every input is an injected opaque fact.

use std::fs;
use std::path::PathBuf;

use hermes_backend::mcp_security::{
    EnvPolicy, McpFacts, McpVerdict, command_allowed, env_var_policy, trust_verdict,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/mcp_security.json");
    let text = fs::read_to_string(&path).expect("mcp_security fixture exists");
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

fn facts_from(case: &Value) -> McpFacts {
    let raw = &case["facts"];
    McpFacts {
        name: raw["name"].as_str().unwrap_or_default().to_string(),
        command: raw["command"].as_str().unwrap_or_default().to_string(),
        args: raw["args"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default(),
        env: raw["env"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        (
                            item["key"].as_str().unwrap_or_default().to_string(),
                            item["value"].as_str().unwrap_or_default().to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn verdict_names(issues: &[McpVerdict]) -> Vec<String> {
    issues
        .iter()
        .map(|verdict| verdict.as_str().to_string())
        .collect()
}

fn expected_names(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("verdict string").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn env_value(policy: &EnvPolicy) -> Value {
    json!({
        "verdict": policy.verdict.as_str(),
        "scanned_values": policy.scanned_values,
        "assignment_keys": policy.assignment_keys,
        "has_var_refs": policy.has_var_refs,
    })
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 24);
    assert_eq!(doc["schema"].as_str(), Some("hermes-mcp-security-v1"));
    assert_eq!(
        doc["source"].as_str(),
        Some("hermes_cli.mcp_security::validate_mcp_server_entry + private helpers")
    );

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);

        assert_eq!(
            verdict_names(&trust_verdict(&facts)),
            expected_names(&case["expected_trust"]),
            "trust verdict for {id}"
        );
        assert_eq!(
            verdict_names(&command_allowed(&facts)),
            expected_names(&case["expected_command"]),
            "command decision for {id}"
        );
        assert_eq!(
            env_value(&env_var_policy(&facts)),
            case["expected_env"],
            "env policy for {id}"
        );
    }
}

#[test]
fn verdict_vocabulary_matches_python_warning_categories() {
    let doc = fixture();

    let trusted = facts_from(find_case(&doc, "clean_npx"));
    assert_eq!(trust_verdict(&trusted), Vec::<McpVerdict>::new());
    assert!(trust_verdict(&trusted).is_empty());
    assert!(command_allowed(&trusted).is_empty());
    assert!(env_var_policy(&trusted).verdict.is_allowed());

    let egress = facts_from(find_case(&doc, "bash_network_egress"));
    assert_eq!(trust_verdict(&egress), vec![McpVerdict::NetworkEgress]);
    assert!(!McpVerdict::NetworkEgress.is_allowed());

    let exfil = facts_from(find_case(&doc, "bash_exfiltration"));
    assert_eq!(
        trust_verdict(&exfil),
        vec![McpVerdict::NetworkEgressExfiltration]
    );
    let persistence = facts_from(find_case(&doc, "bash_ssh_persistence"));
    assert_eq!(trust_verdict(&persistence), vec![McpVerdict::OsPersistence]);
    let ioc = facts_from(find_case(&doc, "ioc_in_command"));
    assert_eq!(trust_verdict(&ioc), vec![McpVerdict::KnownIoc]);

    // Two independent warnings co-exist in Python's emit order.
    let both = facts_from(find_case(&doc, "bash_egress_and_persistence"));
    assert_eq!(
        trust_verdict(&both),
        vec![McpVerdict::NetworkEgress, McpVerdict::OsPersistence]
    );

    // The module has no "ask" state: every non-empty verdict is a deny reason.
    for verdict in [
        McpVerdict::KnownIoc,
        McpVerdict::NetworkEgress,
        McpVerdict::NetworkEgressExfiltration,
        McpVerdict::OsPersistence,
    ] {
        assert!(!verdict.is_allowed());
    }
    assert_eq!(McpVerdict::Trusted.as_str(), "trusted");
    assert_eq!(McpVerdict::OsPersistence.as_str(), "os_persistence");
}

#[test]
fn ioc_short_circuits_and_name_is_not_a_decision_input() {
    let doc = fixture();
    let case = find_case(&doc, "ioc_in_args_short_circuits");
    let facts = facts_from(case);

    // IOC denies trust even though the command-only check finds no shell script.
    assert_eq!(trust_verdict(&facts), vec![McpVerdict::KnownIoc]);
    assert!(command_allowed(&facts).is_empty());

    // The name only appears in Python's warning text; it never affects a verdict.
    let mut renamed = facts.clone();
    renamed.name = "a-completely-different-name".to_string();
    assert_eq!(trust_verdict(&renamed), trust_verdict(&facts));
    assert_eq!(command_allowed(&renamed), command_allowed(&facts));
    assert_eq!(env_var_policy(&renamed), env_var_policy(&facts));
}

#[test]
fn wrapper_peeling_and_env_policy_are_byte_exact() {
    let doc = fixture();

    for id in [
        "env_wrapper_egress",
        "sudo_wrapper_persistence",
        "timeout_wrapper_egress",
        "nice_wrapper_egress",
        "ionice_wrapper_egress",
        "chrt_wrapper_egress",
        "taskset_wrapper_egress",
        "env_split_string_egress",
    ] {
        let case = find_case(&doc, id);
        let facts = facts_from(case);
        assert_eq!(
            verdict_names(&command_allowed(&facts)),
            expected_names(&case["expected_command"]),
            "wrapped command for {id}"
        );
    }

    let not_shell = facts_from(find_case(&doc, "wrapper_operand_not_shell"));
    assert!(command_allowed(&not_shell).is_empty());

    let assignment = env_var_policy(&facts_from(find_case(&doc, "env_assignment_before_shell")));
    assert_eq!(assignment.assignment_keys, vec!["X".to_string()]);

    let refs = env_var_policy(&facts_from(find_case(&doc, "env_var_references")));
    assert!(refs.has_var_refs);
    assert_eq!(refs.scanned_values, 2);

    // Env values are never returned: only a count and keys are surfaced.
    let ioc_env = env_var_policy(&facts_from(find_case(&doc, "ioc_in_env_value")));
    assert_eq!(ioc_env.verdict, McpVerdict::KnownIoc);
    assert_eq!(ioc_env.scanned_values, 1);
    assert!(ioc_env.assignment_keys.is_empty());
}
