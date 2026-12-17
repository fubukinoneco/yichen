from __future__ import annotations

import threading
from copy import deepcopy
from dataclasses import dataclass
from datetime import datetime, timedelta
from collections.abc import Callable, Iterator, Mapping
from typing import Any, Protocol, runtime_checkable
from uuid import uuid4

from .contracts import (
    HubResponse,
    OutputDeliveryModality,
    ResponseDelivery,
    ResponseDeliveryResult,
    ResponseDeliveryStatus,
    ResponseId,
    canonical_json_hash,
    utc_now,
)
from .errors import (
    HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
    HUB_RESPONSE_DELIVERY_NOT_FOUND,
    HUB_RESPONSE_EMISSION_CONFLICT,
    HUB_RESPONSE_QUEUE_FULL,
    HubRuntimeError,
)
from .framework_pdi import PDI_ROUTE, PDI_ROUTE_V2, matches_route, recoverable_preparation, host_storage_prefix, storage_route
from .run_repository import InMemoryRunRepository, RunRepository


def _response_content_hash(response: HubResponse) -> str:
    return canonical_json_hash(
        {
            "run_id": response.run_id,
            "inbound_event_id": response.inbound_event_id,
            "kind": response.kind.value,
            "reply_target": response.reply_target.model_dump(mode="json"),
            "items": [item.model_dump(mode="json") for item in response.items],
            "metadata": response.metadata,
        }
    )


def _framework_checkpoint_preparation(response: HubResponse, previous: dict | None,
                                       next_ordinal: int, segment_count: int) -> dict:
    if (response.reply_target.adapter != "yichen_framework" or type(next_ordinal) is not int
            or type(segment_count) is not int or not 0 < next_ordinal < segment_count
            or previous is None or previous.get("framework_segment_count") != segment_count
            or type(previous.get("framework_batch_size")) is not int
            or not 1 <= previous["framework_batch_size"] <= 32
            or next_ordinal != min(previous.get("framework_next_ordinal", 0) + previous["framework_batch_size"], segment_count)):
        raise ValueError("framework.delivery_checkpoint_invalid")
    prepared = {"framework_next_ordinal": next_ordinal, "framework_segment_count": segment_count,
                "framework_batch_size": previous["framework_batch_size"]}
    if type(previous.get("framework_question_text_v1")) is bool:
        prepared["framework_question_text_v1"] = previous["framework_question_text_v1"]
    if previous.get("guest_publication_parts_v1") is True:
        prepared["guest_publication_parts_v1"] = True
    return prepared


