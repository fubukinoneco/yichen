from __future__ import annotations

from collections import Counter, deque
from collections.abc import Mapping
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import secrets
import threading
import time


_CAPTURE_SESSION = re.compile(r"^[0-9a-f]{16,32}$")
_SAFE_CODE = re.compile(r"^[a-z][a-z0-9_.-]{0,95}$")
_MAX_CAPTURE_MS = 60 * 60 * 1_000
_MAX_TRANSITIONS = 16
_MAX_CAUSAL_FIRST = 4
_MAX_CAUSAL_LATEST = 12
_MAX_CAUSAL_LATEST_KEYS = 8
_MAX_ACTIVE = 16
_MAX_QUEUE = 128
CAPTURE_TRANSPORT_ENV = "YICHEN_TEST_CAPTURE_TRANSPORT"
MANUAL_COMPACTION_SCOPE_ENV = "YICHEN_TEST_CAPTURE_COMPACTION_SCOPE_SHA256"
APPEND_CAPTURE_TRANSPORT = "append-jsonl"
APPEND_CAPTURE_FAILURE_SUFFIX = ".failure.json"
MAX_PROGRESS_RECEIPT_BYTES = 64 * 1024
MAX_APPEND_CAPTURE_BYTES = 16 * 1024 * 1024
_ATOMIC_CAPTURE_TRANSPORT = "atomic-json"
_MAX_STOP_TIMING_BYTES = 2 * 1024 * 1024
_DIAGNOSTIC_LOGS_DIRECTORY = "logs"
_WORKBENCH_DIAGNOSTICS_DIRECTORY = "llm-workbench-diagnostics"
_SAFE_REFERENCE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,95}$")


def _unix_ms() -> int:
    return time.time_ns() // 1_000_000


