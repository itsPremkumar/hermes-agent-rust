"""Record deterministic media-handling fixtures from pinned Python helpers (F3-Media).

The Rust port in ``rust/hermes_providers/src/media.rs`` is pure: every external
fact is injected, so every fixture here is computed from plain values. No socket
opens, no real ``~/.hermes``, no clock and no uuid are involved.

Sources:
  * `agent/provider_media.py` — the inline Content-Type normalisation,
    `_REDIRECT_STATUS_CODES`, `_MAX_SAVE_URL_REDIRECTS`, URL-suffix extension
    handling and the exact oversize-error wording.
  * `agent/image_gen_provider.py` / `agent/video_gen_provider.py` — the two
    Content-Type -> extension tables passed to `provider_media.save_url`.

Two documented deterministic stand-ins (the Python originals are impure, so
there is no byte-exact output to record directly):
  * `cache_path` in Python embeds `now()` and `uuid4()`; here the suffix is
    `hashlib.sha256(url).hexdigest()` (mirroring the Rust SHA-256 helper).
  * the redirect policy delegates to `tools.url_safety` (DNS + guarded connect);
    here "is private / is blocked" answers are injected booleans and only the
    decision function is replayed. No SSRF socket check is exercised.

``MediaTransport`` (fetch/save seam) has no Python analogue and is verified by
the Rust fail-closed replay test, not by a fixture.

Run with the pinned test python:
  <test python> migration/gen_media_handling_fixtures.py
"""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

import agent.image_gen_provider as image_gen_provider
import agent.video_gen_provider as video_gen_provider

OUT = Path(__file__).resolve().parent / "fixtures" / "media_handling.json"

# The exact dictionaries passed as `content_types=` by the two ABCs.
CONTENT_TYPES: dict[str, str] = {
    **image_gen_provider._URL_IMAGE_CONTENT_TYPES,
    **video_gen_provider._URL_VIDEO_CONTENT_TYPES,
}

REDIRECT_STATUS_CODES = (301, 302, 303, 307, 308)
MAX_SAVE_URL_REDIRECTS = 5


def _cache_path(url: str, cache_dir: str) -> str:
    return f"{cache_dir.rstrip('/\\')}/{hashlib.sha256(url.encode('utf-8')).hexdigest()}"


def _normalize_content_type(mime: str) -> str:
    return (mime or "").split(";", 1)[0].strip().lower()


def _content_type_extension(mime: str) -> str:
    return CONTENT_TYPES.get(_normalize_content_type(mime), "")


def _size_message(label: str, url: str, limit: int) -> str:
    return f"{label} at {url} exceeds {limit // (1024 * 1024)}MB cap; refusing to cache."


def _target_parts(url: str) -> tuple[str, str]:
    """Lowercased (scheme, host) with userinfo, port, path and query removed."""
    if "://" in url:
        scheme, rest = url.split("://", 1)
        scheme = scheme.strip().lower()
    else:
        scheme, rest = "", url
    authority = rest.split("/", 1)[0].split("?", 1)[0].split("#", 1)[0]
    hostport = authority.rsplit("@", 1)[-1]
    if ":" in hostport:
        host, port = hostport.rsplit(":", 1)
        if port.isdigit():
            hostport = host
    return scheme, hostport.strip().lower()


def _classify(
    target: str,
    current_scheme: str,
    current_host: str,
    private_hosts: tuple[str, ...] = (),
    blocked_hosts: tuple[str, ...] = (),
) -> str:
    scheme, host = _target_parts(target)
    if any(h.lower() == host for h in blocked_hosts):
        return "DenyAlwaysBlocked"
    if any(h.lower() == host for h in private_hosts):
        return "DenyPrivateIp"
    if scheme not in ("http", "https"):
        return "DenyUnsupportedScheme"
    if host == current_host.lower():
        if current_scheme.lower() == "http" and scheme == "https":
            return "AllowUpgrade"
        return "Allow"
    return "DenyCrossHost"


def main() -> None:
    f: dict = {}

    # ── deterministic cache path (sha256 replaces Python's time+uuid) ──────────
    f["cache_path"] = [
        {"url": url, "cache_dir": cache_dir, "expected": _cache_path(url, cache_dir)}
        for url, cache_dir in (
            ("https://cdn.example.test/gen/img-1.png", "/tmp/hermes/cache/generated/images"),
            ("https://files.example.test/v/out.mp4?sig=abc", "C:/tmp/hermes/cache/generated/videos"),
        )
    ]

    # ── full Content-Type -> extension table (one row exercises normalisation) ─
    f["content_type_extension"] = [
        {"mime": mime, "expected": _content_type_extension(mime)}
        for mime in (
            "image/png",
            "IMAGE/JPEG; charset=binary",  # image/jpeg -> jpg + normalise
            "image/jpg",
            "image/webp",
            "image/gif",
            "video/mp4",
            "video/webm",
            "video/quicktime",
            "video/x-matroska",
        )
    ]

    # ── size caps: strict `>` and the exact Python error wording ───────────────
    limit = 25 * 1024 * 1024
    url = "https://cdn.example.test/gen/img-1.png"
    f["size_limit_check"] = [
        {
            "byte_len": byte_len,
            "limit": limit,
            "label": "Image",
            "url": url,
            "allowed": byte_len <= limit,
            "error": None if byte_len <= limit else _size_message("Image", url, limit),
        }
        for byte_len in (0, limit, limit + 1)
    ]

    # ── SSRF-safe redirect policy (facts injected, no socket) ──────────────────
    f["classify_redirect"] = [
        {
            "target": target,
            "current_scheme": current_scheme,
            "current_host": current_host,
            "private_hosts": list(private_hosts),
            "blocked_hosts": list(blocked_hosts),
            "expected": _classify(
                target, current_scheme, current_host, private_hosts, blocked_hosts
            ),
        }
        for target, current_scheme, current_host, private_hosts, blocked_hosts in (
            ("https://cdn.example.test/final.png", "https", "cdn.example.test", (), ()),
            ("https://cdn.example.test/final.png", "http", "cdn.example.test", (), ()),
            ("https://other.example.test/final.png", "https", "cdn.example.test", (), ()),
            ("http://127.0.0.1:8080/secret", "https", "cdn.example.test", ("127.0.0.1",), ()),
            ("http://169.254.169.254/latest/meta-data", "https", "cdn.example.test", (), ("169.254.169.254",)),
            ("file:///etc/passwd", "https", "cdn.example.test", (), ()),
        )
    ]

    f["meta"] = {
        "content_types": CONTENT_TYPES,
        "redirect_status_codes": list(REDIRECT_STATUS_CODES),
        "max_save_url_redirects": MAX_SAVE_URL_REDIRECTS,
        "cache_path_is_deterministic_stand_in": True,
        "redirect_answers_are_injected_no_sockets": True,
        "media_transport_is_a_rust_only_seam": True,
    }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8", newline="\n")
    count = sum(len(v) for v in f.values() if isinstance(v, list))
    print(f"wrote {OUT} ({count} cases)")


if __name__ == "__main__":
    main()
