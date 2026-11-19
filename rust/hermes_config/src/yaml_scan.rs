//! Span-tracking block-YAML scanner for `config.yaml`.
//!
//! Builds BOTH the data (`YValue`) and a byte-span tree over the original
//! text, so [`crate::yaml_edit`] can splice edits while leaving untouched
//! regions byte-identical. Handles the block-style subset real configs use:
//! block maps/sequences (including same-indent sequences under a mapping
//! key and inline maps after a dash), plain/quoted scalars, flow
//! collections, block scalars, comments, blank lines, a leading `---` and a
//! UTF-8 BOM.
//!
//! Anything exotic — anchors, aliases, tags, tabs in indentation,
//! multi-document streams — is rejected with `YamlError::Unsupported`
//! (fail closed: refuse to edit rather than risk corrupting user state).
//! Rust unit tests cross-check this scanner's data output against
//! `yaml-rust2`; the binding contract gate is the Python↔Rust differential
//! suite in `migration/test_config_parity.py`.

use crate::yaml_doc::{
    Result, YValue, YamlError, resolve_plain_scalar, unescape_double_quoted, unescape_single_quoted,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarStyle {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
    /// A flow collection (`[...]` / `{...}`) — ruamel inherits the flow
    /// style when the slot is replaced by another collection.
    Flow,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub data: YValue,
    /// Byte span of the value token(s) in the original text.
    pub span: (usize, usize),
    pub kind: NodeKind,
}

#[derive(Debug, Clone)]
pub enum NodeKind {
    Scalar { style: ScalarStyle, raw: String },
    Seq { items: Vec<Item> },
    Map { entries: Vec<Entry> },
}

/// One `key: value` mapping entry.
#[derive(Debug, Clone)]
pub struct Entry {
    pub key: String,
    /// Byte span of the key token (including its quotes, if quoted).
    pub key_span: (usize, usize),
    /// Byte offset just past the entry's `:` separator.
    pub colon_end: usize,
    pub value: Node,
    /// Byte offset of the start of the entry's first line.
    pub line_start: usize,
    /// Byte offset of the start of the contiguous comment block directly
    /// above the entry (== `line_start` when there is none).
    pub comment_start: usize,
    /// Byte offset one past the last byte of the entry subtree (including
    /// its final newline).
    pub entry_end: usize,
    /// Byte offset of the next content line after the entry (or EOF).
    /// ruamel's delete-by-omission removes the entry together with the
    /// comment/blank lines FOLLOWING it (they are the entry's post region);
    /// comments ABOVE the entry survive (verified against
    /// `atomic_config_replace`).
    pub delete_end: usize,
    /// Inline comment after the value on the entry's first line, if any.
    pub inline_comment: Option<(usize, usize)>,
}

/// One `- value` sequence item.
#[derive(Debug, Clone)]
pub struct Item {
    pub value: Node,
    pub line_start: usize,
    pub comment_start: usize,
    pub entry_end: usize,
    pub delete_end: usize,
}

struct Line {
    start: usize,
    content_start: usize,
    content_end: usize,
    end_with_nl: usize,
    indent: usize,
    blank: bool,
    comment_only: bool,
    no: usize, // 1-based
}

pub fn scan(text: &str) -> Result<Node> {
    let lines = split_lines(text)?;
    let mut i = 0usize;
    if let Some(line) = lines.get(i) {
        let content = &text[line.content_start..line.content_end];
        if content.trim() == "---" {
            i += 1;
        }
    }
    skip_ignorable(&lines, &mut i);
    if i >= lines.len() {
        return Err(YamlError::Parse {
            line: 1,
            message: "empty document".into(),
        });
    }
    let (root, mut next) = parse_block(text, &lines, i, lines[i].indent)?;
    skip_ignorable(&lines, &mut next);
    if next < lines.len() {
        let line = &lines[next];
        let content = &text[line.content_start..line.content_end];
        if content.trim() == "---" || content.trim() == "..." {
            return Err(YamlError::Unsupported {
                line: line.no,
                message: "multi-document streams".into(),
            });
        }
        return Err(YamlError::Parse {
            line: line.no,
            message: format!("unexpected content after root node: {content:?}"),
        });
    }
    Ok(root)
}

fn split_lines(text: &str) -> Result<Vec<Line>> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut no = 1usize;
    for (idx, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(make_line(text, start, idx + 1, no)?);
            start = idx + 1;
            no += 1;
        }
    }
    if start < bytes.len() {
        lines.push(make_line(text, start, bytes.len(), no)?);
    }
    Ok(lines)
}

