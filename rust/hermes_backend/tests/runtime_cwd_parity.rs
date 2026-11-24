//! F8 runtime-cwd — parity for the pure resolution and install-tree decisions.
//!
//! Replays `migration/fixtures/runtime_cwd.json` (generated from the real
//! `agent.runtime_cwd` helpers by `gen_runtime_cwd_fixtures.py`). Nothing here
//! reads the environment, process state, a clock, the filesystem or the
//! network: every input is an injected fact and every path is a component list.

use std::fs;
use std::path::PathBuf;

use hermes_backend::runtime_cwd::{
    CwdFacts, CwdVerdict, agent_cwd_path, agent_cwd_verdict, configured_cwd_path,
    configured_cwd_verdict, context_cwd_path, context_cwd_verdict, declared_session_cwd,
    install_tree_verdict, is_install_tree, scoped_terminal_cwd,
};
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/runtime_cwd.json");
    let text = fs::read_to_string(&path).expect("runtime_cwd fixture exists");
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

fn parts_from(raw: &Value) -> Vec<String> {
    raw.as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("path part").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn facts_from(case: &Value) -> CwdFacts {
    let raw = &case["facts"];
    CwdFacts {
        session_cwd_unset: raw["session_cwd_unset"].as_bool().expect("bool"),
        session_cwd_raw: raw["session_cwd_raw"].as_str().expect("string").to_string(),
        session_dir_exists: raw["session_dir_exists"].as_bool().expect("bool"),
        session_dir_parts: parts_from(&raw["session_dir_parts"]),
        terminal_cwd_raw: raw["terminal_cwd_raw"]
            .as_str()
            .expect("string")
            .to_string(),
        terminal_dir_exists: raw["terminal_dir_exists"].as_bool().expect("bool"),
        terminal_dir_parts: parts_from(&raw["terminal_dir_parts"]),
        launch_dir_parts: parts_from(&raw["launch_dir_parts"]),
        resolved_path_parts: parts_from(&raw["resolved_path_parts"]),
        package_root_parts: parts_from(&raw["package_root_parts"]),
    }
}

fn verdict_from(raw: &Value) -> CwdVerdict {
    let name = raw.as_str().expect("verdict string");
    [
        CwdVerdict::SessionOverride,
        CwdVerdict::SessionOverrideMissingFinal,
        CwdVerdict::TerminalCwd,
        CwdVerdict::Unresolved,
        CwdVerdict::LaunchDir,
        CwdVerdict::InstallTree,
        CwdVerdict::OutsideInstallTree,
    ]
    .into_iter()
    .find(|verdict| verdict.as_str() == name)
    .unwrap_or_else(|| panic!("unknown verdict: {name}"))
}

fn outcome_from(raw: &Value) -> (CwdVerdict, Option<Vec<String>>) {
    let verdict = verdict_from(&raw["verdict"]);
    let path = if raw["path"].is_null() {
        None
    } else {
        Some(parts_from(&raw["path"]))
    };
    (verdict, path)
}

fn assert_outcome(verdict: CwdVerdict, path: Option<&[String]>, expected: &Value, label: &str) {
    let (expected_verdict, expected_path) = outcome_from(expected);
    assert_eq!(verdict, expected_verdict, "{label}");
    match expected_path {
        Some(parts) => {
            let actual = path.unwrap_or_else(|| panic!("{label}: expected a path"));
            assert_eq!(actual, parts.as_slice(), "{label} path");
        }
        None => assert!(path.is_none(), "{label}: expected no path"),
    }
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 24);
    assert_eq!(doc["schema"].as_str(), Some("hermes-runtime-cwd-v1"));
    assert_eq!(
        doc["source"].as_str(),
        Some(
            "agent.runtime_cwd::_is_install_tree + _resolve_configured_cwd + resolve_agent_cwd + resolve_context_cwd + scoped_session_cwd"
        )
    );

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);
        let expected = &case["expected"];

        assert_eq!(
            declared_session_cwd(&facts),
            expected["declared"].as_str().expect("declared string"),
            "declared session cwd for {id}"
        );
        assert_eq!(
            scoped_terminal_cwd(&facts),
            facts.terminal_cwd_raw.trim(),
            "scoped terminal cwd for {id}"
        );

        assert_outcome(
            configured_cwd_verdict(&facts),
            configured_cwd_path(&facts),
            &expected["configured"],
            &format!("configured for {id}"),
        );
        assert_outcome(
            agent_cwd_verdict(&facts),
            Some(agent_cwd_path(&facts)),
            &expected["agent"],
            &format!("agent for {id}"),
        );
        assert_outcome(
            context_cwd_verdict(&facts, true),
            context_cwd_path(&facts, true),
            &expected["context"],
            &format!("context for {id}"),
        );
        assert_outcome(
            context_cwd_verdict(&facts, false),
            context_cwd_path(&facts, false),
            &expected["context_skip_session"],
            &format!("context skip session for {id}"),
        );

        let install_expected = expected["install_tree"].as_bool().expect("install bool");
        let install_verdict = if install_expected {
            CwdVerdict::InstallTree
        } else {
            CwdVerdict::OutsideInstallTree
        };
        assert_eq!(
            install_tree_verdict(&facts),
            install_verdict,
            "install tree for {id}"
        );
        assert_eq!(
            is_install_tree(&facts),
            install_expected,
            "is_install_tree for {id}"
        );
    }
}

