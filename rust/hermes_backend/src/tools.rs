//! Tool registry and dispatch — the Rust counterpart of `tools/registry.py`
//! and `model_tools.handle_function_call`.
//!
//! Tools are self-registering at construction time and expose an OpenAI-style
//! JSON schema. Dispatch is fallible and bounded so a hostile tool result can
//! never bloat model context across retries.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::error::{BackendError, Result};
use crate::llm::ToolSpec;

const MAX_TOOL_OUTPUT_CHARS: usize = 20_000;
const MAX_READ_BYTES: u64 = 1_000_000;

/// Per-call context shared with every tool.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Filesystem tools cannot escape this directory.
    pub allowed_root: PathBuf,
    /// Profile-aware Hermes home.
    pub home: PathBuf,
    /// `file_read_max_chars` from the Python config (default 100,000).
    /// Injected here rather than read from a process-global env var so the
    /// correct profile's value is used.
    pub read_max_chars: usize,
}

/// One injected execution request. The sink stands in for Python's
/// `env.execute` / `process_registry` so parity tests never spawn a process.
#[derive(Debug, Clone)]
pub struct SinkRequest {
    pub tool: &'static str,
    pub args: Value,
}

/// Deterministic command/process sink. Returns the *raw* result dict that the
/// Python finalizer receives; the handlers below own the model-facing shape.
pub type CommandSink = Arc<dyn Fn(&SinkRequest) -> Result<Value> + Send + Sync>;

/// Production stub. The native backend has no live network/kernel/DB executor
/// yet: failing with a typed error is safer than pretending a side effect ran.
/// A later slice injects the real runners through `Registry::builtin_with_sink`.
pub fn no_executor(request: &SinkRequest) -> Result<Value> {
    Err(BackendError::Tool(format!(
        "{}: no command executor configured; native side effects are not implemented",
        request.tool
    )))
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn parameters(&self) -> Value;
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String>;
}

struct CurrentTime;
impl Tool for CurrentTime {
    fn name(&self) -> &'static str {
        "current_time"
    }
    fn description(&self) -> &'static str {
        "Return the current UTC time in RFC 3339 format."
    }
    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    fn execute(&self, _args: &Value, _ctx: &ToolContext) -> Result<String> {
        Ok(crate::time::now_rfc3339())
    }
}

struct Echo;
impl Tool for Echo {
    fn name(&self) -> &'static str {
        "echo"
    }
    fn description(&self) -> &'static str {
        "Return the supplied message verbatim. Useful for testing the tool loop."
    }
    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {"message": {"type": "string"}}, "required": ["message"]})
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Tool("echo: missing 'message'".to_string()))?;
        Ok(message.to_string())
    }
}

/// Python `json.dumps` separators (`, ` / `: `) with `ensure_ascii=False`.
/// Tool results are JSON *strings* on the wire, so the separator bytes and key
/// insertion order are part of the contract the model sees.
fn py_json_dumps_utf8(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\u{08}' => out.push_str("\\b"),
                    '\u{0c}' => out.push_str("\\f"),
                    c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(py_json_dumps_utf8)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    py_json_dumps_utf8(&Value::String(k.clone())),
                    py_json_dumps_utf8(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python `json.dumps(value, indent=2, ensure_ascii=False)`. Scalars are
/// identical to the default-separator form; only arrays and objects gain the
/// newline + two-space-per-level layout. `web_search`/`web_extract` serialize
/// with `indent=2`, so these bytes are part of the model-facing contract.
fn py_json_dumps_utf8_indent2(value: &Value) -> String {
    fn write(value: &Value, level: usize, out: &mut String) {
        match value {
            Value::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push('\n');
                    out.push_str(&"  ".repeat(level + 1));
                    write(item, level + 1, out);
                }
                out.push('\n');
                out.push_str(&"  ".repeat(level));
                out.push(']');
            }
            Value::Object(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (index, (key, item)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push('\n');
                    out.push_str(&"  ".repeat(level + 1));
                    out.push_str(&py_json_dumps_utf8(&Value::String(key.clone())));
                    out.push_str(": ");
                    write(item, level + 1, out);
                }
                out.push('\n');
                out.push_str(&"  ".repeat(level));
                out.push('}');
            }
            scalar => out.push_str(&py_json_dumps_utf8(scalar)),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out
}

fn thousands(value: usize) -> String {
    let digits = value.to_string();
    let bytes = digits.as_bytes();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
}

/// Trim line-numbered content to the last complete line within the char budget.
/// Returns `(kept_text, lines_kept)`.
fn truncate_to_char_budget(content: &str, max_chars: usize) -> (String, usize) {
    if content.chars().count() <= max_chars {
        let kept = if content.is_empty() {
            0
        } else {
            content.matches('\n').count() + 1
        };
        return (content.to_string(), kept);
    }
    let mut kept: Vec<String> = Vec::new();
    let mut running = 0usize;
    for line in content.split('\n') {
        let addition = line.chars().count() + if kept.is_empty() { 0 } else { 1 };
        if running + addition > max_chars {
            break;
        }
        kept.push(line.to_string());
        running += addition;
    }
    if kept.is_empty() {
        let first = content.split('\n').next().unwrap_or("");
        kept.push(first.chars().take(max_chars).collect());
    }
    let lines_kept = kept.len();
    (kept.join("\n"), lines_kept)
}

/// Resolve a user-supplied path within `allowed_root`, rejecting both lexical
/// (`..`) and symlink escapes. Shared by read_file and write_file so both
/// enforce the same workspace boundary with identical error text.
fn resolve_within_root(requested: &str, ctx: &ToolContext, tool: &str) -> Result<PathBuf> {
    let path = Path::new(requested);
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        ctx.allowed_root.join(path)
    };

    let root = ctx
        .allowed_root
        .canonicalize()
        .unwrap_or_else(|_| ctx.allowed_root.clone());
    // Lexical check first: a `../../` path must be rejected even when the
    // target does not exist (otherwise a missing-path error would leak the
    // guard). Symlink escapes are caught by the canonicalize check below.
    let mut lexical = PathBuf::new();
    for component in candidate.components() {
        match component {
            std::path::Component::ParentDir => {
                if !lexical.pop() {
                    return Err(BackendError::Tool(format!(
                        "{tool}: path escapes the workspace root"
                    )));
                }
            }
            other => lexical.push(other.as_os_str()),
        }
    }
    if !lexical.starts_with(&ctx.allowed_root) {
        return Err(BackendError::Tool(format!(
            "{tool}: path escapes the workspace root"
        )));
    }
    if candidate.exists() {
        let resolved = candidate
            .canonicalize()
            .map_err(|e| BackendError::Tool(format!("{tool}: {e}")))?;
        if !resolved.starts_with(&root) {
            return Err(BackendError::Tool(format!(
                "{tool}: path escapes the workspace root"
            )));
        }
    }
    Ok(candidate)
}

struct ReadFile;
impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }
    fn description(&self) -> &'static str {
        "Read a text file with line numbers and pagination. Use this instead of cat/head/tail in terminal. Output format: 'LINE_NUM|CONTENT'. Suggests similar filenames if not found. Use offset and limit for large files. Reads exceeding ~100K characters are truncated on a line boundary and return a next_offset; continue with offset to read the rest. Documents auto-extract to readable text: .ipynb, Office (.docx/.xlsx/.pptx and legacy .doc/.ppt/.xls), PDF (text layer), OpenDocument, RTF, EPUB, SQLite (.db/.sqlite: schema, row counts, first rows). Cannot read images/binary — use vision_analyze for images."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the file to read (absolute, relative, or ~/path)"},
                "offset": {"type": "integer", "description": "Line number to start reading from (1-indexed, default: 1)", "default": 1, "minimum": 1},
                "limit": {"type": "integer", "description": "Maximum number of lines to read (default: 2000, max: 2000). Reads are additionally capped at a ~100K-character budget with a next_offset continuation.", "default": 2000, "maximum": 2000}
            },
            "required": ["path"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        let requested = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Tool("read_file: missing 'path'".to_string()))?;
        let candidate = resolve_within_root(requested, ctx, "read_file")?;

        let offset = args
            .get("offset")
            .and_then(Value::as_i64)
            .unwrap_or(1)
            .max(1) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(2000)
            .clamp(1, 2000) as usize;

        if !candidate.exists() {
            let mut out = Map::new();
            out.insert("content".to_string(), Value::String(String::new()));
            out.insert("total_lines".to_string(), Value::Number(0.into()));
            out.insert("file_size".to_string(), Value::Number(0.into()));
            out.insert("truncated".to_string(), Value::Bool(false));
            out.insert("is_binary".to_string(), Value::Bool(false));
            out.insert("is_image".to_string(), Value::Bool(false));
            out.insert(
                "error".to_string(),
                Value::String(format!("File not found: {requested}")),
            );
            out.insert("not_found".to_string(), Value::Bool(true));
            return Ok(py_json_dumps_utf8(&Value::Object(out)));
        }

        let bytes = fs::read(&candidate)?;
        let file_size = bytes.len();
        if file_size as u64 > MAX_READ_BYTES {
            return Err(BackendError::Tool("read_file: file too large".to_string()));
        }
        let text =
            String::from_utf8(bytes).map_err(|e| BackendError::Tool(format!("read_file: {e}")))?;
        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();

        let end = (offset + limit - 1).min(total_lines);
        let selected: Vec<&str> = if offset <= total_lines {
            lines[(offset - 1)..end].to_vec()
        } else {
            Vec::new()
        };
        let mut content = selected
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{}|{}", offset + i, line))
            .collect::<Vec<_>>()
            .join("\n");
        let page_truncated = end < total_lines;

        let mut out = Map::new();
        out.insert("content".to_string(), Value::String(content.clone()));
        out.insert("total_lines".to_string(), Value::Number(total_lines.into()));
        out.insert("file_size".to_string(), Value::Number(file_size.into()));
        out.insert("truncated".to_string(), Value::Bool(page_truncated));

        if total_lines == 0 {
            out.insert(
                "hint".to_string(),
                Value::String("File is empty (0 bytes).".to_string()),
            );
        } else if page_truncated {
            out.insert(
                "hint".to_string(),
                Value::String(format!(
                    "Use offset={} to continue reading (showing {}-{} of {} lines)",
                    end + 1,
                    offset,
                    end,
                    total_lines
                )),
            );
        }
        out.insert("is_binary".to_string(), Value::Bool(false));
        out.insert("is_image".to_string(), Value::Bool(false));
        out.insert("not_found".to_string(), Value::Bool(false));

        if content.chars().count() > ctx.read_max_chars {
            let (trimmed, lines_kept) = truncate_to_char_budget(&content, ctx.read_max_chars);
            content = trimmed;
            let next_offset = offset + lines_kept;
            out.insert("content".to_string(), Value::String(content.clone()));
            out.insert("truncated".to_string(), Value::Bool(true));
            out.insert(
                "truncated_by".to_string(),
                Value::String("bytes".to_string()),
            );
            out.insert("next_offset".to_string(), Value::Number(next_offset.into()));
            out.insert(
                "hint".to_string(),
                Value::String(format!(
                    "Output truncated at the {}-char read budget after {} line(s) (showing lines {}-{} of {}). Use offset={} to continue.",
                    thousands(ctx.read_max_chars),
                    lines_kept,
                    offset,
                    next_offset - 1,
                    total_lines,
                    next_offset
                )),
            );
        }
        Ok(py_json_dumps_utf8(&Value::Object(out)))
    }
}

/// Python `LintResult.to_dict()` for extensions with no linter (e.g. `.txt`):
/// `{"status": "skipped", "message": "No linter for <ext> files"}`. Linting the
/// many linted languages requires the Python toolchain; those are out of scope
/// for the native handler, which reports the same skipped shape for every ext.
fn write_lint(path: &Path) -> Value {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let ext_token = if ext.is_empty() {
        String::new()
    } else {
        format!(".{}", ext.to_lowercase())
    };
    json!({
        "status": "skipped",
        "message": format!("No linter for {} files", ext_token),
    })
}

/// F4.5 — native counterpart of Python `tools.file_tools.write_file_tool`,
/// serializing `WriteResult.to_dict()` byte-for-byte.
struct WriteFile;
impl Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }
    fn description(&self) -> &'static str {
        "Write content to a file, completely replacing existing content. Use this instead of echo/cat heredoc in terminal. Creates parent directories automatically. OVERWRITES the entire file — use 'patch' for targeted edits. For an EXISTING file, call read_file first: write_file refuses (file untouched) when this task has no current full read/write of the file or the file changed on disk since; on refusal, read_file, merge, then retry. Auto-runs syntax checks on .py/.json/.yaml/.toml and other linted languages; only NEW errors introduced by this write are surfaced (pre-existing errors are filtered out). The result's verified:true means the on-disk content hash was confirmed — do NOT re-read the file to check the write landed."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the file to write (will be created if it doesn't exist, overwritten if it does)"},
                "content": {"type": "string", "description": "Complete content to write to the file"}
            },
            "required": ["path", "content"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        let requested = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Tool("write_file: missing 'path'".to_string()))?;
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Tool("write_file: missing 'content'".to_string()))?;
        let candidate = resolve_within_root(requested, ctx, "write_file")?;

        // Bounded write cap. Python has no equivalent constant; MAX_READ_BYTES
        // is reused here as a documented safety ceiling for native writes.
        let bytes = content.as_bytes();
        if bytes.len() as u64 > MAX_READ_BYTES {
            return Err(BackendError::Tool(
                "write_file: content too large".to_string(),
            ));
        }

        if let Some(parent) = candidate.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&candidate, bytes)?;

        // Python's `verified` is the sha256 match of the intended bytes against
        // the on-disk bytes; a read-back byte comparison is equivalent here.
        let verified = fs::read(&candidate)
            .map(|on_disk| on_disk == bytes)
            .unwrap_or(false);
        let dirs_created = Path::new(requested)
            .parent()
            .is_some_and(|p| !p.as_os_str().is_empty());

        let mut out = Map::new();
        out.insert(
            "bytes_written".to_string(),
            Value::Number(bytes.len().into()),
        );
        out.insert("dirs_created".to_string(), Value::Bool(dirs_created));
        out.insert("verified".to_string(), Value::Bool(verified));
        out.insert("lint".to_string(), write_lint(&candidate));
        Ok(py_json_dumps_utf8(&Value::Object(out)))
    }
}

// ── F4.6 — patch / search_files ───────────────────────────────────────────
// The two remaining "real" file tools. Both emit the exact `PatchResult.to_dict()`
// / `SearchResult.to_dict(densify=True)` shapes from
// `tools/file_operations_common.py`, wrapped in Python `json.dumps` bytes.

/// `difflib.SequenceMatcher.find_longest_match` for small inputs. Python's
/// "popular element" junk heuristic only fires above 200 lines, so it is
/// intentionally absent here (the file tools cap their diff far below that).
fn longest_match(
    a: &[&str],
    b: &[&str],
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> (usize, usize, usize) {
    let mut b2j: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, item) in b.iter().enumerate().take(bhi).skip(blo) {
        b2j.entry(*item).or_default().push(j);
    }
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    let mut best = (alo, blo, 0usize);
    for (i, item) in a.iter().enumerate().take(ahi).skip(alo) {
        let mut next: HashMap<usize, usize> = HashMap::new();
        if let Some(hits) = b2j.get(item) {
            for &j in hits {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = j2len.get(&j.wrapping_sub(1)).copied().unwrap_or(0) + 1;
                next.insert(j, k);
                if k > best.2 {
                    best = (i + 1 - k, j + 1 - k, k);
                }
            }
        }
        j2len = next;
    }
    let (mut i, mut j, mut size) = best;
    while i > alo && j > blo && a[i - 1] == b[j - 1] {
        i -= 1;
        j -= 1;
    }
    while i + size < ahi && j + size < bhi && a[i + size] == b[j + size] {
        size += 1;
    }
    (i, j, size)
}

fn matching_blocks(a: &[&str], b: &[&str]) -> Vec<(usize, usize, usize)> {
    let mut queue = vec![(0usize, a.len(), 0usize, b.len())];
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest_match(a, b, alo, ahi, blo, bhi);
        if k == 0 {
            continue;
        }
        found.push((i, j, k));
        if alo < i && blo < j {
            queue.push((alo, i, blo, j));
        }
        if i + k < ahi && j + k < bhi {
            queue.push((i + k, ahi, j + k, bhi));
        }
    }
    found.sort_unstable();
    let mut merged: Vec<(usize, usize, usize)> = Vec::new();
    for (i, j, k) in found {
        if let Some(last) = merged.last_mut() {
            if last.0 + last.2 == i && last.1 + last.2 == j {
                last.2 += k;
                continue;
            }
        }
        merged.push((i, j, k));
    }
    merged.push((a.len(), b.len(), 0));
    merged
}

type Opcode = (&'static str, usize, usize, usize, usize);

fn diff_opcodes(a: &[&str], b: &[&str]) -> Vec<Opcode> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    for (ai, bj, size) in matching_blocks(a, b) {
        let tag = if i < ai && j < bj {
            "replace"
        } else if i < ai {
            "delete"
        } else if j < bj {
            "insert"
        } else {
            "equal"
        };
        if i < ai || j < bj {
            out.push((tag, i, ai, j, bj));
        }
        i = ai + size;
        j = bj + size;
        if size > 0 {
            out.push(("equal", ai, i, bj, j));
        }
    }
    out
}

fn grouped_opcodes(mut codes: Vec<Opcode>, n: usize) -> Vec<Vec<Opcode>> {
    if codes.is_empty() {
        codes.push(("equal", 0, 1, 0, 1));
    }
    if codes[0].0 == "equal" {
        let t = codes[0];
        codes[0] = (
            t.0,
            t.1.max(t.2.saturating_sub(n)),
            t.2,
            t.3.max(t.4.saturating_sub(n)),
            t.4,
        );
    }
    let last = codes.len() - 1;
    if codes[last].0 == "equal" {
        let t = codes[last];
        codes[last] = (t.0, t.1, t.2.min(t.1 + n), t.3, t.4.min(t.3 + n));
    }
    let nn = n + n;
    let mut groups = Vec::new();
    let mut group: Vec<Opcode> = Vec::new();
    for (tag, i1, i2, j1, j2) in codes {
        if tag == "equal" && i2 - i1 > nn {
            group.push((tag, i1, i2.min(i1 + n), j1, j2.min(j1 + n)));
            groups.push(std::mem::take(&mut group));
            group.push((
                tag,
                i1.max(i2.saturating_sub(n)),
                i2,
                j1.max(j2.saturating_sub(n)),
                j2,
            ));
        } else {
            group.push((tag, i1, i2, j1, j2));
        }
    }
    if !group.is_empty() && !(group.len() == 1 && group[0].0 == "equal") {
        groups.push(group);
    }
    groups
}

