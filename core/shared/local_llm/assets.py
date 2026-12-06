from __future__ import annotations

import hashlib
import json
import os
import threading
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError


SHA256_PATTERN = r"^[0-9a-f]{64}$"
_VERIFIED_CONTENT_LOCK = threading.RLock()
# Process-local optimization only. This records a completed content hash for
# unchanged file metadata; it is deliberately not described as a signature.
_VERIFIED_CONTENT_RECEIPTS: dict[
    tuple[str, str],
    tuple[int, int, int, int, int],
] = {}


class AssetFile(BaseModel):
    model_config = ConfigDict(extra="forbid")

    path: str = Field(min_length=1, max_length=256)
    size: int = Field(ge=1)
    sha256: str = Field(pattern=SHA256_PATTERN)


class DownloadableAsset(AssetFile):
    url: str = Field(min_length=1, max_length=4096)


class RuntimeArchive(BaseModel):
    model_config = ConfigDict(extra="forbid")

    name: str = Field(min_length=1, max_length=256)
    url: str = Field(min_length=1, max_length=4096)
    size: int = Field(ge=1)
    sha256: str = Field(pattern=SHA256_PATTERN)


class RuntimeAsset(BaseModel):
    model_config = ConfigDict(extra="forbid")

    runtime_id: Literal["llama_cpp_windows_x64_cpu"]
    version: str = Field(min_length=1, max_length=64)
    commit: str = Field(pattern=r"^[0-9a-f]{40}$")
    license: str = Field(min_length=1, max_length=64)
    license_path: str = Field(min_length=1, max_length=256)
    directory: str = Field(min_length=1, max_length=256)
    executable: str = Field(min_length=1, max_length=128)
    archive: RuntimeArchive
    files: list[AssetFile] = Field(min_length=1)


class LocalModelAsset(BaseModel):
    model_config = ConfigDict(extra="forbid")

    model_id: str = Field(pattern=r"^[a-z0-9_]+$", max_length=128)
    display_name: str = Field(min_length=1, max_length=128)
    upstream_model: str = Field(min_length=1, max_length=256)
    gguf_source: str = Field(min_length=1, max_length=256)
    revision: str = Field(pattern=r"^[0-9a-f]{40}$")
    license: str = Field(min_length=1, max_length=64)
    license_path: str = Field(min_length=1, max_length=256)
    quantization: Literal["Q8_0"]
    parameter_count: int = Field(ge=1)
    text_only: Literal[True]
    directory: str = Field(min_length=1, max_length=256)
    file: DownloadableAsset


class LocalLlmAssetsManifest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_version: Literal["1.0"]
    purpose: Literal[
        "local_resource_classification_trial",
        "managed_local_conversation_review",
    ]
    runtime: RuntimeAsset
    models: list[LocalModelAsset]
    notices: list[AssetFile] = Field(min_length=1)


class LocalLlmAssetError(RuntimeError):
    def __init__(self, code: str, detail: str) -> None:
        super().__init__(detail)
        self.code = code
        self.detail = detail


