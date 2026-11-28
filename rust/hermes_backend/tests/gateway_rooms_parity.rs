//! F10 gateway-rooms — parity for the pure hosted-room + subagent-snapshot decisions.
//!
//! Replays `migration/fixtures/gateway_rooms.json` (generated from the real
//! Python/TypeScript by `migration/gen_gateway_rooms_fixtures.py`). Nothing here
//! reads the environment, the filesystem, a transcript, a database or a socket:
//! every input is an injected fact. The module under test
//! `hermes_backend::gateway_rooms` is deliberately pure.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_rooms::{
    BotChatAction, ControlReject, GatewayRoomsFacts, SUBAGENT_TAIL_BYTES, decide, python_defaults,
    resolve_mentions,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_rooms.json");
    let text = fs::read_to_string(&path).expect("gateway_rooms fixture exists");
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

fn facts_from(case: &Value) -> GatewayRoomsFacts {
    serde_json::from_value(case["facts"].clone()).expect("injected facts deserialize")
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 64);
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-rooms-v1"));
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or_default()
            .contains("no fs/env/clock/socket")
    );
    assert!(
        doc["source"]
            .as_str()
            .unwrap_or_default()
            .contains("hosted_room_router")
    );
    assert_eq!(
        all.iter()
            .filter(|case| case["id"].as_str().is_some())
            .count(),
        all.len()
    );
    let mut ids: Vec<&str> = all
        .iter()
        .map(|case| case["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "case ids are unique");

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);
        let verdict = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(verdict, case["expected"], "verdict for {id}");
        // Pure: a second pass over identical facts is byte-identical.
        assert_eq!(
            serde_json::to_value(decide(&facts)).expect("verdict serializes"),
            verdict,
            "decision is pure for {id}"
        );
    }
}

#[test]
fn python_defaults_match_the_recorded_constants() {
    let doc = fixture();
    let recorded = serde_json::to_value(python_defaults()).expect("defaults serialize");
    assert_eq!(recorded, doc["constants"]);
    assert_eq!(SUBAGENT_TAIL_BYTES, 16 * 1024);
}

#[test]
fn room_routing_is_deterministic_and_mention_driven() {
    let doc = fixture();
    let everyone = decide(&facts_from(find_case(&doc, "room_everyone_unaddressed")));
    assert_eq!(everyone.room.action.as_str(), "everyone");
    assert_eq!(everyone.room.responders, vec!["m-ada", "m-lin", "m-kai"]);

    let mentioned = decide(&facts_from(find_case(&doc, "room_mention_single")));
    assert_eq!(mentioned.room.action.as_str(), "mentioned");
    assert_eq!(mentioned.room.responders, vec!["m-lin"]);

    let notice = decide(&facts_from(find_case(&doc, "room_scheduled_notice_none")));
    assert_eq!(notice.room.action.as_str(), "none");
    assert!(notice.room.responders.is_empty());

    let pending = decide(&facts_from(find_case(&doc, "room_auto_pending")));
    assert_eq!(pending.room.action.as_str(), "route_pending");
    assert!(pending.room.responders.is_empty());

    // A real reply inside a thread bypasses lead routing regardless of routing mode.
    let thread = decide(&facts_from(find_case(
        &doc,
        "room_thread_reply_bypasses_lead",
    )));
    assert_eq!(thread.room.action.as_str(), "everyone");
    assert!(thread.room.bypassed_routing);

    // `resolve_mentions` is a pure roster-order projection, with @all/@everyone reserved.
    let mut facts = facts_from(find_case(&doc, "room_everyone_unaddressed"));
    facts.room.members.reverse();
    let names: Vec<String> = facts
        .room
        .members
        .iter()
        .map(|m| m.handle.clone())
        .collect();
    let picked = resolve_mentions(&["ping @kai @ada".to_string()], &facts.room.members, false);
    assert_eq!(
        picked,
        vec![
            facts.room.members[0].member_id.clone(),
            facts.room.members[2].member_id.clone()
        ]
    );
    assert_eq!(names.len(), 3);
}