fn make_line(text: &str, start: usize, end_with_nl: usize, no: usize) -> Result<Line> {
    let mut slice = &text[start..end_with_nl];
    slice = slice.strip_suffix('\n').unwrap_or(slice);
    slice = slice.strip_suffix('\r').unwrap_or(slice);
    let content_end = start + slice.len();
    let mut content_start = start;
    let mut indent = 0usize;
    for c in slice.chars() {
        if c == ' ' {
            indent += 1;
            content_start += 1;
        } else if c == '\t' {
            return Err(YamlError::Parse {
                line: no,
                message: "tab in indentation".into(),
            });
        } else if c == '\u{feff}' && content_start == start {
            content_start += c.len_utf8();
        } else {
            break;
        }
    }
    let trimmed = text[content_start..content_end].trim_end();
    Ok(Line {
        start,
        content_start,
        content_end,
        end_with_nl,
        indent,
        blank: trimmed.is_empty(),
        comment_only: trimmed.starts_with('#'),
        no,
    })
}

fn skip_ignorable(lines: &[Line], i: &mut usize) {
    while *i < lines.len() && (lines[*i].blank || lines[*i].comment_only) {
        *i += 1;
    }
}

/// Byte offset of the run of comment-only lines directly above `lines[i]`.
/// Attachment requires no blank line between the comment run and the entry.
fn attached_comment_start(lines: &[Line], i: usize, fallback: usize) -> usize {
    if i >= lines.len() {
        return fallback;
    }
    let mut run = i;
    while run > 0 && lines[run - 1].comment_only {
        run -= 1;
    }
    if run == i || (run > 0 && lines[run - 1].blank) {
        fallback
    } else {
        lines[run].start
    }
}

fn is_dash_item(text: &str, line: &Line) -> bool {
    let rest = &text[line.content_start..line.content_end];
    rest == "-" || rest.starts_with("- ")
}

/// If the line begins a `key:` token: `(key_token_end, colon_offset)`.
fn find_key_split(text: &str, line: &Line) -> Option<(usize, usize)> {
    let cs = line.content_start;
    let ce = line.content_end;
    if cs >= ce {
        return None;
    }
    let bytes = text.as_bytes();
    if bytes[cs] == b'\'' || bytes[cs] == b'"' {
        let q_end = scan_quoted_end(text, cs, ce)?;
        let mut colon = q_end;
        while colon < ce && bytes[colon] == b' ' {
            colon += 1;
        }
        if colon < ce && bytes[colon] == b':' {
            return Some((q_end, colon));
        }
        return None;
    }
    let mut depth = 0i32;
    for p in cs..ce {
        let c = bytes[p];
        match c {
            b'\'' | b'"' => return None, // quotes inside a plain key: not a simple key
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b':' if depth == 0 => {
                if p + 1 >= ce || bytes[p + 1] == b' ' {
                    let key_end = trim_trailing_spaces(text, cs, p);
                    if key_end == cs {
                        return None; // `: value` — not a mapping entry
                    }
                    return Some((key_end, p));
                }
            }
            b'#' if depth == 0 && p > cs && bytes[p - 1] == b' ' => return None,
            _ => {}
        }
    }
    None
}

