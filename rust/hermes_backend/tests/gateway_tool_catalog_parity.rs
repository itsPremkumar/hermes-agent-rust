//! Byte-for-byte replay of the pure tool-schema / registry-gating decision core
//! against the fixture recorded by
//! `migration/gen_gateway_tool_catalog_fixtures.py` from the real Python sources
//! (ast-pinned constants + a deterministic mirror).
//!
//! The test reads only the committed fixture. It never reads env, config, a
//! clock, a registry mutation, a schema body or a handler. It also checks the
//! `hermes_contracts::tool_schemas` name mirror against the fixture and the LIVE
//! `hermes_backend::tools::Registry` for collision-free names — the live registry
//! and the schema bytes are reused, not duplicated by the decision core.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

#[allow(unused_imports)]
use hermes_backend::gateway_tool_catalog::{
    AdmissionVerdict, BRIDGE_TOOL_NAMES, CATALOG_SUMMARY_MAX_CHARS, CHECK_FN_CACHE_MAX,
    CHECK_FN_FAILURE_GRACE_SECONDS, CHECK_FN_GRACE_REUSE_SECONDS, CHECK_FN_PROBE_TIMEOUT_SECONDS,
    CHECK_FN_TTL_SECONDS, CLIENT_SURFACE_TOOLSETS, CORE_TOOLS, CapabilityDecision,
    CapabilityReason, CapabilityVerdict, CheckFnDecision, CheckFnFact, CheckFnVerdict,
    CollisionDecision, CollisionVerdict, OrderingDecision, RegistrationFact, SchemaDecision,
    SchemaFact, SchemaVerdict, SessionFact, SessionSource, ToolCatalogFacts, ToolCatalogVerdict,
    ToolsetFact, ToolsetVerdict, capability_decision, check_fn_decision, collision_decision,
    decide, ordering_decision, resolve_toolset, schema_decision, toolset_decision,
};
use hermes_backend::tools::{Registry, ToolContext};
use hermes_contracts::tool_schemas::TOOL_SCHEMAS;
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_tool_catalog.json");
    let text = fs::read_to_string(&path).expect("gateway_tool_catalog fixture exists");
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

fn assert_no_schema_carriers(value: &Value, id: &str) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let key = key.as_str();
                assert!(
                    !matches!(
                        key,
                        "schema_json"
                            | "schema_bytes"
                            | "schema_body"
                            | "description"
                            | "parameters"
                            | "handler"
                    ),
                    "verdict field {key} carries a schema/handler body in {id}"
                );
                assert_no_schema_carriers(child, id);
            }
        }
        Value::Array(items) => {
            for child in items {
                assert_no_schema_carriers(child, id);
            }
        }
        _ => {}
    }
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-gateway-tool-catalog-v1")
    );
    assert_eq!(cases(&doc).len(), 47);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock")
    );
    assert!(doc["source"].as_array().expect("source").iter().any(|src| {
        src.as_str()
            .unwrap_or("")
            .contains("reused, not duplicated")
    }));

    let c = &doc["constants"];
    assert_eq!(
        c["check_fn_ttl_seconds"].as_f64(),
        Some(CHECK_FN_TTL_SECONDS)
    );
    assert_eq!(
        c["check_fn_failure_grace_seconds"].as_f64(),
        Some(CHECK_FN_FAILURE_GRACE_SECONDS)
    );
    assert_eq!(
        c["check_fn_grace_reuse_seconds"].as_f64(),
        Some(CHECK_FN_GRACE_REUSE_SECONDS)
    );
    assert_eq!(
        c["check_fn_cache_max"].as_u64(),
        Some(CHECK_FN_CACHE_MAX as u64)
    );
    assert_eq!(
        c["check_fn_probe_timeout_seconds"].as_f64(),
        Some(CHECK_FN_PROBE_TIMEOUT_SECONDS)
    );
    assert_eq!(c["bridge_tool_names"], json!(BRIDGE_TOOL_NAMES));
    assert_eq!(
        c["catalog_summary_max_chars"].as_u64(),
        Some(CATALOG_SUMMARY_MAX_CHARS as u64)
    );
    assert_eq!(c["client_surface_toolsets"], json!(CLIENT_SURFACE_TOOLSETS));
    assert_eq!(c["core_tools"], json!(CORE_TOOLS));
    assert_eq!(c["surfaces"]["gui"].as_str(), Some("desktop"));
    assert_eq!(
        c["platform_gated_toolsets"],
        json!(["catalog", "onboarding"])
    );
    assert_eq!(
        c["mirrored_tools"]
            .as_array()
            .expect("mirrored_tools")
            .len(),
        18
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: ToolCatalogFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn no_verdict_carries_a_schema_body_or_handler() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        assert_no_schema_carriers(&case["expected"], id);
    }
}

