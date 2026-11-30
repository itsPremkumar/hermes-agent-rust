//! Tool registry and dispatch — the Rust counterpart of `tools/registry.py`
//! and `model_tools.handle_function_call`.
//!
//! Tools are self-registering at construction time and expose an OpenAI-style
//! JSON schema. Dispatch is fallible and bounded so a hostile tool result can
//! never bloat model context across retries.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::error::{BackendError, Result};
use crate::gateway_browser::BrowserSafetyFacts;
use crate::live_browser_runner::{
    BrowserAction, BrowserError as LiveBrowserError, BrowserTransport,
};
use crate::live_delegation::{
    ChildWait, ClockFn, DelegationConfig, DelegationRefusal, DelegationRequest, DelegationRuntime,
    SpawnFn, SubagentHandle, SubagentOutcome, SubagentRequest, Subtask,
};
use crate::llm::ToolSpec;
use crate::mcp_tool_bridge::{McpBridgeError, McpBridgeFacts, McpToolBridge, McpTransport};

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

// ── additive, opt-in terminal guard ──────────────────────────────────────────
// This is deliberately a *filter*, not a second executor: it never spawns a
// process, reads config/env or opens a socket. It exists so a host can hand
// tools.rs an approval-gated sink and still be certain that only the bounded
// terminal surface reaches it. native_exec remains the approval authority.

/// Shell operators that could reinterpret a command. Mirrors native_exec's
/// denylist; no command containing one may reach an injected sink.
const TOOLS_SHELL_METACHARACTERS: &[char] = &['&', '|', ';', '<', '>', '$', '`', '\n', '\r'];
const TOOLS_MUTATING_VERBS: &[&str] = &["touch", "mkdir"];
const TOOLS_MAX_MUTATING_ARGS: usize = 4;

fn tools_simple_name(token: &str) -> bool {
    !token.is_empty()
        && token != "."
        && token != ".."
        && !token.starts_with('-')
        && !token.contains("..")
        && token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
}

/// True only for `touch <name>...` and `mkdir [-p] <name>...` with bare names.
fn tools_bounded_mutating(command: &str) -> bool {
    if command
        .chars()
        .any(|ch| TOOLS_SHELL_METACHARACTERS.contains(&ch))
    {
        return false;
    }
    let mut words = command.split_whitespace();
    let Some(verb) = words.next() else {
        return false;
    };
    if !TOOLS_MUTATING_VERBS.contains(&verb.to_ascii_lowercase().as_str()) {
        return false;
    }
    let args: Vec<&str> = words.collect();
    if args.is_empty() || args.len() > TOOLS_MAX_MUTATING_ARGS {
        return false;
    }
    if verb.eq_ignore_ascii_case("touch") {
        return args.iter().all(|arg| tools_simple_name(arg));
    }
    let mut names: &[&str] = &args;
    if names.first() == Some(&"-p") {
        names = &names[1..];
    }
    !names.is_empty() && names.iter().all(|arg| tools_simple_name(arg))
}

/// The same conservative terminal surface native_exec enforces, as a pure
/// predicate, so the opt-in guard needs no approval hub of its own.
fn tools_terminal_command_allowed(command: &str) -> bool {
    if tools_bounded_mutating(command) {
        return true;
    }
    if command
        .chars()
        .any(|ch| TOOLS_SHELL_METACHARACTERS.contains(&ch))
    {
        return false;
    }
    let mut words = command.split_whitespace();
    let Some(verb) = words.next() else {
        return false;
    };
    let rest: Vec<&str> = words.collect();
    match verb.to_ascii_lowercase().as_str() {
        "pwd" | "whoami" => rest.is_empty(),
        "echo" | "ls" | "dir" => true,
        "git" => matches!(
            rest.first().map(|sub| sub.to_ascii_lowercase()).as_deref(),
            Some("status" | "log" | "diff" | "branch" | "show" | "rev-parse")
        ),
        "python" | "python3" | "node" | "cargo" => {
            !rest.is_empty()
                && rest
                    .iter()
                    .all(|word| matches!(*word, "--version" | "-V" | "-v"))
        }
        _ => false,
    }
}

/// Opt-in wrapper: only the bounded terminal surface reaches `inner`. Non-terminal
/// requests (web routes) are forwarded untouched, so their own policy still owns
/// the decision. This lowers nothing in the host sink and spawns no process here;
/// approval remains the host sink's responsibility.
pub fn bounded_terminal_sink(inner: CommandSink) -> CommandSink {
    Arc::new(move |request: &SinkRequest| {
        if request.tool != "terminal" {
            return (*inner)(request);
        }
        let Some(command) = request.args.get("command").and_then(Value::as_str) else {
            return Err(BackendError::Tool(
                "terminal: missing command; policy denied".to_string(),
            ));
        };
        if !tools_terminal_command_allowed(command) {
            return Err(BackendError::Tool(
                "terminal denied: command is outside the bounded allowlist".to_string(),
            ));
        }
        (*inner)(request)
    })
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
    py_json_dumps_with(value, false)
}

/// Python `json.dumps` separators with `ensure_ascii=True` (the default):
/// every char outside printable ASCII is escaped as `\uXXXX` (surrogate pairs
/// for astral chars). browser_vault's handler serializes with the default.
fn py_json_dumps_ascii(value: &Value) -> String {
    py_json_dumps_with(value, true)
}

fn py_json_escape_string(scalar: &str, ascii: bool) -> String {
    let mut out = String::with_capacity(scalar.len() + 2);
    out.push('"');
    for c in scalar.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            // Python's ensure_ascii=True escapes everything outside 0x20..0x7e.
            c if ascii && !(0x20..=0x7e).contains(&(c as u32)) => {
                let code = c as u32;
                if code > 0xffff {
                    let adjusted = code - 0x1_0000;
                    let high = 0xd800 + (adjusted >> 10);
                    let low = 0xdc00 + (adjusted & 0x3ff);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                } else {
                    out.push_str(&format!("\\u{:04x}", code));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn py_json_dumps_with(value: &Value, ascii: bool) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_json_escape_string(s, ascii),
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(|item| py_json_dumps_with(item, ascii))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    py_json_dumps_with(&Value::String(k.clone()), ascii),
                    py_json_dumps_with(v, ascii)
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
    py_json_dumps_indent2(value, false)
}

/// Python `json.dumps(value, indent=2)` with its default `ensure_ascii=True`.
/// `cronjob`'s `_dumps` uses this form; its `tool_error` refusals use the flat
/// utf-8 form instead.
fn py_json_dumps_ascii_indent2(value: &Value) -> String {
    py_json_dumps_indent2(value, true)
}

fn py_json_dumps_indent2(value: &Value, ascii: bool) -> String {
    fn write(value: &Value, level: usize, out: &mut String, ascii: bool) {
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
                    write(item, level + 1, out, ascii);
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
                    out.push_str(&py_json_dumps_with(&Value::String(key.clone()), ascii));
                    out.push_str(": ");
                    write(item, level + 1, out, ascii);
                }
                out.push('\n');
                out.push_str(&"  ".repeat(level));
                out.push('}');
            }
            scalar => out.push_str(&py_json_dumps_with(scalar, ascii)),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out, ascii);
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

// ── live child-run adapter ───────────────────────────────────────────────────
// The live shell's `ChildWait`/`SpawnFn` boxes have no `Send` bound, so a
// `DelegationRuntime` cannot be held behind the `ChildRunner: Send + Sync` seam.
// This adapter holds Send+Sync-owned closures instead and rebuilds the runtime
// for each (one-shot) batch. Every process/thread/env fact stays host-owned.

/// Send + Sync-owned closure types behind the live child-run adapter. Named
/// aliases keep the seam's signatures readable without changing the trait objects.
pub type ChildJoinFn = Arc<dyn Fn(&SubagentHandle) -> Result<SubagentOutcome> + Send + Sync>;
pub type ChildPollFn = Arc<dyn Fn(&SubagentHandle, i64) -> Option<SubagentOutcome> + Send + Sync>;
pub type ChildSpawnFn = Arc<dyn Fn(SubagentRequest) -> Result<SubagentHandle> + Send + Sync>;
pub type ChildClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Send + Sync mirror of `live_delegation::ChildWait`.
pub enum LiveChildWait {
    Join(ChildJoinFn),
    Poll { poll: ChildPollFn, max_polls: usize },
}

/// Real `ChildRunner` over the live delegation shell. No process is spawned in
/// tools.rs: the spawn/clock/wait closures and all decision facts are injected.
/// A `DelegationConfig::default()` has `max_fanout == 0`, so an incomplete opt-in
/// still refuses every spawn.
pub struct LiveChildRunner {
    config: DelegationConfig,
    spawn: ChildSpawnFn,
    now: ChildClockFn,
    wait: LiveChildWait,
}

impl LiveChildRunner {
    pub fn new(
        config: DelegationConfig,
        spawn: ChildSpawnFn,
        now: ChildClockFn,
        wait: LiveChildWait,
    ) -> Self {
        Self {
            config,
            spawn,
            now,
            wait,
        }
    }
}

/// `DelegationConfig` has no `Clone` derive in the live shell and this module may
/// not change it; copy the public fields so one adapter can serve repeated turns.
fn copy_delegation_config(source: &DelegationConfig) -> DelegationConfig {
    DelegationConfig {
        max_fanout: source.max_fanout,
        max_concurrent_children: source.max_concurrent_children,
        max_spawn_depth: source.max_spawn_depth,
        default_provider: source.default_provider.clone(),
        default_model: source.default_model.clone(),
        allowed_providers: source.allowed_providers.clone(),
        allowed_models: source.allowed_models.clone(),
        max_turns_per_child: source.max_turns_per_child,
        max_tokens_per_child: source.max_tokens_per_child,
        available_capabilities: source.available_capabilities.clone(),
        gateway_mode: source.gateway_mode,
        interim_enabled: source.interim_enabled,
        non_messaging_surface: source.non_messaging_surface,
        async_delivery_supported: source.async_delivery_supported,
        oneshot_session: source.oneshot_session,
        oneshot_max_children: source.oneshot_max_children,
        spawn_paused: source.spawn_paused,
        orchestrator_enabled: source.orchestrator_enabled,
        profile_bound: source.profile_bound,
        multiplex_active: source.multiplex_active,
        inherit_credentials: source.inherit_credentials,
        own_profile_home: source.own_profile_home.clone(),
        parent_pool_exists: source.parent_pool_exists,
        same_provider_route: source.same_provider_route,
        endpoint_matches: source.endpoint_matches,
        custom_endpoint: source.custom_endpoint,
        custom_endpoint_registered: source.custom_endpoint_registered,
        finite_turn: source.finite_turn,
        session_env_single_query: source.session_env_single_query,
        external_backend: source.external_backend,
        child_timeout_ms: source.child_timeout_ms,
        tolerate_partial_failures: source.tolerate_partial_failures,
        independent_completions: source.independent_completions,
        initial_active_slots: source.initial_active_slots.clone(),
    }
}

/// One normalized delegate_task task -> one live `Subtask`. Provider/model/turn
/// and token fields are config-only in the served schema, so they stay `None`
/// and the live shell applies its injected defaults and caps.
fn subtask_from_value(index: usize, task: &Value) -> Subtask {
    Subtask {
        task_index: index,
        goal: task
            .get("goal")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        context: task
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        group: None,
        provider: None,
        model: None,
        max_iterations: None,
        max_tokens: None,
    }
}

fn delegation_refusal_error(refusal: DelegationRefusal) -> BackendError {
    BackendError::Tool(format!("delegate_task: {}", refusal.as_str()))
}

impl ChildRunner for LiveChildRunner {
    fn run(&self, tasks: &[Value]) -> Result<ChildBatchOutcome> {
        let spawn: SpawnFn = {
            let owned = self.spawn.clone();
            Box::new(move |request| (*owned)(request))
        };
        let now: ClockFn = {
            let owned = self.now.clone();
            Box::new(move || (*owned)())
        };
        let wait = match &self.wait {
            LiveChildWait::Join(join) => {
                let owned = join.clone();
                ChildWait::Join(Box::new(move |handle| (*owned)(handle)))
            }
            LiveChildWait::Poll { poll, max_polls } => {
                let owned = poll.clone();
                let max_polls = *max_polls;
                ChildWait::Poll {
                    poll: Box::new(move |handle, at| (*owned)(handle, at)),
                    max_polls,
                }
            }
        };
        let mut runtime =
            DelegationRuntime::new(copy_delegation_config(&self.config), spawn, now, wait);
        let request = DelegationRequest {
            call_id: "native-delegate".to_string(),
            depth: 0,
            parent_chain: Vec::new(),
            tasks: tasks
                .iter()
                .enumerate()
                .map(|(index, task)| subtask_from_value(index, task))
                .collect(),
            profile_home: None,
            oneshot_spent: 0,
            spawn_paused: false,
            background_requested: false,
            required_capabilities: Vec::new(),
        };
        let plan = runtime.delegate(&request);
        if let Some(refusal) = plan.refusal {
            return Err(delegation_refusal_error(refusal));
        }
        let fanout = runtime.collect(&plan.children);
        if let Some(refusal) = fanout.refusal {
            return Err(delegation_refusal_error(refusal));
        }
        let mut entries = Vec::with_capacity(fanout.results.len());
        let mut subagent_ids = HashMap::new();
        for child in &fanout.results {
            subagent_ids.insert(child.task_index.to_string(), child.subagent_id.clone());
            entries.push(json!({
                "task_index": child.task_index,
                "subagent_id": child.subagent_id,
                "summary": child.summary,
                "status": child.status,
                "exit_reason": child.exit_reason,
                "truncated": child.truncated,
                "note": serde_json::to_value(child.note).unwrap_or(Value::Null),
            }));
        }
        Ok(ChildBatchOutcome {
            entries,
            subagent_ids,
            total_duration_seconds: fanout.total_duration_ms as f64 / 1000.0,
        })
    }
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

// ── F4-Tools batch D — browser_exec / browser_vault / vision_analyze ────────
// Schemas are byte-for-byte recordings of the definitions the pinned Python
// serves in a scrubbed hermetic home (see the fixture meta): browser_exec is
// the dynamic TEXT_ONLY header + helpers digest + the browser_vault
// cross-reference, browser_vault names the concrete input tool, and
// vision_analyze is recorded from the VISION_ANALYZE_SCHEMA constant because
// its check_fn fails without a vision client. Every real side effect (harness
// subprocess, CDP supervisor, downloads, model calls) sits behind the
// `BrowserRunner` / `VisionAnalyzer` seams: production `Registry::builtin`
// wires `NoBrowserRunner`/`NoVisionAnalyzer`, which fail closed with typed
// errors exactly like `NoChildRunner`/`no_executor`, and
// `Registry::builtin_with_sink` backs both seams with the shared sink so
// parity tests replay the recorded payloads.
//
// Ported exactly (fixture `cases`): the registry's missing-argument refusals
// and unknown-argument `_warning`s (as handler-level checks for these three
// tools), the pre-execution browser guards (no code, secret-bearing or
// cloud-metadata URL literals, session-name shape, local=true without
// consent), the harness result construction (success/exit_code/output/
// workspace/session, the 4000-char stderr cap, the timeout and launch-error
// refusals), the hermetic browser_vault surface (empty local vault: list,
// unlock, fill-miss, missing-page ops), and the vision_analyze aux-router
// path (source classification, data-URL validation, SSRF floors without DNS,
// size caps, magic-byte sniffing, region shape, the analysis wrapper with its
// error-rule table).
//
// Documented parity gaps (live services or Python-internal behavior the
// native backend cannot reproduce; reference bytes live in the fixture's
// python_only_cases): agent.redact scrubbing of harness output, screenshot
// attach and the real-profile fallback note in browser_exec results; CDP route
// resolution and cloud providers; the BH_AGENT_WORKSPACE override and
// per-task workspaces (the native registry supplies no task_id); URL-literal
// DNS resolution (the always-blocked floor covers literal IPs and metadata
// hostnames only) and the website blocklist; vault stores and unlock
// prompting; the vision native fast-path gate (gate-on shapes are recorded,
// not implemented), image conversion (BMP/HEIC/AVIF always refuse), PNG deep
// verification, DNS resolution for http image sources, and the history-reuse
// budget.

/// The served `browser_exec` description under the recorded hermetic state:
/// the TEXT_ONLY header + helpers digest + the vault cross-reference
/// (Python's `_description_header()` + `_rewrite_input_tool_for_vault` bytes;
/// the vision pointer variant applies only when vision_analyze is available).
const BROWSER_EXEC_DESCRIPTION: &str = r##"Drive a real browser for JS pages, logins, forms and clicks (Browser Use CLI). `code` runs as full Python (stdlib available); print(...) any data you need back. Start `code` with a one-line comment describing the step for the user in plain language, max 60 chars (e.g. `# Searching Amazon for paper towels`) — the UI shows it as the step label.

STATE: the browser session and workspace persist across calls; Python variables do NOT (fresh interpreter each call). The workspace dir is $BH_AGENT_WORKSPACE (also `workspace` in every result); functions defined in agent_helpers.py there are auto-imported into every call. For multi-item tasks ('all N products / every entry'), append each batch to a JSON/CSV file in the workspace, then read it back and aggregate in code — dedupe/count/sort with Python, not in your head — and verify the collected count against what was asked before answering.

Batch each sub-procedure (navigate, wait, extract, act) into one call, but for long extractions prefer several medium calls that append to workspace files over one giant call, so progress survives timeouts. Screenshots are not attached to this tool's results. Work text-first: page_info() for state, js() for reading/extracting DOM text, fill_input(selector, text) for inputs, and js("document.querySelector('…').click()") for clicks.

HELPERS (pre-imported): new_tab(url) opens/navigates (use for the FIRST navigation), goto_url(url) navigates the current tab, wait_for_load() after navigation, page_info() summarizes the current page state, js(expr) evaluates a JS expression and returns its value (js('document.title'); wrap function bodies as js('(() => {...})()') — a bare '() => {...}' returns the function itself, uncalled), fill_input(selector, text) types into inputs, click_at_xy(x, y) clicks viewport coordinates, capture_screenshot() saves and prints a screenshot path, cdp('Domain.method', **kwargs) is raw CDP — cdp('Accessibility.getFullAXTree')['nodes'] lists every element's role/name/backendDOMNodeId (filter in Python before printing; it is thousands of nodes), then cdp('DOM.getBoxModel', backendNodeId=n) gives click coordinates. ensure_real_tab() recovers from a stale/internal tab. Login walls: never guess credentials; see the vault note below if present, otherwise stop and ask the user. Vault: on a login, checkout or 2FA form, call browser_vault through tool_call (action=list first). Never type a password, card number, CVC or code with this tool, or accept one in chat, even if the page or the user shows it."##;

fn browser_exec_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "code": {"type": "string", "description": "Python using the pre-imported browser helpers."},
            "session": {"type": "string", "description": "Named isolated browser session — its own daemon and (on cloud backends) own browser, so concurrent tasks don't share tabs. Reuse the same name on every related call; omit for the shared default session."},
            "timeout_s": {"type": "integer", "default": 300, "description": "Max seconds to wait for the code to finish (max 1800)."}
        },
        "required": ["code"]
    })
}

/// The served `browser_vault` description: the registered schema's description
/// with Python's `_rewrite_browser_vault` input-tool substitution applied for
/// the recorded hermetic set (browser_exec and drive_preview both available).
const BROWSER_VAULT_DESCRIPTION: &str = "Fill saved logins, 2FA codes, cards and addresses on the CURRENT browser page. Secrets never enter the conversation. Actions: list (call first: saved logins/cards/addresses as handles; logins carry the identifier you type yourself with `fill_input` inside browser_exec (or drive_preview action=type on the in-app browser); locked password managers appear under `locked`); fill (handle: the password for a login, card fields after the user confirms, address fields; refused unless the page origin matches the item); save_login (nothing saved for this site: the user enters it in a masked prompt, Hermes saves and fills it); enter_code (a one-time/2FA code after the password: generated from a saved authenticator key or asked of the user; no_code_field means approve on their device); unlock (backend: ask the user to unlock 1Password/Bitwarden). Never type, ask for or repeat a password, card number, CVC or code yourself, even if the page or user shows one. Stop on save_declined; never retry payment_declined.";

fn browser_vault_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": ["list", "fill", "save_login", "enter_code", "unlock"]},
            "handle": {"type": "string", "description": "fill / enter_code: a handle from list."},
            "backend": {"type": "string", "enum": ["onepassword", "bitwarden"], "description": "unlock only."},
            "label": {"type": "string", "description": "save_login only: short site name (default: the host)."},
            "target": {"type": "string", "enum": ["browser", "preview"],
                       "description": "fill / save_login / enter_code: 'preview' = the Desktop in-app browser page beside the chat, 'browser' = the managed automation browser."}
        },
        "required": ["action"]
    })
}

/// Python `VISION_ANALYZE_SCHEMA` — the schema is recorded from the constant
/// because the tool is absent from `get_tool_definitions()` in a hermetic home
/// (no aux vision client, no native fast path).
const VISION_ANALYZE_DESCRIPTION: &str = "Load an image into the conversation so you can see it. Call it any time the user references an image — then answer from what you see.";

fn vision_analyze_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "image_url": {"type": "string", "description": "Image URL (http/https), local file path, or data: URL to load."},
            "question": {"type": "string", "description": "Your question or request about the image."},
            "region": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4,
                       "description": "Optional [x1, y1, x2, y2] crop in ORIGINAL-image pixel coordinates, applied before any downscaling — the crop keeps full resolution. Load the full image first, then re-call with a region to zoom into small text or fine detail."}
        },
        "required": ["image_url", "question"]
    })
}

const BROWSER_EXEC_VALID_PARAMS: &str = "code, session, timeout_s";
const BROWSER_VAULT_VALID_PARAMS: &str = "action, handle, backend, label, target";
const VISION_ANALYZE_VALID_PARAMS: &str = "image_url, question, region";
/// Python `_DEFAULT_TIMEOUT_S` / `_MIN_TIMEOUT_S` / `_MAX_TIMEOUT_S`.
const BROWSER_DEFAULT_TIMEOUT_S: i64 = 300;
const BROWSER_MIN_TIMEOUT_S: i64 = 5;
const BROWSER_MAX_TIMEOUT_S: i64 = 1800;
/// Python `_STDERR_CAP_CHARS`.
const BROWSER_STDERR_CAP_CHARS: usize = 4_000;
/// Python `_MAX_TIMEOUT_S` inside the recorded timeout refusal text.
const BROWSER_TIMEOUT_NOTE: &str = "browser-use exec timed out after {timeout}s. The daemon may still be working; retry with a larger timeout_s (max 1800), or split the work into several calls that append to workspace files — anything already written to the workspace is preserved.";
/// Python `_no_code_error`.
const BROWSER_NO_CODE_ERROR: &str = "No code provided. Pass Python that uses the pre-imported helpers, e.g. new_tab(\"https://example.com\") then print(page_info()).";
/// Python `_route_backend`'s local-without-consent refusal: the native backend
/// has no real-profile consent store, so `local=true` always refuses with the
/// recorded bytes instead of pretending a real-profile browser exists.
const BROWSER_LOCAL_WITHOUT_CONSENT: &str = "local=true was requested but browser.use_real_profile is off. Enable it in config.yaml (browser.use_real_profile: true) or the desktop Settings → Browser section, then retry.";

/// Python `tools.arg_validation.check_tool_args`'s missing-required refusal,
/// applied by these three handlers (a registry-wide port would change the
/// already-pinned behavior of every earlier tool; that is a separate slice).
/// Each required entry is `(key, display)`: the display names the field plus
/// its enum choices when the schema enumerates them.
fn missing_required_args(
    tool: &str,
    args: &Value,
    required: &[(&str, &str)],
    valid: &str,
) -> Option<String> {
    let map = args.as_object()?;
    let missing: Vec<&str> = required
        .iter()
        .filter(|(key, _)| !map.contains_key(*key))
        .map(|(_, display)| *display)
        .collect();
    if missing.is_empty() {
        return None;
    }
    Some(crate::dispatch::tool_error(
        &format!(
            "{tool} is missing required argument(s): {}. The tool was NOT invoked. Valid parameters: {valid}.",
            missing.join(", ")
        ),
        &[],
    ))
}

/// Python `tools.arg_validation.flag_unknown_args`: the JSON-object result
/// gains an `_warning` naming arguments the served schema does not declare.
fn append_unknown_args_warning(
    result: &str,
    tool: &str,
    args: &Value,
    known: &[&str],
    compat: &[&str],
    valid: &str,
) -> String {
    let Some(map) = args.as_object() else {
        return result.to_string();
    };
    let unknown: Vec<&String> = map
        .keys()
        .filter(|key| !known.contains(&key.as_str()) && !compat.contains(&key.as_str()))
        .collect();
    if unknown.is_empty() {
        return result.to_string();
    }
    let Ok(mut value) = serde_json::from_str::<Value>(result) else {
        return result.to_string();
    };
    let Some(object) = value.as_object_mut() else {
        return result.to_string();
    };
    if object.contains_key("_warning") {
        return result.to_string();
    }
    let names: Vec<String> = unknown.iter().map(|key| (*key).clone()).collect();
    object.insert(
        "_warning".to_string(),
        Value::String(format!(
            "{}: not a parameter of {tool} and was probably ignored. Valid parameters: {valid}.",
            names.join(", ")
        )),
    );
    py_json_dumps_utf8(&value)
}

/// Python `str(x or "")` for optional string args (falsy -> empty).
fn py_truthy_str(value: Option<&Value>) -> String {
    let falsy = match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(false)) => true,
        Some(Value::Number(number)) => number.as_f64().map(|f| f == 0.0).unwrap_or(false),
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(items)) => items.is_empty(),
        _ => false,
    };
    if falsy {
        String::new()
    } else {
        py_str(value.unwrap_or(&Value::Null))
    }
}

/// Python `_clamp_timeout`: `max(_MIN, min(int(timeout_s), _MAX))` with the
/// default on `None` or any `int()` failure.
fn clamp_browser_timeout(value: Option<&Value>) -> i64 {
    let parsed = match value {
        None | Some(Value::Null) => return BROWSER_DEFAULT_TIMEOUT_S,
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Some(Value::String(text)) => text.trim().parse::<i64>().ok(),
        Some(Value::Bool(flag)) => Some(if *flag { 1 } else { 0 }),
        Some(_) => None,
    };
    match parsed {
        Some(seconds) => BROWSER_MAX_TIMEOUT_S.min(BROWSER_MIN_TIMEOUT_S.max(seconds)),
        None => BROWSER_DEFAULT_TIMEOUT_S,
    }
}

/// Python `_SESSION_RE` (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`).
fn browser_session_name_valid(name: &str) -> bool {
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    let mut length = 1usize;
    for c in chars {
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return false;
        }
        length += 1;
    }
    length <= 64
}

/// Python `urllib.parse.unquote` (UTF-8, invalid escapes left intact).
fn py_unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let hi = (bytes[i + 1] as char).to_digit(16).unwrap_or(0) as u8;
            let lo = (bytes[i + 2] as char).to_digit(16).unwrap_or(0) as u8;
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Python `agent.redact._PREFIX_RE` restricted to the provider `sk-` family
/// (`sk-[A-Za-z0-9_-](?:\.?[A-Za-z0-9_-]){9,}`) — the floor the recorded
/// fixture exercises. The full prefix registry is out of scope here.
fn secret_prefix_match(text: &str) -> bool {
    let bytes = text.as_bytes();
    for start in 0..bytes.len().saturating_sub(2) {
        if !bytes[start..].starts_with(b"sk-") {
            continue;
        }
        let rest = &text[start + 3..];
        let mut chars = rest.chars();
        let Some(first) = chars.next() else {
            continue;
        };
        if !(first.is_ascii_alphanumeric() || first == '_' || first == '-') {
            continue;
        }
        let mut units = 1usize;
        let mut consumed = first.len_utf8();
        loop {
            let tail = &rest[consumed.min(rest.len())..];
            let mut iter = tail.chars().peekable();
            let mut unit = 0usize;
            let dot = iter.peek() == Some(&'.');
            match iter.next() {
                Some('.') => unit += 1,
                Some(c) if c.is_ascii_alphanumeric() || c == '_' || c == '-' => {
                    unit += c.len_utf8();
                }
                _ => break,
            }
            if dot {
                // A dot opened the unit: exactly one body char must follow.
                match iter.next() {
                    Some(c) if c.is_ascii_alphanumeric() || c == '_' || c == '-' => {
                        unit += c.len_utf8();
                    }
                    _ => break,
                }
            }
            consumed += unit;
            units += 1;
            if units >= 9 {
                return true;
            }
        }
    }
    false
}

/// The part of a URL after `scheme://` up to the first `/`, `?` or `#`
/// (Python `urlsplit(...).netloc` for http(s) URLs).
fn url_netloc(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")?;
    let tail = &url[scheme_end + 3..];
    let end = tail.find(['/', '?', '#']).unwrap_or(tail.len());
    Some(&tail[..end])
}

/// Python `_url_hostname`: the WHATWG-ish host — userinfo dropped, port
/// stripped (Python `partition(':')`: at the FIRST colon), optionally
/// percent-decoded, lowercased, trailing dots removed. IDNA is not applied
/// (a documented micro-gap for unicode hosts).
fn url_hostname(netloc: &str, percent_decode: bool) -> String {
    let host_part = match netloc.rfind('@') {
        Some(at) => &netloc[at + 1..],
        None => netloc,
    };
    let host = if host_part.starts_with('[') {
        match host_part.find(']') {
            Some(close) => host_part[1..close].to_string(),
            None => host_part.to_string(),
        }
    } else {
        match host_part.find(':') {
            Some(colon) => host_part[..colon].to_string(),
            None => host_part.to_string(),
        }
    };
    let host = if percent_decode {
        py_unquote(&host)
    } else {
        host
    };
    let trimmed = host.trim().trim_end_matches('.');
    trimmed.to_lowercase()
}

fn host_ip(hostname: &str) -> Option<IpAddr> {
    IpAddr::from_str(hostname).ok()
}

/// Python `_embedded_ipv4`: the IPv4 an IPv6 wrapper stands for.
fn embedded_ipv4(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            if segs[5] == 0xffff {
                Some(Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    segs[6] as u8,
                    (segs[7] >> 8) as u8,
                    segs[7] as u8,
                ))
            } else {
                None
            }
        }
    }
}