#[test]
fn bot_chat_resolution_is_title_based_and_fails_closed() {
    let doc = fixture();
    let by_title = decide(&facts_from(find_case(&doc, "bot_exact_title_open")));
    assert_eq!(by_title.bot_chat.action.as_str(), "open");
    assert_eq!(by_title.bot_chat.registry_id, "chat-1");
    assert_eq!(by_title.bot_chat.opened_id, "chat-1");

    let tip = decide(&facts_from(find_case(&doc, "bot_compression_tip_open")));
    assert_eq!(tip.bot_chat.opened_id, "tip-9"); // open the tip, registry row stays the identity

    let recency = decide(&facts_from(find_case(&doc, "bot_recency_never_wins")));
    assert_eq!(recency.bot_chat.registry_id, "aaa-canonical");

    let adopt = decide(&facts_from(find_case(
        &doc,
        "bot_title_conflict_adopt_winner",
    )));
    assert_eq!(adopt.bot_chat.action.as_str(), "adopt");
    assert_eq!(adopt.bot_chat.registry_id, "winner-1");

    let background = decide(&facts_from(find_case(
        &doc,
        "bot_background_miss_no_action",
    )));
    assert_eq!(background.bot_chat.action.as_str(), "no_action");

    let mint = decide(&facts_from(find_case(&doc, "bot_no_pointer_mint")));
    assert_eq!(mint.bot_chat.action.as_str(), "mint");

    // Never mint when a registry lookup failed or a pointer still names a live Bot Chat.
    for id in [
        "bot_registry_failure_refused",
        "bot_live_pointer_probe_refused",
        "bot_probe_other_error_refused",
        "bot_title_conflict_unresolved_refused",
    ] {
        let verdict = decide(&facts_from(find_case(&doc, id)));
        assert_eq!(
            verdict.bot_chat.action,
            BotChatAction::Refuse,
            "refuse {id}"
        );
        assert!(verdict.bot_chat.refusal.is_some(), "stable reason for {id}");
        assert!(
            verdict.bot_chat.opened_id.is_empty(),
            "nothing opened for {id}"
        );
    }
}

#[test]
fn subagent_projection_ignores_recency_and_preserves_lineage() {
    let doc = fixture();
    let exact = decide(&facts_from(find_case(&doc, "subagents_exact_owner_only")));
    assert_eq!(exact.subagents.subagents.len(), 1);
    assert!(exact.subagents.delegations.is_empty());

    let lineage = decide(&facts_from(find_case(
        &doc,
        "subagents_lineage_tip_visible",
    )));
    assert_eq!(lineage.subagents.subagents.len(), 1);
    assert_eq!(lineage.subagents.subagents[0].subagent_id, "child-2");

    let sorted = decide(&facts_from(find_case(
        &doc,
        "subagents_recency_ignored_and_sorted",
    )));
    assert_eq!(
        sorted.subagents.subagents.len(),
        2,
        "foreign newest record is hidden"
    );
    assert_eq!(
        sorted
            .subagents
            .subagents
            .iter()
            .map(|row| row.subagent_id.as_str())
            .collect::<Vec<_>>(),
        vec!["child-a", "child-b"],
        "sorted by subagent_id, never by started_at"
    );

    let async_unit = decide(&facts_from(find_case(&doc, "subagents_async_unit_hidden")));
    assert_eq!(async_unit.subagents.subagents.len(), 1);
    assert_eq!(async_unit.subagents.subagents[0].subagent_id, "child-1");
    assert!(async_unit.subagents.delegations.is_empty());

    let last_tool = decide(&facts_from(find_case(
        &doc,
        "subagents_last_tool_and_child_session",
    )));
    assert_eq!(
        last_tool.subagents.subagents[0].last_tool.as_deref(),
        Some("terminal")
    );
    assert_eq!(
        last_tool.subagents.subagents[0].child_session_id.as_deref(),
        Some("child-store-1")
    );
}

#[test]
fn tail_is_live_only_16kib() {
    let doc = fixture();
    let short = decide(&facts_from(find_case(&doc, "tail_available_short")));
    assert!(short.tail.available);
    assert_eq!(short.tail.text, "hello world");
    assert!(!short.tail.truncated);

    let truncated = decide(&facts_from(find_case(&doc, "tail_available_truncated")));
    assert!(truncated.tail.available);
    assert_eq!(truncated.tail.text.chars().count(), SUBAGENT_TAIL_BYTES);
    assert!(truncated.tail.truncated);

    // The 16 KiB boundary itself is not truncated; one byte past is.
    let mut facts = facts_from(find_case(&doc, "tail_available_short"));
    facts.subagents.tail_transcript_bytes = SUBAGENT_TAIL_BYTES;
    assert!(!decide(&facts).tail.truncated);
    facts.subagents.tail_transcript_bytes = SUBAGENT_TAIL_BYTES + 1;
    assert!(decide(&facts).tail.truncated);

    for id in ["tail_finished_unavailable", "tail_foreign_unavailable"] {
        let verdict = decide(&facts_from(find_case(&doc, id)));
        assert!(!verdict.tail.available, "unavailable for {id}");
        assert!(verdict.tail.text.is_empty(), "empty snapshot for {id}");
        assert!(!verdict.tail.truncated);
    }
    let no_authority = decide(&facts_from(find_case(
        &doc,
        "tail_missing_authority_error_4001",
    )));
    assert_eq!(no_authority.tail.error, Some(4001));
}

