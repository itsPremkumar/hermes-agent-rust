//! F1 config-credential-values **pure helpers**: credential-value classification and
//! the write-back refusal decisions of the `.env` / `config.yaml` writers, over
//! injected facts only.
//!
//! Rust port of the real decision cores of `hermes_cli/config_credential_values.py`:
//!
//! * [`mask_candidate`], [`is_marker_word`], [`is_bare_mask`], [`is_masked_token`]
//!   and [`is_redacted_credential_value`] — recognize Hermes's own redaction/display
//!   masks (the `sk-p...7890`, `***`, `«redacted:sk-…»` shapes) so a masked display
//!   value is never stored as a live credential (#42727). The Python `re` patterns
//!   are hand-matched here so the crate gains no dependency.
//! * [`is_password_name`], [`may_be_mask`], [`mask_write_back`], [`credential_leaves`],
//!   [`holds_mask`], [`list_item_identity`], [`split_key_path`] — the structural
//!   helpers the refusal gates use.
//! * [`sanitize_non_ascii_credential`] — the pure transform of
//!   `_check_non_ascii_credential` (its `stderr` warning is deliberately OUT).
//! * [`credential_value_verdict`] — composes the env, whole-document and keyed-write
//!   refusal gates over [`CredValueFacts`].
//!
//! Two seams that read external modules/state in Python are injected as facts, not
//! performed here: `_masks_of` (imports the `agent.redact` maskers) is supplied as
//! [`CredValueFacts::masks_of`], and `_is_credential_env_name` (reads
//! `OPTIONAL_ENV_VARS`) as [`CredValueFacts::is_credential_env_name`]. `_stored_env_values`
//! (reads `.env` / the scoped process environment) is injected as
//! [`CredValueFacts::stored_env_values`]. The `read_old()` callback is injected as
//! [`CredValueFacts::old_doc`].
//!
//! Everything else impure stays OUT: `refuse_redacted_env_value` /
//! `refuse_redacted_config_credentials` / `refuse_redacted_config_sets` raise
//! exceptions, and `_check_non_ascii_credential` prints a warning. This module reads
//! no filesystem, process environment, clock, network or real secret. Fixtures:
//! `migration/fixtures/config_credential_values.json` (generator
//! `migration/gen_config_credential_values_fixtures.py`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Every external fact the credential-value decisions read. Fixture values are
/// obvious placeholders, never credentials.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredValueFacts {
    /// Credential key/name under test (dots allowed for config leaves).
    pub key: String,
    /// The value offered for the credential field.
    pub value: Value,
    /// Python `shapes` flag: whether `...`/`***` shapes count (default `true`).
    pub shapes: bool,
    /// Injected `_is_credential_env_name(key)` decision.
    pub is_credential_env_name: bool,
    /// Injected `_stored_env_values(key)` — values whose masks the agent may have seen.
    pub stored_env_values: Vec<Value>,
    /// Injected NEW config document for the whole-document/keyed-write gates.
    pub new_doc: Value,
    /// Injected `read_old()` result for the whole-document/keyed-write gates.
    pub old_doc: Value,
    /// Injected keyed writes (`sets`) for the keyed-write gate.
    pub sets: Value,
    /// Injected `_masks_of(raw)` results keyed by the exact stored string.
    pub masks_of: BTreeMap<String, Vec<String>>,
}

/// One `(display_path, location, value)` credential leaf, mirroring the tuples
/// yielded by Python `_credential_leaves`. `location` replaces list indexes with
/// the entry's `name`/`id`/`key` identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialLeaf {
    /// Dot-joined display path of the leaf.
    pub path: String,
    /// Location tuple with list indexes replaced by entry identity.
    pub location: Vec<String>,
    /// The scalar credential value.
    pub value: Value,
}

