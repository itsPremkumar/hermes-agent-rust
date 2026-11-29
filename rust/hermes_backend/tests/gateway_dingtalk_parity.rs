// DINGTALK adapter — parity for the pure decision core.
//
// Replays `migration/fixtures/gateway_dingtalk.json` (generated from the pinned Python by
// `gen_gateway_dingtalk_fixtures.py`). No dingtalk-stream SDK, HMAC, network, clock, env,
// filesystem walk or process state: every input is an injected fact and every result is a
// plain value. The freshness guard is `migration/test_gateway_dingtalk_parity.py`.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_dingtalk::{
    DEFAULT_DEDUP_CACHE_SIZE, DEFAULT_DEDUP_TTL_MS, DEFAULT_MAX_MEDIA_BYTES,
    DEFAULT_REQUIRE_MENTION, DingTalkFacts, MAX_MESSAGE_LENGTH, REPLAY_WINDOW_SECONDS, SCHEMA,
    SESSION_WEBHOOKS_MAX, SIGNATURE_FAMILIES, TRUTHY, WEBHOOK_HOSTS, WEBHOOK_SAFETY_MARGIN_MS,
    decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_dingtalk.json");
    let text = fs::read_to_string(&path).expect("gateway dingtalk fixture exists");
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
    let facts = DingTalkFacts::from_value(&case["input"]);
    serde_json::to_value(decide(&facts)).expect("verdict serializes")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some(SCHEMA));
    assert_eq!(SCHEMA, "hermes-gateway-dingtalk-v1");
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
            .starts_with("plugins/platforms/dingtalk/adapter.py")
    );
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .contains("gateway/platforms/_shared.py")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 8);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        12
    );
    assert_eq!(cases(&doc).len(), 95);

    for case in cases(&doc) {
        let name = case["name"].as_str().expect("case name");
        let actual = verdict_of(case);
        assert_eq!(&actual, &case["expected"], "verdict for {name}");
        // A decision never leaks a credential, raw webhook URL or process path.
        let text = serde_json::to_string(&actual).expect("serializes");
        assert!(!text.contains("https://"), "no webhook URL for {name}");
        assert!(
            !text.contains("access_token\":"),
            "no token value for {name}"
        );
    }
}

#[test]
fn python_defaults_are_pinned() {
    let doc = fixture();
    let defaults = &doc["defaults"];
    assert_eq!(
        defaults["max_message_length"].as_i64(),
        Some(MAX_MESSAGE_LENGTH as i64)
    );
    assert_eq!(
        defaults["session_webhooks_max"].as_i64(),
        Some(SESSION_WEBHOOKS_MAX as i64)
    );
    assert_eq!(
        defaults["dedup_cache_size"].as_i64(),
        Some(DEFAULT_DEDUP_CACHE_SIZE as i64)
    );
    assert_eq!(
        defaults["dedup_ttl_ms"].as_i64(),
        Some(DEFAULT_DEDUP_TTL_MS)
    );
    assert_eq!(
        defaults["replay_window_s"].as_i64(),
        Some(REPLAY_WINDOW_SECONDS)
    );
    assert_eq!(
        defaults["max_media_bytes"].as_i64(),
        Some(DEFAULT_MAX_MEDIA_BYTES)
    );
    assert_eq!(
        defaults["require_mention"].as_bool(),
        Some(DEFAULT_REQUIRE_MENTION)
    );
    assert_eq!(
        defaults["allowlist_suppresses_pairing"].as_bool(),
        Some(true)
    );
    assert_eq!(MAX_MESSAGE_LENGTH, 20_000);
    assert_eq!(SESSION_WEBHOOKS_MAX, 500);
    assert_eq!(DEFAULT_DEDUP_CACHE_SIZE, 1000);
    assert_eq!(DEFAULT_DEDUP_TTL_MS, 300_000);
    assert_eq!(REPLAY_WINDOW_SECONDS, 300);
    assert_eq!(WEBHOOK_SAFETY_MARGIN_MS, 300_000);
    const { assert!(!DEFAULT_REQUIRE_MENTION) };
    assert_eq!(WEBHOOK_HOSTS.len(), 2);
    assert_eq!(WEBHOOK_HOSTS[0], "api.dingtalk.com");
    assert_eq!(WEBHOOK_HOSTS[1], "oapi.dingtalk.com");
    assert_eq!(SIGNATURE_FAMILIES.len(), 5);
    assert_eq!(SIGNATURE_FAMILIES[4], "v2");
    assert_eq!(TRUTHY.len(), 4);
}

