"""Private producer contract for an explicitly presented local HTML document."""

from __future__ import annotations

import base64
from dataclasses import dataclass
import hashlib
import re


MAX_DOCUMENT_BYTES = 1024 * 1024
MAX_HTML_BYTES = 256 * 1024
MAX_RESOURCES = 24
_NAME = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,126}\.[A-Za-z0-9]{1,5}\Z")
_SHA256 = re.compile(r"[0-9a-f]{64}\Z")
_HTML = {"html", "htm"}
_RESOURCE = {"css", "js", "png", "jpg", "jpeg", "webp"}
_DEVICE_NAMES = {"CON", "PRN", "AUX", "NUL"} | {
    f"{prefix}{index}" for prefix in ("COM", "LPT") for index in range(1, 10)
}
_RESOURCE_SCHEMA = {
    "type": "array", "maxItems": MAX_RESOURCES,
    "items": {
        "type": "object", "additionalProperties": False, "required": ["name"],
        "properties": {
            "name": {"type": "string", "minLength": 3, "maxLength": 133},
            "expected_sha256": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
        },
    },
}


class LocalDocumentError(ValueError):
    pass


def presentation_schema(*, require_sha256):
    return {
        "type": "object", "additionalProperties": False,
        "required": ["path", "expected_sha256"] if require_sha256 else ["path"],
        "properties": {
            "path": {"type": "string", "minLength": 1, "maxLength": 4096},
            "expected_sha256": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
            "resources": _RESOURCE_SCHEMA,
        },
    }


@dataclass(frozen=True, slots=True)
class DocumentPart:
    name: str
    expected_sha256: str | None

    @classmethod
    def parse(cls, name, sha256, *, top):
        if (type(name) is not str or not _NAME.fullmatch(name)
                or name.split(".", 1)[0].upper() in _DEVICE_NAMES or ".." in name
                or name.rsplit(".", 1)[1].lower() not in (_HTML if top else _RESOURCE)
                or sha256 is not None and (type(sha256) is not str or not _SHA256.fullmatch(sha256))):
            raise LocalDocumentError("invalid_manifest")
        return cls(name, sha256)

    def snapshot(self, data, *, object_id):
        revision = hashlib.sha256(data).hexdigest()
        if self.expected_sha256 is not None and self.expected_sha256 != revision:
            raise LocalDocumentError("revision_conflict")
        return {"name": self.name, "object_id": object_id, "sha256": revision,
                "bytes_base64": base64.b64encode(data).decode("ascii")}


def document_parts(name, expected_sha256, resources):
    if type(resources) is not list or len(resources) > MAX_RESOURCES:
        raise LocalDocumentError("invalid_manifest")
    top = DocumentPart.parse(name, expected_sha256, top=True)
    parts = [top]
    seen = {top.name.lower()}
    for item in resources:
        if type(item) is not dict or set(item) - {"name", "expected_sha256"}:
            raise LocalDocumentError("invalid_manifest")
        part = DocumentPart.parse(item.get("name"), item.get("expected_sha256"), top=False)
        if part.name.lower() in seen:
            raise LocalDocumentError("invalid_manifest")
        seen.add(part.name.lower())
        parts.append(part)
    return parts


def capture_limit(index, remaining):
    return min(remaining, MAX_HTML_BYTES) if index == 0 else remaining


def presentation_status(response):
    if type(response) is not dict or set(response) != {"intent_id", "status"}:
        raise LocalDocumentError("receipt_invalid")
    intent = response["intent_id"]
    if (response["status"] not in {"pending", "opened", "unavailable"}
            or type(intent) is not str or not re.fullmatch("[0-9a-f]{32}", intent)):
        raise LocalDocumentError("receipt_invalid")
    return {"status": response["status"], "preview_intent_id": intent}
