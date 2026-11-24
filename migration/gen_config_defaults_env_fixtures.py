"""Record deterministic F1 config-defaults-env PURE-helper cases from pinned Python.

Source of truth (every call below is side-effect-free with all facts injected):

* ``hermes_cli/config_defaults_env.py::_env`` — the base ``description``/``prompt``
  entry with an arbitrary ``**keys`` overlay.
* ``hermes_cli/config_defaults_env.py::_category`` — the ``make(...)`` closure,
  whose ``_OMIT`` defaults and ``password``/``advanced`` factory defaults decide
  which optional keys are written. The five pre-built factories (``_prov``,
  ``_tool``, ``_msg``, ``_skill``, ``_setting``) are called directly.
* ``hermes_cli/config_defaults_env.py::_base_url`` — the provider ``*_BASE_URL``
  override entry (``url=None``, ``password=False``, via ``_prov``).

The factory defaults are read from the real closures at generation time
(``__closure__`` / ``__kwdefaults__``) rather than restated, so a drift in the
module changes the fixture. No filesystem, environment, clock, network, real
secrets or user state: all values are clearly fake ``TESTCFG_*`` placeholders.
``OptionalEnvVars`` is not recorded — its lazy fill uses a lock, thread-local
state and a config-reading callback, so it is not a pure helper.
"""

from __future__ import annotations

import json
from pathlib import Path

from hermes_cli import config_defaults_env as cde

OUT = Path(__file__).resolve().parent / "fixtures" / "config_defaults_env.json"

# The five pre-built factories defined in the pinned module.
FACTORIES = {
    "_prov": cde._prov,
    "_tool": cde._tool,
    "_msg": cde._msg,
    "_skill": cde._skill,
    "_setting": cde._setting,
}


def factory_spec(make):
    """Read ``category``/``password``/``advanced`` from the real factory closure."""
    category = make.__closure__[0].cell_contents
    defaults = make.__kwdefaults__ or {}
    return category, defaults["password"], defaults["advanced"]


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def env_case(tag, description, prompt, **keys):
    return case(
        "env_entry", tag=tag, description=description, prompt=prompt,
        extra_keys=keys, expected=cde._env(description, prompt, **keys),
    )


def category_case(tag, factory_name, description, prompt, args=(), **kwargs):
    make = FACTORIES[factory_name]
    category, password, advanced = factory_spec(make)
    supplied = {}
    if args:
        # `make` has one optional positional argument: url.
        supplied["url"] = args[0]
    supplied.update(kwargs)
    return case(
        "category_entry", tag=tag,
        description=description, prompt=prompt,
        category=category, category_password=password, category_advanced=advanced,
        make_args=supplied,
        expected=make(description, prompt, *args, **kwargs),
    )


def base_case(tag, name, prompt_name=None):
    return case(
        "base_url_entry", tag=tag,
        base_url_name=name, base_url_prompt_name=prompt_name,
        expected=cde._base_url(name, prompt_name),
    )


def verdict_case(tag, description, prompt, extra_keys, factory_name,
                 make_args, base_name, base_prompt):
    make = FACTORIES[factory_name]
    category, password, advanced = factory_spec(make)
    facts = {
        "description": description, "prompt": prompt,
        "extra_keys": extra_keys,
        "category": category, "category_password": password,
        "category_advanced": advanced,
        "make_args": make_args,
        "base_url_name": base_name, "base_url_prompt_name": base_prompt,
    }
    return case(
        "env_defaults_verdict", tag=tag,
        **facts,
        expected={
            "env_entry": cde._env(description, prompt, **extra_keys),
            "category_entry": make(description, prompt, **make_args),
            "base_url_entry": cde._base_url(base_name, base_prompt),
        },
    )