#[test]
fn steer_and_interrupt_require_exact_authority() {
    let doc = fixture();
    let queued = decide(&facts_from(find_case(&doc, "steer_queued_accepted")));
    assert!(queued.steer.accepted);
    assert_eq!(queued.steer.status, "queued");
    assert!(
        !queued.steer.missed_steer,
        "queued is acceptance, not delivery"
    );

    let missed = decide(&facts_from(find_case(&doc, "steer_missed_steer_flag")));
    assert!(missed.steer.accepted);
    assert_eq!(missed.steer.status, "queued");
    assert!(
        missed.steer.missed_steer,
        "final-boundary race is surfaced, not hidden"
    );

    for (id, reason) in [
        (
            "steer_foreign_generation_rejected",
            ControlReject::ForeignGeneration,
        ),
        (
            "steer_foreign_transport_rejected",
            ControlReject::ForeignTransport,
        ),
        ("steer_retired_rejected", ControlReject::Retired),
        ("steer_empty_text_rejected", ControlReject::EmptyText),
        (
            "steer_missing_authority_rejected",
            ControlReject::NoAuthority,
        ),
    ] {
        let verdict = decide(&facts_from(find_case(&doc, id)));
        assert!(!verdict.steer.accepted, "reject {id}");
        assert_eq!(verdict.steer.reject, Some(reason), "reason for {id}");
    }

    let found = decide(&facts_from(find_case(&doc, "interrupt_exact_owner_found")));
    assert!(found.interrupt.found);
    assert!(!found.interrupt.rejected);
    let subtree = decide(&facts_from(find_case(
        &doc,
        "interrupt_subtree_via_ancestor_found",
    )));
    assert!(
        subtree.interrupt.found,
        "subtree member reached through the exact-owned ancestor"
    );
    let foreign = decide(&facts_from(find_case(
        &doc,
        "interrupt_foreign_transport_rejected",
    )));
    assert!(foreign.interrupt.rejected);
    assert_eq!(
        foreign.interrupt.reject,
        Some(ControlReject::ForeignTransport)
    );
    let missing = decide(&facts_from(find_case(
        &doc,
        "interrupt_missing_authority_rejected",
    )));
    assert_eq!(missing.interrupt.reject, Some(ControlReject::NoAuthority));
    let legacy = decide(&facts_from(find_case(
        &doc,
        "interrupt_legacy_in_process_found",
    )));
    assert!(
        legacy.interrupt.found,
        "direct in-process interrupt keeps its legacy contract"
    );
}

#[test]
fn delivery_targets_fail_closed_with_sorted_codes() {
    let doc = fixture();
    let valid = decide(&facts_from(find_case(&doc, "delivery_local_roster_valid")));
    assert!(valid.delivery.valid);
    assert!(valid.delivery.failures.is_empty());

    let peer = decide(&facts_from(find_case(&doc, "delivery_peer_target_valid")));
    assert!(peer.delivery.valid);
    assert_eq!(peer.delivery.targets[0].kind.as_str(), "peer");

    for id in [
        "delivery_local_unknown_profile_rejected",
        "delivery_peer_bad_digest_rejected",
        "delivery_peer_profile_mismatch_rejected",
        "delivery_duplicate_handles_rejected",
        "delivery_reserved_handle_rejected",
        "delivery_too_few_members_rejected",
        "delivery_remote_member_fields_rejected",
    ] {
        let verdict = decide(&facts_from(find_case(&doc, id)));
        assert!(!verdict.delivery.valid, "reject {id}");
        let failures = &verdict.delivery.failures;
        assert!(!failures.is_empty(), "stable code for {id}");
        assert_eq!(
            failures,
            &{
                let mut sorted = failures.clone();
                sorted.sort();
                sorted
            },
            "sorted for {id}"
        );
    }

    // Route decisions are whole-verdict pure: reordering the injected members only
    // changes roster-ordered projections, never the authority verdicts.
    let mut facts = facts_from(find_case(&doc, "delivery_local_roster_valid"));
    let original_room_action = decide(&facts).room.action;
    facts.delivery.members.reverse();
    let verdict = decide(&facts);
    assert!(verdict.delivery.valid);
    assert_eq!(verdict.delivery.member_ids, vec!["m-kai", "m-lin", "m-ada"]);
    assert_eq!(verdict.room.action, original_room_action); // roster order cannot change routing
}
