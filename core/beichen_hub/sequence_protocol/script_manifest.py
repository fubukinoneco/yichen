from __future__ import annotations

import hashlib
import importlib
import json
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType
from typing import Any

from ..contracts import (
    AbilityProtocol,
    ProtocolNode,
    ProtocolNodeType,
    sequence_canonical_hash,
)


_BUNDLED_PACKAGE_PREFIX = "core.beichen_hub.sequence_protocol"
_BUNDLED_MANIFEST_NAME = "bundled_script_manifest.json"
_PUBLISHED_MANIFEST_VERSION = 1


@dataclass(frozen=True, slots=True)
class TrustedScriptHandler:
    protocol_id: str
    node_id: str
    module_name: str
    source_path: Path
    source_sha256: str
    interface_ref_id: str | None = None
    entrypoint: str = "run"
    profile: str = "bundled_published_v1"
    effect_profile: str = "external_or_local_effect"
    authority_class: str = "protocol_parent_authority"
    manifest_version: int = _PUBLISHED_MANIFEST_VERSION

    def __post_init__(self) -> None:
        if any(
            not value.strip()
            for value in (
                self.protocol_id,
                self.node_id,
                self.module_name,
                self.entrypoint,
                self.profile,
                self.effect_profile,
                self.authority_class,
            )
        ):
            raise ValueError("trusted SCRIPT handler fields cannot be empty")
        if len(self.source_sha256) != 64 or any(
            character not in "0123456789abcdef"
            for character in self.source_sha256
        ):
            raise ValueError("trusted SCRIPT source_sha256 is invalid")
        if self.manifest_version < 1:
            raise ValueError("trusted SCRIPT manifest_version must be positive")

    def load_verified(self) -> tuple[ModuleType, object]:
        actual_hash = hashlib.sha256(self.source_path.read_bytes()).hexdigest()
        if actual_hash != self.source_sha256:
            raise RuntimeError("trusted SCRIPT source hash changed after publication")
        module = importlib.import_module(self.module_name)
        module_path = Path(str(getattr(module, "__file__", ""))).resolve()
        if module_path != self.source_path.resolve():
            raise RuntimeError("trusted SCRIPT module resolved outside its manifest")
        entrypoint = getattr(module, self.entrypoint, None)
        if not callable(entrypoint):
            raise RuntimeError("trusted SCRIPT entrypoint is unavailable")
        return module, entrypoint

    def publication_record(self, *, package_root: Path | None = None) -> dict[str, Any]:
        source_path = self.source_path.as_posix()
        if package_root is not None:
            source_path = self.source_path.resolve().relative_to(
                package_root.resolve()
            ).as_posix()
        return {
            "authority_class": self.authority_class,
            "effect_profile": self.effect_profile,
            "entrypoint": self.entrypoint,
            "interface_ref_id": self.interface_ref_id,
            "manifest_version": self.manifest_version,
            "module_name": self.module_name,
            "node_id": self.node_id,
            "profile": self.profile,
            "protocol_id": self.protocol_id,
            "source_path": source_path,
            "source_sha256": self.source_sha256,
        }


