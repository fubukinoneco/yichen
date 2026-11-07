"""Workbench-owned content credentials for local OCR runtimes."""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
from importlib import metadata
from importlib.machinery import PathFinder
import importlib.util
import json
import os
from pathlib import Path
import shutil
import stat
import threading
import time
from typing import Any, Literal, Protocol
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field


_SHA256_PATTERN = r"^[0-9a-f]{64}$"
_DEFAULT_MAX_MANAGED_MODEL_BYTES = 64 * 1024 * 1024 * 1024
_DEFAULT_MAX_DEPENDENCY_BYTES = 16 * 1024 * 1024 * 1024
_MAX_CREDENTIAL_FILES = 100_000
_CHECK_INTERVAL_SECONDS = 30.0
_SNAPSHOT_GRACE_SECONDS = 24 * 60 * 60
_DISTRIBUTION_OVERRIDES = {
    "PIL": ("Pillow",),
    "paddle": ("paddlepaddle", "paddlepaddle-gpu"),
}
_DEEPSEEK_OCR_MODEL_ID = "deepseek-ocr-nvidia-gpu"


def _strip_extended_path_prefix(path: Path) -> Path:
    text = str(path)
    if text.startswith("\\\\?\\") or text.startswith("\\\\.\\"):
        return Path(text[4:])
    return path


