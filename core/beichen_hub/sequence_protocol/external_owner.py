"""Bounded external admissions for the installed Sequence owner."""

from __future__ import annotations

from base64 import b64encode
from collections.abc import Callable
from dataclasses import dataclass, field
from hashlib import sha256
import json
from pathlib import Path
from threading import Condition, Event, RLock, Thread
from time import monotonic
from uuid import uuid4

from jsonschema import Draft202012Validator

from ..contracts import ProtocolNodeType, ProtocolRuntimeStatus, sequence_canonical_hash
from ..data_chart_toolkit.service import ExternalChartExecution
from ..errors import HubRuntimeError
from .data_chart_design import data_chart_protocol_provider
from .dispatcher import ProtocolNodeDispatcher, ProtocolNodeDispatchResult, ProtocolNodeDispatchStatus
from .external_contract import (
    CHART_DESIGN_ID, MAX_SEQUENCE_IMAGE_BYTES, MAX_SEQUENCE_INPUT_BYTES, MAX_SEQUENCE_RESULT_BYTES,
    MEDIA_PLAN_ID, SequenceAck, SequenceChunk, SequenceDiscover, SequenceLookup, SequenceSubmit,
)
from .media_reading import media_reading_protocol_provider
from .node_arguments import resolve_node_arguments
from .protocol_pin import pin_protocol


_GRANT_SECONDS = 120.0
_EXECUTION_SECONDS = 120.0
_RECEIPT_SECONDS = 300.0
_MAX_GRANTS = 128
_MAX_RECEIPTS = 16
_MAX_IMAGES = 4
_MAX_TOTAL_EGRESS_BYTES = 32 * 1024 * 1024
_STATUS_UNAVAILABLE = {"state": "unavailable"}
_STATUS_UNKNOWN = {"state": "outcome_unknown"}
_CALLER_UNAVAILABLE = "external_sequence.caller_unavailable"


def _json(value) -> bytes:
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode()


def _release_protocols() -> dict:
    return {item.protocol_id: item for provider in (data_chart_protocol_provider(), media_reading_protocol_provider())
            for item in provider.load()}


def _matches_release(release, protocol, protocol_id):
    expected = release.get(protocol_id)
    if expected is None or pin_protocol(expected) != pin_protocol(protocol):
        return False
    if protocol_id == MEDIA_PLAN_ID:
        return len(protocol.nodes) == 1 and protocol.nodes[0].node_type is ProtocolNodeType.OUTPUT
    return tuple((node.node_id, node.node_type) for node in protocol.nodes) == (
        ("disclose", ProtocolNodeType.TOOL), ("output", ProtocolNodeType.OUTPUT),
    )


def read_fixed_release_pin(runtime, chart, availability, protocol_id, surface, *, release=None):
    """Owner-backed check only: no offer nonce, grant or provider execution."""
    try:
        if (availability is None or protocol_id not in {CHART_DESIGN_ID, MEDIA_PLAN_ID}
                or availability(protocol_id, surface) is not True):
            return None
    except Exception:
        return None  # An unavailable policy is never a read-only dependency grant.
    try:
        current = runtime.registry.get(protocol_id)
        if not _matches_release(_release_protocols() if release is None else release, current, protocol_id):
            return None
        if protocol_id == CHART_DESIGN_ID:
            chart.runtime.require_available()
        return pin_protocol(current)
    except (HubRuntimeError, OSError, ValueError):
        return None


def _chart_source_scope(request: SequenceSubmit) -> str:
    scope = request.scope.model_dump(mode="json", exclude={"workbench_worker"})
    return "external-sequence:" + sequence_canonical_hash(scope)


def _chart_output(value):
    if isinstance(value, dict):
        return {key: _chart_output(item) for key, item in value.items()
                if not key.startswith("_") and key not in {"png", "receipt", "local_path", "source_path"}}
    if isinstance(value, list):
        return [_chart_output(item) for item in value]
    return value


def _media_plan(output: dict) -> dict:
    purpose = output["selected_purpose"]
    return {
        "purpose": purpose,
        "reading_plan": output["purpose_instructions"][purpose],
        "boundary": "This is an installed reading plan, not media bytes, a transcript, or authority to use any other tool.",
    }


@dataclass(frozen=True, slots=True)
class _Grant:
    scope: object
    protocol_ids: frozenset[str]
    expires_at: float


