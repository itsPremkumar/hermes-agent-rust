//! Real native command executor for the Rust agent.
//!
//! This is the live half of `gateway_tool_exec`: it builds the injected facts from the
//! request, asks the PURE policy to decide, and only then spawns a process. It deliberately
//! runs a conservative read-only allowlist — arbitrary shell commands still require the
//! approval transport, which is not live yet, and are denied with a typed reason instead of
//! being executed without consent. No fake success, no ambient capability inference.
//!
//! Web tools (`web_search`, `web_extract`, and the `web_fetch` alias) are routed to the live
//! [`crate::live_web_tools::WebExecutor`] before the terminal path. Those routes are
//! fail-closed by default: nothing is dialed unless an explicit opt-in configuration is
//! injected through [`executor_with_web_config`] (or enabled through the documented
//! [`WEB_OPT_IN_ENV`] env name, which [`executor`] reads at construction). Refusal reasons
//! are a closed vocabulary — no raw URL, credential, header or peer error text is ever
//! echoed back into model context or logs.

use std::future::Future;
use std::path::PathBuf;
use std::process::Command as ProcessCommand;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Url;
use serde_json::{Value, json};

use crate::error::BackendError;
use crate::gateway_tool_exec::{
    AnswerFacts, CapabilityFacts, EnvEntry, PromptNeeds, TeardownAction, ToolExecFacts,
    decide as decide_exec,
};
use crate::live_web_tools::{MAX_SEARCH_RESULTS, WebError, WebExecutor, redact_url};
use crate::tools::{CommandSink, SinkRequest};

/// Explicit process-level switch for live web tool execution. Set to `1`, `true`, `yes` or
/// `on` (case-insensitive) to opt in. Anything else — including an unset variable — leaves
/// the web routes disabled. This is the ONLY env name that can turn network access on.
pub const WEB_OPT_IN_ENV: &str = "HERMES_RUST_WEB_ENABLED";
/// Optional injected search endpoint, read only when [`WEB_OPT_IN_ENV`] opts in. Without it
/// `web_search` refuses with a typed reason; `web_extract` / `web_fetch` still work. The
/// endpoint is still subject to the full URL safety policy on every request and redirect.
pub const WEB_SEARCH_URL_ENV: &str = "HERMES_RUST_WEB_SEARCH_URL";

const WEB_TIMEOUT: Duration = Duration::from_secs(15);
const WEB_MAX_BYTES: usize = 1_000_000;
const MAX_EXTRACT_URLS: usize = 5;
/// Rejects a dynamic URL string rather than returning it when parsing fails. No fragment of
/// caller input can reach model context through this path.
const INVALID_URL_PLACEHOLDER: &str = "<invalid-url>";

/// Shell metacharacters that can chain or redirect a command. Any occurrence denies the call:
/// the allowlist is about the exact command the model asked for, not what a shell could make
/// of it.
const SHELL_METACHARACTERS: &[char] = &['&', '|', ';', '<', '>', '$', '`', '\n', '\r'];

/// Read-only commands the native executor may run without the approval transport.
const READ_ONLY_COMMANDS: &[&str] = &[
    "echo", "pwd", "whoami", "ls", "dir", "git", "python", "python3", "node", "cargo",
];

fn is_read_only(command: &str) -> bool {
    if command.chars().any(|ch| SHELL_METACHARACTERS.contains(&ch)) {
        return false;
    }
    let first = command
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !READ_ONLY_COMMANDS.contains(&first.as_str()) {
        return false;
    }
    // `git` is allowed only for non-mutating subcommands.
    if first == "git" {
        let mut words = command.split_whitespace().skip(1);
        let sub = words.next().unwrap_or_default().to_ascii_lowercase();
        return matches!(
            sub.as_str(),
            "status" | "log" | "diff" | "branch" | "show" | "rev-parse"
        );
    }
    if first == "python" || first == "python3" || first == "node" || first == "cargo" {
        // Version probes are harmless; anything else may execute arbitrary code.
        return command
            .split_whitespace()
            .skip(1)
            .all(|word| word == "--version" || word == "-V" || word == "-v");
    }
    true
}

