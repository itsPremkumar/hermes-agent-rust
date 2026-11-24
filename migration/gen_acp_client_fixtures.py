"""Record deterministic ACP client conversion results from the pinned Python.

F4/F6 pure port of the 17 module-level helpers in ``agent/acp_client.py``. Every helper is
imported and *executed* on injected facts — no network, environment, clock, filesystem, LLM or
real secret is touched. Subprocess probes, HOME/env policy, path resolution, file I/O, redaction
and the model-entry predicate are replaced by literal injected facts via local patches.

Real source functions used (with citations):

* ``_acp_supported`` (:64-90), ``_resolve_home_dir`` (:93-104), ``_build_subprocess_env`` (:107-119)
* ``_jsonrpc_result`` (:122-123), ``_jsonrpc_error`` (:126-127), ``_never_disabled`` (:130-131)
* ``_enabled_id_list`` (:134-146), ``_model_config_option`` (:149-151),
  ``_session_model_ids`` (:154-158), ``_legacy_session_model_ids`` (:161-162),
  ``_model_selection_request`` (:165-184)
* ``_format_messages_as_prompt`` (:187-202), ``_render_message_content`` (:205-216)
* ``_ensure_path_within_cwd`` (:219-230), ``_effective_timeout`` (:233-238)
* ``_fs_read_text_file`` (:241-253), ``_fs_write_text_file`` (:256-264)

The Rust replay is ``rust/hermes_core/tests/acp_client_parity.rs``; the freshness guard is
``migration/test_acp_client_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_acp_client_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.acp_client as m  # noqa: E402
from agent.acp_client import (  # noqa: E402
    _acp_supported,
    _build_subprocess_env,
    _effective_timeout,
    _enabled_id_list,
    _ensure_path_within_cwd,
    _format_messages_as_prompt,
    _fs_read_text_file,
    _fs_write_text_file,
    _jsonrpc_error,
    _jsonrpc_result,
    _legacy_session_model_ids,
    _model_config_option,
    _model_selection_request,
    _never_disabled,
    _render_message_content,
    _resolve_home_dir,
    _session_model_ids,
)

OUT = _REPO / "migration" / "fixtures" / "acp_client.json"
_COMMAND = "agent-cli"


# ---- expected outputs, all computed by the REAL helpers ----------------------


def _supported(f: dict) -> Any:
    cache = f["cache"]
    fake_cache: dict[str, bool] = {} if cache is None else {_COMMAND: bool(cache)}
    probe = f["probe"]

    if probe["kind"] == "missing":
        def run(*_a: Any, **_kw: Any) -> Any:
            raise FileNotFoundError(_COMMAND)

        fake_probe = run
    else:
        def run(*_a: Any, **_kw: Any) -> Any:
            return SimpleNamespace(returncode=1 if probe["kind"] == "nonzero" else 0,
                                   stdout=probe.get("stdout", ""))

        fake_probe = run

    with patch.object(m, "_ACP_PROBE_CACHE", fake_cache), \
            patch.object(m.subprocess, "run", side_effect=fake_probe):
        return _acp_supported(_COMMAND, list(f["args"]))


def _home(f: dict) -> str:
    fake_os = SimpleNamespace(
        environ={"HOME": f["home_env"]},
        path=SimpleNamespace(expanduser=lambda _path: f["expanded_home"]),
        getuid=lambda: 0,
    )
    pwd_dir = f.get("pwd_dir")
    fake_pwd = SimpleNamespace(
        getpwuid=lambda _uid: SimpleNamespace(pw_dir=pwd_dir or ""),
        getuid=lambda: 0,
    )
    with patch.object(m, "os", fake_os), \
            patch.dict(sys.modules, {"pwd": fake_pwd}), \
            patch.object(m.tempfile, "gettempdir", side_effect=lambda: f["temp_dir"]):
        return _resolve_home_dir()


def _env(f: dict) -> dict:
    def fake_hermes_env(**_kwargs: Any) -> dict:
        return copy.deepcopy(f["base_env"])

    def fake_apply(env: dict) -> None:
        env.update(copy.deepcopy(f["home_overrides"]))

    with patch.object(m, "_resolve_home_dir", side_effect=lambda: f["resolved_home"]), \
            patch("hermes_constants.apply_subprocess_home_env", side_effect=fake_apply), \
            patch("tools.environments.local.hermes_subprocess_env", side_effect=fake_hermes_env):
        return _build_subprocess_env()


def _disabled(entries: list) -> Any:
    return lambda entry: entry in entries


def _session_ids(f: dict) -> list[str]:
    return _session_model_ids(f["session"], _disabled(f["disabled_entries"]))


def _legacy_ids(f: dict) -> list[str]:
    return _legacy_session_model_ids(f["session"], _disabled(f["disabled_entries"]))


def _selection(f: dict) -> dict | None:
    result = _model_selection_request(
        f["session"], f["requested_model"],
        placeholder=f["placeholder"], disabled=_disabled(f["disabled_entries"]),
    )
    if result is None:
        return None
    return {"method": result[0], "params": result[1]}


def _prompt(f: dict) -> str:
    sections = list(f["bridge_sections"])

    def fake_sections(_tools: Any, _choice: Any, **_kwargs: Any) -> list[str]:
        return list(sections)

    with patch.object(m, "_render_tool_bridge_sections", side_effect=fake_sections):
        return _format_messages_as_prompt(f["messages"])


def _ensure(f: dict) -> dict:
    class FakePath:
        def __init__(self, text: str) -> None:
            self.text = text

        def is_absolute(self) -> bool:
            return bool(f["path_is_absolute"]) if self.text == f["path_text"] else True

        def resolve(self) -> "FakePath":
            if self.text == f["path_text"]:
                return FakePath(f["resolved_path"])
            if self.text == f["cwd"]:
                return FakePath(f["resolved_root"])
            return FakePath(self.text)

        def relative_to(self, other: "FakePath") -> "FakePath":
            base = str(other)
            if self.text == base or self.text.startswith(base + "/") or self.text.startswith(base + "\\"):
                return self
            raise ValueError("not within")

        def __str__(self) -> str:
            return self.text

    with patch.object(m, "get_nt_namespace_error",
                      side_effect=lambda _path, *, verb: f["nt_error"]), \
            patch.object(m, "Path", FakePath):
        try:
            resolved = _ensure_path_within_cwd(f["path_text"], f["cwd"], verb=f["verb"])
            return {"ok": str(resolved)}
        except PermissionError as exc:
            return {"error": str(exc)}


def _timeout(f: dict) -> float:
    timeout = f["timeout"]
    value = SimpleNamespace(**timeout) if isinstance(timeout, dict) else timeout
    return _effective_timeout(value)


class _FakeFsPath:
    def __init__(self, text: str, *, content: str = "", missing: bool = False) -> None:
        self.text = text
        self._content = content
        self._missing = missing
        self.parent = SimpleNamespace(mkdir=lambda **_kwargs: None)

    def __str__(self) -> str:
        return self.text

    def read_text(self, *, encoding: str | None = None) -> str:
        if self._missing:
            raise FileNotFoundError(self.text)
        return self._content

    def write_text(self, text: str, *, encoding: str | None = None) -> int:
        return len(text)


def _fs_read(f: dict) -> dict:
    resolved = _FakeFsPath(f["resolved_path"], content=f["file_content"])

    def fake_ensure(_path_text: str, _cwd: str, *, verb: str) -> _FakeFsPath:
        if f["path_error"]:
            raise PermissionError(f["path_error"])
        return resolved

    with patch.object(m, "_ensure_path_within_cwd", side_effect=fake_ensure), \
            patch.object(m, "get_read_block_error", side_effect=lambda _path: f["read_block_error"]), \
            patch.object(m, "redact_sensitive_text",
                         side_effect=lambda _text, *, force: f["redacted_content"]):
        try:
            return {"ok": _fs_read_text_file(f["params"], f["cwd"])}
        except PermissionError as exc:
            return {"error": str(exc)}


def _fs_write(f: dict) -> dict:
    resolved = _FakeFsPath(f["resolved_path"])

    def fake_ensure(_path_text: str, _cwd: str, *, verb: str) -> _FakeFsPath:
        if f["path_error"]:
            raise PermissionError(f["path_error"])
        return resolved

    with patch.object(m, "_ensure_path_within_cwd", side_effect=fake_ensure), \
            patch.object(m, "get_write_denied_error",
                         side_effect=lambda _path: f["write_denied_error"]), \
            patch.object(m, "is_write_approval_required",
                         side_effect=lambda _path: bool(f["approval_required"])):
        try:
            return {"ok": _fs_write_text_file(f["params"], f["cwd"])}
        except PermissionError as exc:
            return {"error": str(exc)}


_EXPECTED = {
    "acp_supported": ("acp_supported", _supported),
    "resolve_home_dir": ("resolve_home_dir", _home),
    "build_subprocess_env": ("build_subprocess_env", _env),
    "jsonrpc_result": ("jsonrpc_result", lambda f: _jsonrpc_result(f["message_id"], f["result"])),
    "jsonrpc_error": ("jsonrpc_error", lambda f: _jsonrpc_error(f["message_id"], f["code"], f["message"])),
    "never_disabled": ("never_disabled", lambda f: _never_disabled(f["entry"])),
    "enabled_id_list": ("enabled_id_list", lambda f: _enabled_id_list(
        f["entries"], f["key"], _disabled(f["disabled_entries"]))),
    "model_config_option": ("model_config_option", lambda f: _model_config_option(f["session"])),
    "session_model_ids": ("session_model_ids", _session_ids),
    "legacy_session_model_ids": ("legacy_session_model_ids", _legacy_ids),
    "model_selection_request": ("model_selection_request", _selection),
    "format_messages": ("format_messages_as_prompt", _prompt),
    "render_message_content": ("render_message_content", lambda f: _render_message_content(f["content"])),
    "ensure_path": ("ensure_path_within_cwd", _ensure),
    "effective_timeout": ("effective_timeout", _timeout),
    "fs_read": ("fs_read_text_file", _fs_read),
    "fs_write": ("fs_write_text_file", _fs_write),
}


def _expected(facts: dict) -> dict:
    return {field: fn(facts[key]) for key, (field, fn) in _EXPECTED.items()}


# ---- deterministic injected fact rows ---------------------------------------


def _base() -> dict:
    return {
        "acp_supported": {"args": ["--acp"], "cache": None,
                          "probe": {"kind": "help", "stdout": "Usage: agent [--acp] [opts]"}},
        "resolve_home_dir": {"home_env": "/home/u", "expanded_home": "/home/u",
                             "pwd_dir": None, "temp_dir": "/tmp"},
        "build_subprocess_env": {"base_env": {"HOME": "/old", "PATH": "/bin"},
                                 "resolved_home": "/home/u", "home_overrides": {}},
        "jsonrpc_result": {"message_id": 1, "result": {"ok": True}},
        "jsonrpc_error": {"message_id": 2, "code": -32601, "message": "unsupported"},
        "never_disabled": {"entry": {"id": "x"}},
        "enabled_id_list": {"entries": [], "key": "value", "disabled_entries": []},
        "model_config_option": {"session": {}},
        "session_model_ids": {"session": {}, "disabled_entries": []},
        "legacy_session_model_ids": {"session": {}, "disabled_entries": []},
        "model_selection_request": {"session": {}, "requested_model": "",
                                    "placeholder": "acp", "disabled_entries": []},
        "format_messages": {"messages": [], "bridge_sections": []},
        "render_message_content": {"content": None},
        "ensure_path": {"path_text": "/ws/a.txt", "cwd": "/ws", "verb": "Read",
                        "nt_error": None, "path_is_absolute": True,
                        "resolved_path": "/ws/a.txt", "resolved_root": "/ws"},
        "effective_timeout": {"timeout": None},
        "fs_read": {"params": {"path": "/ws/a.txt"}, "cwd": "/ws", "path_error": None,
                    "resolved_path": "/ws/a.txt", "read_block_error": None,
                    "file_content": "hello\nworld\n", "line": None, "limit": None,
                    "redacted_content": "REDACTED"},
        "fs_write": {"params": {"path": "/ws/b.txt", "content": "data"}, "cwd": "/ws",
                     "path_error": None, "resolved_path": "/ws/b.txt",
                     "write_denied_error": None, "approval_required": False},
    }


def case(name: str, key: str, value: Any) -> dict:
    facts = _base()
    facts[key] = copy.deepcopy(value)
    return {"name": name, "facts": facts}


CASES = [
    case("supported_flag_absent", "acp_supported",
         {"args": ["--stdio"], "cache": None, "probe": {"kind": "help", "stdout": ""}}),
    case("supported_probe_advertises", "acp_supported",
         {"args": ["--acp"], "cache": None,
          "probe": {"kind": "help", "stdout": "Usage: agent [--acp] [opts]\nTry --acp=1"}}),
    case("supported_probe_missing", "acp_supported",
         {"args": ["--acp"], "cache": None, "probe": {"kind": "missing", "stdout": ""}}),
    case("home_from_env", "resolve_home_dir",
         {"home_env": "  /home/env  ", "expanded_home": "/home/other",
          "pwd_dir": "/home/pwd", "temp_dir": "/tmp"}),
    case("home_from_pwd", "resolve_home_dir",
         {"home_env": "", "expanded_home": "~", "pwd_dir": "  /home/pwd  ", "temp_dir": "/tmp"}),
    case("build_env_home_override", "build_subprocess_env",
         {"base_env": {"HOME": "/old", "PATH": "/bin"}, "resolved_home": "/home/u",
          "home_overrides": {"HOME": "/overridden", "XDG_CONFIG_HOME": "/home/u/.config"}}),
    case("jsonrpc_result_string_id", "jsonrpc_result",
         {"message_id": "req-1", "result": {"done": True, "items": [1, 2]}}),
    case("jsonrpc_error_auth", "jsonrpc_error",
         {"message_id": 7, "code": -32000, "message": "authentication required"}),
    case("never_disabled_false", "never_disabled", {"entry": {"vendor": {"locked": True}}}),
    case("enabled_ids_dedup_and_skip", "enabled_id_list", {
        "entries": [
            {"value": "a"}, {"value": "a"}, {"value": ""}, {"value": None}, "junk",
            {"value": "b", "blocked": True}, {"value": "c"},
        ],
        "key": "value",
        "disabled_entries": [{"value": "b", "blocked": True}],
    }),
    case("model_option_v1", "model_config_option", {
        "session": {"configOptions": [
            {"category": "tools", "id": "x"},
            {"id": "model", "options": [{"value": "gpt"}]},
        ]},
    }),
    case("session_models_v1_disabled", "session_model_ids", {
        "session": {"configOptions": [{"id": "model", "options": [
            {"value": "a"}, {"value": "b", "blocked": True}, {"value": "c"},
        ]}]},
        "disabled_entries": [{"value": "b", "blocked": True}],
    }),
    case("legacy_models", "legacy_session_model_ids", {
        "session": {"models": {"availableModels": [
            {"modelId": "m1"}, {"modelId": "m1"}, {"modelId": "m2"},
        ]}},
        "disabled_entries": [],
    }),
    case("selection_v1_ok", "model_selection_request", {
        "session": {"sessionId": "s1", "configOptions": [
            {"id": "model", "options": [{"value": "gpt"}, {"value": "other"}]},
        ]},
        "requested_model": "gpt", "placeholder": "acp", "disabled_entries": [],
    }),
    case("selection_v1_unknown", "model_selection_request", {
        "session": {"sessionId": "s1", "configOptions": [
            {"id": "model", "options": [{"value": "gpt"}]},
        ]},
        "requested_model": "unknown", "placeholder": "acp", "disabled_entries": [],
    }),
    case("selection_legacy_ok", "model_selection_request", {
        "session": {"sessionId": "s2", "models": {"availableModels": [{"modelId": "m1"}]}},
        "requested_model": "m1", "placeholder": "acp", "disabled_entries": [],
    }),
    case("format_messages_full", "format_messages", {
        "messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": {"text": "  hi  "}},
            {"role": "assistant", "content": [
                {"type": "text", "text": "  part1  "}, "plain", {"type": "text", "text": "   "},
            ]},
            {"role": "tool", "content": {"content": 5}},
            {"content": "no role"},
        ],
        "bridge_sections": ["Available tools (OpenAI function schema)."],
    }),
    case("render_content_dict_nontext", "render_message_content",
         {"content": {"a": 1, "b": 2}}),
    case("render_content_list", "render_message_content",
         {"content": ["  x  ", {"text": " y "}, 5]}),
    case("ensure_path_ok", "ensure_path", {
        "path_text": "/ws/a.txt", "cwd": "/ws", "verb": "Read", "nt_error": None,
        "path_is_absolute": True, "resolved_path": "/ws/a.txt", "resolved_root": "/ws",
    }),
    case("ensure_path_outside", "ensure_path", {
        "path_text": "/etc/passwd", "cwd": "/ws", "verb": "Read", "nt_error": None,
        "path_is_absolute": True, "resolved_path": "/etc/passwd", "resolved_root": "/ws",
    }),
    case("timeout_object", "effective_timeout",
         {"timeout": {"read": 2, "connect": 7, "pool": 3}}),
    case("fs_read_paging", "fs_read", {
        "params": {"path": "/ws/a.txt"}, "cwd": "/ws", "path_error": None,
        "resolved_path": "/ws/a.txt", "read_block_error": None,
        "file_content": "a\nb\nc\n", "line": 2, "limit": 2, "redacted_content": "REDACTED",
    }),
    case("fs_write_ok", "fs_write", {
        "params": {"path": "/ws/b.txt", "content": "data"}, "cwd": "/ws", "path_error": None,
        "resolved_path": "/ws/b.txt", "write_denied_error": None, "approval_required": False,
    }),
    case("fs_write_approval", "fs_write", {
        "params": {"path": "/ws/protected.txt", "content": "data"}, "cwd": "/ws",
        "path_error": None, "resolved_path": "/ws/protected.txt",
        "write_denied_error": None, "approval_required": True,
    }),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
