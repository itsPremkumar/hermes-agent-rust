//! Pure context-file-source manifest helpers (F4-Context).
//!
//! The CPU-bound, no-I/O decision layer of `agent/context_file_sources.py`: the
//! per-file eligibility/shadow/suppress/skip decisions of `list_context_file_sources`,
//! the status->loaded mapping of `_entry`, the empty/unreadable split of
//! `_empty_status`, the threat/overflow verdict of `_loaded_status`, and the
//! plain-text `Context files` renderer. Every input is an injected fact — no
//! filesystem `stat`, home/config lookup, containment walk, threat scan, clock,
//! environment, network or LLM call. Nothing here reads a real context file or
//! touches the truncation-warning ContextVar, so a caller can list the manifest
//! without breaking the per-conversation prompt cache.
//!
//! # What is ported (with source citations)
//!
//! * [`estimate_tokens_rough`] — literal port of `estimate_tokens_rough`
//!   (`agent/model_metadata.py:2346-2363`): CJK/Hangul/Kana code points cost one
//!   token each, everything else is `ceil(UTF-8 bytes / 4)`; ASCII stays O(1).
//! * [`source_entry`] — `_entry` (`context_file_sources.py:38-42`): the manifest
//!   row with `chars`, `est_tokens`, `loaded` and `status`.
//! * `empty_status` — the pure decision of `_empty_status` (`:45-50`): a raw
//!   size of `0` is `empty`, any non-zero size or a failed `stat` is `unreadable`.
//! * `loaded_status` — `_loaded_status` (`:53-58`): an injected threat-scan hit
//!   yields `flagged` (user SOUL.md) / `blocked` (project file); otherwise the
//!   rendered `## label` length against the cap yields `truncated` / `loaded`.
//! * [`source_verdict`] / [`SourceVerdict`] — the decision loop of
//!   `list_context_file_sources` (`:61-99`) over injected discovery facts:
//!   containment refusals become `skipped`, install-tree fallback `suppressed`,
//!   lower-priority kinds `shadowed`, and the user's SOUL.md is a separate
//!   `user_authored` row.
//! * [`render_context_file_lines`] — `render_context_file_lines` (`:118-128`):
//!   the fixed header, glyph/note suffix, label width and comma-grouped token
//!   column, byte-for-byte.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Real I/O and resolution: `_context_cwd_path`, `_project_context_suppressed`,
//!   `discover_context_files`, `get_hermes_home`, `_exists_or_denied` and
//!   `_read_context_file` all touch the filesystem/config. Their outcomes are
//!   injected (`suppressed`, `content: null` = containment refusal, `raw_size`,
//!   `soul.present`) rather than reproduced.
//! * `_scan_for_threats` is a separate side-effecting scan; its boolean result is
//!   injected as `threat_hit`. BOM stripping (`content.lstrip("\\ufeff")`) is
//!   assumed already applied by the injector.
//! * The context-file cap (`_get_context_file_max_chars`) is injected already
//!   resolved as [`SourceFacts::max_chars`]; its derivation lives in
//!   [`crate::prompt_assembly::effective_context_cap`].
//! * Rust `char` cannot hold a lone surrogate, so the `errors="replace"` branch
//!   of the Python estimator is unreachable here; valid UTF-8 always agrees.
//! * Format widths count Unicode scalar values in both languages, but display
//!   width of wide CJK glyphs differs from a terminal's cell width; fixtures use
//!   ASCII labels for the aligned render cases.

use serde_json::Value;

/// `context_file_sources.py:25-35` — the closed status vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceStatus {
    Loaded,
    Truncated,
    Shadowed,
    Blocked,
    Flagged,
    Empty,
    Unreadable,
    Skipped,
    Suppressed,
}