fn base_env() -> Vec<EnvEntry> {
    let mut entries: Vec<EnvEntry> = std::env::vars()
        .map(|(key, value)| EnvEntry::new(key, value))
        .collect();
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    entries
}

fn truncate_output(text: &str, cap: usize) -> String {
    if cap == 0 || text.len() <= cap {
        return text.to_string();
    }
    let head = cap * 2 / 5;
    let tail = cap - head;
    format!(
        "{}\n… {} bytes omitted …\n{}",
        &text[..head],
        text.len() - cap,
        &text[text.len() - tail..]
    )
}

fn run_command(command: &str, cwd: &PathBuf, timeout: Duration) -> Result<Value, BackendError> {
    let mut process = if cfg!(windows) {
        let mut cmd = ProcessCommand::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    } else {
        let mut cmd = ProcessCommand::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    process.current_dir(cwd);
    let mut child = process
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| BackendError::Tool(format!("terminal spawn failed: {error}")))?;

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                return Err(BackendError::Tool(format!(
                    "terminal command exceeded the {}-second deadline",
                    timeout.as_secs()
                )));
            }
            Err(error) => {
                return Err(BackendError::Tool(format!("terminal wait failed: {error}")));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| BackendError::Tool(format!("terminal output failed: {error}")))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    Ok(json!({
        "output": truncate_output(&text, 50_000),
        "returncode": output.status.code().unwrap_or(-1),
    }))
}

// --------------------------------------------------------------------------- #
// Web sink opt-in configuration (injected; env is read only by `from_env`)
// --------------------------------------------------------------------------- #

/// Injected configuration for the live web routes. Constructing a value performs no I/O;
/// [`WebExecConfig::disabled`] is the fail-closed default and never opens a socket.
#[derive(Debug, Clone)]
pub struct WebExecConfig {
    enabled: bool,
    search_base_url: String,
    allow_private: bool,
    timeout: Duration,
    max_bytes: usize,
}

