"""Attempt-scoped immutable copies for the private Furnace port."""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass, field
import hashlib
import os
from pathlib import Path
import re
import stat
from urllib.parse import urlsplit
from uuid import uuid4

import httpx

from core.llm_core.artifacts import ArtifactError, ArtifactManager
from core.llm_core.channel_permit import physical_channel_permit
from core.llm_core.contracts import ChannelConfig, MediaAsset, MediaSourceType


CHUNK_BYTES = 256 * 1024
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESULT_BYTES = 40 * 1024 * 1024
MEDIA_BYTES = {"image": 20 << 20, "audio": 128 << 20, "video": 512 << 20, "file": 64 << 20}
_REPARSE = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
_MIME = re.compile(r"[a-z0-9][a-z0-9!#$&^_.+-]{0,79}/[a-z0-9][a-z0-9!#$&^_.+-]{0,79}")
_DIGEST = re.compile(r"[a-f0-9]{64}")
_CACHE_GENERATION = re.compile(r"[a-f0-9]{32}")
_CACHE_FILE = re.compile(r"[a-f0-9]{32}\.(asset|wav|mp3|mp4|txt|json|pdf)")


class AssetTransferError(ValueError):
    pass


@contextmanager
def private_transfer_cache(manager: ArtifactManager):
    base = manager.artifact_dir / ".furnace-v1"
    base.mkdir(mode=0o700, exist_ok=True)
    if base.resolve(strict=True) != base or getattr(base.lstat(), "st_file_attributes", 0) & _REPARSE:
        raise AssetTransferError()
    with physical_channel_permit(base, "private-transfer-cache", 1, timeout_seconds=0):
        # The lease proves any exact previous generation directory is no
        # longer open by its owner. Never recurse or touch an unknown entry.
        for directory in base.iterdir():
            if not _CACHE_GENERATION.fullmatch(directory.name):
                continue
            info = directory.lstat()
            if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & _REPARSE:
                continue
            for child in directory.iterdir():
                info = child.lstat()
                if (_CACHE_FILE.fullmatch(child.name) and stat.S_ISREG(info.st_mode) and info.st_nlink == 1
                        and not getattr(info, "st_file_attributes", 0) & _REPARSE):
                    child.unlink()
            try:
                directory.rmdir()
            except OSError:
                pass
        root = base / uuid4().hex
        root.mkdir(mode=0o700)
        manager.add_private_input_root(root)
        try:
            yield root
        finally:
            try:
                root.rmdir()
            except OSError:
                pass


@dataclass(frozen=True, slots=True)
class AssetHeader:
    asset_id: str
    size: int
    sha256: str
    mime_type: str
    media_type: str
    filename: str | None = None

    @classmethod
    def parse(cls, asset_id: str, wire: object) -> AssetHeader:
        if (not isinstance(wire, dict) or not {"size", "sha256", "mime_type", "media_type"} <= wire.keys()
                or wire.keys() - {"size", "sha256", "mime_type", "media_type", "filename"}):
            raise AssetTransferError()
        kind, size, digest, mime = (wire[k] for k in ("media_type", "size", "sha256", "mime_type"))
        name = wire.get("filename")
        if (not isinstance(kind, str) or kind not in MEDIA_BYTES or type(size) is not int
                or not 0 < size <= MEDIA_BYTES[kind] or not isinstance(digest, str) or not _DIGEST.fullmatch(digest)
                or not isinstance(mime, str) or not _MIME.fullmatch(mime)
                or (kind != "file" and not mime.startswith(kind + "/"))
                or (name is not None and not _safe_name(name))):
            raise AssetTransferError()
        return cls(asset_id, size, digest, mime, kind, name)

    def wire(self) -> dict:
        return {"asset_id": self.asset_id, "size": self.size, "sha256": self.sha256,
                "mime_type": self.mime_type, "media_type": self.media_type,
                **({"filename": self.filename} if self.filename else {})}


def _safe_name(name: object) -> bool:
    return (isinstance(name, str) and 0 < len(name) <= 180 and name not in {".", ".."}
            and not any(c in "/\\:" or ord(c) < 32 or ord(c) == 127 for c in name))


