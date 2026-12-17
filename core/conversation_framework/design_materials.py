"""Picked videos and approved public media private to the owning design."""

from __future__ import annotations

from base64 import b64encode
from hashlib import sha256
import os
from pathlib import Path
from typing import Annotated, Literal
from unicodedata import category
from uuid import uuid4

from pydantic import Field, StringConstraints, model_validator

from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.conversations.history import _open_events, _signature

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES
from .wire import Digest, StrictModel


MATERIAL_LIST = "conversation.framework.design.materials.list"
MATERIAL_SELECT = "conversation.framework.design.materials.select"
MATERIAL_REMOVE = "conversation.framework.design.materials.remove"
MATERIAL_READ = "conversation.framework.design.materials.read"
MATERIAL_OPERATIONS = frozenset({MATERIAL_LIST, MATERIAL_SELECT, MATERIAL_REMOVE, MATERIAL_READ})
MATERIAL_READS = frozenset({MATERIAL_LIST, MATERIAL_READ})
PICK_VIDEO = "design.materials.select"
CHECK_PICKER_OWNER = "design.materials.current"

VIDEO_LIMIT = 16 * 1024 * 1024
IMAGE_LIMIT = 8 * 1024 * 1024
VIDEO_CHUNK = 1024 * 1024
MATERIAL_COUNT = 8
MATERIAL_BUDGET = 64 * 1024 * 1024
_MAX_NAME = 100
_MAX_SOURCE_URL = 4096
_INSPECT_SOURCE_URL = 512
_MIN_VIDEO = 16
_HASH_BYTES = 32
_FORMATS = {"video/mp4": (".mp4", VIDEO_LIMIT), "image/png": (".png", IMAGE_LIMIT)}
_TABLE = f"""
CREATE TABLE IF NOT EXISTS design_materials(
    owner_key TEXT NOT NULL,
    session_key TEXT NOT NULL,
    ref TEXT NOT NULL,
    name TEXT NOT NULL,
    size_bytes INTEGER NOT NULL CHECK(size_bytes BETWEEN {_MIN_VIDEO} AND {VIDEO_LIMIT}),
    sha256 TEXT NOT NULL,
    chunk_hashes BLOB NOT NULL CHECK(typeof(chunk_hashes)='blob' AND
        length(chunk_hashes)=(size_bytes+{VIDEO_CHUNK - 1})/{VIDEO_CHUNK}*{_HASH_BYTES}),
    content BLOB NOT NULL CHECK(typeof(content)='blob' AND length(content)=size_bytes),
    PRIMARY KEY(owner_key, session_key, ref)
)
"""
_FILTER = "owner_key=? AND session_key=?"
_COLUMNS = "owner_key, session_key, ref, name, size_bytes, sha256, chunk_hashes, content"
_BASE_METADATA = "ref, name, size_bytes"
MaterialRef = Annotated[str, StringConstraints(min_length=36, max_length=36, pattern=r"^att_[0-9a-f]{32}$")]


def _display_name(value: str) -> str:
    clean = "".join(char for char in value if char not in "/\\:" and category(char) not in {"Cc", "Cf", "Cs"}).strip()
    return clean if len(clean) <= _MAX_NAME else clean[:_MAX_NAME - 4].rstrip() + clean[-4:]


class _Material(StrictModel):
    ref: MaterialRef
    name: str = Field(min_length=1, max_length=_MAX_NAME)
    mime_type: Literal["video/mp4", "image/png"] = "video/mp4"
    size_bytes: int = Field(ge=_MIN_VIDEO, le=VIDEO_LIMIT)
    source_url: str | None = Field(default=None, max_length=_MAX_SOURCE_URL)

    @model_validator(mode="after")
    def validate_material(self):
        extension, limit = _FORMATS[self.mime_type]
        if (self.name != _display_name(self.name) or not self.name.casefold().endswith(extension)
                or self.size_bytes > limit or self.mime_type == "image/png" and self.source_url is None):
            raise ValueError("invalid design material metadata")
        if self.source_url is not None:
            from core.web_search.public_media import canonical_media_url

            if canonical_media_url(self.source_url) != self.source_url:
                raise ValueError("design media source must already be canonical")
        return self


class _VerifiedChunk(_Material):
    sha256: Digest


def pick_video(host) -> Path | None:
    try:
        selected = host._native_request(PICK_VIDEO, {}, timeout=90.0)
    except SidecarHostGatewayError as error:
        code = {
            "sidecar.host_request_timed_out": "design_material_picker_timed_out",
            "conversation.framework.design_material_picker_busy": "design_material_picker_busy",
            "conversation.framework.design_material_invalid": "design_material_invalid",
        }.get(error.code, "design_material_unavailable")
        raise FrameworkError(code) from error
    if type(selected) is not dict or set(selected) != {"path"}:
        raise FrameworkError("design_material_invalid")
    value = selected["path"]
    if value is None:
        return None
    if type(value) is not str or not 1 <= len(value) <= 32767 or "\x00" in value:
        raise FrameworkError("design_material_invalid")
    path = Path(value)
    if not path.is_absolute() or ".." in path.parts or path.suffix.casefold() != ".mp4":
        raise FrameworkError("design_material_invalid")
    return path


