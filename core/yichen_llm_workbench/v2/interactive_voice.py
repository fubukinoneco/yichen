"""Native conversation voice admission; audio is not a chat/Task attachment."""

from __future__ import annotations

import base64
import binascii
import hashlib
import sqlite3
import struct
import threading
import time
from collections.abc import Callable
from concurrent.futures import Future, ThreadPoolExecutor, TimeoutError, wait
from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field

from ..contracts import JobRequest, Operation, RouteRequest
from ..providers import ProviderExecutionError
from ..voice_provider import VOICE_INPUT_MAX_BYTES, VOICE_OUTPUT_MAX_BYTES, VOICE_TEXT_MAX_BYTES
from .agent_runtime.contracts import InteractiveBinding, InteractiveError, ObjectId
from .contracts import canonical_sha256
from .furnace_client import FurnaceTransportError
from .provider_media import ProviderInputMaterializationError
from .task_runtime_provider import CurrentProviderSubmissionState
from .task_runtime_state import (
    RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeAttemptToken, RuntimeDataRef, RuntimeTaskOwner, RuntimeValueRef,
)


VOICE_STATUS = "llm.interactive.voice.status"
VOICE_STAGE_CHUNK = "llm.interactive.voice.stage_chunk"
VOICE_TRANSCRIBE = "llm.interactive.voice.transcribe"
VOICE_DISCARD = "llm.interactive.voice.discard"
VOICE_SPEAK = "llm.interactive.voice.speak"
VOICE_MAX_CHUNK_BYTES = 256 * 1024
VOICE_MAX_DURATION_MS = 60_000
_STAGED_LIMIT = 8 * 1024 * 1024
_MEMORY_ROWS = 128
_DURABLE_ROWS = 65_536
_RECORD_SECONDS = 15 * 60
_MAX_IN_FLIGHT = 2
_RESULT_CACHE_BYTES = 4 * 1024 * 1024
_ADMISSION_SECONDS = 6.0
_WAIT_SECONDS = 75.0


class VoiceEffectError(InteractiveError):
    def __init__(self, reason, *, unknown=False):
        super().__init__("llm.interactive.voice." + reason)
        self.unknown = unknown


class _RetainedVoiceEffect(VoiceEffectError):
    def __init__(self, signal=None, reconcile=None):
        super().__init__("outcome_unknown", unknown=True)
        self.signal, self.reconcile = signal, reconcile


