//! F1 config-set-scalars **pure helpers**: the scalar coercion decisions of
//! `hermes config set` over injected facts.
//!
//! Source of truth (all inputs are injected via [`ScalarFacts`] — this module
//! reads no config file, `.env`, process environment, clock or network):
//!   - `hermes_cli/config_set_scalars.py::_coerce_int` — clean integer literals
//!     (signs, whitespace and Python-style digit separators) or nothing.
//!   - `hermes_cli/config_set_scalars.py::_coerce_float` — `float(value)` only
//!     when the conversion preserves its decimal value; NaN/inf and
//!     over-precise decimal spellings stay strings.
//!   - `hermes_cli/config_set_scalars.py::_SCALAR_WORDS` and `_quoted_bool` —
//!     the bool/null word table and the shell-quoted boolean word rescue.
//!   - `hermes_cli/config.py::_coerce_config_set_value` — the composition
//!     order: string defaults verbatim (except structured `model` literals),
//!     scalar words, quoted bools on bool-typed keys, int, then float.
//!
//! Two seams of the real composition are deliberately NOT duplicated here:
//! `config._looks_structured_value` (answered by `facts.value_is_structured`,
//! ported in `hermes_contracts::config_value_checks`) and the YAML `safe_load`
//! list/mapping branch. Cases that reach that branch return the input verbatim
//! with `deferred_to_yaml = true` for the caller to handle.
//!
//! Python integers are unbounded and Python digits include non-ASCII decimals;
//! this port uses `i64` and ASCII decimal literals, which covers every scalar
//! accepted by the pinned Python fixtures.
//!
//! Fixtures: `migration/fixtures/config_set_scalars.json` (generator
//! `migration/gen_config_set_scalars_fixtures.py`).

use serde::{Deserialize, Serialize};

/// A row of the real `_SCALAR_WORDS` table: the YAML booleans and nulls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScalarWord {
    True,
    False,
    Null,
}

/// The exact `hermes_cli.config_set_scalars._SCALAR_WORDS` table, in insertion
/// order. `scalar_word` looks up an already-lowercased word.
pub const SCALAR_WORDS: &[(&str, ScalarWord)] = &[
    ("true", ScalarWord::True),
    ("yes", ScalarWord::True),
    ("on", ScalarWord::True),
    ("false", ScalarWord::False),
    ("no", ScalarWord::False),
    ("off", ScalarWord::False),
    ("null", ScalarWord::Null),
    ("none", ScalarWord::Null),
    ("~", ScalarWord::Null),
];

/// The `_SCALAR_WORDS` lookup. `None` means the word is not a scalar word;
/// `Some(ScalarWord::Null)` is Python's `None` value (YAML null).
pub fn scalar_word(lower: &str) -> Option<ScalarWord> {
    SCALAR_WORDS
        .iter()
        .find(|(word, _)| *word == lower)
        .map(|(_, kind)| *kind)
}

/// Remove Python's numeric digit separators, but only between two digits.
/// Returns `None` for an illegal separator (Python's `int`/`float`/`Decimal`
/// all reject those strings).
fn strip_numeric_underscores(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    for (index, byte) in bytes.iter().copied().enumerate() {
        if byte != b'_' {
            out.push(char::from(byte));
            continue;
        }
        let before = index.checked_sub(1).and_then(|i| bytes.get(i)).copied();
        let after = bytes.get(index + 1).copied();
        if !before.is_some_and(|b| b.is_ascii_digit()) || !after.is_some_and(|b| b.is_ascii_digit())
        {
            return None;
        }
    }
    Some(out)
}

/// Port of `config_set_scalars._coerce_int`: Python `int(value)` for a clean
/// decimal literal, else `None`. Leading/trailing whitespace, a sign and
/// digit-separating underscores are accepted, exactly as in Python.
pub fn coerce_int(value: &str) -> Option<i64> {
    let text = value.trim();
    let normalized = strip_numeric_underscores(text)?;
    normalized.parse::<i64>().ok()
}

/// Canonical decimal value of a numeric string as `(sign, digits, exponent)`.
/// This is the numeric equality Python's `Decimal(a) == Decimal(b)` performs,
/// reproduced without a decimal crate. `sign == 0` is the canonical zero.
fn decimal_key(text: &str) -> Option<(i8, String, i64)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (negative, rest) = match text.as_bytes()[0] {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    if rest.is_empty() {
        return None;
    }
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(index) => (&rest[..index], rest[index + 1..].parse::<i64>().ok()?),
        None => (rest, 0),
    };
    if mantissa.is_empty() || mantissa.matches('.').count() > 1 {
        return None;
    }
    let (integer, fraction) = match mantissa.find('.') {
        Some(index) => (&mantissa[..index], &mantissa[index + 1..]),
        None => (mantissa, ""),
    };
    if integer.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut digits = String::with_capacity(integer.len() + fraction.len());
    for ch in integer.chars().chain(fraction.chars()) {
        if !ch.is_ascii_digit() {
            return None;
        }
        digits.push(ch);
    }
    let mut exp = exponent.checked_sub(fraction.len() as i64)?;
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some((0, "0".to_string(), 0));
    }
    let mut significant = significant.to_string();
    while significant.ends_with('0') {
        significant.pop();
        exp = exp.checked_add(1)?;
    }
    let sign = if negative { -1 } else { 1 };
    Some((sign, significant, exp))
}