def verify_mime(mime: str, prefix: bytes) -> None:
    if mime == "audio/mp3":
        mime = "audio/mpeg"
    if mime.startswith("image/"):
        valid = {
            "image/png": prefix.startswith(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg": prefix.startswith(b"\xff\xd8\xff"),
            "image/gif": prefix.startswith((b"GIF87a", b"GIF89a")),
            "image/webp": prefix.startswith(b"RIFF") and prefix[8:12] == b"WEBP",
            "image/bmp": prefix.startswith(b"BM"),
        }.get(mime, False)
    elif mime.startswith("audio/"):
        valid = {
            "audio/wav": prefix.startswith(b"RIFF") and prefix[8:12] == b"WAVE",
            "audio/x-wav": prefix.startswith(b"RIFF") and prefix[8:12] == b"WAVE",
            "audio/mpeg": prefix.startswith(b"ID3") or (len(prefix) >= 2 and prefix[0] == 255 and prefix[1] & 0xe0 == 0xe0),
            "audio/ogg": prefix.startswith(b"OggS"),
            "audio/flac": prefix.startswith(b"fLaC"),
            "audio/mp4": prefix[4:8] == b"ftyp",
            "audio/webm": prefix.startswith(b"\x1aE\xdf\xa3"),
        }.get(mime, False)
    elif mime.startswith("video/"):
        valid = ((mime in {"video/mp4", "video/quicktime"} and prefix[4:8] == b"ftyp")
                 or (mime == "video/webm" and prefix.startswith(b"\x1aE\xdf\xa3")))
    elif mime == "application/pdf":
        valid = prefix.startswith(b"%PDF-")
    else:
        valid = bool(prefix)
    if not valid:
        raise AssetTransferError()


def _stat_identity(info: os.stat_result) -> tuple[int, int]:
    return info.st_dev, info.st_ino


@contextmanager
def open_regular(path: Path):
    # Check the original ancestry before opening; resolving first would hide a
    # junction or symlink. Verify the exact open file again from its handle.
    if path.resolve(strict=True) != path.absolute():
        raise AssetTransferError()
    for parent in path.parents:
        info = parent.lstat()
        if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & _REPARSE:
            raise AssetTransferError()
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or getattr(info, "st_file_attributes", 0) & _REPARSE:
        raise AssetTransferError()
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0))
    with os.fdopen(fd, "rb") as stream:
        if (_stat_identity(info) != _stat_identity(os.fstat(stream.fileno()))
                or _stat_identity(info) != _stat_identity(path.lstat())):
            raise AssetTransferError()
        yield stream


@dataclass(slots=True)
class CachedAsset:
    header: AssetHeader
    path: Path = field(repr=False)
    written: int = 0
    complete: bool = False
    digest: object = field(default_factory=hashlib.sha256, repr=False)

    def append(self, offset: int, chunk: bytes) -> None:
        if not chunk or len(chunk) > CHUNK_BYTES or offset + len(chunk) > self.header.size:
            raise AssetTransferError()
        if offset < self.written:
            with open_regular(self.path) as existing:
                existing.seek(offset)
                if offset + len(chunk) > self.written or existing.read(len(chunk)) != chunk:
                    raise AssetTransferError()
            return
        if offset != self.written or self.complete:
            raise AssetTransferError()
        with self.path.open("ab") as target:
            target.write(chunk)
        self.digest.update(chunk)
        self.written += len(chunk)
        if self.written == self.header.size:
            if self.digest.hexdigest() != self.header.sha256:
                raise AssetTransferError()
            with open_regular(self.path) as source:
                verify_mime(self.header.mime_type, source.read(64))
            self.complete = True

    def read(self, offset: int) -> bytes:
        if not self.complete or not 0 <= offset < self.header.size:
            raise AssetTransferError()
        with open_regular(self.path) as source:
            source.seek(offset)
            chunk = source.read(min(CHUNK_BYTES, self.header.size - offset))
        if len(chunk) != min(CHUNK_BYTES, self.header.size - offset):
            raise AssetTransferError()
        return chunk


def empty_upload(root: Path, header: AssetHeader) -> CachedAsset:
    suffix = {"audio/wav": ".wav", "audio/mpeg": ".mp3", "video/mp4": ".mp4", "text/plain": ".txt",
              "application/json": ".json", "application/pdf": ".pdf"}.get(header.mime_type, ".asset")
    path = root / (uuid4().hex + suffix)
    with path.open("xb"):
        pass
    return CachedAsset(header, path)


def copy_payload(root: Path, payload: bytes) -> CachedAsset:
    if not 0 < len(payload) <= MAX_RESULT_BYTES:
        raise AssetTransferError()
    header = AssetHeader(uuid4().hex, len(payload), hashlib.sha256(payload).hexdigest(),
                         "application/json", "file")
    result = empty_upload(root, header)
    try:
        for start in range(0, len(payload), CHUNK_BYTES):
            result.append(start, payload[start:start + CHUNK_BYTES])
    except BaseException:
        result.path.unlink(missing_ok=True)
        raise
    return result