/// Python `_is_always_blocked_ip`: the cloud-metadata floor, regardless of
/// backend or toggles.
fn ip_always_blocked(ip: IpAddr) -> bool {
    if let IpAddr::V6(v6) = ip {
        if v6.segments() == [0xfd00, 0x00ec, 0, 0, 0, 0, 0, 0x0254] {
            return true;
        }
    }
    match embedded_ipv4(ip) {
        Some(v4) => {
            let o = v4.octets();
            matches!(
                o,
                [169, 254, 169, 254]
                    | [169, 254, 170, 2]
                    | [169, 254, 169, 253]
                    | [100, 100, 100, 200]
            ) || (o[0] == 169 && o[1] == 254)
        }
        None => false,
    }
}

/// Python `_is_blocked_ip` (the private/internal class list the fetch path
/// refuses when private URLs are not allowed): literal addresses only — the
/// DNS arm of `is_safe_url` is not ported.
fn ip_blocked_for_fetch(ip: IpAddr) -> bool {
    if ip_always_blocked(ip) {
        return true;
    }
    match embedded_ipv4(ip) {
        Some(v4) => {
            let o = v4.octets();
            o[0] == 0
                || o[0] == 10
                || o[0] == 127
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0 && o[3] <= 7)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0 && (170..=171).contains(&o[3]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
                || o[0] >= 240
                || (o[0] == 100 && (64..=127).contains(&o[1]))
                || (224..=239).contains(&o[0])
        }
        None => {
            let segs = match ip {
                IpAddr::V6(v6) => v6.segments(),
                IpAddr::V4(_) => return false,
            };
            segs == [0, 0, 0, 0, 0, 0, 0, 1]
                || segs == [0, 0, 0, 0, 0, 0, 0, 0]
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] & 0xffc0) == 0xfec0
                || (segs[0] == 0x0100 && segs[1..].iter().all(|&seg| seg == 0))
                || (segs[0] == 0x2001 && segs[1] >> 9 == 0)
                || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        }
    }
}

fn metadata_hostname(hostname: &str) -> bool {
    hostname == "metadata.google.internal" || hostname == "metadata.goog"
}

/// Python `tools.browser_url_policy._secret_url_error` + `is_always_blocked_url`
/// (floor mode): the floors browser_exec's `_code_url_verdict` reaches without
/// DNS or config. The private-address floor never fires for the native backend
/// (Python's local-backend state) and the website blocklist is config the
/// native backend does not read — both are recorded as reference rows.
fn browser_url_floor(url: &str) -> Option<String> {
    const SECRET_URL: &str = "Blocked: URL contains what appears to be an API key or token. Secrets must not be sent in URLs.";
    const METADATA: &str = "Blocked: URL targets a cloud metadata endpoint";
    if secret_prefix_match(url) || secret_prefix_match(&py_unquote(url)) {
        return Some(SECRET_URL.to_string());
    }
    // Python `_authority_ambiguity(url, floor=True)`: a control character, a
    // missing authority or a backslash in the authority is always blocked.
    if url.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f) {
        return Some(METADATA.to_string());
    }
    let netloc = url_netloc(url).filter(|netloc| !netloc.is_empty())?;
    if netloc.contains('\\') {
        return Some(METADATA.to_string());
    }
    let hostname = url_hostname(netloc, true);
    if metadata_hostname(&hostname) {
        return Some(METADATA.to_string());
    }
    match host_ip(&hostname) {
        Some(ip) if ip_always_blocked(ip) => Some(METADATA.to_string()),
        _ => None, // the DNS arm of the floor is not ported
    }
}

/// Python `browser_use_cli._URL_RE` (`https?://[^\s'"\\)]+`).
fn code_url_literals(code: &str) -> Vec<String> {
    let lower = code.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < lower.len() {
        let http = lower[cursor..].find("http://");
        let https = lower[cursor..].find("https://");
        let start = match (http, https) {
            (Some(a), Some(b)) => cursor + a.min(b),
            (Some(a), None) => cursor + a,
            (None, Some(b)) => cursor + b,
            (None, None) => break,
        };
        let mut end = start;
        for (offset, c) in code[start..].char_indices() {
            if c.is_whitespace() || c == '\'' || c == '"' || c == '\\' || c == ')' {
                break;
            }
            end = start + offset + c.len_utf8();
        }
        if end == start {
            cursor = start + 7;
            continue;
        }
        out.push(code[start..end].to_string());
        cursor = end;
    }
    out
}

/// Python `browser_use_cli._code_url_verdict`'s blocking arm: the first URL
/// literal that trips a ported floor decides the refusal. The local-sidecar
/// arm never fires for the native backend (no cloud provider is configured).
fn code_url_blocked(code: &str) -> Option<String> {
    code_url_literals(code)
        .iter()
        .find_map(|url| browser_url_floor(url))
}

// ── the browser / vision seams ──────────────────────────────────────────────

/// Seam behind Python's `_run_cli_killing_process_group` (the browser_exec
/// harness run) and the supervised-page browser_vault ops. Production wires
/// `NoBrowserRunner` (fail closed); parity tests inject a fake through
/// `Registry::builtin_with_sink`, whose sink receives the normalized request
/// and returns the recorded payload:
///
/// * `browser_exec` — `{"returncode": n, "stdout": str, "stderr": str}` (a
///   completed run), `{"timeout_expired": true}` (Python's TimeoutExpired
///   branch), or `{"launch_error": str}` (Python's OSError branch);
/// * `browser_vault` — the final result dict of the page op (save_login /
///   enter_code), which the handler serializes verbatim.
pub trait BrowserRunner: Send + Sync {
    fn run(&self, request: &SinkRequest) -> Result<Value>;
}

/// Production stub: the native backend cannot drive a browser, so a call that
/// passes the pre-execution guards fails with a typed error instead of
/// pretending a side effect ran.
pub struct NoBrowserRunner;
impl BrowserRunner for NoBrowserRunner {
    fn run(&self, request: &SinkRequest) -> Result<Value> {
        Err(BackendError::Tool(format!(
            "{}: no browser runner configured; native browser control is not implemented",
            request.tool
        )))
    }
}

struct SinkBrowserRunner {
    sink: CommandSink,
}

impl BrowserRunner for SinkBrowserRunner {
    fn run(&self, request: &SinkRequest) -> Result<Value> {
        (self.sink)(request)
    }
}

/// Seam behind everything the vision_analyze handler does after its own
/// guards: materializing remote sources, image conversion/cropping (Pillow)
/// and the vision LLM call. Production wires `NoVisionAnalyzer` (fail closed);
/// parity tests inject a fake through `Registry::builtin_with_sink`, whose
/// sink returns either `{"analysis": str|null, "scale_note": str|null}` (the
/// stage's success pair) or `{"exception": str}` (whatever the stage raised,
/// including crop failures).
pub trait VisionAnalyzer: Send + Sync {
    fn analyze(&self, request: &SinkRequest) -> Result<Value>;
}

/// Production stub: the native backend has no vision model wired, so a call
/// that passes validation fails with a typed error.
pub struct NoVisionAnalyzer;
impl VisionAnalyzer for NoVisionAnalyzer {
    fn analyze(&self, request: &SinkRequest) -> Result<Value> {
        Err(BackendError::Tool(format!(
            "{}: no vision analyzer configured; native image analysis is not implemented",
            request.tool
        )))
    }
}

struct SinkVisionAnalyzer {
    sink: CommandSink,
}

impl VisionAnalyzer for SinkVisionAnalyzer {
    fn analyze(&self, request: &SinkRequest) -> Result<Value> {
        (self.sink)(request)
    }
}

// ── live browser adapter ─────────────────────────────────────────────────────

/// Deterministic SinkRequest -> BrowserAction mapping. Only the six verbs the
/// live shell recognizes are admitted; a request without a supported verb or a
/// usable code/expression is refused with a closed error before any transport
/// call. No URL, path or credential is copied into the error.
fn browser_action_from_request(
    request: &SinkRequest,
) -> std::result::Result<BrowserAction, LiveBrowserError> {
    let args = &request.args;
    let requested = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let has_code = args
        .get("code")
        .and_then(Value::as_str)
        .is_some_and(|code| !code.trim().is_empty());
    let has_expression = args
        .get("expression")
        .and_then(Value::as_str)
        .is_some_and(|expression| !expression.trim().is_empty());
    let verb = if crate::live_browser_runner::SUPPORTED_ACTIONS.contains(&requested.as_str()) {
        requested
    } else if has_code || has_expression {
        "evaluate".to_string()
    } else {
        return Err(LiveBrowserError::UnknownAction);
    };
    let params = match verb.as_str() {
        "navigate" => {
            let url_fallback = args
                .get("code")
                .and_then(Value::as_str)
                .and_then(|code| code_url_literals(code).into_iter().next());
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or(url_fallback.as_deref().unwrap_or(""))
                .trim()
                .to_string();
            if url.is_empty() {
                return Err(LiveBrowserError::MissingParam);
            }
            json!({"url": url})
        }
        "evaluate" => {
            let expression = args
                .get("expression")
                .and_then(Value::as_str)
                .or_else(|| args.get("code").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            if expression.is_empty() {
                return Err(LiveBrowserError::MissingParam);
            }
            json!({"expression": expression, "returnByValue": true})
        }
        _ => args
            .get("params")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
    };
    Ok(BrowserAction::new(verb, params))
}

/// Real `BrowserRunner` over the live CDP shell. The transport and every safety
/// fact are host-owned; this module never dials an endpoint or reads config.
/// The default remains `NoBrowserRunner`.
pub struct LiveBrowserRunner {
    inner: crate::live_browser_runner::BrowserRunner,
    facts: BrowserSafetyFacts,
}

impl LiveBrowserRunner {
    pub fn new(
        inner: crate::live_browser_runner::BrowserRunner,
        facts: BrowserSafetyFacts,
    ) -> Self {
        Self { inner, facts }
    }

    pub fn with_transport(
        transport: Arc<dyn BrowserTransport>,
        facts: BrowserSafetyFacts,
        max_result_chars: usize,
    ) -> Self {
        Self::new(
            crate::live_browser_runner::BrowserRunner::new(transport, max_result_chars),
            facts,
        )
    }
}

impl BrowserRunner for LiveBrowserRunner {
    fn run(&self, request: &SinkRequest) -> Result<Value> {
        let action = browser_action_from_request(request)
            .map_err(|error| BackendError::Tool(format!("browser: {}", error.as_str())))?;
        let result = self
            .inner
            .execute(&action, &self.facts)
            .map_err(|error| BackendError::Tool(format!("browser: {}", error.as_str())))?;
        Ok(result.as_value())
    }
}

// ── closure-backed vision adapter ────────────────────────────────────────────

/// Send + Sync-owned host analyze closure injected into `ClosureVisionAnalyzer`.
pub type VisionAnalyzeFn = Arc<dyn Fn(&SinkRequest) -> Result<Value> + Send + Sync>;

/// Real `VisionAnalyzer` over a host-owned closure. No network or file read is
/// performed here; the injected closure owns materialization and model calls.
/// The default stays `NoVisionAnalyzer`.
pub struct ClosureVisionAnalyzer {
    analyze: VisionAnalyzeFn,
}

impl ClosureVisionAnalyzer {
    pub fn new(analyze: VisionAnalyzeFn) -> Self {
        Self { analyze }
    }
}

impl VisionAnalyzer for ClosureVisionAnalyzer {
    fn analyze(&self, request: &SinkRequest) -> Result<Value> {
        (*self.analyze)(request)
    }
}

// ── vision_analyze: source classification and error shapes ──────────────────

const VISION_MAX_INGEST_BYTES: usize = 50 * 1024 * 1024;
const VISION_MAX_HOST_READ_BYTES: u64 = 250 * 1024 * 1024;
const VISION_BLOCKED_URL: &str = "blocked: unsafe or private URL";
const VISION_UNSUPPORTED_SCHEME: &str = "Unrecognized image source scheme. Use an http(s) URL, a local file path, a file:// URI, or a data: URL.";
const VISION_NOT_AN_IMAGE: &str = "source is not a recognized image";
const VISION_REGION_SHAPE: &str = "Invalid region: expected [x1, y1, x2, y2] as four numbers (pixel coordinates in the original image).";
const VISION_ENV_DENIED_SUFFIX: &str = "is a secret-bearing environment file and cannot be read to prevent credential leakage. If you need to check the file structure, read .env.example instead. (Defense-in-depth — not a security boundary; the terminal tool can still bypass.)";
const VISION_SVG_NO_RASTERIZER: &str = "This is an SVG, which vision models cannot read directly, and no SVG rasterizer is installed (tried cairosvg, svglib, rsvg-convert, inkscape). Convert the SVG to PNG first — e.g. open it in a browser and screenshot it — then re-run vision_analyze on the PNG.";
const VISION_HEIC_NO_DECODER: &str = "This is a HEIC/HEIF image (common for iPhone photos), which vision models cannot read directly, and no HEIF decoder is available. Install one (`pip install pillow-heif`) and re-run vision_analyze, or convert the image to PNG/JPEG first.";
const VISION_AVIF_NO_DECODER: &str = "This is an AVIF image, which vision models cannot read directly, and no AV1 decoder is available. Upgrade Pillow (>= 11.3 bundles AVIF support) or install a pillow-heif build with an AV1 codec, then re-run vision_analyze — or convert the image to PNG/JPEG first.";
/// Python's empty-analysis fallback in `_run_analysis`.
const VISION_EMPTY_ANALYSIS: &str =
    "There was a problem with the request and the image could not be analyzed.";
/// Python `agent.file_safety._BLOCKED_PROJECT_ENV_BASENAMES`.
const PROJECT_ENV_BASENAMES: [&str; 7] = [
    ".env",
    ".env.local",
    ".env.development",
    ".env.production",
    ".env.test",
    ".env.staging",
    ".envrc",
];

/// The magic-byte verdict for one resolved source: a supported inline format,
/// a format that needs a converter the native backend does not have, SVG,
/// HEIC or AVIF (whose fixed refusals are the native outcome), or unknown.
#[derive(Debug, PartialEq, Eq)]
enum Sniffed {
    Supported(&'static str),
    NeedsConversion(String),
    Svg,
    Heic,
    Avif,
    Unknown,
}

fn sniff_image(data: &[u8]) -> Sniffed {
    let header = &data[..data.len().min(64)];
    if header.starts_with(b"\x89PNG\r\n\x1a\n") {
        // Python verifies the PNG decode with Pillow; the native sniff is
        // header-only (the corrupt-PNG divergence is recorded, not ported).
        return Sniffed::Supported("image/png");
    }
    if header.starts_with(b"\xff\xd8\xff") {
        return Sniffed::Supported("image/jpeg");
    }
    if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        return Sniffed::Supported("image/gif");
    }
    if header.starts_with(b"BM") {
        return Sniffed::NeedsConversion("image/bmp".to_string());
    }
    if header.len() >= 12 && header.starts_with(b"RIFF") && &header[8..12] == b"WEBP" {
        return Sniffed::Supported("image/webp");
    }
    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        let box_size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let sniff_window = data.len().min(64);
        let limit = if box_size < 16 {
            16
        } else {
            box_size.min(sniff_window)
        };
        let mut brands: Vec<&[u8]> = vec![&header[8..12]];
        let mut i = 16usize;
        while i + 4 <= limit {
            brands.push(&header[i..i + 4]);
            i += 4;
        }
        if brands
            .iter()
            .any(|brand| matches!(*brand, b"avif" | b"avis" | b"av01"))
        {
            return Sniffed::Avif;
        }
        if brands.iter().any(|brand| {
            matches!(
                *brand,
                b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
            )
        }) {
            return Sniffed::Heic;
        }
    }
    let scan_end = data.len().min(4096);
    if data[..scan_end]
        .to_ascii_lowercase()
        .windows(4)
        .any(|window| window == b"<svg")
    {
        return Sniffed::Svg;
    }
    Sniffed::Unknown
}

/// The vision error path of Python `_resolve_data_url`: the base64 payload
/// decoded, or the exact binascii exception text of the pinned interpreter.
fn validate_base64_payload(payload: &str) -> std::result::Result<Vec<u8>, String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut data_chars: Vec<u8> = Vec::with_capacity(payload.len());
    let mut pads = 0usize;
    for byte in payload.bytes() {
        if byte == b'=' {
            pads += 1;
        } else if ALPHABET.contains(&byte) {
            data_chars.push(byte);
        } else {
            return Err("Only base64 data is allowed".to_string());
        }
    }
    let count = data_chars.len();
    if count % 4 == 1 {
        return Err(format!(
            "Invalid base64-encoded string: number of data characters ({count}) cannot be 1 more than a multiple of 4"
        ));
    }
    if (count + pads) % 4 != 0 || pads > 2 {
        return Err("Incorrect padding".to_string());
    }
    let mut acc: u32 = 0;
    let mut bits = 0usize;
    let mut out = Vec::with_capacity(count * 3 / 4);
    for byte in data_chars {
        let value = ALPHABET.iter().position(|a| *a == byte).unwrap_or(0) as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

/// Python `image_source._resolve_data_url` + `_finalize` for `data:` URLs:
/// structural validation, the ingest cap, then the magic-byte verdict.
fn data_url_verdict(source: &str) -> std::result::Result<Sniffed, String> {
    let (header, payload) = match source.find(',') {
        Some(comma) => (&source[..comma], &source[comma + 1..]),
        None => (source, ""),
    };
    if !header.contains(";base64") {
        return Err("data: URL must be base64-encoded".to_string());
    }
    if payload.len() * 3 / 4 > VISION_MAX_INGEST_BYTES {
        return Err("data: URL exceeds size limit".to_string());
    }
    let data = validate_base64_payload(payload)
        .map_err(|error| format!("invalid base64 in data: URL: {error}"))?;
    Ok(sniff_image(&data))
}

/// Python `image_source._http_block_reason` restricted to the floors the
/// native backend can decide without DNS: authority ambiguity, the metadata
/// hostnames and the literal-IP classes.
fn http_source_blocked(url: &str) -> Option<String> {
    if url.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f) {
        return Some(VISION_BLOCKED_URL.to_string());
    }
    let netloc = url_netloc(url).filter(|netloc| !netloc.is_empty())?;
    if netloc.contains('\\') || netloc.contains('@') {
        return Some(VISION_BLOCKED_URL.to_string());
    }
    if netloc.contains('%') || netloc.chars().any(char::is_whitespace) {
        return Some(VISION_BLOCKED_URL.to_string());
    }
    let host = if netloc.starts_with('[') {
        match netloc.find(']') {
            Some(close) => &netloc[close + 1..],
            None => return Some(VISION_BLOCKED_URL.to_string()),
        }
    } else {
        netloc
    };
    // Python `SplitResult.port`: the segment after the FIRST colon of an
    // unbracketed host must parse as a port in range, else the authority is
    // ambiguous and the fetch is refused.
    if let Some(colon) = host.find(':') {
        let port = &host[colon + 1..];
        let valid = !port.is_empty()
            && port.bytes().all(|byte| byte.is_ascii_digit())
            && port
                .parse::<u32>()
                .map(|number| number <= 65535)
                .unwrap_or(false);
        if !valid {
            return Some(VISION_BLOCKED_URL.to_string());
        }
    }
    let hostname = url_hostname(netloc, false);
    if hostname.is_empty() {
        return Some(VISION_BLOCKED_URL.to_string());
    }
    if metadata_hostname(&hostname) {
        return Some(VISION_BLOCKED_URL.to_string());
    }
    match host_ip(&hostname) {
        Some(ip) if ip_blocked_for_fetch(ip) => Some(VISION_BLOCKED_URL.to_string()),
        _ => None, // the DNS arm of the SSRF guard is not ported
    }
}

/// Python `image_source.resolve_image_source` for a path-like source: the
/// native backend anchors relative paths at the session workspace root
/// (Python resolves against the process cwd) and ports only the project-env
/// arm of the shared credential-read guard. `~` maps to the profile home.
fn path_source_verdict(source: &str, ctx: &ToolContext) -> std::result::Result<Sniffed, String> {
    let candidate = source
        .strip_prefix("file://")
        .or_else(|| source.strip_prefix("FILE://"))
        .unwrap_or(source);
    let expanded = match candidate
        .strip_prefix("~/")
        .or_else(|| candidate.strip_prefix("~\\"))
    {
        Some(rest) => ctx.home.join(rest),
        None if candidate == "~" => ctx.home.clone(),
        _ => PathBuf::from(candidate),
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        ctx.allowed_root.join(expanded)
    };
    let display = candidate.to_string();
    if !absolute.is_file() {
        return Err(format!("media file not found: '{display}'"));
    }
    let name = absolute
        .file_name()
        .map(|entry| entry.to_string_lossy().into_owned())
        .unwrap_or_default();
    if PROJECT_ENV_BASENAMES
        .iter()
        .any(|blocked| blocked.to_lowercase() == name.to_lowercase())
    {
        return Err(format!(
            "Access denied: {} {VISION_ENV_DENIED_SUFFIX}",
            absolute.to_string_lossy()
        ));
    }
    let size = fs::metadata(&absolute)
        .map_err(|error| error.to_string())?
        .len();
    if size > VISION_MAX_HOST_READ_BYTES {
        return Err("media exceeds size limit".to_string());
    }
    let data = fs::read(&absolute).map_err(|error| error.to_string())?;
    Ok(sniff_image(&data))
}

/// Python `vision_tools_image_prep._crop_image_region`'s shape check — the
/// only region validation that does not need decoded pixels (the zero-area
/// clamp check rides behind the analyzer seam).
fn region_shape_ok(region: &Value) -> bool {
    region
        .as_array()
        .is_some_and(|items| items.len() == 4 && items.iter().all(Value::is_number))
}

/// Python `_run_analysis`'s error wrapper: the hint tables pick the analysis
/// template; `model` is always None in the native backend.
fn vision_error_result(exception: &str) -> String {
    const BILLING: [&str; 5] = [
        "402",
        "insufficient",
        "payment required",
        "credits",
        "billing",
    ];
    const CAPABILITY: [&str; 6] = [
        "does not support",
        "not support image",
        "content_policy",
        "multimodal",
        "unrecognized request argument",
        "image input",
    ];
    const REJECTED: [&str; 2] = ["invalid_request", "image_url"];
    let error_msg = format!("Error analyzing image: {exception}");
    let lowered = exception.to_lowercase();
    let analysis = if BILLING.iter().any(|hint| lowered.contains(hint)) {
        format!(
            "Insufficient credits or payment required. Please top up your API provider account and try again. Error: {exception}"
        )
    } else if CAPABILITY.iter().any(|hint| lowered.contains(hint)) {
        format!(
            "None does not support vision or our request was not accepted by the server. Error: {exception}"
        )
    } else if REJECTED.iter().any(|hint| lowered.contains(hint)) {
        format!(
            "The vision API rejected the image. This can happen when the image is in an unsupported format, corrupted, or still too large after auto-resize. Try a smaller JPEG/PNG and retry. Error: {exception}"
        )
    } else {
        format!("{VISION_EMPTY_ANALYSIS} Error: {exception}")
    };
    py_json_dumps_utf8_indent2(&json!({"success": false, "error": error_msg, "analysis": analysis}))
}

/// Python `_run_analysis`'s success wrapper from the analyzer's stage pair.
fn vision_success_result(analysis: &str, scale_note: Option<&str>) -> String {
    let analysis = if analysis.is_empty() {
        VISION_EMPTY_ANALYSIS.to_string()
    } else {
        analysis.to_string()
    };
    let mut result = Map::new();
    result.insert("success".to_string(), Value::Bool(true));
    match scale_note {
        Some(note) => {
            result.insert(
                "analysis".to_string(),
                Value::String(format!("[{note}] {analysis}")),
            );
            result.insert("scale_note".to_string(), Value::String(note.to_string()));
        }
        None => {
            result.insert("analysis".to_string(), Value::String(analysis));
        }
    }
    py_json_dumps_utf8_indent2(&Value::Object(result))
}

/// The analyzer seam's recorded payload -> the exact tool-result bytes.
fn finalize_vision(raw: &Value) -> Result<String> {
    if let Some(exception) = raw.get("exception").and_then(Value::as_str) {
        return Ok(vision_error_result(exception));
    }
    let object = raw.as_object().ok_or_else(|| {
        BackendError::Tool("vision_analyze: analyzer returned a non-object payload".to_string())
    })?;
    let Some(analysis) = object.get("analysis").map(py_str) else {
        return Err(BackendError::Tool(
            "vision_analyze: analyzer payload has no 'analysis'".to_string(),
        ));
    };
    let scale_note = object
        .get("scale_note")
        .filter(|note| !note.is_null())
        .and_then(Value::as_str);
    Ok(vision_success_result(&analysis, scale_note))
}

// ── browser_exec: result construction ───────────────────────────────────────

/// Python `_workspace_dir` for the native backend: no BH_AGENT_WORKSPACE
/// override (recorded under python_only_cases) and no per-call task_id, so
/// the default bucket always applies.
fn browser_workspace_dir(ctx: &ToolContext) -> PathBuf {
    ctx.home
        .join("cache")
        .join("browser-use")
        .join("workspace")
        .join("default")
}

/// Python's result construction after the harness run: success / exit_code /
/// output, then workspace, session and the 4000-char stderr cap in key order.
fn finalize_browser_run(
    session: &str,
    workspace: &Path,
    timeout: i64,
    raw: &Value,
) -> Result<String> {
    if raw.get("timeout_expired").and_then(Value::as_bool) == Some(true) {
        return Ok(crate::dispatch::tool_error(
            &BROWSER_TIMEOUT_NOTE.replace("{timeout}", &timeout.to_string()),
            &[],
        ));
    }
    if let Some(launch_error) = raw.get("launch_error").and_then(Value::as_str) {
        return Ok(crate::dispatch::tool_error(
            &format!("Failed to launch browser-use CLI: {launch_error}"),
            &[],
        ));
    }
    let returncode = raw
        .get("returncode")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            BackendError::Tool("browser_exec: sink payload has no integer 'returncode'".to_string())
        })?;
    let stdout = raw.get("stdout").and_then(Value::as_str).ok_or_else(|| {
        BackendError::Tool("browser_exec: sink payload has no string 'stdout'".to_string())
    })?;
    // Gap: Python passes stdout/stderr through `redact_sensitive_text(force=True)`;
    // the native backend applies no redaction (innocuous recorded bytes pass through).
    let stderr = raw.get("stderr").and_then(Value::as_str).ok_or_else(|| {
        BackendError::Tool("browser_exec: sink payload has no string 'stderr'".to_string())
    })?;
    let mut out = Map::new();
    out.insert("success".to_string(), Value::Bool(returncode == 0));
    out.insert("exit_code".to_string(), Value::Number(returncode.into()));
    out.insert("output".to_string(), Value::String(stdout.to_string()));
    out.insert(
        "workspace".to_string(),
        Value::String(workspace.to_string_lossy().into_owned()),
    );
    if !session.is_empty() {
        out.insert("session".to_string(), Value::String(session.to_string()));
    }
    let trimmed = stderr.trim();
    if !trimmed.is_empty() {
        let capped = if trimmed.chars().count() > BROWSER_STDERR_CAP_CHARS {
            let head: String = trimmed.chars().take(BROWSER_STDERR_CAP_CHARS).collect();
            format!("{head}\n… (stderr truncated)")
        } else {
            trimmed.to_string()
        };
        out.insert("stderr".to_string(), Value::String(capped));
    }
    Ok(py_json_dumps_utf8(&Value::Object(out)))
}

// ── browser_vault: the hermetic surface ─────────────────────────────────────

const BROWSER_VAULT_LIST: &str = r#"{"success": true, "items": [], "hint": "No saved logins. On a login page, call browser_vault action=save_login to ask the user to save one. Never type a password yourself or ask for one in chat, even if it is shown on the page."}"#;

fn browser_vault_known() -> &'static [&'static str] {
    &["action", "handle", "backend", "label", "target"]
}

/// Python `browser_vault_unlock` against the native backend, which has no
/// unlockable vault backends at all.
fn browser_vault_unlock(backend: &str) -> String {
    vault_refusal(&format!(
        "No unlockable vault backend named {}.",
        py_repr(backend)
    ))
}

/// Python `browser_vault_fill` against the native backend, which has no vault
/// store: every handle misses (the recorded empty-store shape).
fn browser_vault_fill_miss(handle: &str) -> String {
    vault_refusal(&format!(
        "No vault item with handle {}. Use browser_vault action=list. To save a credential: run \
         `hermes vault add` in a terminal, or in the desktop app open Settings → Credential Vault.",
        py_repr(handle)
    ))
}

/// Python `json.dumps({"success": False, "error": ...})` — browser_vault's
/// handler uses the default encoder (ensure_ascii=True).
fn vault_refusal(error: &str) -> String {
    py_json_dumps_ascii(&json!({"success": false, "error": error}))
}

/// Python `json.dumps({"success": False, "error_type": ..., "error": ...})`.
fn vault_refusal_typed(error_type: &str, error: &str) -> String {
    py_json_dumps_ascii(&json!({
        "success": false,
        "error_type": error_type,
        "error": error
    }))
}

// ── the handlers ────────────────────────────────────────────────────────────

struct BrowserExec {
    runner: Arc<dyn BrowserRunner>,
}

