"""Optional Rust accelerator for FTS5/LIKE query sanitization (Wave 3.2 cutover).

OFF by default. Enable with ``HERMES_RUST_QUERY_SAFETY=1``; unset to roll back.
Like `tools/rust_search.py`, this module NEVER raises: any missing extension or
native error returns ``None`` so the unchanged Python implementation runs.

There is no cache here: these are pure string transforms with no persistent
index, so a direct call is the lowest-overhead FFI shape.
"""

from __future__ import annotations

import logging
import os
import sys
from pathlib import Path
from typing import Any, Optional

logger = logging.getLogger("tools.rust_query_safety")

FLAG = "HERMES_RUST_QUERY_SAFETY"
_UNSET = object()
_rs: Any = _UNSET


def enabled() -> bool:
    return os.environ.get(FLAG, "").strip().lower() in {"1", "true", "yes", "on", "auto"}


def _rust_module() -> Any:
    global _rs
    if _rs is not _UNSET:
        return _rs
    module = None
    try:
        import hermes_rs  # type: ignore[import-not-found]

        module = hermes_rs
    except Exception:
        native_dir = Path(__file__).resolve().parents[1] / "migration" / "_native"
        if str(native_dir) not in sys.path:
            sys.path.insert(0, str(native_dir))
        try:
            import hermes_rs  # type: ignore[import-not-found,no-redef]

            module = hermes_rs
        except Exception as exc:
            logger.debug("Rust query-safety accelerator unavailable: %s", exc)
    _rs = module
    return module


def sanitize_fts5_query(query: str) -> Optional[str]:
    """Rust result, or ``None`` to use the Python implementation."""
    if not enabled():
        return None
    rs = _rust_module()
    if rs is None:
        return None
    try:
        return rs.sanitize_fts5_query(query)
    except Exception as exc:
        logger.debug("Rust sanitize failed; falling back to Python: %s", exc)
        return None


def compile_like_boolean_query(query: str) -> Optional[tuple[str, list[Any], Optional[str]]]:
    """Rust result, or ``None`` to use the Python implementation."""
    if not enabled():
        return None
    rs = _rust_module()
    if rs is None:
        return None
    try:
        sql, params, snippet = rs.compile_like_boolean_query(query)
        return sql, list(params), snippet
    except Exception as exc:
        logger.debug("Rust LIKE compilation failed; falling back to Python: %s", exc)
        return None