/// End offset (exclusive) of the quoted token starting at `from` — one past
/// the closing quote — searching within `until`. Escape-aware.
fn scan_quoted_end(text: &str, from: usize, until: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let quote = bytes[from];
    let mut q = from + 1;
    while q < until {
        match bytes[q] {
            b'\\' if quote == b'"' => q += 2,
            b'\'' if quote == b'\'' && q + 1 < until && bytes[q + 1] == b'\'' => q += 2,
            c if c == quote => return Some(q + 1),
            _ => q += 1,
        }
    }
    None
}

fn trim_trailing_spaces(text: &str, from: usize, to: usize) -> usize {
    let bytes = text.as_bytes();
    let mut end = to;
    while end > from && bytes[end - 1] == b' ' {
        end -= 1;
    }
    end
}

fn inline_comment_on_line(text: &str, line: &Line, from: usize) -> Option<(usize, usize)> {
    let ce = line.content_end;
    let mut p = from.max(line.content_start);
    let bytes = text.as_bytes();
    while p < ce {
        if bytes[p] == b'#' && p > line.content_start && bytes[p - 1] == b' ' {
            return Some((p, trim_trailing_spaces(text, p, ce)));
        }
        p += 1;
    }
    None
}

fn line_end_at(lines: &[Line], next_idx: usize) -> usize {
    if next_idx == 0 {
        return 0;
    }
    lines[(next_idx - 1).min(lines.len() - 1)].end_with_nl
}

fn first_non_space(text: &str, from: usize, until: usize) -> usize {
    let bytes = text.as_bytes();
    let mut p = from;
    while p < until && bytes[p] == b' ' {
        p += 1;
    }
    p
}

fn trim_span_end(text: &str, end: usize) -> usize {
    let bytes = text.as_bytes();
    let mut e = end.min(text.len());
    while e > 0 && (bytes[e - 1] == b'\n' || bytes[e - 1] == b'\r' || bytes[e - 1] == b' ') {
        e -= 1;
    }
    e
}

// ---------------------------------------------------------------------------
// Block parsing
// ---------------------------------------------------------------------------

fn parse_block(text: &str, lines: &[Line], i: usize, _indent: usize) -> Result<(Node, usize)> {
    if is_dash_item(text, &lines[i]) {
        parse_sequence(text, lines, i)
    } else {
        parse_mapping(text, lines, i)
    }
}

fn parse_mapping(text: &str, lines: &[Line], start: usize) -> Result<(Node, usize)> {
    parse_mapping_at(text, lines, start, None)
}

