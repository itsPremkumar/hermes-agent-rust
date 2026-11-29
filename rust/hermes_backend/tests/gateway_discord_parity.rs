// DISCORD adapter — parity for the pure decision core.
//
// Replays `migration/fixtures/gateway_discord.json` (generated from the pinned Python by
// `gen_gateway_discord_fixtures.py`). No discord.py SDK, network, clock, env, filesystem walk or
// process state: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_discord::{
    APP_TEXT_LIMIT, BUTTON_LABEL_LIMIT, CHOICE_LIMIT, DEDUP_MAX_SIZE, DEDUP_TTL_MS,
    DEFAULT_ALLOW_ALL_USERS, DEFAULT_ALLOW_BOTS, DEFAULT_AUTO_THREAD,
    DEFAULT_BOTS_REQUIRE_INLINE_MENTION, DEFAULT_IGNORE_NO_MENTION, DEFAULT_REQUIRE_MENTION,
    DEFAULT_THREAD_REQUIRE_MENTION, DiscordFacts, EMBED_TITLE_LIMIT, MAX_ATTACHMENT_BYTES,
    MAX_MESSAGE_LENGTH, REFUSAL_REASONS, SCHEMA, SELECT_FIELD_LIMIT, SELECT_PLACEHOLDER_LIMIT,
    VALID_ALLOW_BOTS, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_discord.json");
    let text = fs::read_to_string(&path).expect("gateway discord fixture exists");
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
    let facts = DiscordFacts::from_value(&case["input"]);
    serde_json::to_value(decide(&facts)).expect("verdict serializes")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some(SCHEMA));
    assert_eq!(SCHEMA, "hermes-gateway-discord-v1");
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
            .contains("adapter_slash_auth.py")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 8);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        12
    );
    assert_eq!(cases(&doc).len(), 127);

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
    assert_eq!(defaults["allow_bots"].as_str(), Some(DEFAULT_ALLOW_BOTS));
    assert_eq!(
        defaults["require_mention"].as_bool(),
        Some(DEFAULT_REQUIRE_MENTION)
    );
    assert_eq!(
        defaults["bots_require_inline_mention"].as_bool(),
        Some(DEFAULT_BOTS_REQUIRE_INLINE_MENTION)
    );
    assert_eq!(
        defaults["thread_require_mention"].as_bool(),
        Some(DEFAULT_THREAD_REQUIRE_MENTION)
    );
    assert_eq!(defaults["auto_thread"].as_bool(), Some(DEFAULT_AUTO_THREAD));
    assert_eq!(defaults["dedup_ttl_ms"].as_i64(), Some(DEDUP_TTL_MS));
    assert_eq!(defaults["dedup_max_size"].as_i64(), Some(DEDUP_MAX_SIZE));
    assert_eq!(
        defaults["max_attachment_bytes"].as_i64(),
        Some(MAX_ATTACHMENT_BYTES)
    );
    assert_eq!(
        defaults["max_message_length"].as_i64(),
        Some(MAX_MESSAGE_LENGTH)
    );
    assert_eq!(
        defaults["app_command_text_limit"].as_i64(),
        Some(APP_TEXT_LIMIT)
    );
    assert_eq!(defaults["choice_limit"].as_i64(), Some(CHOICE_LIMIT));
    assert_eq!(
        defaults["button_label_limit"].as_i64(),
        Some(BUTTON_LABEL_LIMIT)
    );
    assert_eq!(
        defaults["embed_title_limit"].as_i64(),
        Some(EMBED_TITLE_LIMIT)
    );

    assert_eq!(DEFAULT_ALLOW_BOTS, "none");
    const { assert!(DEFAULT_REQUIRE_MENTION) };
    const { assert!(DEFAULT_BOTS_REQUIRE_INLINE_MENTION) };
    const { assert!(!DEFAULT_THREAD_REQUIRE_MENTION) };
    const { assert!(DEFAULT_AUTO_THREAD) };
    const { assert!(!DEFAULT_ALLOW_ALL_USERS) };
    const { assert!(DEFAULT_IGNORE_NO_MENTION) };
    assert_eq!(VALID_ALLOW_BOTS, ["none", "mentions", "all"]);
    assert_eq!(CHOICE_LIMIT, 25);
    assert_eq!(APP_TEXT_LIMIT, 100);
    assert_eq!(BUTTON_LABEL_LIMIT, 80);
    assert_eq!(SELECT_FIELD_LIMIT, 100);
    assert_eq!(SELECT_PLACEHOLDER_LIMIT, 150);
    assert_eq!(EMBED_TITLE_LIMIT, 256);
    assert_eq!(MAX_MESSAGE_LENGTH, 4096);
    assert_eq!(DEDUP_MAX_SIZE, 2000);
    assert_eq!(DEDUP_TTL_MS, 300_000);
    assert_eq!(MAX_ATTACHMENT_BYTES, 32 * 1024 * 1024);
    assert!(REFUSAL_REASONS.contains(&"wrong_bot"));
    assert!(REFUSAL_REASONS.contains(&"unscoped_gate"));
}

