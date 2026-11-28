//! F9 gateway-mcp — parity for the pure MCP client / discovery decisions.
//!
//! Replays `migration/fixtures/gateway_mcp.json` (generated from the real
//! Python by `migration/gen_gateway_mcp_fixtures.py`). Nothing here reads the
//! environment, the filesystem or the network, and no MCP server is spawned:
//! every input is an injected fact. The one non-serde fact,
//! `mcp_security::McpFacts`, is assembled by hand from the fixture's opaque
//! `stdio_trust` JSON, exactly as `mcp_security_parity.rs` does.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_mcp::{
    CacheFacts, DiscoveryFacts, McpClientFacts, RefusalReason, decide, python_defaults,
    select_transport,
};
use hermes_backend::mcp_security::McpFacts;
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/gateway_mcp.json");
    let text = fs::read_to_string(&path).expect("gateway_mcp fixture exists");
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

fn facts_from(case: &Value) -> McpClientFacts {
    let raw = &case["facts"];
    let trust = &raw["stdio_trust"];
    let security = McpFacts {
        name: trust["name"].as_str().unwrap_or_default().to_string(),
        command: trust["command"].as_str().unwrap_or_default().to_string(),
        args: trust["args"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default(),
        env: trust["env"]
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
    };
    McpClientFacts {
        manifest: serde_json::from_value(raw["manifest"].clone()).expect("manifest facts"),
        stdio_trust: security,
        discovery: serde_json::from_value(raw["discovery"].clone()).expect("discovery facts"),
        cache: serde_json::from_value(raw["cache"].clone()).expect("cache facts"),
    }
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 43);
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-mcp-v1"));
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or_default()
            .contains("no fs/env/clock/socket")
    );
    assert!(
        doc["source"]
            .as_str()
            .unwrap_or_default()
            .contains("mcp_catalog")
    );
    assert_eq!(
        all.iter()
            .filter(|case| case["id"].as_str().is_some())
            .count(),
        all.len()
    );
    let mut ids: Vec<&str> = all
        .iter()
        .map(|case| case["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "case ids are unique");

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);
        let verdict = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(verdict, case["expected"], "verdict for {id}");
    }
}

#[test]
fn python_defaults_match_the_recorded_constants() {
    let doc = fixture();
    let recorded = serde_json::to_value(python_defaults()).expect("defaults serialize");
    assert_eq!(recorded, doc["constants"]);
}

#[test]
fn transport_selection_is_url_driven_and_independent_of_validity() {
    let doc = fixture();
    let stdio = facts_from(find_case(&doc, "valid_stdio_none"));
    assert_eq!(select_transport(&stdio.manifest).as_str(), "stdio");

    let http = facts_from(find_case(&doc, "valid_http_none"));
    assert_eq!(select_transport(&http.manifest).as_str(), "http");

    // A malformed manifest whose url is still present selects HTTP: the routing
    // rule is `_connect_inputs`' `"url" in config`, not "well-formed".
    let bad = facts_from(find_case(&doc, "invalid_auth_type"));
    let mut bad_manifest = bad.manifest.clone();
    bad_manifest.transport.url = Some("https://mcp.example.invalid".to_string());
    assert_eq!(select_transport(&bad_manifest).as_str(), "http");
}

#[test]
fn fail_closed_refuses_malformed_unsafe_and_untrusted_inputs() {
    let doc = fixture();
    for (id, reason) in [
        ("invalid_manifest_version", RefusalReason::MalformedManifest),
        ("stdio_missing_command", RefusalReason::MalformedManifest),
        ("oauth_undeclared_env_ref", RefusalReason::MalformedManifest),
        ("unsafe_command", RefusalReason::UnsafeCommand),
        ("untrusted_url_ftp", RefusalReason::UntrustedUrl),
        ("untrusted_url_userinfo", RefusalReason::UntrustedUrl),
        ("oauth_non_interactive", RefusalReason::OAuthNonInteractive),
    ] {
        let facts = facts_from(find_case(&doc, id));
        let verdict = decide(&facts);
        assert_eq!(verdict.refusal, Some(reason), "refusal for {id}");
        assert!(!verdict.allowed, "{id} is refused");
        assert!(
            verdict.projected_tools.is_empty(),
            "no tool leaks from {id}"
        );
        assert!(verdict.transport.is_none(), "no connection from {id}");
        assert!(verdict.credential.is_none(), "no credential from {id}");
    }
}

