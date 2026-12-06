"""Exact source ownership for chart producers; this module never owns delivery."""

from __future__ import annotations

from collections.abc import Callable
from copy import deepcopy
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
import re
import secrets
import stat
from typing import Any
from uuid import uuid4
import warnings

from PIL import Image, UnidentifiedImageError

from ..contracts import AttachmentReference
from ..errors import HubRuntimeError


MAX_IMAGE_BYTES = 32 * 1024 * 1024
MAX_IMAGE_EDGE = 16_384
MAX_IMAGE_PIXELS = 64 * 1024 * 1024
DEFAULT_SOURCE_RETENTION_MS = 7 * 24 * 60 * 60 * 1000
_MANIFEST_NAME = ".chart-sources.v1.json"
_OWNER = "beichen.data_chart.sources.v1"
_MANIFEST_LIMIT = 32 * 1024 * 1024
_SHA = re.compile(r"[0-9a-f]{64}")
EXTERNAL_CHART_SCOPE = re.compile(r"external-sequence:[0-9a-f]{64}")
EXTERNAL_CHART_EXECUTION = re.compile(r"external-sequence:[0-9a-f]{32}")
_EXTERNAL_LIFECYCLE_NAME = ".external-source-lifecycle.v1.json"
_EXTERNAL_LIFECYCLE_VERSION = 1
_EXTERNAL_LIFECYCLE_LIMIT = 64 * 1024
_EXTERNAL_SESSION = re.compile(r"[a-z][a-z0-9_-]{0,63}")
_EXTERNAL_SOURCE_PATH = re.compile(
    r"disclosure\.jsonl|sessions/[a-z][a-z0-9_-]{0,63}\.json"
    r"|outputs/[a-z][a-z0-9_-]{0,63}/[a-z][a-z0-9_-]{0,79}(?:\.png|\.receipt\.json)"
)


def owned_path(root: Path, relative: str) -> Path:
    if (not isinstance(relative, str) or not relative or "\\" in relative
            or ":" in relative or any(part in {"", ".", ".."} for part in relative.split("/"))):
        raise HubRuntimeError("data_chart.invalid_output", "The chart output reference is invalid.")
    child = Path(relative)
    if child.is_absolute():
        raise HubRuntimeError("data_chart.invalid_output", "The chart output reference is invalid.")
    target = root / child
    cursor = root
    for part in (None, *child.parts):
        if part is not None:
            cursor /= part
        try:
            info = cursor.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
            raise HubRuntimeError("data_chart.unsafe_path", "Chart paths must not traverse links.")
        if stat.S_ISREG(info.st_mode) and info.st_nlink != 1:
            raise HubRuntimeError("data_chart.unsafe_path", "Chart files must not have hard links.")
    return target


def _json_object(pairs: list[tuple[str, Any]]) -> dict:
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate ownership field")
        value[key] = item
    return value


def _read(path: Path, limit: int) -> bytes:
    before = path.lstat()
    if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1
            or getattr(before, "st_file_attributes", 0) & 0x400 or before.st_size > limit):
        raise ValueError("unsafe ownership file")
    with path.open("rb") as source:
        data = source.read(limit + 1)
    after = path.lstat()
    if (_identity(before) != _identity(after) or len(data) != before.st_size or len(data) > limit
            or after.st_nlink != 1 or not stat.S_ISREG(after.st_mode)
            or getattr(after, "st_file_attributes", 0) & 0x400):
        raise ValueError("ownership file changed")
    return data


def _identity(info: os.stat_result) -> tuple[int, int, int, int]:
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns


def _fingerprint(path: Path) -> dict:
    info = path.lstat()
    data = _read(path, MAX_IMAGE_BYTES if path.suffix == ".png" else _MANIFEST_LIMIT)
    return {"sha256": sha256(data).hexdigest(), "size_bytes": len(data),
            "file_id": [info.st_dev, info.st_ino]}