#[test]
fn event_routing_covers_message_slash_component_reaction_and_thread() {
    let doc = fixture();
    for name in ["route_message", "route_message_dm"] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("accept"), "{name}");
        assert_eq!(
            verdict["routing"]["kind"].as_str(),
            Some("message"),
            "{name}"
        );
    }
    for name in [
        "route_message_malformed",
        "route_message_self_echo",
        "route_message_nonconversational",
        "route_message_duplicate",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_message_self_echo"))["routing"]["drop_reason"].as_str(),
        Some("self_echo")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_slash"))["routing"]["message_type"].as_str(),
        Some("command")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_button_missing"))["routing"]["drop_reason"].as_str(),
        Some("missing_ids")
    );
    let select = verdict_of(find_case(&doc, "route_select"));
    assert_eq!(select["routing"]["kind"].as_str(), Some("component"));
    assert_eq!(select["routing"]["action"].as_str(), Some("select"));
    assert_eq!(select["routing"]["chat_type"].as_str(), Some("thread"));
    let reaction = verdict_of(find_case(&doc, "route_reaction_added"));
    assert_eq!(
        reaction["routing"]["synthetic_text"].as_str(),
        Some("reaction:added:\u{1f440}")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_reaction_bot_origin"))["routing"]["drop_reason"].as_str(),
        Some("bot_origin")
    );
    for name in ["route_thread_created", "route_thread_updated"] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["routing"]["kind"].as_str(),
            Some("thread"),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_typing_ignored"))["decision"].as_str(),
        Some("ignore")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_unknown"))["reason"].as_str(),
        Some("unknown_event")
    );
}

#[test]
fn command_option_coercion_and_autocomplete_gating_are_byte_exact() {
    let doc = fixture();
    for (name, coercion) in [
        ("command_integer", "integer"),
        ("command_boolean_true", "boolean_true"),
        ("command_boolean_false", "boolean_false"),
        ("command_snowflake", "snowflake"),
        ("command_max_length", "max_length"),
        ("command_choice_ok", "string"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["command"]["coercion"].as_str(),
            Some(coercion),
            "{name}"
        );
    }
    // A bad option is reported on the command verdict; it does not refuse the whole message.
    for name in [
        "command_integer_invalid",
        "command_boolean_invalid",
        "command_snowflake_invalid",
        "command_required_missing",
        "command_choice_rejected",
        "command_min_length",
        "command_below_min",
        "command_above_max",
        "command_channel_type_rejected",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["command"]["valid"].as_bool(), Some(false), "{name}");
        assert_eq!(verdict["decision"].as_str(), Some("accept"), "{name}");
        assert_eq!(verdict["reason"].as_str(), Some("accepted"), "{name}");
    }
    let authorized = verdict_of(find_case(&doc, "command_autocomplete_authorized"));
    assert_eq!(
        authorized["command"]["autocomplete_allowed"].as_bool(),
        Some(true)
    );
    assert_eq!(
        authorized["command"]["choices"][0].as_str(),
        Some("deploy \u{2014} Production deploy")
    );
    let denied = verdict_of(find_case(&doc, "command_autocomplete_unauthorized"));
    assert_eq!(
        denied["command"]["autocomplete_reason"].as_str(),
        Some("unauthorized")
    );
    assert_eq!(denied["command"]["choices"], serde_json::json!([]));
    let no_flag = verdict_of(find_case(&doc, "command_autocomplete_no_flag"));
    assert_eq!(
        no_flag["command"]["autocomplete_reason"].as_str(),
        Some("no_autocomplete")
    );
    let capped = verdict_of(find_case(&doc, "command_autocomplete_cap_and_label"));
    let choices = capped["command"]["choices"].as_array().expect("choices");
    assert_eq!(choices.len(), 25);
    assert!(choices[0].as_str().expect("label").ends_with("..."));
}

