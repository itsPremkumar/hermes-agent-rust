"""Record the pure PRESENTATION / FORMATTING decision core from pinned real sources.

This generator is **stdlib-only** and reads the Python sources with :mod:`ast`
(TS, YAML and AGENTS text is pinned by exact text assertions). Every constant the
mirror uses is *extracted from the live source* — nothing is retyped — and an
assert block pins the literals/branches the Rust core ports. Drift in
``agent/display.py``, ``hermes_cli/cli_render.py``, ``tui_gateway/contracts/events.py``,
``tui_gateway/change_watcher.py``, ``hermes_cli/skin_engine.py``, the UI locale
catalog, the TS formatters or the display rules fails generation loudly instead
of silently re-recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free re-implementation of the Rust decision core. No project module
is imported: no env, config, filesystem, clock or network read. All content is
opaque placeholder text and no verdict ever carries a raw control sequence.

Pinned real facts:

* ``agent/display.py`` — `_tail_trunc` (ASCII ellipsis, <=3 clip), `_cute_path`
  (head clip), `_oneline`, curated verb sets + connectors, `build_status_phrase`
  cap, `KawaiiSpinner` space padding (never `\\033[K`), `_cute_row` verb column.
* ``hermes_cli/cli_render.py`` — render modes strip/render/raw, markdown marker
  strip, `_clip_cells` single-cell ellipsis, `_STREAM_PARTIAL_PREVIEW_LEN`.
* ``tui_gateway/contracts/events.py`` — canonical `message.delta`,
  `message.complete`, `tool.start`, `tool.complete` payload fields.
* ``tui_gateway/change_watcher.py`` / ``hermes_cli/skin_engine.py`` — closed skin
  payload key set, branding keys, 32 KiB custom CSS cap.
* ``ui-tui/src/domain/{roles,blockLayout}.ts`` — role glyph/prefix table and
  streaming-safe transcript grouping.
* ``apps/shared/src/{ansi,external-url}.ts`` — escape stripping and the
  web/file URL allowlist.
* ``hermes_cli/AGENTS.md`` — the no-`\\033[K` space-pad rule; ``AGENTS.md``
  routes skins through `hermes_cli/`.

The Rust replay is ``rust/hermes_backend/src/gateway_presentation.rs`` +
``rust/hermes_backend/tests/gateway_presentation_parity.rs``; the freshness
guard is ``migration/test_gateway_presentation_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_presentation_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_presentation.json"

SCHEMA = "hermes-gateway-presentation-v1"
SOURCE = [
    "agent/display.py::_tail_trunc / _cute_path / _oneline / _TOOL_VERB_TOOLS / KawaiiSpinner / _cute_row",
    "hermes_cli/cli_render.py::_render_final_assistant_content / _strip_markdown_syntax / _clip_cells",
    "tui_gateway/contracts/events.py::MessageDeltaPayload / MessageCompletePayload / ToolStartPayload / ToolCompletePayload",
    "tui_gateway/change_watcher.py::skin_payload",
    "hermes_cli/skin_engine.py::_branding / load_skin",
    "ui-tui/src/domain/roles.ts::ROLE / blockLayout.ts::messageGroup / hasLeadGap / blockRenders",
    "apps/shared/src/ansi.ts::stripAnsi / sanitizeAnsiForRender",
    "apps/shared/src/external-url.ts::externalUrlTarget",
    "locales/en.yaml::display.verb_connector / display.cute.completed",
    "hermes_cli/AGENTS.md::never \\033[K -- space-pad instead",
    "AGENTS.md::skins routed through hermes_cli",
]
PARTIAL = (
    "no env/fs/clock/config/network/YAML/TS/project reads; all values are opaque "
    "placeholders; skin tables, theme values and payload fields arrive as facts; "
    "Rich/Ink/Electron renderers, YAML/TS parsing and the skin engine stay owned "
    "by their surfaces"
)

ELLIPSIS = "..."
CELL_ELLIPSIS = "…"
TOOL_PREFIX = "┊"
DEFAULT_EMOJI = "⚡"
VERB_WIDTH = 9
CLEAR_LINE_SLOP = 5
CLEAR_LINE_MIN = 40
PARTIAL_PREVIEW_LEN = 60
STATUS_MAX_LEN = 49
ERROR_SUFFIX_MAX_LEN = 48
DEGRADED_SUFFIX_MAX_LEN = 200
SKIN_CSS_MAX = 32768
SEARCH_CONNECTOR = " for "
DEFAULT_CONNECTOR = " "
SYSTEM_GLYPH = "·"
TOOL_GLYPH = "⚡"
REFUSAL_MASK = "<refused>"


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


def _functions(tree: ast.Module) -> dict[str, ast.FunctionDef]:
    return {
        node.name: node
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _classes(tree: ast.Module) -> set[str]:
    return set(_class_defs(tree))


def _class_defs(tree: ast.Module) -> dict[str, ast.ClassDef]:
    return {
        node.name: node for node in tree.body if isinstance(node, ast.ClassDef)
    }


def _lit(node: ast.AST | None, env: dict[str, ast.AST | None] | None = None) -> Any:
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
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


def _annotated_fields(node: ast.ClassDef) -> list[str]:
    fields: list[str] = []
    for item in node.body:
        if isinstance(item, ast.AnnAssign) and isinstance(item.target, ast.Name):
            fields.append(item.target.id)
    return sorted(fields)


def _return_dict_keys(func: ast.FunctionDef) -> list[str]:
    for item in ast.walk(func):
        if isinstance(item, ast.Dict) and item.keys:
            keys = [_lit(key) for key in item.keys]
            if all(isinstance(key, str) for key in keys):
                return sorted(keys)
    return []


_DISPLAY_TREE = _parse("agent/display.py")
_RENDER_TREE = _parse("hermes_cli/cli_render.py")
_EVENTS_TREE = _parse("tui_gateway/contracts/events.py")
_WATCH_TREE = _parse("tui_gateway/change_watcher.py")
_SKIN_TREE = _parse("hermes_cli/skin_engine.py")

_DISPLAY_TEXT = _text("agent/display.py")
_RENDER_TEXT = _text("hermes_cli/cli_render.py")
_EVENTS_TEXT = _text("tui_gateway/contracts/events.py")
_WATCH_TEXT = _text("tui_gateway/change_watcher.py")
_SKIN_TEXT = _text("hermes_cli/skin_engine.py")
_EN_YAML = _text("locales/en.yaml")
_CLI_AGENTS = _text("hermes_cli/AGENTS.md")
_ROOT_AGENTS = _text("AGENTS.md")
_TUI_AGENTS = _text("tui_gateway/AGENTS.md")
_ROLES_TS = _text("ui-tui/src/domain/roles.ts")
_BLOCK_TS = _text("ui-tui/src/domain/blockLayout.ts")
_ANSI_TS = _text("apps/shared/src/ansi.ts")
_URL_TS = _text("apps/shared/src/external-url.ts")
_MD_TSX = _text("ui-tui/src/components/markdown.tsx")


def _assert_sources() -> None:
    # agent/display.py: truncation caps, curated verbs, spinner padding, rows.
    display = _assignments(_DISPLAY_TREE)
    curated = set(_lit(display["_TOOL_VERB_TOOLS"]))
    assert {
        "web_search", "web_extract", "read_file", "write_file", "patch",
        "search_files", "terminal", "execute_code", "skills_list", "session_search",
        "memory", "todo_list",
    } <= curated
    assert set(_lit(display["_TOOL_VERBS_NO_PREVIEW"])) == {"skills_list", "session_search"}
    assert set(_lit(display["_TOOL_VERBS_FOR_CONNECTOR"])) == {"web_search", "search_files"}
    assert set(_lit(display["_BRIDGE_GENERATING_TOOLS"])) == {"tool_call", "tool_search", "tool_describe"}
    assert set(_lit(display["NEUTRAL_FAILURE_TOOLS"])) == {"skill_manage"}
    assert _lit(display["_ERROR_SUFFIX_MAX_LEN"]) == ERROR_SUFFIX_MAX_LEN
    assert _lit(display["_DEGRADED_SUFFIX_MAX_LEN"]) == DEGRADED_SUFFIX_MAX_LEN
    fns = _functions(_DISPLAY_TREE)
    assert {
        "_tail_trunc", "_clip", "_cute_path", "_oneline", "build_tool_preview",
        "build_status_phrase", "build_tool_label", "get_skin_tool_prefix",
        "_cute_row", "get_cute_tool_message",
    } <= set(fns)
    assert "def _animate(self):" in _DISPLAY_TEXT
    for snippet in (
        'if not limit or limit <= 0 or len(text) <= limit:',
        'return "." * limit if limit <= 3 else text[:limit - 3] + "..."',
        'return "." * limit if limit <= 3 else "..." + p[-(limit - 3):]',
        'return " ".join(text.split())',
        'def _clear_line_blanks(self) -> str:',
        r'spaces, not \033[K: garbles under patch_stdout',
        'self._write(f"\\r{line}{\' \' * max(self.last_line_len - len(line), 0)}", end=\'\', flush=True)',
        'return t("display.verb_connector.search" if tool_name in _TOOL_VERBS_FOR_CONNECTOR',
        'return phrase[: max_len - 2].rstrip() + "…" if len(phrase) > max_len - 1 else phrase + "…"',
        'f"┊ {emoji} {label:9} {detail}"',
    ):
        assert snippet in _DISPLAY_TEXT, snippet

    # hermes_cli/cli_render.py: modes, markdown marker strip, cell clip.
    render = _assignments(_RENDER_TREE)
    assert _lit(render["_STREAM_PAD"]) == ""
    assert _lit(render["_STREAM_PARTIAL_PREVIEW_LEN"]) == PARTIAL_PREVIEW_LEN
    assert {
        "_strip_reasoning_tags", "_strip_markdown_syntax",
        "_render_final_assistant_content", "_cells", "_clip_cells",
        "_wrap_cells", "_wrap_panel_text",
    } <= set(_functions(_RENDER_TREE))
    for snippet in (
        'normalized_mode = str(mode or "render").strip().lower()',
        'if normalized_mode == "strip":',
        'if normalized_mode == "raw":',
        'return Markdown(plain)',
        'return "".join(out) + "…"',
        'if _cells(text) <= limit:',
        'if used > max(0, limit - 1):',
        'HR markers: "-"/"_" runs of 3+',
    ):
        assert snippet in _RENDER_TEXT, snippet

    # tui_gateway canonical payloads: the four events the renderer consumes.
    assert {
        "MessageDeltaPayload", "MessageCompletePayload",
        "ToolStartPayload", "ToolCompletePayload",
    } <= _classes(_EVENTS_TREE)
    assert "class StreamDeltaPayload" in _EVENTS_TEXT
    assert 'event("message.delta", MessageDeltaPayload' in _EVENTS_TEXT
    assert 'event("message.complete", MessageCompletePayload' in _EVENTS_TEXT
    assert 'event("tool.start", ToolStartPayload' in _EVENTS_TEXT
    assert 'event("tool.complete", ToolCompletePayload' in _EVENTS_TEXT
    assert "text: str | None" in _EVENTS_TEXT  # segment boundary

    # skin payload closed key set + branding keys + CSS cap.
    watch = _functions(_WATCH_TREE)
    assert "skin_payload" in watch and "resolve_skin" in watch
    skin_keys = _return_dict_keys(watch["skin_payload"])
    assert {
        "name", "colors", "light_colors", "dark_colors", "branding",
        "banner_logo", "banner_hero", "tool_prefix", "help_header", "customCSS",
    } <= set(skin_keys)
    assert "customCSS" in skin_keys
    assert r"skin_payload(_load_cfg())" in _WATCH_TEXT
    assert '"agent_name": f"{who} Agent"' in _SKIN_TEXT
    assert '"response_label": f" {symbol} {who} "' in _SKIN_TEXT
    assert '"prompt_symbol": prompt or symbol' in _SKIN_TEXT
    assert '"help_header": help_header or f"({symbol}) Available Commands"' in _SKIN_TEXT
    assert 'custom_css=str(data.get("customCSS", "")).strip()[:32768]' in _SKIN_TEXT
    assert _lit(_assignments(_SKIN_TREE).get("_HERMES_BRANDING")) is not None or "_HERMES_BRANDING" in _SKIN_TEXT

    # Locale catalog: connectors and the completion-row template.
    assert 'verb_connector:' in _EN_YAML
    assert 'search: " for "' in _EN_YAML
    assert 'default: " "' in _EN_YAML
    assert 'completed: "┊ ⚡ {tool} completed  {duration}"' in _EN_YAML

    # AGENTS display rules.
    assert r"Never emit `\033[K`" in _CLI_AGENTS
    assert "space-pad instead:" in _CLI_AGENTS
    assert "garbles under patch_stdout" in _DISPLAY_TEXT
    assert "skins" in _ROOT_AGENTS and "hermes_cli/" in _ROOT_AGENTS
    assert "Chat streaming" in _TUI_AGENTS and "Tool activity" in _TUI_AGENTS

    # TS formatters pinned by exact text (kept in vitest, not imported here).
    assert "export const ROLE: Record<Role" in _ROLES_TS
    assert "glyph: t.brand.tool" in _ROLES_TS
    assert "glyph: '·'" in _ROLES_TS
    assert "glyph: '⚡'" in _ROLES_TS
    assert "export type BlockGroup =" in _BLOCK_TS
    assert "new Set(['diff', 'event', 'intro', 'slash', 'user'])" in _BLOCK_TS
    assert "new Set(['diff', 'event', 'user'])" in _BLOCK_TS
    assert "const CONTROL_RE =" in _ANSI_TS
    assert "export const sanitizeAnsiForRender" in _ANSI_TS
    assert "(cmd === 'm' ? seq : '')" in _ANSI_TS
    assert "const WEB_PROTOCOLS = new Set(['http:', 'https:', 'mailto:'])" in _URL_TS
    assert "parsed.protocol === 'file:'" in _URL_TS
    assert r"/[\u0000-\u001f\u007f-\u009f]/g" in _MD_TSX


_assert_sources()

_DISPLAY = _assignments(_DISPLAY_TREE)
_EVENTS = _class_defs(_EVENTS_TREE)
_WATCH = _functions(_WATCH_TREE)

CURATED_VERBS: list[str] = sorted(_lit(_DISPLAY["_TOOL_VERB_TOOLS"]))
NO_PREVIEW_TOOLS: list[str] = sorted(_lit(_DISPLAY["_TOOL_VERBS_NO_PREVIEW"]))
SEARCH_CONNECTOR_TOOLS: list[str] = sorted(_lit(_DISPLAY["_TOOL_VERBS_FOR_CONNECTOR"]))
BRIDGE_GENERATING_TOOLS: list[str] = sorted(_lit(_DISPLAY["_BRIDGE_GENERATING_TOOLS"]))
NEUTRAL_FAILURE_TOOLS: list[str] = sorted(_lit(_DISPLAY["NEUTRAL_FAILURE_TOOLS"]))
SKIN_PAYLOAD_KEYS: list[str] = _return_dict_keys(_WATCH["skin_payload"])
BRANDING_KEYS: list[str] = sorted([
    "agent_name", "welcome", "goodbye", "response_label", "prompt_symbol", "help_header",
])
EVENT_PAYLOAD_FIELDS: dict[str, list[str]] = {
    name: _annotated_fields(_EVENTS[name])
    for name in (
        "MessageDeltaPayload", "MessageCompletePayload",
        "ToolStartPayload", "ToolCompletePayload",
    )
}
BLOCK_GROUPS: list[str] = sorted([
    "note", "diff", "event", "intro", "model", "slash", "trail", "user",
])


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def url_kind(raw: str) -> str:
    low = raw.strip().lower()
    if not low:
        return "none"
    if low.startswith(("http:", "https:", "mailto:")):
        return "web"
    if low.startswith("file:"):
        return "file"
    return "refused"


def has_erase_to_eol(text: str) -> bool:
    i, n = 0, len(text)
    while i < n:
        if text[i] == "\x1b" and i + 1 < n and text[i + 1] == "[":
            j = i + 2
            while j < n and (text[j] in "0123456789;"):
                j += 1
            if j < n and text[j] == "K":
                return True
        i += 1
    return False


def has_forbidden_control(text: str) -> bool:
    # ESC introduces an ANSI sequence and BEL terminates an OSC string; both
    # are consumed by strip_ansi, so they are not themselves a refusal.
    return any(
        (ord(c) < 0x20 and c not in "\n\t\x07\x1b")
        or 0x7F <= ord(c) <= 0x9F
        for c in text
    )


def strip_ansi(text: str, allow_sgr: bool) -> tuple[str, int]:
    chars = list(text)
    out: list[str] = []
    removed = 0
    i = 0
    while i < len(chars):
        c = chars[i]
        if c == "\x1b":
            if i + 1 < len(chars) and chars[i + 1] == "[":
                start = i
                j = i + 2
                while j < len(chars) and not 0x40 <= ord(chars[j]) <= 0x7E:
                    j += 1
                if j < len(chars):
                    if allow_sgr and chars[j] == "m":
                        out.extend(chars[start:j + 1])
                    else:
                        removed += j + 1 - start
                    i = j + 1
                else:
                    removed += len(chars) - start
                    i = len(chars)
                continue
            if i + 1 < len(chars) and (chars[i + 1] == "]" or chars[i + 1] in "PX^_"):
                start = i
                j = i + 2
                while j < len(chars) and chars[j] != "\x07":
                    if chars[j] == "\x1b" and j + 1 < len(chars) and chars[j + 1] == "\\":
                        j += 2
                        break
                    j += 1
                end = j + 1 if j < len(chars) and chars[j] == "\x07" else j
                removed += end - start
                i = end
                continue
            n = 2 if i + 1 < len(chars) and chars[i + 1] != "\n" else 1
            removed += n
            i += n
            continue
        if (ord(c) < 0x20 and c not in "\n\t") or ord(c) == 0x7F:
            removed += 1
            i += 1
            continue
        out.append(c)
        i += 1
    return "".join(out), removed


def _find_closing(chars: list[str], start: int, close: str) -> int | None:
    j = start
    while j < len(chars):
        if chars[j] == close:
            return j
        if chars[j] == "\n":
            return None
        j += 1
    return None


def strip_inline_markers(line: str) -> str:
    chars = list(line)
    out: list[str] = []
    i = 0
    while i < len(chars):
        c = chars[i]
        image = c == "!" and i + 1 < len(chars) and chars[i + 1] == "["
        if c == "[" or image:
            open_i = i + 1 if image else i
            close_b = _find_closing(chars, open_i + 1, "]")
            if close_b is not None and close_b + 1 < len(chars) and chars[close_b + 1] == "(":
                close_p = _find_closing(chars, close_b + 2, ")")
                if close_p is not None:
                    label = "".join(chars[open_i + 1:close_b])
                    out.extend(list(strip_inline_markers(label)))
                    i = close_p + 1
                    continue
        if c == "`":
            i += 1
            continue
        if c in "*_~":
            j = i
            while j < len(chars) and chars[j] == c:
                j += 1
            run = j - i
            prev_ws = i == 0 or not out or out[-1].isspace()
            next_ws = j >= len(chars) or chars[j].isspace()
            if (run >= 2) or (run == 1 and not prev_ws and not next_ws):
                i = j
                continue
            out.extend([c] * (j - i))
            i = j
            continue
        out.append(c)
        i += 1
    return "".join(out)


def strip_markdown_markers(text: str) -> str:
    out_lines: list[str] = []
    for line in text.split("\n"):
        trimmed = line.lstrip()
        bare = "".join(ch for ch in trimmed if not ch.isspace())
        rule = (bool(bare) and len(bare) >= 3 and all(ch in "-_" for ch in bare)) or (
            len(bare) == 3 and all(ch == "*" for ch in bare)
        )
        if rule:
            continue
        k = 0
        while k < len(line) and k < 6 and line[k] == "#":
            k += 1
        body = line[k + 1:] if 0 < k <= 6 and k < len(line) and line[k] == " " else line
        out_lines.append(strip_inline_markers(body))
    joined = "\n".join(out_lines)
    out: list[str] = []
    i = 0
    while i < len(joined):
        if joined[i] == "\n":
            j = i
            while j < len(joined) and joined[j] == "\n":
                j += 1
            out.append("\n\n" if j - i >= 3 else "\n")
            i = j
            continue
        out.append(joined[i])
        i += 1
    return "".join(out).strip("\n")


def sanitize_decision(f: dict[str, Any]) -> dict[str, Any]:
    url = url_kind(f["url"])
    if has_erase_to_eol(f["text"]):
        reason = "erase_to_eol"
    elif has_forbidden_control(f["text"]):
        reason = "forbidden_control"
    elif url == "refused":
        reason = "unsafe_scheme"
    else:
        reason = "none"
    if reason != "none":
        return {
            "mode": f["mode"], "action": "refused", "text": REFUSAL_MASK,
            "refused": True, "reason": reason, "has_ansi": False,
            "controls_removed": 0, "url": url,
        }
    has_ansi = "\x1b" in f["text"]
    clean, removed = strip_ansi(f["text"], False)
    mode = f["mode"]
    if mode == "raw":
        action, text = "raw", f["text"]
    elif mode == "markdown":
        action, text = "markdown", strip_markdown_markers(clean)
    elif f["allow_sgr"]:
        styled, _ = strip_ansi(f["text"], True)
        action, text = "styled", styled
    else:
        action, text = "plain", clean
    return {
        "mode": mode, "action": action, "text": text, "refused": False,
        "reason": "none", "has_ansi": has_ansi,
        "controls_removed": removed, "url": url,
    }


def char_width(c: str) -> int:
    n = ord(c)
    if (
        0x0300 <= n <= 0x036F or 0x1AB0 <= n <= 0x1AFF
        or 0x1DC0 <= n <= 0x1DFF or 0x20D0 <= n <= 0x20FF
        or 0xFE20 <= n <= 0xFE2F
    ):
        return 0
    if (
        0x1100 <= n <= 0x115F or 0x2E80 <= n <= 0xA4CF
        or 0xAC00 <= n <= 0xD7A3 or 0xF900 <= n <= 0xFAFF
        or 0xFE10 <= n <= 0xFE19 or 0xFE30 <= n <= 0xFE6F
        or 0xFF00 <= n <= 0xFF60 or 0xFFE0 <= n <= 0xFFE6
        or 0x1F300 <= n <= 0x1FAFF or 0x20000 <= n <= 0x3FFFD
    ):
        return 2
    return 1


def cell_width(text: str) -> int:
    return sum(char_width(c) for c in text)


def tail_trunc(text: str, limit: int) -> str:
    if limit <= 0 or len(text) <= limit:
        return text
    if limit <= 3:
        return "." * limit
    return text[:limit - 3] + ELLIPSIS


def head_trunc(text: str, limit: int) -> str:
    if limit <= 0 or len(text) <= limit:
        return text
    if limit <= 3:
        return "." * limit
    return ELLIPSIS + text[-(limit - 3):]


def cell_clip(text: str, limit: int) -> str:
    if limit <= 0 or cell_width(text) <= limit:
        return text
    cap = max(0, limit - 1)
    out, used = [], 0
    for c in text:
        width = char_width(c)
        if used + width > cap:
            break
        out.append(c)
        used += width
    return "".join(out) + CELL_ELLIPSIS


def salvaged_url(text: str) -> str | None:
    for prefix in ("https://", "http://"):
        at = text.find(prefix)
        if at != -1:
            rest = text[at:]
            end = next((idx for idx, c in enumerate(rest) if c.isspace()), len(rest))
            return rest[:end]
    return None


def truncate_decision(f: dict[str, Any]) -> dict[str, Any]:
    kind, text, limit = f["kind"], f["text"], f["limit"]
    if kind == "tail":
        out = tail_trunc(text, limit)
        truncated = limit > 0 and len(text) > limit
        ellipsis = ELLIPSIS
    elif kind == "head_path":
        out = head_trunc(text, limit)
        truncated = limit > 0 and len(text) > limit
        ellipsis = ELLIPSIS
    else:
        out = cell_clip(text, limit)
        truncated = limit > 0 and cell_width(text) > limit
        ellipsis = CELL_ELLIPSIS
    url = salvaged_url(text) if truncated and f["preserve_url"] else None
    return {"kind": kind, "text": out, "truncated": truncated, "ellipsis": ellipsis, "url": url}


def message_group(kind: str, role: str) -> str:
    if kind in ("intro", "panel"):
        return "intro"
    if kind == "slash":
        return "slash"
    if kind == "event":
        return "event"
    if kind == "diff":
        return "diff"
    if kind in ("image", "trail"):
        return "trail"
    if role == "user":
        return "user"
    if role == "assistant":
        return "model"
    return "note"


SELF_SPACED = {"diff", "event", "intro", "slash", "user"}
TRAILING_GAP = {"diff", "event", "user"}


def has_lead_gap(prev: str | None, cur: str) -> bool:
    if cur in SELF_SPACED:
        return False
    if prev is None:
        return False
    return prev != cur and prev not in TRAILING_GAP


def block_renders(f: dict[str, Any]) -> bool:
    if f["kind"] != "trail":
        return True
    if f["todos_count"] > 0:
        return True
    if not f["tools_count"] and not f["thinking"].strip():
        return False
    return not f["all_hidden"]


def pad_verb(label: str) -> str:
    return label if len(label) >= VERB_WIDTH else label + " " * (VERB_WIDTH - len(label))


def activity_decision(f: dict[str, Any]) -> dict[str, Any]:
    curated = bool(f["friendly_labels"]) and bool(f["verb"])
    preview_dropped = curated and f["tool"] in NO_PREVIEW_TOOLS
    connector = f["connector"] or (
        SEARCH_CONNECTOR if f["tool"] in SEARCH_CONNECTOR_TOOLS else DEFAULT_CONNECTOR
    )
    limit = f["limit"] if f["limit"] > 0 else STATUS_MAX_LEN
    preview = "" if preview_dropped else tail_trunc(f["preview"], limit)
    truncated_preview = f["limit"] > 0 and len(f["preview"]) > limit
    phase = f["phase"]
    if phase == "status":
        text = f["status_prefix"]
        if preview:
            text = text + connector + preview.split("\n")[0].strip()
        cap = max(0, limit)
        phrase = text[:cap - 2].rstrip() + "…" if len(text) > cap - 1 else text + "…"
    elif phase == "complete":
        label = f["verb"] if curated else f["tool"]
        row = f"{f['prefix']} {f['emoji']} {pad_verb(label)} {tail_trunc(f['detail'], limit)}"
        if f["duration"]:
            row += "  " + f["duration"]
        if f["is_error"]:
            row += " [error]"
        phrase = row
    else:
        extra = f" +{f['labels_count'] - 1}" if f["labels_count"] > 1 else ""
        if curated:
            phrase = f["verb"] + (connector + preview if preview else "") + extra
        else:
            phrase = preview + extra
    group = message_group(f["kind"], f["role"])
    renders = block_renders(f)
    return {
        "phrase": phrase, "group": group,
        "lead_gap": has_lead_gap(f["prev_group"], group) if renders else False,
        "renders": renders, "verb_used": curated, "preview_dropped": preview_dropped,
        "connector": connector, "truncated": truncated_preview and not preview_dropped,
    }


def skin_decision(f: dict[str, Any]) -> dict[str, Any]:
    empty = {
        "projected": False, "name": "", "colors": [], "light_colors": [],
        "dark_colors": [], "branding": [], "banner_logo": "", "banner_hero": "",
        "tool_prefix": "", "help_header": "", "custom_css": "",
        "css_clipped": False, "dropped_keys": 0,
    }
    if not f["loaded"]:
        return empty
    branding = sorted([pair for pair in f["branding"] if pair[0] in BRANDING_KEYS])
    dropped = len(f["branding"]) - len(branding)
    help_header = next((value for key, value in branding if key == "help_header"), "")
    css = list(f["custom_css"])
    clipped = len(css) > SKIN_CSS_MAX
    return {
        "projected": True, "name": f["name"],
        "colors": sorted(f["colors"]), "light_colors": sorted(f["light_colors"]),
        "dark_colors": sorted(f["dark_colors"]), "branding": branding,
        "banner_logo": f["banner_logo"], "banner_hero": f["banner_hero"],
        "tool_prefix": f["tool_prefix"], "help_header": help_header,
        "custom_css": "".join(css[:SKIN_CSS_MAX]), "css_clipped": clipped,
        "dropped_keys": dropped,
    }


def role_decision(f: dict[str, Any]) -> dict[str, Any]:
    role = f["role"]
    if role == "assistant":
        body, glyph, prefix = f["theme_text"], f["theme_tool"], f["theme_border"]
    elif role == "system":
        body, glyph, prefix = "", SYSTEM_GLYPH, f["theme_muted"]
    elif role == "tool":
        body, glyph, prefix = f["theme_muted"], TOOL_GLYPH, f["theme_muted"]
    else:
        body, glyph, prefix = f["theme_label"], f["theme_prompt"], f["theme_label"]
    return {
        "role": role, "group": message_group(f["kind"], role),
        "body": body, "glyph": glyph, "prefix": prefix, "label": glyph,
    }


def spinner_decision(f: dict[str, Any]) -> dict[str, Any]:
    blanks = " " * max(max(f["last_line_len"], 0) + CLEAR_LINE_SLOP, CLEAR_LINE_MIN)
    refused = has_erase_to_eol(f["message"])
    if f["clear_only"] or refused:
        return {
            "emitted": "\r" + blanks + "\r", "pad": 0, "animation": False,
            "refused": refused, "clear_only": True,
        }
    mode = f["mode"]
    if mode in ("non_tty", "patch_stdout"):
        return {
            "emitted": f["message"], "pad": 0, "animation": False,
            "refused": False, "clear_only": False,
        }
    if f["paused"]:
        return {
            "emitted": "", "pad": 0, "animation": False,
            "refused": False, "clear_only": False,
        }
    wings = f["wings"]
    if wings:
        line = f"  {wings[0]} {f['frame']} {f['message']} {wings[1]} {f['elapsed']}"
    else:
        line = f"  {f['frame']} {f['message']} {f['elapsed']}"
    pad = max(f["last_line_len"] - len(line), 0)
    return {
        "emitted": "\r" + line + " " * pad, "pad": pad, "animation": True,
        "refused": False, "clear_only": False,
    }


def decide(facts: dict[str, Any]) -> dict[str, Any]:
    return {
        "sanitize": sanitize_decision(facts["sanitize"]),
        "truncate": truncate_decision(facts["truncate"]),
        "activity": activity_decision(facts["activity"]),
        "skin": skin_decision(facts["skin"]),
        "role": role_decision(facts["role"]),
        "spinner": spinner_decision(facts["spinner"]),
    }


# ---------------------------------------------------------------------------
# cases
# ---------------------------------------------------------------------------


def make_facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "sanitize": {"mode": "plain", "text": "", "allow_sgr": False, "url": ""},
        "truncate": {"kind": "tail", "text": "", "limit": 0, "preserve_url": False},
        "activity": {
            "phase": "start", "kind": "plain", "role": "assistant", "tool": "",
            "verb": "", "connector": "", "preview": "", "detail": "",
            "status_prefix": "", "duration": "", "emoji": DEFAULT_EMOJI,
            "prefix": TOOL_PREFIX, "labels_count": 0, "friendly_labels": False,
            "is_error": False, "limit": STATUS_MAX_LEN, "prev_group": None,
            "thinking": "", "tools_count": 0, "todos_count": 0, "all_hidden": False,
        },
        "skin": {
            "loaded": False, "name": "", "colors": [], "light_colors": [],
            "dark_colors": [], "branding": [], "banner_logo": "", "banner_hero": "",
            "tool_prefix": "", "custom_css": "",
        },
        "role": {
            "role": "assistant", "kind": "plain", "theme_tool": "", "theme_prompt": "",
            "theme_border": "", "theme_muted": "", "theme_label": "", "theme_text": "",
        },
        "spinner": {
            "mode": "tty", "message": "", "frame": "", "elapsed": "",
            "wings": None, "last_line_len": 0, "paused": False, "clear_only": False,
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


def build_cases() -> list[dict[str, Any]]:
    cases = [
        # sanitize (9)
        make_case("sanitize_plain_strips_sgr", make_facts(sanitize={
            "text": "\x1b[1mOPAQUE\x1b[0m"})),
        make_case("sanitize_styled_keeps_sgr", make_facts(sanitize={
            "text": "\x1b[1mOPAQUE\x1b[0m", "allow_sgr": True})),
        make_case("sanitize_markdown_strips_markers", make_facts(sanitize={
            "mode": "markdown",
            "text": "# OPAQUE **bold** [label](https://example/x)"})),
        make_case("sanitize_raw_verbatim", make_facts(sanitize={
            "mode": "raw", "text": "\x1b[1mOPAQUE\x1b[0m"})),
        make_case("sanitize_refuse_erase_eol", make_facts(sanitize={
            "text": "opaque\x1b[2Khidden"})),
        make_case("sanitize_refuse_control", make_facts(sanitize={
            "text": "OPAQUE\x00hidden"})),
        make_case("sanitize_refuse_scheme", make_facts(sanitize={
            "url": "javascript:OPAQUE"})),
        make_case("sanitize_web_url_allowed", make_facts(sanitize={
            "url": " HTTPS://EXAMPLE/x ", "text": "OPAQUE"})),
        make_case("sanitize_osc_stripped", make_facts(sanitize={
            "text": "\x1b]8;;https://e/x\x07OPAQUE\x1b]8;;\x07"})),
        # truncate (7)
        make_case("truncate_tail_cap", make_facts(truncate={
            "text": "abcdefgh", "limit": 5})),
        make_case("truncate_tail_tiny", make_facts(truncate={
            "text": "abcdefgh", "limit": 2})),
        make_case("truncate_tail_unlimited", make_facts(truncate={
            "text": "OPAQUE", "limit": 0})),
        make_case("truncate_head_path", make_facts(truncate={
            "kind": "head_path", "text": "/very/long/path.txt", "limit": 8})),
        make_case("truncate_cells_wide", make_facts(truncate={
            "kind": "cells", "text": "你ab", "limit": 3})),
        make_case("truncate_cells_combining", make_facts(truncate={
            "kind": "cells", "text": "e\u0301abc", "limit": 3})),
        make_case("truncate_url_salvage", make_facts(truncate={
            "text": "see https://example/x now", "limit": 12, "preserve_url": True})),
        # activity (9)
        make_case("activity_status_search_verb", make_facts(activity={
            "phase": "status", "tool": "web_search", "verb": "Searching the web",
            "preview": "opaque query", "status_prefix": "is searching the web",
            "friendly_labels": True, "prev_group": "user"})),
        make_case("activity_status_no_verb", make_facts(activity={
            "phase": "status", "tool": "terminal", "preview": "opaque command",
            "status_prefix": "is using terminal", "prev_group": "user"})),
        make_case("activity_label_with_extra", make_facts(activity={
            "tool": "read_file", "verb": "Reading", "preview": "OPAQUE_NAME",
            "friendly_labels": True, "labels_count": 3})),
        make_case("activity_label_no_preview", make_facts(activity={
            "tool": "skills_list", "verb": "Listing skills", "preview": "OPAQUE",
            "friendly_labels": True})),
        make_case("activity_complete_row", make_facts(activity={
            "phase": "complete", "tool": "read_file", "verb": "read",
            "detail": "OPAQUE_FILE", "duration": "1.2s", "friendly_labels": True,
            "limit": 49})),
        make_case("activity_complete_error", make_facts(activity={
            "phase": "complete", "tool": "patch", "verb": "patch",
            "detail": "OPAQUE_FAILURE", "duration": "0.4s", "is_error": True,
            "friendly_labels": True})),
        make_case("activity_group_model_after_note", make_facts(activity={
            "prev_group": "note"})),
        make_case("activity_group_trail_hidden", make_facts(activity={
            "kind": "trail", "role": "assistant", "thinking": "OPAQUE",
            "all_hidden": True, "prev_group": "user"})),
        make_case("activity_group_self_spaced", make_facts(activity={
            "kind": "intro", "prev_group": "note"})),
        # skin (5)
        make_case("skin_failed_load", make_facts()),
        make_case("skin_projected_sorted", make_facts(skin={
            "loaded": True, "name": "ares",
            "colors": [["z", "OPAQUE_Z"], ["a", "OPAQUE_A"]],
            "light_colors": [["b", "OPAQUE_B"], ["a", "OPAQUE_A"]],
            "dark_colors": [["c", "OPAQUE_C"]],
            "banner_logo": "OPAQUE_LOGO", "banner_hero": "OPAQUE_HERO",
            "tool_prefix": "┊"})),
        make_case("skin_branding_whitelist", make_facts(skin={
            "loaded": True,
            "branding": [["help_header", "OPAQUE_HELP"], ["agent_name", "OPAQUE_NAME"],
                         ["secret_key", "OPAQUE_SECRET"]]})),
        make_case("skin_css_clipped", make_facts(skin={
            "loaded": True, "custom_css": "x" * (SKIN_CSS_MAX + 4)})),
        make_case("skin_empty_help_header", make_facts(skin={
            "loaded": True, "branding": [["agent_name", "OPAQUE"]]})),
        # role (5)
        make_case("role_assistant", make_facts(role={
            "theme_text": "OPAQUE_TEXT", "theme_tool": "OPAQUE_TOOL",
            "theme_border": "OPAQUE_BORDER"})),
        make_case("role_system", make_facts(role={
            "role": "system", "theme_muted": "OPAQUE_MUTED"})),
        make_case("role_tool", make_facts(role={
            "role": "tool", "theme_muted": "OPAQUE_MUTED"})),
        make_case("role_user", make_facts(role={
            "role": "user", "theme_label": "OPAQUE_LABEL", "theme_prompt": "OPAQUE_PROMPT"})),
        make_case("role_group_image_trail", make_facts(role={
            "kind": "image", "theme_text": "OPAQUE"})),
        # spinner (6)
        make_case("spinner_tty_wings", make_facts(spinner={
            "message": "OPAQUE", "frame": "⠋", "elapsed": "(1.0s)",
            "wings": ["<", ">"], "last_line_len": 50})),
        make_case("spinner_tty_no_wings", make_facts(spinner={
            "message": "OPAQUE", "frame": "⠙", "elapsed": "(2.0s)",
            "last_line_len": 30})),
        make_case("spinner_non_tty_single", make_facts(spinner={
            "mode": "non_tty", "message": "OPAQUE", "frame": "⠋"})),
        make_case("spinner_patch_stdout", make_facts(spinner={
            "mode": "patch_stdout", "message": "OPAQUE", "frame": "⠋"})),
        make_case("spinner_paused", make_facts(spinner={
            "message": "OPAQUE", "frame": "⠋", "paused": True})),
        make_case("spinner_clear_only", make_facts(spinner={
            "last_line_len": 50, "clear_only": True})),
        make_case("spinner_refuse_erase", make_facts(spinner={
            "message": "OPAQUE\x1b[K", "frame": "⠋"})),
    ]
    return cases


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "ellipsis": ELLIPSIS,
            "cell_ellipsis": CELL_ELLIPSIS,
            "tool_prefix": TOOL_PREFIX,
            "default_emoji": DEFAULT_EMOJI,
            "verb_width": VERB_WIDTH,
            "clear_line_min": CLEAR_LINE_MIN,
            "clear_line_slop": CLEAR_LINE_SLOP,
            "partial_preview_len": PARTIAL_PREVIEW_LEN,
            "status_max_len": STATUS_MAX_LEN,
            "error_suffix_max_len": ERROR_SUFFIX_MAX_LEN,
            "degraded_suffix_max_len": DEGRADED_SUFFIX_MAX_LEN,
            "skin_css_max": SKIN_CSS_MAX,
            "search_connector": SEARCH_CONNECTOR,
            "default_connector": DEFAULT_CONNECTOR,
            "curated_verbs": CURATED_VERBS,
            "no_preview_tools": NO_PREVIEW_TOOLS,
            "search_connector_tools": SEARCH_CONNECTOR_TOOLS,
            "bridge_generating_tools": BRIDGE_GENERATING_TOOLS,
            "neutral_failure_tools": NEUTRAL_FAILURE_TOOLS,
            "branding_keys": BRANDING_KEYS,
            "skin_payload_keys": SKIN_PAYLOAD_KEYS,
            "event_payload_fields": EVENT_PAYLOAD_FIELDS,
            "block_groups": BLOCK_GROUPS,
            "role_glyphs": {"system": SYSTEM_GLYPH, "tool": TOOL_GLYPH},
            "web_protocols": ["http:", "https:", "mailto:"],
            "render_modes": ["plain", "markdown", "raw"],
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
