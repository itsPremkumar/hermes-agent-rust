"""Record deterministic F1 config-env-routing PURE-helper cases from pinned Python.

Source of truth (every recorded value comes from a real call, with the impure inputs
injected as fakes — no filesystem, process env, clock, network or real secrets):

* ``hermes_cli/config_env_routing.py::is_registered_env_name`` — membership in
  ``OPTIONAL_ENV_VARS`` / ``_EXTRA_ENV_KEYS`` plus a ``setup_hidden_env`` suffix match.
  The three data sources are patched with the case's injected sets/suffixes.
* ``hermes_cli/config_env_routing.py::is_env_setting_key`` — the bare-name → ``.env``
  routing rule: no ``.``, then either the case-sensitive ``^[A-Z][A-Z0-9_]*$`` shape
  (``_ENV_SHAPE_RE``) or a registered name typed in any case.
* ``hermes_cli/config_env_routing.py::_drop_config_yaml_copies`` — the pure decision
  inside that impure writer: which of ``{key, key.upper()}`` top-level ``config.yaml``
  copies are stale. Its three I/O seams (``get_config_path``,
  ``require_readable_config_before_write``, ``_write_user_config``) are patched with
  in-memory fakes; no file is read or written.

The impure wrappers ``save_env_setting`` / ``remove_env_setting`` / ``read_env_setting``
are deliberately out of scope. The verdict records only their shared pure decisions:
the canonical env name (``key.upper()``) they all pass to the env seams and the
stale-copy decision that removes the competing ``config.yaml`` values.
"""

from __future__ import annotations

import json
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config as hc
import hermes_cli.config_env_routing as ce
import hermes_cli.setup_hidden_env as she

OUT = Path(__file__).resolve().parent / "fixtures" / "env_routing.json"

# Real pinned-Python constant (suffix match, so unenumerated platform adapters count).
REAL_SUFFIXES = tuple(she.SETUP_HIDDEN_ENV_SUFFIXES)


def facts(
    optional: tuple[str, ...] = (),
    extra: tuple[str, ...] = (),
    suffixes: tuple[str, ...] = REAL_SUFFIXES,
    config_keys: tuple[str, ...] = (),
) -> dict:
    return {
        "optional_env_names": list(optional),
        "extra_env_names": list(extra),
        "setup_hidden_suffixes": list(suffixes),
        "config_yaml_keys": list(config_keys),
    }


# Injected registry profiles. Names only — never values, never real secrets.
CORE = facts(
    optional=("TELEGRAM_GROUP_ALLOWED_USERS", "HERMES_TIMEZONE", "OPENAI_API_KEY"),
    extra=("DISCORD_HOME_CHANNEL", "FEISHU_HOME_CHANNEL", "OPENAI_BASE_URL"),
)
EMPTY = facts(suffixes=())


@contextmanager
def injected_facts(fact: dict):
    """Replace the three registries the real helpers import at call time."""
    optional = {name: {"description": "injected"} for name in fact["optional_env_names"]}
    extra = frozenset(fact["extra_env_names"])
    suffixes = tuple(fact["setup_hidden_suffixes"])
    with (
        patch.object(hc, "OPTIONAL_ENV_VARS", optional),
        patch.object(hc, "_EXTRA_ENV_KEYS", extra),
        patch.object(she, "is_setup_hidden_env", lambda name: name.endswith(suffixes)),
    ):
        yield


@contextmanager
def injected_config_yaml(config_keys: tuple[str, ...] | list[str]):
    """Run the real ``_drop_config_yaml_copies`` decision against an in-memory mapping."""
    original = {name: "injected-placeholder" for name in config_keys}
    written: dict[str, str] = {}

    def fake_require(path):
        return dict(original)

    def fake_write(path, config):
        written.clear()
        written.update(config)

    with (
        patch.object(hc, "get_config_path", lambda: "INJECTED-CONFIG-PATH"),
        patch.object(hc, "require_readable_config_before_write", fake_require),
        patch.object(hc, "_write_user_config", fake_write),
    ):
        yield written


def case(kind: str, key: str, fact: dict, expected, **extra) -> dict:
    return {"kind": kind, "key": key, **fact, **extra, "expected": expected}


