from __future__ import annotations

import base64
import binascii
import hashlib
import os
import stat
import tempfile
import time
import uuid
from dataclasses import dataclass
from pathlib import Path
from collections.abc import Iterable
from typing import TYPE_CHECKING

from .contracts import (
    MAX_TOTAL_OUTPUT_ARTIFACT_BYTES,
    MAX_OUTPUT_ARTIFACTS,
    RESOLVED_ARTIFACTS_KEY,
    RESOLVED_ASSET_BINDINGS_KEY,
    AssetKind,
    ResolvedAssetBinding,
    ResolvedOutputArtifact,
)


_MIME_SNIFF_BYTES = 4_096

if TYPE_CHECKING:
    from .contracts import JobRequest


class AssetResolutionError(RuntimeError):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.message = message


@dataclass(frozen=True, slots=True)
class ResolvedAsset:
    asset_id: str
    handle_id: str
    kind: AssetKind
    mime_type: str
    display_name: str
    size_bytes: int
    sha256: str
    path: Path


class WorkbenchAssetManager:
    """Validates host-frozen inputs and owns private provider output staging."""

    def __init__(self, root: Path) -> None:
        self.root = root.resolve()
        self.input_root = self.root / "inputs"
        self.output_root = self.root / "outputs"
        self.input_root.mkdir(parents=True, exist_ok=True)
        self.output_root.mkdir(parents=True, exist_ok=True)
        self.cleanup_expired_outputs()

    def cleanup_expired_outputs(self, *, ttl_seconds: int = 86_400) -> None:
        cutoff = time.time() - ttl_seconds
        for candidate in self.output_root.iterdir():
            try:
                metadata = candidate.lstat()
                if (
                    (stat.S_ISREG(metadata.st_mode) or stat.S_ISLNK(metadata.st_mode))
                    and metadata.st_mtime < cutoff
                ):
                    candidate.unlink()
            except FileNotFoundError:
                continue

    def resolve_request_assets(self, request: JobRequest) -> dict[str, ResolvedAsset]:
        public_bindings = request.input.get("asset_bindings", [])
        raw_entries = request.input.get(RESOLVED_ASSET_BINDINGS_KEY)
        if not public_bindings:
            if raw_entries not in (None, []):
                raise AssetResolutionError(
                    "llm.asset_manifest_invalid",
                    "resolved assets require public asset bindings",
                )
            return {}
        if not isinstance(raw_entries, list):
            raise AssetResolutionError(
                "llm.asset_manifest_missing",
                "host-resolved asset manifest is required",
            )
        resolved: dict[str, ResolvedAsset] = {}
        for raw_entry in raw_entries:
            entry = ResolvedAssetBinding.model_validate(raw_entry)
            path = self._verified_input_path(entry)
            resolved[entry.asset_id] = ResolvedAsset(
                asset_id=entry.asset_id,
                handle_id=entry.handle_id,
                kind=entry.kind,
                mime_type=entry.mime_type,
                display_name=entry.display_name,
                size_bytes=entry.size_bytes,
                sha256=entry.sha256,
                path=path,
            )
        return resolved

    def data_uri(self, asset: ResolvedAsset, *, maximum_bytes: int) -> str:
        if asset.size_bytes > maximum_bytes:
            raise AssetResolutionError(
                "llm.asset_inline_too_large",
                "provider adapter cannot inline this asset size",
            )
        data = asset.path.read_bytes()
        if len(data) != asset.size_bytes or hashlib.sha256(data).hexdigest() != asset.sha256:
            raise AssetResolutionError(
                "llm.asset_changed",
                "input asset changed after host resolution",
            )
        encoded = base64.b64encode(data).decode("ascii")
        return f"data:{asset.mime_type};base64,{encoded}"

    def materialize_base64(
        self,
        *,
        asset_id: str,
        kind: AssetKind,
        mime_type: str,
        display_name: str,
        encoded: str,
        maximum_bytes: int | None = None,
    ) -> dict[str, object]:
        limit = self._output_byte_limit(kind, maximum_bytes)
        maximum_encoded_bytes = 4 * ((limit + 2) // 3)
        if not encoded or len(encoded) > maximum_encoded_bytes:
            raise AssetResolutionError(
                "llm.provider_artifact_too_large",
                "provider artifact exceeds the Workbench byte limit",
            )
        try:
            data = base64.b64decode(encoded, validate=True)
        except (ValueError, binascii.Error) as error:
            raise AssetResolutionError(
                "llm.provider_artifact_invalid",
                "provider artifact is not valid base64",
            ) from error
        return self.materialize_bytes(
            asset_id=asset_id,
            kind=kind,
            mime_type=mime_type,
            display_name=display_name,
            data=data,
            maximum_bytes=limit,
        )

    def materialize_bytes(
        self,
        *,
        asset_id: str,
        kind: AssetKind,
        mime_type: str,
        display_name: str,
        data: bytes,
        maximum_bytes: int | None = None,
    ) -> dict[str, object]:
        return self.materialize_chunks(
            asset_id=asset_id,
            kind=kind,
            mime_type=mime_type,
            display_name=display_name,
            chunks=(data,),
            maximum_bytes=maximum_bytes,
        )

    def materialize_chunks(
        self,
        *,
        asset_id: str,
        kind: AssetKind,
        mime_type: str,
        display_name: str,
        chunks: Iterable[bytes],
        maximum_bytes: int | None = None,
    ) -> dict[str, object]:
        self.cleanup_expired_outputs()
        limit = self._output_byte_limit(kind, maximum_bytes)
        suffix = _safe_suffix(display_name, mime_type)
        target = self.output_root / f"{uuid.uuid4().hex}{suffix}"
        file_descriptor, temporary_name = tempfile.mkstemp(
            prefix="artifact-",
            suffix=".partial",
            dir=self.output_root,
        )
        try:
            digest = hashlib.sha256()
            prefix = bytearray()
            size_bytes = 0
            with os.fdopen(file_descriptor, "wb") as stream:
                for chunk in chunks:
                    if not isinstance(chunk, bytes):
                        raise AssetResolutionError(
                            "llm.provider_artifact_invalid",
                            "provider artifact stream contains invalid bytes",
                        )
                    if not chunk:
                        continue
                    size_bytes += len(chunk)
                    if size_bytes > limit:
                        raise AssetResolutionError(
                            "llm.provider_artifact_too_large",
                            "provider artifact exceeds the Workbench byte limit",
                        )
                    if len(prefix) < _MIME_SNIFF_BYTES:
                        prefix.extend(chunk[: _MIME_SNIFF_BYTES - len(prefix)])
                    digest.update(chunk)
                    stream.write(chunk)
                if size_bytes == 0:
                    raise AssetResolutionError(
                        "llm.provider_artifact_too_large",
                        "provider artifact exceeds the Workbench byte limit",
                    )
                stream.flush()
                os.fsync(stream.fileno())
            sniffed = _sniff_mime(bytes(prefix))
            if (sniffed is not None and sniffed != mime_type) or (
                kind is not AssetKind.FILE and sniffed is None
            ):
                raise AssetResolutionError(
                    "llm.provider_artifact_mime_mismatch",
                    "provider artifact bytes do not match the declared MIME type",
                )
            descriptor = ResolvedOutputArtifact(
                asset_id=asset_id,
                kind=kind,
                mime_type=mime_type,
                display_name=display_name,
                size_bytes=size_bytes,
                sha256=digest.hexdigest(),
                sandbox_path=str(target),
            )
            os.replace(temporary_name, target)
        except Exception:
            try:
                os.unlink(temporary_name)
            except FileNotFoundError:
                pass
            raise
        return descriptor.model_dump(mode="json")

    def discard_outputs(self, artifacts: Iterable[dict[str, object]]) -> None:
        """Best-effort rollback for files staged by one failed provider response."""

        try:
            output_root = self.output_root.resolve(strict=True)
        except OSError:
            return
        for artifact in artifacts:
            raw_path = artifact.get("sandbox_path")
            if not isinstance(raw_path, str):
                continue
            candidate = Path(raw_path)
            try:
                candidate.relative_to(self.output_root)
                if candidate.is_symlink():
                    candidate.unlink()
                    continue
                resolved = candidate.resolve(strict=True)
                if resolved.is_relative_to(output_root) and resolved.is_file():
                    resolved.unlink()
            except (FileNotFoundError, OSError, ValueError):
                continue

    def private_output(
        self,
        *,
        data: dict[str, object],
        artifacts: list[dict[str, object]],
        usage: dict[str, object] | None,
    ) -> dict[str, object]:
        if len(artifacts) > MAX_OUTPUT_ARTIFACTS:
            raise AssetResolutionError(
                "llm.provider_artifact_limit",
                "provider returned too many output artifacts",
            )
        total_bytes = sum(int(item["size_bytes"]) for item in artifacts)
        if total_bytes > MAX_TOTAL_OUTPUT_ARTIFACT_BYTES:
            raise AssetResolutionError(
                "llm.provider_artifact_too_large",
                "provider artifacts exceed the total Workbench byte limit",
            )
        return {
            "data": data,
            "artifacts": [],
            RESOLVED_ARTIFACTS_KEY: artifacts,
            "usage": usage,
        }

    @staticmethod
    def _output_byte_limit(kind: AssetKind, maximum_bytes: int | None) -> int:
        if maximum_bytes is not None and (
            isinstance(maximum_bytes, bool) or maximum_bytes <= 0
        ):
            raise AssetResolutionError(
                "llm.provider_artifact_too_large",
                "provider artifact exceeds the Workbench byte limit",
            )
        return min(
            kind.maximum_bytes,
            MAX_TOTAL_OUTPUT_ARTIFACT_BYTES,
            maximum_bytes
            if maximum_bytes is not None
            else MAX_TOTAL_OUTPUT_ARTIFACT_BYTES,
        )

    def _verified_input_path(self, entry: ResolvedAssetBinding) -> Path:
        unresolved = Path(entry.sandbox_path)
        if not unresolved.is_absolute():
            raise AssetResolutionError(
                "llm.asset_path_invalid",
                "resolved input asset path must be absolute",
            )
        try:
            input_root = self.input_root.resolve(strict=True)
            unresolved.relative_to(input_root)
            cursor = input_root
            for segment in unresolved.relative_to(input_root).parts:
                cursor = cursor / segment
                if cursor.is_symlink():
                    raise AssetResolutionError(
                        "llm.asset_path_invalid",
                        "resolved input assets cannot traverse symbolic links",
                    )
            path = unresolved.resolve(strict=True)
        except AssetResolutionError:
            raise
        except ValueError as error:
            raise AssetResolutionError(
                "llm.asset_path_invalid",
                "resolved input asset escapes the Workbench input root",
            ) from error
        except OSError as error:
            raise AssetResolutionError(
                "llm.asset_missing",
                "resolved input asset does not exist",
            ) from error
        if not path.is_relative_to(input_root):
            raise AssetResolutionError(
                "llm.asset_path_invalid",
                "resolved input asset escapes the Workbench input root",
            )
        before = path.stat()
        if not stat.S_ISREG(before.st_mode) or before.st_size != entry.size_bytes:
            raise AssetResolutionError(
                "llm.asset_metadata_mismatch",
                "resolved input asset size differs from the host handle",
            )
        digest = hashlib.sha256()
        prefix = bytearray()
        with path.open("rb") as stream:
            while chunk := stream.read(1_048_576):
                if len(prefix) < _MIME_SNIFF_BYTES:
                    prefix.extend(chunk[: _MIME_SNIFF_BYTES - len(prefix)])
                digest.update(chunk)
        after = path.stat()
        if (
            digest.hexdigest() != entry.sha256
            or before.st_size != after.st_size
            or before.st_mtime_ns != after.st_mtime_ns
            or before.st_ino != after.st_ino
        ):
            raise AssetResolutionError(
                "llm.asset_metadata_mismatch",
                "resolved input asset digest changed after host signing",
            )
        sniffed = _sniff_mime(bytes(prefix))
        if (sniffed is not None and sniffed != entry.mime_type) or (
            entry.kind is not AssetKind.FILE and sniffed is None
        ):
            raise AssetResolutionError(
                "llm.asset_mime_mismatch",
                "resolved input bytes do not match the declared MIME type",
            )
        return path


def _sniff_mime(prefix: bytes) -> str | None:
    if prefix.startswith(b"\x89PNG\r\n\x1a\n"):
        return "image/png"
    if prefix.startswith(b"\xff\xd8\xff"):
        return "image/jpeg"
    if prefix.startswith(b"BM"):
        return "image/bmp"
    if prefix.startswith((b"II*\x00", b"MM\x00*")):
        return "image/tiff"
    if prefix.startswith((b"GIF87a", b"GIF89a")):
        return "image/gif"
    if prefix.startswith(b"RIFF") and prefix[8:12] == b"WEBP":
        return "image/webp"
    if prefix.startswith(b"%PDF-"):
        return "application/pdf"
    if prefix.startswith(b"RIFF") and prefix[8:12] == b"WAVE":
        return "audio/wav"
    if prefix.startswith(b"fLaC"):
        return "audio/flac"
    if prefix.startswith(b"OggS"):
        return "audio/ogg"
    if len(prefix) >= 2 and prefix[0] == 0xFF and prefix[1] & 0xF6 == 0xF0:
        return "audio/aac"
    if prefix.startswith(b"ID3") or (
        len(prefix) >= 2 and prefix[0] == 0xFF and prefix[1] & 0xE0 == 0xE0
    ):
        return "audio/mpeg"
    if len(prefix) >= 12 and prefix[4:8] == b"ftyp":
        brand = prefix[8:12]
        if brand in {b"M4A ", b"M4B ", b"M4P "}:
            return "audio/mp4"
        if brand == b"qt  ":
            return "video/quicktime"
        if brand in {b"avif", b"avis"}:
            return "image/avif"
        if brand in {b"heic", b"heix", b"hevc", b"hevx", b"mif1", b"msf1"}:
            return "image/heic"
        return "video/mp4"
    if prefix.startswith(b"\x1aE\xdf\xa3"):
        doc_type = _ebml_doc_type(prefix)
        if doc_type == b"webm":
            return "video/webm"
        if doc_type == b"matroska":
            return "video/x-matroska"
        return None
    if prefix.startswith(b"FLV"):
        return "video/x-flv"
    if prefix.startswith(b"\x00\x00\x01\xba"):
        return "video/mpeg"
    if prefix.startswith(b"RIFF") and prefix[8:12] == b"AVI ":
        return "video/x-msvideo"
    stripped = prefix.lstrip()
    if stripped.startswith(b"<svg") or (
        stripped.startswith(b"<?xml") and b"<svg" in stripped
    ):
        return "image/svg+xml"
    return None


def _ebml_doc_type(prefix: bytes) -> bytes | None:
    marker = b"\x42\x82"
    marker_index = prefix.find(marker, 4)
    if marker_index < 0:
        return None
    size_index = marker_index + len(marker)
    if size_index >= len(prefix):
        return None

    first = prefix[size_index]
    marker_mask = 0x80
    width = 1
    while width <= 8 and first & marker_mask == 0:
        marker_mask >>= 1
        width += 1
    if marker_mask == 0 or size_index + width > len(prefix):
        return None

    length = first & (marker_mask - 1)
    for byte in prefix[size_index + 1 : size_index + width]:
        length = (length << 8) | byte
    if length == 0 or length == (1 << (7 * width)) - 1:
        return None
    value_start = size_index + width
    value_end = value_start + length
    if value_end > len(prefix):
        return None
    return prefix[value_start:value_end].lower()


def _safe_suffix(display_name: str, mime_type: str) -> str:
    suffix = Path(display_name).suffix.lower()
    if suffix and len(suffix) <= 12 and suffix[1:].isalnum():
        return suffix
    return {
        "image/png": ".png",
        "image/jpeg": ".jpg",
        "image/webp": ".webp",
        "video/mp4": ".mp4",
        "video/webm": ".webm",
        "video/x-matroska": ".mkv",
        "audio/mpeg": ".mp3",
        "audio/wav": ".wav",
    }.get(mime_type, ".bin")