impl SourceStatus {
    /// The Python string value (`context_file_sources.py:25-35`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loaded => "loaded",
            Self::Truncated => "truncated",
            Self::Shadowed => "shadowed",
            Self::Blocked => "blocked",
            Self::Flagged => "flagged",
            Self::Empty => "empty",
            Self::Unreadable => "unreadable",
            Self::Skipped => "skipped",
            Self::Suppressed => "suppressed",
        }
    }

    /// `status in ("loaded", "truncated", "flagged")` from `_entry` (`:41`).
    pub fn is_loaded(self) -> bool {
        matches!(self, Self::Loaded | Self::Truncated | Self::Flagged)
    }

    /// `_STATUS_DISPLAY` glyph and note (`:25-35`).
    pub fn display(self) -> (&'static str, &'static str) {
        match self {
            Self::Loaded => ("\u{2713}", ""),
            Self::Truncated => ("\u{25d0}", "truncated \u{2014} over context_file_max_chars"),
            Self::Shadowed => (
                "\u{25cb}",
                "not loaded \u{2014} higher-priority context type wins",
            ),
            Self::Blocked => (
                "\u{2717}",
                "not loaded \u{2014} blocked by the prompt-injection scan",
            ),
            Self::Flagged => (
                "\u{26a0}",
                "loaded \u{2014} matched prompt-injection pattern(s); review the file",
            ),
            Self::Empty => ("\u{25cb}", "not loaded \u{2014} empty file"),
            Self::Unreadable => ("\u{2717}", "not loaded \u{2014} could not be read"),
            Self::Skipped => (
                "\u{2717}",
                "not loaded \u{2014} resolves outside the project or to a protected file",
            ),
            Self::Suppressed => (
                "\u{25cb}",
                "not loaded \u{2014} cwd fell back to the Hermes install tree",
            ),
        }
    }
}

/// Parse a status string emitted by the Python port.
pub fn parse_status(value: &str) -> Option<SourceStatus> {
    match value {
        "loaded" => Some(SourceStatus::Loaded),
        "truncated" => Some(SourceStatus::Truncated),
        "shadowed" => Some(SourceStatus::Shadowed),
        "blocked" => Some(SourceStatus::Blocked),
        "flagged" => Some(SourceStatus::Flagged),
        "empty" => Some(SourceStatus::Empty),
        "unreadable" => Some(SourceStatus::Unreadable),
        "skipped" => Some(SourceStatus::Skipped),
        "suppressed" => Some(SourceStatus::Suppressed),
        _ => None,
    }
}

/// One discovered context file's injected facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSourceFact {
    /// The context type used for priority/winner shadowing.
    pub kind: String,
    pub label: String,
    pub path: String,
    /// `None` = refused by containment (`content is None` -> `skipped`).
    pub content: Option<String>,
    /// Injected raw `stat().st_size`; `None` = `OSError` (-> `unreadable`).
    pub raw_size: Option<u64>,
    /// Injected `_scan_for_threats` boolean for the content.
    pub threat_hit: bool,
}

impl DiscoveredSourceFact {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            kind: value.get("kind")?.as_str()?.to_string(),
            label: value.get("label")?.as_str()?.to_string(),
            path: value.get("path")?.as_str()?.to_string(),
            content: opt_string(value, "content")?,
            raw_size: opt_u64(value, "raw_size")?,
            threat_hit: value.get("threat_hit")?.as_bool()?,
        })
    }
}

/// Injected facts for the user's `SOUL.md` (always `user_authored`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoulSourceFact {
    /// `_exists_or_denied(soul_path)` outcome.
    pub present: bool,
    pub path: String,
    /// `None` or `Some("")` both collapse to `""` via `or ""` (`:95`).
    pub content: Option<String>,
    pub raw_size: Option<u64>,
    pub threat_hit: bool,
}

impl SoulSourceFact {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            present: value.get("present")?.as_bool()?,
            path: value.get("path")?.as_str()?.to_string(),
            content: opt_string(value, "content")?,
            raw_size: opt_u64(value, "raw_size")?,
            threat_hit: value.get("threat_hit")?.as_bool()?,
        })
    }
}

/// The full injected fact bundle for one manifest computation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFacts {
    pub discovered: Vec<DiscoveredSourceFact>,
    /// `_project_context_suppressed(...)` outcome.
    pub suppressed: bool,
    pub skip_soul: bool,
    pub soul: SoulSourceFact,
    /// Already-resolved `_get_context_file_max_chars(context_length)`.
    pub max_chars: usize,
}

impl SourceFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let discovered = value
            .get("discovered")?
            .as_array()?
            .iter()
            .map(DiscoveredSourceFact::from_value)
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            discovered,
            suppressed: value.get("suppressed")?.as_bool()?,
            skip_soul: value.get("skip_soul")?.as_bool()?,
            soul: SoulSourceFact::from_value(value.get("soul")?)?,
            max_chars: value.get("max_chars")?.as_u64()? as usize,
        })
    }
}

/// A single manifest row — the pure shape of `_entry` (`:38-42`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceVerdict {
    pub label: String,
    pub path: String,
    pub chars: usize,
    pub est_tokens: usize,
    pub loaded: bool,
    pub status: SourceStatus,
}

impl SourceVerdict {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            label: value.get("label")?.as_str()?.to_string(),
            path: value.get("path")?.as_str()?.to_string(),
            chars: value.get("chars")?.as_u64()? as usize,
            est_tokens: value.get("est_tokens")?.as_u64()? as usize,
            loaded: value.get("loaded")?.as_bool()?,
            status: parse_status(value.get("status")?.as_str()?)?,
        })
    }
}

