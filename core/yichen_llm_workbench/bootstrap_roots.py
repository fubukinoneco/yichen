from __future__ import annotations

import os
from dataclasses import dataclass, field
from pathlib import Path
from uuid import uuid4

from .config_store import WorkbenchConfigStore


class WorkbenchBootstrapError(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _is_link_like(path: Path) -> bool:
    is_junction = getattr(path, "is_junction", None)
    return path.is_symlink() or bool(is_junction and is_junction())


def _strip_extended_prefix(path: Path) -> Path:
    text = str(path)
    if text.startswith("\\\\?\\") or text.startswith("\\\\.\\"):
        return Path(text[4:])
    return path


def _absolute_path(value: str, code: str) -> Path:
    path = Path(value)
    if not path.is_absolute():
        raise WorkbenchBootstrapError(code)
    try:
        return path.resolve(strict=False)
    except OSError as error:
        raise WorkbenchBootstrapError(code) from error


def _contains(parent: Path, child: Path) -> bool:
    try:
        child.relative_to(parent)
    except ValueError:
        return False
    return True


def _managed_directory(value: str, code: str, *, strip_prefix: bool = False) -> Path:
    candidate = Path(value)
    if not candidate.is_absolute() or _is_link_like(candidate):
        raise WorkbenchBootstrapError(code)
    try:
        resolved = candidate.resolve(strict=True)
        if strip_prefix:
            resolved = _strip_extended_prefix(resolved)
    except OSError as error:
        raise WorkbenchBootstrapError(code) from error
    if not resolved.is_dir() or _is_link_like(resolved):
        raise WorkbenchBootstrapError(code)
    return resolved


@dataclass(frozen=True, slots=True)
class WorkbenchRoots:
    data_root: Path
    resource_root: Path
    ocr_runtime_root: Path | None = None
    model_asset_root: Path | None = None
    runtime_instance_ref: str | None = None
    channel_config_root: Path | None = None
    search_channel_config: Path | None = None
    channel_permit_root: Path | None = None
    _channel_cache: object | None = field(default=None, repr=False, compare=False)

    @classmethod
    def resolve(
        cls,
        data_root: str,
        resource_root: str,
        ocr_runtime_root: str | None = None,
        model_asset_root: str | None = None,
        *,
        channel_config_root: str | None = None,
        search_channel_config: str | None = None,
        channel_permit_root: str | None = None,
    ) -> "WorkbenchRoots":
        data = _absolute_path(data_root, "workbench.data_root_invalid")
        resources = _absolute_path(resource_root, "workbench.resource_root_invalid")
        if _contains(data, resources) or _contains(resources, data):
            raise WorkbenchBootstrapError("workbench.root_overlap")
        model_assets = (
            _managed_directory(
                model_asset_root,
                "workbench.model_asset_root_invalid",
            )
            if model_asset_root is not None
            else None
        )
        ocr_runtime = (
            _managed_directory(
                ocr_runtime_root,
                "workbench.ocr_runtime_root_invalid",
                strip_prefix=True,
            )
            if ocr_runtime_root is not None
            else None
        )
        if model_assets is not None and (
            _contains(data, model_assets) or _contains(model_assets, data)
        ):
            raise WorkbenchBootstrapError("workbench.model_asset_root_invalid")
        if ocr_runtime is not None and (
            _contains(data, ocr_runtime)
            or _contains(ocr_runtime, data)
            or (
                model_assets is not None
                and (
                    _contains(ocr_runtime, model_assets)
                    or _contains(model_assets, ocr_runtime)
                )
            )
        ):
            raise WorkbenchBootstrapError("workbench.ocr_runtime_root_invalid")
        channel_config = (
            _owned_config_path(channel_config_root, resources, "workbench.channel_config_root_invalid")
            if channel_config_root is not None else None
        )
        search_config = (
            _owned_config_path(search_channel_config, resources, "workbench.search_channel_config_invalid")
            if search_channel_config is not None else None
        )
        if (channel_config is None) != (search_config is None):
            raise WorkbenchBootstrapError("workbench.shared_channel_config_incomplete")
        if channel_config is not None and any(
            _contains(data, path) or _contains(path, data) for path in (channel_config, search_config.parent)
        ):
            raise WorkbenchBootstrapError("workbench.shared_channel_config_overlap")
        permit_root = (
            _owned_config_path(channel_permit_root, resources, "workbench.channel_permit_root_invalid")
            if channel_permit_root is not None else None
        )
        if channel_config is not None and permit_root is None:
            raise WorkbenchBootstrapError("workbench.channel_permit_root_required")
        if permit_root is not None and (
            channel_config is None or any(_contains(root, permit_root) or _contains(permit_root, root)
                for root in (data, channel_config, search_config.parent))
        ):
            raise WorkbenchBootstrapError("workbench.channel_permit_root_invalid")
        return cls(
            data_root=data,
            resource_root=resources,
            ocr_runtime_root=ocr_runtime,
            model_asset_root=model_assets,
            channel_config_root=channel_config,
            search_channel_config=search_config,
            channel_permit_root=permit_root,
        )


def _owned_config_path(value: str, resources: Path, code: str) -> Path:
    candidate = Path(value)
    resolved = _absolute_path(value, code)
    if resolved != candidate or _contains(resources, resolved) or _contains(resolved, resources):
        raise WorkbenchBootstrapError(code)
    return resolved


def verify_workbench_roots(roots: WorkbenchRoots) -> None:
    verify_data_root(roots.data_root)
    verify_packaged_configuration(roots.resource_root)


def verify_data_root(data_root: Path) -> None:
    try:
        data_root.mkdir(parents=True, exist_ok=True)
        if not data_root.is_dir():
            raise OSError("not a directory")
        probe = data_root / f".write-probe-{uuid4().hex}"
        with probe.open("x", encoding="utf-8") as handle:
            handle.write("ready")
            handle.flush()
            os.fsync(handle.fileno())
        probe.unlink()
    except OSError as error:
        raise WorkbenchBootstrapError("workbench.data_root_unavailable") from error


def verify_packaged_configuration(resource_root: Path) -> None:
    config = resource_root / "core" / "yichen_llm_workbench" / "config"
    try:
        store = WorkbenchConfigStore(config, config)
        store.load_runtime()
        store.load_settings()
    except Exception as error:
        raise WorkbenchBootstrapError("workbench.resources_invalid") from error


__all__ = [
    "WorkbenchBootstrapError",
    "WorkbenchRoots",
    "verify_data_root",
    "verify_packaged_configuration",
    "verify_workbench_roots",
]
