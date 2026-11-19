"""Record deterministic ``browser_exec`` / ``browser_vault`` / ``vision_analyze``
outputs from the pinned Python.

Never touches a real browser, CDP endpoint, download or model: the process runs
against a throwaway ``HERMES_HOME`` and a throwaway working directory, every
provider credential env var is scrubbed (so ``vision_analyze`` fails its
check_fn and the browser_exec schema carries the text-only header), and the
side-effecting seams are replaced by deterministic stubs. The recorded layers
are exactly the ones the native handlers port in
``rust/hermes_backend/src/tools.rs``:

* browser_exec — the full handler with the harness subprocess seam
  (``_run_cli_killing_process_group``) replaced by a fake ``CompletedProcess``,
  the local session resolver returning a canned CDP dict and the vault
  supervisor registry stubbed. Routing, verdicts, guards, timeout clamping,
  workspace derivation and result construction are real.
* browser_vault — the full handler against an empty local vault and no
  supervised browser session (the hermetic shape): ``list``/``unlock``/``fill``
  never reach a browser; ``save_login``/``enter_code`` stop at the missing page.
* vision_analyze — the aux-router (legacy) path with the vision LLM seam
  (``async_call_llm`` / ``extract_content_or_reasoning``) replaced by a stub.
  Source resolution, classification, size caps, sniffing and region validation
  run for real against files in the throwaway working directory.

Schemas come from ``model_tools.get_tool_definitions()``; ``vision_analyze`` is
ABSENT there (its check_fn needs a vision client), so its schema is recorded
from the ``VISION_ANALYZE_SCHEMA`` constant instead — noted in ``meta``.

Cases the native backend cannot reach or faithfully reproduce are recorded
under ``python_only_cases`` as reference bytes, never replayed.

Run with the pinned test python:
  <test python> migration/gen_browser_vision_fixtures.py
"""

from __future__ import annotations

import asyncio
import base64
import io
import json
import os
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

# Isolate before any hermes import: an empty throwaway home means default
# browser/vision config, no user credentials, no vault items.
_HERMES_HOME = tempfile.mkdtemp(prefix="hermes_bv_fixture_")
os.environ["HERMES_HOME"] = _HERMES_HOME
# A vision client resolved from ambient provider credentials would flip
# vision_analyze's check_fn to True (and append the vision hint to the
# browser_exec schema), so the recording scrubs everything the vision gates
# consult. Vision inputs never read these, and no other recorded behavior
# depends on them.
for _key in (
    "OPENROUTER_API_KEY", "NOUS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY", "GROQ_API_KEY",
    "DEEPSEEK_API_KEY", "MISTRAL_API_KEY", "AUXILIARY_VISION_MODEL",
    "HERMES_ALLOW_PRIVATE_URLS", "VISION_TOOLS_DEBUG",
):
    os.environ.pop(_key, None)

# Vision file cases use paths RELATIVE to this throwaway working directory, so
# no recorded message bakes an absolute host path in.
_WORKDIR = tempfile.mkdtemp(prefix="hermes_bv_workdir_")
os.chdir(_WORKDIR)

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools  # noqa: E402  (triggers tool discovery)
import tools.browser_use_cli as buc  # noqa: E402
import tools.browser_url_policy as bup  # noqa: E402
import tools.browser_vault_tool as bvt  # noqa: E402
import tools.image_source as imsrc  # noqa: E402
import tools.vision_tools as vt  # noqa: E402
from tools.registry import registry as _registry  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "browser_vision.json"

_BROWSER_TOOLS = ("browser_exec", "browser_vault")
_STUB_ANALYSIS = "stubbed vision analysis"


# ── fixture input files (relative to the throwaway workdir) ─────────────────


def _png_bytes(width: int = 8, height: int = 8) -> bytes:
    from PIL import Image

    buf = io.BytesIO()
    Image.new("RGB", (width, height), (180, 40, 40)).save(buf, format="PNG")
    return buf.getvalue()


def _write_workdir_files() -> None:
    (Path(_WORKDIR) / "tiny.png").write_bytes(_png_bytes())
    (Path(_WORKDIR) / "plain.txt").write_bytes(b"plain text bytes, not an image")
    (Path(_WORKDIR) / ".env").write_bytes(b"SECRET=1\n")
    # Oversized only under the patched 16-byte cap recorded for that case.
    (Path(_WORKDIR) / "big.png").write_bytes(_png_bytes() + b"0123456789abcdef")


