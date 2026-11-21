//! Pure media-materialisation helpers (F3-Media).
//!
//! A side-effect-free port of the *shape* of `agent/provider_media.py`: cache
//! path naming, content-type/extension resolution, size caps and the SSRF-safe
//! redirect policy. Every external fact (the cache directory, a response body,
//! "is this host private?", a clock or socket) is a caller-supplied value —
//! there are no env reads, no filesystem writes, no DNS and no network here.
//!
//! Two deliberate, documented differences from the Python impure path:
//!   * Python's `cache_path(kind, prefix, extension)` embeds a timestamp and a
//!     random uuid, so it cannot be replayed byte-for-byte. This module's
//!     [`cache_path`] replaces those with a deterministic SHA-256 of the URL
//!     (reusing `auth::sha256_digest`), which is what the fixture pins.
//!   * Python delegates every hop to `tools.url_safety` (which performs DNS and
//!     a guarded connect). Here [`RedirectPolicy`] carries the *answers* as
//!     injected facts and [`classify_redirect`] is a pure decision function.
//!     No real download or SSRF socket check exists in this module.
//!
//! The [`MediaTransport`] trait is the single I/O seam: [`NoMediaTransport`]
//! fails closed and [`SinkMediaTransport`] replays pre-recorded responses while
//! recording saves. Fixture parity lives in `tests/media_handling_parity.rs`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use crate::auth::sha256_digest;

/// Deterministic cache filename: `<cache_dir>/<sha256-hex(url)>`.
///
/// The trailing separators of `cache_dir` are trimmed and a single `/` is used,
/// so the value is machine-independent (no `PathBuf` platform spelling).
pub fn cache_path(url: &str, cache_dir: &str) -> String {
    let digest = sha256_digest(url.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!(
        "{}/{}",
        cache_dir.trim_end_matches(&['/', '\\'][..]),
        digest
    )
}

/// `provider_media.save_url`'s inline header normalisation:
/// `(value or "").split(";", 1)[0].strip().lower()`.
pub fn normalize_content_type(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// The full content-type -> extension table used by the image and video ABCs
/// (`image_gen_provider._URL_IMAGE_CONTENT_TYPES` ∪
/// `video_gen_provider._URL_VIDEO_CONTENT_TYPES`). Unknown types return `""`
/// so the caller can apply the URL-suffix / default fallback.
pub fn content_type_extension(mime: &str) -> &'static str {
    match normalize_content_type(mime).as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        _ => "",
    }
}

/// `provider_media.save_url`'s URL-suffix fallback: lowercased path before
/// `?`, first matching suffix wins, and `jpeg` is canonicalised to `jpg`.
pub fn extension_from_url_suffix(url: &str, allowed: &[&str], default: &str) -> String {
    let path = url.split('?').next().unwrap_or("").to_ascii_lowercase();
    for ext in allowed {
        if path.ends_with(&format!(".{ext}")) {
            return if *ext == "jpeg" { "jpg" } else { *ext }.to_string();
        }
    }
    default.to_string()
}

/// Full resolution chain: explicit Content-Type table, then URL suffix, then
/// the caller's default extension.
pub fn resolve_extension(mime: &str, url: &str, allowed: &[&str], default: &str) -> String {
    let from_type = content_type_extension(mime);
    if from_type.is_empty() {
        extension_from_url_suffix(url, allowed, default)
    } else {
        from_type.to_string()
    }
}

/// Fail-closed size verdict. Carries only `max_bytes`; the exact Python wording
/// is rendered by [`SizeLimitError::message`] with the injected label and URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeLimitError {
    pub max_bytes: u64,
}

impl SizeLimitError {
    /// `f"{label} at {url} exceeds {max_bytes // (1024 * 1024)}MB cap; refusing to cache."`
    pub fn message(&self, label: &str, url: &str) -> String {
        format!(
            "{} at {} exceeds {}MB cap; refusing to cache.",
            label,
            url,
            self.max_bytes / (1024 * 1024)
        )
    }
}

