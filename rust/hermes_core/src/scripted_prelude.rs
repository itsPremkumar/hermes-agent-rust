//! Pure scripted-prelude decisions (F4-Loop).
//!
//! The CPU-bound, no-I/O slice of `agent/turn_scripted_prelude.py` and the two pure helpers it
//! reaches into. A prelude is a caller-owned generator that plays one tool call per step before
//! the turn's first provider call; those rows sit between this turn's user message and the first
//! model call, with roles `user -> assistant(tool_calls) -> tool -> ... -> assistant(model)`.
//! Nothing here runs a generator, a turn, a tool, an LLM, a clock, the environment, the
//! filesystem or the network — every input is an injected fact.
//!
//! # What is ported (with source citations)
//!
//! * [`prelude_call_id`] — literal port of `prelude_call_id`
//!   (`agent/turn_scripted_prelude.py:27-30`). It seeds the call id with the session, a sort-keyed
//!   JSON dump of the args and the step's message index, so a rerun replays the same card at the
//!   same place but a different chat gets a different id (the real test at
//!   `tests/agent/test_turn_scripted_prelude.py:7-11`).
//! * [`deterministic_call_id`] — the callee at `agent/message_sanitization.py:567-570`:
//!   `call_` + the first 12 lower hex digits of `sha256("<fn>:<arguments>:<index>")`. It is a
//!   load-bearing *pure* fallback for provider-omitted ids; nothing random is involved because
//!   these ids feed prompt-cache prefixes.
//! * [`build_tool_call`] — the dict branch of `agent/transports/types.py:90-93`: a dict's
//!   `arguments` are `json.dumps`-serialised and no provider fields are attached (the only branch
//!   the prelude uses). The tool-call row is assembled in `run_scripted_prelude` at `:44-47`.
//! * [`build_prelude_message`] — the inline `NormalizedResponse(content=..., finish_reason=
//!   "tool_calls", tool_calls=[build_tool_call(prelude_call_id(...), name, args, len(messages))])`
//!   construction at `:45-47`, returned as a plain value.
//! * [`tool_result_from_tail`] — the result guard at `:51-52`: only a trailing `tool` row's
//!   `content` is fed back into the generator.
//! * [`should_break_loop`] — `verdict.action != "continue"` at `:49-50`.
//! * [`play_prelude`] / [`PreludeVerdict`] — the entire decision of `play_prelude`
//!   (`:57-63`): the real outcome vocabulary is `"return"`, `"break"` and `"run"`. A `return` or
//!   `break` verdict carries `verdict.result` through; every other path (including no prelude or
//!   a prelude that yielded no steps) is `"run"` with a null result.
//! * [`prompt_shape`] — the role sequence stated in the module docstring (`:9-12`): one user row,
//!   then one `assistant(tool_calls) -> tool` pair per step, then the model's assistant row. No
//!   system-prompt change and no extra user row are part of the contract.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * `run_scripted_prelude` itself is stateful (generator sends, agent/s mutation, hook firing,
//!   real tool rounds) and cannot be a pure helper; only its pure decisions above are ported.
//! * `build_tool_call`'s non-dict `str(arguments)` branch and its `**provider_fields` are unused
//!   by the prelude and are not modelled.
//! * `serde_json::Value` stores objects in a `BTreeMap` (sorted keys, no `preserve_order`
//!   feature), so [`py_json_dumps`] renders objects in sorted-key order. That is exactly Python's
//!   `json.dumps(args, sort_keys=True)` used by [`prelude_call_id`]; for [`build_tool_call`]
//!   (Python's insertion-order `json.dumps`) the fixtures keep arg keys already sorted, where the
//!   two agree. Non-alphabetical insertion order and float repr differences from Python's
//!   shortest-round-trip `repr` are out of scope for the fixtures.
//! * `sha256_hex` is a small self-contained SHA-256 so the core crate gains no dependency; it is
//!   byte-identical to `hashlib.sha256(...).hexdigest()` for valid UTF-8 (Rust strings cannot hold
//!   the lone surrogates that trigger Python's `errors="replace"`).

/// The `finish_reason` every prelude step pins (`turn_scripted_prelude.py:45`).
pub const FINISH_REASON_TOOL_CALLS: &str = "tool_calls";
const ROLE_ASSISTANT: &str = "assistant";
const ROLE_TOOL: &str = "tool";
const ROLE_USER: &str = "user";
const CALL_ID_HEX_CHARS: usize = 12;