/// Parse a block mapping. `inline_first` seeds the first entry from a
/// `- key: value` dash line: `(key_start, key_end, colon)`; continuation
/// entries live at the first key's column.
#[allow(clippy::too_many_lines)]
fn parse_mapping_at(
    text: &str,
    lines: &[Line],
    start: usize,
    inline_first: Option<(usize, usize, usize)>,
) -> Result<(Node, usize)> {
    let first_key_col = inline_first.map(|(k, _, _)| k).unwrap_or_else(|| {
        first_non_space(text, lines[start].content_start, lines[start].content_end)
            .max(lines[start].content_start)
    });
    let block_indent = if inline_first.is_some() {
        first_key_col - lines[start].start
    } else {
        lines[start].indent
    };
    let mut entries: Vec<Entry> = Vec::new();
    let mut seen_keys: Vec<String> = Vec::new();
    let mut i = start;
    let mut pending_inline = inline_first;
    loop {
        let (key_start, key_end, colon) = match pending_inline.take() {
            Some(triple) => triple,
            None => {
                if i >= lines.len() || lines[i].blank || lines[i].comment_only {
                    break;
                }
                if i > start && lines[i].indent != block_indent {
                    break;
                }
                if is_dash_item(text, &lines[i]) {
                    break;
                }
                match find_key_split(text, &lines[i]) {
                    Some((ke, c)) => (first_non_space(text, lines[i].content_start, ke), ke, c),
                    None => break,
                }
            }
        };
        let line_start = lines[i].start;
        let comment_start = attached_comment_start(lines, i, line_start);
        let key = key_string(text, key_start, key_end, lines[i].no)?;
        if seen_keys.iter().any(|k| k == &key) {
            return Err(YamlError::Parse {
                line: lines[i].no,
                message: format!("duplicate key {key:?} in mapping"),
            });
        }
        seen_keys.push(key.clone());
        let key_span = (key_start, key_end);

        let (value, next) = parse_value_after_colon(text, lines, i, colon + 1, block_indent)?;
        // Inline comment range: the `#` through end-of-comment (the editor
        // recomputes the gap for column preservation).
        let inline_comment = inline_comment_on_line(text, &lines[i], value.span.1.max(colon + 1));
        let entry_end = line_end_at(lines, next);
        i = next;
        skip_ignorable(lines, &mut i);
        let delete_end = if i < lines.len() {
            lines[i].start
        } else {
            text.len()
        };
        entries.push(Entry {
            key,
            key_span,
            colon_end: colon + 1,
            value,
            line_start,
            comment_start,
            entry_end,
            delete_end,
            inline_comment,
        });
        if i < lines.len() && lines[i].indent > block_indent {
            return Err(YamlError::Parse {
                line: lines[i].no,
                message: "unexpected deeper indentation".into(),
            });
        }
    }
    let last = entries.last().ok_or_else(|| YamlError::Parse {
        line: lines[start.min(lines.len() - 1)].no,
        message: "empty mapping".into(),
    })?;
    let span = (
        first_non_space(text, lines[start].content_start, last.entry_end),
        last.entry_end,
    );
    let data = YValue::Map(
        entries
            .iter()
            .map(|e| (e.key.clone(), e.value.data.clone()))
            .collect(),
    );
    Ok((
        Node {
            data,
            span,
            kind: NodeKind::Map { entries },
        },
        i,
    ))
}

fn parse_sequence(text: &str, lines: &[Line], start: usize) -> Result<(Node, usize)> {
    let indent = lines[start].indent;
    let mut items: Vec<Item> = Vec::new();
    let mut i = start;
    loop {
        skip_ignorable(lines, &mut i);
        if i >= lines.len() || lines[i].indent != indent || !is_dash_item(text, &lines[i]) {
            break;
        }
        let line_start = lines[i].start;
        let comment_start = attached_comment_start(lines, i, line_start);
        let dash = lines[i].content_start;
        let bytes = text.as_bytes();
        let mut rest = dash + 1;
        while rest < lines[i].content_end && bytes[rest] == b' ' {
            rest += 1;
        }
        let rest_is_empty = rest >= lines[i].content_end
            || text[rest..lines[i].content_end].trim_end().starts_with('#');
        let (value, next) = if rest_is_empty {
            let mut j = i + 1;
            skip_ignorable(lines, &mut j);
            if j < lines.len() && lines[j].indent > indent {
                parse_block(text, lines, j, lines[j].indent)?
            } else {
                (
                    Node {
                        data: YValue::Null,
                        span: (lines[i].content_end, lines[i].content_end),
                        kind: NodeKind::Scalar {
                            style: ScalarStyle::Plain,
                            raw: String::new(),
                        },
                    },
                    i + 1,
                )
            }
        } else if let Some((key_end, colon)) = find_key_split(text, &lines[i]) {
            let key_start = first_non_space(text, dash + 1, key_end).max(dash + 1);
            parse_mapping_at(text, lines, i, Some((key_start, key_end, colon)))?
        } else {
            parse_value_after_colon(text, lines, i, rest, indent)?
        };
        let entry_end = line_end_at(lines, next);
        i = next;
        skip_ignorable(lines, &mut i);
        let delete_end = if i < lines.len() {
            lines[i].start
        } else {
            text.len()
        };
        items.push(Item {
            value,
            line_start,
            comment_start,
            entry_end,
            delete_end,
        });
        if i < lines.len() && lines[i].indent > indent {
            return Err(YamlError::Parse {
                line: lines[i].no,
                message: "unexpected deeper indentation".into(),
            });
        }
    }
    let last = items.last().ok_or_else(|| YamlError::Parse {
        line: lines[start.min(lines.len() - 1)].no,
        message: "empty sequence".into(),
    })?;
    let span = (lines[start].content_start, last.entry_end);
    let data = YValue::Seq(items.iter().map(|it| it.value.data.clone()).collect());
    Ok((
        Node {
            data,
            span,
            kind: NodeKind::Seq { items },
        },
        i,
    ))
}