class TrustedScriptManifest:
    def __init__(
        self,
        handlers: tuple[TrustedScriptHandler, ...] = (),
        *,
        manifest_version: int = _PUBLISHED_MANIFEST_VERSION,
        profile: str = "explicit_test_manifest_v1",
        effect_profile: str = "handler_declared",
        authority_class: str = "explicit_test_authority",
        manifest_hash: str | None = None,
    ) -> None:
        indexed: dict[tuple[str, str, str], TrustedScriptHandler] = {}
        for handler in handlers:
            key = (
                handler.protocol_id,
                handler.node_id,
                handler.interface_ref_id or handler.module_name,
            )
            if key in indexed:
                raise ValueError("trusted SCRIPT manifest entries must be unique")
            indexed[key] = handler
        if manifest_version < 1:
            raise ValueError("trusted SCRIPT manifest_version must be positive")
        if not profile.strip() or not effect_profile.strip() or not authority_class.strip():
            raise ValueError("trusted SCRIPT publication fields cannot be empty")
        self._handlers = indexed
        self.manifest_version = manifest_version
        self.profile = profile
        self.effect_profile = effect_profile
        self.authority_class = authority_class
        computed_hash = sequence_canonical_hash(self._canonical_summary())
        # Published-file loading validates the full release document (including
        # PROTOCOL.md pins) before passing its hash here. Explicit test
        # manifests use the handler-only canonical hash.
        self.manifest_hash = manifest_hash or computed_hash

    @classmethod
    def from_bundled_protocols(
        cls,
        protocols: tuple[AbilityProtocol, ...],
        *,
        package_root: Path,
        package_prefix: str = _BUNDLED_PACKAGE_PREFIX,
    ) -> "TrustedScriptManifest":
        """Build an explicit development/test manifest from current sources.

        Production startup must use :meth:`from_published_file`; this helper is
        retained for isolated tests and publication tooling only.
        """
        root = package_root.resolve()
        handlers: list[TrustedScriptHandler] = []
        module_prefix = f"{package_prefix}."
        for protocol in protocols:
            for node in protocol.nodes:
                if node.node_type != ProtocolNodeType.SCRIPT:
                    continue
                if node.interface_ref is None:
                    continue
                interface_ref_id = node.interface_ref.ref_id
                normalized_ref = interface_ref_id.replace("\\", "/")
                if normalized_ref.endswith(".py"):
                    normalized_ref = normalized_ref[:-3]
                path_prefix = f"{package_prefix.replace('.', '/')}/"
                if normalized_ref.startswith(path_prefix):
                    module_name = normalized_ref.replace("/", ".")
                else:
                    module_name = interface_ref_id
                if not module_name.startswith(module_prefix):
                    continue
                relative = module_name[len(module_prefix) :].replace(".", "/")
                source_path = (root / f"{relative}.py").resolve()
                try:
                    source_path.relative_to(root)
                except ValueError:
                    continue
                if not source_path.is_file():
                    continue
                handlers.append(
                    TrustedScriptHandler(
                        protocol_id=protocol.protocol_id,
                        node_id=node.node_id,
                        module_name=module_name,
                        source_path=source_path,
                        source_sha256=_sha256_file(source_path),
                        interface_ref_id=interface_ref_id,
                        profile="explicit_source_derived_test_v1",
                        effect_profile="external_or_local_effect",
                        authority_class="test_or_publication_tooling",
                    )
                )
        return cls(
            tuple(handlers),
            profile="explicit_source_derived_test_v1",
            effect_profile="handler_declared",
            authority_class="test_or_publication_tooling",
        )

    @classmethod
    def from_published_file(
        cls,
        manifest_path: str | Path,
        *,
        package_root: str | Path,
        package_prefix: str = _BUNDLED_PACKAGE_PREFIX,
    ) -> "TrustedScriptManifest":
        """Load and verify a release-authored immutable trust declaration."""
        path = Path(manifest_path)
        root = Path(package_root).resolve()
        payload = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(payload, dict):
            raise RuntimeError("published SCRIPT manifest must be a JSON object")
        declared_hash = payload.get("manifest_hash")
        body = {key: value for key, value in payload.items() if key != "manifest_hash"}
        if not isinstance(declared_hash, str) or declared_hash != sequence_canonical_hash(body):
            raise RuntimeError("published SCRIPT manifest hash is invalid")
        if body.get("manifest_version") != _PUBLISHED_MANIFEST_VERSION:
            raise RuntimeError("published SCRIPT manifest version is unsupported")
        profile = _required_text(body, "profile")
        effect_profile = _required_text(body, "effect_profile")
        authority_class = _required_text(body, "authority_class")

        raw_protocols = body.get("protocols")
        raw_handlers = body.get("handlers")
        if not isinstance(raw_protocols, list) or not isinstance(raw_handlers, list):
            raise RuntimeError("published SCRIPT manifest entries are invalid")

        from .standard_provider import StandardProtocolFileProvider

        protocols = {
            item.protocol_id: item
            for item in StandardProtocolFileProvider(root).load()
        }
        declared_protocol_ids: set[str] = set()
        for record in raw_protocols:
            if not isinstance(record, dict):
                raise RuntimeError("published protocol record is invalid")
            protocol_id = _required_text(record, "protocol_id")
            logical_path = _required_text(record, "protocol_path")
            source_hash = _required_sha256(record, "protocol_sha256")
            protocol_path = _resolve_published_path(root, logical_path)
            if _sha256_file(protocol_path) != source_hash:
                raise RuntimeError("published PROTOCOL.md hash changed after publication")
            protocol = protocols.get(protocol_id)
            if protocol is None or protocol.metadata.get("source_protocol_md") != logical_path:
                raise RuntimeError("published protocol identity does not match PROTOCOL.md")
            if protocol_id in declared_protocol_ids:
                raise RuntimeError("published protocol records must be unique")
            declared_protocol_ids.add(protocol_id)
        if set(protocols) != declared_protocol_ids:
            raise RuntimeError("published protocol manifest does not cover its package")

        handlers: list[TrustedScriptHandler] = []
        declared_node_keys: set[tuple[str, str]] = set()
        module_prefix = f"{package_prefix}."
        for record in raw_handlers:
            if not isinstance(record, dict):
                raise RuntimeError("published SCRIPT handler record is invalid")
            protocol_id = _required_text(record, "protocol_id")
            node_id = _required_text(record, "node_id")
            interface_ref_id = _required_text(record, "interface_ref_id")
            module_name = _required_text(record, "module_name")
            if not module_name.startswith(module_prefix):
                raise RuntimeError("published SCRIPT module is outside its package")
            source_path = _resolve_published_path(
                root,
                _required_text(record, "source_path"),
            )
            source_hash = _required_sha256(record, "source_sha256")
            if _sha256_file(source_path) != source_hash:
                raise RuntimeError("published SCRIPT source hash changed after publication")
            expected_module_path = (
                root / f"{module_name[len(module_prefix):].replace('.', '/')}.py"
            ).resolve()
            if source_path != expected_module_path:
                raise RuntimeError("published SCRIPT module and source path disagree")
            protocol = protocols.get(protocol_id)
            if protocol_id not in declared_protocol_ids or protocol is None:
                raise RuntimeError("published SCRIPT references an unpublished protocol")
            node = next((item for item in protocol.nodes if item.node_id == node_id), None)
            if (
                node is None
                or node.node_type != ProtocolNodeType.SCRIPT
                or node.interface_ref is None
                or node.interface_ref.ref_id != interface_ref_id
            ):
                raise RuntimeError("published SCRIPT does not match its protocol node")
            key = (protocol_id, node_id)
            if key in declared_node_keys:
                raise RuntimeError("published SCRIPT node records must be unique")
            declared_node_keys.add(key)
            entrypoint = _published_text(record, "entrypoint", "run")
            handler_profile = _published_text(record, "profile", profile)
            handler_effect_profile = _published_text(
                record,
                "effect_profile",
                effect_profile,
            )
            handler_authority_class = _published_text(
                record,
                "authority_class",
                authority_class,
            )
            handler_manifest_version = record.get(
                "manifest_version",
                body["manifest_version"],
            )
            if handler_manifest_version != body["manifest_version"]:
                raise RuntimeError("published SCRIPT manifest versions disagree")
            handlers.append(
                TrustedScriptHandler(
                    protocol_id=protocol_id,
                    node_id=node_id,
                    module_name=module_name,
                    source_path=source_path,
                    source_sha256=source_hash,
                    interface_ref_id=interface_ref_id,
                    entrypoint=entrypoint,
                    profile=handler_profile,
                    effect_profile=handler_effect_profile,
                    authority_class=handler_authority_class,
                    manifest_version=int(handler_manifest_version),
                )
            )

        expected_node_keys = {
            (protocol.protocol_id, node.node_id)
            for protocol_id, protocol in protocols.items()
            if protocol_id in declared_protocol_ids
            for node in protocol.nodes
            if node.node_type == ProtocolNodeType.SCRIPT
        }
        if declared_node_keys != expected_node_keys:
            raise RuntimeError("published SCRIPT manifest does not cover the protocol graph")
        return cls(
            tuple(handlers),
            manifest_version=int(body["manifest_version"]),
            profile=profile,
            effect_profile=effect_profile,
            authority_class=authority_class,
            manifest_hash=declared_hash,
        )

    def resolve(
        self,
        protocol: AbilityProtocol,
        node: ProtocolNode,
    ) -> TrustedScriptHandler | None:
        if node.interface_ref is None:
            return None
        return self._handlers.get(
            (protocol.protocol_id, node.node_id, node.interface_ref.ref_id)
        )

    def _canonical_summary(self) -> dict[str, Any]:
        return {
            "authority_class": self.authority_class,
            "effect_profile": self.effect_profile,
            "handlers": sorted(
                (
                    handler.publication_record()
                    for handler in self._handlers.values()
                ),
                key=lambda item: (
                    str(item["protocol_id"]),
                    str(item["node_id"]),
                    str(item["interface_ref_id"]),
                ),
            ),
            "manifest_version": self.manifest_version,
            "profile": self.profile,
        }

    def summary(self) -> dict[str, object]:
        return {
            "authority_class": self.authority_class,
            "effect_profile": self.effect_profile,
            "handler_count": len(self._handlers),
            "hashes": sorted(
                handler.source_sha256 for handler in self._handlers.values()
            ),
            "manifest_hash": self.manifest_hash,
            "manifest_version": self.manifest_version,
            "profile": self.profile,
        }


