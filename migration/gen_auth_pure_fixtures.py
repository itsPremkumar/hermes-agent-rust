"""Record pure auth/credential predicate fixtures from Python (F3-Auth pure subset).

Every case is a side-effect-free call into ``agent.anthropic_credentials`` /
``hermes_cli.auth`` with the impure inputs injected (``now``, config, env, paths),
so the Rust port in ``rust/hermes_providers/src/auth.rs`` can replay them
byte-equal. Side-effectful flows (device-code login, PKCE HTTP, keychain reads,
credential file writes, token refresh) are deliberately NOT recorded here.

An ``expected`` of ``"raise"`` means Python raised (ValueError/TypeError); the
Rust port mirrors those as ``Err``/``None`` per its doc comments.
"""

from __future__ import annotations

import json
import os
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

import agent.anthropic_credentials as ac
import hermes_cli.auth as auth

OUT = Path(__file__).resolve().parent / "fixtures" / "auth_pure.json"

NOW_MS = 1_700_000_000_000
HOME = "C:\\Users\\demo"
CC_PATH = HOME + "\\.claude\\.credentials.json"
PKCE_PATH = HOME + "\\.hermes\\.anthropic_oauth.json"


@contextmanager
def patched_paths(claude_config_dir=None):
    """Pin CLAUDE_CONFIG_DIR / USERPROFILE / Path.home so path derivation is deterministic."""
    with patch.dict(os.environ):
        os.environ.pop("CLAUDE_CONFIG_DIR", None)
        os.environ["USERPROFILE"] = HOME
        if claude_config_dir is not None:
            os.environ["CLAUDE_CONFIG_DIR"] = claude_config_dir
        with patch.object(Path, "home", lambda: Path(HOME)):
            yield


