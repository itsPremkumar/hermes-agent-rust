//! Live, fail-closed HTTP executor for the native Rust agent.
//!
//! This is the real half of the `web_extract` / `web_search` sinks. It never
//! pretends a fetch succeeded: every request is gated before a socket is opened,
//! every redirect target is re-gated before it is followed, and the response
//! body is counted while it streams so no more than `max_bytes` is ever held.
//!
//! Safety decisions are NOT reimplemented here. `url_safety_decision` is the
//! one authority for URL policy: this module only *derives* the injected facts
//! (scheme, authority shape, resolved IPs, metadata hits) from the URL plus
//! caller-supplied DNS answers and then obeys its verdict. Likewise the outbound
//! search query is normalized with `hermes_core::query_safety::sanitize_fts5_query`
//! rather than a local copy of that logic, so injected endpoints backed by an
//! FTS-like index cannot be fed raw query syntax.
//!
//! Deliberately host-owned (see the unit tests for the pure seams):
//! - DNS resolution, TLS, proxy selection and the clock belong to the host
//!   runtime; this module uses `tokio::net::lookup_host` and `reqwest` only.
//! - The `CommandSink` in `tools.rs` is synchronous while `fetch`/`search` are
//!   async. Bridging them (a runtime handle, `block_in_place`, or a dedicated
//!   worker) is a wiring decision, not a policy decision, and stays outside.
//! - DNS rebinding between the validation lookup and the connect is not solved
//!   here: a public answer can be swapped for a private one by a hostile resolver.
//!   Pinning the connected IP would require lowering to hyper and giving up
//!   normal TLS SNI, so operators must use a trusted resolver / egress firewall.
//! - No vendor is hardcoded. The search endpoint is passed in as `base_url`;
//!   it is trusted host configuration and is still subject to the full policy.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::gateway_browser::{
    ALWAYS_BLOCKED_NETWORKS, BLOCKED_HOSTNAMES, BLOCKED_IPV6_SPECIAL_USE_NETWORKS,
    BrowserSafetyFacts, CGNAT_NETWORK, HTTP_SCHEMES, METADATA_V4, PRIVATE_HOST_SUFFIXES,
    url_safety_decision,
};

// --------------------------------------------------------------------------- #
// Public contract
// --------------------------------------------------------------------------- #

/// Maximum number of redirects followed by one `fetch` or `search` call.
pub const MAX_REDIRECTS: usize = 5;
/// Maximum number of search results returned to model context.
pub const MAX_SEARCH_RESULTS: usize = 20;
/// Per-result snippet cap (characters, not bytes).
pub const MAX_SNIPPET_CHARS: usize = 2_000;
/// Per-result title cap (characters, not bytes).
pub const MAX_TITLE_CHARS: usize = 300;
/// Allocation hint only; the real cap is always `max_bytes`.
const MAX_INITIAL_CAPACITY: usize = 65_536;
const USER_AGENT: &str = "hermes-native-web/1";

/// Typed failures. A URL that fails policy never reaches `Client::request`.
#[derive(Debug, Error)]
pub enum WebError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("URL rejected by safety policy: {0}")]
    Policy(String),
    #[error("DNS resolution failed: {0}")]
    Dns(String),
    #[error("redirect limit exceeded")]
    RedirectLimit,
    #[error("response budget is zero; nothing may be read")]
    TooLarge,
    #[error("unsupported content type: {0}")]
    ContentType(String),
    #[error("request timed out")]
    Timeout,
    #[error("search query is empty after normalization")]
    EmptyQuery,
    #[error("invalid search response: {0}")]
    SearchResponse(String),
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("invalid executor configuration: {0}")]
    InvalidConfig(String),
}

/// The single page result shape `fetch` returns. `final_url` is always
/// userinfo-free; `text` is UTF-8-lossy and never contains request headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebFetchResult {
    pub status: u16,
    pub final_url: String,
    pub text: String,
    pub truncated: bool,
}

/// Minimal, vendor-neutral search hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Which body shapes a call accepts. Text pages are broader; a search endpoint
/// must actually answer JSON before its payload is parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentMode {
    Text,
    Json,
}

