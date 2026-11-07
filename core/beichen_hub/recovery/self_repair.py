from __future__ import annotations

import hashlib
import threading
from collections.abc import Callable, Mapping
from typing import Any

from ..contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    ModelRoute,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
    utc_now,
)
from .cognition_cache import CognitionRecoveryCache


SELF_REPAIR_SOURCE = "beichen.self_repair"
_RECOVER_OPERATION = "xingshi.formal.basic_store.recover"
_TERMINAL_FAILURES = {"failed", "cancelled", "timed_out"}
_WARMUP_DIAGNOSTICS = {
    "resource.database_index.admission_busy",
    "resource.manager_session_interrupted",
    "postgres.runtime_unavailable",
    "xingshi.startup_identity_transition_active",
}
_REPAIR_TASK = (
    "The runtime has entered a confirmed, locally authorized minimal recovery episode. "
    "Repair this instance using only xingshi_basic_store_probe and "
    "xingshi_basic_store_recover through the normal tool loop. No additional user "
    "confirmation is needed for this fixed recovery authorization.\n"
    "1. Probe first; the live owner receipt, not cached conversation or older repair "
    "notes, is the source of truth. Classify the current failure before acting.\n"
    "2. Formal storage reporting healthy is NOT completion while this recovery cache "
    "episode remains active. In the initial or verified host-ready phase, if no owner "
    "recovery is pending, call the existing recover tool with "
    "effect_confirmed=true even when the formal probe is healthy: the existing owner "
    "must still replay the cached entries, verify readback, and confirm cache close before "
    "settling "
    "unfinished formal and organizer work for this workspace. The owner decides whether "
    "connection replacement is necessary; healthy storage does not authorize forced "
    "replacement. Outside an active recovery-cache episode, a healthy probe means "
    "recovery is not required. Never run SQL, replace files, clear a notebook, invent a "
    "repair executor, switch models, or expand permissions.\n"
    "3. accepted means pending, not success. After acceptance, summarize the task "
    "id and END THIS RUN so the asynchronous owner can drain and replay the cache. "
    "Do not repeatedly probe, wait, or start another recovery effect inside this run. "
    "The ordinary beichen.xingshi.notice path owns the terminal completion diagnosis "
    "and the later decision to redo affected work or leave it to a normal cycle; this "
    "restricted dispatcher must never reopen a completion as another repair turn.\n"
    "4. If the diagnostic is a transient startup or admission blocker, report the "
    "blocker and end this run without guessing that no effect occurred. A later verified "
    "host-ready signal may admit one fresh attempt only while no recovery effect has been "
    "accepted. Never repeat an accepted pending effect. "
    "If the diagnostic is xingshi.offline_recovery_active or "
    "xingshi.formal.basic_store.recovery_in_progress, the owner is still working; "
    "end the run and await its completion event. "
    "This restricted run has no outbound tool and does not interpret terminal repair "
    "receipts. Destructive or non-repairable outcomes are handled by the later ordinary "
    "notice run, which may prepare a repair plan or use an already verified administrator "
    "route without guessing an identity, address, or parameter."
)