fn format_range(start: usize, stop: usize) -> String {
    let beginning = start + 1;
    let length = stop - start;
    if length == 1 {
        beginning.to_string()
    } else {
        let begin = if length == 0 {
            beginning - 1
        } else {
            beginning
        };
        format!("{begin},{length}")
    }
}

/// Python `difflib.unified_diff(..., n=3)` over `splitlines(keepends=True)`.
fn py_unified_diff(old: &str, new: &str, filename: &str) -> String {
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let groups = grouped_opcodes(diff_opcodes(&old_lines, &new_lines), 3);
    if groups.is_empty() {
        return String::new();
    }
    let mut out = format!("--- a/{filename}\n+++ b/{filename}\n");
    for group in groups {
        let (first, last) = (group[0], group[group.len() - 1]);
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            format_range(first.1, last.2),
            format_range(first.3, last.4)
        ));
        for (tag, i1, i2, j1, j2) in group {
            match tag {
                "equal" => {
                    for line in &old_lines[i1..i2] {
                        out.push(' ');
                        out.push_str(line);
                    }
                }
                "delete" => {
                    for line in &old_lines[i1..i2] {
                        out.push('-');
                        out.push_str(line);
                    }
                }
                "insert" => {
                    for line in &new_lines[j1..j2] {
                        out.push('+');
                        out.push_str(line);
                    }
                }
                // Python difflib emits the removed lines THEN the added lines.
                "replace" => {
                    for line in &old_lines[i1..i2] {
                        out.push('-');
                        out.push_str(line);
                    }
                    for line in &new_lines[j1..j2] {
                        out.push('+');
                        out.push_str(line);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// A deliberately small backtracking regex matcher covering the syntax the
/// search tool actually sees: literals, `.`, `*`/`+`/`?`, `[...]`, `^`/`$`,
/// alternation, groups and the `(?i)` flag. It is not a full ripgrep engine;
/// exotic constructs are treated literally and documented as a parity gap.
#[derive(Clone, Debug)]
enum Rx {
    Empty,
    Lit(char),
    Any,
    Class {
        neg: bool,
        ranges: Vec<(char, char)>,
    },
    Start,
    End,
    Seq(Vec<Rx>),
    Alt(Vec<Rx>),
    Repeat(Box<Rx>, usize, Option<usize>),
}

struct RxParser {
    chars: Vec<char>,
    pos: usize,
}

impl RxParser {
    fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.chars().collect(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse(mut self) -> Rx {
        self.alt()
    }

    fn alt(&mut self) -> Rx {
        let mut branches = vec![self.seq()];
        while self.peek() == Some('|') {
            self.next();
            branches.push(self.seq());
        }
        if branches.len() == 1 {
            branches.remove(0)
        } else {
            Rx::Alt(branches)
        }
    }

    fn seq(&mut self) -> Rx {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            parts.push(self.repeat());
        }
        if parts.is_empty() {
            Rx::Empty
        } else if parts.len() == 1 {
            parts.remove(0)
        } else {
            Rx::Seq(parts)
        }
    }

    fn repeat(&mut self) -> Rx {
        let atom = self.atom();
        match self.peek() {
            Some('*') => {
                self.next();
                Rx::Repeat(Box::new(atom), 0, None)
            }
            Some('+') => {
                self.next();
                Rx::Repeat(Box::new(atom), 1, None)
            }
            Some('?') => {
                self.next();
                Rx::Repeat(Box::new(atom), 0, Some(1))
            }
            _ => atom,
        }
    }

    fn atom(&mut self) -> Rx {
        match self.next() {
            None => Rx::Empty,
            Some('(') => {
                // Non-capturing groups `(?:...)` are rewritten to `(` before
                // parsing; any leftover `(?...)` flag group is simply skipped.
                if self.peek() == Some('?') {
                    self.next();
                    if self.peek() == Some(':') {
                        self.next();
                    } else {
                        while let Some(c) = self.next() {
                            if c == ')' {
                                return Rx::Empty;
                            }
                            if c == ':' {
                                break;
                            }
                        }
                    }
                }
                let inner = self.alt();
                if self.peek() == Some(')') {
                    self.next();
                }
                inner
            }
            Some('[') => self.class(),
            Some('.') => Rx::Any,
            Some('^') => Rx::Start,
            Some('$') => Rx::End,
            Some('\\') => self.escape(),
            Some(c) => Rx::Lit(c),
        }
    }

    fn class_char(&mut self) -> char {
        if self.peek() == Some('\\') {
            self.next();
        }
        self.next().unwrap_or(']')
    }

    fn class(&mut self) -> Rx {
        let neg = self.peek() == Some('^');
        if neg {
            self.next();
        }
        let mut ranges = Vec::new();
        while let Some(c) = self.peek() {
            if c == ']' {
                self.next();
                break;
            }
            let first = self.class_char();
            if self.peek() == Some('-') {
                self.next();
                let second = self.class_char();
                ranges.push((first, second));
            } else {
                ranges.push((first, first));
            }
        }
        Rx::Class { neg, ranges }
    }

    fn escape(&mut self) -> Rx {
        match self.next() {
            Some('d') => Rx::Class {
                neg: false,
                ranges: vec![('0', '9')],
            },
            Some('w') => Rx::Class {
                neg: false,
                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
            },
            Some('s') => Rx::Class {
                neg: false,
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
            },
            Some(c) => Rx::Lit(c),
            None => Rx::Empty,
        }
    }
}

fn char_eq(a: char, b: char, ci: bool) -> bool {
    if ci {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

fn rx_ends(rx: &Rx, chars: &[char], pos: usize, ci: bool) -> Vec<usize> {
    match rx {
        Rx::Empty => vec![pos],
        Rx::Lit(c) => {
            if pos < chars.len() && char_eq(*c, chars[pos], ci) {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        Rx::Any => {
            if pos < chars.len() && chars[pos] != '\n' {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        Rx::Class { neg, ranges } => {
            if pos >= chars.len() {
                return Vec::new();
            }
            let ch = if ci {
                chars[pos].to_ascii_lowercase()
            } else {
                chars[pos]
            };
            let hit = ranges.iter().any(|&(lo, hi)| {
                let (lo, hi) = if ci {
                    (lo.to_ascii_lowercase(), hi.to_ascii_lowercase())
                } else {
                    (lo, hi)
                };
                ch >= lo && ch <= hi
            });
            if hit != *neg {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        Rx::Start => {
            if pos == 0 {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Rx::End => {
            if pos == chars.len() {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Rx::Seq(parts) => {
            let mut positions = vec![pos];
            for part in parts {
                let mut next = Vec::new();
                for p in positions {
                    for end in rx_ends(part, chars, p, ci) {
                        if !next.contains(&end) {
                            next.push(end);
                        }
                    }
                }
                positions = next;
                if positions.is_empty() {
                    break;
                }
            }
            positions
        }
        Rx::Alt(branches) => {
            let mut out = Vec::new();
            for branch in branches {
                for end in rx_ends(branch, chars, pos, ci) {
                    if !out.contains(&end) {
                        out.push(end);
                    }
                }
            }
            out
        }
        Rx::Repeat(inner, min, max) => {
            let limit = max.unwrap_or(chars.len() + 1);
            let mut current = vec![pos];
            let mut results = Vec::new();
            for count in 0..=limit {
                if count >= *min {
                    for &p in &current {
                        if !results.contains(&p) {
                            results.push(p);
                        }
                    }
                }
                if count == limit {
                    break;
                }
                let mut next = Vec::new();
                for &p in &current {
                    for end in rx_ends(inner, chars, p, ci) {
                        if end != p && !next.contains(&end) {
                            next.push(end);
                        }
                    }
                }
                if next.is_empty() {
                    break;
                }
                current = next;
            }
            results
        }
    }
}

fn rx_search(pattern: &str, text: &str) -> bool {
    let ci = pattern.contains("(?i)");
    let cleaned = pattern.replace("(?i)", "").replace("(?:", "(");
    let rx = RxParser::new(&cleaned).parse();
    let chars: Vec<char> = text.chars().collect();
    (0..=chars.len()).any(|start| !rx_ends(&rx, &chars, start, ci).is_empty())
}

fn glob_matches(glob: &str, name: &str) -> bool {
    if glob == "*" {
        return true;
    }
    let chars: Vec<char> = glob.chars().collect();
    if chars.first() == Some(&'*') && chars.last() == Some(&'*') {
        let inner: String = chars[1..chars.len() - 1].iter().collect();
        name.contains(&inner)
    } else if let Some(suffix) = glob.strip_prefix('*') {
        name.ends_with(suffix)
    } else if let Some(prefix) = glob.strip_suffix('*') {
        name.starts_with(prefix)
    } else {
        name == glob
    }
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|entry| entry.ok()).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_files(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Reproduce the path text ripgrep emits on Windows: the root and every
/// directory component use `/`, while the final separator before the filename
/// is `\`. A directly-named file is echoed verbatim with forward slashes.
fn rg_display_path(root: &Path, path: &Path, single_file: bool) -> String {
    let root_forward = root.to_string_lossy().replace('\\', "/");
    if single_file {
        return root_forward;
    }
    let relative = path.strip_prefix(root).unwrap_or(path);
    let mut parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let filename = parts.pop().unwrap_or_default();
    let mut display = root_forward;
    if !parts.is_empty() {
        display.push('/');
        display.push_str(&parts.join("/"));
    }
    display.push('\\');
    display.push_str(&filename);
    display
}

/// Non-overlapping exact matches, matching Python's `str.find` loop used by
/// `fuzzy_match.fuzzy_find_and_replace` on the exact-match strategy.
fn find_all(haystack: &str, needle: &str) -> Vec<usize> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut offsets = Vec::new();
    let mut start = 0usize;
    while let Some(relative) = haystack[start..].find(needle) {
        let absolute = start + relative;
        offsets.push(absolute);
        start = absolute + needle.len();
    }
    offsets
}

fn line_at(content: &str, offset: usize) -> (usize, &str) {
    let before = &content[..offset];
    let line_number = before.bytes().filter(|b| *b == b'\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |p| p + 1);
    let line_end = content[offset..]
        .find('\n')
        .map_or(content.len(), |p| offset + p);
    (line_number, &content[line_start..line_end])
}

/// Minimal V4A `*** Add File:` applier — the only V4A shape covered by the
/// recorded fixtures. Other operations are reported as a parse error.
fn patch_add_file(patch_text: &str, ctx: &ToolContext) -> Result<String> {
    let mut header: Option<String> = None;
    let mut additions: Vec<String> = Vec::new();
    for raw in patch_text.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(path) = line.strip_prefix("*** Add File:") {
            header = Some(path.trim().to_string());
        } else if line.starts_with("*** ") {
            if header.is_some() {
                break;
            }
        } else if header.is_some() {
            if let Some(added) = line.strip_prefix('+') {
                additions.push(added.to_string());
            }
        }
    }
    let requested = header.ok_or_else(|| {
        BackendError::Tool("patch: Failed to parse patch: no Add File header".to_string())
    })?;
    let candidate = resolve_within_root(&requested, ctx, "patch")?;
    let content = additions.join("\n");
    if let Some(parent) = candidate.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&candidate, content.as_bytes())?;

    let mut diff = format!("--- /dev/null\n+++ b/{requested}");
    for added in &additions {
        diff.push('\n');
        diff.push('+');
        diff.push_str(added);
    }
    let mut out = Map::new();
    out.insert("success".to_string(), Value::Bool(true));
    out.insert("diff".to_string(), Value::String(diff));
    let mut created = Map::new();
    created.insert(requested.clone(), write_lint(&candidate));
    out.insert(
        "files_created".to_string(),
        Value::Array(vec![Value::String(requested.clone())]),
    );
    out.insert("lint".to_string(), Value::Object(created));
    out.insert(
        "files_modified".to_string(),
        Value::Array(vec![Value::String(requested.clone())]),
    );
    out.insert("resolved_path".to_string(), Value::String(requested));
    Ok(py_json_dumps_utf8(&Value::Object(out)))
}

/// F4.6 — native counterpart of Python `tools.file_tools.patch_tool`.
/// Replace mode is byte-exact for exact-match cases; the Python fuzzy-match
/// strategies ("Did you mean?" corrections) are a documented parity gap.
struct Patch;
impl Tool for Patch {
    fn name(&self) -> &'static str {
        "patch"
    }
    fn description(&self) -> &'static str {
        "Targeted find-and-replace edits in files. Use this instead of sed/awk in terminal. Uses fuzzy matching (9 strategies) so minor whitespace/indentation differences won't break it. Returns a unified diff. Auto-runs syntax checks after editing. Finds a unique string and replaces it."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path to edit."},
                "old_string": {"type": "string", "description": "Exact text to find and replace. Must be unique in the file unless replace_all=true. Include surrounding context lines to ensure uniqueness."},
                "new_string": {"type": "string", "description": "Changed replacement text; it must differ from old_string. Pass empty string '' to delete the matched text."},
                "replace_all": {"type": "boolean", "description": "Replace all occurrences instead of requiring a unique match (default: false)", "default": false}
            },
            "required": ["path", "old_string", "new_string"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        let mode = args
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("replace");
        if mode == "patch" {
            let patch_text = args
                .get("patch")
                .and_then(Value::as_str)
                .ok_or_else(|| BackendError::Tool("patch: patch content required".to_string()))?;
            return patch_add_file(patch_text, ctx);
        }
        if mode != "replace" {
            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(false));
            out.insert(
                "error".to_string(),
                Value::String(format!("Unknown mode: {mode}")),
            );
            return Ok(py_json_dumps_utf8(&Value::Object(out)));
        }

        let requested = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Tool("patch: path required".to_string()))?;
        let old = args
            .get("old_string")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BackendError::Tool("patch: old_string and new_string required".to_string())
            })?;
        let new = args
            .get("new_string")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BackendError::Tool("patch: old_string and new_string required".to_string())
            })?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let candidate = resolve_within_root(requested, ctx, "patch")?;
        let bytes = fs::read(&candidate)?;
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let hits = find_all(&content, old);

        if hits.is_empty() {
            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(false));
            out.insert(
                "error".to_string(),
                Value::String("Could not find a match for old_string in the file".to_string()),
            );
            out.insert(
                "_hint".to_string(),
                Value::String(
                    "old_string not found. Use read_file to verify the current content, or search_files to locate the text."
                        .to_string(),
                ),
            );
            return Ok(py_json_dumps_utf8(&Value::Object(out)));
        }
        if hits.len() > 1 && !replace_all {
            let mut message = format!(
                "Found {} matches for old_string. Provide more context to make it unique, or use replace_all=True. Matches:",
                hits.len()
            );
            for &hit in &hits {
                let (number, text) = line_at(&content, hit);
                message.push_str(&format!("\n  L{number}: {text}"));
            }
            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(false));
            out.insert("error".to_string(), Value::String(message));
            return Ok(py_json_dumps_utf8(&Value::Object(out)));
        }

        let updated = if replace_all {
            content.replace(old, new)
        } else {
            let first = hits[0];
            let mut result = String::with_capacity(content.len() + new.len());
            result.push_str(&content[..first]);
            result.push_str(new);
            result.push_str(&content[first + old.len()..]);
            result
        };
        fs::write(&candidate, updated.as_bytes())?;
        let diff = py_unified_diff(&content, &updated, requested);

        let mut out = Map::new();
        out.insert("success".to_string(), Value::Bool(true));
        out.insert("diff".to_string(), Value::String(diff));
        out.insert(
            "files_modified".to_string(),
            Value::Array(vec![Value::String(requested.to_string())]),
        );
        out.insert("lint".to_string(), write_lint(&candidate));
        out.insert(
            "resolved_path".to_string(),
            Value::String(requested.to_string()),
        );
        Ok(py_json_dumps_utf8(&Value::Object(out)))
    }
}

/// F4.6 — native counterpart of Python `tools.file_tools.search_tool`.
/// Content search walks files deterministically (sorted) instead of relying on
/// ripgrep's parallel traversal order, which is not reproducible byte-for-byte.
struct SearchFiles;
impl Tool for SearchFiles {
    fn name(&self) -> &'static str {
        "search_files"
    }
    fn description(&self) -> &'static str {
        "Search file contents or find files by name. Use this instead of grep/rg/find/ls in terminal. Ripgrep-backed, faster than shell equivalents."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Regex for content search; glob (e.g. '*.py', '*config*') for file search."},
                "target": {"type": "string", "enum": ["content", "files"], "description": "'content' searches inside files, 'files' finds files by name.", "default": "content"},
                "path": {"type": "string", "description": "Directory or file to search in.", "default": "."},
                "file_glob": {"type": "string", "description": "Content search only: filter files by pattern (e.g. '*.py')."},
                "limit": {"type": "integer", "description": "Maximum number of results.", "default": 50},
                "offset": {"type": "integer", "description": "Skip first N results for pagination.", "default": 0},
                "order": {"type": "string", "enum": ["discovery", "modified"], "description": "File search only: 'discovery' is fast bounded traversal order; 'modified' is exact global newest-first and may scan the full tree.", "default": "discovery"},
                "output_mode": {"type": "string", "enum": ["content", "files_only", "count"], "description": "Content search only: 'content' shows matching lines with line numbers, 'files_only' lists file paths, 'count' shows match counts per file.", "default": "content"},
                "context": {"type": "integer", "description": "Content search only: lines of context before and after each match.", "default": 0}
            },
            "required": ["pattern"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        let pattern = args
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Tool("search_files: missing 'pattern'".to_string()))?;
        let target = args
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or("content");
        let requested = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let root = resolve_within_root(requested, ctx, "search_files")?;
        let limit = args
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(50)
            .clamp(0, 20_000) as usize;
        let offset = args
            .get("offset")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0) as usize;
        let file_glob = args.get("file_glob").and_then(Value::as_str);
        let output_mode = args
            .get("output_mode")
            .and_then(Value::as_str)
            .unwrap_or("content");

        let single_file_root = root.is_file();
        let mut candidates: Vec<PathBuf> = Vec::new();
        if single_file_root {
            candidates.push(root.clone());
        } else if root.is_dir() {
            collect_files(&root, &mut candidates)?;
        }

        let mut out = Map::new();
        if target == "files" {
            let mut files: Vec<PathBuf> = candidates
                .into_iter()
                .filter(|path| {
                    path.file_name()
                        .is_some_and(|name| glob_matches(pattern, &name.to_string_lossy()))
                })
                .collect();
            files.sort();
            let total = files.len();
            out.insert("total_count".to_string(), Value::Number(total.into()));
            let selected: Vec<Value> = files
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|path| Value::String(rg_display_path(&root, &path, single_file_root)))
                .collect();
            out.insert("files".to_string(), Value::Array(selected));
            return Ok(py_json_dumps_utf8(&Value::Object(out)));
        }

        let mut hits: Vec<(String, usize, String)> = Vec::new();
        for path in candidates {
            if let Some(glob) = file_glob {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                if !name.is_some_and(|name| glob_matches(glob, &name)) {
                    continue;
                }
            }
            let bytes = fs::read(&path)?;
            if bytes.contains(&0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            for (index, line) in text.lines().enumerate() {
                let content = line.strip_suffix('\r').unwrap_or(line);
                if rx_search(pattern, content) {
                    hits.push((
                        rg_display_path(&root, &path, single_file_root),
                        index + 1,
                        content.to_string(),
                    ));
                }
            }
        }
        let total = hits.len();
        let selected: Vec<(String, usize, String)> =
            hits.into_iter().skip(offset).take(limit).collect();

        out.insert("total_count".to_string(), Value::Number(total.into()));
        if output_mode == "count" {
            let mut counts: Map<String, Value> = Map::new();
            for (path, _, _) in &selected {
                let entry = counts
                    .entry(path.clone())
                    .or_insert(Value::Number(0.into()));
                if let Some(number) = entry.as_u64() {
                    *entry = Value::Number((number + 1).into());
                }
            }
            out.insert("counts".to_string(), Value::Object(counts));
        } else if output_mode == "files_only" {
            let mut files: Vec<String> = Vec::new();
            for (path, _, _) in &selected {
                if !files.contains(path) {
                    files.push(path.clone());
                }
            }
            out.insert(
                "files".to_string(),
                Value::Array(files.into_iter().map(Value::String).collect()),
            );
        } else if selected.len() >= 5 {
            let mut text = String::new();
            let mut current: Option<&str> = None;
            for (path, line, content) in &selected {
                if current != Some(path.as_str()) {
                    text.push_str(path);
                    text.push('\n');
                    current = Some(path);
                }
                text.push_str(&format!("  {}: {}\n", line, content.trim_end()));
            }
            out.insert(
                "matches_format".to_string(),
                Value::String(
                    "path-grouped: each file path on its own line, followed by indented '<line>: <content>' rows for matches in that file"
                        .to_string(),
                ),
            );
            out.insert(
                "matches_text".to_string(),
                Value::String(text.trim_end_matches('\n').to_string()),
            );
        } else if !selected.is_empty() {
            let matches: Vec<Value> = selected
                .iter()
                .map(
                    |(path, line, content)| json!({"path": path, "line": line, "content": content}),
                )
                .collect();
            out.insert("matches".to_string(), Value::Array(matches));
        }
        if total > offset.saturating_add(limit) {
            out.insert("truncated".to_string(), Value::Bool(true));
            out.insert("total_count_is_lower_bound".to_string(), Value::Bool(true));
            out.insert(
                "_hint".to_string(),
                Value::String(format!(
                    "Results truncated. Use offset={} to see more, or narrow with a more specific pattern or file_glob.",
                    offset + limit
                )),
            );
        }
        Ok(py_json_dumps_utf8(&Value::Object(out)))
    }
}

// ── F4-Tools batch A — terminal / process_manage ───────────────────────────
// Schemas are byte-for-byte recordings of `get_tool_definitions()` under the
// pinned interpreter. Execution is injected: the raw result dict comes from a
// sink (fake in parity tests, `no_executor` in production) and the handlers
// reproduce Python's result construction, key order, omission rules and
// `json.dumps(..., ensure_ascii=False)` separators.
//
// Documented parity gaps (need the real executor / live process registry):
// approval guards, secret redaction, ANSI stripping, head/tail spill, output
// transform hooks, verification evidence, `terminal_hints` recovery hints,
// signal-name fallback for unmapped negative exits, heartbeat/watch/notify
// delivery, PTY stdin actions and cross-process state.

fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_i64() || n.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python `tools.terminal_tool._error_json`: output/exit_code/error, then an
/// optional status and any extras, in that order.
fn terminal_error(message: &str, status: Option<&str>, extra: &[(&str, Value)]) -> String {
    let mut out = Map::new();
    out.insert("output".to_string(), Value::String(String::new()));
    out.insert("exit_code".to_string(), Value::Number((-1).into()));
    out.insert("error".to_string(), Value::String(message.to_string()));
    if let Some(status) = status {
        out.insert("status".to_string(), Value::String(status.to_string()));
    }
    for (key, value) in extra {
        out.insert((*key).to_string(), value.clone());
    }
    py_json_dumps_utf8(&Value::Object(out))
}

/// Curated signal notes from `tools/terminal_tool_result.py::_SIGNAL_EXIT_NOTES`.
fn signal_note(signum: i64) -> Option<&'static str> {
    match signum {
        3 => Some("SIGQUIT (quit from keyboard)"),
        4 => Some("SIGILL (illegal instruction — corrupt binary or wrong architecture)"),
        6 => Some("SIGABRT (abort — assertion failure, fatal runtime error, or glibc abort)"),
        7 => Some("SIGBUS (bus error — misaligned or unmapped memory access)"),
        8 => Some("SIGFPE (fatal arithmetic error, e.g. integer division by zero)"),
        9 => Some(
            "SIGKILL — often the kernel OOM killer on memory exhaustion, or an explicit kill -9",
        ),
        11 => Some("SIGSEGV (segmentation fault — the program crashed)"),
        13 => Some("SIGPIPE (wrote to a closed pipe — e.g. output piped to a reader that exited)"),
        15 => Some("SIGTERM (terminated — kill/timeout or shutdown requested it to stop)"),
        24 => Some("SIGXCPU (CPU time limit exceeded)"),
        25 => Some("SIGXFSZ (file size limit exceeded)"),
        _ => None,
    }
}

