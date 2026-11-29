// MATTERMOST adapter — parity for the pure decision core.
//
// Replays `migration/fixtures/gateway_mattermost.json` (generated from the pinned Python by
// `gen_gateway_mattermost_fixtures.py`). No aiohttp SDK, network, clock, env, filesystem walk or
// process state: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_mattermost::{
    DEDUP_MAX_SIZE, DEDUP_TTL_MS, DEFAULT_ALLOW_ALL_USERS, DEFAULT_ALLOW_BOTS, DEFAULT_REPLY_MODE,
    DEFAULT_REQUIRE_MENTION, KNOWN_COMMANDS, MAX_ATTACHMENT_BYTES, MAX_FILES_PER_POST,
    MAX_POST_LENGTH, MattermostFacts, REFUSAL_REASONS, SCHEMA, VALID_ALLOW_BOTS, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_mattermost.json");
    let text = fs::read_to_string(&path).expect("gateway mattermost fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["name"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

fn verdict_of(case: &Value) -> Value {
    let facts = MattermostFacts::from_value(&case["input"]);
    serde_json::to_value(decide(&facts)).expect("verdict serializes")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some(SCHEMA));
    assert_eq!(SCHEMA, "hermes-gateway-mattermost-v1");
    assert!(
        doc["partial"]
            .as_str()
            .expect("partial")
            .contains("injected facts")
    );
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .contains("plugins/platforms/mattermost/adapter.py")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 8);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        12
    );
    assert_eq!(cases(&doc).len(), 87);

    for case in cases(&doc) {
        let name = case["name"].as_str().expect("case name");
        let actual = verdict_of(case);
        assert_eq!(&actual, &case["expected"], "verdict for {name}");
    }
}

#[test]
fn python_defaults_are_pinned() {
    let doc = fixture();
    let defaults = &doc["defaults"];
    assert_eq!(defaults["max_post_length"].as_i64(), Some(MAX_POST_LENGTH));
    assert_eq!(
        defaults["require_mention"].as_bool(),
        Some(DEFAULT_REQUIRE_MENTION)
    );
    assert_eq!(defaults["reply_mode"].as_str(), Some(DEFAULT_REPLY_MODE));
    assert_eq!(
        defaults["allow_all_users"].as_bool(),
        Some(DEFAULT_ALLOW_ALL_USERS)
    );
    assert_eq!(defaults["allow_bots"].as_str(), Some(DEFAULT_ALLOW_BOTS));
    assert_eq!(
        defaults["max_files_per_post"].as_i64(),
        Some(MAX_FILES_PER_POST)
    );
    assert_eq!(defaults["dedup_ttl_ms"].as_i64(), Some(DEDUP_TTL_MS));
    assert_eq!(defaults["dedup_max_size"].as_i64(), Some(DEDUP_MAX_SIZE));
    assert_eq!(
        defaults["max_attachment_bytes"].as_i64(),
        Some(MAX_ATTACHMENT_BYTES)
    );
    let channel_map = defaults["channel_type_map"]
        .as_object()
        .expect("channel map");
    assert_eq!(channel_map.len(), 4);
    assert_eq!(channel_map["D"].as_str(), Some("dm"));
    assert_eq!(channel_map["G"].as_str(), Some("group"));
    assert_eq!(channel_map["P"].as_str(), Some("group"));
    assert_eq!(channel_map["O"].as_str(), Some("channel"));

    assert_eq!(MAX_POST_LENGTH, 4000);
    const { assert!(DEFAULT_REQUIRE_MENTION) };
    const { assert!(!DEFAULT_ALLOW_ALL_USERS) };
    assert_eq!(DEFAULT_REPLY_MODE, "off");
    assert_eq!(DEFAULT_ALLOW_BOTS, "none");
    assert_eq!(VALID_ALLOW_BOTS, ["none", "mentions", "all"]);
    assert_eq!(MAX_FILES_PER_POST, 5);
    assert_eq!(DEDUP_MAX_SIZE, 2000);
    assert_eq!(DEDUP_TTL_MS, 300_000);
    assert_eq!(MAX_ATTACHMENT_BYTES, 128 * 1024 * 1024);
    assert!(KNOWN_COMMANDS.contains(&"/status"));
    assert!(KNOWN_COMMANDS.contains(&"/set-home"));
    assert!(REFUSAL_REASONS.contains(&"wrong_bot"));
    assert!(REFUSAL_REASONS.contains(&"mention_required"));
    assert!(REFUSAL_REASONS.contains(&"unknown_command"));
}

