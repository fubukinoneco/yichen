"""Prepare public note-converter wheels, or admit them to an offline Beichen build."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import sysconfig
from tempfile import TemporaryDirectory
from urllib.request import HTTPRedirectHandler, build_opener


ROOT = Path(__file__).resolve().parents[2]
LOCK = Path(__file__).with_name("note-conversion-wheels.lock.json")
CACHE = ROOT / "var/build-tools"
DEFAULT_WHEELHOUSE = CACHE / "note-conversion-wheels"
REQUIRED = {"charset-normalizer", "opencv-python-headless", "pillow-heif", "pymupdf", "reportlab", "resvg-py", "vtracer"}


@dataclass(frozen=True)
class Wheel:
    name: str
    version: str
    filename: str
    size_bytes: int
    sha256: str
    url: str


def load_lock(path=LOCK):
    value = json.loads(path.read_text(encoding="utf-8"))
    if value["schema_version"] != 1 or value["platform"] != "cp313-win-amd64":
        raise ValueError("Unsupported note conversion wheel lock")
    wheels = tuple(Wheel(**row) for row in value["wheels"])
    if len(wheels) != len(REQUIRED) or {wheel.name for wheel in wheels} != REQUIRED:
        raise ValueError("Expected the seven pinned note conversion distributions")
    for wheel in wheels:
        prefix = wheel.name.replace("-", "_") + "-" + wheel.version + "-"
        if (not re.fullmatch(r"[0-9]+(?:\.[0-9]+)+", wheel.version)
                or not re.fullmatch(re.escape(prefix) + r"(?:py3-none-any|cp\d{2,3}-(?:abi3|cp313)-win_amd64)\.whl",
                                    wheel.filename)
                or type(wheel.size_bytes) is not int or not 0 < wheel.size_bytes <= 64 * 1024**2
                or not re.fullmatch(r"[0-9a-f]{64}", wheel.sha256)
                or not re.fullmatch(r"https://files\.pythonhosted\.org/packages/[0-9a-f]{2}/[0-9a-f]{2}/[0-9a-f]{60}/"
                                    + re.escape(wheel.filename), wheel.url)):
            raise ValueError(f"Invalid note conversion wheel pin: {wheel.name}")
    return wheels


def _plain(path):
    path = Path(os.path.abspath(path))
    for item in reversed((path, *path.parents)):
        try:
            info = item.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
            raise ValueError(f"Redirected note conversion wheel path: {item}")
        if item != path and not stat.S_ISDIR(info.st_mode):
            raise ValueError(f"Note wheel parent is not a directory: {item}")
    return path


def _check_size(path, wheel):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != wheel.size_bytes:
        raise ValueError(f"Invalid file or length for note conversion wheel: {wheel.filename}")


def check_shape(wheelhouse, wheels, *, partial=False):
    wheelhouse = _plain(wheelhouse)
    expected = {wheel.filename: wheel for wheel in wheels}
    found = {path.name for path in wheelhouse.iterdir()} if not partial or wheelhouse.exists() else set()
    extra = found - expected.keys()
    missing = expected.keys() - found
    if extra or (missing and not partial):
        raise ValueError(f"Note wheelhouse inventory mismatch; missing={sorted(missing)}, extra={sorted(extra)}")
    for name in found:
        _check_size(_plain(wheelhouse / name), expected[name])
    return wheelhouse, missing


def _verify_stream(stream, wheel, sink=None):
    sha = hashlib.sha256()
    remaining = wheel.size_bytes
    while remaining and (chunk := stream.read(min(remaining, 1024 * 1024))):
        sha.update(chunk)
        remaining -= len(chunk)
        if sink is not None:
            sink.write(chunk)
    if remaining or stream.read(1) or sha.hexdigest() != wheel.sha256:
        raise ValueError(f"Note conversion wheel length or SHA-256 mismatch: {wheel.filename}")


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def prepare(wheelhouse, wheels, *, reuse_from=None, fetch=False):
    wheelhouse, missing = check_shape(wheelhouse, wheels, partial=True)
    if wheelhouse == CACHE or not wheelhouse.is_relative_to(CACHE):
        raise ValueError("Prepare may write only to a wheelhouse under var/build-tools")
    if reuse_from is not None:
        reuse_from = _plain(reuse_from)
        if not reuse_from.is_dir():
            raise ValueError("The explicit wheel source is not a directory")
    wheelhouse.mkdir(parents=True, exist_ok=True)
    opener = build_opener(_NoRedirect()) if fetch else None
    for wheel in wheels:
        target = wheelhouse / wheel.filename
        if wheel.filename not in missing:
            with target.open("rb") as stream:
                _verify_stream(stream, wheel)
            print(f"Verified cached wheel: {wheel.filename}", flush=True)
            continue
        source = _plain(reuse_from / wheel.filename) if reuse_from is not None else None
        if source is not None and source.exists():
            _check_size(source, wheel)
            stream = source.open("rb")
        elif opener is not None:
            stream = opener.open(wheel.url, timeout=60)
        else:
            raise ValueError(f"Missing {wheel.filename}; supply --reuse-from or explicitly opt in to --fetch")
        with stream, TemporaryDirectory(prefix=".note-wheels-", dir=wheelhouse.parent) as scratch:
            staged = Path(scratch) / wheel.filename
            with staged.open("xb") as sink:
                _verify_stream(stream, wheel, sink)
            # Windows rename is create-only; POSIX rename would replace a concurrent writer.
            if os.name == "nt":
                staged.rename(target)
            else:
                os.link(staged, target)
        print(f"Prepared locked wheel: {wheel.filename}", flush=True)


def install(wheelhouse, wheels):
    if (sys.prefix == sys.base_prefix or sys.implementation.name != "cpython"
            or sys.version_info[:3] != (3, 13, 9) or sysconfig.get_platform() != "win-amd64"):
        raise ValueError("Use an isolated Windows x64 CPython 3.13.9 build venv")
    wheelhouse, _ = check_shape(wheelhouse, wheels)
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("PIP_")}
    env["PIP_CONFIG_FILE"] = os.devnull
    # File URL requirements copy the builder's absolute path into the frozen dist-info.
    # Resolve exact pins in the same closed wheelhouse and let pip check the bytes.
    with TemporaryDirectory(prefix="note-wheel-pins-") as scratch:
        pins = Path(scratch) / "requirements.txt"
        pins.write_text("".join(f"{w.name}=={w.version} --hash=sha256:{w.sha256}\n" for w in wheels),
                        encoding="ascii")
        subprocess.run([sys.executable, "-I", "-B", "-m", "pip", "--isolated", "--disable-pip-version-check",
                        "install", "--no-index", "--no-deps", "--no-cache-dir", "--only-binary=:all:",
                        "--require-hashes", "--force-reinstall", "--find-links", wheelhouse.as_uri(),
                        "--requirement", str(pins)],
                       check=True, stdin=subprocess.DEVNULL, env=env, cwd=ROOT)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "check-shape", "install"))
    parser.add_argument("--wheelhouse", type=Path, default=DEFAULT_WHEELHOUSE)
    parser.add_argument("--reuse-from", type=Path, help="reuse exact wheels from this ordinary directory")
    parser.add_argument("--fetch", action="store_true", help="prepare missing wheels from their locked public URLs")
    args = parser.parse_args()
    if args.command != "prepare" and (args.fetch or args.reuse_from is not None):
        parser.error("--fetch and --reuse-from are prepare-only")
    try:
        wheels = load_lock()
        if args.command == "prepare":
            prepare(args.wheelhouse, wheels, reuse_from=args.reuse_from, fetch=args.fetch)
        elif args.command == "check-shape":
            check_shape(args.wheelhouse, wheels)
            print(f"Found {len(wheels)} locked note conversion wheel files; pip will verify SHA-256 at install.")
        else:
            install(args.wheelhouse, wheels)
    except (KeyError, OSError, TypeError, ValueError, subprocess.CalledProcessError) as exc:
        parser.exit(2, f"{exc}\n")


if __name__ == "__main__":
    main()