fn interpret_signal_exit(exit_code: i64) -> Option<String> {
    if exit_code < 0 {
        let signum = -exit_code;
        if signum == 2 {
            return None; // SIGINT is owned by the executor's interrupt marker.
        }
        if let Some(note) = signal_note(signum) {
            return Some(format!("Command terminated by signal {signum}: {note}"));
        }
        // Python falls back to `signal.Signals(signum).name`; keep the numeric
        // form here rather than invent a platform-dependent signal table.
        return Some(format!("Command terminated by signal {signum}"));
    }
    if exit_code > 128 {
        if let Some(note) = signal_note(exit_code - 128) {
            return Some(format!(
                "Exit code {exit_code} usually means the command was terminated by signal {}: {note}",
                exit_code - 128
            ));
        }
    }
    None
}

/// The portion of `re.split(r'\s*(?:\|\||&&|[|;])\s*', command)[-1]` that
/// `_interpret_exit_code` examines (the last command of a chain/pipeline).
fn last_command_segment(command: &str) -> &str {
    let bytes = command.as_bytes();
    let (mut start, mut index) = (0usize, 0usize);
    let mut last = command;
    while index < bytes.len() {
        let width = match bytes[index] {
            b'|' | b';' => Some(1usize),
            b'&' if bytes.get(index + 1) == Some(&b'&') => Some(2usize),
            _ => None,
        };
        if let Some(width) = width {
            last = command[start..index].trim();
            index += width;
            while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                index += 1;
            }
            start = index;
        } else {
            index += 1;
        }
    }
    let tail = command[start..].trim();
    if tail.is_empty() { last } else { tail }
}

fn base_command(segment: &str) -> &str {
    for word in segment.split_whitespace() {
        if !word.contains('=') || word.starts_with('-') {
            return match word.rsplit('/').next() {
                Some(part) => part,
                None => word,
            };
        }
    }
    ""
}

/// Port of `tools/terminal_tool_result.py::_interpret_exit_code` (pure part).
fn interpret_exit_code(command: &str, exit_code: i64) -> Option<String> {
    if exit_code == 0 {
        return None;
    }
    if let Some(note) = interpret_signal_exit(exit_code) {
        return Some(note);
    }
    let base = base_command(last_command_segment(command));
    let meaning = match (base, exit_code) {
        ("grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack", 1) => {
            Some("No matches found (not an error)")
        }
        ("diff" | "colordiff", 1) => Some("Files differ (expected, not an error)"),
        ("test" | "[", 1) => Some("Condition evaluated to false (expected, not an error)"),
        ("find", 1) => {
            Some("Some directories were inaccessible (partial results may still be valid)")
        }
        ("curl", 6) => Some("Could not resolve host"),
        ("curl", 7) => Some("Failed to connect to host"),
        ("curl", 22) => Some("HTTP response code indicated error (e.g. 404, 500)"),
        ("curl", 28) => Some("Operation timed out"),
        ("git", 1) => {
            Some("Non-zero exit (often normal — e.g. 'git diff' returns 1 when files differ)")
        }
        _ => None,
    };
    meaning.map(str::to_string)
}

/// Model-facing foreground shape: `{"output", "exit_code", "error"}` followed
/// by the omission-ruled optional fields Python appends in a fixed order.
fn finalize_foreground(command: &str, raw: &Value) -> String {
    let output = raw
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let exit_code = raw.get("returncode").and_then(Value::as_i64).unwrap_or(0);
    let mut out = Map::new();
    out.insert("output".to_string(), Value::String(output.to_string()));
    out.insert("exit_code".to_string(), Value::Number(exit_code.into()));
    out.insert("error".to_string(), Value::Null);

    if let Some(cwd) = raw.get("changed_cwd").and_then(Value::as_str) {
        out.insert("cwd".to_string(), Value::String(cwd.to_string()));
    }
    if let Some(note) = interpret_exit_code(command, exit_code) {
        out.insert("exit_code_meaning".to_string(), Value::String(note));
    }
    py_json_dumps_utf8(&Value::Object(out))
}

/// Model-facing background-spawn shape from `spawn_background_process`. The
/// sink supplies `session_id`/`pid`; everything else is derived from the call
/// arguments in Python's observable key order.
fn finalize_spawn(args: &Value, raw: &Value) -> Result<String> {
    let session_id = raw
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or_else(|| BackendError::Tool("terminal: sink returned no session_id".to_string()))?;
    let mut out = Map::new();
    out.insert(
        "output".to_string(),
        Value::String("Background process started".to_string()),
    );
    out.insert(
        "session_id".to_string(),
        Value::String(session_id.to_string()),
    );
    out.insert(
        "pid".to_string(),
        raw.get("pid").cloned().unwrap_or(Value::Null),
    );
    out.insert("exit_code".to_string(), Value::Number(0.into()));
    out.insert("error".to_string(), Value::Null);

    for key in [
        "persist_on_release",
        "cwd_fallback",
        "approval",
        "pty_note",
        "auto_backgrounded",
        "hint",
        "watch_patterns_ignored",
    ] {
        if let Some(value) = raw.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    let notify = args.get("notify").and_then(Value::as_bool).unwrap_or(false)
        || raw
            .get("notify_on_complete")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if notify {
        out.insert("notify_on_complete".to_string(), Value::Bool(true));
    }
    for key in ["subagent_note", "heartbeat_seconds", "heartbeat_ignored"] {
        if let Some(value) = raw.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    Ok(py_json_dumps_utf8(&Value::Object(out)))
}

struct Terminal {
    sink: CommandSink,
}
impl Tool for Terminal {
    fn name(&self) -> &'static str {
        "terminal"
    }
    fn description(&self) -> &'static str {
        "Run shell commands on the OS/shell/backend named in your environment section. The working directory, files and exported variables persist between calls: activate a virtualenv or export once, not before every command.\n\nUse read_file, search_files, patch and write_file instead of cat/head/tail, grep/find/ls, sed/awk and echo/heredoc. Output is auto-truncated with the full text saved to a file; never pipe through head/tail to shorten it.\n\nForeground (default) returns as soon as the command finishes. To wait a fixed time, run the wait in the foreground; never background a sleep or polling loop. Health-check a background server in a separate call and manage jobs with process_manage. When a command changes directory, trust the result's \"cwd\" instead of prefixing later commands with cd."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "background": {"type": "boolean", "description": "Only for commands that must keep running after this call returns; returns a session_id.", "default": false},
                "timeout": {"type": "integer", "description": "Max seconds (default 180, foreground max 600). Finishing early returns at once, so set it generously. Above 600s the command runs as a tracked background process with notify_on_complete=true (the result says so; do not re-run it).", "minimum": 1},
                "workdir": {"type": "string", "description": "Absolute working directory for this command only."},
                "pty": {"type": "boolean", "description": "With background=true: pseudo-terminal for interactive CLIs (REPLs, coding agents); drive it with process_manage write/submit. Local backend only.", "default": false},
                "notify": {"description": "With background=true. true: one notification on exit; use it for anything that ends (builds, tests, deploys), or the job runs silently. ['pattern', ...]: notify when a line matches, only for one-shot readiness on processes that never exit; rate-limited. Omit for servers/daemons.", "anyOf": [
                    {"type": "boolean"},
                    {"type": "array", "items": {"type": "string"}}
                ]},
                "heartbeat": {"type": "integer", "minimum": 0, "default": 0, "description": "With background=true: also notify every N seconds (min 60) with new output; quiet ticks are skipped. For bounded jobs you must react to mid-run, never servers. Implies notify=true; 0 = off."},
                "persist_on_release": {"type": "boolean", "default": false, "description": "With background=true: survive session end, /new, compression and other cleanup (not host exit). Only for jobs the user explicitly wants to outlive the conversation."}
            },
            "required": ["command"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        let Some(command_value) = args.get("command") else {
            return Ok(terminal_error(
                "Invalid command: expected string, got NoneType",
                Some("error"),
                &[],
            ));
        };
        let Some(command) = command_value.as_str() else {
            return Ok(terminal_error(
                &format!(
                    "Invalid command: expected string, got {}",
                    py_type_name(command_value)
                ),
                Some("error"),
                &[],
            ));
        };
        if let Some(workdir) = args.get("workdir").and_then(Value::as_str) {
            if !workdir.is_empty() {
                resolve_within_root(workdir, ctx, "terminal")?;
            }
        }
        let raw = (self.sink)(&SinkRequest {
            tool: "terminal",
            args: args.clone(),
        })?;
        if args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            finalize_spawn(args, &raw)
        } else {
            Ok(finalize_foreground(command, &raw))
        }
    }
}

const PROCESS_ACTIONS: [&str; 9] = [
    "list", "poll", "log", "wait", "kill", "write", "submit", "close", "handoff",
];

struct ProcessManage {
    sink: CommandSink,
}
impl Tool for ProcessManage {
    fn name(&self) -> &'static str {
        "process_manage"
    }
    fn description(&self) -> &'static str {
        "Poll, wait on, send input to, or kill terminal(background=true) processes. Completed results remain retrievable by session_id when resuming their owning conversation (up to 7 days, newest 64 results per profile; rolling output tail). poll: status + new output. log: full output, paged. wait: block until exit or timeout (partial output on timeout). write vs submit: submit appends Enter — use it to answer prompts; write sends raw bytes, no newline. close: EOF stdin. kill: terminate. handoff (subagents only): transfer a running process you started to your parent agent, which then receives its completion; `data` = one sentence on its purpose. Subagent-owned processes are otherwise killed when the subagent finishes and their notifications never reach the parent."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "poll", "log", "wait", "kill", "write", "submit", "close", "handoff"]},
                "session_id": {"type": "string", "description": "From terminal background output; any unique prefix works ('4dae' for proc_4dae56ca81f6). Required except for 'list'."},
                "data": {"type": "string", "description": "Stdin text for write/submit; purpose sentence for handoff."},
                "timeout": {"type": "integer", "description": "Max seconds for 'wait'.", "minimum": 1},
                "offset": {"type": "integer", "description": "Log line offset (default: last 200)."},
                "acknowledge": {"type": "boolean", "description": "'poll' on an exited process: you handled its result, so skip its notify_on_complete turn."},
                "limit": {"type": "integer", "description": "Max log lines.", "minimum": 1}
            },
            "required": ["action"]
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("");
        if action == "list" {
            let raw = (self.sink)(&SinkRequest {
                tool: "process_manage",
                args: args.clone(),
            })?;
            return Ok(py_json_dumps_utf8(&raw));
        }
        if !PROCESS_ACTIONS.contains(&action) {
            return Ok(crate::dispatch::tool_error(
                &format!(
                    "Unknown process action: {action}. Use: list, poll, log, wait, kill, write, submit, close, handoff"
                ),
                &[],
            ));
        }
        let session_id = args.get("session_id").and_then(Value::as_str).unwrap_or("");
        if session_id.is_empty() {
            return Ok(crate::dispatch::tool_error(
                &format!("session_id is required for {action}"),
                &[],
            ));
        }
        let raw = (self.sink)(&SinkRequest {
            tool: "process_manage",
            args: args.clone(),
        })?;
        Ok(py_json_dumps_utf8(&raw))
    }
}

struct HermesHome;
impl Tool for HermesHome {
    fn name(&self) -> &'static str {
        "hermes_home"
    }
    fn description(&self) -> &'static str {
        "Return the profile-aware Hermes home directory."
    }
    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    fn execute(&self, _args: &Value, ctx: &ToolContext) -> Result<String> {
        Ok(ctx.home.to_string_lossy().into_owned())
    }
}

// ── F4-Tools batches B + C — web / code / session recall ─────────────────────
// Schemas are byte-for-byte recordings of `get_tool_definitions()` under the
// pinned interpreter. Every side effect (HTTP, kernel, SQLite) is injected as a
// sink: the raw result comes from a fake in parity tests and from `no_executor`
// in production, which fails closed. The handlers own the model-facing shape:
// key order, omission rules, and Python `json.dumps` separators/indentation.
//
// Documented parity gaps (live seams live in the Python sinks): provider
// backend selection + rescue/memoization + limit bucketing (web_search), SSRF
// and secret-URL gates + truncation spill to disk (web_extract), kernel spawn
// and lifecycle + redaction/ANSI stripping + stdout spill (execute_code), and
// FTS5 lineage/redaction/hydration + browse/read/scroll shapes (session_search).

struct WebSearch {
    sink: CommandSink,
}
impl Tool for WebSearch {
    fn name(&self) -> &'static str {
        "web_search"
    }
    fn description(&self) -> &'static str {
        "Search the web: returns titles, URLs and snippets (5 by default). Read pages with web_extract. The query is passed through to the configured backend, so operators such as site:domain, filetype:pdf, intitle:word, -term, and \"exact phrase\" may work when the backend supports them."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "The search query to look up on the web. You may include backend-supported operators such as site:example.com, filetype:pdf, intitle:word, -term, or \"exact phrase\"."},
                "limit": {"type": "integer", "description": "Maximum number of results to return. Defaults to 5.", "minimum": 1, "maximum": 100, "default": 5}
            },
            "required": ["query"]
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let query = args.get("query").and_then(Value::as_str).unwrap_or("");
        if query.trim().is_empty() {
            let mut out = Map::new();
            out.insert(
                "error".to_string(),
                Value::String("web_search needs a non-empty 'query' string.".to_string()),
            );
            out.insert("success".to_string(), Value::Bool(false));
            return Ok(py_json_dumps_utf8(&Value::Object(out)));
        }
        let raw = (self.sink)(&SinkRequest {
            tool: "web_search",
            args: args.clone(),
        })?;
        if !raw.is_object() {
            return Err(BackendError::Tool(
                "web_search: sink returned a non-object result".to_string(),
            ));
        }
        Ok(py_json_dumps_utf8_indent2(&raw))
    }
}