def _ftyp_brand_bytes(major: bytes) -> bytes:
    """An ISO-BMFF header whose major + compatible brand is ``major`` — enough
    for the magic-byte sniff to classify it, guaranteed undecodable."""
    body = b"ftyp" + major + b"\x00\x00\x00\x00" + major + b"mif1"
    return len(body).to_bytes(4, "big") + body


# ── browser_exec stubs ───────────────────────────────────────────────────────


_FAKE_SESSION = {"cdp_url": "http://127.0.0.1:9333", "features": {}, "shared_profile": False}


class _FakeSupervisor:
    def set_driven_target(self, target):
        pass

    def focus_page(self, origin, accept=None):
        return {"ok": False}

    def evaluate_runtime(self, expression):
        return {"ok": False, "error": "fixture stub: no supervised page"}


class _FakeSupervisorRegistry:
    def get_or_start(self, **kwargs):
        return _FakeSupervisor()

    def get(self, task_id):
        return _FakeSupervisor()


@contextmanager
def _stub_harness(run_result: dict | None = None, *, raise_exc: Exception | None = None):
    """Replace the harness subprocess seam, the local session resolver and the
    vault supervisor registry. Routing, guards and result construction stay real."""

    def fake_run(cmd, code, env, timeout):
        if raise_exc is not None:
            raise raise_exc
        return subprocess.CompletedProcess(
            cmd, run_result["returncode"], run_result["stdout"], run_result["stderr"])

    with (
        patch.object(buc, "_run_cli_killing_process_group", fake_run),
        patch("tools.browser_session.get_session_info", lambda key: dict(_FAKE_SESSION)),
        patch("tools.browser_supervisor.SUPERVISOR_REGISTRY", _FakeSupervisorRegistry()),
        patch(
            "agent.periodic_scheduler.schedule",
            lambda fn, interval: SimpleNamespace(cancel=lambda wait=None: None),
        ),
    ):
        yield


def _browser_exec(args: dict, **kwargs) -> str:
    """The seam the native handler mirrors: ``registry.dispatch`` with the
    model-supplied args."""
    return _registry.dispatch("browser_exec", dict(args), **kwargs)


# ── vision stubs ─────────────────────────────────────────────────────────────


class _FakeResponse:
    pass


@contextmanager
def _stub_vision_llm(analysis: str = _STUB_ANALYSIS, *, exception: Exception | None = None):
    """Replace the vision LLM seam. ``_load_auxiliary_client`` keeps patched
    values (truthy-skip), so the aux client is never constructed."""

    async def fake_call(**kwargs):
        if exception is not None:
            raise exception
        return _FakeResponse()

    with (
        patch.object(vt, "async_call_llm", fake_call),
        patch.object(vt, "extract_content_or_reasoning", lambda response: analysis),
    ):
        yield


def _vision_analyze(args: dict) -> str:
    return _registry.dispatch("vision_analyze", dict(args))


def _prep_exception(image_url, region):
    """The exact exception text ``_prepare_image`` raises for a source — the
    payload the fake analyzer seam replays for post-guard failures."""
    try:
        asyncio.run(vt._prepare_image(image_url, None, region, validate_decode=False))
    except Exception as e:  # noqa: BLE001 — the text is the recorded payload
        return str(e)
    return None


def _crop_offset(image_url, region) -> dict:
    prepared = asyncio.run(vt._prepare_image(image_url, None, region, validate_decode=False))
    return dict(prepared.crop_offset)


# ── browser_vault ────────────────────────────────────────────────────────────


def _vault(args: dict) -> str:
    return _registry.dispatch("browser_vault", dict(args))


@contextmanager
def _pin_vault_backends():
    """External password managers and the real-profile browser source are
    host-dependent discoveries; pin them off so the vault surface is exactly
    the always-on empty local store."""
    with (
        patch("agent.vault_backends.base.is_installed", lambda name: False),
        patch("agent.vault_backends.base._browser_profile_enabled", lambda: False),
    ):
        yield


# ── schemas ──────────────────────────────────────────────────────────────────


def _live_definitions() -> dict:
    defs = model_tools.get_tool_definitions(skip_tool_search_assembly=True)
    items = [d.get("function", d) for d in defs]
    names = [item.get("name") for item in items]
    missing = [name for name in _BROWSER_TOOLS if name not in names]
    assert not missing, f"browser tools missing from live definitions: {missing} (env scrubbed?)"
    assert "vision_analyze" not in names, (
        "vision_analyze must be absent in the scrubbed hermetic home; "
        "scrub the provider credential env vars before importing hermes")
    return {item["name"]: item for item in items if item["name"] in _BROWSER_TOOLS}


# ── derivations ──────────────────────────────────────────────────────────────


