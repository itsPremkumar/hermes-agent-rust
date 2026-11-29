// SLACK adapter — parity for the pure decision core.
//
// Replays `migration/fixtures/gateway_slack.json` (generated from the pinned Python by
// `gen_gateway_slack_fixtures.py`). No slack-bolt SDK, WebClient, network, clock, env, filesystem
// walk or process state: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_slack::{
    ALLOW_BOTS_VALUES, APPROVAL_CHOICES, CONFIRM_CHOICES, DEFAULT_ALLOW_BOTS, DEFAULT_DEDUP_MAX,
    DEFAULT_DEDUP_TTL_MS, DEFAULT_DOCUMENT_MAX_BYTES, DEFAULT_MARKDOWN_BLOCK_MAX,
    DEFAULT_MAX_BLOCKS, DEFAULT_MAX_MESSAGE_LENGTH, DEFAULT_PROCESSED_TS_MAX,
    DEFAULT_REPLY_IN_THREAD, DEFAULT_REQUIRE_MENTION, DEFAULT_SECTION_MAX, DEFAULT_TABLE_MAX_CHARS,
    DEFAULT_TEXT_INJECT_MAX_BYTES, DEFAULT_THREAD_ROOT_IMAGE_MAX, DEFAULT_UNFURL_BLOCKS_MAX_CHARS,
    PICKER_IDS, SCHEMA, SlackFacts, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_slack.json");
    let text = fs::read_to_string(&path).expect("gateway slack fixture exists");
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
    let facts = SlackFacts::from_value(&case["input"]);
    serde_json::to_value(decide(&facts)).expect("verdict serializes")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some(SCHEMA));
    assert_eq!(SCHEMA, "hermes-gateway-slack-v1");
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
            .starts_with("plugins/platforms/slack/adapter.py")
    );
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .contains("gateway_adapters.rs")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 10);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        14
    );
    assert_eq!(cases(&doc).len(), 130);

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
    assert_eq!(defaults["dedup_max"].as_i64(), Some(DEFAULT_DEDUP_MAX));
    assert_eq!(
        defaults["processed_ts_max"].as_i64(),
        Some(DEFAULT_PROCESSED_TS_MAX)
    );
    assert_eq!(
        defaults["max_message_length"].as_i64(),
        Some(DEFAULT_MAX_MESSAGE_LENGTH)
    );
    assert_eq!(
        defaults["markdown_block_max"].as_i64(),
        Some(DEFAULT_MARKDOWN_BLOCK_MAX)
    );
    assert_eq!(defaults["max_blocks"].as_i64(), Some(DEFAULT_MAX_BLOCKS));
    assert_eq!(defaults["section_max"].as_i64(), Some(DEFAULT_SECTION_MAX));
    assert_eq!(
        defaults["thread_root_image_max"].as_i64(),
        Some(DEFAULT_THREAD_ROOT_IMAGE_MAX)
    );
    assert_eq!(
        defaults["document_max_bytes"].as_i64(),
        Some(DEFAULT_DOCUMENT_MAX_BYTES)
    );
    assert_eq!(
        defaults["text_inject_max_bytes"].as_i64(),
        Some(DEFAULT_TEXT_INJECT_MAX_BYTES)
    );
    assert_eq!(
        defaults["table_max_chars"].as_i64(),
        Some(DEFAULT_TABLE_MAX_CHARS)
    );
    assert_eq!(
        defaults["unfurl_blocks_max_chars"].as_i64(),
        Some(DEFAULT_UNFURL_BLOCKS_MAX_CHARS)
    );
    assert_eq!(defaults["allow_bots"].as_str(), Some(DEFAULT_ALLOW_BOTS));
    assert_eq!(
        defaults["require_mention"].as_bool(),
        Some(DEFAULT_REQUIRE_MENTION)
    );
    assert_eq!(
        defaults["reply_in_thread"].as_bool(),
        Some(DEFAULT_REPLY_IN_THREAD)
    );
    assert_eq!(DEFAULT_DEDUP_TTL_MS, 3_600_000);
    assert_eq!(DEFAULT_DEDUP_MAX, 2000);
    assert_eq!(DEFAULT_MAX_MESSAGE_LENGTH, 39_000);
    assert_eq!(DEFAULT_MARKDOWN_BLOCK_MAX, 11_500);
    assert_eq!(DEFAULT_MAX_BLOCKS, 50);
    assert_eq!(DEFAULT_SECTION_MAX, 3000);
    assert_eq!(DEFAULT_THREAD_ROOT_IMAGE_MAX, 4);
    assert_eq!(DEFAULT_DOCUMENT_MAX_BYTES, 20 * 1024 * 1024);
    assert_eq!(DEFAULT_TABLE_MAX_CHARS, 20_000);
    assert_eq!(ALLOW_BOTS_VALUES.len(), 3);
    assert_eq!(ALLOW_BOTS_VALUES[0], "none");
    assert_eq!(ALLOW_BOTS_VALUES[2], "all");
    assert_eq!(APPROVAL_CHOICES.len(), 4);
    assert_eq!(APPROVAL_CHOICES[0].1, "once");
    assert_eq!(APPROVAL_CHOICES[3].1, "deny");
    assert_eq!(CONFIRM_CHOICES.len(), 3);
    assert_eq!(PICKER_IDS.len(), 4);
    const {
        assert!(DEFAULT_REQUIRE_MENTION);
        assert!(DEFAULT_REPLY_IN_THREAD);
    }
}

