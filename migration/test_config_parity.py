"""F1.3/F1.4 differential parity: Python config mechanisms vs the Rust port.

Every test runs the same deterministic input through the Python original and
the Rust implementation (`hermes_rs`), asserting equivalent behavior:

- YAML round-trip merge: Python `atomic_config_replace`/`atomic_config_write`
  (utils.files.atomic_roundtrip_yaml_save) vs `hermes_rs.config_yaml_save`.
- Omission guard: `_omitted_config_paths` vs `hermes_rs.config_find_omitted`.
- Canonical `.env` tokenizer: `agent.secret_scope._parse_env_text` vs
  `hermes_rs.env_parse_text`.
- python-dotenv loader parser: `dotenv.main.DotEnv.parse` vs
  `hermes_rs.env_parse_dotenv`.
- Secrets ladder: `hermes_cli.env_loader._bootstrap_env` vs
  `hermes_rs.env_resolve_ladder`.
- `.env` writer: `hermes_cli.config.save_env_value` (monkeypatched path) vs
  `hermes_rs.env_save_value`.

Python is the spec. The Rust side must match the on-disk semantics ruamel
produces, byte-for-byte on unchanged regions and value-for-value overall.
Temp homes only; the user's real ~/.hermes is never touched.

Parity is expressed at three levels per merge case:
1. data equality (hermes_yaml.safe_load of both outputs),
2. comment-set equality (which comment lines each side kept/dropped),
3. byte equality (both writers must reproduce unchanged regions exactly;
   byte equality of the whole file is the bar — a mismatch means one of the
   two writers deviates and the case must be investigated, not relaxed).
"""

from __future__ import annotations

import copy
import importlib.util
import json
import os
import sys
from pathlib import Path

import pytest

_REPO_ROOT = Path(__file__).resolve().parents[1]
_NATIVE_DIR = _REPO_ROOT / "migration" / "_native"

sys.path.insert(0, str(_REPO_ROOT))


def _load_rust_module():
    if str(_NATIVE_DIR) not in sys.path:
        sys.path.insert(0, str(_NATIVE_DIR))
    spec = importlib.util.find_spec("hermes_rs")
    if spec is None:
        return None
    import hermes_rs

    return hermes_rs


rust = _load_rust_module()
pytestmark = pytest.mark.skipif(rust is None, reason="hermes_rs extension not built yet")

# The Python originals under test.
from agent.secret_scope import _parse_env_text  # noqa: E402
from hermes_cli import config as config_mod  # noqa: E402
from hermes_cli.config import _omitted_config_paths, atomic_config_replace, atomic_config_write  # noqa: E402
from hermes_yaml import safe_load  # noqa: E402

# ---------------------------------------------------------------------------
# Corpus
# ---------------------------------------------------------------------------

CLI_CONFIG_EXAMPLE = (_REPO_ROOT / "cli-config.yaml.example").read_text(encoding="utf-8")

BASE = (
    "_config_version: 53\n"
    "# user banner\n"
    "database:\n"
    '  journal_mode: "wal"  # wal note\n'
    "  other: 1\n"
    "model:\n"
    '  default: "gpt-4o"\n'
    '  base_url: "https://api.example.com/v1"\n'
    "toolsets:\n"
    "  - core\n"
    "  - terminal\n"
)

PROVIDERS = (
    "providers:\n"
    "  - name: alpha\n"
    "    base_url: https://one.example  # first\n"
    "    api_key_env: ALPHA_KEY\n"
    "  - name: beta\n"
    "    base_url: https://two.example\n"
    "settings:\n"
    "  retries: 3\n"
    "  note: 'keep # me'\n"
)

BLOCKS = (
    "soul: |\n"
    "  line one\n"
    "  line two\n"
    "folded: >-\n"
    "  fold a\n"
    "  fold b\n"
    "flow: {a: 1, b: [x, y]}\n"
    "same_indent:\n"
    "- one\n"
    "- two\n"
    "unicode: \"héllo ✓ 例子\"\n"
)