#[test]
fn callback_event_routing_is_tagged() {
    let doc = fixture();
    let text_case = verdict_of(find_case(&doc, "route_text"));
    assert_eq!(text_case["decision"].as_str(), Some("accept"));
    assert_eq!(text_case["routing"]["kind"].as_str(), Some("message"));
    assert_eq!(text_case["routing"]["message_type"].as_str(), Some("text"));

    for (name, message_type) in [
        ("route_image", "photo"),
        ("route_voice", "voice"),
        ("route_file", "document"),
        ("route_rich_text", "rich_text"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["routing"]["message_type"].as_str(),
            Some(message_type),
            "{name}"
        );
        assert_eq!(
            verdict["routing"]["kind"].as_str(),
            Some("message"),
            "{name}"
        );
    }

    let callback = verdict_of(find_case(&doc, "route_card_callback"));
    assert_eq!(callback["routing"]["kind"].as_str(), Some("card_callback"));
    assert_eq!(
        callback["routing"]["synthetic_text"].as_str(),
        Some("/card {\"tag\":\"go\"}")
    );
    let settled = verdict_of(find_case(&doc, "route_card_callback_approval_settles"));
    assert_eq!(settled["routing"]["settles_inline"].as_bool(), Some(true));
    for (name, reason) in [
        ("route_card_callback_no_handler", "no_handler"),
        ("route_card_callback_duplicate", "card_duplicate"),
        ("route_bot_command_not_addressed", "not_addressed"),
        ("route_text_malformed", "malformed"),
        ("route_unknown", "unknown_event"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["reason"].as_str(),
            Some(reason),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_system_ignored"))["decision"].as_str(),
        Some("ignore")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_group_chat_type"))["routing"]["synthetic_chat_type"]
            .as_str(),
        Some("group")
    );
}

#[test]
fn signature_verification_never_emits_a_secret() {
    let doc = fixture();
    let verified = verdict_of(find_case(&doc, "signature_v2_verified"));
    assert_eq!(verified["signature"]["verified"].as_bool(), Some(true));
    assert_eq!(verified["signature"]["reason"].as_str(), Some("verified"));
    assert_eq!(verified["decision"].as_str(), Some("accept"));
    for (name, reason) in [
        ("signature_stale_replay", "stale_timestamp"),
        ("signature_missing_timestamp", "missing_timestamp"),
        ("signature_bad_timestamp", "bad_timestamp"),
        ("signature_body_only_v1", "body_only_replayable"),
        ("signature_bad_mac", "bad_signature"),
        ("signature_no_secret", "no_secret"),
        ("signature_missing_header", "missing_signature"),
        ("signature_invalid_pin", "invalid_pin"),
        ("signature_pinned_family_mismatch", "pinned_family_mismatch"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert_eq!(verdict["reason"].as_str(), Some(reason), "{name}");
        assert_eq!(
            verdict["signature"]["no_secret_emitted"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "signature_standard_verified"))["signature"]["family"].as_str(),
        Some("standard")
    );
}

#[test]
fn at_handles_survive_and_commands_are_projected() {
    let doc = fixture();
    for name in [
        "message_plain",
        "message_at_preserved_email",
        "message_rich_text_join",
        "message_command_slash",
        "message_command_at_bot",
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["message"]["at_preserved"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    let email = verdict_of(find_case(&doc, "message_at_preserved_email"));
    assert_eq!(
        email["message"]["text"].as_str(),
        Some("mail alice@example.com and @bot now")
    );
    let command = verdict_of(find_case(&doc, "message_command_at_bot"));
    assert_eq!(command["message"]["command"].as_str(), Some("deploy"));
    assert_eq!(command["message"]["is_command"].as_bool(), Some(true));
    assert_eq!(
        command["message"]["effective_type"].as_str(),
        Some("command")
    );
    let rich = verdict_of(find_case(&doc, "message_rich_text_join"));
    assert_eq!(rich["message"]["text"].as_str(), Some("hello world"));
    assert_eq!(
        verdict_of(find_case(&doc, "message_wakeword_source"))["message"]["mention_source"]
            .as_str(),
        Some("wakeword")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "message_empty_dropped"))["reason"].as_str(),
        Some("empty_message")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "message_media_only_kept"))["message"]["media_count"].as_i64(),
        Some(1)
    );
}