def _derivations() -> dict:
    clamp = [
        {"in": 300, "out": buc._clamp_timeout(300)},
        {"in": None, "out": buc._clamp_timeout(None)},
        {"in": "abc", "out": buc._clamp_timeout("abc")},
        {"in": 0, "out": buc._clamp_timeout(0)},
        {"in": 3, "out": buc._clamp_timeout(3)},
        {"in": 2000, "out": buc._clamp_timeout(2000)},
        {"in": "600", "out": buc._clamp_timeout("600")},
        {"in": 5, "out": buc._clamp_timeout(5)},
        {"in": 1799, "out": buc._clamp_timeout(1799)},
        {"in": True, "out": buc._clamp_timeout(True)},
    ]

    session_names = [
        {"in": "r7k2", "out": bool(buc._SESSION_RE.match("r7k2"))},
        {"in": "", "out": bool(buc._SESSION_RE.match(""))},
        {"in": "under_score", "out": bool(buc._SESSION_RE.match("under_score"))},
        {"in": "dash-ok", "out": bool(buc._SESSION_RE.match("dash-ok"))},
        {"in": "bad name!", "out": bool(buc._SESSION_RE.match("bad name!"))},
        {"in": "-lead", "out": bool(buc._SESSION_RE.match("-lead"))},
        {"in": "a" * 64, "out": bool(buc._SESSION_RE.match("a" * 64))},
        {"in": "a" * 65, "out": bool(buc._SESSION_RE.match("a" * 65))},
        {"in": "ünicode", "out": bool(buc._SESSION_RE.match("ünicode"))},
    ]

    task_ids = [
        {"in": None, "out": buc._TASK_ID_SAFE_RE.sub("_", str(None))[:80] or "default"},
        {"in": "", "out": buc._TASK_ID_SAFE_RE.sub("_", "")[:80] or "default"},
        {"in": "scrape task!", "out": buc._TASK_ID_SAFE_RE.sub("_", "scrape task!")[:80] or "default"},
        {"in": "a/b:c", "out": buc._TASK_ID_SAFE_RE.sub("_", "a/b:c")[:80] or "default"},
        {"in": "x" * 100, "out": buc._TASK_ID_SAFE_RE.sub("_", "x" * 100)[:80] or "default"},
        {"in": "ok-id_2", "out": buc._TASK_ID_SAFE_RE.sub("_", "ok-id_2")[:80] or "default"},
    ]

    def legacy(cfg, key_set: bool) -> bool:
        with patch.object(buc, "_browser_use_api_key_set", lambda: key_set):
            return buc.is_legacy_browser_use_cloud_config(cfg)

    legacy_cloud = []
    cfgs = [
        {},
        {"cloud_provider": "browser-use"},
        {"cloud_provider": "Browser-Use "},
        {"cloud_provider": "nous"},
        {"cloud_provider": "other"},
        {"use_gateway": True},
        "not-a-dict",
    ]
    for cfg in cfgs:
        for key_set in (False, True):
            legacy_cloud.append({"cfg": cfg, "key_set": key_set, "out": legacy(cfg, key_set)})

    def verdict(code: str) -> dict:
        v = buc._code_url_verdict(code)
        return {"blocked": v.blocked, "local_sidecar": v.local_sidecar}

    # Default hermetic state: no cloud provider, no CDP override, local backend
    # (the private-address floor is skipped), website policy disabled.
    default_rows = []
    for name, code in [
        ("no_url", "print(page_info())"),
        ("public_host", "new_tab('https://example.com/docs')"),
        ("metadata_ip", "new_tab('http://169.254.169.254/latest/meta-data/')"),
        ("ecs_metadata_ip", "new_tab('http://169.254.170.2/v2/credentials')"),
        ("link_local_range", "new_tab('http://169.254.10.10/x')"),
        ("metadata_hostname", "new_tab('https://metadata.google.internal/computeMetadata/v1/')"),
        ("loopback_local_backend", "js('fetch(\\'http://127.0.0.1:9222/json/version\\')')"),
        ("secret_in_url", "new_tab('https://x.example/?key=sk-abcd1234efgh')"),
        ("secret_in_url_decoded", "new_tab('https://x.example/?key=sk%2Dabcd1234efgh')"),
    ]:
        default_rows.append({"name": name, "code": code, **verdict(code)})

    # A cloud backend configured (the native backend never is): the private
    # floor engages and hybrid routing sends private URLs to the local sidecar.
    with patch("tools.browser_session_cloud.is_local_backend", lambda: False):
        nonlocal_rows = []
        for name, code in [
            ("loopback_cloud_backend", "new_tab('http://127.0.0.1:9222/json/version')"),
            ("private_v4", "new_tab('http://10.0.0.5/internal')"),
            ("cgnat_v4", "new_tab('http://100.64.1.1/x')"),
            ("testnet_v4", "new_tab('http://192.0.2.1/x')"),
            ("multicast_v4", "new_tab('http://224.0.0.1/x')"),
            ("unspecified_v4", "new_tab('http://0.0.0.0/x')"),
            ("ula_v6", "new_tab('http://[fd00::1]/x')"),
            ("public_v4", "new_tab('http://8.8.8.8/x')"),
        ]:
            nonlocal_rows.append({"name": name, "code": code, **verdict(code)})

    with (
        patch("tools.browser_session_cloud.get_cloud_provider", lambda: object()),
        patch("tools.browser_session_cloud.auto_local_for_private_urls", lambda: True),
    ):
        hybrid_rows = [
            {"name": "private_routes_to_sidecar", "code": "new_tab('http://192.168.1.10/')",
             **verdict("new_tab('http://192.168.1.10/')")},
            {"name": "public_stays_on_provider", "code": "new_tab('https://example.com/x')",
             **verdict("new_tab('https://example.com/x')")},
        ]

    policy_block = {
        "message": "Blocked by website policy: 'blocked.example' matched rule 'blocked.example' from config",
        "host": "blocked.example", "rule": "blocked.example", "source": "config",
    }
    with patch.object(bup, "check_website_access", lambda url, **k: dict(policy_block)):
        policy_rows = [
            {"name": "website_policy_block", "code": "new_tab('https://blocked.example/page')",
             **verdict("new_tab('https://blocked.example/page')")},
        ]

    return {
        "clamp_timeout": clamp,
        "session_name_valid": session_names,
        "task_id_safe_names": task_ids,
        "legacy_cloud_config": legacy_cloud,
        "code_url_verdict_default_hermetic": default_rows,
        "code_url_verdict_cloud_backend": nonlocal_rows,
        "code_url_verdict_hybrid_sidecar": hybrid_rows,
        "code_url_verdict_website_policy": policy_rows,
    }