/// The composed verdict of the credential-value pipeline over [`CredValueFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredValueVerdict {
    pub mask_candidate: String,
    pub is_marker_word: bool,
    pub is_bare_mask: bool,
    pub is_masked_token: bool,
    pub is_redacted: bool,
    pub is_password_name: bool,
    pub may_be_mask: bool,
    /// `_is_mask_write_back` for the direct `key`/`value` with the injected env values.
    pub is_mask_write_back: bool,
    /// Pure gate of `refuse_redacted_env_value`.
    pub would_refuse_env: bool,
    /// Display paths of masked leaves in the NEW document.
    pub masked_paths: Vec<String>,
    /// Paths `refuse_redacted_config_credentials` would refuse.
    pub bad_paths: Vec<String>,
    /// Pure gate of `refuse_redacted_config_credentials`.
    pub would_refuse_config: bool,
    /// `_holds_mask` over the injected keyed writes.
    pub holds_mask: bool,
    /// Paths `refuse_redacted_config_sets` would refuse.
    pub sets_bad_paths: Vec<String>,
    /// Pure gate of `refuse_redacted_config_sets`.
    pub would_refuse_sets: bool,
    /// Pure transform of `_check_non_ascii_credential` (warning not emitted).
    pub sanitized: String,
}

fn char_suffix(text: &str, start: usize) -> String {
    text.chars().skip(start).collect()
}

fn all_no_whitespace(chars: &[char]) -> bool {
    !chars.iter().any(|ch| ch.is_whitespace())
}

/// Port of `_mask_candidate`: strip surrounding whitespace and quotes, drop a
/// leading auth scheme (`Bearer `), and return `""` for non-strings, empty values
/// and exact `${VAR}` references (which are never masks).
pub fn mask_candidate(value: &Value) -> String {
    let Some(text) = value.as_str() else {
        return String::new();
    };
    let mut candidate = text
        .trim()
        .trim_matches(|ch| matches!(ch, '"' | '\''))
        .to_string();
    if let Some(end) = auth_scheme_end(&candidate) {
        candidate = char_suffix(&candidate, end);
    }
    if is_env_ref_full(&candidate) {
        String::new()
    } else {
        candidate
    }
}

/// Port of `_ENV_REF_RE.fullmatch`: the whole string is exactly `${...}` with at
/// least one interior char and no inner `}`.
fn is_env_ref_full(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 4 || chars[0] != '$' || chars[1] != '{' || chars[chars.len() - 1] != '}' {
        return false;
    }
    let inner = &chars[2..chars.len() - 1];
    !inner.is_empty() && !inner.contains(&'}')
}

/// Port of `_AUTH_SCHEME_RE.match`: a case-insensitive `bearer|basic|token|digest`
/// followed by one or more whitespace characters at the very start. Returns the
/// end index (in chars) of the match.
fn auth_scheme_end(text: &str) -> Option<usize> {
    let chars: Vec<char> = text.chars().collect();
    for word in ["bearer", "basic", "token", "digest"] {
        let word: Vec<char> = word.chars().collect();
        if chars.len() < word.len()
            || !chars[..word.len()]
                .iter()
                .zip(&word)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            continue;
        }
        let mut end = word.len();
        let mut spaces = 0usize;
        while end < chars.len() && chars[end].is_whitespace() {
            end += 1;
            spaces += 1;
        }
        if spaces > 0 {
            return Some(end);
        }
    }
    None
}