/// Public view of the facts fed to the shared URL policy. Useful for callers
/// that want to log a refusal without leaking credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlPolicyFacts {
    pub url: String,
    pub scheme: String,
    pub host: String,
    pub is_ip_literal: bool,
    pub dns_ok: bool,
    pub private_ips: Vec<String>,
    pub blocked_ips: Vec<String>,
}

#[derive(Debug, Clone)]
enum AddressClass {
    Public,
    Private,
    Metadata,
}

/// The live web executor. Constructing it performs no network I/O and cannot
/// fail: degenerate limits are enforced fail-closed on each call instead.
#[derive(Clone)]
pub struct WebExecutor {
    timeout: Duration,
    max_bytes: usize,
    allow_private: bool,
    client: Option<Client>,
}

impl WebExecutor {
    pub fn new(timeout: Duration, max_bytes: usize, allow_private: bool) -> Self {
        let client = Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            // Redirects are followed by hand so every hop is re-validated.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .build()
            .ok();
        Self {
            timeout,
            max_bytes,
            allow_private,
            client,
        }
    }

    /// Fetch one public web page. Status codes are returned as data: a 404 is
    /// a result with `status: 404`, not a transport error.
    pub async fn fetch(&self, url: &str) -> Result<WebFetchResult, WebError> {
        self.guard_config()?;
        let parsed = Url::parse(url).map_err(|error| WebError::InvalidUrl(error.to_string()))?;
        let (status, final_url, bytes, truncated) = self
            .request_limited(parsed, Method::GET, ContentMode::Text)
            .await?;
        Ok(WebFetchResult {
            status,
            final_url: redact_url(&final_url),
            text: decode_limited(&bytes, self.max_bytes).0,
            truncated,
        })
    }

    /// Query an injected search endpoint. The query is normalized through
    /// `hermes_core::query_safety`, appended as the `q` query parameter, and the
    /// JSON response is reduced to a small vendor-neutral result set.
    pub async fn search(
        &self,
        query: &str,
        base_url: &str,
    ) -> Result<Vec<WebSearchResult>, WebError> {
        self.guard_config()?;
        let clean = prepare_query(query).ok_or(WebError::EmptyQuery)?;
        let mut url =
            Url::parse(base_url).map_err(|error| WebError::InvalidUrl(error.to_string()))?;
        url.query_pairs_mut().append_pair("q", &clean);
        let (_status, _final_url, bytes, _truncated) = self
            .request_limited(url, Method::GET, ContentMode::Json)
            .await?;
        let text = String::from_utf8_lossy(&bytes);
        parse_search_response(text.as_ref(), MAX_SEARCH_RESULTS)
    }

    fn guard_config(&self) -> Result<(), WebError> {
        if self.timeout.is_zero() {
            return Err(WebError::InvalidConfig(
                "timeout must be a positive duration".to_string(),
            ));
        }
        if self.max_bytes == 0 {
            return Err(WebError::TooLarge);
        }
        if self.client.is_none() {
            return Err(WebError::InvalidConfig(
                "HTTP client could not be constructed".to_string(),
            ));
        }
        Ok(())
    }

    /// One logical request, including all redirect hops. `url` is re-validated
    /// on every hop, so a public page cannot bounce into a metadata endpoint.
    async fn request_limited(
        &self,
        mut url: Url,
        method: Method,
        mode: ContentMode,
    ) -> Result<(u16, Url, Vec<u8>, bool), WebError> {
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| WebError::InvalidConfig("HTTP client unavailable".to_string()))?;
        let mut current_method = method;
        for hop in 0..=MAX_REDIRECTS {
            resolve_url_policy(url.as_str(), self.allow_private).await?;
            let mut response = client
                .request(current_method.clone(), url.clone())
                .send()
                .await
                .map_err(map_reqwest_error)?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                {
                    if hop == MAX_REDIRECTS {
                        return Err(WebError::RedirectLimit);
                    }
                    let joined = url
                        .join(location)
                        .map_err(|error| WebError::InvalidUrl(error.to_string()))?;
                    if matches!(status, 301..=303) {
                        current_method = Method::GET;
                    }
                    url = joined;
                    continue;
                }
            }
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            if !content_type_allowed(content_type.as_deref(), mode) {
                return Err(WebError::ContentType(content_type.unwrap_or_default()));
            }
            let hinted = response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(MAX_INITIAL_CAPACITY)
                .min(self.max_bytes)
                .min(MAX_INITIAL_CAPACITY);
            let mut bytes = Vec::with_capacity(hinted);
            let mut truncated = false;
            loop {
                let chunk = response.chunk().await.map_err(map_reqwest_error)?;
                let Some(chunk) = chunk else { break };
                let (take, cut) = take_within_cap(bytes.len(), chunk.len(), self.max_bytes);
                bytes.extend_from_slice(&chunk[..take]);
                if cut {
                    truncated = true;
                    break;
                }
            }
            return Ok((status, url, bytes, truncated));
        }
        Err(WebError::RedirectLimit)
    }
}