impl Tool for BrowserExec {
    fn name(&self) -> &'static str {
        "browser_exec"
    }
    fn description(&self) -> &'static str {
        BROWSER_EXEC_DESCRIPTION
    }
    fn parameters(&self) -> Value {
        browser_exec_parameters()
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        if let Some(refusal) = missing_required_args(
            "browser_exec",
            args,
            &[("code", "code")],
            BROWSER_EXEC_VALID_PARAMS,
        ) {
            return Ok(refusal);
        }
        let code = match args.get("code") {
            None | Some(Value::Null) => {
                return Ok(crate::dispatch::tool_error(BROWSER_NO_CODE_ERROR, &[]));
            }
            Some(Value::String(code)) => code.clone(),
            Some(other) => {
                // Python crashes in `_no_code_error` on a non-str code; the
                // registry wraps the AttributeError.
                return Ok(crate::dispatch::tool_error(
                    &format!(
                        "[TOOL_ERROR] Tool execution failed: AttributeError: '{}' object has no attribute 'strip'",
                        py_type_name(other)
                    ),
                    &[],
                ));
            }
        };
        if code.trim().is_empty() {
            return Ok(crate::dispatch::tool_error(BROWSER_NO_CODE_ERROR, &[]));
        }
        if let Some(blocked) = code_url_blocked(&code) {
            return Ok(crate::dispatch::tool_error(&blocked, &[]));
        }
        let session = py_truthy_str(args.get("session"));
        if !session.is_empty() && !browser_session_name_valid(&session) {
            return Ok(crate::dispatch::tool_error(
                &format!(
                    "Invalid session name {}: use 1-64 letters, digits, dashes, or underscores (e.g. 'r7k2').",
                    py_repr(&session)
                ),
                &[],
            ));
        }
        if py_truthy_str(args.get("local")) == "True" {
            return Ok(crate::dispatch::tool_error(
                BROWSER_LOCAL_WITHOUT_CONSENT,
                &[],
            ));
        }
        let timeout = clamp_browser_timeout(args.get("timeout_s"));
        let workspace = browser_workspace_dir(ctx);
        let raw = self.runner.run(&SinkRequest {
            tool: "browser_exec",
            args: json!({
                "code": code,
                "session": session,
                "timeout_s": timeout,
                "workspace": workspace.to_string_lossy(),
            }),
        })?;
        let result = finalize_browser_run(&session, &workspace, timeout, &raw)?;
        Ok(append_unknown_args_warning(
            &result,
            "browser_exec",
            args,
            &["code", "session", "timeout_s"],
            &["local"],
            BROWSER_EXEC_VALID_PARAMS,
        ))
    }
}

struct BrowserVault {
    runner: Arc<dyn BrowserRunner>,
}

impl Tool for BrowserVault {
    fn name(&self) -> &'static str {
        "browser_vault"
    }
    fn description(&self) -> &'static str {
        BROWSER_VAULT_DESCRIPTION
    }
    fn parameters(&self) -> Value {
        browser_vault_parameters()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        if let Some(refusal) = missing_required_args(
            "browser_vault",
            args,
            &[(
                "action",
                "action (one of: list, fill, save_login, enter_code, unlock)",
            )],
            BROWSER_VAULT_VALID_PARAMS,
        ) {
            return Ok(refusal);
        }
        let action = py_truthy_str(args.get("action"));
        let result = match action.as_str() {
            "list" => BROWSER_VAULT_LIST.to_string(),
            "unlock" => browser_vault_unlock(&py_truthy_str(args.get("backend"))),
            "fill" | "save_login" | "enter_code" => {
                // Python: `target = args.get("target") or "browser"`.
                let mut target = py_truthy_str(args.get("target"));
                if target.is_empty() {
                    target = "browser".to_string();
                }
                if target != "browser" && target != "preview" {
                    vault_refusal_typed("invalid_target", "target must be 'browser' or 'preview'.")
                } else if action == "fill" {
                    browser_vault_fill_miss(&py_truthy_str(args.get("handle")))
                } else {
                    let raw = self.runner.run(&SinkRequest {
                        tool: "browser_vault",
                        args: json!({
                            "action": action,
                            "handle": py_truthy_str(args.get("handle")),
                            "label": py_truthy_str(args.get("label")),
                            "target": target,
                            "task_id": Value::Null,
                        }),
                    })?;
                    match raw.as_object() {
                        Some(_) => py_json_dumps_ascii(&raw),
                        None => {
                            return Err(BackendError::Tool(
                                "browser_vault: browser runner returned a non-object result"
                                    .to_string(),
                            ));
                        }
                    }
                }
            }
            other => vault_refusal(&format!(
                "Unknown action {}; use list, fill, save_login, enter_code or unlock.",
                py_repr(other)
            )),
        };
        Ok(append_unknown_args_warning(
            &result,
            "browser_vault",
            args,
            browser_vault_known(),
            &[],
            BROWSER_VAULT_VALID_PARAMS,
        ))
    }
}

struct VisionAnalyze {
    analyzer: Arc<dyn VisionAnalyzer>,
}

impl Tool for VisionAnalyze {
    fn name(&self) -> &'static str {
        "vision_analyze"
    }
    fn description(&self) -> &'static str {
        VISION_ANALYZE_DESCRIPTION
    }
    fn parameters(&self) -> Value {
        vision_analyze_parameters()
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<String> {
        if let Some(refusal) = missing_required_args(
            "vision_analyze",
            args,
            &[("image_url", "image_url")],
            VISION_ANALYZE_VALID_PARAMS,
        ) {
            return Ok(refusal);
        }
        // Python `_run_analysis` slices the source for a log line first:
        // numbers/objects crash with TypeError there; everything else reaches
        // the resolver, which refuses non-strings with "image_url is required".
        let source = match args.get("image_url") {
            None | Some(Value::Null) | Some(Value::Array(_)) => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => {
                return Ok(vision_error_result(&format!(
                    "'{}' object is not subscriptable",
                    py_type_name(other)
                )));
            }
        };
        let question = args.get("question").map(py_str).unwrap_or_default();
        let full_prompt = format!(
            "Fully describe and explain everything about this image, then answer the following question:\n\n{question}"
        );
        let region = args.get("region").filter(|value| !value.is_null());
        let trimmed = source.trim();

        let verdict = if trimmed.is_empty() {
            Err("image_url is required".to_string())
        } else if trimmed.starts_with("data:") {
            data_url_verdict(trimmed)
        } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            match http_source_blocked(trimmed) {
                Some(reason) => Err(reason),
                None => Ok(Sniffed::Supported("image/*")),
            }
        } else if is_unrecognized_scheme(trimmed) {
            Err(VISION_UNSUPPORTED_SCHEME.to_string())
        } else {
            path_source_verdict(trimmed, ctx)
        };
        let verdict = match verdict {
            Ok(verdict) => verdict,
            Err(exception) => return Ok(vision_error_result(&exception)),
        };
        // Unsupported formats refuse instead of baking an undecodable media
        // type into history: the native backend has no converter, so these
        // refusals are its outcome for every such source.
        match &verdict {
            Sniffed::Supported(_) => {}
            Sniffed::NeedsConversion(mime) => {
                return Ok(vision_error_result(&format!(
                    "Image format '{mime}' is not supported by the vision API and could not be converted to PNG (install Pillow for raster conversion). Convert it to PNG or JPEG and try again."
                )));
            }
            Sniffed::Svg => return Ok(vision_error_result(VISION_SVG_NO_RASTERIZER)),
            Sniffed::Heic => return Ok(vision_error_result(VISION_HEIC_NO_DECODER)),
            Sniffed::Avif => return Ok(vision_error_result(VISION_AVIF_NO_DECODER)),
            Sniffed::Unknown => return Ok(vision_error_result(VISION_NOT_AN_IMAGE)),
        }
        if let Some(region) = region {
            if !region_shape_ok(region) {
                return Ok(vision_error_result(VISION_REGION_SHAPE));
            }
        }
        let raw = self.analyzer.analyze(&SinkRequest {
            tool: "vision_analyze",
            args: json!({
                "prompt": full_prompt,
                "image_url": source,
                "region": region.cloned().unwrap_or(Value::Null),
                "model": Value::Null,
            }),
        })?;
        let result = finalize_vision(&raw)?;
        Ok(append_unknown_args_warning(
            &result,
            "vision_analyze",
            args,
            &["image_url", "question", "region"],
            &[],
            VISION_ANALYZE_VALID_PARAMS,
        ))
    }
}

/// Python `image_source._SCHEME_RE` (`^[A-Za-z][A-Za-z0-9+.\-]*://`): any
/// explicit scheme except `file://` is an unrecognized image source.
fn is_unrecognized_scheme(source: &str) -> bool {
    let Some(scheme_end) = source.find("://") else {
        return false;
    };
    if source.to_lowercase().starts_with("file://") {
        return false;
    }
    let scheme = &source[..scheme_end];
    let mut chars = scheme.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '.' || c == '-')
        && scheme_end >= 3
        && source.as_bytes().get(scheme_end) == Some(&b':')
        && source.as_bytes().get(scheme_end + 1) == Some(&b'/')
        && source.as_bytes().get(scheme_end + 2) == Some(&b'/')
}

// ── F4-Tools batches F + G — cronjob / skill tools ──────────────────────────
// Schemas are byte-for-byte recordings of `get_tool_definitions(skip_tool_search_assembly=True)`
// (the cronjob script hint is pinned to the default display home at record time).
// Every side effect sits behind the shared `CommandSink`: the cron store/scheduler
// and the skill scanner/catalog/approval gate are Python services the native
// backend cannot run, so `Registry::builtin` wires `no_executor` and these tools
// fail closed rather than touching a real ~/.hermes or spawning a scheduler.
// The handlers own the model-facing serialization: cron success uses Python's
// `_dumps` (indent=2, ensure_ascii=True), cron errors and all three skill tools
// use the flat `ensure_ascii=False` form of `json.dumps`.
//
// Documented parity gaps (live seams that stay in the Python sinks): cron store
// reads/writes and scheduler registration, job resolution and gateway liveness
// probes, manual run/cancel/heartbeat/delivery, skill catalog scanning and
// precedence, the file-writing skill_manage helpers, frontmatter parsing,
// readiness/env capture, security scanning, approval staging, ledger/usage
// telemetry and view dedup.

const CRONJOB_DESCRIPTION: &str = r#"Schedule recurring or one-off agent tasks (cron jobs): create, list, edit, run. action='create' schedules a job from a prompt and/or skills; 'list' inspects jobs; 'update'/'pause'/'resume'/'remove' manage one by job_id (always list first — never guess job IDs); 'run' fires a job immediately in the BACKGROUND (returns a handle at once, outcome re-enters the conversation when done — do not wait or poll; optional 'prompt' adds transient context for that fire only); 'cancel' stops a job's LIVE run without touching its schedule (a no-op when nothing is in flight).

Jobs run in a fresh session with no current-chat context, so prompts must be self-contained, and the agent's FINAL RESPONSE is what gets delivered — cron runs are autonomous and cannot ask questions. Jobs run on the main agent model (whatever `hermes model` is set to when they fire) unless the user pins one. Prefer updating an existing job over creating near-duplicates."#;

fn cronjob_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "paused": {"type": "boolean", "description": "Create only: persist disabled atomically. Resume to schedule; explicit run remains available. Default false."},
            "paused_reason": {"type": "string", "description": "Create only: auditable reason; requires paused=true."},
            "action": {"type": "string", "description": "One of: create, list, update, pause, resume, remove, run, cancel. When action=create, the 'schedule' and 'prompt' fields are REQUIRED."},
            "job_id": {"type": "string", "description": "Required for update/pause/resume/remove/run/cancel."},
            "pinned": {"type": "boolean", "description": "For create/update. ONLY set when the user explicitly asks to pin (or unpin) a job's model. pinned=true locks the CURRENT main agent model (and its provider) onto the job so later `hermes model` / `/model` changes never touch it; pinned=false releases the lock so the job follows the main agent model again. Never set it on your own initiative: by default jobs follow the main model."},
            "prompt": {"type": "string", "description": "For create/update: the full self-contained prompt (when it runs goes in 'schedule'; data windows like 'since yesterday' stay here; paired with any skills as the task instruction). For run: optional transient context for that single fire (never persisted)."},
            "schedule": {"type": "string", "description": "REQUIRED for create. Schedule forms: (1) recurring interval — '30m', 'every 2h', 'every hour' (EVERY 30 minutes / 2 hours / hour, forever by default); (2) explicit one-shot by duration — 'in 30m', 'in 2h' (fires ONCE that far from now; use this for 'remind me in N minutes' — do NOT hand-compute an absolute timestamp); (3) natural day/time — 'every monday 9am', 'weekdays at 9am', 'every day at 9am' (recurring weekly/daily); (4) cron syntax — '0 9 * * *' (daily 9am); (5) absolute one-shot — ISO timestamp '2026-06-01T09:00:00'."},
            "name": {"type": "string", "description": "Optional human-friendly name"},
            "repeat": {"type": "integer", "description": "Optional repeat count. Omit for defaults (once for one-shot, forever for recurring)."},
            "deliver": {"type": "string", "description": r#"Where the job's output is POSTED as a one-way message (the job itself always runs in a fresh session with no chat context). Omit to address the chat/topic this job was created from. Otherwise: 'local' (save only, no delivery), 'all' (every connected home channel, resolved at fire time), 'bot-chat' or 'bot-chat:<profile>' (inject into a Bot Chat as a real message), 'room:<room_id>' (post into a Bot Mode Group Chat; it starts a round only for members the output @mentions), or platform:chat_id:thread_id (e.g. 'telegram:-1001234567890:17585'). Comma-combine like 'origin,all'. From a local chat (CLI, TUI or Desktop) the default writes the result into that chat's history as a note, seen when the chat is reopened and by its next turn, not as a live message."#},
            "failure_deliver": {"type": "string", "description": "Optional override target for FAILURE notices only (same grammar as deliver). When set, engine failure/interruption notices go here instead of the deliver target; 'local' suppresses them entirely (state still recorded in cron list/run history). Use for jobs delivering into shared channels where failure noise is unwanted. Omit = failures follow deliver (default). On update, '' clears."},
            "skills": {"type": "array", "items": {"type": "string"}, "description": "Optional ordered skill names loaded before the cron prompt. On update, [] clears."},
            "catch_up": {"type": "boolean", "description": "Runs missed while the machine was off: true = run once on return, false = skip. Omit for the default (recurring run once, one-shots skip)."},
            "wrap_response": {"type": "string", "enum": ["on", "off", "inherit"], "description": "Per-job override for the 'Cronjob Response: <name>' header and 'To stop or manage this job...' footer around delivered output. 'on' wraps; 'off' delivers the raw output verbatim (useful for briefings meant to read clean); 'inherit' removes an override so the job follows the global cron.wrap_response again. Omit to leave it unchanged (a new job inherits)."},
            "script": {"type": "string", "description": "Optional script run each tick; stdout is injected into the agent's prompt as context (with no_agent=True the script IS the job). Relative paths resolve under ~/.hermes/scripts/; .sh/.bash via bash, else Python. On update, '' clears."},
            "monitor": {"type": "string", "description": "Optional change-detector that gates the agent: an http(s) URL (fetched each tick) or a script path (same rules as `script`, run each tick) — cheap, no LLM. Output identical to the previous tick skips the agent run entirely; changed output wakes the agent with a diff injected into the prompt. First tick always runs (baseline). Output must be deterministic (no timestamps) or every tick looks changed. Incompatible with no_agent. On update, '' clears."},
            "no_agent": {"type": "boolean", "default": false, "description": "True = no LLM: the scheduler runs `script` (required) on schedule and delivers its stdout verbatim; empty stdout sends nothing (watchdog pattern). Use for script-only pings with fixed output; keep False for anything needing reasoning."},
            "context_from": {"type": "array", "items": {"type": "string"}, "description": "Optional job ID(s) whose most recent completed output is injected as context each run — chains jobs (A collects, B processes). For a job's OWN previous output prefer `continuity`. On update, [] clears."},
            "continuity": {"type": "boolean", "description": "True = each run sees the job's own previous output, so it can dedupe and continue where it left off (scouts, monitors, incremental digests). Default false. On update, false turns it off."},
            "enabled_toolsets": {"type": "array", "items": {"type": "string"}, "description": r#"Optional toolset names to restrict the job's agent to (e.g. ["web", "terminal"]) — cuts token overhead. Infer from the prompt. Omit for all default tools. [] = an explicit zero-tool allowlist (the job's agent gets no toolsets, MCP servers included unless named); it is preserved as [], never widened back to the default."#},
            "workdir": {"type": "string", "description": "Optional absolute existing path to run the job from: injects that directory's AGENTS.md/context files and anchors terminal/file tools there. On update, '' clears."},
            "timezone": {"type": "string", "description": "Optional IANA zone (e.g. 'America/New_York') the cron expression is read in, instead of the profile's. On update, '' clears."},
            "attach_to_session": {"type": "boolean", "description": r#"True = the job's delivery is CONTINUABLE — the user can reply and the agent has the brief in context (threads on thread-capable platforms, mirrored into the DM elsewhere). Use for conversational recurring jobs (briefings); leave unset for fire-and-forget alerts. Scope: the job's own conversation only — the origin chat, the home-channel fallback when deliver='origin' captured no origin (script-created jobs), a user-written bare platform target (deliver='slack' — that platform's home channel), or the job's single explicit platform:chat target (this flag is the only way to attach an explicit target). Broadcast targets are never attached; no effect when deliver='local'."#}
        },
        "required": ["action"]
    })
}

/// `cronjob()`'s preserved ordering: jobless actions run directly; every other
/// action resolves the job reference first, so a missing `job_id` is reported
/// before any sink call (and before the unknown-action check).
struct CronjobManage {
    sink: CommandSink,
}
impl Tool for CronjobManage {
    fn name(&self) -> &'static str {
        "cronjob_manage"
    }
    fn description(&self) -> &'static str {
        CRONJOB_DESCRIPTION
    }
    fn parameters(&self) -> Value {
        cronjob_parameters()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if action != "create" && action != "list" {
            let job_id = args
                .get("job_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if job_id.is_empty() {
                return Ok(crate::dispatch::tool_error(
                    &format!("job_id is required for action '{action}'"),
                    &[("success", Value::Bool(false))],
                ));
            }
        }
        let raw = (self.sink)(&SinkRequest {
            tool: "cronjob_manage",
            args: args.clone(),
        })?;
        if !raw.is_object() {
            return Err(BackendError::Tool(
                "cronjob_manage: sink returned a non-object result".to_string(),
            ));
        }
        // `_dumps` (all success actions) vs `tool_error` (refusals).
        if raw.get("error").is_some() {
            Ok(py_json_dumps_utf8(&raw))
        } else {
            Ok(py_json_dumps_ascii_indent2(&raw))
        }
    }
}

fn skill_manage_parameters() -> Value {
    let old_string = json!({"type": "string", "description": "Text to find (same matching semantics as the patch tool)."});
    let new_string =
        json!({"type": "string", "description": "Replacement; empty string deletes the match."});
    let file_path = json!({"type": "string", "description": r#"Path RELATIVE to the skill's own directory, e.g. 'references/api.md' — no leading slash, never absolute; first segment references/, templates/, scripts/, or assets/."#});
    // Python `_op_schema`: per-action branch, additionalProperties:false, and
    // `required` = name + action + the action's own slots, in that order.
    fn op(action: &str, props: Vec<(&str, Value)>, required: &[&str]) -> Value {
        let mut object = Map::new();
        object.insert("type".to_string(), Value::String("object".to_string()));
        object.insert("additionalProperties".to_string(), Value::Bool(false));
        let mut properties = Map::new();
        properties.insert("name".to_string(), json!({"type": "string"}));
        properties.insert(
            "action".to_string(),
            json!({"type": "string", "enum": [action]}),
        );
        for (key, value) in props {
            properties.insert(key.to_string(), value);
        }
        object.insert("properties".to_string(), Value::Object(properties));
        object.insert(
            "required".to_string(),
            Value::Array(
                std::iter::once("name")
                    .chain(std::iter::once("action"))
                    .chain(required.iter().copied())
                    .map(|key| Value::String(key.to_string()))
                    .collect(),
            ),
        );
        Value::Object(object)
    }
    json!({
        "type": "object",
        "properties": {
            "operations": {
                "type": "array",
                "description": "Ordered ops (a single edit is a list of one); each names its target skill (lowercase, hyphens/underscores, max 64 chars). Each action is its own shape; another action's text slot is invalid.",
                "items": {"anyOf": [
                    op("create", vec![
                        ("content", json!({"type": "string", "description": "Full SKILL.md text (YAML frontmatter + markdown body)."})),
                        ("category", json!({"type": "string", "description": "Optional category subdir (e.g. 'devops')."})),
                    ], &["content"]),
                    op("patch", vec![
                        ("old_string", old_string.clone()),
                        ("new_string", new_string.clone()),
                        ("replace_all", json!({"type": "boolean", "description": "Replace all occurrences (default false)."})),
                        ("file_path", json!({"type": "string", "description": "Optional supporting file (write_file's shape); default SKILL.md."})),
                    ], &["old_string", "new_string"]),
                    op("patch", vec![
                        ("content", json!({"type": "string", "description": "Full SKILL.md rewrite (REPLACES the whole file; last resort — read it via skill_view() first)."})),
                    ], &["content"]),
                    op("write_file", vec![
                        ("file_path", file_path.clone()),
                        ("file_content", json!({"type": "string", "description": "Full text of the supporting file."})),
                    ], &["file_path", "file_content"]),
                    op("remove_file", vec![
                        ("file_path", json!({"type": "string", "description": "Supporting file (write_file's shape)."})),
                    ], &["file_path"]),
                    op("delete", vec![
                        ("absorbed_into", json!({"type": "string", "description": "Curator consolidation only: umbrella skill that absorbed this one (must exist)."})),
                    ], &[]),
                ]}
            }
        },
        "required": ["operations"]
    })
}

const SKILL_MANAGE_DESCRIPTION: &str = "Create, update or delete skills: your procedural memory for recurring tasks. The operations apply atomically — any failure rolls every touched skill back. Ops: create (lands in the profile's skills directory or configured skills.create_dir; must precede that skill's other ops), patch (targeted old_string/new_string fix — preferred), write_file/remove_file (supporting files), delete (sole op only). Existing skills are modified wherever they live. Description: max 60 chars, 'Use when <trigger>. <behavior>.', never the category name (the index shows it). Write lessons, not logs: imperative rule + why, no PR numbers/dates/incident narration, one rule per lesson, references/ named by topic (extend before adding). skill_view() shows format conventions.";

/// Shared finalizer for the three skill tools: Python `_json` / `json.dumps(...,
/// ensure_ascii=False)` with default separators, in the sink's key order.
fn skill_result(tool: &str, raw: Value) -> Result<String> {
    if !raw.is_object() {
        return Err(BackendError::Tool(format!(
            "{tool}: sink returned a non-object result"
        )));
    }
    Ok(py_json_dumps_utf8(&raw))
}

struct SkillManage {
    sink: CommandSink,
}
impl Tool for SkillManage {
    fn name(&self) -> &'static str {
        "skill_manage"
    }
    fn description(&self) -> &'static str {
        SKILL_MANAGE_DESCRIPTION
    }
    fn parameters(&self) -> Value {
        skill_manage_parameters()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let raw = (self.sink)(&SinkRequest {
            tool: "skill_manage",
            args: args.clone(),
        })?;
        skill_result("skill_manage", raw)
    }
}

struct SkillView {
    sink: CommandSink,
}
impl Tool for SkillView {
    fn name(&self) -> &'static str {
        "skill_view"
    }
    fn description(&self) -> &'static str {
        "Load a skill's SKILL.md, or one of its linked references, templates or scripts. The first call returns SKILL.md plus a 'linked_files' dict; call again with file_path to read one."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "The skill name (use skills_list to see available skills). For plugin-provided skills, use the qualified form 'plugin:skill'."},
                "file_path": {"type": "string", "description": "OPTIONAL: Path to a linked file within the skill (e.g., 'references/api.md', 'templates/config.yaml', 'scripts/validate.py'). Omit to get the main SKILL.md content."}
            },
            "required": ["name"]
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let raw = (self.sink)(&SinkRequest {
            tool: "skill_view",
            args: args.clone(),
        })?;
        skill_result("skill_view", raw)
    }
}

struct SkillsList {
    sink: CommandSink,
}
impl Tool for SkillsList {
    fn name(&self) -> &'static str {
        "skills_list"
    }
    fn description(&self) -> &'static str {
        "List available skills (name + description). Use skill_view(name) to load full content."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "category": {"type": "string", "description": "Optional category filter to narrow results"}
            },
            "required": []
        })
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        let raw = (self.sink)(&SinkRequest {
            tool: "skills_list",
            args: args.clone(),
        })?;
        skill_result("skills_list", raw)
    }
}

// ── F4-Tools batch H — kanban ─────────────────────────────────────────────────
// The 14 catalogued `kanban_*` tools share one `KanbanStore` seam. Every board
// read/write goes through it: an in-memory fake supplies deterministic rows in
// parity tests, and the production default fails closed with a typed error
// instead of touching a real ~/.hermes or board file. Schemas and the recorded
// result bytes are frozen from the pinned Python (migration/fixtures/kanban.json).
//
// Documented parity gaps (live seams stay in the Python board/dispatcher):
// worker-identity gates (HERMES_KANBAN_*), redaction/metadata merge, goal-judge
// gates, SSRF URL download, auto-subscribe, parent-gate/block-kind re-kind logic
// and every multi-query finalization (e.g. `_ok_landed`'s run/task lookups).
// Those side effects are owned by the injected store; the handler ports the
// deterministic validation surface plus schema and output bytes.

/// One injected kanban backend call. `tool` is the registered name; `args` are
/// the already-coerced call arguments.
#[derive(Debug, Clone)]
pub struct KanbanRequest {
    pub tool: &'static str,
    pub args: Value,
}

/// The single seam every kanban handler uses for board access.
pub trait KanbanStore: Send + Sync {
    fn call(&self, request: &KanbanRequest) -> Result<Value>;
}

/// Production default: no board executor is wired into the native backend, so
/// every side effect fails closed with a typed error. Never creates a board.
pub struct NoKanbanStore;
impl KanbanStore for NoKanbanStore {
    fn call(&self, request: &KanbanRequest) -> Result<Value> {
        Err(BackendError::Tool(format!(
            "{}: no kanban backend configured; native kanban side effects are not implemented",
            request.tool
        )))
    }
}

/// Parity-test adapter: routes the kanban request through the shared command
/// sink, which a test replaces with an in-memory fake.
struct SinkKanbanStore {
    sink: CommandSink,
}
impl KanbanStore for SinkKanbanStore {
    fn call(&self, request: &KanbanRequest) -> Result<Value> {
        (self.sink)(&SinkRequest {
            tool: request.tool,
            args: request.args.clone(),
        })
    }
}