struct WebExtract {
    sink: CommandSink,
}
impl Tool for WebExtract {
    fn name(&self) -> &'static str {
        "web_extract"
    }
    fn description(&self) -> &'static str {
        "Extract content from web page URLs. Returns clean page content in markdown/text (no LLM summarization — fast). Also works with PDF URLs (arxiv papers, documents) — pass the PDF link directly. Pages within the char budget (default 15000) return whole; larger pages return a head+tail window with a footer telling you the full text's saved file path and the read_file call to page through the omitted middle. Inline images appear as [IMAGE: alt] placeholders; real image URLs are kept as links. If a URL fails, times out, or needs JS, login or clicks, use a browser tool instead."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "urls": {"type": "array", "items": {"type": "string"}, "description": "List of URLs to extract content from (max 5 URLs per call)", "maxItems": 5},
                "char_limit": {"type": "integer", "description": "Optional per-page character budget sent back (default 15000). Pages larger than this are head+tail truncated with the full text stored to disk. Raise it when you need more of a long page inline.", "minimum": 2000}
            },
            "required": ["urls"]
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let has_urls = args
            .get("urls")
            .and_then(Value::as_array)
            .is_some_and(|urls| !urls.is_empty());
        if !has_urls {
            return Ok(py_json_dumps_utf8(&json!({
                "error": "Content was inaccessible or not found"
            })));
        }
        let raw = (self.sink)(&SinkRequest {
            tool: "web_extract",
            args: args.clone(),
        })?;
        let pages = raw.as_array().ok_or_else(|| {
            BackendError::Tool("web_extract: sink returned a non-list result".to_string())
        })?;
        // Python `_trim_results`: exactly url/title/content/error, plus
        // blocked_by_policy when the sink supplied it, in that order.
        let trimmed: Vec<Value> = pages
            .iter()
            .map(|page| {
                let mut entry = Map::new();
                entry.insert(
                    "url".to_string(),
                    page.get("url")
                        .cloned()
                        .unwrap_or(Value::String(String::new())),
                );
                entry.insert(
                    "title".to_string(),
                    page.get("title")
                        .cloned()
                        .unwrap_or(Value::String(String::new())),
                );
                entry.insert(
                    "content".to_string(),
                    page.get("content")
                        .cloned()
                        .unwrap_or(Value::String(String::new())),
                );
                entry.insert(
                    "error".to_string(),
                    page.get("error").cloned().unwrap_or(Value::Null),
                );
                if let Some(policy) = page.get("blocked_by_policy") {
                    entry.insert("blocked_by_policy".to_string(), policy.clone());
                }
                Value::Object(entry)
            })
            .collect();
        if trimmed.is_empty() {
            return Ok(py_json_dumps_utf8(&json!({
                "error": "Content was inaccessible or not found"
            })));
        }
        Ok(py_json_dumps_utf8_indent2(&json!({ "results": trimmed })))
    }
}

/// Port of `code_kernel._cell_result` for the settled cells recorded in the
/// fixtures. Key insertion order matches Python's dict construction, including
/// the late `error` key appended by the status-specific `dict.update` calls.
fn finalize_cell(raw: &Value) -> Result<String> {
    let status = raw.get("status").and_then(Value::as_str).unwrap_or("error");
    let payload = raw.get("payload").cloned().unwrap_or_else(|| json!({}));
    let cell_status = payload.get("status").and_then(Value::as_str).unwrap_or("");
    let mut output = format!(
        "{}{}",
        payload.get("stdout").and_then(Value::as_str).unwrap_or(""),
        raw.get("raw_drain").and_then(Value::as_str).unwrap_or("")
    );
    let tool_calls_made = raw
        .get("tool_calls_made")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let duration = raw
        .get("duration_seconds")
        .cloned()
        .unwrap_or_else(|| Value::Number(0.into()));
    let execution_count = payload
        .get("execution_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let timeout = raw.get("timeout").and_then(Value::as_i64).unwrap_or(30);

    let mut out = Map::new();
    out.insert("status".to_string(), Value::String(status.to_string()));
    out.insert("output".to_string(), Value::String(output.clone()));
    out.insert("exit_code".to_string(), Value::Number(0.into()));
    out.insert(
        "tool_calls_made".to_string(),
        Value::Number(tool_calls_made.into()),
    );
    out.insert("duration_seconds".to_string(), duration);
    let mut kernel = Map::new();
    kernel.insert("mode".to_string(), Value::String("session".to_string()));
    kernel.insert(
        "reused".to_string(),
        Value::Bool(raw.get("reused").and_then(Value::as_bool).unwrap_or(false)),
    );
    kernel.insert(
        "execution_count".to_string(),
        Value::Number(execution_count.into()),
    );
    kernel.insert(
        "state_reset".to_string(),
        Value::Bool(
            raw.get("state_reset")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
    );
    out.insert("kernel".to_string(), Value::Object(kernel));
    if let Some(errors) = raw.get("tool_errors") {
        if !errors.is_null() {
            out.insert("tool_errors".to_string(), errors.clone());
        }
    }

    let stderr = payload.get("stderr").and_then(Value::as_str).unwrap_or("");
    let stderr_drain = raw
        .get("stderr_drain")
        .and_then(Value::as_str)
        .unwrap_or("");
    let cell_stderr = format!("{stderr}{stderr_drain}");
    let traceback = payload
        .get("traceback")
        .and_then(Value::as_str)
        .unwrap_or("");

    if status == "timeout" {
        let message = format!(
            "Cell timed out after {timeout}s; the session kernel was killed and its state was lost. The next execute_code call starts a fresh kernel."
        );
        out.insert("exit_code".to_string(), Value::Number((-1).into()));
        out.insert("error".to_string(), Value::String(message.clone()));
        output = if output.is_empty() {
            format!("⏰ {message}")
        } else {
            format!("{output}\n\n⏰ {message}")
        };
        out.insert("output".to_string(), Value::String(output));
    } else if status == "interrupted" {
        out.insert("exit_code".to_string(), Value::Number((-1).into()));
        let marker = "[execution interrupted]";
        output = if output.is_empty() {
            marker.to_string()
        } else {
            format!("{output}\n{marker}")
        };
        out.insert("output".to_string(), Value::String(output));
        out.insert(
            "error".to_string(),
            Value::String(
                "Interrupted; the session kernel was killed and its state was lost.".to_string(),
            ),
        );
    } else if cell_status == "error" {
        let error = if traceback.is_empty() {
            "Cell raised an exception."
        } else {
            traceback
        };
        out.insert("status".to_string(), Value::String("error".to_string()));
        out.insert("exit_code".to_string(), Value::Number(1.into()));
        out.insert("error".to_string(), Value::String(error.to_string()));
        if !cell_stderr.is_empty() || !traceback.is_empty() {
            out.insert(
                "output".to_string(),
                Value::String(format!(
                    "{output}\n--- stderr ---\n{cell_stderr}{traceback}"
                )),
            );
        }
    } else if status == "error" {
        out.insert("exit_code".to_string(), Value::Number((-1).into()));
        let detail = stderr_drain.trim();
        let error = if detail.is_empty() {
            "The session kernel died while running the cell.".to_string()
        } else {
            format!("The session kernel died while running the cell: {detail}")
        };
        out.insert("error".to_string(), Value::String(error));
    } else if !cell_stderr.is_empty() {
        out.insert(
            "output".to_string(),
            Value::String(format!("{output}\n--- stderr ---\n{cell_stderr}")),
        );
    }
    Ok(py_json_dumps_utf8(&Value::Object(out)))
}

struct ExecuteCode {
    sink: CommandSink,
}
impl Tool for ExecuteCode {
    fn name(&self) -> &'static str {
        "execute_code"
    }
    fn description(&self) -> &'static str {
        r#"Run Python that calls Hermes tools programmatically. Use when you need 3+ tool calls with logic between them: filtering/reducing large outputs before they enter context, branching, or loops (N pages/files, retry on failure). Use normal tool calls for single calls, results you must reason over in full, or anything needing user interaction.

Calls run in a persistent session kernel: variables, imports, and loaded data survive across execute_code calls, so build on earlier work instead of re-loading it. A timed-out or interrupted call loses that state.

Available via `from hermes_tools import ...` (each returns a dict):

  web_search(query: str, limit: int = 5)
    Returns {"data": {"web": [{"url", "title", "description"}, ...]}}
  web_extract(urls: list[str], char_limit: int = None)
    Returns {"results": [{"url", "title", "content", "error"}, ...]} where content is markdown.
    No LLM summarization. Pages over char_limit (default 15000) are head+tail truncated; full text stored on disk (path in the content footer).
  read_file(path: str, offset: int = 1, limit: int = 2000)
    Lines are 1-indexed. Returns {"content": "...", "total_lines": N}
  write_file(path: str, content: str)
    Always overwrites the entire file; an existing file must be read_file'd first or the write is refused.
  search_files(pattern: str, target="content", path=".", file_glob=None, limit=50, order="discovery")
    target: "content" (search inside files) or "files" (find files by name). Returns {"matches": [...]}
  patch(path: str, old_string: str, new_string: str, replace_all: bool = False)
  terminal(command: str, timeout=None, workdir=None)
    Foreground only (no background/pty). Returns {"output": "...", "exit_code": N}

Limits: 5-minute timeout, max 50 tool calls per call. Stdout over 50KB shows head/tail inline; the FULL text is auto-saved to a file whose path rides in the result.

Scripts run in the session's working directory. Interpreter: the project's activated venv/conda python when one is active (VIRTUAL_ENV/CONDA_PREFIX — matches terminal()); otherwise Hermes's own python (the common case — stdlib plus Hermes's deps; check `import x` before relying on project packages).

Helpers require imports: `from hermes_tools import json_parse, shell_quote, retry`. json_parse(text) — tolerant json.loads for terminal() output; shell_quote(s) — shlex.quote for dynamic shell args; retry(fn, max_attempts=3, delay=2) — exponential backoff."#
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "code": {"type": "string", "description": "Python code to execute; print your final result to stdout."},
                "reset": {"type": "boolean", "description": "Discard the kernel's persistent state and start fresh before running this code."}
            },
            "required": ["code"]
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let code = args.get("code").and_then(Value::as_str).unwrap_or("");
        if code.trim().is_empty() {
            return Ok(py_json_dumps_utf8(&json!({
                "error": "No code provided. execute_code requires a non-empty 'code' parameter containing Python source. To run shell commands, use terminal(command=...) instead."
            })));
        }
        let raw = (self.sink)(&SinkRequest {
            tool: "execute_code",
            args: args.clone(),
        })?;
        if !raw.is_object() {
            return Err(BackendError::Tool(
                "execute_code: sink returned a non-object result".to_string(),
            ));
        }
        finalize_cell(&raw)
    }
}

struct SessionSearch {
    sink: CommandSink,
}
impl Tool for SessionSearch {
    fn name(&self) -> &'static str {
        "session_search"
    }
    fn description(&self) -> &'static str {
        "Search or read past Hermes conversations (FTS5), or scroll inside one. Four shapes, picked by args: `query` = discovery (top-N matching sessions, top result fully hydrated); `session_id` + `around_message_id` = scroll (window of messages around an anchor); `session_id` alone = read a whole session — how you resolve an `@session:<profile>/<id>` link (split on '/' into profile + id); no args = browse recent sessions. Results are actual DB messages, no LLM. Searches conversation history ONLY — when the user gave a direct source (URL, file, contact, live system), inspect that first; never conclude 'not found' from history alone. Use for questions about past conversations: 'what did we do about X', 'where did we leave Y'. When referring the user to a session, write its `link` value verbatim inline (it renders as a titled link)."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Search query (discovery shape). Keywords, phrases, or boolean expressions to find in past sessions. Omit to browse recent sessions. Ignored when session_id + around_message_id are set (scroll shape)."},
                "limit": {"type": "integer", "description": "Max sessions to return. Discovery defaults to 3; browse/no-args defaults to 10. Max 10. Bump discovery to 5–10 when the topic likely spans several sessions and you want to pick the right one to scroll into."},
                "sort": {"type": "string", "enum": ["newest", "oldest"], "description": "Discovery shape only. Temporal bias on top of FTS5 ranking: omit for relevance-only (exploratory recall), 'newest' for \"where did we leave X\", 'oldest' for \"how did X start\"."},
                "detail": {"type": "string", "enum": ["adaptive", "full"], "description": "Discovery shape only. 'adaptive' (default) fully hydrates the top-ranked result and returns only the exact anchor message for lower-ranked results. 'full' returns bookends and the complete anchored window for every result.", "default": "adaptive"},
                "after": {"type": "string", "description": "Discovery shape only. Inclusive lower bound on session start time. ISO date/datetime (e.g. 2026-06-01) or relative duration (7d, 24h, 2w = within the last N). Use only when the user names a time frame. sort is a ranking bias, not a bound."},
                "before": {"type": "string", "description": "Discovery shape only. Exclusive upper bound on session start time. ISO date/datetime (a date-only value is midnight UTC that day) or relative duration (7d = older than a week). Use only when the user names a time frame."},
                "exclude_session_ids": {"type": "array", "items": {"type": "string"}, "description": "Discovery shape only. Session ids already inspected this task. Those sessions and their lineage are omitted so a later query explores instead of repeating the same hit. Cap 20."},
                "session_id": {"type": "string", "description": "Scroll shape. Session to read inside. Use the session_id returned from a prior discovery call. Must be paired with around_message_id."},
                "around_message_id": {"type": "integer", "description": "Scroll shape. Message id to center the window on — use match_message_id from a discovery result, or any id from a prior window."},
                "window": {"type": "integer", "description": "Scroll shape only. Messages to return on each side of the anchor (anchor itself always included). Clamped to [1, 20]. Default 5.", "default": 5},
                "role_filter": {"type": "string", "description": "Optional. Comma-separated roles to include. Discovery defaults to 'user,assistant' (tool output is usually noise). Pass 'user,assistant,tool' to include tool output (debugging tool behaviour) or 'tool' to search tool output only."},
                "profile": {"type": "string", "description": "Optional. Read sessions from another Hermes profile's database (read-only). Use when resolving an `@session:<profile>/<id>` link: pass the profile segment here with session_id as the id segment. Omit to use the current profile."}
            },
            "required": []
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let query = args.get("query").and_then(Value::as_str).unwrap_or("");
        if query.trim().is_empty() {
            // Browse / read / scroll shapes need a live session DB and are not
            // ported; fail closed rather than inventing a result.
            return Ok(py_json_dumps_utf8(&json!({
                "error": "session_search: a non-empty 'query' is required (browse/read/scroll shapes are not implemented in the native backend)"
            })));
        }
        let raw = (self.sink)(&SinkRequest {
            tool: "session_search",
            args: args.clone(),
        })?;
        if !raw.is_object() {
            return Err(BackendError::Tool(
                "session_search: sink returned a non-object result".to_string(),
            ));
        }
        let results = raw
            .get("results")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let count = results.as_array().map_or(0, Vec::len);
        let detail = args
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("adaptive");

        // `_discover_payload` then `_ok`: success, mode, query, detail, results,
        // count, then the `**extra` keys in Python's insertion order.
        let mut out = Map::new();
        out.insert("success".to_string(), Value::Bool(true));
        out.insert("mode".to_string(), Value::String("discover".to_string()));
        out.insert("query".to_string(), Value::String(query.to_string()));
        out.insert("detail".to_string(), Value::String(detail.to_string()));
        out.insert("results".to_string(), results);
        out.insert("count".to_string(), Value::Number(count.into()));
        for key in [
            "sessions_searched",
            "hidden_same_lineage",
            "link_hint",
            "message",
            "index_rebuild",
        ] {
            if let Some(value) = raw.get(key) {
                out.insert(key.to_string(), value.clone());
            }
        }
        Ok(py_json_dumps_utf8(&Value::Object(out)))
    }
}

// ── F4-Tools batch F — memory / clarify / todo_list ──────────────────────────
// Schemas are byte-for-byte recordings of `get_tool_definitions(skip_tool_search_assembly=True)`.
// Every side effect sits behind an injected seam: memory reads/writes `ctx.home/memories/*.md`
// (a temp dir in parity tests, never the real user home), clarify asks a `CommandSink` callback
// (never a human), and the todo list lives in a Registry-owned `Mutex` (no process-global state).
//
// Documented parity gaps (need the Python services / live surfaces):
// threat-pattern scanning, quote/dash typography folding in `old_text`, file drift backups,
// advisory file locking, write-approval staging, host-feature gating, the per-turn consolidation
// retry cap, clarify's `redact_approval_display` prose pass, and todo content truncation/cycles.

const MEMORY_DELIMITER: &str = "\n§\n";
const MEMORY_CHAR_LIMIT: usize = 2200;
const USER_CHAR_LIMIT: usize = 1375;
const MEMORY_NOTE: &str = "Write saved. This update is complete — do not repeat it.";
const RECOMMENDED_LABEL: &str = "(Recommended)";
const CLARIFY_UNAVAILABLE: &str = "Clarify tool is not available in this execution context.";
const CLARIFY_SHAPE: &str =
    "Pass questions=[{question, choices?, multi_select?}]; a single question is a one-entry array.";
const MAX_CHOICES: usize = 4;
const MAX_QUESTIONS: usize = 5;
const MAX_CHOICE_CHARS: usize = 8000;
const TODO_MAX_ITEMS: usize = 256;
const TODO_MAX_CONTENT_CHARS: usize = 4000;
const TODO_TRUNCATION_MARKER: &str = "… [truncated]";
const VALID_TODO_STATUSES: [&str; 4] = ["pending", "in_progress", "completed", "cancelled"];

// ── memory: pure §-delimited file store under ctx.home/memories ─────────────

fn memory_parse_entries(raw: &str) -> Vec<String> {
    raw.split(MEMORY_DELIMITER)
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// `(raw, read_ok)`: `read_ok=false` only when a file exists but cannot be
/// decoded (Python refuses to overwrite an unreadable store).
fn memory_read_raw(path: &Path) -> (String, bool) {
    if !path.exists() {
        return (String::new(), true);
    }
    match fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => (
                text.strip_prefix('\u{feff}').unwrap_or(&text).to_string(),
                true,
            ),
            Err(_) => (String::new(), false),
        },
        Err(_) => (String::new(), false),
    }
}

fn memory_write(path: &Path, entries: &[String]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, entries.join(MEMORY_DELIMITER).as_bytes())?;
    Ok(())
}

fn memory_char_count(entries: &[String]) -> usize {
    entries.join(MEMORY_DELIMITER).chars().count()
}

fn memory_usage(current: usize, limit: usize) -> String {
    format!("{}/{}", thousands(current), thousands(limit))
}

