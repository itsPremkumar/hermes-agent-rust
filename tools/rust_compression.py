"""Optional Rust accelerator for selected compression helpers (Wave 3.3).

OFF by default. Enable with ``HERMES_RUST_COMPRESSION=1``; unset to roll back.

Only helpers measured FASTER across the FFI boundary are flipped here:
`is_summary_refusal` (~3.2x), `bullets` (~1.7x), `result_failure_suffix`
(~1.8x). Helpers whose JSON marshalling cost exceeds the gain (e.g.
`serialized_length_for_budget`) are deliberately NOT flipped.

Never raises: any failure returns ``None`` and Python runs unchanged.
"""

from __future__ import annotations

import logging
import os
import sys
from pathlib import Path
from typing import Any, Optional

logger = logging.getLogger("tools.rust_compression")

FLAG = "HERMES_RUST_COMPRESSION"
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
            logger.debug("Rust compression accelerator unavailable: %s", exc)
    _rs = module
    return module


def _call(name: str, *args: Any) -> Any:
    if not enabled():
        return None
    rs = _rust_module()
    if rs is None:
        return None
    try:
        return getattr(rs, name)(*args)
    except Exception as exc:
        logger.debug("Rust %s failed; falling back to Python: %s", name, exc)
        return None


def is_summary_refusal(content: str) -> Optional[bool]:
    return _call("is_summary_refusal", content)


def bullets(items: list[str], limit: int) -> Optional[str]:
    return _call("bullets", items, limit)


def result_failure_suffix(content: str) -> Optional[str]:
    return _call("result_failure_suffix", content)