def _write_ownership(work: Path, name: str, state: dict, limit: int, *, create: bool = False) -> None:
    data = json.dumps(state, ensure_ascii=False, sort_keys=True, separators=(",", ":"),
                      allow_nan=False).encode("utf-8")
    if len(data) > limit:
        raise HubRuntimeError("data_chart.source_limit", "The chart source ownership record is full.")
    path = owned_path(work, name)
    temporary = path if create else owned_path(work, f"{name}.{uuid4().hex}.next")
    descriptor = os.open(temporary, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    try:
        with os.fdopen(descriptor, "wb") as file:
            file.write(data)
            file.flush()
            os.fsync(file.fileno())
        if not create:
            os.replace(temporary, owned_path(work, name))
    finally:
        if not create:
            temporary.unlink(missing_ok=True)


class ExternalChartSourceLifecycle:
    """Durable external source holds; no results or independent delivery authority."""

    def __init__(self, work: Path) -> None:
        self.work = work
        path = owned_path(work, _EXTERNAL_LIFECYCLE_NAME)
        try:
            state = json.loads(_read(path, _EXTERNAL_LIFECYCLE_LIMIT), object_pairs_hook=_json_object)
            if (not isinstance(state, dict) or set(state) != {"version", "scope", "last_used_at_unix_ms", "pending"}
                    or type(state["version"]) is not int or state["version"] != _EXTERNAL_LIFECYCLE_VERSION
                    or state["scope"] != work.name or _SHA.fullmatch(work.name) is None
                    or type(state["last_used_at_unix_ms"]) is not int or state["last_used_at_unix_ms"] < 1
                    or not isinstance(state["pending"], list)
                    or any(not isinstance(item, str) or EXTERNAL_CHART_EXECUTION.fullmatch(item) is None
                           for item in state["pending"])
                    or state["pending"] != sorted(set(state["pending"]))):
                raise ValueError("invalid external chart lifecycle")
        except FileNotFoundError:
            state = None
        except (OSError, TypeError, ValueError, RecursionError) as error:
            raise HubRuntimeError("data_chart.source_conflict", "The external chart source lifecycle is invalid.") from error
        self.state = state

    def admit(self, execution_ref: str, now_ms: int) -> None:
        pending = [] if self.state is None else self.state["pending"]
        if EXTERNAL_CHART_EXECUTION.fullmatch(execution_ref) is None or execution_ref in pending:
            raise HubRuntimeError("data_chart.source_conflict", "The external chart source hold already exists or is invalid.")
        self._save(now_ms if self.state is None else self.state["last_used_at_unix_ms"],
                   sorted([*pending, execution_ref]))

    def settle(self, execution_ref: str, now_ms: int, *, used: bool) -> None:
        if self.state is None or execution_ref not in self.state["pending"]:
            raise HubRuntimeError("data_chart.source_conflict", "The original external chart source hold is unavailable.")
        self._save(now_ms if used else self.state["last_used_at_unix_ms"],
                   [item for item in self.state["pending"] if item != execution_ref])

    def _save(self, now_ms: int, pending: list[str]) -> None:
        if type(now_ms) is not int or now_ms < 1:
            raise ValueError("invalid external chart lifecycle clock")
        previous = 0 if self.state is None else self.state["last_used_at_unix_ms"]
        state = {"version": _EXTERNAL_LIFECYCLE_VERSION, "scope": self.work.name,
                 "last_used_at_unix_ms": max(now_ms, previous), "pending": pending}
        _write_ownership(self.work, _EXTERNAL_LIFECYCLE_NAME, state, _EXTERNAL_LIFECYCLE_LIMIT,
                         create=self.state is None)
        self.state = state


class ChartSourceRegistry:
    """One run's exact producer manifest, not a lease or a delivery journal.

    The caller holds the service's original execution lock while mutating this
    manifest. Releasability is supplied by the existing Run/recovery owners.
    """

    def __init__(self, work: Path, run_id: str | None = None, *, now_ms: int, create: bool = False) -> None:
        self.work = work
        self.path = owned_path(work, _MANIFEST_NAME)
        loaded = None
        if self.path.exists():
            try:
                loaded = json.loads(_read(self.path, _MANIFEST_LIMIT), object_pairs_hook=_json_object)
                if run_id is None and isinstance(loaded, dict):
                    run_id = loaded.get("run_id")
            except (OSError, TypeError, ValueError, RecursionError) as error:
                raise HubRuntimeError("data_chart.source_conflict", "The existing chart producer record is invalid.") from error
        if not isinstance(run_id, str) or not 1 <= len(run_id) <= 128:
            raise HubRuntimeError("data_chart.source_scope_invalid", "The chart producer scope is invalid.")
        self.run_id = run_id
        scope = sha256(run_id.encode("utf-8")).hexdigest()
        if work.name != scope or type(now_ms) is not int or now_ms < 1:
            raise HubRuntimeError("data_chart.source_scope_invalid", "The chart producer scope is invalid.")
        if not self.path.exists():
            if not create:
                raise FileNotFoundError(self.path)
            # Historical unregistered bytes may be read, but are never adopted
            # for deletion merely because a new process entered their scope.
            owner_files = {".execute.lock"}
            if EXTERNAL_CHART_SCOPE.fullmatch(run_id) is not None:
                owner_files.add(_EXTERNAL_LIFECYCLE_NAME)
            legacy = any(item.name not in owner_files for item in work.iterdir())
            self.state = {"version": 1, "owner": _OWNER, "run_id": run_id, "scope": scope,
                          "created_at_unix_ms": now_ms, "released_at_unix_ms": None,
                          "legacy": legacy, "retired": False, "files": {}, "images": {}, "operations": {},
                          "uncertain": {}}
            self._save(create=True)
        else:
            try:
                self.state = loaded
                expected = {"version", "owner", "run_id", "scope", "created_at_unix_ms", "released_at_unix_ms",
                            "legacy", "retired", "files", "images", "operations", "uncertain"}
                if (not isinstance(self.state, dict) or set(self.state) != expected
                        or type(self.state["version"]) is not int or self.state["version"] != 1
                        or self.state["owner"] != _OWNER or self.state["run_id"] != run_id
                        or self.state["scope"] != scope or type(self.state["legacy"]) is not bool
                        or type(self.state["retired"]) is not bool
                        or type(self.state["created_at_unix_ms"]) is not int
                        or self.state["created_at_unix_ms"] < 1
                        or self.state["released_at_unix_ms"] is not None and (
                            type(self.state["released_at_unix_ms"]) is not int or self.state["released_at_unix_ms"] < 1)
                        or any(not isinstance(self.state[key], dict) for key in ("files", "images", "operations", "uncertain"))
                        or any(not isinstance(key, str) or not isinstance(item, str) or _SHA.fullmatch(item) is None
                               for key, item in self.state["uncertain"].items())):
                    raise ValueError("ownership mismatch")
                for relative, record in self.state["files"].items():
                    owned_path(work, relative)
                    if (not isinstance(record, dict) or set(record) != {"sha256", "size_bytes", "file_id"}
                            or not isinstance(record["sha256"], str) or _SHA.fullmatch(record["sha256"]) is None
                            or type(record["size_bytes"]) is not int or record["size_bytes"] < 0
                            or not isinstance(record["file_id"], list) or len(record["file_id"]) != 2
                            or any(type(item) is not int for item in record["file_id"])):
                        raise ValueError("ownership file mismatch")
                for relative, record in self.state["images"].items():
                    if (relative not in self.state["files"] or not isinstance(record, dict)
                            or set(record) != {"chart_id", "request_id", "tool_execution_id", "attachment", "retention"}
                            or not isinstance(record["chart_id"], str) or not isinstance(record["request_id"], str)
                            or _SHA.fullmatch(record["request_id"]) is None
                            or record["tool_execution_id"] is not None and not isinstance(record["tool_execution_id"], str)
                            or not isinstance(record["attachment"], dict)
                            or record["retention"] is not None and not isinstance(record["retention"], dict)):
                        raise ValueError("ownership image mismatch")
                    attachment = AttachmentReference.model_validate(record["attachment"])
                    metadata = attachment.metadata
                    if (re.fullmatch(r"[a-z][a-z0-9_-]{0,79}", record["chart_id"]) is None
                            or attachment.media_type != "image" or attachment.mime_type != "image/png"
                            or attachment.filename != f"{record['chart_id']}-{attachment.attachment_id[4:]}.png"
                            or attachment.size_bytes != self.state["files"][relative]["size_bytes"]
                            or metadata.get("sha256") != self.state["files"][relative]["sha256"]
                            or metadata.get("producer") != "beichen.data_chart"
                            or metadata.get("chart_id") != record["chart_id"]
                            or any(type(metadata.get(key)) is not int or metadata[key] < 1 for key in ("width", "height"))
                            or max(metadata["width"], metadata["height"]) > MAX_IMAGE_EDGE
                            or metadata["width"] * metadata["height"] > MAX_IMAGE_PIXELS
                            or type(metadata.get("animated")) is not bool
                            or len(attachment.locators) != 1 or attachment.locators[0].kind != "local_path"
                            or attachment.locators[0].temporary is not True):
                        raise ValueError("ownership attachment mismatch")
                    retention = record["retention"]
                    if retention is not None and (
                            set(retention) != {"version", "kind", "run_id", "tool_execution_id", "request_id", "snapshot_id", "attachment_id", "sha256"}
                            or type(retention["version"]) is not int or retention["version"] != 2
                            or retention["kind"] != "generated_chart" or retention["run_id"] != run_id
                            or retention["tool_execution_id"] != record["tool_execution_id"]
                            or retention["request_id"] != record["request_id"]
                            or retention["attachment_id"] != attachment.attachment_id
                            or retention["sha256"] != metadata["sha256"]
                            or not isinstance(retention["snapshot_id"], str)
                            or re.fullmatch(r"[0-9a-f]{32}", retention["snapshot_id"]) is None):
                        raise ValueError("ownership retention mismatch")
                for execution_id, operation in self.state["operations"].items():
                    if (not isinstance(execution_id, str) or not 1 <= len(execution_id) <= 128
                            or not isinstance(operation, dict) or set(operation) != {"fingerprint", "output"}
                            or not isinstance(operation["fingerprint"], str) or _SHA.fullmatch(operation["fingerprint"]) is None
                            or not isinstance(operation["output"], dict)):
                        raise ValueError("ownership execution mismatch")
            except (OSError, TypeError, ValueError, RecursionError) as error:
                raise HubRuntimeError("data_chart.source_conflict", "The existing chart producer record is not owned by this run.") from error

    def _save(self, *, create: bool = False) -> None:
        _write_ownership(self.work, _MANIFEST_NAME, self.state, _MANIFEST_LIMIT, create=create)

    def _require_live(self) -> None:
        if self.state["retired"]:
            raise HubRuntimeError("data_chart.source_retired", "This chart producer's temporary sources have expired.")

    def observe_files(self, relatives: list[str]) -> None:
        self._require_live()
        for relative in relatives:
            path = owned_path(self.work, relative)
            if path.exists():
                self.state["files"][relative] = _fingerprint(path)
        self._save()

    def require_unchanged(self) -> None:
        self._require_live()
        try:
            for relative, fingerprint in self.state["files"].items():
                if _fingerprint(owned_path(self.work, relative)) != fingerprint:
                    raise ValueError("source changed")
        except (OSError, ValueError, HubRuntimeError) as error:
            raise HubRuntimeError("data_chart.source_conflict", "A registered chart source changed outside its producer.") from error

    def resume_completed(self, execution_id: str | None, fingerprint: str) -> dict | None:
        self._require_live()
        if execution_id is not None and execution_id in self.state["uncertain"]:
            raise HubRuntimeError("data_chart.execution_uncertain", "The original chart process has no confirmed output; it will not be replayed.")
        previous = self.state["operations"].get(execution_id) if execution_id is not None else None
        if previous is None:
            return None
        if (not isinstance(previous, dict) or set(previous) != {"fingerprint", "output"}
                or previous["fingerprint"] != fingerprint or not isinstance(previous["output"], dict)):
            raise HubRuntimeError("data_chart.source_conflict", "The original chart tool execution has a different request.")
        return deepcopy(previous["output"])

    def begin_execution(self, execution_id: str | None, fingerprint: str) -> str:
        self._require_live()
        token = execution_id if execution_id is not None else "unbound_" + uuid4().hex
        if token in self.state["uncertain"]:
            raise HubRuntimeError("data_chart.execution_uncertain", "The original chart process has no confirmed output; it will not be replayed.")
        self.state["uncertain"][token] = fingerprint
        self._save()
        return token

    def completed(self, execution_id: str | None, fingerprint: str, output: dict,
                  *, operation_token: str | None = None) -> None:
        self._require_live()
        if execution_id is not None:
            self.state["operations"][execution_id] = {"fingerprint": fingerprint, "output": deepcopy(output)}
        self.state["uncertain"].pop(operation_token or execution_id, None)
        self._save()

    def image(self, relative: str, chart_id: str, metadata: dict, tool_execution_id: str | None) -> dict:
        self._require_live()
        path = owned_path(self.work, relative)
        record = self.state["images"].get(relative)
        if record is not None:
            old = record["attachment"]
            if (record["chart_id"] != chart_id or old.get("size_bytes") != metadata["size_bytes"]
                    or any(old.get("metadata", {}).get(key) != metadata[key]
                           for key in ("sha256", "width", "height", "animated"))
                    or self.state["files"][relative] != _fingerprint(path)):
                raise HubRuntimeError("data_chart.source_conflict", "The registered chart source or its identity has changed.")
            return deepcopy(record)
        attachment_id = "att_" + uuid4().hex
        attachment = {"attachment_id": attachment_id, "media_type": "image",
                      "filename": f"{chart_id}-{attachment_id[4:]}.png",
                      "mime_type": "image/png", "size_bytes": metadata["size_bytes"],
                      "locators": [{"kind": "local_path", "value": str(path), "temporary": True}],
                      "metadata": {"producer": "beichen.data_chart", "chart_id": chart_id,
                                   **{key: metadata[key] for key in ("sha256", "width", "height", "animated")}}}
        record = {"chart_id": chart_id, "request_id": secrets.token_hex(32),
                  "tool_execution_id": tool_execution_id, "attachment": attachment, "retention": None}
        fingerprint = _fingerprint(path)
        if fingerprint["sha256"] != metadata["sha256"] or fingerprint["size_bytes"] != metadata["size_bytes"]:
            raise HubRuntimeError("data_chart.image_changed", "The chart source changed before its producer registered it.")
        self.state["files"][relative] = fingerprint
        self.state["images"][relative] = record
        self._save()
        return deepcopy(record)

    def materialized(self, relative: str, attachment: dict, retention: dict) -> None:
        self._require_live()
        record = self.state["images"][relative]
        if record["attachment"]["attachment_id"] != attachment.get("attachment_id"):
            raise HubRuntimeError("data_chart.source_conflict", "The original chart attachment identity cannot be replaced.")
        if record["retention"] is not None:
            if record["retention"] != retention or record["attachment"] != attachment:
                raise HubRuntimeError("data_chart.source_conflict", "The original chart source hold cannot be replaced.")
            return
        record["attachment"], record["retention"] = deepcopy(attachment), deepcopy(retention)
        self._save()

    def owns_retention(self, payload: dict) -> bool:
        return any(record["retention"] == payload for record in self.state["images"].values())

    def owns_attachment(self, attachment: dict) -> bool:
        return any(record["retention"] is not None and record["attachment"] == attachment
                   for record in self.state["images"].values())

    def _external_sources_owned(self) -> bool:
        return (EXTERNAL_CHART_SCOPE.fullmatch(self.run_id) is not None
                and not self.state["legacy"] and not self.state["uncertain"]
                and all(_EXTERNAL_SOURCE_PATH.fullmatch(relative) is not None for relative in self.state["files"])
                and all(record["retention"] is None for record in self.state["images"].values()))

    def maintain_external(self, lifecycle: ExternalChartSourceLifecycle, *, now_ms: int, retention_ms: int) -> dict:
        if (lifecycle.work != self.work or lifecycle.state is None or lifecycle.state["pending"]
                or not self._external_sources_owned()):
            return {"status": "protected", "removed": 0}
        last_use = lifecycle.state["last_used_at_unix_ms"]
        if not self.state["retired"] and now_ms < last_use + retention_ms:
            return {"status": "waiting", "removed": 0}
        if self.state["retired"] and self.state["released_at_unix_ms"] is None:
            return {"status": "protected", "removed": 0}
        released_at = self.state["released_at_unix_ms"] if self.state["retired"] else last_use
        return self._retire_sources(now_ms=now_ms, retention_ms=retention_ms, released_at=released_at)

    def reopen_external(self, *, now_ms: int, action: str, session: str) -> None:
        if not self.state["retired"]:
            return
        if (action != "navigate" or not isinstance(session, str) or _EXTERNAL_SESSION.fullmatch(session) is None
                or not self._external_sources_owned()
                or any(owned_path(self.work, relative).exists() for relative in self.state["files"])
                or any(owned_path(self.work, relative).exists() for relative in (
                    "disclosure.jsonl", f"sessions/{session}.json"))):
            self._require_live()
        # Only a new navigation can start an empty renderer generation. The
        # Sequence invocation journal still rejects replays of the old calls.
        self.state.update(created_at_unix_ms=now_ms, released_at_unix_ms=None, retired=False,
                          files={}, images={}, operations={})
        self._save()

    def maintain(self, releasable: Callable[[str], bool], *, now_ms: int,
                 retention_ms: int = DEFAULT_SOURCE_RETENTION_MS, native_required: bool = True) -> dict:
        if type(retention_ms) is not int or retention_ms < 1 or type(now_ms) is not int or now_ms < 1:
            raise ValueError("invalid chart source retention policy")
        if (EXTERNAL_CHART_SCOPE.fullmatch(self.run_id) is not None or self.state["legacy"]
                or self.state["uncertain"] or native_required and any(
                    record["retention"] is None for record in self.state["images"].values())):
            return {"status": "protected", "removed": 0}
        try:
            if releasable(self.run_id) is not True:
                return {"status": "protected", "removed": 0}
        except Exception:
            return {"status": "protected", "removed": 0}
        return self._retire_sources(now_ms=now_ms, retention_ms=retention_ms,
                                    released_at=self.state["released_at_unix_ms"] or now_ms)

    def _retire_sources(self, *, now_ms: int, retention_ms: int, released_at: int) -> dict:
        try:
            paths = []
            for relative, fingerprint in self.state["files"].items():
                path = owned_path(self.work, relative)
                if path.exists():
                    if _fingerprint(path) != fingerprint:
                        return {"status": "protected", "removed": 0}
                    paths.append(path)
        except Exception:
            return {"status": "protected", "removed": 0}
        if self.state["released_at_unix_ms"] != released_at:
            self.state["released_at_unix_ms"] = released_at
            self._save()
        if now_ms < released_at + retention_ms:
            return {"status": "waiting", "removed": 0}
        # Retire before unlinking. A crash cannot turn an expired execution into
        # a fresh render or refresh the original producer's retention window.
        if not self.state["retired"]:
            self.state["retired"] = True
            self.state["operations"].clear()
            self._save()
        removed = 0
        for path in paths:
            try:
                relative = path.relative_to(self.work).as_posix()
                if _fingerprint(owned_path(self.work, relative)) == self.state["files"][relative]:
                    path.unlink()
                    removed += 1
            except (OSError, ValueError, HubRuntimeError):
                continue
        return {"status": "retired", "removed": removed}


def inspect_png(path: Path) -> dict:
    """Read and decode the exact bounded source, without conversion or resizing."""
    try:
        before = path.lstat()
        if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1
                or getattr(before, "st_file_attributes", 0) & 0x400):
            raise HubRuntimeError("data_chart.unsafe_path", "Chart images must be regular files without links.")
        if not 0 < before.st_size <= MAX_IMAGE_BYTES:
            raise HubRuntimeError("data_chart.image_limit", "The chart image exceeds the conversation image budget.")
        with path.open("rb") as stream:
            data = stream.read(MAX_IMAGE_BYTES + 1)
        after = path.lstat()
        if ((before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
                != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
                or len(data) != before.st_size or after.st_nlink != 1
                or not stat.S_ISREG(after.st_mode) or getattr(after, "st_file_attributes", 0) & 0x400):
            raise HubRuntimeError("data_chart.image_changed", "The chart image changed while it was inspected.")
        if not data.startswith(b"\x89PNG\r\n\x1a\n"):
            raise ValueError("not PNG")
        with warnings.catch_warnings():
            warnings.simplefilter("error", Image.DecompressionBombWarning)
            with Image.open(BytesIO(data)) as image:
                width, height = image.size
                if (image.format != "PNG" or min(width, height) < 1
                        or max(width, height) > MAX_IMAGE_EDGE
                        or width * height > MAX_IMAGE_PIXELS):
                    raise HubRuntimeError("data_chart.image_limit", "The chart image exceeds the conversation image budget.")
                image.verify()
            with Image.open(BytesIO(data)) as image:
                frames = getattr(image, "n_frames", 1)
                if type(frames) is not int or not 1 <= frames <= 200:
                    raise HubRuntimeError("data_chart.image_limit", "The chart animation exceeds the conversation image budget.")
                pixels = 0
                for index in range(frames):
                    image.seek(index)
                    if (min(image.size) < 1 or max(image.size) > MAX_IMAGE_EDGE
                            or (pixels := pixels + image.width * image.height) > MAX_IMAGE_PIXELS):
                        raise HubRuntimeError("data_chart.image_limit", "The chart image exceeds the conversation image budget.")
                    image.load()
        return {"sha256": sha256(data).hexdigest(), "width": width, "height": height,
                "animated": frames > 1, "size_bytes": len(data)}
    except HubRuntimeError:
        raise
    except FileNotFoundError as error:
        raise HubRuntimeError("data_chart.missing_image", "The rendered chart image is missing.") from error
    except (OSError, EOFError, SyntaxError, ValueError, UnidentifiedImageError,
            Image.DecompressionBombError, Image.DecompressionBombWarning) as error:
        raise HubRuntimeError("data_chart.invalid_image", "The chart output is not a complete valid PNG.") from error
