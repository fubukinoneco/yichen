from __future__ import annotations

import json
import os
import shutil
import tempfile
import zipfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from ..contracts import (
    AbilityProtocol,
    ProtocolPackageDraft,
    ProtocolPackageFile,
    sequence_canonical_hash,
)
from ..errors import (
    HUB_SEQUENCE_PROTOCOL_PACKAGE_PROVIDER_INVALID,
    HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
    HubRuntimeError,
)


class ProtocolPackageBuilder:
    def build(self, protocol: AbilityProtocol) -> ProtocolPackageDraft:
        package_id = protocol.protocol_id
        files = [
            ProtocolPackageFile(
                path="PROTOCOL.md",
                content=_protocol_markdown(protocol),
            ),
            ProtocolPackageFile(
                path="REPAIR.md",
                content=protocol.repair_notes
                or "# Repair\n\nNo repair notes have been written yet.\n",
            ),
            ProtocolPackageFile(
                path="bindings.yaml",
                content=_yaml_document(
                    {
                        "bindings": [
                            binding.model_dump(mode="json")
                            for binding in protocol.bindings
                        ]
                    }
                ),
            ),
            ProtocolPackageFile(
                path="manifest.yaml",
                content=_yaml_document(
                    {
                        "protocol_id": protocol.protocol_id,
                        "protocol_name": protocol.protocol_name,
                        "version": protocol.version,
                        "description": protocol.description,
                        "disclosure": protocol.disclosure.value,
                        "allow_normal_users": protocol.allow_normal_users,
                        "entry_node": protocol.entry_node,
                        "allowed_node_types": [
                            item.value for item in protocol.allowed_node_types
                        ],
                        "tags": protocol.tags,
                    }
                ),
            ),
            ProtocolPackageFile(
                path="nodes.yaml",
                content=_yaml_document(
                    {
                        "nodes": [
                            node.model_dump(mode="json")
                            for node in protocol.nodes
                        ]
                    }
                ),
            ),
            ProtocolPackageFile(
                path="policies.md",
                content=_policies_markdown(protocol),
            ),
            # The executable contract is part of the canonical package hash;
            # it must not sit beside the hashed package as unpinned material.
            ProtocolPackageFile(
                path="protocol.json",
                content=_protocol_json(protocol),
            ),
        ]
        return ProtocolPackageDraft.create(
            package_id=package_id,
            protocol_id=protocol.protocol_id,
            files=files,
        )


