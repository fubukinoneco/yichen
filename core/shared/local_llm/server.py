from __future__ import annotations

import json
import logging
import os
import secrets
import socket
import subprocess
import threading
import time
from collections import deque
from copy import deepcopy
from enum import StrEnum
from typing import Any

import httpx

from ..provider_observation import ModelHttpExchange, ProviderWireObservation, chat_items
from .assets import LocalLlmAssetCatalog
from .windows_process import ProcessMemory, WindowsKillOnCloseJob, process_memory


RESOURCE_CATEGORIES = (
    "application",
    "game",
    "document",
    "audio",
    "video",
    "image",
    "source_code",
    "dataset",
    "archive",
    "unknown",
)
_LOGGER = logging.getLogger(__name__)


def _chat_rejection_kind(response_text: str) -> str:
    # Only fixed native error categories may leave the untrusted response body.
    if len(response_text) > 65_536:
        return "unclassified"
    try:
        body = json.loads(response_text)
    except ValueError:
        return "unclassified"
    error = body.get("error") if isinstance(body, dict) else None
    message = error.get("message") if isinstance(error, dict) else None
    if not isinstance(message, str):
        return "unclassified"
    normalized = " ".join(message.casefold().replace("_", " ").split())
    if (
        any(marker in normalized for marker in ("exceed", "too long", "too many"))
        and any(
            marker in normalized
            for marker in ("context length", "context window", "input token", "prompt token")
        )
    ):
        return "context_length"
    for marker, kind in (
        ("Unsupported ref:", "schema_reference"),
        ("Unsupported pattern syntax", "schema_pattern"),
        ("Unrecognized schema:", "schema_shape"),
        ("JSON schema conversion failed:", "schema_conversion"),
        ("failed to parse grammar", "grammar_parse"),
        ("Cannot use both json_schema and grammar", "conflicting_constraints"),
        ("response_format type must be one of", "response_format"),
        ("[json.exception.type_error.", "request_json_type"),
    ):
        if marker in message:
            return kind
    return "unclassified"


class LocalLlamaState(StrEnum):
    STOPPED = "stopped"
    STARTING = "starting"
    READY = "ready"
    BUSY = "busy"
    SLEEPING = "sleeping"
    STOPPING = "stopping"
    FAILED = "failed"


class LocalLlamaServerError(RuntimeError):
    def __init__(
        self,
        code: str,
        detail: str,
        *,
        retryable: bool = False,
        status_code: int | None = None,
    ) -> None:
        super().__init__(detail)
        self.code = code
        self.detail = detail
        self.retryable = retryable
        self.status_code = status_code