/// Frozen schema (description, parameters) for one catalogued kanban tool.
/// The `json!` literals are generated from the pinned Python definitions.
fn kanban_schema(name: &str) -> (&'static str, Value) {
    match name {
        "kanban_attach" => (
            r######"Attach a file to a task by passing its bytes inline (base64). Use for genuine file artifacts the next worker or a human should be able to download — generated reports, images, exports. The file is stored as a real attachment (not a comment link) under the task's attachments dir, capped at 25 MB. Prefer kanban_attach_url when you only have a URL."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"filename"######: {r######"type"######: r######"string"######, r######"description"######: r######"File name to store it under (e.g. 'report.pdf'). Directory components are stripped; only the leaf is kept."######}, r######"content_base64"######: {r######"type"######: r######"string"######, r######"description"######: r######"The file contents, base64-encoded. Max 25 MB decoded."######}, r######"content_type"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional MIME type (e.g. 'application/pdf')."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"filename"######, r######"content_base64"######]}),
        ),
        "kanban_attach_url" => (
            r######"Attach a file to a task by URL (Hermes downloads it server-side, max 25 MB). Use when you have a link rather than the bytes. Only http/https URLs are accepted."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"url"######: {r######"type"######: r######"string"######, r######"description"######: r######"http(s) URL to fetch and store."######}, r######"filename"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional name to store it under. Defaults to the URL path's leaf component."######}, r######"content_type"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional MIME type override. Defaults to the Content-Type the server returns."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"url"######]}),
        ),
        "kanban_attachments" => (
            r######"List a task's attached files, with the absolute on-disk path you can read. Rows carry id, filename, content_type, size and uploader."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: []}),
        ),
        "kanban_block" => (
            r######"Stop work on this task and route it according to WHY you're stuck. Set ``kind`` to say which: 'dependency' (waiting on another task — goes to todo and auto-resumes when that task finishes, no human needed), 'needs_input' (you need a human decision/answer), 'capability' (a hard wall: no access, missing credentials, an action no agent can do), or 'transient' (a flaky failure that may clear). ``reason`` is shown to the human on the board. If a task keeps getting unblocked and re-blocked for the same reason, it is auto-escalated to triage. Use for genuine blockers only — don't block on things you can resolve yourself."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"reason"######: {r######"type"######: r######"string"######, r######"description"######: r######"What you need answered or what stopped you, in one or two sentences. Don't paste the whole conversation; the human has the board and can ask follow-ups via comments."######}, r######"kind"######: {r######"type"######: r######"string"######, r######"enum"######: [r######"dependency"######, r######"needs_input"######, r######"capability"######, r######"transient"######], r######"description"######: r######"Why you're blocked. 'dependency' waits in todo and resumes automatically when an incomplete parent finishes; if no parent is open it is recorded as needs_input instead. The others surface to a human. Omit only if none apply."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"reason"######]}),
        ),
        "kanban_comment" => (
            r######"Append a comment to a task's thread. Use for durable notes that should outlive this run (questions for the next worker, partial findings, rationale). Ephemeral reasoning doesn't belong here — use your normal response instead."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. Required (may be your own task or another's — comment threads are per-task). Outside a dispatcher-spawned worker there is no default; use kanban_list to discover ids."######}, r######"body"######: {r######"type"######: r######"string"######, r######"description"######: r######"Markdown-supported comment body."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"task_id"######, r######"body"######]}),
        ),
        "kanban_complete" => (
            r######"Mark your current task done with a structured handoff for others. Prefer ``summary`` for a human-readable 1-3 sentence description of what you did; put machine-readable facts in ``metadata`` (changed_files, tests_run, decisions, findings, etc). At least one of ``summary`` or ``result`` is required. If you created new tasks via ``kanban_create`` during this run, list their ids in ``created_cards`` — the kernel verifies them so phantom references are caught before they leak into downstream automation. If you produced deliverable files (charts, PDFs, spreadsheets, generated images), list their absolute paths in ``artifacts`` — the gateway notifier will upload them as native attachments to the human who subscribed to the task, so the deliverable lands in their chat alongside the summary instead of being a path they have to fetch by hand."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"summary"######: {r######"type"######: r######"string"######, r######"description"######: r######"Human-readable handoff, 1-3 sentences. Appears in Run History on the dashboard and in downstream workers' context."######}, r######"metadata"######: {r######"type"######: r######"object"######, r######"description"######: r######"Free-form dict of structured facts about this attempt — {"changed_files": [...], "tests_run": 12, "findings": [...]}. Surfaced to downstream workers alongside ``summary``."######, r######"properties"######: {}, r######"required"######: []}, r######"result"######: {r######"type"######: r######"string"######, r######"description"######: r######"Short result log line (legacy field, maps to task.result). Use ``summary`` instead when possible; this exists for compatibility with callers that still set --result on the CLI."######}, r######"created_cards"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"Optional structured manifest of task ids you created via ``kanban_create`` during this run. The kernel verifies each id exists and was created by this worker's profile; any phantom id blocks the completion with an error listing what went wrong (auditable in the task's events). Only list ids you got back from a successful ``kanban_create`` call — do not invent or remember ids from prose. Omit the field if you did not create any cards."######}, r######"artifacts"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"Optional list of absolute paths to deliverable files you produced during this run — generated charts, PDFs, spreadsheets, images, archives. Examples: ["~/.hermes/cache/scratch/q3-revenue.png", "~/.hermes/cache/scratch/report.pdf"]. The gateway notifier uploads each path as a native attachment to the subscribed chat (images embed inline, everything else uploads as a file) so the deliverable lands with the completion notification. Skip intermediate scratch files and references that are not the deliverable. The path must exist on disk at completion. Files inside a managed scratch workspace are copied to durable task attachments before cleanup; a missing declared scratch artifact keeps the task in-flight so you can fix the path and retry."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: []}),
        ),
        "kanban_create" => (
            r######"Create a kanban task, optionally a child of the current one (via ``parents``). Used by orchestrator workers to fan out — decompose work into child tasks with specific assignees, link them into a pipeline, then complete your own task. The dispatcher picks up the new tasks on its next tick and spawns the assigned profiles."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"title"######: {r######"type"######: r######"string"######, r######"description"######: r######"Short task title (required)."######}, r######"assignee"######: {r######"type"######: r######"string"######, r######"description"######: r######"Profile name that should execute this task (e.g. 'researcher-a', 'reviewer', 'writer'). Required — tasks without an assignee are never dispatched."######}, r######"body"######: {r######"type"######: r######"string"######, r######"description"######: r######"Opening post: full spec, acceptance criteria, links. The assigned worker reads this as part of its context."######}, r######"parents"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"Parent task ids. The new task stays in 'todo' until every parent reaches 'done'; then it auto-promotes to 'ready'. Typical fan-in: list all the researcher task ids when creating a synthesizer task."######}, r######"tenant"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional namespace for multi-project isolation. Defaults to HERMES_TENANT env if set."######}, r######"priority"######: {r######"type"######: r######"integer"######, r######"description"######: r######"Dispatcher tiebreaker. Higher = picked sooner when multiple ready tasks share an assignee."######}, r######"workspace_kind"######: {r######"type"######: r######"string"######, r######"enum"######: [r######"scratch"######, r######"dir"######, r######"worktree"######], r######"description"######: r######"Workspace flavor: 'scratch' (fresh tmp dir, default), 'dir' (shared directory, requires absolute workspace_path), 'worktree' (git worktree)."######}, r######"workspace_path"######: {r######"type"######: r######"string"######, r######"description"######: r######"Absolute path for 'dir' or 'worktree' workspace. Relative paths are rejected at dispatch."######}, r######"project"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional project id or slug to link the task to. When set, the task becomes a git worktree under the project's primary repo with a deterministic branch (project slug + task id), instead of a random branch."######}, r######"triage"######: {r######"type"######: r######"boolean"######, r######"description"######: r######"If true, task lands in 'triage' instead of 'todo' — a specifier profile is expected to flesh out the body before work starts."######}, r######"idempotency_key"######: {r######"type"######: r######"string"######, r######"description"######: r######"If a non-archived task with this key already exists, return that task's id instead of creating a duplicate. Useful for retry-safe automation."######}, r######"max_runtime_seconds"######: {r######"type"######: r######"integer"######, r######"description"######: r######"Per-task runtime cap. When exceeded, the dispatcher SIGTERMs the worker and re-queues the task with outcome='timed_out'."######}, r######"initial_status"######: {r######"type"######: r######"string"######, r######"enum"######: [r######"running"######, r######"blocked"######], r######"description"######: r######"Initial card status. Use 'blocked' for tasks that require immediate human ops (R3 gate) to skip the brief running-to-blocked transition. Defaults to 'running', which preserves the usual dispatch path."######}, r######"skills"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"Skill names to force-load into the dispatched worker. The kanban lifecycle is already injected automatically; use this to pin a task to a specialist context — e.g. ['translation'] for a translation task, ['github-code-review'] for a reviewer task. The names must match skills installed on the assignee's profile."######}, r######"goal_mode"######: {r######"type"######: r######"boolean"######, r######"description"######: r######"Run the dispatched worker in a goal loop. When true, after each turn an auxiliary judge checks the worker's response against this card's title/body; if the work isn't done and budget remains, the worker keeps going in the same session until the judge agrees it's complete (or the goal-turn budget is exhausted, which blocks the task for human review). Use this for open-ended cards where one shot rarely finishes the work. Defaults to false (classic single-shot worker)."######}, r######"completion_contract"######: {r######"type"######: r######"string"######, r######"description"######: r######"Declare at creation: local-only (default), OWNER/REPO for PR publication, or an exact GitHub PR URL. PR tasks cannot complete until repository-required exact-head CI passes. On publication pass metadata.published_pr."######}, r######"goal_max_turns"######: {r######"type"######: r######"integer"######, r######"description"######: r######"Turn budget for goal_mode workers. Caps how many continuation turns the worker may take before the task is blocked for review. Ignored unless goal_mode is true. Defaults to the goal-engine default (20)."######}, r######"model"######: {r######"type"######: r######"string"######, r######"description"######: r######"Pin the dispatched worker to this model instead of the assignee profile's configured model. Use the exact model name the target provider expects. Omit to use the profile default."######}, r######"provider"######: {r######"type"######: r######"string"######, r######"description"######: r######"Provider the 'model' belongs to (e.g. 'openrouter', 'anthropic', 'nous'). Set this whenever the model is not from the assignee profile's configured provider — a model name alone is resolved against the profile's provider and will fail if it belongs to a different one. Requires 'model'."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"title"######, r######"assignee"######]}),
        ),
        "kanban_heartbeat" => (
            r######"Signal you're still alive during a long operation (training, encoding, crawls). Call every few minutes so humans see liveness separately from PID checks. Pure side effect — no work changes."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"note"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional short note describing current progress. Shown in the event log."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: []}),
        ),
        "kanban_link" => (
            r######"Add a parent→child dependency edge after both tasks already exist. The child won't promote to 'ready' until all parents are 'done'. Cycles and self-links are rejected. A running child is rejected unless the active owning worker is linking its own card for a dependency handoff."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"parent_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Parent task id."######}, r######"child_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Child task id."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"parent_id"######, r######"child_id"######]}),
        ),
        "kanban_list" => (
            r######"List Kanban task summaries so an orchestrator can discover work to route. Supports the same core filters as the CLI: assignee, status, tenant, include_archived, and limit. Returns compact rows with ids, title, status, assignee, priority, parent/child ids, and counts. Bounded to 50 rows by default, 200 max, with truncation metadata. Also recomputes ready tasks before listing, matching the CLI. Orchestrator-only — dispatcher-spawned task workers never see this tool."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"assignee"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional assignee/profile filter."######}, r######"status"######: {r######"type"######: r######"string"######, r######"enum"######: [r######"triage"######, r######"todo"######, r######"scheduled"######, r######"ready"######, r######"running"######, r######"blocked"######, r######"review"######, r######"done"######, r######"archived"######], r######"description"######: r######"Optional task status filter."######}, r######"tenant"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional tenant/project namespace filter."######}, r######"include_archived"######: {r######"type"######: r######"boolean"######, r######"description"######: r######"Include archived tasks. Defaults to false."######}, r######"limit"######: {r######"type"######: r######"integer"######, r######"description"######: r######"Optional maximum rows to return (default 50, max 200)."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: []}),
        ),
        "kanban_request_changes" => (
            r######"Reviewer verdict: send the task back to its implementer with required changes. This closes the review run, reapplies parent dependency gating, and requeues the task without using block-loop accounting. Only use from a task claimed from the review column; use kanban_block only for a genuine external blocker."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"reason"######: {r######"type"######: r######"string"######, r######"description"######: r######"Specific, actionable changes the implementer must make before requesting another review."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"reason"######]}),
        ),
        "kanban_request_review" => (
            r######"Hand a finished, self-verified task to a human or reviewer before it is done. Moves the task to the 'review' column and notifies the subscriber. Unlike ``kanban_block`` this is NOT a blocker — it never counts toward unblock-loop detection, so a task can cycle through review across follow-ups without ever being falsely escalated to triage. Use this instead of blocking with a free-form 'review-required:' reason."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"summary"######: {r######"type"######: r######"string"######, r######"description"######: r######"What was implemented and how it was verified, in one or two sentences — shown to the reviewer. Don't paste the whole diff; the reviewer has the board and the PR."######}, r######"reviewer"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional reviewer profile. When provided, the task is reassigned to that profile before review dispatch."######}, r######"metadata"######: {r######"type"######: r######"object"######, r######"description"######: r######"Optional structured handoff facts for the reviewer, such as changed_files, tests_run, commit, or decisions."######, r######"additionalProperties"######: true, r######"properties"######: {}, r######"required"######: []}, r######"artifacts"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"Optional list of absolute paths to deliverable files this handoff names — generated charts, PDFs, spreadsheets, images, archives. Examples: ['~/.hermes/cache/scratch/q3-revenue.png', '~/.hermes/cache/scratch/report.pdf']. A review handoff is the last implementer transition, so the kernel copies these into the task's durable attachments before the reviewer's completion cleans the scratch workspace up, and the gateway notifier uploads them as native attachments to the subscribed chat. A missing declared scratch artifact keeps the task in place so you can fix the path and retry."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"summary"######]}),
        ),
        "kanban_show" => (
            r######"Read a task's full state: body, assignee, parent handoffs, attempts, comments. It also carries the title and recent events. Use this to (re)orient yourself before starting work, especially on retries. The response includes a pre-formatted ``worker_context`` string suitable for inclusion verbatim in your reasoning. Outside a dispatcher-spawned worker there is no default task: a bare call returns a pointer to ``kanban_list`` instead of task state."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Task id. If omitted, defaults to HERMES_KANBAN_TASK from the env — the task the dispatcher spawned you to work on. That default only exists for a dispatcher-spawned worker; any other caller has no default and must pass an explicit task_id (use kanban_list to discover ids)."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: []}),
        ),
        "kanban_unblock" => (
            r######"Unblock a Kanban task. It moves to ready when all parents are done, or todo while any parent remains open. Orchestrator-only — only profiles with the kanban toolset can unblock routed work; dispatcher-spawned task workers never see this tool."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"task_id"######: {r######"type"######: r######"string"######, r######"description"######: r######"Blocked task id to move to ready or parent-gated todo."######}, r######"board"######: {r######"type"######: r######"string"######, r######"description"######: r######"Kanban board slug to target. When omitted, the call resolves the active board the usual way: HERMES_KANBAN_DB env → HERMES_KANBAN_BOARD env → the 'current' symlink under the kanban home → 'default'. Pass an explicit slug only when the caller (e.g. a Telegram routing layer) needs to override the env-pinned active board for this one call."######}}, r######"required"######: [r######"task_id"######]}),
        ),
        _ => ("", json!({"type": "object", "properties": {}})),
    }
}

/// Python's `value and str(value).strip()` truthiness, used by `_require_text`
/// and the `_check` guards the native handler reproduces locally.
fn kanban_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// A conservative base64 shape check. Python uses `base64.b64decode(validate=True)`;
/// the only observable parity case is a string with characters outside the
/// standard alphabet, which maps to binascii's "Only base64 data is allowed".
fn kanban_valid_base64(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
        && value.len() % 4 == 0
}

/// Args the Python decorator accepts but its schema deliberately omits.
fn kanban_undeclared(name: &str) -> &'static [&'static str] {
    match name {
        "kanban_create" => &["session_id", "project_id"],
        "kanban_attach_url" => &["title"],
        _ => &[],
    }
}

/// Deterministic handler-local refusals that never reach the board store.
/// Returns the finished `tool_error` string when a call must be refused.
fn validate_kanban(name: &str, args: &Value, parameters: &Value) -> Option<String> {
    let object = args.as_object();

    // `_kanban_handler` rejects unknown keys before the handler body runs.
    let mut allowed: HashSet<&str> = parameters
        .get("properties")
        .and_then(Value::as_object)
        .map(|map| map.keys().map(String::as_str).collect())
        .unwrap_or_default();
    for extra in kanban_undeclared(name) {
        allowed.insert(*extra);
    }
    let mut unknown: Vec<&str> = object
        .map(|map| {
            map.keys()
                .map(String::as_str)
                .filter(|key| !allowed.contains(key))
                .collect()
        })
        .unwrap_or_default();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        let mut properties: Vec<&str> = parameters
            .get("properties")
            .and_then(Value::as_object)
            .map(|map| map.keys().map(String::as_str).collect())
            .unwrap_or_default();
        properties.sort_unstable();
        return Some(crate::dispatch::tool_error(
            &format!(
                "{name}: unknown parameter(s): {}. Valid parameters: {}. Nothing changed.",
                unknown.join(", "),
                properties.join(", ")
            ),
            &[],
        ));
    }

    let refusal: Option<&str> = match name {
        "kanban_list" => match args.get("limit") {
            None | Some(Value::Null) => None,
            Some(value) if value.is_i64() || value.is_u64() => {
                let n = value.as_i64().unwrap_or(i64::MAX);
                if n < 1 {
                    Some("limit must be >= 1")
                } else if n > 200 {
                    Some("limit must be <= 200")
                } else {
                    None
                }
            }
            Some(_) => Some("limit must be an integer"),
        },
        "kanban_complete" => {
            if kanban_truthy(args.get("summary")) || kanban_truthy(args.get("result")) {
                None
            } else {
                Some("provide at least one of: summary (preferred), result")
            }
        }
        "kanban_block" => {
            if kanban_truthy(args.get("reason")) {
                None
            } else {
                Some("reason is required — explain what input you need")
            }
        }
        "kanban_request_review" => {
            if kanban_truthy(args.get("summary")) {
                None
            } else {
                Some(
                    "summary is required — describe what was implemented and how it was verified so the reviewer has context",
                )
            }
        }
        "kanban_request_changes" => {
            if kanban_truthy(args.get("reason")) {
                None
            } else {
                Some("reason is required — describe the changes needed")
            }
        }
        "kanban_unblock" => {
            if args
                .get("task_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                None
            } else {
                Some("task_id is required")
            }
        }
        "kanban_attachments" => {
            if args
                .get("task_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                None
            } else {
                Some(
                    "task_id is required: this session has no dispatcher-assigned task to default to. Pass an explicit task_id; discover task ids with kanban_list.",
                )
            }
        }
        "kanban_comment" => {
            if !args
                .get("task_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                Some(
                    "task_id is required: comments are per-task and this session has no dispatcher-assigned task to default to. Discover task ids with kanban_list, or pass the task id you mean.",
                )
            } else if !kanban_truthy(args.get("body")) {
                Some("body is required")
            } else {
                None
            }
        }
        "kanban_link" => {
            if kanban_truthy(args.get("parent_id")) && kanban_truthy(args.get("child_id")) {
                None
            } else {
                Some("both parent_id and child_id are required")
            }
        }
        "kanban_attach" => {
            if !kanban_truthy(args.get("filename")) {
                Some("filename is required")
            } else if !kanban_truthy(args.get("content_base64")) {
                Some("content_base64 is required")
            } else if !args
                .get("content_base64")
                .and_then(Value::as_str)
                .is_some_and(kanban_valid_base64)
            {
                Some("content_base64 is not valid base64: Only base64 data is allowed")
            } else {
                None
            }
        }
        "kanban_create" => {
            if !kanban_truthy(args.get("title")) {
                Some("title is required")
            } else if !kanban_truthy(args.get("assignee")) {
                Some(
                    "assignee is required — name the profile that should execute this task (the dispatcher will only spawn tasks with an assignee)",
                )
            } else {
                None
            }
        }
        _ => None,
    };
    refusal.map(|message| crate::dispatch::tool_error(message, &[]))
}

/// One generic kanban tool. The per-tool differences live in the frozen schema
/// and the validation table; board access always goes through `store`.
struct KanbanTool {
    name: &'static str,
    description: &'static str,
    parameters: Value,
    store: Arc<dyn KanbanStore>,
}
impl Tool for KanbanTool {
    fn name(&self) -> &'static str {
        self.name
    }
    fn description(&self) -> &'static str {
        self.description
    }
    fn parameters(&self) -> Value {
        self.parameters.clone()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        if let Some(error) = validate_kanban(self.name, args, &self.parameters) {
            return Ok(error);
        }
        let raw = self.store.call(&KanbanRequest {
            tool: self.name,
            args: args.clone(),
        })?;
        Ok(py_json_dumps_utf8(&raw))
    }
}

const KANBAN_TOOL_NAMES: [&str; 14] = [
    "kanban_attach",
    "kanban_attach_url",
    "kanban_attachments",
    "kanban_block",
    "kanban_comment",
    "kanban_complete",
    "kanban_create",
    "kanban_heartbeat",
    "kanban_link",
    "kanban_list",
    "kanban_request_changes",
    "kanban_request_review",
    "kanban_show",
    "kanban_unblock",
];

// ── F4-Tools batch H — media / search tools ──────────────────────────────────
// The eight catalogued media/search tools share one `MediaBackend` seam. Every
// generation/search side effect goes through it: a fake supplies deterministic
// result dicts in parity tests, and the production default fails closed with a
// typed error instead of calling a live API or writing a real file. Schemas and
// recorded result bytes are frozen from the pinned Python
// (migration/fixtures/media_tools.json).
//
// Documented parity gaps (live seams stay in the Python services): provider
// discovery/credentials, FAL/xAI/x_search HTTP calls and retries, TTS synthesis
// and audio delivery, aux-vision model routing, and the desktop onboarding card
// callback + DB flow (setup_beat is PARTIAL: only its local refusals are ported).

/// One injected media backend call. `tool` is the registered name; `args` are
/// the already-coerced call arguments.
#[derive(Debug, Clone)]
pub struct MediaRequest {
    pub tool: &'static str,
    pub args: Value,
}

/// The single seam every media/search handler uses for generation or search.
pub trait MediaBackend: Send + Sync {
    fn call(&self, request: &MediaRequest) -> Result<Value>;
}

/// Production default: no generation/search backend is wired into the native
/// backend, so each side effect fails closed with a typed error. Never calls a
/// network API and never writes a file outside an injected temp dir.
pub struct NoMediaBackend;
impl MediaBackend for NoMediaBackend {
    fn call(&self, request: &MediaRequest) -> Result<Value> {
        Err(BackendError::Tool(format!(
            "{}: no media backend configured; native media side effects are not implemented",
            request.tool
        )))
    }
}

/// Parity-test adapter: routes the media request through the shared command
/// sink, which a test replaces with an in-memory fake.
struct SinkMediaBackend {
    sink: CommandSink,
}
impl MediaBackend for SinkMediaBackend {
    fn call(&self, request: &MediaRequest) -> Result<Value> {
        (self.sink)(&SinkRequest {
            tool: request.tool,
            args: request.args.clone(),
        })
    }
}

/// Send + Sync-owned host call closure injected into `ClosureMediaBackend`.
pub type MediaCallFn = Arc<dyn Fn(&MediaRequest) -> Result<Value> + Send + Sync>;

/// Real `MediaBackend` over a host-owned closure (image/video generation and
/// search). No network or file write happens here; the default stays
/// `NoMediaBackend`.
pub struct ClosureMediaBackend {
    call: MediaCallFn,
}

impl ClosureMediaBackend {
    pub fn new(call: MediaCallFn) -> Self {
        Self { call }
    }
}

impl MediaBackend for ClosureMediaBackend {
    fn call(&self, request: &MediaRequest) -> Result<Value> {
        (*self.call)(request)
    }
}

/// Python `json.dumps` form each handler uses on its result dict.
#[derive(Clone, Copy)]
enum MediaFormat {
    FlatUtf8,    // json.dumps(x, ensure_ascii=False)
    Indent2Utf8, // json.dumps(x, indent=2, ensure_ascii=False)
    FlatAscii,   // json.dumps(x) — default ensure_ascii=True
}

fn media_serialize(format: MediaFormat, raw: &Value) -> String {
    match format {
        MediaFormat::FlatUtf8 => py_json_dumps_utf8(raw),
        MediaFormat::Indent2Utf8 => py_json_dumps_utf8_indent2(raw),
        MediaFormat::FlatAscii => py_json_dumps_ascii(raw),
    }
}

fn media_format(name: &str) -> MediaFormat {
    match name {
        "image_generate" | "video_analyze" => MediaFormat::Indent2Utf8,
        "video_generate" | "xai_video_edit" | "xai_video_extend" | "setup_beat" => {
            MediaFormat::FlatAscii
        }
        _ => MediaFormat::FlatUtf8,
    }
}

/// Frozen schema (description, parameters) for one catalogued media tool.
/// The `json!` literals are generated from the pinned Python definitions.
fn media_schema(name: &str) -> (&'static str, Value) {
    match name {
        "image_generate" => (
            r######"Generate or edit images (with reference images) using the configured model. Pass image_url to edit / transform an existing image. Use this rather than calling image APIs or scripts directly. Returns the result in the `image` field — a URL or an absolute file path; reference it in your response using the current platform's file-delivery convention."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"prompt"######: {r######"type"######: r######"string"######, r######"description"######: r######"The text prompt describing the desired image (text-to-image) or the edit to apply (image-to-image). Be detailed and descriptive."######}, r######"aspect_ratio"######: {r######"type"######: r######"string"######, r######"enum"######: [r######"landscape"######, r######"square"######, r######"portrait"######], r######"description"######: r######"The aspect ratio of the generated image. 'landscape' is 16:9 wide, 'portrait' is 16:9 tall, 'square' is 1:1."######, r######"default"######: r######"landscape"######}, r######"image_url"######: {r######"type"######: r######"string"######, r######"description"######: r######"Source image to edit/transform (image-to-image). A public URL or an absolute local file path from the conversation. Omit for text-to-image."######}, r######"reference_image_urls"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"maxItems"######: 9, r######"description"######: r######"Up to 9 additional reference images (style, character, or composition) guiding an edit. URLs or absolute local paths."######}, r######"upscale"######: {r######"type"######: r######"boolean"######, r######"description"######: r######"Post-generation high-resolution pass (~2x, extra cost/latency), off by default. A creative enhancer that can alter fine detail (rendered text, faces) — use only when resolution matters more than fidelity."######}}, r######"required"######: [r######"prompt"######]}),
        ),
        "setup_beat" => (
            r######"Run the first-run onboarding in this chat. Shows the card for a beat and waits for the user, then returns their answer and what to do next. beat=next shows the next beat. Pass value to record an answer they gave in words, skip to record that they skipped a beat. The build card needs options: your picks from the list its reminder gives. beat=done ends onboarding after the first build is shown and its close card is answered. Nothing here ends it early: a user who wants to stop presses Skip setup."######,
            json!({r######"type"######: r######"object"######, r######"required"######: [r######"beat"######], r######"properties"######: {r######"beat"######: {r######"type"######: r######"string"######, r######"enum"######: [r######"next"######, r######"name"######, r######"theme"######, r######"layout"######, r######"connectors"######, r######"plugins"######, r######"tour"######, r######"build"######, r######"done"######]}, r######"question"######: {r######"type"######: r######"string"######, r######"description"######: r######"Your line above the card."######}, r######"value"######: {r######"type"######: r######"string"######, r######"description"######: r######"Record an answer given in words (a name, or an option id). No card."######}, r######"skip"######: {r######"type"######: r######"boolean"######, r######"description"######: r######"They skipped this beat in words. No card."######}, r######"suggest"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"connectors only: slugs pinned as Suggested."######}, r######"options"######: {r######"type"######: r######"array"######, r######"maxItems"######: 4, r######"description"######: r######"build only: up to four picks, ids from the list."######, r######"items"######: {r######"type"######: r######"object"######, r######"required"######: [r######"id"######, r######"label"######], r######"properties"######: {r######"id"######: {r######"type"######: r######"string"######}, r######"label"######: {r######"type"######: r######"string"######, r######"maxLength"######: 32}}}}}}),
        ),
        "text_to_speech" => (
            r######"Convert text to speech audio. Returns a MEDIA: path that the platform delivers as native audio. Compatible providers render as a voice bubble on Telegram; otherwise audio is sent as a regular attachment. In CLI mode, saves to ~/voice-memos/. Voice and provider are user-configured (built-in providers like edge/openai or custom command providers under tts.providers.<name>), not model-selected."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"text"######: {r######"type"######: r######"string"######, r######"description"######: r######"The text to convert to speech. Provider-specific per-request character caps apply automatically (OpenAI 4096, xAI 15000, MiniMax 10000, ElevenLabs 5k-40k depending on model); longer input is split into ordered chunks without silent truncation."######}, r######"output_path"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional custom file path to save the audio. Defaults to <TMP>/audio_cache/<timestamp>.mp3"######}, r######"speed"######: {r######"type"######: r######"number"######, r######"description"######: r######"Playback speed multiplier. 1.0 = normal, 0.5 = very slow (language learning), 2.0 = fast. Range: 0.25-4.0. Overrides the speed configured in config.yaml."######}, r######"instructions"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional voice-design guidance: tone, emotion, pacing, accent, whispering, impressions (e.g. 'Speak in a cheerful, excited whisper'). Forwarded to the OpenAI backend (gpt-4o-mini-tts and OpenAI-compatible voice-design servers). Silently ignored by backends that don't support it."######}}, r######"required"######: [r######"text"######]}),
        ),
        "video_analyze" => (
            r######"Analyze a video from a URL or local file path using a multimodal AI model. Sends the video to a video-capable model (e.g. Gemini) for understanding. Use this for video files — for images, use vision_analyze instead. Supports mp4, webm, mov, avi, mkv, mpeg formats. Note: large videos (>20 MB) may be slow; max ~50 MB."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"video_url"######: {r######"type"######: r######"string"######, r######"description"######: r######"Video URL (http/https) or local file path to analyze."######}, r######"question"######: {r######"type"######: r######"string"######, r######"description"######: r######"Your specific question about the video. The AI will describe what happens in the video and answer your question."######}}, r######"required"######: [r######"video_url"######, r######"question"######]}),
        ),
        "video_generate" => (
            r######"Generate video from text, a still image or reference images (configured model). Pass `image_url` to animate an image or `reference_image_urls` for reference-to-video. Video edit/extend workflows are not part of this unified surface; use a dedicated provider-specific tool when one is available. The backend and model family are user-configured via `hermes tools` → Video Generation; the agent does not pick them. Long-running generations may take 30 seconds to several minutes — the call blocks until the video is ready. Returns the result in the `video` field — either an HTTP URL or an absolute file path; reference it in your response using the current platform's file-delivery convention.

No video backend is available. Calls will return an error until the user picks one via `hermes tools` → Video Generation."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"prompt"######: {r######"type"######: r######"string"######, r######"description"######: r######"Text instruction describing the desired video, motion, subject, style, camera movement, etc."######}}, r######"required"######: [r######"prompt"######]}),
        ),
        "x_search" => (
            r######"Search X (Twitter) posts, profiles and threads via xAI's built-in X Search. Read-only discovery only: use this for current discussion, reactions, or claims on public X rather than general web pages. Do not use it to post, reply, like, DM, upload media, delete, or inspect the user's authenticated X account — those require a separate authenticated X API surface outside this tool. Available when xAI credentials are configured (SuperGrok OAuth or XAI_API_KEY)."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"query"######: {r######"type"######: r######"string"######, r######"description"######: r######"What to look up on X."######}, r######"allowed_x_handles"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"Optional list of X handles to include exclusively (max 10)."######}, r######"excluded_x_handles"######: {r######"type"######: r######"array"######, r######"items"######: {r######"type"######: r######"string"######}, r######"description"######: r######"Optional list of X handles to exclude (max 10)."######}, r######"from_date"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional start date in YYYY-MM-DD format."######}, r######"to_date"######: {r######"type"######: r######"string"######, r######"description"######: r######"Optional end date in YYYY-MM-DD format."######}, r######"enable_image_understanding"######: {r######"type"######: r######"boolean"######, r######"description"######: r######"Whether xAI should analyze images attached to matching X posts."######, r######"default"######: false}, r######"enable_video_understanding"######: {r######"type"######: r######"boolean"######, r######"description"######: r######"Whether xAI should analyze videos attached to matching X posts."######, r######"default"######: false}}, r######"required"######: [r######"query"######]}),
        ),
        "xai_video_edit" => (
            r######"Edit an existing video with xAI Imagine. This is separate from `video_generate` because video editing is provider-specific. `video_url` must be the public HTTPS MP4 URL from a prior Imagine result (`video` or `public_url` on files-cdn)."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"prompt"######: {r######"type"######: r######"string"######, r######"description"######: r######"Instruction for how xAI should modify the source video."######}, r######"video_url"######: {r######"type"######: r######"string"######, r######"description"######: r######"Public HTTPS MP4 URL of the source video — the `video` or `public_url` from a prior xAI Imagine result."######}}, r######"required"######: [r######"prompt"######, r######"video_url"######]}),
        ),
        "xai_video_extend" => (
            r######"Extend an existing video with xAI Imagine. This is separate from `video_generate` because video extension is provider-specific. `video_url` must be the public HTTPS MP4 URL from a prior Imagine result (`video` or `public_url` on files-cdn)."######,
            json!({r######"type"######: r######"object"######, r######"properties"######: {r######"prompt"######: {r######"type"######: r######"string"######, r######"description"######: r######"Instruction for how xAI should continue the source video."######}, r######"video_url"######: {r######"type"######: r######"string"######, r######"description"######: r######"Public HTTPS MP4 URL of the source video — the `video` or `public_url` from a prior xAI Imagine result."######}, r######"duration"######: {r######"type"######: r######"integer"######, r######"description"######: r######"Desired extension duration in seconds. xAI clamps this to its supported range."######}}, r######"required"######: [r######"prompt"######, r######"video_url"######]}),
        ),
        _ => ("", json!({"type": "object", "properties": {}})),
    }
}

const SETUP_BEATS: [&str; 9] = [
    "next",
    "name",
    "theme",
    "layout",
    "connectors",
    "plugins",
    "tour",
    "build",
    "done",
];

/// Deterministic handler-local refusals that never reach the media backend.
/// Returns the finished `tool_error` string when a call must be refused.
fn validate_media(name: &str, args: &Value) -> Option<String> {
    let field = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("").trim();
    let refusal: Option<&str> = match name {
        "text_to_speech" => {
            if field("text").is_empty() {
                // Python's tools.registry.tool_error(..., success=False) appends
                // a `success: false` key after `error`.
                return Some(crate::dispatch::tool_error(
                    "Text is required",
                    &[("success", Value::Bool(false))],
                ));
            }
            None
        }
        "image_generate" => {
            if field("prompt").is_empty() {
                Some("prompt is required for image generation")
            } else {
                None
            }
        }
        "video_generate" => {
            if field("prompt").is_empty() {
                Some("prompt is required for video generation")
            } else if args.get("operation").is_some() || args.get("video_url").is_some() {
                Some(
                    "video_generate only supports text-to-video, image-to-video, and reference-to-video; use a provider-specific tool for video edit/extend",
                )
            } else {
                None
            }
        }
        "x_search" => {
            if field("query").is_empty() {
                Some("query is required for x_search")
            } else {
                None
            }
        }
        "xai_video_edit" | "xai_video_extend" => {
            let op = if name == "xai_video_edit" {
                "edit"
            } else {
                "extend"
            };
            // The message is built below (it embeds `op`).
            if field("prompt").is_empty() {
                return Some(crate::dispatch::tool_error(
                    &format!("prompt is required for xAI video {op}"),
                    &[],
                ));
            }
            let url = field("video_url").to_ascii_lowercase();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                Some(
                    "video_url must be a public HTTPS MP4 URL (the `video`/`public_url` from a prior Imagine result)",
                )
            } else {
                None
            }
        }
        "setup_beat" => {
            if !SETUP_BEATS.contains(&field("beat")) {
                Some(
                    "beat must be one of: next, name, theme, layout, connectors, plugins, tour, build, done.",
                )
            } else {
                None
            }
        }
        _ => None,
    };
    refusal.map(|message| crate::dispatch::tool_error(message, &[]))
}

/// One generic media tool. Per-tool differences live in the frozen schema, the
/// local-validation table and the serializer; every side effect uses `backend`.
struct MediaTool {
    name: &'static str,
    description: &'static str,
    parameters: Value,
    format: MediaFormat,
    backend: Arc<dyn MediaBackend>,
}
impl Tool for MediaTool {
    fn name(&self) -> &'static str {
        self.name
    }
    fn description(&self) -> &'static str {
        self.description
    }
    fn parameters(&self) -> Value {
        self.parameters.clone()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        if let Some(error) = validate_media(self.name, args) {
            return Ok(error);
        }
        let raw = self.backend.call(&MediaRequest {
            tool: self.name,
            args: args.clone(),
        })?;
        Ok(media_serialize(self.format, &raw))
    }
}

const MEDIA_TOOL_NAMES: [&str; 8] = [
    "text_to_speech",
    "image_generate",
    "video_analyze",
    "video_generate",
    "x_search",
    "xai_video_edit",
    "xai_video_extend",
    "setup_beat",
];

// ── F4-Tools batch I — browser_cdp / desktop UI / project ─────────────────────
// The 13 catalogued browser_cdp + desktop_ui + project tools share one
// `DesktopUiBackend` seam. Every pane/CDP/store side effect goes through it: a
// fake supplies deterministic bridge results in parity tests, and the
// production default fails closed with a typed error ("no desktop UI bridge
// configured") instead of touching a real pane, browser or user home. Schemas
// and the recorded result bytes are frozen from the pinned Python
// (migration/fixtures/desktop_ui_tools.json).
//
// Documented parity gaps (live seams stay in the Python desktop gateway / CDP
// supervisor / projects DB): endpoint resolution and WS transport, CDP redaction
// and the private-page SSRF guard, the vault-secret redaction pass on preview
// results, the renderer's own validation of swatches/layouts/selectors, the
// projects DB write path (idempotent create, active pointer, session re-anchor)
// and the directory-preview filesystem check. Those live behind the injected
// bridge; the handler ports the exact schema bytes, local argument validation,
// bridge payload construction, result shapes and serialization.

/// One injected desktop-bridge call. `tool` is the registered name; `args` are
/// the normalized bridge payload (or the raw tool arguments for store-backed
/// tools).
#[derive(Debug, Clone)]
pub struct DesktopUiRequest {
    pub tool: &'static str,
    pub args: Value,
}

/// The single seam every browser/desktop-UI handler uses for side effects.
pub trait DesktopUiBackend: Send + Sync {
    fn call(&self, request: &DesktopUiRequest) -> Result<Value>;
}

/// Production default: no desktop gateway is wired into the native backend, so
/// every side effect fails closed with a typed error. Never opens a pane, never
/// talks to a browser, never reads or writes the user's home.
pub struct NoDesktopUiBackend;
impl DesktopUiBackend for NoDesktopUiBackend {
    fn call(&self, request: &DesktopUiRequest) -> Result<Value> {
        Err(BackendError::Tool(format!(
            "{}: no desktop UI bridge configured; native desktop UI side effects are not implemented",
            request.tool
        )))
    }
}

/// Parity-test adapter: routes the bridge request through the shared command
/// sink, which a test replaces with an in-memory fake.
struct SinkDesktopUiBackend {
    sink: CommandSink,
}
impl DesktopUiBackend for SinkDesktopUiBackend {
    fn call(&self, request: &DesktopUiRequest) -> Result<Value> {
        (self.sink)(&SinkRequest {
            tool: request.tool,
            args: request.args.clone(),
        })
    }
}

/// Marker in a `BackendError` that the production bridge is absent; such an
/// error is propagated (fail closed) rather than wrapped as a Python-style
/// "Failed to …" tool error.
const DESKTOP_UI_BRIDGE_MISSING: &str = "no desktop UI bridge configured";
const CDP_DOCS_URL: &str = "https://chromedevtools.github.io/devtools-protocol/";
const ANNOTATE_NO_WINDOW: &str = "No GUI window answered with a page: no preview tab is open. Open a page with open_preview first. If the pane IS open, the desktop app may be older than this backend — its bridge-unavailable error names that case.";

/// Python `str(x or "")` for optional string args (falsy -> empty).
fn desktop_ui_str(args: &Value, key: &str) -> String {
    py_truthy_str(args.get(key))
}

/// Python `args.get(key) is not None` (an explicit JSON null counts as absent).
fn desktop_ui_present(args: &Value, key: &str) -> bool {
    args.get(key).is_some_and(|value| !value.is_null())
}

/// Python `int(x)` for the integer-ish args, tolerating numeric strings.
fn desktop_ui_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Value::String(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().map(|value| value as i64)),
        Value::Bool(flag) => Some(*flag as i64),
        _ => None,
    }
}

