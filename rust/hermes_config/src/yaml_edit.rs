//! Comment-preserving round-trip merge for `config.yaml` — the Rust
//! equivalent of Python's `atomic_roundtrip_yaml_save` (utils/files.py:600).
//!
//! Semantics mirrored exactly:
//! - merge `new_state` over the existing document recursively; an unchanged
//!   node (Python `==` with the bool↔int distinction) keeps its original
//!   bytes, comments, quoting and key order;
//! - dict↔dict and list↔list recurse (lists element-wise so a sibling's
//!   comments survive);
//! - keys absent from `new_state` are deleted ("explicit absence"), together
//!   with the comment block directly attached above them;
//! - new keys are appended after the last surviving entry;
//! - inline comments survive value replacement (comments live on the key in
//!   ruamel, not the value);
//! - YAML 1.1-ambiguous words (`off`, `yes`, …) are force-quoted at every
//!   depth so an unquoted `approvals.mode: off` can never round-trip into
//!   `False`;
//! - untouched regions are left **byte-identical** (stronger than ruamel's
//!   re-dump).
//!
//! The edit is verified by re-scanning the produced text and comparing the
//! data against an independently computed data-level merge — a mismatch
//! fails closed rather than writing a corrupt config.

use std::fs;
use std::path::Path;

use serde_json::Value as Json;

use crate::yaml_doc::{YValue, YamlError, escape_double_quoted, py_equal};
use crate::yaml_scan::{Node, NodeKind, scan};

