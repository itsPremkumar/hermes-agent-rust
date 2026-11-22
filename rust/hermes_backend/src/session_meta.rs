//! Pure session metadata helpers ported from Python.
//!
//! Every input is an injected fact: there is no clock, filesystem, environment
//! or config read here. The Python sources of truth are
//! `session_rules/session_ids.py` (id minting), `agent/title_generator.py`
//! (`derive_title`), `session_rescue.py` (transcript file name) and
//! `hermes_cli/profiles.py` + `hermes_constants.py` (profile paths and the name
//! guard). Results are replayed against `migration/fixtures/session_meta.json`.

use std::path::{Path, PathBuf};

/// Width of the lowercase uuid4 hex suffix minted by Python's `new_session_id`.
pub const DEFAULT_HEX_LEN: usize = 6;
/// Length of the `YYYYMMDD_HHMMSS` stamp, including the separating underscore.
pub const STAMP_LEN: usize = 15;
/// Python's `MAX_DERIVED_TITLE_CHARS` — the cap on the instant derived title.
pub const MAX_DERIVED_TITLE_CHARS: usize = 48;

/// A canonical, minted session id (`YYYYMMDD_HHMMSS_<hex>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionId(String);

impl SessionId {
    /// Build from an injected strftime-equivalent stamp and hex fact.
    pub fn from_facts(stamp: &str, hex: &str, hex_len: usize) -> Self {
        Self(session_id_from_facts(stamp, hex, hex_len))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn is_canonical(&self) -> bool {
        validate_session_id(self.as_str())
    }

    pub fn file_name(&self) -> String {
        session_file_name(self.as_str())
    }
}

/// `datetime.strftime("%Y%m%d_%H%M%S")` from injected calendar fields.
pub fn session_stamp(
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> String {
    format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}")
}

/// Mirror `new_session_id(now, hex_len=n)`: stamp, underscore, then the first
/// `hex_len` characters of the injected uuid4 hex (Python's `hex[:hex_len]`).
pub fn session_id_from_facts(stamp: &str, hex: &str, hex_len: usize) -> String {
    let mut out = String::with_capacity(stamp.len() + 1 + hex_len);
    out.push_str(stamp);
    out.push('_');
    for byte in hex.as_bytes().iter().take(hex_len) {
        out.push(*byte as char);
    }
    out
}

/// Exact canonical mint shape: 8 date digits, `_`, 6 time digits, `_`, six
/// lowercase hex digits. Python has no single canonical validator; this shape
/// is derived from `SESSION_ID_PATTERN` + `uuid4().hex[:DEFAULT_HEX_LEN]`.
/// Derived/salvaged shapes (`cron_`, `bg_`, `room_`, `api_`, uuid) are rejected.
pub fn validate_session_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != STAMP_LEN + 1 + DEFAULT_HEX_LEN {
        return false;
    }
    bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[8] == b'_'
        && bytes[9..15].iter().all(u8::is_ascii_digit)
        && bytes[15] == b'_'
        && bytes[16..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// Pure name half of `divert_session_transcript_jsonl`: `<trimmed id>.jsonl`.
/// The caller still decides whether there is anything worth writing.
pub fn session_file_name(session_id: &str) -> String {
    format!("{}.jsonl", session_id.trim())
}

/// Python `str.splitlines()` boundaries; `str::lines()` alone misses CR-only
/// and the Unicode separators.
const LINE_BREAKS: &[char] = &[
    '\n', '\r', '\u{000b}', '\u{000c}', '\u{001c}', '\u{001d}', '\u{001e}', '\u{0085}', '\u{2028}',
    '\u{2029}',
];

/// Characters stripped from the end of a truncated derived title.
const TITLE_TRAILING: &[char] = &[' ', ',', '.', ';', ':', '\u{2014}', '-'];

fn is_line_break(ch: char) -> bool {
    LINE_BREAKS.contains(&ch)
}

/// `_first_line`: first non-blank line of `str.splitlines()`, trimmed.
fn first_nonempty_line(text: &str) -> &str {
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        // The LF of a CR+LF pair was already consumed with the CR above.
        if idx < start {
            continue;
        }
        if is_line_break(ch) {
            let candidate = text[start..idx].trim();
            if !candidate.is_empty() {
                return candidate;
            }
            start = idx + ch.len_utf8();
            if ch == '\r' && text[start..].starts_with('\n') {
                start += 1;
            }
        }
    }
    text[start..].trim()
}

/// Instant title from the opening message: `derive_title`'s deterministic core.
///
/// Takes the first meaningful line, collapses whitespace, then truncates at a
/// word boundary past the midpoint with a trailing ellipsis. `max_chars` is
/// injected (Python reads `MAX_DERIVED_TITLE_CHARS`). Control-wrapper
/// stripping, machine-prefix/attachment guards, paste previews and the aux LLM
/// upgrade live at the Python call sites and are out of scope here.
pub fn title_from_first_message(text: &str, max_chars: usize) -> Option<String> {
    let line = first_nonempty_line(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= max_chars {
        return if line.is_empty() { None } else { Some(line) };
    }

    let cut = &chars[..max_chars];
    let word_boundary = cut.iter().rposition(|ch| *ch == ' ');
    let base = match word_boundary {
        Some(idx) if idx > max_chars / 2 => &cut[..idx],
        _ => cut,
    };
    let mut end = base.len();
    while end > 0 && TITLE_TRAILING.contains(&base[end - 1]) {
        end -= 1;
    }
    let mut title: String = base[..end].iter().collect();
    title.push('\u{2026}');
    Some(title)
}

/// Pure path derivation mirroring `hermes_config::ProfileContext::sessions_dir`:
/// the default profile uses `home/sessions`, a named profile uses
/// `home/profiles/<name>/sessions`. The name is joined verbatim — ingress
/// normalisation (`normalize_profile_name`) and validation are the caller's job.
pub fn profile_sessions_dir(home: &Path, profile: &str) -> PathBuf {
    if profile == "default" {
        home.join("sessions")
    } else {
        home.join("profiles").join(profile).join("sessions")
    }
}

/// Strict as-given guard mirroring `profiles.validate_profile_name`: `default`
/// passes, otherwise `[a-z0-9][a-z0-9_-]{0,63}` and not a reserved name.
/// Mixed-case labels must be normalised by the caller first.
pub fn is_valid_profile_name(name: &str) -> bool {
    // Python's `$` also matches immediately before one trailing newline.
    let regex_input = name.strip_suffix('\n').unwrap_or(name);
    let bytes = regex_input.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return false;
    }
    !matches!(name, "hermes" | "test" | "tmp" | "root" | "sudo")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_and_validate_round_trip() {
        let stamp = session_stamp(2026, 1, 2, 3, 4, 5);
        let id = SessionId::from_facts(&stamp, "abcdef0123456789", DEFAULT_HEX_LEN);
        assert_eq!(id.as_str(), "20260102_030405_abcdef");
        assert!(id.is_canonical());
        assert_eq!(id.file_name(), "20260102_030405_abcdef.jsonl");
        assert!(!validate_session_id("20260102_030405_ABCDEF"));
    }

    #[test]
    fn title_uses_first_line_and_word_boundary() {
        assert_eq!(
            title_from_first_message("  Fix   the\n\nlogin   button  ", 48).as_deref(),
            Some("Fix the")
        );
        assert_eq!(title_from_first_message(" \n\t ", 48), None);
    }

    #[test]
    fn profile_paths_and_guard() {
        let home = Path::new("/home/u/.hermes");
        assert_eq!(profile_sessions_dir(home, "default"), home.join("sessions"));
        assert_eq!(
            profile_sessions_dir(home, "work"),
            home.join("profiles").join("work").join("sessions")
        );
        assert!(is_valid_profile_name("default"));
        assert!(is_valid_profile_name("my-work_2"));
        assert!(!is_valid_profile_name("Work"));
        assert!(!is_valid_profile_name("hermes"));
    }
}