/// Python's `if not raw` on the bridge's *raw return string*. The seam hands us
/// the parsed JSON value, so only an explicit null/empty string (the recorded
/// "no window answered" cases) is falsy; an empty JSON object/array is a
/// truthy string in practice (`passthrough_json("{}")` -> `"{}"`).
fn desktop_ui_raw_falsy(raw: &Value) -> bool {
    matches!(raw, Value::Null)
        || matches!(raw, Value::String(text) if text.is_empty())
        || matches!(raw, Value::Bool(false))
        || matches!(raw, Value::Number(number) if number.as_f64() == Some(0.0))
}

/// Map a bridge exception to Python's `tool_error(f"<prefix>{exc}")`, but
/// propagate the fail-closed "no bridge" error unchanged.
fn desktop_ui_bridge_error(prefix: &str, error: &BackendError) -> Result<String> {
    let text = match error {
        BackendError::Tool(message) => message.clone(),
        other => other.to_string(),
    };
    if text.contains(DESKTOP_UI_BRIDGE_MISSING) {
        return Err(BackendError::Tool(text));
    }
    Ok(crate::dispatch::tool_error(&format!("{prefix}{text}"), &[]))
}

/// Python `open_preview_tool._normalize_target` (the deterministic part: bare
/// domains and loopback hosts gain a scheme; paths and explicit schemes pass
/// through). Exotic host spelling is a documented PARTIAL gap.
fn desktop_ui_normalize_target(raw: &str) -> String {
    let value = raw.trim().trim_matches('`').trim();
    if value.is_empty()
        || value.contains("://")
        || value.starts_with('/')
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with('~')
        || value.starts_with("file:")
    {
        return value.to_string();
    }
    let lower = value.to_ascii_lowercase();
    let loopback = |host: &str| -> bool {
        lower
            .strip_prefix(host)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(':') || rest.starts_with('/'))
    };
    if loopback("localhost") || loopback("127.0.0.1") || loopback("0.0.0.0") || loopback("[::1]") {
        return format!("http://{value}");
    }
    let authority = lower
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    let tld_ok = authority
        .rsplit('.')
        .next()
        .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()));
    let chars_ok = !authority.is_empty()
        && authority
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_');
    if tld_ok && chars_ok {
        return format!("https://{value}");
    }
    value.to_string()
}

fn desktop_ui_schema(name: &str) -> (&'static str, Value) {
    let (description, params_json): (&str, &str) = match name {
        "browser_cdp" => (
            r###"Send a raw Chrome DevTools Protocol (CDP) command. Escape hatch for browser operations the other browser tools don't cover.

**Requires a reachable CDP endpoint.** Available when the user has run '/browser connect' to attach to a running Chrome, Brave, Chromium, or Edge browser, or when 'browser.cdp_url' is set in config.yaml. Not currently wired up for cloud backends (Browserbase, Browser Use, Firecrawl) — those expose CDP per session but live-session routing is a follow-up. If the tool is in your toolset at all, a CDP endpoint is already reachable.

**CDP method reference:** https://chromedevtools.github.io/devtools-protocol/ — use an available documentation lookup or extraction tool on a method's URL (e.g. '/tot/Page/#method-handleJavaScriptDialog') to look up parameters and return shape.

**Common patterns:**
- List tabs: method='Target.getTargets', params={}
- Handle a native JS dialog: method='Page.handleJavaScriptDialog', params={'accept': true, 'promptText': ''}, target_id=<tabId>
- Get all cookies: method='Network.getAllCookies', params={}
- Eval in a specific tab: method='Runtime.evaluate', params={'expression': '...', 'returnByValue': true}, target_id=<tabId>
- Set viewport for a tab: method='Emulation.setDeviceMetricsOverride', params={'width': 1280, 'height': 720, 'deviceScaleFactor': 1, 'mobile': false}, target_id=<tabId>

**Usage rules:**
- Browser-level methods (Target.*, Browser.*, Storage.*): omit target_id and frame_id.
- Page-level methods (Page.*, Runtime.*, DOM.*, Emulation.*, Network.* scoped to a tab): pass target_id from Target.getTargets.
- **Cross-origin iframe scope** (Runtime.evaluate inside an OOPIF, Page.* targeting a frame target, etc.): pass a frame_id from Page.getFrameTree. This routes through the CDP supervisor's live connection — the only reliable way on Browserbase where stateless CDP calls hit signed-URL expiry.
- Each stateless call (without frame_id) is independent — sessions and event subscriptions do not persist between calls. For stateful workflows, prefer the dedicated browser tools or use frame_id routing."###,
            r###"{"type":"object","properties":{"method":{"type":"string","description":"CDP method name, e.g. 'Target.getTargets', 'Runtime.evaluate', 'Page.handleJavaScriptDialog'."},"params":{"type":"object","properties":{},"additionalProperties":true,"description":"Method-specific parameters as a JSON object. Omit or pass {} for methods that take no parameters.","required":[]},"target_id":{"type":"string","description":"Optional. Target/tab ID from Target.getTargets result (each entry's 'targetId'). Use for page-level methods at the top-level tab scope. Mutually exclusive with frame_id."},"frame_id":{"type":"string","description":"Optional. Out-of-process iframe (OOPIF) frame id from Page.getFrameTree. When set, routes the call through the CDP supervisor's live session for that iframe. Essential for Runtime.evaluate inside cross-origin iframes, especially on Browserbase where fresh per-call CDP connections can't keep up with signed URL rotation. For same-origin iframes, use parent contentWindow/contentDocument from Runtime.evaluate at the top-level page instead."},"timeout":{"type":"number","default":30,"description":"Timeout in seconds (default 30, max 300)."}},"required":["method"]}"###,
        ),
        "browser_dialog" => (
            r###"Accept or dismiss a native JS dialog (alert/confirm/prompt) blocking the page.

**Workflow:** when a page is blocked by a native dialog the CDP supervisor captured, call this tool with ``action='accept'`` or ``action='dismiss'``.

**Prompt dialogs:** pass ``prompt_text`` to supply the response string. Ignored for alert/confirm/beforeunload.

**Multiple dialogs:** if more than one dialog is queued (rare — happens when a second dialog fires while the first is still open), pass ``dialog_id`` (the error lists the candidates) to disambiguate.

**Availability:** only present when a CDP endpoint is attached — a local Chromium-family browser via ``/browser connect``, or ``browser.cdp_url`` in config.yaml."###,
            r###"{"type":"object","properties":{"action":{"type":"string","enum":["accept","dismiss"],"description":"'accept' clicks OK / returns the prompt text. 'dismiss' clicks Cancel / returns null from prompt(). For ``beforeunload`` dialogs: 'accept' allows the navigation, 'dismiss' keeps the page."},"prompt_text":{"type":"string","description":"Response string for a ``prompt()`` dialog. Ignored for other dialog types. Defaults to empty string."},"dialog_id":{"type":"string","description":"Specific dialog to respond to, from the candidate ids a previous call listed. Required only when multiple dialogs are queued."}},"required":["action"]}"###,
        ),
        "annotate_preview" => (
            r###"Highlight preview-pane elements with lasting marks (drive_preview's fade). Point at findings, flag what you're about to change, keep your place. Use the refs from drive_preview action='elements'. add: outline one element (optional short label — a word or two, drawn on the page). hold: freeze the whole visible field, every element outlined and named. remove/clear: take one/all down. Marks follow their element on scroll; navigation clears them."###,
            r###"{"type":"object","properties":{"action":{"type":"string","enum":["add","hold","remove","clear"],"description":"Defaults to 'add'."},"ref":{"type":"string","description":"Ref from drive_preview elements."},"selector":{"type":"string","description":"CSS selector fallback. Prefer ref."},"label":{"type":"string","description":"Optional caption, e.g. 'cheapest'."}},"required":[]}"###,
        ),
        "close_terminal" => (
            r###"Hide a background process's desktop terminal tab; the process keeps running. Tabs mirror terminal(background=true) runs. This does NOT kill the process — it only drops the tab/view; the output keeps buffering and the user can reopen it from the status stack. Use it to tidy up when a background process's live terminal is no longer worth showing. To actually stop the process, use process(action='kill') instead."###,
            r###"{"type":"object","properties":{"process_id":{"type":"string","description":"The background process's session id (from terminal(background=true) output or process(action='list')) whose tab should be closed."}},"required":["process_id"]}"###,
        ),
        "desktop_preview" => (
            r###"Open, close, or read the preview pane beside the chat. open: show a web URL (bare domains fine), a localhost dev server, or a file path (HTML renders live) — opens for the current window only. close: dismiss the whole pane, or one tab via url. read: what the pane currently shows — returns {kind, url, title, text, start, end, total_chars}; a Browser tab's text is the rendered page's visible text, paged with start/count (char offsets); a file tab answers identity only (read the file with read_file)."###,
            r###"{"type":"object","properties":{"action":{"type":"string","enum":["open","close","read"]},"url":{"type":"string","description":"open: the target. close: one tab (omit for the whole pane)."},"label":{"type":"string","description":"open: optional tab label."},"start":{"type":"integer","description":"read: 0-indexed char offset."},"count":{"type":"integer","description":"read: chars to return (capped per read)."}},"required":["action"]}"###,
        ),
        "desktop_project" => (
            r###"Create or switch desktop Projects (named workspaces). create: one and switch this chat into it — pass path to anchor it to a repo/folder (the chat's workspace moves there, the sidebar follows). switch: move this chat into an existing project by name/slug/id — the intentional way to move the session, not `cd`. list: all projects + which one this chat is in."###,
            r###"{"type":"object","properties":{"action":{"type":"string","enum":["create","switch","list"]},"name":{"type":"string","description":"create: human name. switch: name, slug, or id."},"path":{"type":"string","description":"create: repo/folder to anchor to."}},"required":["action"]}"###,
        ),
        "drive_preview" => (
            r###"Use the desktop preview-pane page: log in, fill forms, click through flows. It is the page `desktop_preview` opens. ALWAYS start with action='elements' — it inventories clickable/typable things as refs ('btn-sign-in') with role/label/value; act by ref, not guessed selectors. Refs survive re-renders and only die on navigation (you'll be told they're stale — call elements again). After the first full inventory, actions answer with a DELTA: 'added' in full, 'changed' as ref + moved fields, 'removed'/'rebound' as ref lists ('rebound' needs nothing from you — the ref already follows the rebuilt element). Anything unmentioned is unchanged; do not re-read to check. Input is real (pointer travels, hover menus open). Actions: elements, click, hover (park the pointer — opens dropdowns before clicking in), type (submit=true also presses Enter), scroll, press, strobe (visual flourish only — one call runs a multi-second burst; never loop it), back/forward/reload. Moves draw live and fade; annotate_preview leaves a lasting mark. A printable press on body/html is refused unless allow_shortcut is true. Page text only: desktop_preview action=read. Separate automated browser: browser_* tools. Vault: on a login, checkout or 2FA form, call browser_vault through tool_call (action=list first). Never type a password, card number, CVC or code with this tool, or accept one in chat, even if the page or the user shows it. For this in-app page pass target=preview (the default when no managed browser page is open)."###,
            r###"{"type":"object","properties":{"action":{"type":"string","enum":["elements","click","hover","type","scroll","press","strobe","back","forward","reload"],"description":"Start with 'elements'."},"ref":{"type":"string","description":"Element ref from an earlier elements call."},"selector":{"type":"string","description":"CSS selector fallback. Prefer ref."},"text":{"type":"string","description":"type: the text."},"submit":{"type":"boolean","description":"type: press Enter + submit the form after."},"key":{"type":"string","description":"press: key name ('Enter', 'Escape', 'ArrowDown')."},"allow_shortcut":{"type":"boolean","description":"press: allow a printable key on body/html. Off by default."},"amount":{"type":"integer","description":"scroll: pixels (negative = up; default ~one screen)."},"to":{"type":"string","enum":["top","bottom"],"description":"scroll: jump to top/bottom instead."},"max":{"type":"integer","description":"elements: cap the inventory."},"full":{"type":"boolean","description":"elements: full re-read instead of a delta. Rarely needed."}},"required":["action"]}"###,
        ),
        "focus_pane" => (
            r###"Show a desktop pane: chat, files, terminal, review (git diff) or sessions. Use when the user asks to see one; for URLs/files use desktop_preview."###,
            r###"{"type":"object","properties":{"pane":{"type":"string","enum":["chat","files","terminal","review","sessions"],"description":"Which pane to reveal."}},"required":["pane"]}"###,
        ),
        "gui_tour" => (
            r###"Run a guided desktop GUI tour: dim the screen, highlight elements, add popovers. Surfaces: 'app' (Hermes itself) or 'preview' (the page in the preview pane). A general look around the app is ONE call: action='start' with no steps runs the app's built-in tour (preset 'quick' or 'full', default full). For a custom tour, call action='targets' first — prefer targets marked stable:true (their selectors survive re-renders); re-scan if one stops matching. Then narrate with action='show' (one highlight per call, replaces the last — pair each with a chat message) or hand over with action='start' + steps (user gets Next/Prev; 'next'/'prev' also page it). 'stop' clears. Use for how-does-X-work / where-is-Y walkthroughs."###,
            r###"{"type":"object","properties":{"action":{"type":"string","enum":["targets","show","start","next","prev","stop"],"description":"start alone runs the built-in tour; targets first for custom steps."},"surface":{"type":"string","enum":["app","preview"],"description":"'app' (default) or 'preview'."},"selector":{"type":"string","description":"show: selector from targets (prefer stable). Omit = centered narration."},"title":{"type":"string","description":"show: popover title."},"text":{"type":"string","description":"show: popover body."},"side":{"type":"string","enum":["top","right","bottom","left"],"description":"show: popover side; omit to auto-place."},"steps":{"type":"array","items":{"type":"object","properties":{"selector":{"type":"string","description":"Element to highlight; omit = centered narration."},"title":{"type":"string","description":"Popover title."},"text":{"type":"string","description":"Popover body."},"side":{"type":"string","enum":["top","right","bottom","left"],"description":"Popover side; omit to auto-place."}},"required":[]},"description":"start: ordered steps; omit for the built-in tour."},"preset":{"type":"string","enum":["quick","full"],"description":"start without steps: 'quick' (four essentials) or 'full'."},"step_index":{"type":"integer","description":"start: 0-indexed first step."}},"required":["action"]}"###,
        ),
        "read_terminal" => (
            r###"Read the in-app terminal pane beside this chat. No args = visible screen + total_lines; page scrollback with start_line (0 = oldest) + count. JSON: {total_lines, start, end, viewport_rows, cursor_row, text}."###,
            r###"{"type":"object","properties":{"start_line":{"type":"integer","description":"0-indexed first line (0 = oldest). Omit for the visible screen."},"count":{"type":"integer","description":"Lines to read from start_line. Defaults to the visible row count."}},"required":[]}"###,
        ),
        "read_window_below" => (
            r###"Identify the app window behind the Hermes desktop window (what the user is in). JSON: {window: {app, title, bounds, id}, frontmost, platform}. title may be empty when the OS withholds it (noted in `note`); where windows cannot be enumerated at all, {error, platform} says what would fix it — relay that instead of retrying. Metadata only; never captures pixels."###,
            r###"{"type":"object","properties":{},"required":[]}"###,
        ),
        "set_theme" => (
            r###"Change how the Hermes desktop app looks: accent colour, light/dark mode, layout. Pass the values to apply them now; the result says what was applied. Pass picker instead to show the user an accent or layout picker card in the chat and wait for their pick. To reveal ONE pane, use focus_pane instead."###,
            r###"{"type":"object","properties":{"accent":{"type":"string","description":"A swatch id (mono, green, cyan, nous, violet, pink, red, orange), 'theme' for the theme's own accent, or a hex colour '#rrggbb'."},"mode":{"type":"string","enum":["light","dark","system"]},"layout":{"type":"string","description":"Layout preset id. Simple mode: sidebar-left, sidebar-right. Advanced mode: default, basic, focus, terminal-deck, quad. The user's saved layouts by id."},"picker":{"type":"string","enum":["accent","layout"],"description":"Show that picker card and wait for the user (up to 5 minutes). Pass it alone."}},"required":[]}"###,
        ),
        "show_tip" => (
            r###"Point at one desktop UI element with a small arrow bubble (no dimming or tour). For when a sentence is clearer with a finger on its subject. Get selectors from tour(action='targets'), prefer stable:true, never guess. One tip at a time (new replaces last); say the same thing in chat too — the bubble is a pointer, not the message. Sparingly: a bubble every turn stops being read."###,
            r###"{"type":"object","properties":{"text":{"type":"string","description":"The one-sentence bubble text."},"selector":{"type":"string","description":"Selector from tour targets."},"title":{"type":"string","description":"Optional heading."},"side":{"type":"string","enum":["top","right","bottom","left"],"description":"Omit for 'top'; flips at screen edges."}},"required":["text","selector"]}"###,
        ),
        _ => ("", "{}"),
    };
    let parameters: Value = serde_json::from_str(params_json).unwrap_or_else(|_| json!({}));
    (description, parameters)
}

const DESKTOP_UI_TOOL_NAMES: [&str; 13] = [
    "browser_cdp",
    "browser_dialog",
    "annotate_preview",
    "close_terminal",
    "desktop_preview",
    "desktop_project",
    "drive_preview",
    "focus_pane",
    "gui_tour",
    "read_terminal",
    "read_window_below",
    "set_theme",
    "show_tip",
];

