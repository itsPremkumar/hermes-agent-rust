//! Byte-for-byte replay of the pure secret-storage decision core against the
//! fixture recorded by `migration/gen_gateway_secret_store_fixtures.py` from the
//! real Python sources (via ast-pinned constants + a deterministic mirror).
//!
//! The test reads only the committed fixture. It never reads env, config,
//! auth.json, .env, a keychain, the clock, a store or a real secret. Every fact
//! is an opaque placeholder and every verdict is checked to contain no secret
//! value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_auth::{BindingVerdict, RedactionVerdict, is_redacted_value};
use hermes_backend::gateway_secret_store::{
    KeyBackend, NameDecision, NameVerdict, OperationVerdict, PersistenceVerdict, SecretDestination,
    SecretDiagnosticFact, SecretNameFact, SecretOperation, SecretStoreFacts, SecretValueFact,
    StoreAvailabilityFact, StoreScopeFact, ValueVerdict, decide, key_storage_decision,
    name_decision, redact, route_decision, value_decision,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_secret_store.json");
    let text = fs::read_to_string(&path).expect("gateway_secret_store fixture exists");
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
                            | "repr"
                            | "known_secrets"
                            | "diagnostic"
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
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-gateway-secret-store-v1")
    );
    assert_eq!(cases(&doc).len(), 35);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock")
    );
    assert_eq!(
        doc["constants"]["env_shape"].as_str(),
        Some(r"^[A-Z][A-Z0-9_]*$")
    );
    assert_eq!(
        doc["constants"]["vault_kinds"],
        json!(["login", "payment", "address"])
    );
    assert_eq!(
        doc["constants"]["key_storage_targets"],
        json!(["file", "keychain"])
    );
    assert_eq!(doc["constants"]["min_known_secret_len"].as_i64(), Some(8));
    assert_eq!(
        doc["constants"]["default_token_env"].as_str(),
        Some("BWS_ACCESS_TOKEN")
    );
    assert!(doc["source"].as_array().expect("source").iter().any(|src| {
        src.as_str()
            .unwrap_or("")
            .contains("reused, not duplicated")
    }));

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: SecretStoreFacts = serde_json::from_value(case["facts"].clone())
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

    // No name, no scope: nothing is written, no scope is installed, no rotation.
    let empty = find_case(&doc, "empty_fail_closed")["expected"].clone();
    assert_eq!(empty["name"]["verdict"], "refused_empty");
    assert_eq!(empty["operation"], "denied_unknown_name");
    assert_eq!(empty["binding"], "unscoped");
    assert_eq!(empty["route"]["destination"], "refused");

    // An unreachable OS keychain refuses a keychain-backed write.
    let no_keychain = find_case(&doc, "vault_key_keychain_unavailable")["expected"].clone();
    assert_eq!(no_keychain["key_storage"]["backend"], "refused");
    assert_eq!(no_keychain["key_storage"]["reason"], "keychain_unavailable");
    assert_eq!(no_keychain["operation"], "denied_keychain_unavailable");

    // A key pointer copied from another vault dir is never overwritten/deleted.
    let foreign = find_case(&doc, "foreign_keychain_pointer_refused")["expected"].clone();
    assert_eq!(foreign["key_storage"]["reason"], "foreign_pointer");
    assert_eq!(foreign["operation"], "denied_foreign_pointer");

    // A display mask is never persisted as the credential.
    let mask = find_case(&doc, "write_mask_value_refused")["expected"].clone();
    assert_eq!(mask["value"]["verdict"], "refused_mask");
    assert_eq!(mask["operation"], "denied_invalid_value");

    // An unverified new token keeps the working token.
    let unverified = find_case(&doc, "rotate_env_token_unverified")["expected"].clone();
    assert_eq!(unverified["persistence"]["verdict"], "refused_unverified");

    // A keychain move is proven before the source key is removed.
    let pending = find_case(&doc, "rotate_vault_key_write_then_prove")["expected"].clone();
    assert_eq!(pending["persistence"]["verdict"], "write_then_prove");
    assert_eq!(pending["persistence"]["remove_source"], false);
    let proven = find_case(&doc, "rotate_vault_key_proven")["expected"].clone();
    assert_eq!(proven["persistence"]["verdict"], "persisted");
    assert_eq!(proven["persistence"]["remove_source"], true);
}