class LocalLlmAssetCatalog:
    """Read-only, pinned asset catalog for local LLM inference."""

    def __init__(
        self,
        deploy_root: str | Path,
        *,
        model_asset_root: str | Path | None = None,
    ) -> None:
        self.deploy_root = Path(deploy_root).resolve()
        self.model_asset_root = (
            Path(model_asset_root).resolve()
            if model_asset_root is not None
            else self.deploy_root
        )
        manifest_path = self.deploy_root / "local_llm_assets.json"
        try:
            with manifest_path.open("r", encoding="utf-8") as handle:
                payload = json.load(handle)
            self.manifest = LocalLlmAssetsManifest.model_validate(payload)
        except (OSError, ValueError, ValidationError) as error:
            raise LocalLlmAssetError(
                "llm.local.manifest_invalid",
                f"local LLM asset manifest is invalid: {error}",
            ) from error
        model_ids = [model.model_id for model in self.manifest.models]
        if len(model_ids) != len(set(model_ids)):
            raise LocalLlmAssetError(
                "llm.local.manifest_invalid",
                "local LLM model identifiers must be unique",
            )

    @classmethod
    def from_resource_root(
        cls,
        resource_root: str | Path,
        *,
        model_asset_root: str | Path | None = None,
    ) -> "LocalLlmAssetCatalog":
        resource_root = Path(resource_root)
        shared_root = resource_root / "core" / "shared" / "local_llm"
        shared_manifest = shared_root / "local_llm_assets.json"
        # Select by presence, not validity: invalid shared manifests must fail.
        deploy_root = (
            shared_root
            if shared_manifest.exists() or shared_manifest.is_symlink()
            else resource_root / "core" / "yichen_llm_workbench" / "local_deploy"
        )
        return cls(
            deploy_root,
            model_asset_root=model_asset_root,
        )

    @property
    def runtime_directory(self) -> Path:
        return self._resolve(self.manifest.runtime.directory)

    @property
    def runtime_executable(self) -> Path:
        return self._resolve_under(
            self.runtime_directory,
            self.manifest.runtime.executable,
        )

    def model(self, model_id: str) -> LocalModelAsset:
        for model in self.manifest.models:
            if model.model_id == model_id:
                return model
        raise LocalLlmAssetError(
            "llm.local.model_unknown",
            f"unknown local LLM model: {model_id}",
        )

    def model_path(self, model_id: str) -> Path:
        model = self.model(model_id)
        model_directory = self._resolve_under(
            self.model_asset_root,
            model.directory,
        )
        return self._resolve_under(model_directory, model.file.path)

    def route_definition_material(self, model_id: str) -> dict[str, object]:
        """Returns pinned, path-free material used by the route definition fence."""
        runtime = self.manifest.runtime
        model = self.model(model_id)
        return {
            "runtime": {
                "runtime_id": runtime.runtime_id,
                "version": runtime.version,
                "commit": runtime.commit,
                "archive_sha256": runtime.archive.sha256,
                "file_sha256": sorted(asset.sha256 for asset in runtime.files),
            },
            "model": {
                "upstream_model": model.upstream_model,
                "revision": model.revision,
                "quantization": model.quantization,
                "parameter_count": model.parameter_count,
                "file_size": model.file.size,
                "file_sha256": model.file.sha256,
            },
        }

    def verify_runtime(self, *, strict_hash: bool = False) -> dict[str, object]:
        runtime = self.manifest.runtime
        root = self.runtime_directory
        for asset in runtime.files:
            self._verify_file(
                self._resolve_under(root, asset.path),
                asset,
                missing_code="llm.local.runtime_missing",
                invalid_code="llm.local.runtime_integrity_failed",
                strict_hash=strict_hash,
            )
        if not self.runtime_executable.is_file():
            raise LocalLlmAssetError(
                "llm.local.runtime_missing",
                "local llama.cpp server executable is missing",
            )
        return {
            "runtime_id": runtime.runtime_id,
            "version": runtime.version,
            "files": len(runtime.files),
            "strict_hash": strict_hash,
        }

    def verify_model(
        self,
        model_id: str,
        *,
        strict_hash: bool = False,
    ) -> dict[str, object]:
        model = self.model(model_id)
        path = self.model_path(model_id)
        self._verify_file(
            path,
            model.file,
            missing_code="llm.local.model_missing",
            invalid_code="llm.local.model_integrity_failed",
            strict_hash=strict_hash,
        )
        try:
            with path.open("rb") as handle:
                signature = handle.read(4)
        except OSError as error:
            raise LocalLlmAssetError(
                "llm.local.model_integrity_failed",
                f"cannot read local model {model_id}",
            ) from error
        if signature != b"GGUF":
            raise LocalLlmAssetError(
                "llm.local.model_integrity_failed",
                f"local model {model_id} has an invalid GGUF header",
            )
        return {
            "model_id": model.model_id,
            "display_name": model.display_name,
            "size": model.file.size,
            "quantization": model.quantization,
            "strict_hash": strict_hash,
        }

    def verify_notices(self, *, strict_hash: bool = True) -> None:
        for asset in self.manifest.notices:
            self._verify_file(
                self._resolve(asset.path),
                asset,
                missing_code="llm.local.notice_missing",
                invalid_code="llm.local.notice_integrity_failed",
                strict_hash=strict_hash,
            )

    def verify_all(self, *, strict_hash: bool = False) -> dict[str, object]:
        runtime = self.verify_runtime(strict_hash=strict_hash)
        models = [
            self.verify_model(model.model_id, strict_hash=strict_hash)
            for model in self.manifest.models
        ]
        self.verify_notices(strict_hash=True)
        return {"runtime": runtime, "models": models}

    def _resolve(self, relative: str) -> Path:
        return self._resolve_under(self.deploy_root, relative)

    @staticmethod
    def _resolve_under(root: Path, relative: str) -> Path:
        candidate = (root / relative).resolve()
        try:
            candidate.relative_to(root)
        except ValueError as error:
            raise LocalLlmAssetError(
                "llm.local.manifest_invalid",
                "local LLM asset path escaped its deployment root",
            ) from error
        return candidate

    @staticmethod
    def _verify_file(
        path: Path,
        asset: AssetFile | DownloadableAsset,
        *,
        missing_code: str,
        invalid_code: str,
        strict_hash: bool,
    ) -> None:
        try:
            size = path.stat().st_size
        except OSError as error:
            raise LocalLlmAssetError(
                missing_code, f"missing asset: {asset.path}"
            ) from error
        if size != asset.size:
            raise LocalLlmAssetError(
                invalid_code,
                f"asset size mismatch: {asset.path}",
            )
        if strict_hash:
            _verify_content_with_cached_receipt(
                path,
                asset.sha256,
                asset_path=asset.path,
                invalid_code=invalid_code,
            )


