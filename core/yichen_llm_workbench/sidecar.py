from __future__ import annotations

import argparse
import json
import os
import site
import sys
import threading
import time
import traceback
from pathlib import Path
from typing import TextIO

from .bootstrap_roots import (
    WorkbenchBootstrapError,
    WorkbenchRoots,
    _contains,
    _is_link_like,
    verify_workbench_roots,
)
from .sidecar_protocol import (
    SIDECAR_SESSION_TOKEN_ENV,
    SidecarHostGateway,
    SidecarProtocolServer,
)
from .v2.sidecar_runtime import SIDECAR_RUNTIME_PROTOCOL, WorkbenchV2SidecarRuntime


BOOTSTRAP_PROTOCOL = "yichen-llm-workbench-bootstrap.v1"
SIDECAR_VERSION = "0.2.4"


class _StagedRuntime:
    """Keep transport admission separate from the one-way runtime assembly."""

    def __init__(self, runtime: WorkbenchV2SidecarRuntime) -> None:
        self._runtime = runtime
        self._lock = threading.Lock()
        self._state = "starting"
        self._closing = False
        self._thread: threading.Thread | None = None
        self.error: BaseException | None = None

    def start(self) -> None:
        with self._lock:
            if self._closing or self._thread is not None:
                raise RuntimeError("staged runtime startup is one-way")
            self._thread = threading.Thread(
                target=self._start, name="llm-workbench-runtime-start", daemon=True
            )
            self._thread.start()

    def _start(self) -> None:
        try:
            self._runtime.start()
        except BaseException as error:
            with self._lock:
                self.error = error
                if not self._closing:
                    self._state = "failed"
            _write_result(sys.stderr, {
                "protocol": BOOTSTRAP_PROTOCOL,
                "error": "workbench.bootstrap_failed",
                "diagnostic": _safe_bootstrap_diagnostic("runtime_start", error),
            })
        else:
            with self._lock:
                if not self._closing:
                    self._state = "ready"

    def handle(self, request, responder, cancelled) -> None:
        with self._lock:
            state = self._state
        if cancelled.is_set():
            responder.fail("sidecar.request_cancelled")
        elif state == "ready":
            self._runtime.handle(request, responder, cancelled)
        elif request.operation == "system.health":
            if request.payload:
                responder.fail("llm.workbench.request_invalid")
                return
            payload = {"protocol": SIDECAR_RUNTIME_PROTOCOL, "status": state}
            if state == "failed":
                payload["diagnostic_code"] = "llm.workbench.bootstrap_failed"
            responder.complete(payload)
        else:
            responder.fail(
                "llm.workbench.runtime_not_started",
                retryable=state == "starting",
                retry_after_ms=1000 if state == "starting" else None,
            )

    def close_admission(self) -> None:
        with self._lock:
            self._closing = True
            self._state = "stopping"

    def stop(self) -> None:
        self.close_admission()
        # Do not race sealed-owner preparation with retirement. The supervisor
        # retains its bounded process-tree termination if startup cannot finish.
        if self._thread is not None:
            self._thread.join()
            self._runtime.stop()


def _strip_extended_prefix(path: Path) -> Path:
    """Windows 扩展长度路径（\\\\?\\ 前缀）会破坏子进程中的
    Python 导入（例如 paddle 的 DLL/路径处理），统一转为普通路径。"""
    text = str(path)
    if text.startswith("\\\\?\\") or text.startswith("\\\\.\\"):
        return Path(text[4:])
    return path


def _ocr_runtime_root(value: str) -> Path:
    candidate = Path(value)
    if not candidate.is_absolute() or _is_link_like(candidate):
        raise WorkbenchBootstrapError("workbench.ocr_runtime_root_invalid")
    try:
        resolved = _strip_extended_prefix(candidate.resolve(strict=True))
    except OSError as error:
        raise WorkbenchBootstrapError("workbench.ocr_runtime_root_invalid") from error
    if not resolved.is_dir() or _is_link_like(resolved):
        raise WorkbenchBootstrapError("workbench.ocr_runtime_root_invalid")
    return resolved