@dataclass(slots=True)
class _Receipt:
    request: SequenceSubmit
    deadline: float
    cancel: Event = field(default_factory=Event)
    started: bool = False
    effect_entered: bool = False
    terminal_at: float | None = None
    result: dict = field(default_factory=lambda: {"state": "accepted"})
    attachments: dict[str, tuple[dict, bytes]] = field(default_factory=dict)
    acknowledged: tuple[str, ...] | None = None
    chart_source_held: bool = False

    def is_cancelled(self) -> bool:
        return self.cancel.is_set() or monotonic() >= self.deadline

    def matches(self, lookup: SequenceLookup) -> bool:
        return (lookup.scope, lookup.attempt_ref, lookup.controller_request_sha256) == (
            self.request.scope, self.request.attempt_ref, self.request.controller_request_sha256,
        )


class ExternalSequenceAdmission:
    """Single-use in-process authority for one accepted external invocation."""

    def __init__(self, owner: ExternalSequenceOwner, receipt: _Receipt) -> None:
        self._owner, self._receipt = owner, receipt
        self._consumed = False

    @property
    def request(self) -> SequenceSubmit:
        return self._receipt.request

    @property
    def current_execution_id(self) -> str:
        return "external-sequence:" + self.request.call_id

    @property
    def protocol_invocation_id(self) -> str:
        return "inv_" + self.request.call_id

    def is_cancelled(self) -> bool:
        return self._receipt.is_cancelled()

    def caller_binding(self) -> dict:
        return {
            "kind": "workbench_external_sequence",
            "scope_sha256": sequence_canonical_hash(self.request.scope.model_dump(mode="json")),
            "attempt_ref": self.request.attempt_ref,
            "controller_request_sha256": self.request.controller_request_sha256,
        }

    def consume(self, runtime, protocol) -> ProtocolNodeDispatcher:
        available = self._owner._available(self.request.protocol_id, "use")
        with self._owner._changed:
            if (runtime is not self._owner.runtime or self._owner._active is not self._receipt
                    or self._consumed or self.is_cancelled()
                    or not self._owner._matches_release(protocol, self.request.protocol_id)):
                raise ValueError("external Sequence admission expired or changed")
            if not available:
                raise HubRuntimeError(_CALLER_UNAVAILABLE, "The fixed external Sequence export is unavailable.")
            self._consumed = True
        return ProtocolNodeDispatcher({ProtocolNodeType.TOOL: self} if self.request.protocol_id == CHART_DESIGN_ID else {})

    def dispatch(self, dispatch) -> ProtocolNodeDispatchResult:
        if (not self._consumed or dispatch.owner_context is not self
                or dispatch.protocol_invocation_id != self.protocol_invocation_id or dispatch.node_attempt != 1
                or dispatch.pending_child_receipt is not None or dispatch.node.node_id != "disclose"
                or dispatch.protocol.protocol_id != CHART_DESIGN_ID
                or dispatch.node.interface_ref is None
                or dispatch.node.interface_ref.ref_id != "beichen.data_chart.design_stage"
                or self.is_cancelled()):
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED,
                "external_chart_scope_denied", "The external chart node does not match its live admission.")
        arguments = resolve_node_arguments(dispatch.node, dispatch.context)
        # Recheck after argument resolution and immediately before entering a
        # new chart operation. Revocation is not cancellation of an operation
        # that has already crossed this boundary.
        if not self._owner._available(self.request.protocol_id, "use"):
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED,
                _CALLER_UNAVAILABLE, "The fixed external chart export is unavailable.")
        if self.is_cancelled():
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED,
                "external_chart_scope_denied", "The external chart admission has expired or been cancelled.")
        try:
            self._receipt.effect_entered = True
            output = self._owner.chart.execute_external_design(arguments, ExternalChartExecution(
                scope_ref=_chart_source_scope(self.request),
                execution_ref=self.current_execution_id,
                cancelled=self.is_cancelled, publish_image=self._publish_image,
            ))
        except HubRuntimeError as error:
            if error.code == "data_chart.source_retired":
                self._receipt.effect_entered = False
                return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.BLOCKED,
                    error.code, "The old chart source has expired; use a fresh navigation after cleanup.")
            # No claim that a process failure or interrupted publication
            # rolled back its renderer-owned outputs.
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.UNCERTAIN,
                error.code, "The original chart operation needs outcome verification.")
        output = _chart_output(output)
        if len(_json(output)) > MAX_SEQUENCE_RESULT_BYTES:
            return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.UNCERTAIN,
                "external_chart_result_limit", "The chart owner result exceeded the external projection limit.")
        return ProtocolNodeDispatchResult(ProtocolNodeDispatchStatus.COMPLETED,
            "external_chart_effect_observed", "The fixed chart renderer returned its scoped result.",
            output=output, child_receipt={
                "receipt_type": "workbench_external_chart", "execution_ref": self.current_execution_id,
                "output_sha256": sequence_canonical_hash(output),
                "artifacts": list(self._receipt.attachments),
            })

    def _publish_image(self, png: Path, record: dict) -> None:
        # Only the already validated fixed renderer supplies the path.
        attachment = record["attachment"]
        size = attachment["size_bytes"]
        digest = attachment["metadata"]["sha256"]
        if type(size) is not int or not 0 < size <= MAX_SEQUENCE_IMAGE_BYTES:
            raise HubRuntimeError("external_sequence.image_limit", "The fixed chart PNG exceeds external delivery bounds.")
        with png.open("rb") as stream:
            data = stream.read(size + 1)
        if len(data) != size or not data.startswith(b"\x89PNG\r\n\x1a\n") or sha256(data).hexdigest() != digest:
            raise HubRuntimeError("external_sequence.image_changed", "The fixed chart PNG differs from its owner receipt.")
        artifact_ref = sequence_canonical_hash([self.request.call_id, record["chart_id"], digest])[:32]
        metadata = {"artifact_ref": artifact_ref, "media_type": "image/png", "sha256": digest,
                    "size_bytes": size, "name": record["chart_id"] + ".png"}
        with self._owner._changed:
            if (self._owner._active is not self._receipt or self.is_cancelled()
                    or len(self._receipt.attachments) >= _MAX_IMAGES
                    or sum(len(item[1]) for item in self._receipt.attachments.values()) + size > MAX_SEQUENCE_IMAGE_BYTES
                    or self._owner._egress_bytes() + size > _MAX_TOTAL_EGRESS_BYTES
                    or artifact_ref in self._receipt.attachments):
                raise HubRuntimeError("external_sequence.image_limit", "The external chart delivery capacity is unavailable.")
            self._receipt.attachments[artifact_ref] = (metadata, data)