AMBIGUOUS = "approvals:\n  mode: 'off'\n  count: 1\nflag: true\n"

NEW_STATES = {
    "identity": {"_config_version": 53, "database": {"journal_mode": "wal", "other": 1},
                 "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                 "toolsets": ["core", "terminal"]},
    "scalar_change": {"_config_version": 53, "database": {"journal_mode": "delete", "other": 1},
                      "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                      "toolsets": ["core", "terminal"]},
    "bool_flip": {"_config_version": 53, "database": {"journal_mode": "wal", "other": True},
                  "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                  "toolsets": ["core", "terminal"]},
    "delete_nested": {"_config_version": 53, "database": {"journal_mode": "wal"},
                      "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                      "toolsets": ["core", "terminal"]},
    "delete_top": {"model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                   "toolsets": ["core", "terminal"]},
    "append_nested": {"_config_version": 53, "database": {"journal_mode": "wal", "other": 1, "extra": "off"},
                      "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                      "toolsets": ["core", "terminal"]},
    "append_top": {"_config_version": 53, "database": {"journal_mode": "wal", "other": 1},
                   "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                   "toolsets": ["core", "terminal"], "fresh_key": "off"},
    "list_shrink": {"_config_version": 53, "database": {"journal_mode": "wal", "other": 1},
                    "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                    "toolsets": ["terminal"]},
    "list_grow": {"_config_version": 53, "database": {"journal_mode": "wal", "other": 1},
                  "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                  "toolsets": ["core", "terminal", "browser"]},
    "int_float_same": {"_config_version": 53, "database": {"journal_mode": "wal", "other": 1.0},
                       "model": {"default": "gpt-4o", "base_url": "https://api.example.com/v1"},
                       "toolsets": ["core", "terminal"]},
}

# States for the other corpus docs, keyed by doc name. Explicit short ids —
# pytest embeds full parametrize values in the test id, and a multi-KB id
# overflows Windows's PYTEST_CURRENT_TEST env var limit (32767 chars).
EXTRA_CASES = [
    pytest.param("providers", PROVIDERS, {"providers": [
        {"name": "alpha", "base_url": "https://one.example", "api_key_env": "ALPHA_KEY"},
        {"name": "beta", "base_url": "https://nine.example", "api_key_env": None, "tier": "paid"},
        {"name": "gamma", "base_url": "https://three.example"},
    ], "settings": {"retries": 5, "note": "keep # me"}}, id="providers"),
    pytest.param("blocks", BLOCKS, {"soul": "line one\nline two\n", "folded": "fold a fold b",
                                    "flow": {"a": 1, "b": ["x", "y", "z"]},
                                    "same_indent": ["one", "deux"],
                                    "unicode": "héllo ✓ 例子"}, id="blocks"),
    pytest.param("ambiguous", AMBIGUOUS, {"approvals": {"mode": "on", "count": 1},
                                          "flag": "no"}, id="ambiguous"),
    pytest.param("example", CLI_CONFIG_EXAMPLE,
                 {"_config_version": 53, "model": {"default": "openai/gpt-5.2"},
                  "database": {"journal_mode": "delete"}}, id="example"),
]


def _comment_lines(text: str) -> list[str]:
    return [line.strip() for line in text.splitlines() if line.strip().startswith("#")]


def _write_py(path: Path, new_state: dict, *, extra: str | None = None) -> str:
    atomic_config_replace(path, copy.deepcopy(new_state), extra_content_on_create=extra)
    return path.read_text(encoding="utf-8")


def _write_rs(path: Path, new_state: dict, *, extra: str | None = None) -> str:
    rust.config_yaml_save(
        str(path), json.dumps(new_state, ensure_ascii=False), extra
    )
    return path.read_text(encoding="utf-8")


# ---------------------------------------------------------------------------
# YAML round-trip merge parity
# ---------------------------------------------------------------------------

@pytest.mark.parametrize("case_name", sorted(NEW_STATES))
def test_yaml_merge_parity(tmp_path, case_name):
    new_state = NEW_STATES[case_name]
    py_file = tmp_path / "py.yaml"
    py_file.write_text(BASE, encoding="utf-8")
    py_out = _write_py(py_file, new_state)
    rs_file = tmp_path / "rs.yaml"
    rs_file.write_text(BASE, encoding="utf-8")
    rs_out = _write_rs(rs_file, new_state)

    assert safe_load(py_out) == safe_load(rs_out), f"data mismatch ({case_name})"
    assert _comment_lines(py_out) == _comment_lines(rs_out), (
        f"comment set mismatch ({case_name}):\n--- python ---\n{py_out}\n--- rust ---\n{rs_out}"
    )
    assert py_out == rs_out, (
        f"byte mismatch ({case_name}):\n--- python ---\n{py_out!r}\n--- rust ---\n{rs_out!r}"
    )


@pytest.mark.parametrize("doc_name,doc,new_state", EXTRA_CASES)
def test_yaml_merge_parity_extra_docs(tmp_path, doc_name, doc, new_state):
    py_file = tmp_path / f"py-{doc_name}.yaml"
    py_file.write_text(doc, encoding="utf-8")
    py_out = _write_py(py_file, copy.deepcopy(new_state))
    rs_file = tmp_path / f"rs-{doc_name}.yaml"
    rs_file.write_text(doc, encoding="utf-8")
    rs_out = _write_rs(rs_file, new_state)

    assert safe_load(py_out) == safe_load(rs_out), f"data mismatch ({doc_name})"
    assert _comment_lines(py_out) == _comment_lines(rs_out), (
        f"comment set mismatch ({doc_name}):\n--- python ---\n{py_out}\n--- rust ---\n{rs_out}"
    )
    assert py_out == rs_out, (
        f"byte mismatch ({doc_name}):\n--- python ---\n{py_out!r}\n--- rust ---\n{rs_out!r}"
    )


def test_yaml_create_with_boilerplate(tmp_path):
    state = {"_config_version": 53, "model": {"default": "openai/gpt-5.2"}}
    boiler = "\n# trailing boilerplate\n# second line\n"
    py_out = _write_py(tmp_path / "py.yaml", copy.deepcopy(state), extra=boiler)
    rs_out = _write_rs(tmp_path / "rs.yaml", copy.deepcopy(state), extra=boiler)
    assert py_out == rs_out, f"create mismatch:\n{py_out!r}\nvs\n{rs_out!r}"
    assert boiler in py_out


def test_yaml_create_skips_boilerplate_on_rewrite(tmp_path):
    state = {"_config_version": 53, "model": {"default": "openai/gpt-5.2"}}
    boiler = "\n# trailing boilerplate\n"
    py_file = tmp_path / "py.yaml"
    _write_py(py_file, copy.deepcopy(state), extra=boiler)
    py_second = _write_py(py_file, {"_config_version": 53, "model": {"default": "x"}, "k": 1})
    rs_file = tmp_path / "rs.yaml"
    _write_rs(rs_file, copy.deepcopy(state), extra=boiler)
    rs_second = _write_rs(rs_file, {"_config_version": 53, "model": {"default": "x"}, "k": 1})
    assert py_second == rs_second
    assert py_second.count("# trailing boilerplate") == 1, "boilerplate must not re-append"


def test_omission_guard_parity():
    cases = [
        ({"a": 1, "b": {"c": 2, "d": 3}}, {"a": 1, "b": {"c": 2}}),
        ({"a": 1}, {"a": 1, "b": 2}),
        ({"b": {"c": {"deep": 1}}}, {"b": {}}),
        ({"a": 1, "plugins": {"x": {"y": 1}}}, {"a": 1}),
    ]
    for existing, proposed in cases:
        assert _omitted_config_paths(existing, proposed) == rust.config_find_omitted(
            json.dumps(existing), json.dumps(proposed)
        ), f"omission mismatch for {existing} vs {proposed}"


# ---------------------------------------------------------------------------
# .env parity
# ---------------------------------------------------------------------------

ENV_CORPUS = [
    "# comment\nexport A=1\nB = spaced\nC='single # kept'\nD=\"dq # kept\"\n"
    "E=v # drop\nF=v#nospace\nG=\n\nH = \"esc\\\"aped\"\n",
    "EMPTY=\nQUOTED_EMPTY=''\nTRAILING='x'   # gone\nUNTERMINATED='open\n",
    "\ufeffBOM_KEY=bom-value\nLOWER=no\nUPPER=YES\n",
    "export KEY='export prefix'\nKEY2=tail #\nURL=https://x.y/z?k=v\n",
]


@pytest.mark.parametrize("text", ENV_CORPUS)
def test_env_reader_parity(text):
    assert _parse_env_text(text) == json.loads(rust.env_parse_text(text)), (
        f"reader mismatch for {text!r}"
    )


DOTENV_CORPUS = [
    "export K1=v1\nK2 = v2 # comment\nK3='a'\nb\nK5=\"multi\nline\"\nK6=a\\nb\nK7= # c\n",
    "A='esc''aped'\nB=\"tab\\there\"\nC=q#nospace\nD=#novalue\nE=  \nexport F\n",
    "KEY=trailing spaces   \nMIX='a' # c\nN=\"d\" # e\n",
]


def _dotenv_pairs(text: str) -> list[tuple[str, str | None]]:
    import io

    from dotenv.main import DotEnv

    return list(DotEnv(dotenv_path=None, stream=io.StringIO(text), interpolate=False).parse())


@pytest.mark.parametrize("text", DOTENV_CORPUS)
def test_env_loader_parser_parity(text):
    assert _dotenv_pairs(text) == rust.env_parse_dotenv(text), f"dotenv mismatch for {text!r}"


# ---------------------------------------------------------------------------
# Secrets ladder parity (env_loader._bootstrap_env)
# ---------------------------------------------------------------------------

def _ladder_case(monkeypatch, tmp_path, baseline: dict[str, str], files: dict[str, str | None],
                 user_env_exists: bool | None):
    """Run the Python ladder in a controlled environment and return the result
    plus the explicit layer texts for the Rust side."""
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    managed = tmp_path / "managed"
    managed.mkdir(exist_ok=True)
    project = tmp_path / "project.env"

    for name, content in files.items():
        target = {"home": home / ".env", "op": home / ".op.env", "managed": managed / ".env",
                  "project": project}[name]
        if content is None:
            if target.exists():
                target.unlink()
        else:
            target.write_text(content, encoding="utf-8")

    from hermes_cli import env_loader, managed_scope

    monkeypatch.setattr(managed_scope, "get_managed_dir", lambda: managed)
    # A stable minimal environment: drop Hermes dotenv residue from the host.
    clean = {k: v for k, v in os.environ.items() if not k.startswith(("HERMES_", "OP_"))}
    for k, v in baseline.items():
        clean[k] = v
    monkeypatch.setattr(env_loader.os, "environ", clean)

    project_arg = project if files.get("project") is not None else None
    py_env = env_loader._bootstrap_env(home, project_arg)
    # The comparison surface: everything the ladder could have published.
    keys = set(baseline)
    for content in files.values():
        if content:
            for line in content.splitlines():
                line = line.strip()
                if line and not line.startswith("#"):
                    name = line.split("=", 1)[0].strip()
                    keys.add(name.removeprefix("export "))
    keys.update(["INTERPED", "STALE", "FROM_HOME", "SHELL_ONLY"])
    return {k: py_env.get(k) for k in sorted(keys)}, home, managed, project


LADDER_CASES = [
    pytest.param(
        {"SHELL_ONLY": "s", "STALE": "shell"},
        {"home": "STALE=home\nINTERPED=${SHELL_ONLY}\n", "op": None, "managed": None, "project": None},
        id="home_override",
    ),
    pytest.param(
        {"SHELL_ONLY": "s", "STALE": "shell"},
        {"home": "STALE=home\nGAP=from-home\n", "op": "STALE=op-value\nONLY_OP=x\n",
         "managed": None, "project": None},
        id="op_gap_fill",
    ),
    pytest.param(
        {"SHELL_ONLY": "s", "OP_SERVICE_ACCOUNT_TOKEN": "tok"},
        {"home": "A=1\n", "op": "A=op\n", "managed": None, "project": None},
        id="op_skipped_with_token",
    ),
    pytest.param(
        {"SHELL_ONLY": "s"},
        {"home": "A=home\n", "op": None, "managed": "A=managed\nM=1\n", "project": None},
        id="managed_wins_last",
    ),
    pytest.param(
        {"SHELL_ONLY": "s"},
        {"home": "A=${MISSING:-dflt}\nB=${A}!\n", "op": None, "managed": None, "project": None},
        id="interpolation",
    ),
    pytest.param(
        {"SHELL_ONLY": "s"},
        {"home": "P=home\n", "op": None, "managed": None, "project": "P=project\nPP=1\n"},
        id="project_gap_fill_when_home_exists",
    ),
    pytest.param(
        {"SHELL_ONLY": "s"},
        {"home": None, "op": None, "managed": None, "project": "P=project\n"},
        id="project_overrides_without_home",
    ),
]


@pytest.mark.parametrize("baseline,files", LADDER_CASES)
def test_env_ladder_parity(monkeypatch, tmp_path, baseline, files):
    py_env, home, managed, project = _ladder_case(monkeypatch, tmp_path, baseline, files,
                                                  user_env_exists=None)
    read = lambda p: (p.read_text(encoding="utf-8") if p.exists() else None)
    rs_env = json.loads(rust.env_resolve_ladder(
        json.dumps(baseline),
        read(home / ".env"),
        read(home / ".op.env"),
        read(project) if files.get("project") is not None else None,
        (home / ".env").exists(),
        read(managed / ".env"),
    ))
    for key, expected in py_env.items():
        assert rs_env.get(key) == expected, (
            f"ladder mismatch for {key!r}: python={expected!r} rust={rs_env.get(key)!r}"
        )


# ---------------------------------------------------------------------------
# .env writer parity
# ---------------------------------------------------------------------------

def _monkeypatch_env_path(monkeypatch, path: Path):
    monkeypatch.setattr(config_mod, "get_env_path", lambda: path)


@pytest.mark.parametrize("initial", ["", "KEY=old\n", "export KEY=old\nOTHER=keep\n", "KEY = spaced\nK2=1\n"])
def test_env_writer_parity(monkeypatch, tmp_path, initial):
    py_path = tmp_path / "py.env"
    rs_path = tmp_path / "rs.env"
    if initial:
        py_path.write_text(initial, encoding="utf-8")
        rs_path.write_text(initial, encoding="utf-8")

    _monkeypatch_env_path(monkeypatch, py_path)
    config_mod.save_env_value("KEY", "new # value")
    config_mod.save_env_value("NEWKEY", "plain")
    config_mod.remove_env_value("NEWKEY")

    rust.env_save_value(str(rs_path), "KEY", "new # value")
    rust.env_save_value(str(rs_path), "NEWKEY", "plain")
    rust.env_remove_value(str(rs_path), "NEWKEY")

    py_text = py_path.read_text(encoding="utf-8")
    rs_text = rs_path.read_text(encoding="utf-8")
    assert py_text == rs_text, f"writer mismatch:\n{py_text!r}\nvs\n{rs_text!r}"
    assert config_mod._quote_env_value("new # value") == rust.env_quote_value("new # value")


def test_env_writer_rejects_bad_names(tmp_path):
    rs_path = tmp_path / "rs.env"
    with pytest.raises(ValueError):
        rust.env_save_value(str(rs_path), "BAD NAME", "v")
    with pytest.raises(Exception):
        config_mod.validate_env_var_name_for_write("BAD NAME")
