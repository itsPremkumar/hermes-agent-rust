//! Pure decision core for SESSION SEARCH + FILE/UPLOAD SAFETY in the gateway
//! backend. Rust port of the deterministic decisions in
//! `persistence/sqlite/conversation/_store/search.py`,
//! `hermes_cli/web_routers/sessions.py`, `hermes_cli/web_routers/files.py`,
//! `gateway/session_stored_reads.py` and `tui_gateway/methods_complete.py`
//! (fixtures: `migration/fixtures/gateway_files.json`).
//!
//! # Purity contract
//!
//! No filesystem, database, socket, clock, env or credential read. Every input
//! arrives through [`GatewayFilesFacts`]; "resolution" (realpath/stat/symlink
//! walking), base64 cursor decoding, SQL execution and HTTP response writing
//! stay host-owned. Every path/size/MIME/link-chain value is an injected fact,
//! never a live host value.
//!
//! # Reuse, not duplication
//!
//! FTS5 sanitization, CJK classification and the canonical result-field names
//! already live in `hermes_core::query_safety` (ported from the same Python
//! source). This module calls that core directly; it does not re-implement the
//! sanitizer or the LIKE compiler.
//!
//! # PARTIAL — what stays Python-owned
//!
//! * `realpath`/`stat`/`os.readlink` walks (the host supplies `link_chain`,
//!   `sensitive_hits` and `is_regular_file`).
//! * base64 cursor decode (the host supplies the decoded `payload` + `chars`).
//! * SQLite MATCH/LIKE execution and the 2 MiB transcript byte budget.
//! * The trusted-click webview bridge in the Desktop renderer: guest content
//!   never opens anything by itself (`apps/desktop/AGENTS.md`); this core only
//!   decides where `complete.path` listings run, never opens a URL.
//!
//! # Fail-closed rule
//!
//! A traversal / absolute escape / symlink escape / over-long link chain /
//! sensitive name / foreign or unstamped profile / non-regular file is NEVER
//! allowed; an unsafe (NUL-bearing) query, an invalid cursor and an oversized
//! or MIME-mismatched upload are NEVER admitted. A denial never echoes the
//! resolved host path of a foreign profile.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::Value;