class ProtocolPackageStore:
    def __init__(
        self,
        root: str | Path,
        *,
        builder: ProtocolPackageBuilder | None = None,
    ) -> None:
        self.root = Path(root)
        self.builder = builder or ProtocolPackageBuilder()

    def save_portable_candidate(self, protocol: AbilityProtocol, **materials: Any) -> Any:
        from .package_portable import save_portable
        return save_portable(self, protocol, **materials)

    def import_portable_zip(self, data: bytes) -> Any:
        from .package_portable import import_portable
        return import_portable(self, data)

    def export_candidate_zip(self, candidate_id: str, output_root: str | Path) -> Any:
        from .package_portable import export_candidate
        return export_candidate(self, candidate_id, Path(output_root))

    def inspect_portable_candidate(self, candidate_id: str) -> Any:
        from .package_portable import candidate_path, verify_directory
        path = candidate_path(self, candidate_id)
        protocol, package, _ = _load_candidate(path)
        return verify_directory(path, protocol, package.package_hash)

    def save_tool_candidate(self, definition: Any, **materials: Any) -> Any:
        from ..capabilities.tool_package_storage import save_tool_candidate
        return save_tool_candidate(self, definition, **materials)

    def inspect_tool_candidate(self, candidate_id: str) -> Any:
        from ..capabilities.tool_package_storage import inspect_tool_candidate
        return inspect_tool_candidate(self, candidate_id)

    def import_tool_package_zip(self, data: bytes) -> Any:
        from ..capabilities.tool_package_storage import import_tool_package_zip
        return import_tool_package_zip(self, data)

    def export_tool_candidate_zip(self, candidate_id: str, output_root: str | Path) -> Any:
        from ..capabilities.tool_package_storage import export_tool_candidate_zip
        return export_tool_candidate_zip(self, candidate_id, Path(output_root))

    def save(self, protocol: AbilityProtocol) -> ProtocolPackageDraft:
        package, _ = self.save_candidate(protocol)
        return package

    def save_candidate(
        self,
        protocol: AbilityProtocol,
    ) -> tuple[ProtocolPackageDraft, Path]:
        """Materialize an inert candidate; this never publishes execution trust."""
        package = self.builder.build(protocol)
        target = self.root / _package_directory_name(protocol.protocol_id)
        self.root.mkdir(parents=True, exist_ok=True)
        target = _next_available_path(target)
        temporary = Path(
            tempfile.mkdtemp(
                prefix=f".{target.name}.",
                dir=str(self.root),
            )
        )
        try:
            _write_package_directory(temporary, protocol=protocol, package=package)
            os.replace(temporary, target)
        except Exception as exc:
            if isinstance(exc, HubRuntimeError):
                raise
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
                "The protocol package could not be saved.",
            ) from exc
        finally:
            if temporary.exists():
                shutil.rmtree(temporary, ignore_errors=True)
        return package, target

    def publish_candidate(
        self,
        candidate_directory: str | Path,
        *,
        approval_ref: str,
        static_check_receipt: dict[str, Any],
        sandbox_check_receipt: dict[str, Any],
    ) -> Path:
        """Publish a checked candidate using an already-issued approval reference.

        This internal boundary verifies evidence; it does not create or pretend
        to validate a Module-4 approval.
        """
        candidate = Path(candidate_directory)
        if not candidate.is_absolute():
            candidate = self.root / candidate
        candidate = candidate.resolve()
        root = self.root.resolve()
        try:
            candidate.relative_to(root)
        except ValueError as exc:
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
                "The protocol candidate is outside the package store.",
            ) from exc
        if not approval_ref.strip():
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
                "A non-empty approval reference is required for publication.",
            )
        protocol, package, candidate_manifest = _load_candidate(candidate)
        if (candidate / "portable_manifest.json").exists():
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
                "Portable material import does not grant code publication trust; use the original execution owner.",
            )
        static_receipt = _validate_check_receipt(
            static_check_receipt,
            check_kind="static",
            package_hash=package.package_hash,
        )
        sandbox_receipt = _validate_check_receipt(
            sandbox_check_receipt,
            check_kind="sandbox",
            package_hash=package.package_hash,
        )
        body = {
            "approval_ref": approval_ref.strip(),
            "candidate_manifest_hash": candidate_manifest["candidate_manifest_hash"],
            "package_hash": package.package_hash,
            "package_id": package.package_id,
            "protocol_id": protocol.protocol_id,
            "publication_profile": "sequence_protocol_package_v1",
            "publication_state": "published",
            "publication_timestamp": datetime.now(timezone.utc).isoformat(),
            "published_manifest_version": 1,
            "sandbox_check_receipt": sandbox_receipt,
            "static_check_receipt": static_receipt,
        }
        manifest = {
            **body,
            "published_manifest_hash": sequence_canonical_hash(body),
        }
        target = candidate / "published_manifest.json"
        if target.exists():
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
                "The protocol candidate has already been published.",
            )
        temporary = candidate / ".published_manifest.json.tmp"
        try:
            temporary.write_text(
                json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
                encoding="utf-8",
                newline="\n",
            )
            os.replace(temporary, target)
        except Exception as exc:
            temporary.unlink(missing_ok=True)
            if isinstance(exc, HubRuntimeError):
                raise
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
                "The checked protocol candidate could not be published.",
            ) from exc
        return target

    def export_zip(
        self,
        protocol: AbilityProtocol,
        target_directory: str | Path | None = None,
    ) -> Path:
        package = self.builder.build(protocol)
        output_root = Path(target_directory) if target_directory is not None else self.root
        output_root.mkdir(parents=True, exist_ok=True)
        target = _next_available_path(
            output_root / f"{_package_directory_name(protocol.protocol_id)}.zip"
        )
        temporary = Path(
            tempfile.mkdtemp(
                prefix=f".{target.stem}.zip.",
                dir=str(output_root),
            )
        )
        try:
            material_root = temporary / "material"
            _write_package_directory(material_root, protocol=protocol, package=package)
            temporary_zip = temporary / "package.zip"
            with zipfile.ZipFile(
                temporary_zip,
                mode="w",
                compression=zipfile.ZIP_DEFLATED,
            ) as archive:
                for path in sorted(
                    item for item in material_root.rglob("*") if item.is_file()
                ):
                    archive.write(path, path.relative_to(material_root).as_posix())
            os.replace(temporary_zip, target)
        except Exception as exc:
            if isinstance(exc, HubRuntimeError):
                raise
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
                "The protocol package ZIP could not be exported.",
            ) from exc
        finally:
            if temporary.exists():
                shutil.rmtree(temporary, ignore_errors=True)
        return target

    def delete(self, protocol_id: str) -> None:
        target = self.root / _package_directory_name(protocol_id)
        if target.exists():
            shutil.rmtree(target)


