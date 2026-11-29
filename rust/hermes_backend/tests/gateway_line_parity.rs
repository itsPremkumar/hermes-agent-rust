// LINE adapter — parity for the pure decision core.
//
// Replays `migration/fixtures/gateway_line.json` (generated from the pinned Python by
// `gen_gateway_line_fixtures.py`). No aiohttp SDK, HMAC computation, token, secret, network,
// clock, filesystem walk or process state: every input is an injected fact and every result is a
// plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_line::{
    AV_CAP, BODY_CAP, BUBBLE_CHARS, DEDUP_CAP, IMAGE_CAP, LIFECYCLE_EVENTS, LineFacts,
    MAX_MESSAGES, MEDIA_TOKEN_TTL_S, REFUSAL_REASONS, REPLY_TOKEN_TTL_S, SAFE_CHARS, SCHEMA,
    SLOW_THRESHOLD_S, WEBHOOK_PORT, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_line.json");
    let text = fs::read_to_string(&path).expect("gateway line fixture exists");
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
    let facts = LineFacts::from_value(&case["input"]);
    serde_json::to_value(decide(&facts)).expect("verdict serializes")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some(SCHEMA));
    assert_eq!(SCHEMA, "hermes-gateway-line-v1");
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
            .starts_with("plugins/platforms/line/adapter.py")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 8);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        12
    );
    assert_eq!(cases(&doc).len(), 99);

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
    assert_eq!(defaults["body_cap"].as_i64(), Some(BODY_CAP));
    assert_eq!(defaults["bubble_chars"].as_i64(), Some(BUBBLE_CHARS));
    assert_eq!(defaults["safe_chars"].as_i64(), Some(SAFE_CHARS));
    assert_eq!(defaults["max_messages"].as_i64(), Some(MAX_MESSAGES));
    assert_eq!(
        defaults["reply_token_ttl_s"].as_i64(),
        Some(REPLY_TOKEN_TTL_S)
    );
    assert_eq!(defaults["image_cap"].as_i64(), Some(IMAGE_CAP));
    assert_eq!(defaults["av_cap"].as_i64(), Some(AV_CAP));
    assert_eq!(
        defaults["media_token_ttl_s"].as_i64(),
        Some(MEDIA_TOKEN_TTL_S)
    );
    assert_eq!(defaults["dedup_cap"].as_i64(), Some(DEDUP_CAP));
    assert_eq!(defaults["webhook_port"].as_i64(), Some(WEBHOOK_PORT));
    assert_eq!(
        defaults["slow_threshold_s"].as_f64(),
        Some(SLOW_THRESHOLD_S)
    );
    assert_eq!(BODY_CAP, 1_048_576);
    assert_eq!(IMAGE_CAP, 10 * 1024 * 1024);
    assert_eq!(AV_CAP, 200 * 1024 * 1024);
    assert_eq!(LIFECYCLE_EVENTS.len(), 4);
    assert_eq!(REFUSAL_REASONS.len(), 17);
}

#[test]
fn signature_gate_reports_status_without_emitting_a_secret() {
    let doc = fixture();
    let ok = verdict_of(find_case(&doc, "sig_ok"));
    assert_eq!(ok["signature"]["verified"].as_bool(), Some(true));
    assert_eq!(ok["signature"]["status"].as_i64(), Some(200));
    assert_eq!(ok["signature"]["reason"].as_str(), Some("ok"));
    assert_eq!(ok["decision"].as_str(), Some("accept"));

    for (name, status) in [
        ("sig_oversized", 413),
        ("sig_missing_signature", 401),
        ("sig_missing_secret", 401),
        ("sig_hmac_mismatch", 401),
        ("sig_bad_json", 400),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["signature"]["status"].as_i64(),
            Some(status),
            "{name}"
        );
        assert_eq!(
            verdict["signature"]["verified"].as_bool(),
            Some(false),
            "{name}"
        );
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
    }

    let at_cap = verdict_of(find_case(&doc, "sig_at_cap"));
    assert_eq!(at_cap["signature"]["status"].as_i64(), Some(200));
}