class OcrCredentialError(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


class OcrCancellationSignal(Protocol):
    def is_set(self) -> bool: ...


@dataclass(frozen=True, slots=True)
class OcrCredentialSpec:
    model_id: str
    model_path_environments: tuple[str, ...]
    revision_environment: str
    dependency_modules: tuple[str, ...]
    configured_model_roots: tuple[Path, ...] | None = None
    configured_revision: str | None = None


class OcrContentCredential(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[3] = 3
    model_id: str = Field(min_length=1, max_length=128)
    source_revision: str | None = Field(default=None, max_length=256)
    source_identity_sha256: str = Field(pattern=_SHA256_PATTERN)
    dependency_source_identity_sha256: str = Field(pattern=_SHA256_PATTERN)
    runtime_source_identity_sha256: str = Field(pattern=_SHA256_PATTERN)
    model_digest_sha256: str = Field(pattern=_SHA256_PATTERN)
    dependency_content_sha256: str = Field(pattern=_SHA256_PATTERN)
    runtime_digest_sha256: str = Field(pattern=_SHA256_PATTERN)
    dependency_digest_sha256: str = Field(pattern=_SHA256_PATTERN)
    model_identity_sha256: str = Field(pattern=_SHA256_PATTERN)
    dependency_identity_sha256: str = Field(pattern=_SHA256_PATTERN)
    runtime_identity_sha256: str = Field(pattern=_SHA256_PATTERN)
    managed_model_roots: tuple[str, ...]
    dependency_distributions: tuple[str, ...]
    dependency_versions: dict[str, str]
    runtime_paths: tuple[str, ...]
    prepared_at_unix_ms: int = Field(gt=0)


@dataclass(frozen=True, slots=True)
class OcrCredentialView:
    state: Literal["preparing", "ready", "unavailable"]
    reason_code: str | None
    credential: OcrContentCredential | None


@dataclass(frozen=True, slots=True)
class _CredentialFile:
    label: str
    path: Path


@dataclass(frozen=True, slots=True)
class _DependencySource:
    module: str
    distribution: str | None
    version: str | None
    files: tuple[_CredentialFile, ...]


class OcrContentCredentialStore:
    """Imports model bytes and keeps runtime content credentials durable."""

    def __init__(
        self,
        root: str | Path,
        specs: tuple[OcrCredentialSpec, ...],
        *,
        runtime_paths: tuple[str | Path, ...] = (),
        check_interval_seconds: float = _CHECK_INTERVAL_SECONDS,
        max_managed_model_bytes: int | None = None,
        max_dependency_bytes: int = _DEFAULT_MAX_DEPENDENCY_BYTES,
        max_credential_files: int = _MAX_CREDENTIAL_FILES,
        snapshot_grace_seconds: float = _SNAPSHOT_GRACE_SECONDS,
        dependency_sys_paths: tuple[str | Path, ...] = (),
    ) -> None:
        self.root = Path(root).resolve()
        self._snapshots_root = self.root / "snapshots"
        self._credentials_root = self.root / "credentials"
        self._staging_root = self.root / "staging"
        self._specs = {spec.model_id: spec for spec in specs}
        self._runtime_path_values = tuple(str(value) for value in runtime_paths)
        configured_quota = _positive_environment_integer(
            "YICHEN_LLM_WORKBENCH_OCR_MODEL_QUOTA_BYTES"
        )
        self._max_managed_model_bytes = (
            max_managed_model_bytes
            if max_managed_model_bytes is not None
            else configured_quota or _DEFAULT_MAX_MANAGED_MODEL_BYTES
        )
        self._max_dependency_bytes = max_dependency_bytes
        self._max_credential_files = max_credential_files
        self._snapshot_grace_seconds = max(0.0, snapshot_grace_seconds)
        self._dependency_sys_paths = tuple(
            Path(value).resolve() for value in dependency_sys_paths
        )
        if (
            self._max_managed_model_bytes <= 0
            or self._max_dependency_bytes <= 0
            or self._max_credential_files <= 0
        ):
            raise ValueError("OCR credential limits must be positive")
        self._check_interval_seconds = max(1.0, check_interval_seconds)
        self._lock = threading.RLock()
        self._prepare_lock = threading.Lock()
        self._wake = threading.Event()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._management_opened = False
        self._pending: set[str] = set()
        self._snapshot_pins: set[tuple[str, str]] = set()
        self._snapshot_pins_initialized = False
        self._gc_requested = False
        self._recent_snapshot_uses: dict[tuple[str, str], float] = {}
        self._verified_execution_content: set[tuple[str, str, str]] = set()
        self._views: dict[str, OcrCredentialView] = {
            model_id: OcrCredentialView(
                "preparing", "llm.workbench.ocr.model_preparing", None
            )
            for model_id in self._specs
        }
        self._credentials: dict[
            tuple[str, str, str], OcrContentCredential
        ] = {}
        self._active: dict[str, OcrContentCredential] = {}
        self._last_checked: dict[str, float] = {}

    def start(self) -> None:
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return
            self._open_management_locked()
            self._stop.clear()
            self._wake.clear()
            self._thread = threading.Thread(
                target=self._run,
                name="yichen-workbench-ocr-model-preparer",
                daemon=True,
            )
            self._thread.start()
            self._wake.set()

    def stop(self) -> None:
        with self._lock:
            thread = self._thread
            self._stop.set()
            self._wake.set()
        if thread is not None:
            thread.join(timeout=5)
        with self._lock:
            if (
                thread is not None
                and self._thread is thread
                and not thread.is_alive()
            ):
                self._thread = None

    def view(self, model_id: str) -> OcrCredentialView:
        self.start()
        with self._lock:
            if model_id not in self._specs:
                return OcrCredentialView(
                    "unavailable", "llm.workbench.ocr.model_unknown", None
                )
            last_checked = self._last_checked.get(model_id, 0.0)
            if time.monotonic() - last_checked >= self._check_interval_seconds:
                self._pending.add(model_id)
                self._wake.set()
            return self._views[model_id]

    def view_frozen(self, model_id: str) -> OcrCredentialView:
        """Read a management-prepared view without scheduling background work."""

        with self._lock:
            return self._views.get(
                model_id,
                OcrCredentialView(
                    "unavailable",
                    "llm.workbench.ocr.model_unknown",
                    None,
                ),
            )

    def prepare_now(self, model_id: str) -> OcrCredentialView:
        self.start()
        with self._lock:
            self._pending.discard(model_id)
        self._prepare_or_validate(model_id)
        with self._lock:
            return self._views[model_id]

    def prepare_frozen_now(self, model_id: str) -> OcrCredentialView:
        """Synchronously prepare management state without a preparer thread."""

        with self._lock:
            if self._thread is not None:
                raise OcrCredentialError(
                    "llm.workbench.ocr.frozen_management_thread_active"
                )
            self._open_management_locked()
            self._pending.discard(model_id)
        self._prepare_or_validate(model_id)
        return self.view_frozen(model_id)

    @property
    def preparer_thread_active(self) -> bool:
        with self._lock:
            return self._thread is not None and self._thread.is_alive()

    def _open_management_locked(self) -> None:
        if self._management_opened:
            return
        for root in (
            self.root,
            self._snapshots_root,
            self._credentials_root,
            self._staging_root,
        ):
            root.mkdir(parents=True, exist_ok=True)
        self._clear_interrupted_staging_locked()
        self._load_credentials_locked()
        self._management_opened = True

    def credential_for_execution(
        self,
        model_id: str,
        model_digest_sha256: str,
        dependency_digest_sha256: str,
    ) -> OcrContentCredential:
        self.start()
        with self._lock:
            credential = self._credentials.get(
                (model_id, model_digest_sha256, dependency_digest_sha256)
            )
        if credential is None or not self.validate_binding(credential):
            with self._lock:
                if model_id in self._specs:
                    self._views[model_id] = OcrCredentialView(
                        "preparing", "llm.workbench.ocr.model_preparing", None
                    )
                    self._pending.add(model_id)
                    self._wake.set()
            raise OcrCredentialError("llm.workbench.ocr.model_snapshot_changed")
        with self._lock:
            self._recent_snapshot_uses[
                (credential.model_id, credential.model_digest_sha256)
            ] = time.time()
        return credential

    def credential_for_frozen_execution(
        self,
        model_id: str,
        model_digest_sha256: str,
        dependency_digest_sha256: str,
    ) -> OcrContentCredential:
        """Resolve an already-managed snapshot without starting preparation."""

        with self._lock:
            credential = self._credentials.get(
                (model_id, model_digest_sha256, dependency_digest_sha256)
            )
        if credential is None or not self.validate_binding(credential):
            raise OcrCredentialError("llm.workbench.ocr.model_snapshot_changed")
        with self._lock:
            self._recent_snapshot_uses[
                (credential.model_id, credential.model_digest_sha256)
            ] = time.time()
        return credential

    def update_snapshot_pins(
        self, pins: set[tuple[str, str]]
    ) -> None:
        with self._lock:
            self._snapshot_pins = set(pins)
            self._snapshot_pins_initialized = True
            self._gc_requested = True
            self._wake.set()

    def verify_execution_content(
        self,
        credential: OcrContentCredential,
        *,
        cancelled: OcrCancellationSignal | None = None,
    ) -> None:
        spec = self._specs.get(credential.model_id)
        if spec is None or not self._validate_model_binding(credential):
            raise OcrCredentialError(
                "llm.workbench.ocr.model_snapshot_changed"
            )
        cancellation = cancelled or self._stop
        try:
            dependency_sources = _dependency_sources(
                spec.dependency_modules,
                self._max_credential_files,
                extra_paths=self._dependency_sys_paths,
            )
            dependency_files = _dependency_files(dependency_sources)
            runtime_files = self._runtime_files()
            dependency_identity = _identity_digest(
                dependency_files, "dependency", cancellation
            )
            runtime_identity = _identity_digest(
                runtime_files, "runtime", cancellation
            )
            dependency_versions = _dependency_versions(dependency_sources)
            if (
                dependency_identity != credential.dependency_identity_sha256
                or runtime_identity != credential.runtime_identity_sha256
                or dependency_versions != credential.dependency_versions
                or _dependency_distribution_names(dependency_sources)
                != credential.dependency_distributions
                or tuple(str(item.path) for item in runtime_files)
                != credential.runtime_paths
            ):
                raise OcrCredentialError(
                    "llm.workbench.ocr.dependency_snapshot_changed"
                )
            verification_key = (
                credential.model_id,
                credential.model_digest_sha256,
                credential.dependency_digest_sha256,
            )
            with self._lock:
                if verification_key in self._verified_execution_content:
                    return
            dependency_content = _content_digest(
                dependency_files,
                "dependency-content",
                cancellation,
                self._max_dependency_bytes,
            )
            runtime_content = _content_digest(
                runtime_files,
                "runtime-content",
                cancellation,
                self._max_dependency_bytes,
            )
            if (
                dependency_content != credential.dependency_content_sha256
                or runtime_content != credential.runtime_digest_sha256
                or _combined_dependency_digest(
                    dependency_content,
                    runtime_content,
                    dependency_versions,
                )
                != credential.dependency_digest_sha256
            ):
                raise OcrCredentialError(
                    "llm.workbench.ocr.dependency_snapshot_changed"
                )
            with self._lock:
                self._verified_execution_content.add(verification_key)
        except OcrCredentialError:
            raise
        except (OSError, ValueError) as error:
            raise OcrCredentialError(
                "llm.workbench.ocr.dependency_snapshot_changed"
            ) from error

    def validate_binding(self, credential: OcrContentCredential) -> bool:
        try:
            spec = self._specs.get(credential.model_id)
            if spec is None:
                return False
            model_files = _root_files(
                self._managed_roots(credential),
                "managed-model",
                self._max_credential_files,
            )
            dependency_sources = _dependency_sources(
                spec.dependency_modules,
                self._max_credential_files,
                extra_paths=self._dependency_sys_paths,
            )
            dependency_files = _dependency_files(dependency_sources)
            dependency_versions = _dependency_versions(dependency_sources)
            runtime_files = self._runtime_files()
            return (
                _identity_digest(model_files, "managed-model", self._stop)
                == credential.model_identity_sha256
                and _identity_digest(
                    dependency_files, "dependency", self._stop
                )
                == credential.dependency_identity_sha256
                and _identity_digest(runtime_files, "runtime", self._stop)
                == credential.runtime_identity_sha256
                and _dependency_distribution_names(dependency_sources)
                == credential.dependency_distributions
                and dependency_versions == credential.dependency_versions
                and tuple(str(item.path) for item in runtime_files)
                == credential.runtime_paths
            )
        except (OcrCredentialError, OSError, ValueError):
            return False

    def execution_environment(
        self,
        credential: OcrContentCredential,
    ) -> dict[str, str]:
        spec = self._specs.get(credential.model_id)
        if spec is None:
            raise OcrCredentialError("llm.workbench.ocr.model_unknown")
        roots = self._managed_roots(credential)
        if len(roots) != len(spec.model_path_environments):
            raise OcrCredentialError("llm.workbench.ocr.model_snapshot_changed")
        environment = {
            name: str(_strip_extended_path_prefix(root))
            for name, root in zip(
                spec.model_path_environments, roots, strict=True
            )
        }
        environment[spec.revision_environment] = credential.source_revision or ""
        environment["YICHEN_OCR_MODEL_CONTENT_SHA256"] = (
            credential.model_digest_sha256
        )
        environment["YICHEN_OCR_DEPENDENCY_CONTENT_SHA256"] = (
            credential.dependency_digest_sha256
        )
        environment["YICHEN_OCR_DEPENDENCY_VERSIONS_JSON"] = json.dumps(
            credential.dependency_versions,
            sort_keys=True,
            separators=(",", ":"),
        )
        if credential.model_id == _DEEPSEEK_OCR_MODEL_ID:
            environment["YICHEN_ENABLE_DEEPSEEK_OCR_GPU"] = "1"
        return environment

    def _run(self) -> None:
        while not self._stop.is_set():
            with self._lock:
                model_id = next(
                    (
                        registered_model_id
                        for registered_model_id in self._specs
                        if registered_model_id in self._pending
                    ),
                    None,
                )
                if model_id is not None:
                    self._pending.remove(model_id)
            if model_id is None:
                with self._lock:
                    gc_requested = self._gc_requested
                    self._gc_requested = False
                if gc_requested:
                    with self._prepare_lock:
                        self._gc_snapshots_for_preparation()
                    continue
                self._wake.wait(1.0)
                self._wake.clear()
                continue
            self._prepare_or_validate(model_id)

    def _prepare_or_validate(self, model_id: str) -> None:
        spec = self._specs.get(model_id)
        if spec is None:
            return
        with self._prepare_lock:
            try:
                source_roots = _configured_model_roots(spec)
                revision = spec.configured_revision or os.environ.get(
                    spec.revision_environment
                ) or None
                source_files = _root_files(
                    source_roots,
                    "source-model",
                    self._max_credential_files,
                )
                source_identity = _identity_digest(
                    source_files,
                    f"source:{revision or ''}",
                    self._stop,
                )
                dependency_sources = _dependency_sources(
                    spec.dependency_modules,
                    self._max_credential_files,
                    extra_paths=self._dependency_sys_paths,
                )
                dependency_files = _dependency_files(dependency_sources)
                dependency_source_identity = _identity_digest(
                    dependency_files,
                    "dependency-source",
                    self._stop,
                )
                runtime_files = self._runtime_files()
                runtime_source_identity = _identity_digest(
                    runtime_files, "runtime-source", self._stop
                )
                with self._lock:
                    current = self._active.get(model_id)
                if (
                    current is not None
                    and current.source_revision == revision
                    and current.source_identity_sha256 == source_identity
                    and current.dependency_source_identity_sha256
                    == dependency_source_identity
                    and current.runtime_source_identity_sha256
                    == runtime_source_identity
                    and self.validate_binding(current)
                ):
                    view = OcrCredentialView("ready", None, current)
                else:
                    with self._lock:
                        self._views[model_id] = OcrCredentialView(
                            "preparing",
                            "llm.workbench.ocr.model_preparing",
                            None,
                        )
                    credential = self._prepare(
                        spec=spec,
                        source_roots=source_roots,
                        source_files=source_files,
                        dependency_sources=dependency_sources,
                        dependency_files=dependency_files,
                        runtime_files=runtime_files,
                        revision=revision,
                        source_identity=source_identity,
                        dependency_source_identity=dependency_source_identity,
                        runtime_source_identity=runtime_source_identity,
                        reusable=current,
                    )
                    self._persist(credential)
                    with self._lock:
                        self._credentials[
                            (
                                credential.model_id,
                                credential.model_digest_sha256,
                                credential.dependency_digest_sha256,
                            )
                        ] = credential
                        self._active[model_id] = credential
                    view = OcrCredentialView("ready", None, credential)
            except OcrCredentialError as error:
                view = OcrCredentialView("unavailable", error.code, None)
            except Exception:
                view = OcrCredentialView(
                    "unavailable",
                    "llm.workbench.ocr.credential_store_unavailable",
                    None,
                )
            with self._lock:
                self._views[model_id] = view
                self._last_checked[model_id] = time.monotonic()
            self._gc_snapshots_for_preparation()

    def _prepare(
        self,
        *,
        spec: OcrCredentialSpec,
        source_roots: tuple[Path, ...],
        source_files: tuple[_CredentialFile, ...],
        dependency_sources: tuple[_DependencySource, ...],
        dependency_files: tuple[_CredentialFile, ...],
        runtime_files: tuple[_CredentialFile, ...],
        revision: str | None,
        source_identity: str,
        dependency_source_identity: str,
        runtime_source_identity: str,
        reusable: OcrContentCredential | None,
    ) -> OcrContentCredential:
        dependency_content_sha256 = _content_digest(
            dependency_files,
            "dependency-content",
            self._stop,
            self._max_dependency_bytes,
        )
        runtime_digest_sha256 = _content_digest(
            runtime_files,
            "runtime-content",
            self._stop,
            self._max_dependency_bytes,
        )
        dependency_versions = _dependency_versions(dependency_sources)
        dependency_digest_sha256 = _combined_dependency_digest(
            dependency_content_sha256,
            runtime_digest_sha256,
            dependency_versions,
        )
        if (
            _identity_digest(
                dependency_files, "dependency-source", self._stop
            )
            != dependency_source_identity
            or _identity_digest(runtime_files, "runtime-source", self._stop)
            != runtime_source_identity
        ):
            raise OcrCredentialError(
                "llm.workbench.ocr.dependency_source_changed"
            )

        if (
            reusable is not None
            and reusable.source_revision == revision
            and reusable.source_identity_sha256 == source_identity
            and self._validate_model_binding(reusable)
        ):
            model_digest_sha256 = reusable.model_digest_sha256
            model_identity_sha256 = reusable.model_identity_sha256
            managed_roots = self._managed_roots(reusable)
        else:
            (
                model_digest_sha256,
                model_identity_sha256,
                managed_roots,
            ) = self._import_model(
                spec,
                source_roots,
                source_files,
                revision,
                source_identity,
                (
                    (reusable.model_id, reusable.model_digest_sha256)
                    if reusable is not None
                    else None
                ),
            )

        return OcrContentCredential(
            model_id=spec.model_id,
            source_revision=revision,
            source_identity_sha256=source_identity,
            dependency_source_identity_sha256=dependency_source_identity,
            runtime_source_identity_sha256=runtime_source_identity,
            model_digest_sha256=model_digest_sha256,
            dependency_content_sha256=dependency_content_sha256,
            runtime_digest_sha256=runtime_digest_sha256,
            dependency_digest_sha256=dependency_digest_sha256,
            model_identity_sha256=model_identity_sha256,
            dependency_identity_sha256=_identity_digest(
                dependency_files, "dependency", self._stop
            ),
            runtime_identity_sha256=_identity_digest(
                runtime_files, "runtime", self._stop
            ),
            managed_model_roots=tuple(
                root.relative_to(self.root).as_posix() for root in managed_roots
            ),
            dependency_distributions=_dependency_distribution_names(
                dependency_sources
            ),
            dependency_versions=dependency_versions,
            runtime_paths=tuple(str(item.path) for item in runtime_files),
            prepared_at_unix_ms=max(1, int(time.time() * 1_000)),
        )

    def _import_model(
        self,
        spec: OcrCredentialSpec,
        source_roots: tuple[Path, ...],
        source_files: tuple[_CredentialFile, ...],
        revision: str | None,
        source_identity: str,
        reclaimable_active: tuple[str, str] | None,
    ) -> tuple[str, str, tuple[Path, ...]]:
        source_size = sum(item.path.stat().st_size for item in source_files)
        self._gc_snapshots_for_preparation()
        snapshot_usage = _tree_size(self._snapshots_root)
        reclaimable_size = self._reclaimable_snapshot_size(
            reclaimable_active
        )
        if (
            source_size > self._max_managed_model_bytes
            or snapshot_usage + source_size - reclaimable_size
            > self._max_managed_model_bytes
        ):
            # Reclaimable active bytes are kept until the successor is durable;
            # pinned or grace-protected snapshots still count against quota.
            raise OcrCredentialError(
                "llm.workbench.ocr.model_snapshot_quota_exceeded"
            )
        safety_margin = min(
            256 * 1024 * 1024,
            max(16 * 1024 * 1024, source_size // 10),
        )
        if shutil.disk_usage(self.root).free < source_size + safety_margin:
            raise OcrCredentialError(
                "llm.workbench.ocr.model_snapshot_disk_full"
            )

        staging = self._staging_root / f"{spec.model_id}-{uuid4().hex}"
        staging.mkdir(parents=True, exist_ok=False)
        try:
            model_digest = hashlib.sha256()
            model_digest.update(f"revision:{revision or ''}\n".encode("utf-8"))
            for index, source_root in enumerate(source_roots):
                target_root = staging / f"root-{index}"
                target_root.mkdir(parents=True, exist_ok=False)
                _copy_and_hash_tree(
                    source_root,
                    target_root,
                    model_digest,
                    f"model:{index}",
                    self._stop,
                    self._max_credential_files,
                )
            if (
                _identity_digest(
                    source_files,
                    f"source:{revision or ''}",
                    self._stop,
                )
                != source_identity
            ):
                raise OcrCredentialError(
                    "llm.workbench.ocr.model_source_changed"
                )
            model_digest_sha256 = model_digest.hexdigest()
            final_root = (
                self._snapshots_root / spec.model_id / model_digest_sha256
            )
            final_root.parent.mkdir(parents=True, exist_ok=True)
            if final_root.exists():
                _remove_tree(staging)
            else:
                os.replace(staging, final_root)
            managed_roots = tuple(
                (final_root / f"root-{index}").resolve(strict=True)
                for index in range(len(source_roots))
            )
            _make_read_only(final_root)
            model_files = _root_files(
                managed_roots,
                "managed-model",
                self._max_credential_files,
            )
            return (
                model_digest_sha256,
                _identity_digest(model_files, "managed-model", self._stop),
                managed_roots,
            )
        except Exception:
            if staging.exists():
                _remove_tree(staging)
            raise

    def _validate_model_binding(
        self, credential: OcrContentCredential
    ) -> bool:
        try:
            files = _root_files(
                self._managed_roots(credential),
                "managed-model",
                self._max_credential_files,
            )
            return (
                _identity_digest(files, "managed-model", self._stop)
                == credential.model_identity_sha256
            )
        except (OcrCredentialError, OSError, ValueError):
            return False

    def _runtime_files(self) -> tuple[_CredentialFile, ...]:
        files: list[_CredentialFile] = []
        for index, value in enumerate(self._runtime_path_values):
            candidate = Path(value).expanduser()
            if not candidate.is_absolute() and candidate.parent == Path("."):
                located = shutil.which(value)
                if located is not None:
                    candidate = Path(located)
            try:
                path = candidate.resolve(strict=True)
            except OSError as error:
                raise OcrCredentialError(
                    "llm.workbench.ocr.worker_runtime_missing"
                ) from error
            if not path.is_file():
                raise OcrCredentialError(
                    "llm.workbench.ocr.worker_runtime_missing"
                )
            files.append(_CredentialFile(f"runtime:{index}:{path.name}", path))
        return tuple(files)

    def _persist(self, credential: OcrContentCredential) -> None:
        filename = (
            f"{credential.model_id}-{credential.model_digest_sha256}-"
            f"{credential.dependency_digest_sha256}.json"
        )
        _atomic_write_json(
            self._credentials_root / filename,
            credential.model_dump(mode="json"),
        )

    def _load_credentials_locked(self) -> None:
        self._credentials.clear()
        self._active.clear()
        for path in sorted(self._credentials_root.glob("*.json")):
            try:
                if path.is_symlink() or path.stat().st_size > 1024 * 1024:
                    raise OSError("invalid credential file")
                credential = OcrContentCredential.model_validate_json(
                    path.read_text(encoding="utf-8")
                )
                if credential.model_id not in self._specs:
                    continue
                self._managed_roots(credential)
                key = (
                    credential.model_id,
                    credential.model_digest_sha256,
                    credential.dependency_digest_sha256,
                )
                self._credentials[key] = credential
                active = self._active.get(credential.model_id)
                if (
                    active is None
                    or credential.prepared_at_unix_ms
                    > active.prepared_at_unix_ms
                ):
                    self._active[credential.model_id] = credential
            except Exception:
                continue
        for model_id, credential in self._active.items():
            self._views[model_id] = OcrCredentialView(
                "preparing", "llm.workbench.ocr.model_preparing", credential
            )

    def _managed_roots(
        self, credential: OcrContentCredential
    ) -> tuple[Path, ...]:
        allowed = (self._snapshots_root / credential.model_id).resolve()
        roots: list[Path] = []
        for relative in credential.managed_model_roots:
            candidate = (self.root / relative).resolve(strict=True)
            if not candidate.is_dir() or not candidate.is_relative_to(allowed):
                raise OcrCredentialError(
                    "llm.workbench.ocr.model_snapshot_changed"
                )
            roots.append(candidate)
        if not roots:
            raise OcrCredentialError(
                "llm.workbench.ocr.model_snapshot_changed"
            )
        return tuple(roots)

    def _clear_interrupted_staging_locked(self) -> None:
        for entry in tuple(self._staging_root.iterdir()):
            if entry.is_symlink():
                entry.unlink(missing_ok=True)
            elif entry.is_dir():
                _remove_tree(entry)
            else:
                entry.unlink(missing_ok=True)

    def _gc_snapshots_for_preparation(self) -> None:
        with self._lock:
            if not self._snapshot_pins_initialized:
                return
            protected = set(self._snapshot_pins)
            protected.update(
                (credential.model_id, credential.model_digest_sha256)
                for credential in self._active.values()
            )
            cutoff = time.time() - self._snapshot_grace_seconds
            removed: set[tuple[str, str]] = set()
            for model_root in tuple(self._snapshots_root.iterdir()):
                if not model_root.is_dir() or model_root.is_symlink():
                    continue
                for snapshot in tuple(model_root.iterdir()):
                    key = (model_root.name, snapshot.name)
                    try:
                        if (
                            key in protected
                            or self._recent_snapshot_uses.get(key, 0.0)
                            > cutoff
                            or not snapshot.is_dir()
                            or snapshot.is_symlink()
                            or snapshot.stat().st_mtime > cutoff
                        ):
                            continue
                        _remove_tree(snapshot)
                        removed.add(key)
                        self._recent_snapshot_uses.pop(key, None)
                    except OSError:
                        # A later preparation or pin update retries deletion.
                        continue
                try:
                    model_root.rmdir()
                except OSError:
                    pass
            if not removed:
                return
            self._credentials = {
                key: credential
                for key, credential in self._credentials.items()
                if (credential.model_id, credential.model_digest_sha256)
                not in removed
            }
            for path in tuple(self._credentials_root.glob("*.json")):
                try:
                    credential = OcrContentCredential.model_validate_json(
                        path.read_text(encoding="utf-8")
                    )
                    if (
                        credential.model_id,
                        credential.model_digest_sha256,
                    ) in removed:
                        path.unlink(missing_ok=True)
                except (OSError, ValueError):
                    continue

    def _reclaimable_snapshot_size(
        self,
        key: tuple[str, str] | None,
    ) -> int:
        if key is None:
            return 0
        with self._lock:
            if (
                not self._snapshot_pins_initialized
                or key in self._snapshot_pins
                or self._recent_snapshot_uses.get(key, 0.0)
                > time.time() - self._snapshot_grace_seconds
            ):
                return 0
            snapshot = self._snapshots_root / key[0] / key[1]
            try:
                if (
                    not snapshot.is_dir()
                    or snapshot.is_symlink()
                    or snapshot.stat().st_mtime
                    > time.time() - self._snapshot_grace_seconds
                ):
                    return 0
                return _tree_size(snapshot)
            except OSError:
                return 0


def _configured_model_roots(spec: OcrCredentialSpec) -> tuple[Path, ...]:
    if spec.configured_model_roots is not None:
        candidates = spec.configured_model_roots
    else:
        values = tuple(
            os.environ.get(name, "").strip()
            for name in spec.model_path_environments
        )
        if any(not value for value in values):
            raise OcrCredentialError(
                "llm.workbench.ocr.local_model_missing"
            )
        candidates = tuple(Path(value) for value in values)
    roots: list[Path] = []
    for candidate in candidates:
        if candidate.expanduser().is_symlink():
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_symlink_rejected"
            )
        try:
            root = candidate.expanduser().resolve(strict=True)
        except OSError as error:
            raise OcrCredentialError(
                "llm.workbench.ocr.local_model_missing"
            ) from error
        if not root.is_dir():
            raise OcrCredentialError(
                "llm.workbench.ocr.local_model_missing"
            )
        roots.append(root)
    if len(roots) != len(spec.model_path_environments):
        raise OcrCredentialError(
            "llm.workbench.ocr.local_model_missing"
        )
    return tuple(roots)


def _dependency_sources(
    modules: tuple[str, ...],
    max_files: int,
    *,
    extra_paths: tuple[Path, ...] = (),
) -> tuple[_DependencySource, ...]:
    if not modules:
        return ()
    package_distributions = {} if extra_paths else metadata.packages_distributions()
    sources: list[_DependencySource] = []
    observed_files = 0
    for module in modules:
        candidates = tuple(
            dict.fromkeys(
                (
                    *_DISTRIBUTION_OVERRIDES.get(module, ()),
                    *package_distributions.get(module.split(".", 1)[0], ()),
                    module,
                )
            )
        )
        distribution = _dependency_distribution(
            candidates,
            extra_paths=extra_paths,
        )
        if distribution is not None and distribution.files:
            distribution_name = (
                distribution.metadata.get("Name")
                or candidates[0]
            )
            files: list[_CredentialFile] = []
            for member in sorted(
                distribution.files,
                key=lambda value: value.as_posix(),
            ):
                unresolved = Path(str(member.locate()))
                if unresolved.is_symlink():
                    raise OcrCredentialError(
                        "llm.workbench.ocr.credential_symlink_rejected"
                    )
                try:
                    path = unresolved.resolve(strict=True)
                except OSError as error:
                    raise OcrCredentialError(
                        "llm.workbench.ocr.python_dependency_missing"
                    ) from error
                if not path.is_file():
                    continue
                files.append(
                    _CredentialFile(
                        f"dist:{distribution_name}:{member.as_posix()}",
                        path,
                    )
                )
            if not files:
                raise OcrCredentialError(
                    "llm.workbench.ocr.python_dependency_missing"
                )
            observed_files += len(files)
            sources.append(
                _DependencySource(
                    module=module,
                    distribution=distribution_name,
                    version=distribution.version,
                    files=tuple(files),
                )
            )
        else:
            roots = _module_roots(module, extra_paths=extra_paths)
            files = _root_files(
                roots,
                f"module:{module}",
                max_files - observed_files,
            )
            observed_files += len(files)
            sources.append(
                _DependencySource(
                    module=module,
                    distribution=None,
                    version=None,
                    files=files,
                )
            )
        if observed_files > max_files:
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_tree_too_large"
            )
    return tuple(sources)


def _dependency_distribution(
    candidates: tuple[str, ...],
    *,
    extra_paths: tuple[Path, ...],
) -> metadata.Distribution | None:
    if not extra_paths:
        for candidate in candidates:
            try:
                return metadata.distribution(candidate)
            except metadata.PackageNotFoundError:
                continue
        return None

    search_paths = tuple(
        str(path) for path in extra_paths if path.is_dir()
    )
    matches: list[metadata.Distribution] = []
    for candidate in candidates:
        matches.extend(
            metadata.Distribution.discover(
                name=candidate,
                path=search_paths,
            )
        )
    if len(matches) > 1:
        raise OcrCredentialError(
            "llm.workbench.ocr.python_dependency_missing"
        )
    return matches[0] if matches else None


def _module_roots(
    module: str,
    *,
    extra_paths: tuple[Path, ...] = (),
) -> tuple[Path, ...]:
    try:
        module_spec = (
            _module_spec_from_paths(module, extra_paths)
            if extra_paths
            else importlib.util.find_spec(module)
        )
    except (ImportError, AttributeError, ValueError) as error:
        raise OcrCredentialError(
            "llm.workbench.ocr.python_dependency_missing"
        ) from error
    if module_spec is None:
        raise OcrCredentialError(
            "llm.workbench.ocr.python_dependency_missing"
        )
    candidates = (
        tuple(Path(value) for value in module_spec.submodule_search_locations)
        if module_spec.submodule_search_locations
        else (Path(module_spec.origin),)
        if module_spec.origin
        else ()
    )
    if not candidates:
        raise OcrCredentialError(
            "llm.workbench.ocr.python_dependency_missing"
        )
    roots: list[Path] = []
    for candidate in candidates:
        try:
            root = candidate.resolve(strict=True)
        except OSError as error:
            raise OcrCredentialError(
                "llm.workbench.ocr.python_dependency_missing"
            ) from error
        roots.append(root)
    return tuple(roots)


def _module_spec_from_paths(
    module: str,
    paths: tuple[Path, ...],
) -> Any | None:
    module_parts = module.split(".")
    search_locations = tuple(
        str(path) for path in paths if path.is_dir()
    )
    module_spec: Any | None = None
    qualified_name = ""
    for index, name in enumerate(module_parts):
        qualified_name = (
            f"{qualified_name}.{name}" if qualified_name else name
        )
        module_spec = PathFinder.find_spec(
            qualified_name,
            list(search_locations),
        )
        if module_spec is None:
            return None
        if index + 1 < len(module_parts):
            search_locations = tuple(
                module_spec.submodule_search_locations or ()
            )
            if not search_locations:
                return None
    return module_spec


def _dependency_files(
    sources: tuple[_DependencySource, ...],
) -> tuple[_CredentialFile, ...]:
    files: list[_CredentialFile] = []
    seen: set[tuple[str, Path]] = set()
    for source in sources:
        for item in source.files:
            key = (item.label, item.path)
            if key not in seen:
                seen.add(key)
                files.append(item)
    return tuple(sorted(files, key=lambda item: item.label))


def _dependency_distribution_names(
    sources: tuple[_DependencySource, ...],
) -> tuple[str, ...]:
    return tuple(
        sorted(
            source.distribution
            for source in sources
            if source.distribution is not None
        )
    )


def _dependency_versions(
    sources: tuple[_DependencySource, ...],
) -> dict[str, str]:
    return {
        source.distribution: source.version
        for source in sources
        if source.distribution is not None and source.version is not None
    }


def _root_files(
    roots: tuple[Path, ...],
    namespace: str,
    max_files: int,
) -> tuple[_CredentialFile, ...]:
    files: list[_CredentialFile] = []
    for index, root in enumerate(roots):
        files.extend(_tree_files(root, f"{namespace}:{index}"))
        if len(files) > max_files:
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_tree_too_large"
            )
    return tuple(files)