/// `None` for a missing/null field, `Some(None)` for JSON `null`,
/// `Some(Some(s))` for a string.
fn opt_string(value: &Value, key: &str) -> Option<Option<String>> {
    let field = value.get(key)?;
    if field.is_null() {
        Some(None)
    } else {
        Some(Some(field.as_str()?.to_string()))
    }
}

fn opt_u64(value: &Value, key: &str) -> Option<Option<u64>> {
    let field = value.get(key)?;
    if field.is_null() {
        Some(None)
    } else {
        Some(field.as_u64())
    }
}

/// `True` for a CJK/Hangul/Kana code point (`model_metadata.py:2339`).
fn is_cjk_dense(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11ff
            | 0x2e80..=0x9fff
            | 0xa960..=0xa97f
            | 0xac00..=0xd7af
            | 0xf900..=0xfaff
            | 0xff00..=0xffef
    )
}

/// Literal port of `estimate_tokens_rough` (`model_metadata.py:2346-2363`).
pub fn estimate_tokens_rough(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    if text.is_ascii() {
        return text.len().div_ceil(4);
    }
    let mut dense = 0usize;
    let mut stripped_bytes = 0usize;
    for c in text.chars() {
        if is_cjk_dense(c) {
            dense += 1;
        } else {
            stripped_bytes += c.len_utf8();
        }
    }
    dense + stripped_bytes.div_ceil(4)
}

/// Pure decision of `_empty_status` (`:45-50`) from an injected size.
fn empty_status(raw_size: Option<u64>) -> SourceStatus {
    if raw_size == Some(0) {
        SourceStatus::Empty
    } else {
        SourceStatus::Unreadable
    }
}

/// Pure port of `_loaded_status` (`:53-58`) with the scan result injected.
fn loaded_status(
    _content: &str,
    rendered_len: usize,
    max_chars: usize,
    threat_hit: bool,
    user_authored: bool,
) -> SourceStatus {
    if threat_hit {
        if user_authored {
            SourceStatus::Flagged
        } else {
            SourceStatus::Blocked
        }
    } else if rendered_len > max_chars {
        SourceStatus::Truncated
    } else {
        SourceStatus::Loaded
    }
}

/// `len(f"## {label}\n\n{content}")` in code points (`:86`).
fn rendered_len(label: &str, content: &str) -> usize {
    3 + label.chars().count() + 2 + content.chars().count()
}

fn source_entry(label: &str, path: &str, content: &str, status: SourceStatus) -> SourceVerdict {
    SourceVerdict {
        label: label.to_string(),
        path: path.to_string(),
        chars: content.chars().count(),
        est_tokens: estimate_tokens_rough(content),
        loaded: status.is_loaded(),
        status,
    }
}

/// The pure decision loop of `list_context_file_sources` (`:61-99`).
pub fn source_verdict(facts: &SourceFacts) -> Vec<SourceVerdict> {
    let mut sources = Vec::new();
    let mut winner: Option<String> = None;

    for discovered in &facts.discovered {
        let (content, status) = match &discovered.content {
            None => (String::new(), SourceStatus::Skipped),
            Some(content) if content.is_empty() => {
                (String::new(), empty_status(discovered.raw_size))
            }
            Some(content) if facts.suppressed => (content.clone(), SourceStatus::Suppressed),
            Some(content)
                if winner.is_none() || winner.as_deref() == Some(discovered.kind.as_str()) =>
            {
                winner = Some(discovered.kind.clone());
                let status = loaded_status(
                    content,
                    rendered_len(&discovered.label, content),
                    facts.max_chars,
                    discovered.threat_hit,
                    false,
                );
                (content.clone(), status)
            }
            Some(content) => (content.clone(), SourceStatus::Shadowed),
        };
        sources.push(source_entry(
            &discovered.label,
            &discovered.path,
            &content,
            status,
        ));
    }

    if !facts.skip_soul && facts.soul.present {
        let content = facts.soul.content.clone().unwrap_or_default();
        let status = if !content.is_empty() {
            loaded_status(
                &content,
                content.chars().count(),
                facts.max_chars,
                facts.soul.threat_hit,
                true,
            )
        } else {
            empty_status(facts.soul.raw_size)
        };
        sources.push(source_entry("SOUL.md", &facts.soul.path, &content, status));
    }

    sources
}

