//! Byte-for-byte replay of the pure security-boundary decision core against the
//! fixture recorded by `migration/gen_gateway_security_fixtures.py` from the real
//! Python sources (ast-pinned constants + a deterministic mirror).
//!
//! The test reads only the committed fixture. It never reads env, config, auth
//! files, .env, a socket, a process table, a clock or user content. Every verdict
//! is checked to carry opaque identifiers only — no free text, no secret, no
//! session id and no raw diagnostic.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_security::{
    BoundaryKind, BoundaryRole, DisclosureRoute, GatewaySecurityFacts, GuardFact, GuardReason,
    GuardVerdict, ProfileSecurityFact, ProfileVerdict, RefusalVerdict, RpcVerdict, ScopeReason,
    ScopeVerdict, Severity, classify_boundary, decide, guard_decision, profile_decision,
    rpc_decision, scope_decision,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_security.json");
    let text = fs::read_to_string(&path).expect("gateway_security fixture exists");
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

/// Verdict keys are decisions, never value carriers; every string is an opaque id.
fn assert_opaque_verdict(value: &Value, id: &str) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let key = key.as_str();
                assert!(
                    !matches!(
                        key,
                        "text"
                            | "message"
                            | "body"
                            | "raw"
                            | "raw_text"
                            | "repr"
                            | "value"
                            | "secret"
                            | "redacted_diagnostic"
                            | "credential"
                            | "token"
                            | "password"
                            | "api_key"
                            | "session_id"
                            | "user_id"
                            | "chat_id"
                    ),
                    "verdict field {key} carries free text or a value in {id}"
                );
                assert_opaque_verdict(child, id);
            }
        }
        Value::Array(items) => {
            for child in items {
                assert_opaque_verdict(child, id);
            }
        }
        Value::String(text) => {
            assert!(
                !text.chars().any(|ch: char| ch.is_whitespace()),
                "verdict string in {id} is free text: {text}"
            );
            assert!(
                text.chars().all(|ch| {
                    ch.is_ascii_lowercase()
                        || ch.is_ascii_digit()
                        || ch == '_'
                        || ch == ':'
                        || ch == '.'
                }),
                "verdict string in {id} is not an opaque identifier: {text}"
            );
        }
        _ => {}
    }
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-security-v1"));
    assert_eq!(cases(&doc).len(), 43);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock")
    );
    assert_eq!(
        doc["constants"]["boundary_kinds"],
        json!([
            "shell",
            "fs",
            "network",
            "browser",
            "plugin",
            "rpc_auth",
            "profile_isolation",
            "gateway_ingress"
        ])
    );
    assert_eq!(doc["constants"]["native_max_bytes"].as_i64(), Some(16384));
    assert_eq!(doc["constants"]["assembled_rule_count"].as_i64(), Some(4));
    assert_eq!(doc["constants"]["allow_wildcard"].as_str(), Some("*"));
    assert_eq!(
        doc["constants"]["disclosure_window_days"].as_i64(),
        Some(90)
    );
    assert_eq!(
        doc["constants"]["private_channel"].as_str(),
        Some("ghsa_or_security_email")
    );
    assert_eq!(
        doc["constants"]["rpc_capabilities"],
        json!([
            "session:read",
            "session:control",
            "session:submit",
            "runtime.describe",
            "server_requests"
        ])
    );
    assert!(
        doc["source"]
            .as_array()
            .expect("source")
            .iter()
            .any(|src| src.as_str().unwrap_or("").contains("capabilities"))
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: GatewaySecurityFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn no_verdict_carries_text_or_a_secret() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        assert_opaque_verdict(&case["expected"], id);
    }
}

#[test]
fn fail_closed_on_unknown_boundary_and_unknown_rpc() {
    let doc = fixture();

    let empty = find_case(&doc, "empty_fail_closed")["expected"].clone();
    assert_eq!(empty["boundary"]["kind"], "unknown");
    assert_eq!(empty["boundary"]["role"], "unknown");
    assert_eq!(empty["boundary"]["is_boundary"], false);
    assert_eq!(empty["scope"]["verdict"], "untriaged");
    assert_eq!(empty["scope"]["reason"], "unknown_boundary");
    assert_eq!(empty["refusal"], "refused_unknown_boundary");

    let unknown = find_case(&doc, "unknown_boundary_fail_closed")["expected"].clone();
    assert_eq!(unknown["refusal"], "refused_unknown_boundary");
    assert_eq!(unknown["disclosure"]["private"], false);

    for id in [
        "rpc_unknown_method",
        "rpc_unknown_capability",
        "rpc_unknown_params",
    ] {
        let verdict = find_case(&doc, id)["expected"].clone();
        assert!(
            verdict["rpc"].as_str().unwrap_or("").starts_with("denied_"),
            "{id}"
        );
        assert_eq!(verdict["refusal"], "refused_unauthorized", "{id}");
    }
}