#[test]
fn markdown_and_action_card_shapes_are_byte_exact() {
    let doc = fixture();
    let numbers = verdict_of(find_case(&doc, "shape_numbered_list_blank_line"));
    assert_eq!(
        numbers["shape"]["text"].as_str(),
        Some("intro\n\n1. first\n2. second")
    );
    let first = verdict_of(find_case(&doc, "shape_numbered_line_first"));
    assert_eq!(first["shape"]["text"].as_str(), Some("1. first\n2. second"));
    let fence = verdict_of(find_case(&doc, "shape_fence_dedent"));
    assert_eq!(
        fence["shape"]["text"].as_str(),
        Some("text\n```py\n   code\n```")
    );
    let truncated = verdict_of(find_case(&doc, "shape_truncation"));
    assert_eq!(truncated["shape"]["truncated"].as_bool(), Some(true));
    assert_eq!(
        truncated["shape"]["text"]
            .as_str()
            .expect("text")
            .chars()
            .count(),
        MAX_MESSAGE_LENGTH
    );
    let card = verdict_of(find_case(&doc, "shape_card_ready"));
    assert_eq!(card["shape"]["msg_type"].as_str(), Some("action_card"));
    assert_eq!(card["shape"]["reason"].as_str(), Some("card_ready"));
    assert!(card["shape"]["actions"].as_array().expect("actions").len() == 2);
    assert_eq!(
        verdict_of(find_case(&doc, "shape_card_streaming"))["shape"]["finalized"].as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_standalone_text"))["shape"]["msg_type"].as_str(),
        Some("text")
    );
}

#[test]
fn attachment_eligibility_and_caps_are_fail_closed() {
    let doc = fixture();
    for (name, kind) in [
        ("media_image_inline", "photo"),
        ("media_voice_stt", "voice"),
        ("media_audio_attachment", "audio"),
        ("media_video", "video"),
        ("media_file_document", "document"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["media"]["kind"].as_str(), Some(kind), "{name}");
        assert_eq!(verdict["media"]["eligible"].as_bool(), Some(true), "{name}");
    }
    assert_eq!(
        verdict_of(find_case(&doc, "media_image_inline"))["media"]["upload_type"].as_str(),
        Some("inline_markdown_image")
    );
    for (name, reason) in [
        ("media_too_large", "too_large"),
        ("media_no_resolver", "no_resolver"),
        ("media_no_download_code", "no_media"),
        ("media_local_upload_refused", "local_upload_unsupported"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["media"]["reason"].as_str(),
            Some(reason),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "media_file_document"))["media"]["download_required"].as_bool(),
        Some(false)
    );
}

