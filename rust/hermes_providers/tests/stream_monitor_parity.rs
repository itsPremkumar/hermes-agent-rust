//! Byte-equal replay of the recorded stream-monitor fixtures
//! (`migration/fixtures/stream_monitor.json`, written by
//! `gen_stream_monitor_fixtures.py`) for the pure port in
//! `hermes_providers::stream_monitor`.
//!
//! Every case injects literal clock/chunk/config facts and compares the verdict
//! label (plus the mutated state where the Python method had one). The test reads no
//! filesystem or user state beyond the fixture itself and makes no clock/env/network
//! read and no LLM call.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    KillState, LoadNoticeState, MonitorFacts, MonitorVerdict, PromptProgressFacts, WaitPhase,
    claims_liveness, heartbeat, is_stream_stale, note_attempt_kill, poll_local_load_notice,
    prompt_progress_percent, show_prompt_progress, skip_sleep, stale_elapsed_secs,
    wait_notice_should_emit,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/stream_monitor.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_stream_monitor_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

/// Decode a JSON-safe float (`"inf"` / `"-inf"` / `"nan"` sentinels or a number).
fn dec_float(value: &Value) -> f64 {
    match value {
        Value::String(s) => match s.as_str() {
            "inf" => f64::INFINITY,
            "-inf" => f64::NEG_INFINITY,
            "nan" => f64::NAN,
            other => panic!("bad float sentinel: {other}"),
        },
        other => other.as_f64().expect("number"),
    }
}

fn dec_opt_float(value: &Value) -> Option<f64> {
    if value.is_null() {
        None
    } else {
        Some(dec_float(value))
    }
}

fn dec_opt_i64(value: &Value) -> Option<i64> {
    if value.is_null() {
        None
    } else {
        Some(value.as_i64().expect("int"))
    }
}

fn dec_phase(value: &Value) -> Option<WaitPhase> {
    match value.as_str() {
        Some("first_chunk") => Some(WaitPhase::FirstChunk),
        Some("post_chunk") => Some(WaitPhase::PostChunk),
        None => None,
        other => panic!("bad phase: {other:?}"),
    }
}

fn assert_label(got: &MonitorVerdict, case: &Value) {
    assert_eq!(
        got.label(),
        case["expected"].as_str().expect("expected label"),
        "case={case}"
    );
}

#[test]
fn claims_liveness_parity() {
    for case in fixtures()["claims_liveness"].as_array().expect("array") {
        let facts = MonitorFacts {
            last_chunk_secs: dec_float(&case["last_chunk"]),
            liveness_withheld_at_secs: dec_opt_float(&case["liveness_withheld_at"]),
            ..MonitorFacts::new(0.0)
        };
        assert_label(&claims_liveness(&facts), case);
    }
}

#[test]
fn stale_parity() {
    for case in fixtures()["stale"].as_array().expect("array") {
        let facts = MonitorFacts {
            now_secs: dec_float(&case["now"]),
            last_chunk_secs: dec_float(&case["last_chunk"]),
            stale_timeout_secs: dec_opt_float(&case["stale_timeout"]),
            ..MonitorFacts::new(dec_float(&case["now"]))
        };
        let got = is_stream_stale(stale_elapsed_secs(&facts), facts.stale_timeout_secs);
        assert_label(&got, case);
        let elapsed = match got {
            MonitorVerdict::Stale { elapsed_secs } | MonitorVerdict::NotStale { elapsed_secs } => {
                elapsed_secs
            }
            other => panic!("unexpected stale verdict: {other:?}"),
        };
        assert_eq!(elapsed, dec_float(&case["expected_elapsed"]), "case={case}");
    }
}

#[test]
fn show_prompt_progress_parity() {
    for case in fixtures()["show_prompt_progress"]
        .as_array()
        .expect("array")
    {
        let facts = MonitorFacts {
            now_secs: dec_float(&case["now"]),
            last_load_poll_secs: dec_float(&case["last_load_poll"]),
            first_chunk_at_secs: dec_opt_float(&case["first_chunk_at"]),
            prompt_progress: case["progress"].as_object().map(|_| PromptProgressFacts {
                at_secs: dec_float(&case["progress_at"]),
                progress: Some(case["progress"].clone()),
            }),
            ..MonitorFacts::new(dec_float(&case["now"]))
        };
        assert_label(&show_prompt_progress(&facts), case);
    }
}