#[test]
fn event_routing_covers_posted_dm_reply_command_reactions_and_edits() {
    let doc = fixture();
    for name in ["route_posted", "route_dm", "route_thread_reply"] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("accept"), "{name}");
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_dm"))["routing"]["chat_type"].as_str(),
        Some("dm")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_thread_reply"))["routing"]["kind"].as_str(),
        Some("thread_reply")
    );
    for name in [
        "route_slash",
        "route_command_prefix",
        "route_malformed",
        "route_missing_id",
        "route_self_echo",
        "route_system_post",
        "route_duplicate",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["routing"]["kind"].as_str(),
            if name == "route_malformed"
                || name == "route_missing_id"
                || name == "route_self_echo"
                || name == "route_system_post"
                || name == "route_duplicate"
            {
                Some("message")
            } else {
                Some("command")
            },
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_self_echo"))["reason"].as_str(),
        Some("self_echo")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_system_post"))["reason"].as_str(),
        Some("nonconversational")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_slash"))["routing"]["message_type"].as_str(),
        Some("command")
    );
    for name in ["route_reaction_added", "route_reaction_removed"] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("ignore"), "{name}");
        assert_eq!(
            verdict["routing"]["kind"].as_str(),
            Some("ignore"),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_reaction_added"))["routing"]["synthetic_text"].as_str(),
        Some("reaction:added")
    );
    for name in ["route_post_edited", "route_post_deleted", "route_typing"] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["decision"].as_str(),
            Some("ignore"),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_unknown"))["reason"].as_str(),
        Some("unknown_event")
    );
}

#[test]
fn command_resolution_and_mention_trim_are_byte_exact() {
    let doc = fixture();
    for (name, resolution) in [
        ("command_known", "known"),
        ("route_command_prefix", "known"),
        ("command_trimmed", "known"),
        ("command_args", "known"),
        ("command_case", "known"),
        ("command_flat_text", "text"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["command"]["resolution"].as_str(),
            Some(resolution),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "command_case"))["command"]["name"].as_str(),
        Some("/model")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "command_args"))["command"]["raw_value"].as_str(),
        Some("gpt-4o temperature=0.2")
    );
    assert!(
        verdict_of(find_case(&doc, "command_trimmed"))["command"]["trimmed"]
            .as_bool()
            .expect("trimmed")
    );
    for (name, reason) in [
        ("command_unknown", "unknown_command"),
        ("command_not_allowed", "command_not_allowed"),
        ("command_unauthorized", "unauthorized_command"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["command"]["valid"].as_bool(), Some(false), "{name}");
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert_eq!(verdict["reason"].as_str(), Some(reason), "{name}");
    }
}

