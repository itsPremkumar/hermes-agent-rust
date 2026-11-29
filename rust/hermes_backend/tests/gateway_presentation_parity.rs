// Byte-for-byte replay of the pure presentation / formatting decision core
// against the fixture recorded by `migration/gen_gateway_presentation_fixtures.py`
// from the real Python/TS sources (ast-pinned constants + a deterministic mirror).
//
// The test reads only the committed fixture. It never reads env, config, skin
// files, the clock, a secret or a rendered catalog. Every value is an opaque
// placeholder and no verdict ever carries a raw control sequence.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_presentation::{
    BlockGroup, PresentationFacts, PresentationVerdict, RefusalReason, RenderMode, SkinFacts,
    SpinnerFacts, SpinnerMode, ToolActivityFacts, ToolPhase, TruncKind, TruncateFacts, UrlKind,
    activity_decision, cell_clip, decide, has_erase_to_eol, has_forbidden_control, head_trunc,
    role_decision, sanitize_decision, skin_decision, spinner_decision, tail_trunc,
    truncate_decision, url_kind,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_presentation.json");
    let text = fs::read_to_string(&path).expect("gateway_presentation fixture exists");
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

fn replay(case: &Value) -> PresentationVerdict {
    let id = case["id"].as_str().expect("case id");
    let facts: PresentationFacts = serde_json::from_value(case["facts"].clone())
        .unwrap_or_else(|err| panic!("facts {id}: {err}"));
    decide(&facts)
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-gateway-presentation-v1")
    );
    assert_eq!(cases(&doc).len(), 42);
    assert!(doc["partial"].as_str().unwrap_or("").contains("no env"));
    let sources = doc["source"].as_array().expect("source");
    assert!(
        sources
            .iter()
            .any(|src| { src.as_str().unwrap_or("").contains("agent/display.py") })
    );
    assert!(sources.iter().any(|src| {
        src.as_str()
            .unwrap_or("")
            .contains("tui_gateway/contracts/events.py")
    }));

    let consts = &doc["constants"];
    assert_eq!(consts["ellipsis"].as_str(), Some("..."));
    assert_eq!(consts["cell_ellipsis"].as_str(), Some("…"));
    assert_eq!(consts["tool_prefix"].as_str(), Some("┊"));
    assert_eq!(consts["verb_width"].as_i64(), Some(9));
    assert_eq!(consts["clear_line_min"].as_i64(), Some(40));
    assert_eq!(consts["clear_line_slop"].as_i64(), Some(5));
    assert_eq!(consts["partial_preview_len"].as_i64(), Some(60));
    assert_eq!(consts["status_max_len"].as_i64(), Some(49));
    assert_eq!(consts["error_suffix_max_len"].as_i64(), Some(48));
    assert_eq!(consts["degraded_suffix_max_len"].as_i64(), Some(200));
    assert_eq!(consts["skin_css_max"].as_i64(), Some(32768));
    assert_eq!(consts["search_connector"].as_str(), Some(" for "));
    assert_eq!(consts["default_connector"].as_str(), Some(" "));
    assert_eq!(
        consts["web_protocols"],
        json!(["http:", "https:", "mailto:"])
    );
    assert_eq!(consts["render_modes"], json!(["plain", "markdown", "raw"]));
    let curated = consts["curated_verbs"].as_array().expect("curated");
    assert!(curated.iter().any(|tool| tool == "web_search"));
    assert!(curated.iter().any(|tool| tool == "skills_list"));
    assert_eq!(
        consts["no_preview_tools"],
        json!(["session_search", "skills_list"])
    );
    assert_eq!(
        consts["search_connector_tools"],
        json!(["search_files", "web_search"])
    );
    assert_eq!(
        consts["bridge_generating_tools"],
        json!(["tool_call", "tool_describe", "tool_search"])
    );
    assert_eq!(consts["neutral_failure_tools"], json!(["skill_manage"]));
    assert_eq!(
        consts["block_groups"],
        json!([
            "diff", "event", "intro", "model", "note", "slash", "trail", "user"
        ])
    );
    assert_eq!(consts["role_glyphs"], json!({"system": "·", "tool": "⚡"}));
    assert_eq!(
        consts["branding_keys"],
        json!([
            "agent_name",
            "goodbye",
            "help_header",
            "prompt_symbol",
            "response_label",
            "welcome"
        ])
    );
    let payloads = consts["event_payload_fields"]
        .as_object()
        .expect("payload fields");
    assert_eq!(payloads.len(), 4);
    assert!(
        payloads["MessageDeltaPayload"]
            .as_array()
            .expect("delta payload")
            .contains(&json!("text"))
    );
    assert!(
        payloads["MessageCompletePayload"]
            .as_array()
            .expect("complete payload")
            .contains(&json!("status"))
    );
    assert!(
        payloads["ToolStartPayload"]
            .as_array()
            .expect("start payload")
            .contains(&json!("tool_id"))
    );
    assert!(
        payloads["ToolCompletePayload"]
            .as_array()
            .expect("complete payload")
            .contains(&json!("duration_s"))
    );
    assert_eq!(
        consts["skin_payload_keys"]
            .as_array()
            .expect("skin keys")
            .len(),
        10
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let got = serde_json::to_value(replay(case)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn fail_closed_refusals_are_recorded() {
    let doc = fixture();

    let erase = find_case(&doc, "sanitize_refuse_erase_eol")["expected"]["sanitize"].clone();
    assert_eq!(erase["action"], "refused");
    assert_eq!(erase["reason"], "erase_to_eol");
    assert_eq!(erase["text"], "<refused>");
    assert_eq!(erase["refused"], true);

    let control = find_case(&doc, "sanitize_refuse_control")["expected"]["sanitize"].clone();
    assert_eq!(control["reason"], "forbidden_control");

    let scheme = find_case(&doc, "sanitize_refuse_scheme")["expected"]["sanitize"].clone();
    assert_eq!(scheme["reason"], "unsafe_scheme");
    assert_eq!(scheme["url"], "refused");

    let web = find_case(&doc, "sanitize_web_url_allowed")["expected"]["sanitize"].clone();
    assert_eq!(web["refused"], false);
    assert_eq!(web["url"], "web");

    // A truncated preview keeps its link target even when the visible text is cut.
    let salvage = find_case(&doc, "truncate_url_salvage")["expected"]["truncate"].clone();
    assert_eq!(salvage["truncated"], true);
    assert_eq!(salvage["url"], "https://example/x");

    // A failed skin load projects the empty payload, never a stale palette.
    let skin = find_case(&doc, "skin_failed_load")["expected"]["skin"].clone();
    assert_eq!(skin["projected"], false);
    assert!(skin["colors"].as_array().expect("colors").is_empty());

    // Grouping depends on the predecessor, never on the live chunk's content.
    let grouped =
        find_case(&doc, "activity_group_model_after_note")["expected"]["activity"].clone();
    assert_eq!(grouped["group"], "model");
    assert_eq!(grouped["lead_gap"], true);
    let hidden = find_case(&doc, "activity_group_trail_hidden")["expected"]["activity"].clone();
    assert_eq!(hidden["renders"], false);
    assert_eq!(hidden["lead_gap"], false);
}

#[test]
fn no_verdict_carries_unsafe_control_or_secret() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let wire = serde_json::to_string(&case["expected"]).expect("verdict string");
        let reason = case["expected"]["sanitize"]["reason"]
            .as_str()
            .unwrap_or("");
        if reason != "none" {
            assert_eq!(case["expected"]["sanitize"]["text"], "<refused>");
            assert!(!wire.contains("\\u001b"), "verdict {id} leaked ESC");
            assert!(!wire.contains("\\u0000"), "verdict {id} leaked NUL");
        }
        assert!(
            !wire.contains("javascript:"),
            "verdict {id} leaked an unsafe scheme"
        );
        let detail = case["facts"]["skin"]["custom_css"].as_str().unwrap_or("");
        if case["expected"]["skin"]["css_clipped"] == true && !detail.is_empty() {
            assert_eq!(
                case["expected"]["skin"]["custom_css"]
                    .as_str()
                    .unwrap_or("")
                    .len(),
                32768
            );
        }
    }
    let whitelist = find_case(&doc, "skin_branding_whitelist");
    let wire = serde_json::to_string(&whitelist["expected"]).expect("verdict string");
    assert!(
        !wire.contains("OPAQUE_SECRET"),
        "branding projection leaked a dropped key"
    );
    assert_eq!(whitelist["expected"]["skin"]["dropped_keys"], 1);
}