#[test]
fn event_routing_and_command_probe_vocabulary() {
    let doc = fixture();
    let message = verdict_of(find_case(&doc, "route_message"));
    assert_eq!(message["decision"].as_str(), Some("accept"));
    assert_eq!(message["routing"]["kind"].as_str(), Some("message"));

    let mention = verdict_of(find_case(&doc, "route_app_mention"));
    assert_eq!(mention["routing"]["kind"].as_str(), Some("message"));
    assert_eq!(
        verdict_of(find_case(&doc, "route_file_shared"))["routing"]["kind"].as_str(),
        Some("file_shared")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_slash"))["routing"]["kind"].as_str(),
        Some("slash")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_interaction"))["routing"]["kind"].as_str(),
        Some("interaction")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_app_home_ignored"))["decision"].as_str(),
        Some("ignore")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_message_duplicate"))["reason"].as_str(),
        Some("duplicate")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_message_foreign_dm"))["reason"].as_str(),
        Some("foreign_dm")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reaction_added_own"))["routing"]["synthetic_text"].as_str(),
        Some("reaction:added:eyes")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reaction_removed_own"))["routing"]["action"].as_str(),
        Some("removed")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reaction_disabled"))["reason"].as_str(),
        Some("reaction_disabled")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "text_bang_known_command"))["text"]["text"].as_str(),
        Some("/compact now")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "text_self_mention_command"))["text"]["command"].as_str(),
        Some("deploy")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "text_block_text_appended"))["text"]["text"].as_str(),
        Some("see this\nquoted detail")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "text_empty_dropped"))["text"]["dropped"].as_bool(),
        Some(true)
    );
}

#[test]
fn slash_parsing_thread_anchor_and_ephemeral_context() {
    let doc = fixture();
    assert_eq!(
        verdict_of(find_case(&doc, "slash_native"))["slash"]["text"].as_str(),
        Some("/deploy prod now")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_legacy_subcommand"))["slash"]["text"].as_str(),
        Some("/compress 2 weeks")
    );
    let freeform = verdict_of(find_case(&doc, "slash_legacy_freeform"));
    assert_eq!(freeform["slash"]["text"].as_str(), Some("what is up"));
    assert_eq!(freeform["slash"]["is_command"].as_bool(), Some(false));
    assert_eq!(
        verdict_of(find_case(&doc, "slash_legacy_empty"))["slash"]["text"].as_str(),
        Some("/help")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_thread_from_message"))["slash"]["thread_id"].as_str(),
        Some("171.000002")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_thread_container_only"))["slash"]["thread_id"].as_str(),
        Some("171.000003")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_thread_message_ts_fallback"))["slash"]["thread_id"]
            .as_str(),
        Some("171.000004")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_ephemeral_context"))["slash"]["ephemeral_context"]
            .as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_controls_running_turn"))["slash"]["lane_reserved"]
            .as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_unauthorized_dm_still_dispatched"))["slash"]["drop_reason"]
            .as_str(),
        Some("")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "slash_dm_allowed_outside_allowlist"))["slash"]["gated"]
            .as_bool(),
        Some(false)
    );
}