#[test]
fn event_routing_covers_message_postback_lifecycle_and_ignored() {
    let doc = fixture();
    let message = verdict_of(find_case(&doc, "route_message"));
    assert_eq!(message["routing"]["kind"].as_str(), Some("message"));
    assert_eq!(message["routing"]["message_type"].as_str(), Some("TEXT"));

    let postback = verdict_of(find_case(&doc, "route_postback"));
    assert_eq!(
        postback["routing"]["event_class"].as_str(),
        Some("postback")
    );
    assert_eq!(
        postback["routing"]["message_type"].as_str(),
        Some("command")
    );

    for name in [
        "route_follow",
        "route_unfollow",
        "route_group_join",
        "route_group_leave",
        "route_room_join",
        "route_room_leave",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["routing"]["kind"].as_str(),
            Some("lifecycle"),
            "{name}"
        );
        assert_eq!(verdict["decision"].as_str(), Some("accept"), "{name}");
        assert_eq!(
            verdict["reason"].as_str(),
            Some("lifecycle_event"),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_beacon_ignored"))["decision"].as_str(),
        Some("ignore")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_unknown_event"))["reason"].as_str(),
        Some("unknown_event")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_duplicate"))["reason"].as_str(),
        Some("duplicate")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_self_echo"))["reason"].as_str(),
        Some("self_echo")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_self_echo_no_bot_id"))["decision"].as_str(),
        Some("accept")
    );
}

#[test]
fn user_group_room_identity_and_three_list_allowlist() {
    let doc = fixture();
    let dm = verdict_of(find_case(&doc, "identity_dm_user"));
    assert_eq!(dm["identity"]["chat_type"].as_str(), Some("dm"));
    assert_eq!(dm["identity"]["chat_id"].as_str(), Some("U1234567890"));
    assert_eq!(dm["identity"]["identity_kind"].as_str(), Some("user"));
    assert!(
        dm["identity"]["loading_eligible"]
            .as_bool()
            .unwrap_or(false)
    );
    assert_eq!(dm["identity"]["thread_id"].as_str(), Some(""));

    let group = verdict_of(find_case(&doc, "identity_group_source"));
    assert_eq!(group["identity"]["chat_type"].as_str(), Some("group"));
    assert_eq!(
        group["identity"]["chat_type_from_prefix"].as_str(),
        Some("group")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_group_allowlist"))["auth"]["grant"].as_str(),
        Some("group_allowlist")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_room_allowlist"))["auth"]["grant"].as_str(),
        Some("room_allowlist")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_allow_all"))["auth"]["grant"].as_str(),
        Some("allow_all")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "auth_wrong_list_denied"))["auth"]["reason"].as_str(),
        Some("authz_denied")
    );
}

#[test]
fn fail_closed_refusals_never_deliver_to_the_wrong_bot() {
    let doc = fixture();
    for name in [
        "auth_unknown_chat",
        "auth_missing_credentials",
        "auth_unbound_secondary",
        "auth_unscoped_multiplex",
        "auth_unserved_route",
        "auth_missing_sender",
        "auth_wrong_bot_delivery",
        "auth_no_delivery_adapter",
        "auth_wrong_list_denied",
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
}

#[test]
fn synthetic_text_media_and_reply_token_paths_are_deterministic() {
    let doc = fixture();
    let sticker = verdict_of(find_case(&doc, "message_sticker_keywords"));
    assert_eq!(
        sticker["message"]["text"].as_str(),
        Some("[sticker: hi, ok]")
    );
    assert_eq!(sticker["message"]["message_type"].as_str(), Some("STICKER"));
    assert_eq!(
        sticker["message"]["mentions_stripped"].as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "message_mentions_passthrough"))["message"]["text"].as_str(),
        Some("@bot hello")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "message_location"))["message"]["text"].as_str(),
        Some("[location: Home 1 Main St]")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "message_image_missing_id"))["message"]["media_reason"].as_str(),
        Some("missing_id")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "message_file_no_client"))["message"]["media_reason"].as_str(),
        Some("no_client")
    );

    assert_eq!(
        verdict_of(find_case(&doc, "outbound_reply_text"))["outbound"]["route"].as_str(),
        Some("reply")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_push_expired_token"))["outbound"]["route"].as_str(),
        Some("push")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_cache_pending"))["outbound"]["route"].as_str(),
        Some("cache")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_interim_bypasses_cache"))["outbound"]["route"]
            .as_str(),
        Some("reply")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_no_target"))["outbound"]["route"].as_str(),
        Some("none")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_chunk_single"))["outbound"]["chunk_count"].as_i64(),
        Some(1)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_chunk_two"))["outbound"]["chunk_count"].as_i64(),
        Some(2)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_chunk_budget"))["outbound"]["chunk_count"].as_i64(),
        Some(5)
    );
}

