"""Manifest-pinned private executables; never discover arbitrary PATH programs."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import subprocess
import sys
import tempfile
import threading
import time
from typing import Callable


class MediaToolError(RuntimeError):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


def check_cancelled(check: Callable[[], bool]) -> None:
    if check():
        raise MediaToolError("cancelled", "Media operation was cancelled.")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for data in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(data)
    return digest.hexdigest()


class MediaRuntime:
    @staticmethod
    def bundled_program_root() -> Path:
        if getattr(sys, "frozen", False):
            executable = Path(sys.executable).resolve()
            if (executable.name.lower() != "beichen-sidecar.exe"
                    or executable.parent.name.lower() != "beichen-sidecar"
                    or executable.parent.parent.name.lower() != "runtime"):
                raise MediaToolError("missing_dependency", "The installed multimedia program root is unavailable.")
            return executable.parent.parent.parent
        return Path(__file__).resolve().parents[3]

    def __init__(self, root: Path) -> None:
        self.root = Path(root).resolve()
        self._tools: dict[str, Path] | None = None
        self._lock = threading.Lock()

    def _relative(self, value: str) -> Path:
        path = PurePosixPath(value.replace("\\", "/"))
        if (not path.parts or path.is_absolute() or PureWindowsPath(value).drive
                or ".." in path.parts or ":" in value):
            raise MediaToolError("dependency_manifest_invalid", "Runtime manifest contains an unsafe path.")
        target = self.root.joinpath(*path.parts)
        for item in (self.root, *reversed(target.parents), target):
            if item == self.root or self.root in item.parents:
                if item.is_symlink() or bool(getattr(os.path, "isjunction", lambda _: False)(item)):
                    raise MediaToolError("dependency_manifest_invalid", "Linked runtime assets are not executable dependencies.")
        if self.root not in target.resolve().parents:
            raise MediaToolError("dependency_manifest_invalid", "Runtime dependency escaped its private directory.")
        return target

    def ensure(self) -> dict[str, Path]:
        with self._lock:
            if self._tools is not None:
                return dict(self._tools)
            try:
                manifest = json.loads((self.root / "manifest.json").read_text(encoding="utf-8-sig"))
            except (OSError, ValueError) as exc:
                raise MediaToolError("missing_dependency", "Private media runtime is unavailable; prepare runtime/media using tools/multimedia/prepare-runtime.ps1.") from exc
            if manifest.get("schema_version") != 1 or not isinstance(manifest.get("files"), dict):
                raise MediaToolError("dependency_manifest_invalid", "Private media runtime has an unsupported manifest.")
            for relative, digest in manifest["files"].items():
                target = self._relative(relative)
                if not isinstance(digest, str) or len(digest) != 64 or not target.is_file() or sha256_file(target) != digest:
                    raise MediaToolError("dependency_integrity_failed", "A private media runtime file is missing or does not match its pinned digest.")
            unpinned = [item for item in self.root.rglob("*")
                        if item.is_file() and item.suffix.lower() in {".exe", ".dll"}
                        and item.relative_to(self.root).as_posix() not in manifest["files"]]
            if unpinned:
                raise MediaToolError("dependency_integrity_failed", "Private runtime contains an unpinned executable or shared library.")
            tools = {}
            for name in ("ffmpeg", "ffprobe", "yt_dlp"):
                item = manifest.get("tools", {}).get(name)
                if (not isinstance(item, dict) or not isinstance(item.get("path"), str)
                        or manifest["files"].get(item["path"]) != item.get("sha256")):
                    raise MediaToolError("dependency_manifest_invalid", "Runtime manifest must pin every executable and shared dependency.")
                tools[name] = self._relative(item["path"])
            self._tools = tools
            return dict(tools)

    def run(self, tool: str, arguments: list[str], *, cancelled: Callable[[], bool],
            timeout: float = 120, max_output: int = 8 * 1024 * 1024) -> bytes:
        check_cancelled(cancelled)
        executable = self.ensure()[tool]
        # The working directory also fixes shared-DLL lookup to the pinned runtime.
        with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
            try:
                process = subprocess.Popen([str(executable), *arguments], cwd=executable.parent,
                    stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            except OSError as exc:
                raise MediaToolError("dependency_start_failed", "The private media executable could not start.") from exc
            started = time.monotonic()
            try:
                while process.poll() is None:
                    check_cancelled(cancelled)
                    if time.monotonic() - started > timeout:
                        raise MediaToolError("media_process_timeout", "The bounded media operation timed out.")
                    if stdout.tell() > max_output or stderr.tell() > 1024 * 1024:
                        raise MediaToolError("media_process_output_limit", "Media metadata exceeded the output limit.")
                    time.sleep(0.05)
                stdout.seek(0)
                data = stdout.read(max_output + 1)
                if len(data) > max_output:
                    raise MediaToolError("media_process_output_limit", "Media metadata exceeded the output limit.")
                if process.returncode:
                    # CLI diagnostics can contain signed URLs, credentials or local paths.
                    raise MediaToolError("media_process_failed", f"{tool} failed to read the permitted material (exit {process.returncode}); the source may be unavailable, unsupported, or require login.")
                check_cancelled(cancelled)
                return data
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait()