/// Python `f"{n:,}"` — decimal digits grouped by thousands, then right-padded
/// by the caller to the fixed width of 9.
fn comma_grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Literal port of `render_context_file_lines` (`:118-128`): `[]` for an empty
/// manifest, else the `Context files` header plus one aligned row per source.
pub fn render_context_file_lines(sources: &[SourceVerdict]) -> Vec<String> {
    if sources.is_empty() {
        return Vec::new();
    }
    let width = sources
        .iter()
        .map(|source| source.label.chars().count())
        .max()
        .unwrap_or(0);
    let mut lines = vec!["Context files".to_string()];
    for source in sources {
        let (glyph, note) = source.status.display();
        let suffix = if note.is_empty() {
            String::new()
        } else {
            format!("  ({note})")
        };
        let est = comma_grouped(source.est_tokens);
        lines.push(format!(
            "{glyph} {label:<width$} ~{est:>9} tokens{suffix}",
            label = source.label,
            est = est,
            suffix = suffix,
            width = width,
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> SourceFacts {
        SourceFacts {
            discovered: vec![DiscoveredSourceFact {
                kind: "agents".to_string(),
                label: "AGENTS.md".to_string(),
                path: "/proj/AGENTS.md".to_string(),
                content: Some("# Rules\nBe concise.\n".to_string()),
                raw_size: Some(20),
                threat_hit: false,
            }],
            suppressed: false,
            skip_soul: true,
            soul: SoulSourceFact {
                present: false,
                path: "/home/SOUL.md".to_string(),
                content: None,
                raw_size: None,
                threat_hit: false,
            },
            max_chars: 20_000,
        }
    }

    #[test]
    fn byte_stable_for_identical_inputs() {
        let facts = facts();
        let first = source_verdict(&facts);
        let first_lines = render_context_file_lines(&first);
        for _ in 0..5 {
            assert_eq!(source_verdict(&facts), first);
            assert_eq!(render_context_file_lines(&first), first_lines);
        }
    }

    #[test]
    fn loaded_status_and_entry_map_match_python() {
        let verdicts = source_verdict(&facts());
        assert_eq!(verdicts.len(), 1);
        assert_eq!(verdicts[0].status, SourceStatus::Loaded);
        assert!(verdicts[0].loaded);
        assert_eq!(verdicts[0].chars, 20);
        assert_eq!(verdicts[0].est_tokens, 5);
        assert_eq!(verdicts[0].status.as_str(), "loaded");

        let lines = render_context_file_lines(&verdicts);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "Context files");
        assert!(lines[1].starts_with("\u{2713} AGENTS.md"));
    }

    #[test]
    fn estimate_tokens_rough_handles_ascii_and_cjk() {
        assert_eq!(estimate_tokens_rough(""), 0);
        assert_eq!(estimate_tokens_rough("abcd"), 1);
        assert_eq!(estimate_tokens_rough("a".repeat(9).as_str()), 3);
        assert_eq!(estimate_tokens_rough("你"), 1);
        assert_eq!(estimate_tokens_rough("привет"), 3);
    }

    #[test]
    fn threat_and_overflow_verdicts() {
        let mut facts = facts();
        facts.discovered[0].threat_hit = true;
        assert_eq!(source_verdict(&facts)[0].status, SourceStatus::Blocked);

        facts.discovered[0].threat_hit = false;
        facts.max_chars = 1;
        assert_eq!(source_verdict(&facts)[0].status, SourceStatus::Truncated);
    }

    #[test]
    fn shadow_and_skip_and_soul() {
        let mut facts = facts();
        facts.discovered.push(DiscoveredSourceFact {
            kind: "claude".to_string(),
            label: "CLAUDE.md".to_string(),
            path: "/proj/CLAUDE.md".to_string(),
            content: Some("other kind".to_string()),
            raw_size: Some(10),
            threat_hit: false,
        });
        facts.discovered.push(DiscoveredSourceFact {
            kind: "agents".to_string(),
            label: "nested/AGENTS.md".to_string(),
            path: "/proj/nested/AGENTS.md".to_string(),
            content: None,
            raw_size: None,
            threat_hit: false,
        });
        facts.skip_soul = false;
        facts.soul = SoulSourceFact {
            present: true,
            path: "/home/SOUL.md".to_string(),
            content: Some("who I am".to_string()),
            raw_size: Some(8),
            threat_hit: true,
        };
        let verdicts = source_verdict(&facts);
        assert_eq!(verdicts.len(), 4);
        assert_eq!(verdicts[0].status, SourceStatus::Loaded);
        assert_eq!(verdicts[1].status, SourceStatus::Shadowed);
        assert_eq!(verdicts[2].status, SourceStatus::Skipped);
        assert_eq!(verdicts[3].status, SourceStatus::Flagged);
        assert_eq!(verdicts[3].label, "SOUL.md");
    }
}
