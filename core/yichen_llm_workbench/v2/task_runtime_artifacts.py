"""Actual artifact bytes for current tasks, independent of lifecycle history."""
from __future__ import annotations

from contextlib import contextmanager
from datetime import datetime, timedelta
import hashlib
from pathlib import Path
import re
import stat
import threading
from uuid import uuid4

from .contracts import ArtifactRef
from .store.store import _PinnedDirectoryAuthority, _read_pinned_regular_file, _write_pinned_regular_file_with_identity
from .task_runtime_state import RuntimeTaskRegistry
from .tools.execution_context import ToolExecutionContextError


class CurrentTaskArtifactStore:
    def __init__(self, *, directory, registry: RuntimeTaskRegistry):
        if type(registry) is not RuntimeTaskRegistry:
            raise TypeError("Current artifacts require the process task registry")
        self.directory = Path(directory).expanduser().absolute()
        self.registry = registry
        self._authority = _PinnedDirectoryAuthority((self.directory,), create=True, borrow_live_epoch=False)
        self._authority.__enter__()
        self._lock = threading.RLock()
        self._closed = False
        self._materialized_leases = set()

    def _path(self, execution_id, digest):
        if self._closed or not isinstance(execution_id, str) or not execution_id:
            raise ToolExecutionContextError("Artifact execution scope is unavailable")
        if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
            raise ToolExecutionContextError("Artifact digest is invalid")
        scope = hashlib.sha256(execution_id.encode("utf-8")).hexdigest()
        return self.directory / f"{scope}-{digest}.bin"

    def put_artifact(self, execution_id, payload, *, media_type):
        return self._put_verified_artifact(execution_id, payload, media_type=media_type)[0]

    def _put_verified_artifact(self, execution_id, payload, *, media_type):
        """Return the exact verified ref and whether this call wrote its bytes."""
        if self.registry.get(execution_id) is None or not isinstance(payload, bytes):
            raise ToolExecutionContextError("Artifact write has no current task owner")
        digest = hashlib.sha256(payload).hexdigest()
        ref = ArtifactRef(artifact_ref=f"artifact:{digest}", sha256=digest, media_type=media_type, size_bytes=len(payload))
        with self._lock:
            path = self._path(execution_id, digest)
            self._authority.verify_live_epoch_hold()
            created = not path.exists()
            if not created:
                if _read_pinned_regular_file(path, max_bytes=len(payload)) != payload:
                    raise ToolExecutionContextError("Artifact content identity conflicts")
            else:
                readback, _ = _write_pinned_regular_file_with_identity(path, payload, create_only=True)
                if readback != payload:
                    raise ToolExecutionContextError("Artifact write readback differs")
        return ref, created

    def read_artifact(self, execution_id, artifact):
        if type(artifact) is not ArtifactRef or artifact.artifact_ref != f"artifact:{artifact.sha256}":
            raise ToolExecutionContextError("Artifact reference is foreign")
        with self._lock:
            self._authority.verify_live_epoch_hold()
            data = _read_pinned_regular_file(self._path(execution_id, artifact.sha256), max_bytes=artifact.size_bytes)
        if len(data) != artifact.size_bytes or hashlib.sha256(data).hexdigest() != artifact.sha256:
            raise ToolExecutionContextError("Artifact readback integrity failed")
        return data

    def close(self):
        with self._lock:
            if not self._closed:
                self._closed = True
                self._authority.__exit__(None, None, None)

    def cleanup(self, *, now: datetime, protected_execution_ids):
        """Remove only expired, unprotected byte scopes under the owner lock.

        The caller supplies all scopes of recently active roots, not merely live
        child owners. This store never infers task authority from filesystem data.
        """
        if not isinstance(now, datetime) or now.tzinfo is None:
            raise ValueError("Artifact retention requires a timezone-aware clock")
        protected = {hashlib.sha256(value.encode("utf-8")).hexdigest() for value in protected_execution_ids}
        cutoff = (now - timedelta(days=7)).timestamp()
        deleted = []
        with self._lock:
            if self._closed:
                raise ToolExecutionContextError("Artifact store is closed")
            self._authority.verify_live_epoch_hold()
            for path in self.directory.iterdir():
                match = re.fullmatch(r"([0-9a-f]{64})-[0-9a-f]{64}\.bin", path.name)
                materialized = re.fullmatch(r"materialized-[0-9a-f]{32}\.bin", path.name)
                if match is None and materialized is None:
                    continue
                info = path.lstat()
                if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
                        or info.st_mtime >= cutoff or match is not None and match[1] in protected):
                    continue
                if materialized is not None and path.name in self._materialized_leases:
                    continue
                current = path.lstat()
                if (current.st_dev, current.st_ino, current.st_mtime_ns, current.st_size) != (info.st_dev, info.st_ino, info.st_mtime_ns, info.st_size):
                    continue
                path.unlink()
                deleted.append(path.name)
        return tuple(deleted)


class CurrentToolSourceMaterializer:
    def __init__(self, *, artifact_store: CurrentTaskArtifactStore, runtime):
        self.store, self.runtime = artifact_store, runtime

    @contextmanager
    def materialize_tool_source(self, execution_id, *, generation, step_id,
                                attempt_ref, source, source_artifacts, source_fence_sha256):
        from .tools.execution_context import source_artifact_fence_sha256 as fence
        active = self.runtime._active.get((execution_id, attempt_ref))
        if active is None:
            raise ToolExecutionContextError("Tool source has no active current attempt")
        backend, request, context = active
        if (not self.runtime.authorizes_context(backend, request, context)
                or request.generation != generation or request.step_id != step_id
                or request.source_artifacts != source_artifacts or source not in source_artifacts
                or source_fence_sha256 != fence(execution_id=execution_id, generation=generation,
                    step_id=step_id, attempt_ref=attempt_ref, source_artifacts=source_artifacts)):
            raise ToolExecutionContextError("Tool source escaped its current disclosed fence")
        context.raise_if_cancelled()
        data = self.store.read_artifact(execution_id, source)
        path = self.store.directory / f"materialized-{uuid4().hex}.bin"
        with _PinnedDirectoryAuthority((self.store.directory,), create=False):
            with self.store._lock:
                self.store._materialized_leases.add(path.name)
            try:
                readback, _ = _write_pinned_regular_file_with_identity(path, data, create_only=True)
                if readback != data:
                    raise ToolExecutionContextError("Materialized source readback differs")
                yield str(path)
            finally:
                # The worker materialization lease controls when this context
                # exits; a cancellation alone never deletes a live worker input.
                with self.store._lock:
                    path.unlink(missing_ok=True)
                    self.store._materialized_leases.discard(path.name)