fn memory_usage_pct(current: usize, limit: usize) -> String {
    let pct = if limit > 0 {
        std::cmp::min(100, (current as f64 / limit as f64 * 100.0) as usize)
    } else {
        0
    };
    format!("{}% — {} chars", pct, memory_usage(current, limit))
}

/// `{"success": false, "error": <message>, **extra}` in Python insertion order.
fn memory_error(message: String, extra: Vec<(&str, Value)>) -> String {
    let mut out = Map::new();
    out.insert("success".to_string(), Value::Bool(false));
    out.insert("error".to_string(), Value::String(message));
    for (key, value) in extra {
        out.insert(key.to_string(), value);
    }
    py_json_dumps_utf8(&Value::Object(out))
}

/// `_success_response`: success/done/target/usage/entry_count/message/**extra/note.
fn memory_success(
    target: &str,
    entries: &[String],
    limit: usize,
    message: Option<&str>,
    extra: Vec<(&str, Value)>,
) -> String {
    let mut out = Map::new();
    out.insert("success".to_string(), Value::Bool(true));
    out.insert("done".to_string(), Value::Bool(true));
    out.insert("target".to_string(), Value::String(target.to_string()));
    out.insert(
        "usage".to_string(),
        Value::String(memory_usage_pct(memory_char_count(entries), limit)),
    );
    out.insert(
        "entry_count".to_string(),
        Value::Number(entries.len().into()),
    );
    if let Some(message) = message {
        out.insert("message".to_string(), Value::String(message.to_string()));
    }
    for (key, value) in extra {
        out.insert(key.to_string(), value);
    }
    out.insert("note".to_string(), Value::String(MEMORY_NOTE.to_string()));
    py_json_dumps_utf8(&Value::Object(out))
}

/// Python `\w+` word set, used only by the no-match "closest entries" hint.
fn memory_word_set(text: &str) -> HashSet<String> {
    let mut words = HashSet::new();
    let mut current = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() || character == '_' {
            current.push(character.to_ascii_lowercase());
        } else if !current.is_empty() {
            words.insert(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.insert(current);
    }
    words
}

fn memory_no_match_error(
    entries: &[String],
    old_text: &str,
    verb: &str,
    extra: Vec<(&str, Value)>,
) -> String {
    let words = memory_word_set(old_text);
    let mut scored: Vec<(f64, usize)> = Vec::new();
    if !words.is_empty() {
        for (index, entry) in entries.iter().enumerate() {
            let entry_words = memory_word_set(entry);
            let shared = words.intersection(&entry_words).count();
            scored.push((shared as f64 / words.len() as f64, index));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    }
    let closest: Vec<String> = scored
        .iter()
        .take(3)
        .filter(|(score, _)| *score >= 0.3)
        .map(|(_, index)| entries[*index].clone())
        .collect();
    let hint = if old_text.contains('§') {
        " old_text must come from ONE entry ('§' separates entries); use one op per entry."
    } else {
        ""
    };
    let tail = if closest.is_empty() {
        "."
    } else {
        " (closest_entries below)."
    };
    let mut fields: Vec<(&str, Value)> = vec![];
    if !closest.is_empty() {
        fields.push((
            "closest_entries",
            Value::Array(closest.into_iter().map(Value::String).collect()),
        ));
    }
    fields.extend(extra);
    memory_error(
        format!(
            "No entry matched '{old_text}'.{hint} Retry the {verb} with old_text copied verbatim from the intended entry{tail}"
        ),
        fields,
    )
}

/// `_find_unique_match`: whole-entry exact matches win; otherwise substring.
fn memory_locate(
    entries: &[String],
    old_text: &str,
    verb: &str,
) -> std::result::Result<usize, String> {
    let exact: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| *entry == old_text)
        .map(|(index, _)| index)
        .collect();
    let matches = if exact.is_empty() {
        entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.contains(old_text))
            .map(|(index, _)| index)
            .collect::<Vec<_>>()
    } else {
        exact
    };
    if matches.is_empty() {
        return Err(memory_no_match_error(entries, old_text, verb, vec![]));
    }
    let distinct: HashSet<&str> = matches
        .iter()
        .map(|&index| entries[index].as_str())
        .collect();
    if distinct.len() > 1 {
        let shortened: Vec<String> = matches
            .iter()
            .map(|&index| {
                let entry = &entries[index];
                if entry.chars().count() > 80 {
                    format!("{}...", entry.chars().take(80).collect::<String>())
                } else {
                    entry.clone()
                }
            })
            .collect();
        return Err(memory_error(
            format!("Multiple entries matched '{old_text}'. Be more specific."),
            vec![(
                "matches",
                Value::Array(shortened.into_iter().map(Value::String).collect()),
            )],
        ));
    }
    Ok(matches[0])
}

fn memory_span_occurrences(text: &str, span: &str) -> usize {
    if span.is_empty() {
        return 0;
    }
    text.as_bytes()
        .windows(span.len())
        .filter(|window| *window == span.as_bytes())
        .count()
}

/// Apply one `operations[]` op to the working list. The returned pairs are
/// merged into the success payload; an `Err` carries a finished JSON result.
fn memory_apply_op(
    working: &mut Vec<String>,
    op: &Value,
    op_index: usize,
) -> std::result::Result<Vec<(&'static str, Value)>, String> {
    let action = op.get("action").and_then(Value::as_str).unwrap_or("");
    let content = op
        .get("content")
        .or_else(|| op.get("new_text"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let old_text = op.get("old_text").and_then(Value::as_str).unwrap_or("");
    let label = format!(
        "Operation {op_index} ({})",
        if action.is_empty() { "unknown" } else { action }
    );

    match action {
        "add" => {
            if content.is_empty() {
                return Err(crate::dispatch::tool_error(
                    &format!("{label}: content is required."),
                    &[],
                ));
            }
            let entry = content.trim();
            if !working.iter().any(|existing| existing == entry) {
                working.push(entry.to_string());
            }
            Ok(vec![])
        }
        "remove" | "patch" | "replace" => {
            if old_text.trim().is_empty() {
                return Err(crate::dispatch::tool_error(
                    &format!("{label}: old_text is required."),
                    &[],
                ));
            }
            if action == "replace" && content.trim().is_empty() {
                return Err(crate::dispatch::tool_error(
                    &format!(
                        "{label}: content is required — set this operation object's own 'content' to the COMPLETE new entry (or use action='remove' to delete)."
                    ),
                    &[],
                ));
            }
            if action == "patch" && content.trim().is_empty() {
                return Err(crate::dispatch::tool_error(
                    &format!(
                        "{label}: content is required — set this operation object's own 'content' to the new text for the old_text span. To drop text inside an entry, patch a longer span that contains it; 'remove' deletes the whole entry."
                    ),
                    &[],
                ));
            }
            let needle = old_text.trim();
            let index = memory_locate(working, needle, action).map_err(|error| {
                // A no-match in a batch is prefixed with the operation label.
                if error.starts_with("{\"success\": false, \"error\": \"No entry matched") {
                    let mut value: Value = serde_json::from_str(&error).unwrap_or(Value::Null);
                    let message = value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if let Some(object) = value.as_object_mut() {
                        object.insert(
                            "error".to_string(),
                            Value::String(format!("{label}: {message}")),
                        );
                    }
                    py_json_dumps_utf8(&value)
                } else {
                    error
                }
            })?;
            let previous = working[index].clone();
            if action == "patch" {
                let occurrences = memory_span_occurrences(&previous, needle);
                if occurrences > 1 {
                    return Err(crate::dispatch::tool_error(
                        &format!(
                            "{label}: '{needle}' appears {occurrences} times in the matched entry, and patch edits one span. Include more surrounding text so old_text occurs once."
                        ),
                        &[],
                    ));
                }
                let after = previous.replacen(needle, content, 1);
                if after == previous {
                    return Err(crate::dispatch::tool_error(
                        &format!(
                            "{label}: Patch is a no-op: '{needle}' -> '{content}' leaves the entry unchanged."
                        ),
                        &[],
                    ));
                }
                working[index] = after.clone();
                let mut before_map = Map::new();
                before_map.insert(op_index.to_string(), Value::String(previous));
                let mut after_map = Map::new();
                after_map.insert(op_index.to_string(), Value::String(after));
                Ok(vec![
                    ("patched_entries", Value::Object(before_map)),
                    ("patched_entries_after", Value::Object(after_map)),
                ])
            } else {
                if action == "replace" {
                    working[index] = content.trim().to_string();
                } else {
                    working.remove(index);
                }
                let mut map = Map::new();
                map.insert(op_index.to_string(), Value::String(previous));
                let key = if action == "replace" {
                    "replaced_entries"
                } else {
                    "removed_entries"
                };
                Ok(vec![(key, Value::Object(map))])
            }
        }
        _ => Err(crate::dispatch::tool_error(
            &format!("{label}: unknown action. Use add, patch, or remove."),
            &[],
        )),
    }
}

fn memory_target(target: &str) -> (&'static str, PathBuf, usize) {
    if target == "user" {
        ("user", PathBuf::from("USER.md"), USER_CHAR_LIMIT)
    } else {
        ("memory", PathBuf::from("MEMORY.md"), MEMORY_CHAR_LIMIT)
    }
}

fn memory_target_error(target: Option<&str>) -> Option<String> {
    match target {
        None => Some(memory_success_error(
            "Missing required target. Retry with target='memory' or target='user' at the top level. For a batch, remove target from every operation; use separate calls for different stores. Nothing was written or staged.",
        )),
        Some(value) if value != "memory" && value != "user" => Some(memory_success_error(
            &format!("Invalid memory target '{value}'. Use 'memory' or 'user'."),
        )),
        Some(_) => None,
    }
}

fn memory_success_error(message: &str) -> String {
    memory_error(message.to_string(), vec![])
}

/// Native `memory` handler — returns the exact bytes of Python's tool result.
fn memory_tool_impl(args: &Value, ctx: &ToolContext) -> Result<String> {
    if let Some(error) = memory_target_error(args.get("target").and_then(Value::as_str)) {
        return Ok(error);
    }
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("memory");
    let (label, filename, limit) = memory_target(target);
    let path = ctx.home.join("memories").join(&filename);
    let (raw, read_ok) = memory_read_raw(&path);
    if !read_ok {
        return Ok(memory_error(
            format!(
                "Refusing to write {}: the file exists on disk but could not be read right now (temporarily locked by another program, a permission change, invalid/corrupt text encoding, or a filesystem error). Treating an unreadable file as empty and saving would wipe existing memory, so the write is refused. Nothing was changed — retry in a moment.",
                filename.to_string_lossy()
            ),
            vec![],
        ));
    }
    let before = {
        let mut deduped: Vec<String> = Vec::new();
        for entry in memory_parse_entries(&raw) {
            if !deduped.contains(&entry) {
                deduped.push(entry);
            }
        }
        deduped
    };

    if let Some(operations) = args.get("operations") {
        let operations = match operations.as_array() {
            Some(operations) if !operations.is_empty() => operations,
            _ => {
                return Ok(crate::dispatch::tool_error(
                    "Missing required parameter: 'operations', a list of {action: add/patch/remove, content?, old_text?} changes; a single change is a one-item list.",
                    &[],
                ));
            }
        };
        let mut working = before.clone();
        let mut extra: Vec<(&'static str, Value)> = Vec::new();
        for (index, op) in operations.iter().enumerate() {
            match memory_apply_op(&mut working, op, index + 1) {
                Ok(fields) => extra.extend(fields),
                Err(error) => return Ok(error),
            }
        }
        if !before.is_empty()
            && working.is_empty()
            && !(operations.len() == 1
                && operations[0].get("action").and_then(Value::as_str) == Some("remove"))
        {
            return Ok(memory_error(
                format!(
                    "Refusing to empty {}: this batch would remove every entry from a previously non-empty store. Keep at least one entry — merge overlapping entries into a shorter one instead of removing the last one. To delete the final entry deliberately, remove it alone in a one-item batch.",
                    filename.to_string_lossy()
                ),
                vec![],
            ));
        }
        let new_total = memory_char_count(&working);
        if new_total > limit {
            let over = new_total - limit;
            if operations.len() == 1
                && operations[0].get("action").and_then(Value::as_str) == Some("add")
            {
                let content = operations[0]
                    .get("content")
                    .or_else(|| operations[0].get("new_text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                return Ok(memory_error(
                    format!(
                        "Memory at {} chars; adding this entry ({} chars) would exceed the limit by {} chars. Retry as ONE 'operations' batch that removes or shortens (patch) stale entries from current_entries below to free at least {} chars AND adds this entry — the limit is checked only on the batch result.",
                        memory_usage(memory_char_count(&before), limit),
                        content.chars().count(),
                        thousands(over),
                        thousands(over)
                    ),
                    vec![
                        (
                            "current_entries",
                            Value::Array(before.iter().cloned().map(Value::String).collect()),
                        ),
                        (
                            "usage",
                            Value::String(memory_usage(memory_char_count(&before), limit)),
                        ),
                    ],
                ));
            }
            return Ok(memory_error(
                format!(
                    "Applying all {} operations would put memory at {}: free at least {} chars more. No operations were applied (batch is all-or-nothing).",
                    operations.len(),
                    memory_usage(new_total, limit),
                    thousands(over)
                ),
                vec![(
                    "usage",
                    Value::String(memory_usage(memory_char_count(&before), limit)),
                )],
            ));
        }
        memory_write(&path, &working)?;
        return Ok(memory_success(
            label,
            &working,
            limit,
            Some(&format!("Applied {} operation(s).", operations.len())),
            extra,
        ));
    }

    // Legacy flat single-op shape kept for replayed transcripts.
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    if action.is_empty() {
        return Ok(crate::dispatch::tool_error(
            "Missing required parameter: 'operations', a list of {action: add/patch/remove, content?, old_text?} changes; a single change is a one-item list.",
            &[],
        ));
    }
    if !matches!(action, "add" | "patch" | "remove") {
        return Ok(crate::dispatch::tool_error(
            &format!("Unknown action '{action}'. Use: add, patch, remove"),
            &[],
        ));
    }
    let content = args
        .get("content")
        .or_else(|| args.get("new_text"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let old_text = args.get("old_text").and_then(Value::as_str).unwrap_or("");
    if action == "add" && content.trim().is_empty() {
        return Ok(crate::dispatch::tool_error(
            "Content is required for 'add' action.",
            &[],
        ));
    }
    if action != "add" && old_text.trim().is_empty() {
        return Ok(memory_error(
            format!(
                "'{action}' needs old_text -- a short unique substring of the entry to {action}. None was provided. Reissue the {action} with old_text set to part of one of the current_entries below."
            ),
            vec![
                (
                    "current_entries",
                    Value::Array(before.iter().cloned().map(Value::String).collect()),
                ),
                (
                    "usage",
                    Value::String(memory_usage(memory_char_count(&before), limit)),
                ),
            ],
        ));
    }
    if action == "patch" && content.trim().is_empty() {
        return Ok(crate::dispatch::tool_error(
            "content (the new text for the old_text span) is required for 'patch' action. To drop text inside an entry, patch a longer span that contains it; 'remove' deletes the whole entry.",
            &[],
        ));
    }
    let op = json!({
        "action": action,
        "content": content,
        "old_text": old_text,
    });
    let mut working = before.clone();
    let fields = match memory_apply_op(&mut working, &op, 1) {
        Ok(fields) => fields,
        Err(error) => return Ok(error),
    };
    let new_total = memory_char_count(&working);
    if new_total > limit {
        return Ok(memory_error(
            format!(
                "Memory at {} chars; adding this entry ({} chars) would exceed the limit by {} chars. Retry as ONE 'operations' batch that removes or shortens (patch) stale entries from current_entries below to free at least {} chars AND adds this entry — the limit is checked only on the batch result.",
                memory_usage(memory_char_count(&before), limit),
                content.trim().chars().count(),
                thousands(new_total - limit),
                thousands(new_total - limit)
            ),
            vec![
                (
                    "current_entries",
                    Value::Array(before.iter().cloned().map(Value::String).collect()),
                ),
                (
                    "usage",
                    Value::String(memory_usage(memory_char_count(&before), limit)),
                ),
            ],
        ));
    }
    // Legacy single-op results use scalar (non-map) detail keys.
    let mut legacy: Vec<(&'static str, Value)> = Vec::new();
    for (key, value) in fields {
        let object = match value.as_object() {
            Some(object) => object,
            None => continue,
        };
        let entry = object.get("1").cloned().unwrap_or(Value::Null);
        match key {
            "patched_entries" => legacy.push(("patched_entry_before", entry)),
            "patched_entries_after" => legacy.push(("patched_entry_after", entry)),
            "removed_entries" => legacy.push(("removed_entry", entry)),
            "replaced_entries" => legacy.push(("replaced_entry", entry)),
            _ => {}
        }
    }
    memory_write(&path, &working)?;
    let message = match action {
        "add" => "Entry added.",
        "patch" => "Entry patched.",
        _ => "Entry removed.",
    };
    Ok(memory_success(
        label,
        &working,
        limit,
        Some(message),
        legacy,
    ))
}

struct Memory;
impl Tool for Memory {
    fn name(&self) -> &'static str {
        "memory"
    }
    fn description(&self) -> &'static str {
        "Save durable facts to persistent memory that survive across sessions. Memory is injected into every future turn, so keep entries compact and high-signal.\n\nHOW: make ALL your changes to one target in ONE call via an 'operations' array (each item: {action, content?, old_text?}). The batch applies atomically and the char limit is checked only on the FINAL result — so a single call can remove/patch stale entries to free room AND add new ones, even when an add alone would overflow. The response reports current/limit chars and confirms completion; one batch call finishes the update, so don't repeat it.\n\nWHEN: only for facts that apply to EVERY session regardless of task: who the user is, stable environment facts, standing conventions with no task home. Anything learned while doing a task (procedures, pitfalls, and the user's preferences and corrections for that kind of work) belongs in the task's skill via skill_manage, where it loads only when relevant; memory is injected into every turn and must stay small.\n\nIF FULL: an add is rejected with the current entries shown. Reissue as ONE batch that removes or shortens enough stale entries and adds the new one together.\n\nTARGETS: 'user' = who the user is (name, role, preferences, style). 'memory' = your notes (environment, conventions, tool quirks, lessons).\n\nSKIP: trivial/obvious info, easily re-discovered facts, raw data dumps, task progress, completed-work logs, temporary TODO state (use session_search for those). Reusable procedures belong in a skill, not memory."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "target": {"type": "string", "enum": ["memory", "user"], "description": "Which memory store: 'memory' for personal notes, 'user' for user profile."},
                "operations": {"type": "array", "description": "Changes applied atomically in one call against the final char budget; a single change is a one-item list.", "items": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["add", "patch", "remove"]},
                        "content": {"type": "string", "description": "Required for 'add' and 'patch'. For 'add', the new entry. For 'patch', the text that replaces old_text; the rest of the entry is kept."},
                        "old_text": {"type": "string", "description": "REQUIRED for 'patch' and 'remove': text from one entry. 'patch' replaces exactly this span (it must occur once in the entry); 'remove' deletes the whole entry. Omit for 'add'."}
                    },
                    "required": ["action"],
                    "additionalProperties": false
                }}
            },
            "required": ["target", "operations"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        memory_tool_impl(args, ctx)
    }
}

// ── clarify: question-form construction only, answers come from a sink ──────

fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Null => "None".to_string(),
        Value::Number(number) => number.to_string(),
        other => py_json_dumps_utf8(other),
    }
}