def _tree_files(root_value: Path, namespace: str) -> list[_CredentialFile]:
    if root_value.is_symlink():
        raise OcrCredentialError(
            "llm.workbench.ocr.credential_symlink_rejected"
        )
    root = root_value.resolve(strict=True)
    if root.is_file():
        return [_CredentialFile(f"{namespace}:{root.name}", root)]
    if not root.is_dir():
        raise OcrCredentialError(
            "llm.workbench.ocr.credential_source_missing"
        )
    entries: list[_CredentialFile] = []
    for entry in sorted(root.rglob("*"), key=lambda value: value.as_posix()):
        if entry.is_symlink():
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_symlink_rejected"
            )
        if entry.is_file():
            relative = entry.relative_to(root).as_posix()
            entries.append(
                _CredentialFile(f"{namespace}:{relative}", entry)
            )
    if not entries:
        raise OcrCredentialError(
            "llm.workbench.ocr.credential_source_empty"
        )
    return entries


def _identity_digest(
    files: tuple[_CredentialFile, ...],
    namespace: str,
    cancelled: OcrCancellationSignal,
) -> str:
    digest = hashlib.sha256()
    digest.update(f"{namespace}\n".encode("utf-8"))
    for item in files:
        if cancelled.is_set():
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_cancelled"
            )
        file_stat = item.path.stat()
        digest.update(
            (
                f"{item.label}:{item.path}:{file_stat.st_dev}:"
                f"{file_stat.st_ino}:{file_stat.st_size}:"
                f"{file_stat.st_mtime_ns}\n"
            ).encode("utf-8")
        )
    return digest.hexdigest()


