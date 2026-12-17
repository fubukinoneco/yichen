from __future__ import annotations

import hashlib
import os
import stat
import tempfile
import threading
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import Literal, Protocol

from pydantic import Field

from ..assets import AssetResolutionError, WorkbenchAssetManager
from ..contracts import (
    MAX_ASSET_BINDINGS,
    MAX_TOTAL_INPUT_ASSET_BYTES,
    RESOLVED_ASSET_BINDINGS_KEY,
    AssetBinding as ProviderAssetBinding,
    AssetHandle,
    AssetKind,
    ResolvedAssetBinding,
)
from .contracts import (
    ArtifactRef,
    AssetBinding,
    TaskFileBinding,
    WorkbenchV2Contract,
)
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN


_STABLE_INPUT_EXPIRY_UNIX_MS = 9_223_372_036_854_775_807
_COPY_CHUNK_BYTES = 1_048_576
MAX_MODEL_SAFE_TEXT_INPUT_BYTES = 1_048_576
_MODEL_SAFE_TEXT_MEDIA_TYPES = frozenset({"text/plain"})


class ProviderInputMaterializationError(ValueError):
    code = "llm.workbench.provider_input_materialization_failed"


class ProviderInputResolveRequest(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    public_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    expected_kind: AssetKind
    expected_media_type: str = Field(min_length=3, max_length=160)
    expected_size_bytes: int = Field(ge=0)
    expected_sha256: str = Field(pattern=SHA256_PATTERN)
    expected_display_name: str | None = Field(default=None, min_length=1, max_length=260)


class ProviderInputResolveReceipt(WorkbenchV2Contract):
    public_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    kind: AssetKind
    media_type: str = Field(min_length=3, max_length=160)
    size_bytes: int = Field(ge=0)
    sha256: str = Field(pattern=SHA256_PATTERN)
    display_name: str = Field(min_length=1, max_length=260)
    source_path: str = Field(min_length=1, max_length=32_768)


class ProviderInputResolver(Protocol):
    def resolve(
        self,
        request: ProviderInputResolveRequest,
    ) -> ProviderInputResolveReceipt | Mapping[str, object]: ...


class ManagedProviderTextInput(WorkbenchV2Contract):
    """Trusted bytes decoded once into untrusted model-facing task content."""

    source_scope: Literal["task-file", "asset"]
    public_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    media_type: Literal["text/plain"]
    display_name: str | None = Field(default=None, min_length=1, max_length=260)
    content: str = Field(max_length=MAX_MODEL_SAFE_TEXT_INPUT_BYTES)


class MaterializedProviderInputs(WorkbenchV2Contract):
    asset_ids: tuple[str, ...] = ()
    asset_bindings: tuple[dict[str, object], ...] = ()
    resolved_asset_bindings: tuple[dict[str, object], ...] = ()
    required_capabilities: tuple[str, ...] = ()
    model_safe_text_inputs: tuple[ManagedProviderTextInput, ...] = ()

    def extend_input(self, input_payload: dict[str, object]) -> dict[str, object]:
        if not self.asset_ids:
            return input_payload
        public = _plain_json(self.asset_bindings)
        resolved = _plain_json(self.resolved_asset_bindings)
        return {
            **input_payload,
            "asset_bindings": public,
            RESOLVED_ASSET_BINDINGS_KEY: resolved,
        }


def _plain_json(value: object) -> object:
    if isinstance(value, Mapping):
        return {str(key): _plain_json(item) for key, item in value.items()}
    if isinstance(value, Sequence) and not isinstance(value, (str, bytes)):
        return [_plain_json(item) for item in value]
    return value


class ManagedProviderInputMaterializer:
    """Freezes provider media and reads bounded UTF-8 task content once."""

    def __init__(self, asset_manager: WorkbenchAssetManager, *, cleanup_stale: bool = True) -> None:
        if type(asset_manager) is not WorkbenchAssetManager:
            raise ProviderInputMaterializationError(
                "provider input materializer requires the managed asset runtime"
            )
        self._asset_manager = asset_manager
        self._resolver: ProviderInputResolver | None = None
        self._trusted_text_inputs: dict[
            tuple[str, str, str, str, int, str, str | None],
            ManagedProviderTextInput,
        ] = {}
        self._lock = threading.RLock()
        if cleanup_stale:
            self._cleanup_stale_execution_roots()

    def bind_resolver(self, resolver: ProviderInputResolver) -> None:
        if not callable(getattr(resolver, "resolve", None)):
            raise ProviderInputMaterializationError(
                "provider input resolver does not implement resolve"
            )
        with self._lock:
            if self._resolver is not None and self._resolver is not resolver:
                raise ProviderInputMaterializationError(
                    "provider input resolver is already bound"
                )
            self._resolver = resolver

    def materialize_task_inputs(
        self,
        *,
        execution_id: str,
        task_files: Sequence[TaskFileBinding],
        asset_bindings: Sequence[AssetBinding],
    ) -> MaterializedProviderInputs:
        sources: list[_InputSource] = []
        for binding in task_files:
            sources.append(
                _InputSource(
                    source_scope="task-file",
                    public_ref=binding.file_ref,
                    media_type=binding.media_type,
                    size_bytes=binding.size_bytes,
                    sha256=binding.sha256,
                    expected_display_name=binding.display_name,
                    read_bytes=None,
                )
            )
        for binding in asset_bindings:
            sources.append(
                _InputSource(
                    source_scope="asset",
                    public_ref=binding.asset_ref,
                    media_type=binding.media_type,
                    size_bytes=binding.size_bytes,
                    sha256=binding.sha256,
                    expected_display_name=None,
                    read_bytes=None,
                )
            )
        return self._materialize(execution_id=execution_id, sources=sources)

    def materialize_task_artifacts(
        self,
        *,
        execution_id: str,
        artifacts: Sequence[ArtifactRef],
        read_artifact: Callable[[str, ArtifactRef], bytes],
    ) -> MaterializedProviderInputs:
        sources = [
            _InputSource(
                source_scope="artifact",
                public_ref=artifact.artifact_ref,
                media_type=artifact.media_type,
                size_bytes=artifact.size_bytes,
                sha256=artifact.sha256,
                expected_display_name=None,
                read_bytes=lambda artifact=artifact: read_artifact(
                    execution_id, artifact
                ),
            )
            for artifact in artifacts
            if artifact.media_type.startswith(("image/", "audio/", "video/"))
        ]
        return self._materialize(execution_id=execution_id, sources=sources)

    def materialize_tool_image(self, *, execution_id: str, image) -> MaterializedProviderInputs:
        from .task_tool_images import BoundToolImage

        if type(image) is not BoundToolImage:
            raise ProviderInputMaterializationError("tool image requires a bound native input")
        return self._materialize(execution_id=execution_id, sources=[_InputSource(
            source_scope="native-tool-image",
            public_ref=self._tool_image_copy_ref(image.execution_id, image.attempt_ref, image.sha256),
            media_type=image.media_type, size_bytes=len(image.data), sha256=image.sha256,
            expected_display_name=None, read_bytes=lambda: image.data,
        )])

    def release_tool_image(self, *, execution_id: str, originating_execution_id: str, image) -> None:
        from .task_tool_images import ToolImageFollowup

        if type(image) is not ToolImageFollowup:
            raise ProviderInputMaterializationError("tool image release requires the original provider input")
        target = self._target_path(execution_id=execution_id, source_scope="native-tool-image",
            public_ref=self._tool_image_copy_ref(originating_execution_id, image.tool_attempt_ref, image.sha256))
        with self._lock:
            try:
                metadata = target.lstat()
            except FileNotFoundError:
                return
            except OSError as error:
                raise ProviderInputMaterializationError("provider tool image cache is inaccessible") from error
            try:
                expected = self._asset_manager.input_root.resolve(strict=True) / target.parent.name / target.name
                if (not stat.S_ISREG(metadata.st_mode) or target.is_symlink() or target.parent.is_symlink()
                        or target.resolve(strict=True) != expected):
                    raise ProviderInputMaterializationError("provider tool image release target is invalid")
                target.unlink()
            except OSError as error:
                raise ProviderInputMaterializationError("provider tool image cache could not be removed") from error

    @staticmethod
    def _tool_image_copy_ref(execution_id, attempt_ref, sha256):
        # A later identical read gets its own short-lived copy; neither can unlink a baseline attachment.
        return hashlib.sha256(f"{execution_id}\0{attempt_ref}\0{sha256}".encode("utf-8")).hexdigest()

    def materialize_interactive_copies(self, *, execution_id: str, attachments) -> MaterializedProviderInputs:
        from .agent_runtime.attachments import read_verified_copy
        from .agent_runtime.contracts import InteractiveAttachmentSource

        sources = []
        for attachment in attachments:
            if type(attachment) is not InteractiveAttachmentSource or attachment.kind != "copy":
                raise ProviderInputMaterializationError("interactive input is not a framework-owned copy")
            if attachment.media_type == "text/plain" and not attachment.size_bytes:
                read_verified_copy(attachment)
                continue
            sources.append(_InputSource(
                source_scope="asset", public_ref="attachment:" + attachment.attachment_id,
                media_type=attachment.media_type, size_bytes=attachment.size_bytes, sha256=attachment.sha256,
                expected_display_name=attachment.name, read_bytes=lambda source=attachment: read_verified_copy(source),
            ))
        return self._materialize(execution_id=execution_id, sources=sources)

    def materialize_voice_copy(self, *, execution_id: str, wav: bytes) -> MaterializedProviderInputs:
        from ..voice_provider import VOICE_INPUT_MAX_BYTES

        if type(wav) is not bytes or not 44 < len(wav) <= VOICE_INPUT_MAX_BYTES:
            raise ProviderInputMaterializationError("voice input is not a bounded captured WAV")
        return self._materialize(execution_id=execution_id, sources=[_InputSource(
            source_scope="asset", public_ref="voice:" + execution_id, media_type="audio/wav",
            size_bytes=len(wav), sha256=hashlib.sha256(wav).hexdigest(),
            expected_display_name="recording.wav", read_bytes=lambda: wav,
        )])

    def release_execution(self, execution_id: str) -> None:
        execution_root = self._execution_root(execution_id)
        with self._lock:
            stale_text_keys = tuple(
                key for key in self._trusted_text_inputs if key[0] == execution_id
            )
            for key in stale_text_keys:
                self._trusted_text_inputs.pop(key, None)
            if not execution_root.exists():
                return
            try:
                input_root = self._asset_manager.input_root.resolve(strict=True)
                resolved_root = execution_root.resolve(strict=True)
                resolved_root.relative_to(input_root)
                if execution_root.is_symlink() or not resolved_root.is_dir():
                    raise ProviderInputMaterializationError(
                        "provider input release target is invalid"
                    )
                for entry in os.scandir(resolved_root):
                    metadata = entry.stat(follow_symlinks=False)
                    if entry.is_symlink() or not stat.S_ISREG(metadata.st_mode):
                        raise ProviderInputMaterializationError(
                            "provider input release found an unexpected entry"
                        )
                    Path(entry.path).unlink()
                resolved_root.rmdir()
            except FileNotFoundError:
                return
            except OSError as error:
                raise ProviderInputMaterializationError(
                    "provider input release failed"
                ) from error

    def _cleanup_stale_execution_roots(self) -> None:
        """Drop only this materializer's deterministic restart cache directories."""

        try:
            for candidate in self._asset_manager.input_root.iterdir():
                if (
                    len(candidate.name) != 64
                    or any(character not in "0123456789abcdef" for character in candidate.name)
                ):
                    continue
                if candidate.is_symlink():
                    candidate.unlink()
                    continue
                if not candidate.is_dir():
                    continue
                entries = tuple(candidate.iterdir())
                for entry in entries:
                    if (
                        entry.is_symlink()
                        or not entry.is_file()
                        or (
                            entry.suffix != ".asset"
                            and not (
                                entry.name.startswith("input-")
                                and entry.suffix == ".partial"
                            )
                        )
                    ):
                        raise ProviderInputMaterializationError(
                            "provider input restart cache contains an unexpected entry"
                        )
                    entry.unlink()
                candidate.rmdir()
        except ProviderInputMaterializationError:
            raise
        except OSError as error:
            raise ProviderInputMaterializationError(
                "provider input restart cache could not be cleaned"
            ) from error

    def _materialize(
        self,
        *,
        execution_id: str,
        sources: Sequence["_InputSource"],
    ) -> MaterializedProviderInputs:
        materialized_sources = tuple(
            source
            for source in sources
            if not (
                source.source_scope == "task-file" and source.size_bytes == 0
            )
        )
        if not materialized_sources:
            return MaterializedProviderInputs()
        if len(materialized_sources) > MAX_ASSET_BINDINGS:
            raise ProviderInputMaterializationError(
                "provider request contains too many managed inputs"
            )
        if (
            sum(source.size_bytes for source in materialized_sources)
            > MAX_TOTAL_INPUT_ASSET_BYTES
        ):
            raise ProviderInputMaterializationError(
                "provider request managed inputs exceed the total byte limit"
            )
        keys = tuple(source.public_ref for source in materialized_sources)
        if len(set(keys)) != len(keys):
            raise ProviderInputMaterializationError(
                "provider request contains duplicate managed input references"
            )
        if (
            sum(
                source.size_bytes
                for source in materialized_sources
                if _is_model_safe_text(source.media_type)
            )
            > MAX_MODEL_SAFE_TEXT_INPUT_BYTES
        ):
            raise ProviderInputMaterializationError(
                "provider managed text inputs exceed the model-safe byte limit"
            )

        public: list[dict[str, object]] = []
        resolved: list[dict[str, object]] = []
        asset_ids: list[str] = []
        capabilities: set[str] = set()
        text_inputs: list[ManagedProviderTextInput] = []
        with self._lock:
            for source in materialized_sources:
                kind = _asset_kind(source.media_type)
                if source.size_bytes <= 0 or source.size_bytes > kind.maximum_bytes:
                    raise ProviderInputMaterializationError(
                        "provider managed input has an unsupported size"
                    )
                if _is_model_safe_text(source.media_type):
                    text_inputs.append(
                        self._materialize_text_input(
                            execution_id=execution_id,
                            source=source,
                            kind=kind,
                        )
                    )
                    continue
                target = self._target_path(
                    execution_id=execution_id,
                    source_scope=source.source_scope,
                    public_ref=source.public_ref,
                )
                if source.read_bytes is None:
                    receipt = self._resolve_external(
                        execution_id=execution_id,
                        source=source,
                        kind=kind,
                    )
                    if not target.exists():
                        self._freeze_path(receipt.source_path, target, source)
                elif not target.exists():
                    self._freeze_bytes(source.read_bytes(), target, source)

                identity = hashlib.sha256(
                    f"{execution_id}\0{source.source_scope}\0{source.public_ref}".encode(
                        "utf-8"
                    )
                ).hexdigest()[:48]
                asset_id = f"v2a-{identity}"
                handle_id = f"v2h-{identity}"
                display_name = _provider_display_name(source, kind, identity)
                handle = AssetHandle(
                    handle_id=handle_id,
                    kind=kind,
                    mime_type=source.media_type,
                    display_name=display_name,
                    size_bytes=source.size_bytes,
                    sha256=source.sha256,
                    expires_at_unix_ms=_STABLE_INPUT_EXPIRY_UNIX_MS,
                )
                binding = ProviderAssetBinding(asset_id=asset_id, handle=handle)
                resolved_binding = ResolvedAssetBinding(
                    asset_id=asset_id,
                    handle_id=handle_id,
                    kind=kind,
                    mime_type=source.media_type,
                    display_name=display_name,
                    size_bytes=source.size_bytes,
                    sha256=source.sha256,
                    sandbox_path=str(target),
                )
                public.append(binding.model_dump(mode="json"))
                resolved.append(resolved_binding.model_dump(mode="json"))
                asset_ids.append(asset_id)
                capabilities.add(kind.required_capability)

            self._verify_frozen(public, resolved)
        return MaterializedProviderInputs(
            asset_ids=tuple(asset_ids),
            asset_bindings=tuple(public),
            resolved_asset_bindings=tuple(resolved),
            required_capabilities=tuple(sorted(capabilities)),
            model_safe_text_inputs=tuple(text_inputs),
        )

    def _materialize_text_input(
        self,
        *,
        execution_id: str,
        source: "_InputSource",
        kind: AssetKind,
    ) -> ManagedProviderTextInput:
        if source.size_bytes > MAX_MODEL_SAFE_TEXT_INPUT_BYTES:
            raise ProviderInputMaterializationError(
                "provider managed text input exceeds the model-safe byte limit"
            )
        cache_key = (
            execution_id,
            source.source_scope,
            source.public_ref,
            source.media_type,
            source.size_bytes,
            source.sha256,
            source.expected_display_name,
        )
        cached = self._trusted_text_inputs.get(cache_key)
        if cached is not None:
            return cached

        if source.read_bytes is None:
            receipt = self._resolve_external(
                execution_id=execution_id,
                source=source,
                kind=kind,
            )
            content_bytes = self._read_verified_text_path(receipt.source_path, source)
        else:
            content_bytes = source.read_bytes()
            self._verify_text_bytes(content_bytes, source)
        try:
            content = content_bytes.decode("utf-8")
        except UnicodeDecodeError as error:
            raise ProviderInputMaterializationError(
                "provider managed text input is not valid UTF-8"
            ) from error
        materialized = ManagedProviderTextInput(
            source_scope=source.source_scope,
            public_ref=source.public_ref,
            media_type="text/plain",
            display_name=source.expected_display_name,
            content=content,
        )
        self._trusted_text_inputs[cache_key] = materialized
        return materialized

    def _read_verified_text_path(
        self,
        source_path: str,
        source: "_InputSource",
    ) -> bytes:
        candidate = Path(source_path)
        if not candidate.is_absolute():
            raise ProviderInputMaterializationError(
                "provider managed input source path is not absolute"
            )
        try:
            before = candidate.lstat()
            if not stat.S_ISREG(before.st_mode) or candidate.is_symlink():
                raise ProviderInputMaterializationError(
                    "provider managed input source is not a regular file"
                )
            content = bytearray()
            digest = hashlib.sha256()
            with candidate.open("rb") as stream:
                while chunk := stream.read(_COPY_CHUNK_BYTES):
                    content.extend(chunk)
                    if len(content) > source.size_bytes:
                        raise ProviderInputMaterializationError(
                            "provider managed input exceeds its frozen size"
                        )
                    digest.update(chunk)
            after = candidate.stat()
            if (
                before.st_size != after.st_size
                or before.st_mtime_ns != after.st_mtime_ns
                or before.st_ino != after.st_ino
            ):
                raise ProviderInputMaterializationError(
                    "provider managed input source changed during materialization"
                )
        except ProviderInputMaterializationError:
            raise
        except OSError as error:
            raise ProviderInputMaterializationError(
                "provider managed input source is unreadable"
            ) from error
        frozen = bytes(content)
        self._verify_text_bytes(frozen, source, digest=digest.hexdigest())
        return frozen

    @staticmethod
    def _verify_text_bytes(
        content: bytes,
        source: "_InputSource",
        *,
        digest: str | None = None,
    ) -> None:
        if not isinstance(content, bytes):
            raise ProviderInputMaterializationError(
                "provider managed text source did not return bytes"
            )
        if (
            len(content) != source.size_bytes
            or (digest or hashlib.sha256(content).hexdigest()) != source.sha256
        ):
            raise ProviderInputMaterializationError(
                "provider managed text bytes conflict with frozen metadata"
            )

    def _resolve_external(
        self,
        *,
        execution_id: str,
        source: "_InputSource",
        kind: AssetKind,
    ) -> ProviderInputResolveReceipt:
        resolver = self._resolver
        if resolver is None:
            raise ProviderInputMaterializationError(
                "provider managed input resolver is unavailable"
            )
        request = ProviderInputResolveRequest(
            execution_id=execution_id,
            public_ref=source.public_ref,
            expected_kind=kind,
            expected_media_type=source.media_type,
            expected_size_bytes=source.size_bytes,
            expected_sha256=source.sha256,
            expected_display_name=source.expected_display_name,
        )
        try:
            receipt = ProviderInputResolveReceipt.model_validate(
                resolver.resolve(request)
            )
        except Exception as error:
            raise ProviderInputMaterializationError(
                "provider managed input resolver rejected the input"
            ) from error
        if (
            receipt.public_ref != source.public_ref
            or receipt.kind is not kind
            or receipt.media_type != source.media_type
            or receipt.size_bytes != source.size_bytes
            or receipt.sha256 != source.sha256
            or (
                source.expected_display_name is not None
                and receipt.display_name != source.expected_display_name
            )
        ):
            raise ProviderInputMaterializationError(
                "provider managed input receipt conflicts with the frozen task"
            )
        return receipt

    def _freeze_path(
        self,
        source_path: str,
        target: Path,
        source: "_InputSource",
    ) -> None:
        candidate = Path(source_path)
        if not candidate.is_absolute():
            raise ProviderInputMaterializationError(
                "provider managed input source path is not absolute"
            )
        try:
            before = candidate.lstat()
            if not stat.S_ISREG(before.st_mode) or candidate.is_symlink():
                raise ProviderInputMaterializationError(
                    "provider managed input source is not a regular file"
                )
            with candidate.open("rb") as stream:
                self._freeze_chunks(iter(lambda: stream.read(_COPY_CHUNK_BYTES), b""), target, source)
            after = candidate.stat()
            if (
                before.st_size != after.st_size
                or before.st_mtime_ns != after.st_mtime_ns
                or before.st_ino != after.st_ino
            ):
                raise ProviderInputMaterializationError(
                    "provider managed input source changed during materialization"
                )
        except ProviderInputMaterializationError:
            raise
        except OSError as error:
            raise ProviderInputMaterializationError(
                "provider managed input source is unreadable"
            ) from error

    def _freeze_bytes(
        self,
        content: bytes,
        target: Path,
        source: "_InputSource",
    ) -> None:
        if not isinstance(content, bytes):
            raise ProviderInputMaterializationError(
                "provider Task artifact source did not return bytes"
            )
        self._freeze_chunks((content,), target, source)

    def _freeze_chunks(
        self,
        chunks: Sequence[bytes] | object,
        target: Path,
        source: "_InputSource",
    ) -> None:
        if target.exists():
            return
        target.parent.mkdir(parents=True, exist_ok=True)
        descriptor, temporary_name = tempfile.mkstemp(
            prefix="input-", suffix=".partial", dir=target.parent
        )
        size_bytes = 0
        try:
            with os.fdopen(descriptor, "wb") as stream:
                for chunk in chunks:  # type: ignore[union-attr]
                    if not isinstance(chunk, bytes):
                        raise ProviderInputMaterializationError(
                            "provider managed input source returned invalid bytes"
                        )
                    size_bytes += len(chunk)
                    if size_bytes > source.size_bytes:
                        raise ProviderInputMaterializationError(
                            "provider managed input exceeds its frozen size"
                        )
                    stream.write(chunk)
                stream.flush()
                os.fsync(stream.fileno())
            if size_bytes != source.size_bytes:
                raise ProviderInputMaterializationError(
                    "provider managed input bytes conflict with frozen metadata"
                )
            os.replace(temporary_name, target)
        except Exception:
            try:
                os.unlink(temporary_name)
            except FileNotFoundError:
                pass
            raise

    def _verify_frozen(
        self,
        public: list[dict[str, object]],
        resolved: list[dict[str, object]],
    ) -> None:
        class _Request:
            input = {
                "asset_bindings": public,
                RESOLVED_ASSET_BINDINGS_KEY: resolved,
            }

        try:
            self._asset_manager.resolve_request_assets(_Request())  # type: ignore[arg-type]
        except (AssetResolutionError, ValueError) as error:
            raise ProviderInputMaterializationError(
                "provider managed input failed asset verification"
            ) from error

    def _execution_root(self, execution_id: str) -> Path:
        digest = hashlib.sha256(execution_id.encode("utf-8")).hexdigest()
        return self._asset_manager.input_root / digest

    def _target_path(
        self,
        *,
        execution_id: str,
        source_scope: str,
        public_ref: str,
    ) -> Path:
        digest = hashlib.sha256(
            f"{source_scope}\0{public_ref}".encode("utf-8")
        ).hexdigest()
        return self._execution_root(execution_id) / f"{digest}.asset"


class _InputSource:
    __slots__ = (
        "source_scope",
        "public_ref",
        "media_type",
        "size_bytes",
        "sha256",
        "expected_display_name",
        "read_bytes",
    )

    def __init__(
        self,
        *,
        source_scope: str,
        public_ref: str,
        media_type: str,
        size_bytes: int,
        sha256: str,
        expected_display_name: str | None,
        read_bytes: Callable[[], bytes] | None,
    ) -> None:
        self.source_scope = source_scope
        self.public_ref = public_ref
        self.media_type = media_type
        self.size_bytes = size_bytes
        self.sha256 = sha256
        self.expected_display_name = expected_display_name
        self.read_bytes = read_bytes


def _asset_kind(media_type: str) -> AssetKind:
    if media_type.startswith("image/"):
        return AssetKind.IMAGE
    if media_type.startswith("audio/"):
        return AssetKind.AUDIO
    if media_type.startswith("video/"):
        return AssetKind.VIDEO
    return AssetKind.FILE


def _is_model_safe_text(media_type: str) -> bool:
    return media_type in _MODEL_SAFE_TEXT_MEDIA_TYPES


def _provider_display_name(
    source: _InputSource,
    kind: AssetKind,
    identity: str,
) -> str:
    extension = {
        "image/png": ".png",
        "image/jpeg": ".jpg",
        "image/gif": ".gif",
        "image/webp": ".webp",
        "audio/wav": ".wav",
        "audio/mpeg": ".mp3",
        "audio/mp3": ".mp3",
        "video/mp4": ".mp4",
        "application/pdf": ".pdf",
        "text/plain": ".txt",
    }.get(source.media_type, ".bin")
    return f"{kind.value}-{identity[:16]}{extension}"
