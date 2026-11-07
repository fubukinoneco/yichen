"""Token-protected local export/download, never a human import/run endpoint."""
from __future__ import annotations

from http import HTTPStatus
from typing import Any

from .package_archive import MAX_PACKAGE_BYTES, read_owned_file
from .package_archive import MANIFEST_NAME, read_archive
from .package_manifest import verify_manifest
from ..contracts import AbilityProtocol, ProtocolPackageDraft


def export_request(service: Any, payload: dict[str, Any]) -> dict[str, Any]:
    if set(payload) != {"kind", "id"} or any(not isinstance(value, str) for value in payload.values()):
        raise ValueError("Select the current managed capability, not a path")
    result = service.export(payload["kind"], payload["id"])
    result["content_url"] = f"/api/sequence/packages/{result['artifact_id']}"
    return result


def serve_artifact(handler: Any, service: Any, artifact_id: str) -> None:
    path = service.artifact_path(artifact_id)
    data = read_owned_file(path, max_bytes=MAX_PACKAGE_BYTES)
    files = read_archive(data)
    protocol = AbilityProtocol.model_validate_json(files["protocol.json"])
    package = ProtocolPackageDraft.model_validate_json(files["package.json"])
    manifest = verify_manifest(files, protocol, package.package_hash)
    if manifest.manifest_hash != artifact_id:
        raise ValueError("The immutable package artifact identity changed")
    handler.send_response(HTTPStatus.OK)
    handler.send_header("Content-Type", "application/zip")
    handler.send_header("Content-Length", str(len(data)))
    handler.send_header("Content-Disposition", f'attachment; filename="{artifact_id}.zip"')
    handler.send_header("Cache-Control", "no-store")
    handler.send_header("X-Content-Type-Options", "nosniff")
    handler.end_headers()
    handler.wfile.write(data)
