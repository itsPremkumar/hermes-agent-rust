//! F1 tools-config-mcp — parity for the pure filter / enable-disable decisions.
//!
//! Replays `migration/fixtures/tools_config_mcp.json` (generated from the real
//! `hermes_cli.tools_config_mcp` helpers by `gen_tools_config_mcp_fixtures.py`).
//! Nothing here reads the environment, the filesystem, the network or a config
//! file, and no MCP server is probed: every input is an injected opaque fact.

use std::fs;
use std::path::PathBuf;

use hermes_backend::tools_config_mcp::{
    McpChangeAction, McpConfigFacts, apply_mcp_change, apply_mcp_checklist, classify_targets,
    decide, matches_name_filter, mcp_preselected, successful_targets,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/tools_config_mcp.json");
    let text = fs::read_to_string(&path).expect("tools_config_mcp fixture exists");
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

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn opt_string_array(value: &Value) -> Option<Vec<String>> {
    if value.is_null() {
        None
    } else {
        Some(string_array(value))
    }
}

fn usize_array(value: &Value) -> Vec<usize> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_u64().unwrap_or_default() as usize)
                .collect()
        })
        .unwrap_or_default()
}

fn pairs(value: &Value) -> Vec<(String, Vec<String>)> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    (
                        item[0].as_str().unwrap_or_default().to_string(),
                        string_array(&item[1]),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn facts_from(case: &Value) -> McpConfigFacts {
    let raw = &case["facts"];
    McpConfigFacts {
        server_name: raw["server_name"].as_str().unwrap_or_default().to_string(),
        tool_names: string_array(&raw["tool_names"]),
        include: opt_string_array(&raw["include"]),
        exclude: opt_string_array(&raw["exclude"]),
        chosen: usize_array(&raw["chosen"]),
        targets: string_array(&raw["targets"]),
        rejected: string_array(&raw["rejected"]),
        action: McpChangeAction::from_wire(raw["change_action"].as_str().unwrap_or_default()),
        server_excludes: pairs(&raw["server_excludes"]),
    }
}

fn expected_checklist(value: &Value) -> Value {
    json!({
        "include": opt_string_array(&value["include"]),
        "exclude": opt_string_array(&value["exclude"]),
    })
}

fn checklist_value(result: &hermes_backend::tools_config_mcp::ChecklistResult) -> Value {
    json!({
        "include": result.include,
        "exclude": result.exclude,
    })
}

fn change_value(result: &hermes_backend::tools_config_mcp::ChangeResult) -> Value {
    let changed: Vec<Value> = result
        .changed_excludes
        .iter()
        .map(|(name, exclude)| json!([name, exclude]))
        .collect();
    json!({
        "changed_excludes": changed,
        "failed_servers": result.failed_servers,
    })
}

fn expected_change(value: &Value) -> Value {
    json!({
        "changed_excludes": value["changed_excludes"],
        "failed_servers": value["failed_servers"],
    })
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 22);
    assert_eq!(doc["schema"].as_str(), Some("hermes-tools-config-mcp-v1"));
    assert!((doc["partial"].as_str().unwrap_or_default()).contains("no fs"));

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);
        let verdict = decide(&facts);
        let expected = &case["expected"];

        assert_eq!(
            verdict.preselected,
            usize_array(&expected["preselected"]),
            "preselected for {id}"
        );
        assert_eq!(
            checklist_value(&verdict.checklist),
            expected_checklist(&expected["checklist"]),
            "checklist filter for {id}"
        );
        assert_eq!(
            verdict.checklist.glob_shadowed,
            string_array(&expected["glob_shadowed"]),
            "glob_shadowed for {id}"
        );
        assert_eq!(
            verdict.toolset_targets,
            string_array(&expected["toolset_targets"]),
            "toolset targets for {id}"
        );
        assert_eq!(
            verdict.mcp_targets,
            string_array(&expected["mcp_targets"]),
            "mcp targets for {id}"
        );
        assert_eq!(
            change_value(&verdict.change),
            expected_change(expected),
            "change decision for {id}"
        );
        assert_eq!(
            verdict.successful,
            string_array(&expected["successful"]),
            "successful targets for {id}"
        );
    }
}