def _ocr_python_runtime(ocr_runtime_root: Path | None) -> Path | None:
    if ocr_runtime_root is None:
        return None
    python_runtime = ocr_runtime_root / "python-runtime"
    if not python_runtime.is_dir() or _is_link_like(python_runtime):
        return None
    try:
        runtime = python_runtime.resolve(strict=True)
        runtime_root = ocr_runtime_root.resolve(strict=True)
    except OSError:
        return None
    return runtime if _contains(runtime_root, runtime) else None


def _prepend_python_runtime(python_runtime: Path | None) -> None:
    if python_runtime is None:
        return
    runtime = str(python_runtime)
    if runtime not in sys.path:
        sys.path.insert(0, runtime)


def _prepend_ocr_python_runtime(ocr_runtime_root: Path | None) -> None:
    _prepend_python_runtime(_ocr_python_runtime(ocr_runtime_root))


def _prepare_frozen_ocr_runtime(python_runtime: Path | None) -> None:
    if (
        python_runtime is not None
        and bool(getattr(sys, "frozen", False))
        and site.USER_SITE is None
    ):
        site.USER_SITE = str(python_runtime)


def health_check(roots: WorkbenchRoots) -> dict[str, str]:
    verify_workbench_roots(roots)
    return {
        "protocol": BOOTSTRAP_PROTOCOL,
        "status": "ready",
        "version": SIDECAR_VERSION,
    }