/// Port of `_KEPT_PREFIX_RE.match`: `\\d+:` or `[A-Za-z][A-Za-z0-9]{0,7}[-_]`.
/// Returns the end index (in chars) of the matched prefix.
fn kept_prefix_end(text: &str) -> Option<usize> {
    let chars: Vec<char> = text.chars().collect();
    let mut digits = 0usize;
    while digits < chars.len() && chars[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0 && digits < chars.len() && chars[digits] == ':' {
        return Some(digits + 1);
    }
    if chars.first().is_none_or(|ch| !ch.is_ascii_alphabetic()) {
        return None;
    }
    let mut alnum = 0usize;
    while alnum < 7 && 1 + alnum < chars.len() && chars[1 + alnum].is_ascii_alphanumeric() {
        alnum += 1;
    }
    for count in (0..=alnum).rev() {
        let at = 1 + count;
        if at < chars.len() && (chars[at] == '-' || chars[at] == '_') {
            return Some(at + 1);
        }
    }
    None
}

/// Port of `_STARS_RE.fullmatch` (`\\*{3,}\\S{0,4}`).
fn matches_stars_full(candidate: &str) -> bool {
    let chars: Vec<char> = candidate.chars().collect();
    if !all_no_whitespace(&chars) {
        return false;
    }
    let mut stars = 0usize;
    while stars < chars.len() && chars[stars] == '*' {
        stars += 1;
    }
    stars >= 3 && chars.len() - stars <= 4
}

/// Port of `_ELLIPSIS_MASK_RE.fullmatch` (`\\S{0,8}(?:\\.\\.\\.|…)(?:\\S{4})?`).
fn matches_ellipsis_full(candidate: &str) -> bool {
    let chars: Vec<char> = candidate.chars().collect();
    if !all_no_whitespace(&chars) {
        return false;
    }
    let len = chars.len();
    for at in 0..len {
        let (token_len, found) = if chars[at] == '…' {
            (1usize, true)
        } else if at + 2 < len && chars[at] == '.' && chars[at + 1] == '.' && chars[at + 2] == '.' {
            (3usize, true)
        } else {
            (0usize, false)
        };
        if !found {
            continue;
        }
        let before = at;
        let after = len - at - token_len;
        if before <= 8 && (after == 0 || after == 4) {
            return true;
        }
    }
    false
}

/// Port of `_FENCED_REDACTED_RE.fullmatch`
/// (`(?i)([*#=_-])\\1+\\s*redacted\\s*\\1+`).
fn matches_fenced_redacted_full(candidate: &str) -> bool {
    let chars: Vec<char> = candidate.chars().collect();
    let Some(fence) = chars.first() else {
        return false;
    };
    if !matches!(*fence, '*' | '#' | '=' | '_' | '-') {
        return false;
    }
    let mut at = 0usize;
    while at < chars.len() && chars[at] == *fence {
        at += 1;
    }
    if at < 2 {
        return false;
    }
    while at < chars.len() && chars[at].is_whitespace() {
        at += 1;
    }
    let word: Vec<char> = "redacted".chars().collect();
    if at + word.len() > chars.len()
        || !chars[at..at + word.len()]
            .iter()
            .zip(&word)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        return false;
    }
    at += word.len();
    while at < chars.len() && chars[at].is_whitespace() {
        at += 1;
    }
    let mut trailing = 0usize;
    while at < chars.len() && chars[at] == *fence {
        at += 1;
        trailing += 1;
    }
    trailing >= 1 && at == chars.len()
}

/// Port of `_is_marker_word`: bare mask words, `«redacted…»`/`[redacted` markers
/// and fully-fenced `redacted` values.
pub fn is_marker_word(candidate: &str) -> bool {
    let lowered = candidate.to_lowercase();
    if matches!(
        lowered.as_str(),
        "[redacted]" | "<redacted>" | "(redacted)" | "redacted"
    ) || lowered.starts_with("«redacted")
        || lowered.starts_with("[redacted")
    {
        return true;
    }
    matches_fenced_redacted_full(candidate)
}

/// Port of `_is_bare_mask`: a marker word, or (when `shapes`) a star/ellipsis shape.
pub fn is_bare_mask(candidate: &str, shapes: bool) -> bool {
    if is_marker_word(candidate) {
        return true;
    }
    shapes && (matches_stars_full(candidate) || matches_ellipsis_full(candidate))
}

/// Port of `_is_masked_token`: a bare mask, or a kept vendor/account prefix
/// (`sk-`, `xoxb-`, `123456789:`) followed by a bare mask.
pub fn is_masked_token(candidate: &str, shapes: bool) -> bool {
    if is_bare_mask(candidate, shapes) {
        return true;
    }
    match kept_prefix_end(candidate) {
        Some(end) => is_bare_mask(&char_suffix(candidate, end), shapes),
        None => false,
    }
}

/// Port of `is_redacted_credential_value`: a whole-token redaction/display mask.
pub fn is_redacted_credential_value(value: &Value, shapes: bool) -> bool {
    let candidate = mask_candidate(value);
    if candidate.is_empty() || is_marker_word(&candidate) {
        return !candidate.is_empty();
    }
    candidate
        .split_whitespace()
        .all(|token| is_masked_token(token, shapes))
}

/// Port of `_is_password_name`: the last dotted segment, lowercased with `-`→`_`,
/// is `password`/`passwd`/`passphrase` on its own or after a `_` prefix.
pub fn is_password_name(key: &str) -> bool {
    let leaf = key
        .rsplit('.')
        .next()
        .unwrap_or(key)
        .to_ascii_lowercase()
        .replace('-', "_");
    for word in ["password", "passwd", "passphrase"] {
        if let Some(prefix) = leaf.strip_suffix(word) {
            if prefix.is_empty() || prefix.ends_with('_') {
                return true;
            }
        }
    }
    false
}