#[test]
fn channel_team_identity_and_reply_roots_are_distinct() {
    let doc = fixture();
    for (name, chat_type) in [
        ("identity_channel", "channel"),
        ("identity_private", "group"),
        ("identity_group", "group"),
        ("identity_dm", "dm"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["identity"]["chat_type"].as_str(),
            Some(chat_type),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "identity_channel"))["identity"]["team_id"].as_str(),
        Some("t1")
    );
    let reply = verdict_of(find_case(&doc, "identity_reply_root"));
    assert_eq!(reply["identity"]["session_thread_id"].as_str(), Some("r1"));
    assert_eq!(reply["identity"]["reply_anchor"].as_str(), Some("r1"));
    let post = verdict_of(find_case(&doc, "identity_thread_mode_post"));
    assert_eq!(
        post["identity"]["thread_action"].as_str(),
        Some("root_from_post")
    );
    assert_eq!(post["identity"]["root_id"].as_str(), Some("m1"));
    let dm = verdict_of(find_case(&doc, "identity_thread_mode_dm"));
    assert_eq!(dm["identity"]["thread_action"].as_str(), Some("none"));
    assert_eq!(dm["identity"]["root_id"].as_str(), Some(""));
    let resolved = verdict_of(find_case(&doc, "identity_resolved_root"));
    assert_eq!(resolved["identity"]["root_id"].as_str(), Some("r0"));
    assert_eq!(
        verdict_of(find_case(&doc, "identity_metadata_anchor"))["identity"]["reply_anchor"]
            .as_str(),
        Some("meta9")
    );
    let fallback = verdict_of(find_case(&doc, "identity_flat_fallback"));
    assert_eq!(
        fallback["identity"]["thread_action"].as_str(),
        Some("flat_fallback")
    );
    assert_eq!(fallback["identity"]["flat_fallback"].as_bool(), Some(true));
    // Identity and shape read their own facts: this case sets the broken root and
    // notify on identity only, so the shape verdict stays flat. The shape-side
    // fallback is recorded by its own case.
    assert_eq!(fallback["shape"]["flat_fallback"].as_bool(), Some(false));
    assert_eq!(
        verdict_of(find_case(&doc, "shape_flat_fallback"))["shape"]["flat_fallback"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "identity_broken_no_notify"))["shape"]["flat_fallback"]
            .as_bool(),
        Some(false)
    );
}

#[test]
fn mention_allowlist_and_authz_chain_are_fail_closed() {
    let doc = fixture();
    for name in [
        "auth_allowlist_user",
        "auth_allowlist_star",
        "auth_allow_all",
        "auth_gateway_allow_all",
        "auth_channel_whitelist",
        "auth_channel_by_key",
        "auth_free_channel",
        "auth_mention_disabled",
        "auth_dm_no_mention",
        "auth_bot_mentions",
        "auth_bot_all",
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["auth"]["admitted"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    for name in [
        "auth_allowlist_denied",
        "auth_no_allowlist",
        "auth_unknown_channel",
        "auth_channel_denied",
        "auth_mention_required",
        "auth_bot_none",
        "auth_bot_mentions_missing",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["auth"]["admitted"].as_bool(), Some(false), "{name}");
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert!(
            REFUSAL_REASONS.contains(&verdict["auth"]["reason"].as_str().expect("reason")),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "auth_mention_required"))["auth"]["reason"].as_str(),
        Some("mention_required")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_no_allowlist"))["auth"]["reason"].as_str(),
        Some("no_allowlist")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_media_unauthorized"))["auth"]["media_authorized"]
            .as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_posted"))["auth"]["mention_stripped"].as_bool(),
        Some(true)
    );
}

