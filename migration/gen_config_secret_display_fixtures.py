"""Record deterministic F1 config-secret-display PURE-helper cases from pinned Python.

Source of truth (every expected value comes from a real call into pinned Python):

* ``hermes_cli/config_secret_display.py::_maskable_secret_text`` — which scalar
  values have display text worth masking.
* ``hermes_cli/config_secret_display.py::redact_config_value`` — the composed
  structural masking walk over a dict/list value.
* ``agent/redact.py::mask_secret`` — head/tail masking, short-value placeholder
  and display-control stripping (imported by ``redact_config_value``).
* ``hermes_cli/config.py::_is_secret_config_key`` / ``_is_env_config_key`` /
  ``_ENV_PLACEHOLDER_RE`` — the key/text decisions the walk reads.

``DisplayFacts`` / ``DisplayVerdict`` are Rust-side composition types (no Python
counterpart); their case expectation is the real ``redact_config_value`` output
for the same injected ``value``/``depth``.

Deliberately out of scope: ``config get``'s ``_redact_enabled`` / ``raw`` gates,
``redact_key`` (colour-aware) and every file/env/clock/network read. Fixture
values are obvious placeholders, never credentials.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config as cfg
import hermes_cli.config_secret_display as csd
from agent.redact import mask_secret

OUT = Path(__file__).resolve().parent / "fixtures" / "config_secret_display.json"

LONG = "cfut_SUPERSECRETTOKEN1234567890abcdef"
PLACEHOLDER = "${HERMES_MODEL_API_KEY}"


def case(kind: str, expected, **fields) -> dict:
    return {"kind": kind, **fields, "expected": expected}


def main() -> None:
    cases: list[dict] = []

    for value in (LONG, 48213977261, 4821.3977, True):
        cases.append(case("maskable_secret_text", csd._maskable_secret_text(value), value=value))

    for text in (LONG, "ab\ncd0123456789zzzz", "abcd0123456789zz\x85q", "1234", "\n\x85\u200b"):
        cases.append(case("mask_secret", mask_secret(text), text=text))

    for key in (
        "api_key",
        "token_count",
        "mcp_servers.s.headers.X-API-Key",
        "TERMINAL_SSH_HOST",
        "FAL_KEY",
        "auth",
    ):
        cases.append(case("is_secret_config_key", cfg._is_secret_config_key(key), key=key))

    key = "OPENAI_API_KEY"
    cases.append(case("is_env_config_key", cfg._is_env_config_key(key), key=key))

    for text in (PLACEHOLDER, "${BAD-NAME}", "${}"):
        cases.append(
            case("is_env_placeholder", bool(cfg._ENV_PLACEHOLDER_RE.match(text)), text=text)
        )

    for value, depth in (
        ({"default": "@cf/foo", "provider": "custom", "api_key": LONG}, 0),
        (
            {"env": {"DB_PASSWORD": 48213977261, "DB_SECRET": 4821.3977,
                     "USE_TOKEN": True, "PORT": 5432}},
            0,
        ),
        ({"custom_providers": [{"name": "p", "api_key": "sk-deadbeefdeadbeefdeadbeef"}]}, 0),
        ({"api_key": LONG}, 21),
    ):
        cases.append(
            case("redact_config_value", csd.redact_config_value(value, depth), value=value, depth=depth)
        )

    facts = {
        "value": {"api_key": PLACEHOLDER, "env": {"DB_PASSWORD": "placeholder-token-abcdefgh"}},
        "depth": 0,
    }
    cases.append(
        case(
            "display_verdict",
            {"redacted": csd.redact_config_value(facts["value"], facts["depth"])},
            facts=facts,
        )
    )

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