// SHA-256 round constants (FIPS 180-4).
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Lowercase hex SHA-256 of `data` — the digest source of `deterministic_call_id`.
fn sha256_hex(data: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (i, word) in words[..16].iter_mut().enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = words[i - 15].rotate_right(7)
                ^ words[i - 15].rotate_right(18)
                ^ (words[i - 15] >> 3);
            let s1 = words[i - 2].rotate_right(17)
                ^ words[i - 2].rotate_right(19)
                ^ (words[i - 2] >> 10);
            words[i] = words[i - 16]
                .wrapping_add(s0)
                .wrapping_add(words[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d) = (state[0], state[1], state[2], state[3]);
        let (mut e, mut f, mut g, mut h) = (state[4], state[5], state[6], state[7]);
        for i in 0..64 {
            let big_sigma1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(big_sigma1)
                .wrapping_add(choose)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(words[i]);
            let big_sigma0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = big_sigma0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    let mut out = String::with_capacity(64);
    for word in state {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn dump_string(value: &str, out: &mut String) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) <= 0x7e => out.push(c),
            c => {
                let cp = c as u32;
                if cp <= 0xffff {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    let offset = cp - 0x1_0000;
                    let high = 0xd800 + (offset >> 10);
                    let low = 0xdc00 + (offset & 0x3ff);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                }
            }
        }
    }
    out.push('"');
}

fn format_float(value: f64) -> String {
    let mut text = value.to_string();
    if !text.contains('.') && !text.contains('e') && !text.contains('E') {
        text.push_str(".0");
    }
    text
}

fn dump_value(value: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                out.push_str(&integer.to_string());
            } else if let Some(unsigned) = number.as_u64() {
                out.push_str(&unsigned.to_string());
            } else if let Some(float) = number.as_f64() {
                out.push_str(&format_float(float));
            }
        }
        Value::String(text) => dump_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            // The workspace enables serde_json's `preserve_order`, so sort explicitly to
            // match Python's `json.dumps(..., sort_keys=True)` (Unicode-code-point order).
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            out.push('{');
            for (i, (key, item)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump_string(key, out);
                out.push_str(": ");
                dump_value(item, out);
            }
            out.push('}');
        }
    }
}

/// The Python `json.dumps` subset used by the prelude: default `", "` / `": "` separators,
/// `ensure_ascii=True`, and (via serde_json's sorted map) sorted keys. See PARTIAL in the module
/// docs for the float / insertion-order exclusions.
pub fn py_json_dumps(value: &serde_json::Value) -> String {
    let mut out = String::new();
    dump_value(value, &mut out);
    out
}

/// `deterministic_call_id` (`agent/message_sanitization.py:567-570`): the cache-stable fallback
/// id for a provider-omitted tool call.
pub fn deterministic_call_id(fn_name: &str, arguments: &str, index: i64) -> String {
    let seed = format!("{fn_name}:{arguments}:{index}");
    let digest = sha256_hex(seed.as_bytes());
    format!("call_{}", &digest[..CALL_ID_HEX_CHARS])
}

/// Literal port of `prelude_call_id` (`turn_scripted_prelude.py:27-30`).
///
/// Seeded by the session, the call and its place in history: no two chats share an id, a rerun
/// plays the same card at the same place, and the string is byte-stable on replay.
pub fn prelude_call_id(
    session_id: &str,
    name: &str,
    args: &serde_json::Value,
    index: i64,
) -> String {
    let args_json = py_json_dumps(args);
    let arguments = format!("{session_id}:{args_json}");
    deterministic_call_id(name, &arguments, index)
}

/// The dict-arguments shape of `agent/transports/types.py::ToolCall` (:15-29).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON string, exactly Python's `json.dumps(arguments)` output.
    pub arguments: String,
    /// The prelude passes no provider fields, so this is always `None`.
    pub provider_data: Option<serde_json::Value>,
}

/// The dict branch of `build_tool_call` (`agent/transports/types.py:90-93`), the only one the
/// prelude uses: dict arguments become a JSON string, no provider fields are attached.
pub fn build_tool_call(id: &str, name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: py_json_dumps(arguments),
        provider_data: None,
    }
}

/// The pure assistant-message value built for one prelude step (`:44-47`): a `tool_calls`
/// finish reason and exactly one synthesised tool call.
#[derive(Debug, Clone, PartialEq)]
pub struct PreludeMessage {
    pub role: &'static str,
    pub content: Option<String>,
    pub finish_reason: &'static str,
    pub tool_calls: Vec<ToolCall>,
}

/// The `NormalizedResponse(...)` construction at `turn_scripted_prelude.py:45-47`, as a pure value.
pub fn build_prelude_message(facts: &PreludeFacts) -> PreludeMessage {
    let call_id = prelude_call_id(&facts.session_id, &facts.name, &facts.args, facts.index);
    PreludeMessage {
        role: ROLE_ASSISTANT,
        content: facts.content.clone(),
        finish_reason: FINISH_REASON_TOOL_CALLS,
        tool_calls: vec![build_tool_call(&call_id, &facts.name, &facts.args)],
    }
}

/// The result guard at `turn_scripted_prelude.py:51-52`: only a trailing `tool` row's content is
/// sent back into the generator; every other tail yields a null result.
pub fn tool_result_from_tail(tail: &serde_json::Value) -> serde_json::Value {
    if tail.get("role").and_then(serde_json::Value::as_str) == Some(ROLE_TOOL) {
        tail.get("content")
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    }
}

/// `verdict.action != "continue"` at `turn_scripted_prelude.py:49-50` (a non-continue verdict
/// ends the prelude loop).
pub fn should_break_loop(verdict_action: Option<&str>) -> bool {
    verdict_action != Some("continue")
}