class ResponseOutboxRepository(Protocol):
    def checkpoint_framework_publication(self, response_id: ResponseId, *, consumer_id: str,
                                         lease_id: str, next_ordinal: int,
                                         segment_count: int) -> ResponseDeliveryResult: ...
    def save_preparation(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        prepared_delivery: dict[str, Any],
    ) -> ResponseDeliveryResult: ...

    def enqueue(
        self,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> HubResponse: ...

    def claim(
        self,
        *,
        consumer_id: str,
        lease_seconds: float,
        limit: int = 1,
        adapter: str | None = None,
        instance_id: str | None = None,
        run_id: str | None = None,
        framework_route: str | None = None,
        framework_host_device_id: str | None = None,
        framework_host_source_ref: dict | None = None,
        framework_target_source_ref: dict | None = None,
    ) -> tuple[ResponseDelivery, ...]: ...

    def ack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        output_modality: OutputDeliveryModality | None = None,
    ) -> ResponseDeliveryResult: ...

    def nack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        retryable: bool,
        error_code: str | None = None,
        retry_delay_seconds: float = 0,
    ) -> ResponseDeliveryResult: ...

    def mark_publication_started(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> ResponseDeliveryResult: ...

    def mark_publication_uncertain(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        error_code: str,
    ) -> ResponseDeliveryResult: ...

    def inspect(
        self,
        response_id: ResponseId,
    ) -> ResponseDeliveryResult: ...

    def inspect_run(self, run_id: str) -> tuple[ResponseDeliveryResult, ...]: ...

    def close_native_run(
        self, run_id: str, *, reason_code: str
    ) -> tuple[ResponseDeliveryResult, ...]: ...

    def list_delivered(self, *, limit: int = 1_000) -> tuple[ResponseDeliveryResult, ...]: ...

    def list_terminal(
        self,
        *,
        limit: int = 1_000,
        before_terminal_at: datetime | None = None,
        before_response_id: str | None = None,
    ) -> tuple[ResponseDeliveryResult, ...]: ...

    def health(self) -> Mapping[str, Any]: ...


@runtime_checkable
class _AdmissionBoundedResponseOutbox(Protocol):
    def claim_with_admission_timeout(
        self, *, admission_timeout_seconds: float, **scope: Any,
    ) -> tuple[ResponseDelivery, ...]: ...


@runtime_checkable
class _AtomicRunResponseOutbox(Protocol):
    def enqueue_for_run(
        self,
        run_repository: RunRepository,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> tuple[HubResponse, bool] | None: ...


@dataclass(slots=True)
class _MemoryDelivery:
    response: HubResponse
    emission_key: str
    content_hash: str
    status: ResponseDeliveryStatus = ResponseDeliveryStatus.PENDING
    attempt_count: int = 0
    consumer_id: str | None = None
    lease_id: str | None = None
    lease_expires_at: datetime | None = None
    next_attempt_at: datetime | None = None
    last_error_code: str | None = None
    publication_started_at: datetime | None = None
    sent_at: datetime | None = None
    terminal_at: datetime | None = None
    output_modality: OutputDeliveryModality | None = None
    prepared_delivery: dict[str, Any] | None = None
    scheduling_key: str | None = None


class InMemoryResponseOutboxRepository:
    def __init__(
        self, *, max_pending: int = 0,
        scheduling_key_for_run: Callable[[str], str | None] | None = None,
    ) -> None:
        self._max_pending = max_pending
        self._scheduling_key_for_run = scheduling_key_for_run
        self._lock = threading.RLock()
        self._records: dict[ResponseId, _MemoryDelivery] = {}
        self._by_emission: dict[tuple[str, str], ResponseId] = {}

    def enqueue(
        self,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> HubResponse:
        content_hash = _response_content_hash(response)
        with self._lock:
            existing_id = self._by_emission.get((response.run_id, emission_key))
            if existing_id is not None:
                existing = self._records[existing_id]
                if existing.content_hash != content_hash:
                    raise HubRuntimeError(
                        HUB_RESPONSE_EMISSION_CONFLICT,
                        "The response emission key already has different content.",
                    )
                return existing.response
            active = sum(
                item.status
                in {
                    ResponseDeliveryStatus.PENDING,
                    ResponseDeliveryStatus.LEASED,
                }
                for item in self._records.values()
            )
            if self._max_pending and active >= self._max_pending:
                raise HubRuntimeError(
                    HUB_RESPONSE_QUEUE_FULL,
                    "Beichen Hub response capacity is full.",
                    retryable=True,
                )
            self._records[response.response_id] = _MemoryDelivery(
                response=response,
                emission_key=emission_key,
                content_hash=content_hash,
                next_attempt_at=utc_now(),
                scheduling_key=(
                    self._scheduling_key_for_run(response.run_id)
                    if self._scheduling_key_for_run is not None else None
                ),
            )
            self._by_emission[(response.run_id, emission_key)] = response.response_id
            return response

    def _enqueue_for_run(
        self,
        run_repository: InMemoryRunRepository,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> tuple[HubResponse, bool] | None:
        # Take the outbox lock first, as in enqueue's scheduling-key lookup.
        with self._lock:
            def enqueue(sequenced: HubResponse) -> tuple[HubResponse, bool]:
                inserted = (sequenced.run_id, emission_key) not in self._by_emission
                return self.enqueue(sequenced, emission_key=emission_key), inserted

            return run_repository.enqueue_response_with_sequence(response, enqueue)

    def claim(
        self,
        *,
        consumer_id: str,
        lease_seconds: float,
        limit: int = 1,
        adapter: str | None = None,
        instance_id: str | None = None,
        run_id: str | None = None,
        framework_route: str | None = None,
        framework_host_device_id: str | None = None,
        framework_host_source_ref: dict | None = None,
        framework_target_source_ref: dict | None = None,
    ) -> tuple[ResponseDelivery, ...]:
        if framework_route is not None and (framework_route not in {"legacy", PDI_ROUTE,PDI_ROUTE_V2}
                or adapter != "yichen_framework" or instance_id is None):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        prefix=None
        if framework_route==PDI_ROUTE_V2:
            prefix=host_storage_prefix(framework_host_source_ref,framework_target_source_ref)
            if instance_id!=framework_host_source_ref["source_workspace_id"]:
                raise ValueError("framework.pdi_delivery_scope_invalid")
        elif framework_host_source_ref is not None or framework_target_source_ref is not None:
            raise ValueError("framework.pdi_delivery_scope_invalid")
        if framework_route == PDI_ROUTE and (not isinstance(framework_host_device_id, str)
                or len(framework_host_device_id) != 32
                or any(char not in "0123456789abcdef" for char in framework_host_device_id)):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        now = utc_now()
        with self._lock:
            for item in self._records.values():
                if (
                    item.status == ResponseDeliveryStatus.LEASED
                    and item.lease_expires_at is not None
                    and item.lease_expires_at <= now
                ):
                    if item.publication_started_at is None:
                        item.status = ResponseDeliveryStatus.PENDING
                        item.terminal_at = None
                    else:
                        item.status = ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
                        item.last_error_code = (
                            "response_lease_expired_after_publication_started"
                        )
                        item.terminal_at = now
                    item.consumer_id = None
                    item.lease_id = None
                    item.lease_expires_at = None
            selected: list[ResponseDelivery] = []
            records = list(self._records.values())
            for position, item in enumerate(records):
                if len(selected) >= limit:
                    break
                response = item.response
                recoverable = (framework_route in {PDI_ROUTE,PDI_ROUTE_V2}
                    and item.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
                    and recoverable_preparation(response, item.prepared_delivery))
                if item.status != ResponseDeliveryStatus.PENDING and not recoverable:
                    continue
                if item.next_attempt_at is not None and item.next_attempt_at > now:
                    continue
                if adapter is not None and response.reply_target.adapter != adapter:
                    continue
                if (
                    instance_id is not None and framework_route!=PDI_ROUTE_V2
                    and response.reply_target.instance_id != instance_id
                ):
                    continue
                if run_id is not None and response.run_id != run_id:
                    continue
                if not matches_route(response, framework_route, framework_host_device_id):
                    continue
                if prefix is not None:
                    indexed=storage_route(response)[1]
                    if not (prefix<=indexed<prefix[:-1]+";"):
                        continue
                if item.scheduling_key is not None and any(
                    earlier.scheduling_key == item.scheduling_key
                    and earlier.response.run_id != response.run_id
                    and earlier.status in {
                        ResponseDeliveryStatus.PENDING, ResponseDeliveryStatus.LEASED,
                    }
                    for earlier in records[:position]
                ):
                    continue
                if any(
                    earlier.response.run_id == response.run_id
                    and earlier.response.sequence < response.sequence
                    and earlier.status
                    in {
                        ResponseDeliveryStatus.PENDING,
                        ResponseDeliveryStatus.LEASED,
                    }
                    for earlier in self._records.values()
                ):
                    continue
                lease_id = f"lease_{uuid4().hex}"
                expires = now + timedelta(seconds=lease_seconds)
                item.status = ResponseDeliveryStatus.LEASED
                item.terminal_at = None
                item.attempt_count += 1
                item.consumer_id = consumer_id
                item.lease_id = lease_id
                item.lease_expires_at = expires
                selected.append(
                    ResponseDelivery(
                        response=response,
                        emission_key=item.emission_key,
                        status=ResponseDeliveryStatus.LEASED,
                        attempt_count=item.attempt_count,
                        consumer_id=consumer_id,
                        lease_id=lease_id,
                        lease_expires_at=expires,
                        prepared_delivery=deepcopy(item.prepared_delivery),
                    )
                )
            return tuple(selected)

    def save_preparation(
        self, response_id: ResponseId, *, consumer_id: str, lease_id: str,
        prepared_delivery: dict[str, Any],
    ) -> ResponseDeliveryResult:
        with self._lock:
            item = self._require_leased(
                response_id, consumer_id=consumer_id, lease_id=lease_id,
            )
            if item.lease_expires_at is None or item.lease_expires_at <= utc_now():
                raise HubRuntimeError(
                    HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
                    "The response preparation lease has expired.",
                )
            if item.prepared_delivery is not None and item.prepared_delivery != prepared_delivery:
                raise HubRuntimeError(
                    HUB_RESPONSE_EMISSION_CONFLICT,
                    "The response already has a different delivery preparation.",
                )
            item.prepared_delivery = deepcopy(prepared_delivery)
            return self._result(item)

    def ack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        output_modality: OutputDeliveryModality | None = None,
    ) -> ResponseDeliveryResult:
        return self._finish(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            retryable=None,
            error_code=None,
            retry_delay_seconds=0,
            output_modality=output_modality,
        )

    def nack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        retryable: bool,
        error_code: str | None = None,
        retry_delay_seconds: float = 0,
    ) -> ResponseDeliveryResult:
        return self._finish(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            retryable=retryable,
            error_code=error_code,
            retry_delay_seconds=retry_delay_seconds,
        )

    def mark_publication_started(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> ResponseDeliveryResult:
        with self._lock:
            item = self._require_leased(
                response_id,
                consumer_id=consumer_id,
                lease_id=lease_id,
            )
            if item.publication_started_at is None:
                item.publication_started_at = utc_now()
            return self._result(item)

    def checkpoint_framework_publication(self, response_id: ResponseId, *, consumer_id: str,
                                         lease_id: str, next_ordinal: int,
                                         segment_count: int) -> ResponseDeliveryResult:
        with self._lock:
            item = self._require_leased(response_id, consumer_id=consumer_id, lease_id=lease_id)
            item.prepared_delivery = _framework_checkpoint_preparation(item.response, item.prepared_delivery,
                                                                        next_ordinal, segment_count)
            item.status = ResponseDeliveryStatus.PENDING
            item.consumer_id = item.lease_id = item.lease_expires_at = None
            item.publication_started_at = None
            item.next_attempt_at = utc_now()
            return self._result(item)

    def mark_publication_uncertain(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        error_code: str,
    ) -> ResponseDeliveryResult:
        with self._lock:
            item = self._records.get(response_id)
            if item is None:
                raise HubRuntimeError(
                    HUB_RESPONSE_DELIVERY_NOT_FOUND,
                    "The response delivery was not found.",
                )
            if item.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN:
                return self._result(item)
            item = self._require_leased(
                response_id,
                consumer_id=consumer_id,
                lease_id=lease_id,
            )
            now = utc_now()
            item.status = ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
            item.consumer_id = None
            item.lease_id = None
            item.lease_expires_at = None
            item.next_attempt_at = now
            item.last_error_code = error_code
            item.terminal_at = now
            return self._result(item)

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            counts = {
                status.value: sum(
                    item.status == status for item in self._records.values()
                )
                for status in ResponseDeliveryStatus
            }
        return {"status": "healthy", **counts}

    def inspect(
        self,
        response_id: ResponseId,
    ) -> ResponseDeliveryResult:
        with self._lock:
            item = self._records.get(response_id)
            if item is None:
                raise HubRuntimeError(
                    HUB_RESPONSE_DELIVERY_NOT_FOUND,
                    "The response delivery was not found.",
                )
            return ResponseDeliveryResult(
                response_id=response_id,
                status=item.status,
                response=item.response,
                error_code=item.last_error_code,
                sent_at=item.sent_at,
                terminal_at=item.terminal_at,
                output_modality=item.output_modality,
                prepared_delivery=deepcopy(item.prepared_delivery),
            )

    def inspect_run(self, run_id: str) -> tuple[ResponseDeliveryResult, ...]:
        with self._lock:
            records = sorted(
                (
                    item
                    for item in self._records.values()
                    if item.response.run_id == run_id
                ),
                key=lambda item: item.response.sequence,
            )
            return tuple(
                ResponseDeliveryResult(
                    response_id=item.response.response_id,
                    status=item.status,
                    response=item.response,
                    error_code=item.last_error_code,
                    sent_at=item.sent_at,
                    terminal_at=item.terminal_at,
                    output_modality=item.output_modality,
                    prepared_delivery=deepcopy(item.prepared_delivery),
                )
                for item in records
            )

    def close_native_run(
        self, run_id: str, *, reason_code: str
    ) -> tuple[ResponseDeliveryResult, ...]:
        now = utc_now()
        with self._lock:
            closed: list[ResponseDeliveryResult] = []
            for item in self._records.values():
                target = item.response.reply_target
                if (
                    item.response.run_id != run_id
                    or target.adapter != "native_frontend"
                    or target.instance_id != "native-default"
                    or item.status not in {
                        ResponseDeliveryStatus.PENDING,
                        ResponseDeliveryStatus.LEASED,
                    }
                ):
                    continue
                item.status = (
                    ResponseDeliveryStatus.DEAD_LETTER
                    if item.publication_started_at is None
                    else ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
                )
                item.last_error_code = reason_code
                item.consumer_id = None
                item.lease_id = None
                item.lease_expires_at = None
                item.terminal_at = now
                closed.append(self.inspect(item.response.response_id))
            return tuple(closed)

    def list_delivered(
        self,
        *,
        limit: int = 1_000,
    ) -> tuple[ResponseDeliveryResult, ...]:
        if limit < 1:
            raise ValueError("delivered response limit must be positive")
        with self._lock:
            records = sorted(
                (
                    item
                    for item in self._records.values()
                    if item.status == ResponseDeliveryStatus.DELIVERED
                ),
                key=lambda item: item.terminal_at or item.response.created_at,
                reverse=True,
            )[:limit]
            return tuple(
                ResponseDeliveryResult(
                    response_id=item.response.response_id,
                    status=item.status,
                    response=item.response,
                    error_code=item.last_error_code,
                    sent_at=item.sent_at,
                    terminal_at=item.terminal_at,
                    output_modality=item.output_modality,
                    prepared_delivery=deepcopy(item.prepared_delivery),
                )
                for item in records
            )

    def list_terminal(
        self,
        *,
        limit: int = 1_000,
        before_terminal_at: datetime | None = None,
        before_response_id: str | None = None,
    ) -> tuple[ResponseDeliveryResult, ...]:
        if limit < 1:
            raise ValueError("terminal response limit must be positive")
        if (before_terminal_at is None) != (before_response_id is None):
            raise ValueError("terminal response cursor must be complete")
        with self._lock:
            records = sorted(
                (
                    item
                    for item in self._records.values()
                    if item.status
                    in {
                        ResponseDeliveryStatus.DELIVERED,
                        ResponseDeliveryStatus.DEAD_LETTER,
                        ResponseDeliveryStatus.PUBLICATION_UNCERTAIN,
                    }
                ),
                key=lambda item: (
                    item.terminal_at or item.response.created_at,
                    str(item.response.response_id),
                ),
                reverse=True,
            )
            if before_terminal_at is not None and before_response_id is not None:
                cursor = (before_terminal_at, before_response_id)
                records = [
                    item
                    for item in records
                    if (
                        item.terminal_at or item.response.created_at,
                        str(item.response.response_id),
                    )
                    < cursor
                ]
            records = records[:limit]
            return tuple(
                ResponseDeliveryResult(
                    response_id=item.response.response_id,
                    status=item.status,
                    response=item.response,
                    error_code=item.last_error_code,
                    sent_at=item.sent_at,
                    terminal_at=item.terminal_at,
                    output_modality=item.output_modality,
                    prepared_delivery=deepcopy(item.prepared_delivery),
                )
                for item in records
            )

    def _finish(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        retryable: bool | None,
        error_code: str | None,
        retry_delay_seconds: float,
        output_modality: OutputDeliveryModality | None = None,
    ) -> ResponseDeliveryResult:
        with self._lock:
            item = self._records.get(response_id)
            if item is None:
                raise HubRuntimeError(
                    HUB_RESPONSE_DELIVERY_NOT_FOUND,
                    "The response delivery was not found.",
                )
            if (
                item.status != ResponseDeliveryStatus.LEASED
                or item.consumer_id != consumer_id
                or item.lease_id != lease_id
            ):
                raise HubRuntimeError(
                    HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
                    "The response delivery lease does not match.",
                )
            now = utc_now()
            if retryable is None:
                item.status = ResponseDeliveryStatus.DELIVERED
                item.sent_at = now
                item.terminal_at = now
                item.output_modality = output_modality
            elif retryable:
                if item.publication_started_at is None:
                    item.status = ResponseDeliveryStatus.PENDING
                    item.next_attempt_at = now + timedelta(seconds=retry_delay_seconds)
                    item.terminal_at = None
                else:
                    item.status = ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
                    item.next_attempt_at = now
                    item.terminal_at = now
                    error_code = (
                        error_code
                        or "response_retry_disallowed_after_publication_started"
                    )
            else:
                item.status = ResponseDeliveryStatus.DEAD_LETTER
                item.terminal_at = now
            item.consumer_id = None
            item.lease_id = None
            item.lease_expires_at = None
            item.last_error_code = error_code
            return ResponseDeliveryResult(
                response_id=response_id,
                status=item.status,
                response=item.response,
                error_code=error_code,
                sent_at=item.sent_at,
                terminal_at=item.terminal_at,
                output_modality=item.output_modality,
                prepared_delivery=deepcopy(item.prepared_delivery),
            )

    def _require_leased(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> _MemoryDelivery:
        item = self._records.get(response_id)
        if item is None:
            raise HubRuntimeError(
                HUB_RESPONSE_DELIVERY_NOT_FOUND,
                "The response delivery was not found.",
            )
        if (
            item.status != ResponseDeliveryStatus.LEASED
            or item.consumer_id != consumer_id
            or item.lease_id != lease_id
        ):
            raise HubRuntimeError(
                HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
                "The response delivery lease does not match.",
            )
        return item

    @staticmethod
    def _result(item: _MemoryDelivery) -> ResponseDeliveryResult:
        return ResponseDeliveryResult(
            response_id=item.response.response_id,
            status=item.status,
            response=item.response,
            error_code=item.last_error_code,
            sent_at=item.sent_at,
            terminal_at=item.terminal_at,
            output_modality=item.output_modality,
            prepared_delivery=deepcopy(item.prepared_delivery),
        )


class ResponseDeliveryService:
    component_name = "response_delivery"

    def __init__(
        self,
        repository: ResponseOutboxRepository,
        *,
        default_lease_seconds: float = 30.0,
    ) -> None:
        self._repository = repository
        self._default_lease_seconds = default_lease_seconds
        self._result_observer = None
        self._projection_error_count = 0
        self._last_projection_error: str | None = None

    def bind_delivered_observer(self, observer) -> None:
        self._result_observer = observer

    def save_preparation(
        self, response_id: ResponseId, *, consumer_id: str, lease_id: str,
        prepared_delivery: dict[str, Any],
    ) -> ResponseDeliveryResult:
        return self._repository.save_preparation(
            response_id, consumer_id=consumer_id, lease_id=lease_id,
            prepared_delivery=prepared_delivery,
        )

    def checkpoint_framework_publication(self, response_id: ResponseId, *, consumer_id: str,
                                         lease_id: str, next_ordinal: int,
                                         segment_count: int) -> ResponseDeliveryResult:
        return self._repository.checkpoint_framework_publication(response_id,
            consumer_id=consumer_id, lease_id=lease_id, next_ordinal=next_ordinal,
            segment_count=segment_count)

    def bind_result_observer(self, observer) -> None:
        self._result_observer = observer

    def start(self) -> None:
        return None

    def stop(self) -> None:
        return None

    def publish(
        self,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> HubResponse:
        return self._repository.enqueue(
            response,
            emission_key=emission_key,
        )

    def publish_for_run(
        self,
        run_repository: RunRepository,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> tuple[HubResponse, bool] | None:
        """Return the queued response and whether it was newly inserted, or None if closed."""
        if isinstance(self._repository, _AtomicRunResponseOutbox):
            return self._repository.enqueue_for_run(
                run_repository, response, emission_key=emission_key,
            )
        if isinstance(self._repository, InMemoryResponseOutboxRepository) and isinstance(
            run_repository, InMemoryRunRepository
        ):
            return self._repository._enqueue_for_run(
                run_repository, response, emission_key=emission_key,
            )

        # Legacy embedders do not expose a shared transaction. Keep their port working.
        try:
            existing = self.inspect(response.response_id).response
        except HubRuntimeError as exc:
            if exc.code != HUB_RESPONSE_DELIVERY_NOT_FOUND:
                raise
        else:
            if existing is None or _response_content_hash(existing) != _response_content_hash(response):
                raise HubRuntimeError(
                    HUB_RESPONSE_EMISSION_CONFLICT,
                    "The response emission key already has different content.",
                )
            return existing, False
        sequence = run_repository.allocate_response_sequence(response.run_id)
        sequenced = HubResponse.model_validate({**response.model_dump(), "sequence": sequence})
        return self.publish(sequenced, emission_key=emission_key), True

    def claim(
        self,
        *,
        adapter: str,
        instance_id: str,
        consumer_id: str,
        limit: int = 1,
        lease_seconds: float | None = None,
        run_id: str | None = None,
        framework_route: str | None = None,
        framework_host_device_id: str | None = None,
        framework_host_source_ref: dict | None = None,
        framework_target_source_ref: dict | None = None,
        admission_timeout_seconds: float | None = None,
    ) -> tuple[ResponseDelivery, ...]:
        claim_args: dict[str, Any] = dict(
            adapter=adapter,
            instance_id=instance_id,
            consumer_id=consumer_id,
            limit=limit,
            run_id=run_id,
            **({"framework_route": framework_route} if framework_route is not None else {}),
            **({"framework_host_device_id": framework_host_device_id} if framework_host_device_id is not None else {}),
            **({"framework_host_source_ref":framework_host_source_ref} if framework_host_source_ref is not None else {}),
            **({"framework_target_source_ref":framework_target_source_ref} if framework_target_source_ref is not None else {}),
            lease_seconds=(
                self._default_lease_seconds if lease_seconds is None else lease_seconds
            ),
        )
        if admission_timeout_seconds is not None and isinstance(
            self._repository, _AdmissionBoundedResponseOutbox
        ):
            return self._repository.claim_with_admission_timeout(
                admission_timeout_seconds=admission_timeout_seconds, **claim_args,
            )
        return self._repository.claim(**claim_args)

    def claim_any(
        self,
        *,
        consumer_id: str,
        lease_seconds: float | None = None,
    ) -> ResponseDelivery | None:
        values = self._repository.claim(
            consumer_id=consumer_id,
            limit=1,
            lease_seconds=(
                self._default_lease_seconds if lease_seconds is None else lease_seconds
            ),
        )
        return values[0] if values else None

    def ack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        output_modality: OutputDeliveryModality | None = None,
    ) -> ResponseDeliveryResult:
        result = self._repository.ack(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            output_modality=output_modality,
        )
        self._observe_result(result)
        return result

    def nack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        retryable: bool,
        error_code: str | None = None,
        retry_delay_seconds: float = 0,
    ) -> ResponseDeliveryResult:
        result = self._repository.nack(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            retryable=retryable,
            error_code=error_code,
            retry_delay_seconds=retry_delay_seconds,
        )
        if result.status in {
            ResponseDeliveryStatus.DEAD_LETTER,
            ResponseDeliveryStatus.PUBLICATION_UNCERTAIN,
        }:
            self._observe_result(result)
        return result

    def mark_publication_started(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> ResponseDeliveryResult:
        return self._repository.mark_publication_started(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
        )

    def mark_publication_uncertain(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        error_code: str,
    ) -> ResponseDeliveryResult:
        result = self._repository.mark_publication_uncertain(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            error_code=error_code,
        )
        self._observe_result(result)
        return result

    def inspect(
        self,
        response_id: ResponseId,
    ) -> ResponseDeliveryResult:
        return self._repository.inspect(response_id)

    def inspect_run(self, run_id: str) -> tuple[ResponseDeliveryResult, ...]:
        return self._repository.inspect_run(run_id)

    def close_native_run(
        self, run_id: str, *, reason_code: str, project: bool = True
    ) -> tuple[ResponseDeliveryResult, ...]:
        results = self._repository.close_native_run(run_id, reason_code=reason_code)
        if project:
            self.project_native_closure(results)
        return results

    def project_native_closure(self, results: tuple[ResponseDeliveryResult, ...]) -> None:
        for result in results:
            self._observe_result(result)

    def list_delivered(
        self,
        *,
        limit: int = 1_000,
    ) -> tuple[ResponseDeliveryResult, ...]:
        return self._repository.list_delivered(limit=limit)

    def list_terminal(
        self,
        *,
        limit: int = 1_000,
        before_terminal_at: datetime | None = None,
        before_response_id: str | None = None,
    ) -> tuple[ResponseDeliveryResult, ...]:
        return self._repository.list_terminal(
            limit=limit,
            before_terminal_at=before_terminal_at,
            before_response_id=before_response_id,
        )

    def iter_terminal(
        self,
        *,
        batch_size: int = 1_000,
    ) -> Iterator[ResponseDeliveryResult]:
        if batch_size < 1:
            raise ValueError("terminal response batch size must be positive")
        before_terminal_at: datetime | None = None
        before_response_id: str | None = None
        while True:
            page = self._repository.list_terminal(
                limit=batch_size,
                before_terminal_at=before_terminal_at,
                before_response_id=before_response_id,
            )
            if not page:
                return
            yield from page
            if len(page) < batch_size:
                return
            last = page[-1]
            if last.terminal_at is None:
                raise RuntimeError("terminal response is missing its terminal boundary")
            before_terminal_at = last.terminal_at
            before_response_id = str(last.response_id)

    def health(self) -> Mapping[str, Any]:
        return {
            **self._repository.health(),
            "projection_error_count": self._projection_error_count,
            "last_projection_error": self._last_projection_error,
        }

    def _observe_result(self, result: ResponseDeliveryResult) -> None:
        if self._result_observer is None:
            return
        try:
            self._result_observer(result)
            self._last_projection_error = None
        except Exception as exc:
            self._projection_error_count += 1
            self._last_projection_error = type(exc).__name__