/// Python raises only when `bytes_written > max_bytes` (strictly greater), so
/// a body exactly at the cap is allowed.
pub fn size_limit_check(byte_len: u64, limit: u64) -> Result<(), SizeLimitError> {
    if byte_len > limit {
        Err(SizeLimitError { max_bytes: limit })
    } else {
        Ok(())
    }
}

/// `provider_media._REDIRECT_STATUS_CODES` / `_MAX_SAVE_URL_REDIRECTS`.
pub const REDIRECT_STATUS_CODES: [u16; 5] = [301, 302, 303, 307, 308];
pub const MAX_SAVE_URL_REDIRECTS: u32 = 5;

pub fn is_redirect_status(status: u16) -> bool {
    REDIRECT_STATUS_CODES.contains(&status)
}

/// Injected answers for one redirect hop: the origin's scheme/host plus the
/// safety lookup results for the target. No DNS, no config, no sockets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectPolicy {
    pub current_scheme: String,
    pub current_host: String,
    /// Hosts the caller has already classified as loopback/private/link-local.
    pub private_hosts: Vec<String>,
    /// Hosts under the cloud-metadata / always-blocked floor.
    pub blocked_hosts: Vec<String>,
}

/// Pure verdict for a redirect target. `AllowUpgrade` is an http -> https
/// scheme upgrade on the same host; cross-host targets are always denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectDecision {
    Allow,
    AllowUpgrade,
    DenyCrossHost,
    DenyPrivateIp,
    DenyAlwaysBlocked,
    DenyUnsupportedScheme,
}

impl RedirectDecision {
    pub fn allowed(self) -> bool {
        matches!(self, Self::Allow | Self::AllowUpgrade)
    }
}

/// Parse the lowercased scheme from a URL string. Missing/unknown -> `""`.
fn target_scheme(url: &str) -> String {
    url.split_once("://")
        .map(|(scheme, _)| scheme.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Parse the lowercased host (no userinfo, port or path) from a URL string.
fn target_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(&['/', '?', '#'][..]).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = match hostport.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => hostport,
    };
    host.trim().to_ascii_lowercase()
}

/// Classify one redirect target using only injected facts. Precedence is
/// fail-closed: always-blocked -> private -> unsupported scheme -> cross-host.
pub fn classify_redirect(url: &str, policy: &RedirectPolicy) -> RedirectDecision {
    let scheme = target_scheme(url);
    let host = target_host(url);

    if policy
        .blocked_hosts
        .iter()
        .any(|blocked| blocked.eq_ignore_ascii_case(&host))
    {
        return RedirectDecision::DenyAlwaysBlocked;
    }
    if policy
        .private_hosts
        .iter()
        .any(|private| private.eq_ignore_ascii_case(&host))
    {
        return RedirectDecision::DenyPrivateIp;
    }
    if scheme != "http" && scheme != "https" {
        return RedirectDecision::DenyUnsupportedScheme;
    }
    if policy.current_host.eq_ignore_ascii_case(&host) {
        if policy.current_scheme.eq_ignore_ascii_case("http") && scheme == "https" {
            return RedirectDecision::AllowUpgrade;
        }
        return RedirectDecision::Allow;
    }
    RedirectDecision::DenyCrossHost
}

/// One fetch request. `max_bytes` is carried so a sink can honour the cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFetchRequest {
    pub url: String,
    pub label: String,
    pub max_bytes: u64,
}

/// An injected HTTP result. `status == 0` with empty body/location is the
/// fail-closed sentinel produced by [`NoMediaTransport`] and an exhausted sink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFetchResponse {
    pub status: u16,
    pub content_type: String,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

/// A recorded save operation (path + bytes) for replay assertions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSave {
    pub path: String,
    pub bytes: Vec<u8>,
}

/// The only external-fact seam for fetch/save. Implementations never do real
/// I/O in this crate.
pub trait MediaTransport {
    fn fetch(&self, request: &MediaFetchRequest) -> MediaFetchResponse;
    fn save(&self, path: &str, bytes: &[u8]) -> usize;
}

/// Fail-closed default: no HTTP, no write, so nothing can be materialised.
pub struct NoMediaTransport;