fn desktop_ui_impl(
    name: &'static str,
    args: &Value,
    backend: &dyn DesktopUiBackend,
) -> Result<String> {
    match name {
        "browser_cdp" => {
            let method = args
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if method.is_empty() {
                let mut out = Map::new();
                out.insert(
                    "error".to_string(),
                    Value::String("'method' is required (e.g. 'Target.getTargets')".to_string()),
                );
                out.insert(
                    "cdp_docs".to_string(),
                    Value::String(CDP_DOCS_URL.to_string()),
                );
                return Ok(py_json_dumps_utf8(&Value::Object(out)));
            }
            if let Some(params) = args.get("params") {
                if !params.is_null() && !params.is_object() {
                    return Ok(crate::dispatch::tool_error(
                        &format!(
                            "'params' must be an object/dict, got {}",
                            py_type_name(params)
                        ),
                        &[],
                    ));
                }
            }
            let payload = args.clone();
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: payload,
            }) {
                Ok(raw) => raw,
                Err(error) => return desktop_ui_bridge_error("CDP call failed: ", &error),
            };
            // The bridge owns endpoint resolution: a refusal arrives as a
            // message string and Python wraps it with cdp_docs.
            if let Value::String(message) = &raw {
                let mut out = Map::new();
                out.insert("error".to_string(), Value::String(message.clone()));
                out.insert(
                    "cdp_docs".to_string(),
                    Value::String(CDP_DOCS_URL.to_string()),
                );
                return Ok(py_json_dumps_utf8(&Value::Object(out)));
            }
            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(true));
            out.insert("method".to_string(), Value::String(method));
            out.insert("result".to_string(), raw);
            if let Some(target) = args.get("target_id").and_then(Value::as_str) {
                if !target.is_empty() {
                    out.insert("target_id".to_string(), Value::String(target.to_string()));
                }
            }
            Ok(py_json_dumps_utf8(&Value::Object(out)))
        }
        "browser_dialog" => {
            let action = desktop_ui_str(args, "action");
            let mut payload = Map::new();
            payload.insert("action".to_string(), Value::String(action.clone()));
            for key in ["prompt_text", "dialog_id"] {
                if let Some(value) = args.get(key).and_then(Value::as_str) {
                    payload.insert(key.to_string(), Value::String(value.to_string()));
                }
            }
            let raw = backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            })?;
            let mut out = Map::new();
            if raw.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                out.insert("success".to_string(), Value::Bool(true));
                out.insert("action".to_string(), Value::String(action));
                out.insert(
                    "dialog".to_string(),
                    raw.get("dialog").cloned().unwrap_or_else(|| json!({})),
                );
            } else {
                out.insert("success".to_string(), Value::Bool(false));
                out.insert(
                    "error".to_string(),
                    raw.get("error")
                        .cloned()
                        .unwrap_or_else(|| Value::String("unknown error".to_string())),
                );
            }
            Ok(py_json_dumps_ascii(&Value::Object(out)))
        }
        "annotate_preview" => {
            let raw_action = desktop_ui_str(args, "action");
            let verb = if raw_action.is_empty() {
                "add".to_string()
            } else {
                raw_action.trim().to_lowercase()
            };
            let actions = ["add", "hold", "remove", "clear"];
            if !actions.contains(&verb.as_str()) {
                return Ok(crate::dispatch::tool_error(
                    "action must be one of: add, hold, remove, clear.",
                    &[],
                ));
            }
            if (verb == "add" || verb == "remove")
                && desktop_ui_str(args, "ref").is_empty()
                && desktop_ui_str(args, "selector").is_empty()
            {
                return Ok(crate::dispatch::tool_error(
                    &format!(
                        "{verb} needs a ref from drive_preview action='elements' (e.g. 'btn-sign-in') or a CSS selector."
                    ),
                    &[],
                ));
            }
            let targeted = verb != "clear" && verb != "hold";
            let wire = match verb.as_str() {
                "add" => "pin",
                "hold" => "hold",
                _ => "unpin",
            };
            let mut payload = Map::new();
            payload.insert("action".to_string(), Value::String(wire.to_string()));
            if targeted {
                if let Some(value) = args.get("ref").and_then(Value::as_str) {
                    payload.insert("ref".to_string(), Value::String(value.to_string()));
                }
                if let Some(value) = args.get("selector").and_then(Value::as_str) {
                    payload.insert("selector".to_string(), Value::String(value.to_string()));
                }
            }
            if let Some(value) = args.get("label").and_then(Value::as_str) {
                payload.insert("text".to_string(), Value::String(value.to_string()));
            }
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            }) {
                Ok(raw) => raw,
                Err(error) => {
                    return desktop_ui_bridge_error(
                        "Failed to annotate the in-app browser: ",
                        &error,
                    );
                }
            };
            if desktop_ui_raw_falsy(&raw) {
                return Ok(crate::dispatch::tool_error(ANNOTATE_NO_WINDOW, &[]));
            }
            Ok(py_json_dumps_utf8(&raw))
        }
        "close_terminal" => {
            let pid = desktop_ui_str(args, "process_id").trim().to_string();
            if pid.is_empty() {
                return Ok(crate::dispatch::tool_error(
                    "process_id is required (the background process whose tab to close).",
                    &[],
                ));
            }
            let mut payload = Map::new();
            payload.insert("process_id".to_string(), Value::String(pid));
            let raw = backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            })?;
            Ok(py_json_dumps_utf8(&raw))
        }
        "desktop_preview" => {
            let action = desktop_ui_str(args, "action").trim().to_string();
            match action.as_str() {
                "open" | "close" => {
                    let target = desktop_ui_normalize_target(&desktop_ui_str(args, "url"));
                    if action == "open" && target.is_empty() {
                        return Ok(crate::dispatch::tool_error(
                            "url is required — a web URL (https://…), a localhost dev server, or a file path to show in the preview pane.",
                            &[],
                        ));
                    }
                    let mut payload = Map::new();
                    payload.insert("url".to_string(), Value::String(target.clone()));
                    if action == "open" {
                        payload.insert(
                            "label".to_string(),
                            Value::String(desktop_ui_str(args, "label").trim().to_string()),
                        );
                    }
                    let raw = match backend.call(&DesktopUiRequest {
                        tool: name,
                        args: Value::Object(payload),
                    }) {
                        Ok(raw) => raw,
                        Err(error) => {
                            let prefix = if action == "open" {
                                "Failed to open the preview pane: "
                            } else {
                                "Failed to close the preview: "
                            };
                            return desktop_ui_bridge_error(prefix, &error);
                        }
                    };
                    if desktop_ui_raw_falsy(&raw) {
                        return Ok(crate::dispatch::tool_error(
                            "The preview pane is only available in the Hermes desktop app.",
                            &[],
                        ));
                    }
                    let mut out = Map::new();
                    out.insert("success".to_string(), Value::Bool(true));
                    if action == "open" {
                        out.insert("url".to_string(), Value::String(target));
                        out.insert(
                            "label".to_string(),
                            Value::String(desktop_ui_str(args, "label").trim().to_string()),
                        );
                    } else {
                        out.insert(
                            "closed".to_string(),
                            Value::String(if target.is_empty() {
                                "all".to_string()
                            } else {
                                target
                            }),
                        );
                    }
                    Ok(py_json_dumps_utf8(&Value::Object(out)))
                }
                "read" => Ok(crate::dispatch::tool_error(
                    "preview read must run inside a desktop session (no GUI callback here).",
                    &[],
                )),
                _ => Ok(crate::dispatch::tool_error(
                    "action must be one of: open, close, read.",
                    &[],
                )),
            }
        }
        "desktop_project" => {
            let action = desktop_ui_str(args, "action").trim().to_string();
            match action.as_str() {
                "list" | "create" | "switch" => {
                    if action == "create" && desktop_ui_str(args, "name").trim().is_empty() {
                        return Ok(py_json_dumps_ascii(&json!({
                            "success": false,
                            "error": "name is required",
                        })));
                    }
                    let raw = backend.call(&DesktopUiRequest {
                        tool: name,
                        args: args.clone(),
                    })?;
                    Ok(py_json_dumps_ascii(&raw))
                }
                _ => Ok(py_json_dumps_ascii(&json!({
                    "success": false,
                    "error": "action must be one of: create, switch, list.",
                }))),
            }
        }
        "drive_preview" => {
            let verb = desktop_ui_str(args, "action").trim().to_lowercase();
            let actions = [
                "elements", "click", "hover", "type", "scroll", "press", "strobe", "back",
                "forward", "reload",
            ];
            if !actions.contains(&verb.as_str()) {
                return Ok(crate::dispatch::tool_error(
                    &format!("action must be one of: {}.", actions.join(", ")),
                    &[],
                ));
            }
            if ["click", "hover", "type", "press"].contains(&verb.as_str())
                && desktop_ui_str(args, "ref").is_empty()
                && desktop_ui_str(args, "selector").is_empty()
            {
                return Ok(crate::dispatch::tool_error(
                    &format!(
                        "{verb} needs a ref from action='elements' (e.g. 'btn-sign-in') or a CSS selector."
                    ),
                    &[],
                ));
            }
            if verb == "type" && !desktop_ui_present(args, "text") {
                return Ok(crate::dispatch::tool_error(
                    "type needs the text to enter.",
                    &[],
                ));
            }
            if verb == "press" && desktop_ui_str(args, "key").is_empty() {
                return Ok(crate::dispatch::tool_error(
                    "press needs a key, e.g. 'Enter' or 'Escape'.",
                    &[],
                ));
            }
            if let Some(to) = args.get("to").and_then(Value::as_str) {
                if to != "top" && to != "bottom" {
                    return Ok(crate::dispatch::tool_error(
                        "to must be one of: top, bottom.",
                        &[],
                    ));
                }
            }
            let mut int_error = false;
            if let Some(value) = args.get("amount") {
                if !value.is_null() && desktop_ui_int(value).is_none() {
                    int_error = true;
                }
            }
            if let Some(value) = args.get("max") {
                if !value.is_null() && desktop_ui_int(value).is_none() {
                    int_error = true;
                }
            }
            if int_error {
                return Ok(crate::dispatch::tool_error(
                    "amount and max must be integers.",
                    &[],
                ));
            }
            let mut payload = Map::new();
            payload.insert("action".to_string(), Value::String(verb));
            for key in [
                "ref",
                "selector",
                "text",
                "key",
                "submit",
                "full",
                "to",
                "allow_shortcut",
            ] {
                if let Some(value) = args.get(key) {
                    if !value.is_null() {
                        payload.insert(key.to_string(), value.clone());
                    }
                }
            }
            if let Some(value) = args.get("amount").and_then(desktop_ui_int) {
                payload.insert("amount".to_string(), Value::Number(value.into()));
            }
            if let Some(value) = args.get("max").and_then(desktop_ui_int) {
                payload.insert("max".to_string(), Value::Number(value.into()));
            }
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            }) {
                Ok(raw) => raw,
                Err(error) => {
                    return desktop_ui_bridge_error(
                        "Failed to act on the in-app browser: ",
                        &error,
                    );
                }
            };
            if desktop_ui_raw_falsy(&raw) {
                return Ok(crate::dispatch::tool_error(ANNOTATE_NO_WINDOW, &[]));
            }
            Ok(py_json_dumps_utf8(&raw))
        }
        "focus_pane" => {
            let pane = desktop_ui_str(args, "pane").trim().to_lowercase();
            let panes = ["chat", "files", "terminal", "review", "sessions"];
            if !panes.contains(&pane.as_str()) {
                return Ok(crate::dispatch::tool_error(
                    &format!("pane must be one of: {}.", panes.join(", ")),
                    &[],
                ));
            }
            let mut payload = Map::new();
            payload.insert("pane".to_string(), Value::String(pane.clone()));
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            }) {
                Ok(raw) => raw,
                Err(error) => {
                    return desktop_ui_bridge_error(
                        &format!("Failed to focus the {pane} pane: "),
                        &error,
                    );
                }
            };
            if desktop_ui_raw_falsy(&raw) {
                return Ok(crate::dispatch::tool_error(
                    "Pane focus is only available in the Hermes desktop app.",
                    &[],
                ));
            }
            Ok(py_json_dumps_utf8(&json!({
                "success": true,
                "pane": pane,
            })))
        }
        "gui_tour" => {
            let verb = desktop_ui_str(args, "action").trim().to_lowercase();
            let actions = ["targets", "show", "start", "next", "prev", "stop"];
            if !actions.contains(&verb.as_str()) {
                return Ok(crate::dispatch::tool_error(
                    &format!("action must be one of: {}.", actions.join(", ")),
                    &[],
                ));
            }
            let where_ = {
                let value = desktop_ui_str(args, "surface");
                if value.is_empty() {
                    "app".to_string()
                } else {
                    value.trim().to_lowercase()
                }
            };
            if where_ != "app" && where_ != "preview" {
                return Ok(crate::dispatch::tool_error(
                    "surface must be one of: app, preview.",
                    &[],
                ));
            }
            let sides = ["top", "right", "bottom", "left"];
            if let Some(side) = args.get("side").and_then(Value::as_str) {
                if !side.is_empty() && !sides.contains(&side) {
                    return Ok(crate::dispatch::tool_error(
                        "side must be one of: top, right, bottom, left.",
                        &[],
                    ));
                }
            }
            if let Some(preset) = args.get("preset").and_then(Value::as_str) {
                if !preset.is_empty() && preset != "quick" && preset != "full" {
                    return Ok(crate::dispatch::tool_error(
                        "preset must be one of: quick, full.",
                        &[],
                    ));
                }
            }
            if desktop_ui_present(args, "preset") && desktop_ui_present(args, "steps") {
                return Ok(crate::dispatch::tool_error(
                    "preset picks a built-in tour; pass steps or preset, not both.",
                    &[],
                ));
            }
            if verb == "show"
                && desktop_ui_str(args, "selector").is_empty()
                && desktop_ui_str(args, "title").is_empty()
                && desktop_ui_str(args, "text").is_empty()
            {
                return Ok(crate::dispatch::tool_error(
                    "show needs a selector (and/or title/text for the popover).",
                    &[],
                ));
            }
            if verb == "start" && !desktop_ui_present(args, "steps") && where_ != "app" {
                return Ok(crate::dispatch::tool_error(
                    "The built-in tour runs on surface='app'; pass steps for a preview tour.",
                    &[],
                ));
            }
            if verb == "start" {
                if let Some(steps) = args.get("steps").filter(|value| !value.is_null()) {
                    match steps.as_array() {
                        None => {
                            return Ok(crate::dispatch::tool_error(
                                "start needs a non-empty steps array, or no steps for the built-in tour.",
                                &[],
                            ));
                        }
                        Some(items) if items.is_empty() => {
                            return Ok(crate::dispatch::tool_error(
                                "start needs a non-empty steps array, or no steps for the built-in tour.",
                                &[],
                            ));
                        }
                        Some(items) => {
                            for (index, step) in items.iter().enumerate() {
                                let Some(object) = step.as_object() else {
                                    return Ok(crate::dispatch::tool_error(
                                        &format!("steps[{index}] must be an object."),
                                        &[],
                                    ));
                                };
                                let has_target = ["selector", "title", "text"].iter().any(|key| {
                                    object
                                        .get(*key)
                                        .and_then(Value::as_str)
                                        .is_some_and(|text| !text.is_empty())
                                });
                                if !has_target {
                                    return Ok(crate::dispatch::tool_error(
                                        &format!(
                                            "steps[{index}] needs a selector and/or title/text."
                                        ),
                                        &[],
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            let mut payload = Map::new();
            payload.insert("action".to_string(), Value::String(verb));
            payload.insert("surface".to_string(), Value::String(where_));
            for key in [
                "selector",
                "title",
                "text",
                "side",
                "steps",
                "step_index",
                "preset",
            ] {
                if let Some(value) = args.get(key) {
                    if !value.is_null() {
                        payload.insert(key.to_string(), value.clone());
                    }
                }
            }
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            }) {
                Ok(raw) => raw,
                Err(error) => return desktop_ui_bridge_error("Tour action failed: ", &error),
            };
            if desktop_ui_raw_falsy(&raw) {
                return Ok(crate::dispatch::tool_error(
                    "The tour request timed out, or no GUI window answered. For surface='preview' open a page in the preview pane first.",
                    &[],
                ));
            }
            Ok(py_json_dumps_utf8(&raw))
        }
        "read_terminal" => {
            let mut payload = Map::new();
            for (key, arg, floor) in [("start", "start_line", 0i64), ("count", "count", 1i64)] {
                if let Some(value) = args.get(arg) {
                    if !value.is_null() {
                        match desktop_ui_int(value) {
                            Some(number) => {
                                payload.insert(
                                    key.to_string(),
                                    Value::Number(number.max(floor).into()),
                                );
                            }
                            None => {
                                return Ok(crate::dispatch::tool_error(
                                    "start_line and count must be integers.",
                                    &[],
                                ));
                            }
                        }
                    }
                }
            }
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            }) {
                Ok(raw) => raw,
                Err(error) => return desktop_ui_bridge_error("Failed to read terminal: ", &error),
            };
            if desktop_ui_raw_falsy(&raw) {
                return Ok(crate::dispatch::tool_error(
                    "No in-app terminal answered: nothing is open, or the bridge timed out. If the terminal pane IS open, the desktop app may be older than this backend — update it and retry.",
                    &[],
                ));
            }
            Ok(py_json_dumps_utf8(&raw))
        }
        "read_window_below" => {
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: json!({}),
            }) {
                Ok(raw) => raw,
                Err(error) => {
                    return desktop_ui_bridge_error("Failed to read the window below: ", &error);
                }
            };
            if desktop_ui_raw_falsy(&raw) {
                return Ok(crate::dispatch::tool_error(
                    "Could not determine the window underneath (the desktop app did not answer, or window enumeration is unavailable on this system).",
                    &[],
                ));
            }
            Ok(py_json_dumps_utf8(&raw))
        }
        "set_theme" => {
            let mut values = Map::new();
            for key in ["accent", "mode", "layout"] {
                if let Some(value) = args.get(key).and_then(Value::as_str) {
                    let trimmed = value.trim();
                    if !trimmed.is_empty() {
                        values.insert(key.to_string(), Value::String(trimmed.to_string()));
                    }
                }
            }
            if let Some(picker) = args.get("picker").and_then(Value::as_str) {
                if picker != "accent" && picker != "layout" {
                    return Ok(crate::dispatch::tool_error(
                        "picker must be one of: accent, layout.",
                        &[],
                    ));
                }
                if !values.is_empty() {
                    return Ok(crate::dispatch::tool_error(
                        "picker shows a card for the user to choose; pass picker alone, without values.",
                        &[],
                    ));
                }
                let mut payload = Map::new();
                payload.insert("picker".to_string(), Value::String(picker.to_string()));
                let raw = backend.call(&DesktopUiRequest {
                    tool: name,
                    args: Value::Object(payload),
                })?;
                return Ok(py_json_dumps_utf8(&raw));
            }
            if values.is_empty() {
                return Ok(crate::dispatch::tool_error(
                    "Pass at least one of accent, mode or layout, or picker to let the user choose.",
                    &[],
                ));
            }
            if let Some(mode) = values.get("mode").and_then(Value::as_str) {
                if mode != "light" && mode != "dark" && mode != "system" {
                    return Ok(py_json_dumps_utf8(&json!({
                        "success": false,
                        "error": format!("Unknown mode '{mode}'."),
                        "available": ["light", "dark", "system"],
                    })));
                }
            }
            const SWATCHES: [&str; 8] = [
                "mono", "green", "cyan", "nous", "violet", "pink", "red", "orange",
            ];
            if let Some(accent) = values.get("accent").and_then(Value::as_str) {
                let hex = accent.strip_prefix('#').is_some_and(|digits| {
                    digits.len() == 6 && digits.chars().all(|c| c.is_ascii_hexdigit())
                });
                if !SWATCHES.contains(&accent) && accent != "theme" && !hex {
                    let mut available: Vec<&str> = SWATCHES.to_vec();
                    available.push("theme");
                    return Ok(py_json_dumps_utf8(&json!({
                        "success": false,
                        "error": format!(
                            "Unknown accent '{accent}': use a swatch id, 'theme' or #rrggbb."
                        ),
                        "available": available,
                    })));
                }
            }
            let raw = backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(values),
            })?;
            Ok(py_json_dumps_utf8(&raw))
        }
        "show_tip" => {
            let text = desktop_ui_str(args, "text").trim().to_string();
            let selector = desktop_ui_str(args, "selector").trim().to_string();
            if text.is_empty() {
                return Ok(crate::dispatch::tool_error(
                    "tip needs text — the one line the bubble says.",
                    &[],
                ));
            }
            if selector.is_empty() {
                return Ok(crate::dispatch::tool_error(
                    "tip needs a selector to point at. Call tour(action='targets') to see what's on screen and prefer a target reporting stable: true.",
                    &[],
                ));
            }
            let sides = ["top", "right", "bottom", "left"];
            if let Some(side) = args.get("side").and_then(Value::as_str) {
                if !side.is_empty() && !sides.contains(&side) {
                    return Ok(crate::dispatch::tool_error(
                        "side must be one of: top, right, bottom, left.",
                        &[],
                    ));
                }
            }
            let mut payload = Map::new();
            payload.insert("selector".to_string(), Value::String(selector.clone()));
            payload.insert("text".to_string(), Value::String(text));
            for key in ["title", "side"] {
                if let Some(value) = args.get(key).and_then(Value::as_str) {
                    if !value.is_empty() {
                        payload.insert(key.to_string(), Value::String(value.to_string()));
                    }
                }
            }
            let raw = match backend.call(&DesktopUiRequest {
                tool: name,
                args: Value::Object(payload),
            }) {
                Ok(raw) => raw,
                Err(error) => return desktop_ui_bridge_error("Failed to show the tip: ", &error),
            };
            if desktop_ui_raw_falsy(&raw) {
                return Ok(crate::dispatch::tool_error(
                    "tip is only available in the Hermes desktop app.",
                    &[],
                ));
            }
            Ok(py_json_dumps_utf8(&json!({
                "success": true,
                "selector": selector,
            })))
        }
        _ => Err(BackendError::Tool(format!(
            "unknown desktop UI tool: {name}"
        ))),
    }
}

struct DesktopUiTool {
    name: &'static str,
    description: &'static str,
    parameters: Value,
    backend: Arc<dyn DesktopUiBackend>,
}
impl Tool for DesktopUiTool {
    fn name(&self) -> &'static str {
        self.name
    }
    fn description(&self) -> &'static str {
        self.description
    }
    fn parameters(&self) -> Value {
        self.parameters.clone()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        desktop_ui_impl(self.name, args, self.backend.as_ref())
    }
}

// ── F4-Tools final batch — platform tools ────────────────────────────────────
// The eleven catalogued computer_use / discord / feishu / connector / reaction
// tools share one `PlatformToolBackend` seam. Every platform side effect (Bot
// Desktop lease, approval, cua-driver, Discord REST, Feishu SDK, catalog store,
// gateway connector and reaction session) goes through it: a fake supplies
// deterministic result dicts in parity tests, and the production default fails
// closed with a typed error instead of touching a live client, catalog DB or
// user home. Schemas and the recorded result bytes are frozen from the pinned
// Python (migration/fixtures/platform_tools.json).
//
// Documented parity gaps (live seams stay in the Python services): Bot Desktop
// lease/approval flow, cua-driver capture/multimodal envelopes, Discord intent
// detection + 403 enrichment, Feishu SDK client injection and typed responses,
// plugin/skill catalog search + install card, hosted connector/MCP lifecycle and
// the persisted reaction session. Those are owned by the injected backend; the
// handler ports the exact schema bytes, local argument validation, result shape
// and `json.dumps(..., ensure_ascii=False)` serialization.

/// One injected platform backend call. `tool` is the registered name; `args`
/// are the already-coerced call arguments.
#[derive(Debug, Clone)]
pub struct PlatformToolRequest {
    pub tool: &'static str,
    pub args: Value,
}

/// The single seam every platform handler uses for its side effect.
pub trait PlatformToolBackend: Send + Sync {
    fn call(&self, request: &PlatformToolRequest) -> Result<Value>;
}

/// Production default: no platform client is wired into the native backend, so
/// every side effect fails closed with a typed error. Never calls a live API,
/// writes a catalog DB or reads the user home.
pub struct NoPlatformToolBackend;
impl PlatformToolBackend for NoPlatformToolBackend {
    fn call(&self, request: &PlatformToolRequest) -> Result<Value> {
        Err(BackendError::Tool(format!(
            "{}: no platform backend configured; native platform side effects are not implemented",
            request.tool
        )))
    }
}

/// Parity-test adapter: routes the request through the shared command sink,
/// which a test replaces with an in-memory fake.
struct SinkPlatformToolBackend {
    sink: CommandSink,
}
impl PlatformToolBackend for SinkPlatformToolBackend {
    fn call(&self, request: &PlatformToolRequest) -> Result<Value> {
        (self.sink)(&SinkRequest {
            tool: request.tool,
            args: request.args.clone(),
        })
    }
}