#[test]
fn channel_thread_identity_and_reply_roots_are_distinct() {
    let doc = fixture();
    let group = verdict_of(find_case(&doc, "identity_group"));
    assert_eq!(group["identity"]["chat_type"].as_str(), Some("group"));
    assert_eq!(group["identity"]["session_thread_id"].as_str(), Some(""));
    assert_eq!(
        verdict_of(find_case(&doc, "identity_dm"))["identity"]["chat_type"].as_str(),
        Some("dm")
    );
    let thread = verdict_of(find_case(&doc, "identity_thread"));
    assert_eq!(thread["identity"]["session_thread_id"].as_str(), Some("c1"));
    assert_eq!(thread["identity"]["parent_chat_id"].as_str(), Some("c1"));
    let resolved = verdict_of(find_case(&doc, "identity_reply_anchor_resolved"));
    assert_eq!(
        resolved["identity"]["reply_anchor"].as_str(),
        Some("m-resolved")
    );
    assert_eq!(
        resolved["identity"]["reply_reference"].as_bool(),
        Some(true)
    );
    let fallback = verdict_of(find_case(&doc, "identity_reply_anchor_fallback"));
    assert_eq!(fallback["identity"]["reply_anchor"].as_str(), Some("m0"));
    assert_eq!(
        verdict_of(find_case(&doc, "identity_reply_mode_off"))["identity"]["reply_reference"]
            .as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "identity_metadata_thread_target"))["identity"]["target_id"]
            .as_str(),
        Some("t9")
    );
    let forum = verdict_of(find_case(&doc, "identity_forum_post"));
    assert_eq!(forum["identity"]["forum_post"].as_bool(), Some(true));
    assert_eq!(forum["identity"]["thread_name"].as_str(), Some("Release"));
    let auto = verdict_of(find_case(&doc, "identity_auto_thread_created"));
    assert_eq!(
        auto["identity"]["thread_name"].as_str(),
        Some("hey deploy now")
    );
    assert_eq!(auto["identity"]["target_id"].as_str(), Some("t7"));
    assert_eq!(
        verdict_of(find_case(&doc, "identity_auto_thread_failed"))["reason"].as_str(),
        Some("auto_thread_failed")
    );
    let cap = verdict_of(find_case(&doc, "identity_thread_name_cap"));
    let name = cap["identity"]["thread_name"]
        .as_str()
        .expect("thread name");
    assert_eq!(name.chars().count(), 80);
    assert!(name.ends_with("..."));
}

