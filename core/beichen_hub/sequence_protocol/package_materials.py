"""Exact conversation attachments and explicitly registered passive material."""
from __future__ import annotations

import base64
import json
import os
from pathlib import Path
from typing import Any

from pydantic import Field, field_validator

from ..contracts import AttachmentContentPart, AttachmentLocatorKind, AttachmentMediaType
from ..contracts.common import ContractModel
from .package_archive import MAX_FILE_BYTES, MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES, material_path, read_archive, read_owned_file, reject_secret_material, validate_member_set


MAX_TEXT_MATERIALS = 128
MAX_TEXT_FILE_BYTES = 1024 * 1024
MAX_TEXT_TREE_BYTES = 4 * 1024 * 1024


def text_material_input_limits() -> dict[str, int]:
    return {"max_files": MAX_TEXT_MATERIALS, "max_file_utf8_bytes": MAX_TEXT_FILE_BYTES,
            "max_total_utf8_bytes": MAX_TEXT_TREE_BYTES}


class AttachmentMaterial(ContractModel):
    attachment_id: str = Field(min_length=1, max_length=128)
    destination: str = Field(min_length=1, max_length=512)
    format: str = Field(pattern=r"^(file|zip_tree)$")


class TextMaterial(ContractModel):
    path: str = Field(min_length=1, max_length=512, strict=True)
    text: str = Field(max_length=MAX_TEXT_FILE_BYTES, strict=True)

    @field_validator("path")
    @classmethod
    def check_path(cls, value: str) -> str:
        value = material_path(value)
        if not value.startswith("materials/"):
            raise ValueError("Declared text material belongs beneath materials/")
        reject_secret_material(value)
        return value


def declared_materials(
    context: Any, *, attachments: list[Any], texts: list[Any],
    generated_text: TextMaterial | None = None,
) -> dict[str, bytes]:
    """Collect one inert closure; no input can overwrite another declared member."""
    if not isinstance(attachments, list) or len(attachments) > 8:
        raise ValueError("Package attachment declaration budget exceeded")
    if not isinstance(texts, list) or len(texts) + (generated_text is not None) > MAX_TEXT_MATERIALS:
        raise ValueError("Package text material declaration budget exceeded")
    declarations = [AttachmentMaterial.model_validate(item) for item in attachments]
    text_declarations = [TextMaterial.model_validate(item) for item in texts]
    if generated_text is not None:
        text_declarations.append(generated_text)
    validate_member_set([item.path for item in text_declarations])
    text_files: dict[str, bytes] = {}
    total_text = 0
    for declaration in text_declarations:
        data = declaration.text.encode("utf-8")
        total_text += len(data)
        if len(data) > MAX_TEXT_FILE_BYTES or total_text > MAX_TEXT_TREE_BYTES:
            raise ValueError("Declared UTF8 text material exceeds its byte budget")
        text_files[declaration.path] = data
    files = attachment_materials(context, declarations)
    validate_member_set([*files, *text_files])
    if sum(map(len, files.values())) + total_text > MAX_PACKAGE_BYTES:
        raise ValueError("Declared material closure exceeds the package byte budget")
    return {**files, **text_files}