impl WebExecConfig {
    /// Fail-closed default. No route in the sink may reach a network with this config.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            search_base_url: String::new(),
            allow_private: false,
            timeout: WEB_TIMEOUT,
            max_bytes: WEB_MAX_BYTES,
        }
    }

    /// Explicit opt-in with an injected search endpoint. No environment is read here.
    pub fn enabled(search_base_url: impl Into<String>) -> Self {
        Self {
            enabled: true,
            search_base_url: search_base_url.into(),
            ..Self::disabled()
        }
    }

    /// Read the documented env opt-in. The other variables are read only after the switch is
    /// affirmative, so a misconfiguration cannot silently enable network access.
    pub fn from_env() -> Self {
        let enabled = env_truthy(std::env::var(WEB_OPT_IN_ENV).ok().as_deref());
        if !enabled {
            return Self::disabled();
        }
        Self {
            enabled,
            search_base_url: std::env::var(WEB_SEARCH_URL_ENV).unwrap_or_default(),
            // Private-network access is NEVER granted by an env switch. A host that needs it
            // must inject a config built in code and reviewed as such.
            allow_private: false,
            ..Self::disabled()
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn search_base_url(&self) -> &str {
        &self.search_base_url
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn with_allow_private(mut self, allow_private: bool) -> Self {
        self.allow_private = allow_private;
        self
    }

    fn executor(&self) -> WebExecutor {
        WebExecutor::new(self.timeout, self.max_bytes, self.allow_private)
    }
}

fn env_truthy(value: Option<&str>) -> bool {
    matches!(
        value
            .map(str::trim)
            .map(|text| text.to_ascii_lowercase())
            .as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

fn web_disabled_reason() -> String {
    format!(
        "web: live network access is disabled; set {}=1 to opt in",
        WEB_OPT_IN_ENV
    )
}

/// Re-encode any URL through the shared redactor. A URL that cannot be parsed is replaced by
/// a static placeholder rather than echoed, so credentials in raw input never escape.
fn safe_url(raw: &str) -> String {
    Url::parse(raw)
        .map(|url| redact_url(&url))
        .unwrap_or_else(|_| INVALID_URL_PLACEHOLDER.to_string())
}

/// Closed refusal vocabulary. Every dynamic part of a `WebError` (which may contain a URL,
/// a header value or peer text) is discarded here.
fn web_error_reason(error: &WebError) -> &'static str {
    match error {
        WebError::Policy(_) => "web: URL refused by safety policy",
        WebError::InvalidUrl(_) => "web: invalid URL",
        WebError::Dns(_) => "web: DNS resolution failed",
        WebError::RedirectLimit => "web: redirect limit exceeded",
        WebError::TooLarge => "web: response budget is zero; nothing may be read",
        WebError::ContentType(_) => "web: unsupported content type",
        WebError::Timeout => "web: request timed out",
        WebError::EmptyQuery => "web: search query is empty after normalization",
        WebError::SearchResponse(_) => "web: invalid search response",
        WebError::Http(_) => "web: HTTP request failed",
        WebError::InvalidConfig(_) => "web: executor configuration is invalid",
    }
}

fn tool_reason(error: &BackendError) -> String {
    match error {
        BackendError::Tool(reason) => reason.clone(),
        other => other.to_string(),
    }
}

/// Bridge an async web call from the synchronous `CommandSink`. `block_in_place` follows the
/// approval hub's precedent: it hands the worker back to the multi-thread runtime so the
/// frame loop is never stalled. A current-thread runtime or a thread with no runtime enters
/// the typed-refusal branch instead of blocking or panicking.
fn bridge_web<F, T>(future: F) -> Result<T, BackendError>
where
    F: Future<Output = std::result::Result<T, WebError>>,
{
    let handle = tokio::runtime::Handle::try_current().map_err(|_| {
        BackendError::Tool("web: no async runtime available to drive the request".to_string())
    })?;
    if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
        return Err(BackendError::Tool(
            "web: current-thread runtime cannot safely bridge a blocking web call".to_string(),
        ));
    }
    tokio::task::block_in_place(move || handle.block_on(future))
        .map_err(|error| BackendError::Tool(web_error_reason(&error).to_string()))
}

fn run_web_search(
    web: Option<&WebExecutor>,
    config: &WebExecConfig,
    args: &Value,
) -> Result<Value, BackendError> {
    let Some(executor) = web else {
        return Err(BackendError::Tool(web_disabled_reason()));
    };
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if query.trim().is_empty() {
        return Err(BackendError::Tool(
            "web_search: missing or empty 'query'".to_string(),
        ));
    }
    let base_url = config.search_base_url();
    if base_url.trim().is_empty() {
        return Err(BackendError::Tool(format!(
            "web_search: no search endpoint configured; set {}=1 and {} to opt in",
            WEB_OPT_IN_ENV, WEB_SEARCH_URL_ENV
        )));
    }
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .min(MAX_SEARCH_RESULTS as u64) as usize;
    let hits = bridge_web(executor.search(query, base_url))?;
    let results: Vec<Value> = hits
        .into_iter()
        .take(limit)
        .filter_map(|hit| {
            Url::parse(&hit.url).ok().map(|url| {
                json!({
                    "title": hit.title,
                    "url": redact_url(&url),
                    "snippet": hit.snippet,
                })
            })
        })
        .collect();
    Ok(json!({ "results": results }))
}

fn run_web_fetch(web: Option<&WebExecutor>, args: &Value) -> Result<Value, BackendError> {
    let Some(executor) = web else {
        return Err(BackendError::Tool(web_disabled_reason()));
    };
    let urls: Vec<&str> = args
        .get("urls")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect())
        .or_else(|| args.get("url").and_then(Value::as_str).map(|url| vec![url]))
        .unwrap_or_default();
    if urls.is_empty() {
        return Err(BackendError::Tool(
            "web_extract: 'urls' must be a non-empty array of strings".to_string(),
        ));
    }
    let mut pages = Vec::with_capacity(urls.len().min(MAX_EXTRACT_URLS));
    for raw in urls.into_iter().take(MAX_EXTRACT_URLS) {
        let page = match bridge_web(executor.fetch(raw)) {
            Ok(result) => json!({
                "url": safe_url(&result.final_url),
                "title": "",
                "content": result.text,
                "error": Value::Null,
                "truncated": result.truncated,
                "status": result.status,
            }),
            Err(error) => {
                let reason = tool_reason(&error);
                json!({
                    "url": safe_url(raw),
                    "title": "",
                    "content": "",
                    "error": reason,
                    "blocked_by_policy": reason.contains("safety policy"),
                })
            }
        };
        pages.push(page);
    }
    Ok(Value::Array(pages))
}

/// An affirmative viewer answer. Anything else is a denial — never a silent acceptance.
fn approval_granted(answer: &Value) -> bool {
    match answer {
        Value::Bool(flag) => *flag,
        Value::String(text) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "approve" | "approved" | "yes" | "y" | "allow" | "ok"
        ),
        Value::Object(map) => {
            map.get("approved").and_then(Value::as_bool) == Some(true)
                || map.get("ok").and_then(Value::as_bool) == Some(true)
                || matches!(
                    map.get("choice")
                        .or_else(|| map.get("decision"))
                        .and_then(Value::as_str)
                        .map(|value| value.to_ascii_lowercase()),
                    Some(value) if value == "approve" || value == "approved" || value == "yes"
                )
        }
        _ => false,
    }
}