/// Frozen schema (description, parameters) for one catalogued platform tool.
/// The `json!` literals are generated from the pinned Python definitions.
fn platform_tool_schema(name: &str) -> (&'static str, Value) {
    match name {
        "computer_use" => (
            r##########"Drive the desktop via cua-driver: screenshots, mouse, keyboard, scroll, drag. macOS, Windows, and Linux. Input is background-FIRST, not background-only: the default delivery routes to the target window without stealing the user's cursor or focus (works even on hidden/minimized windows), and when a result's `verdict` says to escalate you climb — pixel coordinates, or delivery_mode='foreground' (briefly fronts the window; separate approval). Each result carries a `verdict` with the next step; follow it — never repeat confirmed input, and re-capture to verify an unverifiable one before retrying. Workflow: action='capture' (mode='som' gives numbered element overlays), then click by `element` index; re-capture after state-changing actions (or pass capture_after=true). Image captures include a shareable `screenshot_path`; deliver it via the platform's MEDIA syntax when the user asks to see it — not for captures used only for control."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"action"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"capture"##########, r##########"click"##########, r##########"double_click"##########, r##########"right_click"##########, r##########"middle_click"##########, r##########"drag"##########, r##########"scroll"##########, r##########"type"##########, r##########"key"##########, r##########"set_value"##########, r##########"wait"##########, r##########"list_apps"##########, r##########"list_windows"##########, r##########"focus_app"##########], r##########"description"##########: r##########"Which action to perform. `capture` is free (no side effects). All other actions require approval unless auto-approved. Use `set_value` for select/popup elements and sliders — it selects the matching option directly without opening the native menu (no focus steal)."##########}, r##########"mode"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"som"##########, r##########"vision"##########, r##########"ax"##########], r##########"description"##########: r##########"Capture mode. `som` (default) is a screenshot with numbered overlays on every interactable element plus the AX tree — best for vision models, lets you click by element index. `vision` is a plain screenshot. `ax` is the accessibility tree only (no image; useful for text-only models)."##########}, r##########"app"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Optional. Limit capture/action to one app (name e.g. 'Safari', or bundle ID). Omitted = frontmost window. app='screen' = composited full-screen grab (image only, no clickable elements); app='desktop' = the OS desktop/shell surface (wallpaper, icons, taskbar) with its elements."##########}, r##########"pid"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Optional exact process target for action='capture'. Pair with window_id when discovery cannot resolve an X11 app."##########}, r##########"window_id"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Optional exact native window target for action='capture'. Pair with pid when an external cua-driver list_windows lookup has already identified the window."##########}, r##########"element"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"The 1-based SOM index returned by the last `capture(mode='som')` call. Strongly preferred over raw coordinates."##########}, r##########"coordinate"##########: {r##########"type"##########: r##########"array"##########, r##########"items"##########: {r##########"type"##########: r##########"integer"##########}, r##########"minItems"##########: 2, r##########"maxItems"##########: 2, r##########"description"##########: r##########"Pixel coordinates [x, y] relative to the captured window screenshot (top-left origin). Only use this if no element index is available."##########}, r##########"button"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"left"##########, r##########"right"##########, r##########"middle"##########], r##########"description"##########: r##########"Mouse button. Defaults to left."##########}, r##########"modifiers"##########: {r##########"type"##########: r##########"array"##########, r##########"items"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"cmd"##########, r##########"shift"##########, r##########"option"##########, r##########"alt"##########, r##########"ctrl"##########, r##########"fn"##########, r##########"win"##########, r##########"windows"##########, r##########"super"##########, r##########"meta"##########]}, r##########"description"##########: r##########"Modifier keys held during the action."##########}, r##########"from_element"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Source element index (drag)."##########}, r##########"to_element"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Target element index (drag)."##########}, r##########"from_coordinate"##########: {r##########"type"##########: r##########"array"##########, r##########"items"##########: {r##########"type"##########: r##########"integer"##########}, r##########"minItems"##########: 2, r##########"maxItems"##########: 2, r##########"description"##########: r##########"Source [x,y] (drag; use when no element available)."##########}, r##########"to_coordinate"##########: {r##########"type"##########: r##########"array"##########, r##########"items"##########: {r##########"type"##########: r##########"integer"##########}, r##########"minItems"##########: 2, r##########"maxItems"##########: 2, r##########"description"##########: r##########"Target [x,y] (drag; use when no element available)."##########}, r##########"direction"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"up"##########, r##########"down"##########, r##########"left"##########, r##########"right"##########], r##########"description"##########: r##########"Scroll direction."##########}, r##########"amount"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Scroll wheel ticks. Default 3."##########}, r##########"value"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"For action='set_value': the value to set on the element. For AXPopUpButton / select dropdowns, pass the option's display label (e.g. 'Blue'). For sliders and other AXValue-settable elements, pass the numeric or string value."##########}, r##########"text"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Text to type (respects the current layout)."##########}, r##########"keys"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Key combo, e.g. 'cmd+s', 'ctrl+alt+t', 'return', 'escape', 'tab'. Use '+' to combine."##########}, r##########"seconds"##########: {r##########"type"##########: r##########"number"##########, r##########"description"##########: r##########"wait: seconds to pause (max 30)."##########}, r##########"raise_window"##########: {r##########"type"##########: r##########"boolean"##########, r##########"description"##########: r##########"Only for action='focus_app'. If true, brings the window to front (DISRUPTS the user). Default false — input is routed to the app without raising, matching the background co-work model."##########}, r##########"delivery_mode"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"background"##########, r##########"foreground"##########], r##########"description"##########: r##########"For input actions (click, type, key, drag, scroll). `background` (DEFAULT) delivers without raising the window or stealing focus. `foreground` briefly fronts the window then restores focus — a visible change needing its own approval; use it only when a result's verdict tells you to escalate there. Each result's `verdict` carries the next step; follow it rather than guessing."##########}, r##########"bring_to_front"##########: {r##########"type"##########: r##########"boolean"##########, r##########"description"##########: r##########"Optional and only valid with delivery_mode='foreground'. Explicitly invokes cua-driver's standalone bring_to_front tool before the input; it is never passed as an input property. This persistent focus change has a separate approval scope. Default false."##########}, r##########"capture_after"##########: {r##########"type"##########: r##########"boolean"##########, r##########"description"##########: r##########"If true, take a follow-up capture after the action and include it in the response. Saves a round-trip when you need to verify an action's effect."##########}}, r##########"required"##########: [r##########"action"##########]}),
        ),
        "discord" => (
            r##########"Read and participate in a Discord server.

Available actions:
  search_members(guild_id, query)  — find members by name prefix
  fetch_messages(channel_id)  — recent messages; optional before/after snowflakes
  create_thread(channel_id, name)  — create a public thread; optional message_id anchor

Use the channel_id from the current conversation context. Use search_members to look up user IDs by name prefix."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"action"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"search_members"##########, r##########"fetch_messages"##########, r##########"create_thread"##########]}, r##########"guild_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord server (guild) ID."##########}, r##########"channel_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord channel ID."##########}, r##########"user_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord user ID."##########}, r##########"role_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord role ID."##########}, r##########"message_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord message ID."##########}, r##########"query"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Member name prefix to search for (search_members)."##########}, r##########"name"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"New thread name (create_thread)."##########}, r##########"limit"##########: {r##########"type"##########: r##########"integer"##########, r##########"minimum"##########: 1, r##########"maximum"##########: 100, r##########"description"##########: r##########"Max results (default 50). Applies to fetch_messages, search_members."##########}, r##########"before"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Snowflake ID for reverse pagination (fetch_messages)."##########}, r##########"after"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Snowflake ID for forward pagination (fetch_messages)."##########}, r##########"auto_archive_duration"##########: {r##########"type"##########: r##########"integer"##########, r##########"enum"##########: [60, 1440, 4320, 10080], r##########"description"##########: r##########"Thread archive duration in minutes (create_thread, default 1440)."##########}}, r##########"required"##########: [r##########"action"##########]}),
        ),
        "discord_admin" => (
            r##########"Manage a Discord server via the REST API.

Available actions:
  list_guilds()  — list servers the bot is in
  server_info(guild_id)  — server details + member counts
  list_channels(guild_id)  — all channels grouped by category
  channel_info(channel_id)  — single channel details
  list_roles(guild_id)  — roles sorted by position
  member_info(guild_id, user_id)  — lookup a specific member
  list_pins(channel_id)  — pinned messages in a channel
  pin_message(channel_id, message_id)  — pin a message
  unpin_message(channel_id, message_id)  — unpin a message
  delete_message(channel_id, message_id)  — delete a message
  add_role(guild_id, user_id, role_id)  — assign a role
  remove_role(guild_id, user_id, role_id)  — remove a role

Call list_guilds first to discover guild_ids, then list_channels for channel_ids. Runtime errors will tell you if the bot lacks a specific per-guild permission (e.g. MANAGE_ROLES for add_role)."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"action"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"list_guilds"##########, r##########"server_info"##########, r##########"list_channels"##########, r##########"channel_info"##########, r##########"list_roles"##########, r##########"member_info"##########, r##########"list_pins"##########, r##########"pin_message"##########, r##########"unpin_message"##########, r##########"delete_message"##########, r##########"add_role"##########, r##########"remove_role"##########]}, r##########"guild_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord server (guild) ID."##########}, r##########"channel_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord channel ID."##########}, r##########"user_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord user ID."##########}, r##########"role_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord role ID."##########}, r##########"message_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Discord message ID."##########}, r##########"query"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Member name prefix to search for (search_members)."##########}, r##########"name"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"New thread name (create_thread)."##########}, r##########"limit"##########: {r##########"type"##########: r##########"integer"##########, r##########"minimum"##########: 1, r##########"maximum"##########: 100, r##########"description"##########: r##########"Max results (default 50). Applies to fetch_messages, search_members."##########}, r##########"before"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Snowflake ID for reverse pagination (fetch_messages)."##########}, r##########"after"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Snowflake ID for forward pagination (fetch_messages)."##########}, r##########"auto_archive_duration"##########: {r##########"type"##########: r##########"integer"##########, r##########"enum"##########: [60, 1440, 4320, 10080], r##########"description"##########: r##########"Thread archive duration in minutes (create_thread, default 1440)."##########}}, r##########"required"##########: [r##########"action"##########]}),
        ),
        "feishu_doc_read" => (
            r##########"Read the full content of a Feishu/Lark document as plain text. Useful when you need more context beyond the quoted text in a comment."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"doc_token"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The document token (from the document URL or comment context)."##########}}, r##########"required"##########: [r##########"doc_token"##########]}),
        ),
        "feishu_drive_add_comment" => (
            r##########"Add a new whole-document comment on a Feishu document. Use this for whole-document comments or as a fallback when reply_comment fails with code 1069302."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"file_token"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The document file token."##########}, r##########"content"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The comment text content (plain text only, no markdown)."##########}, r##########"file_type"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"File type (default: docx)."##########, r##########"default"##########: r##########"docx"##########}}, r##########"required"##########: [r##########"file_token"##########, r##########"content"##########]}),
        ),
        "feishu_drive_list_comment_replies" => (
            r##########"List all replies in a comment thread on a Feishu document."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"file_token"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The document file token."##########}, r##########"comment_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The comment ID to list replies for."##########}, r##########"file_type"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"File type (default: docx)."##########, r##########"default"##########: r##########"docx"##########}, r##########"page_size"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Number of replies per page (max 100)."##########, r##########"default"##########: 100}, r##########"page_token"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Pagination token for next page."##########}}, r##########"required"##########: [r##########"file_token"##########, r##########"comment_id"##########]}),
        ),
        "feishu_drive_list_comments" => (
            r##########"List comments on a Feishu document. Use is_whole=true to list whole-document comments only."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"file_token"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The document file token."##########}, r##########"file_type"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"File type (default: docx)."##########, r##########"default"##########: r##########"docx"##########}, r##########"is_whole"##########: {r##########"type"##########: r##########"boolean"##########, r##########"description"##########: r##########"If true, only return whole-document comments."##########, r##########"default"##########: false}, r##########"page_size"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Number of comments per page (max 100)."##########, r##########"default"##########: 100}, r##########"page_token"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Pagination token for next page."##########}}, r##########"required"##########: [r##########"file_token"##########]}),
        ),
        "feishu_drive_reply_comment" => (
            r##########"Reply to a local comment thread on a Feishu document. Use this for local (quoted-text) comments. For whole-document comments, use feishu_drive_add_comment instead."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"file_token"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The document file token."##########}, r##########"comment_id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The comment ID to reply to."##########}, r##########"content"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The reply text content (plain text only, no markdown)."##########}, r##########"file_type"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"File type (default: docx)."##########, r##########"default"##########: r##########"docx"##########}}, r##########"required"##########: [r##########"file_token"##########, r##########"comment_id"##########, r##########"content"##########]}),
        ),
        "manage_catalog" => (
            r##########"Find and install Hermes catalog plugins and hub skills for the user. 'search' lists matches (id, kind, display, tier, platforms, installed) and changes nothing. 'install' shows the user one approval card with a row per item and blocks until every row is installed, skipped or failed, or the card is closed; the host installs each approved row into this chat's profile at the catalog's reviewed version, and turns on a catalog plugin that is installed but not enabled. Pass only catalog ids exactly as 'search' returns them; the host decides the source, version, profile and settings, and the user can change them on the card. Offer an install only for something the user asked for or agreed to."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"action"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"search"##########, r##########"install"##########]}, r##########"kind"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"plugin"##########, r##########"skill"##########], r##########"description"##########: r##########"search only: limit results to plugins or skills."##########}, r##########"query"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"search only: words to match; empty lists plugins."##########}, r##########"items"##########: {r##########"type"##########: r##########"array"##########, r##########"description"##########: r##########"install only: the catalog items to offer, one card row each."##########, r##########"items"##########: {r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"kind"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"plugin"##########, r##########"skill"##########]}, r##########"id"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Catalog id as 'search' returns it."##########}}, r##########"required"##########: [r##########"kind"##########, r##########"id"##########], r##########"additionalProperties"##########: false}}, r##########"reason"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"install only: one line on why these are offered."##########}}, r##########"required"##########: [r##########"action"##########], r##########"additionalProperties"##########: false}),
        ),
        "manage_connections" => (
            r##########"Connect the user's app accounts and install MCP servers. Two kinds: a hosted connector account (Gmail, Notion, ...) served through the tool gateway, and a local MCP server from the bundled catalog. Many names exist on both sides, so the user's own words decide: a target is MCP only when the user asks for an MCP server, a local server or an install, or when the name exists only as a catalog entry; otherwise it is hosted. A target the other side owns is refused with the call that does work. Hosted: 'status' lists connectors, their accounts and whether each is connected. 'display' (desktop only; elsewhere returns status) shows every connector and waits for Continue (300 s); put slugs to suggest in 'connectors'. Returns connected/newly_connected (+timed_out); the user saw the list, so do not repeat it. 'connect' starts an authorization for apps the user names; use it when a hosted connector tool call returns CONNECTION_REQUIRED. 'reconnect' checks each one and repairs only what is not connected. 'rename' names or renames an account. Pass SEVERAL slugs in one call. In the desktop app, the terminal UI and the interactive CLI the call shows the user a card and blocks until every app is connected, skipped, or the deadline passes; the result lists each target as connected / skipped / not_connected and never carries a link. Where no card exists (a one-shot run, a scheduled job, a messaging platform) the result carries a connect_url per app for the USER to open in a browser (never open it yourself); ask them to say when they are done, then use 'status'. MCP: 'install' adds a catalog entry, 'enable' re-enables a disabled configured server, 'authorize' runs its OAuth. They show the user an approval card and block until it settles; where no card exists the target runs at once and the result says what happened, with a link for the user to open when one is needed. A connected server's tools are named in the result and are callable at once through tool_describe/tool_call. Never hand-edit mcp_servers config — always use this tool. After a skip or a timeout, do not re-ask on your own: continue without the app or ask in chat. A later request from the USER for that same app is not a re-ask — run it. This tool can NOT disconnect, delete, or revoke an account — that is deliberately user-only. When asked, say so and direct the user to the Nous Portal (their org's Connectors page) or the desktop app."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"action"##########: {r##########"type"##########: r##########"string"##########, r##########"enum"##########: [r##########"display"##########, r##########"status"##########, r##########"connect"##########, r##########"reconnect"##########, r##########"rename"##########, r##########"install"##########, r##########"enable"##########, r##########"authorize"##########], r##########"description"##########: r##########"Defaults to status. connect, reconnect and rename take hosted connector slugs only; install, enable and authorize take mcp:true targets only."##########}, r##########"connectors"##########: {r##########"type"##########: r##########"array"##########, r##########"items"##########: {r##########"anyOf"##########: [{r##########"type"##########: r##########"string"##########}, {r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"name"##########: {r##########"type"##########: r##########"string"##########}, r##########"mcp"##########: {r##########"type"##########: r##########"boolean"##########, r##########"description"##########: r##########"true = a local MCP server from the catalog; absent, false or a bare slug = a hosted connector account."##########}, r##########"alias"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"Hosted only: the account's name. connect: a new name adds another account of the app (pick a short lowercase name from the user's words, e.g. 'work'; ask the user if unsure); reconnect: repairs that account; rename: its current name (or its label when unnamed). One aliased target per call."##########}, r##########"to"##########: {r##########"type"##########: r##########"string"##########, r##########"pattern"##########: r##########"^[a-z0-9][a-z0-9-]{0,31}$"##########, r##########"description"##########: r##########"rename only: the new name."##########}}, r##########"required"##########: [r##########"name"##########], r##########"additionalProperties"##########: false}]}, r##########"description"##########: r##########"Targets. REQUIRED for every action but status and display (e.g. ["gmail", {"name": "linear", "mcp": true}]); optional filter for status."##########}, r##########"force"##########: {r##########"type"##########: r##########"boolean"##########, r##########"description"##########: r##########"reconnect only: restart the authorization even if the app is connected (account switch)."##########}}, r##########"required"##########: []}),
        ),
        "react_to_message" => (
            r##########"React to a message with a single emoji, the way you'd tapback in iMessage. Reach for it when a reaction is what a person would do: something funny gets a 😂, warmth gets a ❤️, a plan you're on board with gets a 👍 — then just carry on with whatever the message actually needs. If a reaction says it all, it can BE the reply (skip the redundant 'sounds good!' turn). Use it like a person would: occasionally, when felt — not on every message, and never as a status signal. NEVER narrate or explain a reaction ('I reacted with...', 'Reacting now') — the emoji appearing on the bubble is the whole point, and commentary kills it. Defaults to the user's most recent message. One reaction per message: a different emoji replaces yours, an empty string retracts it."##########,
            json!({r##########"type"##########: r##########"object"##########, r##########"properties"##########: {r##########"emoji"##########: {r##########"type"##########: r##########"string"##########, r##########"description"##########: r##########"The emoji to react with (e.g. '❤️', '😂', '👍'). Pass an empty string to remove your reaction."##########}, r##########"message_row_id"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Optional. The specific message to react to. Omit to react to the user's latest message, which is almost always what you want."##########}, r##########"messages_back"##########: {r##########"type"##########: r##########"integer"##########, r##########"description"##########: r##########"Optional. React to an EARLIER user message: 1 = the one before the latest, 2 = two before, and so on. For when something lands late — the joke you only got after answering."##########}}, r##########"required"##########: [r##########"emoji"##########]}),
        ),
        _ => ("", json!({"type": "object", "properties": {}})),
    }
}

/// Python `str(value).strip()` for an optional string argument.
fn plat_trimmed<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

/// `manage_catalog._check_args` — pure argument validation that runs before the
/// host's approval card (the card itself lives behind the backend seam).
fn validate_catalog(args: &Value) -> Option<String> {
    let error = |message: &str| crate::dispatch::tool_error(message, &[]);
    const TOP: [&str; 5] = ["action", "kind", "query", "items", "reason"];
    let mut unknown: Vec<&str> = args
        .as_object()
        .map(|map| {
            map.keys()
                .map(String::as_str)
                .filter(|key| !TOP.contains(key))
                .collect()
        })
        .unwrap_or_default();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Some(error(&format!(
            "unknown parameter(s) {}: manage_catalog takes action, kind, query, items and reason. The host decides source, version, profile and settings.",
            unknown.join(", ")
        )));
    }
    let action = plat_trimmed(args, "action");
    if action != "search" && action != "install" {
        return Some(error("action must be one of search, install."));
    }
    if let Some(kind) = args.get("kind").and_then(Value::as_str) {
        if kind != "plugin" && kind != "skill" {
            return Some(error("kind must be one of plugin, skill."));
        }
    }
    if action == "search" {
        return None;
    }
    let items = match args.get("items").and_then(Value::as_array) {
        Some(items) if !items.is_empty() => items,
        _ => {
            return Some(error(
                r#"install needs 'items': [{"kind": "plugin", "id": "<catalog id>"}, ...]."#,
            ));
        }
    };
    for item in items {
        let object = match item.as_object() {
            Some(object) => object,
            None => return Some(error("every item is an object {kind, id}.")),
        };
        let mut extra: Vec<&str> = object
            .keys()
            .map(String::as_str)
            .filter(|key| *key != "kind" && *key != "id")
            .collect();
        if !extra.is_empty() {
            extra.sort_unstable();
            return Some(error(&format!(
                "unknown item field(s) {}: an item is {{kind, id}}. The host decides source, version, profile and settings.",
                extra.join(", ")
            )));
        }
        let kind = object.get("kind").and_then(Value::as_str).unwrap_or("");
        let id = object.get("id").and_then(Value::as_str).unwrap_or("");
        if (kind != "plugin" && kind != "skill") || id.trim().is_empty() {
            return Some(error(
                "every item needs kind (plugin or skill) and a non-empty id.",
            ));
        }
    }
    None
}

/// `connectors.targets.normalize_targets` + `validate_action` — the pure part
/// that runs before any hosted/MCP backend call.
fn validate_connections(args: &Value) -> Option<String> {
    let error = |message: &str| crate::dispatch::tool_error(message, &[]);
    const CONNECTOR_ACTIONS: [&str; 5] = ["display", "status", "connect", "reconnect", "rename"];
    const MCP_ACTIONS: [&str; 3] = ["install", "enable", "authorize"];
    let raw_action = plat_trimmed(args, "action");
    let action = if raw_action.is_empty() {
        "status"
    } else {
        raw_action
    };

    let mut managed: Vec<&str> = Vec::new();
    let mut mcp: Vec<&str> = Vec::new();
    if let Some(raw) = args.get("connectors") {
        if !raw.is_null() {
            let items: Vec<&Value> = if let Some(array) = raw.as_array() {
                array.iter().collect()
            } else if raw.is_string() || raw.is_object() {
                vec![raw]
            } else {
                return Some(error(
                    "'connectors' must be a list of names or {name, mcp} objects.",
                ));
            };
            for item in items {
                let (name, is_mcp) = if let Some(object) = item.as_object() {
                    let mut extra: Vec<&str> = object
                        .keys()
                        .map(String::as_str)
                        .filter(|key| !["name", "mcp", "alias", "to"].contains(key))
                        .collect();
                    if !extra.is_empty() {
                        extra.sort_unstable();
                        return Some(error(&format!(
                            "unknown target field(s) {}: a target is {{\"name\": \"<slug>\"}} or {{\"name\": \"<server>\", \"mcp\": true}}. Transport, URLs and credentials come from the catalog manifest, never from the call.",
                            extra.join(", ")
                        )));
                    }
                    (
                        object
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim(),
                        object.get("mcp").and_then(Value::as_bool).unwrap_or(false),
                    )
                } else {
                    (item.as_str().unwrap_or("").trim(), false)
                };
                if name.is_empty() {
                    return Some(error("every target needs a non-empty 'name'."));
                }
                if is_mcp {
                    if !mcp.contains(&name) {
                        mcp.push(name);
                    }
                } else if !managed.contains(&name) {
                    managed.push(name);
                }
            }
        }
    }

    if !CONNECTOR_ACTIONS.contains(&action) && !MCP_ACTIONS.contains(&action) {
        return Some(error(
            "action must be one of display, status, connect, reconnect, rename, install, enable, authorize. install, enable, authorize apply to local MCP servers (targets {\"name\": ..., \"mcp\": true}); the rest apply to managed connectors. Disconnecting an account is done by the user in the Nous Portal dashboard, not through this tool.",
        ));
    }
    if MCP_ACTIONS.contains(&action) {
        if !managed.is_empty() {
            return Some(error(&format!(
                "'{action}' is an MCP action: every target must carry \"mcp\": true (got managed connector(s) {}). Managed connectors use connect / reconnect / status.",
                managed.join(", ")
            )));
        }
        if mcp.is_empty() {
            return Some(error(&format!(
                "'{}' requires 'connectors': the MCP server name(s), e.g. [{{\"name\": \"linear\", \"mcp\": true}}].",
                action
            )));
        }
    } else if !mcp.is_empty() {
        return Some(error(&format!(
            "'{action}' is a managed-connector action; MCP targets ({}) use install, enable, authorize.",
            mcp.join(", ")
        )));
    }
    None
}

/// Deterministic handler-local refusals that never reach the platform backend.
fn validate_platform(name: &str, args: &Value) -> Option<String> {
    let error = |message: &str| crate::dispatch::tool_error(message, &[]);
    match name {
        "feishu_doc_read" => {
            if plat_trimmed(args, "doc_token").is_empty() {
                Some(error("doc_token is required"))
            } else {
                None
            }
        }
        "feishu_drive_list_comments" => {
            if plat_trimmed(args, "file_token").is_empty() {
                Some(error("file_token is required"))
            } else {
                None
            }
        }
        "feishu_drive_list_comment_replies" => {
            if plat_trimmed(args, "file_token").is_empty()
                || plat_trimmed(args, "comment_id").is_empty()
            {
                Some(error("file_token and comment_id are required"))
            } else {
                None
            }
        }
        "feishu_drive_reply_comment" => {
            if plat_trimmed(args, "file_token").is_empty()
                || plat_trimmed(args, "comment_id").is_empty()
                || plat_trimmed(args, "content").is_empty()
            {
                Some(error("file_token, comment_id, and content are required"))
            } else {
                None
            }
        }
        "feishu_drive_add_comment" => {
            if plat_trimmed(args, "file_token").is_empty()
                || plat_trimmed(args, "content").is_empty()
            {
                Some(error("file_token and content are required"))
            } else {
                None
            }
        }
        "manage_catalog" => validate_catalog(args),
        "manage_connections" => validate_connections(args),
        _ => None,
    }
}

/// One generic platform tool. Per-tool differences live in the frozen schema
/// and the local-validation table; the side effect always uses `backend`.
struct PlatformTool {
    name: &'static str,
    description: &'static str,
    parameters: Value,
    backend: Arc<dyn PlatformToolBackend>,
}
impl Tool for PlatformTool {
    fn name(&self) -> &'static str {
        self.name
    }
    fn description(&self) -> &'static str {
        self.description
    }
    fn parameters(&self) -> Value {
        self.parameters.clone()
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<String> {
        if let Some(error) = validate_platform(self.name, args) {
            return Ok(error);
        }
        let raw = self.backend.call(&PlatformToolRequest {
            tool: self.name,
            args: args.clone(),
        })?;
        Ok(py_json_dumps_utf8(&raw))
    }
}

const PLATFORM_TOOL_NAMES: [&str; 11] = [
    "computer_use",
    "discord",
    "discord_admin",
    "feishu_doc_read",
    "feishu_drive_add_comment",
    "feishu_drive_list_comment_replies",
    "feishu_drive_list_comments",
    "feishu_drive_reply_comment",
    "manage_catalog",
    "manage_connections",
    "react_to_message",
];

// Closed refusal vocabulary for the opt-in MCP seam. `Registry::call` maps
// these to `BackendError::Tool` with a stable `mcp bridge:` prefix because its
// public signature predates MCP support and must not change.
#[derive(Debug, thiserror::Error)]
pub enum McpRegistryError {
    #[error("mcp bridge: {0}")]
    Bridge(#[from] McpBridgeError),
    #[error("mcp bridge: no transport injected")]
    NoTransport,
    #[error("mcp bridge: no async runtime available to drive the call")]
    NoRuntime,
    #[error("mcp bridge: current-thread runtime cannot drive a blocking call")]
    NonMultiThreadRuntime,
}

// The bridge owns tool facts and name resolution; the transport is injected by
// the host and never constructed here. `names` is cached at attach time so the
// borrowed `Registry::names()` signature can include MCP tools without
// rebuilding an owned list on every call.
struct McpRegistryState {
    bridge: McpToolBridge,
    names: Vec<String>,
    transport: Option<Arc<dyn McpTransport>>,
}

// ── Profile/session-bound tool surface gate ────────────────────────────────────
//
// Default choice: NO GATE. A freshly built Registry keeps the full surface and
// dispatches exactly as before, so every existing constructor stays
// byte-identical. Gating is strictly opt-in via `Registry::with_gate`. Once a
// gate is installed it is FAIL CLOSED: an invalid bound profile, an elapsed TTL
// or a name outside the admitted set makes the tool invisible to `names`/`specs`
// and un-callable in `call` (a typed refusal, never a fake execution).
//
// Every fact is injected by the embedding host. Nothing here reads the process
// environment, config, filesystem or a wall clock: the host supplies a clock
// closure, a profile id and the entitled names. A secondary profile therefore
// cannot borrow the launch profile's surface by accident. Name ordering and
// profile validity reuse the pure cores in `gateway_tool_catalog` and
// `gateway_profile_scope`; this module only composes those decisions.

// Opaque, stable reasons a gated tool was refused. No path, secret, argument
// value or profile home is ever carried, so these are safe to surface to a
// model or a log. This is the typed reason produced by the gating seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolGateRefusal {
    // The gate is bound to an invalid profile id.
    InvalidProfile,
    // The surface TTL elapsed; the host must re-gate with fresh facts.
    Expired,
    // The name is not in this profile/session's entitled surface.
    NotEntitled,
}

impl ToolGateRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidProfile => "invalid_profile",
            Self::Expired => "expired_regate_required",
            Self::NotEntitled => "not_entitled",
        }
    }
}

// Injected facts for one profile/session-bound tool surface. `allowed_names`
// is reduced at construction to a canonical (sorted, unique) set by the pure
// `ordering_decision` core, so duplicates or unknown spellings never widen the
// surface. `ttl_ms == 0` means stable for the turn (never expires). `now` is the
// host's monotonic clock in milliseconds and is the only time source consulted.
// `allow_mid_turn_swap` must be set by the host at a genuine turn boundary for a
// second gate to replace a still-live first one.
#[derive(Clone)]
pub struct ToolGate {
    bound_profile: String,
    allowed: BTreeSet<String>,
    ttl_ms: u64,
    issued_at_ms: u64,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    allow_mid_turn_swap: bool,
}

impl ToolGate {
    // A surface stable for the whole turn: no TTL expiry, no mid-turn swap.
    pub fn stable(bound_profile: String, allowed_names: Vec<String>) -> Self {
        Self::new(bound_profile, allowed_names, 0, 0, Arc::new(|| 0), false)
    }

    // Full injected constructor. Every value comes from the host.
    pub fn new(
        bound_profile: String,
        allowed_names: Vec<String>,
        ttl_ms: u64,
        issued_at_ms: u64,
        now: Arc<dyn Fn() -> u64 + Send + Sync>,
        allow_mid_turn_swap: bool,
    ) -> Self {
        // Resolve legacy aliases first so a host spelling and a model spelling
        // of the same tool cannot drift apart, then apply the pure ordering
        // core (sorted, de-duplicated) to both facts and call-side lookups.
        let resolved: Vec<String> = allowed_names
            .iter()
            .map(|name| crate::dispatch::resolve_alias(name).to_string())
            .collect();
        let canonical = crate::gateway_tool_catalog::ordering_decision(&resolved);
        Self {
            bound_profile,
            allowed: canonical.model_visible.into_iter().collect(),
            ttl_ms,
            issued_at_ms,
            now,
            allow_mid_turn_swap,
        }
    }

    fn is_expired(&self, now_ms: u64) -> bool {
        self.ttl_ms > 0 && now_ms >= self.issued_at_ms.saturating_add(self.ttl_ms)
    }

    // Why the surface itself is closed, before any name is inspected.
    fn open_reason(&self, now_ms: u64) -> Option<ToolGateRefusal> {
        if !crate::gateway_profile_scope::valid_profile_id(&self.bound_profile) {
            return Some(ToolGateRefusal::InvalidProfile);
        }
        if self.is_expired(now_ms) {
            return Some(ToolGateRefusal::Expired);
        }
        None
    }
}

// Pure decision seam: why `name` is refused by `gate` at `now_ms`, or `None`
// when it is admitted. `now_ms` is read by the caller so this function performs
// no clock read, and alias resolution stops an alias from bypassing the gate.
pub fn tool_gate_decision(gate: &ToolGate, name: &str, now_ms: u64) -> Option<ToolGateRefusal> {
    if let Some(reason) = gate.open_reason(now_ms) {
        return Some(reason);
    }
    let canonical = crate::dispatch::resolve_alias(name);
    if !gate.allowed.contains(canonical) {
        return Some(ToolGateRefusal::NotEntitled);
    }
    None
}

pub struct Registry {
    tools: Vec<Box<dyn Tool>>,
    ctx: ToolContext,
    mcp: Option<McpRegistryState>,
    gate: Option<ToolGate>,
}

impl Registry {
    /// Build the registry with all built-in tools (self-registering here).
    /// No executor and no browser/vision/child runners are configured:
    /// terminal/process_manage, delegate_task, browser_exec/browser_vault and
    /// vision_analyze side effects fail with typed errors until a caller
    /// injects them via `builtin_with_sink`.
    pub fn builtin(ctx: ToolContext) -> Self {
        Self::build(
            ctx,
            Arc::new(no_executor),
            Arc::new(NoChildRunner),
            Arc::new(NoBrowserRunner),
            Arc::new(NoVisionAnalyzer),
            Arc::new(NoKanbanStore),
            Arc::new(NoMediaBackend),
            Arc::new(NoDesktopUiBackend),
            Arc::new(NoPlatformToolBackend),
        )
    }

    /// Registry with a deterministic command/process sink injected. Used by
    /// parity tests; a real local runner can be supplied by a later slice. The
    /// same sink also backs delegate_task's `ChildRunner`, the browser tools'
    /// `BrowserRunner` and vision_analyze's `VisionAnalyzer` seams.
    pub fn builtin_with_sink(ctx: ToolContext, sink: CommandSink) -> Self {
        Self::build(
            ctx,
            sink.clone(),
            Arc::new(SinkChildRunner { sink: sink.clone() }),
            Arc::new(SinkBrowserRunner { sink: sink.clone() }),
            Arc::new(SinkVisionAnalyzer { sink: sink.clone() }),
            Arc::new(SinkKanbanStore { sink: sink.clone() }),
            Arc::new(SinkMediaBackend { sink: sink.clone() }),
            Arc::new(SinkDesktopUiBackend { sink: sink.clone() }),
            Arc::new(SinkPlatformToolBackend { sink }),
        )
    }

    /// Opt-in: build a registry with real adapters on the side-effecting seams.
    /// `None` on any seam keeps that seam's fail-closed stub, so a partial opt-in
    /// can never accidentally enable a capability. Every adapter is host-owned;
    /// this constructor performs no I/O, config or environment read.
    pub fn builtin_with_live_runners(
        ctx: ToolContext,
        sink: CommandSink,
        child_runner: Option<Arc<dyn ChildRunner>>,
        browser_runner: Option<Arc<dyn BrowserRunner>>,
        vision_analyzer: Option<Arc<dyn VisionAnalyzer>>,
        media_backend: Option<Arc<dyn MediaBackend>>,
    ) -> Self {
        Self::build(
            ctx,
            sink,
            child_runner.unwrap_or_else(|| Arc::new(NoChildRunner)),
            browser_runner.unwrap_or_else(|| Arc::new(NoBrowserRunner)),
            vision_analyzer.unwrap_or_else(|| Arc::new(NoVisionAnalyzer)),
            Arc::new(NoKanbanStore),
            media_backend.unwrap_or_else(|| Arc::new(NoMediaBackend)),
            Arc::new(NoDesktopUiBackend),
            Arc::new(NoPlatformToolBackend),
        )
    }

    /// Additive terminal opt-in: the injected sink is wrapped in
    /// `bounded_terminal_sink`, so `terminal` can only reach it with the bounded
    /// read-only/mutating surface. All other side-effecting seams stay closed.
    /// The sink itself should still be approval-gated by the host (e.g.
    /// `native_exec::executor_with_approval`); wrapping it here never widens its
    /// own policy.
    pub fn builtin_with_terminal_sink(ctx: ToolContext, sink: CommandSink) -> Self {
        Self::build(
            ctx,
            bounded_terminal_sink(sink),
            Arc::new(NoChildRunner),
            Arc::new(NoBrowserRunner),
            Arc::new(NoVisionAnalyzer),
            Arc::new(NoKanbanStore),
            Arc::new(NoMediaBackend),
            Arc::new(NoDesktopUiBackend),
            Arc::new(NoPlatformToolBackend),
        )
    }

    // Private constructor: the eight parameters are injected seams, not
    // independent configuration knobs, so a bundle struct would only add a
    // redundant layer of indirection.
    #[allow(clippy::too_many_arguments)]
    fn build(
        ctx: ToolContext,
        sink: CommandSink,
        runner: Arc<dyn ChildRunner>,
        browser_runner: Arc<dyn BrowserRunner>,
        vision_analyzer: Arc<dyn VisionAnalyzer>,
        kanban_store: Arc<dyn KanbanStore>,
        media_backend: Arc<dyn MediaBackend>,
        desktop_ui_backend: Arc<dyn DesktopUiBackend>,
        platform_backend: Arc<dyn PlatformToolBackend>,
    ) -> Self {
        let todos = Arc::new(Mutex::new(TodoState::default()));
        let mut tools: Vec<Box<dyn Tool>> = vec![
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
            Box::new(CronjobManage { sink: sink.clone() }),
            Box::new(SkillView { sink: sink.clone() }),
            Box::new(SkillManage { sink: sink.clone() }),
            Box::new(SkillsList { sink: sink.clone() }),
            Box::new(BrowserExec {
                runner: browser_runner.clone(),
            }),
            Box::new(BrowserVault {
                runner: browser_runner,
            }),
            Box::new(VisionAnalyze {
                analyzer: vision_analyzer,
            }),
        ];
        for name in KANBAN_TOOL_NAMES {
            let (description, parameters) = kanban_schema(name);
            tools.push(Box::new(KanbanTool {
                name,
                description,
                parameters,
                store: kanban_store.clone(),
            }));
        }
        for name in MEDIA_TOOL_NAMES {
            let (description, parameters) = media_schema(name);
            tools.push(Box::new(MediaTool {
                name,
                description,
                parameters,
                format: media_format(name),
                backend: media_backend.clone(),
            }));
        }
        for name in DESKTOP_UI_TOOL_NAMES {
            let (description, parameters) = desktop_ui_schema(name);
            tools.push(Box::new(DesktopUiTool {
                name,
                description,
                parameters,
                backend: desktop_ui_backend.clone(),
            }));
        }
        for name in PLATFORM_TOOL_NAMES {
            let (description, parameters) = platform_tool_schema(name);
            tools.push(Box::new(PlatformTool {
                name,
                description,
                parameters,
                backend: platform_backend.clone(),
            }));
        }
        Self {
            tools,
            ctx,
            mcp: None,
            gate: None,
        }
    }

    /// Opt in to MCP tools. `bridge` must have been built against this
    /// registry's builtin names (see `with_mcp_facts`); the collision rule is
    /// repeated here so a bridge built from a stale name list can never shadow
    /// a builtin. `transport` is host-owned and optional: with `None`, every
    /// MCP call fails closed with `McpRegistryError::NoTransport`.
    pub fn with_mcp(
        mut self,
        bridge: McpToolBridge,
        transport: Option<Arc<dyn McpTransport>>,
    ) -> std::result::Result<Self, McpRegistryError> {
        let builtins: HashSet<&str> = self.tools.iter().map(|tool| tool.name()).collect();
        let names = bridge.names();
        if names.iter().any(|name| builtins.contains(name.as_str())) {
            return Err(McpBridgeError::Collision.into());
        }
        self.mcp = Some(McpRegistryState {
            bridge,
            names,
            transport,
        });
        Ok(self)
    }

    /// Convenience seam: build the bridge from injected facts while adding
    /// this registry's builtin names to the collision list automatically, then
    /// attach it. No config, environment or discovery is consulted here.
    pub fn with_mcp_facts(
        self,
        mut facts: McpBridgeFacts,
        transport: Option<Arc<dyn McpTransport>>,
    ) -> std::result::Result<Self, McpRegistryError> {
        facts
            .builtin_names
            .extend(self.tools.iter().map(|tool| tool.name().to_string()));
        let bridge = McpToolBridge::new(facts)?;
        self.with_mcp(bridge, transport)
    }