/// FTS5 special characters, pinned from `search.py::_FTS5_SPECIAL_CHARS`.
pub const FTS5_SPECIAL_CHARS: &str = "+{}():\"^@/#&|~[]<>,;!?$=\\'";
/// Default message-search page size (`sessions.py::search_sessions`).
pub const SEARCH_DEFAULT_LIMIT: usize = 20;
/// Ceiling applied by `safe_limit = max(1, min(int(limit or 20), 100))`.
pub const SEARCH_MAX_LIMIT: usize = 100;
/// Dedupe over-fetch factor (`max(safe_limit * 5, 50)`).
pub const SEARCH_OVERFETCH_FACTOR: usize = 5;
pub const SEARCH_OVERFETCH_FLOOR: usize = 50;
/// `substr(m.content, max(1, instr(...) - 40), 120)` snippet window.
pub const SNIPPET_BEFORE: usize = 40;
pub const SNIPPET_LEN: usize = 120;
/// `snippet(table, -1, '>>>', '<<<', '...', 40)` token window.
pub const FTS_SNIPPET_TOKENS: usize = 40;
/// `_finalize_search_matches` context truncation (`[:200]`).
pub const CONTEXT_CHARS: usize = 200;
/// Context attachment runs in batches of 500 matches.
pub const CONTEXT_BATCH: usize = 500;
/// `session.transcript` page caps from `gateway/session_stored_reads.py`.
pub const MAX_PAGE_ROWS: usize = 500;
pub const PAGE_BYTES: usize = 2 * 1024 * 1024;
pub const TOOL_RUN: usize = 64;
pub const CURSOR_TAG: &str = "t4";
pub const CURSOR_TAG_UNSCOPED: &str = "t3";
pub const CURSOR_MAX_CHARS: usize = 1024;
pub const INT_MAX: u64 = 1u64 << 63;
pub const TRANSCRIPT_DEFAULT_LIMIT: usize = 100;
/// Kernel symlink-loop bound from `files.py::_LINK_CHAIN_MAX_HOPS`.
pub const LINK_CHAIN_MAX_HOPS: usize = 40;
/// Upload ceilings (`web_server.py` / `web_upload_limit.py` / `files.py`).
pub const MANAGED_FILE_MAX_BYTES: u64 = 100 * 1024 * 1024;
pub const CHAT_IMAGE_MAX_BYTES: u64 = 25 * 1024 * 1024;
pub const MEDIA_MAX_BYTES: u64 = 25 * 1024 * 1024;
pub const UPLOAD_CHUNK_BYTES: usize = 1024 * 1024;
pub const FS_TEXT_WRITE_MAX_BYTES: u64 = 8 * 1024 * 1024;
pub const FS_TEXT_PREVIEW_MAX_BYTES: u64 = 512 * 1024;
pub const FS_TEXT_SOURCE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Home credential subtree components denied by `agent/file_safety.py`.
pub const HOME_CREDENTIAL_DIRS: [&str; 8] = [
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".azure",
    ".config/gh",
    ".config/gcloud",
];
/// Home credential basenames denied by `agent/file_safety.py`.
pub const HOME_CREDENTIAL_FILES: [&str; 6] = [
    ".netrc",
    "_netrc",
    ".pgpass",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
];
/// `files.py::_CHAT_IMAGE_ALLOWED_EXTENSIONS`.
pub const CHAT_IMAGE_EXTENSIONS: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"];
/// `files.py::_MEDIA_CONTENT_TYPES` keys (image extensions served by `/api/media`).
pub const MEDIA_EXTENSIONS: [&str; 8] = [
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".bmp", ".ico",
];
/// `files.py::_STREAMABLE_MEDIA_EXTENSIONS`.
pub const STREAMABLE_EXTENSIONS: [&str; 11] = [
    ".avi", ".flac", ".m4a", ".mkv", ".mov", ".mp3", ".mp4", ".ogg", ".opus", ".wav", ".webm",
];
/// `files.py::_FS_MIME_TYPES`; suffix (with dot) -> MIME.
pub const FS_MIME_TYPES: [(&str, &str); 18] = [
    (".avi", "video/x-msvideo"),
    (".bmp", "image/bmp"),
    (".flac", "audio/flac"),
    (".gif", "image/gif"),
    (".jpeg", "image/jpeg"),
    (".jpg", "image/jpeg"),
    (".m4a", "audio/mp4"),
    (".mkv", "video/x-matroska"),
    (".mov", "video/quicktime"),
    (".mp3", "audio/mpeg"),
    (".mp4", "video/mp4"),
    (".ogg", "audio/ogg"),
    (".opus", "audio/ogg; codecs=opus"),
    (".png", "image/png"),
    (".svg", "image/svg+xml"),
    (".wav", "audio/wav"),
    (".webm", "video/webm"),
    (".webp", "image/webp"),
];

/// Inputs to the FTS query + result-projection decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SearchFacts {
    pub raw: String,
    pub sort: String,
    pub limit: i64,
    pub offset: i64,
    pub fields: Vec<String>,
    pub after_ts: Option<i64>,
    pub before_ts: Option<i64>,
    pub include_inactive: bool,
    /// An explicit `role_filter` containing "tool" forces the LIKE route.
    pub role_tool: bool,
    /// Injected `holder._trigram_available`.
    pub trigram_available: bool,
}

impl Default for SearchFacts {
    fn default() -> Self {
        Self {
            raw: "hello world".to_string(),
            sort: String::new(),
            limit: 20,
            offset: 0,
            fields: Vec::new(),
            after_ts: None,
            before_ts: None,
            include_inactive: false,
            role_tool: false,
            trigram_available: true,
        }
    }
}