#[test]
fn mention_allowlist_authorization_is_fail_closed() {
    let doc = fixture();
    for name in [
        "auth_allowlist_user",
        "auth_allowlist_star",
        "auth_pairing_approved",
        "auth_allow_all",
        "auth_gateway_allow_all",
        "auth_channel_allowed",
        "auth_channel_by_key",
        "auth_free_channel",
        "auth_bot_thread_exempt",
        "auth_bot_mentions_allowed",
        "auth_bot_tag_continuation",
        "auth_role_allowed",
        "auth_role_dm_optin_allowed",
        "auth_role_dm_requires_optin",
        "auth_slash_allowed",
        "auth_component_role_admin",
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["auth"]["admitted"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    for name in [
        "auth_allowlist_denied",
        "auth_no_allowlist_refused",
        "auth_channel_not_allowed",
        "auth_channel_ignored",
        "auth_ignored_star",
        "auth_mention_required",
        "auth_other_bots_mentioned",
        "auth_unknown_guild",
        "auth_unknown_channel",
        "auth_bot_none_refused",
        "auth_webhook_refused",
        "auth_bot_mentions_not_mentioned",
        "auth_bot_inline_mention_required",
        "auth_role_self_echo",
        "auth_slash_missing_user",
        "auth_component_no_role_data",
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
        verdict_of(find_case(&doc, "auth_no_allowlist_refused"))["auth"]["reason"].as_str(),
        Some("no_allowlist")
    );
    for name in [
        "auth_role_allowed",
        "auth_role_dm_optin_allowed",
        "auth_role_dm_requires_optin",
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["auth"]["role_authorized"].as_bool(),
            Some(true),
            "{name}"
        );
    }
}

#[test]
fn embed_component_selection_and_truncation_are_byte_exact() {
    let doc = fixture();
    for (name, kind) in [
        ("shape_text", "text"),
        ("shape_embed", "embed"),
        ("shape_components", "components"),
        ("shape_mixed", "mixed"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["shape"]["kind"].as_str(),
            Some(kind),
            "{name}"
        );
    }
    for name in [
        "shape_label_truncate",
        "shape_select_option_truncate",
        "shape_placeholder_truncate",
        "shape_utf16_emoji",
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["shape"]["truncated"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    // 200 chars is under the 256-char embed title limit: no truncation, title kept intact.
    let within_limit = verdict_of(find_case(&doc, "shape_embed_title_truncate"));
    assert_eq!(within_limit["shape"]["truncated"].as_bool(), Some(false));
    assert_eq!(
        within_limit["shape"]["embed_title"]
            .as_str()
            .expect("embed title")
            .chars()
            .count(),
        200
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_chunks"))["shape"]["chunks"],
        serde_json::json!(["abcd", "ef"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_allowed_mentions_default"))["shape"]["allowed_mentions"]
            .as_str(),
        Some("everyone=0,roles=0,users=1,replied_user=1")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_allowed_mentions_override"))["shape"]["allowed_mentions"]
            .as_str(),
        Some("everyone=1,roles=1,users=0,replied_user=0")
    );
}

#[test]
fn attachment_voice_eligibility_and_dedupe_keys() {
    let doc = fixture();
    for (name, message_type) in [
        ("media_photo", "photo"),
        ("media_video", "video"),
        ("media_voice_note", "voice"),
        ("media_voice_fallback", "voice"),
        ("media_audio_file", "audio"),
        ("media_document", "document"),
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
        verdict_of(find_case(&doc, "media_no_attachment"))["media"]["reason"].as_str(),
        Some("no_attachment")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_voice_eligible"))["media"]["voice_eligible"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_voice_not_joined"))["media"]["voice_eligible"].as_bool(),
        Some(false)
    );

    let seen = verdict_of(find_case(&doc, "dedup_seen_in_ttl"));
    assert_eq!(seen["dedup"]["duplicate"].as_bool(), Some(true));
    assert_eq!(seen["dedup"]["reason"].as_str(), Some("seen_in_ttl"));
    let expired = verdict_of(find_case(&doc, "dedup_expired"));
    assert_eq!(expired["dedup"]["duplicate"].as_bool(), Some(false));
    assert_eq!(expired["dedup"]["reason"].as_str(), Some("expired"));
    let eviction = verdict_of(find_case(&doc, "dedup_eviction"));
    assert_eq!(eviction["dedup"]["evicted"], serde_json::json!(["m1"]));
    assert_eq!(
        eviction["dedup"]["retained"],
        serde_json::json!(["m2", "m3"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_contains_no_claim"))["dedup"]["retained"],
        serde_json::json!([])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_auto_thread_starter"))["dedup"]["auto_thread_seen"]
            .as_bool(),
        Some(true)
    );
}

#[test]
fn profile_refusals_are_fail_closed_with_no_wrong_bot_delivery() {
    let doc = fixture();
    for name in [
        "profile_unbound_secondary",
        "profile_unscoped_gate",
        "profile_unknown_chat",
        "profile_unknown_guild",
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
        verdict_of(find_case(&doc, "profile_unscoped_gate"))["profile"]["reason"].as_str(),
        Some("unscoped_gate")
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
