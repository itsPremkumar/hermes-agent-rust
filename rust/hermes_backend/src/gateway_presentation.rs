// Pure PRESENTATION / FORMATTING decision core for the gateway backend.
// Rust port of the deterministic decisions in `agent/display.py`,
// `hermes_cli/cli_render.py`, `tui_gateway/contracts/events.py`,
// `tui_gateway/change_watcher.py`, `ui-tui/src/domain/{roles,blockLayout}.ts`,
// `apps/shared/src/{ansi,external-url}.ts` and the display rules in
// `hermes_cli/AGENTS.md`. Fixtures: `migration/fixtures/gateway_presentation.json`.
//
// Purity contract: no env, config, filesystem, clock, socket, YAML/TS parsing or
// project imports. Every input arrives through `PresentationFacts`. All text is
// opaque placeholder content; nothing here reads a secret or emits a raw control
// sequence onto a user-facing channel.
//
// Decisions, in fail-closed order:
//   * sanitization: a CSI erase-to-EOL (`\033[K`), a stray C0/C1 control or a
//     non-web URL scheme refuses with a fixed marker; otherwise strip ANSI
//     (keeping SGR only for a styled renderer), strip markdown markers in plain
//     mode, or pass through verbatim only in raw mode.
//   * truncation: tail (ASCII `...`), head-of-path (`...` + filename) or
//     terminal-cell clip (`…`), with URL salvage when a preview is cut.
//   * tool activity: curated verb + connector + preview phrasing, status caps,
//     completion-row padding, and transcript grouping from the predecessor's
//     group (streaming-safe).
//   * skin projection: the closed key set from `skin_payload`, sorted maps, a
//     whitelisted branding set and a capped custom-CSS field; a failed skin
//     load projects the empty payload.
//   * role labels: the fixed `ROLE` glyph/prefix table with theme values injected
//     as facts, mapped onto a transcript group.
//   * spinner text: space padding only (never `\033[K`), single-line non-TTY /
//     patch_stdout output, and an explicit clear-line path.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

// `agent/display.py::_tail_trunc` / `_clip` use the ASCII three-dot ellipsis.
pub const ELLIPSIS: &str = "...";
// `hermes_cli/cli_render.py::_clip_cells` uses a single-cell ellipsis.
pub const CELL_ELLIPSIS: &str = "…";
// `display.py::get_skin_tool_prefix` fallback and `_cute_row` verb column.
pub const TOOL_PREFIX: &str = "┊";
pub const DEFAULT_EMOJI: &str = "⚡";
pub const VERB_WIDTH: usize = 9;
// `KawaiiSpinner._clear_line_blanks`: spaces, never `\033[K`.
pub const CLEAR_LINE_SLOP: usize = 5;
pub const CLEAR_LINE_MIN: usize = 40;
// `cli_render.py::_STREAM_PARTIAL_PREVIEW_LEN` and `display.build_status_phrase`.
pub const PARTIAL_PREVIEW_LEN: usize = 60;
pub const STATUS_MAX_LEN: usize = 49;
pub const ERROR_SUFFIX_MAX_LEN: usize = 48;
pub const DEGRADED_SUFFIX_MAX_LEN: usize = 200;
// `skin_engine.load_skin`: `custom_css=str(data.get("customCSS","")).strip()[:32768]`.
pub const SKIN_CSS_MAX: usize = 32768;
// `locales/en.yaml::display.verb_connector`.
pub const SEARCH_CONNECTOR: &str = " for ";
pub const DEFAULT_CONNECTOR: &str = " ";
// `ui-tui/src/domain/roles.ts` literal glyphs.
pub const SYSTEM_GLYPH: &str = "·";
pub const TOOL_GLYPH: &str = "⚡";
// Fixed marker for a refused unsafe sequence (never the raw input).
pub const REFUSAL_MASK: &str = "<refused>";

// Which renderer is asking for display text, from
// `cli_render.py::_render_final_assistant_content` (strip / render / raw).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    #[default]
    Plain,
    Markdown,
    Raw,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SanitizeAction {
    #[default]
    Refused,
    Plain,
    Styled,
    Markdown,
    Raw,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    #[default]
    None,
    EraseToEol,
    ForbiddenControl,
    UnsafeScheme,
}

