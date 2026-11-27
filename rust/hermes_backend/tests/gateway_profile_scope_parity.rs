//! Byte-for-byte replay of the recorded PROFILE SCOPE decisions against
//! `migration/fixtures/gateway_profile_scope.json`. Pure: no env, clock, fs,
//! config, store or socket read.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_profile_scope::{
    AUTO_MIGRATION_GUARD_ORDER, DEFAULT_PROFILE, GATEWAY_OWNER_KEYS, GATEWAY_POLICY_ID,
    GATEWAY_POLICY_KEYS, GatewayChannelFacts, GatewayMigrationFacts, GatewayResolveFacts,
    GatewayServeFacts, IDENTITY_MARKERS, PLATFORM_PREFIX_ALIASES, POLICY_MARKERS,
    PROFILE_ID_PATTERN, ProfileDirFact, SHARED_WITH_TOOLS, TOMBSTONE_DIR, auto_migration_blockers,
    named_profile_has_identity, profiles_to_serve, resolve_profile, scope_binding,
    strip_shared_channel_keys,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_profile_scope.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

fn cases<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc[key].as_array().expect(key)
}

#[test]
fn schema_is_pinned() {
    let doc = fixture();
    let schema = &doc["schema"];
    assert_eq!(schema["module"], "gateway_profile_scope");
    assert_eq!(schema["launch_profile"], DEFAULT_PROFILE);
    assert_eq!(schema["identity_markers"], json!(IDENTITY_MARKERS.to_vec()));
    assert_eq!(schema["tombstone_dir"], TOMBSTONE_DIR);
    assert_eq!(schema["profile_id_pattern"], PROFILE_ID_PATTERN);
    assert_eq!(schema["gateway_policy_id"], GATEWAY_POLICY_ID);
    assert_eq!(
        schema["gateway_policy_keys"],
        json!(GATEWAY_POLICY_KEYS.to_vec())
    );
    assert_eq!(schema["policy_markers"], json!(POLICY_MARKERS.to_vec()));
    assert_eq!(
        schema["gateway_owner_keys"],
        json!(GATEWAY_OWNER_KEYS.to_vec())
    );
    assert_eq!(
        schema["platform_prefix_aliases"],
        json!({
            "email": ["EMAIL_"], "qqbot": ["QQ_"],
            "relay": ["GATEWAY_RELAY_"], "sms": ["TWILIO_"],
        })
    );
    assert_eq!(
        schema["shared_with_tools"],
        json!({"sms": ["TWILIO_"], "email": ["EMAIL_"]})
    );
    assert_eq!(
        schema["auto_migration_guard_order"],
        json!(AUTO_MIGRATION_GUARD_ORDER.to_vec())
    );
    assert_eq!(schema["administrators_sid"], "S-1-5-32-544");
    assert_eq!(
        schema["fact_keys"]["serve"],
        json!([
            "multiplex",
            "active_profile",
            "launch_home",
            "include_standalone",
            "include_parked",
            "named_dirs"
        ])
    );
    assert_eq!(
        schema["verdict_fields"]["serve"],
        json!(["entries", "skipped", "count"])
    );
    assert_eq!(
        schema["verdict_fields"]["binding"],
        json!(["action", "home", "kind"])
    );
    assert_eq!(
        schema["verdict_fields"]["resolve"],
        json!(["verdict", "home", "kind", "scope", "key_available"])
    );
    assert_eq!(
        schema["verdict_fields"]["channel"],
        json!(["kept", "removed", "platforms_configured", "stripped"])
    );
    assert_eq!(PLATFORM_PREFIX_ALIASES.len(), SHARED_WITH_TOOLS.len() * 2);
}

#[test]
fn every_serve_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "serve_cases");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = GatewayServeFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(profiles_to_serve(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_resolve_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "resolve_cases");
    assert_eq!(cases.len(), 11);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = GatewayResolveFacts::from_value(&case["input"]);
        let actual = json!({
            "binding": scope_binding(&facts),
            "verdict": resolve_profile(&facts),
        });
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_channel_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "channel_cases");
    assert_eq!(cases.len(), 11);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = GatewayChannelFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(strip_shared_channel_keys(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_migration_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "migration_cases");
    assert_eq!(cases.len(), 9);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = GatewayMigrationFacts::from_value(&case["input"]);
        let actual = json!({"findings": auto_migration_blockers(&facts)});
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn fixture_facts_cannot_smuggle_an_unpinned_marker() {
    // A wire shape carrying a bogus marker name must not create an identity.
    let raw = json!({"name": "alice", "is_dir": true, "markers": {
        "bogus": {"is_file": true, "is_symlink": true}
    }, "tombstoned": false, "standalone": false, "parked": false});
    let dir = ProfileDirFact::from_value(&raw);
    assert!(!named_profile_has_identity(&dir));
}