def current_attachment_bytes(context: Any, attachment_id: str, *, max_bytes: int = MAX_FILE_BYTES) -> bytes:
    event = context.root_event
    if (event is None or event.event_id != context.event_id or event.source != context.source
            or event.actor != context.actor or event.session != context.session):
        raise ValueError("Package input requires the original current conversation event")
    matches = [part.attachment for part in event.payload.content
               if isinstance(part, AttachmentContentPart) and part.attachment.attachment_id == attachment_id]
    if len(matches) != 1 or matches[0].media_type != AttachmentMediaType.FILE:
        raise ValueError("Use an exact file attachment_id from this conversation, not a path or older attachment")
    attachment = matches[0]
    if (not 0 < max_bytes <= MAX_PACKAGE_BYTES
            or attachment.size_bytes is not None and attachment.size_bytes > max_bytes):
        raise ValueError("Current attachment exceeds its declared material byte budget")
    local = [item for item in attachment.locators if item.kind in {AttachmentLocatorKind.LOCAL_PATH, AttachmentLocatorKind.BASE64}]
    if len(local) != 1:
        raise ValueError("Package attachment has no single materialized local source")
    locator = local[0]
    if locator.kind == AttachmentLocatorKind.BASE64 and len(locator.value) > 4 * ((max_bytes + 2) // 3):
        raise ValueError("Encoded attachment exceeds its material byte budget")
    data = (read_owned_file(Path(locator.value), max_bytes=max_bytes) if locator.kind == AttachmentLocatorKind.LOCAL_PATH
            else base64.b64decode(locator.value, validate=True))
    if len(data) > max_bytes:
        raise ValueError("Current attachment exceeds its material byte budget")
    if attachment.size_bytes is not None and len(data) != attachment.size_bytes:
        raise ValueError("Current attachment length changed")
    return data


def attachment_materials(context: Any, declarations: list[AttachmentMaterial]) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    total = 0
    for declaration in declarations:
        destination = material_path(declaration.destination)
        if not (destination.startswith("materials/") or destination == "materials" and declaration.format == "zip_tree"):
            raise ValueError("Attachment materials belong under materials/")
        data = current_attachment_bytes(context, declaration.attachment_id,
            max_bytes=MAX_PACKAGE_BYTES if declaration.format == "zip_tree" else MAX_FILE_BYTES)
        members = ({destination: data} if declaration.format == "file" else
                   {f"{destination}/{name}": value for name, value in read_archive(data).items()})
        for name, value in members.items():
            reject_secret_material(name)
            if name in files:
                raise ValueError("Declared attachment destinations overlap")
            files[name] = value
            total += len(value)
        if total > MAX_PACKAGE_BYTES:
            raise ValueError("Declared material closure exceeds the package byte budget")
        validate_member_set(list(files))
    return files


def registered_skill_tree(project_root: Path, ref_id: str, prefix: str) -> dict[str, bytes]:
    # Only a registered, workspace-relative SKILL.md declares a whole tree.
    # Other refs are not permission to scan a guessed parent/source directory.
    relative = material_path(ref_id)
    if Path(relative).name != "SKILL.md":
        raise ValueError("A full skill export requires its registered SKILL.md reference")
    source = project_root / relative
    source.resolve().relative_to(project_root.resolve())
    read_owned_file(source)
    files = {}
    total = 0
    for root, directories, names in os.walk(source.parent, followlinks=False):
        for name in directories:
            path = Path(root) / name
            if path.is_symlink() or getattr(path.lstat(), "st_file_attributes", 0) & 0x400:
                raise ValueError("A declared skill tree contains linked directories")
        for name in names:
            path = Path(root) / name
            target = material_path(f"{prefix}/{path.relative_to(source.parent).as_posix()}")
            reject_secret_material(target)
            files[target] = read_owned_file(path)
            total += len(files[target])
            if total > MAX_PACKAGE_BYTES or len(files) > MAX_PACKAGE_FILES:
                raise ValueError("The declared skill tree exceeds the package byte budget")
    validate_member_set(list(files))
    return files


_SECRET_KEYS = frozenset({"api_key", "apikey", "password", "secret", "secret_key", "access_token", "refresh_token", "authorization", "credentials", "private_key"})


def reject_secret_fields(value: Any) -> None:
    """Check declared structured credential fields, not arbitrary text/DLP."""
    if isinstance(value, dict):
        for key, item in value.items():
            if str(key).casefold() in _SECRET_KEYS and isinstance(item, (str, bytes)) and item:
                raise ValueError("Secret-bearing structured definitions cannot be packaged; declare external setup")
            reject_secret_fields(item)
    elif isinstance(value, list):
        for item in value:
            reject_secret_fields(item)


def public_definition_bytes(value: dict[str, Any]) -> bytes:
    reject_secret_fields(value)
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