fn strip_recommended(text: &str) -> String {
    let stripped = text.trim();
    if stripped
        .to_lowercase()
        .ends_with(&RECOMMENDED_LABEL.to_lowercase())
    {
        stripped[..stripped.len() - RECOMMENDED_LABEL.len()]
            .trim()
            .to_string()
    } else {
        stripped.to_string()
    }
}

fn mark_recommended(choices: &[String]) -> Vec<String> {
    if choices.len() < 2 {
        return choices.to_vec();
    }
    let first = choices[0].trim();
    if first != strip_recommended(first) {
        return choices.to_vec();
    }
    let mut out = vec![format!("{} {}", first, RECOMMENDED_LABEL)];
    out.extend(choices[1..].iter().cloned());
    out
}

struct NormalizedQuestion {
    qid: String,
    question: String,
    choices: Option<Vec<String>>,
    choices_offered: Option<Vec<String>>,
    multi_select: bool,
}

fn normalize_questions(
    questions: Option<&Value>,
) -> std::result::Result<Vec<NormalizedQuestion>, String> {
    let Some(questions) = questions.and_then(Value::as_array) else {
        return Err(format!(
            "questions must be a non-empty array. {CLARIFY_SHAPE}"
        ));
    };
    if questions.is_empty() {
        return Err(format!(
            "questions must be a non-empty array. {CLARIFY_SHAPE}"
        ));
    }
    if questions.len() > MAX_QUESTIONS {
        return Err(format!("questions supports at most {MAX_QUESTIONS} items."));
    }
    let mut normalized = Vec::new();
    for (index, item) in questions.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return Err(format!(
                "questions[{index}] must be an object. {CLARIFY_SHAPE}"
            ));
        };
        let text = object
            .get("question")
            .map(py_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if text.is_empty() {
            return Err(format!(
                "questions[{index}].question must be non-empty text."
            ));
        }
        let choices = match object.get("choices") {
            None | Some(Value::Null) => None,
            Some(Value::Array(raw_choices)) => {
                for (position, choice) in raw_choices.iter().enumerate() {
                    let Some(choice) = choice.as_str() else {
                        return Err(format!(
                            "questions[{index}].choices must be a list of strings."
                        ));
                    };
                    if choice.trim().chars().count() > MAX_CHOICE_CHARS {
                        return Err(format!(
                            "questions[{index}].choices[{position}] is {} characters; the limit is {MAX_CHOICE_CHARS}. Move detail into the question text and resend.",
                            choice.trim().chars().count()
                        ));
                    }
                }
                let cleaned: Vec<String> = raw_choices
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|choice| !choice.is_empty())
                    .take(MAX_CHOICES)
                    .map(str::to_string)
                    .collect();
                if !raw_choices.is_empty() && cleaned.is_empty() {
                    return Err(format!(
                        "questions[{index}].choices has {} entries but all are blank. Send real labels, or omit choices to ask open-ended.",
                        raw_choices.len()
                    ));
                }
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Some(_) => {
                return Err(format!(
                    "questions[{index}].choices must be a list of strings."
                ));
            }
        };
        let multi_select = object
            .get("multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && choices.is_some();
        let choices_offered = choices.clone();
        let decorated = choices.as_ref().map(|choices| mark_recommended(choices));
        normalized.push(NormalizedQuestion {
            qid: format!("q{index}"),
            question: text,
            choices: decorated,
            choices_offered,
            multi_select,
        });
    }
    Ok(normalized)
}

fn clarify_shown(normalized: &[NormalizedQuestion]) -> Value {
    let shown: Vec<Value> = normalized
        .iter()
        .map(|question| {
            let mut out = Map::new();
            out.insert("qid".to_string(), Value::String(question.qid.clone()));
            out.insert(
                "question".to_string(),
                Value::String(question.question.clone()),
            );
            out.insert(
                "choices".to_string(),
                question
                    .choices
                    .clone()
                    .map(|choices| Value::Array(choices.into_iter().map(Value::String).collect()))
                    .unwrap_or(Value::Null),
            );
            out.insert(
                "choices_offered".to_string(),
                question
                    .choices_offered
                    .clone()
                    .map(|choices| Value::Array(choices.into_iter().map(Value::String).collect()))
                    .unwrap_or(Value::Null),
            );
            out.insert(
                "multi_select".to_string(),
                Value::Bool(question.multi_select),
            );
            Value::Object(out)
        })
        .collect();
    Value::Array(shown)
}

fn clarify_clean_answer(raw: &Value, multi: bool) -> Value {
    if !multi {
        return Value::String(strip_recommended(&py_str(raw)));
    }
    let values: Vec<Value> = if let Some(text) = raw.as_str() {
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items,
            _ => vec![raw.clone()],
        }
    } else if let Some(items) = raw.as_array() {
        items.clone()
    } else {
        vec![raw.clone()]
    };
    let cleaned: Vec<Value> = values
        .iter()
        .map(|item| Value::String(strip_recommended(&py_str(item))))
        .filter(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
        .collect();
    Value::Array(cleaned)
}

fn clarify_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
        Value::Number(_) => true,
    }
}

fn clarify_response_status(
    qid: &str,
    answers: &Map<String, Value>,
    multi: bool,
) -> (&'static str, Option<Value>) {
    let raw = answers.get(qid);
    let cleaned = match raw {
        Some(value) if !value.is_null() && value.as_str() != Some("") => {
            Some(clarify_clean_answer(value, multi))
        }
        _ => None,
    };
    if let Some(value) = cleaned {
        if clarify_truthy(&value) {
            return ("answered", Some(value));
        }
    }
    if answers.contains_key(qid) {
        ("skipped", None)
    } else {
        ("unanswered", None)
    }
}

/// `_result`: responses in question order, then outcome, then optional notice.
fn clarify_result(
    normalized: &[NormalizedQuestion],
    reply: &Value,
    shown: Option<&Value>,
) -> String {
    let answers = reply
        .get("answers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let shown_items: Vec<&Value> = shown
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default();
    let mut responses = Vec::new();
    for (index, question) in normalized.iter().enumerate() {
        let seen = shown_items.get(index).copied();
        let (status, value) =
            clarify_response_status(&question.qid, &answers, question.multi_select);
        let mapped = match (value, seen) {
            (Some(value), Some(seen)) => {
                let back: HashMap<String, String> = seen
                    .get("choices_offered")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .zip(question.choices_offered.as_ref().into_iter().flatten())
                    .map(|(display, raw)| (py_str(display), raw.clone()))
                    .collect();
                if back.is_empty() {
                    value
                } else if let Some(items) = value.as_array() {
                    Value::Array(
                        items
                            .iter()
                            .map(|item| {
                                let key = py_str(item);
                                back.get(&key)
                                    .map(|raw| Value::String(raw.clone()))
                                    .unwrap_or_else(|| item.clone())
                            })
                            .collect(),
                    )
                } else {
                    let key = py_str(&value);
                    back.get(&key)
                        .map(|raw| Value::String(raw.clone()))
                        .unwrap_or(value)
                }
            }
            (value, _) => value.unwrap_or(Value::Null),
        };
        let mut response = Map::new();
        response.insert(
            "question".to_string(),
            Value::String(question.question.clone()),
        );
        response.insert(
            "choices_offered".to_string(),
            question
                .choices_offered
                .clone()
                .map(|choices| Value::Array(choices.into_iter().map(Value::String).collect()))
                .unwrap_or(Value::Null),
        );
        response.insert("status".to_string(), Value::String(status.to_string()));
        response.insert("user_response".to_string(), mapped);
        responses.push(Value::Object(response));
    }
    let mut out = Map::new();
    out.insert("responses".to_string(), Value::Array(responses));
    out.insert(
        "outcome".to_string(),
        reply.get("outcome").cloned().unwrap_or(Value::Null),
    );
    if let Some(notice) = reply.get("notice") {
        if clarify_truthy(notice) {
            out.insert("notice".to_string(), Value::String(py_str(notice)));
        }
    }
    py_json_dumps_utf8(&Value::Object(out))
}

struct Clarify {
    sink: CommandSink,
}
impl Tool for Clarify {
    fn name(&self) -> &'static str {
        "clarify"
    }
    fn description(&self) -> &'static str {
        "Ask the user one or more questions when you need a decision or feedback. Pass every question in `questions` (1-5 entries) — a single question is a one-entry array, and several INDEPENDENT questions belong in ONE call (one form beats a chain of clarify calls; if one answer would change another question, ask separately). Per question: single-select (up to 4 choices — put your recommended option FIRST, the UI marks it '(Recommended)' and auto-appends an 'Other' free-text row), multi-select (multi_select=true), or open-ended (omit choices). Options go ONLY in `choices`, never enumerated inside the question text (choices render as pickable rows; options written into the question are dead prose the user can't click). Result: {responses: [...], outcome} in question order. Each response has status answered, skipped or unanswered (user_response is null unless answered); outcome is submitted, cancelled, timed_out or undelivered, with a notice saying why when the wait ended without a submit. Prefer deciding low-stakes questions yourself; don't use this for dangerous-command confirmation (the terminal tool handles that)."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array", "minItems": 1, "maxItems": 5,
                    "description": "The question(s). Each: question text (options excluded), optional choices (recommended first; omit for free-text), optional multi_select. Responses come back in question order with the question text echoed.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {"type": "string"},
                            "choices": {"type": "array", "items": {"type": "string"}, "maxItems": 4},
                            "multi_select": {"type": "boolean"}
                        },
                        "required": ["question"]
                    }
                }
            },
            "required": ["questions"]
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let normalized = match normalize_questions(args.get("questions")) {
            Ok(normalized) => normalized,
            Err(message) => return Ok(crate::dispatch::tool_error(&message, &[])),
        };
        let shown = clarify_shown(&normalized);
        // Production has no UI callback: return Python's fail-closed result
        // instead of blocking or inventing answers.
        let reply = match (self.sink)(&SinkRequest {
            tool: "clarify",
            args: shown.clone(),
        }) {
            Ok(reply) => reply,
            Err(error) if error.to_string().contains("no command executor configured") => {
                return Ok(crate::dispatch::tool_error(CLARIFY_UNAVAILABLE, &[]));
            }
            Err(error) => return Err(error),
        };
        if reply.get("outcome").is_none() {
            return Ok(crate::dispatch::tool_error(
                "Failed to get user input: 'outcome'",
                &[],
            ));
        }
        Ok(clarify_result(&normalized, &reply, Some(&shown)))
    }
}

// ── todo_list: Registry-owned in-memory store, no process-global state ─────

#[derive(Clone, Debug, Default)]
struct TodoState {
    items: Vec<Value>,
    revision: i64,
}

struct TodoItem {
    id: String,
    content: String,
    status: String,
    parent: Option<String>,
}

fn todo_cap_content(content: &str) -> String {
    if content.chars().count() > TODO_MAX_CONTENT_CHARS {
        let head: String = content
            .chars()
            .take(TODO_MAX_CONTENT_CHARS - TODO_TRUNCATION_MARKER.chars().count())
            .collect();
        format!("{head}{TODO_TRUNCATION_MARKER}")
    } else {
        content.to_string()
    }
}

fn todo_validate(item: &Value) -> std::result::Result<TodoItem, String> {
    let Some(object) = item.as_object() else {
        return Ok(TodoItem {
            id: "?".to_string(),
            content: "(invalid item)".to_string(),
            status: "pending".to_string(),
            parent: None,
        });
    };
    let id = object
        .get("id")
        .map(py_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let id = if id.is_empty() { "?".to_string() } else { id };
    let content = object
        .get("content")
        .map(py_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if content.is_empty() {
        return Err(format!(
            "Todo item '{id}' has empty or missing content. Each item must have a non-empty description."
        ));
    }
    let status = object
        .get("status")
        .map(py_str)
        .unwrap_or_else(|| "pending".to_string())
        .trim()
        .to_lowercase();
    let status = if VALID_TODO_STATUSES.contains(&status.as_str()) {
        status
    } else {
        "pending".to_string()
    };
    let parent = object
        .get("parent")
        .map(py_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let parent = if parent.is_empty() || parent == id {
        None
    } else {
        Some(parent)
    };
    Ok(TodoItem {
        id,
        content: todo_cap_content(&content),
        status,
        parent,
    })
}

fn todo_to_value(item: &TodoItem) -> Value {
    let mut out = Map::new();
    out.insert("id".to_string(), Value::String(item.id.clone()));
    out.insert("content".to_string(), Value::String(item.content.clone()));
    out.insert("status".to_string(), Value::String(item.status.clone()));
    if let Some(parent) = &item.parent {
        out.insert("parent".to_string(), Value::String(parent.clone()));
    }
    Value::Object(out)
}

fn todo_dedupe(items: &[Value]) -> Vec<Value> {
    let mut last_index: HashMap<String, usize> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        let key = match item.as_object().and_then(|object| object.get("id")) {
            Some(id) => py_str(id).trim().to_string(),
            None => format!("__invalid_{index}"),
        };
        let key = if key.is_empty() { "?".to_string() } else { key };
        last_index.insert(key, index);
    }
    let mut indices: Vec<usize> = last_index.into_values().collect();
    indices.sort_unstable();
    indices
        .into_iter()
        .filter_map(|index| items.get(index).cloned())
        .collect()
}

fn todo_normalize_order(mut items: Vec<TodoItem>) -> Vec<TodoItem> {
    let nested = items.iter().any(|item| item.parent.is_some());
    let active = items.iter().position(|item| item.status == "in_progress");
    let Some(active_index) = active else {
        return items;
    };
    if nested {
        return items;
    }
    let pending_before = items
        .iter()
        .take(active_index)
        .any(|item| item.status == "pending");
    if !pending_before {
        return items;
    }
    let pending_index = items
        .iter()
        .position(|item| item.status == "pending")
        .unwrap_or(0);
    let item = items.remove(active_index);
    items.insert(pending_index, item);
    items
}

fn todo_sanitize_parents(items: &mut [TodoItem]) {
    let ids: HashSet<String> = items.iter().map(|item| item.id.clone()).collect();
    for item in items.iter_mut() {
        if let Some(parent) = &item.parent {
            if !ids.contains(parent) {
                item.parent = None;
            }
        }
    }
    for index in 0..items.len() {
        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(items[index].id.clone());
        let mut cursor = items[index].parent.clone();
        while let Some(parent) = cursor {
            if seen.contains(&parent) {
                items[index].parent = None;
                break;
            }
            seen.insert(parent.clone());
            cursor = items
                .iter()
                .find(|item| item.id == parent)
                .and_then(|item| item.parent.clone());
        }
    }
}

fn todo_fresh(items: &[Value]) -> std::result::Result<Vec<Value>, String> {
    let mut validated: Vec<TodoItem> = Vec::new();
    for item in todo_dedupe(items) {
        validated.push(todo_validate(&item)?);
    }
    todo_sanitize_parents(&mut validated);
    let validated = todo_normalize_order(validated);
    Ok(validated
        .into_iter()
        .map(|item| todo_to_value(&item))
        .collect())
}

fn todo_write(
    state: &mut TodoState,
    items: &[Value],
    merge: bool,
) -> std::result::Result<(), String> {
    let before = state.items.clone();
    let mut new_items = if merge {
        let mut working = before.clone();
        for raw in todo_dedupe(items) {
            let Some(object) = raw.as_object() else {
                continue;
            };
            let id = object
                .get("id")
                .map(py_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            if id.is_empty() {
                continue;
            }
            let existing = working
                .iter()
                .position(|item| item.get("id").and_then(Value::as_str) == Some(id.as_str()));
            match existing {
                None => {
                    let validated = todo_validate(&raw)?;
                    working.push(todo_to_value(&validated));
                }
                Some(index) => {
                    if let Some(content) = object.get("content") {
                        let text = py_str(content).trim().to_string();
                        if !text.is_empty() {
                            if let Some(slot) = working[index].as_object_mut() {
                                slot.insert(
                                    "content".to_string(),
                                    Value::String(todo_cap_content(&text)),
                                );
                            }
                        }
                    }
                    if let Some(status) = object.get("status") {
                        let text = py_str(status).trim().to_lowercase();
                        if VALID_TODO_STATUSES.contains(&text.as_str()) {
                            if let Some(slot) = working[index].as_object_mut() {
                                slot.insert("status".to_string(), Value::String(text));
                            }
                        }
                    }
                    if let Some(parent) = object.get("parent") {
                        let text = py_str(parent).trim().to_string();
                        if let Some(slot) = working[index].as_object_mut() {
                            if text.is_empty() {
                                slot.remove("parent");
                            } else {
                                slot.insert("parent".to_string(), Value::String(text));
                            }
                        }
                    }
                }
            }
        }
        let mut parsed: Vec<TodoItem> = Vec::new();
        for item in working {
            parsed.push(todo_validate(&item)?);
        }
        todo_sanitize_parents(&mut parsed);
        todo_normalize_order(parsed)
            .into_iter()
            .map(|item| todo_to_value(&item))
            .collect()
    } else {
        todo_fresh(items)?
    };
    if new_items.len() > TODO_MAX_ITEMS {
        new_items.truncate(TODO_MAX_ITEMS);
    }
    if new_items != before {
        state.revision += 1;
    }
    state.items = new_items;
    Ok(())
}

fn todo_result(items: &[Value], revision: i64) -> String {
    let mut summary = Map::new();
    summary.insert("total".to_string(), Value::Number(items.len().into()));
    for status in VALID_TODO_STATUSES {
        let count = items
            .iter()
            .filter(|item| item.get("status").and_then(Value::as_str) == Some(status))
            .count();
        summary.insert(status.to_string(), Value::Number(count.into()));
    }
    let mut out = Map::new();
    out.insert("todos".to_string(), Value::Array(items.to_vec()));
    out.insert("revision".to_string(), Value::Number(revision.into()));
    out.insert("summary".to_string(), Value::Object(summary));
    py_json_dumps_utf8(&Value::Object(out))
}

struct TodoList {
    store: Arc<Mutex<TodoState>>,
}
impl Tool for TodoList {
    fn name(&self) -> &'static str {
        "todo_list"
    }
    fn description(&self) -> &'static str {
        "Track a task list for multi-step work (3+ steps). Use for complex tasks with 3+ steps or when the user provides multiple tasks. For 'all N items' tasks, enumerate every instance as its own checklist item so none are silently dropped. Call with no parameters to read the current list.\nList order is priority. Only ONE item in_progress at a time. Break large phases into subtasks via parent. Mark an item completed only after the work is verified done, never based on intent. If something fails, cancel it and add a revised item. Always returns the full current list."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {"type": "array", "description": "Task items to write.", "items": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "content": {"type": "string", "description": "Task description"},
                        "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"]},
                        "parent": {"type": "string", "description": "Optional id of another item, making this a nested subtask. Omit for top-level."}
                    },
                    "required": ["id", "content", "status"]
                }},
                "merge": {"type": "boolean", "description": "true: update existing items by id, add new ones. false (default): replace the entire list with a fresh plan.", "default": false}
            },
            "required": []
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let mut state = self
            .store
            .lock()
            .map_err(|_| BackendError::Tool("todo_list: store lock poisoned".to_string()))?;
        let Some(todos) = args.get("todos") else {
            return Ok(todo_result(&state.items, state.revision));
        };
        let Some(items) = todos.as_array() else {
            return Ok(crate::dispatch::tool_error(
                &format!("todos must be a list, got {}", py_type_name(todos)),
                &[],
            ));
        };
        let merge = args.get("merge").and_then(Value::as_bool).unwrap_or(false);
        if let Err(message) = todo_write(&mut state, items, merge) {
            return Ok(crate::dispatch::tool_error(&message, &[]));
        }
        Ok(todo_result(&state.items, state.revision))
    }
}

