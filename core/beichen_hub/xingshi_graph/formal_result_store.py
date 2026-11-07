from __future__ import annotations

import hashlib
import json
import re
import threading
from collections import OrderedDict
from pathlib import Path
from typing import Any, Callable


_SHA256 = re.compile(r"^[0-9a-f]{64}$")
MAX_RESULT_BYTES = 512 * 1024 * 1024


def _bytes(value: Any) -> bytes:
    return json.dumps(value, allow_nan=False, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")


class FormalResultStore:
    """Run-bound manifests and one immutable, shared canonical UTF-8 blob."""

    def __init__(self, directory: Path, lifecycle: Any, write_bytes: Callable[..., None]) -> None:
        self.directory = directory
        self.lifecycle = lifecycle
        self._write_bytes = write_bytes
        self._verified: OrderedDict[str, tuple[int, int, int]] = OrderedDict()
        self._lock = threading.RLock()

    @staticmethod
    def _signature(path: Path) -> tuple[int, int, int]:
        stat = path.stat()
        return stat.st_size, stat.st_mtime_ns, stat.st_ino

    def put(self, binding: dict[str, Any], value: dict[str, Any]) -> dict[str, Any]:
        raw = _bytes(value)
        if len(raw) > MAX_RESULT_BYTES:
            raise ValueError("xingshi.formal.tool_result_size_invalid")
        result_sha256 = hashlib.sha256(raw).hexdigest()
        blob_key = f"content:{result_sha256}"
        blob = self.directory / "tool_results" / "blobs" / f"{result_sha256}.json"
        manifest = {
            "schema_version": 2, "beichen_run_id": binding["beichen_run_id"],
            "result_sha256": result_sha256, "total_bytes": len(raw),
            "blob_key": blob_key,
        }
        manifest_raw = _bytes(manifest)
        manifest_sha256 = hashlib.sha256(manifest_raw).hexdigest()
        manifest_path = self.directory / "tool_results" / "manifests" / f"{manifest_sha256}.json"
        with self.lifecycle.publish(binding, blob_key, "tool_result_blob", (blob,), len(raw), False) as publication:
            self._write_bytes(blob, raw, staging_path=publication.staging_path)
        # Pin the dependency until its usage has been durably attached to the manifest.
        with self.lifecycle.pin(binding, blob_key), self.lifecycle.publish(
            binding, f"manifest:{manifest_sha256}", "tool_result_manifest",
            (manifest_path,), len(manifest_raw), False, dependencies=(blob_key,),
        ) as publication:
            self._write_bytes(manifest_path, manifest_raw, staging_path=publication.staging_path)
        with self._lock:
            self._verified[result_sha256] = self._signature(blob)
            self._verified.move_to_end(result_sha256)
            while len(self._verified) > 128:
                self._verified.popitem(last=False)
        return {
            "schema_version": 2, "result_ref": f"xingshi-formal-result:{manifest_sha256}",
            "result_sha256": result_sha256, "total_bytes": len(raw),
        }

    def manifest(self, run_id: str, result_ref: str) -> tuple[dict[str, Any], str]:
        prefix = "xingshi-formal-result:"
        digest = result_ref.removeprefix(prefix)
        if not result_ref.startswith(prefix) or not _SHA256.fullmatch(digest):
            raise ValueError("xingshi.formal.tool_result_ref_invalid")
        path = self.directory / "tool_results" / "manifests" / f"{digest}.json"
        if not path.is_file():
            path = self.directory / "tool_results" / f"{digest}.json"
        if not path.is_file():
            raise ValueError("xingshi.formal.tool_result_not_found")
        manifest = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(manifest, dict) or hashlib.sha256(_bytes(manifest)).hexdigest() != digest or manifest.get("beichen_run_id") != run_id:
            raise ValueError("xingshi.formal.tool_result_binding_invalid")
        return manifest, digest

    def read_range(
        self, binding: dict[str, Any], result_ref: str, manifest: dict[str, Any],
        manifest_sha256: str, *, byte_start: int, maximum_payload_bytes: int,
    ) -> dict[str, Any]:
        digest = manifest.get("result_sha256")
        total_bytes = manifest.get("total_bytes")
        if (manifest.get("schema_version") != 2 or not isinstance(digest, str)
                or not _SHA256.fullmatch(digest) or not isinstance(total_bytes, int)
                or isinstance(total_bytes, bool) or not 0 <= total_bytes <= MAX_RESULT_BYTES
                or manifest.get("blob_key") != f"content:{digest}"
                or not 0 <= byte_start <= total_bytes):
            raise ValueError("xingshi.formal.tool_result_range_invalid")
        blob = self.directory / "tool_results" / "blobs" / f"{digest}.json"
        with self.lifecycle.pin(binding, f"manifest:{manifest_sha256}"), self.lifecycle.pin(binding, f"content:{digest}"):
            signature = self._signature(blob)
            if signature[0] != total_bytes:
                raise ValueError("xingshi.formal.tool_result_blob_invalid")
            with self._lock:
                known = self._verified.get(digest)
                if known is not None and known != signature:
                    raise ValueError("xingshi.formal.tool_result_blob_invalid")
                if known is None:
                    hasher = hashlib.sha256()
                    with blob.open("rb") as stream:
                        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                            hasher.update(chunk)
                    if hasher.hexdigest() != digest:
                        raise ValueError("xingshi.formal.tool_result_blob_invalid")
                    self._verified[digest] = signature
                    while len(self._verified) > 128:
                        self._verified.popitem(last=False)
                self._verified.move_to_end(digest)
            with blob.open("rb") as stream:
                stream.seek(byte_start)
                raw = stream.read(max(0, maximum_payload_bytes))
            if raw and raw[0] & 0xC0 == 0x80:
                raise ValueError("xingshi.formal.tool_result_utf8_offset_invalid")
            try:
                text = raw.decode("utf-8")
            except UnicodeDecodeError as error:
                if error.end != len(raw) or error.reason != "unexpected end of data":
                    raise ValueError("xingshi.formal.tool_result_blob_invalid") from error
                text = raw[:error.start].decode("utf-8")

        def envelope(chunk: str) -> dict[str, Any]:
            end = byte_start + len(chunk.encode("utf-8"))
            return {
                "schema_version": 2, "result_ref": result_ref, "result_sha256": digest,
                "total_bytes": total_bytes, "byte_start": byte_start,
                "byte_end_exclusive": end, "chunk_text": chunk,
                "complete": True, "content_type": "application/json; charset=utf-8",
                "next_read_request": {"action": "result", "result_ref": result_ref, "byte_start": end}
                if end < total_bytes else None,
            }

        # Size the actual escaped response, not a raw-byte approximation.
        full_range = envelope(text)
        if len(_bytes(full_range)) <= maximum_payload_bytes:
            return full_range
        low, high = 0, len(text)
        while low < high:
            middle = (low + high + 1) // 2
            if len(_bytes(envelope(text[:middle]))) <= maximum_payload_bytes:
                low = middle
            else:
                high = middle - 1
        result = envelope(text[:low])
        if len(_bytes(result)) > maximum_payload_bytes or (low == 0 and byte_start < total_bytes):
            overflow = {"status": "context_budget_exceeded", "threshold_bytes": maximum_payload_bytes}
            if len(_bytes(overflow)) > maximum_payload_bytes:
                raise ValueError("xingshi.formal.tool_result_budget_too_small")
            return overflow
        return result
