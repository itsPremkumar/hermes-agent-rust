// Byte-for-byte replay of the pure localization / message-copy decision core
// against the fixture recorded by `migration/gen_gateway_i18n_fixtures.py` from
// the real Python/TS/YAML sources (ast-pinned constants + a deterministic mirror).
//
// The test reads only the committed fixture. It never reads env, config, locale
// files, the clock, a secret or a rendered catalog. Every value is an opaque
// placeholder and user-facing verdicts never carry raw diagnostic detail.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_i18n::{
    CopyChannel, CopyDisposition, CopyFacts, DetailKind, I18nFacts, I18nVerdict, LanguageFacts,
    LanguageResolution, LanguageSource, LanguageSourceKind, LocaleSurface, MessageFacts,
    PluralCategory, PluralFacts, ValidationVerdict, decide, format_decision, is_language_id,
    language_decision, message_decision, normalize_language_id, plural_decision,
    resolve_language_id, validation_decision,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_i18n.json");
    let text = fs::read_to_string(&path).expect("gateway_i18n fixture exists");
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

fn replay(case: &Value) -> I18nVerdict {
    let id = case["id"].as_str().expect("case id");
    let facts: I18nFacts = serde_json::from_value(case["facts"].clone())
        .unwrap_or_else(|err| panic!("facts {id}: {err}"));
    decide(&facts)
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-i18n-v1"));
    assert_eq!(cases(&doc).len(), 44);
    assert!(doc["partial"].as_str().unwrap_or("").contains("no env"));
    assert!(doc["source"].as_array().expect("source").iter().any(|src| {
        src.as_str()
            .unwrap_or("")
            .contains("apps/shared/src/i18n.ts")
    }));

    let consts = &doc["constants"];
    assert_eq!(consts["default_language"].as_str(), Some("en"));
    assert_eq!(consts["surfaces"], json!(["core", "tui", "desktop"]));
    assert_eq!(
        consts["supported_languages"]
            .as_array()
            .expect("supported")
            .len(),
        17
    );
    assert_eq!(
        consts["language_id_re"].as_str(),
        Some(r"^[a-z]{2,3}(-[a-z0-9]{2,8})*$")
    );
    assert_eq!(consts["rtl_locales"], json!(["ar"]));
    assert_eq!(consts["plural_suffixes"], json!(["_one", "_other"]));
    let aliases = consts["aliases"].as_array().expect("aliases");
    assert!(aliases.len() >= 60);
    assert!(aliases.iter().any(|pair| pair == &json!(["pt-br", "pt"])));
    assert!(
        aliases
            .iter()
            .any(|pair| pair == &json!(["zh-tw", "zh-hant"]))
    );
    let info = consts["bundled_language_info"]
        .as_object()
        .expect("bundled info");
    assert_eq!(info["ar"], json!(["العربية", true]));
    assert_eq!(info["en"], json!(["English", false]));

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let got = serde_json::to_value(replay(case)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn fail_closed_refusals_are_recorded() {
    let doc = fixture();

    // An unknown key never invents text: the bare key is returned and user copy
    // refuses to wrap it in a stable code.
    let miss = find_case(&doc, "message_core_key_miss")["expected"].clone();
    assert_eq!(miss["message"]["status"], "key_miss");
    assert_eq!(miss["message"]["text"], "gateway.unknown.key");
    assert_eq!(miss["copy"]["disposition"], "bare_key");

    // An unknown locale and an invalid id both refuse with no canonical id.
    let unknown = find_case(&doc, "validate_unknown_locale")["expected"].clone();
    assert_eq!(unknown["validation"]["verdict"], "unknown_locale");
    assert!(unknown["validation"]["canonical"].is_null());
    let invalid = find_case(&doc, "validate_invalid_id")["expected"].clone();
    assert_eq!(invalid["validation"]["verdict"], "invalid_id");
    let empty = find_case(&doc, "validate_empty")["expected"].clone();
    assert_eq!(empty["validation"]["verdict"], "empty");

    // A bad explicit candidate does not fall through to env/config: it goes to en.
    let fallback = find_case(&doc, "resolve_invalid_explicit_falls_to_default")["expected"].clone();
    assert_eq!(fallback["language"]["lang"], "en");
    assert_eq!(fallback["language"]["source"], "default");
    assert_eq!(fallback["language"]["resolution"], "fell_back_default");

    // An unclassified cause bucket still gets a stable, generic copy code.
    let bucket = find_case(&doc, "copy_user_unknown_bucket")["expected"].clone();
    assert_eq!(bucket["copy"]["code"], "storage_unavailable");
    assert_eq!(bucket["copy"]["emits_detail"], false);
}

#[test]
fn no_verdict_carries_user_content_or_secret_detail() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let detail_kind = case["facts"]["copy"]["detail_kind"].as_str().unwrap_or("");
        if detail_kind != "secret_like" && detail_kind != "user_content" {
            continue;
        }
        let detail = case["facts"]["copy"]["raw_detail"]
            .as_str()
            .expect("opaque detail");
        let wire = serde_json::to_string(&case["expected"]).expect("verdict string");
        assert!(
            !wire.contains(detail),
            "verdict {id} leaked a raw detail value"
        );
        assert_eq!(case["expected"]["copy"]["emits_detail"], false);
    }
}