def _content_digest(
    files: tuple[_CredentialFile, ...],
    namespace: str,
    cancelled: OcrCancellationSignal,
    max_bytes: int,
) -> str:
    digest = hashlib.sha256()
    digest.update(f"{namespace}\n".encode("utf-8"))
    total_bytes = 0
    for item in files:
        if cancelled.is_set():
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_cancelled"
            )
        before = item.path.stat()
        total_bytes += before.st_size
        if total_bytes > max_bytes:
            raise OcrCredentialError(
                "llm.workbench.ocr.dependency_credential_too_large"
            )
        digest.update(
            f"{item.label}:{before.st_size}\n".encode("utf-8")
        )
        with item.path.open("rb") as handle:
            while chunk := handle.read(1024 * 1024):
                if cancelled.is_set():
                    raise OcrCredentialError(
                        "llm.workbench.ocr.credential_cancelled"
                    )
                digest.update(chunk)
        after = item.path.stat()
        if not _same_file_identity(before, after):
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_source_changed"
            )
    return digest.hexdigest()


def _copy_and_hash_tree(
    source_root: Path,
    target_root: Path,
    digest: Any,
    namespace: str,
    cancelled: OcrCancellationSignal,
    max_files: int,
) -> None:
    source_files = _tree_files(source_root, namespace)
    if len(source_files) > max_files:
        raise OcrCredentialError(
            "llm.workbench.ocr.credential_tree_too_large"
        )
    prefix = f"{namespace}:"
    for item in source_files:
        if cancelled.is_set():
            raise OcrCredentialError(
                "llm.workbench.ocr.credential_cancelled"
            )
        relative = item.label.removeprefix(prefix)
        before = item.path.stat()
        target = target_root / Path(relative)
        target.parent.mkdir(parents=True, exist_ok=True)
        digest.update(f"{item.label}:{before.st_size}\n".encode("utf-8"))
        with item.path.open("rb") as reader, target.open("xb") as writer:
            while chunk := reader.read(1024 * 1024):
                if cancelled.is_set():
                    raise OcrCredentialError(
                        "llm.workbench.ocr.credential_cancelled"
                    )
                digest.update(chunk)
                writer.write(chunk)
            writer.flush()
            os.fsync(writer.fileno())
        after = item.path.stat()
        if not _same_file_identity(before, after):
            raise OcrCredentialError(
                "llm.workbench.ocr.model_source_changed"
            )