class FileAbilityProtocolProvider:
    def __init__(
        self,
        root: str | Path,
        *,
        provider_id: str = "file_packages",
        require_published_manifest: bool = True,
    ) -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.root = Path(root)
        self.provider_id = provider_id
        self.require_published_manifest = require_published_manifest

    def load(self) -> tuple[AbilityProtocol, ...]:
        if not self.root.exists():
            return ()
        protocols: list[AbilityProtocol] = []
        try:
            for directory in sorted(
                item for item in self.root.iterdir() if item.is_dir()
            ):
                protocol_path = directory / "protocol.json"
                if not protocol_path.exists():
                    continue
                publication_path = directory / "published_manifest.json"
                if self.require_published_manifest and not publication_path.is_file():
                    # Candidates and legacy packages are intentionally inert.
                    continue
                payload = json.loads(
                    protocol_path.read_text(encoding="utf-8")
                )
                protocol = AbilityProtocol.model_validate(payload)
                if publication_path.is_file():
                    _validate_published_package(directory, protocol)
                protocols.append(protocol)
        except Exception as exc:
            raise HubRuntimeError(
                HUB_SEQUENCE_PROTOCOL_PACKAGE_PROVIDER_INVALID,
                "The protocol package provider could not load packages.",
            ) from exc
        return tuple(sorted(protocols, key=lambda item: item.protocol_id))


def _package_directory_name(protocol_id: str) -> str:
    return protocol_id.replace(".", "__")


def _next_available_path(path: Path) -> Path:
    if not path.exists():
        return path
    suffix = path.suffix
    stem = path.stem if suffix else path.name
    for index in range(1, 10_000):
        candidate = path.with_name(f"{stem}({index}){suffix}")
        if not candidate.exists():
            return candidate
    raise HubRuntimeError(
        HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
        "A unique protocol package path could not be selected.",
    )