#[test]
fn dedupe_and_outbound_media_caps_are_bounded() {
    let doc = fixture();
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_seen"))["reason"].as_str(),
        Some("duplicate")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_missing_id"))["dedup"]["reason"].as_str(),
        Some("missing_id")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_no_accept"))["dedup"]["receipt"].as_bool(),
        Some(false)
    );
    let eviction = verdict_of(find_case(&doc, "dedup_eviction"));
    assert_eq!(eviction["dedup"]["evicted"], serde_json::json!(["evt-old"]));
    assert_eq!(
        eviction["dedup"]["retained"],
        serde_json::json!(["evt-mid", "evt-new"])
    );

    assert_eq!(
        verdict_of(find_case(&doc, "outbound_image_ok"))["outbound"]["media_eligible"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_image_oversized"))["outbound"]["media_reason"]
            .as_str(),
        Some("oversized")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_media_no_public_url"))["outbound"]["media_reason"]
            .as_str(),
        Some("no_public_url")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_media_not_https"))["outbound"]["media_reason"]
            .as_str(),
        Some("not_https")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_media_missing_file"))["outbound"]["media_reason"]
            .as_str(),
        Some("missing_file")
    );
}

#[test]
fn postback_is_a_routing_handle_not_a_capability() {
    let doc = fixture();
    let ready = verdict_of(find_case(&doc, "postback_ready_deliver"));
    assert_eq!(ready["postback"]["action_kind"].as_str(), Some("deliver"));
    assert_eq!(ready["postback"]["delivery"].as_str(), Some("reply"));
    assert_eq!(ready["postback"]["entry_settled"].as_bool(), Some(true));

    let fallback = verdict_of(find_case(&doc, "postback_ready_push_fallback"));
    assert_eq!(fallback["postback"]["delivery"].as_str(), Some("push"));
    assert_eq!(
        verdict_of(find_case(&doc, "postback_error_reply_failed"))["postback"]["delivery"].as_str(),
        Some("none")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "postback_delivered_notice"))["postback"]["notice"].as_str(),
        Some("delivered")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "postback_pending_notice"))["postback"]["notice"].as_str(),
        Some("pending")
    );

    let wrong_chat = verdict_of(find_case(&doc, "postback_wrong_chat"));
    assert_eq!(
        wrong_chat["postback"]["action_kind"].as_str(),
        Some("expired")
    );
    assert_eq!(wrong_chat["postback"]["notice"].as_str(), Some("expired"));
    assert_eq!(
        wrong_chat["postback"]["pending_mapping_cleared"].as_bool(),
        Some(true)
    );
    let no_token = verdict_of(find_case(&doc, "postback_no_token"));
    // A postback entry with no reply token is a postback routing outcome, not an
    // ingress refusal: the message itself is still accepted.
    assert_eq!(
        no_token["postback"]["action_kind"].as_str(),
        Some("no_token")
    );
    assert_eq!(no_token["postback"]["delivery"].as_str(), Some("none"));
    assert_eq!(no_token["reason"].as_str(), Some("accepted"));
}