#[test]
fn poll_local_load_notice_parity() {
    for case in fixtures()["poll_local_load_notice"]
        .as_array()
        .expect("array")
    {
        let facts = MonitorFacts {
            now_secs: dec_float(&case["now"]),
            last_chunk_secs: dec_float(&case["last_chunk"]),
            last_load_poll_secs: dec_float(&case["last_load_poll"]),
            load_notice_shown: case["load_notice_shown"].as_bool().expect("bool"),
            load_notice_misses: case["load_notice_misses"].as_i64().expect("int") as i32,
            load_notice_present: case["load_notice_present"].as_bool().expect("bool"),
            ..MonitorFacts::new(dec_float(&case["now"]))
        };
        let (verdict, state) = poll_local_load_notice(&facts);
        assert_label(&verdict, case);

        let expected = &case["expected_state"];
        let want = LoadNoticeState {
            last_load_poll_secs: dec_float(&expected["last_load_poll"]),
            load_notice_shown: expected["load_notice_shown"].as_bool().expect("bool"),
            load_notice_misses: expected["load_notice_misses"].as_i64().expect("int") as i32,
        };
        assert_eq!(state, want, "case={case}");
    }
}

#[test]
fn skip_sleep_parity() {
    for case in fixtures()["skip_sleep"].as_array().expect("array") {
        let facts = MonitorFacts {
            now_secs: dec_float(&case["now"]),
            last_chunk_secs: dec_float(&case["last_chunk"]),
            last_heartbeat_secs: dec_float(&case["last_heartbeat"]),
            ..MonitorFacts::new(dec_float(&case["now"]))
        };
        let verdict = skip_sleep(&facts, dec_float(&case["slept"]));
        assert_label(&verdict, case);
        match verdict {
            MonitorVerdict::SleepSkipped {
                last_chunk_secs,
                last_heartbeat_secs,
            } => {
                assert_eq!(
                    last_chunk_secs,
                    dec_float(&case["expected_last_chunk"]),
                    "case={case}"
                );
                assert_eq!(
                    last_heartbeat_secs,
                    dec_float(&case["expected_last_heartbeat"]),
                    "case={case}"
                );
            }
            MonitorVerdict::SleepUnchanged => {
                assert_eq!(
                    facts.last_chunk_secs,
                    dec_float(&case["expected_last_chunk"])
                );
                assert_eq!(
                    facts.last_heartbeat_secs,
                    dec_float(&case["expected_last_heartbeat"])
                );
            }
            other => panic!("unexpected sleep verdict: {other:?}"),
        }
    }
}

#[test]
fn note_attempt_kill_parity() {
    for case in fixtures()["note_attempt_kill"].as_array().expect("array") {
        let facts = MonitorFacts {
            attempt: case["attempt"].as_i64().expect("int"),
            released_attempt: case["released_attempt"].as_i64().expect("int"),
            last_killed_attempt: case["last_killed_attempt"].as_i64().expect("int"),
            same_attempt_kills: case["same_attempt_kills"].as_i64().expect("int") as i32,
            worker_present: case["worker_present"].as_bool().expect("bool"),
            last_chunk_secs: dec_float(&case["last_chunk"]),
            liveness_withheld_at_secs: dec_opt_float(&case["liveness_withheld_at"]),
            ..MonitorFacts::new(0.0)
        };
        let (verdict, state) = note_attempt_kill(&facts);
        assert_label(&verdict, case);

        let expected = &case["expected_state"];
        let want = KillState {
            last_killed_attempt: expected["last_killed_attempt"].as_i64().expect("int"),
            same_attempt_kills: expected["same_attempt_kills"].as_i64().expect("int") as i32,
            liveness_withheld_at_secs: dec_opt_float(&expected["liveness_withheld_at"]),
        };
        assert_eq!(state, want, "case={case}");
    }
}