def registered_case(key: str, fact: dict) -> dict:
    name = key.upper()
    with injected_facts(fact):
        expected = ce.is_registered_env_name(name)
    return case("is_registered_env_name", key, fact, expected, name=name)


def setting_key_case(key: str, fact: dict) -> dict:
    with injected_facts(fact):
        expected = ce.is_env_setting_key(key)
    return case("is_env_setting_key", key, fact, expected)


def verdict_case(key: str, fact: dict) -> dict:
    with injected_facts(fact), injected_config_yaml(fact["config_yaml_keys"]) as written:
        registered = ce.is_registered_env_name(key.upper())
        matches_shape = bool(ce._ENV_SHAPE_RE.match(key))
        routed = ce.is_env_setting_key(key)
        would_drop = ce._drop_config_yaml_copies(key)
        # The fake writer is called only when the real helper finds stale copies.
        # Its post-write mapping is the source of truth for which names were removed:
        # for an already-uppercase key, {key, key.upper()} has ONE member, so a
        # lowercase copy in config.yaml is deliberately left alone.
        stale = sorted(set(fact["config_yaml_keys"]) - set(written)) if would_drop else []
    expected = {
        "registered": registered,
        "matches_env_shape": matches_shape,
        "is_env_setting_key": routed,
        "env_name": key.upper(),
        "stale_config_copies": stale,
        "would_drop_config_copy": would_drop,
    }
    return case("env_routing_verdict", key, fact, expected)


def main() -> None:
    cases: list[dict] = []

    # is_registered_env_name — both registries, suffix fallback, case sensitivity.
    cases.append(registered_case("TELEGRAM_GROUP_ALLOWED_USERS", CORE))
    cases.append(registered_case("DISCORD_HOME_CHANNEL", CORE))
    cases.append(registered_case("IRC_HOME_CHANNEL", CORE))
    cases.append(registered_case("FEISHU_HOME_CHANNEL_NAME", CORE))
    cases.append(registered_case("discord_home_channel", CORE))
    cases.append(registered_case("HERMES_TIMEZONE", EMPTY))
    cases.append(registered_case("X", facts()))

    # is_env_setting_key — the routing rule itself, including the Python `$`-before-
    # trailing-newline quirk of _ENV_SHAPE_RE.match("FOO\n").
    cases.append(setting_key_case("FEISHU_HOME_CHANNEL", EMPTY))
    cases.append(setting_key_case("feishu_home_channel", CORE))
    cases.append(setting_key_case("irc_home_channel", CORE))
    cases.append(setting_key_case("telegram_group_allowed_users", CORE))
    cases.append(setting_key_case("my_flag", EMPTY))
    cases.append(setting_key_case("gateway.timeout", CORE))
    cases.append(setting_key_case("A.B", EMPTY))
    cases.append(setting_key_case("1FOO", CORE))
    cases.append(setting_key_case("FOO\n", EMPTY))

    # env_routing_verdict — composed decision plus the stale-copy lifecycle slice.
    cases.append(verdict_case("DISCORD_HOME_CHANNEL", facts(config_keys=(
        "DISCORD_HOME_CHANNEL", "discord_home_channel", "unrelated_key",
    ))))
    cases.append(verdict_case("feishu_home_channel", facts(config_keys=(
        "feishu_home_channel",
    ))))
    cases.append(verdict_case("FEISHU_HOME_CHANNEL", facts(config_keys=(
        "FEISHU_HOME_CHANNEL",
    ))))
    cases.append(verdict_case("TELEGRAM_GROUP_ALLOWED_USERS", CORE))
    cases.append(verdict_case("TELEGRAM_GROUP_ALLOWED_USERS", facts(config_keys=(
        "telegram_group_allowed_users",
    ))))
    cases.append(verdict_case("irc_home_channel", facts(config_keys=(
        "IRC_HOME_CHANNEL",
    ))))
    cases.append(verdict_case("OPENAI_API_KEY", facts(config_keys=(
        "OPENAI_API_KEY", "openai_api_key",
    ))))
    cases.append(verdict_case("irc_home_channel", CORE))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