/// Build a real `CommandSink` bound to one workspace root and the approval hub. The web opt-in
/// is read from [`WEB_OPT_IN_ENV`] here; pass [`executor_with_web_config`] when the host owns
/// a config object and wants to inject it explicitly instead. Mutating commands ask the
/// attached viewer through the hub and deny when nobody answers; read-only commands run
/// straight through. The caller must invoke this sink off the async frame loop (the turn loop
/// does).
pub fn executor(allowed_root: PathBuf, hub: crate::gateway_approval::ApprovalHub) -> CommandSink {
    executor_with_web_config(allowed_root, hub, WebExecConfig::from_env())
}

/// Same terminal executor as [`executor`], with an explicitly injected web configuration.
/// Web routes stay fail-closed while [`WebExecConfig::is_enabled`] is false.
pub fn executor_with_web_config(
    allowed_root: PathBuf,
    hub: crate::gateway_approval::ApprovalHub,
    web_config: WebExecConfig,
) -> CommandSink {
    let web = if web_config.is_enabled() {
        Some(Arc::new(web_config.executor()))
    } else {
        None
    };
    Arc::new(move |request: &SinkRequest| {
        match request.tool {
            "web_search" => return run_web_search(web.as_deref(), &web_config, &request.args),
            "web_extract" | "web_fetch" => return run_web_fetch(web.as_deref(), &request.args),
            _ => {}
        }
        if request.tool != "terminal" {
            // A real process registry is not live yet; fail closed for every other side effect.
            return Err(BackendError::Tool(format!(
                "{}: no native executor configured",
                request.tool
            )));
        }
        let Some(command) = request.args.get("command").and_then(Value::as_str) else {
            return Err(BackendError::Tool(
                "terminal: missing command; policy denied".to_string(),
            ));
        };
        let read_only = is_read_only(command);
        if !read_only {
            let sid = hub.current_session();
            let answer = hub
                .request(
                    "approval",
                    &sid,
                    &json!({
                        "command": command,
                        "reason": "terminal command requires approval"
                    }),
                    Duration::from_secs(300),
                )
                .map_err(|error| {
                    BackendError::Tool(format!("terminal approval failed: {error:?}"))
                })?;
            if !approval_granted(&answer) {
                return Err(BackendError::Tool(
                    "terminal denied: viewer did not approve the command".to_string(),
                ));
            }
        }
        let workdir = request
            .args
            .get("workdir")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| allowed_root.clone());
        if !workdir.starts_with(&allowed_root) {
            return Err(BackendError::Tool(
                "terminal: workdir escapes the workspace root".to_string(),
            ));
        }
        let timeout = request.args.get("timeout").and_then(Value::as_i64);
        let facts = ToolExecFacts {
            tool: "terminal".to_string(),
            args: request.args.clone(),
            timeout,
            command: Some(command.to_string()),
            command_type: "str".to_string(),
            command_bearing: true,
            cwd: workdir.to_string_lossy().into_owned(),
            allowed_root: allowed_root.to_string_lossy().into_owned(),
            env: base_env(),
            // Consent was already collected through the hub above; the pure policy still owns
            // cwd, timeout, allowlist and output gates.
            capabilities: CapabilityFacts {
                approval: !read_only,
                ..CapabilityFacts::default()
            },
            needs: PromptNeeds::default(),
            answers: AnswerFacts {
                approval: Some(crate::gateway_tool_exec::ApprovalAnswer::Approved),
                ..AnswerFacts::default()
            },
            toolset_enabled: true,
            check_fn_ok: true,
            profile_scope: "default".to_string(),
            teardown_action: TeardownAction::None,
            ..ToolExecFacts::default()
        };
        let verdict = decide_exec(&facts);
        if verdict.action != crate::gateway_tool_exec::ExecAction::Execute {
            return Err(BackendError::Tool(format!(
                "terminal denied: {:?}",
                verdict.deny_reason
            )));
        }
        run_command(
            command,
            &workdir,
            Duration::from_secs(verdict.effective_timeout_s.max(1)),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_allowlist_is_conservative() {
        assert!(is_read_only("echo hi"));
        assert!(is_read_only("git status"));
        assert!(is_read_only("python --version"));
        assert!(!is_read_only("rm -rf /"));
        assert!(!is_read_only("echo hi && rm -rf /"));
        assert!(!is_read_only("git push"));
        assert!(!is_read_only("python -c 'print(1)'"));
    }

    #[test]
    fn truncation_keeps_head_and_tail_within_cap() {
        let text = "x".repeat(1000);
        let truncated = truncate_output(&text, 100);
        assert!(truncated.len() <= 130, "{}", truncated.len());
        assert!(truncated.contains("bytes omitted"));
    }

    #[test]
    fn sink_runs_an_allowlisted_command_and_denies_a_mutating_one() {
        let root = std::env::current_dir().expect("cwd");
        let sink = executor_with_web_config(
            root,
            crate::gateway_approval::ApprovalHub::new(),
            WebExecConfig::disabled(),
        );
        let ok = sink(&SinkRequest {
            tool: "terminal",
            args: json!({"command": "echo native-exec-smoke"}),
        })
        .expect("allowlisted command executes");
        assert_eq!(ok["returncode"], 0);
        assert!(
            ok["output"]
                .as_str()
                .unwrap_or_default()
                .contains("native-exec-smoke")
        );
        let denied = sink(&SinkRequest {
            tool: "terminal",
            args: json!({"command": "del important.txt"}),
        });
        assert!(denied.is_err(), "mutating commands must fail closed");
    }

    #[test]
    fn web_routes_are_fail_closed_by_default() {
        let sink = executor_with_web_config(
            std::env::current_dir().expect("cwd"),
            crate::gateway_approval::ApprovalHub::new(),
            WebExecConfig::disabled(),
        );
        for (tool, args) in [
            ("web_search", json!({"query": "hello"})),
            ("web_extract", json!({"urls": ["https://example.com"]})),
            ("web_fetch", json!({"urls": ["https://example.com"]})),
        ] {
            let error = sink(&SinkRequest { tool, args })
                .expect_err("web routes must refuse without an opt-in");
            let reason = tool_reason(&error);
            assert!(reason.contains("disabled"), "{reason}");
            assert!(reason.contains(WEB_OPT_IN_ENV), "{reason}");
        }
    }

    #[test]
    fn opt_in_config_shape_is_explicit_and_env_is_opt_in_only() {
        assert!(env_truthy(Some("1")));
        assert!(env_truthy(Some(" YES ")));
        assert!(!env_truthy(Some("0")));
        assert!(!env_truthy(None));
        assert!(!WebExecConfig::disabled().is_enabled());
        let config = WebExecConfig::enabled("https://example.invalid/search")
            .with_timeout(Duration::from_secs(1))
            .with_max_bytes(1024)
            .with_allow_private(false);
        assert!(config.is_enabled());
        assert_eq!(config.search_base_url(), "https://example.invalid/search");
    }

    #[test]
    fn opt_in_reaches_the_bridge_and_refuses_without_a_safe_runtime() {
        // Plain #[test] threads have no Tokio runtime. The enabled route must get past the
        // disabled gate and reach the bridge without opening a socket. The two routes report
        // the missing runtime differently: web_search returns a typed top-level error, while
        // web_extract returns one typed error page per requested URL.
        let sink = executor_with_web_config(
            std::env::current_dir().expect("cwd"),
            crate::gateway_approval::ApprovalHub::new(),
            WebExecConfig::enabled("https://example.invalid/search"),
        );

        let search_error = sink(&SinkRequest {
            tool: "web_search",
            args: json!({"query": "hello"}),
        })
        .expect_err("web_search must refuse without a usable runtime");
        let reason = tool_reason(&search_error);
        assert!(reason.contains("no async runtime"), "{reason}");
        assert!(!reason.contains("disabled"), "{reason}");

        // A credential-bearing URL proves the per-page error path never echoes the secret.
        let result = sink(&SinkRequest {
            tool: "web_extract",
            args: json!({"urls": ["https://alice:supersecret@example.com/path?q=1"]}),
        })
        .expect("extract reaches the bridge and reports a typed per-page error");
        let pages = result
            .as_array()
            .expect("extract result is an array of pages");
        assert_eq!(pages.len(), 1);
        let page = &pages[0];
        let error = page
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(!error.is_empty(), "page must carry a typed error: {page}");
        assert!(error.contains("no async runtime"), "{error}");
        assert!(!error.contains("disabled"), "{error}");
        assert_eq!(
            page.get("blocked_by_policy").and_then(Value::as_bool),
            Some(false)
        );
        assert!(
            page.get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .is_empty()
        );
        let serialized = result.to_string();
        assert!(!serialized.contains("supersecret"), "{serialized}");
        assert!(!serialized.contains("alice:"), "{serialized}");
    }

    #[test]
    fn redaction_and_closed_reasons_never_echo_credentials() {
        let redacted = safe_url("https://alice:supersecret@example.com/path?q=1");
        assert!(!redacted.contains("alice"));
        assert!(!redacted.contains("supersecret"));
        assert_eq!(redacted, "https://example.com/path?q=1");
        assert_eq!(safe_url("not a url"), INVALID_URL_PLACEHOLDER);
        // A policy error carrying a hostile string is reduced to a static reason.
        let reason = web_error_reason(&WebError::Policy(
            "https://alice:supersecret@example.com".to_string(),
        ));
        assert!(!reason.contains("supersecret"));
        assert!(reason.contains("safety policy"));
    }
}