impl MediaTransport for NoMediaTransport {
    fn fetch(&self, _request: &MediaFetchRequest) -> MediaFetchResponse {
        MediaFetchResponse {
            status: 0,
            content_type: String::new(),
            location: None,
            body: Vec::new(),
        }
    }

    fn save(&self, _path: &str, _bytes: &[u8]) -> usize {
        0
    }
}

/// Replays a queue of pre-recorded responses (one per `fetch`) and records
/// every `save`. An exhausted queue fails closed just like [`NoMediaTransport`].
pub struct SinkMediaTransport {
    responses: Vec<MediaFetchResponse>,
    next: Cell<usize>,
    saves: RefCell<Vec<MediaSave>>,
}

impl SinkMediaTransport {
    pub fn new(responses: Vec<MediaFetchResponse>) -> Self {
        Self {
            responses,
            next: Cell::new(0),
            saves: RefCell::new(Vec::new()),
        }
    }

    pub fn once(response: MediaFetchResponse) -> Self {
        Self::new(vec![response])
    }

    /// Clone of the save operations observed so far (insertion order preserved).
    pub fn saves(&self) -> Vec<MediaSave> {
        self.saves.borrow().clone()
    }
}

impl MediaTransport for SinkMediaTransport {
    fn fetch(&self, _request: &MediaFetchRequest) -> MediaFetchResponse {
        let index = self.next.get();
        self.next.set(index.saturating_add(1));
        self.responses
            .get(index)
            .cloned()
            .unwrap_or(MediaFetchResponse {
                status: 0,
                content_type: String::new(),
                location: None,
                body: Vec::new(),
            })
    }

    fn save(&self, path: &str, bytes: &[u8]) -> usize {
        self.saves.borrow_mut().push(MediaSave {
            path: path.to_string(),
            bytes: bytes.to_vec(),
        });
        bytes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_path_is_deterministic_and_uses_the_injected_dir() {
        let a = cache_path("https://cdn.test/a.png", "/tmp/cache/images");
        let b = cache_path("https://cdn.test/a.png", "/tmp/cache/images///");
        assert_eq!(a, b);
        assert_ne!(a, cache_path("https://cdn.test/b.png", "/tmp/cache/images"));
        assert!(a.starts_with("/tmp/cache/images/"));
        // SHA-256 hex is 64 lowercase chars.
        let name = a.rsplit('/').next().unwrap_or("");
        assert_eq!(name.len(), 64);
        assert!(name.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn extension_and_size_helpers_are_pure() {
        assert_eq!(content_type_extension("IMAGE/JPEG; charset=binary"), "jpg");
        assert_eq!(content_type_extension("video/x-matroska"), "mkv");
        assert_eq!(content_type_extension("text/html"), "");
        assert_eq!(
            resolve_extension(
                "application/octet-stream",
                "https://x.test/a.JPEG?sig=1",
                &["jpeg", "png"],
                "png",
            ),
            "jpg"
        );
        assert!(size_limit_check(100, 100).is_ok());
        let err = size_limit_check(25 * 1024 * 1024 + 1, 25 * 1024 * 1024).unwrap_err();
        assert_eq!(
            err.message("Video", "https://x.test/v"),
            "Video at https://x.test/v exceeds 25MB cap; refusing to cache."
        );
        assert!(is_redirect_status(302));
        assert!(!is_redirect_status(200));
    }

    #[test]
    fn sink_replays_fetches_and_records_saves() {
        let sink = SinkMediaTransport::once(MediaFetchResponse {
            status: 200,
            content_type: "image/png".to_string(),
            location: None,
            body: b"png".to_vec(),
        });
        let request = MediaFetchRequest {
            url: "https://x.test/a.png".to_string(),
            label: "Image".to_string(),
            max_bytes: 1024,
        };
        assert_eq!(sink.fetch(&request).status, 200);
        assert_eq!(sink.fetch(&request).status, 0); // exhausted -> fail closed
        assert_eq!(sink.save("/tmp/cache/images/x.png", b"png"), 3);
        assert_eq!(sink.saves().len(), 1);
    }
}
