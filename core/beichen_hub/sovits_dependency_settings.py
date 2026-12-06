"""Persist the last explicit SoVITS settings check, not execution authority."""
from __future__ import annotations

import json
import os
import re
import stat
import tempfile
from threading import Lock
from typing import Any

from core.llm_core.local_deploy.sovits_contract import MODES, SovitsPaths, plain

from .local_model_management import LocalModelManagementError


CHECK_SCHEMA_VERSION = 1
_MAX_RECORD_BYTES = 40 * 1024
_MISSING_CODES = {
    "runtime_environment_missing", "runtime_environment_invalid",
    "runtime_program_invalid", "runtime_dependency_missing",
}


def _checked_record(value: Any) -> dict[str, Any]:
    if (type(value) is not dict or set(value) != {"schema_version", "available", "modes", "missing", "code"}
            or type(value["schema_version"]) is not int or value["schema_version"] != CHECK_SCHEMA_VERSION
            or type(value["available"]) is not bool):
        raise ValueError("Invalid SoVITS dependency check record")
    modes, missing, code = value["modes"], value["missing"], value["code"]
    if (type(modes) is not list or len(modes) > len(MODES)
            or any(type(item) is not str or item not in MODES for item in modes)
            or len(set(modes)) != len(modes)
            or type(missing) is not list or len(missing) > 256
            or any(type(item) is not str or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", item) for item in missing)
            or len(set(missing)) != len(missing)):
        raise ValueError("Invalid SoVITS dependency check detail")
    if value["available"]:
        if "cpu_fp32" not in modes or missing or code is not None:
            raise ValueError("Inconsistent successful SoVITS check")
    elif modes or not missing or type(code) is not str or code not in _MISSING_CODES:
        raise ValueError("Inconsistent unsuccessful SoVITS check")
    return value


class SovitsDependencySettings:
    def __init__(self, paths: SovitsPaths) -> None:
        self._paths = paths
        self._checking = Lock()
        self._disk = Lock()

    def _path(self, *, create: bool = False):
        return self._paths.data_directory("models", create=create) / ".deps.json"

    def read(self) -> dict[str, Any] | None:
        with self._disk:
            try:
                path = plain(self._path())
                if not stat.S_ISREG(path.lstat().st_mode):
                    return None
                with path.open("rb") as stream:
                    raw = stream.read(_MAX_RECORD_BYTES + 1)
                return _checked_record(json.loads(raw)) if len(raw) <= _MAX_RECORD_BYTES else None
            except (OSError, ValueError, RecursionError):
                return None

    def check(self) -> dict[str, Any]:
        from core.llm_core.local_deploy.sovits import check_runtime_dependencies
        from core.llm_core.local_deploy.sovits_runtime import SovitsRuntimeError

        if not self._checking.acquire(blocking=False):
            raise LocalModelManagementError("model.dependency_check_busy", "A SoVITS dependency check is already in progress.")
        try:
            try:
                result = check_runtime_dependencies(self._paths)
                record = _checked_record({**result, "schema_version": CHECK_SCHEMA_VERSION})
            except SovitsRuntimeError as error:
                code = {
                    "runtime_probe_timeout": "model.dependency_check_timeout",
                    "runtime_probe_busy": "model.dependency_check_busy",
                }.get(error.code, "model.dependency_check_failed")
                raise LocalModelManagementError(code, "The SoVITS dependency check did not complete.") from error
            except (OSError, TypeError, ValueError, RecursionError) as error:
                raise LocalModelManagementError("model.dependency_check_failed", "The SoVITS dependency check did not complete.") from error
            try:
                self._write(record)
            except (OSError, ValueError) as error:
                raise LocalModelManagementError("model.dependency_check_save_failed", "The dependency check result could not be saved.") from error
            return record
        finally:
            self._checking.release()

    def _write(self, record: dict[str, Any]) -> None:
        with self._disk:
            path = plain(self._path(create=True), missing=True)
            temporary = None
            try:
                with tempfile.NamedTemporaryFile("wb", dir=path.parent, prefix=".deps-", suffix=".tmp", delete=False) as stream:
                    temporary = stream.name
                    stream.write((json.dumps(record, separators=(",", ":")) + "\n").encode("utf-8"))
                    stream.flush()
                    os.fsync(stream.fileno())
                os.replace(temporary, path)
                temporary = None
            finally:
                if temporary is not None:
                    try:
                        os.unlink(temporary)
                    except FileNotFoundError:
                        pass
