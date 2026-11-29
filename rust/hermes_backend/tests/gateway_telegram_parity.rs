// TELEGRAM adapter — parity for the pure decision core.
//
// Replays `migration/fixtures/gateway_telegram.json` (generated from the pinned Python by
// `gen_gateway_telegram_fixtures.py`). No PTB SDK, network, clock, env, filesystem walk,
// process state or token: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_telegram::{
    BOT_API_MAX_COMMANDS, CMD_NAME_LIMIT, COMMAND_DESC_CAP, DEFAULT_DEDUP_TTL_MS,
    DEFAULT_MENU_MAX_COMMANDS, DEFAULT_SEEN_CAP, DEFAULT_UNAUTHORIZED_DM, MEDIA_KINDS,
    MENU_DESC_CAP, REFUSAL_REASONS, SCHEMA, TelegramFacts, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_telegram.json");
    let text = fs::read_to_string(&path).expect("gateway telegram fixture exists");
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
    let facts = TelegramFacts::from_value(&case["input"]);
    serde_json::to_value(decide(&facts)).expect("verdict serializes")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some(SCHEMA));
    assert_eq!(SCHEMA, "hermes-gateway-telegram-v1");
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
            .starts_with("plugins/platforms/telegram/adapter.py")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 7);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        11
    );
    assert_eq!(cases(&doc).len(), 79);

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
    assert_eq!(
        defaults["dedup_ttl_ms"].as_i64(),
        Some(DEFAULT_DEDUP_TTL_MS)
    );
    assert_eq!(defaults["seen_cap"].as_i64(), Some(DEFAULT_SEEN_CAP));
    assert_eq!(
        defaults["menu_max_commands"].as_i64(),
        Some(DEFAULT_MENU_MAX_COMMANDS)
    );
    assert_eq!(
        defaults["bot_api_max_commands"].as_i64(),
        Some(BOT_API_MAX_COMMANDS)
    );
    assert_eq!(
        defaults["command_name_limit"].as_i64(),
        Some(CMD_NAME_LIMIT as i64)
    );
    assert_eq!(
        defaults["command_desc_cap"].as_i64(),
        Some(COMMAND_DESC_CAP as i64)
    );
    assert_eq!(
        defaults["menu_desc_cap"].as_i64(),
        Some(MENU_DESC_CAP as i64)
    );
    assert_eq!(defaults["max_doc_bytes"].as_i64(), Some(20 * 1024 * 1024));
    assert_eq!(
        defaults["unauthorized_dm_behavior"].as_str(),
        Some(DEFAULT_UNAUTHORIZED_DM)
    );
    assert_eq!(DEFAULT_DEDUP_TTL_MS, 86_400_000);
    assert_eq!(DEFAULT_SEEN_CAP, 4096);
    assert_eq!(DEFAULT_MENU_MAX_COMMANDS, 60);
    assert_eq!(BOT_API_MAX_COMMANDS, 100);
    assert_eq!(CMD_NAME_LIMIT, 32);
    assert_eq!(MEDIA_KINDS.len(), 8);
    assert_eq!(MEDIA_KINDS[0], "photo");
    assert_eq!(MEDIA_KINDS[7], "animation");
    assert_eq!(REFUSAL_REASONS.len(), 10);
}

#[test]
fn event_routing_covers_message_callback_inline_and_chat_member() {
    let doc = fixture();
    let message = verdict_of(find_case(&doc, "route_message"));
    assert_eq!(message["decision"].as_str(), Some("accept"));
    assert_eq!(message["routing"]["kind"].as_str(), Some("message"));
    assert_eq!(message["routing"]["action"].as_str(), Some("message"));

    let malformed = verdict_of(find_case(&doc, "route_message_malformed"));
    assert_eq!(
        malformed["routing"]["drop_reason"].as_str(),
        Some("malformed")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_message_missing_chat"))["routing"]["drop_reason"]
            .as_str(),
        Some("missing_chat")
    );

    let callback = verdict_of(find_case(&doc, "route_callback_query"));
    assert_eq!(callback["routing"]["kind"].as_str(), Some("callback_query"));
    assert_eq!(
        callback["routing"]["synthetic_text"].as_str(),
        Some("/callback")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_callback_missing_id"))["routing"]["drop_reason"].as_str(),
        Some("missing_callback_id")
    );

    let inline = verdict_of(find_case(&doc, "route_inline_query"));
    assert_eq!(
        inline["routing"]["synthetic_text"].as_str(),
        Some("/inline")
    );

    for (name, action) in [
        ("route_chat_member_join", "joined"),
        ("route_chat_member_leave", "left"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["routing"]["kind"].as_str(), Some("chat_member"));
        assert_eq!(verdict["routing"]["action"].as_str(), Some(action));
        assert_eq!(verdict["decision"].as_str(), Some("accept"));
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_service_ignored"))["decision"].as_str(),
        Some("ignore")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_unknown"))["reason"].as_str(),
        Some("unknown_event")
    );
}