# ── browser_exec cases ───────────────────────────────────────────────────────


def _browser_exec_cases() -> list[dict]:
    cases: list[dict] = []

    def case(name: str, args: dict, expected: str, raw: dict | None = None, **kwargs) -> None:
        entry = {"name": name, "tool": "browser_exec", "args": args, "expected": expected}
        if raw is not None:
            entry["raw"] = raw
        cases.append(entry)
        _ = kwargs

    # The registry's arg-name guard refuses a call with no `code` before the
    # handler runs; the handler's own no-code refusal fires on a blank string.
    case("missing_code", {}, _browser_exec({}))
    case("blank_code", {"code": "   \n  "}, _browser_exec({"code": "   \n  "}))
    case("non_string_code", {"code": 42}, _browser_exec({"code": 42}))
    assert json.loads(cases[1]["expected"]) == {
        "error": "No code provided. Pass Python that uses the pre-imported helpers, e.g. "
                 "new_tab(\"https://example.com\") then print(page_info()).",
    }, cases[1]["expected"]

    case("blocked_metadata_ip",
         {"code": "new_tab('http://169.254.169.254/latest/meta-data/')"},
         _browser_exec({"code": "new_tab('http://169.254.169.254/latest/meta-data/')"}))
    case("blocked_metadata_hostname",
         {"code": "new_tab('https://metadata.google.internal/computeMetadata/v1/')"},
         _browser_exec({"code": "new_tab('https://metadata.google.internal/computeMetadata/v1/')"}))
    case("blocked_secret_url",
         {"code": "new_tab('https://shop.example/?key=sk-abcd1234efgh')"},
         _browser_exec({"code": "new_tab('https://shop.example/?key=sk-abcd1234efgh')"}))
    case("blocked_secret_url_decoded",
         {"code": "new_tab('https://shop.example/?key=sk%2Dabcd1234efgh')"},
         _browser_exec({"code": "new_tab('https://shop.example/?key=sk%2Dabcd1234efgh')"}))
    case("invalid_session_name", {"code": "print(1)", "session": "bad name!"},
         _browser_exec({"code": "print(1)", "session": "bad name!"}))
    case("invalid_session_before_local_refusal",
         {"code": "print(1)", "session": "bad name!", "local": True},
         _browser_exec({"code": "print(1)", "session": "bad name!", "local": True}))
    case("local_without_consent", {"code": "print(1)", "local": True},
         _browser_exec({"code": "print(1)", "local": True}))

    # Spawn cases: the harness seam is fake (its payload is recorded as `raw`),
    # routing/guards/result construction are real.
    spawn_args = {"code": "print(page_info())"}
    spawn_raw = {"returncode": 0, "stdout": "page title: Example\n", "stderr": ""}
    with _stub_harness(spawn_raw):
        case("spawn_success", spawn_args, _browser_exec(spawn_args), raw=spawn_raw)
        case("spawn_named_session", {**spawn_args, "session": "r7k2"},
             _browser_exec({**spawn_args, "session": "r7k2"}), raw=spawn_raw)
    crash_raw = {"returncode": 3, "stdout": "", "stderr": "Traceback: boom\n"}
    with _stub_harness(crash_raw):
        case("spawn_nonzero_exit", spawn_args, _browser_exec(spawn_args), raw=crash_raw)
    noisy_raw = {"returncode": 0, "stdout": "ok", "stderr": "e" * 5000}
    with _stub_harness(noisy_raw):
        case("spawn_stderr_capped", spawn_args, _browser_exec(spawn_args), raw=noisy_raw)
    with _stub_harness(raise_exc=subprocess.TimeoutExpired("cmd", 300)):
        case("spawn_timeout", spawn_args, _browser_exec(spawn_args), raw={"timeout_expired": True})
        case("spawn_timeout_clamped", {**spawn_args, "timeout_s": 2000},
             _browser_exec({**spawn_args, "timeout_s": 2000}), raw={"timeout_expired": True})
    with _stub_harness(raise_exc=OSError("spawn boom")):
        case("spawn_launch_error", spawn_args, _browser_exec(spawn_args),
             raw={"launch_error": "spawn boom"})
    with _stub_harness(spawn_raw):
        case("unknown_arg_warning", {**spawn_args, "bogus": 1},
             _browser_exec({**spawn_args, "bogus": 1}), raw=spawn_raw)
    return cases


