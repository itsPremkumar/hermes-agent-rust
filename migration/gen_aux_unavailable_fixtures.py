"""Record deterministic auxiliary-unavailability verdicts from pinned Python.

The Rust port (`rust/hermes_backend/src/aux_unavailable.rs`) is a pure decision core over
injected facts: no clock, env, filesystem, network, DB, threads, LLM or sends. Every expected
value below is computed by a REAL helper from ``agent/auxiliary_unavailable.py`` and its
immediate pure dependencies:

* ``auxiliary_unavailable._sentence`` — sentence-terminate a message.
* ``auxiliary_unavailable.pool_cooldown_message`` — all live credentials benched on 429/quota.
* ``auxiliary_unavailable.pool_billing_message`` — all live credentials billing-exhausted (402).
* ``auxiliary_unavailable.missing_provider_credentials_message`` — registry-backed remedy.
* ``auxiliary_unavailable._nous_credential_present`` — warning-vs-debug decision.
* ``auxiliary_unavailable.record_nous_credential_failure`` — its PURE message-building core
  (quarantine preference, ``format_auth_error``, code annotation, detail prefix). The module's
  global "last detail" and warn-once logging are side effects and are NOT ported.
* ``agent.credential_pool._exhausted_until`` — per-entry cooldown instant, injected into Rust.

Injected (never read by Rust): ``time.time`` is pinned; ``safe_strftime`` is replaced by a fixed
UTC formatter (no host timezone); credential rows, provider registry, llama.cpp aliases, Nous
auth state and the terminal quarantine marker are all pinned fakes. The recovered agent_init
chain (``agent_init._routed_client_kwargs`` lines 837-849) is recorded as ``resolve``:
billing message -> cooldown message -> missing-credentials message.

Run with the pinned test python:
  <test python> migration/gen_aux_unavailable_fixtures.py
"""

from __future__ import annotations

import json
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import auxiliary_unavailable as au  # noqa: E402
from agent.credential_pool import (  # noqa: E402
    FAILURE_REASON_BILLING,
    STATUS_DEAD,
    STATUS_EXHAUSTED,
    STATUS_OK,
    PooledCredential,
    _exhausted_until,
)
from hermes_cli.auth import format_auth_error  # noqa: E402
from hermes_cli.auth_constants import AuthError  # noqa: E402

import hermes_cli.auth as auth_mod  # noqa: E402
import hermes_cli.auth_nous as auth_nous_mod  # noqa: E402
import hermes_cli.local_runtime.endpoint as endpoint_mod  # noqa: E402
import hermes_constants as hc  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_unavailable.json"

# Pinned instant: whole seconds, no wall clock, no host timezone.
NOW = 1_790_000_000

class _CodedPlainError(RuntimeError):
    """A coded non-AuthError: ``_quarantined_nous_error`` leaves it untouched, so the blank
    message really falls back to ``type(exc).__name__`` in ``record_nous_credential_failure``."""

    def __init__(self, message: str, code: str) -> None:
        super().__init__(message)
        self.code = code


LLAMACPP = {"llamacpp", "llama.cpp", "llama-cpp"}
REGISTRY = {
    "alibaba": SimpleNamespace(api_key_env_vars=("DASHSCOPE_API_KEY",), auth_type="api_key"),
    "minimax-oauth": SimpleNamespace(api_key_env_vars=(), auth_type="oauth"),
    "openrouter": SimpleNamespace(api_key_env_vars=("OPENROUTER_API_KEY",), auth_type="api_key"),
}


def _entry(
    status: str | None = STATUS_EXHAUSTED,
    *,
    code: int | None = None,
    reason: str | None = None,
    message: str | None = None,
    reset_at: float | None = None,
    status_at: float | None = None,
) -> SimpleNamespace:
    """The exact attribute surface ``pool_*_message`` / ``_exhausted_until`` read."""
    return SimpleNamespace(
        last_status=status,
        last_error_code=code,
        failure_reason=reason,
        last_error_message=message,
        last_error_reset_at=reset_at,
        last_status_at=status_at,
    )


def _row(entry: SimpleNamespace, provider: str = "openrouter") -> dict:
    """A persisted auth.json row; ``PooledCredential.from_dict`` rehydrates it in the real helper."""
    return {
        "provider": provider,
        "id": "e1",
        "label": "e1",
        "auth_type": "api_key",
        "priority": 0,
        "source": "manual",
        "access_token": "sk-test-0000000000",
        "last_status": entry.last_status,
        "last_error_code": entry.last_error_code,
        "last_error_message": entry.last_error_message,
        "last_error_reset_at": entry.last_error_reset_at,
        "last_status_at": entry.last_status_at,
        "failure_reason": entry.failure_reason,
    }


