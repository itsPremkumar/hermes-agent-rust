//! Byte-for-byte replay of the pure VOICE / TTS / TRANSCRIPTION / WAKE-WORD core
//! against the fixture recorded by `migration/gen_gateway_voice_fixtures.py` from
//! the real Python sources (ast-pinned constants + a deterministic mirror).
//!
//! The test reads only the committed fixture. It never touches the filesystem beyond
//! that file, a microphone, a socket, the clock, the environment, a credential, or a
//! synthesis/transcription backend. All credentials are injected booleans.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_voice::{
    FALLBACK_MAX_TEXT_LENGTH, GatewayVoiceFacts, MAX_STT_FILE_BYTES, TtsVerdict, TurnVerdict,
    WakeVerdict, decide, split_text_for_tts, tts_max_text_length, tts_provider, upload_limit,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_voice.json");
    let text = fs::read_to_string(&path).expect("gateway_voice fixture exists");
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

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-voice-v1"));
    assert_eq!(cases(&doc).len(), 72);
    let partial = doc["partial"].as_str().unwrap_or("");
    assert!(partial.contains("no fs/mic/socket/clock/env/credential"));
    assert!(partial.contains("voice_route.rs"));
    assert!(
        doc["source"]
            .as_array()
            .expect("source array")
            .iter()
            .any(|src| src
                .as_str()
                .unwrap_or("")
                .contains("config_defaults_voice.rs"))
    );

    assert_eq!(
        doc["constants"]["default_tts_provider"].as_str(),
        Some("edge")
    );
    assert_eq!(
        doc["constants"]["fallback_max_text_length"].as_u64(),
        Some(FALLBACK_MAX_TEXT_LENGTH as u64)
    );
    assert_eq!(
        doc["constants"]["max_stt_file_bytes"].as_u64(),
        Some(MAX_STT_FILE_BYTES as u64)
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: GatewayVoiceFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn tts_provider_voice_chunk_and_credential_refusals() {
    let doc = fixture();
    let by_id = |id: &str| find_case(&doc, id)["expected"].clone();

    assert_eq!(by_id("tts_default_edge_ready")["tts"]["provider"], "edge");
    assert_eq!(
        by_id("tts_nous_maps_to_openai")["tts"]["provider"],
        "openai"
    );
    assert_eq!(by_id("tts_speed_clamped_low")["tts"]["speed"], json!(0.25));
    assert_eq!(by_id("tts_speed_clamped_high")["tts"]["speed"], json!(4.0));
    assert_eq!(
        by_id("tts_empty_text_refused")["tts"]["verdict"],
        "refused_empty_text"
    );
    assert_eq!(
        by_id("tts_voice_id_invalid_refused")["tts"]["verdict"],
        "refused_invalid_voice_id"
    );
    assert_eq!(
        by_id("tts_voice_id_valid_applied")["tts"]["voice_override_applied"],
        true
    );
    assert_eq!(
        by_id("tts_voice_id_ignored_other_provider")["tts"]["voice_override_applied"],
        false
    );
    assert_eq!(
        by_id("tts_missing_credential_refused")["tts"]["verdict"],
        "refused_missing_credential"
    );
    // The reason names an env var, never a secret value.
    assert_eq!(
        by_id("tts_missing_credential_refused")["tts"]["reason"],
        "ELEVENLABS_API_KEY not set"
    );
    assert_eq!(
        by_id("tts_sdk_absent_lazy_install_ready")["tts"]["verdict"],
        "ready"
    );
    assert_eq!(
        by_id("tts_sdk_absent_no_lazy_refused")["tts"]["verdict"],
        "refused_provider_unavailable"
    );
    assert_eq!(
        by_id("tts_elevenlabs_model_cap")["tts"]["max_text_length"],
        40000
    );
    assert_eq!(
        by_id("tts_named_command_cap")["tts"]["max_text_length"],
        7000
    );
    assert_eq!(
        by_id("tts_fallback_cap_unknown")["tts"]["max_text_length"],
        4000
    );
    assert_eq!(by_id("tts_chunking_sentences")["tts"]["chunk_count"], 3);
    assert_eq!(
        by_id("tts_voice_compatible_native_opus")["tts"]["voice_compatible"],
        true
    );
    assert_eq!(
        by_id("tts_voice_compatible_ffmpeg")["tts"]["voice_compatible"],
        true
    );
}

#[test]
fn stt_format_size_duration_and_provider_gates_fail_closed() {
    let doc = fixture();
    let by_id = |id: &str| find_case(&doc, id)["expected"].clone();

    assert_eq!(
        by_id("stt_default_local_accepted")["stt"]["verdict"],
        "accepted"
    );
    assert_eq!(
        by_id("stt_disabled_refused")["stt"]["verdict"],
        "refused_disabled"
    );
    assert_eq!(
        by_id("stt_explicit_missing_credential_no_fallback")["stt"]["provider"],
        "none"
    );
    assert_eq!(by_id("stt_nous_maps_openai")["stt"]["provider"], "openai");
    assert_eq!(
        by_id("stt_autodetect_cloud_order")["stt"]["provider"],
        "openai"
    );
    for id in [
        "stt_symlink_refused",
        "stt_secret_store_refused",
        "stt_missing_file_refused",
        "stt_unsupported_format_refused",
    ] {
        assert!(
            by_id(id)["stt"]["verdict"]
                .as_str()
                .unwrap_or("")
                .starts_with("refused_"),
            "{id} fails closed"
        );
    }
    assert_eq!(
        by_id("stt_too_large_refused")["stt"]["verdict"],
        "refused_oversized"
    );
    assert_eq!(
        by_id("stt_duration_exceeded")["stt"]["verdict"],
        "refused_duration"
    );
    assert_eq!(
        by_id("stt_mistral_duration_cap")["stt"]["max_seconds"],
        json!(3600.0)
    );
    assert_eq!(
        by_id("stt_unknown_duration_left_to_vendor")["stt"]["verdict"],
        "accepted"
    );
    assert_eq!(
        by_id("stt_unknown_provider_refused")["stt"]["verdict"],
        "refused_unregistered_provider"
    );
}

#[test]
fn turn_routing_chooses_voice_only_when_allowed() {
    let doc = fixture();
    let by_id = |id: &str| find_case(&doc, id)["expected"].clone();

    assert_eq!(
        by_id("turn_chained_text_reply_stays_text")["turn"]["verdict"],
        "text_only"
    );
    assert_eq!(
        by_id("turn_voice_input_auto_tts_all_speaks")["turn"]["verdict"],
        "speak"
    );
    assert_eq!(
        by_id("turn_auto_tts_voice_only_text_input_stays_text")["turn"]["verdict"],
        "text_only"
    );
    assert_eq!(
        by_id("turn_explicit_all_speaks")["turn"]["verdict"],
        "speak"
    );
    assert_eq!(
        by_id("turn_explicit_voice_only_speaks")["turn"]["verdict"],
        "speak"
    );
    assert_eq!(
        by_id("turn_explicit_off_text_only")["turn"]["verdict"],
        "text_only"
    );
    for id in ["turn_a2a_stays_text", "turn_local_platform_stays_text"] {
        assert_eq!(by_id(id)["turn"]["verdict"], "text_only");
    }
    assert_eq!(
        by_id("turn_stop_phrase_ends")["turn"]["verdict"],
        "end_voice"
    );
    assert_eq!(
        by_id("turn_hallucination_ignored")["turn"]["verdict"],
        "ignore"
    );
    assert_eq!(by_id("turn_tts_echo_ignored")["turn"]["verdict"], "ignore");
    assert_eq!(
        by_id("turn_gpt_live_delegated")["turn"]["verdict"],
        "gpt_live_delegated"
    );
    assert_eq!(by_id("turn_gpt_live_delegated")["turn"]["mode"], "gpt_live");
    assert_eq!(
        by_id("turn_tts_tool_dedup_text_only")["turn"]["verdict"],
        "text_only"
    );
}

#[test]
fn wake_activation_honors_sensitivity_confirmation_and_cooldown() {
    let doc = fixture();
    let by_id = |id: &str| find_case(&doc, id)["expected"].clone();

    assert_eq!(by_id("wake_disabled")["wake"]["verdict"], "disabled");
    assert_eq!(
        by_id("wake_surface_mismatch")["wake"]["verdict"],
        "surface_not_eligible"
    );
    assert_eq!(
        by_id("wake_default_ready_listening")["wake"]["verdict"],
        "listening"
    );
    assert_eq!(
        by_id("wake_sensitivity_clamped_high")["wake"]["sensitivity"],
        json!(1.0)
    );
    assert_eq!(
        by_id("wake_confirmation_frames_clamped")["wake"]["confirmation_frames"],
        10
    );
    assert_eq!(
        by_id("wake_fire_after_confirmation")["wake"]["verdict"],
        "fired"
    );
    assert_eq!(
        by_id("wake_fire_after_confirmation")["wake"]["detected"],
        true
    );
    assert_eq!(
        by_id("wake_single_frame_stray_ignored")["wake"]["verdict"],
        "listening"
    );
    assert_eq!(
        by_id("wake_cooldown_ignored")["wake"]["verdict"],
        "cooldown_ignored"
    );
    assert_eq!(
        by_id("wake_streak_reset_by_quiet_frame")["wake"]["verdict"],
        "listening"
    );
    assert_eq!(
        by_id("wake_provider_auto_preference")["wake"]["provider"],
        "sherpa"
    );
    assert_eq!(
        by_id("wake_porcupine_missing_key_refused")["wake"]["verdict"],
        "not_available"
    );
    assert_eq!(
        by_id("wake_stt_not_ready_refused")["wake"]["verdict"],
        "not_available"
    );
    assert_eq!(
        by_id("wake_silent_mic_flagged")["wake"]["verdict"],
        "silent_mic"
    );
    assert_eq!(
        by_id("wake_explicit_provider_pinned")["wake"]["provider"],
        "sherpa"
    );
}

#[test]
fn direct_pure_rule_checks() {
    use hermes_backend::gateway_voice::{
        SttFacts, TtsFacts, TurnFacts, WakeFacts, stt_decision, turn_decision, wake_decision,
    };

    // Provider resolution is table-driven and deterministic.
    assert_eq!(tts_provider("  NOUS "), "openai");
    assert_eq!(tts_provider(""), "edge");
    assert_eq!(tts_max_text_length(&TtsFacts::default()), 5000);
    assert_eq!(
        tts_max_text_length(&TtsFacts {
            configured_provider: "openai".to_string(),
            ..TtsFacts::default()
        }),
        4096
    );

    // Chunking never drops normalized content and hard-slices over-long pieces.
    assert_eq!(
        split_text_for_tts("  one   two  ", 5000),
        vec!["one two".to_string()]
    );
    assert_eq!(
        split_text_for_tts("ABCDEFGHIJKLMNOP", 5),
        vec![
            "ABCDE".to_string(),
            "FGHIJ".to_string(),
            "KLMNO".to_string(),
            "P".to_string(),
        ]
    );

    // STT caps are typed constants, not magic numbers.
    assert_eq!(upload_limit("openai", "whisper-1").1, Some(600.0));
    assert_eq!(upload_limit("openai", "gpt-4o-transcribe").1, Some(450.0));
    assert_eq!(upload_limit("groq", "whisper-large-v3").0, 25 * 1024 * 1024);
    let refused = stt_decision(&SttFacts {
        secret_store_path: true,
        ..SttFacts::default()
    });
    assert_eq!(
        refused.verdict,
        hermes_backend::gateway_voice::SttVerdict::RefusedSecretStore
    );

    // A stop phrase ends the voice turn; gpt-live bypasses the chained loop.
    let stop = turn_decision(&TurnFacts {
        transcript: "Stop!".to_string(),
        ..TurnFacts::default()
    });
    assert_eq!(stop.verdict, TurnVerdict::EndVoice);
    let live = turn_decision(&TurnFacts {
        voice_chat_mode: "gpt_live".to_string(),
        ..TurnFacts::default()
    });
    assert_eq!(live.verdict, TurnVerdict::GptLiveDelegated);

    // Three over-threshold frames fire; one does not; cooldown suppresses the fire.
    let fired = wake_decision(&WakeFacts {
        frame_scores: vec![vec![0.9], vec![0.9], vec![0.9]],
        ..WakeFacts::default()
    });
    assert_eq!(fired.verdict, WakeVerdict::Fired);
    let cooled = wake_decision(&WakeFacts {
        frame_scores: vec![vec![0.9], vec![0.9], vec![0.9]],
        seconds_since_last_fire: 0.1,
        ..WakeFacts::default()
    });
    assert_eq!(cooled.verdict, WakeVerdict::CooldownIgnored);

    // Refusals are fail-closed and still typed.
    let missing = hermes_backend::gateway_voice::tts_decision(&TtsFacts {
        configured_provider: "elevenlabs".to_string(),
        credential_present: false,
        ..TtsFacts::default()
    });
    assert_eq!(missing.verdict, TtsVerdict::RefusedMissingCredential);
    assert!(missing.chunks.is_empty());
}

#[test]
fn no_verdict_field_carries_a_secret_or_audio_carrier() {
    fn keys(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    out.push(key.to_lowercase());
                    keys(child, out);
                }
            }
            Value::Array(items) => {
                for child in items {
                    keys(child, out);
                }
            }
            _ => {}
        }
    }

    let doc = fixture();
    let forbidden = [
        "api_key",
        "token",
        "secret_value",
        "password",
        "audio_bytes",
        "transcript",
        "raw_audio",
        "voice_id_value",
    ];
    for case in cases(&doc) {
        let mut found = Vec::new();
        keys(&case["expected"], &mut found);
        for name in forbidden {
            assert!(
                !found.iter().any(|key| key == name),
                "case {} leaks {name}",
                case["id"]
            );
        }
    }
}