# ── browser_vault cases ──────────────────────────────────────────────────────


def _browser_vault_cases() -> list[dict]:
    cases: list[dict] = []

    def case(name: str, args: dict, expected: str, raw: dict | None = None) -> None:
        entry = {"name": name, "tool": "browser_vault", "args": args, "expected": expected}
        if raw is not None:
            entry["raw"] = raw
        cases.append(entry)

    # The registry's arg-name guard refuses a call with no `action` before the
    # handler runs; the handler's own refusal fires on an unlisted value.
    case("missing_action", {}, _vault({}))
    case("unknown_action_bogus", {"action": "steal"}, _vault({"action": "steal"}))
    case("list_empty_store", {"action": "list"}, _vault({"action": "list"}))
    case("unlock_unknown_backend", {"action": "unlock", "backend": "onepassword"},
         _vault({"action": "unlock", "backend": "onepassword"}))
    case("unlock_empty_backend", {"action": "unlock"}, _vault({"action": "unlock"}))
    case("fill_unknown_handle", {"action": "fill", "handle": "vault_missing1"},
         _vault({"action": "fill", "handle": "vault_missing1"}))
    case("fill_empty_handle", {"action": "fill"}, _vault({"action": "fill"}))
    case("fill_invalid_target", {"action": "fill", "handle": "vault_x1", "target": "sideways"},
         _vault({"action": "fill", "handle": "vault_x1", "target": "sideways"}))
    # save_login / enter_code stop at the missing supervised page: the fake
    # browser seam replays exactly that recorded outcome (the handler returns
    # the page-op result dict, which the native handler serializes verbatim).
    with _stub_harness():
        save_login_expected = _vault({"action": "save_login"})
        case("save_login_no_page", {"action": "save_login"}, save_login_expected,
             raw=json.loads(save_login_expected))
        enter_code_expected = _vault({"action": "enter_code", "handle": "vault_x1"})
        case("enter_code_no_page", {"action": "enter_code", "handle": "vault_x1"},
             enter_code_expected, raw=json.loads(enter_code_expected))
    case("unknown_arg_warning", {"action": "list", "bogus": 1}, _vault({"action": "list", "bogus": 1}))
    return cases


# ── vision_analyze cases ─────────────────────────────────────────────────────