class _Scope(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    project_id: ObjectId
    conversation_id: ObjectId


class _Status(_Scope):
    request_id: ObjectId | None = None


class _Request(_Scope):
    request_id: ObjectId


class _Chunk(_Request):
    offset: int = Field(ge=0, le=VOICE_INPUT_MAX_BYTES)
    total_bytes: int = Field(gt=44, le=VOICE_INPUT_MAX_BYTES)
    duration_ms: int = Field(ge=1, le=VOICE_MAX_DURATION_MS)
    sha256: str = Field(pattern=r"^[a-f0-9]{64}$")
    chunk_base64: str = Field(min_length=4, max_length=4 * ((VOICE_MAX_CHUNK_BYTES + 2) // 3))


class _Speak(_Request):
    text: str = Field(min_length=1, max_length=VOICE_TEXT_MAX_BYTES)


class _Discard(_Request):
    operation: Literal["speech_to_text", "text_to_speech"] | None = None


VOICE_REQUESTS = {
    VOICE_STATUS: _Status, VOICE_STAGE_CHUNK: _Chunk, VOICE_TRANSCRIBE: _Request,
    VOICE_DISCARD: _Discard, VOICE_SPEAK: _Speak,
}
VOICE_OPERATIONS = frozenset(VOICE_REQUESTS)


@dataclass(slots=True)
class _Receipt:
    request_id: str
    operation: Operation
    owner_epoch: int
    state: str
    fingerprint: str
    deadline: float
    duration_ms: int = 0
    total_bytes: int = 0
    input: bytearray = field(default_factory=bytearray, repr=False)
    output: dict = field(default_factory=dict, repr=False)
    code: str | None = None
    cancelled: threading.Event = field(default_factory=threading.Event, repr=False)

    def projection(self) -> dict:
        return {"request_id": self.request_id, "operation": self.operation.value, "state": self.state,
                **({"code": self.code} if self.code else {}), **self.output}


def _checked_wav(raw: bytes, duration_ms: int) -> None:
    try:
        riff, size, wave, fmt, fmt_size, codec, channels, rate, byte_rate, align, bits, data, data_size = (
            struct.unpack_from("<4sI4s4sIHHIIHH4sI", raw))
    except struct.error:
        raise VoiceEffectError("recording_invalid") from None
    if ((riff, wave, fmt, data) != (b"RIFF", b"WAVE", b"fmt ", b"data")
            or (fmt_size, codec, channels, rate, byte_rate, align, bits) != (16, 1, 1, 16_000, 32_000, 2, 16)
            or size != len(raw) - 8 or data_size != len(raw) - 44 or data_size % 2
            or not 0 < data_size <= VOICE_MAX_DURATION_MS * 32 or abs(duration_ms - data_size / 32) > 1):
        raise VoiceEffectError("recording_invalid")


class ConversationVoiceService:
    def __init__(self, root: Path):
        self._database = root / "interactive_voice_receipts.sqlite3"
        self._connection = None
        self._lock = threading.RLock()
        self._executor = ThreadPoolExecutor(max_workers=_MAX_IN_FLIGHT, thread_name_prefix="workbench-voice")
        self._records: dict[str, _Receipt] = {}
        self._preparing: dict[str, tuple[_Receipt, Future]] = {}
        self._running = 0
        self._closed = False

    def _store(self):
        if self._connection is None:
            if self._database.is_symlink():
                raise VoiceEffectError("receipt_unavailable")
            connection = sqlite3.connect(self._database, timeout=2.0, check_same_thread=False)
            try:
                connection.execute("PRAGMA synchronous=FULL")
                connection.execute("CREATE TABLE IF NOT EXISTS voice_request ("
                                   "request_key TEXT PRIMARY KEY, operation TEXT NOT NULL, fingerprint TEXT NOT NULL, "
                                   "state TEXT NOT NULL, code TEXT)")
                connection.commit()
            except sqlite3.Error:
                connection.close()
                raise
            self._connection = connection
        return self._connection

    def _durable(self, key):
        return self._store().execute("SELECT operation, fingerprint, state, code FROM voice_request WHERE request_key=?",
                                     (key,)).fetchone()

    def _existing(self, key, request_id, epoch):
        record = self._records.get(key)
        if record is not None:
            if record.owner_epoch != epoch:
                raise VoiceEffectError("authority_changed")
            return record.projection()
        row = self._durable(key)
        if row is None:
            return None
        operation, _fingerprint, state, code = row
        if state == "pending":
            state, code = "unknown", "llm.interactive.voice.outcome_unknown"
        if state == "completed":
            state, code = "discarded", "llm.interactive.voice.output_expired"
        return {"request_id": request_id, "operation": operation, "state": state, **({"code": code} if code else {})}

    @staticmethod
    def _key(binding, request_id):
        return canonical_sha256([binding.subject_id, binding.project_id, binding.conversation_id, request_id])

    def _prune(self):
        now = time.monotonic()
        for key, record in tuple(self._records.items()):
            if key not in self._preparing and record.deadline <= now and record.state != "pending":
                self._records.pop(key)

    def dispatch(self, operation, request, *, binding, is_current, model_ref_for, admit_effect, run_effect):
        if not is_current():
            raise VoiceEffectError("authority_changed")
        request_id, epoch = request.request_id, binding.owner_epoch
        key = None if request_id is None else self._key(binding, request_id)
        try:
            if operation in {VOICE_TRANSCRIBE, VOICE_SPEAK}:
                return self._admit(key, request, epoch, operation, is_current, admit_effect, run_effect)
            with self._lock:
                if self._closed:
                    raise VoiceEffectError("runtime_unavailable")
                self._prune()
                if operation == VOICE_STAGE_CHUNK:
                    return self._stage(key, request, epoch)
                if operation == VOICE_DISCARD:
                    return self._discard(key, request, epoch)
                result = None if key is None else self._existing(key, request_id, epoch)
            status = {"stt_available": model_ref_for(Operation.SPEECH_TO_TEXT) is not None,
                      "tts_available": model_ref_for(Operation.TEXT_TO_SPEECH) is not None,
                      "max_chunk_bytes": VOICE_MAX_CHUNK_BYTES, "max_part_bytes": VOICE_INPUT_MAX_BYTES,
                      "max_duration_ms": VOICE_MAX_DURATION_MS}
            return status if result is None else {**status, "request": result}
        except sqlite3.Error:
            raise VoiceEffectError("receipt_unavailable") from None

    def _stage(self, key, request, epoch):
        if self._durable(key) is not None:
            raise VoiceEffectError("request_already_admitted")
        try:
            chunk = base64.b64decode(request.chunk_base64, validate=True)
        except (ValueError, binascii.Error):
            raise VoiceEffectError("recording_invalid") from None
        if not chunk or len(chunk) > VOICE_MAX_CHUNK_BYTES or request.offset + len(chunk) > request.total_bytes:
            raise VoiceEffectError("recording_invalid")
        record = self._records.get(key)
        if record is None:
            if key in self._preparing:
                raise VoiceEffectError("request_conflict")
            if request.offset != 0 or len(self._records) >= _MEMORY_ROWS:
                raise VoiceEffectError("staging_unavailable")
            record = _Receipt(request.request_id, Operation.SPEECH_TO_TEXT, epoch, "staging", request.sha256,
                              time.monotonic() + _RECORD_SECONDS, request.duration_ms, request.total_bytes)
            self._records[key] = record
        if (record.state != "staging" or record.owner_epoch != epoch or record.fingerprint != request.sha256
                or record.total_bytes != request.total_bytes or record.duration_ms != request.duration_ms):
            raise VoiceEffectError("request_conflict")
        end = request.offset + len(chunk)
        if request.offset == len(record.input):
            if sum(len(item.input) for item in self._records.values()) + len(chunk) > _STAGED_LIMIT:
                raise VoiceEffectError("staging_unavailable")
            record.input.extend(chunk)
        elif end > len(record.input) or record.input[request.offset:end] != chunk:
            raise VoiceEffectError("request_conflict")
        record.deadline = time.monotonic() + _RECORD_SECONDS
        return {"request_id": request.request_id, "received_bytes": len(record.input),
                "total_bytes": record.total_bytes, "complete": len(record.input) == record.total_bytes}

    def _discard(self, key, request, epoch):
        current = self._existing(key, request.request_id, epoch)
        preparing = self._preparing.get(key)
        record = self._records.get(key) if preparing is None else preparing[0]
        if record is not None and record.owner_epoch != epoch:
            raise VoiceEffectError("authority_changed")
        operation = (current["operation"] if current is not None else record.operation.value if record is not None
                     else request.operation or Operation.SPEECH_TO_TEXT.value)
        if request.operation is not None and request.operation != operation:
            raise VoiceEffectError("request_conflict")
        if record is not None:
            record.cancelled.set()
            record.input.clear()
            record.output.clear()
            record.state = "discarded"
            record.code = None
        with self._store() as connection:
            if not connection.execute("UPDATE voice_request SET state='discarded', code=NULL WHERE request_key=?",
                                      (key,)).rowcount:
                if connection.execute("SELECT COUNT(*) FROM voice_request").fetchone()[0] >= _DURABLE_ROWS:
                    raise VoiceEffectError("receipt_capacity")
                # A stop can overtake its stage/speak invocation. Persist a
                # no-dispatch receipt even when admission has not arrived yet.
                connection.execute("INSERT INTO voice_request VALUES (?, ?, '', 'discarded', NULL)", (key, operation))
        return {"request_id": request.request_id, "operation": operation, "state": "discarded"}

    def _admit(self, key, request, epoch, command, is_current, admit_effect, run_effect):
        operation = Operation.SPEECH_TO_TEXT if command == VOICE_TRANSCRIBE else Operation.TEXT_TO_SPEECH
        text = None
        if operation is Operation.TEXT_TO_SPEECH:
            text = request.text.strip()
            if not text or len(text.encode("utf-8")) > VOICE_TEXT_MAX_BYTES:
                raise VoiceEffectError("text_invalid")
            fingerprint = hashlib.sha256(text.encode("utf-8")).hexdigest()
        assert key is not None
        with self._lock:
            if self._closed:
                raise VoiceEffectError("runtime_unavailable")
            self._prune()
            row = self._durable(key)
            if row is not None:
                if row[0] != operation.value or (text is not None and row[1] != fingerprint
                        and not (row[2] == "discarded" and row[1] == "")):
                    raise VoiceEffectError("request_conflict")
                return self._existing(key, request.request_id, epoch)
            previous = self._preparing.get(key)
            if previous is not None:
                record, completion = previous
                if record.owner_epoch != epoch:
                    raise VoiceEffectError("authority_changed")
                if record.operation is not operation or (text is not None and record.fingerprint != fingerprint):
                    raise VoiceEffectError("request_conflict")
            else:
                if self._running >= _MAX_IN_FLIGHT:
                    raise VoiceEffectError("busy")
                record = self._records.get(key)
                if text is None:
                    if (record is None or record.owner_epoch != epoch or record.state != "staging"
                            or len(record.input) != record.total_bytes):
                        raise VoiceEffectError("recording_unavailable")
                    content = bytes(record.input)
                    fingerprint = hashlib.sha256(content).hexdigest()
                    if fingerprint != record.fingerprint:
                        raise VoiceEffectError("recording_invalid")
                    _checked_wav(content, record.duration_ms)
                else:
                    if record is not None or len(self._records) + len(self._preparing) >= _MEMORY_ROWS:
                        raise VoiceEffectError("request_conflict")
                    content = text
                    record = _Receipt(request.request_id, operation, epoch, "staging", fingerprint,
                                      time.monotonic() + _RECORD_SECONDS)
                completion = Future()
                self._preparing[key] = (record, completion)
                self._running += 1
        if previous is not None:
            try:
                completion.result(timeout=_ADMISSION_SECONDS)
            except TimeoutError:
                raise VoiceEffectError("outcome_unknown", unknown=True) from None
            if not is_current():
                raise VoiceEffectError("authority_changed")
            with self._lock:
                if self._closed:
                    raise VoiceEffectError("runtime_unavailable")
                return self._existing(key, request.request_id, epoch)

        admitted, queued = None, False
        try:
            try:
                # Bind and stage the exact input outside the receipt lock. A
                # discard may overtake preparation, but no model job can yet run.
                admitted = admit_effect(execution_id="voice-" + key + "-" + uuid4().hex,
                                        operation=operation, content=content, cancelled=record.cancelled)
            except VoiceEffectError:
                with self._lock:
                    result = (self._existing(key, request.request_id, epoch)
                              if record.cancelled.is_set() and not self._closed else None)
                    if result is None or result["state"] != "discarded":
                        raise
            else:
                try:
                    live = admitted.is_current()
                    with self._lock:
                        if self._closed:
                            raise VoiceEffectError("runtime_unavailable")
                        if record.cancelled.is_set() and self._durable(key) is not None:
                            result = self._existing(key, request.request_id, epoch)
                        elif not live or record.cancelled.is_set():
                            raise VoiceEffectError("authority_changed")
                        else:
                            with self._store() as connection:
                                if connection.execute("SELECT COUNT(*) FROM voice_request").fetchone()[0] >= _DURABLE_ROWS:
                                    raise VoiceEffectError("receipt_capacity")
                                # The durable receipt precedes any dispatch. A
                                # restart may report Unknown but cannot replay it.
                                connection.execute("INSERT INTO voice_request VALUES (?, ?, ?, 'pending', NULL)",
                                                   (key, operation.value, fingerprint))
                            self._records[key] = record
                            record.state = "pending"
                            record.input.clear()
                            try:
                                self._executor.submit(self._run, key, record, admitted, run_effect)
                            except RuntimeError:
                                record.state, record.code = "failed", "llm.interactive.voice.runtime_unavailable"
                                with self._store() as connection:
                                    connection.execute("UPDATE voice_request SET state=?, code=? WHERE request_key=?",
                                                       (record.state, record.code, key))
                            else:
                                queued = True
                            result = record.projection()
                finally:
                    if not queued:
                        admitted.release_unstarted()
            completion.set_result(None)
            return result
        except BaseException as error:
            completion.set_exception(error)
            raise
        finally:
            with self._lock:
                self._preparing.pop(key)
                if not queued:
                    self._running -= 1

    def _run(self, key, record, admitted, run_effect):
        state, code, output = "unknown", "llm.interactive.voice.outcome_unknown", {}
        deferred = None
        try:
            if not admitted.is_current():
                raise VoiceEffectError("authority_changed")
            output = run_effect(admission=admitted)
            state, code = "completed", None
        except VoiceEffectError as error:
            state, code = ("unknown" if error.unknown else "failed"), error.code
            if isinstance(error, _RetainedVoiceEffect):
                deferred = error
        except Exception:
            pass
        finally:
            try:
                admitted.release_unstarted()
            finally:
                if state == "completed" and not admitted.is_current():
                    state, code, output = "failed", "llm.interactive.voice.authority_changed", {}
                with self._lock:
                    self._running -= 1
                    if not self._closed and record.state == "pending":
                        if record.cancelled.is_set():
                            state, code, output = "discarded", None, {}
                        try:
                            with self._store() as connection:
                                connection.execute("UPDATE voice_request SET state=?, code=? WHERE request_key=?",
                                                   (state, code, key))
                        except sqlite3.Error:
                            state, code, output = "unknown", "llm.interactive.voice.receipt_unavailable", {}
                        record.state, record.code, record.output = state, code, output
                        record.deadline = time.monotonic() + _RECORD_SECONDS
                        self._bound_results()
                if deferred is not None and deferred.signal is not None:
                    deferred.signal.add_done_callback(lambda _: self._schedule_reconcile(deferred.reconcile))

    def _bound_results(self):
        outputs = sorted(((record.deadline, key, record) for key, record in self._records.items() if record.output))
        size = sum(sum(len(value.encode("utf-8")) for value in record.output.values()) for _, _, record in outputs)
        for _, key, record in outputs:
            if size <= _RESULT_CACHE_BYTES:
                break
            size -= sum(len(value.encode("utf-8")) for value in record.output.values())
            self._records.pop(key, None)

    def _schedule_reconcile(self, reconcile):
        def completed():
            reconcile()
        try:
            self._executor.submit(completed)
        except RuntimeError:
            # The owning provider runtime drains physical responsibility on stop.
            return

    def close(self):
        with self._lock:
            if self._closed:
                return
            self._closed = True
            for record in self._records.values():
                record.cancelled.set()
                record.input.clear()
                record.output.clear()
            preparing = tuple(self._preparing.values())
            for record, _ in preparing:
                record.cancelled.set()
            self._records.clear()
            if self._connection is not None:
                self._connection.close()
                self._connection = None
        # Queued owners still need to retire their inputs and snapshots.
        self._executor.shutdown(wait=True)
        wait(tuple(future for _, future in preparing), timeout=_ADMISSION_SECONDS)


@dataclass(frozen=True, slots=True)
class _VoiceAdmission:
    kernel: object = field(repr=False)
    owner: RuntimeTaskOwner = field(repr=False)
    token: RuntimeAttemptToken
    request: JobRequest = field(repr=False)
    grant_current: Callable[[], bool] = field(repr=False)
    cancelled: threading.Event = field(repr=False)
    copied: bool

    def is_current(self):
        try:
            return (self.kernel._phase == "active" and not self.cancelled.is_set()
                    and self.grant_current() is True)
        except Exception:
            return False

    def release_unstarted(self):
        with self.kernel._dispatch_lock:
            if (self.kernel._current_tasks.get(self.request.job_id) is not self.owner
                    or self.owner.attempt(self.token).status is not RuntimeAttemptStatus.CLAIMED):
                return
            self.owner.accept_result(command_id="result", token=self.token, outcome=RuntimeAttemptStatus.NOT_EXECUTED,
                                     result_ref=RuntimeDataRef("voice-not-executed"), usage_ref=RuntimeDataRef("voice-usage"))
            self.owner.request_terminal(expected=self.owner.snapshot().version, command_id="terminal",
                                        terminal_ref=RuntimeDataRef("voice-terminal"))
        self.retire()

    def retire(self, *, registered=None):
        kernel, owner, execution_id = self.kernel, self.owner, self.request.job_id
        provider = kernel._current_provider_executor
        if registered is not None:
            if registered:
                provider.consume_terminal(owner, self.token)
            provider.release_session(owner)
        if self.copied:
            kernel._provider_runtime_host.release_managed_inputs(execution_id)
        owner.retire(expected=owner.snapshot().version, command_id="retire")
        kernel.retire_current_task(execution_id, owner)
        kernel._release_furnace_snapshot(execution_id)
        kernel._current_tasks.forget_retired(owner)


_VOICE_FAILURES = {
    "furnace.busy": "busy",
    "furnace.authority_revoked": "authority_changed",
    "furnace.channel_deleted": "channel_deleted",
    "llm.workbench.channels.revoked": "authority_changed",
    "llm.workbench.channels.channel_revoked": "channel_revoked",
    "llm.interactive.voice.authority_changed": "authority_changed",
}


def admit_voice_effect(kernel, *, binding, execution_id, operation, content, model_option_ref, is_current, model_allowed, cancelled):
    if (type(binding) is not InteractiveBinding or binding.child is not None
            or operation not in {Operation.SPEECH_TO_TEXT, Operation.TEXT_TO_SPEECH}
            or cancelled.is_set() or is_current() is not True):
        raise VoiceEffectError("authority_changed")
    if (operation is Operation.SPEECH_TO_TEXT and type(content) is not bytes
            or operation is Operation.TEXT_TO_SPEECH and type(content) is not str):
        raise VoiceEffectError("request_invalid")
    provider = kernel._current_provider_executor
    try:
        with kernel._provider_config_lock:
            if kernel._phase != "active":
                raise VoiceEffectError("runtime_unavailable")
            identity = kernel._provider_catalog_identity
            if identity is not None:
                kernel._provider_catalog_authority.require_published(identity)
            model_ref = model_option_ref
            registration = next((item for item in kernel._provider_routes if item.route.model_option_ref == model_ref), None)
            if registration is None:
                raise VoiceEffectError("model_unavailable")
            option = kernel.control_settings._model_options.ensure_configurable(model_ref, role=operation.value)
            selected = registration.private_route_binding
            if not option.selectable or option.private_route_binding != selected or selected.reviewer_only:
                raise VoiceEffectError("model_unavailable")
            channel = next((item for item in kernel._provider_runtime._channels_config.channels
                            if item.channel_id == selected.channel_id), None)
            if channel is None:
                raise VoiceEffectError("model_unavailable")
            cache = kernel.configuration.shared_channel_cache
            if cache is not None:
                state = cache.fence.current()
                grant = cache.providers.grant_for_dispatch(channel)
                if (state.status == "unavailable" or state.status == "ready"
                        and (grant is None or state.channel_grants.get(channel.channel_id) != grant)):
                    raise VoiceEffectError("model_unavailable")
            route = provider.resolve_route(RouteRequest(channel_id=selected.channel_id, model_id=selected.model_id,
                operation=operation, definition_fingerprint=selected.definition_fingerprint))
            channel = channel.model_copy(deep=True)
            catalog_generation = None if identity is None else identity[0]
    except VoiceEffectError:
        raise
    except (RuntimeError, ValueError, OSError):
        raise VoiceEffectError("model_unavailable") from None
    if cancelled.is_set() or is_current() is not True:
        raise VoiceEffectError("authority_changed")
    if model_allowed(model_ref) is not True:
        raise VoiceEffectError("model_unavailable")

    def grant_current():
        return is_current() is True and model_allowed(model_ref) is True

    snapshot, copied, accepted = None, False, False
    try:
        # This scope is the original voice request, not a conversation turn.
        try:
            snapshot = kernel._bind_furnace(kind="interactive", scope_id=execution_id, parent_id=binding.conversation_id,
                                            routes=((registration, operation),), catalog_generation=catalog_generation)
        except FurnaceTransportError as error:
            raise VoiceEffectError(_VOICE_FAILURES.get(error.code, "model_unavailable")) from None
        if kernel._furnace is not None and snapshot is None:
            raise VoiceEffectError("model_unavailable")
        if cancelled.is_set() or not grant_current():
            raise VoiceEffectError("authority_changed")
        if operation is Operation.SPEECH_TO_TEXT:
            copied = True
            try:
                inputs = provider.materialize_voice_copy(execution_id=execution_id, wav=content)
                payload = inputs.extend_input({"asset_id": inputs.asset_ids[0]})
            except (ProviderInputMaterializationError, OSError):
                raise VoiceEffectError("recording_invalid") from None
        else:
            payload = {"text": content}
        request = JobRequest.model_construct(job_id=execution_id, step_id="voice", operation=operation,
                                             **route, input=payload)
        with kernel._dispatch_lock:
            owner = kernel._current_tasks.admit(execution_id=execution_id, command_id=execution_id,
                                               admission=RuntimeValueRef("interactive-voice", operation.value))
            token = owner.claim_attempt(expected=owner.snapshot().version, command_id="claim", attempt_id=request.step_id,
                kind=RuntimeAttemptKind.MODEL, request_ref=RuntimeDataRef("voice-request")).attempt
            kernel._admitted_routes[execution_id] = (*route.items(), ("operation", operation))
            kernel._admitted_provider_routes[execution_id] = registration, channel
            if snapshot is not None:
                kernel._admitted_furnace[execution_id] = kernel._owned_furnace[execution_id] = snapshot
        accepted = True
        return _VoiceAdmission(kernel, owner, token, request, grant_current, cancelled, copied)
    finally:
        if not accepted:
            try:
                if copied:
                    kernel._provider_runtime_host.release_managed_inputs(execution_id)
            finally:
                if snapshot is not None:
                    kernel._furnace.release(snapshot)


def _voice_output(operation, output):
    data = output.get("data") if isinstance(output, dict) else None
    if isinstance(data, dict):
        if operation is Operation.SPEECH_TO_TEXT:
            text = data.get("text")
            if isinstance(text, str) and text.strip() and len(text.encode("utf-8")) <= 24_000:
                return {"text": text.strip()}
        else:
            encoded, mime = data.get("audio_base64"), data.get("mime_type")
            if (isinstance(encoded, str) and len(encoded) <= 4 * ((VOICE_OUTPUT_MAX_BYTES + 2) // 3)
                    and isinstance(mime, str) and mime in {"audio/wav", "audio/mpeg"}):
                try:
                    raw = base64.b64decode(encoded, validate=True)
                except (ValueError, binascii.Error):
                    raw = b""
                if 12 <= len(raw) <= VOICE_OUTPUT_MAX_BYTES and (
                    (raw.startswith(b"RIFF") and raw[8:12] == b"WAVE") if mime == "audio/wav" else
                    raw.startswith(b"ID3") or (raw[0] == 0xFF and raw[1] & 0xE0 == 0xE0)
                ):
                    return {"audio_base64": encoded, "mime_type": mime}
    raise VoiceEffectError("provider_failed")


def execute_voice_effect(kernel, *, admission):
    if type(admission) is not _VoiceAdmission or admission.kernel is not kernel or not admission.is_current():
        raise VoiceEffectError("authority_changed")
    owner, token, request, cancelled = admission.owner, admission.token, admission.request, admission.cancelled
    with kernel._dispatch_lock:
        if (kernel._current_tasks.get(request.job_id) is not owner or cancelled.is_set()
                or owner.attempt(token).status is not RuntimeAttemptStatus.CLAIMED):
            raise VoiceEffectError("authority_changed")
        owner.mark_dispatched(expected=owner.snapshot().version, command_id="dispatch", token=token)
    provider = kernel._current_provider_executor
    shared = kernel._furnace is not None
    deadline = time.monotonic() + _WAIT_SECONDS
    wire_started = False
    wire_observed = False

    def check_current():
        if not admission.is_current():
            raise ProviderExecutionError("llm.interactive.voice.authority_changed",
                                         "The authorized voice request changed before dispatch.")

    def observe(kind, payload):
        nonlocal wire_started, wire_observed
        if kind == "model_request":
            if payload.get("transport") != "furnace":
                check_current()
            wire_started = True
        elif kind == "model_response":
            wire_observed = (payload.get("status_code") is not None or payload.get("physical_outcome") == "succeeded") \
                and payload.get("body_complete") is True

    observe.furnace_check = check_current

    def physical_outcome(result):
        if result.get("output") is not None or result.get("late_output") is not None:
            return RuntimeAttemptStatus.COMPLETED
        started = result.get("physically_started") is True if shared else wire_started
        return RuntimeAttemptStatus.FAILED if started else RuntimeAttemptStatus.NOT_EXECUTED

    def settle(outcome, *, registered, resolving=False):
        accept = owner.resolve_unknown if resolving else owner.accept_result
        accept(command_id="resolution" if resolving else "result", token=token, outcome=outcome,
            result_ref=RuntimeDataRef("voice-result"), usage_ref=RuntimeDataRef("voice-usage"))
        if not resolving:
            owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                                   terminal_ref=RuntimeDataRef("voice-terminal"))
        admission.retire(registered=registered)

    def unsettled(signal=None):
        owner.accept_result(command_id="result", token=token, outcome=RuntimeAttemptStatus.UNKNOWN,
            result_ref=RuntimeDataRef("voice-unknown"), usage_ref=RuntimeDataRef("voice-usage-unknown"))
        owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                               terminal_ref=RuntimeDataRef("voice-unknown-terminal"))

        if shared:
            def observed(proof):
                outcome = {"succeeded": RuntimeAttemptStatus.COMPLETED, "failed": RuntimeAttemptStatus.FAILED,
                           "not_executed": RuntimeAttemptStatus.NOT_EXECUTED}.get(proof.get("effect"))
                if outcome is None or proof.get("physical_finished") is not True:
                    return False
                with kernel._application_operation_scope():
                    settle(outcome, registered=True, resolving=True)
                # The public receipt is immutable Unknown; no late output.
                return True

            def abandon_delivery():
                with kernel._application_operation_scope():
                    if (kernel._current_tasks.get(request.job_id) is not owner
                            or owner.attempt(token).status is not RuntimeAttemptStatus.UNKNOWN):
                        return True
                    # End this requester's delivery only. Furnace owns physical
                    # work and the public receipt/attempt remain Unknown.
                    kernel._release_furnace_snapshot(request.job_id)
                    if admission.copied:
                        try:
                            reader_done = (signal if signal is not None else provider.completion_signal(owner, token)).done()
                        except (KeyError, RuntimeError):
                            reader_done = (provider.submission_outcome(owner, token).state
                                           is CurrentProviderSubmissionState.NOT_REGISTERED)
                        if not reader_done:
                            return False
                        kernel._provider_runtime_host.release_managed_inputs(request.job_id)
                return True

            kernel.responsibility_observer.watch_model(owner=owner, token=token, on_result=observed,
                                                        on_abandon=abandon_delivery, deadline=deadline)
            return VoiceEffectError("outcome_unknown", unknown=True)

        def reconcile():
            with kernel._application_operation_scope():
                result = provider.wait(owner, token, timeout_seconds=0)
                if not result.get("physical_finished"):
                    return False
                settle(physical_outcome(result), registered=True, resolving=True)
                return True

        return _RetainedVoiceEffect(signal, reconcile)

    rejected = False
    try:
        provider.submit(owner, token, request, wire_observer=observe)
    except Exception as error:
        try:
            outcome = provider.submission_outcome(owner, token)
        except Exception:
            raise unsettled() from None
        if outcome.state is CurrentProviderSubmissionState.NOT_REGISTERED:
            settle(RuntimeAttemptStatus.NOT_EXECUTED, registered=False)
            raise VoiceEffectError(_VOICE_FAILURES.get(getattr(error, "code", None), "dispatch_denied")) from None
        if outcome.state is CurrentProviderSubmissionState.UNKNOWN:
            raise unsettled() from None
        rejected = True

    try:
        signal = provider.completion_signal(owner, token)
    except Exception:
        raise unsettled() from None
    while not rejected and not signal.done():
        remaining = deadline - time.monotonic()
        if remaining <= 0 or cancelled.is_set():
            rejected = True
            break
        try:
            signal.result(timeout=min(remaining, 0.2))
        except TimeoutError:
            continue
        except Exception:
            raise unsettled(signal) from None
    if rejected:
        owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("voice-cancelled"))
        try:
            provider.cancel(owner, token)
            signal.result(timeout=3)
        except Exception:
            raise unsettled(signal) from None
    try:
        result = provider.wait(owner, token, timeout_seconds=0)
    except Exception:
        raise unsettled(signal) from None
    failure = result.get("error") or result.get("late_error")
    code = failure.get("code") if isinstance(failure, dict) else None
    if (result.get("physical_finished") is not True or result.get("outcome_unknown") is True
            or result.get("state") == "unknown" or code == "llm.provider_result_unknown"):
        raise unsettled(signal)
    settle(physical_outcome(result), registered=True)
    if not admission.is_current():
        raise VoiceEffectError("authority_changed")
    output = result.get("output")
    if rejected or output is None:
        unknown = not shared and wire_started and not wire_observed
        if code in _VOICE_FAILURES:
            raise VoiceEffectError(_VOICE_FAILURES[code])
        raise VoiceEffectError("outcome_unknown" if unknown else "provider_failed", unknown=unknown)
    return _voice_output(request.operation, output)