#[test]
fn dedupe_evicts_oldest_and_keeps_webhook_cache_separate() {
    let doc = fixture();
    let seen = verdict_of(find_case(&doc, "dedup_seen_in_ttl"));
    assert_eq!(seen["dedup"]["duplicate"].as_bool(), Some(true));
    assert_eq!(seen["reason"].as_str(), Some("duplicate"));
    let expired = verdict_of(find_case(&doc, "dedup_expired"));
    assert_eq!(expired["dedup"]["reason"].as_str(), Some("expired"));
    assert_eq!(expired["decision"].as_str(), Some("accept"));
    let eviction = verdict_of(find_case(&doc, "dedup_cache_eviction"));
    assert_eq!(eviction["dedup"]["evicted"], serde_json::json!(["m_old"]));
    assert_eq!(
        eviction["dedup"]["retained"],
        serde_json::json!(["m_mid", "m_new"])
    );
    let webhook = verdict_of(find_case(&doc, "dedup_webhook_eviction"));
    assert_eq!(
        webhook["dedup"]["webhook_evicted"],
        serde_json::json!(["c_old"])
    );
    assert_eq!(
        webhook["dedup"]["webhook_retained"],
        serde_json::json!(["c_mid", "cid1"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_card_callback"))["reason"].as_str(),
        Some("card_duplicate")
    );
}

#[test]
fn authz_chain_refuses_unknown_unbound_and_wrong_bot() {
    let doc = fixture();
    for (name, reason) in [
        ("authz_unbound_secondary", "unbound_secondary"),
        ("authz_unserved_route", "unserved_profile"),
        ("authz_unknown_chat", "unknown_chat"),
        ("authz_wrong_bot", "wrong_bot"),
        ("authz_no_delivery_adapter", "no_delivery_adapter"),
        ("authz_self_echo", "self_echo"),
        ("authz_missing_sender", "missing_sender"),
        ("authz_user_denied", "user_denied"),
        ("authz_group_not_allowlisted", "group_not_allowlisted"),
        ("authz_group_mention_required", "group_not_addressed"),
        ("authz_dm_pairing_denied", "dm_not_paired"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert_eq!(verdict["authz"]["reason"].as_str(), Some(reason), "{name}");
        assert_eq!(
            verdict["prompt_cache_stable"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "authz_wrong_bot"))["no_wrong_bot_delivery"].as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "authz_group_mention_allowed"))["authz"]["trigger"].as_str(),
        Some("mention")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "authz_group_wakeword_allowed"))["authz"]["trigger"].as_str(),
        Some("wakeword")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "authz_dm_allowlist_suppresses_pairing"))["decision"].as_str(),
        Some("accept")
    );
}

#[test]
fn outbound_target_resolution_is_fail_closed() {
    let doc = fixture();
    let session = verdict_of(find_case(&doc, "target_session_webhook"));
    assert_eq!(session["target"]["api"].as_str(), Some("session_webhook"));
    assert_eq!(session["target"]["receive_id"].as_str(), Some("cid1"));
    assert_eq!(
        session["target"]["receive_id_type"].as_str(),
        Some("chat_id")
    );
    let group_card = verdict_of(find_case(&doc, "target_ai_card_group"));
    assert_eq!(group_card["target"]["api"].as_str(), Some("ai_card"));
    assert_eq!(
        group_card["target"]["open_space_id"].as_str(),
        Some("dtv1.card//IM_GROUP.cid_group")
    );
    assert_eq!(
        group_card["target"]["deliver_model"].as_str(),
        Some("im_group_open_deliver_model")
    );
    let robot_card = verdict_of(find_case(&doc, "target_ai_card_robot"));
    assert_eq!(
        robot_card["target"]["open_space_id"].as_str(),
        Some("dtv1.card//IM_ROBOT.staff9")
    );
    for (name, reason) in [
        ("target_no_webhook", "no_session_webhook"),
        ("target_host_denied", "webhook_host_denied"),
        ("target_webhook_expired", "webhook_expired"),
        ("target_no_http_client", "no_http_client"),
        ("target_ai_card_missing_space", "card_missing_space"),
        ("target_ai_card_no_token", "no_access_token"),
        ("target_standalone_missing_webhook", "no_standalone_webhook"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["reason"].as_str(),
            Some(reason),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "target_standalone_webhook"))["target"]["api"].as_str(),
        Some("standalone_webhook")
    );
}