#[test]
fn direct_pure_rule_checks() {
    // Secret names never reach config.yaml; an unknown secret has no destination.
    let secret = SecretNameFact {
        name: "client_secret".to_string(),
        is_secret: true,
        env_name: Some("ANTHROPIC_CLIENT_SECRET".to_string()),
        ..SecretNameFact::default()
    };
    let decision = name_decision(&secret);
    assert_eq!(decision.verdict, NameVerdict::ValidSecret);
    assert_eq!(
        route_decision(&decision).destination,
        SecretDestination::Dotenv
    );
    let unknown = SecretNameFact {
        name: "client_secret".to_string(),
        is_secret: true,
        ..SecretNameFact::default()
    };
    assert_eq!(
        name_decision(&unknown).verdict,
        NameVerdict::RefusedUnknownSecret
    );

    // A bare UPPER_SNAKE non-secret setting is still an env-var setting.
    assert_eq!(
        name_decision(&SecretNameFact {
            name: "HERMES_TIMEZONE".to_string(),
            ..SecretNameFact::default()
        })
        .verdict,
        NameVerdict::ValidSetting
    );
    assert_eq!(
        route_decision(&NameDecision {
            verdict: NameVerdict::ValidSetting,
            env_name: Some("HERMES_TIMEZONE".to_string()),
        })
        .reason,
        hermes_backend::gateway_secret_store::RouteReason::EnvSettingShape
    );

    // Display masks are refused; a `${VAR}` reference is not a mask.
    assert_eq!(
        value_decision(&SecretValueFact {
            repr: "sk-pro...WXYZ".to_string(),
            ..SecretValueFact::default()
        })
        .verdict,
        ValueVerdict::RefusedMask
    );
    assert_eq!(
        value_decision(&SecretValueFact {
            repr: "${OPENAI_API_KEY}".to_string(),
            env_reference: true,
            ..SecretValueFact::default()
        })
        .verdict,
        ValueVerdict::AcceptedEnvReference
    );
    assert!(is_redacted_value("sk-pro...WXYZ"));
    assert!(!is_redacted_value("sk-prod-real-key-1234"));

    // A foreign key pointer is refused before backend reachability is consulted.
    let key = key_storage_decision(
        &SecretNameFact {
            is_vault_key: true,
            ..SecretNameFact::default()
        },
        &StoreAvailabilityFact {
            keychain_available: true,
            key_storage: "keychain".to_string(),
            keyref_foreign: true,
            ..StoreAvailabilityFact::default()
        },
    );
    assert_eq!(key.backend, KeyBackend::Refused);
    assert_eq!(
        key.reason,
        hermes_backend::gateway_secret_store::KeyStorageReason::ForeignPointer
    );

    // Reused binding core: a launch-profile secret never serves a routed secondary.
    let routed = StoreScopeFact {
        owner_profile: "default".to_string(),
        served_profile: "alpha".to_string(),
        launch_profile: "default".to_string(),
        routed: true,
        ..StoreScopeFact::default()
    };
    let facts = SecretStoreFacts {
        scope: routed,
        ..SecretStoreFacts::default()
    };
    assert_eq!(decide(&facts).binding, BindingVerdict::LaunchProfileLeak);

    // Reused redaction never echoes the known secret.
    let redacted = redact(&SecretDiagnosticFact {
        diagnostic: "Bad sk-ant-OPAQUE12345".to_string(),
        known_secrets: vec!["sk-ant-OPAQUE12345".to_string()],
    });
    assert_eq!(redacted.verdict, RedactionVerdict::Redacted);
    assert!(!redacted.redacted_diagnostic.contains("sk-ant-OPAQUE12345"));

    // An empty facts set is fail-closed without panicking.
    let empty = decide(&SecretStoreFacts::default());
    assert_eq!(empty.operation, OperationVerdict::DeniedUnknownName);
    assert_eq!(empty.persistence.verdict, PersistenceVerdict::NotApplicable);
    assert_eq!(SecretOperation::default(), SecretOperation::Read);
}