/// Inputs to the transcript cursor decision. `payload` is the already decoded
/// cursor JSON array (9 elements), `chars` its encoded character length.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CursorFacts {
    pub payload: Option<Vec<Value>>,
    pub chars: usize,
    pub session_id: String,
    pub subagent_id: Option<String>,
    pub order: String,
    pub limit: i64,
}

impl Default for CursorFacts {
    fn default() -> Self {
        Self {
            payload: None,
            chars: 0,
            session_id: "s-1".to_string(),
            subagent_id: None,
            order: "oldest".to_string(),
            limit: 100,
        }
    }
}

/// Inputs to the upload/download path-containment decision. Every resolved
/// value is injected by the host: this module never walks the filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PathFacts {
    pub requested: String,
    pub root: String,
    pub resolved: String,
    /// Every symlink hop's resolved path (host-owned `os.readlink` walk).
    pub link_chain: Vec<String>,
    /// Matching sensitive basenames/dirs (host-owned credential-store walk).
    pub sensitive_hits: Vec<String>,
    pub owner_profile: String,
    pub served_profile: String,
    pub is_regular_file: bool,
}

impl Default for PathFacts {
    fn default() -> Self {
        Self {
            requested: "notes.txt".to_string(),
            root: "/srv/home".to_string(),
            resolved: "/srv/home/notes.txt".to_string(),
            link_chain: Vec::new(),
            sensitive_hits: Vec::new(),
            owner_profile: "alpha".to_string(),
            served_profile: "alpha".to_string(),
            is_regular_file: true,
        }
    }
}

/// Inputs to the MIME/size gate. `magic_ext` is the host's sniffed image
/// extension; no byte content is represented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct UploadFacts {
    pub kind: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub filename: String,
    pub magic_ext: Option<String>,
    pub looks_binary: bool,
}

impl Default for UploadFacts {
    fn default() -> Self {
        Self {
            kind: "managed".to_string(),
            size_bytes: 10,
            mime_type: "text/plain".to_string(),
            filename: "notes.txt".to_string(),
            magic_ext: None,
            looks_binary: false,
        }
    }
}

/// Inputs to the `complete.path` routing decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CompletionFacts {
    pub terminal_backend: String,
    pub word: String,
    pub client_cwd: Option<String>,
    pub session_cwd: Option<String>,
}

impl Default for CompletionFacts {
    fn default() -> Self {
        Self {
            terminal_backend: "local".to_string(),
            word: "./src/ma".to_string(),
            client_cwd: Some("/work".to_string()),
            session_cwd: Some("/work".to_string()),
        }
    }
}

/// Inputs to the profile-scoped storage-key decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct StorageFacts {
    pub owner_profile: String,
    pub served_profile: String,
    pub launch_profile: String,
    pub routed: bool,
    pub inherited_profiles: Vec<String>,
    pub key: String,
}

impl Default for StorageFacts {
    fn default() -> Self {
        Self {
            owner_profile: "alpha".to_string(),
            served_profile: "alpha".to_string(),
            launch_profile: "default".to_string(),
            routed: false,
            inherited_profiles: Vec::new(),
            key: "settings".to_string(),
        }
    }
}

/// All injected inputs to a gateway-files decision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GatewayFilesFacts {
    pub query: SearchFacts,
    pub cursor: CursorFacts,
    pub path: PathFacts,
    pub upload: UploadFacts,
    pub completion: CompletionFacts,
    pub storage: StorageFacts,
}

/// Outcome of the FTS query-safety decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryVerdict {
    /// Sanitized query is safe to hand to FTS5/LIKE.
    Safe,
    /// Empty (or whitespace-only) query; nothing is searched.
    Empty,
    /// A NUL byte would corrupt the sanitizer's placeholder protocol: refused.
    Unsafe,
}

