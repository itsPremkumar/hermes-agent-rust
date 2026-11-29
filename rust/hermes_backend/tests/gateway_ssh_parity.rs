// Byte-for-byte replay of the recorded SSH REMOTE-BACKEND decisions against
// `migration/fixtures/gateway_ssh.json`. Pure: no socket, process, clock, env,
// config, store, crypto or secret. Every input arrives through `SshFacts`.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_ssh::{
    AUTH_DECISION_KEYS, COMMAND_DECISION_KEYS, CONNECT_ATTEMPTS, DISCOVER_TIMEOUT,
    FAILURE_DECISION_KEYS, FINGERPRINT_DECISION_KEYS, PROBE_VERDICT_ATTEMPTS, PROTOCOL_VERSION,
    RECOVERY_ACTIONS, RECOVERY_DECISION_KEYS, SSH_AUTH_MODES, TARGET_DECISION_KEYS, decide,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/gateway_ssh.json");
    let text = fs::read_to_string(&path).expect("gateway_ssh fixture exists");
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
fn schema_is_pinned() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-ssh-v1"));
    assert_eq!(
        doc["case_kinds"],
        json!([
            "target",
            "auth",
            "command",
            "failure",
            "fingerprint",
            "recovery"
        ])
    );
    assert_eq!(doc["sources"].as_array().expect("sources").len(), 14);
    assert_eq!(cases(&doc).len(), 72);
    assert_eq!(doc["constants"]["default_ssh_port"], 22);
    assert_eq!(doc["constants"]["discover_timeout"], DISCOVER_TIMEOUT);
    assert_eq!(doc["constants"]["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(doc["constants"]["connect_attempts"], CONNECT_ATTEMPTS);
    assert_eq!(
        doc["constants"]["probe_verdict_attempts"],
        PROBE_VERDICT_ATTEMPTS
    );
    assert_eq!(doc["failure_kinds"].as_array().expect("kinds").len(), 15);
    assert_eq!(
        doc["recovery_actions"].as_array().expect("actions"),
        &RECOVERY_ACTIONS
            .iter()
            .map(|action| Value::String((*action).to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(SSH_AUTH_MODES, ["oauth", "token"]);
    // Wire-shape keys are declared in the module, not inferred from the fixture.
    assert_eq!(TARGET_DECISION_KEYS.len(), 10);
    assert_eq!(AUTH_DECISION_KEYS.len(), 8);
    assert_eq!(COMMAND_DECISION_KEYS.len(), 15);
    assert_eq!(FAILURE_DECISION_KEYS.len(), 5);
    assert_eq!(FINGERPRINT_DECISION_KEYS.len(), 7);
    assert_eq!(RECOVERY_DECISION_KEYS.len(), 5);
}

#[test]
fn every_recorded_decision_is_byte_equal() {
    let doc = fixture();
    let mut ids = std::collections::BTreeSet::new();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        assert!(ids.insert(id), "duplicate case id {id}");
        let facts: hermes_backend::gateway_ssh::SshFacts =
            serde_json::from_value(case["facts"].clone())
                .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let verdict = serde_json::to_value(decide(&facts)).expect("serialize verdict");
        assert_eq!(verdict, case["expected"], "{id}");
    }
    assert_eq!(ids.len(), 72);
}

#[test]
fn target_normalization_and_injection_refusals_are_pinned() {
    let doc = fixture();
    let valid = find_case(&doc, "target_valid_user");
    let target = &valid["expected"]["target"];
    assert_eq!(target["target"], "deploy@build.example");
    assert_eq!(target["port"], 2222);
    assert_eq!(target["valid"], true);
    assert_eq!(
        target["host_args"],
        json!(["-p", "2222", "-i", "~/.ssh/id_ed25519"])
    );
    assert_eq!(target["batch_mode"], true);
    assert_eq!(target["host_key_policy"], "accept-new");
    assert_eq!(target["forward_bind"], "127.0.0.1");
    assert_eq!(
        find_case(&doc, "target_default_port")["expected"]["target"]["port"],
        22
    );
    assert_eq!(
        find_case(&doc, "target_port_string")["expected"]["target"]["port"],
        2222
    );
    for (id, reason) in [
        ("target_leading_dash", "host-leading-dash"),
        ("target_control_char", "host-control-chars"),
        ("target_whitespace", "host-whitespace"),
        ("target_comma", "host-comma"),
        ("target_single_colon", "host-colon"),
        ("target_bad_port", "port-invalid"),
        ("target_user_at", "user-whitespace-or-at"),
        ("target_key_dash", "key-leading-dash"),
        ("target_empty_host", "host-required"),
    ] {
        let verdict = &find_case(&doc, id)["expected"]["target"];
        assert_eq!(verdict["valid"], false, "{id}");
        assert_eq!(verdict["reason"], reason, "{id}");
    }
}

#[test]
fn auth_never_permits_a_password_or_interactive_prompt() {
    let doc = fixture();
    for case in cases(&doc) {
        if case["kind"] != "auth" {
            continue;
        }
        let verdict = &case["expected"]["auth"];
        assert_eq!(verdict["password_allowed"], false, "{}", case["id"]);
        assert_eq!(verdict["interactive_allowed"], false, "{}", case["id"]);
    }
    assert_eq!(
        find_case(&doc, "auth_ssh_key")["expected"]["auth"]["credential"],
        "key"
    );
    assert_eq!(
        find_case(&doc, "auth_ssh_agent")["expected"]["auth"]["credential"],
        "agent"
    );
    assert_eq!(
        find_case(&doc, "auth_remote_status_oauth")["expected"]["auth"]["resolved_auth_mode"],
        "oauth"
    );
    let oauth = &find_case(&doc, "auth_cloud_oauth")["expected"]["auth"];
    assert_eq!(oauth["fresh_ticket_each_dial"], true);
    assert_eq!(oauth["reauth_on_confirmed_401_403"], true);
    assert_eq!(
        find_case(&doc, "auth_service_session")["expected"]["auth"]["start_allowed"],
        false
    );
}

#[test]
fn command_carries_the_profile_before_serve_and_loopback_host() {
    let doc = fixture();
    let verdict = &find_case(&doc, "command_named_profile")["expected"]["command"];
    assert_eq!(verdict["args"][0], "--profile");
    assert_eq!(verdict["args"][1], "research");
    assert_eq!(verdict["args"][2], "serve");
    assert_eq!(verdict["args"][3], "--isolated");
    assert_eq!(verdict["args"][4], "--host");
    assert_eq!(verdict["args"][5], "127.0.0.1");
    assert_eq!(verdict["profile_before_serve"], true);
    assert_eq!(verdict["port_zero"], true);
    assert_eq!(verdict["update_mutex"], true);
    assert_eq!(verdict["dev_server_cleared"], true);
    assert_eq!(verdict["dev_server_forwarded"], false);
    assert_eq!(verdict["home_expansion"], "\"$HOME\"'/.hermes'");
    assert_eq!(
        find_case(&doc, "command_profile_home")["expected"]["command"]["install_root"],
        "/home/deploy/.hermes"
    );
    for (id, reason) in [
        ("command_unsafe_home", "unsafe-remote-home"),
        ("command_invalid_nonce", "invalid-nonce"),
        ("command_invalid_ownership", "invalid-ownership-id"),
    ] {
        let verdict = &find_case(&doc, id)["expected"]["command"];
        assert_eq!(verdict["reason"], reason, "{id}");
        assert_eq!(verdict["args"], json!([]), "{id}");
    }
}

#[test]
fn remote_failures_are_remote_only_and_ordered() {
    let doc = fixture();
    for case in cases(&doc) {
        if case["kind"] != "failure" {
            continue;
        }
        let verdict = &case["expected"]["failure"];
        assert_eq!(verdict["local_spawn_allowed"], false, "{}", case["id"]);
        assert_eq!(verdict["remote_only"], true, "{}", case["id"]);
    }
    // The host-key-change banner also mentions keys: it wins over generic auth.
    assert_eq!(
        find_case(&doc, "failure_host_key_before_auth")["expected"]["failure"]["kind"],
        "host-key-changed"
    );
    assert_eq!(
        find_case(&doc, "failure_signal_death")["expected"]["failure"]["kind"],
        "unknown"
    );
    assert_eq!(
        find_case(&doc, "failure_skew")["expected"]["failure"]["remedy"],
        "delete-foreign-record"
    );
}

#[test]
fn fingerprint_changes_and_oauth_expiry_drive_reuse() {
    let doc = fixture();
    let ok = &find_case(&doc, "fp_reuse_ok")["expected"]["fingerprint"];
    assert_eq!(ok["reuse_allowed"], true);
    assert_eq!(ok["reuse_proof"], "authenticated-ok");
    let changed = &find_case(&doc, "fp_token_changed")["expected"]["fingerprint"];
    assert_eq!(changed["fingerprint_changed"], true);
    assert_eq!(changed["reuse_allowed"], false);
    assert_eq!(changed["reason"], "token-fingerprint-changed");
    let oauth = &find_case(&doc, "fp_oauth_401")["expected"]["fingerprint"];
    assert_eq!(oauth["reauth_required"], true);
    assert_eq!(oauth["attach_again"], false);
    assert_eq!(oauth["reason"], "auth-expired");
    let token = &find_case(&doc, "fp_token_401")["expected"]["fingerprint"];
    assert_eq!(token["reauth_required"], false);
    assert_eq!(token["attach_again"], true);
    assert_eq!(
        find_case(&doc, "fp_runtime_intact_unknown")["expected"]["fingerprint"]["reuse_proof"],
        "authenticated-ok"
    );
}

#[test]
fn recovery_gates_never_start_a_local_backend() {
    let doc = fixture();
    for case in cases(&doc) {
        if case["kind"] != "recovery" {
            continue;
        }
        let verdict = &case["expected"]["recovery"];
        assert_eq!(verdict["local_spawn_allowed"], false, "{}", case["id"]);
        assert!(
            RECOVERY_ACTIONS.contains(&verdict["action"].as_str().expect("action")),
            "{}",
            case["id"]
        );
    }
    assert_eq!(
        find_case(&doc, "recovery_probe_first")["expected"]["recovery"]["action"],
        "use-previous-path"
    );
    assert_eq!(
        find_case(&doc, "recovery_path_mixed")["expected"]["recovery"]["reason"],
        "one-path-per-connection"
    );
    assert_eq!(
        find_case(&doc, "recovery_service_session_start")["expected"]["recovery"]["action"],
        "attach-only"
    );
    assert_eq!(
        find_case(&doc, "recovery_service_session_absent")["expected"]["recovery"]["action"],
        "refuse-start"
    );
    assert_eq!(
        find_case(&doc, "recovery_live")["expected"]["recovery"]["action"],
        "reuse"
    );
    assert_eq!(
        find_case(&doc, "recovery_fingerprint_changed")["expected"]["recovery"]["action"],
        "teardown-and-respawn"
    );
    assert_eq!(
        find_case(&doc, "recovery_forward_collision")["expected"]["recovery"]["retries_remaining"],
        2
    );
    assert_eq!(
        find_case(&doc, "recovery_exhausted")["expected"]["recovery"]["action"],
        "fail-closed"
    );
}

#[test]
fn no_case_emits_a_secret() {
    let doc = fixture();
    let raw = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/gateway_ssh.json"),
    )
    .expect("fixture");
    assert!(!raw.contains("supersecret"));
    assert!(!raw.contains("Bearer "));
    for case in cases(&doc) {
        let expected = case["expected"].to_string();
        assert!(
            !expected.contains("hermes-gateway-ticket."),
            "{}",
            case["id"]
        );
        assert!(!expected.contains("<ticket>"), "{}", case["id"]);
    }
}