class ExternalSequenceOwner:
    """One external worker and local expiry; no ordinary Run or connection lease."""

    def __init__(self, runtime, chart, *,
                 availability: Callable[[str, str], bool] | None = None) -> None:
        self.runtime, self.chart = runtime, chart
        self._availability = availability
        self._release = _release_protocols()
        self._changed = Condition(RLock())
        self._grants: dict[str, _Grant] = {}
        self._receipts: dict[str, _Receipt] = {}
        self._active: _Receipt | None = None
        self._reaper: Thread | None = None
        self._closed = False

    def _available(self, protocol_id: str, surface: str) -> bool:
        """Read the live gate without holding the owner condition lock."""
        if self._availability is None:
            return False
        try:
            if protocol_id not in (CHART_DESIGN_ID, MEDIA_PLAN_ID):
                return False
            return (self._availability(protocol_id, surface) is True
                    and self._matches_release(self.runtime.registry.get(protocol_id), protocol_id))
        except Exception:
            return False

    def _matches_release(self, protocol, protocol_id: str) -> bool:
        return _matches_release(self._release, protocol, protocol_id)

    def current_release_pin(self, protocol_id: str, surface: str):
        """Read the exact release export without minting discovery grants."""
        return read_fixed_release_pin(self.runtime, self.chart, self._availability, protocol_id, surface,
                                      release=self._release)

    def discover(self, request: SequenceDiscover) -> dict:
        exports = []
        for protocol_id in self._release:
            pin = self.current_release_pin(protocol_id, 'discovery')
            if pin is None:
                continue
            exports.append({
                "protocol_id": protocol_id, "pin": pin.model_dump(mode="json"),
                "input_schema": self._release[protocol_id].metadata["input_schema"],
                "effect": "owned_chart" if protocol_id == CHART_DESIGN_ID else "read_plan",
            })
        with self._changed:
            self._expire_locked()
            if self._closed or len(self._grants) >= _MAX_GRANTS or not exports:
                return dict(_STATUS_UNAVAILABLE)
            grant_id = uuid4().hex
            self._grants[grant_id] = _Grant(request.scope, frozenset(item["protocol_id"] for item in exports),
                                            monotonic() + _GRANT_SECONDS)
            self._ensure_reaper_locked()
            return {"state": "available", "grant_id": grant_id, "exports": exports}

    def submit(self, request: SequenceSubmit) -> dict:
        if len(_json(request.arguments)) > MAX_SEQUENCE_INPUT_BYTES:
            return {"state": "rejected", "code": "external_sequence.input_limit"}
        definition = self._release[request.protocol_id]
        if request.pin != pin_protocol(definition) or not Draft202012Validator(
            definition.metadata["input_schema"]
        ).is_valid(request.arguments):
            return {"state": "rejected", "code": "external_sequence.input_or_pin_invalid"}
        with self._changed:
            self._expire_locked()
            previous = self._receipts.get(request.call_id)
            if previous is not None:
                return self._offer_result_locked(previous) if previous.request == request else {"state": "rejected"}
        # Database availability checks must not run under the owner lock.
        # Repeat the receipt lookup afterward: a racing replay must still get
        # its original receipt, even when this live check denies new work.
        available = self._available(request.protocol_id, "use")
        with self._changed:
            self._expire_locked()
            previous = self._receipts.get(request.call_id)
            if previous is not None:
                return self._offer_result_locked(previous) if previous.request == request else {"state": "rejected"}
            grant = self._grants.get(request.grant_id)
            if (self._closed or grant is None or grant.scope != request.scope
                    or request.protocol_id not in grant.protocol_ids):
                return {"state": "rejected", "code": "external_sequence.grant_unavailable"}
            if not available:
                return dict(_STATUS_UNAVAILABLE)
            if self._active is not None or len(self._receipts) >= _MAX_RECEIPTS:
                return {"state": "busy"}
            receipt = _Receipt(request, monotonic() + _EXECUTION_SECONDS)
            if request.protocol_id == CHART_DESIGN_ID:
                try:
                    receipt.chart_source_held = self.chart.admit_external_source(
                        _chart_source_scope(request), "external-sequence:" + request.call_id,
                    )
                except (HubRuntimeError, OSError, ValueError):
                    return dict(_STATUS_UNAVAILABLE)
            self._active = self._receipts[request.call_id] = receipt
            worker = Thread(target=self._run, args=(receipt,), name="beichen-external-sequence", daemon=True)
            try:
                self._ensure_reaper_locked()
                worker.start()
            except RuntimeError:
                self._active = None
                self._receipts.pop(request.call_id, None)
                self._settle_chart_source_locked(receipt)
                return dict(_STATUS_UNAVAILABLE)
            return self._snapshot(receipt)

    def lookup(self, request: SequenceLookup, *, cancel=False) -> dict:
        with self._changed:
            self._expire_locked()
            receipt = self._matched(request)
            if receipt is None:
                return {"state": "absent"}
            if cancel and receipt.terminal_at is None:
                receipt.cancel.set()
            return self._snapshot(receipt) if cancel else self._offer_result_locked(receipt)

    def chunk(self, request: SequenceChunk) -> dict:
        with self._changed:
            self._expire_locked()
            receipt = self._matched(request)
            item = receipt.attachments.get(request.artifact_ref) if receipt is not None and receipt.terminal_at is not None else None
            end = request.offset + request.length
            if item is None or end > len(item[1]):
                return {"state": "absent"}
            data = item[1][request.offset:end]
        return {"state": "chunk", "data_base64": b64encode(data).decode("ascii")}

    def acknowledge(self, request: SequenceAck) -> dict:
        with self._changed:
            self._expire_locked()
            receipt = self._matched(request)
            expected = ((receipt.acknowledged or tuple(sorted(receipt.attachments)))
                        if receipt is not None else None)
            if (receipt is None or receipt.terminal_at is None or not expected
                    or tuple(request.artifacts) != expected):
                return {"state": "absent"}
            if not self._settle_chart_source_locked(receipt):
                return dict(_STATUS_UNAVAILABLE)
            receipt.acknowledged = expected
            receipt.attachments.clear()
            return {"state": "acknowledged"}

    def _matched(self, request):
        receipt = self._receipts.get(request.call_id)
        return receipt if receipt is not None and receipt.matches(request) else None

    def _snapshot(self, receipt: _Receipt) -> dict:
        state = receipt.result
        return {**state, "call_id": receipt.request.call_id, "attachments": [
            metadata.copy() for metadata, _ in receipt.attachments.values()
        ] if receipt.terminal_at is not None else []}

    def _settle_chart_source_locked(self, receipt: _Receipt) -> bool:
        if not receipt.chart_source_held:
            return True
        try:
            request = receipt.request
            self.chart.settle_external_source(_chart_source_scope(request), "external-sequence:" + request.call_id,
                                              used=receipt.effect_entered)
        except (HubRuntimeError, OSError, ValueError):
            return False
        receipt.chart_source_held = False
        return True

    def _offer_result_locked(self, receipt: _Receipt) -> dict:
        if (receipt.terminal_at is not None and receipt.result["state"] == "completed"
                and not receipt.attachments and receipt.acknowledged is None):
            # The existing no-image result has no separate ACK. Only offering
            # its authorized terminal result closes the unclaimed-result hold.
            self._settle_chart_source_locked(receipt)
        return self._snapshot(receipt)

    def _run(self, receipt: _Receipt) -> None:
        result = dict(_STATUS_UNKNOWN)
        try:
            available = self._available(receipt.request.protocol_id, "use")
            with self._changed:
                if receipt.is_cancelled() or self._closed:
                    result = {"state": "cancelled_before_start"}
                    return
                if not available:
                    result = {"state": "failed", "code": _CALLER_UNAVAILABLE}
                    return
                receipt.started = True
                receipt.result = {"state": "running"}
            admission = ExternalSequenceAdmission(self, receipt)
            observed = self.runtime.run_external(admission)
            if observed.status is ProtocolRuntimeStatus.COMPLETED and observed.invocation_id == admission.protocol_invocation_id:
                output = _media_plan(observed.output) if receipt.request.protocol_id == MEDIA_PLAN_ID else observed.output
                if isinstance(output, dict) and len(_json(output)) <= MAX_SEQUENCE_RESULT_BYTES:
                    result = {"state": "completed", "protocol_id": observed.protocol_id,
                              "version": observed.protocol_version, "output": output}
            elif (observed.status in {ProtocolRuntimeStatus.FAILED, ProtocolRuntimeStatus.BLOCKED}
                  and not receipt.effect_entered):
                result = {"state": "failed", "code": observed.reason_code}
        except HubRuntimeError as error:
            if error.code == _CALLER_UNAVAILABLE and not receipt.effect_entered:
                result = {"state": "failed", "code": _CALLER_UNAVAILABLE}
        except Exception:
            # The original Sequence journal still owns the invocation; a
            # lost outcome never grants a new execution.
            pass
        finally:
            with self._changed:
                if result["state"] != "completed":
                    receipt.attachments.clear()
                if not receipt.effect_entered:
                    self._settle_chart_source_locked(receipt)
                receipt.result = result
                receipt.terminal_at = monotonic()
                if self._active is receipt:
                    self._active = None
                self._changed.notify_all()

    def _egress_bytes(self) -> int:
        return sum(len(blob) for item in self._receipts.values() for _, blob in item.attachments.values())

    def _expire_locked(self) -> None:
        now = monotonic()
        self._grants = {key: grant for key, grant in self._grants.items() if grant.expires_at > now}
        for key, receipt in tuple(self._receipts.items()):
            if receipt.terminal_at is not None and now >= receipt.terminal_at + _RECEIPT_SECONDS:
                self._receipts.pop(key)
            elif receipt is self._active and now >= receipt.deadline:
                receipt.cancel.set()

    def _ensure_reaper_locked(self) -> None:
        if self._reaper is None:
            reaper = Thread(target=self._reap, name="beichen-external-sequence-expiry", daemon=True)
            reaper.start()
            self._reaper = reaper
        self._changed.notify_all()

    def _reap(self) -> None:
        with self._changed:
            while not self._closed:
                self._expire_locked()
                expirations = [item.expires_at for item in self._grants.values()]
                expirations.extend(item.terminal_at + _RECEIPT_SECONDS for item in self._receipts.values()
                                   if item.terminal_at is not None)
                if self._active is not None and not self._active.cancel.is_set():
                    expirations.append(self._active.deadline)
                if expirations:
                    self._changed.wait(timeout=max(0, min(expirations) - monotonic()))
                elif self._active is not None:
                    self._changed.wait()
                else:
                    break
            self._reaper = None

    def close(self) -> None:
        with self._changed:
            self._closed = True
            self._grants.clear()
            if self._active is not None:
                self._active.cancel.set()
            for receipt in self._receipts.values():
                receipt.attachments.clear()
            self._receipts.clear()
            self._changed.notify_all()
            # Controlled chart execution observes cancellation; ordinary
            # Beichen shutdown does not depend on an external worker draining.
            self._changed.wait_for(lambda: self._active is None, timeout=.5)