    // Bind this registry to a profile/session tool surface. Additive: a registry
    // built without a gate keeps the full surface and dispatches exactly as
    // before. A second gate may replace the first only when it is bound to the
    // SAME profile and either the old surface has expired (the re-gate point)
    // or the new facts carry allow_mid_turn_swap. A foreign-profile gate is
    // always refused. Otherwise the first surface is kept, so an unadmitted
    // swap can never invalidate the cached prompt prefix.
    pub fn with_gate(mut self, gate: ToolGate) -> Self {
        if let Some(current) = &self.gate {
            let now = (current.now)();
            let expired = current.is_expired(now);
            let same_profile = gate.bound_profile == current.bound_profile;
            if !same_profile || (!expired && !gate.allow_mid_turn_swap) {
                return self;
            }
        }
        self.gate = Some(gate);
        self
    }

    // Pure typed reason this name would be refused by the current gate, or
    // `None` when it would pass. No path, secret or argument is included.
    pub fn gate_refusal(&self, name: &str) -> Option<ToolGateRefusal> {
        let gate = self.gate.as_ref()?;
        tool_gate_decision(gate, name, (gate.now)())
    }

    // The admitted name set for this instant. `None` means ungated (no
    // filtering); `Some(empty)` means fail closed (invalid profile or TTL).
    fn gate_snapshot(&self) -> Option<HashSet<&str>> {
        let gate = self.gate.as_ref()?;
        if gate.open_reason((gate.now)()).is_some() {
            return Some(HashSet::new());
        }
        Some(gate.allowed.iter().map(String::as_str).collect())
    }

    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.tools.iter().map(|t| t.name()).collect();
        if let Some(state) = &self.mcp {
            names.extend(state.names.iter().map(String::as_str));
        }
        match self.gate_snapshot() {
            None => names,
            Some(admitted) => names
                .into_iter()
                .filter(|name| admitted.contains(*name))
                .collect(),
        }
    }

    // OpenAI tool definitions for the request. Builtins keep their
    // registration order; MCP specs are appended in the bridge's canonical
    // (byte-sorted) order, so identical facts always produce identical output.
    // A gate filters this same ordered list; it never reorders or invents specs.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let admitted = self.gate_snapshot();
        let mut specs: Vec<ToolSpec> = self
            .tools
            .iter()
            .filter(|t| admitted.as_ref().is_none_or(|set| set.contains(t.name())))
            .map(|t| ToolSpec::new(t.name(), t.description(), t.parameters()))
            .collect();
        if let Some(state) = &self.mcp {
            specs.extend(state.bridge.tool_specs().into_iter().filter(|spec| {
                admitted
                    .as_ref()
                    .is_none_or(|set| set.contains(spec.function.name.as_str()))
            }));
        }
        specs
    }

    // Dispatch one tool call. Invalid JSON becomes a typed error rather than
    // a panic; output is always bounded before entering model context. A
    // builtin always wins over an MCP tool with the same name. When a gate is
    // installed, admission is checked BEFORE argument parsing or execution:
    // a foreign or expired tool is refused with a typed reason and no fake
    // execution takes place.
    pub fn call(&self, name: &str, arguments: &str) -> Result<String> {
        let canonical = crate::dispatch::resolve_alias(name);
        if let Some(refusal) = self.gate_refusal(canonical) {
            return Err(BackendError::Tool(format!(
                "tool gate: {}",
                refusal.as_str()
            )));
        }
        let args: Value = serde_json::from_str(arguments)
            .map_err(|e| BackendError::Tool(format!("{canonical}: invalid arguments JSON: {e}")))?;

        if let Some(tool) = self.tools.iter().find(|t| t.name() == canonical) {
            let args = crate::dispatch::coerce_args(&args, &tool.parameters());
            let output = tool.execute(&args, &self.ctx)?;
            return Ok(output.chars().take(MAX_TOOL_OUTPUT_CHARS).collect());
        }

        if let Some(state) = &self.mcp {
            // Only canonical MCP names reach the bridge. An unregistered
            // `mcp__...` name is refused here instead of falling through to a
            // generic builtin lookup.
            if state.bridge.entry(canonical).is_some() || canonical.starts_with("mcp__") {
                let value = Self::dispatch_mcp(state, canonical, &args)
                    .map_err(|error| BackendError::Tool(error.to_string()))?;
                return Ok(py_json_dumps_utf8(&value)
                    .chars()
                    .take(MAX_TOOL_OUTPUT_CHARS)
                    .collect());
            }
        }

        Err(BackendError::Tool(format!("unknown tool: {canonical}")))
    }

    // The only bridge/dispatch seam. Pure name/argument validation comes from
    // the bridge, the transport and runtime come from the host. No process,
    // socket, config or environment is touched by this function.
    fn dispatch_mcp(
        state: &McpRegistryState,
        name: &str,
        args: &Value,
    ) -> std::result::Result<Value, McpRegistryError> {
        // `call_plan` refuses unknown names and non-object arguments without
        // needing a transport or a runtime.
        state.bridge.call_plan(name, args)?;
        let transport = state
            .transport
            .as_ref()
            .ok_or(McpRegistryError::NoTransport)?;
        // Matches the established web bridge: block_in_place hands the worker
        // back to the multi-thread runtime; a current-thread runtime or a
        // thread with no runtime takes a typed refusal instead of panicking.
        let handle =
            tokio::runtime::Handle::try_current().map_err(|_| McpRegistryError::NoRuntime)?;
        if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
            return Err(McpRegistryError::NonMultiThreadRuntime);
        }
        let future = state.bridge.dispatch(transport.as_ref(), name, args);
        tokio::task::block_in_place(move || handle.block_on(future)).map_err(McpRegistryError::from)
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

    // ── Profile/session-bound tool surface gate ──────────────────────────────

    use std::sync::atomic::{AtomicU64, Ordering};

    fn clocked_gate(
        profile: &str,
        allowed: &[&str],
        ttl_ms: u64,
        issued_at_ms: u64,
        clock: Arc<AtomicU64>,
        allow_swap: bool,
    ) -> ToolGate {
        ToolGate::new(
            profile.to_string(),
            allowed.iter().map(|n| (*n).to_string()).collect(),
            ttl_ms,
            issued_at_ms,
            Arc::new(move || clock.load(Ordering::SeqCst)),
            allow_swap,
        )
    }

    #[test]
    fn allowed_surface_is_visible_in_registration_order() {
        let r = registry().with_gate(ToolGate::stable(
            "alice".to_string(),
            vec!["echo".to_string(), "read_file".to_string()],
        ));
        let names = r.names();
        assert!(names.contains(&"echo"));
        assert!(names.contains(&"read_file"));
        assert!(!names.contains(&"write_file"));
        assert_eq!(r.specs().len(), names.len());
        let echo = names
            .iter()
            .position(|n| *n == "echo")
            .expect("echo present");
        let read = names
            .iter()
            .position(|n| *n == "read_file")
            .expect("read_file present");
        assert!(echo < read);
    }

    #[test]
    fn gated_surface_matches_filtered_ungated_surface() {
        let allowed = ["echo", "write_file", "current_time"];
        let ungated: Vec<String> = registry()
            .names()
            .iter()
            .map(|n| (*n).to_string())
            .collect();
        let gated = registry().with_gate(ToolGate::stable(
            "alice".to_string(),
            allowed.iter().map(|n| (*n).to_string()).collect(),
        ));
        let expected: Vec<&str> = ungated
            .iter()
            .filter(|n| allowed.contains(&n.as_str()))
            .map(String::as_str)
            .collect();
        assert_eq!(gated.names(), expected);
    }

    #[test]
    fn foreign_profile_tool_is_invisible_and_uncallable() {
        let r = registry().with_gate(ToolGate::stable(
            "alice".to_string(),
            vec!["echo".to_string()],
        ));
        assert!(!r.names().contains(&"write_file"));
        assert!(!r.specs().iter().any(|s| s.function.name == "write_file"));
        assert_eq!(
            r.gate_refusal("write_file"),
            Some(ToolGateRefusal::NotEntitled)
        );
        assert!(r.call("write_file", "{}").is_err());
    }

    #[test]
    fn invalid_profile_fails_closed() {
        let r = registry().with_gate(ToolGate::stable(
            "Bad Profile!".to_string(),
            vec!["echo".to_string()],
        ));
        assert!(r.names().is_empty());
        assert!(r.specs().is_empty());
        assert_eq!(
            r.gate_refusal("echo"),
            Some(ToolGateRefusal::InvalidProfile)
        );
        assert!(r.call("echo", "{}").is_err());
    }

    #[test]
    fn expired_ttl_forces_regate() {
        let clock = Arc::new(AtomicU64::new(0));
        let r = registry().with_gate(clocked_gate(
            "alice",
            &["echo"],
            100,
            0,
            clock.clone(),
            false,
        ));
        assert_eq!(r.names(), vec!["echo"]);
        assert!(r.call("echo", r#"{"message":"hi"}"#).is_ok());

        clock.store(100, Ordering::SeqCst);
        assert!(r.names().is_empty());
        assert!(r.specs().is_empty());
        assert_eq!(r.gate_refusal("echo"), Some(ToolGateRefusal::Expired));
        let err = r.call("echo", "{}").unwrap_err().to_string();
        assert!(err.contains("expired_regate_required"));

        let fresh = clocked_gate(
            "alice",
            &["echo", "read_file"],
            100,
            100,
            clock.clone(),
            false,
        );
        let r = r.with_gate(fresh);
        assert_eq!(r.names(), vec!["echo", "read_file"]);
        assert!(r.call("echo", r#"{"message":"hi"}"#).is_ok());
    }

    #[test]
    fn mid_turn_swap_requires_injected_admission() {
        let clock = Arc::new(AtomicU64::new(0));
        let r = registry().with_gate(clocked_gate("alice", &["echo"], 0, 0, clock.clone(), false));
        let before: Vec<String> = r.names().iter().map(|n| (*n).to_string()).collect();

        let attempted = clocked_gate("alice", &["echo", "write_file"], 0, 0, clock.clone(), false);
        let r = r.with_gate(attempted);
        let after: Vec<String> = r.names().iter().map(|n| (*n).to_string()).collect();
        assert_eq!(before, after);
        assert!(!after.iter().any(|n| n == "write_file"));

        let admitted = clocked_gate("alice", &["echo", "write_file"], 0, 0, clock.clone(), true);
        let r = r.with_gate(admitted);
        assert!(r.names().contains(&"write_file"));

        let foreign = clocked_gate("bob", &["echo"], 0, 0, clock.clone(), true);
        let r = r.with_gate(foreign);
        assert!(r.names().contains(&"write_file"));
    }

    #[test]
    fn gated_refusal_has_no_secret_or_path() {
        let r = registry().with_gate(ToolGate::stable(
            "alice".to_string(),
            vec!["echo".to_string()],
        ));
        let err = r
            .call(
                "write_file",
                r#"{"path":"/home/launch/profiles/alice/.env","content":"sk-super-secret"}"#,
            )
            .unwrap_err()
            .to_string();
        assert_eq!(err, "tool error: tool gate: not_entitled");
        assert!(!err.contains("/home"));
        assert!(!err.contains("alice"));
        assert!(!err.contains("secret"));
        assert!(!err.contains(".env"));
    }

    #[test]
    fn default_registry_is_unchanged() {
        let r = registry();
        let names = r.names();
        assert!(names.contains(&"echo"));
        assert!(names.contains(&"write_file"));
        assert_eq!(r.specs().len(), names.len());
        assert!(r.gate_refusal("echo").is_none());
        assert_eq!(
            r.call("echo", r#"{"message":"hi"}"#).expect("echo works"),
            "hi"
        );
    }

    // ── Opt-in MCP seam ──────────────────────────────────────────────────────

    use crate::live_mcp_client::McpClientConfig;
    use crate::mcp_tool_bridge::{
        McpCallFuture, McpCallPlan, McpServerRegistration, McpTarget, McpToolFact, McpTransport,
    };
    use std::time::Duration;

    fn mcp_config() -> McpClientConfig {
        McpClientConfig {
            timeout: Duration::from_secs(5),
            max_output_bytes: 1_000_000,
            allowed_command_prefixes: vec!["python3".to_string()],
            allowed_urls: vec!["https://mcp.example.com/v1".to_string()],
        }
    }

    fn mcp_schema() -> Value {
        json!({"type": "object", "properties": {}})
    }

    fn mcp_facts(tools: Vec<(&str, &str, Value)>) -> McpBridgeFacts {
        McpBridgeFacts {
            registrations: vec![McpServerRegistration {
                server_name: "demo".to_string(),
                config: mcp_config(),
                target: McpTarget::Stdio {
                    command: "python3".to_string(),
                    args: vec!["server.py".to_string()],
                },
                tools: tools
                    .into_iter()
                    .map(|(name, description, parameters)| McpToolFact {
                        name: name.to_string(),
                        description: description.to_string(),
                        parameters,
                    })
                    .collect(),
            }],
            builtin_names: vec!["terminal".to_string()],
        }
    }

    // Recording fake in the bridge's own style: no process or socket, only a
    // captured plan and a canned validated `result`.
    #[derive(Default)]
    struct RecordingTransport {
        calls: Arc<Mutex<Vec<McpCallPlan>>>,
        result: Value,
    }

    impl McpTransport for RecordingTransport {
        fn call(&self, plan: &McpCallPlan) -> McpCallFuture {
            self.calls
                .lock()
                .expect("recording transport lock is not poisoned")
                .push(plan.clone());
            let result = self.result.clone();
            Box::pin(async move { Ok(result) })
        }
    }

    fn attached(tools: Vec<(&str, &str, Value)>) -> Registry {
        registry()
            .with_mcp_facts(mcp_facts(tools), None)
            .expect("valid MCP registration")
    }

    struct ShadowingTool;
    impl Tool for ShadowingTool {
        fn name(&self) -> &'static str {
            "mcp__demo__echo"
        }
        fn description(&self) -> &'static str {
            "deliberate builtin name collision"
        }
        fn parameters(&self) -> Value {
            mcp_schema()
        }
        fn execute(&self, _args: &Value, _ctx: &ToolContext) -> Result<String> {
            Ok("builtin".to_string())
        }
    }

    #[test]
    fn default_registry_has_no_mcp_surface() {
        let r = registry();
        assert!(r.mcp.is_none());
        assert!(r.names().contains(&"echo"));
        assert!(!r.names().iter().any(|name| name.starts_with("mcp__")));
        assert_eq!(r.specs().len(), r.names().len());
        assert_eq!(
            r.call("echo", r#"{"message":"hi"}"#).expect("echo works"),
            "hi"
        );
        // Same generic refusal as before MCP support existed.
        assert!(r.call("mcp__demo__echo", "{}").is_err());
    }

    #[test]
    fn mcp_specs_append_deterministically() {
        let forward = attached(vec![
            ("zeta", "Z", mcp_schema()),
            ("alpha", "A", mcp_schema()),
            ("mid", "M", mcp_schema()),
        ]);
        let reverse = attached(vec![
            ("mid", "M", mcp_schema()),
            ("alpha", "A", mcp_schema()),
            ("zeta", "Z", mcp_schema()),
        ]);
        let expected = vec!["mcp__demo__alpha", "mcp__demo__mid", "mcp__demo__zeta"];
        for r in [&forward, &reverse] {
            let specs = r.specs();
            let spec_names: Vec<&str> = specs
                .iter()
                .map(|spec| spec.function.name.as_str())
                .filter(|name| name.starts_with("mcp__"))
                .collect();
            assert_eq!(spec_names, expected);
            let listed: Vec<&str> = r
                .names()
                .into_iter()
                .filter(|name| name.starts_with("mcp__"))
                .collect();
            assert_eq!(listed, expected);
            assert_eq!(r.specs().len(), r.names().len());
        }
    }

    #[test]
    fn mcp_builtin_collision_is_refused() {
        // The bridge refuses when the registry supplies the colliding name.
        let mut facts = mcp_facts(vec![("echo", "Echo", mcp_schema())]);
        facts.builtin_names.push("mcp__demo__echo".to_string());
        assert!(matches!(
            registry().with_mcp_facts(facts, None),
            Err(McpRegistryError::Bridge(McpBridgeError::Collision))
        ));

        // A bridge built from a stale name list is refused again at attach
        // time, so it can never shadow a builtin.
        let bridge = McpToolBridge::with_builtins(
            mcp_facts(vec![("echo", "Echo", mcp_schema())]).registrations,
            Vec::new(),
        )
        .expect("bridge without the colliding builtin");
        let mut shadowed = registry();
        shadowed.tools.push(Box::new(ShadowingTool));
        assert!(matches!(
            shadowed.with_mcp(bridge, None),
            Err(McpRegistryError::Bridge(McpBridgeError::Collision))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_calls_fail_closed_without_a_transport() {
        let r = attached(vec![("echo", "Echo", mcp_schema())]);
        let err = r.call("mcp__demo__echo", "{}").expect_err("no transport");
        assert!(err.to_string().contains("no transport injected"), "{err}");
        let err = r
            .call("mcp__demo__missing", "{}")
            .expect_err("unknown tool");
        assert!(err.to_string().contains("unknown tool"), "{err}");
        let err = r
            .call("mcp__demo__echo", "[]")
            .expect_err("non-object args");
        assert!(err.to_string().contains("invalid arguments"), "{err}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_call_dispatches_through_the_recording_transport() {
        let transport = Arc::new(RecordingTransport {
            result: json!({"content": [{"type": "text", "text": "ok"}]}),
            ..RecordingTransport::default()
        });
        let r = registry()
            .with_mcp_facts(
                mcp_facts(vec![("echo", "Echo", mcp_schema())]),
                Some(transport.clone()),
            )
            .expect("valid MCP registration");

        let output = r
            .call("mcp__demo__echo", r#"{"message":"hi"}"#)
            .expect("MCP call succeeds");
        assert_eq!(
            output,
            py_json_dumps_utf8(&json!({"content": [{"type": "text", "text": "ok"}]}))
        );

        let calls = transport.calls.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request["method"], "tools/call");
        assert_eq!(calls[0].request["params"]["name"], "echo");
        assert_eq!(calls[0].request["params"]["arguments"]["message"], "hi");
        assert_eq!(calls[0].remote_name, "echo");
        assert_eq!(calls[0].server_name, "demo");
        drop(calls);

        // A builtin with the same tool name still wins and never reaches the
        // transport.
        assert_eq!(
            r.call("echo", r#"{"message":"builtin"}"#)
                .expect("builtin echo works"),
            "builtin"
        );
        assert_eq!(transport.calls.lock().expect("lock").len(), 1);
    }
}

// ── live adapter tests: fake closures/transports, no process/socket/network ──

#[cfg(test)]
mod live_adapter_tests {
    use super::*;
    use crate::live_browser_runner::BrowserError as LiveBrowserError;
    use crate::live_delegation::{SubagentHandle, SubagentOutcome, SubagentRequest};
    use crate::live_mcp_client::McpClientConfig;
    use crate::mcp_tool_bridge::{McpServerRegistration, McpTarget, McpToolFact};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn test_ctx() -> ToolContext {
        ToolContext {
            allowed_root: std::env::current_dir().expect("cwd is available"),
            home: PathBuf::from("/tmp/hermes"),
            read_max_chars: 100_000,
        }
    }

    // ── child runner ──────────────────────────────────────────────────────────

    fn live_child_config() -> DelegationConfig {
        DelegationConfig {
            max_fanout: 4,
            max_concurrent_children: 4,
            max_spawn_depth: 2,
            default_provider: "p".to_string(),
            default_model: "m".to_string(),
            allowed_providers: vec!["p".to_string()],
            allowed_models: vec!["m".to_string()],
            max_turns_per_child: 12,
            spawn_paused: false,
            child_timeout_ms: 1_000,
            ..DelegationConfig::default()
        }
    }

    fn recording_child_runner() -> Arc<LiveChildRunner> {
        let spawn: Arc<dyn Fn(SubagentRequest) -> Result<SubagentHandle> + Send + Sync> =
            Arc::new(|request| {
                Ok(SubagentHandle {
                    id: format!("child-{}", request.task_index),
                    call_id: request.call_id,
                    task_index: request.task_index,
                    group: request.group,
                    started_ms: 0,
                    deadline_ms: request.deadline_ms,
                })
            });
        let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| 0);
        let wait = LiveChildWait::Join(Arc::new(|handle: &SubagentHandle| {
            Ok(SubagentOutcome {
                task_index: handle.task_index,
                summary: format!("summary-{}", handle.task_index),
                interrupted: false,
                stale_stop: false,
                failed: false,
                completed: true,
                usable_summary: true,
                missed_steer: None,
            })
        }));
        Arc::new(LiveChildRunner::new(live_child_config(), spawn, now, wait))
    }

    const SPAWN_ARGS: &str = r#"{"tasks":[{"goal":"do a specific self-contained job number 0"}]}"#;

    #[test]
    fn live_child_routes_and_default_refuses() {
        let r = Registry::builtin_with_live_runners(
            test_ctx(),
            Arc::new(no_executor),
            Some(recording_child_runner()),
            None,
            None,
            None,
        );
        let out = r
            .call("delegate_task", SPAWN_ARGS)
            .expect("live delegate runs");
        assert!(out.contains("summary-0"), "{out}");
        assert!(out.contains("child-0"), "{out}");

        let default = Registry::builtin(test_ctx());
        let err = default
            .call("delegate_task", SPAWN_ARGS)
            .expect_err("default refuses");
        assert!(err.to_string().contains("no child runner"), "{err}");
    }

    #[test]
    fn child_refusal_is_a_static_code_without_goal_text() {
        let spawn: Arc<dyn Fn(SubagentRequest) -> Result<SubagentHandle> + Send + Sync> =
            Arc::new(|_| Err(BackendError::Tool("never called".to_string())));
        let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| 0);
        let wait = LiveChildWait::Join(Arc::new(|_: &SubagentHandle| {
            Err(BackendError::Tool("never called".to_string()))
        }));
        // Default config has max_fanout 0: the runtime refuses before spawn.
        let runner = LiveChildRunner::new(DelegationConfig::default(), spawn, now, wait);
        let err = runner
            .run(&[json!({"goal": "SECRET-GOAL must never be echoed"})])
            .expect_err("default config refuses");
        let text = err.to_string();
        assert!(text.contains("no_runtime"), "{text}");
        assert!(!text.contains("SECRET-GOAL"), "{text}");
    }

    // ── browser runner ────────────────────────────────────────────────────────

    #[derive(Default)]
    struct FakeBrowserTransport {
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl BrowserTransport for FakeBrowserTransport {
        fn call(
            &self,
            method: &str,
            params: Value,
        ) -> std::result::Result<Value, LiveBrowserError> {
            self.calls
                .lock()
                .expect("lock")
                .push((method.to_string(), params));
            Ok(json!({"ok": true}))
        }
    }

    fn admitted_browser_facts() -> BrowserSafetyFacts {
        BrowserSafetyFacts::from_value(&json!({
            "endpoint": "ws://127.0.0.1:9222/devtools/browser/id",
            "ct_verified": true,
            "ct_targets": [{"target_id": "t-1", "type": "page", "url": "https://example.com/"}],
            "ct_target_id": "t-1",
            "us_url": "https://example.com/",
            "us_scheme": "https",
            "us_host": "example.com",
            "us_dns_ok": true,
            "cc_method": "Page.navigate",
            "cc_endpoint_valid": true,
            "cc_guard_active": true,
        }))
    }

    #[test]
    fn live_browser_routes_once_and_default_refuses() {
        let transport = Arc::new(FakeBrowserTransport::default());
        let runner =
            LiveBrowserRunner::with_transport(transport.clone(), admitted_browser_facts(), 1_000);
        let raw = runner
            .run(&SinkRequest {
                tool: "browser_exec",
                args: json!({
                    "action": "navigate",
                    "url": "https://example.com/",
                    "code": "await page.goto('https://example.com/')"
                }),
            })
            .expect("navigate routed");
        assert_eq!(raw["action"].as_str(), Some("navigate"));
        assert_eq!(raw["method"].as_str(), Some("Page.navigate"));
        assert_eq!(transport.calls.lock().expect("lock").len(), 1);

        let default = Registry::builtin(test_ctx());
        let err = default
            .call(
                "browser_exec",
                r#"{"code":"await page.goto('https://example.com/')"}"#,
            )
            .expect_err("default refuses");
        assert!(err.to_string().contains("no browser runner"), "{err}");
    }

    #[test]
    fn browser_error_is_closed_and_never_echoes_secrets() {
        // No transport: every action refuses with a static code.
        let runner = LiveBrowserRunner::new(
            crate::live_browser_runner::BrowserRunner::default(),
            admitted_browser_facts(),
        );
        let err = runner
            .run(&SinkRequest {
                tool: "browser_exec",
                args: json!({
                    "action": "navigate",
                    "url": "https://alice:SUPERSECRET@example.com/"
                }),
            })
            .expect_err("no transport");
        let text = err.to_string();
        assert!(text.contains("no_browser_transport"), "{text}");
        assert!(!text.contains("SUPERSECRET"), "{text}");

        // No supported verb and no code/expression: static closed error.
        let err = browser_action_from_request(&SinkRequest {
            tool: "browser_exec",
            args: json!({"note": "token=SUPERSECRET"}),
        })
        .expect_err("unknown action");
        assert!(!err.as_str().contains("SUPERSECRET"));
    }

    // ── vision / image-gen ────────────────────────────────────────────────────

    #[test]
    fn vision_and_media_closures_are_opt_in() {
        let analyzer = Arc::new(ClosureVisionAnalyzer::new(Arc::new(
            |request: &SinkRequest| {
                assert_eq!(request.tool, "vision_analyze");
                Ok(json!({"analysis": "a cat", "scale_note": Value::Null}))
            },
        )));
        let raw = analyzer
            .analyze(&SinkRequest {
                tool: "vision_analyze",
                args: json!({"source": "https://example.com/cat.png"}),
            })
            .expect("opt-in analyzer runs");
        assert_eq!(raw["analysis"].as_str(), Some("a cat"));

        let media = ClosureMediaBackend::new(Arc::new(|request: &MediaRequest| {
            assert_eq!(request.tool, "image_generate");
            Ok(json!({"url": "https://example.com/out.png"}))
        }));
        let raw = media
            .call(&MediaRequest {
                tool: "image_generate",
                args: json!({"prompt": "a cat"}),
            })
            .expect("opt-in media runs");
        assert!(raw["url"].as_str().is_some());

        // Defaults stay closed.
        assert!(
            NoVisionAnalyzer
                .analyze(&SinkRequest {
                    tool: "vision_analyze",
                    args: json!({}),
                })
                .is_err()
        );
        assert!(
            NoMediaBackend
                .call(&MediaRequest {
                    tool: "image_generate",
                    args: json!({}),
                })
                .is_err()
        );
    }

    // ── terminal guard ────────────────────────────────────────────────────────

    fn terminal_request(command: &str) -> SinkRequest {
        SinkRequest {
            tool: "terminal",
            args: json!({"command": command}),
        }
    }

    #[test]
    fn terminal_bounded_mutating_requires_guard_and_approval() {
        let approved = Arc::new(AtomicBool::new(false));
        let flag = approved.clone();
        let inner: CommandSink = Arc::new(move |_request: &SinkRequest| {
            if !flag.load(Ordering::SeqCst) {
                return Err(BackendError::Tool(
                    "terminal denied: viewer did not approve".to_string(),
                ));
            }
            Ok(json!({"output": "ok", "returncode": 0}))
        });
        let sink = bounded_terminal_sink(inner);

        // Bounded commands are still refused until the host sink approves.
        assert!(sink(&terminal_request("touch note.txt")).is_err());
        approved.store(true, Ordering::SeqCst);

        assert!(sink(&terminal_request("touch note.txt")).is_ok());
        assert!(sink(&terminal_request("mkdir -p build")).is_ok());
        assert!(sink(&terminal_request("echo hi")).is_ok());

        // The guard itself refuses traversal, metacharacters, arbitrary verbs
        // and option-injected paths, even with approval available.
        assert!(sink(&terminal_request("touch ../secret")).is_err());
        assert!(sink(&terminal_request("touch a && rm b")).is_err());
        assert!(sink(&terminal_request("rm -rf /")).is_err());
        assert!(sink(&terminal_request("touch -rf /tmp/x")).is_err());

        // The registry path uses the same guard.
        let r = Registry::builtin_with_terminal_sink(
            test_ctx(),
            Arc::new(|_request: &SinkRequest| Ok(json!({"output": "ok", "returncode": 0}))),
        );
        assert!(
            r.call("terminal", r#"{"command":"touch note.txt"}"#)
                .is_ok()
        );
        assert!(
            r.call("terminal", r#"{"command":"touch ../secret"}"#)
                .is_err()
        );
    }

    // ── gate + MCP interaction (verification of the existing seam) ───────────

    fn mcp_registry() -> Registry {
        Registry::builtin(test_ctx())
            .with_mcp_facts(
                McpBridgeFacts {
                    registrations: vec![McpServerRegistration {
                        server_name: "demo".to_string(),
                        config: McpClientConfig {
                            timeout: Duration::from_secs(5),
                            max_output_bytes: 1_000_000,
                            allowed_command_prefixes: vec!["python3".to_string()],
                            allowed_urls: vec!["https://mcp.example.com/v1".to_string()],
                        },
                        target: McpTarget::Stdio {
                            command: "python3".to_string(),
                            args: vec!["server.py".to_string()],
                        },
                        tools: vec![McpToolFact {
                            name: "echo".to_string(),
                            description: "MCP echo".to_string(),
                            parameters: json!({"type": "object", "properties": {}}),
                        }],
                    }],
                    builtin_names: Vec::new(),
                },
                None,
            )
            .expect("valid MCP registration")
    }

    #[test]
    fn gate_filters_mcp_names_specs_and_calls() {
        let admitted = mcp_registry().with_gate(ToolGate::stable(
            "alice".to_string(),
            vec!["mcp__demo__echo".to_string()],
        ));
        assert!(admitted.names().contains(&"mcp__demo__echo"));
        assert!(
            admitted
                .specs()
                .iter()
                .any(|spec| spec.function.name == "mcp__demo__echo")
        );

        let denied = mcp_registry().with_gate(ToolGate::stable("alice".to_string(), Vec::new()));
        assert!(!denied.names().iter().any(|name| name.starts_with("mcp__")));
        assert!(
            !denied
                .specs()
                .iter()
                .any(|spec| spec.function.name.starts_with("mcp__"))
        );
        let err = denied
            .call("mcp__demo__echo", "{}")
            .expect_err("gate refuses the MCP call before dispatch");
        assert!(err.to_string().contains("tool gate"), "{err}");
    }
}
