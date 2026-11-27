//! Pure decision core for `session.events.since` (`tui_gateway/event_replay.py:189-212`,
//! `tui_gateway/methods_session.py:2185-2199`).
//!
//! The live ring belongs to the listener; this module owns only the decisions: which recorded
//! event **params** a reconnecting client may receive, whether the ring window lost frames, and
//! how the ring is trimmed. No socket, clock, env, config or store is read here — all facts are
//! injected so the Python mirror in `migration/` can replay the same cases byte-for-byte.
//!
//! Wire result (field order is significant): `{"events":[...], "latest_seq":N,
//! "truncated":bool, "count":N, "epoch":"...", "open_requests":[...]}`.

use serde::Serialize;
use serde_json::Value;

pub const METHOD_EVENTS_SINCE: &str = "session.events.since";
/// Python `_REPLAY_BUFFER_MAX` (`tui_gateway/event_replay.py:30`).
pub const DEFAULT_CAP: usize = 512;

/// Inputs to one replay decision. `events` are the recorded `params` dicts in emission order;
/// a dict without a numeric `seq` cannot be ordered or fenced and is ignored.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ReplayFacts {
    pub events: Vec<Value>,
    pub last_seen: u64,
    /// Ring capacity. 0 means the Python default (`DEFAULT_CAP`).
    pub cap: usize,
    /// Highest seq already evicted from the ring; makes a gap visible to the client.
    pub evicted_through: u64,
    pub epoch: String,
    /// Server→client requests still unanswered; injected because the ring cannot carry them.
    pub open_requests: Vec<Value>,
}

impl ReplayFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            events: raw
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            last_seen: raw
                .get("last_seen")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            cap: raw.get("cap").and_then(Value::as_u64).unwrap_or(0) as usize,
            evicted_through: raw
                .get("evicted_through")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            epoch: raw
                .get("epoch")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            open_requests: raw
                .get("open_requests")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        }
    }
}

/// A replay refusal. The listener maps it to JSON-RPC `-32602`, never an empty success.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplayError {
    BadRequest { detail: String },
}

/// Result of `session.events.since`, in the Python method's key order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReplayVerdict {
    pub events: Vec<Value>,
    pub latest_seq: u64,
    pub truncated: bool,
    pub count: usize,
    pub epoch: String,
    #[serde(rename = "open_requests")]
    pub open_requests: Vec<Value>,
}

pub fn seq_of(frame: &Value) -> Option<u64> {
    frame.get("seq").and_then(Value::as_u64)
}

/// Trim an in-memory ring to its most recent `cap` frames, preserving emission order.
/// Returns the highest seq that was evicted (0 when nothing was dropped); the caller merges it
/// into its watermark so a revisited session stays monotonic within the epoch (#100122).
pub fn retain_ring(events: &mut Vec<Value>, cap: usize) -> u64 {
    let cap = if cap == 0 { DEFAULT_CAP } else { cap };
    if events.len() <= cap {
        return 0;
    }
    let drop = events.len() - cap;
    let evicted = events[..drop].iter().filter_map(seq_of).max().unwrap_or(0);
    events.drain(..drop);
    evicted
}

/// Decide the replay window. Rules mirror `tui_gateway/event_replay.py`:
///   1. keep frames with `seq > last_seen`; a seq may appear only once (first wins);
///   2. order ascending by seq;
///   3. cap to the most recent `cap` frames;
///   4. `truncated` is true only when the client's cursor predates the eviction watermark;
///   5. `latest_seq` is the highest seq in the whole ring, never the window's tail.
pub fn replay(facts: &ReplayFacts) -> Result<ReplayVerdict, ReplayError> {
    let cap = if facts.cap == 0 {
        DEFAULT_CAP
    } else {
        facts.cap
    };
    let mut latest_seq = 0u64;
    let mut selected: Vec<(u64, Value)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    for frame in &facts.events {
        let Some(seq) = seq_of(frame) else { continue };
        latest_seq = latest_seq.max(seq);
        if seq <= facts.last_seen || !seen.insert(seq) {
            continue;
        }
        selected.push((seq, frame.clone()));
    }
    selected.sort_by_key(|(seq, _)| *seq);
    if selected.len() > cap {
        let drop = selected.len() - cap;
        selected.drain(..drop);
    }

    let count = selected.len();
    Ok(ReplayVerdict {
        events: selected.into_iter().map(|(_, frame)| frame).collect(),
        latest_seq,
        truncated: facts.last_seen < facts.evicted_through,
        count,
        epoch: facts.epoch.clone(),
        open_requests: facts.open_requests.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frame(seq: u64, text: &str) -> Value {
        json!({"type": "message.delta", "seq": seq,
               "session_id": "s1", "payload": {"text": text}})
    }

    #[test]
    fn drops_already_seen_and_duplicate_seqs() {
        let facts = ReplayFacts {
            events: vec![
                frame(1, "a"),
                frame(2, "b"),
                frame(2, "b again"),
                frame(3, "c"),
            ],
            last_seen: 1,
            ..ReplayFacts::default()
        };
        let verdict = replay(&facts).expect("replay");
        assert_eq!(verdict.events.len(), 2);
        assert_eq!(verdict.latest_seq, 3);
        assert_eq!(verdict.count, 2);
        assert!(!verdict.truncated);
    }

    #[test]
    fn keeps_the_most_recent_window() {
        let facts = ReplayFacts {
            events: (1..=5).map(|n| frame(n, "x")).collect(),
            cap: 2,
            ..ReplayFacts::default()
        };
        let verdict = replay(&facts).expect("replay");
        assert_eq!(seq_of(&verdict.events[0]), Some(4));
        assert_eq!(seq_of(&verdict.events[1]), Some(5));
        assert_eq!(verdict.latest_seq, 5);
    }

    #[test]
    fn truncation_watermark_is_independent_of_window() {
        let facts = ReplayFacts {
            events: vec![frame(9, "x")],
            last_seen: 3,
            evicted_through: 8,
            ..ReplayFacts::default()
        };
        let verdict = replay(&facts).expect("replay");
        assert!(verdict.truncated);
        assert_eq!(verdict.count, 1);
    }

    #[test]
    fn ring_retain_returns_evicted_watermark() {
        let mut events: Vec<Value> = (1..=7).map(|n| frame(n, "x")).collect();
        assert_eq!(retain_ring(&mut events, 3), 4);
        assert_eq!(events.len(), 3);
        assert_eq!(seq_of(&events[0]), Some(5));
        assert_eq!(seq_of(&events[2]), Some(7));
    }

    #[test]
    fn ignores_frames_without_seq() {
        let facts = ReplayFacts {
            events: vec![json!({"type": "x"}), frame(4, "ok")],
            ..ReplayFacts::default()
        };
        let verdict = replay(&facts).expect("replay");
        assert_eq!(verdict.count, 1);
        assert_eq!(verdict.latest_seq, 4);
    }
}
