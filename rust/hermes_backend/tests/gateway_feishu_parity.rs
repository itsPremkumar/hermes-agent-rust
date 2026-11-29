// FEISHU adapter — parity for the pure decision core.
//
// Replays `migration/fixtures/gateway_feishu.json` (generated from the pinned Python by
// `gen_gateway_feishu_fixtures.py`). No lark SDK, network, clock, env, filesystem walk or
// process state: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_feishu::{
    COMMENT_TOOLSETS, DEFAULT_ALLOW_BOTS, DEFAULT_CARD_DEDUP_TTL_MS, DEFAULT_COMMENT_POLICY,
    DEFAULT_DEDUP_CACHE_SIZE, DEFAULT_DEDUP_TTL_MS, DEFAULT_GROUP_POLICY, DEFAULT_REQUIRE_MENTION,
    FeishuFacts, INTERACTIVE_CARD_KINDS, PREFERRED_LOCALE, SCHEMA, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_feishu.json");
    let text = fs::read_to_string(&path).expect("gateway feishu fixture exists");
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
    let facts = FeishuFacts::from_value(&case["input"]);
    serde_json::to_value(decide(&facts)).expect("verdict serializes")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some(SCHEMA));
    assert_eq!(SCHEMA, "hermes-gateway-feishu-v1");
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
            .starts_with("plugins/platforms/feishu/adapter.py")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 8);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        12
    );
    assert_eq!(cases(&doc).len(), 71);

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
    assert_eq!(
        defaults["card_dedup_ttl_ms"].as_i64(),
        Some(DEFAULT_CARD_DEDUP_TTL_MS)
    );
    assert_eq!(
        defaults["dedup_cache_size"].as_i64(),
        Some(DEFAULT_DEDUP_CACHE_SIZE)
    );
    assert_eq!(
        defaults["group_policy"].as_str(),
        Some(DEFAULT_GROUP_POLICY)
    );
    assert_eq!(
        defaults["comment_policy"].as_str(),
        Some(DEFAULT_COMMENT_POLICY)
    );
    assert_eq!(defaults["allow_bots"].as_str(), Some(DEFAULT_ALLOW_BOTS));
    assert_eq!(
        defaults["require_mention"].as_bool(),
        Some(DEFAULT_REQUIRE_MENTION)
    );
    assert_eq!(defaults["locale"].as_str(), Some(PREFERRED_LOCALE));
    assert_eq!(DEFAULT_DEDUP_TTL_MS, 86_400_000);
    assert_eq!(DEFAULT_CARD_DEDUP_TTL_MS, 900_000);
    assert_eq!(DEFAULT_DEDUP_CACHE_SIZE, 2048);
    assert_eq!(DEFAULT_GROUP_POLICY, "allowlist");
    assert_eq!(DEFAULT_COMMENT_POLICY, "pairing");
    assert_eq!(DEFAULT_ALLOW_BOTS, "none");
    const { assert!(DEFAULT_REQUIRE_MENTION) };
    assert_eq!(COMMENT_TOOLSETS.len(), 2);
    assert_eq!(COMMENT_TOOLSETS[0], "feishu_doc");
    assert_eq!(COMMENT_TOOLSETS[1], "feishu_drive");
    assert_eq!(INTERACTIVE_CARD_KINDS.len(), 4);
    assert_eq!(INTERACTIVE_CARD_KINDS[0], "approval");
    assert_eq!(INTERACTIVE_CARD_KINDS[3], "picker");
}

#[test]
fn event_routing_covers_message_reaction_and_chat_member() {
    let doc = fixture();
    let message = verdict_of(find_case(&doc, "route_message"));
    assert_eq!(message["decision"].as_str(), Some("accept"));
    assert_eq!(message["routing"]["kind"].as_str(), Some("message"));

    let reaction = verdict_of(find_case(&doc, "route_reaction_added"));
    assert_eq!(reaction["routing"]["kind"].as_str(), Some("reaction"));
    assert_eq!(
        reaction["routing"]["synthetic_text"].as_str(),
        Some("reaction:added:Typing")
    );
    assert_eq!(
        reaction["routing"]["synthetic_chat_type"].as_str(),
        Some("p2p")
    );

    let group_fallback = verdict_of(find_case(&doc, "route_reaction_removed_group_failclosed"));
    assert_eq!(
        group_fallback["routing"]["synthetic_chat_type"].as_str(),
        Some("group")
    );

    let bot_origin = verdict_of(find_case(&doc, "route_reaction_bot_origin"));
    assert_eq!(
        bot_origin["routing"]["drop_reason"].as_str(),
        Some("bot_origin")
    );

    let card = verdict_of(find_case(&doc, "route_card_synthetic_command"));
    assert_eq!(card["routing"]["message_type"].as_str(), Some("command"));
    assert!(
        card["routing"]["synthetic_text"]
            .as_str()
            .expect("text")
            .starts_with("/card button")
    );

    let settled = verdict_of(find_case(&doc, "route_card_settles_approval"));
    assert_eq!(settled["routing"]["settles_inline"].as_bool(), Some(true));
    assert_eq!(settled["routing"]["synthetic_text"].as_str(), Some(""));

    for name in ["route_chat_member_added", "route_chat_member_removed"] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["routing"]["kind"].as_str(),
            Some("chat_member"),
            "{name}"
        );
        assert_eq!(verdict["decision"].as_str(), Some("accept"), "{name}");
    }
    assert_eq!(
        verdict_of(find_case(&doc, "route_read_recall_ignored"))["decision"].as_str(),
        Some("ignore")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_unknown"))["reason"].as_str(),
        Some("unknown_event")
    );
}

