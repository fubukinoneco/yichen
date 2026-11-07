from __future__ import annotations

import hashlib
import threading
import time
from dataclasses import dataclass
from typing import Any

from ..contracts import ProtocolNode, sequence_canonical_hash
from .dispatcher import (
    ProtocolNodeDispatchRequest,
    ProtocolNodeDispatchResult,
    ProtocolNodeDispatchStatus,
)
from .invocation_journal import ProtocolInvocationJournal
from .script_manifest import TrustedScriptManifest


SCRIPT_DEFAULT_TIMEOUT_SECONDS = 30.0
SCRIPT_MAX_TIMEOUT_SECONDS = 180.0
SCRIPT_WAIT_POLL_SECONDS = 0.05


@dataclass(frozen=True, slots=True)
class TrustedScriptOwnerPort:
    """Sequence-owned gateway for release-published SCRIPT operations.

    The gateway keeps SCRIPT nodes out of the global tool registry while giving
    each execution a parent binding, operation identity, durable child receipt,
    bounded wait, and late-result reconciliation record.
    """

    manifest: TrustedScriptManifest
    invocation_journal: ProtocolInvocationJournal
    require_parent_operation: bool = False

    def dispatch(
        self,
        request: ProtocolNodeDispatchRequest,
    ) -> ProtocolNodeDispatchResult:
        handler = self.manifest.resolve(request.protocol, request.node)
        if handler is None:
            return _result(
                ProtocolNodeDispatchStatus.BLOCKED,
                "script_handler_not_published",
                "The SCRIPT node is absent from the release-published manifest.",
            )
        invocation_id = request.protocol_invocation_id
        if invocation_id is None:
            return _result(
                ProtocolNodeDispatchStatus.BLOCKED,
                "script_protocol_invocation_binding_missing",
                "The SCRIPT node has no trusted protocol invocation binding.",
            )
        parent_operation_id = getattr(
            request.owner_context,
            "current_execution_id",
            None,
        )
        if self.require_parent_operation and parent_operation_id is None:
            return _result(
                ProtocolNodeDispatchStatus.BLOCKED,
                "script_parent_operation_binding_missing",
                "The SCRIPT node has no trusted parent operation binding.",
            )
        operation_id = _operation_id(
            invocation_id,
            request.node.node_id,
            request.node_attempt,
            handler.source_sha256,
        )
        receipt_base = {
            "receipt_type": "sequence_script_operation",
            "operation_id": operation_id,
            "parent_operation_id": (
                str(parent_operation_id)
                if parent_operation_id is not None
                else "unbound_internal_compatibility"
            ),
            "protocol_invocation_id": invocation_id,
            "protocol_id": request.protocol.protocol_id,
            "protocol_version": request.protocol.version,
            "protocol_node_id": request.node.node_id,
            "node_attempt": request.node_attempt,
            "module_name": handler.module_name,
            "source_sha256": handler.source_sha256,
            "profile": handler.profile,
            "effect_profile": getattr(
                handler,
                "effect_profile",
                "external_or_local_effect",
            ),
            "authority_class": getattr(
                handler,
                "authority_class",
                "protocol_parent_authority",
            ),
            "manifest_hash": _manifest_hash(self.manifest),
        }
        if request.cancellation_check is not None and request.cancellation_check():
            return _result(
                ProtocolNodeDispatchStatus.BLOCKED,
                "script_cancelled_before_start",
                "The SCRIPT node was cancelled before execution began.",
                receipt={**receipt_base, "status": "cancelled_before_start"},
            )
        try:
            _, run_fn = handler.load_verified()
        except Exception:
            return _result(
                ProtocolNodeDispatchStatus.FAILED,
                "script_handler_verification_failed",
                "The release-published SCRIPT handler failed verification.",
                receipt={**receipt_base, "status": "verification_failed"},
            )

        started_receipt = {**receipt_base, "status": "started"}
        try:
            self.invocation_journal.record_node(
                invocation_id,
                node_id=request.node.node_id,
                status="child_started",
                receipt=started_receipt,
            )
        except Exception:
            return _result(
                ProtocolNodeDispatchStatus.FAILED,
                "script_child_admission_not_recorded",
                "The SCRIPT child admission could not be recorded.",
                receipt={**receipt_base, "status": "not_started"},
            )

        result_box: dict[str, Any] = {}
        completed = threading.Event()
        run_kwargs = dict(request.context)
        run_kwargs["_runtime_protocol_invocation_id"] = invocation_id
        run_kwargs["_runtime_script_operation_id"] = operation_id

        def invoke() -> None:
            try:
                result_box["value"] = run_fn(**run_kwargs)
            except BaseException as exc:
                result_box["error"] = exc
            finally:
                completed.set()

        threading.Thread(
            target=invoke,
            name=f"beichen-sequence-script-{request.node.node_id}",
            daemon=True,
        ).start()
        timeout_seconds = _script_timeout_seconds(request.node)
        deadline = time.monotonic() + timeout_seconds
        abandon_reason: str | None = None
        while not completed.wait(SCRIPT_WAIT_POLL_SECONDS):
            if request.cancellation_check is not None and request.cancellation_check():
                abandon_reason = "cancel"
                break
            if time.monotonic() >= deadline:
                abandon_reason = "timeout"
                break
        if abandon_reason is not None:
            unknown_receipt = {
                **receipt_base,
                "status": "effect_unknown",
                "abandon_reason": abandon_reason,
            }
            self._schedule_late_reconciliation(
                request,
                completed=completed,
                result_box=result_box,
                receipt_base=receipt_base,
            )
            return _result(
                ProtocolNodeDispatchStatus.UNCERTAIN,
                f"script_effect_unknown_after_{abandon_reason}",
                "The SCRIPT worker may still be running; its effect is unknown.",
                receipt=unknown_receipt,
            )

        if "error" in result_box:
            failed_receipt = {
                **receipt_base,
                "status": "failed",
                "error_type": type(result_box["error"]).__name__,
            }
            return self._final_result(
                request,
                status=ProtocolNodeDispatchStatus.FAILED,
                reason_code="script_execution_failed",
                message="The SCRIPT owner operation failed.",
                receipt=failed_receipt,
            )
        output = result_box.get("value")
        if not isinstance(output, dict):
            output = {"result": output}
        try:
            result_hash = sequence_canonical_hash(output)
        except (TypeError, ValueError):
            return self._final_result(
                request,
                status=ProtocolNodeDispatchStatus.FAILED,
                reason_code="script_result_not_json",
                message="The SCRIPT owner operation returned a non-JSON result.",
                receipt={**receipt_base, "status": "invalid_result"},
            )
        completed_receipt = {
            **receipt_base,
            "status": "succeeded",
            "result_hash": result_hash,
        }
        # A returned {success:false} is a business result, not an executor
        # failure. Frozen protocols may route that value through CONDITION.
        return self._final_result(
            request,
            status=ProtocolNodeDispatchStatus.COMPLETED,
            reason_code="script_operation_completed",
            message="The SCRIPT owner operation completed.",
            receipt=completed_receipt,
            output=output,
        )

    def _final_result(
        self,
        request: ProtocolNodeDispatchRequest,
        *,
        status: ProtocolNodeDispatchStatus,
        reason_code: str,
        message: str,
        receipt: dict[str, Any],
        output: Any = None,
    ) -> ProtocolNodeDispatchResult:
        try:
            self.invocation_journal.record_node(
                request.protocol_invocation_id or "",
                node_id=request.node.node_id,
                status=f"child_{status.value}",
                receipt=receipt,
            )
        except Exception:
            return _result(
                ProtocolNodeDispatchStatus.UNCERTAIN,
                "script_child_result_not_recorded",
                "The SCRIPT result could not be durably recorded.",
                receipt={**receipt, "status": "effect_unknown"},
            )
        return _result(status, reason_code, message, receipt=receipt, output=output)

    def _schedule_late_reconciliation(
        self,
        request: ProtocolNodeDispatchRequest,
        *,
        completed: threading.Event,
        result_box: dict[str, Any],
        receipt_base: dict[str, Any],
    ) -> None:
        def reconcile() -> None:
            completed.wait()
            if "error" in result_box:
                receipt = {
                    **receipt_base,
                    "status": "late_failed",
                    "error_type": type(result_box["error"]).__name__,
                }
                status = "child_late_failed"
            else:
                value = result_box.get("value")
                try:
                    result_hash = sequence_canonical_hash(value)
                except (TypeError, ValueError):
                    result_hash = None
                receipt = {
                    **receipt_base,
                    "status": "late_completed",
                    "result_hash": result_hash,
                }
                status = "child_late_completed"
            try:
                self.invocation_journal.record_node(
                    request.protocol_invocation_id or "",
                    node_id=request.node.node_id,
                    status=status,
                    receipt=receipt,
                )
            except Exception:
                # The parent remains recovery-blocked/uncertain. Never rewrite
                # the unknown state as success when late reconciliation fails.
                return

        threading.Thread(
            target=reconcile,
            name=f"beichen-sequence-reconcile-{request.node.node_id}",
            daemon=True,
        ).start()