#[test]
fn fail_closed_decisions_are_recorded() {
    let doc = fixture();

    // Unknown source + unknown toolset + reserved name + malformed schema + timed-out probe.
    let empty = find_case(&doc, "empty_fail_closed")["expected"].clone();
    assert_eq!(empty["admission"], "refused_no_capability");
    assert_eq!(empty["capability"]["reason"], "unknown_source");
    assert_eq!(empty["toolset"]["verdict"], "refused_unknown");
    assert_eq!(empty["schema"]["verdict"], "refused_malformed");
    assert_eq!(empty["collision"]["verdict"], "rejected_reserved_name");
    assert_eq!(empty["check_fn"]["verdict"], "unavailable");
    assert_eq!(empty["ordering"]["model_visible"], json!([]));

    // A cross-toolset shadow and a reserved bridge name are both refused.
    let shadow = find_case(&doc, "collision_cross_toolset_rejected")["expected"].clone();
    assert_eq!(shadow["admission"], "refused_name_collision");
    assert_eq!(shadow["collision"]["verdict"], "rejected_cross_toolset");
    let reserved = find_case(&doc, "collision_reserved_bridge_name")["expected"].clone();
    assert_eq!(reserved["collision"]["verdict"], "rejected_reserved_name");

    // A probe that raises with no recent success is unavailable; inside the grace
    // window the last-good True is served, but only for the short reuse window.
    let dead = find_case(&doc, "check_grace_expired_core_warns")["expected"].clone();
    assert_eq!(dead["check_fn"]["verdict"], "unavailable");
    assert!(
        dead["check_fn"]["warn_core_drop"]
            .as_bool()
            .unwrap_or(false)
    );
    assert_eq!(dead["admission"], "refused_unavailable");
    let grace = find_case(&doc, "check_grace_served")["expected"].clone();
    assert_eq!(grace["check_fn"]["verdict"], "grace_served");
    assert_eq!(grace["check_fn"]["expires_in_s"], 5.0);
    assert_eq!(grace["admission"], "allowed");
    let unscoped = find_case(&doc, "check_unscoped_bypass_fail_closed")["expected"].clone();
    assert_eq!(unscoped["check_fn"]["verdict"], "uncached_unavailable");

    // An explicit desktop_ui on a TUI session is refused, never silently stripped.
    let denied =
        find_case(&doc, "capability_explicit_desktop_ui_on_tui_refused")["expected"].clone();
    assert_eq!(denied["capability"]["verdict"], "refused");
    assert_eq!(
        denied["capability"]["reason"],
        "not_available_on_this_surface"
    );
    assert_eq!(
        denied["capability"]["refused_toolsets"],
        json!(["desktop_ui"])
    );
    assert_eq!(denied["admission"], "refused_no_capability");
}