#[test]
fn markdown_shape_and_root_selection_are_byte_exact() {
    let doc = fixture();
    assert_eq!(
        verdict_of(find_case(&doc, "shape_flat"))["shape"]["kind"].as_str(),
        Some("flat")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_thread"))["shape"]["kind"].as_str(),
        Some("thread")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_thread"))["shape"]["root_id"].as_str(),
        Some("r1")
    );
    let inline = verdict_of(find_case(&doc, "shape_inline_image"));
    assert_eq!(
        inline["shape"]["formatted"].as_str(),
        Some("look https://x/c.png now")
    );
    assert_eq!(inline["shape"]["truncated"].as_bool(), Some(true));
    assert_eq!(
        verdict_of(find_case(&doc, "shape_inline_image_off"))["shape"]["formatted"].as_str(),
        Some("look ![cat](https://x/c.png) now")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_chunks"))["shape"]["chunks"],
        serde_json::json!(["abcd (1/2)", "efgh (2/2)"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_exact_fit"))["shape"]["chunks"],
        serde_json::json!(["abcd"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_flat"))["shape"]["mentions_disabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_mentions_enabled"))["shape"]["mentions_disabled"]
            .as_bool(),
        Some(false)
    );
}

#[test]
fn attachment_eligibility_and_caps_are_byte_exact() {
    let doc = fixture();
    for (name, message_type) in [
        ("media_photo", "photo"),
        ("media_voice", "voice"),
        ("media_document", "document"),
        ("media_first_match", "photo"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["media"]["message_type"].as_str(),
            Some(message_type),
            "{name}"
        );
        assert_eq!(verdict["media"]["eligible"].as_bool(), Some(true), "{name}");
    }
    assert_eq!(
        verdict_of(find_case(&doc, "media_no_files"))["media"]["reason"].as_str(),
        Some("no_files")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_too_large"))["reason"].as_str(),
        Some("attachment_too_large")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_unauthorized"))["media"]["reason"].as_str(),
        Some("sender_unauthorized")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_batch_cap"))["media"]["accepted_files"].as_i64(),
        Some(5)
    );
}

#[test]
fn dedupe_keys_and_eviction_are_byte_exact() {
    let doc = fixture();
    let seen = verdict_of(find_case(&doc, "dedup_seen_in_ttl"));
    assert_eq!(seen["dedup"]["duplicate"].as_bool(), Some(true));
    assert_eq!(seen["dedup"]["reason"].as_str(), Some("seen_in_ttl"));
    let expired = verdict_of(find_case(&doc, "dedup_expired"));
    assert_eq!(expired["dedup"]["duplicate"].as_bool(), Some(false));
    assert_eq!(expired["dedup"]["reason"].as_str(), Some("expired"));
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_fresh"))["dedup"]["key"].as_str(),
        Some("m1")
    );
    let eviction = verdict_of(find_case(&doc, "dedup_eviction"));
    assert_eq!(eviction["dedup"]["evicted"], serde_json::json!(["m1"]));
    assert_eq!(
        eviction["dedup"]["retained"],
        serde_json::json!(["m2", "m3"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_no_claim"))["dedup"]["retained"],
        serde_json::json!([])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_missing_id"))["dedup"]["retained"],
        serde_json::json!(["m1", "m2"])
    );
}

#[test]
fn profile_refusals_are_fail_closed_with_no_wrong_bot_delivery() {
    let doc = fixture();
    for name in [
        "profile_unbound_secondary",
        "profile_unscoped_gate",
        "profile_unknown_chat",
        "profile_unserved_route",
        "profile_wrong_bot_delivery",
        "profile_no_delivery_adapter",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert_eq!(
            verdict["prompt_cache_stable"].as_bool(),
            Some(true),
            "{name}"
        );
        assert!(
            REFUSAL_REASONS.contains(&verdict["profile"]["reason"].as_str().expect("reason")),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "profile_unbound_secondary"))["profile"]["reason"].as_str(),
        Some("unbound_secondary")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "profile_unscoped_gate"))["profile"]["scoped_gate_ok"].as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "profile_unserved_route"))["profile"]["reason"].as_str(),
        Some("unserved_profile")
    );
    let wrong = verdict_of(find_case(&doc, "profile_wrong_bot_delivery"));
    assert_eq!(wrong["profile"]["reason"].as_str(), Some("wrong_bot"));
    assert_eq!(wrong["no_wrong_bot_delivery"].as_bool(), Some(false));
    assert_eq!(
        verdict_of(find_case(&doc, "profile_shared_bot_satellite"))["decision"].as_str(),
        Some("accept")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "profile_group_allowed"))["no_wrong_bot_delivery"].as_bool(),
        Some(true)
    );
}
