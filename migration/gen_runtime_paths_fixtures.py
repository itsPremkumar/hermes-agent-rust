"""Record deterministic runtime-path derivation results from the pinned Python.

Pure helpers only -- no real fs writes, no clock, no network. The source of
truth is ``pm.environments`` (the module the frozen
``hermes_cli/runtime_paths.py`` facade re-exports from) plus the pure root
decision in ``hermes_constants._hermes_root_of``. Every impure seam is injected:

* ``hermes_constants._get_platform_default_hermes_home`` -> the injected native
  home (the caller owns platform/HOME facts; this is HX001's boundary).
* ``get_hermes_home_override`` / ``HERMES_HOME`` -> the injected effective home
  path, already expanded (the caller owns the env/scope read).
* ``pm.environments.dependency_home_root`` / ``install_key`` -> the injected
  home root and install key (the caller owns the sha256 hash of the resolved
  project root; no crypto is ported into the Rust helper).
* ``site_packages`` on POSIX reads pyvenv.cfg / ``sys.version_info``; its tiny
  pure body is mirrored below with the version injected (POSIX cases) and the
  real function is called on Windows (where it takes the fs-free branch).

The tiny POSIX-only bodies are mirrored verbatim from the real functions with
``PurePosixPath`` because the pinned interpreter runs on Windows -- the same
pattern ``gen_request_headers_fixtures.py`` uses for ruamel-dependent modules.

Regenerate with (PYTHONPATH = repo root):
    <test python> migration/gen_runtime_paths_fixtures.py
"""

from __future__ import annotations

import json
import os
from pathlib import Path, PurePosixPath

import hermes_constants as hc
import pm.environments as pe

OUT = Path(__file__).resolve().parent / "fixtures" / "runtime_paths.json"


# ---- mirrors of the real pure bodies for POSIX facts ------------------------

def _posix_default_home(environ: dict, user_home: str) -> str:
    """hermes_constants._platform_default_hermes_home, POSIX branch verbatim."""
    suffix = environ.get("HERMES_DATA_DIR_SUFFIX", "")
    return str(PurePosixPath(user_home) / (".hermes" + suffix))


def _posix_venv_layout(venv: str, version: tuple[int, int]) -> tuple[str, str, str]:
    """pm.environments.venv_bin_dir / venv_python / site_packages, POSIX branch.

    site_packages' ``venv_python_version(venv) or sys.version_info`` seam is
    replaced by the injected *version*; nothing else differs.
    """
    base = PurePosixPath(venv)
    bin_dir = base / "bin"
    python = bin_dir / ("python.exe" if bin_dir.name == "Scripts" else "python")
    site = base / f"lib/python{version[0]}.{version[1]}/site-packages"
    return str(bin_dir), str(python), str(site)


# ---- deterministic cases ----------------------------------------------------

# (name, platform, local_appdata, user_home, suffix, injected environ)
DEFAULT_HOME_CASES = [
    ("win-localappdata", "win32", r"C:\Users\Pre\AppData\Local", r"C:\Users\Pre", "", {}),
    ("win-appdata-fallback", "win32", "", r"C:\Users\Pre", "", {}),
    ("win-data-dir-suffix", "win32", r"C:\Users\Pre\AppData\Local", r"C:\Users\Pre", "-dev", {}),
    ("posix-default", "posix", None, "/home/pre", "", {}),
    ("posix-data-dir-suffix", "posix", None, "/home/pre", "-dev", {}),
]

# (name, platform, native_home, env_path | None)
HERMES_ROOT_CASES = [
    ("no-env-path", "win32", r"C:\hh\native", None),
    ("env-path-under-native", "win32", r"C:\hh\native", r"C:\hh\native\profiles\work"),
    ("env-path-in-profiles", "win32", r"C:\hh\native", r"C:\custom\profiles\work"),
    ("env-path-custom-root", "win32", r"C:\hh\native", r"C:\custom\other\home"),
]

# (name, platform, native_home, effective home path | None, HERMES_HOME env)
DEPENDENCY_ROOT_CASES = [
    ("no-override", "win32", r"C:\hh\native", None, None),
    ("home-under-native", "win32", r"C:\hh\native", r"C:\hh\native\profiles\work", r"C:\hh\native\profiles\work"),
    ("override-custom-root", "win32", r"C:\hh\native", r"C:\override\root", r"C:\hh\native"),
]

# (name, platform, home_root, install_key, project_root)
INSTALL_PATH_CASES = [
    ("basic", "win32", r"C:\hh\root", "0123456789abcdef", r"C:\repo"),
    ("trailing-separator", "win32", "C:\\hh\\root\\", "ffffffffffffffff", r"C:\repo"),
    ("dot-segment", "win32", r"C:\hh\root\.", "abc123deadbeef00", r"C:\repo\.\checkout"),
]

