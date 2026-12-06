"""Tool-private, fixed-deadline material cache with physical expiry cleanup."""

from __future__ import annotations

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import threading
import time
from uuid import uuid4

from .runtime import MediaToolError


MATERIAL_CACHE_PATH = Path("runtime_state") / "beichen_hub" / "multimedia_cache"


def caller_scope(context) -> str:
    # Conversation identity is access control, not a new task owner or scheduler.
    return hashlib.sha256(json.dumps({
        "source": context.source.model_dump(mode="json"),
        "actor": context.actor.model_dump(mode="json"),
        "session": context.session.model_dump(mode="json"),
        "work_mode_scope_key": context.work_mode_scope_key,
    }, sort_keys=True, ensure_ascii=True).encode()).hexdigest()


class MaterialCache:
    TTL_SECONDS = 600

    def __init__(self, root: Path, *, clock=time.time) -> None:
        self.root = Path(root).resolve()
        self.root.mkdir(parents=True, exist_ok=True)
        self.clock = clock
        self._lock = threading.RLock()
        self._entry_locks: dict[str, threading.RLock] = {}
        self._pending_cleanup: set[Path] = set()
        self._timer: threading.Timer | None = None
        self._closed = False
        self.cleanup()

    def _directory(self, reference: str) -> Path:
        if re.fullmatch(r"media_[0-9a-f]{32}", reference) is None:
            raise MediaToolError("material_reference_invalid", "Use an exact media material reference from this tool.")
        path = self.root / reference
        if path.is_symlink() or bool(getattr(os.path, "isjunction", lambda _: False)(path)):
            raise MediaToolError("material_reference_invalid", "Linked material directories are not valid cache entries.")
        return path

    def new(self) -> tuple[str, Path]:
        with self._lock:
            reference = f"media_{uuid4().hex}"
            path = self._directory(reference)
            path.mkdir()
            # Interrupted preparation is also bounded and reclaimed at next load.
            self.save(path, {"material_ref": reference, "preparing": True,
                             "expires_at": self.clock() + self.TTL_SECONDS})
            return reference, path

    @staticmethod
    def save(path: Path, record: dict) -> None:
        temporary = path / "record.tmp"
        temporary.write_text(json.dumps(record, ensure_ascii=False), encoding="utf-8")
        os.replace(temporary, path / "record.json")

    def establish(self, path: Path, record: dict) -> None:
        with self._lock:
            now = self.clock()
            record["established_at"] = now
            record["expires_at"] = now + self.TTL_SECONDS
            self.save(path, record)
            self._schedule()

    @contextmanager
    def open(self, reference: str, context):
        with self._lock:
            if not self._directory(reference).is_dir():
                raise MediaToolError("material_unavailable", "Material reference is unavailable or has expired; read the source again.")
            entry_lock = self._entry_locks.setdefault(reference, threading.RLock())
        # Serialize record updates, but never block TTL cleanup behind an STT call.
        with entry_lock:
            path = self._directory(reference)
            try:
                record = json.loads((path / "record.json").read_text(encoding="utf-8"))
            except (OSError, ValueError) as exc:
                raise MediaToolError("material_unavailable", "Material reference is unavailable or has expired; read the source again.") from exc
            if record.get("preparing") or record.get("expires_at", 0) <= self.clock():
                self.discard(path)
                raise MediaToolError("material_expired", "Material cache expired ten minutes after establishment; reading does not renew it.")
            if record.get("scope") != caller_scope(context):
                raise MediaToolError("material_scope_denied", "This material belongs to a different authorized conversation scope.")
            try:
                yield path, record
            finally:
                # Updates preserve the original expiry, including additional STT blocks.
                if record["expires_at"] <= self.clock():
                    self.discard(path)
                    raise MediaToolError("material_expired", "The material deadline elapsed before this read completed.")
                if path.is_dir():
                    self.save(path, record)

    def discard(self, path: Path) -> None:
        with self._lock:
            if not self._remove(path):
                self._schedule()

    def _remove(self, path: Path) -> bool:
        if path.parent != self.root or re.fullmatch(r"media_[0-9a-f]{32}", path.name) is None:
            raise MediaToolError("cache_path_invalid", "Refusing to clean outside the private media cache.")
        if path.is_symlink() or bool(getattr(os.path, "isjunction", lambda _: False)(path)):
            return True
        try:
            if path.exists():
                shutil.rmtree(path)
            with self._lock:
                self._pending_cleanup.discard(path)
                self._entry_locks.pop(path.name, None)
            return True
        except OSError:
            # Windows may retain a decode handle briefly after cancellation.
            # The expired record is never readable and the timer retries cleanup.
            with self._lock:
                self._pending_cleanup.add(path)
            return False

    def cleanup(self) -> None:
        with self._lock:
            for path in set(self.root.glob("media_*")) | self._pending_cleanup.copy():
                if not path.is_dir() or path.is_symlink():
                    self._pending_cleanup.discard(path)
                    continue
                try:
                    record = json.loads((path / "record.json").read_text(encoding="utf-8"))
                    expired = record["expires_at"] <= self.clock()
                except (OSError, ValueError, TypeError, KeyError):
                    expired = True
                if expired:
                    self._remove(path)
            self._schedule()

    def _schedule(self) -> None:
        if self._timer is not None:
            self._timer.cancel()
        if self._closed:
            return
        deadlines = []
        if self._pending_cleanup:
            deadlines.append(self.clock())
        for path in self.root.glob("media_*/record.json"):
            if path.parent.is_symlink():
                continue
            try:
                deadlines.append(float(json.loads(path.read_text(encoding="utf-8"))["expires_at"]))
            except (OSError, ValueError, TypeError, KeyError):
                continue
        if deadlines:
            self._timer = threading.Timer(max(0.5, min(deadlines) - self.clock()), self.cleanup)
            self._timer.daemon = True
            self._timer.start()

    def close(self) -> None:
        with self._lock:
            self._closed = True
            if self._timer is not None:
                self._timer.cancel()
