from __future__ import annotations

import threading
import time
import math
from collections.abc import Callable, Mapping
from typing import Any


CONNECTION_TEST_TIMEOUT_SECONDS = 30.0


class ConnectionTestUnavailable(Exception):
    def __init__(self, code: str, *, unsupported: bool = False) -> None:
        self.code = code
        self.unsupported = unsupported


class ModelConnectionTester:
    """One explicit, non-retrying probe; never returns provider content/errors."""

    def __init__(self, *, timeout_seconds: float = CONNECTION_TEST_TIMEOUT_SECONDS) -> None:
        self.timeout_seconds = timeout_seconds
        self._in_flight = threading.Lock()

    def run(
        self,
        payload: object,
        prepare: Callable[[str, str], tuple[str, Callable[[], None]]],
    ) -> dict[str, Any]:
        started = time.monotonic()
        operation = None

        def result(status: str, code: str) -> dict[str, Any]:
            return {"status": status, "code": code, "operation": operation,
                    "elapsed_ms": max(0, round((time.monotonic() - started) * 1000))}

        if (not isinstance(payload, Mapping) or set(payload) != {"channel_id", "model_id"}
                or any(not isinstance(value, str) or not value or len(value) > 128
                       or any(ord(character) < 33 or ord(character) > 126 for character in value)
                       for value in payload.values())):
            return result("failed", "request_invalid")
        if not self._in_flight.acquire(blocking=False):
            return result("busy", "test_in_flight")
        try:
            operation, call = prepare(payload["channel_id"], payload["model_id"])
        except ConnectionTestUnavailable as error:
            self._in_flight.release()
            return result("unsupported" if error.unsupported else "failed", error.code)
        except Exception:
            self._in_flight.release()
            return result("failed", "configuration_unavailable")
        finished = threading.Event()
        outcome = ["success", "connection_ok"]

        def execute() -> None:
            try:
                call()
            except ConnectionTestUnavailable as error:
                outcome[:] = ["unsupported" if error.unsupported else "failed", error.code]
            except Exception:
                outcome[:] = ["failed", "provider_failed"]
            finally:
                # A timed-out worker retains the fence until it actually exits.
                # Repeated clicks cannot start overlapping paid requests.
                self._in_flight.release()
                finished.set()

        threading.Thread(target=execute, name="model-connection-test", daemon=True).start()
        if not finished.wait(self.timeout_seconds):
            return result("timeout", "test_timeout")
        return result(*outcome)


def require_connection_output(operation: str, data: object, artifacts: object = ()) -> None:
    value = data if isinstance(data, dict) else {}
    if operation == "chat":
        valid = isinstance(value.get("text"), str) and bool(value["text"].strip())
    elif operation == "embedding":
        vectors = value.get("embeddings")
        valid = (isinstance(vectors, list) and bool(vectors)
                 and all(isinstance(vector, list) and bool(vector)
                         and all(type(number) in {int, float} and math.isfinite(number)
                                 for number in vector) for vector in vectors))
    elif operation == "rerank":
        valid = isinstance(value.get("results"), list) and bool(value["results"])
    elif operation == "text_to_speech":
        valid = bool(artifacts) and all(
            getattr(item, "sources", ()) and all(source.value for source in item.sources)
            for item in artifacts
        )
    elif operation == "speech_to_text":
        # Silence can legitimately produce an empty transcription. The probe
        # validates transport/response shape, not recognition quality.
        valid = isinstance(value.get("text"), str)
    else:
        valid = False
    if not valid:
        raise ConnectionTestUnavailable("response_invalid")