def _safe_alias(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8", errors="strict")).hexdigest()[:16]


def _safe_code(value: object) -> str | None:
    return (
        value
        if isinstance(value, str) and _SAFE_CODE.fullmatch(value) is not None
        else None
    )


@dataclass(frozen=True, slots=True)
class _CaptureConfig:
    session: str
    deadline_unix_ms: int
    transport: str


def _capture_config(environ: Mapping[str, str], now: int) -> _CaptureConfig | None:
    session = environ.get("YICHEN_TEST_CAPTURE_SESSION")
    raw_deadline = environ.get("YICHEN_TEST_CAPTURE_DEADLINE_UNIX_MS")
    if not isinstance(session, str) or _CAPTURE_SESSION.fullmatch(session) is None:
        return None
    try:
        deadline = int(raw_deadline or "")
    except ValueError:
        return None
    if not now < deadline <= now + _MAX_CAPTURE_MS:
        return None
    transport = environ.get(CAPTURE_TRANSPORT_ENV, _ATOMIC_CAPTURE_TRANSPORT)
    if transport not in {_ATOMIC_CAPTURE_TRANSPORT, APPEND_CAPTURE_TRANSPORT}:
        return None
    return _CaptureConfig(
        session=session,
        deadline_unix_ms=deadline,
        transport=transport,
    )


def manual_compaction_scope_sha256(data_root, project_id, conversation_id, owner_epoch):
    scope = [os.path.normcase(str(Path(data_root).resolve(strict=True))), project_id, conversation_id, owner_epoch]
    return hashlib.sha256(json.dumps(scope, ensure_ascii=True, separators=(",", ":")).encode("ascii")).hexdigest()


class ManualCompactionCapture:
    """Observe the next accepted manual compaction of one approved owner window."""

    def __init__(self, data_root, scope, journal):
        self._data_root = data_root
        self._scope = scope
        self._journal = journal
        self._lock = threading.Lock()
        self._used = False

    @classmethod
    def configured(cls, data_root):
        selector = os.environ.get(MANUAL_COMPACTION_SCOPE_ENV, "")
        if re.fullmatch(r"[0-9a-f]{64}", selector) is None:
            return None
        names = ("YICHEN_TEST_CAPTURE_SESSION", "YICHEN_TEST_CAPTURE_DEADLINE_UNIX_MS", CAPTURE_TRANSPORT_ENV)
        environ = {name: os.environ[name] for name in names if name in os.environ}
        config = _capture_config(environ, _unix_ms())
        if config is None or config.transport != _ATOMIC_CAPTURE_TRANSPORT:
            return None
        try:
            # The approved reader binds writer initialization to OS process start.
            # An idle atomic journal never creates a receipt, even on expiry.
            return cls(data_root, selector, OutOfBandProgressJournal(data_root, environ=environ))
        except Exception:
            return None  # A private QA observer is never an admission dependency.

    def claim(self, turn):
        binding = turn.binding
        owner_proof = binding._capture_compaction_owner
        if (binding.child is not None or binding.read_continuation is None or owner_proof is None
                or turn.receipt.get("action") != "context.compact" or turn.receipt.get("disposition") != "accepted"):
            return None
        with self._lock:
            if self._used or not self._journal.enabled:
                return None
            try:
                actual = manual_compaction_scope_sha256(self._data_root, binding.project_id,
                                                       binding.conversation_id, binding.owner_epoch)
                if actual != self._scope or owner_proof() is not True:
                    return None
            except Exception:
                return None
            if not self._journal.enabled:
                return None
            self._used = True
            return self._journal


class OutOfBandProgressJournal:
    """Best-effort diagnostic progress that never writes on execution threads."""

    def __init__(
        self,
        data_root: Path,
        *,
        environ: Mapping[str, str] | None = None,
        wall_clock_ms=_unix_ms,
        pid: int | None = None,
    ) -> None:
        self._wall_clock_ms = wall_clock_ms
        started_at = wall_clock_ms()
        config = _capture_config(os.environ if environ is None else environ, started_at)
        self._config = config
        self._pid = os.getpid() if pid is None else pid
        self._started_at_unix_ms = started_at
        self._process_instance_ref: str | None = None
        self._queue: queue.Queue[dict[str, object]] | None = None
        self._thread: threading.Thread | None = None
        self._path: Path | None = None
        self._failure_path: Path | None = None
        self._dropped_event_count = 0
        self._drop_lock = threading.Lock()
        if config is None:
            return
        nonce = secrets.token_hex(16)
        self._process_instance_ref = hashlib.sha256(
            f"{self._pid}:{started_at}:{nonce}".encode("ascii")
        ).hexdigest()[:16]
        directory = (
            Path(data_root)
            / _DIAGNOSTIC_LOGS_DIRECTORY
            / _WORKBENCH_DIAGNOSTICS_DIRECTORY
        )
        suffix = ".jsonl" if config.transport == APPEND_CAPTURE_TRANSPORT else ".json"
        self._path = directory / (
            f"workbench-out-of-band-progress.{self._pid}.{config.session}{suffix}"
        )
        if config.transport == APPEND_CAPTURE_TRANSPORT:
            self._failure_path = self._path.with_name(
                self._path.name + APPEND_CAPTURE_FAILURE_SUFFIX
            )
        self._queue = queue.Queue(maxsize=_MAX_QUEUE)
        self._thread = threading.Thread(
            target=self._run_writer,
            name="workbench-out-of-band-diagnostic-writer",
            daemon=True,
        )
        self._thread.start()

    @property
    def enabled(self) -> bool:
        config = self._config
        if config is None:
            return False
        try:
            return self._wall_clock_ms() < config.deadline_unix_ms
        except Exception:
            return False

    @property
    def path(self) -> Path | None:
        return self._path

    @property
    def failure_path(self) -> Path | None:
        return self._failure_path

    def record(
        self,
        execution_id: str,
        stage: str,
        *,
        outcome: str,
        cycle_ordinal: int | None = None,
        controller_yield: str | None = None,
        progress: Mapping[str, object] | None = None,
    ) -> None:
        config = self._config
        target = self._queue
        if config is None or target is None:
            return
        try:
            now = self._wall_clock_ms()
            if now >= config.deadline_unix_ms:
                return
            safe_stage = _safe_code(stage)
            safe_outcome = _safe_code(outcome)
            safe_yield = _safe_code(controller_yield)
            if (
                not isinstance(execution_id, str)
                or not execution_id
                or safe_stage is None
                or safe_outcome is None
                or (cycle_ordinal is not None and (
                    type(cycle_ordinal) is not int
                    or not 1 <= cycle_ordinal <= 2_147_483_647
                ))
            ):
                return
            event: dict[str, object] = {
                "execution_alias": _safe_alias(execution_id),
                "stage": safe_stage,
                "outcome": safe_outcome,
                "occurred_at_unix_ms": now,
                "cycle_ordinal": cycle_ordinal,
                "controller_yield": safe_yield,
            }
            if progress is not None:
                event["progress"] = _bounded_progress(progress)
            target.put_nowait(event)
        except queue.Full:
            self._note_drop()
        except Exception:
            self._note_drop()

    def record_causal(
        self,
        scope: str,
        stage: str,
        *,
        outcome: str,
        execution_id: str | None = None,
        reason_code: str | None = None,
        head_sequence: int | None = None,
        head_transaction_sha256: str | None = None,
        head_basis: str | None = None,
        active_reservation_refs: tuple[str, ...] = (),
        open_authorization_refs: tuple[str, ...] = (),
        pending_refs: tuple[str, ...] = (),
        thread_snapshot_available: bool | None = None,
        coordinator_alive: bool | None = None,
        coordinator_thread_name: str | None = None,
        coordinator_thread_ident: int | None = None,
        live_workers: tuple[Mapping[str, object], ...] = (),
    ) -> None:
        """Queue one bounded, content-free causal fact for cancellation or stop."""

        config = self._config
        target = self._queue
        if config is None or target is None:
            return
        try:
            now = self._wall_clock_ms()
            if now >= config.deadline_unix_ms:
                return
            event = _bounded_causal_event(
                {
                    "scope": scope,
                    "stage": stage,
                    "outcome": outcome,
                    "execution_id": execution_id,
                    "reason_code": reason_code,
                    "head_sequence": head_sequence,
                    "head_transaction_sha256": head_transaction_sha256,
                    "head_basis": head_basis,
                    "active_reservation_refs": active_reservation_refs,
                    "open_authorization_refs": open_authorization_refs,
                    "pending_refs": pending_refs,
                    "thread_snapshot_available": thread_snapshot_available,
                    "coordinator_alive": coordinator_alive,
                    "coordinator_thread_name": coordinator_thread_name,
                    "coordinator_thread_ident": coordinator_thread_ident,
                    "live_workers": live_workers,
                    "occurred_at_unix_ms": now,
                }
            )
            if event is None:
                return
            target.put_nowait({"_causal": True, **event})
        except queue.Full:
            self._note_drop()
        except Exception:
            self._note_drop()

    def record_stop_timing_snapshot(
        self,
        execution_id: str,
        snapshot: Mapping[str, object],
    ) -> None:
        """Queue one already-frozen timing snapshot for shutdown evidence."""

        config = self._config
        target = self._queue
        if config is None or target is None or not isinstance(snapshot, Mapping):
            return
        try:
            now = self._wall_clock_ms()
            if (
                now >= config.deadline_unix_ms
                or not isinstance(execution_id, str)
                or not execution_id
            ):
                return
            target.put_nowait(
                {
                    "_timing_snapshot": True,
                    "execution_alias": _safe_alias(execution_id),
                    "occurred_at_unix_ms": now,
                    "snapshot": dict(snapshot),
                }
            )
        except queue.Full:
            self._note_drop()
        except Exception:
            self._note_drop()

    def _note_drop(self) -> None:
        if not self._drop_lock.acquire(blocking=False):
            return
        try:
            self._dropped_event_count = min(
                2_147_483_647, self._dropped_event_count + 1
            )
        finally:
            self._drop_lock.release()

    def close(self) -> None:
        target = self._queue
        thread = self._thread
        if target is None or thread is None:
            return
        try:
            target.put_nowait({"_stop": True})
        except queue.Full:
            return
        thread.join(timeout=1.0)

    def _run_writer(self) -> None:
        target = self._queue
        path = self._path
        failure_path = self._failure_path
        config = self._config
        if target is None or path is None or config is None:
            return
        generation = 1
        sequence = 0
        transitions: deque[dict[str, object]] = deque(maxlen=_MAX_TRANSITIONS)
        causal_first: list[dict[str, object]] = []
        causal_latest: deque[dict[str, object]] = deque(maxlen=_MAX_CAUSAL_LATEST)
        latest_by_key: dict[str, dict[str, object]] = {}
        causal_event_count = 0
        stop_timing_snapshots: dict[str, dict[str, object]] = {}
        active: dict[str, dict[str, object]] = {}
        write_failure_count = 0
        last_write_failure: dict[str, object] | None = None
        append_stream_bytes = 0
        append_stream_failed = False
        append_stream_deltas_disabled = False

        def make_receipt(
            *,
            append_stream_state: str | None = None,
            append_stream_bytes_written: int | None = None,
        ) -> dict[str, object]:
            counts = Counter(str(value["stage"]) for value in active.values())
            with self._drop_lock:
                dropped = self._dropped_event_count
            receipt: dict[str, object] = {
                "schema": "workbench.out-of-band-progress.v1",
                "capture_transport": config.transport,
                "capture_session": config.session,
                "writer_pid": self._pid,
                "writer_started_at_unix_ms": self._started_at_unix_ms,
                "process_instance_ref": self._process_instance_ref,
                "generation": generation,
                "sequence": sequence,
                "written_at_unix_ms": self._wall_clock_ms(),
                "capture_deadline_unix_ms": config.deadline_unix_ms,
                "dropped_event_count": dropped,
                "write_failure_count": write_failure_count,
                "last_write_failure": last_write_failure,
                "active_state_counts": dict(sorted(counts.items())),
                "active": tuple(active.values()),
                "transitions": tuple(transitions),
                "causal_event_count": causal_event_count,
                "causal_event_truncated_count": max(
                    0,
                    causal_event_count
                    - len(causal_first)
                    - len(causal_latest),
                ),
                "causal_events": tuple((*causal_first, *causal_latest)),
                "causal_latest": tuple(latest_by_key.values()),
                "stop_timing_snapshots": tuple(stop_timing_snapshots.values()),
            }
            if config.transport == APPEND_CAPTURE_TRANSPORT:
                receipt.update(
                    {
                        "append_stream_state": append_stream_state or (
                            "failed"
                            if append_stream_failed or append_stream_deltas_disabled
                            else "active"
                        ),
                        "append_stream_bytes_written": (
                            append_stream_bytes
                            if append_stream_bytes_written is None
                            else append_stream_bytes_written
                        ),
                        "append_stream_limit_bytes": MAX_APPEND_CAPTURE_BYTES,
                    }
                )
            return receipt

        # Deltas carry event ordinals; only the terminal v1 record is cumulative.
        def write_append_delta(
            event_kind: str,
            event: Mapping[str, object],
        ) -> None:
            nonlocal append_stream_bytes
            nonlocal append_stream_failed
            nonlocal append_stream_deltas_disabled
            nonlocal last_write_failure
            nonlocal write_failure_count
            if append_stream_failed or append_stream_deltas_disabled:
                return
            delta = {
                "schema": "workbench.out-of-band-progress-delta.v1",
                "capture_transport": APPEND_CAPTURE_TRANSPORT,
                "capture_session": config.session,
                "writer_pid": self._pid,
                "process_instance_ref": self._process_instance_ref,
                "sequence": sequence,
                "event_kind": event_kind,
                "event": dict(event),
                "written_at_unix_ms": self._wall_clock_ms(),
            }
            try:
                encoded = _encode_json_line(delta)
            except Exception as error:
                _mark_write_operation(error, "append-encode")
                write_failure_count = min(
                    2_147_483_647, write_failure_count + 1
                )
                last_write_failure = _bounded_write_failure(
                    error,
                    occurred_at_unix_ms=self._wall_clock_ms(),
                )
                _write_append_failure_sidecar(
                    failure_path,
                    config=config,
                    pid=self._pid,
                    process_instance_ref=self._process_instance_ref,
                    sequence=sequence,
                    write_failure_count=write_failure_count,
                    failure=last_write_failure,
                )
                append_stream_failed = True
                return
            reserved = MAX_PROGRESS_RECEIPT_BYTES + 1
            if (
                append_stream_bytes + len(encoded)
                > MAX_APPEND_CAPTURE_BYTES - reserved
            ):
                write_failure_count = min(
                    2_147_483_647, write_failure_count + 1
                )
                last_write_failure = {
                    "category": "capacity_exceeded",
                    "operation": "append-capacity",
                    "occurred_at_unix_ms": self._wall_clock_ms(),
                    "limit_bytes": MAX_APPEND_CAPTURE_BYTES,
                }
                append_stream_deltas_disabled = True
                return
            try:
                _append_json_line(path, encoded)
            except Exception as error:
                write_failure_count = min(
                    2_147_483_647, write_failure_count + 1
                )
                last_write_failure = _bounded_write_failure(
                    error,
                    occurred_at_unix_ms=self._wall_clock_ms(),
                )
                _write_append_failure_sidecar(
                    failure_path,
                    config=config,
                    pid=self._pid,
                    process_instance_ref=self._process_instance_ref,
                    sequence=sequence,
                    write_failure_count=write_failure_count,
                    failure=last_write_failure,
                )
                append_stream_failed = True
            else:
                append_stream_bytes += len(encoded)

        def finish_append_stream(state: str) -> None:
            nonlocal append_stream_bytes
            nonlocal append_stream_failed
            nonlocal last_write_failure
            nonlocal sequence
            nonlocal write_failure_count
            if config.transport != APPEND_CAPTURE_TRANSPORT or append_stream_failed:
                return
            sequence += 1
            terminal = make_receipt(
                append_stream_state=(
                    "failed" if append_stream_deltas_disabled else state
                ),
                append_stream_bytes_written=append_stream_bytes,
            )
            try:
                encoded = _encode_json_line(terminal)
                if (
                    append_stream_bytes + len(encoded)
                    > MAX_APPEND_CAPTURE_BYTES
                ):
                    raise ValueError("append terminal receipt exceeds stream capacity")
                _append_json_line(path, encoded)
            except Exception as error:
                _mark_write_operation(error, "append-terminal")
                write_failure_count = min(
                    2_147_483_647, write_failure_count + 1
                )
                last_write_failure = _bounded_write_failure(
                    error,
                    occurred_at_unix_ms=self._wall_clock_ms(),
                )
                _write_append_failure_sidecar(
                    failure_path,
                    config=config,
                    pid=self._pid,
                    process_instance_ref=self._process_instance_ref,
                    sequence=sequence,
                    write_failure_count=write_failure_count,
                    failure=last_write_failure,
                )
                append_stream_failed = True
                return
            append_stream_bytes += len(encoded)

        while True:
            try:
                remaining_ms = config.deadline_unix_ms - self._wall_clock_ms()
            except Exception:
                return
            if remaining_ms <= 0:
                finish_append_stream("expired")
                return
            try:
                item = target.get(timeout=max(0.001, remaining_ms / 1_000))
            except queue.Empty:
                finish_append_stream("expired")
                return
            if item.get("_stop") is True:
                finish_append_stream("closed")
                return
            sequence += 1
            if item.pop("_timing_snapshot", False) is True:
                alias = item.get("execution_alias")
                snapshot = item.get("snapshot")
                assert isinstance(alias, str)
                file_name = (
                    f"workbench-stop-timing.{self._pid}.{config.session}.{alias}.json"
                )
                timing_path = path.with_name(file_name)
                status: dict[str, object] = {
                    "execution_alias": alias,
                    "file_name": file_name,
                    "outcome": "failed",
                    "written_at_unix_ms": self._wall_clock_ms(),
                }
                if isinstance(snapshot, Mapping):
                    try:
                        encoded_bytes = _atomic_write_json_bounded(
                            timing_path,
                            {
                                "schema": "workbench.stop-timing.v1",
                                "capture_session": config.session,
                                "writer_pid": self._pid,
                                "process_instance_ref": self._process_instance_ref,
                                "execution_alias": alias,
                                "captured_for_stop_at_unix_ms": item.get(
                                    "occurred_at_unix_ms"
                                ),
                                "timing_capture": snapshot,
                            },
                            max_bytes=_MAX_STOP_TIMING_BYTES,
                        )
                    except Exception as error:
                        status["failure"] = _bounded_write_failure(
                            error,
                            occurred_at_unix_ms=self._wall_clock_ms(),
                        )
                    else:
                        status["outcome"] = "completed"
                        status["encoded_bytes"] = encoded_bytes
                if alias in stop_timing_snapshots or len(stop_timing_snapshots) < _MAX_ACTIVE:
                    stop_timing_snapshots[alias] = status
                else:
                    self._note_drop()
                delta_kind = "stop-timing"
                delta_event = {
                    "execution_alias": alias,
                    "occurred_at_unix_ms": item.get("occurred_at_unix_ms"),
                    "stop_timing_snapshot": dict(status),
                }
            elif item.pop("_causal", False) is True:
                causal_event_count += 1
                causal = {"sequence": sequence, **item}
                if len(causal_first) < _MAX_CAUSAL_FIRST:
                    causal_first.append(causal)
                else:
                    causal_latest.append(causal)
                alias = causal.get("execution_alias", "process")
                if (
                    causal["scope"] == "cancel_close"
                    and causal["stage"] == "cancel.wait"
                ):
                    key = f"cancel_wait:{alias}"
                else:
                    key = f"{causal['scope']}:{alias}"
                if key in latest_by_key or len(latest_by_key) < _MAX_CAUSAL_LATEST_KEYS:
                    latest_by_key[key] = causal
                else:
                    self._note_drop()
                delta_kind = "causal"
                delta_event = dict(item)
            else:
                alias = item["execution_alias"]
                assert isinstance(alias, str)
                transitions.append({"sequence": sequence, **item})
                if item["stage"] in {
                    "driver.worker-yield",
                    "driver.worker-terminal",
                    "driver.worker-failure",
                }:
                    active.pop(alias, None)
                elif len(active) < _MAX_ACTIVE or alias in active:
                    active[alias] = {
                        "execution_alias": alias,
                        "stage": item["stage"],
                        "outcome": item["outcome"],
                        "cycle_ordinal": item.get("cycle_ordinal"),
                        "controller_yield": item.get("controller_yield"),
                        "progress": item.get("progress"),
                        "updated_at_unix_ms": item["occurred_at_unix_ms"],
                    }
                else:
                    self._note_drop()
                delta_kind = "progress"
                delta_event = dict(item)
            if config.transport == APPEND_CAPTURE_TRANSPORT:
                write_append_delta(delta_kind, delta_event)
                continue
            receipt = make_receipt()
            try:
                _atomic_write_json(path, receipt)
            except Exception as error:
                write_failure_count = min(2_147_483_647, write_failure_count + 1)
                last_write_failure = _bounded_write_failure(
                    error,
                    occurred_at_unix_ms=self._wall_clock_ms(),
                )


_PROGRESS_INT_FIELDS = frozenset(
    {
        "open_prepared_step_count",
        "closed_step_count",
        "provider_intent_count",
        "provider_completed_count",
        "provider_outcome_unknown_count",
        "child_result_count",
        "child_review_pending_count",
        "child_reviewed_count",
        "child_reconciled_count",
        "plan_ready_count",
        "plan_active_count",
        "plan_eligible_count",
    }
)
_PROGRESS_CODE_FIELDS = frozenset({"cycle_phase", "latest_controller_yield"})
_PROGRESS_PROPOSAL_KIND_VALUES = frozenset(
    {"progress", "consultation", "terminal"}
)
_PROGRESS_PROPOSAL_STATE_VALUES = frozenset({"none", "pending", "applied"})

_COMPACTION_PHASES = frozenset({"preflight", "skipped", "candidate_rejected", "rewrite_skipped", "rewrite_planned",
                               "stopped", "committed"})
_COMPACTION_REASONS = frozenset({
    "open_effect_attempt", "unsettled_approval_or_effect", "other_active_turn", "no_pressure_or_target_met",
    "no_eligible_history", "oldest_eligible_source_exceeds_summary_input_budget", "replaced_history_too_small_for_checkpoint",
    "protected_input_exceeds_channel_with_minimum_checkpoint", "projected_floor_at_channel_limit", "insufficient_optional_gain",
    "no_room_for_nonempty_shrinking_checkpoint", "nonfinal_or_tool_response", "invalid_summary_text",
    "invalid_checkpoint_identity", "summary_byte_limit", "summary_not_smaller_than_replaced_history", "invalid_summary_encoding",
    "assembled_size", "body_not_smaller_than_replaced_history", "no_shorter_nonempty_candidate",
    "model_authority_changed", "cancelled", "no_usable_checkpoint",
})
_COMPACTION_BUDGETS = (
    "initial_before_tokens", "before_tokens", "fixed_floor_tokens", "projected_floor_tokens", "after_tokens",
    "retain_percent", "requested_target_tokens", "target_tokens", "input_limit_tokens", "ceiling_tokens",
    "minimum_after_tokens", "summary_size_hint_bytes", "candidate_summary_bytes", "candidate_after_tokens",
    "source_body_bytes", "target_body_bytes",
)


def _bounded_compaction(value: object) -> dict[str, object] | None:
    if not isinstance(value, Mapping):
        return None
    phase, plan, attempt = value.get("phase"), value.get("plan_ordinal"), value.get("attempt")
    if (type(phase) is not str or phase not in _COMPACTION_PHASES or type(plan) is not int or not 1 <= plan <= 8):
        return None
    reason = value.get("reason")
    reason = reason if type(reason) is str and reason in _COMPACTION_REASONS else None
    well_formed = True if phase == "committed" else None
    if phase == "candidate_rejected" and reason is not None:
        well_formed = reason in {"assembled_size", "body_not_smaller_than_replaced_history",
                                 "summary_byte_limit", "summary_not_smaller_than_replaced_history"}
    projected: dict[str, object] = {"phase": phase, "plan_ordinal": plan,
        "attempt": attempt if type(attempt) is int and 1 <= attempt <= 2 else None, "reason": reason,
        "candidate_well_formed": well_formed}
    for field in _COMPACTION_BUDGETS:
        item = value.get(field)
        projected[field] = item if type(item) is int and 0 <= item <= 2_147_483_647 else None
    for field in ("ceiling_exceeded", "no_net_gain", "body_target_met"):
        item = value.get(field)
        projected[field] = item if type(item) is bool else None
    return projected


def _bounded_progress(value: Mapping[str, object]) -> dict[str, object]:
    projected: dict[str, object] = {}
    for field in _PROGRESS_INT_FIELDS:
        item = value.get(field)
        if type(item) is int and 0 <= item <= 2_147_483_647:
            projected[field] = item
    for field in _PROGRESS_CODE_FIELDS:
        item = _safe_code(value.get(field))
        if item is not None:
            projected[field] = item
    if "latest_decoded_proposal_kind" in value:
        item = value.get("latest_decoded_proposal_kind")
        if item is None or item in _PROGRESS_PROPOSAL_KIND_VALUES:
            projected["latest_decoded_proposal_kind"] = item
    item = value.get("latest_decoded_proposal_state")
    if item in _PROGRESS_PROPOSAL_STATE_VALUES:
        projected["latest_decoded_proposal_state"] = item
    blocked = value.get("blocked_head_sha256_prefix")
    if (
        isinstance(blocked, str)
        and len(blocked) == 16
        and all(character in "0123456789abcdef" for character in blocked)
    ):
        projected["blocked_head_sha256_prefix"] = blocked
    compaction = _bounded_compaction(value.get("compaction_admission"))
    if compaction is not None:
        projected["compaction_admission"] = compaction
    return projected


def _bounded_references(
    value: object,
) -> tuple[tuple[str, ...], int, int, int]:
    if not isinstance(value, (tuple, list)):
        return (), 0, 0, 0
    valid = tuple(
        item
        for item in value
        if isinstance(item, str) and _SAFE_REFERENCE.fullmatch(item) is not None
    )
    projected = valid[:2]
    return (
        projected,
        len(value),
        max(0, len(valid) - len(projected)),
        max(0, len(value) - len(valid)),
    )


def _bounded_live_workers(value: object) -> tuple[dict[str, object], ...]:
    if not isinstance(value, (tuple, list)):
        return ()
    projected: list[dict[str, object]] = []
    for item in value[:8]:
        if not isinstance(item, Mapping):
            continue
        execution_id = item.get("execution_id")
        if not isinstance(execution_id, str) or not execution_id:
            continue
        worker: dict[str, object] = {"execution_alias": _safe_alias(execution_id)}
        thread_name = _safe_code(item.get("thread_name"))
        last_cycle_phase = _safe_code(item.get("last_cycle_phase"))
        if thread_name is not None:
            worker["thread_name"] = thread_name
        thread_ident = item.get("thread_ident")
        if type(thread_ident) is int and 0 < thread_ident <= 2**63 - 1:
            worker["thread_ident"] = thread_ident
        if last_cycle_phase is not None:
            worker["last_cycle_phase"] = last_cycle_phase
        projected.append(worker)
    return tuple(projected)


def _bounded_causal_event(value: Mapping[str, object]) -> dict[str, object] | None:
    scope = _safe_code(value.get("scope"))
    stage = _safe_code(value.get("stage"))
    outcome = _safe_code(value.get("outcome"))
    occurred_at = value.get("occurred_at_unix_ms")
    if (
        scope not in {"cancel_close", "shutdown"}
        or stage is None
        or outcome is None
        or type(occurred_at) is not int
        or occurred_at < 0
    ):
        return None
    event: dict[str, object] = {
        "scope": scope,
        "stage": stage,
        "outcome": outcome,
        "occurred_at_unix_ms": occurred_at,
    }
    execution_id = value.get("execution_id")
    if isinstance(execution_id, str) and execution_id:
        event["execution_alias"] = _safe_alias(execution_id)
    reason = _safe_code(value.get("reason_code"))
    if reason is not None:
        event["reason_code"] = reason
    head_sequence = value.get("head_sequence")
    if type(head_sequence) is int and 0 <= head_sequence <= 2_147_483_647:
        event["head_sequence"] = head_sequence
    head = value.get("head_transaction_sha256")
    if (
        isinstance(head, str)
        and len(head) == 64
        and all(character in "0123456789abcdef" for character in head)
    ):
        event["head_sha256_prefix"] = head[:16]
    head_basis = value.get("head_basis")
    if head_basis in {"current", "precheck", "rejection", "unknown"}:
        event["head_basis"] = head_basis
    for source, field in (
        ("active_reservation_refs", "active_reservation_refs"),
        ("open_authorization_refs", "open_authorization_sha256s"),
        ("pending_refs", "pending_refs"),
    ):
        references, total, truncated, rejected = _bounded_references(
            value.get(source)
        )
        if total or (scope == "cancel_close" and reason == "open_liabilities"
                     and source in {"active_reservation_refs", "open_authorization_refs"}):
            event[field] = references
            event[field.replace("refs", "count").replace("sha256s", "count")] = total
            event[field + "_projected_count"] = len(references)
            if truncated:
                event[field + "_truncated_count"] = truncated
            if rejected:
                event[field + "_rejected_count"] = rejected
            if total > len(references):
                event[field + "_unprojected_count"] = total - len(references)
    coordinator_alive = value.get("coordinator_alive")
    thread_snapshot_available = value.get("thread_snapshot_available")
    if type(thread_snapshot_available) is bool:
        event["thread_snapshot_available"] = thread_snapshot_available
    if type(coordinator_alive) is bool:
        event["coordinator_alive"] = coordinator_alive
    coordinator_name = _safe_code(value.get("coordinator_thread_name"))
    if coordinator_name is not None:
        event["coordinator_thread_name"] = coordinator_name
    coordinator_ident = value.get("coordinator_thread_ident")
    if type(coordinator_ident) is int and 0 < coordinator_ident <= 2**63 - 1:
        event["coordinator_thread_ident"] = coordinator_ident
    raw_workers = value.get("live_workers")
    workers = _bounded_live_workers(raw_workers)
    if thread_snapshot_available is True and isinstance(raw_workers, (tuple, list)):
        event["live_workers"] = workers
        event["live_worker_count"] = len(raw_workers)
        event["live_workers_truncated_count"] = max(
            0, len(raw_workers) - len(workers)
        )
    return event


def _atomic_write_json(path: Path, payload: Mapping[str, object]) -> None:
    _atomic_write_json_bounded(
        path,
        payload,
        max_bytes=MAX_PROGRESS_RECEIPT_BYTES,
    )


def _encode_json_line(payload: Mapping[str, object]) -> bytes:
    encoded = json.dumps(
        payload, ensure_ascii=True, separators=(",", ":"), sort_keys=True
    ).encode("utf-8") + b"\n"
    if len(encoded) > MAX_PROGRESS_RECEIPT_BYTES:
        raise ValueError("out-of-band diagnostic JSONL receipt exceeds its bound")
    return encoded


def _append_json_line(path: Path, encoded: bytes) -> None:
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
    except Exception as error:
        _mark_write_operation(error, "directory-create")
        raise
    try:
        with path.open("ab") as handle:
            written = handle.write(encoded)
            handle.flush()
        if written != len(encoded):
            raise OSError("out-of-band diagnostic append was incomplete")
    except Exception as error:
        _mark_write_operation(error, "append-write")
        raise


def _write_append_failure_sidecar(
    path: Path | None,
    *,
    config: _CaptureConfig,
    pid: int,
    process_instance_ref: str | None,
    sequence: int,
    write_failure_count: int,
    failure: Mapping[str, object],
) -> None:
    if path is None:
        return
    try:
        encoded = json.dumps(
            {
                "schema": "workbench.out-of-band-progress-failure.v1",
                "capture_transport": APPEND_CAPTURE_TRANSPORT,
                "capture_session": config.session,
                "writer_pid": pid,
                "process_instance_ref": process_instance_ref,
                "sequence": sequence,
                "write_failure_count": write_failure_count,
                "failure": dict(failure),
            },
            ensure_ascii=True,
            separators=(",", ":"),
            sort_keys=True,
        ).encode("utf-8")
        if len(encoded) > 4 * 1024:
            return
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as handle:
            written = handle.write(encoded)
            handle.flush()
        if written != len(encoded):
            return
    except Exception:
        return


def _atomic_write_json_bounded(
    path: Path,
    payload: Mapping[str, object],
    *,
    max_bytes: int,
) -> int:
    encoded = json.dumps(
        payload, ensure_ascii=True, separators=(",", ":"), sort_keys=True
    ).encode("utf-8")
    if len(encoded) > max_bytes:
        raise ValueError("out-of-band diagnostic artifact exceeds its bound")
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
    except Exception as error:
        _mark_write_operation(error, "directory-create")
        raise
    temporary = path.with_name(path.name + ".tmp")
    try:
        with temporary.open("wb") as handle:
            handle.write(encoded)
            handle.flush()
    except Exception as error:
        _mark_write_operation(error, "temporary-write")
        raise
    try:
        os.replace(temporary, path)
    except Exception as error:
        _mark_write_operation(error, "atomic-replace")
        raise
    return len(encoded)


def _mark_write_operation(error: BaseException, operation: str) -> None:
    try:
        if getattr(error, "_workbench_diagnostic_write_operation", None) is None:
            setattr(error, "_workbench_diagnostic_write_operation", operation)
    except Exception:
        return


def _bounded_write_failure(
    error: BaseException,
    *,
    occurred_at_unix_ms: int,
) -> dict[str, object]:
    winerror = getattr(error, "winerror", None)
    error_number = getattr(error, "errno", None)
    if winerror == 32:
        category = "sharing_violation"
    elif winerror == 33:
        category = "lock_violation"
    elif isinstance(error, PermissionError):
        category = "permission_denied"
    elif isinstance(error, OSError):
        category = "os_error"
    else:
        category = "non_os_error"
    projected: dict[str, object] = {
        "category": category,
        "occurred_at_unix_ms": occurred_at_unix_ms,
    }
    operation = _safe_code(
        getattr(error, "_workbench_diagnostic_write_operation", None)
    )
    if operation is not None:
        projected["operation"] = operation
    if type(winerror) is int and 0 <= winerror <= 2_147_483_647:
        projected["winerror"] = winerror
    if type(error_number) is int and 0 <= error_number <= 2_147_483_647:
        projected["errno"] = error_number
    return projected


def recovery_envelope_diagnostic(error: BaseException) -> Mapping[str, object] | None:
    value = getattr(error, "workbench_recovery_envelope", None)
    return value if isinstance(value, Mapping) else None


def attach_recovery_envelope_diagnostic(
    error: BaseException,
    payload: Mapping[str, object],
) -> None:
    try:
        projected = {
            "schema": "workbench.recovery-envelope-check.v1",
            **_bounded_recovery_payload(payload),
        }
        setattr(error, "workbench_recovery_envelope", projected)
    except Exception:
        return


def _bounded_recovery_payload(payload: Mapping[str, object]) -> dict[str, object]:
    fields: dict[str, object] = {}
    for name in (
        "live_execution_count",
        "execution_ordinal",
        "open_prepared_step_count",
        "descriptor_count",
        "descriptor_match_count",
        "descriptor_missing_count",
        "descriptor_mismatch_count",
        "current_catalog_descriptor_count",
        "health_only_mismatch_count",
        "health_checked_at_only_mismatch_count",
        "descriptor_non_health_mismatch_count",
    ):
        value = payload.get(name)
        if type(value) is int and 0 <= value <= 2_147_483_647:
            fields[name] = value
    for name in (
        "envelope_parse_valid",
        "envelope_type_valid",
        "execution_id_matches",
        "management_registry_sha256_matches",
        "registry_hash_only_unattributed",
    ):
        value = payload.get(name)
        if name in payload and (type(value) is bool or value is None):
            fields[name] = value
    for name in (
        "failing_execution_alias",
        "durable_registry_sha256_prefix",
        "current_registry_sha256_prefix",
    ):
        value = payload.get(name)
        if (
            isinstance(value, str)
            and len(value) == 16
            and all(character in "0123456789abcdef" for character in value)
        ):
            fields[name] = value
    reason = _safe_code(payload.get("reason"))
    stage = _safe_code(payload.get("stage"))
    if reason is not None:
        fields["reason"] = reason
    if stage is not None:
        fields["stage"] = stage
    return fields


__all__ = [
    "APPEND_CAPTURE_FAILURE_SUFFIX",
    "APPEND_CAPTURE_TRANSPORT",
    "CAPTURE_TRANSPORT_ENV",
    "MAX_APPEND_CAPTURE_BYTES",
    "MAX_PROGRESS_RECEIPT_BYTES",
    "OutOfBandProgressJournal",
    "attach_recovery_envelope_diagnostic",
    "recovery_envelope_diagnostic",
]