/// Port of `config_set_scalars._coerce_float`: `float(value)` only when the
/// conversion preserves the exact decimal value that was written. NaN, inf
/// and decimals more precise than their binary float round-trip stay strings.
pub fn coerce_float(value: &str) -> Option<f64> {
    let text = value.trim();
    let normalized = strip_numeric_underscores(text)?;
    let number: f64 = normalized.parse().ok()?;
    if !number.is_finite() {
        return None;
    }
    let rendered = number.to_string();
    if decimal_key(&normalized)? != decimal_key(&rendered)? {
        return None;
    }
    Some(number)
}

/// Port of `config_set_scalars._quoted_bool`: the boolean spelled by a
/// shell-quoted scalar (`"\"true\""` -> `true`), else `None`. Quoted null
/// words resolve to `None` because Python checks `isinstance(word, bool)`.
pub fn quoted_bool(stripped: &str) -> Option<bool> {
    let chars: Vec<char> = stripped.chars().collect();
    if chars.len() < 2 {
        return None;
    }
    let quote = chars[0];
    if !matches!(quote, '\'' | '"') || chars[chars.len() - 1] != quote {
        return None;
    }
    let inner: String = chars[1..chars.len() - 1].iter().collect();
    match scalar_word(&inner.trim().to_lowercase())? {
        ScalarWord::True => Some(true),
        ScalarWord::False => Some(false),
        ScalarWord::Null => None,
    }
}

/// The value a pure scalar coercion decides to store. Serializes to the same
/// JSON shape as the pinned Python return value (`null`, bool, number, string).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScalarValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

impl From<ScalarWord> for ScalarValue {
    fn from(word: ScalarWord) -> Self {
        match word {
            ScalarWord::True => Self::Bool(true),
            ScalarWord::False => Self::Bool(false),
            ScalarWord::Null => Self::Null,
        }
    }
}

/// Every fact the scalar decisions read. `key`, `default_is_string` and
/// `default_is_bool` answer the real function's `_default_value_for_key(key)`
/// type checks; `value_is_structured` answers
/// `config._looks_structured_value(value)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScalarFacts {
    /// Dotted config key being set. Only the literal `"model"` is special.
    pub key: String,
    /// Raw `hermes config set` string argument (untrimmed).
    pub value: String,
    /// `isinstance(_default_value_for_key(key), str)`.
    pub default_is_string: bool,
    /// `isinstance(_default_value_for_key(key), bool)`.
    pub default_is_bool: bool,
    /// `config._looks_structured_value(value)`.
    pub value_is_structured: bool,
}

/// Full verdict of the scalar decision: the stored value plus whether the
/// real function fell through to its YAML list/mapping branch (which is
/// deferred to the caller — this module has no YAML parser).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScalarVerdict {
    pub value: ScalarValue,
    pub deferred_to_yaml: bool,
}

/// Compose the scalar branch of `hermes_cli.config._coerce_config_set_value`
/// over one injected fact bundle, with the real helper order preserved.
pub fn scalar_verdict(facts: &ScalarFacts) -> ScalarVerdict {
    if facts.default_is_string && !(facts.key == "model" && facts.value_is_structured) {
        return ScalarVerdict {
            value: ScalarValue::String(facts.value.clone()),
            deferred_to_yaml: false,
        };
    }

    let stripped = facts.value.trim();
    if let Some(word) = scalar_word(&stripped.to_lowercase()) {
        return ScalarVerdict {
            value: word.into(),
            deferred_to_yaml: false,
        };
    }

    let quoted = if facts.default_is_bool {
        quoted_bool(stripped)
    } else {
        None
    };
    if let Some(quoted) = quoted {
        return ScalarVerdict {
            value: ScalarValue::Bool(quoted),
            deferred_to_yaml: false,
        };
    }

    if let Some(number) = coerce_int(stripped) {
        return ScalarVerdict {
            value: ScalarValue::Int(number),
            deferred_to_yaml: false,
        };
    }
    if let Some(number) = coerce_float(stripped) {
        return ScalarVerdict {
            value: ScalarValue::Float(number),
            deferred_to_yaml: false,
        };
    }

    ScalarVerdict {
        value: ScalarValue::String(facts.value.clone()),
        deferred_to_yaml: facts.value_is_structured,
    }
}