#[test]
fn direct_pure_rule_checks() {
    // Normalization + id shape come from i18n_layers, without regex or imports.
    assert_eq!(normalize_language_id(" ZH_TW "), "zh-tw");
    assert!(is_language_id("sr-latn-rs"));
    assert!(!is_language_id("english"));
    assert!(!is_language_id("en_US"));

    let supported = vec!["en", "de", "ja", "pt", "ar", "zh", "zh-hant", "pl"]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<String>>();
    let aliases = vec![
        ("zh-tw".to_string(), "zh-hant".to_string()),
        ("pt-br".to_string(), "pt".to_string()),
    ];
    assert_eq!(
        resolve_language_id("PT_BR", &supported, &aliases),
        (Some("pt".to_string()), LanguageResolution::Alias)
    );
    assert_eq!(
        resolve_language_id("xx", &supported, &aliases),
        (None, LanguageResolution::FellBackDefault)
    );

    // First non-empty candidate wins; an unresolvable one fails closed to en.
    let facts = LanguageFacts {
        explicit: "not a language!".to_string(),
        env: "de".to_string(),
        config: "fr".to_string(),
        supported,
        ..LanguageFacts::default()
    };
    let language = language_decision(&facts);
    assert_eq!(language.lang, "en");
    assert_eq!(language.source, LanguageSource::Default);
    assert_eq!(
        validation_decision("not a language!", &facts).verdict,
        ValidationVerdict::InvalidId
    );

    // Core format failure returns the raw template; TS positional failure is empty.
    let core = message_decision(&MessageFacts {
        key: "gateway.config_read_failed".to_string(),
        template: Some("Could not read: {error}".to_string()),
        ..MessageFacts::default()
    });
    assert_eq!(core.text, "Could not read: {error}");
    let tui = message_decision(&MessageFacts {
        surface: LocaleSurface::Tui,
        key: "agents.active_agents".to_string(),
        template: Some("{0} of {1} tools".to_string()),
        positional: vec!["3".to_string()],
        ..MessageFacts::default()
    });
    assert_eq!(tui.text, "3 of  tools");

    // Exactly one selects the singular key, everything else the plural key.
    let plural = plural_decision(&PluralFacts {
        count: 1,
        one_key: "branch.branched_one".to_string(),
        other_key: "branch.branched_many".to_string(),
    });
    assert_eq!(plural.category, PluralCategory::One);
    assert_eq!(plural.selected_key, "branch.branched_one");

    // Bundled rtl wins over a pack that declares false; surfaces are ordered.
    let flags = format_decision(&hermes_backend::gateway_i18n::FormatFacts {
        lang: "ar".to_string(),
        bundled_endonym: Some("العربية".to_string()),
        bundled_rtl: Some(true),
        pack_rtl: Some(false),
        pack_present: true,
        surfaces: vec![
            "desktop".to_string(),
            "core".to_string(),
            "bogus".to_string(),
        ],
        ..hermes_backend::gateway_i18n::FormatFacts::default()
    });
    assert!(flags.rtl);
    assert_eq!(flags.dir, "rtl");
    assert_eq!(flags.source, LanguageSourceKind::Plugin);
    assert_eq!(flags.surfaces, vec!["core", "desktop"]);

    // Empty facts fail closed and never emit diagnostic detail.
    let empty = decide(&I18nFacts::default());
    assert_eq!(empty.language.lang, "en");
    assert_eq!(empty.validation.verdict, ValidationVerdict::Empty);
    assert_eq!(
        empty.message.status,
        hermes_backend::gateway_i18n::FormatStatus::KeyMiss
    );
    assert_eq!(empty.plural.category, PluralCategory::Other);
    assert_eq!(empty.copy.channel, CopyChannel::UserFacing);
    assert_eq!(empty.copy.disposition, CopyDisposition::BareKey);
    let secret = decide(&I18nFacts {
        copy: CopyFacts {
            channel: CopyChannel::Diagnostic,
            detail_kind: DetailKind::SecretLike,
            raw_detail: "sk-OPAQUE12345".to_string(),
            ..CopyFacts::default()
        },
        ..I18nFacts::default()
    });
    assert_eq!(secret.copy.disposition, CopyDisposition::RefusedSecretLike);
    assert_eq!(secret.copy.emitted, "***");
    assert!(!secret.copy.emitted.contains("sk-OPAQUE12345"));
}