#[test]
fn session_source_capability_ignores_the_process_env() {
    let doc = fixture();

    // A desktop session gets the whole client surface with HERMES_DESKTOP absent.
    let desktop = find_case(&doc, "capability_desktop_without_env")["expected"].clone();
    assert_eq!(
        desktop["capability"]["granted_toolsets"],
        json!(["catalog", "desktop_ui", "project"])
    );
    let gui = find_case(&doc, "capability_gui_alias")["expected"].clone();
    assert_eq!(
        gui["capability"]["granted_toolsets"],
        desktop["capability"]["granted_toolsets"]
    );

    // A TUI session with the env var set still gets only project.
    let tui = find_case(&doc, "capability_tui_env_true_ignored")["expected"].clone();
    assert_eq!(tui["capability"]["granted_toolsets"], json!(["project"]));
    let gateway = find_case(&doc, "capability_gateway_has_no_client_surface")["expected"].clone();
    assert_eq!(gateway["capability"]["granted_toolsets"], json!([]));
    let web = find_case(&doc, "capability_web_has_no_client_surface")["expected"].clone();
    assert_eq!(web["capability"]["granted_toolsets"], json!([]));

    // disabled_toolsets never removes desktop_ui, the client's own control surface.
    let disabled = find_case(&doc, "capability_desktop_disabled_project")["expected"].clone();
    assert_eq!(
        disabled["capability"]["granted_toolsets"],
        json!(["catalog", "desktop_ui"])
    );
    let kept = find_case(&doc, "capability_desktop_keeps_disabled_desktop_ui")["expected"].clone();
    assert_eq!(
        kept["capability"]["granted_toolsets"],
        desktop["capability"]["granted_toolsets"]
    );
}

#[test]
fn toolset_and_ordering_rules_are_deterministic() {
    let doc = fixture();

    // Disabling a bundle strips only its non-core delta.
    let bundle = find_case(&doc, "toolset_disabled_bundle_keeps_core")["expected"].clone();
    assert_eq!(bundle["toolset"]["verdict"], "disabled_non_core_only");
    assert_eq!(bundle["toolset"]["tools"], json!(["discord"]));

    // Model-visible names are sorted and de-duplicated: duplicates 400 some providers.
    let ordering = find_case(&doc, "ordering_sorted_unique")["expected"].clone();
    assert_eq!(
        ordering["ordering"],
        json!({
            "model_visible": ["web_extract", "web_search"],
            "duplicates_dropped": 1,
        })
    );

    // Include cycles terminate; the "all" pick skips session-platform-gated toolsets.
    let cycle = find_case(&doc, "resolve_cycle")["expected"].clone();
    assert_eq!(cycle["resolution"], json!(["read_file", "web_search"]));
    let all = find_case(&doc, "resolve_all_skips_platform_gated")["expected"].clone();
    let names = all["resolution"].as_array().expect("resolution");
    assert!(names.iter().any(|name| name.as_str() == Some("web_search")));
    assert!(
        !names
            .iter()
            .any(|name| name.as_str() == Some("drive_preview"))
    );
    assert!(
        !names
            .iter()
            .any(|name| name.as_str() == Some("read_terminal"))
    );
}

#[test]
fn mirror_and_live_registry_are_reused_not_duplicated() {
    let doc = fixture();
    let mirrored: Vec<&str> = doc["constants"]["mirrored_tools"]
        .as_array()
        .expect("mirrored_tools")
        .iter()
        .map(|name| name.as_str().expect("name"))
        .collect();
    let catalog: Vec<(&str, &str)> = TOOL_SCHEMAS.to_vec();
    let catalog_names: Vec<&str> = catalog.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        catalog_names, mirrored,
        "hermes_contracts name mirror matches fixture"
    );
    assert_eq!(
        mirrored,
        {
            let mut sorted = mirrored.clone();
            sorted.sort_unstable();
            sorted
        },
        "fixture mirror names are sorted"
    );
    for (name, body) in &catalog {
        let parsed: Value = serde_json::from_str(body).expect("schema body is JSON");
        assert_eq!(parsed["function"]["name"].as_str(), Some(*name));
        assert_eq!(parsed["type"].as_str(), Some("function"));
    }

    // The live registry owns handlers/dispatch; this core only decides. Its names
    // must be collision-free (insertion order), which is the contract this core
    // enforces for new registrations.
    let registry = Registry::builtin(ToolContext {
        allowed_root: PathBuf::from("."),
        home: PathBuf::from("."),
        read_max_chars: 100_000,
    });
    let live = registry.names();
    assert!(!live.is_empty());
    assert_eq!(
        live.iter().collect::<BTreeSet<_>>().len(),
        live.len(),
        "live registry has no duplicate names"
    );
}