/// Parse the key token into its string form. Quoted keys unescape; plain
/// keys are used verbatim (config keys are strings).
fn key_string(text: &str, key_start: usize, key_end: usize, line_no: usize) -> Result<String> {
    let raw = &text[key_start..key_end];
    let Some(first) = raw.bytes().next() else {
        return Err(YamlError::Parse {
            line: line_no,
            message: "empty mapping key".into(),
        });
    };
    match first {
        b'\'' | b'"' => {
            let inner = &raw[1..raw.len() - 1];
            if first == b'\'' {
                Ok(unescape_single_quoted(inner))
            } else {
                unescape_double_quoted(inner)
            }
        }
        b'&' | b'*' => Err(YamlError::Unsupported {
            line: line_no,
            message: "anchors/aliases".into(),
        }),
        b'!' => Err(YamlError::Unsupported {
            line: line_no,
            message: "tags".into(),
        }),
        _ => Ok(raw.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Value parsing (shared by mapping entries and sequence items)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn parse_value_after_colon(
    text: &str,
    lines: &[Line],
    i: usize,
    raw_value_start: usize,
    parent_indent: usize,
) -> Result<(Node, usize)> {
    let line = &lines[i];
    let ce = line.content_end;
    // YAML skips horizontal whitespace between `:` and the value.
    let bytes = text.as_bytes();
    let mut value_start = raw_value_start.min(ce);
    while value_start < ce && bytes[value_start] == b' ' {
        value_start += 1;
    }
    let rest_trim = text[value_start..ce].trim();

    if rest_trim.is_empty() || rest_trim.starts_with('#') {
        // Value on following lines — a deeper block, or a same-indent
        // sequence under a mapping key (legal YAML) — or a null.
        let mut j = i + 1;
        skip_ignorable(lines, &mut j);
        if j < lines.len()
            && (lines[j].indent > parent_indent
                || (lines[j].indent == parent_indent && is_dash_item(text, &lines[j])))
        {
            return parse_block(text, lines, j, lines[j].indent);
        }
        let pos = if rest_trim.starts_with('#') {
            value_start.min(ce)
        } else {
            ce
        };
        return Ok((
            Node {
                data: YValue::Null,
                span: (pos, pos),
                kind: NodeKind::Scalar {
                    style: ScalarStyle::Plain,
                    raw: String::new(),
                },
            },
            i + 1,
        ));
    }

    let first = bytes[value_start];
    match first {
        b'|' | b'>' => parse_block_scalar(text, lines, i, value_start, parent_indent),
        b'[' | b'{' => parse_flow(text, lines, i, value_start),
        b'\'' | b'"' => {
            let end = scan_quoted_end(text, value_start, ce).ok_or_else(|| YamlError::Parse {
                line: line.no,
                message: "unterminated quoted scalar".into(),
            })?;
            let raw = &text[value_start..end];
            let inner = &raw[1..raw.len() - 1];
            let data = if first == b'\'' {
                YValue::Str(unescape_single_quoted(inner))
            } else {
                YValue::Str(unescape_double_quoted(inner)?)
            };
            let style = if first == b'\'' {
                ScalarStyle::SingleQuoted
            } else {
                ScalarStyle::DoubleQuoted
            };
            Ok((
                Node {
                    data,
                    span: (value_start, end),
                    kind: NodeKind::Scalar {
                        style,
                        raw: raw.to_string(),
                    },
                },
                i + 1,
            ))
        }
        b'&' | b'*' => Err(YamlError::Unsupported {
            line: line.no,
            message: "anchors/aliases".into(),
        }),
        b'!' => Err(YamlError::Unsupported {
            line: line.no,
            message: "tags".into(),
        }),
        _ => parse_plain_scalar(text, lines, i, value_start, parent_indent),
    }
}

/// Plain (possibly multi-line) scalar.
fn parse_plain_scalar(
    text: &str,
    lines: &[Line],
    i: usize,
    value_start: usize,
    parent_indent: usize,
) -> Result<(Node, usize)> {
    let line = &lines[i];
    let ce = line.content_end;
    let mut end = inline_comment_on_line(text, line, value_start)
        .map(|(h, _)| h)
        .unwrap_or(ce);
    end = trim_trailing_spaces(text, value_start, end);
    let raw_first = &text[value_start..end];
    if raw_first.contains(": ") || raw_first.ends_with(':') {
        return Err(YamlError::Parse {
            line: line.no,
            message: "mapping values are not allowed in this context".into(),
        });
    }

    let mut next = i + 1;
    let mut raw = raw_first.to_string();
    loop {
        if next >= lines.len() {
            break;
        }
        let l = &lines[next];
        if l.blank || l.comment_only || l.indent <= parent_indent {
            break;
        }
        let seg = text[l.content_start..l.content_end].trim_end();
        if find_key_split(text, l).is_some() || seg.contains(": ") || seg.ends_with(':') {
            return Err(YamlError::Parse {
                line: l.no,
                message: "mapping value not allowed inside a multi-line plain scalar".into(),
            });
        }
        raw.push(' ');
        raw.push_str(seg);
        next += 1;
    }

    Ok((
        Node {
            data: resolve_plain_scalar(&raw),
            span: (value_start, end),
            kind: NodeKind::Scalar {
                style: ScalarStyle::Plain,
                raw,
            },
        },
        next,
    ))
}

/// Block scalar (`|` / `>` with optional chomping and explicit indent).
#[allow(clippy::too_many_lines)]
fn parse_block_scalar(
    text: &str,
    lines: &[Line],
    i: usize,
    value_start: usize,
    parent_indent: usize,
) -> Result<(Node, usize)> {
    let header = text[value_start..lines[i].content_end].trim_end();
    let folded = header.starts_with('>');
    let mut rest = &header[1..];
    let mut chomp = b'c'; // clip
    if rest.starts_with('-') {
        chomp = b'-';
        rest = &rest[1..];
    } else if rest.starts_with('+') {
        chomp = b'+';
        rest = &rest[1..];
    }
    let explicit_indent = if rest.starts_with(|c: char| c.is_ascii_digit()) {
        let d = rest
            .chars()
            .next()
            .expect("checked")
            .to_digit(10)
            .expect("digit") as usize;
        rest = &rest[1..];
        Some(d)
    } else {
        None
    };
    if !rest.trim().is_empty() && !rest.trim().starts_with('#') {
        return Err(YamlError::Parse {
            line: lines[i].no,
            message: format!("invalid block scalar header {header:?}"),
        });
    }

    let content_indent = match explicit_indent {
        Some(d) => parent_indent + d,
        None => {
            let mut probe = i + 1;
            while probe < lines.len() && lines[probe].blank {
                probe += 1;
            }
            if probe >= lines.len() || lines[probe].indent <= parent_indent {
                return Err(YamlError::Parse {
                    line: lines[i].no,
                    message: "block scalar without content".into(),
                });
            }
            lines[probe].indent
        }
    };

    let mut raw_parts: Vec<String> = Vec::new();
    let mut j = i + 1;
    while j < lines.len() {
        let l = &lines[j];
        if l.blank {
            raw_parts.push(String::new());
            j += 1;
            continue;
        }
        if l.indent <= parent_indent || l.indent < content_indent {
            break;
        }
        let line_text = &text[l.start + content_indent..l.content_end];
        raw_parts.push(line_text.to_string());
        j += 1;
    }

    let mut value = String::new();
    if folded {
        let mut first = true;
        let mut prev_blank = false;
        for part in &raw_parts {
            if part.is_empty() {
                body_newline(&mut value, !first);
                prev_blank = true;
                continue;
            }
            if !first && !prev_blank {
                value.push(' ');
            }
            value.push_str(part);
            prev_blank = false;
            first = false;
        }
        let _ = prev_blank;
    } else {
        for (k, part) in raw_parts.iter().enumerate() {
            if k > 0 {
                value.push('\n');
            }
            value.push_str(part);
        }
    }
    match chomp {
        b'-' => {}
        b'+' => {}
        _ => {
            while value.ends_with('\n') {
                value.pop();
            }
            if !value.is_empty() {
                value.push('\n');
            }
        }
    }

    let span_end = trim_span_end(text, line_end_at(lines, j));
    let style = if folded {
        ScalarStyle::Folded
    } else {
        ScalarStyle::Literal
    };
    Ok((
        Node {
            data: YValue::Str(value),
            span: (value_start, span_end),
            kind: NodeKind::Scalar {
                style,
                raw: text[value_start..span_end].to_string(),
            },
        },
        j,
    ))
}

fn body_newline(value: &mut String, prepend: bool) {
    if prepend {
        value.push('\n');
    }
}

// ---------------------------------------------------------------------------
// Flow collections
// ---------------------------------------------------------------------------

fn parse_flow(text: &str, lines: &[Line], i: usize, value_start: usize) -> Result<(Node, usize)> {
    let mut raw = String::new();
    let mut depth = 0i32;
    let mut j = i;
    let mut start_pos = value_start;
    loop {
        let line = &lines[j];
        let bytes = text.as_bytes();
        let seg_start = start_pos.max(line.content_start);
        let mut p = seg_start;
        let mut in_quote: Option<u8> = None;
        while p < line.content_end {
            let c = bytes[p];
            match in_quote {
                Some(0) => {
                    in_quote = None;
                    p += 1;
                }
                Some(q) => {
                    if c == q {
                        in_quote = None;
                    } else if q == b'"' && c == b'\\' {
                        in_quote = Some(0); // escaped-char marker
                    }
                    p += 1;
                }
                None => match c {
                    b'\'' | b'"' => {
                        in_quote = Some(c);
                        p += 1;
                    }
                    b'[' | b'{' => {
                        depth += 1;
                        p += 1;
                    }
                    b']' | b'}' => {
                        depth -= 1;
                        p += 1;
                        if depth <= 0 {
                            break; // collection closed — trailing text is a comment/next token
                        }
                    }
                    _ => p += 1,
                },
            }
        }
        raw.push_str(&text[seg_start..p]);
        if depth <= 0 {
            let data = parse_flow_value(&raw, lines[i].no)?;
            return Ok((
                Node {
                    data,
                    span: (start_pos, p),
                    kind: NodeKind::Scalar {
                        style: ScalarStyle::Flow,
                        raw: raw.clone(),
                    },
                },
                j + 1,
            ));
        }
        raw.push(' ');
        j += 1;
        if j >= lines.len() {
            return Err(YamlError::Parse {
                line: lines[i].no,
                message: "unterminated flow collection".into(),
            });
        }
        skip_ignorable(lines, &mut j);
        if j >= lines.len() {
            return Err(YamlError::Parse {
                line: lines[i].no,
                message: "unterminated flow collection".into(),
            });
        }
        start_pos = lines[j].content_start;
    }
}

fn parse_flow_value(raw: &str, line_no: usize) -> Result<YValue> {
    let mut p = FlowParser {
        s: raw.as_bytes(),
        pos: 0,
        line_no,
    };
    let v = p.value()?;
    p.skip_ws();
    if p.pos != p.s.len() {
        return Err(YamlError::Parse {
            line: line_no,
            message: "trailing content in flow collection".into(),
        });
    }
    Ok(v)
}

struct FlowParser<'a> {
    s: &'a [u8],
    pos: usize,
    line_no: usize,
}

impl FlowParser<'_> {
    fn err(&self, msg: &str) -> YamlError {
        YamlError::Parse {
            line: self.line_no,
            message: msg.into(),
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.s.len() && (self.s[self.pos] == b' ' || self.s[self.pos] == b'\n') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn value(&mut self) -> Result<YValue> {
        self.skip_ws();
        match self.peek() {
            Some(b'[') => self.sequence(),
            Some(b'{') => self.mapping(),
            Some(b'\'') => {
                let end = self.quoted(b'\'')?;
                let inner = std::str::from_utf8(&self.s[self.pos + 1..end])
                    .map_err(|_| self.err("invalid UTF-8"))?;
                self.pos = end + 1;
                Ok(YValue::Str(unescape_single_quoted(inner)))
            }
            Some(b'"') => {
                let end = self.quoted(b'"')?;
                let inner = std::str::from_utf8(&self.s[self.pos + 1..end])
                    .map_err(|_| self.err("invalid UTF-8"))?;
                self.pos = end + 1;
                Ok(YValue::Str(unescape_double_quoted(inner)?))
            }
            Some(_) => {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c == b',' || c == b']' || c == b'}' {
                        break;
                    }
                    // A `: ` ends the scalar (a mapping key in flow context);
                    // the caller decides whether a colon is legal there.
                    if c == b':' && self.s.get(self.pos + 1) == Some(&b' ') {
                        break;
                    }
                    if c == b'#' && self.pos > start && self.s[self.pos - 1] == b' ' {
                        break;
                    }
                    self.pos += 1;
                }
                let raw = std::str::from_utf8(&self.s[start..self.pos])
                    .map_err(|_| self.err("invalid UTF-8"))?;
                Ok(resolve_plain_scalar(raw.trim_end()))
            }
            None => Err(self.err("unexpected end of flow collection")),
        }
    }

    fn quoted(&self, quote: u8) -> Result<usize> {
        let mut q = self.pos + 1;
        while q < self.s.len() {
            match self.s[q] {
                b'\\' if quote == b'"' => q += 2,
                b'\'' if quote == b'\'' && q + 1 < self.s.len() && self.s[q + 1] == b'\'' => q += 2,
                c if c == quote => return Ok(q),
                _ => q += 1,
            }
        }
        Err(self.err("unterminated quoted scalar in flow collection"))
    }

    fn sequence(&mut self) -> Result<YValue> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(YValue::Seq(items));
            }
            if self.peek().is_none() {
                return Err(self.err("unterminated flow sequence"));
            }
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {}
                _ => return Err(self.err("expected ',' or ']' in flow sequence")),
            }
        }
    }

    fn mapping(&mut self) -> Result<YValue> {
        self.pos += 1; // '{'
        let mut entries: Vec<(String, YValue)> = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(YValue::Map(entries));
            }
            if self.peek().is_none() {
                return Err(self.err("unterminated flow mapping"));
            }
            let key_start = self.pos;
            let key_val = self.value()?;
            let key_raw = String::from_utf8_lossy(&self.s[key_start..self.pos])
                .trim_end()
                .to_string();
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':' in flow mapping"));
            }
            self.pos += 1;
            let val = self.value()?;
            let key = match key_val {
                YValue::Str(s) => s,
                _ => key_raw,
            };
            if entries.iter().any(|(k, _)| k == &key) {
                return Err(YamlError::Parse {
                    line: self.line_no,
                    message: format!("duplicate key {key:?} in flow mapping"),
                });
            }
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {}
                _ => return Err(self.err("expected ',' or '}' in flow mapping")),
            }
        }
    }
}
