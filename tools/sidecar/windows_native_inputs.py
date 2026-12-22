"""Constrain the Windows freezer's search and check its actual native inputs."""

from __future__ import annotations

import argparse
import ast
import hashlib
import os
from pathlib import Path
import sys

NATIVE_SUFFIXES = (".dll", ".pyd", ".exe")


def search_path(base: Path, venv: Path, windows: Path) -> str:
    # PyInstaller falls back to PATH even when the Python venv is isolated.
    allowed = (base, base / "DLLs", base / "Library/bin", venv / "Scripts",
               windows / "System32", windows)
    if any(not path.is_absolute() or ";" in str(path) for path in allowed):
        raise ValueError("Ambiguous Windows DLL search path")
    return ";".join(str(path) for path in allowed if path.is_dir())


def digest(path: Path) -> bytes:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").digest()


def fail_traversal(error: OSError) -> None:
    raise error


def check_native_inputs(rows, project: Path, base: Path, venv: Path, bundle: Path) -> int:
    # Inspect COLLECT, not just the current environment. An incremental Analysis
    # can reuse paths chosen by a previous process with a different PATH.
    python_dirs = (base, base / "DLLs", base / "Library/bin")
    vendors = (venv / "Lib/site-packages",
               project / "core/yichen_llm_workbench/local_deploy/runtime",
               project / "third_party/note-conversion/samsung")
    libraries = {}
    checked = set()
    for name, origin, kind in rows:
        dest = Path(name)
        if kind not in ("BINARY", "EXTENSION") and dest.suffix.lower() not in NATIVE_SUFFIXES:
            continue
        if kind == "EXECUTABLE" and name == bundle.name + ".exe":
            continue
        if dest.anchor or ".." in dest.parts or ":" in name or dest in checked:
            raise ValueError(f"Invalid native destination: {name}")
        source = Path(origin)
        in_scope = source.parent in python_dirs or any(source.is_relative_to(root) for root in vendors)
        if (not source.is_absolute() or not in_scope or ".." in source.parts
                or ":" in str(source.relative_to(source.anchor)) or source.resolve(strict=True) != source):
            raise ValueError(f"Unapproved native source for {name}; review the freezer inputs and cache")
        target = bundle / "_internal" / dest
        if target.resolve(strict=True) != target or digest(source) != digest(target):
            raise ValueError(f"Native file changed during collection: {name}")
        checked.add(dest)
        key = dest.name.lower()
        if key.startswith(("libssl-", "libcrypto-")) or key == "liblzma.dll":
            if source.parent not in python_dirs or dest.parent != Path(".") or source.name.lower() != key:
                raise ValueError(f"Not a base Python runtime library: {name}")
            libraries[key] = source.parent

    ssl = [name for name in libraries if name.startswith("libssl-")]
    crypto = [name for name in libraries if name.startswith("libcrypto-")]
    if (len(ssl) != 1 or crypto != [ssl[0].replace("libssl-", "libcrypto-", 1)]
            or libraries[ssl[0]] != libraries[crypto[0]]):
        raise ValueError("Expected a single matching Python OpenSSL pair")
    conda = base / "Library/bin"
    if (base / "conda-meta").is_dir() and (libraries[ssl[0]] != conda
            or libraries.get("liblzma.dll") != conda):
        raise ValueError("Expected the base conda OpenSSL and liblzma runtime")
    expected = {Path("_internal") / name for name in checked}
    expected.add(Path(bundle.name + ".exe"))
    for root, dirs, files in os.walk(bundle, onerror=fail_traversal):
        folder = Path(root)
        if any((folder / d).resolve(strict=True) != folder / d for d in dirs):
            raise ValueError("Redirected directory in sidecar bundle")
        if any(Path(f).suffix.lower() in NATIVE_SUFFIXES and (folder / f).relative_to(bundle) not in expected
               for f in files):
            raise ValueError("Unlisted native file in sidecar bundle")
    return len(checked)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("path", "verify"))
    parser.add_argument("sidecar", choices=("beichen-sidecar", "llm-workbench-sidecar"))
    parser.add_argument("--work", type=Path)
    args = parser.parse_args()
    project = Path(__file__).resolve().parents[2]
    base, venv = Path(sys.base_prefix), Path(sys.prefix)
    if sys.platform != "win32" or venv != project / "var/build-tools" / args.sidecar / "venv":
        parser.error("Run with the project's Windows sidecar venv")
    if args.action == "path":
        print(search_path(base, venv, Path(os.environ["SystemRoot"])))
        return
    work = project / "var/build" / args.sidecar
    if args.work not in (work, work / "external"):
        parser.error("Expected a sidecar build directory")
    # PyInstaller 6.21.0 records a one-element tuple with its final input TOC.
    toc = args.work / args.sidecar / "COLLECT-00.toc"
    (rows,) = ast.literal_eval(toc.read_text(encoding="utf-8"))
    count = check_native_inputs(rows, project, base, venv, project / "build/runtime" / args.sidecar)
    print(f"{args.sidecar}: verified {count} native inputs")


if __name__ == "__main__":
    main()