#[test]
fn tool_projection_is_sorted_and_discovery_refresh_is_idempotent() {
    let doc = fixture();
    let facts = facts_from(find_case(&doc, "discovery_sorted_and_filtered"));
    let verdict = decide(&facts);
    let names = &verdict.projected_tools;
    assert_eq!(
        names,
        &vec![
            "mcp__demo__beta".to_string(),
            "mcp__demo__gamma".to_string(),
            "mcp__demo__team_alpha".to_string(),
        ]
    );
    // A second discovery pass with the same surface is byte-identical: no
    // cache-breaking toolset swap, no matter the order tools were listed in.
    let mut refreshed = facts.clone();
    refreshed.discovery.discovered_tools.reverse();
    refreshed
        .discovery
        .discovered_tools
        .push("team_alpha".to_string());
    assert_eq!(
        decide(&refreshed).projected_tools.as_slice(),
        names.as_slice()
    );

    let empty_include = facts_from(find_case(&doc, "discovery_include_empty_block_all"));
    assert!(decide(&empty_include).projected_tools.is_empty());

    let collision = facts_from(find_case(&doc, "discovery_collision_fail_closed"));
    assert!(decide(&collision).projected_tools.is_empty());

    let clamp = facts_from(find_case(&doc, "discovery_name_clamp"));
    let clamped = decide(&clamp).projected_tools;
    assert_eq!(clamped.len(), 1);
    assert!(clamped[0].starts_with("mcp__demo__"));
    assert!(
        clamped[0].len() <= 64,
        "clamped to the 64-char provider limit"
    );

    let utility = facts_from(find_case(&doc, "discovery_utility_shadowed_by_native"));
    assert_eq!(
        decide(&utility).projected_tools,
        vec![
            "mcp__demo__list_resources".to_string(),
            "mcp__demo__read_file".to_string(),
        ]
    );
}

#[test]
fn rev_pinning_never_breaks_the_cached_prefix_mid_conversation() {
    let doc = fixture();
    let stable = decide(&facts_from(find_case(&doc, "cache_stable"))).cache;
    assert_eq!(stable.action.as_str(), "keep_cached");
    assert!(!stable.breaks_prompt_prefix);
    assert!(!stable.request_reload);
    assert!(stable.may_refresh_metadata);

    // A cosmetic edit under a frozen policy pins the rev: no reload request.
    let cosmetic = decide(&facts_from(find_case(&doc, "cache_cosmetic_edit_frozen"))).cache;
    assert_eq!(cosmetic.action.as_str(), "refresh_metadata_only");
    assert!(!cosmetic.breaks_prompt_prefix);
    assert!(!cosmetic.request_reload);

    // Without a frozen policy a rev change can request a non-breaking reload.
    let live = decide(&facts_from(find_case(&doc, "cache_live_config_rev_change"))).cache;
    assert!(live.request_reload);
    assert!(!live.breaks_prompt_prefix);

    // A changed tool surface defers to the NEXT session; it never swaps the
    // toolset mid-turn (that would invalidate the cached system-prompt prefix).
    let changed = decide(&facts_from(find_case(
        &doc,
        "cache_surface_change_deferred",
    )))
    .cache;
    assert_eq!(changed.action.as_str(), "defer_to_next_session");
    assert!(changed.breaks_prompt_prefix);
    assert!(!changed.request_reload);

    // Freshness of the two injected cache facts themselves: sorted surfaces.
    let sorted = CacheFacts {
        held_tool_surface: vec!["a".to_string(), "b".to_string()],
        discovered_tool_surface: vec!["a".to_string(), "b".to_string()],
        ..CacheFacts::default()
    };
    assert!(
        !decide(&McpClientFacts {
            manifest: serde_json::from_value(
                find_case(&doc, "valid_stdio_none")["facts"]["manifest"].clone()
            )
            .unwrap(),
            stdio_trust: McpFacts {
                name: "demo".to_string(),
                command: "npx".to_string(),
                args: vec!["-y".to_string(), "demo-mcp".to_string()],
                env: Vec::new(),
            },
            discovery: DiscoveryFacts::default(),
            cache: sorted,
        })
        .cache
        .breaks_prompt_prefix
    );
}
