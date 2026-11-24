//! F1 config-defaults-voice **pure helpers**: the canonical voice default block and
//! the record-key default decisions over injected facts.
//!
//! Source-of-truth note (honest): `hermes_cli/config_defaults_voice.py` has **no functions** —
//! its entire content is the `VOICE_DEFAULTS` mapping (verified in the initial import and on
//! the pinned revision). That mapping is the real pure "voice default block construction":
//! [`voice_defaults_block`] reproduces it byte-for-byte, including key order and value types.
//!
//! The named "decisions over injected facts" helpers do not exist in that module either. The
//! closest **real** pure helpers are in `hermes_cli/voice.py`: they resolve the shipped default
//! `VOICE_DEFAULTS["record_key"] == "ctrl+b"` from injected config/raw values. Ported faithfully:
//!
//! * [`voice_record_key_from_config`] — `voice_record_key_from_config(cfg)`: shape-safe
//!   `cfg["voice"]["record_key"]`, `None` (JSON null) for any malformed shape.
//! * [`normalize_voice_record_key_for_prompt_toolkit`] —
//!   `normalize_voice_record_key_for_prompt_toolkit(raw)`: coerce a configured key to the
//!   prompt_toolkit `c-x` / `a-x` form, falling back to the documented `c-b` default. Python
//!   reads `sys.platform == "darwin"` inside this function; that fact is injected here as
//!   `is_darwin` so this module reads no process-global state.
//! * [`pt_key_to_sequence`] — `pt_key_to_sequence(pt_key)`: `a-x` → `("escape", "x")`.
//! * [`format_voice_record_key_for_status`] — `format_voice_record_key_for_status(raw)`:
//!   human label (`Ctrl+B`, `Alt+Space`) for `/voice status`.
//! * [`voice_defaults_verdict`] — composes all of the above over one [`VoiceDefaultsFacts`].
//!
//! This module is deliberately a **pure decision layer**: no filesystem, environment, clock,
//! network, threads or logs. Every fact is injected. Fixtures:
//! `migration/fixtures/config_defaults_voice.json` (generator
//! `migration/gen_config_defaults_voice_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const DEFAULT_PT_KEY: &str = "c-b";

/// Every external fact the voice-default decisions read. Nothing is derived from process-global
/// state: `config` is the injected config mapping (whose `voice` section may be a malformed
/// scalar), `record_key` is the raw key value passed straight to the normalizer/formatter,
/// `pt_key` is an injected prompt_toolkit key specifier, and `is_darwin` is the injected value of
/// Python's `sys.platform == "darwin"` (read by the pinned normalizer for Alt+C/D/L).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceDefaultsFacts {
    /// Injected config mapping; `voice` may be a bool/str/None from a hand-edited YAML.
    pub config: Value,
    /// Injected raw `voice.record_key` value (kept as `Value`: Python accepts any type).
    pub record_key: Value,
    /// Injected prompt_toolkit key specifier for [`pt_key_to_sequence`].
    pub pt_key: Value,
    /// Injected `sys.platform == "darwin"` fact used by the pinned normalizer.
    pub is_darwin: bool,
}

/// The verdict of the pure voice-default pipeline over [`VoiceDefaultsFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceDefaultsVerdict {
    /// Exact copy of the pinned `VOICE_DEFAULTS` mapping.
    pub defaults_block: Value,
    /// Result of `voice_record_key_from_config(config)`.
    pub config_record_key: Value,
    /// Result of `normalize_voice_record_key_for_prompt_toolkit(record_key, is_darwin)`.
    pub normalized_pt_key: String,
    /// Result of `pt_key_to_sequence(pt_key)`.
    pub pt_sequence: Value,
    /// Result of `format_voice_record_key_for_status(record_key, is_darwin)`.
    pub status_label: String,
}

fn s(value: &str) -> Value {
    Value::String(value.to_string())
}

/// Port of `hermes_cli.config_defaults_voice.VOICE_DEFAULTS`: the canonical voice default block.
/// A fresh object is built on every call so callers cannot mutate shared state.
pub fn voice_defaults_block() -> Value {
    let mut block = Map::new();
    block.insert("voice_chat_mode".to_string(), s("chained"));

    let mut gpt_live = Map::new();
    gpt_live.insert("model".to_string(), s("gpt-live-1"));
    gpt_live.insert("voice".to_string(), s("marin"));
    gpt_live.insert("instructions".to_string(), s(""));
    block.insert("gpt_live".to_string(), Value::Object(gpt_live));

    block.insert("record_key".to_string(), s("ctrl+b"));
    block.insert("submit_mode".to_string(), s("direct"));
    block.insert("max_recording_seconds".to_string(), Value::from(120_i64));
    block.insert("auto_tts".to_string(), Value::Bool(false));
    block.insert("auto_tts_mode".to_string(), s("all"));
    block.insert("client_direct".to_string(), Value::Bool(true));
    block.insert("beep_enabled".to_string(), Value::Bool(true));
    block.insert("beep_volume".to_string(), Value::from(0.3_f64));
    block.insert("thinking_sound".to_string(), Value::Bool(true));
    block.insert("silence_threshold".to_string(), Value::from(200_i64));
    block.insert("silence_duration".to_string(), Value::from(3.0_f64));
    block.insert("barge_in".to_string(), Value::Bool(true));
    block.insert("barge_in_grace_seconds".to_string(), Value::from(0.5_f64));
    block.insert(
        "barge_in_threshold_multiplier".to_string(),
        Value::from(3.0_f64),
    );
    block.insert("stop_phrases".to_string(), Value::Array(vec![s("stop")]));
    Value::Object(block)
}