fn map_reqwest_error(error: reqwest::Error) -> WebError {
    if error.is_timeout() {
        WebError::Timeout
    } else {
        WebError::Http(error)
    }
}

// --------------------------------------------------------------------------- #
// Pure, testable seams
// --------------------------------------------------------------------------- #

/// Normalize an outbound query with the shared FTS-safe transform. Returns
/// `None` when nothing meaningful remains, so an empty query never hits the
/// injected endpoint.
pub fn prepare_query(query: &str) -> Option<String> {
    let clean = hermes_core::query_safety::sanitize_fts5_query(query);
    if clean.is_empty() { None } else { Some(clean) }
}

/// Build a URL that can never carry basic-auth/userinfo: authority is emitted
/// from host/port only, so an `@` in the path or query is preserved harmlessly.
pub fn redact_url(url: &Url) -> String {
    let mut out = String::new();
    out.push_str(url.scheme());
    out.push_str("://");
    if let Some(host) = url.host_str() {
        out.push_str(host);
    }
    if let Some(port) = url.port() {
        out.push(':');
        out.push_str(&port.to_string());
    }
    out.push_str(url.path());
    if let Some(query) = url.query() {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = url.fragment() {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// Pure URL policy over injected DNS answers. This is the only place that
/// assembles `BrowserSafetyFacts`; the verdict itself belongs to
/// `crate::gateway_browser::url_safety_decision` and is not duplicated here.
pub fn check_url_policy(
    raw: &str,
    allow_private: bool,
    dns_answers: &[IpAddr],
) -> Result<UrlPolicyFacts, WebError> {
    let url = Url::parse(raw).map_err(|error| WebError::InvalidUrl(error.to_string()))?;
    let scheme = url.scheme().to_ascii_lowercase();
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let has_userinfo = !url.username().is_empty() || url.password().is_some();
    let literal = parse_literal_ip(&host);
    let is_ip_literal = literal.is_some();
    let answers: Vec<IpAddr> = if let Some(ip) = literal {
        vec![ip]
    } else {
        dns_answers.to_vec()
    };
    let mut private_ips: Vec<String> = Vec::new();
    let mut blocked_ips: Vec<String> = Vec::new();
    for ip in answers {
        match classify_address(ip) {
            AddressClass::Metadata => blocked_ips.push(ip.to_string()),
            AddressClass::Private => private_ips.push(ip.to_string()),
            AddressClass::Public => {}
        }
    }
    // Suffix facts are caller-derived too: the shared core consumes answers,
    // it does not inspect strings itself.
    if host == "localhost"
        || PRIVATE_HOST_SUFFIXES
            .iter()
            .any(|suffix| host.ends_with(suffix))
    {
        private_ips.push(host.clone());
    }
    let authority_reason = if has_userinfo {
        "userinfo"
    } else if host.is_empty() {
        "missing_host"
    } else {
        ""
    };
    let ambiguous =
        host.ends_with('.') || host.contains('\\') || host.chars().any(|ch| ch.is_whitespace());
    let floor_reason = if ambiguous { "ambiguous_authority" } else { "" };
    let dns_ok = is_ip_literal || !dns_answers.is_empty();
    let facts = BrowserSafetyFacts {
        us_url: raw.to_string(),
        us_scheme: scheme.clone(),
        us_host: host.clone(),
        us_authority_reason: authority_reason.to_string(),
        us_floor_reason: floor_reason.to_string(),
        us_ips_always_blocked: blocked_ips.clone(),
        us_ips_private: private_ips.clone(),
        us_ips_fake: Vec::new(),
        us_allow_private: allow_private,
        us_trusted_host: false,
        us_dns_ok: dns_ok,
        us_is_ip_literal: is_ip_literal,
        us_proxy: false,
        us_secret: has_userinfo,
        us_policy_error: String::new(),
        us_auto_local: false,
        ..BrowserSafetyFacts::default()
    };
    let verdict = url_safety_decision(&facts);
    if !verdict.allowed {
        return Err(WebError::Policy(verdict.refusal));
    }
    Ok(UrlPolicyFacts {
        url: redact_url(&url),
        scheme,
        host,
        is_ip_literal,
        dns_ok,
        private_ips,
        blocked_ips,
    })
}

/// Resolve a URL's host, then hand the answers to the pure policy. Literal IPs
/// need no lookup; a domain with no answer is refused as `dns_unverified`.
async fn resolve_url_policy(raw: &str, allow_private: bool) -> Result<UrlPolicyFacts, WebError> {
    let url = Url::parse(raw).map_err(|error| WebError::InvalidUrl(error.to_string()))?;
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(|ch| ch == '[' || ch == ']')
        .to_ascii_lowercase();
    let answers: Vec<IpAddr> = if parse_literal_ip(&host).is_some() {
        Vec::new()
    } else {
        let port = url.port_or_known_default().unwrap_or(80);
        match tokio::net::lookup_host((host.as_str(), port)).await {
            Ok(addresses) => addresses.map(|address| address.ip()).collect(),
            Err(error) => return Err(WebError::Dns(error.to_string())),
        }
    };
    check_url_policy(raw, allow_private, &answers)
}

/// Bytes accepted from the next body chunk, and whether the cap was reached.
/// Keeping this pure lets tests prove no chunk can push the buffer over budget.
pub fn take_within_cap(accumulated: usize, chunk_len: usize, max_bytes: usize) -> (usize, bool) {
    if accumulated >= max_bytes {
        return (0, true);
    }
    let room = max_bytes - accumulated;
    if chunk_len <= room {
        (chunk_len, false)
    } else {
        (room, true)
    }
}

/// Decode a capped body. A multi-byte character split by the byte cap becomes
/// U+FFFD via `from_utf8_lossy`; no panic and no unbounded allocation.
pub fn decode_limited(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    if max_bytes == 0 {
        return (String::new(), true);
    }
    let truncated = bytes.len() > max_bytes;
    let head = if truncated {
        &bytes[..max_bytes]
    } else {
        bytes
    };
    (String::from_utf8_lossy(head).into_owned(), truncated)
}

/// Content-type gate. `None`, empty and binary types never pass; search mode
/// accepts JSON only. Parameters such as `charset` are ignored.
pub fn content_type_allowed(header: Option<&str>, mode: ContentMode) -> bool {
    let Some(header) = header else {
        return false;
    };
    let essence = header
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if essence.is_empty() {
        return false;
    }
    match mode {
        ContentMode::Json => {
            essence == "application/json" || essence == "text/json" || essence.ends_with("+json")
        }
        ContentMode::Text => {
            essence.starts_with("text/")
                || essence == "application/json"
                || essence == "application/xml"
                || essence == "application/xhtml+xml"
                || essence.ends_with("+json")
                || essence.ends_with("+xml")
        }
    }
}

/// Cheap scheme/no-credentials/no-metadata filter for links returned by the
/// search endpoint. Full policy (including DNS) is applied if the model later
/// asks `fetch` to open one of them.
pub fn result_url_allowed(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if !HTTP_SCHEMES.contains(&url.scheme()) {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if host.is_empty() || BLOCKED_HOSTNAMES.contains(&host.as_str()) {
        return false;
    }
    if let Some(ip) = parse_literal_ip(&host) {
        if !matches!(classify_address(ip), AddressClass::Public) {
            return false;
        }
    }
    true
}

/// Parse a minimal search payload: a bare array, or an object with `results`
/// (falling back to `data`). Unknown fields are ignored; unsafe URLs are
/// dropped rather than returned to model context.
pub fn parse_search_response(
    body: &str,
    max_results: usize,
) -> Result<Vec<WebSearchResult>, WebError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| WebError::SearchResponse(error.to_string()))?;
    let items: Vec<Value> = match &value {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("results")
            .or_else(|| map.get("data"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => {
            return Err(WebError::SearchResponse(
                "expected a JSON array or an object with results".to_string(),
            ));
        }
    };
    let mut out: Vec<WebSearchResult> = Vec::new();
    for item in items.iter().take(max_results) {
        let title = clip_chars(
            item.get("title").and_then(Value::as_str).unwrap_or(""),
            MAX_TITLE_CHARS,
        );
        let url = item
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let snippet = item
            .get("snippet")
            .or_else(|| item.get("description"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !result_url_allowed(&url) {
            continue;
        }
        out.push(WebSearchResult {
            title,
            url,
            snippet: clip_chars(snippet, MAX_SNIPPET_CHARS),
        });
    }
    Ok(out)
}

fn clip_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// --------------------------------------------------------------------------- #
// Caller-owned IP classification (the shared core consumes these as facts)
// --------------------------------------------------------------------------- #

fn parse_literal_ip(host: &str) -> Option<IpAddr> {
    host.trim_matches(|ch| ch == '[' || ch == ']')
        .parse::<IpAddr>()
        .ok()
}

fn cidr_contains_v4(ip: Ipv4Addr, cidr: &str) -> bool {
    let Some((base, bits)) = cidr.split_once('/') else {
        return false;
    };
    let (Ok(base), Ok(bits)) = (base.parse::<Ipv4Addr>(), bits.parse::<u32>()) else {
        return false;
    };
    if bits > 32 {
        return false;
    }
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    };
    u32::from(ip) & mask == u32::from(base) & mask
}

fn cidr_contains_v6(ip: Ipv6Addr, cidr: &str) -> bool {
    let Some((base, bits)) = cidr.split_once('/') else {
        return false;
    };
    let (Ok(base), Ok(bits)) = (base.parse::<Ipv6Addr>(), bits.parse::<u32>()) else {
        return false;
    };
    if bits > 128 {
        return false;
    }
    let mask = if bits == 0 {
        0
    } else {
        u128::MAX << (128 - bits)
    };
    u128::from(ip) & mask == u128::from(base) & mask
}

fn classify_address(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V4(v4) => {
            let mapped = v4.to_ipv6_mapped();
            if METADATA_V4
                .iter()
                .any(|literal| literal.parse::<Ipv4Addr>().is_ok_and(|ip| ip == v4))
                || ALWAYS_BLOCKED_NETWORKS
                    .iter()
                    .any(|cidr| cidr_contains_v4(v4, cidr))
                || ALWAYS_BLOCKED_NETWORKS
                    .iter()
                    .any(|cidr| cidr_contains_v6(mapped, cidr))
                || BLOCKED_IPV6_SPECIAL_USE_NETWORKS
                    .iter()
                    .any(|cidr| cidr_contains_v6(mapped, cidr))
            {
                return AddressClass::Metadata;
            }
            if cidr_contains_v4(v4, CGNAT_NETWORK)
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
            {
                return AddressClass::Private;
            }
            AddressClass::Public
        }
        IpAddr::V6(v6) => {
            if ALWAYS_BLOCKED_NETWORKS
                .iter()
                .any(|cidr| cidr_contains_v6(v6, cidr))
                || BLOCKED_IPV6_SPECIAL_USE_NETWORKS
                    .iter()
                    .any(|cidr| cidr_contains_v6(v6, cidr))
            {
                return AddressClass::Metadata;
            }
            // Only IPv4-mapped wrappers stand for an IPv4 target. `to_ipv4` also unwraps
            // IPv4-compatible forms such as ::1 into 0.0.0.1, which would let loopback
            // through as a public address.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return classify_address(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            let v6_private = (seg[0] & 0xfe00) == 0xfc00;
            let v6_link_local = (seg[0] & 0xffc0) == 0xfe80;
            if v6.is_loopback() || v6_private || v6_link_local || v6.is_unspecified() {
                return AddressClass::Private;
            }
            AddressClass::Public
        }
    }
}
