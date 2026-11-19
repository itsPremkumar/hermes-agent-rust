//! Deterministic `SKILL.md` frontmatter parsing, ported from
//! `agent/skill_utils.py::parse_frontmatter` (plus the pure platform gate from
//! `skill_matches_platform_list` and the offer-time activation gates from
//! `skill_matches_environment` / `skill_matches_apps`).
//!
//! The Python source returns an open `dict`, so every top-level key is retained
//! in [`SkillFrontmatter::fields`] rather than being narrowed to a fixed set of
//! named fields. `name()` / `description()` are typed views over that map.
//!
//! # Activation gates (F8-Skill)
//!
//! Python has no single `activation:` frontmatter key: the gates live in three
//! separate keys that [`ActivationGate`] groups together. [`is_activatable`]
//! keeps its original F8.1 behaviour (the pure `platforms:` gate). The new
//! [`is_activated`] combines all three gates over *injected* facts — it never
//! reads `os.environ`, the filesystem, config or the declaration registry.
//! See the note on [`is_activated`] for exactly which Python constructs are
//! approximated.
//!
//! Dependency-light on purpose: the Python loader is ruamel's YAML-1.1 *safe*
//! loader, but `hermes_core` has no YAML crate. This module implements the
//! small block/flow subset used by `SKILL.md` frontmatter. On any construct it
//! cannot parse it reproduces Python's *malformed-YAML fallback* (split each
//! line at its first `:` into a string key/value), which is exactly what
//! `parse_frontmatter` does when `safe_load` raises. See the module-level
//! limitation notes below.

use std::collections::BTreeMap;
use std::fmt;

/// A YAML value as produced by ruamel's safe loader (plain Python types).
#[derive(Debug, Clone, PartialEq)]
pub enum YamlValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<YamlValue>),
    Map(BTreeMap<String, YamlValue>),
}

impl YamlValue {
    /// Python truthiness (`if not platforms:` in the original).
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(n) => *n != 0.0,
            Self::Str(s) => !s.is_empty(),
            Self::Seq(v) => !v.is_empty(),
            Self::Map(m) => !m.is_empty(),
        }
    }

    /// `str(value)` for the scalar types the platform gate may see.
    fn as_python_str(&self) -> String {
        match self {
            Self::Null => "None".to_string(),
            Self::Bool(true) => "True".to_string(),
            Self::Bool(false) => "False".to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(n) => n.to_string(),
            Self::Str(s) => s.clone(),
            Self::Seq(_) | Self::Map(_) => String::new(),
        }
    }

    /// Convert into `serde_json` so dual-run fixtures can be compared byte-for-byte.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Null => serde_json::Value::Null,
            Self::Bool(b) => serde_json::Value::Bool(*b),
            Self::Int(n) => serde_json::Value::Number((*n).into()),
            Self::Float(n) => serde_json::Number::from_f64(*n)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Self::Str(s) => serde_json::Value::String(s.clone()),
            Self::Seq(v) => serde_json::Value::Array(v.iter().map(Self::to_json).collect()),
            Self::Map(m) => {
                let mut obj = serde_json::Map::new();
                for (k, v) in m {
                    obj.insert(k.clone(), v.to_json());
                }
                serde_json::Value::Object(obj)
            }
        }
    }
}

/// Failure mode of [`parse`]. Python returns `({}, original)` when the leading
/// `---` fence has no closing fence; we surface that as this error so the
/// `Result` is meaningful (callers that want the Python tuple can reconstruct
/// it from the input text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    NoFrontmatter,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFrontmatter => f.write_str("no frontmatter fence"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Parsed frontmatter plus the untouched Markdown body.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SkillFrontmatter {
    /// All top-level YAML keys. A `BTreeMap` makes the JSON projection stable.
    pub fields: BTreeMap<String, YamlValue>,
    /// Everything after the closing `---\n` fence (verbatim, including `\r`).
    pub body: String,
}

impl SkillFrontmatter {
    pub fn get(&self, key: &str) -> Option<&YamlValue> {
        self.fields.get(key)
    }