# (tag, description, prompt, **keys), each a real `_env` call.
ENV_CASES = [
    ("env_baseline", "TESTCFG service description", "TESTCFG service token", {}),
    ("env_provider_keys", "TESTCFG provider key", "Provider key prompt",
     {"password": True, "category": "provider", "advanced": True}),
    ("env_url_tools_help", "TESTCFG vision key", "Vision key prompt",
     {"url": "https://example.invalid/keys", "tools": ["vision_analyze"],
      "help": "https://example.invalid/help"}),
    ("env_falsy_overrides", "TESTCFG falsy key", "Falsy prompt",
     {"password": False, "advanced": False, "url": "", "tools": [], "extra": None}),
    ("env_nested_values", "TESTCFG nested key", "Nested prompt",
     {"extra_body": {"max_tokens": 64}, "flags": [True, False], "nothing": None}),
]

# (tag, factory, description, prompt, positional url args, make kwargs).
CATEGORY_CASES = [
    ("prov_baseline", "_prov", "TESTCFG provider key", "Provider key", (), {}),
    ("prov_with_url", "_prov", "TESTCFG google key", "Google key",
     ("https://aistudio.example.invalid/app/apikey",), {}),
    ("prov_url_none_password_false", "_prov", "TESTCFG vertex path", "Vertex path",
     (None,), {"password": False}),
    ("prov_password_none_omits", "_prov", "TESTCFG omitted pwd", "Omitted pwd",
     (None,), {"password": None}),
    ("prov_advanced_false", "_prov", "TESTCFG plain provider", "Plain provider",
     (), {"advanced": False}),
    ("prov_help_tools", "_prov", "TESTCFG keyed tools", "Keyed tools", (),
     {"help": "https://help.example.invalid", "tools": ["vision_analyze"]}),
    ("tool_baseline", "_tool", "TESTCFG tool key", "Tool key", (),
     {"tools": ["web_search", "web_extract"]}),
    ("tool_password_false_advanced_true", "_tool", "TESTCFG tool url", "Tool url",
     (None,), {"password": False, "advanced": True}),
    ("msg_baseline", "_msg", "TESTCFG messaging token", "Messaging token", (), {}),
    ("msg_password_true_override", "_msg", "TESTCFG messaging key", "Messaging key",
     ("https://msg.example.invalid",), {"password": True}),
    ("skill_baseline", "_skill", "TESTCFG skill token", "Skill token", (), {}),
    ("setting_url_none", "_setting", "TESTCFG setting", "Setting", (None,), {}),
]

# (tag, name, prompt_name) — a real `_base_url` call.
BASE_CASES = [
    ("base_nous", "Nous Portal", None),
    ("base_google", "Google AI Studio", "Gemini"),
    ("base_kimi", "Kimi / Moonshot", "Kimi"),
    ("base_empty_prompt_name", "Provider", ""),
]


def main() -> None:
    cases: list[dict] = []

    for tag, description, prompt, keys in ENV_CASES:
        cases.append(env_case(tag, description, prompt, **keys))

    for tag, factory, description, prompt, args, kwargs in CATEGORY_CASES:
        cases.append(category_case(tag, factory, description, prompt, args, **kwargs))

    for tag, name, prompt_name in BASE_CASES:
        cases.append(base_case(tag, name, prompt_name))

    cases.extend([
        verdict_case(
            "verdict_provider", "TESTCFG key", "Key prompt",
            {"password": True, "category": "provider"}, "_prov",
            {"url": "https://example.invalid/v1"}, "Nous Portal", "Nous",
        ),
        verdict_case(
            "verdict_tool", "TESTCFG tool", "Tool prompt",
            {"tools": ["web_search"], "category": "tool"}, "_tool",
            {"password": None, "advanced": True}, "Kimi / Moonshot", "Kimi",
        ),
        verdict_case(
            "verdict_setting", "TESTCFG setting", "Setting prompt",
            {"password": False}, "_setting",
            {"help": "https://help.example.invalid"}, "Provider", None,
        ),
    ])

    factories = {}
    for name, make in FACTORIES.items():
        category, password, advanced = factory_spec(make)
        factories[name] = {
            "category": category, "password": password, "advanced": advanced,
        }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps({"factories": factories, "cases": cases}, indent=2) + "\n",
        encoding="utf-8",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
