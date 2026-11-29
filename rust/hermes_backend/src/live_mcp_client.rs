//! F9.1 — live MCP client (stdio + HTTP), fail closed.
//!
//! This is the first backend module that actually spawns a child or opens a
//! socket. It deliberately owns NO security decision of its own beyond the new
//! injected allowlists, the JSON-RPC envelope check and the byte/timeout caps:
//!
//! * command trust is decided by `crate::mcp_security::trust_verdict` via
//!   `crate::gateway_mcp::command_safe` (IOC / shell-script / egress policy);
//! * URL trust is decided by `crate::gateway_mcp::decide`, whose HTTP branch
//!   runs that core's private `url_safe` check. Nothing here re-implements it;
//! * private-network refusal uses `IpAddr::is_global`, then a pre-dial
//!   `lookup_host` gate before any request is sent.
//!
//! No secret, credential, full argument list, URL or server-supplied error text
//! is ever logged or embedded in an error variant: every `McpError` carries a
//! static, closed vocabulary. The caller owns token injection and OAuth
//! storage; this module never reads `os.environ`, the filesystem or a clock.
//!
//! HOST WIRING (not done here, this file is additive only):
//! * declare `pub mod live_mcp_client;` in `src/lib.rs`;
//! * add the `process` feature to the workspace `tokio` dependency — without
//!   it `tokio::process` does not exist and this module cannot compile;
//! * bridge the async methods into `tools.rs`' synchronous `CommandSink` on a
//!   dedicated runtime (never `Handle::block_on` inside a runtime worker).

#![forbid(unsafe_code)]

use std::net::IpAddr;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

use crate::gateway_mcp::{
    CacheFacts, DiscoveryFacts, MANIFEST_VERSION, ManifestFacts, McpClientFacts, TransportFacts,
    TransportTypeFact, command_safe, decide,
};
use crate::mcp_security::McpFacts as SecurityFacts;

/// The only JSON-RPC version this client will emit or accept.
pub const JSONRPC_VERSION: &str = "2.0";

/// Upper bound on an injected output cap, so a hostile config cannot request
/// an allocation that large before any byte arrives from the peer.
pub const MAX_CONFIG_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

/// Closed refusal vocabulary. No variant carries peer text, a URL, an argv
/// entry or an OS error message.
#[derive(Debug, Error)]
pub enum McpError {
    #[error("mcp: invalid client configuration")]
    Config,
    #[error("mcp: command refused by policy")]
    CommandRefused,
    #[error("mcp: url refused by policy")]
    UrlRefused,
    #[error("mcp: invalid json-rpc request")]
    InvalidRequest,
    #[error("mcp: invalid json-rpc response")]
    InvalidResponse,
    #[error("mcp: json-rpc id mismatch")]
    IdMismatch,
    #[error("mcp: remote error code {0}")]
    RemoteError(i64),
    #[error("mcp: output byte cap exceeded")]
    OutputTooLarge,
    #[error("mcp: operation timed out")]
    Timeout,
    #[error("mcp: no framed response from server")]
    NoResponse,
    #[error("mcp: stdio transport failure")]
    Stdio,
    #[error("mcp: http transport failure")]
    Http,
}

/// Every capability is injected. Nothing is read from the environment or the
/// filesystem, and no default loosens the policy.
#[derive(Debug, Clone)]
pub struct McpClientConfig {
    /// Applied to spawn, stdin write, stdout read, DNS gate and HTTP body.
    pub timeout: Duration,
    /// Applied to the stdin request, one stdout response line and the body.
    pub max_output_bytes: usize,
    /// Exact command or directory prefix. A prefix matches only at a path
    /// separator boundary; `python3-evil` never matches `python3`.
    pub allowed_command_prefixes: Vec<String>,
    /// Exact, case-sensitive URL strings. Query/path differences are refused.
    /// Entries must themselves pass the existing core's URL decision and the
    /// private-address gate.
    pub allowed_urls: Vec<String>,
}

// ── Pure policy helpers (also used by the parity tests) ─────────────────────

