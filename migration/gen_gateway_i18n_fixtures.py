"""Record the pure LOCALIZATION / MESSAGE-COPY decision core from pinned real Python.

This generator is **stdlib-only** and reads the real sources with :mod:`ast` (TS
and YAML are pinned by exact text assertions). Every constant the mirror uses is
*extracted from the live source* — nothing is retyped — and an assert block pins
the literals/branches the Rust core ports. A drift in ``agent/i18n.py``,
``agent/i18n_layers.py``, ``agent/i18n_languages.py``, ``apps/shared/src/i18n.ts``,
``tui_gateway/contracts/i18n.py``, ``storage_user_copy.py``, the locale key
manifests or the AGENTS.md sync rules fails generation loudly rather than
silently re-recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free re-implementation of the Rust decision core. No project module
is imported: no env, config, filesystem, clock or network read. All messages and
diagnostics in the fixture are opaque placeholders and no verdict ever carries a
raw value onto the user-facing channel.

Pinned real facts:

* ``agent/i18n.py`` — supported tuple, default language, natural aliases, the
  layer/fallback chain (packs > overlay > bundled > en > bare key), and
  ``str.format`` failure returning the unformatted value.
* ``agent/i18n_layers.py`` — language-id shape, normalization, surfaces, and
  last-registration-wins pack layering.
* ``agent/i18n_languages.py`` — bundled endonyms/rtl and the bundled > pack >
  bare-id precedence used by the picker.
* ``apps/shared/src/i18n.ts`` — positional-only pack templates (missing index
  renders empty), deep merge skipping undefined, RTL set and endonyms.
* ``tui_gateway/contracts/i18n.py`` — core/tui/desktop surfaces; ``i18n.catalog``
  serves only pack + overlay messages.
* ``storage_user_copy.py`` / ``gateway/platforms/api_server.py`` /
  ``gateway/AGENTS.md`` — classified cause -> stable code copy, user copy via
  ``t()`` with a placeholder, no user content at INFO+.
* ``locales/*.yaml`` and ``locales/_keys.*.json`` — one/other plural keys and
  the published, sorted key manifests (docs/locales stay in sync).

The Rust replay is ``rust/hermes_backend/src/gateway_i18n.rs`` +
``rust/hermes_backend/tests/gateway_i18n_parity.rs``; the freshness guard is
``migration/test_gateway_i18n_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_i18n_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_i18n.json"

SCHEMA = "hermes-gateway-i18n-v1"
SOURCE = [
    "agent/i18n.py::resolve_language_id / _resolve_language / t / surface_catalog",
    "agent/i18n_layers.py::normalize_language_id / is_language_id / SURFACES / pack_layer",
    "agent/i18n_languages.py::BUNDLED_LANGUAGE_INFO / describe_language",
    "apps/shared/src/i18n.ts::formatPositional / mergeTranslations / RTL_LOCALES / LOCALE_ENDONYMS",
    "tui_gateway/contracts/i18n.py::LocaleSurface / I18nCatalogResult",
    "storage_user_copy.py::_STORAGE_FAILURES / error_type_name",
    "gateway/platforms/api_server.py::_ProviderAuthResolutionError.user_text",
    "gateway/AGENTS.md::No user content in INFO+ logs",
    "agent/AGENTS.md::i18n endonyms must agree with apps/shared/src/i18n.ts",
    "locales/en.yaml / ar.yaml / _keys.tui.json / _keys.desktop.json",
]
PARTIAL = (
    "no env/fs/clock/config/network/YAML/TS/project reads; all values are opaque "
    "placeholders; env/config/layers/supported/aliases/copy tables arrive as facts; "
    "catalog loading, YAML parsing, keyring and renderers stay Python/TS-owned"
)

SURFACES = ["core", "tui", "desktop"]
DEFAULT_LANGUAGE = "en"
UNKNOWN_COPY_CODE = "storage_unavailable"
DIAGNOSTIC_MASK = "***"
DIAGNOSTIC_WITHHELD = "<withheld>"


# ---------------------------------------------------------------------------
# ast extraction + freshness asserts
# ---------------------------------------------------------------------------


def _parse(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"), filename=rel)


def _text(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _assignments(tree: ast.Module) -> dict[str, ast.AST | None]:
    out: dict[str, ast.AST | None] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = node.targets
        elif isinstance(node, ast.AnnAssign):
            targets = [node.target]
        else:
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                out[target.id] = node.value
    return out


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _classes(tree: ast.Module) -> set[str]:
    return {node.name for node in tree.body if isinstance(node, ast.ClassDef)}


def _lit(node: ast.AST | None, env: dict[str, ast.AST | None] | None = None) -> Any:
    """Evaluate a source constant, resolving local ``Name`` refs and string
    concatenation against the module's own assignment table (e.g. SURFACES uses
    CORE_SURFACE; _STORAGE_FAILURES uses _DOCTOR)."""
    if node is None:
        return None
    env = env or {}
    if isinstance(node, ast.Name):
        target = env.get(node.id)
        return None if target is None else _lit(target, env)
    if isinstance(node, ast.Tuple):
        return tuple(_lit(item, env) for item in node.elts)
    if isinstance(node, ast.List):
        return [_lit(item, env) for item in node.elts]
    if isinstance(node, ast.Dict):
        return {
            _lit(key, env): _lit(value, env)
            for key, value in zip(node.keys, node.values)
        }
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        return _lit(node.left, env) + _lit(node.right, env)
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set"}
        and node.args
    ):
        return _lit(node.args[0], env)
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "compile"
        and node.args
    ):
        return _lit(node.args[0], env)
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


_I18N_TREE = _parse("agent/i18n.py")
_LAYERS_TREE = _parse("agent/i18n_layers.py")
_LANGS_TREE = _parse("agent/i18n_languages.py")
_CONTRACT_TREE = _parse("tui_gateway/contracts/i18n.py")
_STORAGE_TREE = _parse("storage_user_copy.py")

_I18N_TEXT = _text("agent/i18n.py")
_LAYERS_TEXT = _text("agent/i18n_layers.py")
_LANGS_TEXT = _text("agent/i18n_languages.py")
_TS_TEXT = _text("apps/shared/src/i18n.ts")
_CONTRACT_TEXT = _text("tui_gateway/contracts/i18n.py")
_API_TEXT = _text("gateway/platforms/api_server.py")
_GATEWAY_AGENTS = _text("gateway/AGENTS.md")
_AGENT_AGENTS = _text("agent/AGENTS.md")
_ROOT_AGENTS = _text("AGENTS.md")
_EN_YAML = _text("locales/en.yaml")
_AR_YAML = _text("locales/ar.yaml")
_TUI_KEYS = json.loads(_text("locales/_keys.tui.json"))
_DESKTOP_KEYS = json.loads(_text("locales/_keys.desktop.json"))


def _assert_sources() -> None:
    # agent/i18n.py: language resolution, layer chain, format failure.
    i18n = _assignments(_I18N_TREE)
    assert _lit(i18n["SUPPORTED_LANGUAGES"]) == (
        "en", "zh", "zh-hant", "ja", "de", "es", "fr", "tr", "uk",
        "af", "ko", "it", "ga", "pt", "ru", "hu", "ar",
    )
    assert _lit(i18n["DEFAULT_LANGUAGE"]) == DEFAULT_LANGUAGE
    aliases = _lit(i18n["_LANGUAGE_ALIASES"])
    assert isinstance(aliases, dict) and len(aliases) >= 60
    for alias, canonical in {
        "en-us": "en", "zh-cn": "zh", "zh-tw": "zh-hant", "pt-br": "pt",
        "jp": "ja", "ar-sa": "ar", "українська": "uk",
    }.items():
        assert aliases[alias] == canonical
    assert {
        "resolve_language_id", "_normalize_lang", "_resolve_language", "get_language",
        "supported_languages", "surface_catalog", "t", "reset_language_cache",
    } <= _functions(_I18N_TREE)
    for snippet in (
        "merged = _load_bundled(lang)",
        "merged.update(i18n_layers.overlay_layer(home, lang))",
        "merged.update(i18n_layers.pack_layer(lang))",
        "if value is None and target != DEFAULT_LANGUAGE:",
        "value = key",
        "return value.format(**format_kwargs)",
        "except (KeyError, IndexError, ValueError) as exc:",
        "return _normalize_lang(env_lang, home) if env_lang else",
    ):
        assert snippet in _I18N_TEXT, snippet

    # agent/i18n_layers.py: id shape, normalization, surfaces, last-pack-wins.
    layers = _assignments(_LAYERS_TREE)
    assert _lit(layers["CORE_SURFACE"]) == SURFACES[0]
    assert tuple(_lit(layers["SURFACES"], layers)) == tuple(SURFACES)
    assert _lit(layers["_LANGUAGE_ID_RE"]) == r"^[a-z]{2,3}(-[a-z0-9]{2,8})*$"
    assert {
        "normalize_language_id", "is_language_id", "flatten", "register_pack",
        "pack_layer", "overlay_layer", "surface_catalog",
    } <= _functions(_LAYERS_TREE)
    assert 'return str(value).strip().lower().replace("_", "-")' in _LAYERS_TEXT
    assert "merged.update(entry.messages)" in _LAYERS_TEXT
    assert "elif isinstance(node, str):" in _LAYERS_TEXT

    # agent/i18n_languages.py: bundled table and precedence.
    langs = _assignments(_LANGS_TREE)
    info = _lit(langs["BUNDLED_LANGUAGE_INFO"])
    assert isinstance(info, dict) and set(info) == set(_lit(i18n["SUPPORTED_LANGUAGES"]))
    assert info["ar"][1] is True
    assert all(rtl is False for lang, (_, rtl) in info.items() if lang != "ar")
    assert {"describe_language", "language_options"} <= _functions(_LANGS_TREE)
    assert "bundled if bundled else" in _LANGS_TEXT
    assert "OVERLAY_SOURCE = \"overlay\"" in _LANGS_TEXT
    assert "BUNDLED_SOURCE = \"bundled\"" in _LANGS_TEXT

    # apps/shared/src/i18n.ts: positional substitution + RTL + endonyms.
    assert "template.replace(/\\{(\\d+)\\}/g" in _TS_TEXT
    assert "return value === undefined || value === null ? '' : String(value)" in _TS_TEXT
    assert "if (value === undefined)" in _TS_TEXT
    assert "new Set<EndonymLocale>(['ar'])" in _TS_TEXT
    assert "export const LOCALE_ENDONYMS" in _TS_TEXT
    for lang in info:
        assert (f"{lang}: '" in _TS_TEXT) or (f"'{lang}': '" in _TS_TEXT), lang

    # tui_gateway/contracts/i18n.py: surfaces + pack/overlay-only catalog.
    assert {
        "LocaleSurface", "LanguageOption", "I18nLanguagesResult",
        "I18nCatalogParams", "I18nCatalogResult",
    } <= _classes(_CONTRACT_TREE)
    for surface in SURFACES:
        assert f'{surface} = "{surface}"' in _CONTRACT_TEXT
    assert "ONLY the pack + user-overlay layer" in _CONTRACT_TEXT
    assert "with an empty layer" in _CONTRACT_TEXT

    # Gateway user-facing copy: classified cause -> stable code, t() placeholder.
    storage = _assignments(_STORAGE_TREE)
    failures = _lit(storage["_STORAGE_FAILURES"], storage)
    assert isinstance(failures, dict)
    assert {"locked", "disk_full", "corrupt", "deleted_wal", "unknown"} <= set(failures)
    assert failures["locked"][0] == "storage_locked"
    assert failures["unknown"][0] == UNKNOWN_COPY_CODE
    assert all(len(row) == 3 for row in failures.values())
    assert _lit(storage["_STORE_REFUSAL_NAME"]) == "RuntimeStoreError"
    assert "PROVIDER_AUTH_FAILED_LABEL = \"Provider authentication failed\"" in _API_TEXT
    assert "return t(\"platform.api_server.provider_error_line\", label=label, error=self)" in _API_TEXT
    assert "No user content in INFO+ logs" in _GATEWAY_AGENTS
    assert "value goes to DEBUG" in _GATEWAY_AGENTS
    assert "must agree with" in _AGENT_AGENTS and "`apps/shared/src/i18n.ts`" in _AGENT_AGENTS
    assert "i18n |" in _ROOT_AGENTS  # localization is a non-functional contract

    # Locales: plural key convention + sorted published key manifests.
    assert "_one:" in _EN_YAML and "_other:" in _EN_YAML
    assert "{count}" in _EN_YAML
    assert "أمر خطير" in _AR_YAML
    assert isinstance(_TUI_KEYS, list) and _TUI_KEYS == sorted(_TUI_KEYS)
    assert "billing.autoReload.title" in _TUI_KEYS
    assert _DESKTOP_KEYS["surface"] == "desktop"
    desktop_keys = _DESKTOP_KEYS["keys"]
    assert desktop_keys == sorted(desktop_keys) and "agents.title" in desktop_keys


_assert_sources()

_I18N = _assignments(_I18N_TREE)
_LAYERS = _assignments(_LAYERS_TREE)
_LANGS = _assignments(_LANGS_TREE)
_STORAGE = _assignments(_STORAGE_TREE)

SUPPORTED: list[str] = list(_lit(_I18N["SUPPORTED_LANGUAGES"]))
ALIASES: dict[str, str] = dict(_lit(_I18N["_LANGUAGE_ALIASES"]))
ALIASES_LIST: list[list[str]] = [[key, ALIASES[key]] for key in sorted(ALIASES)]
LANGUAGE_ID_RE = re.compile(_lit(_LAYERS["_LANGUAGE_ID_RE"]))
BUNDLED_INFO: dict[str, list[Any]] = {
    lang: [endonym, rtl] for lang, (endonym, rtl) in _lit(_LANGS["BUNDLED_LANGUAGE_INFO"]).items()
}
STORAGE_CODES: dict[str, str] = {
    cause: row[0] for cause, row in _lit(_STORAGE["_STORAGE_FAILURES"], _STORAGE).items()
}
STORAGE_CODE_LIST: list[list[str]] = [[cause, STORAGE_CODES[cause]] for cause in sorted(STORAGE_CODES)]


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def normalize_language_id(value: str) -> str:
    return str(value).strip().lower().replace("_", "-")


def is_language_id(value: str) -> bool:
    return bool(LANGUAGE_ID_RE.fullmatch(value))


def resolve_language_id(
    value: str, supported: list[str], aliases: list[list[str]]
) -> tuple[str | None, str]:
    key = normalize_language_id(value)
    if not key:
        return None, "fell_back_default"
    if key in supported:
        return key, "exact"
    alias = dict(aliases).get(key)
    if alias in supported:
        return alias, "alias"
    base = key.split("-", 1)[0]
    if base in supported:
        return base, "region_stripped"
    return None, "fell_back_default"


def validation_decision(value: str, language: dict[str, Any]) -> dict[str, Any]:
    normalized = normalize_language_id(value)
    if not normalized:
        return {"verdict": "empty", "canonical": None}
    canonical, _ = resolve_language_id(value, language["supported"], language["aliases"])
    if canonical is not None:
        verdict = "accepted"
    elif not is_language_id(normalized):
        verdict = "invalid_id"
    else:
        verdict = "unknown_locale"
    return {"verdict": verdict, "canonical": canonical}


def language_decision(language: dict[str, Any]) -> dict[str, Any]:
    if language["explicit"]:
        candidate, source = language["explicit"], "explicit"
    elif language["env"]:
        candidate, source = language["env"], "env"
    elif language["config"]:
        candidate, source = language["config"], "config"
    else:
        candidate, source = "", "default"
    normalized = normalize_language_id(candidate)
    resolved, resolution = resolve_language_id(
        candidate, language["supported"], language["aliases"]
    )
    if resolved is not None:
        return {
            "lang": resolved,
            "source": source,
            "resolution": resolution,
            "normalized": normalized,
        }
    return {
        "lang": DEFAULT_LANGUAGE,
        "source": "default",
        "resolution": "fell_back_default",
        "normalized": normalized,
    }


def substitute_core(
    template: str, named: dict[str, str], positional: list[str]
) -> tuple[str | None, bool]:
    chars = list(template)
    out: list[str] = []
    had_field = False
    i = 0
    while i < len(chars):
        if chars[i] == "{":
            if i + 1 < len(chars) and chars[i + 1] == "{":
                out.append("{")
                i += 2
                continue
            j = i + 1
            while j < len(chars) and chars[j] != "}":
                j += 1
            if j == len(chars):
                out.append("{")
                i += 1
                continue
            field = "".join(chars[i + 1 : j])
            had_field = True
            if field in named:
                value = named[field]
            elif field.isdigit():
                index = int(field)
                value = positional[index] if index < len(positional) else None
            else:
                value = None
            if value is None:
                return None, had_field
            out.append(value)
            i = j + 1
            continue
        if chars[i] == "}" and i + 1 < len(chars) and chars[i + 1] == "}":
            out.append("}")
            i += 2
            continue
        out.append(chars[i])
        i += 1
    return "".join(out), had_field


def substitute_positional(template: str, positional: list[str]) -> tuple[str, bool]:
    chars = list(template)
    out: list[str] = []
    had_field = False
    i = 0
    while i < len(chars):
        if chars[i] == "{":
            j = i + 1
            while j < len(chars) and chars[j].isdigit():
                j += 1
            if j > i + 1 and j < len(chars) and chars[j] == "}":
                had_field = True
                index = int("".join(chars[i + 1 : j]))
                out.append(positional[index] if index < len(positional) else "")
                i = j + 1
                continue
        out.append(chars[i])
        i += 1
    return "".join(out), had_field


def message_decision(message: dict[str, Any]) -> dict[str, Any]:
    key = message["key"]
    template = message["template"]
    if template is None:
        return {"key": key, "status": "key_miss", "text": key}
    if message["surface"] == "core":
        text, had_field = substitute_core(
            template, dict(message["named"]), list(message["positional"])
        )
        if text is None:
            return {"key": key, "status": "unformatted_missing", "text": template}
        return {
            "key": key,
            "status": "formatted" if had_field else "no_placeholders",
            "text": text,
        }
    text, had_field = substitute_positional(template, list(message["positional"]))
    return {
        "key": key,
        "status": "formatted" if had_field else "no_placeholders",
        "text": text,
    }


def plural_decision(plural: dict[str, Any]) -> dict[str, Any]:
    if plural["count"] == 1:
        return {"category": "one", "selected_key": plural["one_key"]}
    return {"category": "other", "selected_key": plural["other_key"]}


def format_decision(fmt: dict[str, Any]) -> dict[str, Any]:
    lang = fmt["lang"] or DEFAULT_LANGUAGE
    bundled = fmt["bundled_endonym"] or None
    pack = fmt["pack_endonym"] or None
    endonym = bundled or pack or lang
    if fmt["bundled_rtl"] is not None:
        rtl = bool(fmt["bundled_rtl"])
    elif fmt["pack_rtl"] is not None:
        rtl = bool(fmt["pack_rtl"])
    else:
        rtl = False
    if fmt["pack_present"]:
        source = "plugin"
    elif fmt["overlay_present"] and bundled is None:
        source = "overlay"
    else:
        source = "bundled"
    return {
        "lang": lang,
        "endonym": endonym,
        "rtl": rtl,
        "dir": "rtl" if rtl else "ltr",
        "source": source,
        "surfaces": [surface for surface in SURFACES if surface in fmt["surfaces"]],
    }


def copy_decision(copy: dict[str, Any], message: dict[str, Any]) -> dict[str, Any]:
    if copy["channel"] == "user_facing":
        code = dict(copy["copy_codes"]).get(copy["cause_bucket"], UNKNOWN_COPY_CODE)
        disposition = "bare_key" if message["status"] == "key_miss" else "render_user_copy"
        return {
            "channel": copy["channel"],
            "disposition": disposition,
            "emitted": message["text"],
            "emits_detail": False,
            "code": code,
        }
    code = ""
    if copy["detail_kind"] == "secret_like":
        return {
            "channel": copy["channel"],
            "disposition": "refused_secret_like",
            "emitted": DIAGNOSTIC_MASK,
            "emits_detail": False,
            "code": code,
        }
    if copy["detail_kind"] == "user_content":
        return {
            "channel": copy["channel"],
            "disposition": "refused_user_content",
            "emitted": DIAGNOSTIC_WITHHELD,
            "emits_detail": False,
            "code": code,
        }
    return {
        "channel": copy["channel"],
        "disposition": "allow_diagnostic",
        "emitted": copy["raw_detail"],
        "emits_detail": bool(copy["raw_detail"]),
        "code": code,
    }


def decide(facts: dict[str, Any]) -> dict[str, Any]:
    message = message_decision(facts["message"])
    return {
        "language": language_decision(facts["language"]),
        "validation": validation_decision(facts["validation_input"], facts["language"]),
        "message": message,
        "plural": plural_decision(facts["plural"]),
        "format": format_decision(facts["format"]),
        "copy": copy_decision(facts["copy"], message),
    }


# ---------------------------------------------------------------------------
# cases
# ---------------------------------------------------------------------------


def lang(**overrides: Any) -> dict[str, Any]:
    return {"supported": list(SUPPORTED), "aliases": ALIASES_LIST, **overrides}


def make_facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "language": {
            "explicit": "", "env": "", "config": "", "supported": [], "aliases": [],
        },
        "validation_input": "",
        "message": {
            "surface": "core", "key": "", "template": None, "named": [], "positional": [],
        },
        "plural": {"count": 0, "one_key": "", "other_key": ""},
        "format": {
            "lang": "", "bundled_endonym": None, "bundled_rtl": None,
            "pack_endonym": None, "pack_rtl": None, "overlay_present": False,
            "pack_present": False, "surfaces": [],
        },
        "copy": {
            "channel": "user_facing", "cause_bucket": "", "copy_codes": [],
            "detail_kind": "none", "raw_detail": "",
        },
    }
    for key, value in overrides.items():
        if isinstance(value, dict) and isinstance(facts.get(key), dict):
            facts[key] = {**facts[key], **value}
        else:
            facts[key] = value
    return facts


def make_case(cid: str, facts: dict[str, Any]) -> dict[str, Any]:
    return {"id": cid, "facts": facts, "expected": decide(facts)}


def user_copy(cid: str, bucket: str, message: dict[str, Any], **extra: Any) -> dict[str, Any]:
    return make_case(
        cid,
        make_facts(
            message=message,
            copy={
                "channel": "user_facing",
                "cause_bucket": bucket,
                "copy_codes": STORAGE_CODE_LIST,
                **extra,
            },
        ),
    )


def build_cases() -> list[dict[str, Any]]:
    msg = lambda key, template, **kw: dict(
        {"key": key, "template": template}, **kw  # noqa: E731
    )
    cases = [
        # locale resolution + validation (16)
        make_case("resolve_exact_en", make_facts(language=lang(explicit="en"))),
        make_case("resolve_alias_en_us", make_facts(language=lang(explicit="en-US"))),
        make_case("resolve_alias_zh_tw", make_facts(language=lang(explicit="zh_TW"))),
        make_case("resolve_region_strip_en_au", make_facts(language=lang(explicit="en-AU"))),
        make_case("resolve_pack_only_language", make_facts(language=lang(explicit="pl"))),
        make_case(
            "resolve_env_over_config",
            make_facts(language=lang(env="de", config="fr")),
        ),
        make_case("resolve_config_when_env_absent", make_facts(language=lang(config="fr"))),
        make_case(
            "resolve_invalid_explicit_falls_to_default",
            make_facts(language=lang(explicit="not a language!", env="de", config="fr")),
        ),
        make_case("resolve_unknown_env_falls_to_default", make_facts(language=lang(env="xx-XX"))),
        make_case("resolve_no_input_default", make_facts(language=lang())),
        make_case(
            "validate_accepted_alias",
            make_facts(language=lang(), validation_input="pt-BR"),
        ),
        make_case(
            "validate_unknown_locale",
            make_facts(language=lang(), validation_input="xx"),
        ),
        make_case(
            "validate_invalid_id",
            make_facts(language=lang(), validation_input="english!"),
        ),
        make_case("validate_empty", make_facts(language=lang(), validation_input="")),
        make_case("resolve_alias_pt_br", make_facts(language=lang(explicit="pt-BR"))),
        make_case("resolve_alias_ar_sa", make_facts(language=lang(explicit="ar-SA"))),
        # message projection (10)
        make_case(
            "message_core_named",
            make_facts(message=msg(
                "gateway.model.error_prefix", "Error: {error}",
                named=[["error", "OPAQUE_ERROR"]],
            )),
        ),
        make_case(
            "message_core_positional",
            make_facts(message=msg(
                "display.preview.shell_plus_many", "{0} of {1} tools",
                positional=["3", "7"],
            )),
        ),
        make_case(
            "message_core_missing_placeholder",
            make_facts(message=msg("gateway.config_read_failed", "Could not read: {error}")),
        ),
        make_case(
            "message_core_key_miss",
            make_facts(message=msg("gateway.unknown.key", None)),
        ),
        make_case(
            "message_core_no_placeholders",
            make_facts(message=msg("gateway.no_active_goal", "No active goal.")),
        ),
        make_case(
            "message_core_escaped_braces",
            make_facts(message=msg(
                "display.count", "{{count}} of {{other}}",
                named=[["count", "2"], ["other", "9"]],
            )),
        ),
        make_case(
            "message_tui_positional",
            make_facts(message=msg(
                "agents.active_agents", "{0} of {1} tools on",
                surface="tui", positional=["3", "7"],
            )),
        ),
        make_case(
            "message_tui_missing_index_empty",
            make_facts(message=msg(
                "agents.active_agents", "{0} of {1} tools on",
                surface="tui", positional=["3"],
            )),
        ),
        make_case(
            "message_tui_named_left_untouched",
            make_facts(message=msg(
                "assistant.thread.title", "{name} updated",
                surface="tui", named=[["name", "OPAQUE_NAME"]],
            )),
        ),
        make_case(
            "message_desktop_positional",
            make_facts(message=msg(
                "branch.branched_many", "{0} messages copied",
                surface="desktop", positional=["5"],
            )),
        ),
        # pluralization (4)
        make_case(
            "plural_one_explicit",
            make_facts(plural={
                "count": 1,
                "one_key": "branch.branched_one",
                "other_key": "branch.branched_many",
            }),
        ),
        make_case(
            "plural_other_zero",
            make_facts(plural={
                "count": 0,
                "one_key": "gateway.approve.once_singular",
                "other_key": "gateway.approve.once_plural",
            }),
        ),
        make_case(
            "plural_other_many",
            make_facts(plural={
                "count": 5,
                "one_key": "approval.window.minute_one",
                "other_key": "approval.window.minute_other",
            }),
        ),
        make_case(
            "plural_other_negative",
            make_facts(plural={
                "count": -1,
                "one_key": "gateway.failed_n_times",
                "other_key": "gateway.kept_failing",
            }),
        ),
        # RTL / locale formatting flags (7)
        make_case(
            "format_ar_bundled_rtl",
            make_facts(format={
                "lang": "ar", "bundled_endonym": BUNDLED_INFO["ar"][0],
                "bundled_rtl": BUNDLED_INFO["ar"][1], "surfaces": ["core", "tui"],
            }),
        ),
        make_case(
            "format_zh_hant_ltr",
            make_facts(format={
                "lang": "zh-hant", "bundled_endonym": BUNDLED_INFO["zh-hant"][0],
                "bundled_rtl": BUNDLED_INFO["zh-hant"][1],
            }),
        ),
        make_case(
            "format_pack_only_rtl",
            make_facts(format={
                "lang": "pl", "pack_endonym": "Polski", "pack_rtl": True,
                "pack_present": True, "surfaces": ["desktop"],
            }),
        ),
        make_case(
            "format_pack_endonym_fallback",
            make_facts(format={"lang": "pl", "pack_present": True}),
        ),
        make_case(
            "format_overlay_source",
            make_facts(format={"lang": "pl", "overlay_present": True}),
        ),
        make_case(
            "format_bundled_beats_pack_rtl",
            make_facts(format={
                "lang": "ar", "bundled_endonym": BUNDLED_INFO["ar"][0],
                "bundled_rtl": True, "pack_rtl": False, "pack_present": True,
            }),
        ),
        make_case(
            "format_surfaces_ordered",
            make_facts(format={
                "lang": "de", "surfaces": ["desktop", "tui", "core", "bogus"],
            }),
        ),
        # diagnostic / user-facing copy separation (7)
        user_copy(
            "copy_user_known_bucket",
            "locked",
            msg("gateway.config_read_failed", "Could not read config.yaml: {error}",
                named=[["error", "OPAQUE_ERROR"]]),
        ),
        user_copy(
            "copy_user_unknown_bucket",
            "mystery",
            msg("storage.failure", "The session database could not be opened."),
        ),
        user_copy("copy_user_key_miss", "locked", msg("storage.missing.copy", None)),
        make_case(
            "copy_diagnostic_classified",
            make_facts(copy={
                "channel": "diagnostic", "detail_kind": "classified",
                "raw_detail": "OPAQUE_CLASSIFIED",
            }),
        ),
        make_case(
            "copy_diagnostic_user_content_refused",
            make_facts(copy={
                "channel": "diagnostic", "detail_kind": "user_content",
                "raw_detail": "OPAQUE_USER_MESSAGE",
            }),
        ),
        make_case(
            "copy_diagnostic_secret_like_refused",
            make_facts(copy={
                "channel": "diagnostic", "detail_kind": "secret_like",
                "raw_detail": "sk-OPAQUE12345",
            }),
        ),
        make_case("copy_empty_facts", make_facts()),
    ]
    return cases


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "supported_languages": SUPPORTED,
            "default_language": DEFAULT_LANGUAGE,
            "aliases": ALIASES_LIST,
            "surfaces": SURFACES,
            "language_id_re": _lit(_LAYERS["_LANGUAGE_ID_RE"]),
            "bundled_language_info": BUNDLED_INFO,
            "rtl_locales": ["ar"],
            "plural_suffixes": ["_one", "_other"],
            "storage_codes": STORAGE_CODES,
            "unknown_copy_code": UNKNOWN_COPY_CODE,
        },
        "cases": build_cases(),
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