def _script_timeout_seconds(node: ProtocolNode) -> float:
    raw = node.metadata.get("timeout_seconds", SCRIPT_DEFAULT_TIMEOUT_SECONDS)
    if isinstance(raw, bool) or not isinstance(raw, (int, float)):
        return SCRIPT_DEFAULT_TIMEOUT_SECONDS
    return max(0.1, min(float(raw), SCRIPT_MAX_TIMEOUT_SECONDS))


def _operation_id(
    invocation_id: str,
    node_id: str,
    attempt: int,
    source_hash: str,
) -> str:
    digest = hashlib.sha256(
        f"{invocation_id}\0{node_id}\0{attempt}\0{source_hash}".encode("utf-8")
    ).hexdigest()
    return f"seqop_{digest[:32]}"


def _manifest_hash(manifest: TrustedScriptManifest) -> str:
    summary = manifest.summary()
    value = summary.get("manifest_hash")
    if isinstance(value, str) and len(value) == 64:
        return value
    return sequence_canonical_hash(summary)


def _result(
    status: ProtocolNodeDispatchStatus,
    reason_code: str,
    message: str,
    *,
    receipt: dict[str, Any] | None = None,
    output: Any = None,
) -> ProtocolNodeDispatchResult:
    return ProtocolNodeDispatchResult(
        status=status,
        reason_code=reason_code,
        message=message,
        output=output,
        child_receipt=receipt,
    )