#[test]
fn command_parsing_and_registered_command_resolution() {
    let doc = fixture();
    let registered = verdict_of(find_case(&doc, "command_registered"));
    assert_eq!(registered["command"]["name"].as_str(), Some("help"));
    assert_eq!(registered["command"]["registered"].as_bool(), Some(true));
    assert_eq!(
        registered["command"]["effective_type"].as_str(),
        Some("command")
    );

    let unknown = verdict_of(find_case(&doc, "command_unknown"));
    assert_eq!(unknown["command"]["registered"].as_bool(), Some(false));
    assert_eq!(
        unknown["command"]["effective_type"].as_str(),
        Some("unknown_command")
    );

    let stripped = verdict_of(find_case(&doc, "command_bot_suffix_stripped"));
    assert_eq!(stripped["command"]["text"].as_str(), Some("/help now"));
    assert_eq!(stripped["command"]["name"].as_str(), Some("help"));

    let foreign = verdict_of(find_case(&doc, "command_foreign_target_excluded"));
    assert_eq!(
        foreign["command"]["excluded_by_address"].as_bool(),
        Some(true)
    );
    assert_eq!(foreign["decision"].as_str(), Some("refuse"));
    assert_eq!(foreign["reason"].as_str(), Some("wrong_bot_address"));

    let own = verdict_of(find_case(&doc, "command_own_mention_wins"));
    assert_eq!(own["command"]["addressed_to_self"].as_bool(), Some(true));
    assert_eq!(own["command"]["excluded_by_address"].as_bool(), Some(false));

    let menu = verdict_of(find_case(&doc, "menu_sanitize_and_dedupe"));
    assert_eq!(
        menu["command"]["menu_commands"],
        serde_json::json!(["help_me:Show help", "new:New session"])
    );
    let clamp = verdict_of(find_case(&doc, "menu_long_name_clamp"));
    assert_eq!(
        clamp["command"]["menu_commands"][1].as_str(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0:Collision")
    );
    let overflow = verdict_of(find_case(&doc, "menu_hidden_overflow"));
    assert_eq!(overflow["command"]["menu_max"].as_i64(), Some(2));
    assert_eq!(
        overflow["command"]["menu_commands"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(overflow["command"]["hidden_count"].as_i64(), Some(2));
}

#[test]
fn allowlist_chain_and_fail_closed_profile_refusals() {
    let doc = fixture();
    for name in [
        "auth_allow_from_grant",
        "auth_group_allow_from_grant",
        "auth_env_allowlist_grant",
        "auth_env_allow_all",
        "auth_no_policy_passes",
        "auth_dm_pairing_pass",
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["decision"].as_str(),
            Some("accept"),
            "{name}"
        );
    }
    for name in [
        "auth_unbound_secondary",
        "auth_unscoped_multiplex",
        "auth_unknown_chat",
        "auth_unserved_route",
        "auth_wrong_bot_delivery",
        "auth_no_delivery_adapter",
        "auth_denied",
        "auth_bots_disabled",
        "auth_bot_not_mentioned",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert!(
            REFUSAL_REASONS.contains(&verdict["auth"]["reason"].as_str().unwrap()),
            "{name}"
        );
        assert_eq!(
            verdict["prompt_cache_stable"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "auth_wrong_bot_delivery"))["no_wrong_bot_delivery"].as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_message"))["no_wrong_bot_delivery"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_unbound_secondary"))["auth"]["reason"].as_str(),
        Some("unbound_secondary")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_unserved_route"))["auth"]["reason"].as_str(),
        Some("unserved_profile")
    );
}

#[test]
fn chat_type_thread_and_reply_identity_are_distinct() {
    let doc = fixture();
    let dm = verdict_of(find_case(&doc, "identity_private_to_dm"));
    assert_eq!(dm["identity"]["chat_type"].as_str(), Some("dm"));
    assert_eq!(dm["identity"]["chat_id"].as_str(), Some("12345"));
    assert_eq!(dm["identity"]["chat_id_kind"].as_str(), Some("numeric"));

    let group = verdict_of(find_case(&doc, "identity_supergroup_to_group"));
    assert_eq!(group["identity"]["chat_type"].as_str(), Some("group"));
    assert_eq!(group["identity"]["thread_id"].as_str(), Some(""));

    let forum = verdict_of(find_case(&doc, "identity_forum_topic_thread"));
    assert_eq!(forum["identity"]["chat_type"].as_str(), Some("forum"));
    assert_eq!(forum["identity"]["thread_id"].as_str(), Some("777"));
    assert_eq!(forum["identity"]["topic_signal"].as_bool(), Some(true));
    assert_eq!(forum["identity"]["reply_anchor"].as_str(), Some(""));

    let reply = verdict_of(find_case(&doc, "identity_group_reply_no_thread"));
    assert_eq!(reply["identity"]["thread_id"].as_str(), Some(""));
    assert_eq!(
        reply["identity"]["reply_to_message_id"].as_str(),
        Some("55")
    );
    assert_eq!(reply["identity"]["reply_anchor"].as_str(), Some("55"));

    let dm_topic = verdict_of(find_case(&doc, "identity_dm_topic_thread"));
    assert_eq!(dm_topic["identity"]["thread_id"].as_str(), Some("9"));
    assert_eq!(dm_topic["identity"]["reply_anchor"].as_str(), Some("55"));

    let username = verdict_of(find_case(&doc, "identity_username_chat_id"));
    assert_eq!(
        username["identity"]["chat_id"].as_str(),
        Some("@my_channel")
    );
    assert_eq!(
        username["identity"]["chat_id_kind"].as_str(),
        Some("username")
    );

    assert_eq!(
        verdict_of(find_case(&doc, "identity_synthetic_no_anchor"))["identity"]["reply_anchor"]
            .as_str(),
        Some("")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "identity_invalid_reply_anchor"))["identity"]["reply_to_message_id"]
            .as_str(),
        Some("")
    );
}