#[test]
fn mention_stripping_and_command_translation_are_byte_exact() {
    let doc = fixture();
    let leading = verdict_of(find_case(&doc, "mentions_self_leading"));
    assert_eq!(leading["mentions"]["text"].as_str(), Some("deploy now"));
    assert_eq!(leading["mentions"]["mentions_bot"].as_bool(), Some(true));

    let trailing = verdict_of(find_case(&doc, "mentions_self_trailing"));
    assert_eq!(trailing["mentions"]["text"].as_str(), Some("deploy now."));

    let embedded = verdict_of(find_case(&doc, "mentions_self_embedded_survives"));
    assert_eq!(
        embedded["mentions"]["text"].as_str(),
        Some("do not @Hermes again")
    );

    let command = verdict_of(find_case(&doc, "mentions_command_after_strip"));
    // The leading self mention is stripped, then the slash token translates to a COMMAND.
    assert_eq!(command["mentions"]["is_command"].as_bool(), Some(true));
    assert_eq!(command["mentions"]["command"].as_str(), Some("deploy"));
    assert_eq!(
        command["mentions"]["effective_type"].as_str(),
        Some("command")
    );

    let dropped = verdict_of(find_case(&doc, "mentions_pure_self_dropped"));
    assert_eq!(dropped["mentions"]["dropped"].as_bool(), Some(true));
    assert_eq!(dropped["decision"].as_str(), Some("refuse"));
    assert_eq!(dropped["reason"].as_str(), Some("empty_message"));

    let wrong_bot = verdict_of(find_case(&doc, "mentions_wrong_bot_not_self"));
    assert_eq!(wrong_bot["mentions"]["mentions_bot"].as_bool(), Some(false));
    assert_eq!(wrong_bot["mentions"]["text"].as_str(), Some("@Hermes ping"));
}

#[test]
fn shape_selection_is_text_post_or_interactive() {
    let doc = fixture();
    for (name, expected) in [
        ("shape_plain_text", "text"),
        ("shape_markdown_post", "post"),
        ("shape_prefer_post_wins", "post"),
        ("shape_interactive_approval", "interactive"),
        ("shape_interactive_picker", "interactive"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["shape"]["msg_type"].as_str(),
            Some(expected),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "shape_prefer_post_wins"))["shape"]["reason"].as_str(),
        Some("prefer_post")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "shape_markdown_post"))["shape"]["locale"].as_str(),
        Some("zh_cn")
    );
}

#[test]
fn document_drive_tool_gate_is_fail_closed() {
    let doc = fixture();
    let allowed = verdict_of(find_case(&doc, "doc_gate_pairing_approved"));
    assert_eq!(allowed["doc_gate"]["allowed"].as_bool(), Some(true));
    assert_eq!(
        allowed["doc_gate"]["toolsets"],
        serde_json::json!(["feishu_doc", "feishu_drive"])
    );

    for name in [
        "doc_gate_allowlist_denied",
        "doc_gate_disabled",
        "doc_gate_unbound_secondary",
        "doc_gate_no_client",
        "doc_gate_bad_notice",
        "doc_gate_self_author",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["doc_gate"]["allowed"].as_bool(),
            Some(false),
            "{name}"
        );
        assert_eq!(
            verdict["doc_gate"]["toolsets"],
            serde_json::json!([]),
            "{name}"
        );
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
    }
    let wiki = verdict_of(find_case(&doc, "doc_gate_wiki_recheck"));
    assert_eq!(
        wiki["doc_gate"]["match_source"].as_str(),
        Some("exact:wiki:wiki1")
    );
    assert_eq!(wiki["doc_gate"]["wiki_recheck"].as_bool(), Some(false));
    let pending = verdict_of(find_case(&doc, "doc_gate_wiki_recheck_pending"));
    assert_eq!(
        pending["doc_gate"]["match_source"].as_str(),
        Some("wildcard")
    );
    assert_eq!(pending["doc_gate"]["wiki_recheck"].as_bool(), Some(true));
}