def _stat_identity(value: os.stat_result) -> tuple[int, int, int, int, int]:
    return (
        int(value.st_dev),
        int(value.st_ino),
        int(value.st_size),
        int(value.st_mtime_ns),
        int(value.st_ctime_ns),
    )


def _verify_content_with_cached_receipt(
    path: Path,
    expected_sha256: str,
    *,
    asset_path: str,
    invalid_code: str,
) -> None:
    key = (str(path), expected_sha256)
    try:
        current_identity = _stat_identity(path.stat())
    except OSError as error:
        raise LocalLlmAssetError(
            invalid_code,
            f"cannot inspect asset before checksum verification: {asset_path}",
        ) from error
    with _VERIFIED_CONTENT_LOCK:
        if _VERIFIED_CONTENT_RECEIPTS.get(key) == current_identity:
            return
    actual_sha256, verified_identity = _sha256_stable(
        path,
        asset_path=asset_path,
        invalid_code=invalid_code,
    )
    if actual_sha256 != expected_sha256:
        with _VERIFIED_CONTENT_LOCK:
            _VERIFIED_CONTENT_RECEIPTS.pop(key, None)
        raise LocalLlmAssetError(
            invalid_code,
            f"asset checksum mismatch: {asset_path}",
        )
    with _VERIFIED_CONTENT_LOCK:
        _VERIFIED_CONTENT_RECEIPTS[key] = verified_identity


def _sha256_stable(
    path: Path,
    *,
    asset_path: str,
    invalid_code: str,
) -> tuple[str, tuple[int, int, int, int, int]]:
    digest = hashlib.sha256()
    try:
        with path.open("rb") as handle:
            before = _stat_identity(os.fstat(handle.fileno()))
            for chunk in iter(lambda: handle.read(8 * 1024 * 1024), b""):
                digest.update(chunk)
            after = _stat_identity(os.fstat(handle.fileno()))
        final = _stat_identity(path.stat())
    except OSError as error:
        raise LocalLlmAssetError(
            invalid_code,
            f"cannot hash local asset: {asset_path}",
        ) from error
    # Windows can expose a different ctime through an open handle than through
    # a path lookup. Device, file identity, size, and mtime must remain stable
    # throughout hashing; the final path ctime is still retained in the cache
    # receipt so later metadata changes invalidate it.
    if before[:4] != after[:4] or after[:4] != final[:4]:
        raise LocalLlmAssetError(
            invalid_code,
            f"local asset changed during checksum verification: {asset_path}",
        )
    return digest.hexdigest(), final