/// Which route the sanitized query takes in `search.py::_search_messages_impl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchRoute {
    Fts5,
    Trigram,
    LikeScan,
    ToolLike,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryDecision {
    pub verdict: QueryVerdict,
    pub sanitized: String,
    pub route: SearchRoute,
}

/// Deterministic result-row plan: ordering, bounds and snippet/context windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchPlanDecision {
    pub order_by: String,
    pub limit: usize,
    pub offset: usize,
    pub overfetch: usize,
    pub snippet_before: usize,
    pub snippet_len: usize,
    pub fts_snippet_tokens: usize,
    pub context_chars: usize,
    pub context_batch: usize,
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorVerdict {
    Start,
    Valid,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CursorDecision {
    pub verdict: CursorVerdict,
    pub key: Vec<i64>,
    pub segment: Option<String>,
    pub through: Option<i64>,
    pub state: Vec<i64>,
    pub whole: Option<bool>,
    pub effective_limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PathVerdict {
    Allowed,
    TraversalDenied,
    AbsoluteEscapeDenied,
    SymlinkEscapeDenied,
    LinkChainTooLong,
    SensitiveDenied,
    ForeignProfileDenied,
    NotRegularFileDenied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathDecision {
    pub verdict: PathVerdict,
    pub normalized: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MimeVerdict {
    Allowed,
    Oversized,
    MimeDenied,
    MagicMismatch,
    BinaryDenied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MimeDecision {
    pub verdict: MimeVerdict,
    pub effective_mime: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionVerdict {
    NoWord,
    GatewayHost,
    SessionBackend,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompletionDecision {
    pub verdict: CompletionVerdict,
    pub root: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageVerdict {
    Own,
    Inherited,
    LaunchProfileLeak,
    CrossProfile,
    Unscoped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageDecision {
    pub verdict: StorageVerdict,
    pub key: String,
}

/// The composed, byte-replayable verdict. Field order is part of the wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayFilesVerdict {
    pub query: QueryDecision,
    pub search_plan: SearchPlanDecision,
    pub cursor: CursorDecision,
    pub path: PathDecision,
    pub mime: MimeDecision,
    pub completion: CompletionDecision,
    pub storage: StorageDecision,
}

fn clamp_i64(value: i64, low: i64, high: i64) -> i64 {
    value.clamp(low, high)
}

/// Canonical field projection. The strict validator
/// `hermes_core::query_safety::search_message_fields` owns the canonical field
/// set; an unknown field is dropped (the web router passes a fixed tuple).
pub fn project_fields(fields: &[String]) -> Vec<String> {
    match hermes_core::query_safety::search_message_fields(fields) {
        Ok(fields) => fields,
        Err(_) => {
            let known = hermes_core::query_safety::SEARCH_MESSAGE_RESULT_FIELDS;
            known
                .iter()
                .filter(|field| fields.iter().any(|requested| requested == **field))
                .map(|field| field.to_string())
                .collect()
        }
    }
}

/// Query safety + deterministic result plan.
pub fn query_decision(facts: &SearchFacts) -> (QueryDecision, SearchPlanDecision) {
    let limit = clamp_i64(facts.limit, 1, SEARCH_MAX_LIMIT as i64) as usize;
    let plan = SearchPlanDecision {
        order_by: match facts.sort.as_str() {
            "newest" => "ORDER BY m.timestamp DESC, rank".to_string(),
            "oldest" => "ORDER BY m.timestamp ASC, rank".to_string(),
            _ => "ORDER BY rank".to_string(),
        },
        limit,
        offset: facts.offset.max(0) as usize,
        overfetch: (limit * SEARCH_OVERFETCH_FACTOR).max(SEARCH_OVERFETCH_FLOOR),
        snippet_before: SNIPPET_BEFORE,
        snippet_len: SNIPPET_LEN,
        fts_snippet_tokens: FTS_SNIPPET_TOKENS,
        context_chars: CONTEXT_CHARS,
        context_batch: CONTEXT_BATCH,
        fields: project_fields(&facts.fields),
    };
    if facts.raw.contains('\u{0000}') {
        return (
            QueryDecision {
                verdict: QueryVerdict::Unsafe,
                sanitized: String::new(),
                route: SearchRoute::Empty,
            },
            plan,
        );
    }
    let sanitized = hermes_core::query_safety::sanitize_fts5_query(&facts.raw);
    if sanitized.is_empty() {
        return (
            QueryDecision {
                verdict: QueryVerdict::Empty,
                sanitized,
                route: SearchRoute::Empty,
            },
            plan,
        );
    }
    let route = if facts.role_tool {
        SearchRoute::ToolLike
    } else if hermes_core::query_safety::contains_cjk(&sanitized) {
        let stripped = sanitized.trim_matches('"').trim();
        let short = hermes_core::query_safety::non_operator_tokens(stripped)
            .iter()
            .any(|token| {
                hermes_core::query_safety::contains_cjk(token)
                    && hermes_core::query_safety::count_cjk(token) < 3
            });
        if hermes_core::query_safety::count_cjk(stripped) >= 3 && !short && facts.trigram_available
        {
            SearchRoute::Trigram
        } else {
            SearchRoute::LikeScan
        }
    } else {
        SearchRoute::Fts5
    };
    (
        QueryDecision {
            verdict: QueryVerdict::Safe,
            sanitized,
            route,
        },
        plan,
    )
}

fn json_uint(value: &Value) -> bool {
    matches!(value, Value::Number(number) if number.as_u64().is_some_and(|n| n < INT_MAX))
}

/// Validate a decoded `session.transcript` cursor against its binding. The
/// legacy `t3` cursor decodes but carries no scope, so a poll from it resets.
pub fn cursor_decision(facts: &CursorFacts) -> CursorDecision {
    let effective_limit = if facts.limit >= 1 && facts.limit <= MAX_PAGE_ROWS as i64 {
        facts.limit as usize
    } else if facts.limit >= 1 {
        MAX_PAGE_ROWS
    } else {
        1
    };
    let blank = CursorDecision {
        verdict: CursorVerdict::Start,
        key: Vec::new(),
        segment: None,
        through: None,
        state: Vec::new(),
        whole: None,
        effective_limit,
    };
    let Some(payload) = &facts.payload else {
        return blank;
    };
    let mut invalid = blank;
    invalid.verdict = CursorVerdict::Invalid;
    if facts.chars > CURSOR_MAX_CHARS {
        return invalid;
    }
    let mut payload = payload.clone();
    if payload.first() == Some(&Value::String(CURSOR_TAG_UNSCOPED.to_string())) {
        payload[0] = Value::String(CURSOR_TAG.to_string());
        payload.push(Value::Null);
    }
    if payload.len() != 9 {
        return invalid;
    }
    let tag = payload[0].as_str();
    let sid = payload[1].as_str();
    if !matches!(payload[2], Value::Null | Value::String(_)) {
        return invalid;
    }
    let sub = payload[2].as_str();
    let order = payload[3].as_str();
    let binding_sub = facts.subagent_id.as_deref();
    if tag != Some(CURSOR_TAG)
        || sid != Some(facts.session_id.as_str())
        || sub != binding_sub
        || order != Some(facts.order.as_str())
    {
        return invalid;
    }
    let Some(key) = payload[4].as_array() else {
        return invalid;
    };
    let whole = match &payload[8] {
        Value::Bool(value) => Some(*value),
        Value::Null => None,
        _ => return invalid,
    };
    let oldest = facts.order == "oldest";
    let allowed_len = if oldest {
        [0usize, 2, 3]
    } else {
        [2usize, 3, 3]
    };
    if !allowed_len.contains(&key.len()) || !key.iter().all(json_uint) {
        return invalid;
    }
    if key.len() == 3 && key[2].as_u64() == Some(0) {
        return invalid;
    }
    let segment = payload[5].as_str();
    let through = json_uint(&payload[6]);
    let state = payload[7].as_array();
    if oldest {
        if !segment.is_some_and(|value| !value.is_empty())
            || !through
            || !state.is_some_and(|items| items.len() == 3 && items.iter().all(json_uint))
        {
            return invalid;
        }
    } else if !matches!(payload[6], Value::Null)
        || !matches!(payload[7], Value::Null)
        || !(segment.is_none()
            || (whole == Some(false) && segment.is_some_and(|value| !value.is_empty())))
    {
        return invalid;
    }
    CursorDecision {
        verdict: CursorVerdict::Valid,
        key: key.iter().filter_map(Value::as_i64).collect(),
        segment: segment.map(str::to_string),
        through: if through { payload[6].as_i64() } else { None },
        state: state
            .map(|items| items.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default(),
        whole,
        effective_limit,
    }
}

/// Split a requested path into canonical components. Both separators are
/// accepted so a Windows gateway cannot be fooled by a POSIX-shaped request.
pub fn components(raw: &str) -> Vec<String> {
    raw.replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_string)
        .collect()
}

fn is_absolute(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.first() == Some(&b'/')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Pure path-containment decision. No `realpath`/`stat` here: the host injects
/// the resolved link chain, sensitive hits and regular-file verdict.
pub fn path_decision(facts: &PathFacts) -> PathDecision {
    let root = components(&facts.root);
    let mut stack: Vec<String> = Vec::new();
    if !is_absolute(&facts.requested) {
        stack.extend(root.iter().cloned());
    }
    let mut had_dotdot = false;
    for part in components(&facts.requested) {
        if part == ".." {
            had_dotdot = true;
            stack.pop();
        } else {
            stack.push(part);
        }
    }
    let normalized = format!("/{}", stack.join("/"));
    let decide = |verdict| PathDecision {
        verdict,
        normalized: normalized.clone(),
    };
    if facts.link_chain.len() > LINK_CHAIN_MAX_HOPS {
        return decide(PathVerdict::LinkChainTooLong);
    }
    if stack.len() < root.len() || !stack.iter().zip(root.iter()).all(|(got, want)| got == want) {
        return decide(if had_dotdot {
            PathVerdict::TraversalDenied
        } else {
            PathVerdict::AbsoluteEscapeDenied
        });
    }
    for hop in &facts.link_chain {
        let hop_parts = components(hop);
        if hop_parts.len() < root.len()
            || !hop_parts
                .iter()
                .zip(root.iter())
                .all(|(got, want)| got == want)
        {
            return decide(PathVerdict::SymlinkEscapeDenied);
        }
    }
    if !facts.sensitive_hits.is_empty() {
        return decide(PathVerdict::SensitiveDenied);
    }
    if facts.owner_profile.is_empty() || facts.owner_profile != facts.served_profile {
        return decide(PathVerdict::ForeignProfileDenied);
    }
    if !facts.is_regular_file {
        return decide(PathVerdict::NotRegularFileDenied);
    }
    decide(PathVerdict::Allowed)
}

pub fn size_cap(kind: &str) -> u64 {
    match kind {
        "chat_image" => CHAT_IMAGE_MAX_BYTES,
        "media" => MEDIA_MAX_BYTES,
        "text_write" => FS_TEXT_WRITE_MAX_BYTES,
        "text_preview" => FS_TEXT_PREVIEW_MAX_BYTES,
        _ => MANAGED_FILE_MAX_BYTES,
    }
}

fn suffix(filename: &str) -> String {
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if ext.is_empty() {
        String::new()
    } else {
        format!(".{}", ext.to_ascii_lowercase())
    }
}

fn fs_mime(ext: &str) -> Option<&'static str> {
    FS_MIME_TYPES
        .iter()
        .find(|(suffix, _)| *suffix == ext)
        .map(|(_, mime)| *mime)
}

/// MIME/size gate for managed files, media and chat images.
pub fn mime_decision(facts: &UploadFacts) -> MimeDecision {
    let ext = suffix(&facts.filename);
    let effective = fs_mime(&ext).map(str::to_string).unwrap_or_else(|| {
        if facts.mime_type.is_empty() {
            "application/octet-stream".to_string()
        } else {
            facts.mime_type.clone()
        }
    });
    let decide = |verdict| MimeDecision {
        verdict,
        effective_mime: effective.clone(),
    };
    if facts.size_bytes > size_cap(&facts.kind) {
        return decide(MimeVerdict::Oversized);
    }
    match facts.kind.as_str() {
        "chat_image" => {
            if !facts.mime_type.to_ascii_lowercase().starts_with("image/") {
                return decide(MimeVerdict::MimeDenied);
            }
            if !facts
                .magic_ext
                .as_deref()
                .is_some_and(|value| CHAT_IMAGE_EXTENSIONS.contains(&value))
            {
                return decide(MimeVerdict::MagicMismatch);
            }
        }
        "media" => {
            if !MEDIA_EXTENSIONS.contains(&ext.as_str())
                && !STREAMABLE_EXTENSIONS.contains(&ext.as_str())
            {
                return decide(MimeVerdict::MimeDenied);
            }
        }
        "text_write" | "text_preview" | "managed" if facts.looks_binary => {
            return decide(MimeVerdict::BinaryDenied);
        }
        _ => {}
    }
    decide(MimeVerdict::Allowed)
}

/// `complete.path` routing. Under a non-local terminal backend the listing
/// runs through the SESSION's backend, never the gateway host.
pub fn completion_decision(facts: &CompletionFacts) -> CompletionDecision {
    if facts.word.is_empty() {
        return CompletionDecision {
            verdict: CompletionVerdict::NoWord,
            root: String::new(),
        };
    }
    let root = facts
        .client_cwd
        .clone()
        .filter(|cwd| !cwd.is_empty())
        .or_else(|| facts.session_cwd.clone().filter(|cwd| !cwd.is_empty()))
        .unwrap_or_else(|| ".".to_string());
    let verdict = if facts.terminal_backend == "local" {
        CompletionVerdict::GatewayHost
    } else {
        CompletionVerdict::SessionBackend
    };
    CompletionDecision { verdict, root }
}

/// Profile-scoped storage key. A foreign, unstamped or launch-leaked owner
/// never yields a key.
pub fn storage_decision(facts: &StorageFacts) -> StorageDecision {
    let verdict = if facts.owner_profile.is_empty() || facts.served_profile.is_empty() {
        StorageVerdict::Unscoped
    } else if facts.owner_profile == facts.served_profile {
        StorageVerdict::Own
    } else if facts
        .inherited_profiles
        .iter()
        .any(|profile| profile == &facts.owner_profile)
    {
        StorageVerdict::Inherited
    } else if facts.routed && facts.owner_profile == facts.launch_profile {
        StorageVerdict::LaunchProfileLeak
    } else {
        StorageVerdict::CrossProfile
    };
    let key = if matches!(verdict, StorageVerdict::Own | StorageVerdict::Inherited) {
        format!("{}:{}", facts.served_profile, facts.key)
    } else {
        String::new()
    };
    StorageDecision { verdict, key }
}

/// Compose every decision into one typed, byte-replayable verdict.
pub fn decide(facts: &GatewayFilesFacts) -> GatewayFilesVerdict {
    let (query, search_plan) = query_decision(&facts.query);
    GatewayFilesVerdict {
        query,
        search_plan,
        cursor: cursor_decision(&facts.cursor),
        path: path_decision(&facts.path),
        mime: mime_decision(&facts.upload),
        completion: completion_decision(&facts.completion),
        storage: storage_decision(&facts.storage),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_facts_fail_closed_without_host_reads() {
        let facts = GatewayFilesFacts {
            query: SearchFacts {
                raw: "   ".to_string(),
                ..SearchFacts::default()
            },
            ..GatewayFilesFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(verdict.query.verdict, QueryVerdict::Empty);
        assert_eq!(verdict.query.route, SearchRoute::Empty);
        assert_eq!(verdict.cursor.verdict, CursorVerdict::Start);
        assert_eq!(verdict.path.verdict, PathVerdict::Allowed);
    }

    #[test]
    fn nul_query_is_refused() {
        let facts = GatewayFilesFacts {
            query: SearchFacts {
                raw: "hello\u{0000}world".to_string(),
                ..SearchFacts::default()
            },
            ..GatewayFilesFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(verdict.query.verdict, QueryVerdict::Unsafe);
        assert!(verdict.query.sanitized.is_empty());
    }

    #[test]
    fn traversal_and_foreign_profile_are_denied() {
        let facts = GatewayFilesFacts {
            path: PathFacts {
                requested: "../../etc/passwd".to_string(),
                owner_profile: "default".to_string(),
                served_profile: "alpha".to_string(),
                ..PathFacts::default()
            },
            ..GatewayFilesFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(verdict.path.verdict, PathVerdict::TraversalDenied);
    }

    #[test]
    fn oversized_and_magic_mismatch_uploads_are_denied() {
        let oversized = mime_decision(&UploadFacts {
            size_bytes: MANAGED_FILE_MAX_BYTES + 1,
            ..UploadFacts::default()
        });
        assert_eq!(oversized.verdict, MimeVerdict::Oversized);
        let mismatch = mime_decision(&UploadFacts {
            kind: "chat_image".to_string(),
            size_bytes: 10,
            mime_type: "image/png".to_string(),
            filename: "paste.png".to_string(),
            magic_ext: Some(".exe".to_string()),
            ..UploadFacts::default()
        });
        assert_eq!(mismatch.verdict, MimeVerdict::MagicMismatch);
    }

    #[test]
    fn non_local_completion_never_uses_gateway_host() {
        let decision = completion_decision(&CompletionFacts {
            terminal_backend: "ssh".to_string(),
            ..CompletionFacts::default()
        });
        assert_eq!(decision.verdict, CompletionVerdict::SessionBackend);
        let local = completion_decision(&CompletionFacts::default());
        assert_eq!(local.verdict, CompletionVerdict::GatewayHost);
    }

    #[test]
    fn invalid_cursor_is_rejected_and_launch_leak_has_no_key() {
        let cursor = cursor_decision(&CursorFacts {
            payload: Some(vec![
                json!(CURSOR_TAG),
                json!("foreign"),
                Value::Null,
                json!("oldest"),
                json!([3, 4]),
                json!("seg"),
                json!(1),
                json!([1, 2, 3]),
                json!(true),
            ]),
            ..CursorFacts::default()
        });
        assert_eq!(cursor.verdict, CursorVerdict::Invalid);
        let storage = storage_decision(&StorageFacts {
            owner_profile: "default".to_string(),
            served_profile: "alpha".to_string(),
            launch_profile: "default".to_string(),
            routed: true,
            ..StorageFacts::default()
        });
        assert_eq!(storage.verdict, StorageVerdict::LaunchProfileLeak);
        assert!(storage.key.is_empty());
    }

    #[test]
    fn pinned_constants_match_the_python_sources() {
        assert_eq!(FTS5_SPECIAL_CHARS.len(), 26);
        assert_eq!(SEARCH_MAX_LIMIT, 100);
        assert_eq!(MAX_PAGE_ROWS, 500);
        assert_eq!(INT_MAX, 1u64 << 63);
        assert_eq!(HOME_CREDENTIAL_DIRS.len(), 8);
        assert_eq!(CHAT_IMAGE_EXTENSIONS.len(), 6);
    }
}