def _combined_dependency_digest(
    dependency_content_sha256: str,
    runtime_digest_sha256: str,
    dependency_versions: dict[str, str],
) -> str:
    payload = {
        "schema_version": 1,
        "dependency_content_sha256": dependency_content_sha256,
        "runtime_digest_sha256": runtime_digest_sha256,
        "dependency_versions": dependency_versions,
    }
    return hashlib.sha256(
        json.dumps(payload, sort_keys=True, separators=(",", ":")).encode(
            "utf-8"
        )
    ).hexdigest()


def _same_file_identity(before: os.stat_result, after: os.stat_result) -> bool:
    return (
        before.st_dev == after.st_dev
        and before.st_ino == after.st_ino
        and before.st_size == after.st_size
        and before.st_mtime_ns == after.st_mtime_ns
    )


def _tree_size(root: Path) -> int:
    total = 0
    for entry in root.rglob("*"):
        if entry.is_file():
            total += entry.stat().st_size
    return total


def _make_read_only(root: Path) -> None:
    for entry in sorted(root.rglob("*"), reverse=True):
        if entry.is_file():
            entry.chmod(stat.S_IREAD)
        elif entry.is_dir():
            entry.chmod(stat.S_IREAD | stat.S_IEXEC)
    root.chmod(stat.S_IREAD | stat.S_IEXEC)


def _remove_tree(root: Path) -> None:
    def make_writable_and_retry(
        function: Any, path: str, _error: Any
    ) -> None:
        os.chmod(path, stat.S_IWRITE | stat.S_IREAD | stat.S_IEXEC)
        function(path)

    shutil.rmtree(root, onerror=make_writable_and_retry)


def _atomic_write_json(path: Path, payload: dict[str, object]) -> None:
    encoded = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode(
        "utf-8"
    )
    temporary = path.with_name(f".{path.name}.{uuid4().hex}.tmp")
    try:
        with temporary.open("xb") as handle:
            handle.write(encoded)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def _positive_environment_integer(name: str) -> int | None:
    raw = os.environ.get(name, "").strip()
    if not raw:
        return None
    try:
        value = int(raw)
    except ValueError:
        return None
    return value if value > 0 else None


__all__ = [
    "OcrContentCredential",
    "OcrContentCredentialStore",
    "OcrCredentialError",
    "OcrCredentialSpec",
    "OcrCredentialView",
]