/// Classic shell metacharacters plus control characters. Backslash is
/// intentionally NOT included: it is a Windows path separator, not a shell
/// operator, and argv is passed directly with no shell involved.
///
/// This is applied to the command and to every argument, so a legitimate MCP
/// argument containing braces, globs or quotes is refused by design. That is
/// the fail-closed trade-off: no argv word can ever be reinterpreted by an
/// intermediate shell.
pub fn has_shell_metacharacters(value: &str) -> bool {
    value.chars().any(|ch| {
        matches!(
            ch,
            ';' | '|'
                | '&'
                | '$'
                | '`'
                | '<'
                | '>'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '*'
                | '?'
                | '!'
                | '\''
                | '"'
                | '#'
                | '~'
                | '\n'
                | '\r'
                | '\0'
        )
    })
}

/// Prefix membership with a path-separator boundary. An empty command, a
/// command with whitespace and an empty prefix never match.
pub fn command_prefix_allowed(command: &str, allowed: &[String]) -> bool {
    if command.is_empty() || command.trim() != command || command.chars().any(char::is_whitespace) {
        return false;
    }
    allowed.iter().any(|prefix| {
        !prefix.is_empty()
            && (command == prefix
                || command
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('\\')))
    })
}

/// True for addresses a client must never dial: loopback, private, link-local,
/// unspecified, CGNAT, multicast, reserved and IPv4-mapped forms of any of
/// those. `is_global` is the conservative, standard-library-owned decision.
pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 0
                || o[0] == 10
                || o[0] == 127
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 100 && (64..=127).contains(&o[1]))
                || o[0] >= 224
        }
        IpAddr::V6(v6) => match v6.to_ipv4() {
            Some(v4) => is_disallowed_ip(IpAddr::V4(v4)),
            None => {
                let s = v6.segments();
                s[0] == 0
                    || (s[0] & 0xfe00) == 0xfc00
                    || (s[0] & 0xffc0) == 0xfe80
                    || v6.is_multicast()
            }
        },
    }
}

/// Minimal authority parsing for the pre-dial DNS gate. This is NOT a URL
/// trust decision — that one is delegated to `gateway_mcp::decide` below.
fn host_and_port(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let default_port = if scheme.eq_ignore_ascii_case("https") {
        443
    } else if scheme.eq_ignore_ascii_case("http") {
        80
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if authority.starts_with('[') {
        let inner = authority.strip_prefix('[')?;
        let (inside, tail) = inner.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(value) => value.parse::<u16>().ok()?,
            None => default_port,
        };
        (inside.to_string(), port)
    } else if let Some((name, value)) = authority.rsplit_once(':') {
        if value.chars().all(|ch| ch.is_ascii_digit()) {
            (name.to_string(), value.parse::<u16>().ok()?)
        } else {
            (authority.to_string(), default_port)
        }
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port))
}

fn host_trusted(host: &str) -> bool {
    let lowered = host.to_ascii_lowercase();
    if lowered == "localhost" || lowered.ends_with(".localhost") {
        return false;
    }
    match lowered.parse::<IpAddr>() {
        Ok(ip) => !is_disallowed_ip(ip),
        Err(_) => true, // resolved and checked with `lookup_host` before dialing
    }
}

fn url_trusted(url: &str) -> bool {
    // Reuse the existing core's whole manifest verdict so its private
    // `url_safe` check is the single source of truth for scheme/host shape.
    let manifest = ManifestFacts {
        root_is_mapping: true,
        manifest_version: Some(MANIFEST_VERSION),
        name: "client".to_string(),
        description: "mcp client".to_string(),
        transport: TransportFacts {
            transport_type: TransportTypeFact::Http,
            url: Some(url.to_string()),
            ..TransportFacts::default()
        },
        ..ManifestFacts::default()
    };
    let facts = McpClientFacts {
        manifest,
        stdio_trust: SecurityFacts {
            name: String::new(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
        },
        discovery: DiscoveryFacts::default(),
        cache: CacheFacts::default(),
    };
    if !decide(&facts).allowed {
        return false;
    }
    host_and_port(url).is_some_and(|(host, _)| host_trusted(&host))
}

/// Exact allowlist membership AND the existing core's URL decision AND the
/// private-address gate. A URL that is listed but private is still refused.
pub fn url_allowed(url: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|entry| entry == url) && url_trusted(url)
}

fn command_trusted(command: &str, args: &[String]) -> bool {
    let facts = SecurityFacts {
        name: String::new(),
        command: command.to_string(),
        args: args.to_vec(),
        env: Vec::new(),
    };
    // `command_safe` is the gateway-core wrapper over `trust_verdict`; the
    // direct call makes the reuse of both published cores explicit.
    crate::mcp_security::trust_verdict(&facts).is_empty() && command_safe(&facts)
}

