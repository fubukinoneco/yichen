from __future__ import annotations

import threading
from copy import deepcopy
from pathlib import Path
from typing import Any, Callable, Mapping, Protocol, TypeVar

from .assets import LocalLlmAssetCatalog, LocalLlmAssetError
from .server import LocalLlamaServerError, LocalLlamaServerSession


_SessionResult = TypeVar("_SessionResult")


class _ChannelSettings(Protocol):
    @property
    def options(self) -> Mapping[str, Any]: ...


class _RuntimeSettings(Protocol):
    @property
    def worker_threads(self) -> int: ...

    @property
    def request_timeout_seconds(self) -> float: ...

    @property
    def generation_read_timeout_seconds(self) -> float: ...


class LocalLlamaSupervisor:
    """Host-owned single-process lifecycle for local llama.cpp inference."""

    def __init__(
        self,
        resource_root: str | Path,
        *,
        model_asset_root: str | Path | None = None,
        session_factory: Callable[..., LocalLlamaServerSession] | None = None,
    ) -> None:
        self.resource_root = Path(resource_root).resolve()
        self.model_asset_root = (
            Path(model_asset_root).resolve()
            if model_asset_root is not None
            else None
        )
        self._session_factory = session_factory or LocalLlamaServerSession
        self._state_lock = threading.RLock()
        self._execution_lock = threading.Lock()
        self._session_close_lock = threading.RLock()
        self._catalog: LocalLlmAssetCatalog | None = None
        self._session: LocalLlamaServerSession | None = None
        self._active_model_id: str | None = None
        self._generation = 0
        self._stop_epoch = 0
        self._accepting = False
        self._active_invocation_key: str | None = None
        self._active_invocation_interrupted = False
        self._last_load_seconds: float | None = None
        self._last_error_code: str | None = None
        self._last_close_result: dict[str, Any] | None = None
        self._last_closed_native: dict[str, Any] | None = None

    def start(self) -> None:
        with self._state_lock:
            if self._last_error_code == "llm.local.shutdown_incomplete" or (
                self._last_close_result is not None
                and self._last_close_result.get("cleanup_complete") is False
            ):
                raise LocalLlamaServerError(
                    "llm.local.shutdown_incomplete",
                    "the retained local process must finish cleanup before restart",
                )
            self._accepting = True

    @property
    def pid(self) -> int | None:
        with self._state_lock:
            session = self._session
        return session.pid if session is not None else None

    def chat(
        self,
        model_id: str,
        messages: Any,
        parameters: dict[str, Any],
        *,
        invocation_key: str,
        cancellation: threading.Event | None = None,
        channel: _ChannelSettings,
        runtime: _RuntimeSettings,
        wire_observer=None,
    ) -> dict[str, Any]:
        return self._run_session_operation(
            model_id,
            invocation_key=invocation_key,
            cancellation=cancellation,
            channel=channel,
            runtime=runtime,
            operation=lambda session: session.chat(
                messages, parameters,
                **({"wire_observer": wire_observer} if wire_observer is not None else {}),
            ),
        )

    def count_chat_input_tokens(
        self,
        model_id: str,
        messages: Any,
        *,
        invocation_key: str,
        cancellation: threading.Event | None = None,
        channel: _ChannelSettings,
        runtime: _RuntimeSettings,
    ) -> int:
        """Count the same templated chat input used by the local provider."""

        return self._run_session_operation(
            model_id,
            invocation_key=invocation_key,
            cancellation=cancellation,
            channel=channel,
            runtime=runtime,
            operation=lambda session: session.count_chat_input_tokens(messages),
        )

    def _run_session_operation(
        self,
        model_id: str,
        *,
        invocation_key: str,
        cancellation: threading.Event | None,
        channel: _ChannelSettings,
        runtime: _RuntimeSettings,
        operation: Callable[[LocalLlamaServerSession], _SessionResult],
    ) -> _SessionResult:
        with self._execution_lock:
            self._begin_invocation(invocation_key, cancellation)
            session: LocalLlamaServerSession | None = None
            try:
                self._raise_if_interrupted(invocation_key, cancellation)
                session = self._ensure_session(
                    model_id,
                    channel,
                    runtime,
                    invocation_key=invocation_key,
                    cancellation=cancellation,
                )
                self._raise_if_interrupted(invocation_key, cancellation)
                result = operation(session)
            except LocalLlamaServerError as error:
                stale: LocalLlamaServerSession | None = None
                try:
                    session_exited = session is not None and session.pid is None
                except Exception:
                    session_exited = False
                    error.add_note("local native exit observation is unavailable")
                with self._state_lock:
                    self._last_error_code = error.code
                    current = self._session
                    if session is not None and current is session:
                        if session_exited or error.code in {
                            "llm.local.request_cancelled",
                            "llm.local.start_cancelled",
                        }:
                            stale = session
                if stale is not None:
                    self._close_after_failure(stale, error)
                raise
            else:
                with self._state_lock:
                    if self._session is session:
                        self._last_error_code = None
                return result
            finally:
                self._finish_invocation(invocation_key)

    def interrupt_current(self, invocation_key: str) -> bool:
        with self._state_lock:
            if self._active_invocation_key != invocation_key:
                return False
            self._active_invocation_interrupted = True
            self._stop_epoch += 1
            session = self._session
        if session is not None:
            self._close_session(session)
        return True

    def close(self) -> dict[str, Any]:
        with self._state_lock:
            self._accepting = False
            self._stop_epoch += 1
            if self._active_invocation_key is not None:
                self._active_invocation_interrupted = True
            session = self._session
        if session is None:
            with self._session_close_lock:
                with self._state_lock:
                    return deepcopy(self._last_close_result) if self._last_close_result else {
                        "stopped": True, "forced": False, "exit_code": None,
                        "cleanup_complete": True,
                    }
        return self._close_session(session)

    def _close_session(self, session: LocalLlamaServerSession) -> dict[str, Any]:
        # No state lock spans native waits: active invocations may need it to finish.
        with self._session_close_lock:
            try:
                result = session.close()
                if result.get("stopped") is not True or result.get("cleanup_complete") is False:
                    raise LocalLlamaServerError(
                        "llm.local.shutdown_incomplete",
                        "local llama.cpp process cleanup is incomplete",
                    )
            except Exception:
                diagnostic = _native_diagnostics(session)
                with self._state_lock:
                    self._accepting = False
                    self._last_error_code = "llm.local.shutdown_incomplete"
                    if diagnostic is not None:
                        self._remember_close_locked(diagnostic.get("last_close"), diagnostic)
                raise
            diagnostic = _native_diagnostics(session)
            with self._state_lock:
                self._remember_close_locked(result, diagnostic)
                if self._session is session:
                    self._detach_session_locked()
                if self._last_error_code == "llm.local.shutdown_incomplete":
                    self._last_error_code = None
            return result

    def _remember_close_locked(
        self, result: dict[str, Any] | None, diagnostic: dict[str, Any] | None,
    ) -> None:
        if result is not None and (result.get("pid") is not None or self._last_close_result is None):
            self._last_close_result = deepcopy(result)
        if diagnostic is not None and (diagnostic.get("pid") is not None or self._last_closed_native is None):
            self._last_closed_native = diagnostic

    def _close_after_failure(self, session: LocalLlamaServerSession, error: Exception) -> None:
        try:
            self._close_session(session)
        except Exception:
            error.add_note("local native process cleanup is incomplete; see stored diagnostics")

    def native_process_diagnostics(self) -> dict[str, Any]:
        """Read retained process facts without starting, polling, or HTTP requests."""

        with self._state_lock:
            session = self._session
            last_closed = deepcopy(self._last_closed_native)
        return {
            "current": _native_diagnostics(session) if session is not None else None,
            "last_closed": last_closed,
        }

    def snapshot(self) -> dict[str, Any]:
        with self._state_lock:
            session = self._session
            active_model_id = self._active_model_id
            generation = self._generation
            last_load_seconds = self._last_load_seconds
            last_error_code = self._last_error_code
        memory = None
        if session is not None and session.pid is not None:
            if session.state.value in {"ready", "sleeping"}:
                try:
                    session.properties(timeout_seconds=0.5)
                except LocalLlamaServerError:
                    pass
            try:
                observed = session.memory()
                memory = {
                    "working_set_bytes": observed.working_set_bytes,
                    "private_bytes": observed.private_bytes,
                }
            except (LocalLlamaServerError, OSError):
                pass
        return {
            "state": session.state.value if session is not None else "stopped",
            "active_model_id": active_model_id,
            "generation": generation,
            "last_load_seconds": last_load_seconds,
            "last_error_code": last_error_code,
            "memory": memory,
            "native_process": self.native_process_diagnostics(),
        }

    def route_unavailable_reason(self, model_id: str) -> str | None:
        """Checks packaged local assets without loading a model process."""
        return self.route_unavailable_reasons([model_id]).get(model_id)

    def route_definition_material(self, model_id: str) -> dict[str, object]:
        """Returns stable local asset identity without exposing filesystem paths."""
        with self._state_lock:
            catalog = self._catalog
        if catalog is None:
            try:
                catalog = LocalLlmAssetCatalog.from_resource_root(
                    self.resource_root,
                    model_asset_root=self.model_asset_root,
                )
            except LocalLlmAssetError as error:
                return {"asset_manifest_error": error.code}
            with self._state_lock:
                existing = self._catalog
                if existing is None:
                    self._catalog = catalog
                else:
                    catalog = existing
        try:
            return catalog.route_definition_material(model_id)
        except LocalLlmAssetError as error:
            return {"asset_manifest_error": error.code}

    def route_unavailable_reasons(
        self,
        model_ids: list[str],
    ) -> dict[str, str | None]:
        """Checks one local runtime and several models as a single catalog read."""
        unique_model_ids = sorted(set(model_ids))
        if not unique_model_ids:
            return {}
        with self._state_lock:
            catalog = self._catalog
        if catalog is None:
            try:
                catalog = LocalLlmAssetCatalog.from_resource_root(
                    self.resource_root,
                    model_asset_root=self.model_asset_root,
                )
            except LocalLlmAssetError as error:
                return {model_id: error.code for model_id in unique_model_ids}
            with self._state_lock:
                existing = self._catalog
                if existing is None:
                    self._catalog = catalog
                else:
                    catalog = existing
        try:
            catalog.verify_runtime(strict_hash=False)
        except LocalLlmAssetError as error:
            return {model_id: error.code for model_id in unique_model_ids}
        reasons: dict[str, str | None] = {}
        for model_id in unique_model_ids:
            try:
                catalog.verify_model(model_id, strict_hash=False)
            except LocalLlmAssetError as error:
                reasons[model_id] = error.code
            else:
                reasons[model_id] = None
        return reasons

    def _ensure_session(
        self,
        model_id: str,
        channel: _ChannelSettings,
        runtime: _RuntimeSettings,
        *,
        invocation_key: str,
        cancellation: threading.Event | None,
    ) -> LocalLlamaServerSession:
        with self._state_lock:
            self._raise_if_interrupted_locked(invocation_key, cancellation)
            if not self._accepting:
                raise LocalLlamaServerError(
                    "llm.local.runtime_stopped",
                    "the local llama.cpp runtime is stopped",
                    retryable=True,
                )
            current = self._session
            current_model_id = self._active_model_id
            catalog = self._catalog
        if current is not None:
            if current_model_id == model_id and current.pid is not None:
                with self._state_lock:
                    self._raise_if_interrupted_locked(invocation_key, cancellation)
                    if self._session is current:
                        return current
            self._close_session(current)
        if catalog is None:
            try:
                catalog = LocalLlmAssetCatalog.from_resource_root(
                    self.resource_root,
                    model_asset_root=self.model_asset_root,
                )
            except LocalLlmAssetError as error:
                raise LocalLlamaServerError(error.code, error.detail) from error
            with self._state_lock:
                self._catalog = catalog
        self._raise_if_interrupted(invocation_key, cancellation)
        try:
            catalog.verify_runtime(strict_hash=True)
            catalog.verify_model(model_id, strict_hash=True)
        except LocalLlmAssetError as error:
            raise LocalLlamaServerError(error.code, error.detail) from error
        self._raise_if_interrupted(invocation_key, cancellation)
        options = channel.options
        threads = _bounded_integer(
            options.get("threads", runtime.worker_threads),
            minimum=1,
            maximum=64,
            name="threads",
        )
        context_size = _bounded_integer(
            options.get("context_size", 2048),
            minimum=512,
            maximum=32768,
            name="context_size",
        )
        sleep_option = options.get("sleep_idle_seconds", 5)
        if not isinstance(sleep_option, (int, str)):
            raise LocalLlamaServerError(
                "llm.local.configuration_invalid",
                "local llama.cpp sleep_idle_seconds is invalid",
            )
        sleep_idle_seconds = _bounded_integer(
            sleep_option,
            minimum=-1,
            maximum=3600,
            name="sleep_idle_seconds",
        )
        if sleep_idle_seconds == 0:
            raise LocalLlamaServerError(
                "llm.local.configuration_invalid",
                "local llama.cpp sleep_idle_seconds must be -1 or between 1 and 3600",
            )
        session = self._session_factory(
            catalog,
            model_id,
            threads=threads,
            context_size=context_size,
            sleep_idle_seconds=sleep_idle_seconds,
            start_timeout_seconds=runtime.request_timeout_seconds,
            request_timeout_seconds=runtime.request_timeout_seconds,
            generation_read_timeout_seconds=(
                runtime.generation_read_timeout_seconds
            ),
        )
        request_cancelled = False
        runtime_stopped = False
        with self._session_close_lock:
            with self._state_lock:
                if self._invocation_interrupted_locked(invocation_key, cancellation):
                    request_cancelled = True
                elif not self._accepting:
                    runtime_stopped = True
                else:
                    start_epoch = self._stop_epoch
                    self._session = session
                    self._active_model_id = model_id
        if request_cancelled or runtime_stopped:
            self._close_session(session)
            if request_cancelled:
                raise LocalLlamaServerError(
                    "llm.local.request_cancelled",
                    "local llama.cpp request was cancelled",
                    retryable=True,
                )
            raise LocalLlamaServerError(
                "llm.local.runtime_stopped",
                "the local llama.cpp runtime is stopped",
                retryable=True,
            )
        try:
            load_seconds = session.start()
        except LocalLlmAssetError as error:
            self._close_after_failure(session, error)
            raise LocalLlamaServerError(error.code, error.detail) from error
        except Exception as error:
            self._close_after_failure(session, error)
            raise
        with self._state_lock:
            if (
                not self._accepting
                or self._stop_epoch != start_epoch
                or self._session is not session
                or self._invocation_interrupted_locked(
                    invocation_key,
                    cancellation,
                )
            ):
                cancelled = True
            else:
                cancelled = False
                self._generation += 1
                self._last_load_seconds = load_seconds
                self._last_error_code = None
        if cancelled:
            self._close_session(session)
            raise LocalLlamaServerError(
                "llm.local.start_cancelled",
                "local llama.cpp startup was cancelled",
                retryable=True,
            )
        return session

    def _detach_session_locked(self) -> LocalLlamaServerSession | None:
        session = self._session
        self._session = None
        self._active_model_id = None
        return session

    def _begin_invocation(
        self,
        invocation_key: str,
        cancellation: threading.Event | None,
    ) -> None:
        with self._state_lock:
            self._active_invocation_key = invocation_key
            self._active_invocation_interrupted = (
                cancellation is not None and cancellation.is_set()
            )

    def _raise_if_interrupted(
        self,
        invocation_key: str,
        cancellation: threading.Event | None,
    ) -> None:
        with self._state_lock:
            self._raise_if_interrupted_locked(invocation_key, cancellation)

    def _raise_if_interrupted_locked(
        self,
        invocation_key: str,
        cancellation: threading.Event | None,
    ) -> None:
        if self._invocation_interrupted_locked(invocation_key, cancellation):
            raise LocalLlamaServerError(
                "llm.local.request_cancelled",
                "local llama.cpp request was cancelled",
                retryable=True,
            )

    def _invocation_interrupted_locked(
        self,
        invocation_key: str,
        cancellation: threading.Event | None,
    ) -> bool:
        return (
            self._active_invocation_key != invocation_key
            or self._active_invocation_interrupted
            or (cancellation is not None and cancellation.is_set())
        )

    def _finish_invocation(self, invocation_key: str) -> None:
        with self._state_lock:
            if self._active_invocation_key == invocation_key:
                self._active_invocation_key = None
                self._active_invocation_interrupted = False


def _native_diagnostics(session: LocalLlamaServerSession) -> dict[str, Any] | None:
    read = getattr(session, "native_process_diagnostics", None)
    return read() if callable(read) else None


def _bounded_integer(value: Any, *, minimum: int, maximum: int, name: str) -> int:
    if isinstance(value, bool):
        raise LocalLlamaServerError(
            "llm.local.configuration_invalid",
            f"local llama.cpp {name} is invalid",
        )
    try:
        parsed = int(value)
    except (TypeError, ValueError) as error:
        raise LocalLlamaServerError(
            "llm.local.configuration_invalid",
            f"local llama.cpp {name} is invalid",
        ) from error
    if parsed < minimum or parsed > maximum:
        raise LocalLlamaServerError(
            "llm.local.configuration_invalid",
            f"local llama.cpp {name} is outside the allowed range",
        )
    return parsed