def _write_package_directory(
    root: Path,
    *,
    protocol: AbilityProtocol,
    package: ProtocolPackageDraft,
) -> None:
    root.mkdir(parents=True, exist_ok=True)
    for item in package.files:
        path = root / item.path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(item.content, encoding="utf-8", newline="\n")
    (root / "protocol.json").write_text(
        _protocol_json(protocol),
        encoding="utf-8",
        newline="\n",
    )
    (root / "package.json").write_text(
        json.dumps(
            package.model_dump(mode="json"),
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
        newline="\n",
    )
    candidate_body = {
        "candidate_manifest_version": 1,
        "package_hash": package.package_hash,
        "package_id": package.package_id,
        "protocol_id": protocol.protocol_id,
        "publication_state": "candidate",
    }
    (root / "candidate_manifest.json").write_text(
        json.dumps(
            {
                **candidate_body,
                "candidate_manifest_hash": sequence_canonical_hash(candidate_body),
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
        newline="\n",
    )

def _protocol_json(protocol: AbilityProtocol) -> str:
    return (
        json.dumps(
            protocol.model_dump(mode="json"),
            ensure_ascii=False,
            indent=2,
        )
        + "\n"
    )


def _load_candidate(
    directory: Path,
) -> tuple[AbilityProtocol, ProtocolPackageDraft, dict[str, Any]]:
    try:
        protocol = AbilityProtocol.model_validate_json(
            (directory / "protocol.json").read_text(encoding="utf-8")
        )
        package = ProtocolPackageDraft.model_validate_json(
            (directory / "package.json").read_text(encoding="utf-8")
        )
        candidate = json.loads(
            (directory / "candidate_manifest.json").read_text(encoding="utf-8")
        )
        if not isinstance(candidate, dict):
            raise ValueError("candidate manifest is not an object")
        declared_hash = candidate.get("candidate_manifest_hash")
        body = {
            key: value
            for key, value in candidate.items()
            if key != "candidate_manifest_hash"
        }
        if declared_hash != sequence_canonical_hash(body):
            raise ValueError("candidate manifest hash mismatch")
        if (
            body.get("candidate_manifest_version") != 1
            or body.get("publication_state") != "candidate"
            or body.get("protocol_id") != protocol.protocol_id
            or body.get("package_id") != package.package_id
            or body.get("package_hash") != package.package_hash
            or package.protocol_id != protocol.protocol_id
        ):
            raise ValueError("candidate identity mismatch")
        for item in package.files:
            if (directory / item.path).read_text(encoding="utf-8") != item.content:
                raise ValueError("candidate material does not match package hash")
        if (directory / "portable_manifest.json").exists():
            from .package_portable import verify_directory
            verify_directory(directory, protocol, package.package_hash)
        return protocol, package, candidate
    except Exception as exc:
        if isinstance(exc, HubRuntimeError):
            raise
        raise HubRuntimeError(
            HUB_SEQUENCE_PROTOCOL_PACKAGE_PROVIDER_INVALID,
            "The protocol package candidate is invalid.",
        ) from exc


def _validate_check_receipt(
    receipt: dict[str, Any],
    *,
    check_kind: str,
    package_hash: str,
) -> dict[str, Any]:
    if not isinstance(receipt, dict):
        raise HubRuntimeError(
            HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
            "Protocol publication check receipts must be JSON objects.",
        )
    try:
        normalized = json.loads(json.dumps(receipt, ensure_ascii=False))
    except (TypeError, ValueError) as exc:
        raise HubRuntimeError(
            HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
            "Protocol publication check receipts must be JSON serializable.",
        ) from exc
    if (
        normalized.get("check_kind") != check_kind
        or normalized.get("status") != "passed"
        or normalized.get("subject_package_hash") != package_hash
        or not isinstance(normalized.get("receipt_id"), str)
        or not normalized["receipt_id"].strip()
    ):
        raise HubRuntimeError(
            HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED,
            f"The {check_kind} publication check receipt is invalid.",
        )
    return normalized


def _validate_published_package(
    directory: Path,
    protocol: AbilityProtocol,
) -> None:
    loaded_protocol, package, candidate = _load_candidate(directory)
    if loaded_protocol != protocol:
        raise ValueError("published protocol does not match candidate")
    publication = json.loads(
        (directory / "published_manifest.json").read_text(encoding="utf-8")
    )
    if not isinstance(publication, dict):
        raise ValueError("published manifest is not an object")
    declared_hash = publication.get("published_manifest_hash")
    body = {
        key: value
        for key, value in publication.items()
        if key != "published_manifest_hash"
    }
    if declared_hash != sequence_canonical_hash(body):
        raise ValueError("published manifest hash mismatch")
    if (
        body.get("published_manifest_version") != 1
        or body.get("publication_profile") != "sequence_protocol_package_v1"
        or body.get("publication_state") != "published"
        or not isinstance(body.get("approval_ref"), str)
        or not body["approval_ref"].strip()
        or body.get("candidate_manifest_hash")
        != candidate["candidate_manifest_hash"]
        or body.get("protocol_id") != protocol.protocol_id
        or body.get("package_id") != package.package_id
        or body.get("package_hash") != package.package_hash
    ):
        raise ValueError("published manifest identity mismatch")
    _validate_check_receipt(
        body.get("static_check_receipt"),
        check_kind="static",
        package_hash=package.package_hash,
    )
    _validate_check_receipt(
        body.get("sandbox_check_receipt"),
        check_kind="sandbox",
        package_hash=package.package_hash,
    )


def _protocol_markdown(protocol: AbilityProtocol) -> str:
    return (
        f"# {protocol.protocol_name}\n\n"
        f"- Protocol ID: `{protocol.protocol_id}`\n"
        f"- Version: `{protocol.version}`\n"
        f"- Disclosure: `{protocol.disclosure.value}`\n"
        f"- Entry node: `{protocol.entry_node}`\n\n"
        "## Description\n\n"
        f"{protocol.description}\n\n"
        "## When To Use\n\n"
        f"{protocol.when_to_use or 'Not specified.'}\n\n"
        "## When Not To Use\n\n"
        f"{protocol.when_not_to_use or 'Not specified.'}\n\n"
        "## Output Contract\n\n"
        f"{protocol.output_contract or 'Not specified.'}\n"
    )


def _policies_markdown(protocol: AbilityProtocol) -> str:
    permission_note = protocol.metadata.get("permission_scope")
    return (
        "# Policies\n\n"
        "## Permission\n\n"
        f"{permission_note or 'No explicit permission policy yet.'}\n\n"
        "## Failure\n\n"
        "Use ProtocolRuntimeGuard and protocol repair notes when runtime "
        "support is enabled.\n"
    )


def _yaml_document(value: dict[str, Any]) -> str:
    return _yaml_value(value, 0).rstrip() + "\n"


def _yaml_value(value: Any, indent: int) -> str:
    prefix = " " * indent
    if isinstance(value, dict):
        lines: list[str] = []
        for key in sorted(value):
            item = value[key]
            if isinstance(item, (dict, list)):
                lines.append(f"{prefix}{key}:")
                lines.append(_yaml_value(item, indent + 2).rstrip())
            else:
                lines.append(f"{prefix}{key}: {_yaml_scalar(item)}")
        return "\n".join(lines) + "\n"
    if isinstance(value, list):
        if not value:
            return f"{prefix}[]\n"
        lines = []
        for item in value:
            if isinstance(item, dict):
                lines.append(f"{prefix}-")
                lines.append(_yaml_value(item, indent + 2).rstrip())
            elif isinstance(item, list):
                lines.append(f"{prefix}-")
                lines.append(_yaml_value(item, indent + 2).rstrip())
            else:
                lines.append(f"{prefix}- {_yaml_scalar(item)}")
        return "\n".join(lines) + "\n"
    return f"{prefix}{_yaml_scalar(value)}\n"


def _yaml_scalar(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return str(value)
    text = str(value)
    escaped = text.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'