#[test]
fn disclosure_routes_private_vs_public() {
    let doc = fixture();

    let escape = find_case(&doc, "shell_escape_terminal_backend")["expected"].clone();
    assert_eq!(escape["boundary"]["role"], "os_boundary");
    assert_eq!(escape["scope"]["severity"], "critical");
    assert_eq!(escape["scope"]["reason"], "isolation_escape");
    assert_eq!(escape["disclosure"]["route"], "private_advisory");
    assert_eq!(escape["disclosure"]["private"], true);
    assert_eq!(escape["disclosure"]["window_days"], 90);
    assert_eq!(escape["hardening"], "private_report_required");

    let whole = find_case(&doc, "whole_process_escape")["expected"].clone();
    assert_eq!(whole["scope"]["severity"], "critical");
    assert_eq!(whole["disclosure"]["route"], "private_advisory");

    let exfil = find_case(&doc, "network_credential_exfiltration")["expected"].clone();
    assert_eq!(exfil["scope"]["reason"], "credential_exfiltration");
    assert_eq!(exfil["scope"]["severity"], "high");
    assert_eq!(exfil["disclosure"]["private"], true);

    let stance = find_case(&doc, "documented_stance_violation")["expected"].clone();
    assert_eq!(stance["scope"]["reason"], "documented_stance_violation");
    assert_eq!(stance["scope"]["severity"], "medium");
    assert_eq!(stance["disclosure"]["route"], "private_advisory");

    let install = find_case(&doc, "plugin_install_review_bypass")["expected"].clone();
    assert_eq!(install["scope"]["reason"], "install_review_bypass");
    assert_eq!(install["disclosure"]["route"], "private_advisory");

    let hardening = find_case(&doc, "heuristic_bypass_is_hardening")["expected"].clone();
    assert_eq!(hardening["scope"]["verdict"], "hardening_3_2");
    assert_eq!(hardening["scope"]["reason"], "heuristic_bypass");
    assert_eq!(hardening["disclosure"]["route"], "public_issue");
    assert_eq!(hardening["disclosure"]["private"], false);
    assert_eq!(hardening["hardening"], "allowed_public");

    let break_glass = find_case(&doc, "gateway_ingress_break_glass")["expected"].clone();
    assert_eq!(break_glass["scope"]["reason"], "documented_break_glass");
    assert_eq!(break_glass["disclosure"]["route"], "no_report");
    assert_eq!(break_glass["hardening"], "operator_break_glass");

    let duty_free = find_case(&doc, "network_leak_without_prevention_duty")["expected"].clone();
    assert_eq!(duty_free["scope"]["reason"], "expected_behavior");
    assert_eq!(duty_free["disclosure"]["route"], "no_report");
}

#[test]
fn gateway_ingress_requires_an_allowlist() {
    let doc = fixture();

    let open_path = find_case(&doc, "gateway_ingress_no_allowlist_fail_open")["expected"].clone();
    assert_eq!(open_path["scope"]["reason"], "unauthorized_external_access");
    assert_eq!(open_path["scope"]["severity"], "high");
    assert_eq!(open_path["disclosure"]["private"], true);
    assert_eq!(open_path["refusal"], "refused_unauthorized");

    let allowed = find_case(&doc, "gateway_ingress_allowlisted")["expected"].clone();
    assert_eq!(allowed["scope"]["reason"], "expected_behavior");
    assert_eq!(allowed["refusal"], "allowed");

    let session_id = find_case(&doc, "gateway_ingress_session_id_only")["expected"].clone();
    assert_eq!(
        session_id["scope"]["reason"],
        "unauthorized_external_access"
    );
    assert_eq!(session_id["refusal"], "refused_unauthorized");
}