def bundled_trusted_script_manifest() -> TrustedScriptManifest:
    package_root = Path(__file__).resolve().parent
    manifest_path = package_root / _BUNDLED_MANIFEST_NAME
    if not manifest_path.is_file():
        raise RuntimeError("release-published bundled SCRIPT manifest is missing")
    return TrustedScriptManifest.from_published_file(
        manifest_path,
        package_root=package_root,
    )


def _resolve_published_path(root: Path, logical_path: str) -> Path:
    if not logical_path or "\\" in logical_path:
        raise RuntimeError("published source path must be relative POSIX")
    relative = Path(logical_path)
    if relative.is_absolute() or ".." in relative.parts:
        raise RuntimeError("published source path escapes its package")
    resolved = (root / relative).resolve()
    try:
        resolved.relative_to(root)
    except ValueError as exc:
        raise RuntimeError("published source path escapes its package") from exc
    if not resolved.is_file():
        raise RuntimeError("published source path is unavailable")
    return resolved


def _required_text(value: dict[str, Any], key: str) -> str:
    result = value.get(key)
    if not isinstance(result, str) or not result.strip():
        raise RuntimeError(f"published manifest field {key} is invalid")
    return result.strip()


def _required_sha256(value: dict[str, Any], key: str) -> str:
    result = _required_text(value, key)
    if len(result) != 64 or any(
        character not in "0123456789abcdef" for character in result
    ):
        raise RuntimeError(f"published manifest field {key} is not sha256")
    return result


def _published_text(value: dict[str, Any], key: str, default: str) -> str:
    result = value.get(key, default)
    if not isinstance(result, str) or not result.strip():
        raise RuntimeError(f"published SCRIPT field {key} is invalid")
    return result.strip()


def _sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()