#[derive(Debug, thiserror::Error)]
pub enum EditError {
    #[error(transparent)]
    Yaml(#[from] YamlError),
    #[error("configuration would lose existing keys: {}", paths.join(", "))]
    Omission { paths: Vec<String> },
    #[error("top-level YAML value must be a mapping")]
    NotMapping,
    #[error("internal edit error: {0}")]
    Internal(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, EditError>;

/// The words ruamel would re-read under YAML 1.1 as non-strings (utils/files.py:579).
const YAML11_AMBIGUOUS_WORDS: &[&str] = &[
    "y", "n", "yes", "no", "true", "false", "on", "off", "null", "~",
];

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Merge `new_state` over the existing document text, preserving comments,
/// quoting and key order. Replace semantics (delete-by-omission), matching
/// `atomic_roundtrip_yaml_save`.
pub fn merge_roundtrip_text(existing: &str, new_state: &Json) -> Result<String> {
    let desired = yvalue_from_json(new_state)?;
    if existing.trim().is_empty() {
        return render_document(&desired);
    }
    // ruamel's round-trip dump normalizes whitespace-only lines to empty
    // (blank lines lose their indentation), except inside block scalars
    // where they are content. Normalize first so the edit operates on the
    // same shape Python's writer produces.
    let existing = normalize_blank_lines(existing);
    let root = scan(&existing)?;
    let root_map = match &root.kind {
        NodeKind::Map { entries } => entries,
        _ => return Err(EditError::NotMapping),
    };
    let desired_map = match &desired {
        YValue::Map(entries) => entries,
        _ => return Err(EditError::NotMapping),
    };
    let mut splices = Vec::new();
    plan_map_merge(
        &existing,
        root_map,
        desired_map,
        root_map_indent(&existing, &root),
        &mut splices,
    )?;
    let edited = apply_splices(&existing, splices.clone())?;

    // Verification: the edited text must carry exactly the merged data.
    let expected = merge_data(&root.data, &desired);
    let actual = match scan(&edited) {
        Ok(node) => node.data,
        Err(e) => {
            // The refused write is developer-inspectable; nothing was saved.
            eprintln!("refusing edit: edited document failed to parse ({e}); splices: {splices:?}");
            return Err(EditError::Yaml(e));
        }
    };
    if !py_equal(&expected, &actual) {
        return Err(EditError::Internal(format!(
            "edited document does not match the merged data (expected {expected}, got {actual})"
        )));
    }
    Ok(edited)
}

/// Fresh render of a whole document (the create-file path).
pub fn render_document(root: &YValue) -> Result<String> {
    match root {
        YValue::Map(_) => Ok(render_value(root, 0)),
        _ => Err(EditError::NotMapping),
    }
}

/// Normalize whitespace-only lines to empty, mirroring ruamel's round-trip
/// dump (blank lines lose their indentation) — except inside block scalars,
/// where blank lines are content.
fn normalize_blank_lines(text: &str) -> String {
    let Ok(root) = scan(text) else {
        return text.to_string();
    };
    let mut protected: Vec<(usize, usize)> = Vec::new();
    collect_block_spans(&root, &mut protected);
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut line_start = 0usize;
    let mut idx = 0usize;
    while idx <= bytes.len() {
        let at_end = idx == bytes.len();
        if at_end || bytes[idx] == b'\n' {
            let line_end = if at_end { bytes.len() } else { idx + 1 };
            let content = &text[line_start..line_end];
            let trimmed = content.trim_end_matches(['\n', '\r']);
            let only_ws = !trimmed.is_empty() && trimmed.bytes().all(|b| b == b' ' || b == b'\t');
            let overlaps = protected
                .iter()
                .any(|&(s, e)| line_start < e && s < line_end);
            if only_ws && !overlaps {
                if !at_end {
                    out.push('\n');
                }
            } else {
                out.push_str(content);
            }
            line_start = line_end;
        }
        idx += 1;
    }
    out
}

fn collect_block_spans(node: &Node, out: &mut Vec<(usize, usize)>) {
    match &node.kind {
        NodeKind::Scalar { style, .. } => {
            if matches!(
                style,
                crate::yaml_scan::ScalarStyle::Literal | crate::yaml_scan::ScalarStyle::Folded
            ) {
                out.push(node.span);
            }
        }
        NodeKind::Seq { items } => {
            for it in items {
                collect_block_spans(&it.value, out);
            }
        }
        NodeKind::Map { entries } => {
            for e in entries {
                collect_block_spans(&e.value, out);
            }
        }
    }
}

/// The `atomic_config_write` omission guard: refuse a write whose new state
/// drops existing mapping paths (mirrors `_omitted_config_paths`).
pub fn find_omitted_paths(existing: &Json, new_state: &Json) -> Vec<String> {
    let mut out = Vec::new();
    omission_walk(existing, new_state, String::new(), &mut out);
    out
}

fn omission_walk(existing: &Json, new_state: &Json, prefix: String, out: &mut Vec<String>) {
    let (Some(ex_obj), Some(new_obj)) = (existing.as_object(), new_state.as_object()) else {
        return;
    };
    for (k, v) in ex_obj {
        if !new_obj.contains_key(k) {
            out.push(if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            });
            continue;
        }
        if v.is_object() {
            omission_walk(
                v,
                &new_obj[k],
                if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                },
                out,
            );
        }
    }
}

/// Data-level merge (replace semantics) — the expected result of a text
/// merge, used for verification. Mirrors Python `_merge`/`_merge_item`.
pub fn merge_data(existing: &YValue, new: &YValue) -> YValue {
    match (existing, new) {
        (YValue::Map(a), YValue::Map(b)) => {
            let mut out: Vec<(String, YValue)> = Vec::new();
            for (k, v) in a {
                // Explicit absence deletes the key.
                if let Some((_, nv)) = b.iter().find(|(nk, _)| nk == k) {
                    out.push((k.clone(), merge_item(v, nv)));
                }
            }
            for (nk, nv) in b {
                if !a.iter().any(|(k, _)| k == nk) {
                    out.push((nk.clone(), nv.clone()));
                }
            }
            YValue::Map(out)
        }
        _ => new.clone(),
    }
}

fn merge_item(current: &YValue, new: &YValue) -> YValue {
    match (current, new) {
        (YValue::Map(_), YValue::Map(_)) => merge_data(current, new),
        (YValue::Seq(dst), YValue::Seq(src)) => {
            let mut out = Vec::with_capacity(src.len());
            for (i, v) in src.iter().enumerate() {
                if i < dst.len() {
                    out.push(merge_item(&dst[i], v));
                } else {
                    out.push(v.clone());
                }
            }
            YValue::Seq(out)
        }
        _ => {
            if py_equal(current, new) {
                current.clone()
            } else {
                new.clone()
            }
        }
    }
}

fn yvalue_from_json(v: &Json) -> Result<YValue> {
    YValue::from_json(v).map_err(Into::into)
}

// ---------------------------------------------------------------------------
// Splice planning
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Splice {
    start: usize,
    end: usize,
    replacement: String,
    /// Plan order, assigned before application. At equal (start, end) two
    /// zero-width inserts apply in reverse plan order so that a later-planned
    /// insert (e.g. a new sequence item) lands AFTER an earlier one (e.g.
    /// keys appended inside the last item's map).
    seq: usize,
}

fn root_map_indent(text: &str, root: &Node) -> usize {
    let NodeKind::Map { entries } = &root.kind else {
        return 0;
    };
    entries
        .first()
        .map(|e| indent_at(text, e.line_start))
        .unwrap_or(0)
}

fn indent_at(text: &str, line_start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut p = line_start.min(bytes.len());
    let mut n = 0;
    while p < bytes.len() && bytes[p] == b' ' {
        n += 1;
        p += 1;
    }
    n
}

#[allow(clippy::too_many_lines)]
fn plan_map_merge(
    text: &str,
    entries: &[crate::yaml_scan::Entry],
    desired: &[(String, YValue)],
    block_indent: usize,
    splices: &mut Vec<Splice>,
) -> Result<()> {
    let child_indent = block_indent + 2;
    let mut deleted: Vec<bool> = vec![false; entries.len()];

    for (key, new_value) in desired {
        let Some(idx) = entries.iter().position(|e| &e.key == key) else {
            continue; // appended below, after deletions
        };
        let entry = &entries[idx];
        match (&entry.value.kind, new_value) {
            (NodeKind::Map { entries: sub }, YValue::Map(desired_sub)) => {
                plan_map_merge(text, sub, desired_sub, child_indent, splices)?;
            }
            (NodeKind::Seq { items }, YValue::Seq(desired_seq)) => {
                plan_seq_merge(text, items, desired_seq, child_indent, splices)?;
            }
            _ => {
                if !py_equal(&entry.value.data, new_value) {
                    splices.push(replace_value_splice(text, entry, new_value, child_indent));
                }
                // else: unchanged — keep the original bytes (comments/quoting)
            }
        }
    }

    // Delete entries absent from the desired state. ruamel's rule (verified
    // against atomic_config_replace): the entry's lines go together with the
    // comment/blank lines FOLLOWING it; comments above the entry survive.
    for (idx, entry) in entries.iter().enumerate() {
        if !desired.iter().any(|(k, _)| k == &entry.key) {
            deleted[idx] = true;
            splices.push(Splice {
                start: entry.line_start,
                end: entry.delete_end,
                seq: 0,
                replacement: String::new(),
            });
        }
    }

    // Append new keys after the last surviving entry.
    let insert_at = entries
        .iter()
        .enumerate()
        .rev()
        .find(|(idx, _)| !deleted[*idx])
        .map(|(_, e)| e.entry_end)
        .unwrap_or_else(|| entries.first().map(|e| e.line_start).unwrap_or(0));
    let mut appended = String::new();
    for (key, new_value) in desired {
        if !entries.iter().any(|e| &e.key == key) {
            // Appended entries live at the map's own entry indent.
            appended.push_str(&render_entry_line(key, new_value, block_indent));
        }
    }
    if !appended.is_empty() {
        splices.push(Splice {
            start: insert_at,
            end: insert_at,
            seq: 0,
            replacement: appended,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn plan_seq_merge(
    text: &str,
    items: &[crate::yaml_scan::Item],
    desired: &[YValue],
    child_indent: usize,
    splices: &mut Vec<Splice>,
) -> Result<()> {
    // ruamel re-dumps a changed sequence at its canonical item indent
    // (`child_indent`); unchanged items keep their original lines, re-indented
    // by the same delta so comments and quoting survive.
    let mut deleted: Vec<bool> = vec![false; items.len()];
    for (i, new_item) in desired.iter().enumerate() {
        if i >= items.len() {
            break; // appended below
        }
        let item = &items[i];
        let item_indent = indent_at(text, item.line_start);
        match (&item.value.kind, new_item) {
            (NodeKind::Map { entries: sub }, YValue::Map(desired_sub)) => {
                // A sequence item's mapping entries live two columns past the
                // dash: `- name: x` puts `name` at dash+2.
                plan_map_merge(text, sub, desired_sub, item_indent + 2, splices)?;
            }
            (NodeKind::Seq { items: sub }, YValue::Seq(desired_sub)) => {
                plan_seq_merge(text, sub, desired_sub, item_indent + 2, splices)?;
            }
            _ => {
                if !py_equal(&item.value.data, new_item) {
                    splices.push(Splice {
                        start: item.line_start,
                        end: item.entry_end,
                        seq: 0,
                        replacement: render_seq_items(std::slice::from_ref(new_item), child_indent),
                    });
                } else if item_indent != child_indent {
                    // Unchanged but re-indented: shift the original lines.
                    let original = &text[item.line_start..item.entry_end];
                    let delta = child_indent as isize - item_indent as isize;
                    splices.push(Splice {
                        start: item.line_start,
                        end: item.entry_end,
                        seq: 0,
                        replacement: shift_indent(original, delta),
                    });
                }
            }
        }
    }
    for (idx, item) in items.iter().enumerate() {
        if idx >= desired.len() {
            deleted[idx] = true;
            splices.push(Splice {
                start: item.line_start,
                end: item.delete_end,
                seq: 0,
                replacement: String::new(),
            });
        }
    }
    let insert_at = items
        .iter()
        .enumerate()
        .rev()
        .find(|(idx, _)| !deleted[*idx])
        .map(|(_, it)| it.entry_end)
        .unwrap_or(0);
    if desired.len() > items.len() {
        // Appended items render at the canonical indent (ruamel re-dumps the
        // whole sequence there).
        let extra = render_seq_items(&desired[items.len()..], child_indent);
        splices.push(Splice {
            start: insert_at,
            end: insert_at,
            seq: 0,
            replacement: extra,
        });
    }
    Ok(())
}

/// Shift every line of `text` by `delta` columns (positive adds spaces,
/// negative strips up to `-delta` leading spaces).
fn shift_indent(text: &str, delta: isize) -> String {
    if delta == 0 {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + delta.unsigned_abs());
    for line in text.split_inclusive('\n') {
        if delta > 0 {
            out.push_str(&" ".repeat(delta as usize));
            out.push_str(line);
        } else {
            let strip = (-delta) as usize;
            let mut removed = 0usize;
            let mut rest = line;
            while removed < strip && rest.starts_with(' ') {
                rest = &rest[1..];
                removed += 1;
            }
            out.push_str(rest);
        }
    }
    out
}

/// Replace an entry's value, keeping the key, colon and inline comment.
///
/// Rendering rules (derived empirically from ruamel round-trip behavior —
/// see the probes reproduced in migration/test_config_parity.py):
/// - a replaced scalar inherits the OLD node's style (double stays double,
///   single stays single, block stays block), except ambiguous YAML 1.1
///   words which always render double-quoted (the `_rt_value` hint);
/// - non-string new values render plain (an int replacing a double-quoted
///   string is plain);
/// - a collection replacing a flow collection renders in flow style;
///   otherwise block style;
/// - the inline comment's column is preserved when the new value fits
///   before it, with a minimum of one space.
fn replace_value_splice(
    text: &str,
    entry: &crate::yaml_scan::Entry,
    new_value: &YValue,
    child_indent: usize,
) -> Splice {
    let old_style = match &entry.value.kind {
        NodeKind::Scalar { style, .. } => Some(*style),
        _ => None,
    };
    // Char column of the inline comment's `#` on the key line.
    let hash_col = entry
        .inline_comment
        .map(|(h, _)| text[entry.line_start..h].chars().count());
    let comment_text = entry
        .inline_comment
        .map(|(h, e)| text[h..e].to_string())
        .unwrap_or_default();
    // Chars from the entry's line start through the colon.
    let colon_prefix_chars = text[entry.line_start..entry.colon_end].chars().count();

    let rendered = render_replacement(new_value, old_style, child_indent);
    let mut replacement = String::new();
    let mut value_end_chars = colon_prefix_chars;
    match &rendered {
        RenderedValue::Inline(token) => {
            replacement.push(' ');
            replacement.push_str(token);
            value_end_chars += 1 + token.chars().count();
        }
        RenderedValue::Block(header, body) => {
            if let Some(header) = header {
                replacement.push(' ');
                replacement.push_str(header);
            }
            replacement.push('\n');
            replacement.push_str(body);
        }
        RenderedValue::Empty => {}
    }
    if !comment_text.is_empty() {
        let col = hash_col.expect("comment text implies a column");
        let gap = col.saturating_sub(value_end_chars).max(1);
        for _ in 0..gap {
            replacement.push(' ');
        }
        replacement.push_str(&comment_text);
    }
    replacement.push('\n');
    Splice {
        start: entry.colon_end,
        end: entry.entry_end,
        replacement,
        seq: 0,
    }
}

/// How a replacement value renders into its slot.
enum RenderedValue {
    /// A single-line token placed after `key: `.
    Inline(String),
    /// Optional header token (block-scalar indicator) placed after `key: `
    /// plus the indented body lines that follow.
    Block(Option<String>, String),
    /// A null — `key:` with nothing after it.
    Empty,
}

fn render_replacement(
    value: &YValue,
    old_style: Option<crate::yaml_scan::ScalarStyle>,
    child_indent: usize,
) -> RenderedValue {
    use crate::yaml_scan::ScalarStyle;
    match value {
        YValue::Map(entries) => {
            if entries.is_empty() {
                return RenderedValue::Inline("{}".into());
            }
            if old_style == Some(ScalarStyle::Flow) {
                return RenderedValue::Inline(render_flow(value));
            }
            RenderedValue::Block(None, render_value(value, child_indent))
        }
        YValue::Seq(items) => {
            if items.is_empty() {
                return RenderedValue::Inline("[]".into());
            }
            if old_style == Some(ScalarStyle::Flow) {
                return RenderedValue::Inline(render_flow(value));
            }
            RenderedValue::Block(None, render_value(value, child_indent))
        }
        YValue::Null => RenderedValue::Empty,
        YValue::Str(s) => match old_style {
            // `_rt_value` force-quotes ambiguous words with a double-quote
            // hint, which overrides any inherited style.
            _ if YAML11_AMBIGUOUS_WORDS.contains(&s.to_ascii_lowercase().as_str()) => {
                RenderedValue::Inline(format!("\"{}\"", escape_double_quoted(s)))
            }
            Some(ScalarStyle::DoubleQuoted) | Some(ScalarStyle::Flow) => {
                RenderedValue::Inline(format!("\"{}\"", escape_double_quoted(s)))
            }
            Some(ScalarStyle::SingleQuoted) => {
                if s.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
                    RenderedValue::Inline(format!("\"{}\"", escape_double_quoted(s)))
                } else {
                    RenderedValue::Inline(format!("'{}'", s.replace('\'', "''")))
                }
            }
            Some(style @ (ScalarStyle::Literal | ScalarStyle::Folded)) => {
                let (header, body) =
                    render_block_scalar_text(s, style == ScalarStyle::Folded, child_indent);
                RenderedValue::Block(Some(header), body)
            }
            Some(ScalarStyle::Plain) | None => RenderedValue::Inline(render_string(s)),
        },
        scalar => RenderedValue::Inline(render_scalar_inline(scalar)),
    }
}

/// Render a string as a literal/folded block scalar with the chomping
/// indicator ruamel's emitter would choose. Returns `(header, body)`.
fn render_block_scalar_text(s: &str, folded: bool, indent: usize) -> (String, String) {
    let trailing = s.chars().rev().take_while(|c| *c == '\n').count();
    let indicator = match trailing {
        0 => format!("{}-", if folded { ">" } else { "|" }),
        1 => (if folded { ">" } else { "|" }).to_string(),
        _ => format!("{}+", if folded { ">" } else { "|" }),
    };
    let content = &s[..s.len() - trailing * '\n'.len_utf8()];
    let mut body = String::new();
    if folded {
        let mut first = true;
        let mut prev_blank = false;
        for line in content.split('\n') {
            if line.is_empty() {
                if !first {
                    body.push('\n');
                }
                prev_blank = true;
                continue;
            }
            if !first && !prev_blank {
                body.push(' ');
            }
            body.push_str(&" ".repeat(indent));
            body.push_str(line);
            prev_blank = false;
            first = false;
        }
    } else {
        for (i, line) in content.split('\n').enumerate() {
            if i > 0 {
                body.push('\n');
            }
            body.push_str(&" ".repeat(indent));
            body.push_str(line);
        }
    }
    (indicator, body)
}

/// Render a value in flow style (the slot previously held a flow collection).
fn render_flow(value: &YValue) -> String {
    match value {
        YValue::Map(entries) => {
            let parts: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", render_flow_key_str(k), render_flow_value_str(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        YValue::Seq(items) => {
            let parts: Vec<String> = items.iter().map(render_flow_value_str).collect();
            format!("[{}]", parts.join(", "))
        }
        other => render_flow_value_str(other),
    }
}

/// Flow-context KEY style: keys are not `_rt_value`-processed, so the
/// emitter's best style applies (single quotes for ambiguous words).
fn render_flow_key_str(s: &str) -> String {
    render_key_string(s)
}

/// Flow-context VALUE style: values carry the `_rt_value` double-quote hint
/// for ambiguous words (`[x, "y", z]`), single quotes for other specials.
fn render_flow_str(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return format!("\"{}\"", escape_double_quoted(s));
    }
    if YAML11_AMBIGUOUS_WORDS.contains(&s.to_ascii_lowercase().as_str()) {
        return format!("\"{}\"", escape_double_quoted(s));
    }
    if needs_quoting(s) {
        return format!("'{}'", s.replace('\'', "''"));
    }
    s.to_string()
}

fn render_flow_value_str(value: &YValue) -> String {
    match value {
        YValue::Null => "null".into(),
        YValue::Str(s) => render_flow_str(s),
        YValue::Map(_) | YValue::Seq(_) => render_flow(value),
        other => render_scalar_inline(other),
    }
}

fn apply_splices(text: &str, mut splices: Vec<Splice>) -> Result<String> {
    // Apply from the end of the document backwards so earlier offsets stay
    // valid. Zero-width inserts are allowed at splice boundaries; ranges
    // must never otherwise overlap. Equal-position inserts apply in reverse
    // plan order (see `Splice::seq`).
    for (i, s) in splices.iter_mut().enumerate() {
        s.seq = i;
    }
    splices.sort_by_key(|s| std::cmp::Reverse((s.start, s.end, s.seq)));
    let mut out = text.to_string();
    let mut applied: Vec<(usize, usize)> = Vec::new();
    for s in &splices {
        if s.end < s.start {
            return Err(EditError::Internal(format!(
                "bad splice {}..{}",
                s.start, s.end
            )));
        }
        for &(a, b) in &applied {
            let conflicts = if s.start == s.end {
                a < s.start && s.start < b
            } else {
                s.start < b && a < s.end
            };
            if conflicts {
                return Err(EditError::Internal(format!(
                    "overlapping splices at {}..{} and {}..{}",
                    a, b, s.start, s.end
                )));
            }
        }
        applied.push((s.start, s.end));
        out.replace_range(s.start..s.end, &s.replacement);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Fresh rendering (ruamel-compatible conventions)
// ---------------------------------------------------------------------------

fn render_entry_line(key: &str, value: &YValue, indent: usize) -> String {
    let mut line = format!("{}{}:", " ".repeat(indent), render_key(key));
    match value {
        YValue::Map(entries) if entries.is_empty() => {
            // ruamel renders an emptied map as flow `{}`.
            line.push_str(" {}\n");
        }
        YValue::Seq(items) if items.is_empty() => {
            line.push_str(" []\n");
        }
        YValue::Map(_) | YValue::Seq(_) => {
            line.push('\n');
            line.push_str(&render_value(value, indent + 2));
        }
        YValue::Null => {
            // ruamel renders null as an empty value: `key:` not `key: null`.
            line.push('\n');
        }
        scalar => {
            line.push(' ');
            line.push_str(&render_scalar_inline(scalar));
            line.push('\n');
        }
    }
    line
}

fn render_value(value: &YValue, indent: usize) -> String {
    match value {
        YValue::Map(entries) => render_map(entries, indent),
        YValue::Seq(items) => render_seq(items, indent),
        scalar => format!("{}{}\n", " ".repeat(indent), render_scalar_inline(scalar)),
    }
}

fn render_map(entries: &[(String, YValue)], indent: usize) -> String {
    let mut out = String::new();
    for (k, v) in entries {
        out.push_str(&render_entry_line(k, v, indent));
    }
    out
}

fn render_seq(items: &[YValue], dash_indent: usize) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            YValue::Map(entries) if !entries.is_empty() => {
                // First entry inline after the dash; continuation entries at
                // dash_indent + 2 (ruamel indent(mapping=2, sequence=4, offset=2)).
                let (k, v) = &entries[0];
                let cont_indent = dash_indent + 2;
                let head = format!("{}- ", " ".repeat(dash_indent));
                match v {
                    YValue::Map(_) | YValue::Seq(_) => {
                        out.push_str(&head);
                        out.push_str(&render_key(k));
                        out.push_str(":\n");
                        out.push_str(&render_value(v, cont_indent));
                    }
                    scalar => {
                        out.push_str(&head);
                        out.push_str(&render_key(k));
                        out.push_str(": ");
                        out.push_str(&render_scalar_inline(scalar));
                        out.push('\n');
                    }
                }
                out.push_str(&render_map(&entries[1..], cont_indent));
            }
            YValue::Map(_) => {
                // empty map item → flow
                out.push_str(&" ".repeat(dash_indent));
                out.push_str("- {}\n");
            }
            YValue::Seq(_) => {
                out.push_str(&" ".repeat(dash_indent));
                out.push_str("- \n");
                out.push_str(&render_seq(std::slice::from_ref(item), dash_indent + 2));
            }
            scalar => {
                out.push_str(&" ".repeat(dash_indent));
                out.push_str("- ");
                out.push_str(&render_scalar_inline(scalar));
                out.push('\n');
            }
        }
    }
    out
}

fn render_seq_items(items: &[YValue], dash_indent: usize) -> String {
    render_seq(items, dash_indent)
}

fn render_key(key: &str) -> String {
    render_key_string(key)
}

/// Render a scalar inline. Null renders empty (ruamel emits `key:`, not
/// `key: null`); strings a YAML 1.1 reader would resolve to a non-string are
/// quoted (ruamel's emitter picks single quotes for the simple ambiguous
/// words); everything else plain (no folding at width=2**31-1).
fn render_scalar_inline(v: &YValue) -> String {
    match v {
        YValue::Null => String::new(),
        YValue::Bool(true) => "true".into(),
        YValue::Bool(false) => "false".into(),
        YValue::Int(i) => i.to_string(),
        YValue::Float(x) => render_float(*x),
        YValue::Str(s) => render_string(s),
        YValue::Map(_) | YValue::Seq(_) => "{}/[] are block-rendered; internal error".into(),
    }
}

fn render_float(x: f64) -> String {
    if x.is_nan() {
        return ".nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            ".inf".into()
        } else {
            "-.inf".into()
        };
    }
    // Python repr(): shortest round-trip digits, positional for
    // -4 <= exp10 < 16, scientific with a sign and >=2-digit exponent
    // otherwise ("1e+30", "1.5e-05").
    let sci = format!("{x:e}"); // e.g. "1.5e0", "1e30", "-3e-7"
    let (mantissa, exp_str) = sci.split_once('e').expect("LowerExp format");
    let exp: i32 = exp_str.parse().expect("exponent digits");
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if x < 0.0 || (x == 0.0 && x.is_sign_negative()) {
        "-"
    } else {
        ""
    };
    if (-4..16).contains(&exp) {
        // Positional: decimal point sits at exp+1 digits in.
        let mut out = String::new();
        let point = exp + 1; // digits before the decimal point
        if point <= 0 {
            out.push_str("0.");
            for _ in 0..(-point) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if (point as usize) >= digits.len() {
            out.push_str(&digits);
            for _ in 0..(point as usize - digits.len()) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            out.push_str(&digits[..point as usize]);
            out.push('.');
            out.push_str(&digits[point as usize..]);
        }
        format!("{sign}{out}")
    } else {
        let (head, tail) = if digits.len() > 1 {
            (&digits[..1], &digits[1..])
        } else {
            (digits.as_str(), "")
        };
        let mantissa_out = if tail.is_empty() {
            head.to_string()
        } else {
            format!("{head}.{tail}")
        };
        let exp_char = if exp < 0 { '-' } else { '+' };
        // Python pads the exponent to at least two digits: "1e-05".
        format!("{sign}{mantissa_out}e{exp_char}{:02}", exp.abs())
    }
}

/// Render a VALUE string. Values pass through Python's `_rt_value`, which
/// force-quotes YAML 1.1-ambiguous words with a double-quote hint the
/// emitter honors (`f: "off"`), so ambiguous words render double-quoted.
fn render_string(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if YAML11_AMBIGUOUS_WORDS.contains(&s.to_ascii_lowercase().as_str()) {
        return format!("\"{}\"", escape_double_quoted(s));
    }
    if needs_quoting(s) {
        if s.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
            return format!("\"{}\"", escape_double_quoted(s));
        }
        return format!("'{}'", s.replace('\'', "''"));
    }
    s.to_string()
}

/// Render a KEY string. Keys are NOT processed by `_rt_value` — the emitter's
/// best style applies, which picks single quotes for ambiguous words.
fn render_key_string(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return format!("\"{}\"", escape_double_quoted(s));
    }
    if YAML11_AMBIGUOUS_WORDS.contains(&s.to_ascii_lowercase().as_str()) || needs_quoting(s) {
        return format!("'{}'", s.replace('\'', "''"));
    }
    s.to_string()
}

