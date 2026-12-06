from __future__ import annotations

from contextlib import ExitStack, nullcontext

from core.llm_core.channel_permit import ChannelPermitUnavailable, physical_channel_permit
from .v2.shared_channel_state import SharedChannelStateError

import hashlib
import json
import re
import threading
import time
import weakref
from collections import deque
from concurrent.futures import Future, ThreadPoolExecutor
from dataclasses import dataclass, field
from typing import Any, Callable, Protocol
from uuid import uuid4

from core.shared.provider_observation import (
    ModelRequestCollector, current_model_request_collector, observe_model_route,
)

from .contracts import (
    ChannelConfig,
    ChannelsConfig,
    CONTROLLED_CAPABILITIES,
    JobRequest,
    MAX_PACKAGE_TOOL_CALLS,
    ModelSpec,
    Operation,
    RouteRequest,
    RuntimeConfig,
)
from .execution_transcript import (
    ExecutionEventSink,
    bounded_execution_transcript,
    normalize_execution_event,
)
from .providers import (
    ProviderAbortResult,
    ProviderClient,
    ProviderExecutionError,
    _request_generation_timeout_seconds,
)


def _build_v2_owned_runtime_broker():
    """Keep execution authority out of retained runtime/kernel object graphs."""

    lock = threading.RLock()
    active = threading.local()
    claims: weakref.WeakKeyDictionary[object, dict[str, object]] = (
        weakref.WeakKeyDictionary()
    )
    operations = {
        "submit": "_submit_impl",
        "poll": "_poll_impl",
        "wait": "_wait_current_impl",
        "completion_signal": "_current_completion_signal_impl",
        "submission_outcome": "_current_submission_outcome_impl",
        "cancel": "_cancel_impl",
        "consume_terminal": "_consume_terminal_impl",
        "abandon_model_delivery": "_abandon_model_delivery_impl",
        "release_session": "_release_session_impl",
        "route_definitions": "_route_definitions_impl",
        "route_fingerprint": "_route_definition_fingerprint_impl",
        "resolve_route": "resolve_route",
        "publish_channels": "_publish_channels_impl",
        "stop": "_stop_impl",
    }

    def claim(runtime: object, owner: object, purpose: str) -> None:
        if purpose != "provider":
            raise RuntimeError("llm.workbench.v2_runtime_purpose_invalid")
        from .v2.kernel import _kernel_can_claim_provider_runtime

        if not _kernel_can_claim_provider_runtime(owner, runtime=runtime):
            raise RuntimeError("llm.workbench.v2_provider_owner_conflict")
        with lock:
            if runtime in claims:
                raise RuntimeError("llm.workbench.v2_provider_owner_conflict")
            provider_factory = runtime._provider_factory
            claims[runtime] = {
                "owner": weakref.ref(owner),
                "executors": {},
                "nonces": {"provider": object(), "child": object(), "current_provider": object()},
                "jobs": {},
                "sessions": {},
                "provider_factory": provider_factory,
            }
            runtime._provider_factory = _claimed_runtime_provider_factory_dormant
            runtime._v2_provider_kernel_owner = owner

    def bind(
        runtime: object,
        owner: object,
        executor: object,
        purpose: str,
    ) -> None:
        from .v2.kernel import (
            _kernel_can_issue_child_runtime_ingress,
            _kernel_can_issue_provider_components,
        )
        if purpose == "current_provider":
            from .v2.kernel import _kernel_can_issue_current_provider

        with lock:
            record = claims.get(runtime)
            if record is None:
                raise RuntimeError("llm.workbench.v2_provider_owner_conflict")
            owner_ref = record["owner"]
            executors = record["executors"]
            valid_binding = (
                _kernel_can_issue_current_provider(owner, runtime=runtime, executor=executor)
                if purpose == "current_provider"
                else
                _kernel_can_issue_provider_components(
                    owner,
                    task_store=executor._task_store,
                    runtime=runtime,
                    effect_queue=executor._effect_queue,
                    executor=executor,
                )
                if purpose == "provider"
                else _kernel_can_issue_child_runtime_ingress(
                    owner,
                    runtime=runtime,
                    executor=executor,
                )
                if purpose == "child"
                else False
            )
            if (
                not isinstance(owner_ref, weakref.ReferenceType)
                or owner_ref() is not owner
                or not isinstance(executors, dict)
                or purpose in executors
                or (purpose == "current_provider" and bool(executors))
                or (purpose != "current_provider" and "current_provider" in executors)
                or not valid_binding
            ):
                raise RuntimeError("llm.workbench.v2_provider_binding_invalid")
            executors[purpose] = weakref.ref(executor)

    def is_unclaimed(runtime: object) -> bool:
        with lock:
            return runtime not in claims

    def owner_is_exact(
        runtime: object,
        owner: object,
        executor: object,
        purpose: str = "provider",
        *,
        expected_provider_factory: object | None = None,
    ) -> bool:
        with lock:
            record = claims.get(runtime)
            if record is None:
                return False
            owner_ref = record["owner"]
            executors = record["executors"]
            executor_ref = (
                executors.get(purpose) if isinstance(executors, dict) else None
            )
            return bool(
                purpose in {"provider", "child", "current_provider"}
                and isinstance(owner_ref, weakref.ReferenceType)
                and owner_ref() is owner
                and isinstance(executor_ref, weakref.ReferenceType)
                and executor_ref() is executor
                and runtime._v2_provider_kernel_owner is owner
                and (
                    expected_provider_factory is None
                    or record.get("provider_factory") is expected_provider_factory
                )
            )

    def provider_factory_is_exact(
        runtime: object,
        owner: object,
        executor: object,
        expected_provider_factory: object,
    ) -> bool:
        """Verify the retained factory through the exact provider claim."""

        if expected_provider_factory is None:
            return False
        return owner_is_exact(
            runtime,
            owner,
            executor,
            "provider",
            expected_provider_factory=expected_provider_factory,
        )

    def call_allowed(runtime: object, operation: str) -> bool:
        with lock:
            record = claims.get(runtime)
            if record is None:
                return True
            current = getattr(active, "call", None)
            executors = record["executors"]
            if not isinstance(executors, dict) or not isinstance(current, tuple):
                return False
            purpose = current[2]
            executor_ref = executors.get(purpose)
            nonces = record["nonces"]
            if not isinstance(executor_ref, weakref.ReferenceType):
                return False
            expected_prefix = (
                runtime,
                executor_ref(),
                purpose,
                nonces.get(purpose) if isinstance(nonces, dict) else None,
            )
            return bool(
                current[:4] == expected_prefix
                and (
                    current[4] == operation
                    or (
                        current[4] in {"submit", "resolve_route"}
                        and operation
                        in {"route_definitions", "route_fingerprint"}
                    )
                )
            )

    def invoke(
        runtime: object,
        executor: object,
        purpose: str,
        operation: str,
        *args: object,
        **kwargs: object,
    ):
        method_name = operations.get(operation)
        allowed_operations = {
            "provider": frozenset(operations) - {"wait", "completion_signal", "submission_outcome", "publish_channels", "abandon_model_delivery"},
            "current_provider": frozenset(operations),
            "child": frozenset(
                {
                    "submit",
                    "poll",
                    "cancel",
                    "consume_terminal",
                    "release_session",
                }
            ),
        }
        if method_name is None or operation not in allowed_operations.get(purpose, ()):
            raise RuntimeError("llm.workbench.v2_runtime_operation_invalid")
        with lock:
            record = claims.get(runtime)
            if record is None:
                raise RuntimeError("llm.workbench.v2_provider_binding_invalid")
            executors = record["executors"]
            executor_ref = (
                executors.get(purpose) if isinstance(executors, dict) else None
            )
            owner_ref = record["owner"]
            nonces = record["nonces"]
            owner = (
                owner_ref()
                if isinstance(owner_ref, weakref.ReferenceType)
                else None
            )
            if (
                not isinstance(executor_ref, weakref.ReferenceType)
                or executor_ref() is not executor
                or owner is None
                or runtime._v2_provider_kernel_owner is not owner
                or getattr(executor, "_production_kernel", None) is not owner
                or getattr(active, "call", None) is not None
            ):
                raise RuntimeError("llm.workbench.v2_provider_binding_invalid")
            if purpose in {"child", "current_provider"} and operation in {"poll", "cancel", "wait", "completion_signal"}:
                job_id = args[0] if len(args) > 0 else None
                step_id = args[1] if len(args) > 1 else None
                jobs = record["jobs"]
                owns_job = bool(
                    isinstance(jobs, dict)
                    and any(
                        isinstance(entry, dict)
                        and entry.get("purpose") == purpose
                        and getattr(entry.get("job"), "request", None) is not None
                        and entry["job"].request.job_id == job_id
                        and entry["job"].request.step_id == step_id
                        for entry in jobs.values()
                    )
                )
                if not owns_job:
                    raise RuntimeError("llm.workbench.v2_child_job_scope_invalid")
            if operation == "release_session":
                job_id = args[0] if len(args) == 1 else None
                sessions = record.get("sessions")
                jobs = record.get("jobs")
                if (
                    not isinstance(job_id, str)
                    or not job_id
                    or not isinstance(sessions, dict)
                    or not isinstance(jobs, dict)
                ):
                    raise RuntimeError("llm.workbench.v2_session_scope_invalid")
                session = sessions.get(job_id)
                if session is None:
                    if any(
                        isinstance(entry, dict)
                        and getattr(entry.get("job"), "request", None) is not None
                        and entry["job"].request.job_id == job_id
                        for entry in jobs.values()
                    ):
                        raise RuntimeError(
                            "llm.workbench.v2_session_scope_invalid"
                        )
                    return {
                        "job_id": job_id,
                        "released": True,
                        "released_snapshots": 0,
                    }
                if (
                    not isinstance(session, dict)
                    or session.get("purpose") != purpose
                    or session.get("executor") is not executor_ref
                ):
                    raise RuntimeError("llm.workbench.v2_session_scope_invalid")
            active.call = (
                runtime,
                executor,
                purpose,
                nonces.get(purpose) if isinstance(nonces, dict) else None,
                operation,
            )
        try:
            result = getattr(runtime, method_name)(*args, **kwargs)
            if operation == "release_session":
                job_id = args[0]
                with lock:
                    current_record = claims.get(runtime)
                    sessions = (
                        current_record.get("sessions")
                        if isinstance(current_record, dict)
                        else None
                    )
                    jobs = (
                        current_record.get("jobs")
                        if isinstance(current_record, dict)
                        else None
                    )
                    session = (
                        sessions.get(job_id)
                        if isinstance(sessions, dict)
                        else None
                    )
                    if (
                        not isinstance(session, dict)
                        or session.get("purpose") != purpose
                        or session.get("executor") is not executor_ref
                    ):
                        raise RuntimeError(
                            "llm.workbench.v2_session_scope_invalid"
                        )
                    if not isinstance(jobs, dict):
                        raise RuntimeError(
                            "llm.workbench.v2_session_scope_invalid"
                        )
                    if not any(
                        isinstance(entry, dict)
                        and getattr(entry.get("job"), "request", None) is not None
                        and entry["job"].request.job_id == job_id
                        for entry in jobs.values()
                    ):
                        sessions.pop(job_id)
            return result
        finally:
            del active.call

    def register_job(runtime: object, job: object) -> bool:
        """Bind one concrete runtime record to the consumed durable submit scope."""

        with lock:
            record = claims.get(runtime)
            if record is None:
                return True
            current = getattr(active, "call", None)
            if not isinstance(current, tuple):
                return False
            purpose = current[2]
            executors = record["executors"]
            executor_ref = (
                executors.get(purpose) if isinstance(executors, dict) else None
            )
            executor = (
                executor_ref()
                if isinstance(executor_ref, weakref.ReferenceType)
                else None
            )
            nonces = record["nonces"]
            if (
                type(job) is not _JobRecord
                or executor is None
                or current
                != (
                    runtime,
                    executor,
                    purpose,
                    nonces.get(purpose) if isinstance(nonces, dict) else None,
                    "submit",
                )
            ):
                return False
            wire_observer = None
            if purpose == "current_provider":
                from .v2.kernel import _kernel_consume_current_provider_dispatch
                scope = executor._current_submit_scope(request=job.request)
                if scope is None:
                    return False
                task_owner, token, wire_observer = scope
                owner_ref = record["owner"]
                owner_kernel = owner_ref()
                expected_channel = owner_kernel.current_provider_channel_snapshot(job.request)
                if expected_channel is None:
                    expected_channel = next((channel for channel in runtime._channels_config.channels
                                             if channel.channel_id == job.request.channel_id), None)
                if job.channel != expected_channel:
                    return False
                if not _kernel_consume_current_provider_dispatch(
                    owner_kernel, executor=executor, owner=task_owner,
                    token=token, request=job.request,
                ):
                    return False
            else:
                scope_verifier = getattr(
                    executor, "_runtime_submit_scope_is_consumed", None,
                )
                if not callable(scope_verifier) or not scope_verifier(request=job.request):
                    return False
            jobs = record["jobs"]
            sessions = record.get("sessions")
            if (
                not isinstance(jobs, dict)
                or not isinstance(sessions, dict)
                or id(job) in jobs
            ):
                return False
            job_id = job.request.job_id
            session = sessions.get(job_id)
            if session is not None and (
                not isinstance(session, dict)
                or session.get("purpose") != purpose
                or session.get("executor") is not executor_ref
            ):
                return False
            if session is None:
                sessions[job_id] = {
                    "purpose": purpose,
                    "executor": executor_ref,
                }
            jobs[id(job)] = {
                "job": job,
                "state": "registered",
                "purpose": purpose,
                "executor": executor_ref,
                "wire_observer": wire_observer,
                "task_owner": task_owner if purpose == "current_provider" else None,
                "attempt_token": token if purpose == "current_provider" else None,
            }
            job.current_task_owned = purpose == "current_provider"
            if job.current_task_owned and runtime._furnace is not None:
                job.furnace_snapshot = owner_kernel.furnace_snapshot_for(job.request)
                if job.furnace_snapshot is None:
                    jobs.pop(id(job))
                    return False
                job.furnace_observer = wire_observer
                job.furnace_authority = lambda: owner_kernel.furnace_effect_is_current(task_owner, token, job.request)
            return True

    def authorize_schedule(runtime: object, job: object) -> bool:
        with lock:
            record = claims.get(runtime)
            if record is None:
                return True
            jobs = record["jobs"]
            entry = jobs.get(id(job)) if isinstance(jobs, dict) else None
            if (
                not isinstance(entry, dict)
                or entry.get("job") is not job
                or entry.get("state") != "registered"
            ):
                return False
            entry["state"] = "scheduled"
            return True

    def begin_execution(runtime: object, job: object) -> bool:
        with lock:
            record = claims.get(runtime)
            if record is None:
                return True
            jobs = record["jobs"]
            entry = jobs.get(id(job)) if isinstance(jobs, dict) else None
            if (
                not isinstance(entry, dict)
                or entry.get("job") is not job
                or entry.get("state") != "scheduled"
            ):
                return False
            entry["state"] = "executing"
            entry["execution_started"] = True
            return True

    def current_submission_outcome(runtime, owner, token):
        with lock:
            if not call_allowed(runtime, "submission_outcome"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            record = claims.get(runtime)
            current = getattr(active, "call", None)
            if record is None or current[2] != "current_provider":
                raise RuntimeError("llm.workbench.v2_provider_binding_invalid")
            matches = [entry for entry in record["jobs"].values()
                       if entry["job"].request.job_id == token.execution_id
                       and entry["job"].request.step_id == token.attempt_id]
            if not matches:
                return {"state": "not_registered", "execution_started": False, "physical_finished": False}
            if (len(matches) != 1 or matches[0].get("task_owner") is not owner
                    or matches[0].get("attempt_token") is not token):
                raise RuntimeError("llm.workbench.v2_provider_execution_unauthorized")
            entry = matches[0]
            job = entry["job"]
            observable = runtime._jobs.get(job.request.key) is job
            return {"state": "registered" if observable else "unknown",
                    "execution_started": (job.furnace_started if job.furnace_snapshot is not None
                                          else bool(entry.get("execution_started"))),
                    "physical_finished": job.physical_finished.done()}

    def finish_execution(runtime: object, job: object) -> None:
        with lock:
            record = claims.get(runtime)
            if record is None:
                return
            jobs = record["jobs"]
            entry = jobs.get(id(job)) if isinstance(jobs, dict) else None
            if (
                isinstance(entry, dict)
                and entry.get("job") is job
                and entry.get("state") == "executing"
            ):
                entry["state"] = "finished"
                if not job.furnace_unknown or job.furnace_physical_done:
                    job.physical_finished.set_result(None)
                job.logical_finished.set_result(None)

    def create_provider(runtime: object, job: object):
        wire_observer = None
        with lock:
            record = claims.get(runtime)
            if record is None:
                provider_factory = runtime._provider_factory
            else:
                jobs = record["jobs"]
                entry = jobs.get(id(job)) if isinstance(jobs, dict) else None
                provider_factory = record.get("provider_factory")
                if (
                    not isinstance(entry, dict)
                    or entry.get("job") is not job
                    or entry.get("state") != "executing"
                    or entry.get("provider_created") is True
                    or not callable(provider_factory)
                ):
                    raise RuntimeError(
                        "llm.workbench.v2_provider_execution_unauthorized"
                    )
                entry["provider_created"] = True
                wire_observer = entry.get("wire_observer")
        provider = provider_factory(job.channel, job.runtime)
        if wire_observer is not None:
            try:
                provider.bind_wire_observer(wire_observer)
            except BaseException:
                provider.close()
                raise
        return provider

    def execution_guard(method):
        if (
            getattr(method, "__module__", None) != __name__
            or getattr(method, "__qualname__", None)
            != "WorkbenchRuntime._execute"
        ):
            raise RuntimeError(
                "llm.workbench.v2_provider_execution_guard_invalid"
            )

        def guarded(runtime: object, job: object) -> None:
            if not begin_execution(runtime, job):
                raise RuntimeError(
                    "llm.workbench.v2_provider_execution_unauthorized"
                )
            try:
                method(runtime, job, lambda: create_provider(runtime, job))
            finally:
                finish_execution(runtime, job)

        return guarded

    def abandon_job(runtime: object, job: object) -> None:
        with lock:
            record = claims.get(runtime)
            if record is None:
                return
            jobs = record["jobs"]
            entry = jobs.get(id(job)) if isinstance(jobs, dict) else None
            if isinstance(entry, dict) and entry.get("job") is job:
                entry["state"] = "finished"
                if not job.physical_finished.done():
                    job.physical_finished.set_result(None)
                if not job.logical_finished.done():
                    job.logical_finished.set_result(None)

    def forget_job(runtime: object, job: object) -> None:
        with lock:
            record = claims.get(runtime)
            if record is None:
                return
            jobs = record["jobs"]
            entry = jobs.get(id(job)) if isinstance(jobs, dict) else None
            if (
                isinstance(entry, dict)
                and entry.get("job") is job
                and entry.get("state") == "finished"
            ):
                jobs.pop(id(job), None)

    def consume_terminal(
        runtime: object,
        job_id: str,
        step_id: str,
        abandon=None,
    ) -> bool:
        """Forget one terminal job through its exact bound V2 executor."""

        with lock:
            record = claims.get(runtime)
            if record is None:
                raise RuntimeError("llm.workbench.v2_provider_binding_invalid")
            current = getattr(active, "call", None)
            executors = record.get("executors")
            nonces = record.get("nonces")
            jobs = record.get("jobs")
            if (
                not isinstance(current, tuple)
                or not isinstance(executors, dict)
                or not isinstance(nonces, dict)
                or not isinstance(jobs, dict)
            ):
                raise RuntimeError("llm.workbench.v2_provider_binding_invalid")
            purpose = current[2]
            executor_ref = executors.get(purpose)
            executor = (
                executor_ref()
                if isinstance(executor_ref, weakref.ReferenceType)
                else None
            )
            if (
                executor is None
                or current
                != (
                    runtime,
                    executor,
                    purpose,
                    nonces.get(purpose),
                    "abandon_model_delivery" if abandon is not None else "consume_terminal",
                )
            ):
                raise RuntimeError("llm.workbench.v2_provider_binding_invalid")
            matches = [
                (key, entry)
                for key, entry in jobs.items()
                if isinstance(entry, dict)
                and getattr(entry.get("job"), "request", None) is not None
                and entry["job"].request.job_id == job_id
                and entry["job"].request.step_id == step_id
            ]
            if not matches:
                return False
            if len(matches) != 1:
                raise RuntimeError("llm.workbench.v2_terminal_consume_conflict")
            key, entry = matches[0]
            job = entry.get("job")
            if (
                entry.get("purpose") != purpose
                or entry.get("executor") is not executor_ref
                or type(job) is not _JobRecord
                or job.state not in TERMINAL_STATES
                or job.active_provider is not None
                or (abandon is None and purpose == "current_provider" and not job.physical_finished.done())
            ):
                raise RuntimeError("llm.workbench.v2_terminal_consume_conflict")
            if (abandon is not None and (purpose != "current_provider" or job.furnace_snapshot is None
                    or not job.logical_finished.done() or entry.get("task_owner") is not abandon[0]
                    or entry.get("attempt_token") is not abandon[1])):
                raise RuntimeError("llm.workbench.v2_provider_execution_unauthorized")
            jobs.pop(key)
            return True

    def release(
        runtime: object,
        owner: object,
        executor: object | None,
        purpose: str = "provider",
    ) -> None:
        """Undo an activation-time claim before any runtime job can exist."""

        with lock:
            record = claims.get(runtime)
            if record is None:
                return
            owner_ref = record["owner"]
            executors = record["executors"]
            executor_ref = (
                executors.get(purpose) if isinstance(executors, dict) else None
            )
            bound_executor = (
                executor_ref()
                if isinstance(executor_ref, weakref.ReferenceType)
                else None
            )
            resolved_executor = executor
            if (
                resolved_executor is None
                and bound_executor is not None
                and getattr(bound_executor, "_production_kernel", None) is owner
                and getattr(bound_executor, "_runtime", None) is runtime
            ):
                resolved_executor = bound_executor
            jobs = record["jobs"]
            sessions = record.get("sessions")
            owned_jobs = (
                tuple(
                    entry
                    for entry in jobs.values()
                    if isinstance(entry, dict) and entry.get("purpose") == purpose
                )
                if isinstance(jobs, dict)
                else ()
            )
            if (
                not isinstance(owner_ref, weakref.ReferenceType)
                or owner_ref() is not owner
                or bound_executor is not resolved_executor
                or getattr(active, "call", None) is not None
                or not isinstance(jobs, dict)
                or not isinstance(sessions, dict)
                or owned_jobs
                or any(
                    isinstance(session, dict)
                    and session.get("purpose") == purpose
                    for session in sessions.values()
                )
            ):
                raise RuntimeError("llm.workbench.v2_provider_release_invalid")
            if purpose == "child":
                executors.pop("child", None)
                return
            provider_executor_keys = set(executors)
            if (
                (resolved_executor is None and provider_executor_keys)
                or (
                    resolved_executor is not None
                    and provider_executor_keys != {"provider"}
                )
            ):
                raise RuntimeError("llm.workbench.v2_provider_release_invalid")
            provider_factory = record["provider_factory"]
            claims.pop(runtime, None)
            runtime._provider_factory = provider_factory
            runtime._v2_provider_kernel_owner = None

    def preflight_retire(
        runtime: object,
        owner: object,
        provider_executor: object,
        child_executor: object,
    ) -> tuple[object, ...]:
        """Prove both stopped roles and every retained terminal job."""

        with lock:
            record = claims.get(runtime)
            if record is None:
                raise RuntimeError("llm.workbench.v2_runtime_retirement_invalid")
            owner_ref = record.get("owner")
            executors = record.get("executors")
            jobs = record.get("jobs")
            sessions = record.get("sessions")
            provider_factory = record.get("provider_factory")
            provider_ref = (
                executors.get("provider") if isinstance(executors, dict) else None
            )
            child_ref = (
                executors.get("child") if isinstance(executors, dict) else None
            )
            broker_jobs = tuple(jobs.values()) if isinstance(jobs, dict) else ()
            runtime_jobs = getattr(runtime, "_jobs", None)
            if (
                not isinstance(owner_ref, weakref.ReferenceType)
                or owner_ref() is not owner
                or runtime._v2_provider_kernel_owner is not owner
                or not isinstance(executors, dict)
                or set(executors) != {"provider", "child"}
                or not isinstance(provider_ref, weakref.ReferenceType)
                or provider_ref() is not provider_executor
                or not isinstance(child_ref, weakref.ReferenceType)
                or child_ref() is not child_executor
                or getattr(provider_executor, "_production_kernel", None) is not owner
                or getattr(provider_executor, "_runtime", None) is not runtime
                or getattr(child_executor, "_production_kernel", None) is not owner
                or getattr(child_executor, "_runtime", None) is not runtime
                or getattr(active, "call", None) is not None
                or not isinstance(jobs, dict)
                or not isinstance(sessions, dict)
                or not isinstance(runtime_jobs, dict)
                or not callable(provider_factory)
                or len(broker_jobs) != len(runtime_jobs)
            ):
                raise RuntimeError("llm.workbench.v2_runtime_retirement_invalid")
            for job_id, session in sessions.items():
                purpose = session.get("purpose") if isinstance(session, dict) else None
                executor_ref = (
                    executors.get(purpose)
                    if isinstance(purpose, str)
                    else None
                )
                if (
                    not isinstance(job_id, str)
                    or not job_id
                    or purpose not in {"provider", "child"}
                    or not isinstance(executor_ref, weakref.ReferenceType)
                    or session.get("executor") is not executor_ref
                ):
                    raise RuntimeError(
                        "llm.workbench.v2_runtime_retirement_invalid"
                    )
            for entry in broker_jobs:
                job = entry.get("job") if isinstance(entry, dict) else None
                if (
                    not isinstance(entry, dict)
                    or entry.get("state") != "finished"
                    or entry.get("purpose") not in {"provider", "child"}
                    or type(job) is not _JobRecord
                    or not isinstance(sessions.get(job.request.job_id), dict)
                    or sessions[job.request.job_id].get("purpose")
                    != entry.get("purpose")
                    or sessions[job.request.job_id].get("executor")
                    is not entry.get("executor")
                    or runtime_jobs.get(job.request.key) is not job
                    or job.state not in TERMINAL_STATES
                    or job.active_provider is not None
                ):
                    raise RuntimeError(
                        "llm.workbench.v2_runtime_retirement_not_quiescent"
                    )
            return broker_jobs

    def retire(
        runtime: object,
        owner: object,
        provider_executor: object,
        child_executor: object,
    ) -> int:
        """Atomically retire both roles after the stopped runtime reached zero."""

        with lock:
            broker_jobs = preflight_retire(
                runtime,
                owner,
                provider_executor,
                child_executor,
            )
            record = claims.get(runtime)
            provider_factory = (
                record.get("provider_factory")
                if isinstance(record, dict)
                else None
            )
            if not callable(provider_factory):
                raise RuntimeError(
                    "llm.workbench.v2_runtime_retirement_invalid"
                )
            runtime_jobs = runtime._jobs
            runtime_jobs.clear()
            claims.pop(runtime, None)
            runtime._provider_factory = provider_factory
            runtime._v2_provider_kernel_owner = None
            return len(broker_jobs)

    def retire_current(runtime: object, owner: object, executor: object) -> int:
        """Release the stopped current-task executor, never replay its jobs."""
        with runtime._lock, lock:
            record = claims.get(runtime)
            if (record is None or not owner_is_exact(
                    runtime, owner, executor, "current_provider")
                    or set(record["executors"]) != {"current_provider"}
                    or runtime._running or runtime._stopping
                    or runtime._executor is not None or runtime._active_workers
                    or runtime._pending_by_channel or runtime._ready_channels
                    or runtime._running_by_channel
                    or getattr(active, "call", None) is not None):
                raise RuntimeError("llm.workbench.v2_runtime_retirement_not_quiescent")
            jobs = record["jobs"]
            if len(jobs) != len(runtime._jobs):
                raise RuntimeError("llm.workbench.v2_runtime_retirement_invalid")
            for entry in jobs.values():
                job = entry["job"]
                if (entry["state"] != "finished" or entry["purpose"] != "current_provider"
                        or runtime._jobs.get(job.request.key) is not job
                        or job.state not in TERMINAL_STATES or job.active_provider is not None):
                    raise RuntimeError("llm.workbench.v2_runtime_retirement_not_quiescent")
            count = len(jobs)
            runtime._jobs.clear()
            claims.pop(runtime)
            runtime._provider_factory = record["provider_factory"]
            runtime._v2_provider_kernel_owner = None
            return count

    return (
        claim,
        bind,
        is_unclaimed,
        owner_is_exact,
        call_allowed,
        invoke,
        register_job,
        authorize_schedule,
        execution_guard,
        abandon_job,
        forget_job,
        consume_terminal,
        release,
        provider_factory_is_exact,
        preflight_retire,
        retire,
        retire_current,
        current_submission_outcome,
    )


(
    _claim_v2_owned_runtime,
    _bind_v2_owned_runtime_executor,
    _v2_owned_runtime_is_unclaimed,
    _v2_owned_runtime_owner_is_exact,
    _v2_owned_runtime_call_allowed,
    _invoke_v2_owned_runtime,
    _register_v2_owned_runtime_job,
    _authorize_v2_owned_runtime_schedule,
    _v2_owned_runtime_execution_guard,
    _abandon_v2_owned_runtime_job,
    _forget_v2_owned_runtime_job,
    _consume_v2_owned_runtime_terminal,
    _release_v2_owned_runtime,
    _v2_owned_runtime_provider_factory_is_exact,
    _preflight_retire_v2_owned_runtime,
    _retire_v2_owned_runtime,
    _retire_current_owned_runtime,
    _current_v2_owned_submission_outcome,
) = _build_v2_owned_runtime_broker()


def _claimed_runtime_provider_factory_dormant(*_args: object, **_kwargs: object):
    raise RuntimeError("llm.workbench.v2_provider_execution_unauthorized")


def _bounded_error_message(message: str, limit: int = 8_000) -> str:
    """Bound an error message while preserving both the head and the tail.

    Tool-argument validation details are appended at the end of the message,
    so a plain head-only slice would discard the actual reason.
    """
    if len(message) <= limit:
        return message
    head_limit = min(2_000, limit // 2)
    tail_limit = limit - head_limit - len("\n...[truncated]...\n")
    if tail_limit < 100:
        head_limit = max(0, limit - 300)
        tail_limit = 200
    return (
        message[:head_limit]
        + "\n...[truncated]...\n"
        + message[-tail_limit:]
    )


def _safe_protocol_correction_details(
    details: tuple[dict[str, Any], ...],
    *,
    expected_kinds: list[str],
) -> list[dict[str, Any]]:
    safe_details: list[dict[str, Any]] = []
    for index, detail in enumerate(details[: len(expected_kinds)]):
        if not isinstance(detail, dict):
            continue
        kind = detail.get("kind")
        if kind != expected_kinds[index]:
            continue
        reason_code = detail.get("reason_code")
        if (
            not isinstance(reason_code, str)
            or re.fullmatch(r"[a-z][a-z0-9_.]{0,95}", reason_code) is None
        ):
            continue
        safe: dict[str, Any] = {"kind": kind, "reason_code": reason_code}
        for key in ("tool_name", "action_kind", "validator"):
            value = detail.get(key)
            if (
                isinstance(value, str)
                and re.fullmatch(r"[a-z][a-z0-9_]{0,63}", value) is not None
            ):
                safe[key] = value
        schema_path = detail.get("schema_path")
        if (
            isinstance(schema_path, str)
            and len(schema_path) <= 1_024
            and re.fullmatch(r"\$(?:/[A-Za-z0-9_$~.-]+)*", schema_path)
            is not None
        ):
            safe["schema_path"] = schema_path
        instance_path = detail.get("instance_path")
        if (
            isinstance(instance_path, str)
            and len(instance_path) <= 1_024
            and re.fullmatch(
                r"\$(?:\.[A-Za-z0-9_$-]{1,256}){0,64}",
                instance_path,
            )
            is not None
        ):
            safe["instance_path"] = instance_path
        actual_type = detail.get("actual_type")
        if actual_type in {
            "null",
            "boolean",
            "integer",
            "number",
            "string",
            "array",
            "object",
            "unknown",
        }:
            safe["actual_type"] = actual_type
        expected_rule = detail.get("expected_rule")
        if (
            isinstance(expected_rule, str)
            and 1 <= len(expected_rule) <= 512
            and all(character.isprintable() for character in expected_rule)
            and "WORKBENCH_" not in expected_rule
        ):
            safe["expected_rule"] = expected_rule
        repair_lineage_id = detail.get("repair_lineage_id")
        if (
            isinstance(repair_lineage_id, str)
            and re.fullmatch(r"[0-9a-f]{32}", repair_lineage_id) is not None
        ):
            safe["repair_lineage_id"] = repair_lineage_id
        response_len = detail.get("response_len")
        if (
            isinstance(response_len, int)
            and not isinstance(response_len, bool)
            and 0 <= response_len <= 524_288
        ):
            safe["response_len"] = response_len
        safe_details.append(safe)
    return safe_details


def _safe_partial_usage(value: dict[str, Any] | None) -> dict[str, int | None] | None:
    if not isinstance(value, dict):
        return None
    safe: dict[str, int | None] = {}
    for key in ("input_tokens", "output_tokens", "total_tokens"):
        item = value.get(key)
        if item is None:
            safe[key] = None
        elif isinstance(item, int) and not isinstance(item, bool) and item >= 0:
            safe[key] = min(item, 2**63 - 1)
        else:
            return None
    provider_calls = value.get("provider_calls")
    if (
        not isinstance(provider_calls, int)
        or isinstance(provider_calls, bool)
        or not 1 <= provider_calls <= 10_000
    ):
        return None
    safe["provider_calls"] = provider_calls
    return safe


class WorkbenchProvider(Protocol):
    def execute(self, request: JobRequest, model: ModelSpec) -> dict[str, Any]: ...

    def close(self) -> None: ...

    def abort(self) -> ProviderAbortResult: ...


class WorkbenchExecutionCoordinator(Protocol):
    def execute(
        self,
        provider: WorkbenchProvider,
        request: JobRequest,
        model: ModelSpec,
        channel: ChannelConfig,
        cancellation: threading.Event,
        *,
        event_sink: ExecutionEventSink | None = None,
    ) -> dict[str, Any]: ...

    def release_job(self, job_id: str) -> int: ...


ProviderFactory = Callable[[ChannelConfig, RuntimeConfig], WorkbenchProvider]
ProviderResultProjector = Callable[[dict[str, Any]], dict[str, Any]]
CancellationInterrupt = Callable[[str, ChannelConfig], Any]
RouteAvailabilityChecker = Callable[[ChannelConfig, ModelSpec], str | None]
EffectiveCapabilityProvider = Callable[[ChannelConfig, ModelSpec], set[str]]
OperationCapabilityProvider = Callable[
    [ChannelConfig, ModelSpec, Operation],
    set[str],
]
KnownCapabilityProvider = Callable[[], set[str]]
RouteDefinitionMaterialProvider = Callable[
    [ChannelConfig, ModelSpec],
    dict[str, Any] | None,
]
TERMINAL_STATES = frozenset({"succeeded", "failed", "cancelled"})


def _request_fingerprint(request: JobRequest) -> str:
    public_request = request.model_dump(mode="json")
    public_input = dict(public_request["input"])
    # Host staging paths are private, short-lived transport details. The public
    # handle metadata and digest remain part of idempotency identity.
    public_input.pop("_resolved_asset_bindings", None)
    public_request["input"] = public_input
    encoded = json.dumps(
        public_request,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _route_definition_fingerprint(
    channel: ChannelConfig,
    model: ModelSpec,
    external_definition: dict[str, Any] | None = None,
) -> str:
    model_definition = model.model_dump(mode="json")
    # Pydantic serializes sets as arrays, but their iteration order changes
    # with the process hash seed. Route receipts must survive sidecar restarts.
    model_definition["operations"] = sorted(
        operation.value for operation in model.operations
    )
    model_definition["capabilities"] = sorted(model.capabilities)
    definition = {
        "channel": {
            "provider_id": channel.provider_id,
            "adapter": channel.adapter,
            "base_url": channel.base_url,
            "auth_kind": channel.auth_kind,
            "native_web_search_enabled": channel.native_web_search_enabled,
            "headers": channel.headers,
            "options": channel.options,
        },
        "model": model_definition,
    }
    if external_definition is not None:
        definition["external_definition"] = external_definition
    encoded = json.dumps(
        definition,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def route_definition_fingerprint(
    channel: ChannelConfig,
    model: ModelSpec,
    external_definition: dict[str, Any] | None = None,
) -> str:
    """Pure management-time route identity shared by legacy and v2 hosts."""

    return _route_definition_fingerprint(channel, model, external_definition)


@dataclass(slots=True)
class _JobRecord:
    request: JobRequest
    submission_fingerprint: str
    channel: ChannelConfig
    model: ModelSpec
    runtime: RuntimeConfig
    task_id: str = field(default_factory=lambda: uuid4().hex)
    state: str = "pending"
    output: dict[str, Any] | None = None
    error: dict[str, Any] | None = None
    execution_transcript: list[dict[str, Any]] = field(default_factory=list)
    created_at: float = field(default_factory=time.monotonic)
    updated_at: float = field(default_factory=time.monotonic)
    cancellation: threading.Event = field(default_factory=threading.Event)
    future: Future[None] | None = None
    scheduled: bool = False
    active_provider: WorkbenchProvider | None = None
    resource_provider: WorkbenchProvider | None = None
    cancellation_result: ProviderAbortResult | None = None
    current_task_owned: bool = False
    physical_finished: Future[None] = field(default_factory=Future)
    logical_finished: Future[None] = field(default_factory=Future)
    furnace_snapshot: object = field(default=None, repr=False)
    furnace_authority: object = field(default=None, repr=False)
    furnace_observer: object = field(default=None, repr=False)
    furnace_started: bool = False
    furnace_unknown: bool = False
    furnace_physical_done: bool = False
    late_output: dict[str, Any] | None = None
    late_error: dict[str, Any] | None = None
    model_observation: ModelRequestCollector | None = field(default=None, repr=False)


class WorkbenchRuntime:
    """Independent bounded executor for YiChen LLM workbench jobs."""

    def __init__(
        self,
        runtime_config: RuntimeConfig,
        channels_config: ChannelsConfig,
        *,
        provider_factory: ProviderFactory | None = None,
        execution_coordinator: WorkbenchExecutionCoordinator | None = None,
        result_projector: ProviderResultProjector | None = None,
        effective_capability_provider: EffectiveCapabilityProvider | None = None,
        operation_capability_provider: OperationCapabilityProvider | None = None,
        known_capability_provider: KnownCapabilityProvider | None = None,
        route_availability_checker: RouteAvailabilityChecker | None = None,
        route_definition_material_provider: RouteDefinitionMaterialProvider
        | None = None,
        shared_channel_catalog=None,
        furnace=None,
        furnace_assets=None,
    ) -> None:
        self._runtime_config = runtime_config
        self._channels_config = channels_config
        self._shared_channel_catalog = shared_channel_catalog
        self._furnace = furnace
        self._furnace_assets = furnace_assets
        self._provider_factory = provider_factory or (
            lambda channel, runtime: ProviderClient(channel, runtime)
        )
        self._execution_coordinator = execution_coordinator
        self._result_projector = result_projector
        self._v2_provider_result_projector: ProviderResultProjector | None = None
        self._effective_capability_provider = effective_capability_provider
        self._operation_capability_provider = operation_capability_provider
        self._known_capability_provider = known_capability_provider
        self._route_availability_checker = route_availability_checker
        self._route_definition_material_provider = route_definition_material_provider
        self._jobs: dict[str, _JobRecord] = {}
        self._lock = threading.RLock()
        self._executor: ThreadPoolExecutor | None = None
        self._running = False
        self._stopping = False
        self._generation = 1
        self._channel_capacities = self._new_channel_capacities(channels_config)
        self._max_active_jobs = runtime_config.max_active_jobs
        self._pending_by_channel: dict[str, deque[_JobRecord]] = {}
        self._ready_channels: deque[str] = deque()
        self._ready_channel_ids: set[str] = set()
        self._running_by_channel: dict[str, int] = {}
        self._active_workers = 0
        self._next_cleanup_at = 0.0
        self._v2_provider_kernel_owner: object | None = None

    def start(self) -> None:
        with self._lock:
            if not _v2_owned_runtime_is_unclaimed(self):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            if self._running:
                return
            if self._stopping:
                raise RuntimeError("llm.workbench.runtime_stopping")
            self._executor = ThreadPoolExecutor(
                max_workers=self._runtime_config.worker_threads,
                thread_name_prefix=f"yichen-workbench-g{self._generation}",
            )
            self._running = True
            self._schedule_locked()

    def stop(self, *, interrupt: Callable[[], Any] | None = None) -> None:
        return self._stop_impl(interrupt=interrupt)

    def _stop_impl(
        self,
        *,
        interrupt: Callable[[], Any] | None = None,
    ) -> None:
        providers_to_abort: dict[
            int,
            tuple[WorkbenchProvider, list[_JobRecord]],
        ] = {}
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "stop"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            if self._stopping or not self._running:
                return
            executor = self._executor
            self._running = False
            self._stopping = True
            self._executor = None
            for record in self._jobs.values():
                if record.state not in TERMINAL_STATES:
                    record.cancellation.set()
                    if record.future is not None:
                        record.future.cancel()
                    if record.state == "pending":
                        self._mark_cancelled_locked(record)
                    else:
                        record.state = "cancelling"
                        record.updated_at = time.monotonic()
                    if record.cancellation_result is None and (
                        record.active_provider is not None
                        or record.resource_provider is not None
                    ):
                        provider = record.active_provider or record.resource_provider
                        assert provider is not None
                        target = providers_to_abort.setdefault(
                            id(provider),
                            (provider, []),
                        )
                        target[1].append(record)
                        record.cancellation_result = ProviderAbortResult(
                            provider_interrupted=False,
                            resources_released=False,
                            diagnostic="llm.provider_abort_in_progress",
                        )
                elif record.resource_provider is not None:
                    providers_to_abort.setdefault(
                        id(record.resource_provider),
                        (record.resource_provider, []),
                    )
        try:
            for provider, records in providers_to_abort.values():
                result = self._abort_provider(provider)
                with self._lock:
                    for record in records:
                        record.cancellation_result = result
            if interrupt is not None:
                interrupt()
        finally:
            if executor is not None:
                executor.shutdown(wait=True, cancel_futures=True)
            with self._lock:
                self._pending_by_channel.clear()
                self._ready_channels.clear()
                self._ready_channel_ids.clear()
                self._running_by_channel.clear()
                self._active_workers = 0
                self._stopping = False

    def reload(
        self,
        runtime_config: RuntimeConfig,
        channels_config: ChannelsConfig,
    ) -> dict[str, Any]:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "reload"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            worker_count_changed = (
                runtime_config.worker_threads != self._runtime_config.worker_threads
            )
            max_active_changed = (
                runtime_config.max_active_jobs != self._runtime_config.max_active_jobs
            )
            next_channel_capacities = self._new_channel_capacities(channels_config)
            changed_capacity_channels = {
                channel_id
                for channel_id in (
                    set(self._channel_capacities) | set(next_channel_capacities)
                )
                if self._channel_capacities.get(channel_id)
                != next_channel_capacities.get(channel_id)
            }
            active_channel_ids = {
                record.channel.channel_id
                for record in self._jobs.values()
                if record.state not in TERMINAL_STATES
            }
            if self._running and self._active_count_locked() and (
                worker_count_changed
                or max_active_changed
                or bool(changed_capacity_channels & active_channel_ids)
            ):
                raise RuntimeError("llm.workbench.reload_busy")
            self._runtime_config = runtime_config
            self._channels_config = channels_config
            self._channel_capacities = next_channel_capacities
            self._max_active_jobs = runtime_config.max_active_jobs
            self._generation += 1
            running = self._running
            previous_executor = self._executor
            if running and worker_count_changed:
                self._executor = ThreadPoolExecutor(
                    max_workers=runtime_config.worker_threads,
                    thread_name_prefix=f"yichen-workbench-g{self._generation}",
                )
            self._schedule_locked()
        if running and worker_count_changed and previous_executor is not None:
            previous_executor.shutdown(wait=False, cancel_futures=False)
        return {
            "action": "reload",
            "status": "completed",
            "generation": self._generation,
            "active_jobs": self._active_count(),
        }

    def _claim_v2_provider_execution(self, kernel: object) -> None:
        """One-way claim used only while the exact v2 kernel is activating."""

        with self._lock:
            if (
                self._active_workers != 0
                or any(
                    record.state not in TERMINAL_STATES
                    for record in self._jobs.values()
                )
                or any(self._pending_by_channel.values())
            ):
                raise RuntimeError(
                    "llm.workbench.v2_provider_runtime_not_quiescent"
                )
            _claim_v2_owned_runtime(self, kernel, "provider")

    def _bind_v2_provider_executor(
        self,
        kernel: object,
        executor: object,
    ) -> None:
        with self._lock:
            _bind_v2_owned_runtime_executor(
                self,
                kernel,
                executor,
                "provider",
            )

    def _bind_v2_provider_result_projector(
        self,
        kernel: object,
        executor: object,
        result_projector: ProviderResultProjector,
    ) -> None:
        with self._lock:
            if (
                not callable(result_projector)
                or self._result_projector is not None
                or self._v2_provider_result_projector is not None
                or not _v2_owned_runtime_owner_is_exact(
                    self,
                    kernel,
                    executor,
                )
            ):
                raise RuntimeError("llm.workbench.v2_provider_result_projector_invalid")
            self._result_projector = result_projector
            self._v2_provider_result_projector = result_projector

    def _bind_v2_child_executor(
        self,
        kernel: object,
        executor: object,
    ) -> None:
        with self._lock:
            _bind_v2_owned_runtime_executor(
                self,
                kernel,
                executor,
                "child",
            )

    def _release_v2_provider_execution(
        self,
        kernel: object,
        executor: object | None,
        _release=_release_v2_owned_runtime,
    ) -> None:
        """Compensate a failed kernel activation while the runtime is quiescent."""

        with self._lock:
            if (
                self._active_workers != 0
                or any(
                    record.state not in TERMINAL_STATES
                    for record in self._jobs.values()
                )
                or any(self._pending_by_channel.values())
            ):
                raise RuntimeError("llm.workbench.v2_provider_release_not_quiescent")
            _release(self, kernel, executor)
            if self._v2_provider_result_projector is not None:
                self._result_projector = None
                self._v2_provider_result_projector = None

    def _release_v2_child_execution(
        self,
        kernel: object,
        executor: object,
        _release=_release_v2_owned_runtime,
    ) -> None:
        with self._lock:
            _release(self, kernel, executor, "child")

    def _retire_v2_execution(
        self,
        kernel: object,
        provider_executor: object,
        child_executor: object,
        *,
        _retirement_capability: object,
        _retire=_retire_v2_owned_runtime,
    ) -> int:
        """Retire a stopped v2 runtime after the kernel proves durable zero."""

        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise RuntimeError("llm.workbench.v2_runtime_retirement_unauthorized")
        validate(_retirement_capability, component="runtime")
        with self._lock:
            if (
                self._running
                or self._stopping
                or self._executor is not None
                or self._active_workers != 0
                or self._active_count_locked() != 0
                or any(self._pending_by_channel.values())
                or self._ready_channels
                or self._ready_channel_ids
                or self._running_by_channel
            ):
                raise RuntimeError(
                    "llm.workbench.v2_runtime_retirement_not_quiescent"
                )
            retired_jobs = _retire(
                self,
                kernel,
                provider_executor,
                child_executor,
            )
            if self._v2_provider_result_projector is not None:
                self._result_projector = None
                self._v2_provider_result_projector = None
            self._next_cleanup_at = 0.0
            return retired_jobs

    def _preflight_v2_execution_retirement(
        self,
        kernel: object,
        provider_executor: object,
        child_executor: object,
        *,
        _retirement_capability: object,
        _preflight=_preflight_retire_v2_owned_runtime,
    ) -> int:
        """Verify terminal runtime retirement without clearing retained jobs."""

        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise RuntimeError("llm.workbench.v2_runtime_retirement_unauthorized")
        validate(_retirement_capability, component="runtime")
        with self._lock:
            if (
                self._running
                or self._stopping
                or self._executor is not None
                or self._active_workers != 0
                or self._active_count_locked() != 0
                or any(self._pending_by_channel.values())
                or self._ready_channels
                or self._ready_channel_ids
                or self._running_by_channel
            ):
                raise RuntimeError(
                    "llm.workbench.v2_runtime_retirement_not_quiescent"
                )
            return len(
                _preflight(
                    self,
                    kernel,
                    provider_executor,
                    child_executor,
                )
            )

    def submit(
        self,
        request: JobRequest | dict[str, Any],
        *,
        default_route: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        return self._submit_impl(request, default_route=default_route)

    def _submit_impl(
        self,
        request: JobRequest | dict[str, Any],
        *,
        default_route: dict[str, str] | None = None,
        channel_snapshot: ChannelConfig | None = None,
    ) -> dict[str, Any]:
        parsed = (
            request
            if isinstance(request, JobRequest)
            else JobRequest.model_validate(request)
        )
        submission_fingerprint = _request_fingerprint(parsed)
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "submit"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            self._cleanup_locked()
            if not self._running or self._executor is None:
                raise RuntimeError("llm.workbench.runtime_not_started")
            existing = self._jobs.get(parsed.key)
            if existing is not None:
                if existing.submission_fingerprint != submission_fingerprint:
                    raise RuntimeError("llm.workbench.invocation_conflict")
                return self._submitted_payload(existing)
            if channel_snapshot is not None and _v2_owned_runtime_is_unclaimed(self):
                raise RuntimeError("llm.workbench.v2_provider_execution_unauthorized")
            resolved, channel, model = self._resolve(
                parsed, default_route, channel_snapshot=channel_snapshot,
            )
            if (
                self._waiting_count_locked() >= self._runtime_config.queue_capacity
                and not (
                    self._active_workers < self._runtime_config.worker_threads
                    and self._running_by_channel.get(channel.channel_id, 0)
                    < self._channel_capacities.get(channel.channel_id, 0)
                    and not self._pending_by_channel.get(channel.channel_id)
                )
            ):
                raise RuntimeError("llm.workbench.queue_full")
            record = _JobRecord(
                request=resolved,
                submission_fingerprint=submission_fingerprint,
                channel=channel,
                model=model,
                runtime=self._runtime_config.model_copy(deep=True),
                model_observation=current_model_request_collector(),
            )
            if not _register_v2_owned_runtime_job(self, record):
                raise RuntimeError(
                    "llm.workbench.v2_provider_execution_unauthorized"
                )
            self._jobs[resolved.key] = record
            self._pending_by_channel.setdefault(channel.channel_id, deque()).append(
                record
            )
            self._mark_channel_ready_locked(channel.channel_id)
            self._schedule_locked()
            return self._submitted_payload(record)

    def resolve_route(
        self,
        request: RouteRequest | dict[str, Any],
        *,
        default_route: dict[str, str] | None = None,
        channel_snapshot: ChannelConfig | None = None,
    ) -> dict[str, str]:
        parsed = (
            request
            if isinstance(request, RouteRequest)
            else RouteRequest.model_validate(request)
        )
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "resolve_route"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            if not self._running or self._executor is None:
                raise RuntimeError("llm.workbench.runtime_not_started")
            channel, model = self._resolve_route(
                parsed.channel_id,
                parsed.model_id,
                parsed.operation,
                default_route,
                parsed.required_capabilities,
                expected_fingerprint=parsed.definition_fingerprint,
                require_available=False,
                channel_snapshot=channel_snapshot,
            )
            return {
                "channel_id": channel.channel_id,
                "model_id": model.model_id,
                "definition_fingerprint": self.route_definition_fingerprint(
                    channel, model
                ),
            }

    def _publish_channels_impl(self, channels_config: ChannelsConfig) -> None:
        """Publish future admissions without replacing workers or queued records."""
        with self._lock:
            if (_v2_owned_runtime_is_unclaimed(self)
                    or not _v2_owned_runtime_call_allowed(self, "publish_channels")):
                raise RuntimeError("llm.workbench.v2_provider_execution_unauthorized")
            self._channels_config = channels_config.model_copy(deep=True)
            # Removed routes may still belong to admitted agents. Keep their
            # queue capacity until this runtime retires; never strand old jobs.
            self._channel_capacities.update(self._new_channel_capacities(channels_config))
            for channel_id in self._pending_by_channel:
                self._mark_channel_ready_locked(channel_id)
            self._schedule_locked()

    def poll(self, job_id: str, step_id: str) -> dict[str, Any]:
        return self._poll_impl(job_id, step_id)

    def _poll_impl(self, job_id: str, step_id: str) -> dict[str, Any]:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "poll"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            self._cleanup_locked()
            record = self._jobs.get(f"{job_id}\0{step_id}")
            if record is None:
                raise KeyError("llm.workbench.invocation_not_found")
            return self._poll_payload(record)

    def _current_submission_outcome_impl(self, owner, token):
        with self._lock:
            return _current_v2_owned_submission_outcome(self, owner, token)

    def _wait_current_impl(
        self, job_id: str, step_id: str, *, timeout_seconds: float | None = None,
    ) -> dict[str, Any]:
        if timeout_seconds is not None and timeout_seconds < 0:
            raise ValueError("provider wait timeout cannot be negative")
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "wait"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            record = self._jobs.get(f"{job_id}\0{step_id}")
            if record is None or not record.current_task_owned:
                raise KeyError("llm.workbench.invocation_not_found")
        try:
            record.logical_finished.result(timeout=timeout_seconds)
        except TimeoutError:
            pass
        with self._lock:
            return self._poll_payload(record)

    def _current_completion_signal_impl(self, job_id: str, step_id: str) -> Future[None]:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "completion_signal"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            record = self._jobs.get(f"{job_id}\0{step_id}")
            if record is None or not record.current_task_owned:
                raise KeyError("llm.workbench.invocation_not_found")
            signal: Future[None] = Future()
            signal.set_running_or_notify_cancel()
            # Expose a wakeup only, not the writable completion of the broker record.
            record.logical_finished.add_done_callback(lambda _finished: signal.set_result(None))
            return signal

    def _consume_terminal_impl(
        self,
        job_id: str,
        step_id: str,
        *,
        _abandon=None,
    ) -> dict[str, Any]:
        """Release one V2-owned terminal transport result after durable use."""

        key = f"{job_id}\0{step_id}"
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "abandon_model_delivery" if _abandon is not None else "consume_terminal"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            record = self._jobs.get(key)
            if record is not None and (
                record.state not in TERMINAL_STATES
                or record.active_provider is not None
            ):
                raise RuntimeError("llm.workbench.v2_terminal_not_consumable")
            consumed = (
                record is not None
                if _v2_owned_runtime_is_unclaimed(self)
                else _consume_v2_owned_runtime_terminal(
                    self,
                    job_id,
                    step_id,
                    _abandon,
                )
            )
            if record is None:
                return {
                    "job_id": job_id,
                    "step_id": step_id,
                    "consumed": consumed,
                    "already_consumed": not consumed,
                }
            if not consumed:
                raise RuntimeError("llm.workbench.v2_terminal_consume_conflict")
            self._jobs.pop(key)
            queue = self._pending_by_channel.get(record.channel.channel_id)
            if queue is not None:
                retained = deque(item for item in queue if item is not record)
                if retained:
                    self._pending_by_channel[record.channel.channel_id] = retained
                else:
                    self._pending_by_channel.pop(record.channel.channel_id, None)
            return {
                "job_id": job_id,
                "step_id": step_id,
                "consumed": True,
                "already_consumed": False,
            }

    def _abandon_model_delivery_impl(self, job_id, step_id, *, owner, token):
        return self._consume_terminal_impl(job_id, step_id, _abandon=(owner, token))

    def release_session(self, job_id: str) -> dict[str, Any]:
        return self._release_session_impl(job_id)

    def _release_session_impl(self, job_id: str) -> dict[str, Any]:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "release_session"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            retained = [
                record
                for record in self._jobs.values()
                if record.request.job_id == job_id
            ]
            if any(record.state not in TERMINAL_STATES for record in retained):
                raise RuntimeError("llm.workbench.session_active")
            if retained:
                raise RuntimeError("llm.workbench.session_terminal_pending")
            coordinator = self._execution_coordinator
            release_job = getattr(coordinator, "release_job", None)
            released = int(release_job(job_id)) if callable(release_job) else 0
            if released < 0:
                raise RuntimeError("llm.workbench.session_release_invalid")
            return {
                "job_id": job_id,
                "released": True,
                "released_snapshots": released,
            }

    def export_session_checkpoint(
        self,
        job_id: str,
        step_id: str,
    ) -> dict[str, Any] | None:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "export_checkpoint"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
        coordinator = self._execution_coordinator
        exporter = getattr(coordinator, "export_session_checkpoint", None)
        return exporter(job_id, step_id) if callable(exporter) else None

    def restore_session_checkpoint(self, payload: dict[str, Any]) -> bool:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "restore_checkpoint"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
        coordinator = self._execution_coordinator
        restorer = getattr(coordinator, "restore_session_checkpoint", None)
        return bool(restorer(payload)) if callable(restorer) else False

    def cancel(
        self,
        job_id: str,
        step_id: str,
        *,
        interrupt: CancellationInterrupt | None = None,
    ) -> dict[str, Any]:
        return self._cancel_impl(
            job_id,
            step_id,
            interrupt=interrupt,
        )

    def _cancel_impl(
        self,
        job_id: str,
        step_id: str,
        *,
        interrupt: CancellationInterrupt | None = None,
    ) -> dict[str, Any]:
        interrupt_target: tuple[str, ChannelConfig] | None = None
        provider_to_abort: WorkbenchProvider | None = None
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "cancel"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            record = self._jobs.get(f"{job_id}\0{step_id}")
            if record is None:
                raise KeyError("llm.workbench.invocation_not_found")
            if record.state in {"succeeded", "failed"}:
                if record.cancellation_result is None:
                    provider_to_abort = record.resource_provider
                    if provider_to_abort is None:
                        record.cancellation_result = ProviderAbortResult(
                            provider_interrupted=True,
                            resources_released=True,
                            diagnostic="llm.provider_abort_no_active_execution",
                        )
                    else:
                        record.cancellation_result = ProviderAbortResult(
                            provider_interrupted=False,
                            resources_released=False,
                            diagnostic="llm.provider_abort_in_progress",
                        )
                    record.updated_at = time.monotonic()
            elif record.state not in TERMINAL_STATES:
                if record.state == "running" and interrupt is not None:
                    # task_id is unique per accepted submission, unlike the
                    # reusable job/step idempotency key.
                    interrupt_target = (record.task_id, record.channel)
                if record.cancellation_result is None:
                    provider_to_abort = (
                        record.active_provider or record.resource_provider
                    )
                    if provider_to_abort is not None:
                        record.cancellation_result = ProviderAbortResult(
                            provider_interrupted=False,
                            resources_released=False,
                            diagnostic="llm.provider_abort_in_progress",
                        )
                record.cancellation.set()
                if record.future is not None:
                    record.future.cancel()
                if record.state in {"running", "cancelling"}:
                    record.state = "cancelling"
                else:
                    self._mark_cancelled_locked(record)
                record.updated_at = time.monotonic()
                self._mark_channel_ready_locked(record.channel.channel_id)
                self._schedule_locked()
            elif record.cancellation_result is None and record.state == "cancelled":
                record.cancellation_result = ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=True,
                    diagnostic="llm.provider_abort_no_active_execution",
                )
                record.updated_at = time.monotonic()
        if interrupt_target is not None:
            try:
                interrupt(*interrupt_target)
            except (OSError, RuntimeError):
                pass
        if provider_to_abort is not None:
            result = self._abort_provider(provider_to_abort)
            with self._lock:
                record.cancellation_result = result
                record.updated_at = time.monotonic()
        with self._lock:
            return self._poll_payload(record)

    def scheduling_diagnostics(self) -> dict[str, Any]:
        """Count physical records, including routes removed after admission."""
        with self._lock:
            return {
                "observed_at_unix_ms": int(time.time() * 1000),
                "running_jobs": sum(record.state in {"running", "cancelling"}
                                    for record in self._jobs.values()),
                "pending_jobs": sum(record.state == "pending" for record in self._jobs.values()),
                "configured_capacity": sum(channel.max_concurrent
                                           for channel in self._channels_config.channels if channel.enabled),
            }

    def channel_snapshots(self) -> list[dict[str, Any]]:
        now_ms = int(time.time() * 1000)
        with self._lock:
            channels = [
                channel.model_copy(deep=True)
                for channel in self._channels_config.channels
            ]
            records = [
                (
                    record.channel.channel_id,
                    record.state,
                    record.request.job_id,
                )
                for record in self._jobs.values()
            ]
        snapshots: list[dict[str, Any]] = []
        for channel in channels:
            active = sorted(
                job_id
                for channel_id, state, job_id in records
                if channel_id == channel.channel_id
                and state in {"running", "cancelling"}
            )
            waiting = sum(
                1
                for channel_id, state, _job_id in records
                if channel_id == channel.channel_id and state == "pending"
            )
            if not channel.enabled:
                state = "blocked"
                status_code = "llm.channel.disabled"
            elif not channel.credential_ready:
                state = "blocked"
                status_code = "llm.channel.unconfigured"
            elif active:
                state = "running"
                status_code = None
            elif waiting:
                state = "queued"
                status_code = None
            else:
                state = "idle"
                status_code = None
            snapshots.append(
                {
                    "definition": {
                        "channel_id": channel.channel_id,
                        "provider_id": channel.provider_id,
                        "adapter": f"llm.{channel.adapter.replace('_', '.')}",
                        "model_ids": sorted(model.model_id for model in channel.models),
                        "max_concurrent": channel.max_concurrent,
                        "enabled": channel.enabled,
                    },
                    "state": state,
                    "active_job_ids": active,
                    "waiting_jobs": waiting,
                    "estimated_remaining_ms": None,
                    "cooldown_until_unix_ms": None,
                    "status_code": status_code,
                    "observed_at_unix_ms": now_ms,
                }
            )
        return snapshots

    def route_definitions(self) -> ChannelsConfig:
        """Returns the exact channel definitions used by route resolution."""
        return self._route_definitions_impl()

    def _route_definitions_impl(self) -> ChannelsConfig:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "route_definitions"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            return self._channels_config.model_copy(deep=True)

    def route_definition_fingerprint(
        self,
        channel: ChannelConfig,
        model: ModelSpec,
    ) -> str:
        return self._route_definition_fingerprint_impl(channel, model)

    def _route_definition_fingerprint_impl(
        self,
        channel: ChannelConfig,
        model: ModelSpec,
    ) -> str:
        with self._lock:
            if not _v2_owned_runtime_call_allowed(self, "route_fingerprint"):
                raise RuntimeError("llm.workbench.v2_provider_kernel_owned")
            material = (
                self._route_definition_material_provider(channel, model)
                if self._route_definition_material_provider is not None
                else None
            )
            return route_definition_fingerprint(channel, model, material)

    def health(self) -> dict[str, Any]:
        with self._lock:
            active = self._active_count_locked()
            return {
                "status": "healthy" if self._running else "stopped",
                "generation": self._generation,
                "running": self._running,
                "active_jobs": active,
                "max_active_jobs": self._max_active_jobs,
                "queue_capacity": self._runtime_config.queue_capacity,
                "worker_threads": self._runtime_config.worker_threads,
                "channels": len(self._channels_config.channels),
            }

    @_v2_owned_runtime_execution_guard
    def _execute(
        self,
        record: _JobRecord,
        create_provider: Callable[[], WorkbenchProvider],
    ) -> None:
        lease = ExitStack()
        permit = None
        try:
            if record.cancellation.is_set():
                self._mark_cancelled(record)
                return
            catalog = self._shared_channel_catalog
            if catalog is not None and self._furnace is None:
                grant = catalog.grant_for_dispatch(record.channel)
                if grant is None:
                    raise ProviderExecutionError(
                        "llm.workbench.channels.revoked",
                        "The registered channel changed before provider execution.",
                    )
                options = dict(timeout_seconds=min(30.0, record.runtime.request_timeout_seconds),
                               cancelled=record.cancellation)
                args = (catalog.store.channel_permit_root, record.channel.channel_id, record.channel.max_concurrent)
                permit = (physical_channel_permit(*args, **options) if catalog.fence is None
                          else catalog.fence.effect_permit(*args, grant, **options))
            with self._lock:
                if record.state == "cancelled":
                    return
                record.state = "running"
                record.updated_at = time.monotonic()
            if self._furnace is not None:
                if record.furnace_snapshot is None or not callable(record.furnace_authority):
                    raise ProviderExecutionError("llm.workbench.v2_provider_execution_unauthorized",
                                                 "The exact admitted Furnace scope is unavailable.")

                def physical_start():
                    record.furnace_started = True

                request_timeout = record.runtime.request_timeout_seconds
                generation_timeout = (_request_generation_timeout_seconds(record.request, record.runtime.generation_read_timeout_seconds)
                    if record.request.operation in {Operation.CHAT, Operation.IMAGE_UNDERSTANDING, Operation.IMAGE_GENERATION,
                                                     Operation.VIDEO_GENERATION} else request_timeout)
                client = self._furnace.invocation(record.furnace_snapshot, request=record.request, channel=record.channel,
                    assets=self._furnace_assets, timeout=generation_timeout, request_timeout=request_timeout, cancelled=record.cancellation,
                    authority=record.furnace_authority, observer=record.furnace_observer, collector=record.model_observation,
                    on_physical_start=physical_start)
            else:
                client = create_provider()
            cancelled_before_execution = False
            try:
                # Provider construction is outside the runtime lock. Bind the
                # per-submission token only after construction, then re-check
                # cancellation before any provider work can begin. Local
                # providers carry this event into their supervisor handshake,
                # closing the remaining check-to-registration race.
                bind_execution_context = getattr(
                    client,
                    "bind_execution_context",
                    None,
                )
                if callable(bind_execution_context):
                    bind_execution_context(record.task_id, record.cancellation)
                bind_asset_context = getattr(client, "bind_asset_context", None)
                if callable(bind_asset_context):
                    bind_asset_context(record.request)
                with self._lock:
                    record.active_provider = client
                    record.resource_provider = client
                if record.cancellation.is_set():
                    cancelled_before_execution = True
                else:
                    if permit is not None:
                        lease.enter_context(permit)
                    if record.cancellation.is_set():
                        cancelled_before_execution = True
                    else:
                        coordinator = self._execution_coordinator
                        if self._furnace is None:
                            from .local_deploy.provider import LocalLlamaProviderClient
                            observation = observe_model_route(record.model_observation, record.channel.provider_id,
                                record.channel.channel_id, record.model.model_id,
                                covered=record.request.operation == Operation.CHAT
                                and isinstance(client, (ProviderClient, LocalLlamaProviderClient)))
                        else:
                            observation = nullcontext()
                        with observation:
                            output = (
                                coordinator.execute(
                                    client,
                                    record.request,
                                    record.model,
                                    record.channel,
                                    record.cancellation,
                                    event_sink=lambda event: self._record_execution_event(
                                        record,
                                        event,
                                    ),
                                )
                                if coordinator is not None
                                else client.execute(record.request, record.model)
                            )
            finally:
                with self._lock:
                    if record.active_provider is client:
                        record.active_provider = None
                    if record.furnace_snapshot is not None:
                        record.furnace_physical_done = client.physical_done
                        record.furnace_unknown = client.effect == "unknown" or (client.submitted and not client.physical_done)
                client.close()
            if cancelled_before_execution:
                # Publish cancellation only after the constructed provider has
                # released its resources; pollers must not observe a false
                # resources_released receipt while close is still pending.
                self._mark_cancelled(record)
                return
            result_projector = self._result_projector
            if result_projector is not None:
                output = result_projector(output)
            encoded_size = len(
                json.dumps(output, ensure_ascii=False, allow_nan=False).encode("utf-8")
            )
            if encoded_size > record.runtime.max_result_bytes:
                raise ProviderExecutionError(
                    "llm.result_too_large",
                    "provider result exceeds the workbench result limit",
                )
            with self._lock:
                if record.cancellation.is_set() or record.state == "cancelled":
                    if record.current_task_owned:
                        record.late_output = output
                    self._mark_cancelled_locked(record)
                    return
                record.state = "succeeded"
                record.output = output
                record.error = None
                self._append_terminal_event_locked(record, "succeeded")
                record.updated_at = time.monotonic()
        except ChannelPermitUnavailable:
            if record.cancellation.is_set():
                self._mark_cancelled(record)
            else:
                self._fail(record, "llm.workbench.shared_channel_busy",
                           "The registered channel did not become available before its wait limit.")
        except SharedChannelStateError as error:
            if record.cancellation.is_set():
                self._mark_cancelled(record)
            else:
                self._fail(record, error.code, "The registered channel is not available for provider execution.")
        except ProviderExecutionError as error:
            self._fail(
                record,
                error.code,
                error.message,
                retryable=error.retryable,
                detail=error.detail,
                protocol_correction_kinds=error.protocol_correction_kinds,
                protocol_correction_details=error.protocol_correction_details,
                protocol_corrections=error.protocol_corrections,
                execution_transcript=error.execution_transcript,
                usage=error.usage,
                session_checkpoint_available=(
                    error.session_checkpoint_available
                ),
                tool_calls=error.tool_calls,
                tool_requests_current_step=error.tool_requests_current_step,
            )
        except Exception:
            self._fail(
                record,
                "llm.execution_failed",
                "The workbench provider execution failed.",
            )
        finally:
            lease.close()

    def _record_execution_event(
        self,
        record: _JobRecord,
        event: dict[str, Any],
    ) -> None:
        with self._lock:
            if event.get("kind") == "terminal":
                status = event.get("status")
                self._append_terminal_event_locked(
                    record,
                    status if isinstance(status, str) else "failed",
                    payload=event.get("payload"),
                    at_unix_ms=event.get("at_unix_ms"),
                )
                return
            normalized = normalize_execution_event(
                event,
                sequence=len(record.execution_transcript) + 1,
            )
            if normalized is None:
                return
            candidate = bounded_execution_transcript(
                [*record.execution_transcript, normalized]
            )
            if len(candidate) > len(record.execution_transcript):
                record.execution_transcript = candidate
                record.updated_at = time.monotonic()

    @staticmethod
    def _append_terminal_event_locked(
        record: _JobRecord,
        status: str,
        *,
        payload: Any = None,
        at_unix_ms: Any = None,
    ) -> None:
        last = record.execution_transcript[-1] if record.execution_transcript else None
        if (
            isinstance(last, dict)
            and last.get("kind") == "terminal"
            and last.get("status") == status
        ):
            return
        raw_event: dict[str, Any] = {"kind": "terminal", "status": status}
        if payload is not None:
            raw_event["payload"] = payload
        if isinstance(at_unix_ms, int) and not isinstance(at_unix_ms, bool):
            raw_event["at_unix_ms"] = at_unix_ms
        normalized = normalize_execution_event(
            raw_event,
            sequence=len(record.execution_transcript) + 1,
        )
        if normalized is None:
            return
        candidate = bounded_execution_transcript(
            [*record.execution_transcript, normalized]
        )
        if len(candidate) > len(record.execution_transcript):
            record.execution_transcript = candidate
            return
        # Keep the authoritative terminal outcome even if earlier detail filled
        # the bounded transcript. The replaced tail remains explicitly marked.
        normalized["truncated"] = True
        normalized["payload"] = {
            "terminal": normalized.get("payload"),
            "transcript_tail_replaced": True,
        }
        if record.execution_transcript:
            normalized["sequence"] = len(record.execution_transcript)
            record.execution_transcript[-1] = normalized
        else:
            record.execution_transcript = [normalized]

    def _fail(
        self,
        record: _JobRecord,
        code: str,
        message: str,
        *,
        retryable: bool = False,
        detail: str | None = None,
        protocol_correction_kinds: tuple[str, ...] = (),
        protocol_correction_details: tuple[dict[str, Any], ...] = (),
        protocol_corrections: int | None = None,
        execution_transcript: tuple[dict[str, Any], ...] = (),
        usage: dict[str, Any] | None = None,
        session_checkpoint_available: bool = False,
        tool_calls: int | None = None,
        tool_requests_current_step: int | None = None,
    ) -> None:
        with self._lock:
            if record.cancellation.is_set() or record.state == "cancelled":
                if record.current_task_owned:
                    record.late_error = {"code": code, "usage": _safe_partial_usage(usage)}
                self._mark_cancelled_locked(record)
                return
            record.state = "failed"
            record.output = None
            record.error = {
                "code": code,
                "category": "dependency_unavailable" if retryable else "internal",
                "message_key": f"error.{code}",
                "message": _bounded_error_message(message),
                "retryability": "automatic" if retryable else "manual",
                "severity": "error",
            }
            if detail:
                record.error["detail"] = _bounded_error_message(detail, limit=4_096)
                if (
                    len(detail) <= 512
                    and re.fullmatch(
                        r"resource\.stage[12]_host\.[a-z0-9_]+(?:\.[a-z0-9_]+)*",
                        detail,
                    )
                    is not None
                ):
                    record.error["cause_code"] = detail
            safe_usage = _safe_partial_usage(usage)
            if safe_usage is not None:
                record.error["usage"] = safe_usage
            if session_checkpoint_available:
                record.error["session_checkpoint_available"] = True
            if (
                isinstance(tool_calls, int)
                and not isinstance(tool_calls, bool)
                and 0 <= tool_calls <= MAX_PACKAGE_TOOL_CALLS
            ):
                record.error["tool_calls"] = tool_calls
            if (
                isinstance(tool_requests_current_step, int)
                and not isinstance(tool_requests_current_step, bool)
                and 0 <= tool_requests_current_step <= MAX_PACKAGE_TOOL_CALLS
            ):
                record.error["tool_requests_current_step"] = (
                    tool_requests_current_step
                )
            safe_correction_kinds = [
                kind
                for kind in protocol_correction_kinds[:16]
                if isinstance(kind, str)
                and re.fullmatch(r"[a-z][a-z0-9_]{0,63}", kind) is not None
            ]
            safe_correction_count = (
                protocol_corrections
                if isinstance(protocol_corrections, int)
                and not isinstance(protocol_corrections, bool)
                and 0 <= protocol_corrections <= 1_000_000
                else None
            )
            if safe_correction_count is None and safe_correction_kinds:
                safe_correction_count = len(safe_correction_kinds)
            if safe_correction_count is not None:
                record.error["protocol_corrections"] = {
                    "count": safe_correction_count,
                }
                if safe_correction_kinds:
                    record.error["protocol_corrections"]["kinds"] = (
                        safe_correction_kinds
                    )
                safe_details = _safe_protocol_correction_details(
                    protocol_correction_details,
                    expected_kinds=safe_correction_kinds,
                )
                if safe_details:
                    record.error["protocol_corrections"]["details"] = safe_details
            if not record.execution_transcript and execution_transcript:
                record.execution_transcript = bounded_execution_transcript(
                    execution_transcript
                )
            self._append_terminal_event_locked(
                record,
                "failed",
                payload={"error": record.error},
            )
            record.updated_at = time.monotonic()

    @staticmethod
    def _abort_provider(provider: WorkbenchProvider) -> ProviderAbortResult:
        try:
            result = provider.abort()
        except Exception:
            return ProviderAbortResult(
                provider_interrupted=False,
                resources_released=False,
                diagnostic="llm.provider_abort_failed",
            )
        if not isinstance(result, ProviderAbortResult):
            return ProviderAbortResult(
                provider_interrupted=False,
                resources_released=False,
                diagnostic="llm.provider_abort_result_invalid",
            )
        return result

    def _mark_cancelled(self, record: _JobRecord) -> None:
        with self._lock:
            self._mark_cancelled_locked(record)

    def _mark_cancelled_locked(self, record: _JobRecord) -> None:
        record.state = "cancelled"
        record.output = None
        record.error = None
        self._append_terminal_event_locked(record, "cancelled")
        if record.cancellation_result is None:
            record.cancellation_result = ProviderAbortResult(
                provider_interrupted=True,
                resources_released=True,
                diagnostic="llm.cancelled_before_provider_start",
            )
        record.updated_at = time.monotonic()
        if record.current_task_owned and (record.future is None or record.future.cancelled()):
            _abandon_v2_owned_runtime_job(self, record)

    def _effective_capabilities(
        self,
        channel: ChannelConfig,
        model: ModelSpec,
        operation: Operation,
    ) -> set[str]:
        if self._operation_capability_provider is not None:
            return set(
                self._operation_capability_provider(channel, model, operation)
            )
        if self._effective_capability_provider is not None:
            return set(self._effective_capability_provider(channel, model))
        return set(model.capabilities)

    def _resolve(
        self,
        request: JobRequest,
        default_route: dict[str, str] | None,
        *,
        channel_snapshot: ChannelConfig | None = None,
    ) -> tuple[JobRequest, ChannelConfig, ModelSpec]:
        channel, model = self._resolve_route(
            request.channel_id,
            request.model_id,
            request.operation,
            default_route,
            request.required_capabilities,
            expected_fingerprint=request.definition_fingerprint,
            require_available=True,
            channel_snapshot=channel_snapshot,
        )
        definition_fingerprint = self.route_definition_fingerprint(channel, model)
        resolved = request.model_copy(
            update={
                "channel_id": channel.channel_id,
                "model_id": model.model_id,
                "definition_fingerprint": definition_fingerprint,
            }
        )
        return resolved, channel, model

    def _resolve_route(
        self,
        channel_id: str | None,
        model_id: str | None,
        operation: Operation,
        default_route: dict[str, str] | None,
        required_capabilities: list[str],
        *,
        expected_fingerprint: str | None,
        require_available: bool,
        channel_snapshot: ChannelConfig | None = None,
    ) -> tuple[ChannelConfig, ModelSpec]:
        implicit_route = channel_id is None or model_id is None
        if implicit_route and default_route is None:
            raise RuntimeError("llm.workbench.default_route_unavailable")
        known_capabilities = set(CONTROLLED_CAPABILITIES)
        if self._known_capability_provider is not None:
            known_capabilities.update(self._known_capability_provider())
        unknown_capabilities = set(required_capabilities) - known_capabilities
        if unknown_capabilities:
            raise RuntimeError("llm.workbench.capability_unknown")
        if implicit_route:
            return self._resolve_implicit_route(
                operation,
                default_route,
                required_capabilities,
                require_available=require_available,
            )
        assert channel_id is not None and model_id is not None
        channel = next(
            (
                item
                for item in ([channel_snapshot] if channel_snapshot is not None else self._channels_config.channels)
                if item.channel_id == channel_id
            ),
            None,
        )
        if channel is None:
            raise RuntimeError("llm.workbench.channel_unavailable")
        model = next(
            (item for item in channel.models if item.model_id == model_id),
            None,
        )
        if model is None:
            raise RuntimeError("llm.workbench.model_unavailable")
        if operation not in model.operations:
            raise RuntimeError("llm.workbench.model_operation_unavailable")
        definition_fingerprint = self.route_definition_fingerprint(channel, model)
        if (
            expected_fingerprint is not None
            and expected_fingerprint != definition_fingerprint
        ):
            raise RuntimeError("llm.workbench.route_definition_changed")
        effective_capabilities = self._effective_capabilities(
            channel,
            model,
            operation,
        )
        if not set(required_capabilities).issubset(effective_capabilities):
            raise RuntimeError("llm.workbench.capability_unavailable")
        if require_available and not channel.enabled:
            raise RuntimeError("llm.workbench.channel_unavailable")
        if require_available and not channel.credential_ready:
            raise RuntimeError("llm.workbench.channel_credential_missing")
        if require_available and self._route_availability_checker is not None:
            unavailable_reason = self._route_availability_checker(channel, model)
            if unavailable_reason is not None:
                raise RuntimeError(unavailable_reason)
        return channel.model_copy(deep=True), model.model_copy(deep=True)

    def _resolve_implicit_route(
        self,
        operation: Operation,
        default_route: dict[str, str] | None,
        required_capabilities: list[str],
        *,
        require_available: bool,
    ) -> tuple[ChannelConfig, ModelSpec]:
        assert default_route is not None
        default_key = (
            default_route.get("channel_id"),
            default_route.get("model_id"),
        )
        candidates = sorted(
            (
                (channel, model)
                for channel in self._channels_config.channels
                for model in channel.models
            ),
            key=lambda pair: (
                0
                if (pair[0].channel_id, pair[1].model_id) == default_key
                else 1,
                pair[0].channel_id,
                pair[1].model_id,
            ),
        )
        operation_candidates = [
            (channel, model)
            for channel, model in candidates
            if operation in model.operations
        ]
        capability_candidates = [
            (channel, model)
            for channel, model in operation_candidates
            if set(required_capabilities).issubset(
                self._effective_capabilities(channel, model, operation)
            )
        ]
        if not operation_candidates:
            raise RuntimeError("llm.workbench.model_operation_unavailable")
        if not capability_candidates:
            raise RuntimeError("llm.workbench.capability_unavailable")
        if not require_available:
            channel, model = capability_candidates[0]
            return channel.model_copy(deep=True), model.model_copy(deep=True)

        first_unavailable_reason: str | None = None
        for channel, model in capability_candidates:
            if not channel.enabled:
                if first_unavailable_reason is None:
                    first_unavailable_reason = "llm.workbench.channel_unavailable"
                continue
            if not channel.credential_ready:
                if first_unavailable_reason is None:
                    first_unavailable_reason = (
                        "llm.workbench.channel_credential_missing"
                    )
                continue
            if self._route_availability_checker is not None:
                unavailable_reason = self._route_availability_checker(channel, model)
                if unavailable_reason is not None:
                    if first_unavailable_reason is None:
                        first_unavailable_reason = unavailable_reason
                    continue
            return channel.model_copy(deep=True), model.model_copy(deep=True)
        raise RuntimeError(
            first_unavailable_reason or "llm.workbench.capability_unavailable"
        )

    def _new_channel_capacities(
        self, channels: ChannelsConfig,
    ) -> dict[str, int]:
        return {
            channel.channel_id: (self._runtime_config.worker_threads if self._furnace is not None else channel.max_concurrent)
            for channel in channels.channels
            if channel.enabled
        }

    def _mark_channel_ready_locked(self, channel_id: str) -> None:
        queue = self._pending_by_channel.get(channel_id)
        if queue is None:
            return
        while queue and queue[0].state == "cancelled":
            queue.popleft()
        capacity = self._channel_capacities.get(channel_id, 0)
        running = self._running_by_channel.get(channel_id, 0)
        if queue and running < capacity and channel_id not in self._ready_channel_ids:
            self._ready_channels.append(channel_id)
            self._ready_channel_ids.add(channel_id)

    def _schedule_locked(self) -> None:
        executor = self._executor
        if not self._running or executor is None:
            return
        while (
            self._active_workers < self._runtime_config.worker_threads
            and self._active_workers < self._max_active_jobs
            and self._ready_channels
        ):
            channel_id = self._ready_channels.popleft()
            self._ready_channel_ids.discard(channel_id)
            queue = self._pending_by_channel.get(channel_id)
            if queue is None:
                continue
            while queue and queue[0].state == "cancelled":
                queue.popleft()
            capacity = self._channel_capacities.get(channel_id, 0)
            running = self._running_by_channel.get(channel_id, 0)
            if not queue or running >= capacity:
                continue
            record = queue.popleft()
            if not _authorize_v2_owned_runtime_schedule(self, record):
                self._fail(
                    record,
                    "llm.workbench.v2_provider_execution_unauthorized",
                    "The provider runtime record lacks its exact dispatch scope.",
                )
                self._mark_channel_ready_locked(channel_id)
                continue
            record.scheduled = True
            self._active_workers += 1
            self._running_by_channel[channel_id] = running + 1
            try:
                record.future = executor.submit(self._execute, record)
            except RuntimeError:
                _abandon_v2_owned_runtime_job(self, record)
                record.scheduled = False
                self._active_workers -= 1
                self._running_by_channel[channel_id] = running
                self._fail(
                    record,
                    "llm.workbench.runtime_not_started",
                    "The workbench executor is unavailable.",
                    retryable=True,
                )
            else:
                record.future.add_done_callback(
                    lambda _future, item=record: self._worker_finished(item)
                )
            self._mark_channel_ready_locked(channel_id)

    def _worker_finished(self, record: _JobRecord) -> None:
        with self._lock:
            if not record.scheduled:
                return
            record.scheduled = False
            self._active_workers = max(0, self._active_workers - 1)
            channel_id = record.channel.channel_id
            running = self._running_by_channel.get(channel_id, 0)
            if running <= 1:
                self._running_by_channel.pop(channel_id, None)
            else:
                self._running_by_channel[channel_id] = running - 1
            self._mark_channel_ready_locked(channel_id)
            self._schedule_locked()

    def _cleanup_locked(self) -> None:
        now = time.monotonic()
        if now < self._next_cleanup_at:
            return
        self._next_cleanup_at = now + min(
            30.0,
            max(1.0, self._runtime_config.completed_job_ttl_seconds / 4),
        )
        # A claimed V2 runtime retires each transport only after its durable
        # consumer explicitly acknowledges the terminal result.  TTL cleanup
        # would otherwise erase the transport before that lifecycle boundary.
        if not _v2_owned_runtime_is_unclaimed(self):
            return
        threshold = now - self._runtime_config.completed_job_ttl_seconds
        expired = [
            key
            for key, record in self._jobs.items()
            if record.state in TERMINAL_STATES and record.updated_at < threshold
        ]
        for key in expired:
            record = self._jobs.pop(key, None)
            if record is not None:
                _forget_v2_owned_runtime_job(self, record)

    def _active_count(self) -> int:
        with self._lock:
            return self._active_count_locked()

    def _active_count_locked(self) -> int:
        return sum(
            record.state not in TERMINAL_STATES for record in self._jobs.values()
        )

    def _waiting_count_locked(self) -> int:
        return sum(
            1
            for queue in self._pending_by_channel.values()
            for record in queue
            if record.state == "pending"
        )

    @staticmethod
    def _submitted_payload(record: _JobRecord) -> dict[str, Any]:
        return {
            "job_id": record.request.job_id,
            "step_id": record.request.step_id,
            "llm_task_id": record.task_id,
            "resolved_route": {
                "channel_id": record.channel.channel_id,
                "model_id": record.model.model_id,
                "definition_fingerprint": record.request.definition_fingerprint,
            },
        }

    @staticmethod
    def _poll_payload(record: _JobRecord) -> dict[str, Any]:
        payload = {
            "job_id": record.request.job_id,
            "step_id": record.request.step_id,
            "state": (
                "pending" if record.state in {"running", "cancelling"} else record.state
            ),
            "output": record.output,
            "error": record.error,
            "execution_transcript": record.execution_transcript,
        }
        if record.cancellation_result is not None:
            payload.update(
                {
                    "provider_interrupted": (
                        record.cancellation_result.provider_interrupted
                    ),
                    "resources_released": (
                        record.cancellation_result.resources_released
                    ),
                    "cancellation_diagnostic": (record.cancellation_result.diagnostic),
                }
            )
        if record.current_task_owned:
            payload["physical_finished"] = record.physical_finished.done()
            if record.furnace_snapshot is not None:
                payload["physically_started"] = record.furnace_started
            if record.furnace_unknown:
                payload["state"] = "unknown"
                payload["outcome_unknown"] = True
            elif not payload["physical_finished"] and record.state in TERMINAL_STATES:
                payload["state"] = "pending"
            if record.late_output is not None:
                payload["late_output"] = record.late_output
            if record.late_error is not None:
                payload["late_error"] = record.late_error
        return payload


del _v2_owned_runtime_execution_guard
del _release_v2_owned_runtime
