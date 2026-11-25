"""Record deterministic Anthropic credential/auth DECISION CORES from pinned Python.

Source of truth: ``agent/anthropic_credentials.py`` (all 47 real ``def``s). This
module is overwhelmingly side-effectful: env/secret reads, credential-file and
Keychain I/O, subprocesses, HTTP token POSTs, an interactive PKCE flow and a
wall clock. The genuinely pure subset is small and mostly already ported in
``hermes_providers::auth`` (see the Rust module's classification table). This
generator records the remaining pure decision cores with EVERY impure input
injected, so each case is a closed injected-fact record the Rust port can
evaluate without env, filesystem, clock, network, keychain or real secrets.

Real Python helpers actually driven here (no invented API):

* ``_decode_keychain_attr`` -- pure over a regex match (built from literals).
* ``_keychain_mirror_command`` -- pure argv/stdin construction.
* ``_merge_keychain_credential_payload`` -- documented-pure token merge.
* ``_oauth_token_state`` -- clock injected; token JSON injected.
* ``_oauth_http_error`` + ``AnthropicOAuthError.relogin_required`` +
  ``is_terminal_anthropic_refresh_error`` -- a fake HTTPError carries the body.
* ``read_claude_code_credentials`` -- the kc-vs-file selection core, with the
  adopt flag, both readers and the validity predicate injected.
* ``_write_claude_code_credentials`` -- the payload/scope merge core, captured
  at the ``_commit_private_json`` seam with a fake path.
* ``_prefer_refreshable_claude_code_token`` -- resolver injected.
* ``_available_anthropic_token`` -- pool cooldown lookup injected.
* ``native_anthropic_fallback_token`` -- host match + token resolver injected.
* ``_resolve_claude_code_token_from_credentials`` -- spent/valid/refresh facts
  injected at the real helper's seams.

Deliberately NOT recorded (side-effect-only or already ported): see the
``PARTIAL`` table in ``rust/hermes_providers/src/anthropic_credentials.rs``.
All secret-shaped fixture values are obvious placeholders (``PLACEHOLDER-*``),
never real credentials.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_anthropic_credentials_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import anthropic_credentials as ac  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "anthropic_credentials.json"

# Fact keys recorded for every case. Keep in sync with the Rust `from_value`
# defaults and the freshness allowlist in test_anthropic_credentials_parity.py.
FACT_KEYS = (
    "now_ms",
    "kc_attr_hex",
    "kc_attr_text",
    "mirror_account",
    "mirror_payload",
    "keychain_existing",
    "access_token",
    "refresh_token",
    "expires_at_ms",
    "token_result",
    "fallback_refresh_token",
    "error_status",
    "error_body",
    "error_what",
    "error_is_oauth",
    "adopt_external_logins",
    "kc_creds",
    "file_creds",
    "kc_valid",
    "file_valid",
    "creds_file_existing",
    "scopes",
    "env_token",
    "creds_has_refresh",
    "cc_resolved_token",
    "pool_token",
    "token_model",
    "token_blocked",
    "native_base_url",
    "native_azure_host",
    "native_resolved_token",
    "cc_spent",
    "cc_access_token",
    "cc_refreshed",
)

EXPECTED_KEYS = (
    "keychain_attr",
    "mirror_argv",
    "mirror_stdin",
    "keychain_merge",
    "token_state",
    "oauth_error",
    "selected_credential",
    "creds_file_merge",
    "preferred_token",
    "available_token",
    "fallback_token",
    "resolved_cc_token",
)

TOKEN_STATE_KEYS = ("access_token", "refresh_token", "expires_at_ms")
OAUTH_ERROR_KEYS = ("status", "code", "description", "message", "relogin_required", "terminal")


def _facts(name: str, **overrides: Any) -> dict[str, Any]:
    """Build one closed fact record: every key present, defaults injected."""
    defaults: dict[str, Any] = {
        "now_ms": 1_700_000_000_000,
        "kc_attr_hex": None,
        "kc_attr_text": None,
        "mirror_account": "placeholder-account",
        "mirror_payload": {},
        "keychain_existing": {},
        "access_token": "PLACEHOLDER-ACCESS",
        "refresh_token": "PLACEHOLDER-REFRESH",
        "expires_at_ms": 0,
        "token_result": {},
        "fallback_refresh_token": "",
        "error_status": 500,
        "error_body": "{}",
        "error_what": "refresh",
        "error_is_oauth": True,
        "adopt_external_logins": True,
        "kc_creds": None,
        "file_creds": None,
        "kc_valid": False,
        "file_valid": False,
        "creds_file_existing": {},
        "scopes": None,
        "env_token": "",
        "creds_has_refresh": False,
        "cc_resolved_token": None,
        "pool_token": None,
        "token_model": None,
        "token_blocked": False,
        "native_base_url": None,
        "native_azure_host": False,
        "native_resolved_token": None,
        "cc_spent": False,
        "cc_access_token": None,
        "cc_refreshed": None,
    }
    unknown = set(overrides) - set(defaults)
    if unknown:
        raise AssertionError(f"unknown fact keys in {name}: {sorted(unknown)}")
    defaults.update(overrides)
    # `_resolve_cc_token` feeds the real helper a creds dict whose accessToken
    # is `cc_access_token or "PLACEHOLDER-ACCESS"`; record the effective value
    # so the Rust decision sees the same injected input.
    defaults["cc_access_token"] = defaults["cc_access_token"] or "PLACEHOLDER-ACCESS"
    return {"name": name, "facts": defaults}


# --- deterministic cases ------------------------------------------------------
# 24 cases, grouped by the decision core they primarily exercise; every case
# still records all 12 outputs so the Rust `evaluate` is replayed byte-for-byte.
CASES: list[dict[str, Any]] = [
    # _decode_keychain_attr (4)
    _facts("keychain-attr-hex-utf8", kc_attr_hex="0x6162636465"),
    _facts("keychain-attr-hex-invalid-utf8", kc_attr_hex="0xff"),
    _facts("keychain-attr-quoted-text", kc_attr_text="plain placeholder"),
    # _keychain_mirror_command (3)
    _facts(
        "mirror-simple",
        mirror_account="acct-1",
        mirror_payload={"claudeAiOauth": {"accessToken": "PLACEHOLDER-A", "expiresAt": 1}},
    ),
    _facts(
        "mirror-quoting",
        mirror_account='a\\b"c',
        mirror_payload={"k": "v\\n\"quoted\""},
    ),
    _facts("mirror-unicode", mirror_account="café", mirror_payload={"k": "é中😀"}),
    # _merge_keychain_credential_payload (3)
    _facts("keychain-merge-empty"),
    _facts(
        "keychain-merge-preserves-metadata",
        keychain_existing={
            "subscriptionType": "max",
            "claudeAiOauth": {"refreshToken": "OLD", "scopes": ["user:inference"]},
        },
    ),
    # _oauth_token_state (3)
    _facts(
        "token-state-default-expiry",
        token_result={"access_token": "PLACEHOLDER-NEW", "refresh_token": "PLACEHOLDER-ROT"},
    ),
    _facts(
        "token-state-custom-expiry",
        token_result={"access_token": "PLACEHOLDER-NEW", "expires_in": 60},
    ),
    _facts(
        "token-state-null-refresh",
        token_result={"access_token": "PLACEHOLDER-NEW", "refresh_token": None},
        fallback_refresh_token="PLACEHOLDER-FALLBACK",
    ),
    # _oauth_http_error / relogin (4)
    _facts("oauth-error-dead-grant-400", error_status=400, error_body='{"error":"invalid_grant"}'),
    _facts(
        "oauth-error-dead-grant-401",
        error_status=401,
        error_body='{"error":"refresh_token_reused","error_description":"replayed"}',
    ),
    _facts("oauth-error-rate-limit-429", error_status=429, error_body='{"error":"rate_limit"}'),
    _facts(
        "oauth-error-non-oauth-exception",
        error_status=400,
        error_body='{"error":"invalid_grant"}',
        error_is_oauth=False,
    ),
    # read_claude_code_credentials selection core (4)
    _facts(
        "select-adopt-disabled",
        adopt_external_logins=False,
        kc_creds={"source": "kc"},
        file_creds={"source": "file"},
    ),
    _facts("select-keychain-only", kc_creds={"source": "kc"}),
    _facts("select-file-only", file_creds={"source": "file"}),
    _facts(
        "select-later-expiry-wins",
        kc_creds={"source": "kc", "expiresAt": 100},
        file_creds={"source": "file", "expiresAt": 200},
        kc_valid=True,
        file_valid=True,
    ),
    # _write_claude_code_credentials payload core + prefer + available + fallback + resolve (remaining)
    _facts(
        "creds-file-merge-preserve-scopes",
        creds_file_existing={"claudeAiOauth": {"scopes": ["user:inference"]}},
    ),
    _facts("creds-file-merge-injected-scopes", scopes=["org:create_api_key"]),
    _facts(
        "prefer-refreshable-different",
        env_token="sk-ant-oat01-PLACEHOLDER",
        creds_has_refresh=True,
        cc_resolved_token="PLACEHOLDER-FROM-FILE",
    ),
    _facts("available-token-blocked", pool_token="sk-ant-oat01-PLACEHOLDER", token_model="claude", token_blocked=True),
    _facts("fallback-azure-host", native_azure_host=True, native_resolved_token="PLACEHOLDER-NATIVE"),
    _facts(
        "resolve-cc-expired-refreshed",
        cc_access_token="PLACEHOLDER-EXPIRED",
        cc_refreshed="PLACEHOLDER-REFRESHED",
    ),
]

assert 15 <= len(CASES) <= 25, len(CASES)


# --- real-helper drivers (all impure inputs injected) -------------------------


def _decode_value(facts: dict[str, Any]) -> str:
    hex_val = facts["kc_attr_hex"]
    text_val = facts["kc_attr_text"]
    raw = hex_val if hex_val is not None else text_val
    # The real helper reads both named groups, so build matches with the real
    # pattern rather than a hand-written one.
    match = re.fullmatch(ac._KEYCHAIN_ATTR, raw) if raw is not None else None
    return ac._decode_keychain_attr(match)


def _token_state(facts: dict[str, Any]) -> dict[str, Any]:
    stub = SimpleNamespace(time=lambda: facts["now_ms"] / 1000.0)
    with patch.object(ac, "time", stub):
        raw = ac._oauth_token_state(facts["token_result"], fallback_refresh_token=facts["fallback_refresh_token"])
    return raw


def _error_description(body: str) -> str:
    """Fixture-side mirror of the body-derived field the real error embeds in its message."""
    try:
        payload = json.loads(body or "{}")
        return str(payload.get("error_description") or "")
    except Exception:
        return ""


def _oauth_error(facts: dict[str, Any]) -> dict[str, Any]:
    exc = SimpleNamespace(code=facts["error_status"], read=lambda: facts["error_body"].encode("utf-8"))
    err = ac._oauth_http_error(exc, what=facts["error_what"])
    # `is_terminal_anthropic_refresh_error` checks isinstance(exc, AnthropicOAuthError).
    probe = err if facts["error_is_oauth"] else ValueError("not an OAuth error")
    return {
        "status": err.status,
        "code": err.code,
        "description": _error_description(facts["error_body"]),
        "message": str(err),
        "relogin_required": err.relogin_required,
        "terminal": ac.is_terminal_anthropic_refresh_error(probe),
    }


def _select_credential(facts: dict[str, Any]) -> dict[str, Any] | None:
    import agent.credential_sources as sources

    def kc_reader() -> dict[str, Any] | None:
        return facts["kc_creds"]

    def file_reader() -> dict[str, Any] | None:
        return facts["file_creds"]

    with (
        patch.object(sources, "adopt_external_logins_enabled", lambda: facts["adopt_external_logins"]),
        patch.object(ac, "_read_claude_code_credentials_from_keychain", kc_reader),
        patch.object(ac, "_read_claude_code_credentials_from_file", file_reader),
        patch.object(
            ac,
            "is_claude_code_token_valid",
            lambda creds: facts["kc_valid"] if creds is facts["kc_creds"] else facts["file_valid"],
        ),
    ):
        return ac.read_claude_code_credentials()


class _FakePath:
    def __init__(self, data: dict[str, Any]) -> None:
        self._data = data

    def exists(self) -> bool:
        return True

    def read_text(self, encoding: str | None = None) -> str:
        return json.dumps(self._data)


def _creds_file_merge(facts: dict[str, Any]) -> dict[str, Any]:
    captured: dict[str, Any] = {}

    def commit(_path: Any, payload: Any, _what: str | None = None) -> None:
        captured.update(payload)

    with (
        patch.object(ac, "claude_code_credentials_path", lambda: _FakePath(facts["creds_file_existing"])),
        patch.object(ac, "_commit_private_json", commit),
        patch.object(ac, "_mirror_claude_code_credentials_to_keychain", lambda *a, **k: None),
    ):
        ac._write_claude_code_credentials(
            facts["access_token"],
            facts["refresh_token"],
            facts["expires_at_ms"],
            scopes=facts["scopes"],
        )
    return captured


def _prefer_token(facts: dict[str, Any]) -> str | None:
    creds = {"refreshToken": "PLACEHOLDER-REFRESH"} if facts["creds_has_refresh"] else {}
    with patch.object(
        ac,
        "_resolve_claude_code_token_from_credentials",
        lambda _creds: facts["cc_resolved_token"],
    ):
        return ac._prefer_refreshable_claude_code_token(facts["env_token"], creds)


def _available_token(facts: dict[str, Any]) -> str | None:
    fake_pool = SimpleNamespace(
        token_is_blocked=lambda _token, model=None: facts["token_blocked"]
    )
    with patch("agent.credential_pool.load_pool", lambda _provider: fake_pool):
        return ac._available_anthropic_token(facts["pool_token"], facts["token_model"])


def _fallback_token(facts: dict[str, Any]) -> str:
    with (
        patch.object(
            ac,
            "base_url_host_matches",
            lambda _base, _host: facts["native_azure_host"],
        ),
        patch.object(ac, "resolve_anthropic_token", lambda model=None: facts["native_resolved_token"]),
    ):
        return ac.native_anthropic_fallback_token(facts["native_base_url"], model=None)


def _resolve_cc_token(facts: dict[str, Any]) -> str | None:
    # Always pass a truthy dict so the real helper never falls back to its
    # filesystem/keychain reader -- `creds or read_claude_code_credentials()`.
    creds = {"accessToken": facts["cc_access_token"] or "PLACEHOLDER-ACCESS"}
    with (
        patch.object(ac, "read_claude_code_credentials", lambda: None),
        patch.object(ac, "claude_code_credentials_path", lambda: "PLACEHOLDER-PATH"),
        patch.object(ac, "is_rotation_consumed_uncommitted", lambda _s, source_path=None: facts["cc_spent"]),
        patch.object(ac, "is_claude_code_token_valid", lambda _c: facts["kc_valid"]),
        patch.object(ac, "_refresh_oauth_token", lambda _c: facts["cc_refreshed"]),
    ):
        return ac._resolve_claude_code_token_from_credentials(creds)


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Recompute every output through the REAL helpers with injected inputs."""
    argv, stdin_line = ac._keychain_mirror_command(facts["mirror_account"], facts["mirror_payload"])
    return {
        "keychain_attr": _decode_value(facts),
        "mirror_argv": argv,
        "mirror_stdin": stdin_line,
        "keychain_merge": ac._merge_keychain_credential_payload(
            facts["keychain_existing"], facts["access_token"], facts["refresh_token"], facts["expires_at_ms"]
        ),
        "token_state": _token_state(facts),
        "oauth_error": _oauth_error(facts),
        "selected_credential": _select_credential(facts),
        "creds_file_merge": _creds_file_merge(facts),
        "preferred_token": _prefer_token(facts),
        "available_token": _available_token(facts),
        "fallback_token": _fallback_token(facts),
        "resolved_cc_token": _resolve_cc_token(facts),
    }


def build_cases() -> list[dict[str, Any]]:
    return [{**case, "expected": _expected(case["facts"])} for case in CASES]


def _verify_python_contract() -> None:
    """Pin the real helpers' semantics (a source change must fail the guard)."""
    assert ac._decode_keychain_attr(re.fullmatch(ac._KEYCHAIN_ATTR, '"abc"')) == "abc"
    assert ac._is_oauth_token("sk-ant-oat01-x") is True
    assert ac._is_oauth_token("sk-ant-api03-x") is False
    assert ac._OAUTH_CLIENT_ID == "9d1c250a-e61b-44d9-88ed-5944d1962f5e"
    argv, line = ac._keychain_mirror_command("a", {"k": "v"})
    assert argv == ["security", "-i"] and line.endswith("\n") and " -X " in line
    err = ac._oauth_http_error(
        SimpleNamespace(code=400, read=lambda: b'{"error":"invalid_grant"}'), what="refresh"
    )
    assert err.relogin_required is True
    assert ac.is_terminal_anthropic_refresh_error(err) is True


def main() -> None:
    _verify_python_contract()
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