def _vision_cases() -> list[dict]:
    cases: list[dict] = []

    def case(name: str, args: dict, expected: str, raw: dict | None = None) -> None:
        entry = {"name": name, "tool": "vision_analyze", "args": args, "expected": expected}
        if raw is not None:
            entry["raw"] = raw
        cases.append(entry)

    with _stub_vision_llm():
        # The registry's arg-name guard: `question` is self-checked by the
        # handler, so only `image_url` is registry-required.
        case("missing_image_url", {"question": "q"}, _vision_analyze({"question": "q"}))
        case("unknown_arg_warning", {"image_url": "tiny.png", "question": "q", "bogus": 1},
             _vision_analyze({"image_url": "tiny.png", "question": "q", "bogus": 1}),
             raw={"analysis": _STUB_ANALYSIS, "scale_note": None})
        case("blank_image_url", {"image_url": "   ", "question": "q"},
             _vision_analyze({"image_url": "   ", "question": "q"}))
        case("non_string_image_url", {"image_url": 42, "question": "q"},
             _vision_analyze({"image_url": 42, "question": "q"}))
        case("question_missing", {"image_url": "tiny.png"},
             _vision_analyze({"image_url": "tiny.png"}),
             raw={"analysis": _STUB_ANALYSIS, "scale_note": None})
        case("question_number_coerced", {"image_url": "tiny.png", "question": 42},
             _vision_analyze({"image_url": "tiny.png", "question": 42}),
             raw={"analysis": _STUB_ANALYSIS, "scale_note": None})
        case("unsupported_scheme", {"image_url": "ftp://example.com/pic.png", "question": "q"},
             _vision_analyze({"image_url": "ftp://example.com/pic.png", "question": "q"}))
        case("data_url_not_base64", {"image_url": "data:image/png,hello", "question": "q"},
             _vision_analyze({"image_url": "data:image/png,hello", "question": "q"}))
        case("data_url_incorrect_padding", {"image_url": "data:image/png;base64,abc", "question": "q"},
             _vision_analyze({"image_url": "data:image/png;base64,abc", "question": "q"}))
        case("data_url_invalid_chars", {"image_url": "data:image/png;base64,!!!!", "question": "q"},
             _vision_analyze({"image_url": "data:image/png;base64,!!!!", "question": "q"}))
        case("data_url_not_an_image", {"image_url": "data:text/plain;base64,aGVsbG8=", "question": "q"},
             _vision_analyze({"image_url": "data:text/plain;base64,aGVsbG8=", "question": "q"}))
        svg_payload = base64.b64encode(b"<svg xmlns='http://www.w3.org/2000/svg'/>").decode()
        case("data_url_svg_no_rasterizer",
             {"image_url": f"data:image/svg+xml;base64,{svg_payload}", "question": "q"},
             _vision_analyze({"image_url": f"data:image/svg+xml;base64,{svg_payload}", "question": "q"}))
        case("http_loopback_blocked", {"image_url": "http://127.0.0.1:8080/a.png", "question": "q"},
             _vision_analyze({"image_url": "http://127.0.0.1:8080/a.png", "question": "q"}))
        case("http_metadata_ip_blocked",
             {"image_url": "https://169.254.169.254/latest/meta-data/", "question": "q"},
             _vision_analyze({"image_url": "https://169.254.169.254/latest/meta-data/", "question": "q"}))
        case("http_metadata_hostname_blocked",
             {"image_url": "https://metadata.google.internal/computeMetadata/v1/", "question": "q"},
             _vision_analyze({"image_url": "https://metadata.google.internal/computeMetadata/v1/",
                              "question": "q"}))
        case("path_not_found", {"image_url": "missing.png", "question": "q"},
             _vision_analyze({"image_url": "missing.png", "question": "q"}))
        case("path_credential_env_blocked", {"image_url": ".env", "question": "q"},
             _vision_analyze({"image_url": ".env", "question": "q"}))
        case("path_not_an_image", {"image_url": "plain.txt", "question": "q"},
             _vision_analyze({"image_url": "plain.txt", "question": "q"}))
        case("png_success", {"image_url": "tiny.png", "question": "What is shown?"},
             _vision_analyze({"image_url": "tiny.png", "question": "What is shown?"}),
             raw={"analysis": _STUB_ANALYSIS, "scale_note": None})
        case("region_shape_not_a_list", {"image_url": "tiny.png", "question": "q", "region": "big"},
             _vision_analyze({"image_url": "tiny.png", "question": "q", "region": "big"}))
        case("region_shape_bool_entry",
             {"image_url": "tiny.png", "question": "q", "region": [True, 0, 4, 4]},
             _vision_analyze({"image_url": "tiny.png", "question": "q", "region": [True, 0, 4, 4]}))
        zero_area_exc = _prep_exception("tiny.png", [5, 5, 3, 3])
        assert zero_area_exc and "zero area" in zero_area_exc, zero_area_exc
        case("region_zero_area", {"image_url": "tiny.png", "question": "q", "region": [5, 5, 3, 3]},
             _vision_analyze({"image_url": "tiny.png", "question": "q", "region": [5, 5, 3, 3]}),
             raw={"exception": zero_area_exc})
        offset = _crop_offset("tiny.png", [1, 1, 4, 4])
        scale_note = vt._build_scale_note(None, offset)
        assert scale_note and "cropped region" in scale_note, scale_note
        case("region_crop_success", {"image_url": "tiny.png", "question": "q", "region": [1, 1, 4, 4]},
             _vision_analyze({"image_url": "tiny.png", "question": "q", "region": [1, 1, 4, 4]}),
             raw={"analysis": _STUB_ANALYSIS, "scale_note": scale_note})
        case("png_heic_brand_no_decoder",
             {"image_url": "heic_brand.img", "question": "q"},
             _vision_analyze({"image_url": "heic_brand.img", "question": "q"}))
        case("png_avif_brand_no_decoder",
             {"image_url": "avif_brand.img", "question": "q"},
             _vision_analyze({"image_url": "avif_brand.img", "question": "q"}))
        # A BMP sniffs to image/bmp, which needs a Pillow re-encode the native
        # backend does not have. Pin the conversion to failure so the recorded
        # bytes are the generic no-converter shape the native handler always
        # takes for non-inline formats.
        with patch("PIL.Image.open", side_effect=OSError("pinned: no raster conversion available")):
            case("bmp_no_converter", {"image_url": "tiny.bmp", "question": "q"},
                 _vision_analyze({"image_url": "tiny.bmp", "question": "q"}))

    with _stub_vision_llm(exception=RuntimeError("402 insufficient credits")):
        case("llm_billing_error", {"image_url": "tiny.png", "question": "q"},
             _vision_analyze({"image_url": "tiny.png", "question": "q"}),
             raw={"exception": "402 insufficient credits"})
    with _stub_vision_llm(exception=RuntimeError("this model does not support image input")):
        case("llm_capability_error", {"image_url": "tiny.png", "question": "q"},
             _vision_analyze({"image_url": "tiny.png", "question": "q"}),
             raw={"exception": "this model does not support image input"})
    with _stub_vision_llm(exception=RuntimeError("invalid_request: image_url rejected")):
        case("llm_size_error", {"image_url": "tiny.png", "question": "q"},
             _vision_analyze({"image_url": "tiny.png", "question": "q"}),
             raw={"exception": "invalid_request: image_url rejected"})
    with _stub_vision_llm(exception=RuntimeError("connection reset by peer")):
        case("llm_generic_error", {"image_url": "tiny.png", "question": "q"},
             _vision_analyze({"image_url": "tiny.png", "question": "q"}),
             raw={"exception": "connection reset by peer"})
    with _stub_vision_llm(analysis=""):
        case("llm_empty_analysis", {"image_url": "tiny.png", "question": "q"},
             _vision_analyze({"image_url": "tiny.png", "question": "q"}),
             raw={"analysis": "", "scale_note": None})

    # The ingest cap (50 MB) is patched down for the recording: the guard
    # arithmetic and message bytes are real, only the threshold differs.
    with patch.object(imsrc, "_MAX_INGEST_BYTES", 16):
        payload = "A" * 30
        case("data_url_oversized", {"image_url": f"data:image/png;base64,{payload}", "question": "q"},
             _vision_analyze({"image_url": f"data:image/png;base64,{payload}", "question": "q"}))
    with patch.object(imsrc, "_MAX_HOST_READ_BYTES", 16):
        case("file_oversized", {"image_url": "big.png", "question": "q"},
             _vision_analyze({"image_url": "big.png", "question": "q"}))
    return cases