def check_picker_owner(host) -> None:
    try:
        current = host._native_request(CHECK_PICKER_OWNER, {}, timeout=2.0)
    except SidecarHostGatewayError as error:
        raise FrameworkError("design_material_unavailable") from error
    if type(current) is not dict or set(current) != {"current"} or current["current"] is not True:
        raise FrameworkError("design_material_unavailable")


def _windows_local_source(path: Path) -> bool:
    import ctypes
    from ctypes import wintypes

    drive = path.drive.removeprefix("\\\\?\\")
    if (len(drive) != 2 or not drive[0].isascii() or not drive[0].isalpha() or drive[1] != ":"
            or any(":" in part or part.endswith((" ", ".")) for part in path.parts[1:])):
        return False
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    drive_type = api.GetDriveTypeW
    drive_type.argtypes = (wintypes.LPCWSTR,)
    drive_type.restype = wintypes.UINT
    return drive_type(drive + "\\") in {2, 3, 5, 6}  # Local removable, fixed, optical, or RAM volume.


def _mp4_header(content: bytes) -> bool:
    # Same bounded MP4 brand/ftyp admission as conversation video previews;
    # this verifies the container signature, not codec support.
    header = content[:4096]
    size = int.from_bytes(header[:4], "big")
    return (16 <= size <= len(header) and size % 4 == 0 and header[4:8] == b"ftyp"
            and (header[8:12].startswith(b"mp4")
                 or any(header.startswith(b"mp4", index) for index in range(16, size, 4))))


def snapshot_video(path: Path) -> tuple[str, bytes]:
    try:
        if os.name == "nt" and not _windows_local_source(path):
            raise FrameworkError("design_material_invalid")
        with _open_events(path) as stream:
            before = os.fstat(stream.fileno())
            if before.st_size > VIDEO_LIMIT:
                raise FrameworkError("design_material_limit")
            data = stream.read(VIDEO_LIMIT + 1)
            after = os.fstat(stream.fileno())
            if (_signature(before) != _signature(after) or before.st_ctime_ns != after.st_ctime_ns
                    or len(data) != before.st_size):
                raise FrameworkError("design_material_invalid")
    except (*STORAGE_FAILURES, ValueError) as error:
        raise FrameworkError("design_material_invalid") from error
    if not _mp4_header(data):
        raise FrameworkError("design_material_invalid")
    return _display_name(path.name), data


def _exists(db) -> bool:
    return db is not None and db.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='design_materials'",
    ).fetchone() is not None


def _public_layout(db) -> bool | None:
    if not _exists(db):
        return None
    columns = {row["name"] for row in db.execute("PRAGMA table_info(design_materials)")}
    if ("mime_type" in columns) != ("source_url" in columns):
        raise FrameworkError("design_material_unavailable")
    return "mime_type" in columns


def _metadata_columns(public_layout: bool) -> str:
    return _BASE_METADATA + (", mime_type, source_url" if public_layout else "")


def list_materials(db, key) -> list[dict]:
    public_layout = _public_layout(db)
    if public_layout is None:
        return []
    rows = db.execute(f"SELECT {_metadata_columns(public_layout)} FROM design_materials WHERE {_FILTER} ORDER BY rowid LIMIT ?",
                      (key.owner_key, key.session_key, MATERIAL_COUNT + 1)).fetchall()
    try:
        items = [_Material.model_validate(dict(row)) for row in rows]
    except ValueError as error:
        raise FrameworkError("design_material_unavailable") from error
    if len(items) > MATERIAL_COUNT or sum(item.size_bytes for item in items) > MATERIAL_BUDGET:
        raise FrameworkError("design_material_unavailable")
    return [item.model_dump(exclude_none=True) for item in items]


def inspect_materials(db, key) -> list[dict]:
    items = list_materials(db, key)
    # Keep every ref visible within the fixed Workbench projection budget.
    for item in items:
        if len(item.get("source_url", "")) > _INSPECT_SOURCE_URL:
            item.pop("source_url")
    return items


def check_capacity(db, key, size: int = _MIN_VIDEO) -> None:
    items = list_materials(db, key)
    if len(items) >= MATERIAL_COUNT or sum(item["size_bytes"] for item in items) + size > MATERIAL_BUDGET:
        raise FrameworkError("design_material_limit")


def insert_material(db, key, name: str, data: bytes) -> dict:
    check_capacity(db, key, len(data))
    try:
        item = _Material(ref="att_" + uuid4().hex, name=name, size_bytes=len(data))
    except ValueError as error:
        raise FrameworkError("design_material_invalid") from error
    # Keep existing v1 databases readable before and after the first selection.
    db.execute(_TABLE)
    db.execute(f"INSERT INTO design_materials ({_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
               (key.owner_key, key.session_key, item.ref, item.name, item.size_bytes, sha256(data).hexdigest(),
                _chunk_hashes(data), data))
    return item.model_dump(exclude_none=True)