/// Port of `_may_be_mask`: worth the write-back check. Passwords may legitimately
/// contain `...`, so any ellipsis on a password name is a candidate.
pub fn may_be_mask(key: &str, value: &Value) -> bool {
    if is_redacted_credential_value(value, true) {
        return true;
    }
    is_password_name(key) && value.as_str().is_some_and(|text| text.contains("..."))
}

/// Port of `_is_mask_write_back` with `_masks_of` injected as `stored_mask_forms`
/// (the union of the display masks of the eligible stored values).
pub fn mask_write_back(key: &str, value: &Value, stored_mask_forms: &[String]) -> bool {
    if !is_password_name(key) {
        return is_redacted_credential_value(value, true);
    }
    if is_redacted_credential_value(value, false) {
        return true;
    }
    let candidate = mask_candidate(value);
    !candidate.is_empty() && stored_mask_forms.contains(&candidate)
}

/// Port of `_list_item_identity`: a list entry's stable location (`[name=…]`,
/// `[id=…]`, `[key=…]`) or `[*]` when none is present. `bool` is accepted because
/// Python treats it as an `int`.
pub fn list_item_identity(item: &Value) -> String {
    if let Some(object) = item.as_object() {
        for field in ["name", "id", "key"] {
            let text = match object.get(field) {
                Some(Value::String(text)) => Some(text.clone()),
                Some(Value::Bool(flag)) => Some(if *flag { "True" } else { "False" }.to_string()),
                Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
                    Some(number.to_string())
                }
                _ => None,
            };
            if let Some(text) = text {
                return format!("[{field}={text}]");
            }
        }
    }
    "[*]".to_string()
}

fn collect_leaves(doc: &Value, path: &[String], where_: &[String], out: &mut Vec<CredentialLeaf>) {
    let items: Vec<(String, String, &Value)> = match doc {
        Value::Object(entries) => entries
            .iter()
            .map(|(key, child)| (key.to_string(), key.to_string(), child))
            .collect(),
        Value::Array(rows) => rows
            .iter()
            .enumerate()
            .map(|(index, child)| (index.to_string(), list_item_identity(child), child))
            .collect(),
        _ => return,
    };
    for (key, location, child) in items {
        if crate::config_secret_display::is_secret_config_key(&key)
            && !child.is_object()
            && !child.is_array()
        {
            let mut full = path.to_vec();
            full.push(key);
            out.push(CredentialLeaf {
                path: full.join("."),
                location: where_.to_vec(),
                value: child.clone(),
            });
        } else {
            let mut full = path.to_vec();
            full.push(key);
            let mut here = where_.to_vec();
            here.push(location);
            collect_leaves(child, &full, &here, out);
        }
    }
}

/// Port of `_credential_leaves`: every scalar credential leaf with its display
/// path and list-index-independent location.
pub fn credential_leaves(doc: &Value) -> Vec<CredentialLeaf> {
    let mut leaves = Vec::new();
    collect_leaves(doc, &[], &[], &mut leaves);
    leaves
}

/// Port of `_holds_mask`: does `value` (or any descendant) look like a mask under
/// its key?
pub fn holds_mask(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(entries) => entries
            .iter()
            .any(|(child_key, child)| holds_mask(child, child_key.as_str())),
        Value::Array(rows) => rows.iter().any(|child| holds_mask(child, key)),
        _ => may_be_mask(key, value),
    }
}

/// Port of `_split_key_path`: split a dotted config key, honoring backslash-escaped
/// dots (`a\\.b` → `a.b`).
pub fn split_key_path(key: &str) -> Vec<String> {
    let chars: Vec<char> = key.chars().collect();
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '\\' && chars.get(index + 1) == Some(&'.') {
            current.push('.');
            index += 2;
            continue;
        }
        if chars[index] == '.' {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(chars[index]);
        }
        index += 1;
    }
    parts.push(current);
    parts
}

/// Pure transform of `_check_non_ascii_credential`: strip non-ASCII glyphs from a
/// credential (HTTP header values must be ASCII). The Python `stderr` warning is
/// intentionally not emitted.
pub fn sanitize_non_ascii_credential(value: &str) -> String {
    if value.is_ascii() {
        return value.to_string();
    }
    value.chars().filter(|ch| ch.is_ascii()).collect()
}

fn masks_for(
    values: &[Value],
    target: &Value,
    table: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let mut masks = Vec::new();
    for old in values {
        if old == target {
            continue;
        }
        if let Some(text) = old.as_str() {
            if let Some(forms) = table.get(text) {
                masks.extend(forms.iter().cloned());
            }
        }
    }
    masks
}