#[test]
fn interaction_chain_is_single_resolution() {
    let doc = fixture();
    let once = verdict_of(find_case(&doc, "interaction_approval_once"));
    assert_eq!(once["interaction"]["choice"].as_str(), Some("once"));
    assert_eq!(once["interaction"]["settles_inline"].as_bool(), Some(true));
    assert_eq!(
        verdict_of(find_case(&doc, "interaction_approval_deny"))["interaction"]["choice"].as_str(),
        Some("deny")
    );
    for name in [
        "interaction_approval_unauthorized",
        "interaction_other_requester",
        "interaction_approval_double_click",
        "interaction_unknown_action",
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["decision"].as_str(),
            Some("refuse"),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "interaction_approval_expired"))["interaction"]["expired"]
            .as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "interaction_confirm_cancel"))["interaction"]["choice"].as_str(),
        Some("cancel")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "interaction_clarify_other"))["interaction"]["action"].as_str(),
        Some("await_text")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "interaction_picker_cancel"))["interaction"]["action"].as_str(),
        Some("dismiss")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "interaction_feedback"))["interaction"]["reason"].as_str(),
        Some("feedback")
    );
}

#[test]
fn render_selection_and_media_caps() {
    let doc = fixture();
    for (name, expected) in [
        ("render_plain_mrkdwn", "mrkdwn"),
        ("render_native_markdown", "markdown_blocks"),
        ("render_markdown_blocks_over_cap", "mrkdwn"),
        ("render_rich_blocks", "blocks"),
        ("render_multi_chunk", "mrkdwn"),
        ("render_block_rejection", "mrkdwn"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["render"]["mode"].as_str(),
            Some(expected),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "render_rich_blocks"))["render"]["reason"].as_str(),
        Some("table_blocks")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "render_rich_blocks_over_cap"))["render"]["blocks_count"]
            .as_i64(),
        Some(50)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "render_feedback_appended"))["render"]["feedback"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "render_broadcast_escaped"))["render"]["escape_broadcast"]
            .as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_voice_clip"))["media"]["media_type"].as_str(),
        Some("audio/mp4")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_document_text_inlined"))["media"]["text_inlined"]
            .as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_document_oversized"))["media"]["reason"].as_str(),
        Some("oversized_or_unknown")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "media_unresolved_stub"))["media"]["eligible"].as_bool(),
        Some(false)
    );
    let roots = verdict_of(find_case(&doc, "media_thread_root_cap"));
    assert_eq!(roots["media"]["thread_root_images"].as_i64(), Some(4));
    assert_eq!(roots["media"]["image_cap_exceeded"].as_bool(), Some(true));
}