def _chunk_hashes(data: bytes) -> bytes:
    return b"".join(sha256(data[offset:offset + VIDEO_CHUNK]).digest() for offset in range(0, len(data), VIDEO_CHUNK))


def validate_public_material(media) -> tuple[_Material, bytes]:
    from core.web_search.public_media import PublicMedia

    if (type(media) is not PublicMedia or type(media.content) is not bytes
            or type(media.mime_type) is not str or media.mime_type not in _FORMATS or type(media.url) is not str):
        raise FrameworkError("design_material_invalid")
    data = media.content
    if len(data) > _FORMATS[media.mime_type][1]:
        raise FrameworkError("design_material_limit")
    if not (_mp4_header(data) if media.mime_type == "video/mp4" else data.startswith(b"\x89PNG\r\n\x1a\n")):
        raise FrameworkError("design_material_invalid")
    try:
        item = _Material(ref="att_" + uuid4().hex, name=media.name, mime_type=media.mime_type,
                         size_bytes=len(data), source_url=media.url)
    except ValueError as error:
        raise FrameworkError("design_material_invalid") from error
    return item, data


def insert_public_material(db, key, item: _Material, data: bytes) -> dict:
    public_layout = _public_layout(db)
    checksum, chunks = sha256(data).hexdigest(), _chunk_hashes(data)
    if public_layout:
        matches = db.execute(
            f"SELECT {_metadata_columns(True)}, chunk_hashes=? AND content=? AS exact FROM design_materials "
            f"WHERE {_FILTER} AND mime_type=? AND source_url=? AND sha256=? LIMIT 2",
            (chunks, data, key.owner_key, key.session_key, item.mime_type, item.source_url, checksum),
        ).fetchall()
        if matches:
            if len(matches) != 1 or matches[0]["exact"] != 1:
                raise FrameworkError("design_material_unavailable")
            stored = {field: matches[0][field] for field in ("ref", "name", "size_bytes", "mime_type", "source_url")}
            try:
                return _Material.model_validate(stored).model_dump(exclude_none=True)
            except ValueError as error:
                raise FrameworkError("design_material_unavailable") from error
    check_capacity(db, key, len(data))
    if not public_layout:
        # Add both fields only inside the first authorised public-material write.
        db.execute(_TABLE)
        db.execute("ALTER TABLE design_materials ADD COLUMN mime_type TEXT NOT NULL DEFAULT 'video/mp4' "
                   "CHECK(mime_type IN ('video/mp4','image/png'))")
        db.execute("ALTER TABLE design_materials ADD COLUMN source_url TEXT")
    db.execute(f"INSERT INTO design_materials ({_COLUMNS}, mime_type, source_url) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
               (key.owner_key, key.session_key, item.ref, item.name, item.size_bytes, checksum, chunks, data,
                item.mime_type, item.source_url))
    return item.model_dump(exclude_none=True)


def read_material(db, key, ref: str, offset: int) -> dict:
    hash_offset = offset // VIDEO_CHUNK * _HASH_BYTES + 1
    public_layout = _public_layout(db)
    row = None if public_layout is None else db.execute(
        f"SELECT rowid, {_metadata_columns(public_layout)}, sha256, substr(chunk_hashes, ?, ?) AS chunk_hash "
        f"FROM design_materials WHERE {_FILTER} AND ref=?",
        (hash_offset, _HASH_BYTES, key.owner_key, key.session_key, ref),
    ).fetchone()
    if row is None:
        raise FrameworkError("design_material_unavailable")
    try:
        item = _VerifiedChunk.model_validate({field: row[field] for field in row.keys() if field not in {"rowid", "chunk_hash"}})
    except ValueError as error:
        raise FrameworkError("design_material_unavailable") from error
    if offset >= item.size_bytes:
        raise FrameworkError("request_invalid")
    size = min(VIDEO_CHUNK, item.size_bytes - offset)
    with db.blobopen("design_materials", "content", row["rowid"], readonly=True) as blob:
        if len(blob) != item.size_bytes:
            raise FrameworkError("design_material_unavailable")
        blob.seek(offset)
        data = blob.read(size)
    if len(data) != size or sha256(data).digest() != row["chunk_hash"]:
        raise FrameworkError("design_material_unavailable")
    return {**item.model_dump(exclude_none=True), "offset": offset, "bytes_base64": b64encode(data).decode("ascii")}


def remove_material(db, key, ref: str) -> None:
    if not _exists(db) or db.execute(f"DELETE FROM design_materials WHERE {_FILTER} AND ref=?",
                                     (key.owner_key, key.session_key, ref)).rowcount != 1:
        raise FrameworkError("design_material_unavailable")


def retire_materials(db, key) -> None:
    if _exists(db):
        db.execute(f"DELETE FROM design_materials WHERE {_FILTER}", (key.owner_key, key.session_key))
