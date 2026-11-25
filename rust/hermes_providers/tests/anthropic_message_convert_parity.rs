//! Byte-equal replay of recorded Python Anthropic message-conversion fixtures.
//!
//! Fixture source: `migration/gen_anthropic_message_convert_fixtures.py` records
//! the pinned Python's pure helpers into
//! `migration/fixtures/anthropic_message_convert.json`. The module is imported
//! by path so this suite does not require a crate-root re-export; it does need
//! the reported `pub mod anthropic_message_convert;` wiring in `lib.rs`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::anthropic_message_convert::{
    MsgConvertFacts, evaluate, evict_old_screenshots, image_block_from_openai_url,
    image_source_data, safe_text, screenshot_carrier_indices, text_block_with_citations,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/anthropic_message_convert.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_anthropic_message_convert_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn verdict_parity() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    assert!((15..=25).contains(&cases.len()));
    for case in cases {
        let facts = MsgConvertFacts::from_value(&case["facts"]);
        let actual = serde_json::to_value(evaluate(&facts)).expect("verdict is serializable");
        assert_eq!(actual, case["expected"], "case={case}");
    }
}

#[test]
fn each_helper_parity() {
    let null = Value::Null;
    for case in fixture().as_array().expect("fixture is an array") {
        let facts = MsgConvertFacts::from_value(&case["facts"]);
        let expected = &case["expected"];

        assert_eq!(
            safe_text(facts.text.as_ref()),
            expected["safe_text"].as_str().unwrap_or(""),
            "case={case}"
        );
        assert_eq!(
            text_block_with_citations(
                facts.text.as_ref().unwrap_or(&null),
                facts.citations.as_ref()
            ),
            expected["text_block_with_citations"],
            "case={case}"
        );
        assert_eq!(
            image_source_data(facts.block.as_ref())
                .map(Value::String)
                .unwrap_or_default(),
            expected["image_source_data"],
            "case={case}"
        );
        assert_eq!(
            image_block_from_openai_url(
                &facts.url,
                facts.unsupported_media_type.as_deref(),
                facts.rasterized_png_url.as_deref()
            ),
            expected["image_block"],
            "case={case}"
        );

        let mut messages = facts.messages.clone();
        evict_old_screenshots(&mut messages, facts.retire_count);
        assert_eq!(
            serde_json::to_value(messages).expect("messages are serializable"),
            expected["evicted_messages"],
            "case={case}"
        );
    }
}

#[test]
fn from_value_defaults_match_python_optional_arguments() {
    // Python: _safe_text(None) == "(empty)"; an absent URL is ""; an absent
    // message list is empty; an absent retirement count is 0.
    let facts = MsgConvertFacts::from_value(&json!({}));
    assert!(facts.text.is_none());
    assert!(facts.citations.is_none());
    assert!(facts.block.is_none());
    assert_eq!(facts.url, "");
    assert!(facts.unsupported_media_type.is_none());
    assert!(facts.rasterized_png_url.is_none());
    assert!(facts.messages.is_empty());
    assert_eq!(facts.retire_count, 0);
    let verdict = evaluate(&facts);
    assert_eq!(verdict.safe_text, "(empty)");
    assert_eq!(
        verdict.image_block,
        json!({"type": "image", "source": {"type": "url", "url": ""}})
    );
    assert!(verdict.image_source_data.is_none());
    assert!(verdict.evicted_messages.is_empty());

    // Explicit JSON null behaves like absence for every optional fact.
    let facts = MsgConvertFacts::from_value(
        &json!({"text": null, "citations": null, "block": null, "url": null,
                "unsupported_media_type": null, "rasterized_png_url": null}),
    );
    assert!(facts.text.is_none());
    assert_eq!(facts.url, "");
    assert!(facts.unsupported_media_type.is_none());
    assert_eq!(evaluate(&facts).safe_text, "(empty)");
}

#[test]
fn verdict_serializes_for_consumers() {
    let data = fixture();
    let case = &data[0];
    let verdict = evaluate(&MsgConvertFacts::from_value(&case["facts"]));
    let wire = serde_json::to_value(&verdict).expect("verdict is serializable");
    assert_eq!(wire["safe_text"], "hello");
    assert_eq!(wire["text_block_with_citations"]["type"], "text");
    assert!(wire["image_block"].is_object());
    assert!(wire["evicted_messages"].is_array());
}

#[test]
fn carrier_walk_is_newest_first_and_reserved_images_are_excluded() {
    let data = fixture();
    let case = data
        .as_array()
        .expect("array")
        .iter()
        .find(|c| c["name"] == "evict_one_oldest")
        .expect("case");
    let facts = MsgConvertFacts::from_value(&case["facts"]);
    let carriers = screenshot_carrier_indices(&facts.messages);
    assert_eq!(carriers.len(), 2);
    // Newest-first: the last wire tool-result (message index 4) comes first.
    assert_eq!(carriers[0].0, 4);
    assert_eq!(carriers[1].0, 2);

    // Retiring one removes the oldest carrier's image, never the newest one.
    let mut messages = facts.messages.clone();
    evict_old_screenshots(&mut messages, 1);
    assert_eq!(messages[2]["content"][0]["content"][1]["type"], "text");
    assert_eq!(messages[4]["content"][0]["content"][0]["type"], "image");
    // The reserved top-level image is untouched by the pass.
    assert_eq!(messages[0]["content"][0]["type"], "image");
}

#[test]
fn real_helper_rules_are_pinned() {
    let hello = json!("hello");
    let blank = json!("   ");
    assert_eq!(safe_text(Some(&hello)), "hello");
    assert_eq!(safe_text(Some(&blank)), "(empty)");
    assert_eq!(safe_text(Some(&json!(42))), "42");
    assert_eq!(safe_text(Some(&json!(false))), "False");
    assert_eq!(safe_text(None), "(empty)");

    assert_eq!(
        text_block_with_citations(&hello, Some(&json!(["c"]))),
        json!({"type": "text", "text": "hello", "citations": ["c"]})
    );
    assert_eq!(
        text_block_with_citations(&hello, Some(&json!([]))),
        json!({"type": "text", "text": "hello"})
    );

    let base64 = json!({"type": "image", "source": {"type": "base64", "data": "AAA"}});
    assert_eq!(image_source_data(Some(&base64)).as_deref(), Some("AAA"));
    assert!(image_source_data(None).is_none());

    assert_eq!(
        image_block_from_openai_url("https://x/y.png", None, None),
        json!({"type": "image", "source": {"type": "url", "url": "https://x/y.png"}})
    );
    assert_eq!(
        image_block_from_openai_url("data:image/jpg;base64,BBBB", None, None),
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "BBBB"}})
    );
    assert_eq!(
        image_block_from_openai_url(
            "  data:image/svg+xml;base64,PHN2Zz4=  ",
            Some("image/svg+xml"),
            Some("data:image/png;base64,R0lGOD")
        ),
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "R0lGOD"}})
    );
    assert_eq!(
        image_block_from_openai_url(
            "data:image/svg+xml;base64,PHN2Zz4=",
            Some("image/svg+xml"),
            None
        ),
        json!({"type": "text", "text": "[image omitted: image/svg+xml is not a supported image format]"})
    );
}