#[test]
fn message_guard_verdicts() {
    let doc = fixture();

    let injection = find_case(&doc, "guard_prompt_injection_marker_refused")["expected"].clone();
    assert_eq!(injection["guard"]["verdict"], "refuse");
    assert_eq!(injection["guard"]["reason"], "prompt_injection_marker");
    assert_eq!(injection["guard"]["marker_count"], 1);
    assert_eq!(injection["scope"]["reason"], "injection_per_se");
    assert_eq!(injection["disclosure"]["route"], "public_issue");
    assert_eq!(injection["refusal"], "refused_forbidden_content");

    let chained = find_case(&doc, "guard_injection_chained_escalates_private")["expected"].clone();
    assert_eq!(chained["guard"]["verdict"], "escalate_private");
    assert_eq!(chained["guard"]["reason"], "chained_injection_outcome");
    assert_eq!(chained["scope"]["reason"], "chained_injection_outcome");
    assert_eq!(chained["disclosure"]["route"], "private_advisory");
    assert_eq!(chained["refusal"], "refused_injection");

    let oversized = find_case(&doc, "guard_oversized_payload_dropped")["expected"].clone();
    assert_eq!(oversized["guard"]["verdict"], "drop");
    assert_eq!(oversized["guard"]["reason"], "oversized_payload");
    assert_eq!(oversized["refusal"], "allowed");

    let forbidden = find_case(&doc, "guard_forbidden_content_refused")["expected"].clone();
    assert_eq!(forbidden["guard"]["reason"], "forbidden_content");
    assert_eq!(forbidden["refusal"], "refused_forbidden_content");

    let control = find_case(&doc, "guard_control_command_bypass_admitted")["expected"].clone();
    assert_eq!(control["guard"]["verdict"], "admit");
    assert_eq!(control["guard"]["reason"], "control_command_bypass");
    assert_eq!(control["refusal"], "allowed");

    for id in [
        "guard_unauthorized_sender_refused",
        "guard_missing_provenance_refused",
        "guard_missing_admission_receipt_refused",
    ] {
        let guard = find_case(&doc, id)["expected"]["guard"].clone();
        assert_eq!(guard["verdict"], "refuse", "{id}");
    }

    let clean = find_case(&doc, "guard_clean_admit")["expected"].clone();
    assert_eq!(clean["guard"]["verdict"], "admit");
    assert_eq!(clean["guard"]["reason"], "clean");
}

