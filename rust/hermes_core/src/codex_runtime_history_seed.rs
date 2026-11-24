//! Pure one-shot history-seed decisions (F4 init/runtime wave).
//!
//! Side-effect-free port of ALL THREE real helpers in
//! `agent/codex_runtime_history_seed.py`:
//!
//! * [`text_of`] — `_text_of` (:26-32), content → plain text.
//! * [`render_row`] — `_render_row` (:35-50), one OpenAI row → seed line(s).
//! * [`render_history_seed`] — `render_history_seed` (:53-65), the capped
//!   one-shot developer-instructions seed for a fresh codex thread.
//!
//! Every input is injected through [`HistorySeedFacts`]: the conversation rows
//! plus probe inputs for the two small helpers. The constants are copied
//! verbatim from the Python module. `MAX_HISTORY_SEED_CHARS` and the tool-result
//! preview count CODE POINTS (Python `len(str)`), so the caps use `chars()`,
//! never byte length. There is no filesystem, env, clock, network or LLM here.
//! Fixture parity lives in `tests/codex_runtime_history_seed_parity.rs`.
//!
//! Faithful-input caveat: the Python helpers raise on malformed wire shapes
//! (a non-string `p["text"]`, a non-string tool-call name, a non-dict
//! `tool_calls` entry that is not filtered, a non-mapping last row). Those
//! shapes are unreachable for well-formed Hermes messages; the Rust port
//! treats them as absent/empty instead of panicking (no `unwrap`/`expect` on
//! a production path). Python `str.strip()` and Rust `str::trim()` agree on
//! all whitespace used by the recorded fixtures.

/// Tail cap on the rendered history (Python :19).
pub const MAX_HISTORY_SEED_CHARS: usize = 32_000;
/// Tool-result preview cap (Python :20).
const TOOL_RESULT_PREVIEW_CHARS: usize = 400;
/// Python `_HEADER` (:22-23), copied verbatim.
const HEADER: &str = "Prior conversation from this Hermes session (the thread you are continuing was started fresh; treat these turns as already having happened):";
/// Python's omission prefix at :64 (note the two U+2026 ellipses).
const OMISSION_PREFIX: &str = "[… earlier turns omitted …]\n\n";

/// Every external read the three helpers make, injected as literal facts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistorySeedFacts {
    /// The conversation rows (`list(messages or [])`, Python :56). `None`
    /// models `messages=None`; a non-array value is treated as no rows.
    pub messages: Option<Vec<serde_json::Value>>,
    /// Content values fed directly to [`text_of`] for helper-level parity.
    pub text_of_inputs: Vec<serde_json::Value>,
    /// Rows fed directly to [`render_row`] for helper-level parity.
    pub render_row_inputs: Vec<serde_json::Value>,
}

impl HistorySeedFacts {
    /// Build the facts from a compact JSON fixture object. Missing or
    /// wrong-typed fields fall back to Python's empty defaults.
    pub fn from_value(value: &serde_json::Value) -> Self {
        let messages = match value.get("messages") {
            Some(serde_json::Value::Array(rows)) => Some(rows.clone()),
            _ => None,
        };
        let array = |key: &str| match value.get(key) {
            Some(serde_json::Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        Self {
            messages,
            text_of_inputs: array("text_of_inputs"),
            render_row_inputs: array("render_row_inputs"),
        }
    }
}

/// The rendered seed plus the three structural decisions visible in the
/// Python source: whether the trailing user row was dropped (:57), how many
/// rows survived the empty-render filter (:59) and whether the body cap fired
/// (:63-64).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct HistorySeedVerdict {
    pub seed: String,
    pub trailing_user_dropped: bool,
    pub rendered_rows: usize,
    pub capped: bool,
}

/// Port of `_text_of` (`agent/codex_runtime_history_seed.py:26-32`).
/// String content is itself; list content keeps string items and the `text`
/// field of mapping items, dropping empties and joining with a newline.
pub fn text_of(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                serde_json::Value::String(text) => Some(text.clone()),
                serde_json::Value::Object(fields) => fields
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                _ => None,
            })
            .filter(|part| !part.is_empty())
            .collect::<Vec<String>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Port of `_render_row` (`agent/codex_runtime_history_seed.py:35-50`).