# (name, platform, venv, python_version | None)
VENV_LAYOUT_CASES = [
    ("win-default", "win32", r"C:\hh\venv", None),
    ("win-dot-venv", "win32", r"C:\hh\build\.venv", None),
    ("win-trailing-separator", "win32", "C:\\hh\\venv\\", None),
    ("posix-311", "posix", "/hh/venv", (3, 11)),
    ("posix-314", "posix", "/hh/venv", (3, 14)),
    ("posix-nested", "posix", "/hh/.venvs/build/", (3, 12)),
]


def collect() -> dict:
    """Recompute the whole fixture from the pinned Python (deterministically)."""
    default_home = []
    for name, platform, local_appdata, user_home, suffix, extra in DEFAULT_HOME_CASES:
        env = dict(extra)
        if "HERMES_DATA_DIR_SUFFIX" not in env and suffix:
            env["HERMES_DATA_DIR_SUFFIX"] = suffix
        if platform == "win32":
            expected = str(hc._platform_default_hermes_home(
                env, lambda: Path(user_home)))
        else:
            expected = _posix_default_home(env, user_home)
        default_home.append({
            "name": name,
            "platform": platform,
            "local_appdata": local_appdata,
            "user_home": user_home,
            "suffix": suffix,
            "expected": expected,
        })

    hermes_root = []
    for name, platform, native_home, env_path in HERMES_ROOT_CASES:
        expected = str(hc._hermes_root_of(
            Path(native_home), Path(env_path) if env_path is not None else None))
        hermes_root.append({
            "name": name,
            "platform": platform,
            "native_home": native_home,
            "env_path": env_path,
            "expected": expected,
        })

    dependency_root = []
    orig_platform_home = hc._get_platform_default_hermes_home
    orig_override = hc.get_hermes_home_override
    orig_memo = hc._default_hermes_root_memo
    orig_hermes_home = os.environ.get("HERMES_HOME")
    try:
        for name, platform, native_home, effective, hermes_home in DEPENDENCY_ROOT_CASES:
            hc._get_platform_default_hermes_home = lambda: Path(native_home)
            hc.get_hermes_home_override = lambda: effective if effective is not None else None
            hc._default_hermes_root_memo = None
            if hermes_home is None:
                os.environ.pop("HERMES_HOME", None)
            else:
                os.environ["HERMES_HOME"] = hermes_home
            dependency_root.append({
                "name": name,
                "platform": platform,
                "native_home": native_home,
                "home_override": effective,
                "expected": str(pe.dependency_home_root()),
            })
    finally:
        hc._get_platform_default_hermes_home = orig_platform_home
        hc.get_hermes_home_override = orig_override
        hc._default_hermes_root_memo = orig_memo
        if orig_hermes_home is None:
            os.environ.pop("HERMES_HOME", None)
        else:
            os.environ["HERMES_HOME"] = orig_hermes_home

    install_paths = []
    orig_dependency_root = pe.dependency_home_root
    orig_install_key = pe.install_key
    try:
        for name, platform, home_root, key, project_root in INSTALL_PATH_CASES:
            pe.dependency_home_root = lambda: Path(home_root)
            pe.install_key = lambda project_root, key=key: key
            install_paths.append({
                "name": name,
                "platform": platform,
                "home_root": home_root,
                "install_key": key,
                "project_root": project_root,
                "install_state_dir": str(pe.install_state_dir(Path(project_root))),
                "runtime_facts_path": str(pe.runtime_facts_path(Path(project_root))),
                "activation_inputs_dir": str(pe.activation_inputs_dir(Path(project_root))),
            })
    finally:
        pe.dependency_home_root = orig_dependency_root
        pe.install_key = orig_install_key

    venv_layout = []
    for name, platform, venv, version in VENV_LAYOUT_CASES:
        if platform == "win32":
            base = Path(venv)
            bin_dir = str(pe.venv_bin_dir(base, windows=True))
            python = str(pe.venv_python(base, windows=True))
            # On Windows site_packages takes the fs-free branch.
            site = str(pe.site_packages(base))
        else:
            bin_dir, python, site = _posix_venv_layout(venv, version)
        venv_layout.append({
            "name": name,
            "platform": platform,
            "venv": venv,
            "python_version": list(version) if version is not None else None,
            "bin_dir": bin_dir,
            "python": python,
            "site_packages": site,
        })

    return {
        "platform_default_home": default_home,
        "hermes_root": hermes_root,
        "dependency_home_root": dependency_root,
        "install_paths": install_paths,
        "venv_layout": venv_layout,
    }


def main() -> None:
    fixtures = collect()
    total = sum(len(v) for v in fixtures.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
