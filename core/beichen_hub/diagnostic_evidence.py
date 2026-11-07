from __future__ import annotations

import hashlib
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from types import TracebackType
from typing import Callable


_DIAGNOSTIC_CODE = re.compile(r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")
_COMPONENT = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
_EXCEPTION_TYPE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$")
_FUNCTION = re.compile(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$")
_MODULE_BASENAME = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_-]{0,122}\.py$")
_LOWER_HEX_64 = re.compile(r"^[0-9a-f]{64}$")
_FIRST_PARTY_NAMESPACE = "core.beichen_hub"
_MAX_EXCEPTION_CHAIN_DEPTH = 16
_MAX_TRACEBACK_FRAMES = 64
_FINGERPRINT_FRAME_LIMIT = 8
_ATTRIBUTE_READ_FAILED = object()


@dataclass(frozen=True, slots=True)
class SafeTracebackOrigin:
    module_basename: str
    function: str
    line: int


@dataclass(frozen=True, slots=True)
class SafeExceptionEvidence:
    diagnostic_code: str | None
    component_name: str | None
    stage_id: str | None
    logical_path: str | None
    exception_type: str | None
    os_error: int | None
    sqlite_error_name: str | None
    diagnostic_stack_fingerprint: str | None
    origin: SafeTracebackOrigin | None
    incomplete: bool


def collect_safe_exception_evidence(
    exc: BaseException,
    *,
    fallback_diagnostic_code: str | None = None,
) -> SafeExceptionEvidence:
    fallback = (
        fallback_diagnostic_code
        if valid_safe_diagnostic_code(fallback_diagnostic_code)
        else None
    )
    try:
        return _collect_safe_exception_evidence(
            exc,
            fallback_diagnostic_code=fallback,
        )
    except BaseException:
        return SafeExceptionEvidence(
            diagnostic_code=fallback,
            component_name=None,
            stage_id=None,
            logical_path=None,
            exception_type=None,
            os_error=None,
            sqlite_error_name=None,
            diagnostic_stack_fingerprint=None,
            origin=None,
            incomplete=True,
        )


def _collect_safe_exception_evidence(
    exc: BaseException,
    *,
    fallback_diagnostic_code: str | None,
) -> SafeExceptionEvidence:
    chain, chain_truncated = _bounded_exception_chain(exc)
    deepest = chain[-1]
    diagnostic_code = fallback_diagnostic_code
    attribute_read_failed = False
    for linked in reversed(chain):
        for attribute in ("beichen_diagnostic_code", "code"):
            candidate = _safe_attribute(linked, attribute)
            if candidate is _ATTRIBUTE_READ_FAILED:
                attribute_read_failed = True
                continue
            if valid_safe_diagnostic_code(candidate):
                diagnostic_code = candidate
                break
        else:
            continue
        break

    component_name, component_failed = _first_safe_attribute(
        chain,
        "beichen_start_component",
        valid_safe_component,
    )
    stage_id, stage_failed = _first_safe_attribute(
        chain,
        "beichen_failure_stage",
        valid_safe_diagnostic_code,
    )
    logical_path, path_failed = _first_safe_attribute(
        chain,
        "beichen_logical_path",
        valid_safe_logical_path,
    )
    attribute_read_failed = (
        attribute_read_failed or component_failed or stage_failed or path_failed
    )
    if logical_path is not None:
        logical_path = logical_path.replace("\\", "/")

    exception_name = type(deepest).__name__
    exception_type = (
        exception_name if valid_safe_exception_type(exception_name) else None
    )
    errno = _safe_attribute(deepest, "errno")
    if errno is _ATTRIBUTE_READ_FAILED:
        attribute_read_failed = True
        errno = None
    os_error = errno if isinstance(errno, int) else None
    sqlite_name = _safe_attribute(deepest, "sqlite_errorname")
    if sqlite_name is _ATTRIBUTE_READ_FAILED:
        attribute_read_failed = True
        sqlite_name = None
    sqlite_error_name = sqlite_name if isinstance(sqlite_name, str) else None

    frames, traceback_truncated = _bounded_traceback_frames(deepest.__traceback__)
    stable_frames = [
        f"{Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_frame.f_code.co_name}"
        for frame in frames[-_FINGERPRINT_FRAME_LIMIT:]
    ]
    fingerprint = (
        hashlib.sha256("\n".join(stable_frames).encode("utf-8")).hexdigest()
        if stable_frames
        else None
    )
    if fingerprint is not None and _LOWER_HEX_64.fullmatch(fingerprint) is None:
        fingerprint = None
    origin = next(
        (
            candidate
            for frame in reversed(frames)
            if (candidate := _first_party_origin(frame)) is not None
        ),
        None,
    )
    return SafeExceptionEvidence(
        diagnostic_code=diagnostic_code,
        component_name=component_name,
        stage_id=stage_id,
        logical_path=logical_path,
        exception_type=exception_type,
        os_error=os_error,
        sqlite_error_name=sqlite_error_name,
        diagnostic_stack_fingerprint=fingerprint,
        origin=origin,
        incomplete=chain_truncated or traceback_truncated or attribute_read_failed,
    )


def valid_safe_diagnostic_code(value: object) -> bool:
    return (
        isinstance(value, str)
        and len(value) <= 128
        and _DIAGNOSTIC_CODE.fullmatch(value) is not None
    )


def valid_safe_component(value: object) -> bool:
    return isinstance(value, str) and _COMPONENT.fullmatch(value) is not None


def valid_safe_exception_type(value: object) -> bool:
    return isinstance(value, str) and _EXCEPTION_TYPE.fullmatch(value) is not None


def valid_safe_logical_path(value: object) -> bool:
    if not isinstance(value, str):
        return False
    normalized = value.replace("\\", "/")
    return (
        0 < len(normalized.encode("utf-8")) <= 1024
        and not normalized.startswith("/")
        and ":" not in normalized
        and not any(part == ".." for part in normalized.split("/"))
        and not any(
            ord(character) < 32 or ord(character) == 127
            for character in normalized
        )
    )


def _bounded_exception_chain(
    exc: BaseException,
) -> tuple[list[BaseException], bool]:
    chain: list[BaseException] = []
    current: BaseException | None = exc
    visited: set[int] = set()
    while (
        current is not None
        and id(current) not in visited
        and len(chain) < _MAX_EXCEPTION_CHAIN_DEPTH
    ):
        visited.add(id(current))
        chain.append(current)
        current = current.__cause__ or current.__context__
    return chain, current is not None and id(current) not in visited


def _bounded_traceback_frames(
    traceback_value: TracebackType | None,
) -> tuple[list[TracebackType], bool]:
    frames: list[TracebackType] = []
    current = traceback_value
    while current is not None and len(frames) < _MAX_TRACEBACK_FRAMES:
        frames.append(current)
        current = current.tb_next
    return frames, current is not None


def _safe_attribute(value: BaseException, name: str) -> object:
    try:
        return getattr(value, name, None)
    except BaseException:
        return _ATTRIBUTE_READ_FAILED


def _first_safe_attribute(
    chain: list[BaseException],
    name: str,
    validator: Callable[[object], bool],
) -> tuple[str | None, bool]:
    read_failed = False
    for linked in reversed(chain):
        candidate = _safe_attribute(linked, name)
        if candidate is _ATTRIBUTE_READ_FAILED:
            read_failed = True
            continue
        if validator(candidate):
            return (candidate if isinstance(candidate, str) else None), read_failed
    return None, read_failed


def _first_party_origin(traceback_value: TracebackType) -> SafeTracebackOrigin | None:
    frame = traceback_value.tb_frame
    module_name = frame.f_globals.get("__name__")
    if not isinstance(module_name, str) or not (
        module_name == _FIRST_PARTY_NAMESPACE
        or module_name.startswith(f"{_FIRST_PARTY_NAMESPACE}.")
    ):
        return None
    loaded_module = sys.modules.get(module_name)
    if loaded_module is None or loaded_module.__dict__ is not frame.f_globals:
        return None
    filename = frame.f_code.co_filename
    if not isinstance(filename, str) or not _module_filename_matches(
        module_name,
        filename,
    ):
        return None
    module_basename = Path(filename).name
    function = frame.f_code.co_name
    line = traceback_value.tb_lineno
    if (
        _MODULE_BASENAME.fullmatch(module_basename) is None
        or _FUNCTION.fullmatch(function) is None
        or not isinstance(line, int)
        or isinstance(line, bool)
        or not 1 <= line <= 2_147_483_647
    ):
        return None
    return SafeTracebackOrigin(
        module_basename=module_basename,
        function=function,
        line=line,
    )


def _module_filename_matches(module_name: str, filename: str) -> bool:
    normalized = filename.replace("\\", "/").casefold()
    module_path = module_name.replace(".", "/").casefold()
    expected = (f"{module_path}.py", f"{module_path}/__init__.py")
    return any(
        normalized == suffix or normalized.endswith(f"/{suffix}")
        for suffix in expected
    )
