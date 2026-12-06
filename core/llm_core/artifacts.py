from __future__ import annotations

import base64
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
import hashlib
import ipaddress
import mimetypes
import socket
import stat
from pathlib import Path
from urllib.parse import urlparse

import httpx

from .contracts import (
    ArtifactPolicy,
    MediaAsset,
    MediaSettings,
    MediaSource,
    MediaSourceType,
)


class ArtifactError(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class OwnedTemporaryOutput:
    path: Path
    device: int
    inode: int

    def release(self) -> None:
        try:
            info = self.path.lstat()
            if stat.S_ISREG(info.st_mode) and (info.st_dev, info.st_ino) == (self.device, self.inode):
                self.path.unlink()
        except OSError:
            pass


_TEMPORARY_OUTPUT = ContextVar("furnace_temporary_output", default=None)


@contextmanager
def own_temporary_outputs(register):
    token = _TEMPORARY_OUTPUT.set(register)
    try:
        yield
    finally:
        _TEMPORARY_OUTPUT.reset(token)


class ArtifactManager:
    def __init__(self, settings: MediaSettings, *, base_dir: str | Path | None = None) -> None:
        self.settings = settings
        self.base_dir = Path(base_dir or Path.cwd()).resolve()
        self.allowed_roots = [
            self._resolve_path(item) for item in self.settings.allowed_local_roots
        ]
        self.artifact_dir = self._resolve_path(self.settings.artifact_dir)
        self.artifact_dir.mkdir(parents=True, exist_ok=True)
        self._private_input_roots: set[Path] = set()

    def add_private_input_root(self, path: Path) -> None:
        if path.resolve(strict=True) != path or path.parent != self.artifact_dir / ".furnace-v1":
            raise ArtifactError("invalid owner media location")
        self._private_input_roots.add(path)

    def mark_temporary_output(self, path: Path) -> None:
        register = _TEMPORARY_OUTPUT.get()
        if register is not None and path.parent == self.artifact_dir:
            info = path.lstat()
            if stat.S_ISREG(info.st_mode):
                register(OwnedTemporaryOutput(path, info.st_dev, info.st_ino))

    def choose_source(
        self,
        asset: MediaAsset,
        supported: set[MediaSourceType] | None = None,
    ) -> MediaSource:
        supported = supported or set(MediaSourceType)
        for source in asset.sources:
            if source.kind not in supported:
                continue
            if source.kind == MediaSourceType.LOCAL_PATH:
                self.validate_local_path(source.value)
            if source.kind == MediaSourceType.BASE64:
                self._validate_base64(source.value)
            return source
        raise ArtifactError(f"no compatible source for asset {asset.asset_id}")

    def to_data_uri(self, source: MediaSource) -> str:
        if source.kind == MediaSourceType.BASE64:
            self._validate_base64(source.value)
            mime = source.mime_type or "application/octet-stream"
            return f"data:{mime};base64,{source.value}"
        if source.kind == MediaSourceType.LOCAL_PATH:
            path = self.validate_local_path(source.value)
            data = path.read_bytes()
            self._validate_size(len(data))
            mime = source.mime_type or mimetypes.guess_type(path.name)[0] or "application/octet-stream"
            return f"data:{mime};base64,{base64.b64encode(data).decode('ascii')}"
        raise ArtifactError(f"cannot convert {source.kind} to data URI")

    def read_bytes(
        self,
        asset: MediaAsset,
        *,
        client: httpx.Client | None = None,
    ) -> tuple[bytes, str, str]:
        source = self.choose_source(
            asset,
            {
                MediaSourceType.LOCAL_PATH,
                MediaSourceType.BASE64,
                MediaSourceType.URL,
            },
        )
        filename = asset.filename or f"{asset.asset_id}.bin"
        if source.kind == MediaSourceType.LOCAL_PATH:
            path = self.validate_local_path(source.value)
            return (
                path.read_bytes(),
                source.mime_type
                or mimetypes.guess_type(path.name)[0]
                or "application/octet-stream",
                asset.filename or path.name,
            )
        if source.kind == MediaSourceType.BASE64:
            self._validate_base64(source.value)
            return (
                base64.b64decode(source.value, validate=True),
                source.mime_type or "application/octet-stream",
                filename,
            )
        if client is None:
            with httpx.Client(follow_redirects=False) as temporary_client:
                data, response_mime, response_name = self._download_url_bytes(
                    source.value,
                    temporary_client,
                )
        else:
            data, response_mime, response_name = self._download_url_bytes(
                source.value,
                client,
            )
        return (
            data,
            source.mime_type or response_mime or "application/octet-stream",
            asset.filename or response_name or filename,
        )

    def materialize(
        self,
        asset: MediaAsset,
        policy: ArtifactPolicy,
        *,
        client: httpx.Client | None = None,
    ) -> MediaAsset:
        if policy == ArtifactPolicy.REFERENCE:
            return asset
        source = self.choose_source(asset)
        if policy == ArtifactPolicy.AUTO and not source.temporary:
            return asset
        if policy == ArtifactPolicy.INLINE:
            inline = self._inline_source(source, client=client)
            return asset.model_copy(update={"sources": [inline, *asset.sources]})
        if policy in {ArtifactPolicy.AUTO, ArtifactPolicy.DOWNLOAD}:
            local = self._download_source(asset, source, client=client)
            return asset.model_copy(update={"sources": [local, *asset.sources]})
        return asset

    def validate_local_path(self, value: str) -> Path:
        path = self._resolve_path(value)
        if not (path.parent in self._private_input_roots or
                any(path == root or root in path.parents for root in self.allowed_roots)):
            raise ArtifactError(f"local path is outside allowed roots: {path}")
        if not path.is_file():
            raise ArtifactError(f"local media file not found: {path}")
        return path

    def _inline_source(
        self,
        source: MediaSource,
        *,
        client: httpx.Client | None,
    ) -> MediaSource:
        if source.kind == MediaSourceType.BASE64:
            self._validate_base64(source.value)
            return source
        if source.kind == MediaSourceType.LOCAL_PATH:
            path = self.validate_local_path(source.value)
            data = path.read_bytes()
            mime = source.mime_type or mimetypes.guess_type(path.name)[0]
        elif source.kind == MediaSourceType.URL:
            if client is None:
                with httpx.Client(follow_redirects=False) as temporary_client:
                    data, mime, _ = self._download_url_bytes(
                        source.value,
                        temporary_client,
                    )
            else:
                data, mime, _ = self._download_url_bytes(
                    source.value,
                    client,
                )
            mime = source.mime_type or mime
        else:
            raise ArtifactError(f"cannot inline source type {source.kind}")
        self._validate_size(len(data))
        return MediaSource(
            kind=MediaSourceType.BASE64,
            value=base64.b64encode(data).decode("ascii"),
            mime_type=mime,
        )

    def _download_source(
        self,
        asset: MediaAsset,
        source: MediaSource,
        *,
        client: httpx.Client | None,
    ) -> MediaSource:
        if source.kind == MediaSourceType.LOCAL_PATH:
            return source
        if source.kind == MediaSourceType.BASE64:
            data = base64.b64decode(source.value, validate=True)
            self._validate_size(len(data))
            suffix = mimetypes.guess_extension(source.mime_type or "") or ".bin"
            mime_type = source.mime_type
        elif source.kind == MediaSourceType.URL:
            if client is None:
                with httpx.Client(follow_redirects=False) as temporary_client:
                    data, response_mime, response_name = self._download_url_bytes(
                        source.value,
                        temporary_client,
                    )
            else:
                data, response_mime, response_name = self._download_url_bytes(
                    source.value,
                    client,
                )
            mime_type = source.mime_type or response_mime
            suffix = (
                Path(response_name).suffix
                or mimetypes.guess_extension((mime_type or "").split(";", 1)[0])
                or ".bin"
            )
        else:
            raise ArtifactError(f"cannot download source type {source.kind}")
        target = self._artifact_target(asset.asset_id, suffix)
        target.write_bytes(data)
        self.mark_temporary_output(target)
        return MediaSource(
            kind=MediaSourceType.LOCAL_PATH,
            value=str(target),
            mime_type=mime_type,
        )

    def _download_url_bytes(
        self,
        value: str,
        client: httpx.Client,
    ) -> tuple[bytes, str | None, str]:
        self._validate_remote_url(value)
        with client.stream(
            "GET",
            value,
            timeout=self.settings.download_timeout_seconds,
            follow_redirects=False,
        ) as response:
            response.raise_for_status()
            self._validate_remote_url(str(response.url))
            content_length = response.headers.get("content-length")
            if content_length is not None:
                normalized_length = content_length.strip()
                if not normalized_length.isascii() or not normalized_length.isdecimal():
                    raise ArtifactError("invalid remote content length")
                self._validate_size(int(normalized_length))
            data = bytearray()
            for chunk in response.iter_bytes():
                data.extend(chunk)
                self._validate_size(len(data))
            filename = Path(urlparse(str(response.url)).path).name
            return (
                bytes(data),
                response.headers.get("content-type"),
                filename,
            )

    @staticmethod
    def _validate_remote_url(value: str) -> None:
        parsed = urlparse(value)
        hostname = parsed.hostname
        if parsed.scheme not in {"http", "https"} or not hostname:
            raise ArtifactError("remote media URL must use http or https")
        normalized = hostname.rstrip(".").lower()
        if normalized == "localhost" or normalized.endswith(".localhost"):
            raise ArtifactError("remote media URL targets a local host")
        try:
            addresses = [ipaddress.ip_address(normalized)]
        except ValueError:
            try:
                addresses = [
                    ipaddress.ip_address(item[4][0])
                    for item in socket.getaddrinfo(
                        normalized,
                        parsed.port or (443 if parsed.scheme == "https" else 80),
                        type=socket.SOCK_STREAM,
                    )
                ]
            except OSError as exc:
                raise ArtifactError("remote media host could not be resolved") from exc
        if not addresses or any(not address.is_global for address in addresses):
            raise ArtifactError("remote media URL targets a non-public address")

    def _artifact_target(self, asset_id: str, suffix: str) -> Path:
        safe_asset_id = asset_id
        if (
            not 1 <= len(safe_asset_id) <= 128
            or not safe_asset_id.isascii()
            or any(
                not (character.isalnum() or character in "-_")
                for character in safe_asset_id
            )
        ):
            safe_asset_id = f"artifact-{hashlib.sha256(asset_id.encode('utf-8')).hexdigest()}"
        safe_suffix = suffix.lower()
        if (
            not 2 <= len(safe_suffix) <= 16
            or not safe_suffix.startswith(".")
            or not safe_suffix[1:].isascii()
            or not safe_suffix[1:].isalnum()
        ):
            safe_suffix = ".bin"
        return self.artifact_dir / f"{safe_asset_id}{safe_suffix}"

    def _resolve_path(self, value: str) -> Path:
        path = Path(value)
        if not path.is_absolute():
            path = self.base_dir / path
        return path.resolve()

    def _validate_base64(self, value: str) -> None:
        try:
            decoded = base64.b64decode(value, validate=True)
        except ValueError as exc:
            raise ArtifactError("invalid base64 media source") from exc
        self._validate_size(len(decoded))

    def _validate_size(self, size: int) -> None:
        if size < 0:
            raise ArtifactError("media size cannot be negative")
        if size > self.settings.max_inline_bytes:
            raise ArtifactError(
                f"inline media exceeds limit: {size} > {self.settings.max_inline_bytes}"
            )