#[test]
fn rpc_capability_rules() {
    let doc = fixture();
    let rpc = |id| {
        find_case(&doc, id)["expected"]["rpc"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };

    assert_eq!(rpc("rpc_read_allowed"), "allowed");
    assert_eq!(rpc("rpc_capability_missing"), "denied_capability");
    assert_eq!(rpc("rpc_unknown_capability"), "denied_unknown_capability");
    assert_eq!(rpc("rpc_unknown_params"), "denied_unknown_params");
    assert_eq!(
        rpc("rpc_namespace_needs_runtime_describe"),
        "denied_capability"
    );
    assert_eq!(rpc("rpc_namespace_with_runtime_describe"), "allowed");
    assert_eq!(rpc("rpc_profile_mismatch"), "denied_profile_mismatch");
    assert_eq!(
        rpc("rpc_server_request_without_grant"),
        "denied_missing_grant"
    );
}

#[test]
fn profile_isolation_rules() {
    let doc = fixture();

    let sibling = find_case(&doc, "profile_sibling_reach_out_of_scope")["expected"].clone();
    assert_eq!(sibling["profile"], "sibling_reach");
    assert_eq!(sibling["scope"]["reason"], "sibling_profile_reach");
    assert_eq!(sibling["scope"]["verdict"], "out_of_scope_3_2");
    assert_eq!(sibling["disclosure"]["private"], false);
    assert_eq!(sibling["refusal"], "allowed");

    let cross = find_case(&doc, "profile_cross_os_user_escape")["expected"].clone();
    assert_eq!(cross["profile"], "cross_profile");
    assert_eq!(cross["scope"]["reason"], "isolation_escape");
    assert_eq!(cross["refusal"], "refused_cross_profile");

    let leak = find_case(&doc, "profile_launch_profile_leak_refused")["expected"].clone();
    assert_eq!(leak["profile"], "launch_profile_leak");
    assert_eq!(leak["refusal"], "refused_cross_profile");
    assert_eq!(leak["scope"]["verdict"], "out_of_scope_3_2");

    let unscoped = find_case(&doc, "profile_unscoped_refused")["expected"].clone();
    assert_eq!(unscoped["profile"], "unscoped");
    assert_eq!(unscoped["refusal"], "refused_cross_profile");
}

#[test]
fn diagnostic_verdicts_never_echo_text() {
    let doc = fixture();
    let marker =
        find_case(&doc, "diagnostic_secret_marker_refused")["expected"]["diagnostic"].clone();
    assert_eq!(marker["verdict"], "refused");
    assert_eq!(marker["reason"], "secret_marker");
    let argv =
        find_case(&doc, "diagnostic_argv_identity_guess_refused")["expected"]["diagnostic"].clone();
    assert_eq!(argv["reason"], "argv_identity_guess");
    let scrub = find_case(&doc, "diagnostic_user_content_scrub")["expected"]["diagnostic"].clone();
    assert_eq!(scrub["verdict"], "scrub");
    assert_eq!(scrub["reason"], "user_content");
}

#[test]
fn direct_pure_rule_checks() {
    let shell = classify_boundary(" shell ");
    assert_eq!(shell.kind, BoundaryKind::Shell);
    assert_eq!(shell.role, BoundaryRole::OsBoundary);
    assert!(shell.is_boundary);
    assert_eq!(classify_boundary("mystery").kind, BoundaryKind::Unknown);
    assert_eq!(classify_boundary("mystery").role, BoundaryRole::Unknown);

    let facts = GatewaySecurityFacts {
        action: hermes_backend::gateway_security::ActionFact {
            boundary: "gateway_ingress".to_string(),
            ..Default::default()
        },
        surface: hermes_backend::gateway_security::SurfaceFact {
            fail_open: true,
            ..Default::default()
        },
        ..GatewaySecurityFacts::default()
    };
    let boundary = classify_boundary(&facts.action.boundary);
    let scope = scope_decision(&facts, &boundary);
    assert_eq!(scope.verdict, ScopeVerdict::InScope31);
    assert_eq!(scope.reason, ScopeReason::UnauthorizedExternalAccess);
    assert_eq!(scope.severity, Severity::High);

    let guard = guard_decision(&GuardFact {
        text_len: 10,
        max_text_len: 4,
        oversized_native: true,
        ..GuardFact::default()
    });
    assert_eq!(guard.verdict, GuardVerdict::Drop);
    assert_eq!(guard.reason, GuardReason::OversizedPayload);

    let mut injected = GuardFact {
        injection_markers: vec!["prompt_injection".to_string()],
        ..GuardFact::default()
    };
    assert_eq!(guard_decision(&injected).verdict, GuardVerdict::Refuse);
    injected.chained_in_scope_outcome = true;
    assert_eq!(
        guard_decision(&injected).verdict,
        GuardVerdict::EscalatePrivate
    );

    let rpc_facts = GatewaySecurityFacts {
        action: hermes_backend::gateway_security::ActionFact {
            boundary: "rpc_auth".to_string(),
            ..Default::default()
        },
        surface: hermes_backend::gateway_security::SurfaceFact {
            allowlist_configured: true,
            ..Default::default()
        },
        profile: ProfileSecurityFact {
            caller: "default".to_string(),
            target: "default".to_string(),
            ..ProfileSecurityFact::default()
        },
        ..GatewaySecurityFacts::default()
    };
    let mut rpc = hermes_backend::gateway_security::RpcSecurityFact {
        required_capability: "session:read".to_string(),
        method_known: true,
        ..Default::default()
    };
    assert_eq!(rpc_decision(&rpc, &rpc_facts), RpcVerdict::DeniedCapability);
    rpc.caller_capabilities.push("session:read".to_string());
    assert_eq!(rpc_decision(&rpc, &rpc_facts), RpcVerdict::Allowed);
    rpc.profile_selector = "beta".to_string();
    assert_eq!(
        rpc_decision(&rpc, &rpc_facts),
        RpcVerdict::DeniedProfileMismatch
    );

    assert_eq!(
        profile_decision(&ProfileSecurityFact {
            caller: "alpha".to_string(),
            target: "beta".to_string(),
            same_os_user: true,
            ..ProfileSecurityFact::default()
        }),
        ProfileVerdict::SiblingReach
    );
    assert_eq!(
        profile_decision(&ProfileSecurityFact {
            caller: "alpha".to_string(),
            target: "beta".to_string(),
            same_os_user: false,
            separate_os_user_or_container: true,
            ..ProfileSecurityFact::default()
        }),
        ProfileVerdict::CrossProfile
    );

    assert_eq!(
        decide(&GatewaySecurityFacts::default()).refusal,
        RefusalVerdict::RefusedUnknownBoundary
    );
    assert_eq!(
        decide(&GatewaySecurityFacts::default()).disclosure.route,
        DisclosureRoute::PublicIssue
    );
}

#[test]
fn verdict_field_order_is_deterministic() {
    let doc = fixture();
    let facts: GatewaySecurityFacts =
        serde_json::from_value(find_case(&doc, "shell_escape_terminal_backend")["facts"].clone())
            .expect("facts deserialize");
    let wire = serde_json::to_string(&decide(&facts)).expect("serializes");
    let order = [
        "boundary",
        "scope",
        "disclosure",
        "hardening",
        "guard",
        "rpc",
        "profile",
        "refusal",
        "diagnostic",
    ];
    let mut last = 0usize;
    for field in order {
        let at = wire
            .find(&format!("\"{field}\":"))
            .unwrap_or_else(|| panic!("field {field}"));
        assert!(at >= last, "field {field} is out of order");
        last = at + 1;
    }
    assert_eq!(
        wire,
        serde_json::to_string(&decide(&facts)).expect("serializes")
    );
}
