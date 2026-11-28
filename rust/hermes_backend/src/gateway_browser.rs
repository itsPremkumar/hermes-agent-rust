//! Pure decision core for **browser / CDP safety** the native gateway must preserve.
//!
//! This is a decision core, *not* a browser, a CDP client or a URL resolver. Every verdict below is
//! a verbatim mirror of real Python/TypeScript fact-derivations over *injected* facts:
//!
//! * [`cdp_target_decision`] — `tools/browser_cdp_tool.py::_current_page_private_url`: a CDP target is
//!   selectable only when it is a `page` with a verified public URL; `chrome:`/`file:`/internal
//!   endpoints and an unverified target list fail closed.
//! * [`url_safety_decision`] — `tools/browser_url_policy.py::evaluate_url_safety` and
//!   `tools/url_safety.py::is_safe_url` / `is_always_blocked_url`: cloud-metadata floor, authority
//!   ambiguity, http(s)-only scheme, private-network and website-policy gates. DNS answers, config
//!   toggles and policy hits arrive as facts; this module never resolves a name or opens a socket.
//! * [`cdp_call_decision`] — `tools/browser_cdp_tool.py::_browser_cdp_private_guard`: method param
//!   probes, the unconditional metadata floor, non-fetching method exemptions and the private-page
//!   probe gated by `_CDP_PRIVATE_PAGE_ALLOWED_METHODS`.
//! * [`open_external_decision`] — `apps/desktop` GHSA-9f4c-93c8-jc8g: a guest link reaches
//!   `hermes:openExternal` only through the `persist:hermes-preview` trusted-click bridge and only
//!   with `http:`/`https:`; popups, synthetic clicks, other partitions and `file:` fail closed.
//! * [`guest_containment_decision`] — artifact iframe / preview webview containment
//!   (`setWindowOpenHandler` denies everything, no `allowpopups`).
//! * [`download_decision`] — resolved download path containment under the workspace/artifact root.
//! * [`teardown_decision`] — `tools/browser_session_lifecycle.py::cleanup_single_session` /
//!   `release_session_backend` and `tools/browser_launcher.py::_stop_locked`: supervisor before
//!   backend, parent-first stop, last-holder / process-identity fences, human browsers untouched.
//!
//! Constants are pinned by the fixture schema and re-read from the real sources by
//! `migration/gen_gateway_browser_fixtures.py`. The IP-classification tables of
//! `tools/url_safety.py` live in the caller (this core consumes their injected answers); the
//! redirect policy in `hermes_providers::media::classify_redirect` is a different boundary and is
//! deliberately not duplicated here.
//!
//! Nothing here reads a clock, env var, config, filesystem or profile scope, mints randomness,
//! touches a browser/CDP endpoint or writes to `~/.hermes`.
//!
//! Fixtures: `migration/fixtures/gateway_browser.json` (generator
//! `migration/gen_gateway_browser_fixtures.py`, freshness guard
//! `migration/test_gateway_browser_parity.py`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `tools/browser_cdp_tool.py::_CDP_PRIVATE_PAGE_ALLOWED_METHODS`.
pub const CDP_PRIVATE_PAGE_ALLOWED_METHODS: [&str; 10] = [
    "Browser.getVersion",
    "Page.navigate",
    "Page.reload",
    "Page.stopLoading",
    "Target.activateTarget",
    "Target.attachToTarget",
    "Target.closeTarget",
    "Target.createTarget",
    "Target.detachFromTarget",
    "Target.getTargets",
];
/// `tools/browser_cdp_tool.py::_ORIGINLESS_PAGE_PREFIXES`.
pub const ORIGINLESS_PAGE_PREFIXES: [&str; 7] = [
    "about:",
    "chrome:",
    "chrome-untrusted:",
    "chrome-search:",
    "devtools:",
    "edge:",
    "brave:",
];
/// Originless schemes plus `file:` — never a permitted CDP target or download source.
pub const INTERNAL_TARGET_PREFIXES: [&str; 8] = [
    "about:",
    "chrome:",
    "chrome-untrusted:",
    "chrome-search:",
    "devtools:",
    "edge:",
    "brave:",
    "file:",
];
pub const PAGE_URL_UNVERIFIED: &str = "<unverified>";
/// `tools/browser_cdp_tool.py::_METHOD_PARAM_GUARDS` keys.
pub const METHOD_PARAM_GUARDS: [&str; 3] =
    ["Page.navigate", "Target.createTarget", "Runtime.evaluate"];