    /// Raw `name:` value (no defaulting — the Python parser does not add one).
    pub fn name(&self) -> Option<&str> {
        match self.get("name") {
            Some(YamlValue::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Mirror of `_normalize_skill_description`: `str(v).strip().strip("'\"")`.
    pub fn description(&self) -> String {
        let Some(raw) = self.get("description").filter(|v| v.is_truthy()) else {
            return String::new();
        };
        raw.as_python_str()
            .trim()
            .trim_matches(|c| c == '\'' || c == '"')
            .to_string()
    }

    /// JSON projection used by the byte-for-byte parity fixtures.
    pub fn to_json(&self) -> serde_json::Value {
        let mut obj = serde_json::Map::new();
        for (k, v) in &self.fields {
            obj.insert(k.clone(), v.to_json());
        }
        serde_json::Value::Object(obj)
    }
}

/// Pure platform gate: mirror of `agent.skill_utils.skill_matches_platform_list`
/// / `skill_matches_platform`. No gate (absent, null, or empty) activates
/// everywhere; `macos`/`linux`/`windows` map to `sys.platform` values.
pub fn is_activatable(frontmatter: &SkillFrontmatter, current_platform: &str) -> bool {
    let Some(platforms) = frontmatter.get("platforms").filter(|v| v.is_truthy()) else {
        return true;
    };
    let values: Vec<&YamlValue> = match platforms {
        YamlValue::Seq(v) => v.iter().collect(),
        other => vec![other],
    };
    values.iter().any(|value| {
        let normalized = value.as_python_str().to_lowercase();
        let normalized = normalized.trim();
        let mapped = match normalized {
            "macos" => "darwin",
            "linux" => "linux",
            "windows" => "win32",
            other => other,
        };
        current_platform.starts_with(mapped)
    })
}

/// The three frontmatter keys the Python offer-time filters read, grouped as
/// one deterministic gate. Python has no single `activation:` key:
///
/// * `platforms:`  -> `skill_matches_platform`  (hard OS gate)
/// * `environments:` -> `skill_matches_environment` (offer-time)
/// * `requires_apps:` -> `skill_matches_apps` (offer-time)
///
/// An empty field means "no constraint" (activates everywhere), matching
/// Python's `if not ...: return True` early exits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivationGate {
    /// Declared host platforms. OR: any one may match.
    pub platforms: Vec<String>,
    /// Declared runtime environments. OR: any one may be active.
    pub env: Vec<String>,
    /// Declared required apps. AND: every one must be available.
    pub app: Vec<String>,
}

impl ActivationGate {
    /// Read the three gate keys out of an already-parsed frontmatter map.
    /// A scalar value is wrapped into a one-element list, as the Python gates do.
    pub fn from_frontmatter(frontmatter: &SkillFrontmatter) -> Self {
        Self {
            platforms: string_list(frontmatter.get("platforms")),
            env: string_list(frontmatter.get("environments")),
            app: string_list(frontmatter.get("requires_apps")),
        }
    }
}

/// Scalar-or-sequence frontmatter value as a list of Python-string scalars.
fn string_list(value: Option<&YamlValue>) -> Vec<String> {
    let Some(value) = value.filter(|v| v.is_truthy()) else {
        return Vec::new();
    };
    match value {
        YamlValue::Seq(items) => items.iter().map(YamlValue::as_python_str).collect(),
        other => vec![other.as_python_str()],
    }
}

/// The pure `platforms:` gate. Mirrors the body of the unchanged
/// [`is_activatable`]; tests prove both agree on their shared dimension.
fn platform_matches(platforms: &[String], current_platform: &str) -> bool {
    if platforms.is_empty() {
        return true;
    }
    platforms.iter().any(|value| {
        let normalized = value.trim().to_lowercase();
        let mapped = match normalized.as_str() {
            "macos" => "darwin",
            "linux" => "linux",
            "windows" => "win32",
            other => other,
        };
        current_platform.starts_with(mapped)
    })
}

/// Offer-time `environments:` gate with injected facts.
///
/// Approximation of `agent.skill_utils.skill_matches_environment`: the real
/// function calls `_detect_environment`, which reads `os.getenv` (kanban),
/// `is_container()` (docker) and the filesystem (s6), and FAILS OPEN for any
/// unknown tag. We inject the detector verdict through `env_keys` and keep the
/// fail-open rule; no live fact is ever read here. Only the three built-in
/// detectors are gated by injected facts, so an unknown declared tag (e.g.
/// `vault`) still passes regardless of `env_keys`, exactly as in Python.
fn env_gate(env: &[String], env_keys: &[String]) -> bool {
    if env.is_empty() {
        return true;
    }
    env.iter().any(|tag| {
        let tag = tag.trim().to_lowercase();
        if tag.is_empty() {
            return false;
        }
        match tag.as_str() {
            "kanban" | "docker" | "s6" => {
                env_keys.iter().any(|key| key.trim().to_lowercase() == tag)
            }
            _ => true,
        }
    })
}

/// Offer-time `requires_apps:` gate with injected facts.
///
/// Approximation of `agent.skill_utils.skill_matches_apps`: the real function
/// resolves every declared name through `hermes_platform.declaration.lookup`
/// and requires `availability(decl).offerable`, failing CLOSED for an unknown
/// name. The single injected `app` stands in for the set of currently
/// available/offerable apps, so a multi-app gate passes only when every
/// declared name equals that one app — preserving Python's AND semantics under
/// a one-fact signature. No declaration registry is consulted here.
fn app_gate(app: &[String], available_app: &str) -> bool {
    if app.is_empty() {
        return true;
    }
    let available = available_app.trim();
    app.iter().all(|required| {
        let required = required.trim();
        !required.is_empty() && !available.is_empty() && required == available
    })
}

/// Combined activation decision over injected facts (never reads live state).
///
/// `platform` is the current `sys.platform` value, `env_keys` are the active
/// environment tags, and `app` is the single available app name (empty for
/// none). Each declared gate is honoured as in Python: platforms and
/// environments are OR, apps are AND, and the three gates combine with AND —
/// the same conjunction used by `agent.skill_commands.py`.
///
/// PARTIAL by design: the environment and app gates approximate Python's
/// live detectors / declaration registry with injected facts; only the
/// platform gate is fully pure. See [`env_gate`] and [`app_gate`].
pub fn is_activated(gate: &ActivationGate, platform: &str, env_keys: &[String], app: &str) -> bool {
    platform_matches(&gate.platforms, platform)
        && env_gate(&gate.env, env_keys)
        && app_gate(&gate.app, app)
}

/// Parse a `SKILL.md` text exactly as `agent.skill_utils.parse_frontmatter` does.
pub fn parse(text: &str) -> Result<SkillFrontmatter, ParseError> {
    let content = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some((yaml_content, body)) = split_fence(content) else {
        return Err(ParseError::NoFrontmatter);
    };
    let fields = match parse_yaml_document(&yaml_content) {
        Ok(Some(map)) => map,
        // A valid YAML scalar/sequence at the top level is not a dict: Python
        // keeps the empty dict and does NOT run the line-splitting fallback.
        Ok(None) => BTreeMap::new(),
        // safe_load raised -> Python's `except Exception` fallback.
        Err(()) => fallback_key_values(&yaml_content),
    };
    Ok(SkillFrontmatter { fields, body })
}

/// Reproduce `re.search(r"\n---\s*\n", content[3:])` and the slice arithmetic in
/// `parse_frontmatter`. Greedy `\s*` backtracks to the last `\n` in the
/// whitespace run: trailing spaces before it are swallowed by the fence, while
/// anything after it (including leading body indentation) stays in the body.
fn split_fence(content: &str) -> Option<(String, String)> {
    if !content.starts_with("---") {
        return None;
    }
    let rest = &content[3..];
    for (start, _) in rest.match_indices("\n---") {
        let after = start + 4;
        let mut last_newline_end = None;
        for (offset, ch) in rest[after..].char_indices() {
            if !ch.is_whitespace() {
                break;
            }
            if ch == '\n' {
                // Greedy `\s*` backtracks to the LAST newline in the run, so
                // whitespace after it belongs to the body, not the fence.
                last_newline_end = Some(after + offset + 1);
            }
        }
        if let Some(match_end) = last_newline_end {
            let yaml = content[3..3 + start].to_string();
            let body = content[3 + match_end..].to_string();
            return Some((yaml, body));
        }
    }
    None
}

/// Python's `except Exception` path: `yaml_content.strip().split("\n")`, then
/// split each line that contains `:` at its first colon and trim both halves.
fn fallback_key_values(yaml_content: &str) -> BTreeMap<String, YamlValue> {
    let mut out = BTreeMap::new();
    for line in yaml_content.trim().split('\n') {
        if let Some(colon) = line.find(':') {
            out.insert(
                line[..colon].trim().to_string(),
                YamlValue::Str(line[colon + 1..].trim().to_string()),
            );
        }
    }
    out
}

#[derive(Clone)]
struct Line {
    indent: usize,
    text: String,
}

fn significant_lines(s: &str) -> Vec<Line> {
    s.split('\n')
        .filter_map(|raw| {
            let raw = raw.strip_suffix('\r').unwrap_or(raw);
            let indent = raw.bytes().take_while(|b| *b == b' ').count();
            let text = raw[indent..].to_string();
            if text.trim().is_empty() || text.starts_with('#') {
                None
            } else {
                Some(Line { indent, text })
            }
        })
        .collect()
}

/// `Ok(Some(map))`: a mapping (Python `isinstance(parsed, dict)`).
/// `Ok(None)`: a valid scalar/sequence document (Python discards it).
/// `Err(())`: unsupported/invalid YAML -> Python's exception fallback.
fn parse_yaml_document(s: &str) -> Result<Option<BTreeMap<String, YamlValue>>, ()> {
    let lines = significant_lines(s);
    let Some(first) = lines.first() else {
        return Ok(Some(BTreeMap::new()));
    };
    if first.indent != 0 {
        return Err(());
    }
    if first.text.starts_with('-') {
        return Ok(None);
    }
    if find_mapping_colon(&first.text).is_none() {
        return Ok(None);
    }
    let mut idx = 0;
    let map = parse_map(&lines, &mut idx, 0)?;
    if idx != lines.len() {
        return Err(());
    }
    Ok(Some(map))
}

fn find_mapping_colon(s: &str) -> Option<usize> {
    s.find(':')
}

fn parse_map(
    lines: &[Line],
    idx: &mut usize,
    indent: usize,
) -> Result<BTreeMap<String, YamlValue>, ()> {
    let mut out = BTreeMap::new();
    while *idx < lines.len() {
        let line = &lines[*idx];
        if line.indent < indent {
            break;
        }
        if line.indent > indent || line.text.starts_with('-') {
            return Err(());
        }
        let colon = find_mapping_colon(&line.text).ok_or(())?;
        let key = parse_key(line.text[..colon].trim())?;
        let rest = line.text[colon + 1..].trim();
        *idx += 1;
        let value = if rest.is_empty() {
            parse_nested(lines, idx, indent)?
        } else {
            parse_scalar(rest)?
        };
        out.insert(key, value);
    }
    Ok(out)
}

/// Parse the block that belongs to an empty `key:` (a nested map or sequence).
fn parse_nested(lines: &[Line], idx: &mut usize, parent_indent: usize) -> Result<YamlValue, ()> {
    let Some(next) = lines.get(*idx) else {
        return Ok(YamlValue::Null);
    };
    if next.indent <= parent_indent {
        return Ok(YamlValue::Null);
    }
    let child_indent = next.indent;
    if next.text.starts_with('-') {
        Ok(YamlValue::Seq(parse_seq(lines, idx, child_indent)?))
    } else {
        Ok(YamlValue::Map(parse_map(lines, idx, child_indent)?))
    }
}

fn parse_seq(lines: &[Line], idx: &mut usize, indent: usize) -> Result<Vec<YamlValue>, ()> {
    let mut out = Vec::new();
    while *idx < lines.len() {
        let line = &lines[*idx];
        if line.indent < indent {
            break;
        }
        if line.indent > indent || !line.text.starts_with('-') {
            return Err(());
        }
        let item = line.text[1..].trim();
        // Inline `- key: value` mappings are not part of the supported subset.
        if find_mapping_colon(item).is_some() {
            return Err(());
        }
        *idx += 1;
        let value = if item.is_empty() {
            parse_nested(lines, idx, indent)?
        } else {
            parse_scalar(item)?
        };
        out.push(value);
    }
    Ok(out)
}

fn parse_key(s: &str) -> Result<String, ()> {
    match parse_scalar(s)? {
        YamlValue::Str(v) => Ok(v),
        YamlValue::Int(n) => Ok(n.to_string()),
        YamlValue::Bool(b) => Ok(if b { "True" } else { "False" }.to_string()),
        _ => Err(()),
    }
}

fn parse_scalar(s: &str) -> Result<YamlValue, ()> {
    let t = s.trim();
    if t.is_empty() || t == "~" || t.eq_ignore_ascii_case("null") {
        return Ok(YamlValue::Null);
    }
    if t.starts_with('\'') {
        let inner = t
            .strip_prefix('\'')
            .and_then(|v| v.strip_suffix('\''))
            .ok_or(())?;
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                if chars.clone().next() == Some('\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    return Err(());
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(YamlValue::Str(out));
    }
    if t.starts_with('"') {
        let inner = t
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .ok_or(())?;
        return Ok(YamlValue::Str(unescape_double(inner)?));
    }
    if t.starts_with('[') {
        let inner = t
            .strip_prefix('[')
            .and_then(|v| v.strip_suffix(']'))
            .ok_or(())?;
        let items = split_flow_items(inner)?;
        return Ok(YamlValue::Seq(
            items
                .into_iter()
                .map(parse_scalar)
                .collect::<Result<Vec<_>, ()>>()?,
        ));
    }
    if t.starts_with('{') {
        let inner = t
            .strip_prefix('{')
            .and_then(|v| v.strip_suffix('}'))
            .ok_or(())?;
        let mut out = BTreeMap::new();
        for item in split_flow_items(inner)? {
            let colon = find_mapping_colon(item).ok_or(())?;
            out.insert(
                parse_key(item[..colon].trim())?,
                parse_scalar(item[colon + 1..].trim())?,
            );
        }
        return Ok(YamlValue::Map(out));
    }
    // Constructs handled by ruamel but outside this small subset. Signal a
    // parse error so the caller uses Python's line-splitting fallback.
    if t.starts_with('&')
        || t.starts_with('*')
        || t.starts_with('!')
        || t.starts_with('|')
        || t.starts_with('>')
    {
        return Err(());
    }
    if t.starts_with('#') {
        return Ok(YamlValue::Null);
    }
    let plain = strip_inline_comment(t);
    let lower = plain.to_ascii_lowercase();
    match lower.as_str() {
        "true" | "yes" | "on" => return Ok(YamlValue::Bool(true)),
        "false" | "no" | "off" => return Ok(YamlValue::Bool(false)),
        _ => {}
    }
    if let Ok(n) = plain.parse::<i64>() {
        return Ok(YamlValue::Int(n));
    }
    if (plain.contains('.') || plain.contains('e') || plain.contains('E'))
        && plain.parse::<f64>().is_ok()
    {
        return Ok(YamlValue::Float(plain.parse::<f64>().map_err(|_| ())?));
    }
    Ok(YamlValue::Str(plain.to_string()))
}

fn strip_inline_comment(s: &str) -> &str {
    for (i, _) in s.match_indices('#') {
        if i > 0 && s.as_bytes()[i - 1].is_ascii_whitespace() {
            return s[..i].trim_end();
        }
    }
    s.trim_end()
}

fn unescape_double(inner: &str) -> Result<String, ()> {
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next().ok_or(())? {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            '/' => out.push('/'),
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'u' => {
                let hex: String = (0..4)
                    .map(|_| chars.next().ok_or(()))
                    .collect::<Result<_, ()>>()?;
                let code = u32::from_str_radix(&hex, 16).map_err(|_| ())?;
                out.push(char::from_u32(code).ok_or(())?);
            }
            _ => return Err(()),
        }
    }
    Ok(out)
}

fn split_flow_items(inner: &str) -> Result<Vec<&str>, ()> {
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in inner.char_indices() {
        if let Some(q) = quote {
            if q == '"' && escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '[' | '{' => depth += 1,
            ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
            }
            ',' if depth == 0 => {
                items.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if quote.is_some() || depth != 0 {
        return Err(());
    }
    items.push(&inner[start..]);
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_fence_is_an_error() {
        assert_eq!(parse("# plain"), Err(ParseError::NoFrontmatter));
    }

    #[test]
    fn name_and_description_views() {
        let fm =
            parse("---\nname: pdf\ndescription: \" Read PDFs. \"\n---\nbody\n").unwrap_or_default();
        assert_eq!(fm.name(), Some("pdf"));
        assert_eq!(fm.description(), "Read PDFs.");
    }

    #[test]
    fn platform_gate() {
        let all = SkillFrontmatter::default();
        assert!(is_activatable(&all, "win32"));
        let fm = parse("---\nplatforms: [macos, linux]\n---\n").unwrap_or_default();
        assert!(is_activatable(&fm, "darwin"));
        assert!(is_activatable(&fm, "linux_x64"));
        assert!(!is_activatable(&fm, "win32"));
    }

    #[test]
    fn body_indentation_after_fence_is_preserved() {
        let fm = parse("---\nname: x\n--- \n  indented body\n").unwrap_or_default();
        assert_eq!(fm.body, "  indented body\n");
    }

    #[test]
    fn malformed_yaml_uses_line_split_fallback() {
        let fm =
            parse("---\nname: broken\ndescription: \"unclosed\n---\nbody\n").unwrap_or_default();
        assert_eq!(fm.get("name"), Some(&YamlValue::Str("broken".to_string())));
        assert_eq!(
            fm.get("description"),
            Some(&YamlValue::Str("\"unclosed".to_string()))
        );
    }

    #[test]
    fn activation_gate_matches_platform_gate_where_they_overlap() {
        // With no env/app constraints the new combined path must agree with
        // the original F8.1 `is_activatable` on every canonical platform.
        let texts = [
            "---\nname: any\n---\n",
            "---\nplatforms: [macos, windows]\n---\n",
            "---\nplatforms: [macos, linux]\n---\n",
            "---\nplatforms: linux\n---\n",
            "---\nplatforms: []\n---\n",
        ];
        for platform in ["win32", "darwin", "linux_x64"] {
            for text in texts {
                let fm = parse(text).unwrap_or_default();
                let gate = ActivationGate::from_frontmatter(&fm);
                assert!(
                    gate.env.is_empty() && gate.app.is_empty(),
                    "fixture has no env/app"
                );
                assert_eq!(
                    is_activatable(&fm, platform),
                    platform_matches(&gate.platforms, platform),
                    "platform gate disagrees for {text:?} on {platform}"
                );
                assert_eq!(
                    is_activatable(&fm, platform),
                    is_activated(&gate, platform, &[], ""),
                    "is_activated disagrees for {text:?} on {platform}"
                );
            }
        }
    }

    #[test]
    fn activation_gate_reads_all_three_frontmatter_keys() {
        let fm = parse(
            "---\nplatforms: [macos, windows]\nenvironments: [docker]\nrequires_apps: [gmail]\n---\n",
        )
        .unwrap_or_default();
        let gate = ActivationGate::from_frontmatter(&fm);
        assert_eq!(gate.platforms, ["macos", "windows"]);
        assert_eq!(gate.env, ["docker"]);
        assert_eq!(gate.app, ["gmail"]);
        // All gates satisfied by the injected facts.
        let env_keys = vec!["docker".to_string()];
        assert!(is_activated(&gate, "win32", &env_keys, "gmail"));
        // Every dimension can block the combined gate on its own.
        assert!(!is_activated(&gate, "linux", &env_keys, "gmail"));
        assert!(!is_activated(&gate, "win32", &[], "gmail"));
        assert!(!is_activated(&gate, "win32", &env_keys, "drive"));
    }
}
