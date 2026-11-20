"""Record deterministic browser/desktop-UI tool outputs from the pinned Python for
the native-backend parity tests.

Nothing touches a real desktop pane, a live CDP endpoint, the projects DB or a
real ``~/.hermes``: a throwaway HERMES_HOME is installed before any Hermes import,
every credential env var is scrubbed, and every side-effecting seam is replaced
by a deterministic fake (a JSON-returning callback, a fake emitter, a fake
supervisor/store). The real Python handlers still run, so the recorded strings
are genuine tool results (key order, omission rules, json.dumps separators).

Schemas come from
``model_tools.get_tool_definitions(enabled_toolsets=["browser", "desktop_ui",
"project"], skip_tool_search_assembly=True)`` with ``check_fn`` probes forced
True for the recording only. Temp-home paths are normalized to ``<TMP>``.

Run with the pinned test python:
  <test python> migration/gen_desktop_ui_tools_fixtures.py
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

_HERMES_HOME = tempfile.mkdtemp(prefix="hermes_desktop_ui_fixture_")
os.environ["HERMES_HOME"] = _HERMES_HOME
for _key in (
    "OPENROUTER_API_KEY", "NOUS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY", "GROQ_API_KEY",
    "BROWSER_CDP_URL", "HERMES_SESSION_PLATFORM", "HERMES_DESKTOP",
    "HERMES_UI_SESSION_ID", "HERMES_SESSION_ID", "HERMES_KANBAN_TASK",
):
    os.environ.pop(_key, None)

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools  # noqa: E402
from hermes_constants import display_hermes_home  # noqa: E402
import tools.registry as registry_mod  # noqa: E402
from tools import desktop_ui  # noqa: E402
import tools.annotate_preview_tool as annotate  # noqa: E402
import tools.browser_cdp_tool as cdp  # noqa: E402
import tools.browser_dialog_tool as dialog  # noqa: E402
import tools.close_terminal_tool as close_term  # noqa: E402
import tools.drive_preview_tool as drive  # noqa: E402
import tools.focus_pane_tool as focus  # noqa: E402
import tools.preview_tool as preview  # noqa: E402
import tools.project_tools as project  # noqa: E402
import tools.read_terminal_tool as read_term  # noqa: E402
import tools.read_window_tool as read_window  # noqa: E402
import tools.set_theme_tool as theme  # noqa: E402
import tools.tip_tool as tip  # noqa: E402
import tools.tour_tool as tour  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "desktop_ui_tools.json"

TOOLS = (
    "browser_cdp", "browser_dialog", "annotate_preview", "close_terminal",
    "desktop_preview", "desktop_project", "drive_preview", "focus_pane",
    "gui_tour", "read_terminal", "read_window_below", "set_theme", "show_tip",
)
TOOLSETS = ["browser", "desktop_ui", "project"]

FLAT_UTF8 = "flat_utf8"    # json.dumps(x, ensure_ascii=False)
FLAT_ASCII = "flat_ascii"  # json.dumps(x)  (default ensure_ascii=True)
SERIALIZATION = {
    "browser_cdp": FLAT_UTF8,
    "browser_dialog": FLAT_ASCII,
    "annotate_preview": FLAT_UTF8,
    "close_terminal": FLAT_UTF8,
    "desktop_preview": FLAT_UTF8,
    "desktop_project": FLAT_ASCII,
    "drive_preview": FLAT_UTF8,
    "focus_pane": FLAT_UTF8,
    "gui_tour": FLAT_UTF8,
    "read_terminal": FLAT_UTF8,
    "read_window_below": FLAT_UTF8,
    "set_theme": FLAT_UTF8,
    "show_tip": FLAT_UTF8,
}


# ── deterministic fakes for the injected desktop bridge ──────────────────────


def _json_cb(value):
    """A bridge callback that answers with a JSON string (passthrough_json path)."""
    def _cb(payload):
        _json_cb.last = payload
        return json.dumps(value, ensure_ascii=False)
    return _cb


def _json_kwargs_cb(value):
    """A bridge callback invoked with keyword arguments (read_pane path)."""
    def _cb(**kwargs):
        _json_kwargs_cb.last = kwargs
        return json.dumps(value, ensure_ascii=False)
    return _cb


class _Emit:
    def __init__(self, ok=True):
        self.ok = ok
        self.calls = []

    def __call__(self, event, payload):
        self.calls.append((event, payload))
        return self.ok


# ── cases ─────────────────────────────────────────────────────────────────────


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(name, tool, args, expected, raw, *, local=False):
        cases.append({
            "name": name,
            "tool": tool,
            "args": args,
            "expected": expected,
            # None means the Python handler refused locally before reaching the
            # bridge; the native handler reproduces it from the arguments.
            "backend_result": None if local else raw,
            "serialization": SERIALIZATION[tool],
        })

    # ── browser_cdp ──────────────────────────────────────────────────────────
    def _cdp_patched(result):
        return patch.multiple(
            cdp, _WS_AVAILABLE=True,
            _resolve_cdp_endpoint=lambda: "ws://127.0.0.1:9222/devtools/browser/x",
            _browser_cdp_private_guard=lambda **kw: None,
            _run_async=lambda coro: (coro.close() or result),
        )

    with _cdp_patched({"targetInfos": [{"targetId": "T1", "type": "page"}]}):
        raw = cdp.browser_cdp(method="Target.getTargets", params={})
    parsed = json.loads(raw)
    add("cdp_targets", "browser_cdp", {"method": "Target.getTargets", "params": {}},
        raw, parsed["result"])
    eval_result = {"result": {"type": "string", "value": "Example"}}
    with _cdp_patched(eval_result):
        raw2 = cdp.browser_cdp(method="Runtime.evaluate",
                               params={"expression": "document.title", "returnByValue": True},
                               target_id="T1")
    parsed2 = json.loads(raw2)
    add("cdp_eval_target", "browser_cdp",
        {"method": "Runtime.evaluate", "params": {"expression": "document.title", "returnByValue": True},
         "target_id": "T1"},
        raw2, parsed2["result"])
    add("cdp_no_method", "browser_cdp", {"method": ""},
        cdp.browser_cdp(method=""), None, local=True)
    # The bridge seam owns endpoint resolution: it answers with the refusal
    # message string when no CDP endpoint is attached; the handler wraps it
    # with cdp_docs exactly as Python's tool_error call does.
    no_endpoint_msg = (
        "No CDP endpoint is available. Run '/browser connect' to attach to a running Chrome, "
        "Brave, Chromium, or Edge browser, or set 'browser.cdp_url' in config.yaml."
    )
    with patch.object(cdp, "_WS_AVAILABLE", True), patch.object(cdp, "_resolve_cdp_endpoint", lambda: ""):
        add("cdp_no_endpoint", "browser_cdp", {"method": "Target.getTargets"},
            cdp.browser_cdp(method="Target.getTargets"), no_endpoint_msg)

    # ── browser_dialog ───────────────────────────────────────────────────────
    class _Supervisor:
        def __init__(self, result):
            self.result = result

        def respond_to_dialog(self, **kw):
            return self.result

    with patch.object(dialog.SUPERVISOR_REGISTRY, "get", lambda tid: _Supervisor(
            {"ok": True, "dialog": {"type": "confirm", "message": "Sure?"}})):
        add("dialog_accept", "browser_dialog", {"action": "accept"},
            dialog.browser_dialog(action="accept"),
            {"ok": True, "dialog": {"type": "confirm", "message": "Sure?"}})
    with patch.object(dialog.SUPERVISOR_REGISTRY, "get", lambda tid: _Supervisor({"ok": True})):
        add("dialog_dismiss", "browser_dialog", {"action": "dismiss", "prompt_text": "x"},
            dialog.browser_dialog(action="dismiss", prompt_text="x"), {"ok": True})
    with patch.object(dialog.SUPERVISOR_REGISTRY, "get", lambda tid: None):
        add("dialog_no_supervisor", "browser_dialog", {"action": "accept"},
            dialog.browser_dialog(action="accept"),
            {"ok": False, "error": (
                "No CDP supervisor is attached to this task: no browser session has been "
                "started yet. Call browser_exec or /browser connect first.")})

    # ── annotate_preview ─────────────────────────────────────────────────────
    ann = {"success": True, "action": "pin", "annotated": 1}
    add("annotate_add", "annotate_preview", {"action": "add", "ref": "btn-sign-in", "label": "login"},
        annotate.annotate_preview_tool(action="add", ref="btn-sign-in", label="login", callback=_json_cb(ann)),
        ann)
    hold = {"success": True, "action": "hold", "annotated": 12}
    add("annotate_hold", "annotate_preview", {"action": "hold"},
        annotate.annotate_preview_tool(action="hold", callback=_json_cb(hold)), hold)
    add("annotate_bad_action", "annotate_preview", {"action": "nope"},
        annotate.annotate_preview_tool(action="nope", callback=_json_cb(ann)), None, local=True)
    add("annotate_missing_target", "annotate_preview", {"action": "add"},
        annotate.annotate_preview_tool(action="add", callback=_json_cb(ann)), None, local=True)
    add("annotate_no_window", "annotate_preview", {"action": "add", "ref": "x"},
        annotate.annotate_preview_tool(action="add", ref="x", callback=lambda p: ""), "")

    # ── close_terminal ───────────────────────────────────────────────────────
    close_raw = {"success": True, "closed": "proc_abc123"}
    with patch.object(close_term.process_registry, "request_close_terminal", lambda pid: close_raw):
        add("close_ok", "close_terminal", {"process_id": "proc_abc123"},
            close_term.close_terminal_tool("proc_abc123"), close_raw)
    miss = {"success": False, "error": "No background process proc_missing"}
    with patch.object(close_term.process_registry, "request_close_terminal", lambda pid: miss):
        add("close_missing", "close_terminal", {"process_id": "proc_missing"},
            close_term.close_terminal_tool("proc_missing"), miss)
    add("close_empty", "close_terminal", {"process_id": "  "},
        close_term.close_terminal_tool("  "), None, local=True)

    # ── desktop_preview ──────────────────────────────────────────────────────
    emit_ok = _Emit(True)
    with patch.object(desktop_ui, "emit", emit_ok):
        add("preview_open", "desktop_preview", {"action": "open", "url": "www.cnn.com", "label": "news"},
            preview._handle_preview({"action": "open", "url": "www.cnn.com", "label": "news"}), True)
    with patch.object(desktop_ui, "emit", _Emit(True)):
        add("preview_close", "desktop_preview", {"action": "close", "url": "https://www.cnn.com"},
            preview._handle_preview({"action": "close", "url": "https://www.cnn.com"}), True)
    add("preview_read_refusal", "desktop_preview", {"action": "read"},
        preview._handle_preview({"action": "read"}), None, local=True)
    add("preview_bad_action", "desktop_preview", {"action": "nope"},
        preview._handle_preview({"action": "nope"}), None, local=True)
    with patch.object(desktop_ui, "emit", _Emit(False)):
        add("preview_no_desktop", "desktop_preview", {"action": "open", "url": "https://example.test"},
            preview._handle_preview({"action": "open", "url": "https://example.test"}), False)

    # ── desktop_project ──────────────────────────────────────────────────────
    list_raw = {
        "active_id": "prj_2",
        "projects": [
            {"id": "prj_1", "slug": "hermes", "name": "Hermes", "primary_path": "/work/hermes", "active": False},
            {"id": "prj_2", "slug": "demo", "name": "Demo", "primary_path": str(Path(_HERMES_HOME) / "demo"), "active": True},
        ],
    }
    created_raw = {"success": True, "id": "prj_3", "slug": "newapp", "name": "New App",
                   "primary_path": str(Path(_HERMES_HOME) / "newapp")}
    switch_raw = {"success": True, "id": "prj_1", "slug": "hermes", "name": "Hermes",
                  "primary_path": "/work/hermes"}
    with patch.object(project, "_ACTIONS", {
        "list": lambda args, tid: json.dumps(list_raw),
        "create": lambda args, tid: (json.dumps({"success": False, "error": "name is required"})
                                     if not (args.get("name") or "").strip() else json.dumps(created_raw)),
        "switch": lambda args, tid: (json.dumps({"success": False,
                                                  "error": f"no project matching '{args.get('name', '')}'"})
                                     if (args.get("name") or "") != "hermes" else json.dumps(switch_raw)),
    }):
        add("project_list", "desktop_project", {"action": "list"},
            project._handle_project({"action": "list"}), list_raw)
        add("project_create", "desktop_project", {"action": "create", "name": "New App"},
            project._handle_project({"action": "create", "name": "New App"}), created_raw)
        add("project_switch_missing", "desktop_project", {"action": "switch", "name": "ghost"},
            project._handle_project({"action": "switch", "name": "ghost"}),
            {"success": False, "error": "no project matching 'ghost'"})
    add("project_bad_action", "desktop_project", {"action": "nope"},
        project._handle_project({"action": "nope"}), None, local=True)

    # ── drive_preview ────────────────────────────────────────────────────────
    elems = {"success": True, "added": [{"ref": "btn-sign-in", "role": "button", "label": "Sign in"}]}
    add("drive_elements", "drive_preview", {"action": "elements", "max": 20},
        drive.drive_preview_tool(action="elements", limit=20, callback=_json_cb(elems)), elems)
    clicked = {"success": True, "clicked": "btn-sign-in"}
    add("drive_click", "drive_preview", {"action": "click", "ref": "btn-sign-in"},
        drive.drive_preview_tool(action="click", ref="btn-sign-in", callback=_json_cb(clicked)), clicked)
    add("drive_bad_action", "drive_preview", {"action": "nope"},
        drive.drive_preview_tool(action="nope", callback=_json_cb(elems)), None, local=True)
    add("drive_click_no_target", "drive_preview", {"action": "click"},
        drive.drive_preview_tool(action="click", callback=_json_cb(elems)), None, local=True)
    add("drive_no_window", "drive_preview", {"action": "click", "ref": "x"},
        drive.drive_preview_tool(action="click", ref="x", callback=lambda p: ""), "")

    # ── focus_pane ───────────────────────────────────────────────────────────
    with patch.object(desktop_ui, "emit", _Emit(True)):
        add("focus_ok", "focus_pane", {"pane": "TERMINAL"},
            focus.focus_pane_tool("TERMINAL"), True)
    with patch.object(desktop_ui, "emit", _Emit(False)):
        add("focus_no_desktop", "focus_pane", {"pane": "files"},
            focus.focus_pane_tool("files"), False)
    add("focus_bad_pane", "focus_pane", {"pane": "nope"},
        focus.focus_pane_tool("nope"), None, local=True)

    # ── gui_tour ─────────────────────────────────────────────────────────────
    targets = {"success": True, "targets": [{"selector": "[data-tour=chat]", "stable": True}]}
    add("tour_targets", "gui_tour", {"action": "targets"},
        tour.tour_tool(action="targets", callback=_json_cb(targets)), targets)
    shown = {"success": True, "matched": True, "step": 1}
    add("tour_show", "gui_tour", {"action": "show", "selector": "[data-tour=chat]", "title": "Chat"},
        tour.tour_tool(action="show", selector="[data-tour=chat]", title="Chat", callback=_json_cb(shown)),
        shown)
    add("tour_bad_action", "gui_tour", {"action": "nope"},
        tour.tour_tool(action="nope", callback=_json_cb(targets)), None, local=True)
    add("tour_show_empty", "gui_tour", {"action": "show"},
        tour.tour_tool(action="show", callback=_json_cb(targets)), None, local=True)
    add("tour_no_window", "gui_tour", {"action": "targets"},
        tour.tour_tool(action="targets", callback=lambda p: ""), "")

    # ── read_terminal ────────────────────────────────────────────────────────
    term = {"total_lines": 120, "start": 0, "end": 24, "viewport_rows": 24,
            "cursor_row": 5, "text": "$ echo hi\nhi\n"}
    add("read_terminal_page", "read_terminal", {"start_line": -3, "count": 24},
        read_term.read_terminal_tool(start_line=-3, count=24, callback=_json_kwargs_cb(term)), term)
    add("read_terminal_default", "read_terminal", {},
        read_term.read_terminal_tool(callback=_json_kwargs_cb(term)), term)
    add("read_terminal_bad_int", "read_terminal", {"start_line": "x"},
        read_term.read_terminal_tool(start_line="x", callback=_json_kwargs_cb(term)), None, local=True)
    add("read_terminal_no_pane", "read_terminal", {},
        read_term.read_terminal_tool(callback=lambda **kw: ""), "")

    # ── read_window_below ────────────────────────────────────────────────────
    win = {"window": {"app": "Code", "title": "main.py", "bounds": [0, 0, 800, 600], "id": 42},
           "frontmost": True, "platform": "darwin"}
    add("window_ok", "read_window_below", {},
        read_window.read_window_below_tool(callback=_json_kwargs_cb(win)), win)
    add("window_empty", "read_window_below", {},
        read_window.read_window_below_tool(callback=_json_kwargs_cb({})), {})
    add("window_no_answer", "read_window_below", {},
        read_window.read_window_below_tool(callback=lambda **kw: ""), "")

    # ── set_theme ────────────────────────────────────────────────────────────
    applied = {"success": True, "accent": "violet", "mode": "dark"}
    add("theme_apply", "set_theme", {"accent": " violet ", "mode": "dark"},
        theme.set_theme_tool(accent=" violet ", mode="dark", callback=lambda values: applied), applied)
    picked = {"success": True, "picker": "accent", "chosen": "cyan"}
    add("theme_picker", "set_theme", {"picker": "accent"},
        theme.set_theme_tool(picker="accent", callback=lambda values: picked), picked)
    add("theme_bad_mode", "set_theme", {"mode": "neon"},
        theme.set_theme_tool(mode="neon", callback=lambda values: applied), None, local=True)
    add("theme_bad_accent", "set_theme", {"accent": "chartreuse"},
        theme.set_theme_tool(accent="chartreuse", callback=lambda values: applied), None, local=True)

    # ── show_tip ─────────────────────────────────────────────────────────────
    with patch.object(desktop_ui, "emit", _Emit(True)):
        add("tip_ok", "show_tip", {"text": "This is the chat", "selector": "[data-tour=chat]"},
            tip.tip_tool(text="This is the chat", selector="[data-tour=chat]"), True)
    with patch.object(desktop_ui, "emit", _Emit(False)):
        add("tip_no_desktop", "show_tip", {"text": "hi", "selector": "#x"},
            tip.tip_tool(text="hi", selector="#x"), False)
    add("tip_empty_text", "show_tip", {"text": "  ", "selector": "#x"},
        tip.tip_tool(text="  ", selector="#x"), None, local=True)

    return cases


def _normalize(value):
    if isinstance(value, str):
        display_home = display_hermes_home()
        for spelling in (
            _HERMES_HOME, _HERMES_HOME.replace("\\", "\\\\"),
            _HERMES_HOME.replace("\\", "/"), display_home,
            display_home.replace("\\", "\\\\"),
        ):
            value = value.replace(spelling, "<TMP>")
        return value
    if isinstance(value, list):
        return [_normalize(item) for item in value]
    if isinstance(value, dict):
        return {key: _normalize(item) for key, item in value.items()}
    return value


def _schemas() -> dict:
    defs = model_tools.get_tool_definitions(
        enabled_toolsets=TOOLSETS, skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {item["name"]: item for item in functions if item["name"] in TOOLS}
    miss = set(TOOLS) - set(schemas)
    if miss:
        raise AssertionError(f"missing schemas for {sorted(miss)}")
    return _normalize(schemas)


def main() -> None:
    with patch.object(registry_mod, "_call_check_fn", lambda fn, **kw: True):
        schemas = _schemas()
        cases = _cases()
    cases = _normalize(cases)
    doc = {
        "schemas": schemas,
        "cases": cases,
        "meta": {
            "toolsets": TOOLSETS,
            "check_fn_forced_true": True,
            "temp_home_normalized_to": "<TMP>",
            "ported": {
                tool: "exact schema + local validation + injected bridge result (PARTIAL: no live "
                      "CDP endpoint / desktop bridge / projects DB in the native backend)"
                for tool in TOOLS
            },
        },
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