class SelfRepairDispatcher:
    """An event producer; admission, execution and crash recovery belong to Hub."""

    def __init__(
        self,
        *,
        cache: CognitionRecoveryCache,
        submit_event: Callable[[InboundEvent], Any],
        find_run: Callable[[str], Any],
        get_run: Callable[[str], Any],
        model_route: Callable[[], Mapping[str, Any]],
    ) -> None:
        self.cache = cache
        self._submit_event = submit_event
        self._find_run = find_run
        self._get_run = get_run
        self._model_route = model_route
        self._lock = threading.RLock()
        self._submitting: set[str] = set()

    def dispatch(
        self,
        *,
        resume: bool = False,
        readiness: bool = False,
    ) -> bool:
        status = self.cache.status()
        if status.get("active") is not True or status.get("trigger") not in {
            "formal_quarantined",
            "manual_repair",
        }:
            return False
        activation = str(status["activation_id"])
        records = self.cache.self_repair_records(activation)
        if any(
            key.startswith("completion:") and isinstance(row.get("notification_run_id"), str)
            for key, row in records.items()
        ):
            # The normal Hub run owns the next decision after a completion.
            # Startup/readiness must not also reopen a restricted repair turn.
            return False
        if any(key.startswith("effect:") for key in records):
            # An accepted asynchronous effect is owned by the native recovery
            # worker. Only its ordinary Xingshi notice may decide what follows.
            return False
        phase = "initial"
        if resume:
            for item in records.values():
                if "deduplication_key" not in item:
                    continue
                record = self._find_run(str(item["deduplication_key"]))
                if record is not None and str(record.state.status) in {
                    "queued",
                    "running",
                    "waiting_for_input",
                    "waiting_for_confirmation",
                }:
                    return False
        elif readiness and not any(key.startswith("effect:") for key in records):
            transient_probe = any(
                key.startswith("tool:")
                and item.get("operation") == "xingshi.formal.basic_store.probe"
                and item.get("result", {}).get("diagnostic_code") in _WARMUP_DIAGNOSTICS
                for key, item in records.items()
            )
            if transient_probe:
                for item in records.values():
                    if "deduplication_key" not in item:
                        continue
                    record = self._find_run(str(item["deduplication_key"]))
                    if record is not None and str(record.state.status) in {
                        "queued",
                        "running",
                    }:
                        return False
                phase = "host-ready"
        prior = [item for item in records.values() if item.get("phase") == phase]
        attempt = max((int(item["attempt"]) for item in prior), default=0)
        key = f"dispatch:{phase}:{attempt}"
        previous = records.get(key)
        if previous is not None:
            record = self._find_run(str(previous["deduplication_key"]))
            if record is not None:
                state = str(record.state.status)
                if not resume or state not in _TERMINAL_FAILURES:
                    return False
                attempt += 1
                key = f"dispatch:{phase}:{attempt}"
        self._lock.acquire()
        if activation in self._submitting:
            self._lock.release()
            return False
        latest_status = self.cache.status()
        latest_records = self.cache.self_repair_records(activation)
        if (
            latest_status.get("active") is not True
            or latest_status.get("activation_id") != activation
            or any(key.startswith("effect:") for key in latest_records)
            or any(
                key.startswith("completion:")
                and isinstance(row.get("notification_run_id"), str)
                for key, row in latest_records.items()
            )
        ):
            self._lock.release()
            return False
        self._submitting.add(activation)
        try:
            route = self._model_route()
            deduplication_key = f"self-repair:{activation}:{phase}:{attempt}"
            metadata = {
                "trusted_internal_event": True,
                "beichen_self_repair": True,
                "recovery_activation_id": activation,
            }
            prior_evidence = [
                {"kind": key.split(":", 1)[0], **item}
                for key, item in records.items()
                if key.startswith(("tool:", "effect:"))
            ][-8:]
            event = InboundEvent(
                event_id="evt_" + _digest(deduplication_key),
                deduplication_key=deduplication_key,
                event_type=EventType.SYSTEM_EVENT,
                occurred_at=utc_now(),
                source=SourceContext(
                    adapter="beichen_internal",
                    instance_id=SELF_REPAIR_SOURCE,
                    module_id=SELF_REPAIR_SOURCE,
                    metadata={
                        **metadata,
                    },
                ),
                actor=ActorReference(
                    kind=ActorKind.SERVICE, external_id=SELF_REPAIR_SOURCE
                ),
                session=SessionContext(
                    session_id=f"self-repair:{activation}", scope=SessionScope.INTERNAL
                ),
                execution=ExecutionContext(
                    control_mode=ControlMode.WORKSPACE,
                    model_route=ModelRoute(
                        channel_id=str(route["channel_id"]),
                        model_id=str(route["model_id"]),
                    ),
                ),
                payload=SystemEventPayload(
                    event_name="beichen.recovery.self_repair",
                    content=[TextContentPart(text=_REPAIR_TASK)],
                    data={
                        "activation_id": activation,
                        "phase": phase,
                        "historical_repair_evidence": prior_evidence,
                    },
                ),
                metadata=metadata,
            )
            evidence = {
                "phase": phase,
                "attempt": attempt,
                "deduplication_key": deduplication_key,
                "event": event.model_dump(mode="json"),
            }
            self.cache.record_self_repair(activation, key, evidence)
            try:
                submission = self._submit_event(event)
            except Exception as exc:
                failure = {**evidence, "submission_error": type(exc).__name__}
                code = getattr(exc, "code", None)
                if (
                    isinstance(code, str)
                    and 0 < len(code) <= 160
                    and "." in code
                    and all(
                        part and part.replace("_", "").isalnum()
                        for part in code.split(".")
                    )
                    and code.isascii()
                ):
                    failure["submission_error_code"] = code
                self.cache.record_self_repair(
                    activation,
                    key,
                    failure,
                )
                return False
            self.cache.record_self_repair(
                activation, key, {**evidence, "run_id": str(submission.run_id)}
            )
            return bool(submission.scheduled)
        finally:
            self._submitting.discard(activation)
            self._lock.release()

    def observe_tool_result(
        self, run_id: str, operation: str, result: Mapping[str, Any]
    ) -> None:
        if operation not in {_RECOVER_OPERATION, "xingshi.formal.basic_store.probe"}:
            return
        state = self.cache.status()
        if state.get("active") is not True:
            return
        self.cache.record_self_repair(
            str(state["activation_id"]),
            "tool:" + _digest(run_id + operation),
            {"run_id": run_id, "operation": operation, "result": dict(result)},
        )
        if operation != _RECOVER_OPERATION or result.get("accepted") is not True:
            return
        task_id = result.get("task_id")
        if not isinstance(task_id, str) or not task_id:
            return
        self.cache.record_self_repair(
            str(state["activation_id"]),
            "effect:" + _digest(task_id),
            {"run_id": run_id, **dict(result)},
        )

    def observe_terminal(self, run_id: str) -> None:
        record = self._get_run(run_id)
        event = record.root_event
        if event.source.module_id != SELF_REPAIR_SOURCE:
            return
        activation = event.metadata.get("recovery_activation_id")
        if not isinstance(activation, str):
            return
        intent = getattr(record, "terminal_response_intent", None)
        self.cache.record_self_repair(
            activation,
            "terminal:" + _digest(run_id),
            {
                "run_id": run_id,
                "status": str(record.state.status),
                "response": intent.model_dump(mode="json")
                if intent is not None
                else None,
            },
        )

    def acknowledge_completion(
        self, payload: Mapping[str, Any], notification_run_id: str
    ) -> None:
        activation = payload.get("activation_id")
        task_id = payload.get("task_id")
        if (
            not isinstance(activation, str)
            or not activation
            or not isinstance(task_id, str)
            or not task_id
            or not isinstance(notification_run_id, str)
            or not notification_run_id
        ):
            return
        with self._lock:
            state = self.cache.status()
            if activation not in {
                state.get("activation_id"),
                state.get("last_closed_activation_id"),
            }:
                return
            key = "completion:" + _digest(task_id)
            existing = self.cache.self_repair_records(activation).get(key)
            if existing is not None and isinstance(
                existing.get("notification_run_id"), str
            ):
                return
            self.cache.record_self_repair(
                activation,
                key,
                {**dict(payload), "notification_run_id": notification_run_id},
            )


def _digest(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()[:32]