def _utc_strftime(value: datetime, _fmt: str) -> str:
    """Deterministic stand-in for ``safe_strftime``: fixed UTC, never the host timezone."""
    return value.astimezone(timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def _exhausted(entry: SimpleNamespace, sole: bool) -> int | None:
    value = _exhausted_until(entry, sole_credential=sole)
    return int(value) if value is not None else None


def _facts(
    *,
    provider: str = "openrouter",
    entries: tuple[SimpleNamespace, ...] = (),
    model: str | None = None,
    nous_formatted: str = "",
    nous_code: str | None = None,
    nous_type: str = "AuthError",
    nous_state: dict | None = None,
) -> tuple[dict, dict]:
    """Build injected facts and the matching pinned-exception bundle for one case."""
    rows = [_row(e, provider) for e in entries]
    live = sum(1 for e in entries if e.last_status != STATUS_DEAD)
    fact_entries = [
        {
            "last_status": e.last_status,
            "last_error_code": e.last_error_code,
            "failure_reason": e.failure_reason,
            "last_error_message": e.last_error_message,
            "exhausted_until": _exhausted(e, sole=live == 1),
        }
        for e in entries
    ]
    # The cooldown message's reset instant is computed by the REAL helper (min of live resets),
    # then formatted deterministically. Rust receives the resulting string as an injected fact.
    resets = [
        until
        for e in rows
        for until in (
            _exhausted_until(
                PooledCredential.from_dict(provider, e), sole_credential=live == 1
            ),
        )
        if until is not None and until > NOW
    ]
    reset_when = _utc_strftime(datetime.fromtimestamp(min(resets), tz=timezone.utc), "") if resets else ""
    facts = {
        "provider_id": provider,
        "now_seconds": NOW,
        "entries": fact_entries,
        "reset_when": reset_when,
        "model": model,
        "registry": {
            "provider_known": provider in REGISTRY,
            "api_key_env_vars": list(REGISTRY[provider].api_key_env_vars) if provider in REGISTRY else [],
            "auth_type": REGISTRY[provider].auth_type if provider in REGISTRY else None,
        },
        "llamacpp_alias": provider in LLAMACPP,
        "nous": {
            "formatted_message": nous_formatted,
            "error_code": nous_code,
            "type_name": nous_type,
            "auth_state_present": bool(nous_state),
        },
    }
    return facts, {"rows": rows, "pool": SimpleNamespace(entries=lambda: list(entries)),
                   "nous_state": nous_state or {}}


def _record(
    name: str,
    *,
    provider: str = "openrouter",
    entries: tuple[SimpleNamespace, ...] = (),
    model: str | None = None,
    nous_exc: BaseException | None = None,
    quarantine: dict | None = None,
    nous_state: dict | None = None,
) -> dict:
    """Call every real helper under pinned facts; return facts + all observable outputs."""
    # Pure, fs-free construction of the injected pool. Every call into the pinned helpers below
    # happens INSIDE the patches: ``_quarantined_nous_error`` reads the real auth store otherwise.
    rows = [_row(e, provider) for e in entries]
    pool = SimpleNamespace(entries=lambda: list(entries))

    with (
        tempfile.TemporaryDirectory() as home,
        patch.dict("os.environ", {"HERMES_HOME": home}),
        patch.object(au, "time", SimpleNamespace(time=lambda: float(NOW))),
        patch.object(au, "safe_strftime", _utc_strftime),
        patch.object(auth_mod, "read_credential_pool", lambda pid: rows),
        patch.object(auth_mod, "PROVIDER_REGISTRY", REGISTRY),
        patch.object(endpoint_mod, "LLAMACPP_ALIASES", frozenset(LLAMACPP)),
        patch.object(auth_nous_mod, "_terminal_quarantine_marker", lambda state: quarantine),
        patch.object(auth_mod, "get_provider_auth_state", lambda pid: (nous_state or {}) if pid == "nous" else {}),
        patch.object(hc, "profile_cli_selector", lambda: ""),
    ):
        # Warn-once global state is a side effect; reset it so cases are independent.
        au.clear_nous_credential_failure()
        au._warned_nous_details = set()

        exc = nous_exc or AuthError("Hermes is not logged into Nous Portal.", provider="nous")
        quarantined = au._quarantined_nous_error(exc)
        nous_formatted = (
            format_auth_error(quarantined) if isinstance(quarantined, Exception) else str(quarantined)
        )
        facts, _ = _facts(
            provider=provider,
            entries=entries,
            model=model,
            nous_formatted=nous_formatted,
            nous_code=getattr(quarantined, "code", None),
            nous_type=type(quarantined).__name__,
            nous_state=nous_state,
        )

        cooldown = au.pool_cooldown_message(provider)
        billing = au.pool_billing_message(provider, model=model, pool=pool)
        missing = au.missing_provider_credentials_message(provider)
        present = au._nous_credential_present(quarantined)
        detail = au.record_nous_credential_failure(exc)

    if billing is not None:
        verdict, resolve_message = "billing", billing
    elif cooldown is not None:
        verdict, resolve_message = "cooldown", cooldown
    else:
        verdict, resolve_message = "missing_credentials", missing

    return {
        "kind": "helpers",
        "name": name,
        "facts": facts,
        "expected": {
            "cooldown": cooldown,
            "billing": billing,
            "missing": missing,
            "nous_present": present,
            "nous_detail": detail,
            "nous_level": "warning" if present else "debug",
            "resolve": {"verdict": verdict, "message": resolve_message},
        },
    }


def _sentence_case(name: str, text: str) -> dict:
    return {
        "kind": "sentence",
        "name": name,
        "facts": {"text": text},
        "expected": {"sentence": au._sentence(text)},
    }


def build_cases() -> list[dict]:
    cases: list[dict] = [
        _sentence_case("sentence_strips_and_terminates", "  Invalid refresh token.  "),
        _sentence_case("sentence_already_period_is_not_doubled", "No access token found..."),
        _record(
            "cooldown_single_credential",
            entries=(_entry(reset_at=NOW + 3600, code=429),),
        ),
        _record(
            "cooldown_two_credentials_picks_earliest_reset",
            entries=(
                _entry(reset_at=NOW + 7200, code=429),
                _entry(reset_at=NOW + 3600, code=429),
            ),
        ),
        _record("cooldown_empty_pool", entries=()),
        _record("cooldown_dead_credential_is_not_live", entries=(_entry(status=STATUS_DEAD),)),
        _record(
            "cooldown_one_usable_credential_defers",
            entries=(
                _entry(reset_at=NOW + 3600, code=429),
                _entry(status=STATUS_OK),
            ),
        ),
        _record(
            "billing_single_402",
            entries=(_entry(reset_at=NOW + 3600, code=402, message="out of credits"),),
            model="z-ai/glm-5.3",
        ),
        _record(
            "billing_failure_reason_without_code",
            entries=(_entry(reset_at=NOW + 3600, reason=FAILURE_REASON_BILLING, message="spend cap"),),
        ),
        _record("billing_healthy_pool_defers", entries=(_entry(status=STATUS_OK),)),
        _record(
            "billing_plain_429_defers_to_cooldown",
            entries=(_entry(reset_at=NOW + 3600, code=429, message="rate limited"),),
        ),
        _record("missing_llamacpp_alias", provider="llamacpp"),
        _record("missing_registry_env_var", provider="alibaba"),
        _record("missing_oauth_sign_in", provider="minimax-oauth"),
        _record("missing_unknown_provider_invents_env_var", provider="unknown-provider"),
        _record(
            "nous_present_coded_error",
            nous_exc=AuthError("Invalid refresh token", provider="nous", code="invalid_grant", relogin_required=True),
            nous_state={},
        ),
        _record(
            "nous_present_uncoded_no_state",
            nous_exc=AuthError("Hermes is not logged into Nous Portal.", provider="nous", relogin_required=True),
            nous_state={},
        ),
        _record(
            "nous_present_uncoded_with_state",
            nous_exc=AuthError("Hermes is not logged into Nous Portal.", provider="nous", relogin_required=True),
            nous_state={"access_token": "stored"},
        ),
        _record(
            "nous_detail_quarantined_marker_preferred",
            nous_exc=AuthError("No access token found", provider="nous"),
            quarantine={"message": "Dead refresh token", "code": "invalid_grant"},
            nous_state={"access_token": "stored"},
        ),
        _record(
            "nous_detail_blank_message_uses_type_name",
            nous_exc=_CodedPlainError("   ", "weird"),
            nous_state={},
        ),
        _record(
            "nous_detail_never_logged_in_is_debug",
            nous_exc=AuthError("Hermes is not logged into Nous Portal.", provider="nous", relogin_required=True),
            nous_state={},
        ),
        _record(
            "resolve_billing_wins_over_cooldown",
            entries=(
                _entry(reset_at=NOW + 3600, code=402, message="no credits"),
                _entry(reset_at=NOW + 3600, code=429, message="rate limited"),
            ),
            model="gpt-test",
        ),
    ]
    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 22, len(cases)
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {"sentence": 2, "helpers": 20}, counts
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