# ── python-only reference cases ──────────────────────────────────────────────


def _python_only_cases() -> list[dict]:
    cases: list[dict] = []

    def case(name: str, tool: str, args: dict, expected: str, why: str) -> None:
        cases.append({"name": name, "tool": tool, "args": args, "expected": expected, "why": why})

    with patch.object(buc, "_find_cli", lambda: None):
        case("harness_missing", "browser_exec", {"code": "print(1)"},
             _browser_exec({"code": "print(1)"}),
             "the native backend has no Python harness: a runner seam stands in "
             "for it, so this refusal is unreachable whenever a runner is wired")

    with _stub_harness():
        case("workspace_per_task_id", "browser_exec", {"code": "print(1)"},
             _browser_exec({"code": "print(1)"}, task_id="scrape task!"),
             "the native registry supplies no per-call task_id, so the workspace "
             "always derives from the default bucket (see task_id_safe_names)")

    with patch.object(vt, "_should_use_native_vision_fast_path", lambda: True):
        case("native_gate_missing_image_url", "vision_analyze", {"question": "q"},
             _vision_analyze({"question": "q"}),
             "the native fast-path gate is config plumbing the native backend "
             "does not have; its guard shape differs from the legacy one")
        case("native_gate_prep_error", "vision_analyze", {"image_url": "missing.png", "question": "q"},
             _vision_analyze({"image_url": "missing.png", "question": "q"}),
             "the native fast-path gate is treated as off; this is the gate-on "
             "shape of the same refusal (tool_error, not the analysis wrapper)")

    with _stub_vision_llm():
        case("bmp_converted_to_png", "vision_analyze", {"image_url": "tiny.bmp", "question": "q"},
             _vision_analyze({"image_url": "tiny.bmp", "question": "q"}),
             "BMP needs a Pillow re-encode to PNG; the native backend has no "
             "image converter and refuses instead")
        case("corrupt_png_rejected", "vision_analyze", {"image_url": "corrupt.png", "question": "q"},
             _vision_analyze({"image_url": "corrupt.png", "question": "q"}),
             "PNG deep verification runs Pillow's decode-verify; the native "
             "sniff is header-only and cannot reproduce the rejection")

    case("vault_preview_target", "browser_vault", {"action": "save_login", "target": "preview"},
         _vault({"action": "save_login", "target": "preview"}),
         "preview ops run against the Desktop in-app browser page backend, "
         "which the native backend does not have")

    return cases