def main(argv: list[str] | None = None, *, interactive_framework_factory=None, interactive_tool_filter=None,
         enable_plugin_mcp: bool = True) -> int:
    if type(enable_plugin_mcp) is not bool:
        raise TypeError("enable_plugin_mcp must be a host boolean")
    parser = argparse.ArgumentParser(prog="llm-workbench-sidecar")
    actions = parser.add_mutually_exclusive_group(required=True)
    actions.add_argument("--health-check", action="store_true")
    actions.add_argument("--stdio", action="store_true")
    actions.add_argument("--staged-stdio", action="store_true")
    actions.add_argument("--material-worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--data-root")
    parser.add_argument("--resource-root")
    parser.add_argument("--ocr-runtime-root")
    parser.add_argument("--model-asset-root")
    parser.add_argument("--channel-config-root")
    parser.add_argument("--search-channel-config")
    parser.add_argument("--channel-permit-root")
    arguments = parser.parse_args(argv)
    if arguments.material_worker:
        try:
            ocr_runtime = (
                _ocr_runtime_root(arguments.ocr_runtime_root)
                if arguments.ocr_runtime_root is not None
                else None
            )
            python_runtime = _ocr_python_runtime(ocr_runtime)
            if ocr_runtime is not None and python_runtime is None:
                raise WorkbenchBootstrapError(
                    "workbench.ocr_python_runtime_invalid"
                )
            _prepend_python_runtime(python_runtime)
            _prepare_frozen_ocr_runtime(python_runtime)
        except WorkbenchBootstrapError as error:
            _write_result(
                sys.stderr,
                {"protocol": BOOTSTRAP_PROTOCOL, "error": error.code},
            )
            return 2
        from .material_worker import main as material_worker_main

        return material_worker_main()
    if arguments.data_root is None:
        parser.error("--data-root is required")
    if arguments.resource_root is None:
        parser.error("--resource-root is required")
    stage = "roots"
    try:
        roots = WorkbenchRoots.resolve(
            arguments.data_root,
            arguments.resource_root,
            arguments.ocr_runtime_root,
            arguments.model_asset_root,
            channel_config_root=arguments.channel_config_root,
            search_channel_config=arguments.search_channel_config,
            channel_permit_root=arguments.channel_permit_root,
        )
        stage = "python_runtime"
        _prepend_ocr_python_runtime(roots.ocr_runtime_root)
        if arguments.health_check:
            stage = "resource_health"
            _write_result(sys.stdout, health_check(roots))
            return 0
        if (roots.channel_config_root is None or roots.search_channel_config is None
                or roots.channel_permit_root is None):
            stage = "shared_channels"
            raise WorkbenchBootstrapError("workbench.shared_channel_config_required")
        stage = "session_auth"
        token = os.environ.pop(SIDECAR_SESSION_TOKEN_ENV, None)
        if token is None:
            raise WorkbenchBootstrapError("sidecar.authentication_unavailable")
        stage = "resource_health"
        health_check(roots)
        stage = "runtime_construct"
        host_gateway = SidecarHostGateway()
        runtime = WorkbenchV2SidecarRuntime(
            roots,
            session_token=token,
            host_gateway=host_gateway,
            **({"interactive_framework_factory": interactive_framework_factory}
               if interactive_framework_factory is not None else {}),
            **({"interactive_tool_filter": interactive_tool_filter}
               if interactive_tool_filter is not None else {}),
            **({"enable_plugin_mcp": False} if enable_plugin_mcp is False else {}),
        )
        staged = _StagedRuntime(runtime) if arguments.staged_stdio else None

        def close_admission():
            runtime.close_channel_admission()
            if staged is not None:
                staged.close_admission()

        from core.conversation_framework.sequence_effect_lease import check_supervised_mcp_lease
        from core.conversation_framework.sequence_edits import check_supervised_sequence_edit

        server = SidecarProtocolServer(
            runtime.handle if staged is None else staged.handle,
            host_gateway=host_gateway,
            on_authenticated=None if staged is None else staged.start,
            on_stopping=close_admission,
            on_channel_state=runtime.publish_host_channel_state,
            on_furnace_check=runtime.check_furnace_effect if staged is not None else None,
            on_sequence_mcp_gate=check_supervised_mcp_lease if staged is not None else None,
            on_sequence_edit_gate=check_supervised_sequence_edit if staged is not None else None,
        )
        server.request_journal = (
            roots.data_root / "logs" / "llm-workbench-sidecar-requests.jsonl"
        )
        stage = "runtime_start"
        if staged is None:
            runtime.start()
        exit_reason = "unknown"
        stage = "runtime_session"
        try:
            from .sidecar_child_stdio import isolated_child_stdio

            with isolated_child_stdio():
                exit_reason = server.serve(sys.stdin.buffer, sys.stdout.buffer, token)
        finally:
            if staged is None:
                runtime.stop()
            else:
                staged.stop()
        _write_exit_diagnostic(
            roots.data_root,
            exit_reason,
            server.host_gateway.diagnostics(),
        )
        return 1 if staged is not None and staged.error is not None else 0
    except WorkbenchBootstrapError as error:
        _write_result(
            sys.stderr,
            {
                "protocol": BOOTSTRAP_PROTOCOL,
                "error": error.code,
                "diagnostic": _safe_bootstrap_diagnostic(stage, error),
            },
        )
        return 2
    except Exception as error:
        _write_result(
            sys.stderr,
            {
                "protocol": BOOTSTRAP_PROTOCOL,
                "error": "workbench.bootstrap_failed",
                "diagnostic": _safe_bootstrap_diagnostic(stage, error),
            },
        )
        try:
            _write_crash_diagnostic(roots.data_root, error)
        except UnboundLocalError:
            pass
        return 1