def main() -> None:
    f: dict = {}

    # ── agent/anthropic_credentials.py ────────────────────────────────────────────────

    f["is_oauth_token"] = [
        {"key": k, "expected": ac._is_oauth_token(k)}
        for k in ("", "sk-ant-api03-abc", "sk-ant-usr-abc", "sk-ant-svc-abc", "sk-ant-admin-abc",
                  "sk-ant-oat01-abc", "sk-ant-future-prefix", "eyJhbGciOi.eyJz.sig", "cc-pkce-token",
                  "sk-proj-openai", " sk-ant-oat01-x")
    ]

    f["is_native_anthropic_host"] = []
    for base in (None, "", "   ", "https://api.anthropic.com", "https://api.anthropic.com/v1",
                 "api.anthropic.com", "https://API.Anthropic.COM:443",
                 "https://api.anthropic.com.evil.com", "https://proxy.test/api.anthropic.com",
                 "://weird", "http://["):
        try:
            expected = ac.is_native_anthropic_host(base)
        except ValueError:
            expected = "raise"  # urllib.parse ValueError propagates (no try/except upstream)
        f["is_native_anthropic_host"].append({"base_url": base, "expected": expected})

    def _failing_source():
        raise RuntimeError("mint failed")

    def route_case(base, cred_kind, cred_value, provider):
        credential = {"text": cred_value, "none": None, "failing_callable": _failing_source}[cred_kind]
        try:
            expected = ac.anthropic_route_is_oauth(base, credential, provider=provider)
        except ValueError:
            expected = "raise"
        return {"base_url": base, "credential_kind": cred_kind, "credential": cred_value,
                "provider": provider, "expected": expected}

    f["route_is_oauth"] = [
        route_case("https://api.anthropic.com", "text", "sk-ant-oat01-x", None),
        route_case("https://api.anthropic.com", "text", "sk-ant-api03-x", None),
        route_case("https://api.anthropic.com", "none", None, None),
        route_case("https://api.anthropic.com", "failing_callable", None, None),
        route_case("https://proxy.test", "text", "sk-ant-oat01-x", None),
        route_case("https://proxy.test", "text", "sk-ant-oat01-x", "anthropic"),
        route_case("https://proxy.test", "text", "sk-ant-oat01-x", " ANTHROPIC "),
        route_case("https://proxy.test", "text", "sk-ant-oat01-x", "anthropic-ai"),
        route_case("", "text", "cc-token", ""),
        route_case("http://[", "text", "sk-ant-oat01-x", "anthropic"),
    ]

    f["fingerprint"] = [
        {"secret": s, "expected": ac._fingerprint(s)}
        for s in (None, "", "   ", 0, "0", "secret-value", "  padded secret  ", "A" * 120)
    ]

    f["spent_rotation_sidecar_path"] = []
    for p in ("x.json", "dir", "dir/", "C:\\Users\\u\\.claude\\.credentials.json", ""):
        try:
            expected = str(ac._spent_rotation_sidecar_path(Path(p)))
        except ValueError:
            expected = None  # Python raises ValueError for a path with no name; Rust returns None
        f["spent_rotation_sidecar_path"].append({"source_path": p, "expected": expected})

    singleton = {"claude_code": lambda: Path(CC_PATH), "hermes_pkce": lambda: Path(PKCE_PATH)}
    f["spent_rotation_source_path"] = []
    with patch.object(ac, "_SINGLETON_SOURCE_PATHS", singleton):
        for source in ("claude_code", "hermes_pkce", "env:ANTHROPIC_API_KEY", "", None):
            expected = ac.spent_rotation_source_path(source)
            f["spent_rotation_source_path"].append({
                "source": source,
                "claude_code_path": CC_PATH, "hermes_pkce_path": PKCE_PATH,
                "expected": str(expected) if expected is not None else None,
            })

    f["claude_oauth_record"] = []
    for data, src in (
        ({"claudeAiOauth": {"accessToken": "at", "refreshToken": "rt", "expiresAt": 123}}, "macos_keychain"),
        ({}, "claude_code_credentials_file"),
        ({"claudeAiOauth": {}}, "claude_code_credentials_file"),
        ({"claudeAiOauth": {"accessToken": ""}}, "claude_code_credentials_file"),
        ({"claudeAiOauth": None}, "claude_code_credentials_file"),
        ({"claudeAiOauth": "oops"}, "claude_code_credentials_file"),
        ({"claudeAiOauth": {"accessToken": "at"}}, "claude_code_credentials_file"),
        ({"claudeAiOauth": {"accessToken": "at", "expiresAt": None}}, "claude_code_credentials_file"),
        ({"claudeAiOauth": {"accessToken": "at", "refreshToken": None}}, "claude_code_credentials_file"),
        ({"claudeAiOauth": {"accessToken": 0, "refreshToken": "rt", "expiresAt": 9}}, "claude_code_credentials_file"),
    ):
        record = ac._claude_oauth_record(data, src)
        f["claude_oauth_record"].append({"data": data, "source": src, "expected": record})

    f["claude_code_credentials_path"] = []
    for override in (None, "", "   ", "~", "~/cc", "C:\\cc", "relcfg"):
        with patched_paths(override):
            expected = str(ac.claude_code_credentials_path())
        f["claude_code_credentials_path"].append({
            "claude_config_dir": override, "home": HOME, "expected": expected})

    def token_case(creds):
        with patch.object(ac.time, "time", lambda: NOW_MS / 1000):
            try:
                expected = ac.is_claude_code_token_valid(creds)
            except TypeError:
                expected = "raise"  # truthy non-numeric expiresAt crashes the subtraction
        return {"creds": creds, "now_ms": NOW_MS, "expected": expected}

    f["claude_code_token_valid"] = [
        token_case({"accessToken": "tok", "expiresAt": NOW_MS + 3_600_000}),
        token_case({"accessToken": "tok", "expiresAt": NOW_MS + 60_000}),      # boundary: buffer end is expired
        token_case({"accessToken": "tok", "expiresAt": NOW_MS + 60_001}),
        token_case({"accessToken": "tok", "expiresAt": NOW_MS - 1}),
        token_case({"accessToken": "tok"}),                                    # no expiresAt -> managed key
        token_case({"expiresAt": 0}),                                          # no accessToken
        token_case({"accessToken": "", "expiresAt": NOW_MS + 3_600_000}),
        token_case({"accessToken": "tok", "expiresAt": None}),                 # None falsy -> managed key
        token_case({"accessToken": True, "expiresAt": 0}),                     # truthy non-str accessToken
        token_case({"accessToken": "tok", "expiresAt": ""}),                   # falsy non-numeric expiresAt
        token_case({"accessToken": "tok", "expiresAt": NOW_MS + 60_000.5}),    # float expiry
        token_case({"accessToken": "tok", "expiresAt": "soon"}),               # TypeError -> raise
    ]

    def refresh_err(status, code):
        return ac.AnthropicOAuthError(status, code, "", what="refresh")

    f["is_terminal_anthropic_refresh_error"] = [
        {"kind": "oauth", "status": s, "code": c,
         "expected": ac.is_terminal_anthropic_refresh_error(refresh_err(s, c))}
        for s, c in ((400, "invalid_grant"), (401, "invalid_token"), (401, "refresh_token_reused"),
                     (401, "server_error"), (429, "invalid_grant"), (400, ""))
    ] + [{"kind": "other", "status": None, "code": None,
          "expected": ac.is_terminal_anthropic_refresh_error(ValueError("boom"))}]

    # ── hermes_cli/auth.py ────────────────────────────────────────────────────────────

    f["is_actual_local_base_url"] = [
        {"base_url": b, "expected": auth.is_actual_local_base_url(b)}
        for b in ("http://localhost:3000/v1", "http://LOCALHOST", "https://LocalHost.:8443/api",
                  "http://127.0.0.1:8080", "http://0.0.0.0", "http://[::1]:8080/v1",
                  "http://user@localhost", "http://localhost#@x", "//localhost",
                  "localhost", "localhost:8080", "", None, "http://", "http://[",
                  "http://[1.2.3.4]", "http://:8080", "http://localhost.evil.com",
                  "http://[0:0:0:0:0:0:0:1]")
    ]

    f["normalize_actual_base_url"] = [
        {"base_url": b, "expected": auth.normalize_actual_base_url(b)}
        for b in (None, "", "https://api.actual.inc", "https://api.actual.inc/",
                  "  https://api.actual.inc///  ", "http://127.0.0.1:8080", "http://localhost:9999/",
                  "https://api.actual.inc/v1", "https://api.actual.inc/custom", "https://example.com",
                  "http://[", "https://api.actual.inc.:443")
    ]

    f["is_placeholder_shape"] = [
        {"value": v, "expected": auth._is_placeholder_shape(v)}
        for v in ("", "x", "X", "xxxx", "x-x", "YOUR_TOKEN_HERE", "your_here", "sk-X", "hf_xxx",
                  "ghp_xxx", "sk-xxxx-abc", "sk-", "not-a-secret")
    ]

    f["has_usable_secret"] = [
        {"value": v, "min_length": 4, "expected": auth.has_usable_secret(v)}
        for v in (None, 12345, "  ", "abc", "abcd", "*", "****", "sk-xxxx", "sk-1234",
                  "your_api_key_here", "XxXx", "héllo")
    ] + [
        {"value": "k" * 16, "min_length": 16, "expected": auth.has_usable_secret("k" * 16, min_length=16)},
        {"value": "k" * 15, "min_length": 16, "expected": auth.has_usable_secret("k" * 15, min_length=16)},
    ]

    f["matches_key_prefix"] = [
        {"provider_id": p, "val": v, "expected": auth._matches_key_prefix(p, v)}
        for p, v in (("openrouter", "sk-or-v1-abc"), ("openrouter", "sk-orx"), ("openrouter", ""),
                     ("openai", "sk-or-v1-abc"))
    ]

    f["looks_like_openrouter_key"] = [
        {"value": v, "expected": auth.looks_like_openrouter_key(v)}
        for v in ("sk-or-v1-abc", "  sk-or-v1-abc ", "sk-or", "sk-ant-api03-x", None, "")
    ]

    import hermes_cli.config as hc

    def env_case(provider_id, model_section, load_result="ok"):
        if load_result == "raise":
            def boom():
                raise RuntimeError("config unavailable")
            loader = boom
        elif load_result == "none":
            loader = lambda: None  # noqa: E731 - (load_config() or {}) exercises the None path
        else:
            loader = lambda: {"model": model_section}  # noqa: E731
        with patch.object(hc, "load_config", loader):
            expected = auth._model_level_key_env(provider_id)
        return {"provider_id": provider_id, "model_cfg": model_section,
                "load_result": load_result, "expected": expected}

    f["model_level_key_env"] = [
        env_case("openai", {"provider": "openai", "key_env": "OPENAI_API_KEY"}),
        env_case("openai", {"provider": " OpenAI ", "key_env": "K"}),
        env_case("openai", {"provider": "openai-api", "key_env": "K"}),
        env_case("openai", None),
        env_case("openai", ["not", "dict"]),
        env_case("openai", {"provider": "openai", "api_key_env": "FALLBACK"}),
        env_case("openai", {"provider": "openai", "key_env": "  "}),
        env_case("openai", {"provider": "openai", "key_env": "  K  "}),
        env_case("openai", {"provider": "openai", "key_env": None, "api_key_env": None}),
        env_case("OpenAI", {"provider": "openai", "key_env": "K"}),   # provider_id is not lowered
        env_case("openai", {"provider": True, "key_env": "K"}),       # str(True or "") -> "True"
        env_case("openai", {"provider": "openai", "key_env": 123}),   # str(123) -> "123"
        env_case("openai", None, "none"),
        env_case("openai", None, "raise"),
    ]

    def shape(kind, relogin=False, code=None):
        return {"kind": kind, "relogin_required": relogin, "code": code}

    error_rows = [
        ("rate_limited", auth.AuthError("quota", provider="codex", code="codex_rate_limited"),
         shape("auth", False, "codex_rate_limited")),
        ("rate_limited_needs_relogin",
         auth.AuthError("quota", provider="codex", code="codex_rate_limited", relogin_required=True),
         shape("auth", True, "codex_rate_limited")),
        ("other_code", auth.AuthError("nope", provider="codex", code="expired"),
         shape("auth", False, "expired")),
        ("no_code", auth.AuthError("nope", provider="codex"), shape("auth", False, None)),
        ("not_auth_error", ValueError("boom"), shape("other", False, None)),
    ]
    f["is_rate_limited_auth_error"] = [
        {"shape": sh, "expected": auth.is_rate_limited_auth_error(exc)} for _, exc, sh in error_rows
    ]
    f["primary_failure_wording"] = []
    for _, exc, sh in error_rows:
        log, user = auth.primary_failure_wording(exc)
        f["primary_failure_wording"].append({"shape": sh, "log": log, "user": user})

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in f.values())} cases)")


if __name__ == "__main__":
    main()