#[test]
fn reply_root_and_thread_identity_are_distinct() {
    let doc = fixture();
    let topic = verdict_of(find_case(&doc, "reply_topic_thread_anchor"));
    assert_eq!(
        topic["reply"]["session_thread_id"].as_str(),
        Some("om_thread")
    );
    assert_eq!(
        topic["reply"]["reply_to_message_id"].as_str(),
        Some("om_parent")
    );
    assert_eq!(topic["reply"]["reply_anchor"].as_str(), Some("om_parent"));
    assert_eq!(topic["reply"]["reply_in_thread"].as_bool(), Some(true));
    // A thread anchor changes the receive id / session thread, not the send API: still "create".
    assert_eq!(topic["reply"]["api"].as_str(), Some("create"));

    let quote = verdict_of(find_case(&doc, "reply_quote_root_not_topic"));
    assert_eq!(quote["reply"]["session_thread_id"].as_str(), Some(""));
    assert_eq!(quote["reply"]["reply_anchor"].as_str(), Some("om1"));
    assert_eq!(quote["reply"]["reply_in_thread"].as_bool(), Some(false));

    let synthetic = verdict_of(find_case(&doc, "reply_synthetic_no_anchor"));
    assert_eq!(synthetic["reply"]["reply_anchor"].as_str(), Some(""));

    let metadata = verdict_of(find_case(&doc, "reply_metadata_thread_create"));
    assert_eq!(
        metadata["reply"]["receive_id_type"].as_str(),
        Some("thread_id")
    );
    assert_eq!(metadata["reply"]["api"].as_str(), Some("create"));

    assert_eq!(
        verdict_of(find_case(&doc, "reply_user_id_chat"))["reply"]["receive_id_type"].as_str(),
        Some("user_id")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reply_open_id_chat"))["reply"]["receive_id_type"].as_str(),
        Some("open_id")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reply_error_fallback"))["reply"]["fallback_to_create"]
            .as_bool(),
        Some(true)
    );
}

#[test]
fn media_upload_eligibility_and_dedupe_keys() {
    let doc = fixture();
    for (name, expected) in [
        ("media_opus_voice", "opus"),
        ("media_opus_downgrade", "stream"),
        ("media_no_transcode", "stream"),
        ("media_video", "mp4"),
        ("media_document", "doc"),
        ("media_unknown_file", "stream"),
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(
            verdict["media"]["upload_type"].as_str(),
            Some(expected),
            "{name}"
        );
        assert_eq!(verdict["media"]["eligible"].as_bool(), Some(true), "{name}");
    }
    assert_eq!(
        verdict_of(find_case(&doc, "media_opus_downgrade"))["media"]["reason"].as_str(),
        Some("audio_downgrade")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_not_connected"))["media"]["eligible"].as_bool(),
        Some(false)
    );

    let seen = verdict_of(find_case(&doc, "dedup_seen_in_ttl"));
    assert_eq!(seen["dedup"]["duplicate"].as_bool(), Some(true));
    assert_eq!(seen["dedup"]["reason"].as_str(), Some("seen_in_ttl"));
    let expired = verdict_of(find_case(&doc, "dedup_expired"));
    assert_eq!(expired["dedup"]["duplicate"].as_bool(), Some(false));
    assert_eq!(expired["dedup"]["reason"].as_str(), Some("expired"));
    let eviction = verdict_of(find_case(&doc, "dedup_cache_eviction"));
    assert_eq!(eviction["dedup"]["evicted"], serde_json::json!(["om_old"]));
    assert_eq!(
        eviction["dedup"]["retained"],
        serde_json::json!(["om_mid", "om_new"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_card_token"))["dedup"]["card_duplicate"].as_bool(),
        Some(true)
    );
}

#[test]
fn profile_refusals_are_fail_closed_with_no_wrong_bot_delivery() {
    let doc = fixture();
    for name in [
        "profile_unbound_secondary",
        "profile_unserved_route",
        "profile_unknown_chat",
        "profile_wrong_bot_delivery",
        "profile_no_delivery_adapter",
        "profile_self_echo",
        "profile_bots_disabled",
        "profile_group_allowlist_denied",
        "profile_dm_pairing_denied",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert_eq!(
            verdict["prompt_cache_stable"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "profile_wrong_bot_delivery"))["profile"]["reason"].as_str(),
        Some("wrong_bot")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "profile_wrong_bot_delivery"))["no_wrong_bot_delivery"]
            .as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "profile_dm_allowed"))["no_wrong_bot_delivery"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "profile_group_open_allowed"))["decision"].as_str(),
        Some("accept")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "profile_chat_rule_override"))["profile"]["effective_require_mention"]
            .as_bool(),
        Some(false)
    );
}