#[test]
fn source_order_and_verdict_vocabulary_match_python() {
    let doc = fixture();

    let session = facts_from(find_case(&doc, "session_override_existing"));
    assert_eq!(
        configured_cwd_verdict(&session),
        CwdVerdict::SessionOverride
    );
    assert!(configured_cwd_verdict(&session).is_configured());
    assert_eq!(
        configured_cwd_path(&session),
        Some(session.session_dir_parts.as_slice())
    );

    let terminal = facts_from(find_case(&doc, "terminal_only"));
    assert_eq!(configured_cwd_verdict(&terminal), CwdVerdict::TerminalCwd);
    assert_eq!(
        configured_cwd_path(&terminal),
        Some(terminal.terminal_dir_parts.as_slice())
    );

    let none = facts_from(find_case(&doc, "no_cwd_anywhere"));
    assert_eq!(configured_cwd_verdict(&none), CwdVerdict::Unresolved);
    assert!(configured_cwd_path(&none).is_none());

    // An existing session override beats a valid TERMINAL_CWD.
    let both = facts_from(find_case(&doc, "both_existing_session_wins"));
    assert_eq!(agent_cwd_verdict(&both), CwdVerdict::SessionOverride);
    assert_eq!(agent_cwd_path(&both), both.session_dir_parts.as_slice());

    // A set-but-missing override is not final for the agent, but is final for
    // context discovery (where it yields no configured directory).
    let missing = facts_from(find_case(&doc, "session_missing_falls_to_terminal"));
    assert_eq!(agent_cwd_verdict(&missing), CwdVerdict::TerminalCwd);
    let missing_final = facts_from(find_case(&doc, "session_missing_final_no_terminal"));
    assert_eq!(
        context_cwd_verdict(&missing_final, true),
        CwdVerdict::SessionOverrideMissingFinal
    );
    assert!(context_cwd_path(&missing_final, true).is_none());
    assert_eq!(
        context_cwd_verdict(&missing_final, false),
        CwdVerdict::Unresolved
    );

    // Launch-artifact callers skip the override but keep TERMINAL_CWD.
    let skip = facts_from(find_case(&doc, "skip_session_uses_terminal"));
    assert_eq!(context_cwd_verdict(&skip, false), CwdVerdict::TerminalCwd);
    let skip_no_terminal = facts_from(find_case(&doc, "skip_session_no_terminal_is_unresolved"));
    assert_eq!(
        context_cwd_verdict(&skip_no_terminal, false),
        CwdVerdict::Unresolved
    );

    for verdict in [
        CwdVerdict::SessionOverrideMissingFinal,
        CwdVerdict::Unresolved,
        CwdVerdict::LaunchDir,
        CwdVerdict::InstallTree,
        CwdVerdict::OutsideInstallTree,
    ] {
        assert!(!verdict.is_configured());
    }
    assert_eq!(CwdVerdict::SessionOverride.as_str(), "session_override");
    assert_eq!(CwdVerdict::LaunchDir.as_str(), "launch_dir");
}

#[test]
fn fallback_and_normalization_follow_the_real_helpers() {
    let doc = fixture();
    let none = facts_from(find_case(&doc, "no_cwd_anywhere"));
    assert_eq!(agent_cwd_verdict(&none), CwdVerdict::LaunchDir);
    assert_eq!(agent_cwd_path(&none), none.launch_dir_parts.as_slice());

    let terminal_missing = facts_from(find_case(&doc, "terminal_dir_missing"));
    assert_eq!(agent_cwd_verdict(&terminal_missing), CwdVerdict::LaunchDir);

    let spaced = facts_from(find_case(&doc, "session_raw_surrounding_space"));
    assert_eq!(declared_session_cwd(&spaced), "/work/project");
    let whitespace = facts_from(find_case(&doc, "session_whitespace_only_falls_to_terminal"));
    assert_eq!(declared_session_cwd(&whitespace), "");
    let empty = facts_from(find_case(&doc, "session_set_empty_string"));
    assert_eq!(declared_session_cwd(&empty), "");
    let spaced_terminal = facts_from(find_case(&doc, "terminal_raw_surrounding_space"));
    assert_eq!(scoped_terminal_cwd(&spaced_terminal), "/tmp/terminal");

    // `expanduser()` is an injected fact: the port honors the components as-is.
    let tilde = facts_from(find_case(&doc, "terminal_tilde_expansion"));
    assert_eq!(agent_cwd_path(&tilde), tilde.terminal_dir_parts.as_slice());
}

#[test]
fn install_tree_guard_is_component_containment() {
    let doc = fixture();
    for id in [
        "install_root_exact",
        "install_descendant_deep",
        "session_existing_install_tree_is_legitimate_workspace",
    ] {
        assert_eq!(
            install_tree_verdict(&facts_from(find_case(&doc, id))),
            CwdVerdict::InstallTree,
            "{id}"
        );
    }
    for id in [
        "install_sibling_shared_prefix",
        "install_ancestor_is_outside",
        "install_unrelated",
        "install_nested_sibling",
    ] {
        assert_eq!(
            install_tree_verdict(&facts_from(find_case(&doc, id))),
            CwdVerdict::OutsideInstallTree,
            "{id}"
        );
    }
}