// ── F4-Tools batch G — delegate_task ────────────────────────────────────────
// The pinned schema is the definition `model_tools.get_tool_definitions()`
// exposes for delegate_task (the dynamic override path runs, and the default
// assembly's schema sanitizer adds `properties: {}` / `required: []` to the
// bare `output_schema` object node). Child spawning sits behind the
// `ChildRunner` seam: the production registry wires `NoChildRunner`, which
// fails closed with a typed error exactly like terminal/process_manage without
// an executor; parity tests inject a fake through `Registry::builtin_with_sink`.
//
// Ported exactly: action dispatch (continue/list/steer/stop/spawn), the control
// plane against an empty live registry, task-list normalization (JSON-string
// recovery, per-task shape, batch quality gate), per-task output-schema and
// image validation, role normalization, and the aggregation shape for joined
// children (subagent_id stamping, process accounting lines, the synchronous
// fallback note).
//
// Documented parity gaps: delegation.* config plumbing (defaults used:
// max_concurrent_children 10, max_spawn_depth 1); the operator pause flag,
// hosted-feature refusal, spawn-depth limit and one-shot spawn budget (the
// native backend has no pause flag, no hosted scope, always runs at depth 0
// and is never a one-shot Python session — their exact recorded bytes live in
// the fixture's python_only_refusals); per-task delegation-backend routing
// (delegation.backend providers, undeclared-parameter refusals, profile
// routes, auto-resume duplicate refusal — every task takes the default
// backend's inherit route, which never refuses); live transcripts and
// delegation ids; async background dispatch; jsonschema meta-validation of
// output_schema payloads; Python's AttributeError text for a non-string task
// goal (treated here as a missing goal); and exotic malformed `tasks` JSON
// strings, whose error vocabulary beyond the mapped common messages keeps
// serde_json's wording.

/// Python `_MIN_BATCH_GOAL_LEN`: batch fan-outs refuse terse goals (#81141).
const MIN_BATCH_GOAL_LEN: usize = 10;
/// Per-task image ceiling from `tools/delegate_tool_tasks.py`.
const MAX_TASK_IMAGES: usize = 8;
/// `delegation.max_concurrent_children` default (config plumbing is not ported).
const DEFAULT_MAX_CONCURRENT_CHILDREN: usize = 10;
/// `_SYNC_FALLBACK_NOTES["no_async"]`: the native backend has no async
/// completion queue, so joined children always run synchronously and Python's
/// explanation rides on every spawn result.
const SYNC_FALLBACK_NOTE_NO_ASYNC: &str = "background=true is not available in this session — it cannot receive a detached subagent result after the turn ends (a finite chat using -Q, --oneshot, or non-TTY stdio, `hermes -z`, a /bg background task, a cron job, a Kanban worker, or a stateless HTTP endpoint). The subagent(s) ran SYNCHRONOUSLY and the result is included above.";

/// The delegate_task description exactly as `get_tool_definitions()` serves it
/// (composed by `_build_top_level_description` under default config, then the
/// default-assembly sibling trim drops `cronjob` — cronjob_manage is an
/// agent-loop tool absent from the served set).
const DELEGATE_TASK_DESCRIPTION: &str = r#"Spawn isolated subagents. Each gets its own conversation, terminal session, and toolset, and only its final summary returns to you.

Sessions without a later-result consumer (including one-shot CLI and cron) join parallel children and return results in this tool call. Otherwise runs in the background: dispatch returns live transcript paths and results re-enter as a new message when subagents finish (one message per call). Background results are delivered only BETWEEN your turns: finish whatever does not depend on them, then give a one-line status and END YOUR TURN. Never wait or poll on transcripts, artifact files, or CI for a child.

USE FOR: reasoning-heavy subtasks, work that would flood your context, or independent parallel workstreams.
DO NOT USE FOR (use these instead):
- Mechanical multi-step work with no reasoning needed -> execute_code
- A single tool call -> call the tool directly
- Tasks needing user interaction -> subagents cannot ask questions
- Durable work that must survive this session -> cronjob or terminal(background=True, notify=True); /stop, /new, or process exit halts running subagents (whole tree); each returns an 'interrupted' completion with partial output.

RULES:
- Children know nothing of this conversation: pass everything needed via 'context', including any required output language, tone, or style (e.g. "respond in Chinese").
- Child summaries are SELF-REPORTS, not verified facts: a child claiming "uploaded successfully" or "file written" may be wrong. For external side effects (uploads, remote writes, publishing), require a verifiable handle (URL, ID, absolute path) and verify it yourself before telling the user the operation succeeded.
- Children cannot close tracked work: a child asked to close it returns findings instead; the parent applies the transition.
- Children cannot call delegate_task, clarify, or memory.
- Children inherit the parent model unless pinned via delegation.provider / delegation.model in config.yaml."#;

/// The served `parameters` (dynamic override applied: tasks description with the
/// real concurrency limit, `group` removed from task items, sanitizer-added
/// `properties`/`required` on the bare `output_schema` object).
fn delegate_task_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tasks": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "properties": {
                        "goal": {"type": "string", "description": "What this subagent should accomplish. Be specific and self-contained."},
                        "context": {"type": "string", "description": "Background THIS child needs: file paths, error messages, constraints. Each child sees only its own context — repeat shared background in every task that needs it."},
                        "output_schema": {"type": "object", "description": "JSON Schema this child's final answer must validate against (told to the child up front; parent validates with one bounded correction retry; result gains schema_valid, plus schema_errors on failure — the child's raw text is still returned as summary, never discarded). Keep it forgiving — require only fields you will read.", "properties": {}, "required": []},
                        "images": {"type": "array", "items": {"type": "string"}, "description": "Images this child must SEE (max 8): local file paths or http(s) URLs — e.g. a screenshot the user sent, a design mock, a chart. Vision-capable children receive the pixels on their first turn; non-vision children get path hints for vision_analyze. Text files do NOT belong here — put paths in 'context' instead."}
                    },
                    "required": ["goal"]
                },
                "description": "One entry per subagent; several run in parallel, up to 10 for this user (set via delegation.max_concurrent_children). Required when spawning."
            },
            "action": {"type": "string", "enum": ["spawn", "list", "steer", "stop", "continue"], "description": "Default 'spawn'. Live control of running children: 'list' = ids/goals/status/transcripts; 'steer' = queue course-correction text into one child without stopping it; 'stop' = end one child early (partial result still returns); 'continue' = give a FINISHED child a follow-up: it resumes its own conversation and returns like a spawn. Control actions return immediately; tasks are ignored unless spawning."},
            "subagent_id": {"type": "string", "description": "Required for action='steer'/'stop'/'continue' (ids from the spawn response or action='list')."},
            "message": {"type": "string", "description": "Required for action='steer': the course correction, appended to the child's next tool result mid-run. Be directive and specific. For 'continue': the child's next instruction."}
        },
        "required": []
    })
}

// ── the child-run seam ──────────────────────────────────────────────────────

/// One completed runner run: per-task result entries in the shape Python's
/// `_run_single_child` returns, the built children's ids (the aggregator stamps
/// them onto the entries by task index), and the wall time the runner spent
/// (Python's `round(monotonic() - overall_start, 2)`).
#[derive(Debug, Clone)]
pub struct ChildBatchOutcome {
    pub entries: Vec<Value>,
    pub subagent_ids: HashMap<String, String>,
    pub total_duration_seconds: f64,
}

/// Seam behind Python's `_build_child_agent` / `_run_single_child` pair: the
/// validated task list goes in, per-task result entries come out. Production
/// wires `NoChildRunner` (fail closed); parity tests inject a fake through
/// `Registry::builtin_with_sink`, whose sink receives the validated tasks as
/// `SinkRequest { tool: "delegate_task", args: [task, ...] }`.
pub trait ChildRunner: Send + Sync {
    fn run(&self, tasks: &[Value]) -> Result<ChildBatchOutcome>;
}

/// Production stub: the native backend cannot spawn subagents, so a spawn that
/// passes validation fails with a typed error instead of faking a run.
pub struct NoChildRunner;
impl ChildRunner for NoChildRunner {
    fn run(&self, _tasks: &[Value]) -> Result<ChildBatchOutcome> {
        Err(BackendError::Tool(
            "delegate_task: no child runner configured; native subagent spawning is not implemented"
                .to_string(),
        ))
    }
}

/// Sink-backed runner (parity tests inject the fake here; the production
/// `no_executor` sink fails closed at the call).
struct SinkChildRunner {
    sink: CommandSink,
}

impl ChildRunner for SinkChildRunner {
    fn run(&self, tasks: &[Value]) -> Result<ChildBatchOutcome> {
        let raw = (self.sink)(&SinkRequest {
            tool: "delegate_task",
            args: Value::Array(tasks.to_vec()),
        })?;
        child_batch_from_raw(&raw)
    }
}

/// Parse the runner payload: `{"entries": [...], "subagent_ids": {"<task_index>": "<id>"},
/// "total_duration_seconds": <number>}`. A malformed payload is a typed error,
/// never a guessed result.
fn child_batch_from_raw(raw: &Value) -> Result<ChildBatchOutcome> {
    let object = raw.as_object().ok_or_else(|| {
        BackendError::Tool("delegate_task: runner returned a non-object payload".to_string())
    })?;
    let entries: Vec<Value> = object
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            BackendError::Tool("delegate_task: runner payload has no 'entries' array".to_string())
        })?
        .clone();
    for entry in &entries {
        if entry.get("task_index").and_then(Value::as_i64).is_none() {
            return Err(BackendError::Tool(
                "delegate_task: runner entry without an integer 'task_index'".to_string(),
            ));
        }
    }
    let mut subagent_ids = HashMap::new();
    if let Some(map) = object.get("subagent_ids").and_then(Value::as_object) {
        for (key, value) in map {
            if let Some(id) = value.as_str() {
                subagent_ids.insert(key.clone(), id.to_string());
            }
        }
    }
    let total_duration_seconds = object
        .get("total_duration_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok(ChildBatchOutcome {
        entries,
        subagent_ids,
        total_duration_seconds,
    })
}

// ── pure derivations ────────────────────────────────────────────────────────

/// Python `_normalize_role`: 'leaf' | 'orchestrator'; None/empty/unknown -> 'leaf'.
fn normalize_role(role: Option<&Value>) -> String {
    let normalized = role
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_else(|| "leaf".to_string());
    if normalized == "leaf" || normalized == "orchestrator" {
        normalized
    } else {
        "leaf".to_string()
    }
}

/// Python `_strip_model_hidden_task_fields`: drop trusted-config-only task
/// fields (`acp_command` / `acp_args`) from model-supplied tasks.
fn strip_model_hidden_task_fields(tasks: &Value) -> Value {
    const HIDDEN: [&str; 2] = ["acp_command", "acp_args"];
    let Some(items) = tasks.as_array() else {
        return tasks.clone();
    };
    let any_hidden = items.iter().any(|task| {
        task.as_object()
            .is_some_and(|object| HIDDEN.iter().any(|key| object.contains_key(*key)))
    });
    if !any_hidden {
        return tasks.clone();
    }
    Value::Array(
        items
            .iter()
            .map(|task| match task.as_object() {
                Some(object) => Value::Object(
                    object
                        .iter()
                        .filter(|(key, _)| !HIDDEN.contains(&key.as_str()))
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect(),
                ),
                None => task.clone(),
            })
            .collect(),
    )
}