#[test]
fn reply_identity_and_outbound_target_resolution() {
    let doc = fixture();
    assert_eq!(
        verdict_of(find_case(&doc, "reply_top_level_thread_root"))["reply"]["session_thread_id"]
            .as_str(),
        Some("171.000001")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reply_real_thread_reply"))["reply"]["reply_to_message_id"]
            .as_str(),
        Some("171.000001")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reply_flat_channel"))["reply"]["flat_reply"].as_bool(),
        Some(true)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reply_flat_synthetic_root"))["reply"]["reply_ts"].as_str(),
        Some("")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reply_dm_session_per_thread"))["reply"]["chat_type"].as_str(),
        Some("dm")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "reply_dm_shared_session"))["reply"]["session_thread_id"]
            .as_str(),
        Some("")
    );
    let reaction = verdict_of(find_case(&doc, "reply_reaction_no_thread"));
    assert_eq!(
        reaction["reply"]["session_thread_id"].as_str(),
        Some("171.000001")
    );
    assert_eq!(reaction["reply"]["reply_to_message_id"].as_str(), Some(""));

    for (name, target_kind) in [
        ("outbound_channel", "channel"),
        ("outbound_thread_target", "thread"),
        ("outbound_user_id", "user"),
        ("outbound_mention", "mention"),
        ("outbound_username", "user_name"),
        ("outbound_invalid_target", "invalid"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["outbound"]["target_kind"].as_str(),
            Some(target_kind),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_thread_target"))["outbound"]["thread_ts"].as_str(),
        Some("171.000001")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_slash_ephemeral"))["outbound"]["route"].as_str(),
        Some("ephemeral")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_stream_final"))["outbound"]["route"].as_str(),
        Some("stream_seal")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_empty_noop"))["outbound"]["route"].as_str(),
        Some("empty_noop")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "outbound_channel"))["outbound"]["blocks"].as_bool(),
        Some(true)
    );
}

#[test]
fn fail_closed_refusals_and_no_wrong_bot_delivery() {
    let doc = fixture();
    for name in [
        "authz_unbound_secondary",
        "authz_unserved_route",
        "authz_wrong_bot",
        "authz_no_delivery_adapter",
        "authz_injected_deny",
        "authz_channel_not_allowed",
        "route_message_ignored_channel",
        "slash_unauthorized_channel",
        "interaction_approval_unauthorized",
        "interaction_other_requester",
    ] {
        let verdict = verdict_of(find_case(&doc, name));
        assert_eq!(verdict["decision"].as_str(), Some("refuse"), "{name}");
        assert_eq!(
            verdict["prompt_cache_stable"].as_bool(),
            Some(true),
            "{name}"
        );
    }
    for (name, reason) in [
        ("authz_unbound_secondary", "unbound_secondary"),
        ("authz_unserved_route", "unserved_profile"),
        ("authz_wrong_bot", "wrong_bot"),
        ("authz_injected_deny", "user_denied"),
    ] {
        assert_eq!(
            verdict_of(find_case(&doc, name))["authz"]["reason"].as_str(),
            Some(reason),
            "{name}"
        );
    }
    assert_eq!(
        verdict_of(find_case(&doc, "authz_wrong_bot"))["no_wrong_bot_delivery"].as_bool(),
        Some(false)
    );
    assert_eq!(
        verdict_of(find_case(&doc, "route_message"))["no_wrong_bot_delivery"].as_bool(),
        Some(true)
    );
}

#[test]
fn cache_boundary_and_dedupe_key() {
    let doc = fixture();
    for case in cases(&doc) {
        let facts = SlackFacts::from_value(&case["input"]);
        let verdict = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(verdict["prompt_cache_stable"].as_bool(), Some(true));
    }
    let seen = verdict_of(find_case(&doc, "dedup_seen_in_ttl"));
    assert_eq!(seen["dedup"]["duplicate"].as_bool(), Some(true));
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_no_team"))["dedup"]["key"].as_str(),
        Some("171.000001")
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_changed_event_ts"))["dedup"]["key"].as_str(),
        Some("T1:171.000002")
    );
    let eviction = verdict_of(find_case(&doc, "dedup_cache_eviction"));
    assert_eq!(
        eviction["dedup"]["evicted"],
        serde_json::json!(["T1:171.000001"])
    );
    assert_eq!(
        eviction["dedup"]["retained"],
        serde_json::json!(["T1:171.000005", "T1:171.000009"])
    );
    assert_eq!(
        verdict_of(find_case(&doc, "dedup_missing_ts"))["dedup"]["reason"].as_str(),
        Some("missing_ts")
    );
}