fn bad_paths(
    doc: &Value,
    old_doc: &Value,
    masks_of: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let masked: Vec<CredentialLeaf> = credential_leaves(doc)
        .into_iter()
        .filter(|leaf| may_be_mask(&leaf.path, &leaf.value))
        .collect();
    let mut on_disk: BTreeMap<Vec<String>, Vec<Value>> = BTreeMap::new();
    for leaf in credential_leaves(old_doc) {
        on_disk.entry(leaf.location).or_default().push(leaf.value);
    }
    let mut bad = Vec::new();
    for leaf in masked {
        let olds = on_disk.get(&leaf.location).cloned().unwrap_or_default();
        let new_write = !olds.iter().any(|old| old == &leaf.value);
        if new_write {
            let masks = masks_for(&olds, &leaf.value, masks_of);
            if mask_write_back(&leaf.path, &leaf.value, &masks) {
                bad.push(leaf.path);
            }
        }
    }
    bad
}

fn set_nested(node: &mut Value, parts: &[String], value: &Value) {
    let Some((head, tail)) = parts.split_first() else {
        return;
    };
    if tail.is_empty() {
        if let Value::Object(map) = &mut *node {
            map.insert(head.clone(), value.clone());
        }
        return;
    }
    if node.get(head.as_str()).is_none() {
        if let Value::Object(map) = &mut *node {
            map.insert(head.clone(), Value::Object(Map::new()));
        }
    }
    match node.get_mut(head.as_str()) {
        Some(child) if child.is_object() => set_nested(child, tail, value),
        // Python rebinds `node = {}` when a parent is a scalar: the rest of the
        // write lands in a throwaway dict. Mirror that by writing to a scratch.
        _ => {
            let mut scratch = Value::Object(Map::new());
            set_nested(&mut scratch, tail, value);
        }
    }
}

fn build_sets_doc(sets: &Value) -> Value {
    let mut doc = Value::Object(Map::new());
    let Some(entries) = sets.as_object() else {
        return doc;
    };
    for (dotted, value) in entries {
        set_nested(&mut doc, &split_key_path(dotted), value);
    }
    doc
}

/// Compose the full credential-value verdict over [`CredValueFacts`].
pub fn credential_value_verdict(facts: &CredValueFacts) -> CredValueVerdict {
    let candidate = mask_candidate(&facts.value);
    let password = is_password_name(&facts.key);
    let may = may_be_mask(&facts.key, &facts.value);
    let env_masks = if password {
        masks_for(&facts.stored_env_values, &facts.value, &facts.masks_of)
    } else {
        Vec::new()
    };
    let write_back = mask_write_back(&facts.key, &facts.value, &env_masks);
    let would_refuse_env = may && facts.is_credential_env_name && write_back;

    let leaves = credential_leaves(&facts.new_doc);
    let masked_paths: Vec<String> = leaves
        .iter()
        .filter(|leaf| may_be_mask(&leaf.path, &leaf.value))
        .map(|leaf| leaf.path.clone())
        .collect();
    let config_bad = bad_paths(&facts.new_doc, &facts.old_doc, &facts.masks_of);

    let holds = facts.sets.as_object().is_some_and(|entries| {
        entries
            .iter()
            .any(|(key, value)| holds_mask(value, key.as_str()))
    });
    let sets_doc = build_sets_doc(&facts.sets);
    let sets_bad = bad_paths(&sets_doc, &facts.old_doc, &facts.masks_of);

    CredValueVerdict {
        is_marker_word: is_marker_word(&candidate),
        is_bare_mask: is_bare_mask(&candidate, facts.shapes),
        is_masked_token: is_masked_token(&candidate, facts.shapes),
        is_redacted: is_redacted_credential_value(&facts.value, facts.shapes),
        is_password_name: password,
        may_be_mask: may,
        mask_candidate: candidate,
        is_mask_write_back: write_back,
        would_refuse_env,
        masked_paths,
        bad_paths: config_bad.clone(),
        would_refuse_config: !config_bad.is_empty(),
        holds_mask: holds,
        sets_bad_paths: sets_bad.clone(),
        would_refuse_sets: !sets_bad.is_empty(),
        sanitized: facts
            .value
            .as_str()
            .map(sanitize_non_ascii_credential)
            .unwrap_or_default(),
    }
}