fn needs_quoting(s: &str) -> bool {
    // Would a plain emission resolve to a non-string, or break the parser?
    match crate::yaml_doc::resolve_plain_scalar(s) {
        YValue::Str(_) => {}
        _ => return true,
    }
    let first = s.chars().next().expect("non-empty");
    if "-?:,[]{}#&*!|>'\"%@`".contains(first) {
        // `-`, `?`, `:` are only special followed by space; plain scalars may
        // start with e.g. `-2`. Be conservative except for that common case.
        match first {
            '-' | '?' | ':' if s.len() > 1 && !s.chars().nth(1).unwrap_or(' ').is_whitespace() => {}
            _ => return true,
        }
    }
    if s.contains(": ") || s.contains(" #") || s.ends_with(':') || s.ends_with(' ') {
        return true;
    }
    if s.starts_with(' ') || s.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Atomic write (temp file beside target + fsync + replace)
// ---------------------------------------------------------------------------

/// Persist `content` atomically: temp file created beside the target, fsync'd
/// and renamed over it (mirrors Python `_atomic_write`). On Unix the original
/// file's mode is preserved; a created file is 0600.
pub fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let existing_mode = fs::metadata(path).ok().map(|m| file_mode(&m));
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("config");
    let tmp = dir.join(format!(
        ".{stem}_tmp_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    write_tmp_and_replace(&tmp, path, content, existing_mode)
}

fn write_tmp_and_replace(
    tmp: &Path,
    target: &Path,
    content: &str,
    existing_mode: Option<u32>,
) -> std::io::Result<()> {
    use std::io::Write;
    let file = fs::File::create(tmp)?;
    restrict_mode(&file, existing_mode.is_none());
    {
        let mut w = std::io::BufWriter::new(&file);
        w.write_all(content.as_bytes())?;
        w.flush()?;
    }
    file.sync_all()?;
    drop(file);
    if let Some(mode) = existing_mode {
        apply_mode(tmp, mode);
    }
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(tmp);
            Err(e)
        }
    }
}

#[cfg(unix)]
fn file_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode()
}

#[cfg(not(unix))]
fn file_mode(_meta: &fs::Metadata) -> u32 {
    0
}

#[cfg(unix)]
fn restrict_mode(file: &fs::File, created: bool) {
    use std::os::unix::fs::PermissionsExt;
    if created {
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
fn restrict_mode(_file: &fs::File, _created: bool) {}

#[cfg(unix)]
fn apply_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn apply_mode(_path: &Path, _mode: u32) {}

/// Full save primitive: create/merge/verify/atomic-replace.
/// `extra_content_on_create` is appended only when the file is being created
/// (re-appending it on every rewrite is what clobbered user comments in #92554).
pub fn atomic_roundtrip_yaml_save(
    path: &Path,
    new_state: &Json,
    extra_content_on_create: Option<&str>,
) -> Result<()> {
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let creating = existing.trim().is_empty();
    let mut content = if creating {
        render_document(&yvalue_from_json(new_state)?)?
    } else {
        merge_roundtrip_text(&existing, new_state)?
    };
    if creating {
        if let Some(extra) = extra_content_on_create {
            content.push_str(extra);
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    atomic_write(path, &content)?;
    Ok(())
}