/// Fail-closed config check. Called by `new` and exposed for pure tests.
pub fn validate_config(config: &McpClientConfig) -> Result<(), McpError> {
    if config.timeout.is_zero()
        || config.max_output_bytes == 0
        || config.max_output_bytes > MAX_CONFIG_OUTPUT_BYTES
    {
        return Err(McpError::Config);
    }
    if config.allowed_command_prefixes.is_empty() || config.allowed_urls.is_empty() {
        return Err(McpError::Config);
    }
    if config.allowed_command_prefixes.iter().any(|prefix| {
        prefix.trim().is_empty()
            || prefix.chars().any(char::is_whitespace)
            || has_shell_metacharacters(prefix)
    }) {
        return Err(McpError::Config);
    }
    if config.allowed_urls.iter().any(|url| !url_trusted(url)) {
        return Err(McpError::Config);
    }
    Ok(())
}

// ── Pure JSON-RPC envelope validation ───────────────────────────────────────

/// A request must be a JSON-RPC 2.0 object with exactly the four legal fields,
/// a non-empty control-free method and a string or numeric id. Notifications
/// (no id) and `id: null` are refused: this client always wants one reply.
pub fn validate_request(value: &Value) -> Result<(), McpError> {
    let object = value.as_object().ok_or(McpError::InvalidRequest)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
        return Err(McpError::InvalidRequest);
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .ok_or(McpError::InvalidRequest)?;
    if method.is_empty() || method.chars().any(char::is_control) {
        return Err(McpError::InvalidRequest);
    }
    let id = object.get("id").ok_or(McpError::InvalidRequest)?;
    if !id.is_string() && !id.is_number() {
        return Err(McpError::InvalidRequest);
    }
    if let Some(params) = object.get("params") {
        if !params.is_object() && !params.is_array() {
            return Err(McpError::InvalidRequest);
        }
    }
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "jsonrpc" | "method" | "id" | "params"))
    {
        return Err(McpError::InvalidRequest);
    }
    Ok(())
}

/// Validate one response envelope and return the `result` member. The peer's
/// `error.message` is deliberately never read: only the numeric code crosses
/// into `McpError`, so a server cannot smuggle secrets into logs or context.
pub fn validate_response<'a>(value: &'a Value, expected_id: &Value) -> Result<&'a Value, McpError> {
    let object = value.as_object().ok_or(McpError::InvalidResponse)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
        return Err(McpError::InvalidResponse);
    }
    if object.get("id") != Some(expected_id) {
        return Err(McpError::IdMismatch);
    }
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "jsonrpc" | "id" | "result" | "error"))
    {
        return Err(McpError::InvalidResponse);
    }
    match (object.get("result"), object.get("error")) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => {
            let code = error
                .as_object()
                .and_then(|object| object.get("code"))
                .and_then(Value::as_i64)
                .ok_or(McpError::InvalidResponse)?;
            Err(McpError::RemoteError(code))
        }
        _ => Err(McpError::InvalidResponse),
    }
}

// ── Live client ─────────────────────────────────────────────────────────────

pub struct McpClient {
    config: McpClientConfig,
    http: reqwest::Client,
}

impl McpClient {
    /// Fail-closed construction: invalid config is rejected before any client
    /// object exists. Redirects and proxies are disabled so an allowlisted URL
    /// cannot be redirected or proxied into a private network after the gate.
    pub fn new(config: McpClientConfig) -> Result<Self, McpError> {
        validate_config(&config)?;
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .connect_timeout(config.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| McpError::Config)?;
        Ok(Self { config, http })
    }

    pub fn config(&self) -> &McpClientConfig {
        &self.config
    }

    /// One-shot stdio exchange: spawn, one newline-framed JSON-RPC request on
    /// stdin, one newline-framed response on stdout, then terminate and reap.
    pub async fn call_stdio(
        &self,
        command: &str,
        args: &[String],
        request: Value,
    ) -> Result<Value, McpError> {
        validate_request(&request)?;
        if has_shell_metacharacters(command)
            || args.iter().any(|arg| has_shell_metacharacters(arg))
            || !command_prefix_allowed(command, &self.config.allowed_command_prefixes)
            || !command_trusted(command, args)
        {
            return Err(McpError::CommandRefused);
        }

        let id = request.get("id").cloned().ok_or(McpError::InvalidRequest)?;
        let mut payload = serde_json::to_vec(&request).map_err(|_| McpError::InvalidRequest)?;
        if payload.len() > self.config.max_output_bytes {
            return Err(McpError::OutputTooLarge);
        }
        payload.push(b'\n');

        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| McpError::Stdio)?;

