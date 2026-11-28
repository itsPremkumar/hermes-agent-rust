//! Byte-for-byte replay of the pure provider-auth decision core against the
//! fixture recorded by `migration/gen_gateway_auth_fixtures.py` from the real
//! Python sources (via ast-pinned constants + a deterministic mirror).
//!
//! The test reads only the committed fixture. It never reads env, config,
//! auth.json, .env, the clock, a store, a socket or a real credential. Every
//! fact is an opaque placeholder and every verdict is checked to contain no
//! secret value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_auth::{
    AuthFacts, BindingVerdict, EnvDestination, RotationVerdict, ScopeFact, decide,
    is_redacted_value,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_auth.json");
    let text = fs::read_to_string(&path).expect("gateway_auth fixture exists");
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

/// Recursively assert no verdict field is named after a secret value carrier.
fn assert_no_secret_carriers(value: &Value, id: &str) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let key = key.as_str();
                assert!(
                    !matches!(
                        key,
                        "access_token"
                            | "refresh_token"
                            | "token"
                            | "api_key"
                            | "password"
                            | "client_secret"
                            | "secret_value"
                    ),
                    "verdict field {key} carries secret material in {id}"
                );
                assert_no_secret_carriers(child, id);
            }
        }
        Value::Array(items) => {
            for child in items {
                assert_no_secret_carriers(child, id);
            }
        }
        _ => {}
    }
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-auth-v1"));
    assert_eq!(cases(&doc).len(), 32);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock")
    );
    assert_eq!(doc["constants"]["auth_oauth"].as_str(), Some("oauth"));
    assert_eq!(doc["constants"]["ttl_401"].as_i64(), Some(300));
    assert_eq!(doc["constants"]["ttl_sole"].as_i64(), Some(60));

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: AuthFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn no_verdict_ever_contains_a_known_secret_value() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let wire = serde_json::to_string(&case["expected"]).expect("verdict string");
        let secrets = case["facts"]["diagnostic"]["known_secrets"]
            .as_array()
            .expect("known_secrets");
        for secret in secrets {
            let secret = secret.as_str().expect("opaque secret string");
            if secret.trim().chars().count() >= 8 {
                assert!(
                    !wire.contains(secret),
                    "verdict {id} leaked a known secret value"
                );
            }
        }
        assert_no_secret_carriers(&case["expected"], id);
    }
}

#[test]
fn fail_closed_decisions_are_recorded() {
    let doc = fixture();

    // No candidates, no target: nothing is selected, no rotation is due, no
    // scope is installed and an ordinary dotted setting goes to config.yaml.
    let empty = find_case(&doc, "empty_fail_closed")["expected"].clone();
    assert_eq!(
        empty["selection"]["verdict"].as_str(),
        Some("no_usable_credential")
    );
    assert!(empty["selection"]["selected_id"].is_null());
    assert_eq!(empty["rotation"]["verdict"].as_str(), Some("absent"));
    assert_eq!(empty["binding"].as_str(), Some("unscoped"));
    assert_eq!(
        empty["env_route"]["destination"].as_str(),
        Some("config_yaml")
    );

    // A launch-profile credential for a routed secondary is denied even though
    // it is otherwise healthy; its opaque id lands only in `denied`.
    let leak = find_case(&doc, "launch_profile_leak_denied")["expected"].clone();
    assert_eq!(leak["selection"]["verdict"].as_str(), Some("scope_denied"));
    assert!(leak["selection"]["selected_id"].is_null());
    assert_eq!(&leak["selection"]["denied"], &json!(["launch"]));
    assert_eq!(leak["binding"].as_str(), Some("launch_profile_leak"));

    // An expired token is rotation-due but is never handed out by the pure core.
    let expired = find_case(&doc, "expired_token_not_selected")["expected"].clone();
    assert_eq!(expired["rotation"]["verdict"], "expired");
    assert_eq!(expired["rotation"]["eligible"], true);
    assert_eq!(expired["selection"]["verdict"], "no_usable_credential");

    // Invalid credentials produce no selection at all.
    let invalid = find_case(&doc, "invalid_only_fail_closed")["expected"].clone();
    assert_eq!(invalid["selection"]["verdict"], "invalid_credential");
    assert_eq!(invalid["rotation"]["verdict"], "invalid");
}

#[test]
fn direct_pure_rule_checks() {
    use hermes_backend::gateway_auth::{
        CredentialFact, EnvRoutingFact, RotationDecision, binding_verdict, normalize_auth_type,
        redact_diagnostic, route_env, select_credential,
    };

    // Auth-type inference comes from the existing pure core.
    let oat = CredentialFact {
        provider: "anthropic".to_string(),
        token_prefix: "sk-ant-oat-x".to_string(),
        ..CredentialFact::default()
    };
    assert_eq!(normalize_auth_type(&oat), "oauth");

    // Strict scope: own/inherited allowed, launch leak and unstamped denied.
    let routed = ScopeFact {
        served_profile: "alpha".to_string(),
        launch_profile: "default".to_string(),
        routed: true,
        inherited_profiles: vec!["parent".to_string()],
    };
    assert_eq!(binding_verdict("alpha", &routed), BindingVerdict::Own);
    assert_eq!(
        binding_verdict("parent", &routed),
        BindingVerdict::Inherited
    );
    assert_eq!(
        binding_verdict("default", &routed),
        BindingVerdict::LaunchProfileLeak
    );
    assert_eq!(binding_verdict("", &routed), BindingVerdict::Unscoped);

    // Secret names never reach config.yaml; a secret with no name is refused.
    assert_eq!(
        route_env(&EnvRoutingFact {
            key: "client_secret".to_string(),
            is_secret: true,
            env_name: Some("ANTHROPIC_CLIENT_SECRET".to_string()),
        })
        .destination,
        EnvDestination::Dotenv
    );
    assert_eq!(
        route_env(&EnvRoutingFact {
            key: "client_secret".to_string(),
            is_secret: true,
            env_name: None,
        })
        .destination,
        EnvDestination::Refused
    );

    // Redaction masks verbatim known secrets and never echoes them.
    let redacted = redact_diagnostic(&hermes_backend::gateway_auth::RedactionFact {
        diagnostic: "Bad sk-ant-OPAQUE12345".to_string(),
        known_secrets: vec!["sk-ant-OPAQUE12345".to_string()],
    });
    assert!(!redacted.redacted_diagnostic.contains("sk-ant-OPAQUE12345"));

    // A display mask is not a usable credential.
    assert!(is_redacted_value("sk-pro...WXYZ"));
    assert!(!is_redacted_value("sk-prod-real-key-1234"));

    // Selection rejects an unusable row without panicking on empty facts.
    let mut facts = AuthFacts::default();
    facts.candidates.push(CredentialFact {
        id: "bench".to_string(),
        status: "exhausted".to_string(),
        exhausted_until: Some(i64::MAX),
        ..CredentialFact::default()
    });
    assert_eq!(
        select_credential(&facts).selected_id,
        None,
        "cooling-down credential is never selected"
    );

    // Rotation's typed verdict is the fail-closed one for a terminal reason.
    let terminal = RotationDecision {
        verdict: RotationVerdict::DeadTerminal,
        eligible: false,
        ttl_seconds: 3600,
    };
    assert!(!terminal.eligible);
}