#[test]
fn matcher_uses_exact_then_glob_semantics() {
    let doc = fixture();
    let exact = facts_from(find_case(&doc, "matcher_exact_outranks_glob"));
    let patterns = vec!["star*name".to_string()];
    assert!(matches_name_filter("star*name", &patterns));
    assert!(matches_name_filter("starXname", &patterns));
    assert!(!matches_name_filter("other", &patterns));
    assert!(!matches_name_filter("anything", &[]));

    let question = vec!["tool?".to_string()];
    assert!(matches_name_filter("tool1", &question));
    assert!(!matches_name_filter("tool12", &question));

    let class = vec!["[ab]_tool".to_string()];
    assert!(matches_name_filter("a_tool", &class));
    assert!(matches_name_filter("b_tool", &class));
    assert!(!matches_name_filter("c_tool", &class));

    let negated = vec!["[!ab]_tool".to_string()];
    assert!(matches_name_filter("c_tool", &negated));
    assert!(!matches_name_filter("a_tool", &negated));

    // Preselected for the exact-membership case omits the matching tool.
    assert_eq!(mcp_preselected(&exact), vec![1]);
}

#[test]
fn empty_include_is_block_all_and_empty_exclude_is_unfiltered() {
    let doc = fixture();
    let blocked = facts_from(find_case(&doc, "include_empty_block_all"));
    assert!(mcp_preselected(&blocked).is_empty());
    assert_eq!(
        apply_mcp_checklist(&blocked).include,
        Some(Vec::<String>::new())
    );

    let unfiltered = facts_from(find_case(&doc, "unfiltered_all_chosen"));
    assert_eq!(mcp_preselected(&unfiltered), vec![0, 1, 2]);
}

#[test]
fn glob_excludes_are_preserved_and_shadowed_checks_are_reported() {
    let doc = fixture();
    let shadowed = facts_from(find_case(&doc, "exclude_glob_shadowed_recheck"));
    let result = apply_mcp_checklist(&shadowed);
    assert_eq!(result.include, None);
    assert_eq!(result.exclude, Some(vec!["*team*".to_string()]));
    assert_eq!(
        result.glob_shadowed,
        vec!["other_team_tool".to_string(), "team_member".to_string()]
    );

    let mixed = facts_from(find_case(&doc, "exclude_mixed_sorted"));
    let mixed_result = apply_mcp_checklist(&mixed);
    assert_eq!(
        mixed_result.exclude,
        Some(vec![
            "team*".to_string(),
            "alpha".to_string(),
            "beta".to_string(),
        ])
    );
}

#[test]
fn change_split_and_success_filter_are_pure() {
    let doc = fixture();
    let mixed = facts_from(find_case(&doc, "change_mixed_targets"));
    let split = classify_targets(&mixed);
    assert_eq!(split.toolset_targets, vec!["file", "web"]);
    assert_eq!(split.mcp_targets, vec!["srv:alpha", "missing:x"]);

    let change = apply_mcp_change(&mixed);
    assert_eq!(change.failed_servers, vec!["missing".to_string()]);
    assert_eq!(
        successful_targets(&mixed, &change.failed_servers),
        vec!["file".to_string(), "srv:alpha".to_string()]
    );

    let colon = facts_from(find_case(&doc, "change_tool_name_with_colon"));
    assert_eq!(
        apply_mcp_change(&colon).changed_excludes,
        vec![("srv".to_string(), vec!["ns:tool".to_string()])]
    );

    // Server name only appears in Python warning text; it is not a decision input.
    let mut renamed = facts_from(find_case(&doc, "exclude_glob_star"));
    renamed.server_name = "a-completely-different-server".to_string();
    assert_eq!(
        decide(&renamed),
        decide(&facts_from(find_case(&doc, "exclude_glob_star")))
    );
}