def _safe_bootstrap_diagnostic(stage: str, error: BaseException) -> dict[str, object]:
    """Use the existing managed-sidecar diagnostic wire without exception text."""
    current = error
    seen: set[int] = set()
    while id(current) not in seen and len(seen) < 16:
        seen.add(id(current))
        nested = current.__cause__
        if nested is None and not current.__suppress_context__:
            nested = current.__context__
        if nested is None or id(nested) in seen:
            break
        current = nested
    diagnostic: dict[str, object] = {}
    safe_stage = _safe_diagnostic_token(stage)
    if safe_stage is not None:
        diagnostic["stage"] = safe_stage
    exception_type = _safe_diagnostic_token(type(current).__name__)
    if exception_type is not None:
        diagnostic["exception_type"] = exception_type
    for field in ("errno", "winerror", "sqlite_errorcode"):
        value = getattr(current, field, None)
        if type(value) is int:
            diagnostic[field] = value
    for source, target in (
        ("sqlite_errorname", "sqlite_errorname"),
        ("workbench_start_component", "start_component"),
    ):
        value = _safe_diagnostic_token(getattr(current, source, None))
        if value is not None:
            diagnostic[target] = value
    traceback_frame = current.__traceback__
    if traceback_frame is not None:
        while traceback_frame.tb_next is not None:
            traceback_frame = traceback_frame.tb_next
        frame_owner = _safe_diagnostic_token(
            traceback_frame.tb_frame.f_globals.get("__name__")
        )
        code_name = traceback_frame.tb_frame.f_code.co_name
        frame_function = _safe_diagnostic_token(code_name) or {
            "<genexpr>": "generator_expression",
            "<listcomp>": "list_comprehension",
            "<dictcomp>": "dict_comprehension",
            "<setcomp>": "set_comprehension",
            "<lambda>": "lambda_expression",
            "<module>": "module_body",
        }.get(code_name)
        frame_line = traceback_frame.tb_lineno
        if (
            frame_owner is not None
            and frame_function is not None
            and type(frame_line) is int
            and 0 < frame_line <= 2_147_483_647
        ):
            diagnostic.update(
                {
                    "frame_owner": frame_owner,
                    "frame_function": frame_function,
                    "frame_line": frame_line,
                }
            )
    try:
        recovery = getattr(error, "workbench_recovery_envelope", None)
        if not isinstance(recovery, dict):
            recovery = getattr(current, "workbench_recovery_envelope", None)
        if isinstance(recovery, dict):
            from .v2.out_of_band_diagnostics import (
                attach_recovery_envelope_diagnostic,
                recovery_envelope_diagnostic,
            )

            holder = RuntimeError("diagnostic-projection")
            attach_recovery_envelope_diagnostic(holder, recovery)
            projected = recovery_envelope_diagnostic(holder)
            if projected is not None:
                diagnostic["recovery_envelope"] = dict(projected)
    except Exception:
        pass
    return diagnostic


def _safe_diagnostic_token(value: object) -> str | None:
    if not isinstance(value, str) or not 0 < len(value) <= 128 or not value.isascii():
        return None
    if not all(character.isalnum() or character in "_-." for character in value):
        return None
    return value


def _write_result(stream: TextIO, payload: dict[str, object]) -> None:
    stream.write(
        json.dumps(payload, ensure_ascii=True, separators=(",", ":")) + "\n"
    )
    stream.flush()


def _write_crash_diagnostic(data_root: Path, error: Exception) -> None:
    """Persist a crash diagnostic so a managed sidecar restart is explainable."""
    try:
        logs_dir = data_root / "logs"
        logs_dir.mkdir(parents=True, exist_ok=True)
        line = json.dumps(
            {
                "type": "llm-workbench-sidecar-crash",
                "exception_type": type(error).__name__,
                "detail": str(error)[:2_000],
                "traceback_tail": traceback.format_exc()[-4_000:],
            },
            ensure_ascii=True,
        )
        with (logs_dir / "llm-workbench-sidecar-crash.jsonl").open(
            "a", encoding="utf-8"
        ) as handle:
            handle.write(line + "\n")
            handle.flush()
    except Exception:
        pass


def _write_exit_diagnostic(
    data_root: Path,
    reason: str,
    gateway_diagnostics: dict[str, object],
) -> None:
    """Persist why a stdio session ended so managed restarts are explainable."""
    try:
        logs_dir = data_root / "logs"
        logs_dir.mkdir(parents=True, exist_ok=True)
        line = json.dumps(
            {
                "type": "llm-workbench-sidecar-exit",
                "reason": reason,
                "pid": os.getpid(),
                "exited_at_unix_ms": int(time.time() * 1000),
                "gateway_diagnostics": gateway_diagnostics,
            },
            ensure_ascii=True,
        )
        with (logs_dir / "llm-workbench-sidecar-exit.jsonl").open(
            "a", encoding="utf-8"
        ) as handle:
            handle.write(line + "\n")
            handle.flush()
    except Exception:
        pass


if __name__ == "__main__":
    raise SystemExit(main())