#[test]
fn media_size_and_dedupe_receipts_are_bounded() {
    let doc = fixture();
    for name in [
        "media_photo_ok",
        "media_document_ok",
        "media_voice_kind",
        "media_self_hosted_large",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["media"]["eligible"].as_bool(), Some(true), "{name}");
    }
    for name in ["media_oversized", "media_zero_size", "media_missing_file"] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["media"]["eligible"].as_bool(),
            Some(false),
            "{name}"
        );
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
    }
    // No media attachment is not an ineligible attachment; it is a plain text turn.
    assert_eq!(
        verdict_of(find_case(&doc, "media_none"))["decision"].as_str(),
        Some("accept")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_oversized"))["media"]["reason"].as_str(),
        Some("oversized")
    );

    assert_eq!(
        verdict_of(find_case(&doc, "dedup_seen"))["dedup"]["duplicate"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_seen"))["reason"].as_str(),
        Some("duplicate")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_receipt_recorded"))["dedup"]["receipt"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_failed_no_receipt"))["dedup"]["receipt"].as_bool(),
        Some(false)
    );
    let expired = verdict_of(find_case(&doc, "dedup_expired"));
    assert_eq!(expired["dedup"]["duplicate"].as_bool(), Some(false));
    assert_eq!(expired["dedup"]["retained"], serde_json::json!(["bot1:1"]));
    let eviction = verdict_of(find_case(&doc, "dedup_eviction"));
    assert_eq!(
        eviction["dedup"]["evicted"],
        serde_json::json!(["bot1:old"])
    );
    assert_eq!(
        eviction["dedup"]["retained"],
        serde_json::json!(["bot1:mid", "bot1:new"])
    );
}

#[test]
fn outbound_target_and_parse_mode_selection() {
    let doc = fixture();
    let numeric = verdict_of(find_case(&doc, "outbound_numeric_target"));
    assert_eq!(numeric["outbound"]["chat_id"].as_str(), Some("12345"));
    assert_eq!(
        numeric["outbound"]["chat_id_kind"].as_str(),
        Some("numeric")
    );
    assert_eq!(
        numeric["outbound"]["parse_mode"].as_str(),
        Some("MarkdownV2")
    );
    assert_eq!(
        numeric["outbound"]["disable_notification"].as_bool(),
        Some(true)
    );

    let topic = verdict_of(find_case(&doc, "outbound_topic_target"));
    assert_eq!(topic["outbound"]["chat_id"].as_str(), Some("-100123"));
    assert_eq!(topic["outbound"]["thread_id"].as_str(), Some("777"));

    let named = verdict_of(find_case(&doc, "outbound_named_dm_topic"));
    assert_eq!(
        named["outbound"]["chat_id_kind"].as_str(),
        Some("named_dm_topic")
    );
    assert_eq!(named["outbound"]["thread_id"].as_str(), Some("general"));

    let username = verdict_of(find_case(&doc, "outbound_username_target"));
    assert_eq!(
        username["outbound"]["chat_id"].as_str(),
        Some("@my_channel")
    );
    assert_eq!(
        username["outbound"]["chat_id_kind"].as_str(),
        Some("username")
    );

    let fallback = verdict_of(find_case(&doc, "outbound_parse_fallback"));
    assert_eq!(fallback["outbound"]["parse_mode"].as_str(), Some(""));
    assert_eq!(
        fallback["outbound"]["parse_reason"].as_str(),
        Some("markdown_parse_fallback")
    );
    let html = verdict_of(find_case(&doc, "outbound_parse_html"));
    assert_eq!(html["outbound"]["parse_mode"].as_str(), Some("HTML"));
    assert_eq!(
        html["outbound"]["parse_reason"].as_str(),
        Some("html_template")
    );
    let plain = verdict_of(find_case(&doc, "outbound_plain"));
    assert_eq!(plain["outbound"]["parse_reason"].as_str(), Some("plain"));

    assert_eq!(
        verdict_of(find_case(&doc, "outbound_reply_off"))["outbound"]["reply_to_message_id"]
            .as_str(),
        Some("")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_reply_first_later_chunk"))["outbound"]["reply_to_message_id"]
            .as_str(),
        Some("")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_reply_all"))["outbound"]["reply_to_message_id"]
            .as_str(),
        Some("101")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_approval_prompt"))["outbound"]["disable_notification"]
            .as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_notify_important"))["outbound"]["disable_notification"]
            .as_bool(),
        Some(false)
    );
}