# ── main ─────────────────────────────────────────────────────────────────────


def _vision_schema() -> dict:
    return dict(vt.VISION_ANALYZE_SCHEMA)


def _prepare_workdir() -> None:
    """The fixture input files the vision cases read (all inside the
    throwaway workdir, so no recorded message carries an absolute path)."""
    _write_workdir_files()
    (Path(_WORKDIR) / "heic_brand.img").write_bytes(_ftyp_brand_bytes(b"heic"))
    (Path(_WORKDIR) / "avif_brand.img").write_bytes(_ftyp_brand_bytes(b"avif"))
    from PIL import Image

    buf = io.BytesIO()
    Image.new("RGB", (8, 8), (180, 40, 40)).save(buf, format="BMP")
    (Path(_WORKDIR) / "tiny.bmp").write_bytes(buf.getvalue())
    (Path(_WORKDIR) / "corrupt.png").write_bytes(b"\x89PNG\r\n\x1a\nnot-really-a-png")


def main() -> None:
    _prepare_workdir()

    with _pin_vault_backends():
        schemas = _live_definitions()
        derivations = _derivations()
        cases = _browser_exec_cases() + _browser_vault_cases() + _vision_cases()
        python_only = _python_only_cases()

    # Every replayed case must be a JSON-object tool result (the registry's
    # contract), never a leaked traceback.
    for entry in cases:
        parsed = json.loads(entry["expected"])
        assert isinstance(parsed, dict), entry["name"]
        assert "Error analyzing" not in entry["expected"] or entry["tool"] == "vision_analyze", entry["name"]

    payload = {
        "meta": {
            "generator": "migration/gen_browser_vision_fixtures.py",
            "hermes_home": _HERMES_HOME,
            "workdir": _WORKDIR,
            "pinned_python": sys.version.split()[0],
            "notes": [
                "vision_analyze is absent from get_tool_definitions() in this scrubbed "
                "hermetic home (no aux vision client, no native fast path), so its schema "
                "is recorded from the VISION_ANALYZE_SCHEMA constant instead.",
                "vision_analyze handler bytes mirror the aux-router (legacy) path: the "
                "native fast-path gate is config plumbing the native backend does not "
                "have, so the gate is treated as off (gate-on shapes under python_only_cases).",
                "Sink payloads stand in for the harness subprocess / vision LLM seam; no "
                "subprocess, CDP, download or model call runs anywhere in this recording.",
                "browser_vault records the hermetic shape: empty local vault, no external "
                "managers (pinned off), no supervised browser session.",
                "browser_exec workspace values embed the recording HERMES_HOME; tests "
                "substitute meta.hermes_home with their own root before comparing.",
                "data-URL and file size caps are patched down for two cases (thresholds "
                "differ from production; guard arithmetic and message bytes are real).",
                "_code_url_verdict rows beyond code_url_verdict_default_hermetic are "
                "reference bytes for config states the native backend never has "
                "(cloud backend, hybrid provider, website policy).",
            ],
        },
        "schemas": schemas,
        "vision_schema": _vision_schema(),
        "derivations": derivations,
        "cases": cases,
        "python_only_cases": python_only,
    }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases, {len(python_only)} python-only, "
          f"{len(schemas)} live schemas + vision constant)")


if __name__ == "__main__":
    main()