class LocalLlamaServerSession:
    """One-model llama.cpp session shared by the workbench and lifecycle trial."""

    def __init__(
        self,
        catalog: LocalLlmAssetCatalog,
        model_id: str,
        *,
        threads: int,
        context_size: int = 2048,
        sleep_idle_seconds: int = 5,
        start_timeout_seconds: float = 120.0,
        request_timeout_seconds: float = 120.0,
        generation_read_timeout_seconds: float = 1800.0,
    ) -> None:
        if threads < 1 or threads > 64:
            raise ValueError("threads must be between 1 and 64")
        if context_size < 512 or context_size > 32768:
            raise ValueError("context_size must be between 512 and 32768")
        if type(sleep_idle_seconds) is not int or (
            sleep_idle_seconds != -1 and not 1 <= sleep_idle_seconds <= 3600
        ):
            raise ValueError("sleep_idle_seconds must be -1 or between 1 and 3600")
        self.catalog = catalog
        self.model_id = model_id
        self.threads = threads
        self.context_size = context_size
        self.sleep_idle_seconds = sleep_idle_seconds
        self.start_timeout_seconds = start_timeout_seconds
        self.request_timeout_seconds = request_timeout_seconds
        self.generation_read_timeout_seconds = generation_read_timeout_seconds
        self.state = LocalLlamaState.STOPPED
        self.port: int | None = None
        self.load_seconds: float | None = None
        self._process: subprocess.Popen[str] | None = None
        self._job: WindowsKillOnCloseJob | None = None
        self._client: httpx.Client | None = None
        self._log_lines: deque[str] = deque(maxlen=200)
        self._log_thread: threading.Thread | None = None
        self._token = ""
        self._stop_requested = threading.Event()
        self._lifecycle_lock = threading.RLock()
        self._process_started: tuple[int, int] | None = None
        self._exit_observation: dict[str, Any] | None = None
        self._request_failure: dict[str, Any] | None = None
        self._first_close_result: dict[str, Any] | None = None
        self._last_close_result: dict[str, Any] | None = None
        self._operation = "not_started"

    @property
    def pid(self) -> int | None:
        with self._lifecycle_lock:
            process = self._process
            return (
                process.pid
                if process is not None and self._poll_process(process, self._operation) is None
                else None
            )

    def start(self) -> float:
        if self._stop_requested.is_set():
            raise LocalLlamaServerError(
                "llm.local.start_cancelled",
                "local llama.cpp startup was cancelled",
                retryable=True,
            )
        if self._process is not None:
            raise LocalLlamaServerError(
                "llm.local.process_already_started",
                "local llama.cpp session has already been started",
            )
        self.catalog.verify_runtime(strict_hash=True)
        self.catalog.verify_model(self.model_id, strict_hash=True)
        self.state = LocalLlamaState.STARTING
        self.port = _available_loopback_port()
        self._token = secrets.token_urlsafe(32)
        runtime = self.catalog.runtime_directory
        command = [
            str(self.catalog.runtime_executable),
            "--model",
            str(self.catalog.model_path(self.model_id)),
            "--alias",
            self.model_id,
            "--host",
            "127.0.0.1",
            "--port",
            str(self.port),
            "--threads",
            str(self.threads),
            "--threads-batch",
            str(self.threads),
            "--threads-http",
            "1",
            "--ctx-size",
            str(self.context_size),
            "--parallel",
            "1",
            "--batch-size",
            "256",
            "--ubatch-size",
            "128",
            "--device",
            "none",
            "--gpu-layers",
            "0",
            "--no-ui",
            "--no-slots",
            "--offline",
            "--no-cache-prompt",
            "--reasoning",
            "off",
            "--reasoning-budget",
            "0",
            "--sleep-idle-seconds",
            str(self.sleep_idle_seconds),
            "--log-colors",
            "off",
            "--log-verbosity",
            "2",
        ]
        environment = dict(os.environ)
        environment["LLAMA_API_KEY"] = self._token
        creation_flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
        started = time.perf_counter()
        try:
            # Publish every native resource before close can consume this session.
            with self._lifecycle_lock:
                if self._stop_requested.is_set():
                    raise LocalLlamaServerError(
                        "llm.local.start_cancelled",
                        "local llama.cpp startup was cancelled",
                        retryable=True,
                    )
                self._operation = "startup"
                process = subprocess.Popen(
                    command,
                    cwd=runtime,
                    env=environment,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    creationflags=creation_flags,
                )
                self._process = process
                self._process_started = (process.pid, time.time_ns() // 1_000_000)
                _LOGGER.info(
                    "Local native process started pid=%d started_at_unix_ms=%d",
                    *self._process_started,
                )
                self._start_log_drain(process)
                if os.name == "nt":
                    job = WindowsKillOnCloseJob()
                    self._job = job
                    job.assign(process)
                self._client = httpx.Client(
                    base_url=f"http://127.0.0.1:{self.port}",
                    headers={"Authorization": f"Bearer {self._token}"},
                    timeout=httpx.Timeout(self.request_timeout_seconds, connect=2.0),
                    trust_env=False,
                )
            self._wait_ready(started)
        except LocalLlamaServerError as error:
            self.state = LocalLlamaState.FAILED
            self._close_after_failure(error)
            raise
        except Exception as error:
            self.state = LocalLlamaState.FAILED
            self._close_after_failure(error)
            raise LocalLlamaServerError(
                "llm.local.process_start_failed",
                f"failed to start local llama.cpp session: {type(error).__name__}",
            ) from error
        self.load_seconds = time.perf_counter() - started
        with self._lifecycle_lock:
            self._ensure_running(starting=True)
            self.state = LocalLlamaState.READY
            self._operation = "idle"
        return self.load_seconds

    def classify(self, facts: dict[str, Any]) -> dict[str, Any]:
        client = self._require_client()
        self._ensure_running()
        self.state = LocalLlamaState.BUSY
        self._operation = "generation"
        schema = {
            "type": "object",
            "additionalProperties": False,
            "required": ["category", "confidence", "reason", "signals"],
            "properties": {
                "category": {"type": "string", "enum": list(RESOURCE_CATEGORIES)},
                "confidence": {"type": "number", "minimum": 0, "maximum": 1},
                "reason": {"type": "string", "minLength": 1, "maxLength": 160},
                "signals": {
                    "type": "array",
                    "items": {"type": "string", "maxLength": 80},
                    "maxItems": 8,
                },
            },
        }
        payload = {
            "model": self.model_id,
            "messages": [
                {
                    "role": "system",
                    "content": (
                        "Classify the supplied resource facts. Use only the allowed "
                        "category values. Return concise JSON matching the schema."
                    ),
                },
                {
                    "role": "user",
                    "content": json.dumps(facts, ensure_ascii=False, sort_keys=True),
                },
            ],
            "temperature": 0,
            "seed": 0,
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "resource_classification",
                    "strict": True,
                    "schema": schema,
                },
            },
        }
        started = time.perf_counter()
        try:
            response = client.post("/v1/chat/completions", json=payload)
            response.raise_for_status()
            body = response.json()
            content = body["choices"][0]["message"]["content"]
            value = json.loads(content)
            _validate_classification(value)
        except (
            httpx.HTTPError,
            KeyError,
            TypeError,
            ValueError,
            json.JSONDecodeError,
        ) as error:
            self.state = LocalLlamaState.READY
            raise LocalLlamaServerError(
                "llm.local.classification_failed",
                f"local classification response was invalid: {type(error).__name__}",
            ) from error
        self.state = LocalLlamaState.READY
        self._operation = "idle"
        return {
            "classification": value,
            "latency_seconds": time.perf_counter() - started,
            "usage": body.get("usage"),
        }

    def chat(
        self,
        messages: Any,
        parameters: dict[str, Any],
        *, wire_observer=None,
    ) -> dict[str, Any]:
        client = self._require_client()
        self._ensure_running()
        forbidden = {"messages", "model", "stream"} & set(parameters)
        if forbidden:
            raise LocalLlamaServerError(
                "llm.request_invalid",
                "local chat parameters contain reserved request fields",
            )
        payload = {
            "model": self.model_id,
            "messages": _text_only_messages(messages),
            "stream": False,
            **parameters,
        }
        observation = ProviderWireObservation(
            wire_observer, method="POST", path="/v1/chat/completions", payload=payload,
        )
        self.state = LocalLlamaState.BUSY
        self._operation = "generation"
        request_error: Exception | None = None
        interactive = getattr(wire_observer, "interactive", None)
        started = ended = None
        exchange = ModelHttpExchange("POST")
        try:
            timeout = httpx.Timeout(self.generation_read_timeout_seconds, connect=2.0)
            if interactive is not None or observation.measure:
                started = time.monotonic_ns()
                if observation.measure:
                    observation.started_ns = started
            response = client.post(
                "/v1/chat/completions",
                json=payload,
                timeout=timeout,
                **exchange.options,
            )
            exchange.received(response.status_code)
            if started is not None:
                ended = time.monotonic_ns()
            if interactive is None:
                observation.received(response.status_code, response.content)
            else:
                observation.status_code = response.status_code
            if not response.is_success:
                response_text = response.text
                rejection_kind = _chat_rejection_kind(response_text)
                _LOGGER.warning(
                    "Local chat request rejected http_status=%d failure_kind=%s",
                    response.status_code,
                    rejection_kind,
                )
                response_error = response_text[:500]
                raise LocalLlamaServerError(
                    (
                        "llm.provider_context_length_unsupported"
                        if rejection_kind == "context_length"
                        else "llm.local.request_failed"
                    ),
                    (
                        "The selected local model rejected the current input length. "
                        "Lower the Workbench context width or choose a model that supports it."
                        if rejection_kind == "context_length"
                        else (
                            "local llama.cpp rejected the chat request "
                            f"(HTTP {response.status_code}): {response_error}"
                        )
                    ),
                    retryable=response.status_code in {408, 409, 425, 429}
                    or response.status_code >= 500,
                    status_code=response.status_code,
                )
            body = response.json()
            if not isinstance(body, dict):
                raise ValueError("response root is not an object")
            exchange.report(body.get("usage"))
            if observation.measure:
                observation.reported_usage = _normalized_usage(body.get("usage"))
            choices = body.get("choices")
            if not isinstance(choices, list) or not choices:
                raise ValueError("response contains no choices")
            choice = choices[0]
            message = choice.get("message") if isinstance(choice, dict) else None
            if not isinstance(message, dict):
                raise ValueError("response contains no message")
            text = _content_text(message.get("content"))
            reasoning = message.get("reasoning_content")
            result_data: dict[str, Any] = {
                "text": text,
                "finish_reason": choice.get("finish_reason"),
                "provider_response_id": body.get("id"),
            }
            if isinstance(reasoning, str) and reasoning and interactive is None:
                result_data["reasoning"] = reasoning
            if interactive is not None and interactive.expose_items:
                result_data["interactive_items"] = chat_items(text, reasoning if isinstance(reasoning, str) else "")
            tool_calls = message.get("tool_calls")
            if isinstance(tool_calls, list) and tool_calls:
                result_data["tool_calls"] = tool_calls
            return {
                "data": result_data,
                "artifacts": [],
                "usage": _normalized_usage(body.get("usage")),
            }
        except LocalLlamaServerError as error:
            request_error = error
            raise
        except (httpx.HTTPError, TypeError, ValueError, json.JSONDecodeError) as error:
            request_error = error
            raise LocalLlamaServerError(
                "llm.local.response_invalid",
                f"local llama.cpp response was invalid: {type(error).__name__}",
                retryable=isinstance(error, httpx.HTTPError),
            ) from error
        except Exception as error:
            request_error = error
            raise
        finally:
            exchange.finish(request_error)
            try:
                if started is not None:
                    ended = ended if ended is not None else time.monotonic_ns()
                    if observation.measure:
                        observation.ended_ns = ended
                    observation.timings = {"elapsed_ms": (ended - started) // 1_000_000}
                observation.finish(request_error)
            finally:
                self._finish_request(
                    "/v1/chat/completions", "generation", request_error,
                )

    def count_chat_input_tokens(self, messages: Any) -> int:
        """Count the exact chat-template input without running generation."""

        client = self._require_client()
        self._ensure_running()
        payload = {
            "model": self.model_id,
            "messages": _text_only_messages(messages),
        }
        self.state = LocalLlamaState.BUSY
        self._operation = "tokenization"
        request_error: Exception | None = None
        try:
            response = client.post(
                "/v1/chat/completions/input_tokens",
                json=payload,
                timeout=httpx.Timeout(
                    self.request_timeout_seconds,
                    connect=2.0,
                ),
            )
            if not response.is_success:
                response_error = response.text[:500]
                raise LocalLlamaServerError(
                    "llm.local.tokenization_failed",
                    (
                        "local llama.cpp rejected the exact token count request "
                        f"(HTTP {response.status_code}): {response_error}"
                    ),
                    retryable=response.status_code in {408, 409, 425, 429}
                    or response.status_code >= 500,
                    status_code=response.status_code,
                )
            body = response.json()
            if not isinstance(body, dict):
                raise ValueError("response root is not an object")
            input_tokens = body.get("input_tokens")
            if (
                body.get("object") != "response.input_tokens"
                or not isinstance(input_tokens, int)
                or isinstance(input_tokens, bool)
                or input_tokens < 0
            ):
                raise ValueError("response contains no exact input token count")
            return input_tokens
        except LocalLlamaServerError as error:
            request_error = error
            raise
        except (httpx.HTTPError, TypeError, ValueError, json.JSONDecodeError) as error:
            request_error = error
            raise LocalLlamaServerError(
                "llm.local.tokenization_response_invalid",
                (
                    "local llama.cpp exact token count response was invalid: "
                    f"{type(error).__name__}"
                ),
                retryable=isinstance(error, httpx.HTTPError),
            ) from error
        except Exception as error:
            request_error = error
            raise
        finally:
            self._finish_request(
                "/v1/chat/completions/input_tokens", "tokenization", request_error,
            )

    def _finish_request(
        self, endpoint: str, operation: str, error: Exception | None,
    ) -> None:
        with self._lifecycle_lock:
            if error is None:
                if self.pid is not None and not self._stop_requested.is_set():
                    self.state = LocalLlamaState.READY
                    self._operation = "idle"
                return

            exit_code = None
            poll_error_type = None
            phase = f"{operation}_failed"
            try:
                if self._process is not None:
                    exit_code = self._poll_process(self._process, phase)
            except Exception as poll_error:
                # Observation must not replace the original request failure.
                poll_error_type = type(poll_error).__name__
            if not self._stop_requested.is_set():
                self.state = LocalLlamaState.FAILED
                self._operation = phase
            lines = tuple(self._log_lines.copy())[-40:]
            categories = sorted({
                category
                for marker, category in (
                    ("ggml_assert", "assertion_message"),
                    ("assertion failed", "assertion_message"),
                    ("out of memory", "allocation_message"),
                    ("std::bad_alloc", "allocation_message"),
                    ("access violation", "access_violation_message"),
                    ("entering sleep", "sleep_message"),
                    ("going to sleep", "sleep_message"),
                    ("sleep mode", "sleep_message"),
                    ("waking up", "wake_message"),
                )
                if any(marker in line.lower() for line in lines)
            })
            observation = {
                "endpoint": endpoint,
                "stage": phase,
                "exception_type": type(error).__name__,
                "observed_at_unix_ms": time.time_ns() // 1_000_000,
                "exit_known": exit_code is not None,
                "exit_code_u32": exit_code & 0xFFFFFFFF if exit_code is not None else None,
                "poll_error_type": poll_error_type,
                "native_log_lines_examined": len(lines),
                "native_log_categories": categories,
            }
            if self._request_failure is None:
                self._request_failure = observation
            _LOGGER.warning(
                "Local native request failed observation=%s",
                json.dumps(observation, sort_keys=True),
            )

    def properties(self, *, timeout_seconds: float | None = None) -> dict[str, Any]:
        client = self._require_client()
        self._ensure_running()
        try:
            response = client.get("/props", timeout=timeout_seconds)
            response.raise_for_status()
            value = response.json()
        except (httpx.HTTPError, ValueError) as error:
            raise LocalLlamaServerError(
                "llm.local.properties_unavailable",
                "local llama.cpp properties endpoint is unavailable",
            ) from error
        if not isinstance(value, dict):
            raise LocalLlamaServerError(
                "llm.local.properties_unavailable",
                "local llama.cpp properties response is invalid",
            )
        if self.state != LocalLlamaState.FAILED:
            self.state = (
                LocalLlamaState.SLEEPING
                if value.get("is_sleeping") is True
                else LocalLlamaState.READY
            )
        return value

    def wait_until_sleeping(self, timeout_seconds: float = 30.0) -> float:
        started = time.perf_counter()
        while time.perf_counter() - started < timeout_seconds:
            self._ensure_running()
            if self.properties().get("is_sleeping") is True:
                return time.perf_counter() - started
            time.sleep(0.2)
        raise LocalLlamaServerError(
            "llm.local.sleep_timeout",
            "local llama.cpp server did not enter idle sleep",
        )

    def memory(self) -> ProcessMemory:
        process = self._process
        self._ensure_running()
        assert process is not None
        return process_memory(process)

    def close(self, timeout_seconds: float = 5.0) -> dict[str, Any]:
        self._stop_requested.set()
        with self._lifecycle_lock:
            previous = self._last_close_result
            if previous is not None and previous["cleanup_complete"]:
                self.state = LocalLlamaState.STOPPED
                self._operation = "closed"
                return deepcopy(previous)
            return self._close_locked(timeout_seconds)

    def _close_locked(self, timeout_seconds: float) -> dict[str, Any]:
        process = self._process
        phase_before_close = self._operation
        self.state = LocalLlamaState.STOPPING
        self._operation = "closing"
        started = time.perf_counter()
        close_started_at = time.time_ns() // 1_000_000
        errors: list[dict[str, Any]] = []
        first_error: Exception | None = None

        def record_error(stage: str, error: Exception) -> None:
            nonlocal first_error
            if first_error is None:
                first_error = error
            errno = getattr(error, "errno", None) if isinstance(error, OSError) else None
            winerror = getattr(error, "winerror", None) if isinstance(error, OSError) else None
            errors.append({
                "stage": stage,
                "kind": (
                    "timeout" if isinstance(error, (subprocess.TimeoutExpired, TimeoutError))
                    else "os_error" if isinstance(error, OSError)
                    else "unexpected_error"
                ),
                "errno": errno if type(errno) is int else None,
                "winerror": winerror if type(winerror) is int else None,
            })

        def attempt(stage: str, action: Any) -> tuple[bool, Any]:
            try:
                return True, action()
            except Exception as error:
                record_error(stage, error)
                return False, None

        exit_code = None
        if process is not None:
            _, exit_code = attempt(
                "poll_before_close", lambda: self._poll_process(process, "close_before_terminate")
            )
        exited_before_close = exit_code is not None
        client = self._client
        if client is not None and attempt("client_close", client.close)[0]:
            self._client = None
        terminate_requested = process is not None and not exited_before_close
        kill_requested = False
        if terminate_requested:
            assert process is not None
            terminated, _ = attempt("terminate", process.terminate)
            if terminated:
                try:
                    exit_code = process.wait(timeout=timeout_seconds)
                    self._record_exit(exit_code, "close_after_terminate")
                except subprocess.TimeoutExpired:
                    pass
                except Exception as error:
                    record_error("wait_after_terminate", error)
            if exit_code is None:
                kill_requested = True
                attempt("kill", process.kill)
                waited, observed = attempt(
                    "wait_after_kill", lambda: process.wait(timeout=timeout_seconds)
                )
                if waited:
                    exit_code = observed
                    self._record_exit(exit_code, "close_after_kill")
        job = self._job
        if job is not None and attempt("job_close", job.close)[0]:
            self._job = None
            if process is not None and exit_code is None:
                waited, observed = attempt(
                    "wait_after_job_close", lambda: process.wait(timeout=timeout_seconds)
                )
                if waited:
                    exit_code = observed
                    self._record_exit(exit_code, "close_after_job_close")
        if process is not None:
            _, final_code = attempt(
                "poll_after_close", lambda: self._poll_process(process, "close_final_observation")
            )
            if final_code is not None:
                exit_code = final_code
        reaped = process is None or exit_code is not None
        if reaped:
            log_thread = self._log_thread
            drained = True
            if log_thread is not None:
                joined, _ = attempt("log_join", lambda: log_thread.join(timeout=1.0))
                drained = joined and not log_thread.is_alive()
                if drained:
                    self._log_thread = None
                elif joined:
                    record_error("log_join", TimeoutError())
            if drained and process is not None and process.stdout is not None:
                attempt("stdout_close", process.stdout.close)
        cleanup_complete = reaped and not errors
        if cleanup_complete:
            self._process = None
            self._token = ""
        self.state = LocalLlamaState.STOPPED if cleanup_complete else LocalLlamaState.FAILED
        self._operation = "closed" if cleanup_complete else "cleanup_incomplete"
        result = {
            "stopped": reaped,
            "forced": kill_requested,
            "exit_code": exit_code,
            "stop_seconds": time.perf_counter() - started,
            "pid": process.pid if process is not None else None,
            "started_at_unix_ms": self._process_started[1] if self._process_started else None,
            "close_started_at_unix_ms": close_started_at,
            "close_completed_at_unix_ms": time.time_ns() // 1_000_000,
            "phase_before_close": phase_before_close,
            "exited_before_close": exited_before_close,
            "terminate_requested": terminate_requested,
            "kill_requested": kill_requested,
            "reaped": reaped,
            "cleanup_complete": cleanup_complete,
            "errors": errors,
        }
        if self._first_close_result is None:
            self._first_close_result = result
        self._last_close_result = result
        _LOGGER.info("Local native process closed result=%s", json.dumps(result, sort_keys=True))
        if not cleanup_complete:
            raise LocalLlamaServerError(
                "llm.local.shutdown_incomplete",
                "local llama.cpp process cleanup is incomplete",
            ) from first_error
        return deepcopy(result)

    def native_process_diagnostics(self) -> dict[str, Any]:
        """Stored process facts only; never probes the process or HTTP endpoints."""

        started = self._process_started
        return deepcopy({
            "pid": started[0] if started else None,
            "started_at_unix_ms": started[1] if started else None,
            "state": self.state.value,
            "operation": self._operation,
            "exit_observation": self._exit_observation,
            "request_failure": self._request_failure,
            "first_close": self._first_close_result,
            "last_close": self._last_close_result,
        })

    def _record_exit(self, exit_code: int | None, phase: str) -> None:
        with self._lifecycle_lock:
            if exit_code is not None and self._exit_observation is None:
                self._exit_observation = {
                    "exit_code": exit_code,
                    "exit_code_u32": exit_code & 0xFFFFFFFF,
                    "observed_at_unix_ms": time.time_ns() // 1_000_000,
                    "phase": phase,
                }

    def _poll_process(self, process: subprocess.Popen[str], phase: str) -> int | None:
        exit_code = process.poll()
        self._record_exit(exit_code, phase)
        return exit_code

    def _close_after_failure(self, error: Exception) -> None:
        try:
            self.close()
        except Exception:
            error.add_note("local native process cleanup is incomplete; see stored diagnostics")

    def diagnostics(self) -> list[str]:
        return [self._redact(line) for line in self._log_lines]

    def __enter__(self) -> "LocalLlamaServerSession":
        self.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def _wait_ready(self, started: float) -> None:
        client = self._require_client()
        last_status: int | None = None
        while time.perf_counter() - started < self.start_timeout_seconds:
            self._ensure_running(starting=True)
            try:
                response = client.get("/health", timeout=2.0)
                last_status = response.status_code
                if response.status_code == 200:
                    return
            except httpx.HTTPError:
                pass
            time.sleep(0.1)
        raise LocalLlamaServerError(
            "llm.local.model_load_timeout",
            f"local model did not become ready; last status was {last_status}",
        )

    def _ensure_running(self, *, starting: bool = False) -> None:
        if self._stop_requested.is_set():
            raise LocalLlamaServerError(
                "llm.local.start_cancelled"
                if starting
                else "llm.local.request_cancelled",
                "local llama.cpp session is stopping",
                retryable=True,
            )
        process = self._process
        if process is None:
            raise LocalLlamaServerError(
                "llm.local.process_not_started",
                "local llama.cpp process is not started",
            )
        exit_code = self._poll_process(process, "startup" if starting else self._operation)
        if exit_code is not None:
            suffix = " while loading" if starting else ""
            raise LocalLlamaServerError(
                "llm.local.process_exited",
                f"local llama.cpp process exited with code {exit_code}{suffix}",
            )

    def _require_client(self) -> httpx.Client:
        if self._client is None:
            raise LocalLlamaServerError(
                "llm.local.process_not_started",
                "local llama.cpp HTTP client is not available",
            )
        return self._client

    def _start_log_drain(self, process: subprocess.Popen[str]) -> None:
        if process.stdout is None:
            return

        def drain() -> None:
            assert process.stdout is not None
            for line in process.stdout:
                self._log_lines.append(line.rstrip())

        thread = threading.Thread(
            target=drain,
            name=f"llama-log-{self.model_id}",
            daemon=True,
        )
        thread.start()
        self._log_thread = thread

    def _redact(self, value: str) -> str:
        redacted = value.replace(self._token, "[REDACTED]") if self._token else value
        for path in (
            self.catalog.deploy_root,
            self.catalog.runtime_directory,
            self.catalog.model_path(self.model_id),
        ):
            redacted = redacted.replace(str(path), "[LOCAL_ASSET]")
        return redacted[:1000]


def _available_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return int(probe.getsockname()[1])


def _text_only_messages(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, list) or not value:
        raise LocalLlamaServerError("llm.request_invalid", "messages are required")
    messages: list[dict[str, Any]] = []
    for item in value:
        if not isinstance(item, dict) or item.get("role") not in {
            "system",
            "user",
            "assistant",
            "tool",
        }:
            raise LocalLlamaServerError(
                "llm.request_invalid",
                "message role is invalid",
            )
        content = item.get("content")
        if isinstance(content, str):
            normalized = content
        elif isinstance(content, list):
            chunks: list[str] = []
            for part in content:
                if (
                    not isinstance(part, dict)
                    or part.get("type") != "text"
                    or not isinstance(part.get("text"), str)
                ):
                    raise LocalLlamaServerError(
                        "llm.local.text_only",
                        "the built-in local models accept text message parts only",
                    )
                chunks.append(part["text"])
            normalized = "".join(chunks)
        else:
            raise LocalLlamaServerError(
                "llm.request_invalid",
                "message content is invalid",
            )
        message = {"role": item["role"], "content": normalized}
        if item["role"] == "tool" and isinstance(item.get("tool_call_id"), str):
            message["tool_call_id"] = item["tool_call_id"]
        messages.append(message)
    leading_system_count = 0
    for message in messages:
        if message["role"] != "system":
            break
        leading_system_count += 1
    if leading_system_count > 1:
        merged_system = {
            "role": "system",
            "content": "\n\n".join(
                str(message["content"])
                for message in messages[:leading_system_count]
            ),
        }
        messages = [merged_system, *messages[leading_system_count:]]
    return messages


def _content_text(value: Any) -> str:
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        chunks = [
            part.get("text")
            for part in value
            if isinstance(part, dict) and isinstance(part.get("text"), str)
        ]
        if chunks:
            return "".join(chunks)
    raise ValueError("response message contains no text")


def _normalized_usage(value: Any) -> dict[str, Any] | None:
    if not isinstance(value, dict):
        return None
    input_tokens = value.get("prompt_tokens")
    output_tokens = value.get("completion_tokens")
    total_tokens = value.get("total_tokens")
    if not isinstance(total_tokens, int):
        total_tokens = (
            input_tokens + output_tokens
            if isinstance(input_tokens, int) and isinstance(output_tokens, int)
            else None
        )
    return {
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "total_tokens": total_tokens,
        "provider_usage": value,
    }


def _validate_classification(value: Any) -> None:
    if not isinstance(value, dict) or set(value) != {
        "category",
        "confidence",
        "reason",
        "signals",
    }:
        raise ValueError("classification shape is invalid")
    if value["category"] not in RESOURCE_CATEGORIES:
        raise ValueError("classification category is invalid")
    confidence = value["confidence"]
    if not isinstance(confidence, (int, float)) or isinstance(confidence, bool):
        raise ValueError("classification confidence is invalid")
    if not 0 <= float(confidence) <= 1:
        raise ValueError("classification confidence is outside the allowed range")
    if not isinstance(value["reason"], str) or not value["reason"]:
        raise ValueError("classification reason is invalid")
    if not isinstance(value["signals"], list) or not all(
        isinstance(item, str) for item in value["signals"]
    ):
        raise ValueError("classification signals are invalid")