/// User and tool rows render one line (or nothing); assistant rows may carry
/// an extra `[ASSISTANT called tools: …]` line. Note the tool-name list is
/// tested for non-emptiness BEFORE falsy names are filtered (:43-44), so a
/// single nameless call still renders `[ASSISTANT called tools: ]`.
pub fn render_row(msg: &serde_json::Value) -> String {
    let role = msg
        .get("role")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let text = msg.get("content").map(text_of).unwrap_or_default();
    let text = text.trim();
    match role {
        "user" => {
            if text.is_empty() {
                String::new()
            } else {
                format!("[USER]\n{text}")
            }
        }
        "assistant" => {
            let calls: Vec<Option<String>> = match msg.get("tool_calls") {
                Some(serde_json::Value::Array(items)) => items
                    .iter()
                    .filter(|item| item.is_object())
                    .map(|item| {
                        item.get("function")
                            .and_then(|function| function.get("name"))
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string)
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let mut lines = Vec::new();
            if !text.is_empty() {
                lines.push(format!("[ASSISTANT]\n{text}"));
            }
            if !calls.is_empty() {
                let names: Vec<&str> = calls
                    .iter()
                    .filter_map(|name| name.as_deref())
                    .filter(|name| !name.is_empty())
                    .collect();
                lines.push(format!("[ASSISTANT called tools: {}]", names.join(", ")));
            }
            lines.join("\n")
        }
        "tool" => {
            let mut text = text.to_string();
            if text.chars().count() > TOOL_RESULT_PREVIEW_CHARS {
                let preview: String = text.chars().take(TOOL_RESULT_PREVIEW_CHARS).collect();
                text = format!("{preview} …");
            }
            if text.is_empty() {
                String::new()
            } else {
                format!("[TOOL RESULT]\n{text}")
            }
        }
        // System rows are the prompt composition, already sent as
        // developerInstructions (:50).
        _ => String::new(),
    }
}

/// Port of `render_history_seed` (`agent/codex_runtime_history_seed.py:53-65`).
/// The trailing user row is the turn being submitted and is never included;
/// surviving rows are joined by a blank line and the newest 32k code points
/// are kept (with the omission prefix added on top of the cap).
pub fn render_history_seed(facts: &HistorySeedFacts) -> HistorySeedVerdict {
    let mut rows = facts.messages.clone().unwrap_or_default();
    let trailing_user_dropped = rows
        .last()
        .and_then(|row| row.get("role"))
        .and_then(serde_json::Value::as_str)
        == Some("user");
    if trailing_user_dropped {
        rows.pop();
    }

    let rendered: Vec<String> = rows
        .iter()
        .filter(|row| row.is_object())
        .map(render_row)
        .filter(|line| !line.is_empty())
        .collect();
    if rendered.is_empty() {
        return HistorySeedVerdict {
            seed: String::new(),
            trailing_user_dropped,
            rendered_rows: 0,
            capped: false,
        };
    }

    let mut body = rendered.join("\n\n");
    let capped = body.chars().count() > MAX_HISTORY_SEED_CHARS;
    if capped {
        let tail: String = body
            .chars()
            .rev()
            .take(MAX_HISTORY_SEED_CHARS)
            .collect::<Vec<char>>()
            .into_iter()
            .rev()
            .collect();
        body = format!("{OMISSION_PREFIX}{tail}");
    }
    HistorySeedVerdict {
        seed: format!("{HEADER}\n\n{body}"),
        trailing_user_dropped,
        rendered_rows: rendered.len(),
        capped,
    }
}