/// `tools/browser_cdp_tool.py::_CDP_NON_FETCHING_METHODS`.
pub const CDP_NON_FETCHING_METHODS: [&str; 8] = [
    "Fetch.enable",
    "Network.deleteCookies",
    "Network.setBlockedURLs",
    "Network.setCookie",
    "Network.setCookies",
    "Network.setRequestInterception",
    "Page.handleJavaScriptDialog",
    "Storage.setCookies",
];
pub const TEXT_INPUT_METHOD_PREFIX: &str = "Input.";
pub const CDP_DOCS_URL: &str = "https://chromedevtools.github.io/devtools-protocol/";
pub const CDP_TIMEOUT_MIN_S: f64 = 1.0;
pub const CDP_TIMEOUT_MAX_S: f64 = 300.0;
/// `tools/url_safety.py::_HTTP_SCHEMES`.
pub const HTTP_SCHEMES: [&str; 2] = ["http", "https"];
/// `tools/url_safety.py::_BLOCKED_HOSTNAMES` (sorted).
pub const BLOCKED_HOSTNAMES: [&str; 2] = ["metadata.goog", "metadata.google.internal"];
/// `tools/url_safety.py::_METADATA_V4`.
pub const METADATA_V4: [&str; 4] = [
    "169.254.169.254",
    "169.254.170.2",
    "169.254.169.253",
    "100.100.100.200",
];
pub const ALWAYS_BLOCKED_NETWORKS: [&str; 2] = ["169.254.0.0/16", "::ffff:169.254.0.0/112"];
pub const BLOCKED_IPV6_SPECIAL_USE_NETWORKS: [&str; 4] =
    ["100::/64", "2001:2::/48", "2001:20::/28", "fec0::/10"];
pub const CGNAT_NETWORK: &str = "100.64.0.0/10";
pub const TRUSTED_PRIVATE_IP_HOSTS: [&str; 1] = ["multimedia.nt.qq.com.cn"];
pub const MAX_SSRF_CONNECT_IPS: i64 = 8;
/// `tools/browser_url_policy.py::_PRIVATE_HOST_SUFFIXES`.
pub const PRIVATE_HOST_SUFFIXES: [&str; 4] = [".localhost", ".local", ".lan", ".internal"];
/// GHSA-9f4c-93c8-jc8g desktop contract.
pub const PREVIEW_GUEST_PARTITION: &str = "persist:hermes-preview";
pub const PREVIEW_EXTERNAL_CHANNEL: &str = "preview-open-external";
pub const PREVIEW_EXTERNAL_SCHEMES: [&str; 2] = ["https:", "http:"];
pub const OPEN_EXTERNAL_CHANNEL: &str = "hermes:openExternal";
pub const ADVISORY: &str = "GHSA-9f4c-93c8-jc8g";
pub const CONTAINMENT_ACTIONS: [&str; 5] = [
    "deny_window_open",
    "no_allow_popups",
    "pin_preview_partition",
    "install_guest_preload",
    "web_schemes_only",
];
pub const DEVTOOLS_FILE: &str = "DevToolsActivePort";
pub const SANDBOX_BYPASS_ARGS: [&str; 2] = ["--no-sandbox", "--disable-dev-shm-usage"];
pub const EPHEMERAL_ROOT_PARTS: [&str; 3] = ["cache", "browser", "chromium"];
pub const PRIVATE_DIR_MODE_BITS: [i64; 2] = [0o022, 0o700];
pub const DEFAULT_TIMEOUT_S: i64 = 300;
pub const MIN_TIMEOUT_S: i64 = 5;
pub const MAX_TIMEOUT_S: i64 = 1800;
pub const SESSION_NAME_RE: &str = r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$";
pub const URL_LITERAL_RE: &str = r#"https?://[^\s'\"\\)]+"#;

// --------------------------------------------------------------------------- #
// Small, Python-defaulted value helpers (no panicking parse on a live path)
// --------------------------------------------------------------------------- #

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn b(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn i64v(raw: &Value, key: &str) -> i64 {
    raw.get(key)
        .and_then(Value::as_i64)
        .or_else(|| raw.get(key).and_then(Value::as_u64).map(|n| n as i64))
        .unwrap_or(0)
}

fn strings(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

// --------------------------------------------------------------------------- #
// Typed injected facts (one bundle; no field is derived from the environment)
// --------------------------------------------------------------------------- #

/// One `Target.getTargets` entry (the fields the private-page probe reads).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TargetFact {
    #[serde(default)]
    pub target_id: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub url: String,
}

impl TargetFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            target_id: s(raw, "target_id"),
            kind: s(raw, "type"),
            url: s(raw, "url"),
        }
    }
}