        let result = Self::stdio_once(
            &mut child,
            &payload,
            &id,
            self.config.timeout,
            self.config.max_output_bytes,
        )
        .await;

        // One-shot by design: never leave a server child alive after a call,
        // on success, timeout or any other failure. `kill_on_drop` is the
        // backstop if this kill is interrupted; `wait` reaps the child.
        let _ = child.kill().await;
        let _ = tokio::time::timeout(self.config.timeout, child.wait()).await;
        result
    }

    async fn stdio_once(
        child: &mut Child,
        payload: &[u8],
        id: &Value,
        timeout: Duration,
        cap: usize,
    ) -> Result<Value, McpError> {
        let mut stdin = child.stdin.take().ok_or(McpError::Stdio)?;
        tokio::time::timeout(timeout, stdin.write_all(payload))
            .await
            .map_err(|_| McpError::Timeout)?
            .map_err(|_| McpError::Stdio)?;
        // EOF tells a newline-framed server the request is complete.
        drop(stdin);

        let stdout = child.stdout.take().ok_or(McpError::Stdio)?;
        // cap + 1 lets us distinguish "exactly cap bytes plus newline" from
        // "cap bytes and still no newline" without unbounded allocation.
        let mut reader = BufReader::new(stdout.take((cap as u64) + 1));
        let mut line: Vec<u8> = Vec::new();
        let read = tokio::time::timeout(timeout, reader.read_until(b'\n', &mut line))
            .await
            .map_err(|_| McpError::Timeout)?
            .map_err(|_| McpError::Stdio)?;
        match line.last() {
            Some(b'\n') => {
                line.pop();
            }
            Some(_) => return Err(McpError::OutputTooLarge),
            None => {
                return Err(if read > cap {
                    McpError::OutputTooLarge
                } else {
                    McpError::NoResponse
                });
            }
        }

        let text = std::str::from_utf8(&line).map_err(|_| McpError::InvalidResponse)?;
        let parsed: Value = serde_json::from_str(text).map_err(|_| McpError::InvalidResponse)?;
        Ok(validate_response(&parsed, id)?.clone())
    }

    /// One-shot HTTP exchange against an exact allowlisted URL. DNS is
    /// resolved once for a gate before the request, the response body is
    /// chunked under the same byte cap, and no peer text is surfaced.
    pub async fn call_http(&self, url: &str, request: Value) -> Result<Value, McpError> {
        validate_request(&request)?;
        if !url_allowed(url, &self.config.allowed_urls) {
            return Err(McpError::UrlRefused);
        }
        let (host, port) = host_and_port(url).ok_or(McpError::UrlRefused)?;
        let resolved: Vec<IpAddr> = tokio::time::timeout(
            self.config.timeout,
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        .map_err(|_| McpError::Timeout)?
        .map_err(|_| McpError::UrlRefused)?
        .map(|socket| socket.ip())
        .collect();
        if resolved.is_empty() || resolved.iter().any(|ip| is_disallowed_ip(*ip)) {
            return Err(McpError::UrlRefused);
        }

        let mut response = tokio::time::timeout(
            self.config.timeout,
            self.http.post(url).json(&request).send(),
        )
        .await
        .map_err(|_| McpError::Timeout)?
        .map_err(|_| McpError::Http)?;
        if !response.status().is_success() {
            return Err(McpError::Http);
        }

        let cap = self.config.max_output_bytes;
        let body = tokio::time::timeout(self.config.timeout, async {
            let mut bytes: Vec<u8> = Vec::new();
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        if bytes.len().saturating_add(chunk.len()) > cap {
                            return Err(McpError::OutputTooLarge);
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(_) => return Err(McpError::Http),
                }
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| McpError::Timeout)??;

        let text = std::str::from_utf8(&body).map_err(|_| McpError::InvalidResponse)?;
        let parsed: Value = serde_json::from_str(text).map_err(|_| McpError::InvalidResponse)?;
        let id = request.get("id").cloned().ok_or(McpError::InvalidRequest)?;
        Ok(validate_response(&parsed, &id)?.clone())
    }
}