#[test]
fn spinner_never_emits_erase_to_eol() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let emitted = case["expected"]["spinner"]["emitted"]
            .as_str()
            .unwrap_or("");
        assert!(!emitted.contains('\u{1b}'), "spinner {id} emitted ESC");
        assert!(
            !emitted.contains("\u{1b}[K"),
            "spinner {id} emitted erase-to-EOL"
        );
    }
    let clear = find_case(&doc, "spinner_clear_only")["expected"]["spinner"].clone();
    assert_eq!(clear["pad"], 0);
    assert_eq!(clear["clear_only"], true);
    assert!(
        clear["emitted"]
            .as_str()
            .unwrap_or("")
            .contains(&" ".repeat(40))
    );
    let refused = find_case(&doc, "spinner_refuse_erase")["expected"]["spinner"].clone();
    assert_eq!(refused["refused"], true);
    assert_eq!(refused["animation"], false);
}

#[test]
fn direct_pure_rule_checks() {
    assert_eq!(url_kind(" HTTPS://EXAMPLE/x "), UrlKind::Web);
    assert_eq!(url_kind("mailto:a@example.com"), UrlKind::Web);
    assert_eq!(url_kind("file:///tmp/x"), UrlKind::File);
    assert_eq!(url_kind("javascript:opaque"), UrlKind::Refused);
    assert_eq!(url_kind(""), UrlKind::None);
    assert!(has_erase_to_eol("\u{1b}[2Khidden"));
    assert!(has_forbidden_control("a\u{0}b"));
    assert!(!has_forbidden_control("\u{1b}[1mOPAQUE\u{1b}[0m"));

    let refused = sanitize_decision(&hermes_backend::gateway_presentation::SanitizeFacts {
        text: "opaque\u{1b}[K".to_string(),
        ..Default::default()
    });
    assert_eq!(refused.reason, RefusalReason::EraseToEol);
    assert_eq!(
        refused.action,
        hermes_backend::gateway_presentation::SanitizeAction::Refused
    );

    assert_eq!(tail_trunc("abcdef", 5), "ab...");
    assert_eq!(tail_trunc("abcdef", 2), "..");
    assert_eq!(tail_trunc("abc", 0), "abc");
    assert_eq!(head_trunc("/very/long/path.txt", 8), "...h.txt");
    assert_eq!(cell_clip("abcde", 3), "ab…");
    let cut = truncate_decision(&TruncateFacts {
        kind: TruncKind::Cells,
        text: "你ab".to_string(),
        limit: 3,
        ..TruncateFacts::default()
    });
    assert_eq!(cut.text, "你…");
    assert!(cut.truncated);
    assert_eq!(cut.ellipsis, "…");

    let status = activity_decision(&ToolActivityFacts {
        phase: ToolPhase::Status,
        tool: "web_search".to_string(),
        verb: "Searching the web".to_string(),
        preview: "opaque query".to_string(),
        status_prefix: "is searching the web".to_string(),
        friendly_labels: true,
        prev_group: Some(BlockGroup::User),
        ..ToolActivityFacts::default()
    });
    assert_eq!(status.connector, " for ");
    assert!(status.verb_used);
    assert!(status.phrase.starts_with("is searching the web for "));
    assert!(status.phrase.ends_with('…'));
    assert_eq!(status.group, BlockGroup::Model);
    assert!(!status.lead_gap); // a user row paints its own trailing gap

    let role = role_decision(&hermes_backend::gateway_presentation::RoleFacts {
        role: hermes_backend::gateway_presentation::Role::Tool,
        theme_muted: "OPAQUE".to_string(),
        ..Default::default()
    });
    assert_eq!(role.glyph, "⚡");
    assert_eq!(role.group, BlockGroup::Note);

    let skin = skin_decision(&SkinFacts {
        loaded: true,
        branding: vec![
            ("help_header".to_string(), "OPAQUE".to_string()),
            ("secret".to_string(), "OPAQUE".to_string()),
        ],
        ..SkinFacts::default()
    });
    assert_eq!(skin.dropped_keys, 1);
    assert_eq!(skin.help_header, "OPAQUE");
    assert_eq!(skin.branding.len(), 1);

    let spinner = spinner_decision(&SpinnerFacts {
        mode: SpinnerMode::PatchStdout,
        message: "OPAQUE".to_string(),
        ..SpinnerFacts::default()
    });
    assert_eq!(spinner.emitted, "OPAQUE");
    assert!(!spinner.animation);
    assert!(!spinner.emitted.contains('\u{1b}'));

    let empty = decide(&PresentationFacts::default());
    assert_eq!(empty.sanitize.mode, RenderMode::Plain);
    assert!(!empty.skin.projected);
    assert_eq!(empty.activity.group, BlockGroup::Model);
    assert!(!empty.activity.lead_gap);
}