fn targets(raw: &Value, key: &str) -> Vec<TargetFact> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|values| values.iter().map(TargetFact::from_value).collect())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserSafetyFacts {
    #[serde(default)]
    pub endpoint: String,

    #[serde(default)]
    pub ct_targets: Vec<TargetFact>,
    #[serde(default)]
    pub ct_target_id: String,
    #[serde(default)]
    pub ct_verified: bool,
    #[serde(default)]
    pub ct_blocked_urls: Vec<String>,

    #[serde(default)]
    pub us_url: String,
    #[serde(default)]
    pub us_scheme: String,
    #[serde(default)]
    pub us_host: String,
    #[serde(default)]
    pub us_authority_reason: String,
    #[serde(default)]
    pub us_floor_reason: String,
    #[serde(default)]
    pub us_ips_always_blocked: Vec<String>,
    #[serde(default)]
    pub us_ips_private: Vec<String>,
    #[serde(default)]
    pub us_ips_fake: Vec<String>,
    #[serde(default)]
    pub us_allow_private: bool,
    #[serde(default)]
    pub us_trusted_host: bool,
    #[serde(default)]
    pub us_dns_ok: bool,
    #[serde(default)]
    pub us_is_ip_literal: bool,
    #[serde(default)]
    pub us_proxy: bool,
    #[serde(default)]
    pub us_secret: bool,
    #[serde(default)]
    pub us_policy_error: String,
    #[serde(default)]
    pub us_auto_local: bool,

    #[serde(default)]
    pub cc_method: String,
    #[serde(default)]
    pub cc_urls: Vec<String>,
    #[serde(default)]
    pub cc_probe_urls: Vec<String>,
    #[serde(default)]
    pub cc_metadata_urls: Vec<String>,
    #[serde(default)]
    pub cc_blocked_urls: Vec<String>,
    #[serde(default)]
    pub cc_guard_active: bool,
    #[serde(default)]
    pub cc_endpoint_valid: bool,
    #[serde(default)]
    pub cc_private_page_url: String,

    #[serde(default)]
    pub oe_protocol: String,
    #[serde(default)]
    pub oe_url: String,
    #[serde(default)]
    pub oe_trusted: bool,
    #[serde(default)]
    pub oe_button: i64,
    #[serde(default)]
    pub oe_anchor_target_blank: bool,
    #[serde(default)]
    pub oe_partition: String,
    #[serde(default)]
    pub oe_via_preload: bool,
    #[serde(default)]
    pub oe_popup_request: bool,
    #[serde(default)]
    pub oe_open_path_request: bool,

    #[serde(default)]
    pub gc_context: String,
    #[serde(default)]
    pub gc_guest: bool,
    #[serde(default)]
    pub gc_sandbox_scripts: bool,
    #[serde(default)]
    pub gc_allow_popups: bool,
    #[serde(default)]
    pub gc_window_open_action: String,
    #[serde(default)]
    pub gc_preload_installed: bool,
    #[serde(default)]
    pub gc_partition: String,
    #[serde(default)]
    pub gc_src_scheme: String,
    #[serde(default)]
    pub gc_internal_endpoint: bool,

    #[serde(default)]
    pub dl_root_parts: Vec<String>,
    #[serde(default)]
    pub dl_target_parts: Vec<String>,
    #[serde(default)]
    pub dl_target_absolute: bool,
    #[serde(default)]
    pub dl_target_scheme: String,
    #[serde(default)]
    pub dl_symlink_escape: bool,
    #[serde(default)]
    pub dl_guest_initiated: bool,
    #[serde(default)]
    pub dl_target: String,

    #[serde(default)]
    pub td_scope: String,
    #[serde(default)]
    pub td_session_exists: bool,
    #[serde(default)]
    pub td_supervisor_id: String,
    #[serde(default)]
    pub td_cloud_session_id: String,
    #[serde(default)]
    pub td_launcher_key: String,
    #[serde(default)]
    pub td_launcher_key_in_use: bool,
    #[serde(default)]
    pub td_owned: bool,
    #[serde(default)]
    pub td_foreign: bool,
    #[serde(default)]
    pub td_last_holder_out: bool,
    #[serde(default)]
    pub td_ephemeral: bool,
    #[serde(default)]
    pub td_inside_root: bool,
    #[serde(default)]
    pub td_real_profile: bool,
    #[serde(default)]
    pub td_sandbox: bool,
    #[serde(default)]
    pub td_lightpanda: bool,
    #[serde(default)]
    pub td_pid: i64,
    #[serde(default)]
    pub td_stale_record: bool,
    #[serde(default)]
    pub td_profile_home: String,
}