def copy_output(root: Path, manager: ArtifactManager, channel: ChannelConfig, asset: MediaAsset, *, reserve, release) -> CachedAsset:
    name = asset.filename if _safe_name(asset.filename) else None
    if name is not None and any(source.kind == MediaSourceType.LOCAL_PATH and Path(source.value).name == name
                                for source in asset.sources):
        name = None
    last_error = None
    for source in asset.sources:
        if source.kind == MediaSourceType.PROVIDER_FILE:
            continue
        try:
            mime = (source.mime_type or "").split(";", 1)[0].strip().lower() or None
            with _source_bytes(manager, channel, source, limit=MEDIA_BYTES[asset.media_type]) as (chunks, source_mime):
                if mime is not None and source_mime is not None and mime != source_mime:
                    raise AssetTransferError()
                mime = mime or source_mime
                if mime is None or not _MIME.fullmatch(mime):
                    raise AssetTransferError()
                if asset.media_type != "file" and not mime.startswith(asset.media_type + "/"):
                    raise AssetTransferError()
                return _write_copy(root, chunks, mime, asset.media_type, name, reserve=reserve, release=release)
        except (ArtifactError, AssetTransferError, OSError, httpx.HTTPError, ValueError) as error:
            last_error = error
    raise AssetTransferError() from last_error


@contextmanager
def _source_bytes(manager, channel, source, *, limit):
    if source.kind == MediaSourceType.LOCAL_PATH:
        path = manager.validate_local_path(source.value)
        if Path(source.value).absolute() != path:
            raise AssetTransferError()
        with open_regular(path) as src:
            yield iter(lambda: src.read(CHUNK_BYTES), b""), None
    elif source.kind == MediaSourceType.BASE64:
        import base64
        if len(source.value) > ((limit + 2) // 3) * 4:
            raise AssetTransferError()
        data = base64.b64decode(source.value, validate=True)
        yield (data,), None
    elif source.kind == MediaSourceType.URL:
        target, base = urlsplit(source.value), urlsplit(channel.base_url)
        allowed = channel.options.get("artifact_hosts", [])
        loopback = (target.hostname in {"localhost", "127.0.0.1", "::1"} and target.hostname == base.hostname
                    and target.port == base.port and target.scheme == base.scheme)
        if (not isinstance(allowed, list) or any(not isinstance(host, str) for host in allowed)
                or target.hostname not in {base.hostname, *allowed}
                or not (target.scheme == "https" or loopback)
                or target.username is not None or target.password is not None or target.fragment):
            raise AssetTransferError()
        if not loopback:
            manager._validate_remote_url(source.value)
        with httpx.Client(trust_env=False, follow_redirects=False, headers={"Accept-Encoding": "identity"}) as client:
            with client.stream("GET", source.value, timeout=manager.settings.download_timeout_seconds) as response:
                response.raise_for_status()
                declared = response.headers.get("content-length")
                if declared is not None and (not declared.isascii() or not declared.isdecimal() or int(declared) > limit):
                    raise AssetTransferError()
                mime = response.headers.get("content-type", "").split(";", 1)[0].strip().lower() or None
                yield response.iter_bytes(CHUNK_BYTES), mime
    else:
        raise AssetTransferError()


def _write_copy(root: Path, chunks, mime: str, kind: str, name: str | None, *, reserve, release) -> CachedAsset:
    asset_id = uuid4().hex
    path = root / (asset_id + ".asset")
    digest, size, prefix = hashlib.sha256(), 0, bytearray()
    try:
        with path.open("xb") as out:
            for chunk in chunks:
                if not chunk:
                    continue
                if size + len(chunk) > MEDIA_BYTES[kind]:
                    raise AssetTransferError()
                reserve(len(chunk))
                size += len(chunk)
                if len(prefix) < 64:
                    prefix.extend(chunk[:64 - len(prefix)])
                digest.update(chunk)
                out.write(chunk)
        verify_mime(mime, prefix)
        return CachedAsset(AssetHeader(asset_id, size, digest.hexdigest(), mime, kind, name), path,
                           written=size, complete=True)
    except BaseException:
        try:
            path.unlink(missing_ok=True)
        except OSError:
            pass
        else:
            release(size)
        raise