/// Python `repr(str)` for the refusal messages (`{goal!r}`): single quotes,
/// switching to double quotes when the text holds a `'` and no `"`.
fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python `_PLACEHOLDER_GOAL_RE` on the whitespace-normalized goal:
/// `^(todo|task\s*\d+)$`, case-insensitive. ASCII digits only (Python's `\d`
/// also matches Unicode decimal digits — a documented micro-gap).
fn is_placeholder_goal(goal: &str) -> bool {
    let normalized = goal
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized == "todo" {
        return true;
    }
    let Some(rest) = normalized.strip_prefix("task") else {
        return false;
    };
    let digits = rest.trim_start();
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// Match `[A-Za-z][A-Za-z0-9]*(?:[ _-][A-Za-z0-9]+)+` and return the index of
/// the closing bracket. The separator class is disjoint from the alnum run, so
/// the greedy scan cannot backtrack past a group boundary.
fn match_marker_body(chars: &[char], close: char) -> Option<usize> {
    let mut index = 0usize;
    if !chars.first().is_some_and(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    index += 1;
    while chars.get(index).is_some_and(|c| c.is_ascii_alphanumeric()) {
        index += 1;
    }
    let mut groups = 0usize;
    loop {
        if !matches!(chars.get(index), Some(' ') | Some('_') | Some('-')) {
            break;
        }
        let mut cursor = index + 1;
        while chars.get(cursor).is_some_and(|c| c.is_ascii_alphanumeric()) {
            cursor += 1;
        }
        if cursor == index + 1 {
            break;
        }
        index = cursor;
        groups += 1;
    }
    if groups == 0 {
        return None;
    }
    if chars.get(index) == Some(&close) {
        Some(index)
    } else {
        None
    }
}

/// Python `_TEMPLATE_MARKER_RE` search: `<feature_name>` / `{file path}` /
/// `<FEATURE-NAME>` shapes — bare single-word brackets stay legitimate goals.
fn template_marker(goal: &str) -> Option<String> {
    let chars: Vec<char> = goal.chars().collect();
    for start in 0..chars.len() {
        let open = chars[start];
        if open != '<' && open != '{' {
            continue;
        }
        let close = if open == '<' { '>' } else { '}' };
        if let Some(end) = match_marker_body(&chars[start + 1..], close) {
            return Some(chars[start..=start + 1 + end].iter().collect());
        }
    }
    None
}

/// Python `_validate_batch_tasks`: the batch-only quality gate.
fn validate_batch_tasks(task_list: &[Value]) -> Option<String> {
    for (index, task) in task_list.iter().enumerate() {
        let goal = task
            .get("goal")
            .map(py_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if is_placeholder_goal(&goal) {
            return Some(format!(
                "Task {index} has a placeholder goal ({}). Replace it with a specific, self-contained description of what the subagent should accomplish.",
                py_repr(&goal)
            ));
        }
        if let Some(marker) = template_marker(&goal) {
            return Some(format!(
                "Task {index} goal contains an unexpanded template marker ({}). Substitute the real value before calling delegate_task — subagents cannot resolve placeholders.",
                py_repr(&marker)
            ));
        }
        if goal.chars().count() < MIN_BATCH_GOAL_LEN && task_list.len() >= 2 {
            return Some(format!(
                "Task {index} goal is too short ({}). Write a specific, self-contained goal of at least {MIN_BATCH_GOAL_LEN} characters so the subagent knows exactly what to do.",
                py_repr(&goal)
            ));
        }
    }
    None
}

/// Python `json.JSONDecodeError.msg` vocabulary for the malformed-`tasks`
/// error. serde_json's renderer differs ("expected value at line 1 column 1");
/// the position suffix is stripped and the common messages are mapped.
fn python_json_error_msg(error: &serde_json::Error) -> String {
    let full = error.to_string();
    let base = match full.find(" at line ") {
        Some(index) => full[..index].to_string(),
        None => full,
    };
    match base.as_str() {
        "expected value" | "expected ident" | "EOF while parsing a value" => {
            "Expecting value".to_string()
        }
        "key must be a string" => "Expecting property name enclosed in double quotes".to_string(),
        "expected `:`" => "Expecting ':' delimiter".to_string(),
        "expected `,` or `]`" | "expected `,` or `}`" => "Expecting ',' delimiter".to_string(),
        "trailing characters" => "Extra data".to_string(),
        other => other.to_string(),
    }
}

/// Python `_recover_tasks_from_json_string`: `(Some(list), None)` for a
/// JSON-array string, `(None, Some(error))` for a bad string, `(None, None)`
/// for anything that is not a string.
fn recover_tasks_from_json_string(tasks: &Value) -> (Option<Vec<Value>>, Option<String>) {
    let Some(raw) = tasks.as_str() else {
        return (None, None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (
            None,
            Some("Provide either 'goal' (single task) or 'tasks' (batch).".to_string()),
        );
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Array(items)) => (Some(items), None),
        Ok(parsed) => (
            None,
            Some(format!(
                "tasks must be a JSON array of task objects; parsed {} instead.",
                py_type_name(&parsed)
            )),
        ),
        Err(error) => (
            None,
            Some(format!(
                "tasks must be a JSON array of task objects; received a string that could not be parsed as JSON ({}).",
                python_json_error_msg(&error)
            )),
        ),
    }
}

/// Python `_normalize_task_list` — `(task_list, None)` from `tasks=[...]` or
/// the legacy single `goal`, else the refusal text. The batch quality gate
/// runs only on the `tasks` branch, mirroring Python's `isinstance(tasks, list)`.
struct NormalizedTasks {
    tasks: Vec<Value>,
}

fn normalize_task_list(
    goal: &Value,
    context: &Value,
    tasks: &Value,
    output_schema: &Value,
    top_role: &str,
    max_children: usize,
) -> std::result::Result<NormalizedTasks, String> {
    let (recovered, error) = recover_tasks_from_json_string(tasks);
    if let Some(error) = error {
        return Err(error);
    }
    // A string tasks value that parsed replaces it; a non-string non-array
    // value is no batch at all; an empty array means "no batch" (Python
    // clears it so a lone goal still wraps).
    let batch = match (&recovered, tasks.as_array()) {
        (Some(items), _) => Some(items.clone()),
        (None, Some(items)) => Some(items.clone()),
        (None, None) => None,
    }
    .filter(|items| !items.is_empty());

    if let Some(items) = &batch {
        if items.len() > max_children {
            return Err(format!(
                "Too many tasks: {n} provided, but max_concurrent_children is {max}. Either reduce the task count, split into multiple delegate_task calls, or increase delegation.max_concurrent_children in config.yaml.",
                n = items.len(),
                max = max_children
            ));
        }
        for (index, task) in items.iter().enumerate() {
            let Some(object) = task.as_object() else {
                return Err(format!(
                    "Task {index} must be an object, got {}.",
                    py_type_name(task)
                ));
            };
            let goal_text = object
                .get("goal")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if goal_text.is_empty() {
                return Err(format!("Task {index} is missing a 'goal'."));
            }
        }
        if let Some(error) = validate_batch_tasks(items) {
            return Err(error);
        }
        return Ok(NormalizedTasks {
            tasks: items.clone(),
        });
    }

    let Some(goal_text) = goal.as_str().filter(|text| !text.trim().is_empty()) else {
        return Err(
            "No tasks provided. Pass tasks=[{goal: '...', context: '...'}, ...] — one entry per subagent (a single task is a one-entry array)."
                .to_string(),
        );
    };
    let mut wrapped = Map::new();
    wrapped.insert("goal".to_string(), Value::String(goal_text.to_string()));
    wrapped.insert("context".to_string(), context.clone());
    wrapped.insert("role".to_string(), Value::String(top_role.to_string()));
    if !output_schema.is_null() {
        wrapped.insert("output_schema".to_string(), output_schema.clone());
    }
    Ok(NormalizedTasks {
        tasks: vec![Value::Object(wrapped)],
    })
}

/// Python `coerce_output_schema` for the reachable error paths; dict payloads
/// pass through (jsonschema meta-validation is not ported — its message text is
/// interpreter-dependent and lives in python_only_refusals).
fn coerce_output_schema(raw: &Value) -> std::result::Result<Option<Value>, String> {
    if raw.is_null() {
        return Ok(None);
    }
    if let Some(text) = raw.as_str() {
        let parsed: Value = serde_json::from_str(text).map_err(|_| {
            "output_schema must be a JSON Schema object, got a non-JSON string.".to_string()
        })?;
        if !parsed.is_object() {
            return Err("output_schema must be a JSON Schema object.".to_string());
        }
        return Ok(Some(parsed));
    }
    match raw {
        Value::Object(object) => Ok(Some(Value::Object(object.clone()))),
        other => Err(format!(
            "output_schema must be a JSON Schema object, got {}.",
            py_type_name(other)
        )),
    }
}

/// Python `_coerce_task_schemas` validation pass: a malformed per-task (or
/// single-task top-level) schema fails the whole call before any child spawns.
fn validate_task_schemas(
    task_list: &[Value],
    top_schema: Option<&Value>,
) -> std::result::Result<(), String> {
    for (index, task) in task_list.iter().enumerate() {
        let mut raw = task.get("output_schema").filter(|value| !value.is_null());
        if raw.is_none() && task_list.len() == 1 {
            raw = top_schema;
        }
        coerce_output_schema(raw.unwrap_or(&Value::Null))
            .map_err(|error| format!("Task {index} output_schema invalid: {error}"))?;
    }
    Ok(())
}

/// Python `_normalize_task_images`: `(cleaned, None)` for a task's optional
/// `images`, else the refusal. A bare string wraps into a one-entry list.
fn normalize_task_images(
    task: &Value,
    index: usize,
) -> std::result::Result<Option<Vec<String>>, String> {
    let Some(raw) = task.get("images").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let items: Vec<Value> = if let Some(text) = raw.as_str() {
        vec![Value::String(text.to_string())]
    } else if let Some(list) = raw.as_array() {
        list.clone()
    } else {
        return Err(format!(
            "Task {index} 'images' must be an array of local file paths or http(s) URLs."
        ));
    };
    let mut cleaned = Vec::with_capacity(items.len());
    for item in &items {
        let Some(text) = item.as_str() else {
            return Err(format!(
                "Task {index} 'images' entries must be non-empty strings (local file paths or http(s) URLs)."
            ));
        };
        if text.trim().is_empty() {
            return Err(format!(
                "Task {index} 'images' entries must be non-empty strings (local file paths or http(s) URLs)."
            ));
        }
        cleaned.push(text.trim().to_string());
    }
    if cleaned.len() > MAX_TASK_IMAGES {
        return Err(format!(
            "Task {index} has {n} images; the per-task limit is {MAX_TASK_IMAGES}. Trim to the images the child actually needs to see.",
            n = cleaned.len()
        ));
    }
    Ok((!cleaned.is_empty()).then_some(cleaned))
}

/// Python `_coerce_task_images`: a malformed list fails the whole call; the
/// legacy top-level `images` applies to a single task only.
fn validate_task_images(
    task_list: &[Value],
    top_images: Option<&Value>,
) -> std::result::Result<(), String> {
    for (index, task) in task_list.iter().enumerate() {
        let mut effective = task.clone();
        if task.get("images").is_none_or(Value::is_null) && task_list.len() == 1 {
            if let Some(top) = top_images {
                if let Some(object) = effective.as_object_mut() {
                    object.insert("images".to_string(), top.clone());
                }
            }
        }
        normalize_task_images(&effective, index)?;
    }
    Ok(())
}

/// Python `tools.process_registry_notifications._process_accounting_lines`:
/// runtime truth about a child's background processes, as prose the parent
/// cannot miss inside the JSON.
fn process_accounting_lines(entry: &Value) -> Vec<String> {
    // Python `.get(key)` renders a missing key as "None" inside the f-string,
    // while `.get(key, default)` renders it as the default; a null value and a
    // missing key are treated alike here (the recorded process records always
    // carry strings/numbers).
    fn field(map: Option<&Map<String, Value>>, key: &str, fallback: &str) -> String {
        match map.and_then(|map| map.get(key)) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number.to_string(),
            Some(Value::Bool(flag)) => flag.to_string(),
            Some(Value::Null) | None => fallback.to_string(),
            Some(other) => py_json_dumps_utf8(other),
        }
    }

    let mut lines = Vec::new();
    if let Some(handoffs) = entry.get("handed_off_processes").and_then(Value::as_array) {
        for handoff in handoffs {
            let map = handoff.as_object();
            let command = field(map, "command", "");
            let truncated: String = command.chars().take(120).collect();
            lines.push(format!(
                "Handed off to you: {sid} ({truncated}) — {note}. You own it now; its completion notice will arrive here.",
                sid = field(map, "session_id", "None"),
                note = field(map, "note", "")
            ));
        }
    }
    if let Some(orphans) = entry.get("orphaned_processes").and_then(Value::as_array) {
        if !orphans.is_empty() {
            let details = orphans
                .iter()
                .map(|orphan| {
                    let map = orphan.as_object();
                    let command = field(map, "command", "");
                    let truncated: String = command.chars().take(100).collect();
                    format!(
                        "{sid} `{truncated}` ({runtime}s)",
                        sid = field(map, "session_id", "None"),
                        runtime = field(map, "runtime_seconds", "None")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            lines.push(format!(
                "Child left {n} background process(es) running that were TERMINATED with it (subagent \
                 process notices never reach you): {details}. Re-launch in this session anything you \
                 still need.",
                n = orphans.len()
            ));
        }
    }
    if let Some(unread) = entry.get("unread_completions").and_then(Value::as_array) {
        for item in unread {
            let map = item.as_object();
            let command = field(map, "command", "");
            let truncated: String = command.chars().take(100).collect();
            lines.push(format!(
                "Child's process {sid} `{truncated}` finished (exit code {code}) but the child never read \
                 its result; output tail:\n{tail}",
                sid = field(map, "session_id", "None"),
                code = field(map, "exit_code", "None"),
                tail = field(map, "output_tail", "")
            ));
        }
    }
    lines
}

/// Python `round(value, 2)` for the runner-supplied elapsed time; a tie at the
/// second decimal cannot arise for the recorded values.
fn py_round2(value: f64) -> Value {
    let rounded = (value * 100.0).round() / 100.0;
    serde_json::Number::from_f64(rounded)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

// ── the handler ─────────────────────────────────────────────────────────────

/// Python `_handle_control_action` against an empty live registry — the native
/// backend can never have running children, so `list` answers empty and
/// steer/stop refuse by id. `action` is already normalized.
fn control_action(action: &str, args: &Value) -> String {
    if action == "list" {
        return py_json_dumps_utf8(&json!({
            "action": "list",
            "count": 0,
            "subagents": [],
            "note": "No live subagents right now. Children that already finished have delivered (or will deliver) their results as normal completion messages — there is nothing to steer or stop.",
        }));
    }
    let sid = args
        .get("subagent_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if sid.is_empty() {
        return crate::dispatch::tool_error(
            &format!(
                "action='{action}' requires subagent_id (from the spawn dispatch response or action='list')."
            ),
            &[],
        );
    }
    crate::dispatch::tool_error(
        &format!(
            "No live subagent '{sid}' in this conversation's spawn tree. It may have already finished \
             (its result arrives as a normal completion message). Use action='list' to see live children."
        ),
        &[],
    )
}

/// Python `continue_subagent` on the native state: no finished child is ever
/// retained here, so a well-formed continue is always the NOT_FOUND refusal.
fn continue_subagent_refusal(args: &Value) -> Result<String> {
    let sid = args
        .get("subagent_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let message = args
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if sid.is_empty() || message.is_empty() {
        return Ok(crate::dispatch::tool_error(
            "action='continue' requires subagent_id (a finished child of yours) and a non-empty 'message' (its next instruction).",
            &[],
        ));
    }
    Ok(crate::dispatch::tool_error(
        &format!(
            "No finished subagent '{sid}' in this conversation's spawn tree can be continued (unknown \
             id, not yours, or no longer retained). Spawn a new task instead."
        ),
        &[],
    ))
}

/// Python `_execute_and_aggregate` for the shape the native backend reaches:
/// children joined synchronously (no async completion queue, hence the
/// fallback note), no live transcripts and no delegation id. `subagent_id` is
/// stamped onto each entry from the runner's per-task id (appended last, like
/// Python's dict mutation), and process accounting lines promote to
/// `process_notes` when any child left background processes behind.
fn aggregate_spawn_result(outcome: ChildBatchOutcome) -> String {
    // `_fire_subagent_stop_hooks` pops the model-hidden intermediates before
    // the result is serialized; the cost they carry folds into the parent
    // session's ledger, which the native backend does not keep.
    const MODEL_HIDDEN_ENTRY_KEYS: [&str; 2] = ["_child_role", "_child_cost_usd"];
    let mut entries = outcome.entries;
    entries.sort_by_key(|entry| entry.get("task_index").and_then(Value::as_i64).unwrap_or(0));
    for entry in &mut entries {
        if let Some(object) = entry.as_object_mut() {
            // Rebuild rather than `Map::remove`: that is a swap-remove and
            // would reorder the surviving keys away from Python's.
            let pruned: Map<String, Value> = object
                .iter()
                .filter(|(key, _)| !MODEL_HIDDEN_ENTRY_KEYS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            *object = pruned;
        }
        let index = entry
            .get("task_index")
            .and_then(Value::as_i64)
            .unwrap_or(-1)
            .to_string();
        let Some(sid) = outcome.subagent_ids.get(&index) else {
            continue;
        };
        if sid.is_empty() {
            continue;
        }
        if let Some(object) = entry.as_object_mut() {
            object.insert("subagent_id".to_string(), Value::String(sid.clone()));
        }
    }
    let process_notes: Vec<Value> = entries
        .iter()
        .flat_map(|entry| {
            process_accounting_lines(entry)
                .into_iter()
                .map(Value::String)
        })
        .collect();
    let mut combined = Map::new();
    combined.insert("results".to_string(), Value::Array(entries));
    combined.insert(
        "total_duration_seconds".to_string(),
        py_round2(outcome.total_duration_seconds),
    );
    if !process_notes.is_empty() {
        combined.insert("process_notes".to_string(), Value::Array(process_notes));
    }
    combined.insert(
        "note".to_string(),
        Value::String(SYNC_FALLBACK_NOTE_NO_ASYNC.to_string()),
    );
    py_json_dumps_utf8(&Value::Object(combined))
}

/// Native `delegate_task` handler — returns the exact bytes of Python's tool
/// result for every state the native backend can reach.
fn delegate_task_impl(args: &Value, runner: &dyn ChildRunner) -> Result<String> {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    let normalized_action = action.trim().to_lowercase();
    if normalized_action == "continue" {
        return continue_subagent_refusal(args);
    }
    if matches!(normalized_action.as_str(), "list" | "steer" | "stop") {
        return Ok(control_action(&normalized_action, args));
    }
    if !normalized_action.is_empty() && normalized_action != "spawn" {
        return Ok(crate::dispatch::tool_error(
            &format!(
                "Unknown action '{action}'. Use spawn (default), list, steer, stop, or continue."
            ),
            &[],
        ));
    }

    // Spawn path. Python's pre-runner guards (hosted-feature refusal, operator
    // pause, spawn-depth limit, one-shot budget) are unreachable here — see the
    // batch-G header for the gap register. The registry lambda strips the
    // trusted-config-only task fields before the handler sees them.
    let top_role = normalize_role(args.get("role"));
    let top_schema = args.get("output_schema").filter(|value| !value.is_null());
    let top_images = args.get("images").filter(|value| !value.is_null());
    let stripped_tasks = strip_model_hidden_task_fields(args.get("tasks").unwrap_or(&Value::Null));
    let tasks = match normalize_task_list(
        args.get("goal").unwrap_or(&Value::Null),
        args.get("context").unwrap_or(&Value::Null),
        &stripped_tasks,
        args.get("output_schema").unwrap_or(&Value::Null),
        &top_role,
        DEFAULT_MAX_CONCURRENT_CHILDREN,
    ) {
        Ok(tasks) => tasks,
        Err(error) => return Ok(crate::dispatch::tool_error(&error, &[])),
    };
    if let Err(error) = validate_task_schemas(&tasks.tasks, top_schema) {
        return Ok(crate::dispatch::tool_error(&error, &[]));
    }
    if let Err(error) = validate_task_images(&tasks.tasks, top_images) {
        return Ok(crate::dispatch::tool_error(&error, &[]));
    }
    let outcome = runner.run(&tasks.tasks)?;
    Ok(aggregate_spawn_result(outcome))
}

struct DelegateTask {
    runner: Arc<dyn ChildRunner>,
}
impl Tool for DelegateTask {
    fn name(&self) -> &'static str {
        "delegate_task"
    }
    fn description(&self) -> &'static str {
        DELEGATE_TASK_DESCRIPTION
    }
    fn parameters(&self) -> Value {
        delegate_task_parameters()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        delegate_task_impl(args, self.runner.as_ref())
    }
}

pub struct Registry {
    tools: Vec<Box<dyn Tool>>,
    ctx: ToolContext,
}

impl Registry {
    /// Build the registry with all built-in tools (self-registering here).
    /// No executor and no child runner are configured: terminal/process_manage
    /// and delegate_task spawn calls fail with typed errors until a caller
    /// injects them via `builtin_with_sink`.
    pub fn builtin(ctx: ToolContext) -> Self {
        Self::build(ctx, Arc::new(no_executor), Arc::new(NoChildRunner))
    }

    /// Registry with a deterministic command/process sink injected. Used by
    /// parity tests; a real local runner can be supplied by a later slice. The
    /// same sink also backs delegate_task's `ChildRunner` seam.
    pub fn builtin_with_sink(ctx: ToolContext, sink: CommandSink) -> Self {
        Self::build(ctx, sink.clone(), Arc::new(SinkChildRunner { sink }))
    }

    fn build(ctx: ToolContext, sink: CommandSink, runner: Arc<dyn ChildRunner>) -> Self {
        let todos = Arc::new(Mutex::new(TodoState::default()));
        Self {
            tools: vec![
                Box::new(CurrentTime),
                Box::new(Echo),
                Box::new(ReadFile),
                Box::new(WriteFile),
                Box::new(Patch),
                Box::new(SearchFiles),
                Box::new(Terminal { sink: sink.clone() }),
                Box::new(ProcessManage { sink: sink.clone() }),
                Box::new(WebSearch { sink: sink.clone() }),
                Box::new(WebExtract { sink: sink.clone() }),
                Box::new(ExecuteCode { sink: sink.clone() }),
                Box::new(SessionSearch { sink: sink.clone() }),
                Box::new(HermesHome),
                Box::new(Memory),
                Box::new(Clarify { sink: sink.clone() }),
                Box::new(TodoList { store: todos }),
                Box::new(DelegateTask { runner }),
            ],
            ctx,
        }
    }

    pub fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name()).collect()
    }

    /// OpenAI tool definitions for the request.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|t| ToolSpec::new(t.name(), t.description(), t.parameters()))
            .collect()
    }

    /// Dispatch one tool call. Invalid JSON becomes a typed error rather than
    /// a panic; output is always bounded before entering model context.
    pub fn call(&self, name: &str, arguments: &str) -> Result<String> {
        let canonical = crate::dispatch::resolve_alias(name);
        let args: Value = serde_json::from_str(arguments)
            .map_err(|e| BackendError::Tool(format!("{canonical}: invalid arguments JSON: {e}")))?;
        let tool = self
            .tools
            .iter()
            .find(|t| t.name() == canonical)
            .ok_or_else(|| BackendError::Tool(format!("unknown tool: {canonical}")))?;
        let args = crate::dispatch::coerce_args(&args, &tool.parameters());
        let output = tool.execute(&args, &self.ctx)?;
        Ok(output.chars().take(MAX_TOOL_OUTPUT_CHARS).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        Registry::builtin(ToolContext {
            allowed_root: std::env::current_dir().expect("cwd is available"),
            home: PathBuf::from("/tmp/hermes"),
            read_max_chars: 100_000,
        })
    }

    #[test]
    fn builtin_tools_register() {
        let r = registry();
        assert!(r.names().contains(&"echo"));
        assert_eq!(r.specs().len(), r.names().len());
    }

    #[test]
    fn echo_dispatch() {
        let r = registry();
        assert_eq!(
            r.call("echo", r#"{"message":"hi"}"#).expect("echo works"),
            "hi"
        );
    }

    #[test]
    fn invalid_json_is_an_error_not_a_panic() {
        let r = registry();
        assert!(r.call("echo", "not json").is_err());
        assert!(r.call("missing_tool", "{}").is_err());
    }

    #[test]
    fn read_file_rejects_escape() {
        let r = registry();
        assert!(
            r.call("read_file", r#"{"path":"../../etc/passwd"}"#)
                .is_err()
        );
    }
}