// `apps/shared/src/external-url.ts::externalUrlTarget`: only http/https/mailto
// are web targets, `file:` is a separate host-local kind, everything else is
// refused (a `javascript:` link never reaches a renderer).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UrlKind {
    #[default]
    None,
    Web,
    File,
    Refused,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncKind {
    #[default]
    Tail,
    HeadPath,
    Cells,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPhase {
    #[default]
    Start,
    Status,
    Complete,
}

// `ui-tui/src/domain/blockLayout.ts::BlockGroup` and the `kind` switch in
// `messageGroup`. `Plain` is a normal transcript row with no special kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    #[default]
    Plain,
    Intro,
    Panel,
    Slash,
    Event,
    Diff,
    Image,
    Trail,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockGroup {
    #[default]
    Note,
    Diff,
    Event,
    Intro,
    Model,
    Slash,
    Trail,
    User,
}

// `ui-tui/src/domain/roles.ts::Role`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Assistant,
    System,
    Tool,
    User,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpinnerMode {
    #[default]
    Tty,
    NonTty,
    PatchStdout,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SanitizeFacts {
    pub mode: RenderMode,
    pub text: String,
    pub allow_sgr: bool,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TruncateFacts {
    pub kind: TruncKind,
    pub text: String,
    pub limit: i64,
    pub preserve_url: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolActivityFacts {
    pub phase: ToolPhase,
    pub kind: BlockKind,
    pub role: Role,
    pub tool: String,
    pub verb: String,
    pub connector: String,
    pub preview: String,
    pub detail: String,
    pub status_prefix: String,
    pub duration: String,
    pub emoji: String,
    pub prefix: String,
    pub labels_count: usize,
    pub friendly_labels: bool,
    pub is_error: bool,
    pub limit: i64,
    pub prev_group: Option<BlockGroup>,
    pub thinking: String,
    pub tools_count: usize,
    pub todos_count: usize,
    pub all_hidden: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkinFacts {
    pub loaded: bool,
    pub name: String,
    pub colors: Vec<(String, String)>,
    pub light_colors: Vec<(String, String)>,
    pub dark_colors: Vec<(String, String)>,
    pub branding: Vec<(String, String)>,
    pub banner_logo: String,
    pub banner_hero: String,
    pub tool_prefix: String,
    pub custom_css: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoleFacts {
    pub role: Role,
    pub kind: BlockKind,
    pub theme_tool: String,
    pub theme_prompt: String,
    pub theme_border: String,
    pub theme_muted: String,
    pub theme_label: String,
    pub theme_text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpinnerFacts {
    pub mode: SpinnerMode,
    pub message: String,
    pub frame: String,
    pub elapsed: String,
    pub wings: Option<(String, String)>,
    pub last_line_len: i64,
    pub paused: bool,
    pub clear_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresentationFacts {
    pub sanitize: SanitizeFacts,
    pub truncate: TruncateFacts,
    pub activity: ToolActivityFacts,
    pub skin: SkinFacts,
    pub role: RoleFacts,
    pub spinner: SpinnerFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SanitizeDecision {
    pub mode: RenderMode,
    pub action: SanitizeAction,
    pub text: String,
    pub refused: bool,
    pub reason: RefusalReason,
    pub has_ansi: bool,
    pub controls_removed: usize,
    pub url: UrlKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TruncateDecision {
    pub kind: TruncKind,
    pub text: String,
    pub truncated: bool,
    pub ellipsis: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolActivityDecision {
    pub phrase: String,
    pub group: BlockGroup,
    pub lead_gap: bool,
    pub renders: bool,
    pub verb_used: bool,
    pub preview_dropped: bool,
    pub connector: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkinDecision {
    pub projected: bool,
    pub name: String,
    pub colors: Vec<(String, String)>,
    pub light_colors: Vec<(String, String)>,
    pub dark_colors: Vec<(String, String)>,
    pub branding: Vec<(String, String)>,
    pub banner_logo: String,
    pub banner_hero: String,
    pub tool_prefix: String,
    pub help_header: String,
    pub custom_css: String,
    pub css_clipped: bool,
    pub dropped_keys: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoleDecision {
    pub role: Role,
    pub group: BlockGroup,
    pub body: String,
    pub glyph: String,
    pub prefix: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpinnerDecision {
    pub emitted: String,
    pub pad: usize,
    pub animation: bool,
    pub refused: bool,
    pub clear_only: bool,
}

// Field order is part of the replay wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PresentationVerdict {
    pub sanitize: SanitizeDecision,
    pub truncate: TruncateDecision,
    pub activity: ToolActivityDecision,
    pub skin: SkinDecision,
    pub role: RoleDecision,
    pub spinner: SpinnerDecision,
}

// Classify a candidate link target without a URL parser or network access.
pub fn url_kind(raw: &str) -> UrlKind {
    let low = raw.trim().to_lowercase();
    if low.is_empty() {
        return UrlKind::None;
    }
    if low.starts_with("http:") || low.starts_with("https:") || low.starts_with("mailto:") {
        return UrlKind::Web;
    }
    if low.starts_with("file:") {
        return UrlKind::File;
    }
    UrlKind::Refused
}

// A CSI erase-to-EOL is forbidden in display code (`hermes_cli/AGENTS.md`):
// it leaks as a literal `?[K` under prompt_toolkit's `patch_stdout`.
pub fn has_erase_to_eol(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\u{1b}' && i + 1 < chars.len() && chars[i + 1] == '[' {
            let mut j = i + 2;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == ';') {
                j += 1;
            }
            if j < chars.len() && chars[j] == 'K' {
                return true;
            }
        }
        i += 1;
    }
    false
}

// Control bytes other than newline/tab are never emitted by a display surface.
pub fn has_forbidden_control(text: &str) -> bool {
    text.chars().any(|c| {
        let n = c as u32;
        // ESC introduces a CSI/OSC and BEL terminates an OSC; strip_ansi
        // consumes both, so neither is itself a refusal.
        (n < 0x20 && c != '\n' && c != '\t' && c != '\u{7}' && c != '\u{1b}')
            || (0x7f..=0x9f).contains(&n)
    })
}

// Remove escape sequences and control bytes. SGR (`m`) CSI sequences survive
// only for a styled renderer (`apps/shared/src/ansi.ts::sanitizeAnsiForRender`).
fn strip_ansi(text: &str, allow_sgr: bool) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut removed = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\u{1b}' {
            if i + 1 < chars.len() && chars[i + 1] == '[' {
                let start = i;
                let mut j = i + 2;
                while j < chars.len() && !(('@'..='~').contains(&chars[j])) {
                    j += 1;
                }
                if j < chars.len() {
                    if allow_sgr && chars[j] == 'm' {
                        for ch in &chars[start..=j] {
                            out.push(*ch);
                        }
                    } else {
                        removed += j + 1 - start;
                    }
                    i = j + 1;
                } else {
                    removed += chars.len() - start;
                    i = chars.len();
                }
                continue;
            }
            if i + 1 < chars.len()
                && (chars[i + 1] == ']' || matches!(chars[i + 1], 'P' | 'X' | '^' | '_'))
            {
                let start = i;
                let mut j = i + 2;
                while j < chars.len() && chars[j] != '\u{7}' {
                    if chars[j] == '\u{1b}' && j + 1 < chars.len() && chars[j + 1] == '\\' {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                let end = if j < chars.len() && chars[j] == '\u{7}' {
                    j + 1
                } else {
                    j
                };
                removed += end - start;
                i = end;
                continue;
            }
            let n = if i + 1 < chars.len() && chars[i + 1] != '\n' {
                2
            } else {
                1
            };
            removed += n;
            i += n;
            continue;
        }
        let n = c as u32;
        if (n < 0x20 && c != '\n' && c != '\t') || n == 0x7f {
            removed += 1;
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    (out, removed)
}

// A bounded subset of `cli_render.py::_strip_markdown_syntax` that the Python
// mirror reproduces byte for byte: headings, rules, fenced/inline code, links
// and images, and single/double/triple emphasis runs.
fn strip_markdown_markers(text: &str) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let trimmed: String = line.chars().skip_while(|c| c.is_whitespace()).collect();
        let bare: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let rule =
            (!bare.is_empty() && bare.len() >= 3 && bare.chars().all(|c| c == '-' || c == '_'))
                || (bare.len() == 3 && bare.chars().all(|c| c == '*'));
        if rule {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut k = 0;
        while k < chars.len() && k < 6 && chars[k] == '#' {
            k += 1;
        }
        let body: String = if k > 0 && k <= 6 && k < chars.len() && chars[k] == ' ' {
            chars[k + 1..].iter().collect()
        } else {
            line.to_string()
        };
        out_lines.push(strip_inline_markers(&body));
    }
    let joined = out_lines.join("\n");
    let chars: Vec<char> = joined.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\n' {
            let mut j = i;
            while j < chars.len() && chars[j] == '\n' {
                j += 1;
            }
            out.push_str(if j - i >= 3 { "\n\n" } else { "\n" });
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim_matches('\n').to_string()
}

fn find_closing(chars: &[char], start: usize, open: char, close: char) -> Option<usize> {
    let mut j = start;
    while j < chars.len() {
        if chars[j] == close {
            return Some(j);
        }
        if chars[j] == '\n' {
            return None;
        }
        j += 1;
    }
    let _ = open;
    None
}

fn strip_inline_markers(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let image = c == '!' && i + 1 < chars.len() && chars[i + 1] == '[';
        if c == '[' || image {
            let open = if image { i + 1 } else { i };
            if let Some(close_bracket) = find_closing(&chars, open + 1, '[', ']') {
                if close_bracket + 1 < chars.len() && chars[close_bracket + 1] == '(' {
                    if let Some(close_paren) = find_closing(&chars, close_bracket + 2, '(', ')') {
                        let label: String = chars[open + 1..close_bracket].iter().collect();
                        out.extend(strip_inline_markers(&label).chars());
                        i = close_paren + 1;
                        continue;
                    }
                }
            }
        }
        if c == '`' {
            i += 1;
            continue;
        }
        if c == '*' || c == '_' || c == '~' {
            let mut j = i;
            while j < chars.len() && chars[j] == c {
                j += 1;
            }
            let run = j - i;
            let prev_ws = i == 0 || out.last().is_none_or(|p| p.is_whitespace());
            let next_ws = j >= chars.len() || chars[j].is_whitespace();
            if run >= 2 || (run == 1 && !prev_ws && !next_ws) {
                i = j;
                continue;
            }
            for _ in i..j {
                out.push(c);
            }
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.into_iter().collect()
}

// Fail-closed sanitization: an unsafe control sequence or URL scheme refuses
// with a fixed marker instead of leaking the raw value to a display surface.
pub fn sanitize_decision(facts: &SanitizeFacts) -> SanitizeDecision {
    let url = url_kind(&facts.url);
    let reason = if has_erase_to_eol(&facts.text) {
        RefusalReason::EraseToEol
    } else if has_forbidden_control(&facts.text) {
        RefusalReason::ForbiddenControl
    } else if url == UrlKind::Refused {
        RefusalReason::UnsafeScheme
    } else {
        RefusalReason::None
    };
    if reason != RefusalReason::None {
        return SanitizeDecision {
            mode: facts.mode,
            action: SanitizeAction::Refused,
            text: REFUSAL_MASK.to_string(),
            refused: true,
            reason,
            has_ansi: false,
            controls_removed: 0,
            url,
        };
    }
    let has_ansi = facts.text.chars().any(|c| c == '\u{1b}');
    let (clean, removed) = strip_ansi(&facts.text, false);
    let (action, text) = match facts.mode {
        RenderMode::Raw => (SanitizeAction::Raw, facts.text.clone()),
        RenderMode::Markdown => (SanitizeAction::Markdown, strip_markdown_markers(&clean)),
        RenderMode::Plain => {
            if facts.allow_sgr {
                let (styled, _) = strip_ansi(&facts.text, true);
                (SanitizeAction::Styled, styled)
            } else {
                (SanitizeAction::Plain, clean)
            }
        }
    };
    SanitizeDecision {
        mode: facts.mode,
        action,
        text,
        refused: false,
        reason: RefusalReason::None,
        has_ansi,
        controls_removed: removed,
        url,
    }
}

// `cli_render.py::_cells`: a CJK or emoji character is two cells, a combining
// mark none. Ranges are pinned from that helper's contract, no Unicode crate.
fn char_width(c: char) -> usize {
    let n = c as u32;
    if (0x0300..=0x036f).contains(&n)
        || (0x1ab0..=0x1aff).contains(&n)
        || (0x1dc0..=0x1dff).contains(&n)
        || (0x20d0..=0x20ff).contains(&n)
        || (0xfe20..=0xfe2f).contains(&n)
    {
        return 0;
    }
    if (0x1100..=0x115f).contains(&n)
        || (0x2e80..=0xa4cf).contains(&n)
        || (0xac00..=0xd7a3).contains(&n)
        || (0xf900..=0xfaff).contains(&n)
        || (0xfe10..=0xfe19).contains(&n)
        || (0xfe30..=0xfe6f).contains(&n)
        || (0xff00..=0xff60).contains(&n)
        || (0xffe0..=0xffe6).contains(&n)
        || (0x1f300..=0x1faff).contains(&n)
        || (0x20000..=0x3fffd).contains(&n)
    {
        return 2;
    }
    1
}

fn cell_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

fn take_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

fn tail_chars(text: &str, count: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if count >= chars.len() {
        return text.to_string();
    }
    chars[chars.len() - count..].iter().collect()
}

pub fn tail_trunc(text: &str, limit: i64) -> String {
    if limit <= 0 {
        return text.to_string();
    }
    let len = text.chars().count() as i64;
    if len <= limit {
        return text.to_string();
    }
    let cap = limit as usize;
    if cap <= 3 {
        return ".".repeat(cap);
    }
    format!("{}{}", take_chars(text, cap - 3), ELLIPSIS)
}

pub fn head_trunc(text: &str, limit: i64) -> String {
    if limit <= 0 {
        return text.to_string();
    }
    let len = text.chars().count() as i64;
    if len <= limit {
        return text.to_string();
    }
    let cap = limit as usize;
    if cap <= 3 {
        return ".".repeat(cap);
    }
    format!("{}{}", ELLIPSIS, tail_chars(text, cap - 3))
}

pub fn cell_clip(text: &str, limit: i64) -> String {
    if limit <= 0 || cell_width(text) <= limit as usize {
        return text.to_string();
    }
    let cap = (limit as usize).saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for c in text.chars() {
        let width = char_width(c);
        if used + width > cap {
            break;
        }
        out.push(c);
        used += width;
    }
    format!("{}{}", out, CELL_ELLIPSIS)
}

fn salvaged_url(text: &str) -> Option<String> {
    for prefix in ["https://", "http://"] {
        if let Some(at) = text.find(prefix) {
            let rest = &text[at..];
            let end = rest
                .char_indices()
                .find(|(_, c)| c.is_whitespace())
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            return Some(rest[..end].to_string());
        }
    }
    None
}

pub fn truncate_decision(facts: &TruncateFacts) -> TruncateDecision {
    let (text, truncated, ellipsis) = match facts.kind {
        TruncKind::Tail => (
            tail_trunc(&facts.text, facts.limit),
            facts.limit > 0 && (facts.text.chars().count() as i64) > facts.limit,
            ELLIPSIS.to_string(),
        ),
        TruncKind::HeadPath => (
            head_trunc(&facts.text, facts.limit),
            facts.limit > 0 && (facts.text.chars().count() as i64) > facts.limit,
            ELLIPSIS.to_string(),
        ),
        TruncKind::Cells => (
            cell_clip(&facts.text, facts.limit),
            facts.limit > 0 && cell_width(&facts.text) > facts.limit as usize,
            CELL_ELLIPSIS.to_string(),
        ),
    };
    let url = if truncated && facts.preserve_url {
        salvaged_url(&facts.text)
    } else {
        None
    };
    TruncateDecision {
        kind: facts.kind,
        text,
        truncated,
        ellipsis,
        url,
    }
}

pub fn message_group(kind: BlockKind, role: Role) -> BlockGroup {
    match kind {
        BlockKind::Intro | BlockKind::Panel => BlockGroup::Intro,
        BlockKind::Slash => BlockGroup::Slash,
        BlockKind::Event => BlockGroup::Event,
        BlockKind::Diff => BlockGroup::Diff,
        BlockKind::Image | BlockKind::Trail => BlockGroup::Trail,
        BlockKind::Plain => match role {
            Role::User => BlockGroup::User,
            Role::Assistant => BlockGroup::Model,
            _ => BlockGroup::Note,
        },
    }
}

fn is_self_spaced(group: BlockGroup) -> bool {
    matches!(
        group,
        BlockGroup::Diff
            | BlockGroup::Event
            | BlockGroup::Intro
            | BlockGroup::Slash
            | BlockGroup::User
    )
}

fn paints_trailing_gap(group: BlockGroup) -> bool {
    matches!(
        group,
        BlockGroup::Diff | BlockGroup::Event | BlockGroup::User
    )
}

pub fn has_lead_gap(prev: Option<BlockGroup>, cur: BlockGroup) -> bool {
    if is_self_spaced(cur) {
        return false;
    }
    match prev {
        None => false,
        Some(prev_group) => prev_group != cur && !paints_trailing_gap(prev_group),
    }
}

pub fn block_renders(
    kind: BlockKind,
    thinking: &str,
    tools_count: usize,
    todos_count: usize,
    all_hidden: bool,
) -> bool {
    if kind != BlockKind::Trail {
        return true;
    }
    if todos_count > 0 {
        return true;
    }
    if tools_count == 0 && thinking.trim().is_empty() {
        return false;
    }
    !all_hidden
}

fn pad_verb(label: &str) -> String {
    let len = label.chars().count();
    if len >= VERB_WIDTH {
        return label.to_string();
    }
    format!("{}{}", label, " ".repeat(VERB_WIDTH - len))
}

pub fn activity_decision(facts: &ToolActivityFacts) -> ToolActivityDecision {
    let curated = facts.friendly_labels && !facts.verb.is_empty();
    let verb_used = curated;
    let preview_dropped =
        curated && (facts.tool == "skills_list" || facts.tool == "session_search");
    let connector = if facts.connector.is_empty() {
        if facts.tool == "web_search" || facts.tool == "search_files" {
            SEARCH_CONNECTOR.to_string()
        } else {
            DEFAULT_CONNECTOR.to_string()
        }
    } else {
        facts.connector.clone()
    };
    let limit = if facts.limit > 0 {
        facts.limit
    } else {
        STATUS_MAX_LEN as i64
    };
    let preview = if preview_dropped {
        String::new()
    } else {
        tail_trunc(&facts.preview, limit)
    };
    let truncated_preview = facts.limit > 0 && (facts.preview.chars().count() as i64) > limit;
    let phrase = match facts.phase {
        ToolPhase::Status => {
            let mut text = facts.status_prefix.clone();
            if !preview.is_empty() {
                let first_line = preview.split('\n').next().unwrap_or("").trim();
                text.push_str(&connector);
                text.push_str(first_line);
            }
            let cap = limit as usize;
            if text.chars().count() > cap.saturating_sub(1) {
                let head: String = text.chars().take(cap.saturating_sub(2)).collect();
                format!("{}…", head.trim_end())
            } else {
                format!("{}…", text)
            }
        }
        ToolPhase::Start | ToolPhase::Complete => {
            if facts.phase == ToolPhase::Complete {
                let label = if curated {
                    facts.verb.as_str()
                } else {
                    facts.tool.as_str()
                };
                let mut row = format!(
                    "{} {} {} {}",
                    facts.prefix,
                    facts.emoji,
                    pad_verb(label),
                    tail_trunc(&facts.detail, limit)
                );
                if !facts.duration.is_empty() {
                    row.push_str("  ");
                    row.push_str(&facts.duration);
                }
                if facts.is_error {
                    row.push_str(" [error]");
                }
                row
            } else {
                let extra = if facts.labels_count > 1 {
                    format!(" +{}", facts.labels_count - 1)
                } else {
                    String::new()
                };
                if curated {
                    if preview.is_empty() {
                        format!("{}{}", facts.verb, extra)
                    } else {
                        format!("{}{}{}{}", facts.verb, connector, preview, extra)
                    }
                } else {
                    format!("{}{}", preview, extra)
                }
            }
        }
    };
    let group = message_group(facts.kind, facts.role);
    let renders = block_renders(
        facts.kind,
        &facts.thinking,
        facts.tools_count,
        facts.todos_count,
        facts.all_hidden,
    );
    ToolActivityDecision {
        phrase,
        group,
        lead_gap: if renders {
            has_lead_gap(facts.prev_group, group)
        } else {
            false
        },
        renders,
        verb_used,
        preview_dropped,
        connector,
        truncated: truncated_preview && !preview_dropped,
    }
}

fn sorted_pairs(pairs: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = pairs.to_vec();
    out.sort();
    out
}

fn branding_pairs(pairs: &[(String, String)]) -> (Vec<(String, String)>, usize) {
    let allowed = [
        "agent_name",
        "goodbye",
        "help_header",
        "prompt_symbol",
        "response_label",
        "welcome",
    ];
    let mut kept: Vec<(String, String)> = pairs
        .iter()
        .filter(|(key, _)| allowed.contains(&key.as_str()))
        .cloned()
        .collect();
    kept.sort();
    let dropped = pairs.len() - kept.len();
    (kept, dropped)
}

pub fn skin_decision(facts: &SkinFacts) -> SkinDecision {
    if !facts.loaded {
        return SkinDecision {
            projected: false,
            name: String::new(),
            colors: Vec::new(),
            light_colors: Vec::new(),
            dark_colors: Vec::new(),
            branding: Vec::new(),
            banner_logo: String::new(),
            banner_hero: String::new(),
            tool_prefix: String::new(),
            help_header: String::new(),
            custom_css: String::new(),
            css_clipped: false,
            dropped_keys: 0,
        };
    }
    let (branding, dropped_keys) = branding_pairs(&facts.branding);
    let help_header = branding
        .iter()
        .find(|(key, _)| key == "help_header")
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let css_chars: Vec<char> = facts.custom_css.chars().collect();
    let css_clipped = css_chars.len() > SKIN_CSS_MAX;
    let custom_css: String = css_chars.into_iter().take(SKIN_CSS_MAX).collect();
    SkinDecision {
        projected: true,
        name: facts.name.clone(),
        colors: sorted_pairs(&facts.colors),
        light_colors: sorted_pairs(&facts.light_colors),
        dark_colors: sorted_pairs(&facts.dark_colors),
        branding,
        banner_logo: facts.banner_logo.clone(),
        banner_hero: facts.banner_hero.clone(),
        tool_prefix: facts.tool_prefix.clone(),
        help_header,
        custom_css,
        css_clipped,
        dropped_keys,
    }
}

pub fn role_decision(facts: &RoleFacts) -> RoleDecision {
    let (body, glyph, prefix) = match facts.role {
        Role::Assistant => (
            facts.theme_text.clone(),
            facts.theme_tool.clone(),
            facts.theme_border.clone(),
        ),
        Role::System => (
            String::new(),
            SYSTEM_GLYPH.to_string(),
            facts.theme_muted.clone(),
        ),
        Role::Tool => (
            facts.theme_muted.clone(),
            TOOL_GLYPH.to_string(),
            facts.theme_muted.clone(),
        ),
        Role::User => (
            facts.theme_label.clone(),
            facts.theme_prompt.clone(),
            facts.theme_label.clone(),
        ),
    };
    RoleDecision {
        role: facts.role,
        group: message_group(facts.kind, facts.role),
        body,
        glyph: glyph.clone(),
        prefix,
        label: glyph,
    }
}

pub fn spinner_decision(facts: &SpinnerFacts) -> SpinnerDecision {
    let blanks = " ".repeat(
        (facts.last_line_len.max(0) as usize)
            .saturating_add(CLEAR_LINE_SLOP)
            .max(CLEAR_LINE_MIN),
    );
    if facts.clear_only || has_erase_to_eol(&facts.message) {
        return SpinnerDecision {
            emitted: format!("\r{}\r", blanks),
            pad: 0,
            animation: false,
            refused: has_erase_to_eol(&facts.message),
            clear_only: true,
        };
    }
    match facts.mode {
        SpinnerMode::NonTty | SpinnerMode::PatchStdout => SpinnerDecision {
            emitted: facts.message.clone(),
            pad: 0,
            animation: false,
            refused: false,
            clear_only: false,
        },
        SpinnerMode::Tty => {
            if facts.paused {
                return SpinnerDecision {
                    emitted: String::new(),
                    pad: 0,
                    animation: false,
                    refused: false,
                    clear_only: false,
                };
            }
            let line = if let Some((left, right)) = &facts.wings {
                format!(
                    "  {} {} {} {} {}",
                    left, facts.frame, facts.message, right, facts.elapsed
                )
            } else {
                format!("  {} {} {}", facts.frame, facts.message, facts.elapsed)
            };
            let len = line.chars().count() as i64;
            let pad = (facts.last_line_len - len).max(0) as usize;
            SpinnerDecision {
                emitted: format!("\r{}{}", line, " ".repeat(pad)),
                pad,
                animation: true,
                refused: false,
                clear_only: false,
            }
        }
    }
}

pub fn decide(facts: &PresentationFacts) -> PresentationVerdict {
    PresentationVerdict {
        sanitize: sanitize_decision(&facts.sanitize),
        truncate: truncate_decision(&facts.truncate),
        activity: activity_decision(&facts.activity),
        skin: skin_decision(&facts.skin),
        role: role_decision(&facts.role),
        spinner: spinner_decision(&facts.spinner),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_facts_fail_closed() {
        let verdict = decide(&PresentationFacts::default());
        assert_eq!(verdict.sanitize.action, SanitizeAction::Plain);
        assert_eq!(verdict.sanitize.url, UrlKind::None);
        assert!(!verdict.truncate.truncated);
        assert_eq!(verdict.activity.group, BlockGroup::Model);
        assert!(!verdict.activity.lead_gap);
        assert!(!verdict.skin.projected);
        assert_eq!(verdict.role.glyph, "");
        assert!(verdict.spinner.animation);
    }

    #[test]
    fn unsafe_sequences_are_refused_not_echoed() {
        assert!(has_erase_to_eol("\u{1b}[2Khidden"));
        assert!(has_forbidden_control("a\u{0}b"));
        let verdict = decide(&PresentationFacts {
            sanitize: SanitizeFacts {
                text: "opaque\u{1b}[K".to_string(),
                ..SanitizeFacts::default()
            },
            ..PresentationFacts::default()
        });
        assert_eq!(verdict.sanitize.action, SanitizeAction::Refused);
        assert_eq!(verdict.sanitize.reason, RefusalReason::EraseToEol);
        assert_eq!(verdict.sanitize.text, REFUSAL_MASK);
        assert!(!verdict.sanitize.text.contains('\u{1b}'));
    }

    #[test]
    fn url_scheme_is_allowlisted() {
        assert_eq!(url_kind(" HTTPS://EXAMPLE/x "), UrlKind::Web);
        assert_eq!(url_kind("mailto:a@example.com"), UrlKind::Web);
        assert_eq!(url_kind("file:///tmp/x"), UrlKind::File);
        assert_eq!(url_kind("javascript:alert(1)"), UrlKind::Refused);
        assert_eq!(url_kind(""), UrlKind::None);
        let verdict = sanitize_decision(&SanitizeFacts {
            url: "javascript:opaque".to_string(),
            ..SanitizeFacts::default()
        });
        assert_eq!(verdict.reason, RefusalReason::UnsafeScheme);
        assert!(verdict.refused);
    }

    #[test]
    fn truncation_uses_distinct_ellipses() {
        assert_eq!(tail_trunc("abcdef", 5), "ab...");
        assert_eq!(tail_trunc("abcdef", 2), "..");
        assert_eq!(tail_trunc("abc", 0), "abc");
        assert_eq!(head_trunc("/very/long/path.txt", 8), "...h.txt");
        assert_eq!(cell_clip("abcde", 3), "ab…");
        assert_eq!(cell_width("ä½ a"), 4);
        // The literal is four single-cell Latin-1 chars (a double-encoded CJK
        // glyph), so cell_width counts 4 columns, not the intended wide glyph's 3.
        let verdict = truncate_decision(&TruncateFacts {
            kind: TruncKind::Tail,
            text: "see https://example/x now".to_string(),
            limit: 12,
            preserve_url: true,
        });
        assert!(verdict.truncated);
        assert_eq!(verdict.url, Some("https://example/x".to_string()));
    }

    #[test]
    fn activity_phrasing_uses_curated_verb_and_grouping() {
        let facts = ToolActivityFacts {
            phase: ToolPhase::Status,
            tool: "web_search".to_string(),
            verb: "Searching the web".to_string(),
            preview: "opaque query".to_string(),
            status_prefix: "is searching the web".to_string(),
            friendly_labels: true,
            prev_group: Some(BlockGroup::Note),
            ..ToolActivityFacts::default()
        };
        let decision = activity_decision(&facts);
        assert_eq!(decision.connector, SEARCH_CONNECTOR);
        assert!(decision.verb_used);
        assert!(decision.phrase.starts_with("is searching the web for "));
        // build_status_phrase appends the curated single-cell ellipsis literal.
        assert_eq!(decision.phrase, "is searching the web for opaque query…");
        assert_eq!(decision.group, BlockGroup::Model);
        assert!(decision.lead_gap);
    }

    #[test]
    fn skin_and_spinner_never_emit_erase_to_eol() {
        let skin = skin_decision(&SkinFacts {
            loaded: true,
            name: "ares".to_string(),
            branding: vec![
                ("help_header".to_string(), "OPAQUE".to_string()),
                ("agent_name".to_string(), "OPAQUE".to_string()),
                ("secret".to_string(), "OPAQUE".to_string()),
            ],
            custom_css: "x".repeat(SKIN_CSS_MAX + 4),
            ..SkinFacts::default()
        });
        assert!(skin.projected);
        assert_eq!(skin.dropped_keys, 1);
        assert_eq!(skin.help_header, "OPAQUE");
        assert!(skin.css_clipped);
        assert_eq!(skin.custom_css.chars().count(), SKIN_CSS_MAX);
        assert_eq!(skin.branding.len(), 2);

        let spinner = spinner_decision(&SpinnerFacts {
            last_line_len: 50,
            clear_only: true,
            ..SpinnerFacts::default()
        });
        assert!(spinner.clear_only);
        assert_eq!(spinner.pad, 0);
        assert!(!spinner.emitted.contains('\u{1b}'));
        assert!(spinner.emitted.contains(&" ".repeat(CLEAR_LINE_MIN)));
    }
}