/// The real outcome vocabulary of `play_prelude` (`turn_scripted_prelude.py:57-63`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreludeVerdict {
    /// `("return", result)` — end the turn now.
    Return,
    /// `("break", None)` — skip the model call.
    Break,
    /// `("run", None)` — run the loop as usual (also when there is no prelude).
    Run,
}

impl PreludeVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Return => "return",
            Self::Break => "break",
            Self::Run => "run",
        }
    }

    /// Both `return` and `break` bypass the model call; only `run` proceeds to it.
    pub fn skips_model(&self) -> bool {
        !matches!(self, Self::Run)
    }
}

/// A pure `(verdict, result)` pair — Python's `play_prelude` returns exactly this tuple.
#[derive(Debug, Clone, PartialEq)]
pub struct PreludeOutcome {
    pub verdict: PreludeVerdict,
    pub result: serde_json::Value,
}

/// Port of `play_prelude` (`turn_scripted_prelude.py:57-63`) over injected verdict facts.
///
/// Only a real `return` / `break` verdict (from an actual prelude) is propagated with its result;
/// every other path is `("run", None)`.
pub fn play_prelude(
    has_prelude: bool,
    verdict_action: Option<&str>,
    verdict_result: &serde_json::Value,
) -> PreludeOutcome {
    if has_prelude {
        match verdict_action {
            Some("return") => {
                return PreludeOutcome {
                    verdict: PreludeVerdict::Return,
                    result: verdict_result.clone(),
                };
            }
            Some("break") => {
                return PreludeOutcome {
                    verdict: PreludeVerdict::Break,
                    result: verdict_result.clone(),
                };
            }
            _ => {}
        }
    }
    PreludeOutcome {
        verdict: PreludeVerdict::Run,
        result: serde_json::Value::Null,
    }
}

/// The role sequence the prelude injects (module docstring `:9-12`): one user row, one
/// `assistant(tool_calls) -> tool` pair per step, then the model's assistant row. No extra user
/// row and no system-prompt change are part of the contract.
pub fn prompt_shape(steps: usize) -> Vec<&'static str> {
    let mut roles = Vec::with_capacity(steps * 2 + 2);
    roles.push(ROLE_USER);
    for _ in 0..steps {
        roles.push(ROLE_ASSISTANT);
        roles.push(ROLE_TOOL);
    }
    roles.push(ROLE_ASSISTANT);
    roles
}

/// All injected facts for the pure scripted-prelude decisions.
#[derive(Debug, Clone, PartialEq)]
pub struct PreludeFacts {
    pub session_id: String,
    pub name: String,
    pub args: serde_json::Value,
    /// `len(s.messages)` when the step's tool call is synthesised.
    pub index: i64,
    pub content: Option<String>,
    /// `s.messages[-1]` (or `{}` when empty), used by the result guard.
    pub tail: serde_json::Value,
    /// Whether a prelude was passed to `play_prelude` at all.
    pub has_prelude: bool,
    /// `verdict.action` from the last tool round; `None` when no step ran.
    pub verdict_action: Option<String>,
    /// `verdict.result` from the last tool round.
    pub verdict_result: serde_json::Value,
    /// Number of prelude steps executed (for the prompt-shape decision).
    pub steps: usize,
}

impl PreludeFacts {
    /// Parse injected facts from a JSON object. `session_id`, `name`, `args`, `index`,
    /// `has_prelude`, `verdict` and `steps` are required; `content` and `tail` are optional.
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        let session_id = value.get("session_id")?.as_str()?.to_string();
        let name = value.get("name")?.as_str()?.to_string();
        let args = value.get("args")?.clone();
        let index = value.get("index")?.as_i64()?;
        let content = value
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let tail = value
            .get("tail")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        let has_prelude = value.get("has_prelude")?.as_bool()?;
        let verdict = value.get("verdict")?;
        let verdict_action = if verdict.is_null() {
            None
        } else {
            verdict
                .get("action")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        let verdict_result = if verdict.is_null() {
            serde_json::Value::Null
        } else {
            verdict
                .get("result")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        };
        let steps = usize::try_from(value.get("steps")?.as_u64()?).ok()?;
        Some(Self {
            session_id,
            name,
            args,
            index,
            content,
            tail,
            has_prelude,
            verdict_action,
            verdict_result,
            steps,
        })
    }

    /// The synthesised call id for this step.
    pub fn call_id(&self) -> String {
        prelude_call_id(&self.session_id, &self.name, &self.args, self.index)
    }

    /// The assistant row this step injects.
    pub fn message(&self) -> PreludeMessage {
        build_prelude_message(self)
    }

    /// The result fed back into the generator after this step.
    pub fn next_result(&self) -> serde_json::Value {
        tool_result_from_tail(&self.tail)
    }

    /// The `play_prelude` outcome for these facts.
    pub fn outcome(&self) -> PreludeOutcome {
        play_prelude(
            self.has_prelude,
            self.verdict_action.as_deref(),
            &self.verdict_result,
        )
    }

    /// The role sequence the prelude produces.
    pub fn roles(&self) -> Vec<&'static str> {
        prompt_shape(self.steps)
    }
}