#[test]
fn heartbeat_parity() {
    for case in fixtures()["heartbeat"].as_array().expect("array") {
        let notice = &case["notice"];
        let facts = MonitorFacts {
            last_chunk_secs: dec_float(&case["last_chunk"]),
            stale_timeout_secs: dec_opt_float(&case["stale_timeout"]),
            liveness_withheld_at_secs: dec_opt_float(&case["liveness_withheld_at"]),
            first_chunk_at_secs: dec_opt_float(&case["first_chunk_at"]),
            wait_notice: hermes_providers::WaitNoticeFacts {
                phase: dec_phase(&notice["phase"]),
                watchdog_label: notice["watchdog_label"].as_str().map(str::to_string),
                near_shown: notice["near_shown"].as_bool().expect("bool"),
            },
            ..MonitorFacts::new(0.0)
        };
        let waiting = case["waiting_secs"].as_i64().expect("int");
        let verdict = heartbeat(&facts, waiting);
        assert_label(&verdict, case);

        if let MonitorVerdict::HeartbeatEmit {
            phase,
            watchdog_remaining_secs,
        } = verdict
        {
            assert_eq!(
                phase.as_str(),
                case["expected_phase"].as_str().expect("phase")
            );
            assert_eq!(
                watchdog_remaining_secs,
                dec_opt_float(&case["expected_watchdog_remaining"]),
                "case={case}"
            );

            // The emitted phase/watchdog feed the real should_emit decision.
            let (emit, next) =
                wait_notice_should_emit(&facts.wait_notice, phase, watchdog_remaining_secs);
            assert!(emit, "case={case}");
            assert_eq!(
                next.phase,
                dec_phase(&case["expected_phase"]),
                "case={case}"
            );
            assert_eq!(
                next.watchdog_label.as_deref(),
                case["expected_watchdog_label"].as_str(),
                "case={case}"
            );
            assert_eq!(
                next.near_shown,
                case["expected_near_shown"].as_bool().expect("bool"),
                "case={case}"
            );
        }
    }
}

#[test]
fn prompt_progress_percent_parity() {
    for case in fixtures()["prompt_progress_percent"]
        .as_array()
        .expect("array")
    {
        let got = prompt_progress_percent(&case["progress"]);
        assert_eq!(
            got,
            dec_opt_i64(&case["expected"]).map(|v| v as i32),
            "case={case}"
        );
    }
}

#[test]
fn verdict_vocabulary_matches_python_outcomes() {
    // The non-fixture branches of the vocabulary stay pinned too.
    assert_eq!(
        MonitorVerdict::HeartbeatWithheld.label(),
        "heartbeat_withheld"
    );
    assert_eq!(MonitorVerdict::KeepLoadNotice.label(), "keep_load_notice");
    let withheld = MonitorFacts {
        liveness_withheld_at_secs: Some(50.0),
        last_chunk_secs: 10.0,
        ..MonitorFacts::new(0.0)
    };
    assert_eq!(
        claims_liveness(&withheld),
        MonitorVerdict::WithholdsLiveness
    );
    assert_eq!(heartbeat(&withheld, 90), MonitorVerdict::HeartbeatWithheld);

    // `WaitNoticeState.should_emit` near-deadline latch: a second near notice is suppressed.
    let near = hermes_providers::WaitNoticeFacts {
        phase: Some(WaitPhase::FirstChunk),
        watchdog_label: Some("stream stale".to_string()),
        near_shown: true,
    };
    let (emit, _) = wait_notice_should_emit(&near, WaitPhase::FirstChunk, Some(5.0));
    assert!(!emit);
    assert!(hermes_providers::near_deadline(Some(15.0)));
    assert!(!hermes_providers::near_deadline(None));

    // A missing/zero progress total has no usable percentage.
    assert_eq!(
        prompt_progress_percent(&serde_json::json!({"total": 0, "processed": 6})),
        None
    );
}