impl BrowserSafetyFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            endpoint: s(raw, "endpoint"),
            ct_targets: targets(raw, "ct_targets"),
            ct_target_id: s(raw, "ct_target_id"),
            ct_verified: b(raw, "ct_verified"),
            ct_blocked_urls: strings(raw, "ct_blocked_urls"),
            us_url: s(raw, "us_url"),
            us_scheme: s(raw, "us_scheme"),
            us_host: s(raw, "us_host"),
            us_authority_reason: s(raw, "us_authority_reason"),
            us_floor_reason: s(raw, "us_floor_reason"),
            us_ips_always_blocked: strings(raw, "us_ips_always_blocked"),
            us_ips_private: strings(raw, "us_ips_private"),
            us_ips_fake: strings(raw, "us_ips_fake"),
            us_allow_private: b(raw, "us_allow_private"),
            us_trusted_host: b(raw, "us_trusted_host"),
            us_dns_ok: b(raw, "us_dns_ok"),
            us_is_ip_literal: b(raw, "us_is_ip_literal"),
            us_proxy: b(raw, "us_proxy"),
            us_secret: b(raw, "us_secret"),
            us_policy_error: s(raw, "us_policy_error"),
            us_auto_local: b(raw, "us_auto_local"),
            cc_method: s(raw, "cc_method"),
            cc_urls: strings(raw, "cc_urls"),
            cc_probe_urls: strings(raw, "cc_probe_urls"),
            cc_metadata_urls: strings(raw, "cc_metadata_urls"),
            cc_blocked_urls: strings(raw, "cc_blocked_urls"),
            cc_guard_active: b(raw, "cc_guard_active"),
            cc_endpoint_valid: b(raw, "cc_endpoint_valid"),
            cc_private_page_url: s(raw, "cc_private_page_url"),
            oe_protocol: s(raw, "oe_protocol"),
            oe_url: s(raw, "oe_url"),
            oe_trusted: b(raw, "oe_trusted"),
            oe_button: i64v(raw, "oe_button"),
            oe_anchor_target_blank: b(raw, "oe_anchor_target_blank"),
            oe_partition: s(raw, "oe_partition"),
            oe_via_preload: b(raw, "oe_via_preload"),
            oe_popup_request: b(raw, "oe_popup_request"),
            oe_open_path_request: b(raw, "oe_open_path_request"),
            gc_context: s(raw, "gc_context"),
            gc_guest: b(raw, "gc_guest"),
            gc_sandbox_scripts: b(raw, "gc_sandbox_scripts"),
            gc_allow_popups: b(raw, "gc_allow_popups"),
            gc_window_open_action: s(raw, "gc_window_open_action"),
            gc_preload_installed: b(raw, "gc_preload_installed"),
            gc_partition: s(raw, "gc_partition"),
            gc_src_scheme: s(raw, "gc_src_scheme"),
            gc_internal_endpoint: b(raw, "gc_internal_endpoint"),
            dl_root_parts: strings(raw, "dl_root_parts"),
            dl_target_parts: strings(raw, "dl_target_parts"),
            dl_target_absolute: b(raw, "dl_target_absolute"),
            dl_target_scheme: s(raw, "dl_target_scheme"),
            dl_symlink_escape: b(raw, "dl_symlink_escape"),
            dl_guest_initiated: b(raw, "dl_guest_initiated"),
            dl_target: s(raw, "dl_target"),
            td_scope: s(raw, "td_scope"),
            td_session_exists: b(raw, "td_session_exists"),
            td_supervisor_id: s(raw, "td_supervisor_id"),
            td_cloud_session_id: s(raw, "td_cloud_session_id"),
            td_launcher_key: s(raw, "td_launcher_key"),
            td_launcher_key_in_use: b(raw, "td_launcher_key_in_use"),
            td_owned: b(raw, "td_owned"),
            td_foreign: b(raw, "td_foreign"),
            td_last_holder_out: b(raw, "td_last_holder_out"),
            td_ephemeral: b(raw, "td_ephemeral"),
            td_inside_root: b(raw, "td_inside_root"),
            td_real_profile: b(raw, "td_real_profile"),
            td_sandbox: b(raw, "td_sandbox"),
            td_lightpanda: b(raw, "td_lightpanda"),
            td_pid: i64v(raw, "td_pid"),
            td_stale_record: b(raw, "td_stale_record"),
            td_profile_home: s(raw, "td_profile_home"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (`kind` is the serde internal tag, field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CdpTargetVerdict {
    pub refusal: String,
    pub selected_target_id: String,
    pub target_type: String,
    pub private_url: String,
    pub originless: bool,
    pub page_allowlisted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UrlSafetyVerdict {
    pub refusal: String,
    pub allowed: bool,
    pub scheme: String,
    pub host: String,
    pub floor_applied: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CdpCallVerdict {
    pub refusal: String,
    pub blocked_url: String,
    pub allowed: bool,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenExternalVerdict {
    pub refusal: String,
    pub allowed: bool,
    pub channel: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GuestContainmentVerdict {
    pub refusal: String,
    pub contained: bool,
    pub required_window_open_action: String,
    pub allowed_schemes: Vec<String>,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DownloadVerdict {
    pub refusal: String,
    pub allowed: bool,
    pub destination: String,
    pub within_root: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TeardownVerdict {
    pub refusal: String,
    pub stop_browser: bool,
    pub parent_first: bool,
    pub bound_profile: bool,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserSafetyVerdict {
    CdpTarget(CdpTargetVerdict),
    UrlSafety(UrlSafetyVerdict),
    CdpCall(CdpCallVerdict),
    OpenExternal(OpenExternalVerdict),
    GuestContainment(GuestContainmentVerdict),
    Download(DownloadVerdict),
    Teardown(TeardownVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

fn starts_with_any(value: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| value.starts_with(prefix))
}

fn is_originless(url: &str) -> bool {
    starts_with_any(
        url.trim().to_ascii_lowercase().as_str(),
        &ORIGINLESS_PAGE_PREFIXES,
    )
}

fn is_internal_target(url: &str) -> bool {
    starts_with_any(
        url.trim().to_ascii_lowercase().as_str(),
        &INTERNAL_TARGET_PREFIXES,
    )
}

fn is_blocked_target(url: &str, blocked: &[String]) -> bool {
    blocked.iter().any(|candidate| candidate == url) || is_internal_target(url)
}

/// `_current_page_private_url` + the CDP page-target allowlist. An unverified target list, a
/// private/internal page and an unknown or non-page target all fail closed.
pub fn cdp_target_decision(facts: &BrowserSafetyFacts) -> CdpTargetVerdict {
    let out = |refusal: &str,
               selected: &str,
               target_type: &str,
               private_url: &str,
               originless: bool,
               allow: bool| CdpTargetVerdict {
        refusal: refusal.to_owned(),
        selected_target_id: selected.to_owned(),
        target_type: target_type.to_owned(),
        private_url: private_url.to_owned(),
        originless,
        page_allowlisted: allow,
    };
    let endpoint = facts.endpoint.trim().to_ascii_lowercase();
    if !endpoint.starts_with("ws://") && !endpoint.starts_with("wss://") {
        return out("invalid_endpoint", "", "none", "", false, false);
    }
    let acted = if facts.ct_target_id.is_empty() {
        None
    } else {
        facts
            .ct_targets
            .iter()
            .find(|target| target.target_id == facts.ct_target_id)
    };
    let page_urls: Vec<&str> = facts
        .ct_targets
        .iter()
        .filter(|target| target.kind == "page")
        .map(|target| target.url.as_str())
        .collect();
    let originless = page_urls.iter().all(|url| is_originless(url));
    let mut private_url = String::new();
    if !facts.ct_verified {
        private_url = PAGE_URL_UNVERIFIED.to_owned();
    } else {
        let acted_url = acted.map(|target| target.url.as_str()).unwrap_or("");
        if !acted_url.is_empty() && is_blocked_target(acted_url, &facts.ct_blocked_urls) {
            private_url = acted_url.to_owned();
        } else if !acted_url.is_empty() && acted.is_some_and(|target| target.kind == "page") {
            private_url.clear();
        } else if let Some(url) = page_urls.iter().find(|url| {
            !url.is_empty() && !is_originless(url) && is_blocked_target(url, &facts.ct_blocked_urls)
        }) {
            private_url = (*url).to_owned();
        }
    }
    if private_url == PAGE_URL_UNVERIFIED {
        return out(
            "targets_unverified",
            "",
            "none",
            &private_url,
            originless,
            false,
        );
    }
    if !private_url.is_empty() {
        return out("private_page", "", "none", &private_url, originless, false);
    }
    let Some(target) = acted else {
        if !facts.ct_target_id.is_empty() {
            return out("unknown_target", "", "none", "", originless, false);
        }
        return out("", "", "none", "", originless, false); // browser-level call
    };
    if target.kind != "page" {
        return out("not_a_page", "", &target.kind, "", originless, false);
    }
    if is_internal_target(&target.url) {
        return out("internal_page", "", "page", "", originless, false);
    }
    out("", &target.target_id, "page", "", originless, true)
}

/// `evaluate_url_safety` / `is_safe_url` over injected DNS and config facts. No resolution here.
pub fn url_safety_decision(facts: &BrowserSafetyFacts) -> UrlSafetyVerdict {
    let refusal = if facts.us_secret {
        "secret_in_url"
    } else if !facts.us_floor_reason.is_empty() {
        "ambiguous_authority"
    } else if BLOCKED_HOSTNAMES.contains(&facts.us_host.as_str())
        || !facts.us_ips_always_blocked.is_empty()
    {
        "metadata_endpoint"
    } else if !HTTP_SCHEMES.contains(&facts.us_scheme.as_str()) {
        "unsupported_scheme"
    } else if !facts.us_authority_reason.is_empty() {
        "ambiguous_authority"
    } else {
        let allow_private = facts.us_allow_private || facts.us_trusted_host || facts.us_auto_local;
        if !facts.us_dns_ok && !facts.us_is_ip_literal {
            if facts.us_proxy { "" } else { "dns_unverified" }
        } else if !facts.us_ips_private.is_empty()
            && !allow_private
            && !facts
                .us_ips_private
                .iter()
                .all(|ip| facts.us_ips_fake.contains(ip))
        {
            "private_network"
        } else if !facts.us_policy_error.is_empty() {
            "website_policy"
        } else {
            ""
        }
    };
    UrlSafetyVerdict {
        refusal: refusal.to_owned(),
        allowed: refusal.is_empty(),
        scheme: facts.us_scheme.clone(),
        host: facts.us_host.clone(),
        floor_applied: true,
    }
}

/// `_browser_cdp_private_guard`: the raw-CDP SSRF / private-page gate.
pub fn cdp_call_decision(facts: &BrowserSafetyFacts) -> CdpCallVerdict {
    let method = facts.cc_method.trim();
    let out = |refusal: &str, blocked_url: &str| CdpCallVerdict {
        refusal: refusal.to_owned(),
        blocked_url: blocked_url.to_owned(),
        allowed: refusal.is_empty(),
        method: method.to_owned(),
    };
    if method.is_empty() {
        return out("method_required", "");
    }
    if !facts.cc_endpoint_valid {
        return out("endpoint_invalid", "");
    }
    let skip =
        method.starts_with(TEXT_INPUT_METHOD_PREFIX) || CDP_NON_FETCHING_METHODS.contains(&method);
    let empty_urls: Vec<String> = Vec::new();
    let urls: &[String] = if skip { &empty_urls } else { &facts.cc_urls };
    if facts.cc_guard_active {
        if let Some(url) = facts
            .cc_probe_urls
            .iter()
            .find(|url| facts.cc_blocked_urls.contains(url))
        {
            let code = match method {
                "Page.navigate" => "blocked_navigate",
                "Target.createTarget" => "blocked_create_target",
                _ => "blocked_expression",
            };
            return out(code, url);
        }
    }
    if let Some(url) = urls.iter().find(|url| facts.cc_metadata_urls.contains(url)) {
        return out("metadata_endpoint", url);
    }
    if !facts.cc_guard_active {
        return out("", "");
    }
    if !METHOD_PARAM_GUARDS.contains(&method) {
        if let Some(url) = urls.iter().find(|url| {
            let lower = url.to_ascii_lowercase();
            (lower.starts_with("http://") || lower.starts_with("https://"))
                && facts.cc_blocked_urls.contains(url)
        }) {
            return out("blocked_param", url);
        }
    }
    if !CDP_PRIVATE_PAGE_ALLOWED_METHODS.contains(&method) {
        if facts.cc_private_page_url == PAGE_URL_UNVERIFIED {
            return out("targets_unverified", "");
        }
        if !facts.cc_private_page_url.is_empty() {
            return out("private_page", &facts.cc_private_page_url);
        }
    }
    out("", "")
}

/// GHSA-9f4c-93c8-jc8g: the guest trusted-click bridge plus the http(s)-only scheme set.
pub fn open_external_decision(facts: &BrowserSafetyFacts) -> OpenExternalVerdict {
    let refusal = if facts.oe_popup_request {
        "popup_denied"
    } else if facts.oe_open_path_request {
        "open_path_denied"
    } else if facts.oe_partition != PREVIEW_GUEST_PARTITION {
        "wrong_partition"
    } else if !facts.oe_via_preload {
        "not_preload_bridge"
    } else if !facts.oe_trusted {
        "untrusted_click"
    } else if facts.oe_button != 0 {
        "not_primary_button"
    } else if !facts.oe_anchor_target_blank {
        "not_anchor"
    } else if facts.oe_url.is_empty() {
        "empty_url"
    } else if !PREVIEW_EXTERNAL_SCHEMES.contains(&facts.oe_protocol.as_str()) {
        "unsupported_scheme"
    } else {
        ""
    };
    OpenExternalVerdict {
        refusal: refusal.to_owned(),
        allowed: refusal.is_empty(),
        channel: if refusal.is_empty() {
            OPEN_EXTERNAL_CHANNEL.to_owned()
        } else {
            String::new()
        },
        url: facts.oe_url.clone(),
    }
}

/// Artifact iframe / preview webview containment: guest content never opens anything itself.
pub fn guest_containment_decision(facts: &BrowserSafetyFacts) -> GuestContainmentVerdict {
    let mut refusal = if facts.gc_window_open_action != "deny" {
        "window_open_not_denied"
    } else if facts.gc_allow_popups {
        "popups_enabled"
    } else if facts.gc_guest && facts.gc_context == "preview_webview" {
        if facts.gc_partition != PREVIEW_GUEST_PARTITION {
            "wrong_partition"
        } else if !facts.gc_preload_installed {
            "untrusted_preload_missing"
        } else {
            ""
        }
    } else {
        ""
    };
    if refusal.is_empty() {
        if facts.gc_internal_endpoint {
            refusal = "internal_src";
        } else if !PREVIEW_EXTERNAL_SCHEMES.contains(&facts.gc_src_scheme.as_str()) {
            refusal = "non_web_src";
        }
    }
    GuestContainmentVerdict {
        refusal: refusal.to_owned(),
        contained: refusal.is_empty(),
        required_window_open_action: "deny".to_owned(),
        allowed_schemes: PREVIEW_EXTERNAL_SCHEMES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        actions: CONTAINMENT_ACTIONS
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    }
}

/// Resolved download path must remain under the workspace/artifact root.
pub fn download_decision(facts: &BrowserSafetyFacts) -> DownloadVerdict {
    let root = &facts.dl_root_parts;
    let within = !root.is_empty()
        && facts.dl_target_absolute
        && !facts.dl_symlink_escape
        && facts.dl_target_parts.len() >= root.len()
        && facts.dl_target_parts[..root.len()] == root[..];
    let refusal = if facts.dl_guest_initiated {
        "guest_download"
    } else if root.is_empty() {
        "no_root"
    } else if !facts.dl_target_absolute {
        "relative_path"
    } else if !matches!(facts.dl_target_scheme.as_str(), "" | "http:" | "https:") {
        "unsupported_scheme"
    } else if facts.dl_symlink_escape {
        "symlink_escape"
    } else if !within {
        "outside_root"
    } else {
        ""
    };
    DownloadVerdict {
        refusal: refusal.to_owned(),
        allowed: refusal.is_empty(),
        destination: facts.dl_target.clone(),
        within_root: within,
    }
}

/// `cleanup_single_session` / `release_session_backend` teardown order and stop fences.
pub fn teardown_decision(facts: &BrowserSafetyFacts) -> TeardownVerdict {
    let mut actions: Vec<String> = Vec::new();
    let mut refusal = "";
    if facts.td_ephemeral && !facts.td_inside_root {
        refusal = "outside_root";
    }
    if facts.td_session_exists {
        if !facts.td_supervisor_id.is_empty() {
            actions.push("close_cdp_supervisor".to_owned());
        }
        if !facts.td_cloud_session_id.is_empty() {
            actions.push("close_cloud_session".to_owned());
        }
        if facts.td_lightpanda {
            actions.push("stop_lightpanda".to_owned());
        }
        if !facts.td_launcher_key.is_empty() && !facts.td_launcher_key_in_use {
            if facts.td_sandbox {
                actions.push("stop_sandbox_browser".to_owned());
            } else if !facts.td_real_profile && refusal.is_empty() && !facts.td_foreign {
                if facts.td_stale_record {
                    refusal = "stale_identity";
                } else if facts.td_owned && facts.td_last_holder_out && facts.td_pid > 0 {
                    actions.push("stop_browser_parent_first".to_owned());
                    actions.push("clear_launch_record".to_owned());
                }
            }
        }
        actions.push("forget_session_tracking".to_owned());
    } else {
        actions.push("forget_session_tracking".to_owned());
    }
    if facts.td_scope == "profile" {
        actions.push("reset_profile_caches".to_owned());
    }
    let stop = actions
        .iter()
        .any(|action| action == "stop_browser_parent_first");
    TeardownVerdict {
        refusal: refusal.to_owned(),
        stop_browser: stop,
        parent_first: stop
            || actions
                .iter()
                .any(|action| action == "stop_sandbox_browser")
            || actions.iter().any(|action| action == "stop_lightpanda"),
        bound_profile: !facts.td_profile_home.is_empty(),
        actions,
    }
}

/// One kind → one verdict. `None` for an unknown kind (the caller rejects it).
pub fn decide(facts: &BrowserSafetyFacts, kind: &str) -> Option<BrowserSafetyVerdict> {
    match kind {
        "cdp_target" => Some(BrowserSafetyVerdict::CdpTarget(cdp_target_decision(facts))),
        "url_safety" => Some(BrowserSafetyVerdict::UrlSafety(url_safety_decision(facts))),
        "cdp_call" => Some(BrowserSafetyVerdict::CdpCall(cdp_call_decision(facts))),
        "open_external" => Some(BrowserSafetyVerdict::OpenExternal(open_external_decision(
            facts,
        ))),
        "guest_containment" => Some(BrowserSafetyVerdict::GuestContainment(
            guest_containment_decision(facts),
        )),
        "download" => Some(BrowserSafetyVerdict::Download(download_decision(facts))),
        "teardown" => Some(BrowserSafetyVerdict::Teardown(teardown_decision(facts))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Minimal facts that reach the intended branch; `from_value` fills Python defaults for the rest.
    fn base() -> serde_json::Map<String, Value> {
        json!({
            "endpoint": "ws://127.0.0.1:9222/devtools/browser/id",
            "ct_verified": true,
            "ct_targets": [{"target_id": "t-1", "type": "page", "url": "https://example.com/"}],
            "ct_target_id": "t-1",
            "us_scheme": "https", "us_host": "example.com", "us_dns_ok": true,
            "cc_method": "Target.getTargets", "cc_endpoint_valid": true, "cc_guard_active": true,
            "oe_protocol": "https:", "oe_url": "https://example.com/help", "oe_trusted": true,
            "oe_button": 0, "oe_anchor_target_blank": true,
            "oe_partition": PREVIEW_GUEST_PARTITION, "oe_via_preload": true,
            "gc_window_open_action": "deny", "gc_guest": true,
            "gc_context": "preview_webview", "gc_partition": PREVIEW_GUEST_PARTITION,
            "gc_preload_installed": true, "gc_src_scheme": "https:",
            "dl_root_parts": ["home", "artifacts"],
            "dl_target_parts": ["home", "artifacts", "a.pdf"], "dl_target_absolute": true,
            "td_session_exists": true, "td_supervisor_id": "sup-1",
            "td_launcher_key": "browser-exec-default", "td_owned": true,
            "td_last_holder_out": true, "td_pid": 4242,
        })
        .as_object()
        .expect("object")
        .clone()
    }

    fn facts_with(overrides: Value) -> BrowserSafetyFacts {
        let mut raw = base();
        for (key, value) in overrides.as_object().expect("object") {
            raw.insert(key.clone(), value.clone());
        }
        BrowserSafetyFacts::from_value(&Value::Object(raw))
    }

    #[test]
    fn untrusted_cdp_targets_fail_closed() {
        let facts = facts_with(json!({
            "ct_targets": [{"target_id": "t-1", "type": "page", "url": "chrome://settings"}],
        }));
        assert_eq!(cdp_target_decision(&facts).refusal, "private_page");
        let unverified = facts_with(json!({"ct_verified": false}));
        assert_eq!(
            cdp_target_decision(&unverified).private_url,
            PAGE_URL_UNVERIFIED
        );
        let unknown = facts_with(json!({"ct_target_id": "missing"}));
        assert_eq!(cdp_target_decision(&unknown).refusal, "unknown_target");
    }

    #[test]
    fn private_network_and_internal_schemes_fail_closed() {
        let private = facts_with(json!({
            "us_host": "internal.example", "us_ips_private": ["10.0.0.9"],
        }));
        assert_eq!(url_safety_decision(&private).refusal, "private_network");
        let file = facts_with(json!({"us_scheme": "file", "us_host": ""}));
        assert_eq!(url_safety_decision(&file).refusal, "unsupported_scheme");
        let metadata = facts_with(json!({
            "us_host": "169.254.169.254",
            "us_ips_always_blocked": ["169.254.169.254"],
            "us_allow_private": true,
        }));
        assert_eq!(url_safety_decision(&metadata).refusal, "metadata_endpoint");
    }

    #[test]
    fn popup_and_synthetic_click_never_open_external() {
        let popup = facts_with(json!({"oe_popup_request": true}));
        assert_eq!(open_external_decision(&popup).refusal, "popup_denied");
        let synthetic = facts_with(json!({"oe_trusted": false}));
        assert_eq!(
            open_external_decision(&synthetic).refusal,
            "untrusted_click"
        );
        let file = facts_with(json!({"oe_protocol": "file:"}));
        assert_eq!(open_external_decision(&file).refusal, "unsupported_scheme");
        let clean = facts_with(json!({}));
        assert_eq!(
            open_external_decision(&clean).channel,
            OPEN_EXTERNAL_CHANNEL
        );
    }

    #[test]
    fn teardown_is_parent_first_and_fails_closed_on_stale_identity() {
        let verdict = teardown_decision(&facts_with(json!({})));
        assert!(verdict.parent_first);
        assert!(verdict.stop_browser);
        assert_eq!(
            verdict.actions[verdict.actions.len() - 1],
            "forget_session_tracking"
        );
        let stale = facts_with(json!({"td_stale_record": true}));
        let verdict = teardown_decision(&stale);
        assert_eq!(verdict.refusal, "stale_identity");
        assert!(!verdict.stop_browser);
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(decide(&BrowserSafetyFacts::default(), "not_a_kind").is_none());
    }
}