/// Port of `hermes_cli.voice.voice_record_key_from_config`: shape-safe
/// `cfg["voice"]["record_key"]`; JSON null for any non-mapping cfg/voice.
pub fn voice_record_key_from_config(config: &Value) -> Value {
    match config
        .as_object()
        .and_then(|cfg| cfg.get("voice"))
        .and_then(Value::as_object)
        .and_then(|voice| voice.get("record_key"))
    {
        Some(value) => value.clone(),
        None => Value::Null,
    }
}

fn modifier_alias(token: &str) -> Option<&'static str> {
    match token {
        "ctrl" | "control" => Some("c-"),
        "alt" | "option" | "opt" => Some("a-"),
        _ => None,
    }
}

fn named_key(token: &str) -> Option<&'static str> {
    match token {
        "space" | "spc" => Some("space"),
        "enter" | "return" | "ret" => Some("enter"),
        "tab" => Some("tab"),
        "escape" | "esc" => Some("escape"),
        "backspace" | "bs" => Some("backspace"),
        "delete" | "del" => Some("delete"),
        _ => None,
    }
}

/// Port of `hermes_cli.voice.normalize_voice_record_key_for_prompt_toolkit`. Python's
/// `sys.platform == "darwin"` read is the injected `is_darwin` fact.
pub fn normalize_voice_record_key_for_prompt_toolkit(raw: &Value, is_darwin: bool) -> String {
    let Some(text) = raw.as_str() else {
        return DEFAULT_PT_KEY.to_string();
    };
    let lowered = text.trim().to_lowercase();
    let parts: Vec<&str> = lowered
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() != 2 {
        return DEFAULT_PT_KEY.to_string();
    }
    let normalized_mod = match modifier_alias(parts[0]) {
        Some(value) => value,
        None => return DEFAULT_PT_KEY.to_string(),
    };
    let key = parts[1];
    if key.chars().count() == 1 {
        let reserved = (normalized_mod == "c-" || is_darwin) && matches!(key, "c" | "d" | "l");
        return if reserved {
            DEFAULT_PT_KEY.to_string()
        } else {
            format!("{normalized_mod}{key}")
        };
    }
    match named_key(key) {
        Some(named) => format!("{normalized_mod}{named}"),
        None => DEFAULT_PT_KEY.to_string(),
    }
}

/// Port of `hermes_cli.voice.pt_key_to_sequence`: an Alt binding is an escape-prefixed
/// sequence; every other value (including non-strings) passes through as a single element.
pub fn pt_key_to_sequence(pt_key: &Value) -> Value {
    match pt_key.as_str() {
        Some(key) if key.starts_with("a-") => {
            Value::Array(vec![s("escape"), Value::String(key[2..].to_string())])
        }
        _ => Value::Array(vec![pt_key.clone()]),
    }
}

/// Port of `hermes_cli.voice.format_voice_record_key_for_status`: the normalized key rendered
/// as `Ctrl+B` / `Alt+Space`; malformed configs surface the documented default label.
pub fn format_voice_record_key_for_status(raw: &Value, is_darwin: bool) -> String {
    let normalized = normalize_voice_record_key_for_prompt_toolkit(raw, is_darwin);
    let prefix = if normalized.starts_with("a-") {
        "Alt+"
    } else {
        "Ctrl+"
    };
    let mut chars = normalized[2..].chars();
    match chars.next() {
        Some(first) => format!("{prefix}{}{}", first.to_uppercase(), chars.as_str()),
        None => prefix.to_string(),
    }
}

/// Compose the pure voice-default helpers over one injected fact bundle.
pub fn voice_defaults_verdict(facts: &VoiceDefaultsFacts) -> VoiceDefaultsVerdict {
    VoiceDefaultsVerdict {
        defaults_block: voice_defaults_block(),
        config_record_key: voice_record_key_from_config(&facts.config),
        normalized_pt_key: normalize_voice_record_key_for_prompt_toolkit(
            &facts.record_key,
            facts.is_darwin,
        ),
        pt_sequence: pt_key_to_sequence(&facts.pt_key),
        status_label: format_voice_record_key_for_status(&facts.record_key, facts.is_darwin),
    }
}
