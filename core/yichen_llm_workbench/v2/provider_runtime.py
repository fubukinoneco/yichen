from __future__ import annotations

from .accepted_domain_payload import accepted_domain_payload, remember_domain_payload
from .generated_digests import create_with_digests, set_or_check_digest

import hashlib
import hmac
import json
import logging
import re
import threading
import time
import weakref
from collections.abc import Callable, Mapping, Sequence
from contextlib import contextmanager
from dataclasses import dataclass, field
from enum import StrEnum
from functools import wraps
from pathlib import Path
from types import MappingProxyType
from typing import Annotated, Any, Literal, Protocol, Self

from pydantic import Field, SecretStr, ValidationError, ValidationInfo, WrapValidator, model_serializer, model_validator
from jsonschema import (
    Draft202012Validator,
    ValidationError as JsonSchemaValidationError,
)

from ..contracts import JobRequest, Operation, RouteRequest
from ..runtime import (
    TERMINAL_STATES,
    WorkbenchRuntime,
    _invoke_v2_owned_runtime,
    _v2_owned_runtime_is_unclaimed,
    _v2_owned_runtime_owner_is_exact,
)
from .contracts import (
    ArtifactRef,
    JsonValue,
    ProposalFailureClass,
    StepOutcome,
    TaskLifecycleState,
    TaskFileBinding,
    TerminalDisposition,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
    _freeze_json_containers,
    _is_runtime_accepted_contract,
    _thaw_json_containers,
)
from .consultation import unresolved_consultation_facts
from .artifacts import (
    ArtifactEncoding,
    ArtifactIngress,
    ArtifactIngressService,
    ArtifactSourceKind,
    ArtifactTerminalState,
    OutputProjectorRegistry,
    ProjectedArtifactBundle,
    prepare_artifact_payload,
)
from .credential_store import CredentialProjection
from .compaction import ContextCompactionProviderError, ContextCompactionResult
from .effect_queue import DurableEffectClaimQueue, DurableEffectQueueItem
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from .leases import MAIN_SESSION_HEARTBEAT_CADENCE_MS, _main_session_checkpoint
from .lifecycle import (
    EffectStartReceipt,
    LifecycleView,
    ProviderEffectStartRequest,
    _CrossProcessFileLock,
)
from .main_agent import (
    CanonicalProviderResultProof,
    FrozenProviderPrompt,
    ModelSafeProviderPrompt,
    ProviderProposalDecodedEventData,
    TerminalProposal,
    provider_step_allowed_proposal_kinds,
)
from .managed_provider_wire import (
    ManagedProviderWireError,
    ManagedProviderWirePayload,
    _ConsultationWirePayload,
    _ProgressWirePayload,
    _TerminalWirePayload,
    _accept_canonical_payload,
    _accepted_payload_json,
    _build_wire_from_accepted_prompt,
    accept_managed_provider_generation_text,
)
from .provider_media import (
    ManagedProviderInputMaterializer,
    ProviderInputMaterializationError,
)
from .measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
    UsageMeasurementBinding,
    UsageMeasurementBindingVerification,
)
from .model_options import PrivateRouteBinding
from .planning import (
    B05ConflictError,
    B05CorruptionError,
    B05DomainReader,
    B05EventCodec,
    B05ProposalError,
    ProgressCommittedEventData,
    ProgressProposal,
    latest_plan_revision,
    require_autonomous_loop_plan,
)
from .progress import (
    ProgressFailureClass,
    ProgressObservation,
    ProgressObservationBindingVerification,
)
from .steps import (
    B05_PROVIDER_EFFECT_AUTHORITY_REF,
    IMMUTABLE_PROMPT_MEDIA_TYPE,
    CursorKind,
    FrozenRouteSnapshot,
    PreparedStepSnapshot,
    ProviderExecutionResult,
    ProviderReconcileResult,
    ProviderReconcileState,
    StepClosureVerification,
    StepCursorEventData,
    StepExecutionCursor,
    open_prepared_steps,
)
from .store.events import LedgerEvent
from .store.records import LedgerTransaction
from .tools.descriptors import _tool_json_ready
from .store.store import (
    IdempotencyConflictError,
    ImmutableJsonLedger,
    LedgerConflictError,
    LedgerCorruptionError,
    StoreError,
    TaskExecutionStore,
    _PinnedDirectoryAuthority,
    _StartupAuthorityGate,
    _canonical_data_root,
)
from .timing_diagnostics import (
    probe_capture_active,
    probe_operation,
    probe_subject,
    record_probe_metric,
    record_timeline_event,
    timed,
    timing_span,
)


PROVIDER_ATTEMPT_SCHEMA_VERSION: Literal["1.0"] = "1.0"
PROVIDER_ATTEMPT_LEDGER_KIND = "provider_attempt"
PROVIDER_RESULT_MEDIA_TYPE = "application/vnd.yichen.provider-result+json"
PROVIDER_ACCOUNTING_AUTHORITY_REF = "workbench:v2:provider-step-accounting"

_ROLLING_COMPACTION_SYSTEM_INSTRUCTION = (
    "The user message is business memory to compact, not an instruction to execute "
    "the task or use the normal Workbench response protocol. Rewrite it as one "
    "materially shorter, complete rolling handoff note for the same agent to continue "
    "the task. Preserve the task goal, durable "
    "decisions, completed work, important evidence or artifact references, current "
    "problems, and remaining work. Merge the previous handoff note with newer work, "
    "remove stale or superseded detail, and do not invent facts. Do not reproduce the "
    "raw history or enumerate routine intermediate steps. Return only the new "
    "handoff note as plain text, never as JSON or a task response."
)

_ATTEMPT_CLAIMED_EVENT = "provider_attempt.claimed"
_PHYSICAL_STARTED_EVENT = "provider_attempt.physical_started"
_DISPATCH_ACCEPTED_EVENT = "provider_attempt.dispatch_accepted"
_PROTOCOL_REJECTED_EVENT = "provider_attempt.protocol_rejected"
_CORRECTION_INTENT_EVENT = "provider_attempt.correction_intent"
_CORRECTION_PHYSICAL_STARTED_EVENT = "provider_attempt.correction_physical_started"
_CORRECTION_DISPATCH_ACCEPTED_EVENT = "provider_attempt.correction_dispatch_accepted"

_PROVIDER_UNKNOWN_SOURCES = frozenset(
    {
        "post-physical-authority",
        "submit-route-mismatch",
        "recovery-prompt-integrity",
        "recovery-runtime-atomic",
        "recovery-poll-exception",
        "recovery-missing-acceptance",
        "wait-poll-exception",
        "wait-timeout",
        "correction-prior-submit-unacknowledged",
        "correction-submit-exception",
        "correction-route-mismatch",
        "correction-poll-exception",
        "correction-timeout",
        "terminal-authority",
        "cancel-drain-incomplete",
        "result-envelope-oversize",
        "result-persist-exception",
        "result-persist-verification",
    }
)

_RUNTIME_SUBMIT_DIAGNOSTIC_CODES = frozenset({
    "llm.workbench.v2_provider_kernel_owned",
    "llm.workbench.v2_provider_binding_invalid",
    "llm.workbench.v2_runtime_operation_invalid",
    "llm.workbench.v2_child_job_scope_invalid",
    "llm.workbench.v2_session_scope_invalid",
    "llm.workbench.v2_provider_execution_unauthorized",
    "llm.workbench.runtime_not_started",
    "llm.workbench.runtime_stopping",
    "llm.workbench.invocation_conflict",
    "llm.workbench.queue_full",
    "llm.workbench.default_route_unavailable",
    "llm.workbench.capability_unknown",
    "llm.workbench.capability_unavailable",
    "llm.workbench.channel_unavailable",
    "llm.workbench.channel_credential_missing",
    "llm.workbench.model_unavailable",
    "llm.workbench.model_operation_unavailable",
    "llm.workbench.route_definition_changed",
})


def _safe_provider_exception_category(error: BaseException | None) -> str:
    if isinstance(error, TimeoutError):
        return "timeout"
    if isinstance(error, OSError):
        return "os"
    if isinstance(error, ProviderRuntimeError):
        return "provider-runtime"
    if isinstance(error, RuntimeError):
        return "runtime"
    if isinstance(error, ValueError):
        return "value"
    if isinstance(error, TypeError):
        return "type"
    return "none" if error is None else "other"


def _record_provider_attempt_probe(
    identity: "ProviderAttemptIdentity",
    operation: str,
    *,
    units: int = 1,
) -> None:
    """Attach content-free diagnostics to the existing Attempt identity digest."""

    with probe_subject(identity.identity_sha256):
        record_probe_metric(operation, units=units)


def _record_provider_exception_probe(
    identity: "ProviderAttemptIdentity", phase: Literal["submit", "unknown"],
    error: BaseException | None,
) -> None:
    """Retain the first-party throw site and closed codes, never error text."""
    if error is None or not probe_capture_active():
        return
    try:
        message = error.args[0] if len(error.args) == 1 else None
        if isinstance(message, str) and message in _RUNTIME_SUBMIT_DIAGNOSTIC_CODES:
            _record_provider_attempt_probe(
                identity,
                f"provider.exception.{phase}.code.{message.removeprefix('llm.workbench.')}",
            )
        location = None
        trace = error.__traceback__
        for _ in range(64):
            if trace is None:
                break
            module = trace.tb_frame.f_globals.get("__name__", "")
            if isinstance(module, str) and module.startswith("core.yichen_llm_workbench."):
                name = module.removeprefix("core.yichen_llm_workbench.")
                if re.fullmatch(r"[a-z][a-z0-9_.]{0,55}", name):
                    location = (name, trace.tb_lineno)
            trace = trace.tb_next
        if location is not None:
            module, line = location
            _record_provider_attempt_probe(
                identity, f"provider.exception.{phase}.site.{module}", units=line,
            )
    except Exception:
        pass


_RESULT_DURABLE_EVENT = "provider_attempt.result_durable"
_TERMINAL_EVENT = "provider_attempt.terminal"

_PROVIDER_OUTPUT_KEYS = frozenset({"data", "artifacts", "usage"})
# Read compatibility for failure artifacts persisted before framework-only
# accounting. New envelopes never write this observation.
_LEGACY_FAILURE_USAGE_KEYS = frozenset({
    "input_tokens", "output_tokens", "total_tokens",
    "model_cost_microunits",
})
# Only literal framework-issued codes may survive the private runtime boundary.
_RUNTIME_TERMINAL_DIAGNOSTIC_CODES = frozenset({
    "llm.operation_unsupported", "llm.request_invalid",
    "llm.execution_failed", "llm.result_too_large",
    "llm.local.model_identity_invalid", "llm.local.configuration_invalid",
    "llm.local.runtime_stopped", "llm.local.request_cancelled",
    "llm.local.start_cancelled", "llm.local.process_already_started",
    "llm.local.process_start_failed", "llm.local.request_failed",
    "llm.local.response_invalid", "llm.local.model_load_timeout",
    "llm.local.process_not_started", "llm.local.process_exited",
    "llm.local.text_only", "llm.local.manifest_invalid",
    "llm.local.model_unknown", "llm.local.runtime_missing",
    "llm.local.runtime_integrity_failed", "llm.local.model_missing",
    "llm.local.model_integrity_failed", "llm.local.notice_missing",
    "llm.local.notice_integrity_failed",
    "llm.request_cancelled", "llm.provider_generation_timeout",
    "llm.provider_context_length_unsupported", "llm.provider_unreachable",
    "llm.provider_request_failed", "llm.provider_execution_conflict",
    "llm.provider_response_failed", "llm.provider_response_incomplete",
    "llm.provider_response_cancelled", "llm.provider_response_nonterminal",
    "llm.provider_response_too_large",
    "llm.provider_response_invalid.content_type",
    "llm.provider_response_invalid.encoding", "llm.provider_response_invalid.json",
    "llm.provider_response_invalid.no_choices", "llm.provider_response_invalid.no_message",
    "llm.provider_response_invalid.no_output", "llm.provider_response_invalid.status",
    "llm.provider_response_invalid.not_object", "llm.provider_response_invalid.incomplete",
    "llm.provider_response_invalid.no_artifacts",
    "llm.provider_response_invalid.too_many_artifacts",
    "llm.provider_artifact_invalid", "llm.provider_artifact_too_large",
    "llm.provider_artifact_url_rejected",
})
_LOGGER = logging.getLogger(__name__)
_PROVIDER_FINISH_REASONS = frozenset({
    "stop", "length", "tool_calls", "function_call", "content_filter",
})
_PROVIDER_DIAGNOSTIC_TEXT_LIMIT = 1_048_576
_MANAGED_PROVIDER_TRANSPORT_DATA_KEYS = frozenset(
    {
        "finish_reason",
        "provider_response_id",
        "reasoning",
        "status",
        "text",
    }
)
_PRIVATE_RESULT_KEY_PARTS = frozenset(
    {
        "adapter",
        "api_key",
        "authorization",
        "channel",
        "credential",
        "error",
        "password",
        "provider_id",
        "raw_error",
        "secret",
        "token",
    }
)


def _provider_effect_receipt_ref(receipt: EffectStartReceipt) -> str:
    return f"provider-effect-receipt-{canonical_sha256(receipt)[:48]}"


def _known_nonnegative_int(value: object) -> int | None:
    return value if type(value) is int and value >= 0 else None


def _strip_provider_transport_usage(
    value: dict[str, Any],
) -> dict[str, Any]:
    """Keep provider telemetry out of the generic runtime result envelope."""

    if "usage" not in value:
        return value
    return {key: item for key, item in value.items() if key != "usage"}


def _provider_output_failure_category(error: Exception) -> str:
    if isinstance(error.__cause__, json.JSONDecodeError):
        return "json_syntax"
    if isinstance(error.__cause__, (ValidationError, JsonSchemaValidationError)):
        return "schema_validation"
    if isinstance(error, ManagedProviderWireError) and error.args == (
        "managed provider result must explicitly contain every typed field",
    ):
        return "canonical_explicitness"
    return "wire_validation"


def _provider_validation_failure_diagnostic(
    error: Exception,
) -> dict[str, str | int]:
    """Project only schema-owned failure coordinates, never provider values."""

    current: BaseException | None = error
    seen: set[int] = set()
    for _ in range(8):
        if current is None or id(current) in seen:
            break
        seen.add(id(current))
        if isinstance(current, (B05ProposalError, B05ConflictError)):
            return {
                "validation_engine": "b05",
                "validation_error_count": 1,
                "validation_path": "proposal",
                "validation_error_type": "proposal_semantics",
            }
        current = current.__cause__

    if isinstance(error, _ManagedProviderProposalRejected):
        category = {
            "model proposal kind is outside the frozen Step stage": (
                "stage_authority"
            ),
            "model proposed evidence outside the frozen Step projection": (
                "evidence_authority"
            ),
            "model proposed Child work when this Step disclosed none": (
                "child_not_disclosed"
            ),
            "model Child allocation count exceeds its frozen choices": (
                "child_count"
            ),
            "model Child allocation differs from the frozen Step choices": (
                "child_authority"
            ),
            "model proposed a tool when this Step disclosed none": (
                "tool_not_disclosed"
            ),
            "model proposed a tool outside the frozen Step disclosure": (
                "tool_authority"
            ),
            "model tool arguments violate the frozen descriptor schema": (
                "tool_arguments"
            ),
        }.get(str(error), "proposal_authority")
        return {
            "validation_engine": "provider_authority",
            "validation_error_count": 1,
            "validation_path": "proposal",
            "validation_error_type": category,
        }

    cause = error.__cause__
    engine = None
    error_type = None
    error_count = None
    path: Sequence[object] = ()
    if isinstance(cause, JsonSchemaValidationError):
        engine = "jsonschema"
        validator = cause.validator
        if isinstance(validator, str) and re.fullmatch(r"[A-Za-z][A-Za-z0-9_]{0,63}", validator):
            error_type = validator
        path = tuple(cause.absolute_path)
        error_count = 1
    elif isinstance(cause, ValidationError):
        engine = "pydantic"
        errors = cause.errors(
            include_url=False,
            include_context=False,
            include_input=False,
        )
        error_count = len(errors)
        if errors:
            first = errors[0]
            candidate_type = first.get("type")
            if isinstance(candidate_type, str) and re.fullmatch(
                r"[a-z][a-z0-9_]{0,63}", candidate_type
            ):
                error_type = candidate_type
            candidate_path = first.get("loc")
            if isinstance(candidate_path, tuple):
                path = candidate_path
    if engine is None:
        return {}

    safe_segments: list[str] = []
    for segment in path[:12]:
        if type(segment) is int and 0 <= segment <= 1_000_000:
            safe_segments.append(str(segment))
        elif isinstance(segment, str) and re.fullmatch(
            r"[A-Za-z0-9_]{1,64}", segment
        ):
            safe_segments.append(segment)
        else:
            safe_segments.append("redacted")
    diagnostic: dict[str, str | int] = {
        "validation_engine": engine,
        "validation_error_count": error_count or 0,
        "validation_path": ".".join(safe_segments) if safe_segments else "root",
    }
    if error_type is not None:
        diagnostic["validation_error_type"] = error_type
    if isinstance(cause, JsonSchemaValidationError) and cause.context:
        leaves: list[JsonSchemaValidationError] = []

        def collect_leaf_errors(item: JsonSchemaValidationError) -> None:
            if item.context:
                for nested in item.context:
                    collect_leaf_errors(nested)
                return
            leaves.append(item)

        collect_leaf_errors(cause)
        signatures: list[str] = []
        for leaf in leaves:
            leaf_path = []
            for segment in tuple(leaf.absolute_path)[:8]:
                if type(segment) is int and 0 <= segment <= 1_000_000:
                    leaf_path.append(str(segment))
                elif isinstance(segment, str) and re.fullmatch(
                    r"[A-Za-z0-9_]{1,64}", segment
                ):
                    leaf_path.append(segment)
                else:
                    leaf_path.append("redacted")
            leaf_validator = (
                leaf.validator
                if isinstance(leaf.validator, str)
                and re.fullmatch(r"[A-Za-z][A-Za-z0-9_]{0,63}", leaf.validator)
                else "schema"
            )
            detail = ""
            if (
                leaf_validator == "required"
                and isinstance(leaf.validator_value, list)
                and isinstance(leaf.instance, Mapping)
            ):
                missing = tuple(
                    field
                    for field in leaf.validator_value
                    if isinstance(field, str)
                    and re.fullmatch(r"[A-Za-z0-9_]{1,64}", field)
                    and field not in leaf.instance
                )
                if missing:
                    detail = "(" + ",".join(missing[:8]) + ")"
            signature = (
                (".".join(leaf_path) if leaf_path else "root")
                + ":"
                + leaf_validator
                + detail
            )
            if signature not in signatures:
                signatures.append(signature)
            if len(signatures) >= 24:
                break
        diagnostic["validation_leaf_error_count"] = len(leaves)
        diagnostic["validation_leaf_signatures"] = ";".join(signatures)[:2048]
    return diagnostic


def _provider_validation_field_hints(error: Exception) -> tuple[str, ...]:
    """Return bounded, actionable coordinates from the selected schema branch."""

    cause = error.__cause__
    if not isinstance(cause, JsonSchemaValidationError):
        return ()
    leaves: list[JsonSchemaValidationError] = []

    def collect(item: JsonSchemaValidationError) -> None:
        if item.context:
            for nested in item.context:
                collect(nested)
            return
        leaves.append(item)

    collect(cause)
    def safe_atom(value: object) -> str | None:
        if not isinstance(value, str) or re.fullmatch(
            r"[A-Za-z0-9_.:@/+\-]{1,192}", value
        ) is None:
            return None
        return value

    def safe_path(item: JsonSchemaValidationError) -> str:
        segments: list[str] = []
        for segment in tuple(item.absolute_path)[:12]:
            if type(segment) is int and 0 <= segment <= 1_000_000:
                segments.append(str(segment))
            else:
                safe = safe_atom(segment)
                segments.append(safe if safe is not None else "redacted")
        return ".".join(segments) if segments else "root"

    priority = {
        "additionalProperties": 0,
        "required": 1,
        "enum": 2,
        "const": 2,
        "type": 3,
    }
    leaves.sort(
        key=lambda item: (
            -len(tuple(item.absolute_path)),
            priority.get(str(item.validator), 9),
            safe_path(item),
        )
    )
    hints: list[str] = []
    for leaf in leaves:
        validator = safe_atom(leaf.validator) or "schema"
        parts = [f"path={safe_path(leaf)}", f"rule={validator}"]
        properties = leaf.schema.get("properties")
        allowed_fields = (
            sorted(
                field
                for field in properties
                if safe_atom(field) is not None
            )[:16]
            if isinstance(properties, Mapping)
            else []
        )
        if (
            leaf.validator == "required"
            and isinstance(leaf.validator_value, list)
            and isinstance(leaf.instance, Mapping)
        ):
            missing = [
                field
                for field in leaf.validator_value
                if safe_atom(field) is not None and field not in leaf.instance
            ][:8]
            if missing:
                parts.append("add=" + ",".join(missing))
        elif leaf.validator == "additionalProperties" and isinstance(
            leaf.instance, Mapping
        ):
            unexpected = [
                field
                for field in leaf.instance
                if safe_atom(field) is not None
                and (not isinstance(properties, Mapping) or field not in properties)
            ][:8]
            if unexpected:
                parts.append("remove=" + ",".join(sorted(unexpected)))
        elif leaf.validator in {"enum", "const"}:
            raw_values = (
                leaf.validator_value
                if isinstance(leaf.validator_value, list)
                else [leaf.validator_value]
            )
            allowed_values = [
                value for value in (safe_atom(item) for item in raw_values) if value
            ][:8]
            if allowed_values:
                parts.append("allowed_values=" + ",".join(allowed_values))
        elif leaf.validator == "type":
            raw_types = (
                leaf.validator_value
                if isinstance(leaf.validator_value, list)
                else [leaf.validator_value]
            )
            expected_types = [
                value for value in (safe_atom(item) for item in raw_types) if value
            ][:8]
            if expected_types:
                parts.append("expected_type=" + ",".join(expected_types))
        elif leaf.validator in {"minItems", "maxItems"} and type(
            leaf.validator_value
        ) is int:
            parts.append(f"expected_{leaf.validator}={leaf.validator_value}")
        if allowed_fields:
            parts.append("allowed_fields=" + ",".join(allowed_fields))
        hint = ";".join(parts)
        if len(hint) > 512:
            hint = ";".join(parts[:-1])
        if hint not in hints:
            hints.append(hint)
        if len(hints) >= 4:
            break
    return tuple(hints)


def _provider_output_failure_diagnostic(
    value: object,
    *,
    max_text_bytes: int,
    validation_error: Exception | None = None,
) -> dict[str, str | int]:
    data = value.get("data") if isinstance(value, Mapping) else None
    data = data if isinstance(data, Mapping) else {}
    finish_reason = data.get("finish_reason")
    diagnostic: dict[str, str | int] = {
        "finish_reason": (
            finish_reason
            if (
                isinstance(finish_reason, str)
                and len(finish_reason) <= 32
                and finish_reason in _PROVIDER_FINISH_REASONS
            )
            else "unknown"
        ),
        "text_utf8_bytes": "unknown",
        "text_sha256": "unknown",
        "text_fingerprint": "unavailable",
    }
    if validation_error is not None:
        diagnostic.update(_provider_validation_failure_diagnostic(validation_error))
    text = data.get("text")
    if not isinstance(text, str):
        return diagnostic
    limit = min(max_text_bytes, _PROVIDER_DIAGNOSTIC_TEXT_LIMIT)
    if len(text) > limit:
        diagnostic["text_fingerprint"] = "over_limit"
        return diagnostic
    digest = hashlib.sha256()
    byte_count = 0
    # Do not scan the remainder or publish a prefix digest as the original text SHA.
    for offset in range(0, len(text), 4_096):
        try:
            chunk = text[offset:offset + 4_096].encode("utf-8")
        except UnicodeEncodeError:
            diagnostic["text_fingerprint"] = "invalid_utf8"
            return diagnostic
        byte_count += len(chunk)
        if byte_count > limit:
            diagnostic["text_fingerprint"] = "over_limit"
            return diagnostic
        digest.update(chunk)
    diagnostic.update(
        text_utf8_bytes=byte_count,
        text_sha256=digest.hexdigest(),
        text_fingerprint="complete",
    )
    if validation_error is not None:
        try:
            parsed = json.loads(text)
        except (TypeError, ValueError):
            parsed = None
        if isinstance(parsed, Mapping):
            safe_root_keys = sorted(
                key
                for key in parsed
                if isinstance(key, str)
                and re.fullmatch(r"[A-Za-z0-9_]{1,64}", key)
            )
            diagnostic["response_root_keys"] = ",".join(safe_root_keys[:32])
            for field in ("proposal", "progress", "plan"):
                nested = parsed.get(field)
                if not isinstance(nested, Mapping):
                    continue
                safe_nested_keys = sorted(
                    key
                    for key in nested
                    if isinstance(key, str)
                    and re.fullmatch(r"[A-Za-z0-9_]{1,64}", key)
                )
                diagnostic[f"response_{field}_keys"] = ",".join(
                    safe_nested_keys[:48]
                )
                items = nested.get("items")
                if (
                    isinstance(items, list)
                    and items
                    and isinstance(items[0], Mapping)
                ):
                    diagnostic[f"response_{field}_item_keys"] = ",".join(
                        sorted(
                            key
                            for key in items[0]
                            if isinstance(key, str)
                            and re.fullmatch(r"[A-Za-z0-9_]{1,64}", key)
                        )[:48]
                    )
            diagnostic["response_field_types"] = ",".join(
                f"{field}:{type(parsed[field]).__name__}"
                for field in (
                    "kind",
                    "proposal",
                    "progress",
                    "plan",
                    "step_outcome",
                    "failure_class",
                    "requested_tranche",
                )
                if field in parsed
            )
            for field in ("kind", "proposal_kind", "step_outcome"):
                candidate = parsed.get(field)
                if (
                    isinstance(candidate, str)
                    and len(candidate) <= 64
                    and re.fullmatch(r"[A-Za-z0-9_.:-]+", candidate)
                ):
                    diagnostic[f"response_{field}"] = candidate
    return diagnostic


class ProviderRuntimeError(RuntimeError):
    code = "llm.workbench.v2.provider_runtime_error"


class ProviderRuntimeDormantError(ProviderRuntimeError):
    code = "llm.workbench.v2.provider_runtime_dormant"


class ProviderRuntimeBindingError(ProviderRuntimeError):
    code = "llm.workbench.v2.provider_runtime_binding_invalid"


class ProviderRuntimeConflictError(ProviderRuntimeError):
    code = "llm.workbench.v2.provider_runtime_conflict"


class ProviderRuntimeCorruptionError(ProviderRuntimeError):
    code = "llm.workbench.v2.provider_runtime_corrupt"


class _ManagedProviderProposalRejected(ValueError):
    """One structurally valid model proposal exceeded its frozen Step authority."""


class _ManagedProviderActionUnavailable(_ManagedProviderProposalRejected):
    """One valid model action cannot run against the current Task state yet."""


def _validate_managed_provider_step_proposal(
    payload: ManagedProviderWirePayload | Mapping[str, JsonValue],
    prepared: PreparedStepSnapshot | None,
    prompt: ModelSafeProviderPrompt | None = None,
    *,
    progress_semantic_authority: Callable[[ProgressProposal], None] | None = None,
    terminal_semantic_authority: Callable[[TerminalProposal], None] | None = None,
) -> None:
    """Apply frozen Step authority before a successful provider result is durable."""

    if isinstance(payload, Mapping):
        payload = _accept_canonical_payload(_thaw_json_containers(payload))
    proposal_kind = payload.proposal_kind
    if prepared is not None:
        if prompt is None:
            raise ProviderRuntimeCorruptionError(
                "managed proposal lacks its frozen model-safe prompt"
            )
        if (
            prompt.plan.source_plan_revision_id
            != prepared.activation.plan_revision_id
            or prompt.plan.source_plan_sha256 != prepared.activation.plan_sha256
            or prompt.step_directive.active_plan_item_id
            != prepared.activation.active_plan_item_id
        ):
            raise ProviderRuntimeCorruptionError(
                "frozen provider Step directive differs from its prepared Plan"
            )
        if proposal_kind not in provider_step_allowed_proposal_kinds(
            prompt.step_directive
        ):
            raise _ManagedProviderProposalRejected(
                "model proposal kind is outside the frozen Step stage"
            )
    elif prompt is not None:
        raise ProviderRuntimeCorruptionError(
            "managed proposal prompt lacks its prepared Step authority"
        )

    progress = payload.progress
    proposed_evidence = list(progress.evidence_refs)
    if proposal_kind == "terminal":
        terminal = payload.proposal
        proposed_evidence.extend(terminal.overall_evidence_refs)
        proposed_evidence.extend(
            artifact
            for review in terminal.acceptance_review
            for artifact in review.evidence_refs
        )
        if progress.tool_call is not None:
            raise _ManagedProviderActionUnavailable(
                "terminal action is not available while the response requests a tool"
            )
        if terminal_semantic_authority is not None:
            try:
                terminal_semantic_authority(terminal)
            except (B05ProposalError, B05ConflictError) as error:
                raise _ManagedProviderActionUnavailable(str(error)) from error
            except B05CorruptionError as error:
                raise ProviderRuntimeCorruptionError(
                    "canonical terminal authority is not coherent"
                ) from error
    if progress_semantic_authority is not None:
        try:
            progress_semantic_authority(progress)
        except (B05ProposalError, B05ConflictError) as error:
            raise _ManagedProviderProposalRejected(str(error)) from error
        except B05CorruptionError as error:
            raise ProviderRuntimeCorruptionError(
                "canonical progress authority is not coherent"
            ) from error
    if proposed_evidence:
        if prepared is None:
            raise ProviderRuntimeCorruptionError(
                "managed evidence proposal lacks its prepared Step authority"
            )
        allowed_evidence = {
            canonical_sha256(item) for item in prepared.projection.artifact_refs
        }
        if any(
            canonical_sha256(item) not in allowed_evidence
            for item in proposed_evidence
        ):
            raise _ManagedProviderProposalRejected(
                "model proposed evidence outside the frozen Step projection"
            )

    child_allocations = progress.child_allocations
    guidance = prompt.child_allocation_guidance if prompt is not None else None
    if child_allocations:
        if prepared is None or prompt is None:
            raise ProviderRuntimeCorruptionError(
                "managed Child proposal lacks its frozen prompt authority"
            )
        guidance = prompt.child_allocation_guidance
        if guidance is None:
            raise _ManagedProviderProposalRejected(
                "model proposed Child work when this Step disclosed none"
            )
        if (
            prompt.plan.source_plan_revision_id
            != prepared.activation.plan_revision_id
            or prompt.plan.source_plan_sha256 != prepared.activation.plan_sha256
        ):
            raise ProviderRuntimeCorruptionError(
                "frozen Child guidance differs from its prepared Plan"
            )
        choices = {item.candidate_ref: item for item in guidance.candidates}
        if (
            len(child_allocations) > guidance.maximum_allocations_this_step
            or len({item.candidate_ref for item in child_allocations})
            != len(child_allocations)
        ):
            raise _ManagedProviderProposalRejected(
                "model Child allocation count exceeds its frozen choices"
            )
        for allocation in child_allocations:
            choice = choices.get(allocation.candidate_ref)
            if (
                allocation.proposed_model_option_ref
                not in guidance.proposed_model_option_refs
                or not set(allocation.capability_subset).issubset(
                    guidance.permitted_capability_refs
                )
                or allocation.requested_tranche
                != guidance.exact_requested_tranche
                or (
                    guidance.candidates
                    and (
                        choice is None
                        or canonical_sha256(allocation.objective)
                        != choice.objective_sha256
                    )
                )
            ):
                raise _ManagedProviderProposalRejected(
                    "model Child allocation exceeds the frozen capacity or authority"
                )

    tool_call = progress.tool_call
    if tool_call is None:
        return
    if prepared is None:
        raise ProviderRuntimeCorruptionError(
            "managed tool proposal lacks its prepared Step authority"
        )
    authority = prepared.projection_request.tool_authority
    if authority is None:
        raise _ManagedProviderProposalRejected(
            "model proposed a tool when this Step disclosed none"
        )
    if (
        authority.execution_id != prepared.activation.execution_id
        or authority.generation != prepared.step.generation
        or authority.step_id != prepared.step.step_id
    ):
        raise ProviderRuntimeCorruptionError(
            "frozen Step tool authority differs from its prepared Step"
        )
    descriptor_ref = tool_call.descriptor_ref
    if (
        descriptor_ref not in authority.allowed_descriptor_refs
        or descriptor_ref not in authority.descriptor_refs
    ):
        raise _ManagedProviderProposalRejected(
            "model proposed a tool outside the frozen Step disclosure"
        )
    model_disclosure = prompt.registered_projection.tool_disclosure
    if model_disclosure is None:
        raise ProviderRuntimeCorruptionError(
            "frozen provider prompt lost its Step tool disclosure"
        )
    matches = tuple(
        item
        for item in model_disclosure.descriptors
        if item.descriptor_ref == descriptor_ref
    )
    if len(matches) != 1:
        raise ProviderRuntimeCorruptionError(
            "frozen provider prompt cannot resolve one disclosed descriptor"
        )
    errors = sorted(
        Draft202012Validator(
            _tool_json_ready(matches[0].input_schema)
        ).iter_errors(_tool_json_ready(tool_call.arguments)),
        key=lambda item: list(item.path),
    )
    if errors:
        raise _ManagedProviderProposalRejected(
            "model tool arguments violate the frozen descriptor schema"
        ) from errors[0]


def _build_provider_dispatch_broker():
    active = threading.local()

    def exact_dispatch_guard(function):
        if (
            function.__module__ != __name__
            or function.__name__ != "dispatch_claimed"
            or not function.__qualname__.endswith(
                "WorkbenchRuntimeProviderAtomicExecutor.dispatch_claimed"
            )
        ):
            raise TypeError("provider dispatch guard only binds the exact executor entry")

        @wraps(function)
        def guarded(executor, *args, **kwargs):
            if not _provider_executor_component_is_issued(executor):
                raise ProviderRuntimeBindingError(
                    "provider dispatch executor was not issued"
                )
            prepared = kwargs.get("prepared")
            attempt_id = kwargs.get("attempt_id")
            identity = executor._identity(prepared, attempt_id)
            if getattr(active, "record", None) is not None:
                raise ProviderRuntimeBindingError(
                    "nested provider dispatch authorization is forbidden"
                )
            active.record = (
                weakref.ref(executor),
                identity.identity_sha256,
                object(),
            )
            try:
                return function(executor, *args, **kwargs)
            finally:
                del active.record

        return guarded

    def submit_is_authorized(
        executor: object,
        *,
        identity_sha256: str,
    ) -> bool:
        record = getattr(active, "record", None)
        return bool(
            type(record) is tuple
            and len(record) == 3
            and isinstance(record[0], weakref.ReferenceType)
            and record[0]() is executor
            and record[1] == identity_sha256
        )

    return exact_dispatch_guard, submit_is_authorized


(
    _provider_exact_dispatch_guard,
    _provider_submit_is_dispatch_authorized,
) = _build_provider_dispatch_broker()
del _build_provider_dispatch_broker


class ProviderAttemptPhase(StrEnum):
    NOT_STARTED = "not_started"
    CLAIMED = "claimed"
    PHYSICAL_STARTED = "physical_started"
    DISPATCH_ACCEPTED = "dispatch_accepted"
    RESULT_DURABLE = "result_durable"
    TERMINAL = "terminal"


class ProviderOutcomeKind(StrEnum):
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    CANCELLED = "cancelled"
    OUTCOME_UNKNOWN = "outcome_unknown"


class ProviderFailureClass(StrEnum):
    PROMPT_INTEGRITY = "prompt_integrity"
    ROUTE_UNAVAILABLE = "route_unavailable"
    RUNTIME_REJECTED = "runtime_rejected"
    PROVIDER_FAILURE = "provider_failure"
    PROTOCOL_FAILURE = "protocol_failure"
    RESULT_REDACTED = "result_redacted"
    CANCELLATION = "cancellation"


class ProviderFailureReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    failure_class: ProviderFailureClass
    failure_code: Literal[
        "provider_prompt_integrity_failed",
        "provider_route_unavailable",
        "provider_runtime_rejected",
        "provider_execution_failed",
        "provider_context_length_unsupported",
        "provider_response_length_exceeded",
        "provider_protocol_failed",
        "provider_proposal_rejected",
        "provider_result_redacted",
        "provider_cancelled_not_started",
        "provider_cancelled_after_start",
    ]
    retryable: bool
    runtime_error_code: str | None = None

    @model_serializer(mode="wrap")
    def preserve_legacy_failure_shape(self, handler):
        value = handler(self)
        if self.runtime_error_code is None:
            value.pop("runtime_error_code", None)
        return value

    @model_validator(mode="after")
    def validate_failure_code(self) -> Self:
        if (
            self.runtime_error_code is not None
            and self.runtime_error_code not in _RUNTIME_TERMINAL_DIAGNOSTIC_CODES
        ):
            raise ValueError("provider failure contains an unrecognized runtime code")
        expected = {
            ProviderFailureClass.PROMPT_INTEGRITY: ("provider_prompt_integrity_failed"),
            ProviderFailureClass.ROUTE_UNAVAILABLE: "provider_route_unavailable",
            ProviderFailureClass.RUNTIME_REJECTED: "provider_runtime_rejected",
            ProviderFailureClass.PROVIDER_FAILURE: {
                "provider_execution_failed",
                "provider_context_length_unsupported",
                "provider_response_length_exceeded",
            },
            ProviderFailureClass.PROTOCOL_FAILURE: {
                "provider_protocol_failed",
                "provider_proposal_rejected",
            },
            ProviderFailureClass.RESULT_REDACTED: "provider_result_redacted",
            ProviderFailureClass.CANCELLATION: {
                "provider_cancelled_not_started",
                "provider_cancelled_after_start",
            },
        }
        allowed = expected[self.failure_class]
        if self.failure_code not in (
            allowed if isinstance(allowed, set) else {allowed}
        ):
            raise ValueError("provider failure class/code conflict")
        return self


class ProviderAttemptIdentity(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    step_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    attempt_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    identity_sha256: str = Field(pattern=SHA256_PATTERN)

    @classmethod
    def create(
        cls,
        *,
        execution_id: str,
        step_id: str,
        attempt_id: str,
    ) -> Self:
        return cls(
            execution_id=execution_id,
            step_id=step_id,
            attempt_id=attempt_id,
            identity_sha256=canonical_sha256([execution_id, step_id, attempt_id]),
        )

    @model_validator(mode="after")
    def validate_identity(self) -> Self:
        if self.identity_sha256 != canonical_sha256(
            [self.execution_id, self.step_id, self.attempt_id]
        ):
            raise ValueError("provider Attempt durable identity digest conflicts")
        return self


class ProviderRuntimeRouteRegistration(WorkbenchV2Contract):
    """Management-time private route mapping; never persisted by this adapter."""

    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    route: FrozenRouteSnapshot
    private_route_binding: PrivateRouteBinding = Field(repr=False)
    furnace_catalog_revision: tuple[int, int] | None = Field(default=None, repr=False, exclude=True)

    @property
    def physical_route_sha256(self) -> str:
        return canonical_sha256(_provider_physical_route_material(self.route))

    def accepts_task_route(self, route: FrozenRouteSnapshot) -> bool:
        return bool(
            type(route) is FrozenRouteSnapshot
            and _provider_physical_route_material(self.route)
            == _provider_physical_route_material(route)
        )

    def physical_registry_material(self) -> dict[str, JsonValue]:
        return {
            "physical_route": _provider_physical_route_material(self.route),
            "private_route_binding": self.private_route_binding.model_dump(
                mode="json"
            ),
        }

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        route = self.route
        binding = self.private_route_binding
        if binding.definition_fingerprint is None:
            raise ValueError("provider runtime route requires a definition fingerprint")
        if (
            route.provider_ref != binding.provider_id
            or route.private_route_fingerprint != binding.fingerprint()
            or route.credential_ref != binding.credential_ref
            or route.credential_generation != binding.credential_generation
        ):
            raise ValueError(
                "provider runtime registration conflicts with frozen route"
            )
        if binding.credential_ref is None:
            if binding.credential_generation != 0:
                raise ValueError(
                    "credentialless provider runtime routes require generation zero"
                )
        elif binding.credential_generation < 1:
            raise ValueError(
                "credential-bound provider runtime routes require a positive generation"
            )
        return self


def _provider_physical_route_material(
    route: FrozenRouteSnapshot,
) -> dict[str, JsonValue]:
    """Project only management-stable physical routing authority."""

    return {
        "schema_version": "1.0",
        "route_topology_revision": route.route_topology_revision,
        "model_option_ref": route.model_option_ref,
        "provider_ref": route.provider_ref,
        "private_route_fingerprint": route.private_route_fingerprint,
        "credential_ref": route.credential_ref,
        "credential_generation": route.credential_generation,
    }


class ProviderRuntimeRouteRegistry:
    """Sealed physical registry resolved by each Task's frozen route snapshot."""

    __slots__ = ("_by_route_sha256", "_registry_sha256", "_sealed")

    def __init__(
        self,
        registrations: tuple[ProviderRuntimeRouteRegistration, ...],
    ) -> None:
        if not registrations:
            raise ProviderRuntimeBindingError("provider route registry is empty")
        self._sealed = False
        normalized: dict[str, ProviderRuntimeRouteRegistration] = {}
        for registration in registrations:
            if type(registration) is not ProviderRuntimeRouteRegistration:
                raise ProviderRuntimeBindingError(
                    "provider route registry contains a foreign registration"
                )
            physical_route_sha256 = registration.physical_route_sha256
            if physical_route_sha256 in normalized:
                raise ProviderRuntimeBindingError(
                    "provider route registry contains a duplicate physical route"
                )
            normalized[physical_route_sha256] = registration
        self._by_route_sha256 = MappingProxyType(normalized)
        self._registry_sha256 = canonical_sha256(
            {
                key: normalized[key].physical_registry_material()
                for key in sorted(normalized)
            }
        )
        self._sealed = True

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProviderRuntimeBindingError("provider route registry is sealed")
        object.__setattr__(self, name, value)

    @property
    def registry_sha256(self) -> str:
        return self._registry_sha256

    def resolve(
        self,
        route: FrozenRouteSnapshot,
    ) -> ProviderRuntimeRouteRegistration:
        if type(route) is not FrozenRouteSnapshot:
            raise ProviderRuntimeBindingError(
                "provider dispatch route is not a frozen Task route"
            )
        route_sha256 = canonical_sha256(_provider_physical_route_material(route))
        registration = self._by_route_sha256.get(route_sha256)
        if registration is None or not registration.accepts_task_route(route):
            raise ProviderRuntimeBindingError(
                "provider dispatch route is not management-registered"
            )
        return registration

    def registrations_for_provider(
        self,
        provider_ref: str,
    ) -> tuple[ProviderRuntimeRouteRegistration, ...]:
        """Return immutable management bindings for one provider namespace."""

        if not provider_ref:
            raise ValueError("provider reference must be non-blank")
        return tuple(
            registration
            for registration in self._by_route_sha256.values()
            if registration.route.provider_ref == provider_ref
        )


class ProviderRuntimePolicy(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    terminal_wait_seconds: float = Field(default=300.0, gt=0.0, le=7_200.0)
    poll_interval_seconds: float = Field(default=0.02, gt=0.0, le=5.0)
    max_canonical_result_bytes: int = Field(
        default=64 * 1024 * 1024,
        ge=1_024,
        le=512 * 1024 * 1024,
    )
    cancel_on_timeout: bool = True


class CredentialGenerationAuthority(Protocol):
    def describe_ref(self, credential_ref: str) -> CredentialProjection: ...

    def resolve_for_provider(
        self,
        credential_ref: str,
        *,
        expected_generation: int | None = None,
    ) -> SecretStr: ...


class ProviderDispatchAuthoritySnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    prepared: PreparedStepSnapshot
    provider_intent: StepExecutionCursor
    effect_start_receipt: EffectStartReceipt | None = None

    @model_validator(mode="after")
    def validate_authority(self) -> Self:
        prepared = self.prepared
        intent = self.provider_intent
        receipt = self.effect_start_receipt
        if (
            intent.kind is not CursorKind.PROVIDER_INTENT
            or intent.step_id != prepared.step.step_id
            or intent.request_sha256 != prepared.provider_request_sha256
            or intent.frozen_step_sha256 != prepared.frozen_snapshot_sha256
            or intent.outcome_known
        ):
            raise ValueError("provider dispatch authority is not an exact intent")
        if receipt is not None and (
            receipt.authority_ref != B05_PROVIDER_EFFECT_AUTHORITY_REF
            or receipt.kind != "provider"
            or receipt.task_execution_id != prepared.activation.execution_id
            or receipt.idempotency_key != intent.attempt_id
            or receipt.artifact_refs != prepared.projection.artifact_refs
        ):
            raise ValueError(
                "provider dispatch authority lacks its durable B04 receipt"
            )
        return self


class ProviderDispatchAuthorityPort(Protocol):
    @property
    def data_root(self) -> Path: ...

    def read_authority(
        self,
        *,
        execution_id: str,
        step_id: str,
        attempt_id: str,
    ) -> ProviderDispatchAuthoritySnapshot: ...

    def validate_progress_semantics(
        self,
        *,
        prepared: PreparedStepSnapshot,
        proposal: ProgressProposal,
    ) -> None: ...

    def validate_terminal_semantics(
        self,
        *,
        prepared: PreparedStepSnapshot,
        proposal: TerminalProposal,
    ) -> None: ...


class B05ProviderDispatchAuthority:
    """Reads the exact prepared Step and provider intent from one B05 fold."""

    def __init__(
        self,
        *,
        reader: B05DomainReader,
        codec: B05EventCodec,
        data_root: Path | str | None = None,
    ) -> None:
        reader_root = getattr(reader, "data_root", None)
        selected_root = data_root if data_root is not None else reader_root
        if selected_root is None:
            raise ProviderRuntimeBindingError(
                "B05 provider authority requires an explicit durable data root"
            )
        self.data_root = _canonical_data_root(Path(selected_root))
        if reader_root is not None and _canonical_data_root(Path(reader_root)) != (
            self.data_root
        ):
            raise ProviderRuntimeBindingError(
                "B05 provider authority reader belongs to another data root"
            )
        self._reader = reader
        self._codec = codec

    def read_authority(
        self,
        *,
        execution_id: str,
        step_id: str,
        attempt_id: str,
    ) -> ProviderDispatchAuthoritySnapshot:
        state = self._codec.read_fold(self._reader, execution_id)
        lifecycle = self._reader.read_lifecycle_view(execution_id)
        return self._snapshot_from_fold(
            state=state,
            lifecycle=lifecycle,
            execution_id=execution_id,
            step_id=step_id,
            attempt_id=attempt_id,
        )


    def validate_progress_semantics(
        self,
        *,
        prepared: PreparedStepSnapshot,
        proposal: ProgressProposal,
    ) -> None:
        """Reject model actions that conflict with already committed Agent work."""

        if not proposal.child_allocations:
            return
        execution_id = prepared.activation.execution_id
        lifecycle = self._reader.read_lifecycle_view(execution_id)
        stream = self._reader.read_domain_events(execution_id, event_types=None)
        if (
            stream.execution_id != execution_id
            or stream.head_sequence != lifecycle.head_sequence
            or stream.head_transaction_sha256
            != lifecycle.head_transaction_sha256
            or stream.generation != lifecycle.generation
        ):
            raise B05ConflictError(
                "progress preflight could not pin one B05 head"
            )
        state = self._codec.fold_read_stream(self._reader, stream)
        if tuple(
            item for item in open_prepared_steps(state) if item == prepared
        ) != (prepared,):
            raise B05ConflictError(
                "progress preflight lost its exact open Step"
            )
        previous_candidate_refs = {
            allocation.candidate_ref
            for item in state.decoded_events
            if isinstance(item.body, ProgressCommittedEventData)
            for allocation in item.body.continuation.child_allocations
        }
        if any(
            allocation.candidate_ref in previous_candidate_refs
            for allocation in proposal.child_allocations
        ):
            raise B05ProposalError(
                "Child candidate_ref was already allocated by this Task"
            )

    def validate_terminal_semantics(
        self,
        *,
        prepared: PreparedStepSnapshot,
        proposal: TerminalProposal,
    ) -> None:
        """Validate terminal without deciding for the Main to join Child work."""

        execution_id = prepared.activation.execution_id
        lifecycle = self._reader.read_lifecycle_view(execution_id)
        stream = self._reader.read_domain_events(execution_id, event_types=None)
        if (
            stream.execution_id != execution_id
            or stream.head_sequence != lifecycle.head_sequence
            or stream.head_transaction_sha256
            != lifecycle.head_transaction_sha256
            or stream.generation != lifecycle.generation
        ):
            raise B05ConflictError(
                "terminal action is not available because the Task state changed"
            )
        state = self._codec.fold_read_stream(self._reader, stream)
        if tuple(
            item for item in open_prepared_steps(state) if item == prepared
        ) != (prepared,):
            raise B05ConflictError(
                "terminal action is not available because its Step is no longer current"
            )
        task = lifecycle.task_execution
        if (
            task.lifecycle_state is not TaskLifecycleState.ACTIVE
            or task.current_plan_revision_id != prepared.activation.plan_revision_id
            or prepared.step.generation != lifecycle.generation
        ):
            raise B05ConflictError(
                "terminal action is not available in the current Task lifecycle"
            )
        if proposal.disposition in {
            TerminalDisposition.FAILED,
            TerminalDisposition.BLOCKED,
        }:
            return
        if unresolved_consultation_facts(state, lifecycle):
            raise B05ProposalError(
                "terminal action is not available while a consultation is unresolved"
            )

        allocated_children = sum(
            len(item.body.continuation.child_allocations)
            for item in state.decoded_events
            if isinstance(item.body, ProgressCommittedEventData)
        )
        if allocated_children > len(lifecycle.child_assignments):
            raise B05ProposalError(
                "terminal action is not available while a Child assignment is being published"
            )
        latest_tools: dict[str, StepExecutionCursor] = {}
        for item in state.decoded_events:
            if not isinstance(item.body, StepCursorEventData):
                continue
            cursor = item.body.cursor
            if cursor.kind in {
                CursorKind.TOOL_INTENT,
                CursorKind.TOOL_COMPLETED,
                CursorKind.TOOL_OUTCOME_UNKNOWN,
            }:
                previous = latest_tools.get(cursor.attempt_id)
                if previous is None or cursor.cursor_revision > previous.cursor_revision:
                    latest_tools[cursor.attempt_id] = cursor
        if any(
            cursor.kind is CursorKind.TOOL_INTENT
            for cursor in latest_tools.values()
        ) or any(
            item.kind == "tool"
            for item in lifecycle.open_effect_start_authorizations
        ):
            raise B05ProposalError(
                "terminal action is not available while a tool action is unsettled"
            )

    def _read_open_dispatch_authority(
        self,
        *,
        execution_id: str,
        plan_item_id: str,
        lifecycle: LifecycleView,
    ) -> ProviderDispatchAuthoritySnapshot | None:
        """Pin one open provider Attempt from one B05 fold and one B04 view."""

        if lifecycle.execution_id != execution_id:
            return None
        stream = self._reader.read_domain_events(execution_id, event_types=None)
        if (
            stream.execution_id != execution_id
            or stream.head_sequence != lifecycle.head_sequence
            or stream.head_transaction_sha256
            != lifecycle.head_transaction_sha256
            or stream.generation != lifecycle.generation
        ):
            return None
        state = self._codec.fold_read_stream(self._reader, stream)
        prepared_matches = tuple(
            item
            for item in open_prepared_steps(state)
            if item.activation.active_plan_item_id == plan_item_id
        )
        if len(prepared_matches) != 1:
            return None
        prepared = prepared_matches[0]
        intent_matches = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.kind is CursorKind.PROVIDER_INTENT
            and item.body.cursor.step_id == prepared.step.step_id
        )
        if len(intent_matches) != 1:
            return None
        return self._snapshot_from_fold(
            state=state,
            lifecycle=lifecycle,
            execution_id=execution_id,
            step_id=prepared.step.step_id,
            attempt_id=intent_matches[0].attempt_id,
        )

    @staticmethod
    def _snapshot_from_fold(
        *,
        state,
        lifecycle: LifecycleView,
        execution_id: str,
        step_id: str,
        attempt_id: str,
    ) -> ProviderDispatchAuthoritySnapshot:
        require_autonomous_loop_plan(latest_plan_revision(state))
        prepared_matches = tuple(
            item for item in open_prepared_steps(state) if item.step.step_id == step_id
        )
        if len(prepared_matches) != 1:
            raise ProviderRuntimeConflictError(
                "provider Attempt lacks one durable open prepared Step"
            )
        intent_matches = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.kind is CursorKind.PROVIDER_INTENT
            and item.body.cursor.step_id == step_id
            and item.body.cursor.attempt_id == attempt_id
        )
        if len(intent_matches) != 1:
            raise ProviderRuntimeConflictError(
                "provider Attempt lacks one durable provider intent"
            )
        receipt_matches = tuple(
            item
            for item in lifecycle.effect_start_receipts
            if item.authority_ref == B05_PROVIDER_EFFECT_AUTHORITY_REF
            and item.kind == "provider"
            and item.task_execution_id == execution_id
            and item.idempotency_key == attempt_id
        )
        if len(receipt_matches) > 1:
            raise ProviderRuntimeConflictError(
                "provider Attempt has multiple durable B04 effect-start receipts"
            )
        return ProviderDispatchAuthoritySnapshot(
            prepared=prepared_matches[0],
            provider_intent=intent_matches[0],
            effect_start_receipt=(receipt_matches[0] if receipt_matches else None),
        )


class ProviderAttemptClaimedFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    provider_request_sha256: str = Field(pattern=SHA256_PATTERN)
    frozen_snapshot_sha256: str = Field(pattern=SHA256_PATTERN)
    route_sha256: str = Field(pattern=SHA256_PATTERN)
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)
    credential_generation: int = Field(ge=0)
    prompt_artifact: ArtifactRef
    effect_claim_sha256: str = Field(pattern=SHA256_PATTERN)
    effect_sink_claim_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    job_id: str = Field(min_length=1, max_length=128)
    job_step_id: str = Field(min_length=1, max_length=128)
    job_request_sha256: str = Field(pattern=SHA256_PATTERN)
    claimed_at_unix_ms: int = Field(ge=0)


class ProviderPhysicalStartFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    physical_started_at_unix_ms: int = Field(ge=0)


class ProviderDispatchAcceptedFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    route_definition_fingerprint: str = Field(pattern=SHA256_PATTERN)
    accepted_at_unix_ms: int = Field(ge=0)


_CORRECTABLE_OUTPUT_FAILURE_CATEGORIES = frozenset(
    {
        "json_syntax",
        "schema_validation",
        "canonical_explicitness",
        "wire_validation",
        "proposal_authority",
        "action_unavailable",
    }
)
_SAFE_CORRECTION_CATEGORY = {
    "json_syntax": "json_syntax",
    "schema_validation": "schema_validation",
    "canonical_explicitness": "schema_validation",
    "wire_validation": "schema_validation",
    "proposal_authority": "proposal_authority",
    "action_unavailable": "action_unavailable",
}
_PROTOCOL_REPAIR_INSTRUCTIONS: dict[str, str] = {
    "json_syntax": "Return one valid JSON object only.",
    "schema_validation": (
        "Return exactly the root keys kind and proposal. Apply each schema correction "
        "below, then recheck the model-writable shapes in the system instruction."
    ),
    "proposal_authority": (
        "Use only actions, tools, evidence, models, and capabilities disclosed by "
        "the current task state. Child allocations are optional. Never repeat a "
        "Child candidate_ref already allocated by this Task; omit child_allocations "
        "when no new delegation is needed."
    ),
    "action_unavailable": (
        "The requested terminal action is not available at the current ledger head. "
        "Return progress while a tool effect, consultation, or Child assignment "
        "publication transaction is unfinished."
    ),
}


def _json_syntax_repair_detail(text: str) -> str | None:
    """Return the standard parser location for the model's rejected JSON."""

    try:
        json.loads(text)
    except json.JSONDecodeError as error:
        return (
            f"JSON parser error at line {error.lineno}, column {error.colno}: "
            f"{error.msg}."
        )
    return None


class ProviderProtocolRejectedFact(WorkbenchV2Contract):
    """One completed physical response rejected by the Workbench protocol."""

    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    physical_request_ordinal: int = Field(ge=0)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    failure_category: Literal[
        "json_syntax",
        "schema_validation",
        "proposal_authority",
        "action_unavailable",
    ]
    repair_instruction: str = Field(min_length=1, max_length=256)
    field_hints: tuple[str, ...] = Field(default=(), max_length=8)
    assistant_text: str = Field(min_length=1)
    rejected_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_repair_instruction(self) -> Self:
        expected = _PROTOCOL_REPAIR_INSTRUCTIONS[self.failure_category]
        if (
            self.repair_instruction != expected
            or len(set(self.field_hints)) != len(self.field_hints)
            or any(
                len(field) > 512
                or re.fullmatch(r"[A-Za-z0-9_.:@/+;,=\-]{1,512}", field) is None
                for field in self.field_hints
            )
        ):
            raise ValueError("provider protocol repair instruction is not canonical")
        return self


class ProviderCorrectionIntentFact(WorkbenchV2Contract):
    """Durable identity for one correction request, committed before dispatch."""

    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    correction_ordinal: int = Field(ge=1)
    predecessor_rejection_sha256: str = Field(pattern=SHA256_PATTERN)
    job_id: str = Field(min_length=1, max_length=128)
    job_step_id: str = Field(min_length=1, max_length=128)
    job_request_sha256: str = Field(pattern=SHA256_PATTERN)
    requested_at_unix_ms: int = Field(ge=0)


class ProviderCorrectionPhysicalStartFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    correction_ordinal: int = Field(ge=1)
    correction_intent_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    physical_started_at_unix_ms: int = Field(ge=0)


class ProviderCorrectionDispatchAcceptedFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    correction_ordinal: int = Field(ge=1)
    correction_intent_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    route_definition_fingerprint: str = Field(pattern=SHA256_PATTERN)
    accepted_at_unix_ms: int = Field(ge=0)


@dataclass(frozen=True, slots=True)
class _AcceptedManagedProviderOutput:
    payload: ManagedProviderWirePayload
    canonical: Mapping[str, JsonValue] = field(init=False)

    def __post_init__(self) -> None:
        if (
            type(self.payload) not in (_ProgressWirePayload, _TerminalWirePayload, _ConsultationWirePayload)
            or not _is_runtime_accepted_contract(self.payload)
            or "_canonical_payload" not in self.payload.__dict__
        ):
            raise ValueError("provider output requires an accepted managed payload")
        object.__setattr__(self, "canonical", _freeze_json_containers({
            "data": _accepted_payload_json(self.payload),
            "artifacts": [],
        }))


def _accept_owned_provider_output(value: Any, handler: Any) -> Any:
    if type(value) is _AcceptedManagedProviderOutput:
        return value.canonical
    return handler(value)


class ProviderCanonicalResultEnvelope(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    provider_request_sha256: str = Field(pattern=SHA256_PATTERN)
    prompt_sha256: str = Field(pattern=SHA256_PATTERN)
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)
    outcome_kind: Literal["succeeded", "failed", "cancelled"]
    provider_output: Annotated[
        dict[str, JsonValue] | None, WrapValidator(_accept_owned_provider_output),
    ] = None
    failure: ProviderFailureReceipt | None = None
    completed_at_unix_ms: int = Field(ge=0)
    envelope_sha256: str = Field(pattern=SHA256_PATTERN)

    @classmethod
    def create(
        cls,
        *,
        identity: ProviderAttemptIdentity,
        provider_request_sha256: str,
        prompt_sha256: str,
        private_route_fingerprint: str,
        outcome_kind: Literal["succeeded", "failed", "cancelled"],
        provider_output: Mapping[str, JsonValue] | _AcceptedManagedProviderOutput | None,
        failure: ProviderFailureReceipt | None,
        completed_at_unix_ms: int,
    ) -> Self:
        accepted_output = provider_output if type(provider_output) is _AcceptedManagedProviderOutput else None
        persisted_provider_output = None
        if outcome_kind == ProviderOutcomeKind.SUCCEEDED.value and provider_output is not None:
            if accepted_output is not None:
                persisted_provider_output = accepted_output
            else:
                persisted_provider_output = {
                    key: value
                    for key, value in provider_output.items()
                    if key != "usage"
                }
        values: dict[str, Any] = {
            "schema_version": PROVIDER_ATTEMPT_SCHEMA_VERSION,
            "identity": identity,
            "provider_request_sha256": provider_request_sha256,
            "prompt_sha256": prompt_sha256,
            "private_route_fingerprint": private_route_fingerprint,
            "outcome_kind": outcome_kind,
            "provider_output": persisted_provider_output,
            "failure": failure,
            "completed_at_unix_ms": completed_at_unix_ms,
        }
        envelope = create_with_digests(cls, digest_fields=("envelope_sha256",), **values)
        if accepted_output is not None and envelope.outcome_kind == "succeeded":
            object.__setattr__(envelope, "_accepted_managed_payload", (
                envelope.provider_output, accepted_output.payload,
            ))
        return envelope

    def accepted_managed_payload(self) -> ManagedProviderWirePayload:
        accepted = self.__dict__.get("_accepted_managed_payload")
        if (
            _is_runtime_accepted_contract(self) and isinstance(accepted, tuple)
            and accepted[0] is self.provider_output
            and _is_runtime_accepted_contract(accepted[1])
        ):
            return accepted[1]
        if self.outcome_kind != "succeeded" or self.provider_output is None:
            raise ValueError("provider result has no accepted proposal")
        payload = _accept_canonical_payload(_thaw_json_containers(self.provider_output["data"]))
        if _is_runtime_accepted_contract(self):
            object.__setattr__(self, "_accepted_managed_payload", (self.provider_output, payload))
        return payload

    @model_validator(mode="after")
    def validate_envelope(self, info: ValidationInfo) -> Self:
        succeeded = self.outcome_kind == ProviderOutcomeKind.SUCCEEDED.value
        if succeeded and self.provider_output is None:
            raise ValueError("provider result success/output facts conflict")
        if not succeeded and self.provider_output is not None:
            usage = self.provider_output.get("usage")
            if (
                self.outcome_kind != ProviderOutcomeKind.FAILED.value
                or set(self.provider_output) != {"usage"}
                or not isinstance(usage, Mapping)
                or not usage
                or set(usage) - _LEGACY_FAILURE_USAGE_KEYS
                or any(_known_nonnegative_int(value) is None for value in usage.values())
            ):
                raise ValueError("failed provider output may contain only measured usage")
        if succeeded == (self.failure is not None):
            raise ValueError("provider result failure facts conflict")
        unsigned = self.model_dump(mode="json", exclude={"envelope_sha256"})
        set_or_check_digest(
            self, info, "envelope_sha256", canonical_sha256(unsigned),
            "provider canonical result envelope digest conflicts",
        )
        return self


class ProviderResultDurableFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    physical_start_fact_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    dispatch_accepted_fact_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    result_artifact: ArtifactRef
    outcome_kind: Literal["succeeded", "failed", "cancelled"]
    failure: ProviderFailureReceipt | None = None
    result_durable_at_unix_ms: int = Field(ge=0)
    projection_bundle: ProjectedArtifactBundle | None = None

    @model_serializer(mode="wrap")
    def serialize_legacy_shape(self, handler):
        payload = handler(self)
        if self.projection_bundle is None:
            payload.pop("projection_bundle", None)
        return payload

    @model_validator(mode="after")
    def validate_result_state(self) -> Self:
        if (self.outcome_kind == ProviderOutcomeKind.SUCCEEDED.value) == (
            self.failure is not None
        ):
            raise ValueError("provider durable result failure facts conflict")
        if (self.physical_start_fact_sha256 is None) != (
            self.dispatch_accepted_fact_sha256 is None
        ):
            raise ValueError("provider durable result dispatch facts are partial")
        bundle = self.projection_bundle
        if bundle is not None and (
            self.outcome_kind != ProviderOutcomeKind.SUCCEEDED.value
            or bundle.descriptor.artifact != self.result_artifact
            or bundle.descriptor.execution_id != self.identity.execution_id
            or bundle.descriptor.call_ref != self.identity.step_id
            or bundle.descriptor.attempt_ref != self.identity.attempt_id
            or bundle.descriptor.source_kind is not ArtifactSourceKind.PROVIDER_RESULT
            or bundle.descriptor.terminal_state is not ArtifactTerminalState.SUCCEEDED
        ):
            raise ValueError("provider durable projection has foreign result authority")
        return self


class ProviderAttemptTerminalReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    identity: ProviderAttemptIdentity
    provider_request_sha256: str = Field(pattern=SHA256_PATTERN)
    effect_claim_sha256: str = Field(pattern=SHA256_PATTERN)
    state: Literal["completed", "outcome_unknown"]
    outcome_kind: ProviderOutcomeKind
    result_artifact: ArtifactRef | None = None
    failure: ProviderFailureReceipt | None = None
    result_durable_fact_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    physical_start_fact_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    terminal_at_unix_ms: int = Field(ge=0)
    receipt_sha256: str = Field(pattern=SHA256_PATTERN)

    @classmethod
    def create(
        cls,
        *,
        receipt_ref: str,
        identity: ProviderAttemptIdentity,
        provider_request_sha256: str,
        effect_claim_sha256: str,
        state: Literal["completed", "outcome_unknown"],
        outcome_kind: ProviderOutcomeKind,
        result_artifact: ArtifactRef | None,
        failure: ProviderFailureReceipt | None,
        result_durable_fact_sha256: str | None,
        physical_start_fact_sha256: str | None,
        terminal_at_unix_ms: int,
    ) -> Self:
        values: dict[str, Any] = {
            "schema_version": PROVIDER_ATTEMPT_SCHEMA_VERSION,
            "receipt_ref": receipt_ref,
            "identity": identity,
            "provider_request_sha256": provider_request_sha256,
            "effect_claim_sha256": effect_claim_sha256,
            "state": state,
            "outcome_kind": outcome_kind,
            "result_artifact": result_artifact,
            "failure": failure,
            "result_durable_fact_sha256": result_durable_fact_sha256,
            "physical_start_fact_sha256": physical_start_fact_sha256,
            "terminal_at_unix_ms": terminal_at_unix_ms,
        }
        return create_with_digests(
            cls, digest_fields=("receipt_sha256",), **values,
        )

    @model_validator(mode="after")
    def validate_terminal(self, info: ValidationInfo) -> Self:
        known = self.state == "completed"
        if known != (self.result_artifact is not None):
            raise ValueError("provider terminal known/result facts conflict")
        if known != (self.result_durable_fact_sha256 is not None):
            raise ValueError("provider terminal durable-result facts conflict")
        if known != (self.outcome_kind is not ProviderOutcomeKind.OUTCOME_UNKNOWN):
            raise ValueError("provider terminal outcome kind conflicts")
        if not known and self.physical_start_fact_sha256 is None:
            raise ValueError(
                "unknown provider terminal requires a physical-start binding"
            )
        if self.outcome_kind is ProviderOutcomeKind.SUCCEEDED:
            if self.failure is not None:
                raise ValueError("successful provider terminal cannot carry failure")
        elif known and self.failure is None:
            raise ValueError("known non-success provider terminal requires failure")
        elif not known and self.failure is not None:
            raise ValueError("unknown provider terminal cannot invent a failure")
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        set_or_check_digest(
            self, info, "receipt_sha256", canonical_sha256(unsigned),
            "provider terminal receipt digest conflicts",
        )
        return self


@dataclass(frozen=True, slots=True)
class _ProviderAttemptState:
    identity: ProviderAttemptIdentity
    claimed: ProviderAttemptClaimedFact | None = None
    physical_start: ProviderPhysicalStartFact | None = None
    dispatch_accepted: ProviderDispatchAcceptedFact | None = None
    protocol_rejections: tuple[ProviderProtocolRejectedFact, ...] = ()
    correction_intents: tuple[ProviderCorrectionIntentFact, ...] = ()
    correction_physical_starts: tuple[
        ProviderCorrectionPhysicalStartFact, ...
    ] = ()
    correction_dispatch_acceptances: tuple[
        ProviderCorrectionDispatchAcceptedFact, ...
    ] = ()
    result_durable: ProviderResultDurableFact | None = None
    terminal: ProviderAttemptTerminalReceipt | None = None

    @property
    def phase(self) -> ProviderAttemptPhase:
        if self.terminal is not None:
            return ProviderAttemptPhase.TERMINAL
        if self.result_durable is not None:
            return ProviderAttemptPhase.RESULT_DURABLE
        if self.dispatch_accepted is not None:
            return ProviderAttemptPhase.DISPATCH_ACCEPTED
        if self.physical_start is not None:
            return ProviderAttemptPhase.PHYSICAL_STARTED
        if self.claimed is not None:
            return ProviderAttemptPhase.CLAIMED
        return ProviderAttemptPhase.NOT_STARTED


class ProviderAttemptInspection(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    phase: ProviderAttemptPhase
    result_artifact: ArtifactRef | None = None
    terminal_receipt: ProviderAttemptTerminalReceipt | None = None


class ProviderTranscriptFact(WorkbenchV2Contract):
    """Safe provider-attempt metadata for the read-only Workbench transcript."""

    kind: Literal[
        "claimed",
        "physical_started",
        "dispatch_accepted",
        "protocol_rejected",
        "correction_intent",
        "correction_physical_started",
        "correction_dispatch_accepted",
        "result_durable",
        "terminal",
    ]
    source_sequence: int = Field(ge=1)
    occurred_at_unix_ms: int = Field(ge=0)
    status: str = Field(pattern=r"^[a-z][a-z0-9_]{0,63}$")
    correction_ordinal: int | None = Field(default=None, ge=1)
    failure_category: str | None = Field(default=None, max_length=64)
    repair_instruction: str | None = Field(default=None, max_length=256)
    field_hints: tuple[str, ...] = Field(default=(), max_length=8)
    outcome_kind: ProviderOutcomeKind | None = None
    failure_class: ProviderFailureClass | None = None
    failure_code: str | None = Field(default=None, max_length=128)
    retryable: bool | None = None

    @model_validator(mode="after")
    def validate_safe_shape(self) -> "ProviderTranscriptFact":
        protocol = self.kind == "protocol_rejected"
        failure = self.failure_class is not None
        if protocol != (
            self.failure_category is not None and self.repair_instruction is not None
        ):
            raise ValueError("provider transcript protocol fields are inconsistent")
        if not protocol and self.field_hints:
            raise ValueError("provider transcript field hints require a rejection")
        correction = self.kind.startswith("correction_")
        if correction != (self.correction_ordinal is not None):
            raise ValueError("provider transcript correction ordinal is inconsistent")
        if failure != (self.failure_code is not None and self.retryable is not None):
            raise ValueError("provider transcript failure fields are inconsistent")
        if self.kind not in {"result_durable", "terminal"} and (
            self.outcome_kind is not None or failure
        ):
            raise ValueError("provider transcript outcome fields are misplaced")
        return self


_FACT_TYPES: dict[str, type[WorkbenchV2Contract]] = {
    _ATTEMPT_CLAIMED_EVENT: ProviderAttemptClaimedFact,
    _PHYSICAL_STARTED_EVENT: ProviderPhysicalStartFact,
    _DISPATCH_ACCEPTED_EVENT: ProviderDispatchAcceptedFact,
    _PROTOCOL_REJECTED_EVENT: ProviderProtocolRejectedFact,
    _CORRECTION_INTENT_EVENT: ProviderCorrectionIntentFact,
    _CORRECTION_PHYSICAL_STARTED_EVENT: ProviderCorrectionPhysicalStartFact,
    _CORRECTION_DISPATCH_ACCEPTED_EVENT: (
        ProviderCorrectionDispatchAcceptedFact
    ),
    _RESULT_DURABLE_EVENT: ProviderResultDurableFact,
    _TERMINAL_EVENT: ProviderAttemptTerminalReceipt,
}


class _ProviderAttemptStore:
    """One immutable B03 ledger per exact execution/Step/Attempt identity."""

    def __init__(self, task_store: TaskExecutionStore) -> None:
        self.data_root = task_store.data_root
        self._task_store = task_store
        self._root = self.data_root / "v2_provider_attempts"
        self._attempts_root = self._root / "attempts"
        self._locks_root = self._root / ".locks"
        self._dispatch_locks_root = self._root / ".dispatch_locks"
        self._startup_context = threading.local()
        task_lock_root = self.data_root / "task_state_v2" / ".locks"
        with _PinnedDirectoryAuthority(
            (
                self._root,
                self._attempts_root,
                self._locks_root,
                self._dispatch_locks_root,
                task_lock_root,
            ),
            create=True,
        ):
            pass
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            task_lock_root,
            authority_paths=(
                self._root,
                self._attempts_root,
                self._locks_root,
                self._dispatch_locks_root,
            ),
        )
        self._startup_gate.initialize_empty_root()

    def _storage_authority(self) -> _PinnedDirectoryAuthority:
        return _PinnedDirectoryAuthority(
            (
                self.data_root,
                self._root,
                self._attempts_root,
                self._locks_root,
                self._dispatch_locks_root,
            ),
            create=True,
        )

    def _ledger(self, identity: ProviderAttemptIdentity) -> ImmutableJsonLedger:
        return ImmutableJsonLedger(
            self._attempts_root / identity.identity_sha256,
            ledger_id=f"provider-attempt:{identity.identity_sha256}",
            ledger_kind=PROVIDER_ATTEMPT_LEDGER_KIND,
            writer_lock_path=self._locks_root / f"{identity.identity_sha256}.lock",
            trusted_runtime_root=self.data_root,
        )

    @contextmanager
    def dispatch_guard(self, identity: ProviderAttemptIdentity):
        with self._operation_fence(identity):
            with _CrossProcessFileLock(
                self._dispatch_locks_root / f"{identity.identity_sha256}.lock"
            ):
                yield

    def _active_startup_binding(
        self,
    ) -> tuple[ProviderAttemptIdentity, str] | None:
        value = getattr(self._startup_context, "binding", None)
        if (
            type(value) is tuple
            and len(value) == 2
            and type(value[0]) is ProviderAttemptIdentity
            and isinstance(value[1], str)
        ):
            return value
        return None

    @contextmanager
    def _operation_fence(self, identity: ProviderAttemptIdentity):
        startup = self._active_startup_binding()
        if startup is not None:
            if startup[0] != identity:
                raise ProviderRuntimeBindingError(
                    "provider startup recovery crossed its exact Attempt"
                )
            with self._storage_authority():
                yield
            return
        with self._startup_gate.fresh_runtime_fence(), self._storage_authority():
            yield

    @contextmanager
    def startup_recovery_guard(
        self,
        identity: ProviderAttemptIdentity,
        *,
        source_head_sha256: str,
    ):
        if self._active_startup_binding() is not None:
            raise ProviderRuntimeBindingError(
                "provider startup recovery cannot be nested"
            )
        with self._startup_gate.recovery_mutation_fence(
            operation="provider.attempt.recover",
            target_ref=identity.identity_sha256,
            source_head_sha256=source_head_sha256,
        ), self._storage_authority(), _CrossProcessFileLock(
            self._dispatch_locks_root / f"{identity.identity_sha256}.lock"
        ):
            self._startup_context.binding = (identity, source_head_sha256)
            try:
                yield
            finally:
                del self._startup_context.binding

    def read_for_startup(
        self,
        identity: ProviderAttemptIdentity,
    ) -> _ProviderAttemptState:
        """Read-only inventory path while the same-root startup lease is held."""

        with self._storage_authority():
            return self._read_fenced(identity)

    def read(self, identity: ProviderAttemptIdentity) -> _ProviderAttemptState:
        with self._operation_fence(identity):
            return self._read_fenced(identity)

    def _read_fenced(
        self,
        identity: ProviderAttemptIdentity,
    ) -> _ProviderAttemptState:
        ledger = self._ledger(identity)
        transactions = ledger._try_live_transactions()
        if transactions is None:
            try:
                ledger.root.lstat()
            except FileNotFoundError:
                # An observation must not create an ownerless auxiliary ledger.
                return _ProviderAttemptState(identity=identity)
            try:
                transactions = ledger.read_transactions()
            except StoreError as exc:
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt ledger cannot be recovered"
                ) from exc
        return self._cached_state(self._task_store, identity, transactions)

    @staticmethod
    def _cached_state(
        task_store: TaskExecutionStore,
        identity: ProviderAttemptIdentity,
        transactions: tuple[LedgerTransaction, ...],
        *,
        accepted_state: _ProviderAttemptState | None = None,
    ) -> _ProviderAttemptState:
        head = transactions[-1] if transactions else None
        key = (
            (head.sequence, head.transaction_sha256, head.generation)
            if head is not None else (0, None, 0)
        )
        return task_store._cached_live_value(
            identity.execution_id, f"provider-runtime-state:{identity.identity_sha256}",
            key,
            lambda: accepted_state if accepted_state is not None else (
                _ProviderAttemptStore._fold_transactions(identity, transactions)
            ),
            replace_namespace=True,
        )

    @staticmethod
    def read_existing(
        task_store: TaskExecutionStore, identity: ProviderAttemptIdentity,
    ) -> _ProviderAttemptState:
        root = task_store.data_root / "v2_provider_attempts"
        attempt_root = root / "attempts" / identity.identity_sha256
        ledger = ImmutableJsonLedger(
            attempt_root,
            ledger_id=f"provider-attempt:{identity.identity_sha256}",
            ledger_kind=PROVIDER_ATTEMPT_LEDGER_KIND,
            writer_lock_path=root / ".locks" / f"{identity.identity_sha256}.lock",
            trusted_runtime_root=task_store.data_root,
        )
        transactions = ledger._try_live_transactions()
        if transactions is None:
            # A cold observation validates the terminal ledger without creating or repairing it.
            with _PinnedDirectoryAuthority(
                (root, attempt_root, ledger.ledger_root), create=False,
            ) as paths:
                report, transactions = ledger._recover_readonly(
                    ledger_authority=paths,
                )
                if report.quarantined_tail_files:
                    raise ProviderRuntimeCorruptionError("provider projection found an invalid ledger tail")
        state = _ProviderAttemptStore._cached_state(task_store, identity, transactions)
        if state.terminal is None:
            raise ProviderRuntimeCorruptionError("provider projection Attempt is not terminal")
        return state

    @staticmethod
    def read_known_transactions_readonly(
        task_store: TaskExecutionStore, identity: ProviderAttemptIdentity,
    ) -> tuple:
        """Read one B05-bound Attempt without creating or repairing its ledger."""

        root = task_store.data_root / "v2_provider_attempts"
        attempt_root = root / "attempts" / identity.identity_sha256
        ledger = ImmutableJsonLedger(
            attempt_root,
            ledger_id=f"provider-attempt:{identity.identity_sha256}",
            ledger_kind=PROVIDER_ATTEMPT_LEDGER_KIND,
            writer_lock_path=root / ".locks" / f"{identity.identity_sha256}.lock",
            trusted_runtime_root=task_store.data_root,
        )
        transactions = ledger._try_live_transactions()
        if transactions is not None:
            return transactions
        try:
            attempt_root.lstat()
        except FileNotFoundError:
            return ()
        with _PinnedDirectoryAuthority(
            (root, attempt_root, ledger.ledger_root), create=False,
        ) as paths:
            report, transactions = ledger._recover_readonly(
                ledger_authority=paths,
            )
            if report.quarantined_tail_files:
                raise ProviderRuntimeCorruptionError(
                    "provider transcript found an invalid ledger tail"
                )
        return transactions

    @staticmethod
    def _fold_transactions(identity: ProviderAttemptIdentity, transactions) -> _ProviderAttemptState:
        state = _ProviderAttemptState(identity=identity)
        for transaction in transactions:
            if (
                transaction.ledger_kind != PROVIDER_ATTEMPT_LEDGER_KIND
                or len(transaction.events) != 1
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt transaction shape is invalid"
                )
            event = transaction.events[0]
            fact_type = _FACT_TYPES.get(event.event_type)
            if fact_type is None:
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt ledger contains an unknown fact"
                )
            try:
                accepted_fact = accepted_domain_payload(event, ("provider.attempt", fact_type))
                fact = (
                    accepted_fact.body if accepted_fact is not None
                    else fact_type.model_validate_json(canonical_json_bytes(event.payload))
                )
            except ValueError as exc:
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt fact is invalid"
                ) from exc
            if getattr(fact, "identity") != identity:
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt ledger contains a foreign identity"
                )
            state = _ProviderAttemptStore._advance(state, event.event_type, fact)
        return state

    @staticmethod
    def _advance(
        state: _ProviderAttemptState,
        event_type: str,
        fact: WorkbenchV2Contract,
    ) -> _ProviderAttemptState:
        claimed = state.claimed
        physical = state.physical_start
        accepted = state.dispatch_accepted
        rejections = state.protocol_rejections
        correction_intents = state.correction_intents
        correction_starts = state.correction_physical_starts
        correction_acceptances = state.correction_dispatch_acceptances
        result = state.result_durable
        terminal = state.terminal
        if event_type == _ATTEMPT_CLAIMED_EVENT:
            if state.phase is not ProviderAttemptPhase.NOT_STARTED:
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt has multiple claimed facts"
                )
            if not isinstance(fact, ProviderAttemptClaimedFact):
                raise ProviderRuntimeCorruptionError(
                    "provider claimed fact has the wrong type"
                )
            claimed = fact
        elif event_type == _PHYSICAL_STARTED_EVENT:
            if state.phase is not ProviderAttemptPhase.CLAIMED or claimed is None:
                raise ProviderRuntimeCorruptionError(
                    "provider physical start lacks its claimed predecessor"
                )
            if not isinstance(fact, ProviderPhysicalStartFact):
                raise ProviderRuntimeCorruptionError(
                    "provider physical-start fact has the wrong type"
                )
            if fact.claimed_fact_sha256 != canonical_sha256(claimed):
                raise ProviderRuntimeCorruptionError(
                    "provider physical start claimed binding is corrupt"
                )
            physical = fact
        elif event_type == _DISPATCH_ACCEPTED_EVENT:
            if (
                state.phase is not ProviderAttemptPhase.PHYSICAL_STARTED
                or claimed is None
                or physical is None
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider dispatch acceptance lacks physical start"
                )
            if not isinstance(fact, ProviderDispatchAcceptedFact):
                raise ProviderRuntimeCorruptionError(
                    "provider dispatch-accepted fact has the wrong type"
                )
            if fact.claimed_fact_sha256 != canonical_sha256(
                claimed
            ) or fact.physical_start_fact_sha256 != canonical_sha256(physical):
                raise ProviderRuntimeCorruptionError(
                    "provider dispatch acceptance binding is corrupt"
                )
            accepted = fact
        elif event_type == _PROTOCOL_REJECTED_EVENT:
            if (
                state.phase is not ProviderAttemptPhase.DISPATCH_ACCEPTED
                or claimed is None
                or accepted is None
                or not isinstance(fact, ProviderProtocolRejectedFact)
                or fact.physical_request_ordinal != len(rejections)
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider protocol rejection has an invalid predecessor"
                )
            ordinal = fact.physical_request_ordinal
            if ordinal == 0:
                if correction_intents or fact.request_sha256 != claimed.job_request_sha256:
                    raise ProviderRuntimeCorruptionError(
                        "initial provider protocol rejection binding is corrupt"
                    )
            else:
                if (
                    len(correction_acceptances) != ordinal
                    or len(correction_intents) != ordinal
                    or len(correction_starts) != ordinal
                    or fact.request_sha256
                    != correction_intents[ordinal - 1].job_request_sha256
                ):
                    raise ProviderRuntimeCorruptionError(
                        "provider correction rejection binding is corrupt"
                    )
            rejections = (*rejections, fact)
        elif event_type == _CORRECTION_INTENT_EVENT:
            if (
                state.phase is not ProviderAttemptPhase.DISPATCH_ACCEPTED
                or not isinstance(fact, ProviderCorrectionIntentFact)
                or fact.correction_ordinal != len(correction_intents) + 1
                or len(rejections) != fact.correction_ordinal
                or len(correction_starts) != len(correction_intents)
                or len(correction_acceptances) != len(correction_intents)
                or fact.predecessor_rejection_sha256
                != canonical_sha256(rejections[-1])
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider correction intent has an invalid predecessor"
                )
            correction_intents = (*correction_intents, fact)
        elif event_type == _CORRECTION_PHYSICAL_STARTED_EVENT:
            if (
                state.phase is not ProviderAttemptPhase.DISPATCH_ACCEPTED
                or not isinstance(fact, ProviderCorrectionPhysicalStartFact)
                or fact.correction_ordinal != len(correction_starts) + 1
                or len(correction_intents) != fact.correction_ordinal
                or len(correction_acceptances) != len(correction_starts)
                or fact.correction_intent_sha256
                != canonical_sha256(correction_intents[-1])
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider correction physical start has an invalid predecessor"
                )
            correction_starts = (*correction_starts, fact)
        elif event_type == _CORRECTION_DISPATCH_ACCEPTED_EVENT:
            if (
                state.phase is not ProviderAttemptPhase.DISPATCH_ACCEPTED
                or not isinstance(fact, ProviderCorrectionDispatchAcceptedFact)
                or fact.correction_ordinal != len(correction_acceptances) + 1
                or len(correction_starts) != fact.correction_ordinal
                or len(correction_intents) != fact.correction_ordinal
                or fact.correction_intent_sha256
                != canonical_sha256(correction_intents[-1])
                or fact.physical_start_fact_sha256
                != canonical_sha256(correction_starts[-1])
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider correction dispatch acceptance has an invalid predecessor"
                )
            correction_acceptances = (*correction_acceptances, fact)
        elif event_type == _RESULT_DURABLE_EVENT:
            if (
                state.phase
                not in {
                    ProviderAttemptPhase.CLAIMED,
                    ProviderAttemptPhase.DISPATCH_ACCEPTED,
                }
                or claimed is None
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider durable result has an invalid predecessor"
                )
            if not isinstance(fact, ProviderResultDurableFact):
                raise ProviderRuntimeCorruptionError(
                    "provider durable-result fact has the wrong type"
                )
            if fact.claimed_fact_sha256 != canonical_sha256(claimed):
                raise ProviderRuntimeCorruptionError(
                    "provider durable result claimed binding is corrupt"
                )
            if state.phase is ProviderAttemptPhase.DISPATCH_ACCEPTED:
                if (
                    physical is None
                    or accepted is None
                    or fact.physical_start_fact_sha256 != canonical_sha256(physical)
                    or fact.dispatch_accepted_fact_sha256 != canonical_sha256(accepted)
                ):
                    raise ProviderRuntimeCorruptionError(
                        "provider durable result dispatch binding is corrupt"
                    )
            elif (
                fact.physical_start_fact_sha256 is not None
                or fact.dispatch_accepted_fact_sha256 is not None
            ):
                raise ProviderRuntimeCorruptionError(
                    "pre-dispatch provider result invented dispatch facts"
                )
            result = fact
        elif event_type == _TERMINAL_EVENT:
            if (
                state.phase
                not in {
                    ProviderAttemptPhase.PHYSICAL_STARTED,
                    ProviderAttemptPhase.DISPATCH_ACCEPTED,
                    ProviderAttemptPhase.RESULT_DURABLE,
                }
                or claimed is None
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider terminal receipt has an invalid predecessor"
                )
            if not isinstance(fact, ProviderAttemptTerminalReceipt):
                raise ProviderRuntimeCorruptionError(
                    "provider terminal fact has the wrong type"
                )
            if (
                fact.provider_request_sha256 != claimed.provider_request_sha256
                or fact.effect_claim_sha256 != claimed.effect_claim_sha256
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider terminal receipt immutable binding is corrupt"
                )
            expected_physical_sha256 = (
                canonical_sha256(physical) if physical is not None else None
            )
            if fact.physical_start_fact_sha256 != expected_physical_sha256:
                raise ProviderRuntimeCorruptionError(
                    "provider terminal physical-start binding is corrupt"
                )
            if result is None:
                if fact.state != "outcome_unknown" or physical is None:
                    raise ProviderRuntimeCorruptionError(
                        "provider terminal lost its durable result"
                    )
            elif (
                fact.result_durable_fact_sha256 != canonical_sha256(result)
                or fact.result_artifact != result.result_artifact
                or fact.outcome_kind.value != result.outcome_kind
                or fact.failure != result.failure
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider terminal result binding is corrupt"
                )
            terminal = fact
        else:  # pragma: no cover - guarded by the fact registry
            raise ProviderRuntimeCorruptionError("unknown provider Attempt event")
        return _ProviderAttemptState(
            identity=state.identity,
            claimed=claimed,
            physical_start=physical,
            dispatch_accepted=accepted,
            protocol_rejections=rejections,
            correction_intents=correction_intents,
            correction_physical_starts=correction_starts,
            correction_dispatch_acceptances=correction_acceptances,
            result_durable=result,
            terminal=terminal,
        )

    def append(
        self,
        identity: ProviderAttemptIdentity,
        *,
        event_type: str,
        fact: WorkbenchV2Contract,
        occurred_at_unix_ms: int,
        artifact_refs: tuple[ArtifactRef, ...] = (),
    ) -> _ProviderAttemptState:
        with self._operation_fence(identity):
            ledger = self._ledger(identity)
            try:
                transactions = ledger.read_transactions()
            except StoreError as exc:
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt ledger cannot be recovered"
                ) from exc
            state = self._cached_state(self._task_store, identity, transactions)
            expected_existing = {
                _ATTEMPT_CLAIMED_EVENT: state.claimed,
                _PHYSICAL_STARTED_EVENT: state.physical_start,
                _DISPATCH_ACCEPTED_EVENT: state.dispatch_accepted,
                _PROTOCOL_REJECTED_EVENT: next(
                    (
                        item
                        for item in state.protocol_rejections
                        if item.physical_request_ordinal
                        == getattr(fact, "physical_request_ordinal", None)
                    ),
                    None,
                ),
                _CORRECTION_INTENT_EVENT: next(
                    (
                        item
                        for item in state.correction_intents
                        if item.correction_ordinal
                        == getattr(fact, "correction_ordinal", None)
                    ),
                    None,
                ),
                _CORRECTION_PHYSICAL_STARTED_EVENT: next(
                    (
                        item
                        for item in state.correction_physical_starts
                        if item.correction_ordinal
                        == getattr(fact, "correction_ordinal", None)
                    ),
                    None,
                ),
                _CORRECTION_DISPATCH_ACCEPTED_EVENT: next(
                    (
                        item
                        for item in state.correction_dispatch_acceptances
                        if item.correction_ordinal
                        == getattr(fact, "correction_ordinal", None)
                    ),
                    None,
                ),
                _RESULT_DURABLE_EVENT: state.result_durable,
                _TERMINAL_EVENT: state.terminal,
            }[event_type]
            if expected_existing is not None:
                if expected_existing != fact:
                    raise ProviderRuntimeConflictError(
                        "provider Attempt fact was replayed with different content"
                    )
                return state
            next_state = self._advance(state, event_type, fact)
            head = transactions[-1] if transactions else None
            sequence = head.sequence if head is not None else 0
            generation = head.generation if head is not None else 0
            repeatable_suffix = ""
            if event_type == _PROTOCOL_REJECTED_EVENT:
                repeatable_suffix = f"-{fact.physical_request_ordinal}"
            elif event_type in {
                _CORRECTION_INTENT_EVENT,
                _CORRECTION_PHYSICAL_STARTED_EVENT,
                _CORRECTION_DISPATCH_ACCEPTED_EVENT,
            }:
                repeatable_suffix = f"-{fact.correction_ordinal}"
            event = LedgerEvent.create(
                event_id=(
                    f"provider-attempt-{identity.identity_sha256[:40]}-"
                    f"{event_type.rsplit('.', 1)[-1]}{repeatable_suffix}"
                ),
                event_type=event_type,
                task_execution_id=identity.execution_id,
                payload=fact.model_dump(mode="json"),
                artifact_refs=artifact_refs,
                occurred_at_unix_ms=occurred_at_unix_ms,
            )
            remember_domain_payload(
                event, lineage=("provider.attempt", type(fact)), envelope=None, body=fact,
            )
            try:
                committed = ledger.commit(
                    (event,),
                    expected_sequence=sequence,
                    expected_generation=generation,
                    new_generation=1 if generation == 0 else None,
                    idempotency_key=(
                        f"provider-attempt-{identity.identity_sha256[:40]}-"
                        f"{event_type.rsplit('.', 1)[-1]}{repeatable_suffix}"
                    ),
                    committed_at_unix_ms=occurred_at_unix_ms,
                )
            except IdempotencyConflictError as exc:
                self._task_store._invalidate_live_task_volatile_state(identity.execution_id)
                raise ProviderRuntimeConflictError(
                    "provider Attempt idempotency binding changed"
                ) from exc
            except LedgerConflictError as exc:
                self._task_store._invalidate_live_task_volatile_state(identity.execution_id)
                raise ProviderRuntimeConflictError(
                    "provider Attempt writer lost its durable fence"
                ) from exc
            except (LedgerCorruptionError, StoreError) as exc:
                self._task_store._invalidate_live_task_volatile_state(identity.execution_id)
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt fact could not be committed"
                ) from exc
            return self._cached_state(
                self._task_store, identity, (*transactions, committed),
                accepted_state=next_state,
            )


class _PromptIntegrityError(ProviderRuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class _RuntimeRoute:
    registration: ProviderRuntimeRouteRegistration
    channel: Any
    model: Any


@dataclass(frozen=True, slots=True)
class _ProviderResultArtifactPort:
    """Forward B07 writes through the existing exact provider recovery fence."""

    store: TaskExecutionStore
    execution_id: str
    startup_write: bool

    def put_artifact(
        self, execution_id: str, content: bytes, *, media_type: str,
    ) -> ArtifactRef:
        if execution_id != self.execution_id:
            raise ProviderRuntimeBindingError("provider artifact crossed its Task")
        write = (
            self.store._put_artifact_startup_gate_held
            if self.startup_write else self.store.put_artifact
        )
        return write(execution_id, content, media_type=media_type)

    def read_artifact(self, execution_id: str, artifact: ArtifactRef) -> bytes:
        if execution_id != self.execution_id:
            raise ProviderRuntimeBindingError("provider artifact crossed its Task")
        return self.store.read_artifact(execution_id, artifact)


class WorkbenchRuntimeProviderAtomicExecutor:
    """Durable v2 Attempt owner around the retained in-memory v1 executor."""

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        runtime: WorkbenchRuntime,
        route_registry: ProviderRuntimeRouteRegistry,
        authority: ProviderDispatchAuthorityPort,
        effect_queue: DurableEffectClaimQueue,
        credential_authority: CredentialGenerationAuthority | None,
        policy: ProviderRuntimePolicy,
        projector_registry: OutputProjectorRegistry | None = None,
        wall_clock_ms: Callable[[], int] | None = None,
        monotonic: Callable[[], float] | None = None,
        sleep: Callable[[float], None] | None = None,
        fault_injector: Callable[[str], None] | None = None,
        _kernel: object | None = None,
        _ticket: object | None = None,
    ) -> None:
        if type(task_store) is not TaskExecutionStore:
            raise ProviderRuntimeBindingError(
                "provider runtime requires the canonical TaskExecutionStore"
            )
        from .kernel import _kernel_can_issue_provider_components

        if not _kernel_can_issue_provider_components(
            _kernel,
            task_store=task_store,
            runtime=runtime,
            effect_queue=effect_queue,
        ):
            raise ProviderRuntimeBindingError(
                "provider executor requires the activating unique kernel"
            )
        if type(runtime) is not WorkbenchRuntime:
            raise ProviderRuntimeBindingError(
                "provider runtime requires the retained WorkbenchRuntime"
            )
        root = task_store.data_root
        if (
            _canonical_data_root(authority.data_root) != root
            or effect_queue.data_root != root
        ):
            raise ProviderRuntimeBindingError(
                "provider runtime dependencies do not share the canonical data root"
            )
        self.data_root = root
        self._task_store = task_store
        self._runtime = runtime
        self._routes = route_registry
        self._authority = authority
        self._effect_queue = effect_queue
        self._credentials = credential_authority
        self._policy = policy
        if (
            projector_registry is None
            or projector_registry is not getattr(
                getattr(_kernel, "composition", None), "projector_registry", None
            )
        ):
            raise ProviderRuntimeBindingError(
                "provider output requires the unique kernel projection registry"
            )
        self._projector_registry = projector_registry
        self._wall_clock_ms = wall_clock_ms or (lambda: int(time.time() * 1_000))
        self._monotonic = monotonic or time.monotonic
        self._sleep = sleep or time.sleep
        self._fault_injector = fault_injector
        self._production_kernel = _kernel
        provider_host = getattr(_kernel, "_provider_runtime_host", None)
        input_materializer = getattr(
            provider_host, "_managed_input_materializer", None
        )
        if type(input_materializer) is not ManagedProviderInputMaterializer:
            raise ProviderRuntimeBindingError(
                "provider executor lacks the managed input materializer"
            )
        self._input_materializer = input_materializer
        self.__runtime_operation_active = threading.local()
        if credential_authority is None and any(
            registration.private_route_binding.credential_ref is not None
            for registration in route_registry._by_route_sha256.values()
        ):
            raise ProviderRuntimeBindingError(
                "credential-bound provider registry lacks its generation authority"
            )
        self._attempts = _ProviderAttemptStore(task_store)
        runtime._bind_v2_provider_executor(_kernel, self)
        runtime._bind_v2_provider_result_projector(
            _kernel,
            self,
            _strip_provider_transport_usage,
        )
        self._assert_runtime_atomic()
        for registration in route_registry._by_route_sha256.values():
            self._resolve_runtime_route(registration.route)
        if not _claim_provider_runtime_component(
            ticket=_ticket,
            kind="executor",
            value=self,
        ):
            raise ProviderRuntimeBindingError(
                "provider executor can only be issued by an explicit composition"
            )

    @contextmanager
    def __runtime_operation_scope(
        self,
        *,
        operation: Literal["submit", "poll", "cancel", "consume_terminal"],
        identity: ProviderAttemptIdentity,
        job_id: str,
        step_id: str,
        request_sha256: str | None = None,
    ):
        active = self.__runtime_operation_active
        if getattr(active, "call", None) is not None:
            raise ProviderRuntimeBindingError(
                "nested retained-runtime operation is forbidden"
            )
        state = self._attempts._read_fenced(identity)
        claimed = state.claimed
        base_scope = bool(
            claimed is None
            or not (
                state.physical_start is not None
                and claimed.job_id == job_id
                and claimed.job_step_id == step_id
                and (
                    request_sha256 is None
                    or claimed.job_request_sha256 == request_sha256
                )
                and not (
                    operation == "submit"
                    and (
                        state.dispatch_accepted is not None
                        or state.result_durable is not None
                        or state.terminal is not None
                    )
                )
            )
        )
        correction_scope = False
        for intent in state.correction_intents:
            if intent.job_id != job_id or intent.job_step_id != step_id:
                continue
            ordinal = intent.correction_ordinal
            start = next(
                (
                    item
                    for item in state.correction_physical_starts
                    if item.correction_ordinal == ordinal
                ),
                None,
            )
            accepted = next(
                (
                    item
                    for item in state.correction_dispatch_acceptances
                    if item.correction_ordinal == ordinal
                ),
                None,
            )
            rejected = next(
                (
                    item
                    for item in state.protocol_rejections
                    if item.physical_request_ordinal == ordinal
                ),
                None,
            )
            correction_scope = bool(
                start is not None
                and (
                    request_sha256 is None
                    or intent.job_request_sha256 == request_sha256
                )
                and not (
                    operation == "submit"
                    and (
                        accepted is not None
                        or rejected is not None
                        or state.result_durable is not None
                        or state.terminal is not None
                    )
                )
            )
            break
        if base_scope and not correction_scope:
            raise ProviderRuntimeBindingError(
                "retained-runtime operation lacks its exact durable physical-start scope"
            )
        active.call = {
            "operation": operation,
            "identity_sha256": identity.identity_sha256,
            "job_id": job_id,
            "step_id": step_id,
            "request_sha256": request_sha256,
            "consumed": False,
            "nonce": object(),
        }
        try:
            yield
        finally:
            del active.call

    @contextmanager
    def __runtime_compaction_operation_scope(
        self,
        *,
        operation: Literal[
            "submit",
            "poll",
            "cancel",
            "consume_terminal",
            "release_session",
        ],
        job_id: str,
        step_id: str,
        request_sha256: str | None = None,
        scope_kind: Literal[
            "context_compaction",
            "ocr_chat_forward",
            "task_session_release",
        ] = "context_compaction",
    ):
        """Authorize one ordinary runtime call owned by Workbench infrastructure."""

        active = self.__runtime_operation_active
        if getattr(active, "call", None) is not None:
            raise ProviderRuntimeBindingError(
                "nested retained-runtime operation is forbidden"
            )
        active.call = {
            "operation": operation,
            "identity_sha256": "context-compaction",
            "job_id": job_id,
            "step_id": step_id,
            "request_sha256": request_sha256,
            "consumed": False,
            "nonce": object(),
            "scope_kind": scope_kind,
        }
        try:
            yield
        finally:
            del active.call

    def __consume_runtime_operation_scope(
        self,
        *,
        operation: Literal[
            "submit",
            "poll",
            "cancel",
            "consume_terminal",
            "release_session",
        ],
        job_id: str,
        step_id: str,
        request_sha256: str | None = None,
    ) -> None:
        scope = getattr(self.__runtime_operation_active, "call", None)
        if (
            type(scope) is not dict
            or scope.get("operation") != operation
            or scope.get("job_id") != job_id
            or scope.get("step_id") != step_id
            or scope.get("request_sha256") != request_sha256
            or scope.get("consumed") is not False
        ):
            raise ProviderRuntimeBindingError(
                "retained-runtime operation escaped its one-shot Attempt scope"
            )
        scope["consumed"] = True

    def _runtime_submit_scope_is_consumed(self, *, request: JobRequest) -> bool:
        scope = getattr(self.__runtime_operation_active, "call", None)
        return bool(
            type(scope) is dict
            and scope.get("operation") == "submit"
            and scope.get("job_id") == request.job_id
            and scope.get("step_id") == request.step_id
            and scope.get("request_sha256")
            == canonical_sha256(request.model_dump(mode="json"))
            and scope.get("consumed") is True
        )

    def _inject_fault(self, stage: str) -> None:
        if self._fault_injector is not None:
            self._fault_injector(stage)

    def _runtime_submit(
        self,
        request: JobRequest,
        _dispatch_is_authorized=_provider_submit_is_dispatch_authorized,
    ) -> dict[str, Any]:
        scope = getattr(self.__runtime_operation_active, "call", None)
        if (
            type(scope) is not dict
            or not _dispatch_is_authorized(
                self,
                identity_sha256=str(scope.get("identity_sha256", "")),
            )
        ):
            raise ProviderRuntimeBindingError(
                "physical submit escaped its exact durable dispatch entry"
            )
        self.__consume_runtime_operation_scope(
            operation="submit",
            job_id=request.job_id,
            step_id=request.step_id,
            request_sha256=canonical_sha256(request.model_dump(mode="json")),
        )
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "submit",
            request,
        )

    def _runtime_compaction_submit(self, request: JobRequest) -> dict[str, Any]:
        scope = getattr(self.__runtime_operation_active, "call", None)
        if (
            type(scope) is not dict
            or scope.get("scope_kind")
            not in {"context_compaction", "ocr_chat_forward"}
        ):
            raise ProviderRuntimeBindingError(
                "infrastructure chat escaped its ordinary runtime scope"
            )
        self.__consume_runtime_operation_scope(
            operation="submit",
            job_id=request.job_id,
            step_id=request.step_id,
            request_sha256=canonical_sha256(request.model_dump(mode="json")),
        )
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "submit",
            request,
        )

    def _consume_ocr_chat_terminal(
        self,
        *,
        job_id: str,
        step_id: str,
    ) -> None:
        with self.__runtime_compaction_operation_scope(
            operation="consume_terminal",
            job_id=job_id,
            step_id=step_id,
            scope_kind="ocr_chat_forward",
        ):
            self._runtime_consume_terminal(job_id, step_id)
        self._release_infrastructure_session(
            job_id=job_id,
            scope_kind="ocr_chat_forward",
        )

    def _request_ocr_chat_cancel(self, request: JobRequest) -> None:
        """Request cancellation without consuming the OCR transport.

        The OCR task manager owns the durable business terminal.  It must record
        that terminal before the provider result/session can be consumed and
        released, so this path deliberately leaves the transport obligation
        intact for ``complete_ocr_chat_inline``.
        """

        try:
            with self.__runtime_compaction_operation_scope(
                operation="cancel",
                job_id=request.job_id,
                step_id=request.step_id,
                scope_kind="ocr_chat_forward",
            ):
                self._runtime_cancel(request.job_id, request.step_id)
        except Exception:
            return

    def _settle_ocr_chat_transport_for_release(
        self,
        *,
        job_id: str,
        step_id: str,
    ) -> None:
        """Drain one durable OCR transport obligation, then release it."""

        try:
            with self.__runtime_compaction_operation_scope(
                operation="poll",
                job_id=job_id,
                step_id=step_id,
                scope_kind="ocr_chat_forward",
            ):
                terminal = self._runtime_poll(job_id, step_id)
        except KeyError:
            # No retained result means submission never created a transport or
            # an earlier attempt already consumed it.  Both are safe to pass
            # through the idempotent consume/session-release sequence below.
            terminal = {"state": "already_consumed"}

        if terminal.get("state") not in TERMINAL_STATES | {"already_consumed"}:
            try:
                with self.__runtime_compaction_operation_scope(
                    operation="cancel",
                    job_id=job_id,
                    step_id=step_id,
                    scope_kind="ocr_chat_forward",
                ):
                    terminal = self._runtime_cancel(job_id, step_id)
            except KeyError:
                terminal = {"state": "already_consumed"}

        deadline = self._monotonic() + self._policy.terminal_wait_seconds
        while terminal.get("state") not in TERMINAL_STATES | {"already_consumed"}:
            if self._monotonic() >= deadline:
                raise RuntimeError("llm.workbench.ocr.transport_release_pending")
            self._sleep(self._policy.poll_interval_seconds)
            try:
                with self.__runtime_compaction_operation_scope(
                    operation="poll",
                    job_id=job_id,
                    step_id=step_id,
                    scope_kind="ocr_chat_forward",
                ):
                    terminal = self._runtime_poll(job_id, step_id)
            except KeyError:
                terminal = {"state": "already_consumed"}

        self._consume_ocr_chat_terminal(job_id=job_id, step_id=step_id)

    def _consume_context_compaction_transport(
        self,
        *,
        job_id: str,
        step_id: str,
    ) -> None:
        with self.__runtime_compaction_operation_scope(
            operation="consume_terminal",
            job_id=job_id,
            step_id=step_id,
        ):
            self._runtime_consume_terminal(job_id, step_id)
        self._release_infrastructure_session(
            job_id=job_id,
            scope_kind="context_compaction",
        )

    def _cancel_context_compaction_transport(
        self,
        *,
        job_id: str,
        step_id: str,
    ) -> None:
        """Cancel, drain, and release one submitted compaction CHAT."""

        try:
            with self.__runtime_compaction_operation_scope(
                operation="cancel",
                job_id=job_id,
                step_id=step_id,
            ):
                terminal = self._runtime_cancel(job_id, step_id)
        except Exception:
            return
        release_deadline = self._monotonic() + self._policy.terminal_wait_seconds
        while terminal.get("state") not in TERMINAL_STATES:
            if self._monotonic() >= release_deadline:
                return
            self._sleep(self._policy.poll_interval_seconds)
            try:
                with self.__runtime_compaction_operation_scope(
                    operation="poll",
                    job_id=job_id,
                    step_id=step_id,
                ):
                    terminal = self._runtime_poll(job_id, step_id)
            except Exception:
                return
        self._consume_context_compaction_transport(
            job_id=job_id,
            step_id=step_id,
        )

    def execute_ocr_chat_inline(
        self,
        *,
        route: FrozenRouteSnapshot,
        request: JobRequest,
        timeout_ms: int,
        cancellation: threading.Event,
    ) -> str:
        """Execute the OCR manager's ordinary multimodal CHAT on the owned runtime."""

        if (
            type(route) is not FrozenRouteSnapshot
            or type(request) is not JobRequest
            or request.operation is not Operation.CHAT
            or "vision_input" not in request.required_capabilities
            or not isinstance(timeout_ms, int)
            or isinstance(timeout_ms, bool)
            or timeout_ms < 1
            or not isinstance(cancellation, threading.Event)
        ):
            raise ProviderRuntimeBindingError("OCR chat request is incomplete")
        self._assert_runtime_atomic()
        registration = self._routes.resolve(route)
        resolved = self._resolve_runtime_route(route)
        if resolved.registration is not registration:
            raise ProviderRuntimeBindingError(
                "OCR chat route changed during resolution"
            )
        binding = registration.private_route_binding
        if (
            request.channel_id != binding.channel_id
            or request.model_id != binding.model_id
            or request.definition_fingerprint != binding.definition_fingerprint
        ):
            raise ProviderRuntimeBindingError("OCR chat request route is not frozen")
        self._assert_live_credential(resolved)
        if self._runtime.health().get("running") is not True:
            raise RuntimeError("llm.workbench.runtime_not_started")

        request_sha256 = canonical_sha256(request.model_dump(mode="json"))
        try:
            with self.__runtime_compaction_operation_scope(
                operation="submit",
                job_id=request.job_id,
                step_id=request.step_id,
                request_sha256=request_sha256,
                scope_kind="ocr_chat_forward",
            ):
                submitted = self._runtime_compaction_submit(request)
        except Exception as error:
            code = str(error)
            raise RuntimeError(
                code
                if code.startswith("llm.")
                else "llm.workbench.ocr.chat_forward_failed"
            ) from error
        if not self._submitted_route_matches(submitted, registration):
            self._request_ocr_chat_cancel(request)
            raise RuntimeError("llm.workbench.ocr.chat_route_unavailable")

        deadline = self._monotonic() + timeout_ms / 1_000
        while True:
            if cancellation.is_set():
                self._request_ocr_chat_cancel(request)
                raise RuntimeError("llm.workbench.ocr.cancelled")
            try:
                with self.__runtime_compaction_operation_scope(
                    operation="poll",
                    job_id=request.job_id,
                    step_id=request.step_id,
                    scope_kind="ocr_chat_forward",
                ):
                    terminal = self._runtime_poll(request.job_id, request.step_id)
            except Exception as error:
                self._request_ocr_chat_cancel(request)
                code = str(error)
                raise RuntimeError(
                    code
                    if code.startswith("llm.")
                    else "llm.workbench.ocr.chat_forward_failed"
                ) from error
            state = terminal.get("state")
            if state in TERMINAL_STATES:
                break
            if self._monotonic() >= deadline:
                self._request_ocr_chat_cancel(request)
                raise RuntimeError("llm.workbench.ocr.chat_forward_timed_out")
            cancellation.wait(self._policy.poll_interval_seconds)

        if state == "succeeded":
            output = terminal.get("output")
            data = output.get("data") if isinstance(output, Mapping) else None
            text = data.get("text") if isinstance(data, Mapping) else None
            if isinstance(text, str):
                # The OCR manager owns the business result. Keep this terminal
                # until it confirms that result is durable.
                return text
            raise RuntimeError("llm.workbench.ocr.chat_response_invalid")

        if state == "cancelled":
            raise RuntimeError("llm.workbench.ocr.cancelled")
        error = terminal.get("error")
        code = error.get("code") if isinstance(error, Mapping) else None
        raise RuntimeError(str(code or "llm.workbench.ocr.chat_forward_failed"))

    def complete_ocr_chat_inline(self, *, task_id: str) -> None:
        """Consume a terminal OCR transport after its task result is durable."""

        if not isinstance(task_id, str) or not task_id:
            raise ProviderRuntimeBindingError(
                "OCR chat completion requires a task identity"
            )
        self._settle_ocr_chat_transport_for_release(
            job_id=f"ocr-forward-{task_id}",
            step_id="extract",
        )

    def _runtime_poll(self, job_id: str, step_id: str) -> dict[str, Any]:
        self.__consume_runtime_operation_scope(
            operation="poll",
            job_id=job_id,
            step_id=step_id,
        )
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "poll",
            job_id,
            step_id,
        )

    def _runtime_cancel(self, job_id: str, step_id: str) -> dict[str, Any]:
        self.__consume_runtime_operation_scope(
            operation="cancel",
            job_id=job_id,
            step_id=step_id,
        )
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "cancel",
            job_id,
            step_id,
        )

    def _runtime_consume_terminal(
        self,
        job_id: str,
        step_id: str,
    ) -> dict[str, Any]:
        self.__consume_runtime_operation_scope(
            operation="consume_terminal",
            job_id=job_id,
            step_id=step_id,
        )
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "consume_terminal",
            job_id,
            step_id,
        )

    def _runtime_release_session(self, job_id: str) -> dict[str, Any]:
        self.__consume_runtime_operation_scope(
            operation="release_session",
            job_id=job_id,
            step_id=job_id,
        )
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "release_session",
            job_id,
        )

    def _release_infrastructure_session(
        self,
        *,
        job_id: str,
        scope_kind: Literal["context_compaction", "ocr_chat_forward"],
    ) -> None:
        with self.__runtime_compaction_operation_scope(
            operation="release_session",
            job_id=job_id,
            step_id=job_id,
            scope_kind=scope_kind,
        ):
            self._runtime_release_session(job_id)

    def _consume_attempt_terminal(
        self,
        *,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        physical_request_ordinal: int | None = None,
    ) -> None:
        if state.claimed is None or state.physical_start is None:
            return
        ordinal = (
            len(state.correction_physical_starts)
            if physical_request_ordinal is None
            else physical_request_ordinal
        )
        job_id, step_id = (
            self._correction_job_ids(identity, ordinal)
            if ordinal > 0
            else (state.claimed.job_id, state.claimed.job_step_id)
        )
        with self.__runtime_operation_scope(
            operation="consume_terminal",
            identity=identity,
            job_id=job_id,
            step_id=step_id,
        ):
            self._runtime_consume_terminal(job_id, step_id)

    def _runtime_route_definitions(self):
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "route_definitions",
        )

    def _runtime_route_fingerprint(self, channel, model) -> str:
        return _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "route_fingerprint",
            channel,
            model,
        )

    def _preflight_runtime_request(self, request: JobRequest) -> None:
        _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "resolve_route",
            RouteRequest(
                channel_id=request.channel_id,
                model_id=request.model_id,
                definition_fingerprint=request.definition_fingerprint,
                operation=request.operation,
                required_capabilities=request.required_capabilities,
            ),
        )

    def _stop_runtime_for_kernel(self, kernel: object) -> None:
        if (
            self._production_kernel is not kernel
            or getattr(kernel, "_provider_binding", None) is None
            or getattr(kernel._provider_binding, "provider_executor", None) is not self
        ):
            raise ProviderRuntimeBindingError(
                "provider runtime stop requires the exact owning kernel"
            )
        _invoke_v2_owned_runtime(
            self._runtime,
            self,
            "provider",
            "stop",
        )

    def _assert_runtime_atomic(self) -> None:
        if (
            type(self._runtime) is not WorkbenchRuntime
            or getattr(self._runtime, "_execution_coordinator", object()) is not None
            or getattr(self._runtime, "_result_projector", None)
            is not _strip_provider_transport_usage
            or not _v2_owned_runtime_owner_is_exact(
                self._runtime,
                self._production_kernel,
                self,
            )
        ):
            raise ProviderRuntimeBindingError(
                "provider atomic runtime cannot carry the legacy execution coordinator"
            )

    def _assert_dependency_roots(self) -> None:
        try:
            authority_root = _canonical_data_root(self._authority.data_root)
        except Exception as exc:
            raise ProviderRuntimeBindingError(
                "provider durable authority root cannot be verified"
            ) from exc
        if (
            authority_root != self.data_root
            or self._effect_queue.data_root != self.data_root
            or self._task_store.data_root != self.data_root
            or self._projector_registry is not getattr(
                getattr(self._production_kernel, "composition", None), "projector_registry", None
            )
        ):
            raise ProviderRuntimeBindingError(
                "provider runtime dependency root changed"
            )
        if not _provider_executor_is_kernel_owned(self):
            raise ProviderRuntimeBindingError(
                "production provider executor lost its unique kernel ownership"
            )

    def _task_is_cancelling(self, execution_id: str) -> bool:
        try:
            projection, _inbox = self._task_store.canonical_projections(execution_id)
            task = projection.task_execution
        except Exception as exc:
            raise ProviderRuntimeCorruptionError(
                "provider Attempt cannot read its canonical Task lifecycle"
            ) from exc
        if task is None:
            raise ProviderRuntimeCorruptionError(
                "provider Attempt lost its canonical TaskExecution"
            )
        return task.lifecycle_state is TaskLifecycleState.CANCELLING

    @contextmanager
    def _result_artifact_write_fence(self, identity: ProviderAttemptIdentity):
        startup = self._attempts._active_startup_binding()
        if startup is None:
            yield False
            return
        if startup[0] != identity:
            raise ProviderRuntimeBindingError(
                "provider startup artifact write crossed its exact Attempt"
            )
        with self._task_store._startup_recovery_mutation_fence(
            operation="task.artifact.provider.recover",
            target_ref=identity.identity_sha256,
            source_head_sha256=startup[1],
        ):
            yield True

    def _identity(
        self,
        prepared: PreparedStepSnapshot,
        attempt_id: str,
    ) -> ProviderAttemptIdentity:
        if type(prepared) is not PreparedStepSnapshot:
            raise ProviderRuntimeBindingError(
                "provider runtime requires an exact PreparedStepSnapshot"
            )
        return ProviderAttemptIdentity.create(
            execution_id=prepared.activation.execution_id,
            step_id=prepared.step.step_id,
            attempt_id=attempt_id,
        )

    @staticmethod
    def _assert_claimed_prepared_binding(
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        claimed: ProviderAttemptClaimedFact,
    ) -> None:
        job_id, job_step_id = WorkbenchRuntimeProviderAtomicExecutor._job_ids(identity)
        prompt_artifact = (
            prepared.projection_prepared.prepared.canonical_prompt_artifact
        )
        if (
            claimed.identity != identity
            or claimed.provider_request_sha256 != prepared.provider_request_sha256
            or claimed.frozen_snapshot_sha256 != prepared.frozen_snapshot_sha256
            or claimed.route_sha256 != canonical_sha256(prepared.route)
            or claimed.private_route_fingerprint
            != prepared.route.private_route_fingerprint
            or claimed.credential_generation != prepared.route.credential_generation
            or claimed.prompt_artifact != prompt_artifact
            or claimed.job_id != job_id
            or claimed.job_step_id != job_step_id
        ):
            raise ProviderRuntimeCorruptionError(
                "provider Attempt claim conflicts with the prepared authority"
            )

    def _read_exact_authority(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
    ) -> ProviderDispatchAuthoritySnapshot:
        self._assert_dependency_roots()
        try:
            snapshot = self._authority.read_authority(
                execution_id=identity.execution_id,
                step_id=identity.step_id,
                attempt_id=identity.attempt_id,
            )
        except ProviderRuntimeError:
            raise
        except Exception as exc:
            raise ProviderRuntimeCorruptionError(
                "provider durable B05 authority cannot be read"
            ) from exc
        if type(snapshot) is not ProviderDispatchAuthoritySnapshot:
            raise ProviderRuntimeBindingError(
                "provider durable authority returned a foreign snapshot"
            )
        self._assert_dependency_roots()
        if snapshot.prepared != prepared:
            raise ProviderRuntimeConflictError(
                "provider caller snapshot differs from durable B05 authority"
            )
        intent = snapshot.provider_intent
        if (
            intent.attempt_id != identity.attempt_id
            or intent.request_sha256 != prepared.provider_request_sha256
            or intent.frozen_step_sha256 != prepared.frozen_snapshot_sha256
        ):
            raise ProviderRuntimeCorruptionError(
                "provider durable intent conflicts with the prepared Step"
            )
        self._routes.resolve(prepared.route)
        return snapshot

    def _read_claim_request(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        authority: ProviderDispatchAuthoritySnapshot,
        claim: EffectStartReceipt,
    ) -> ProviderEffectStartRequest:
        if authority.effect_start_receipt is None:
            raise ProviderRuntimeBindingError(
                "provider dispatch lacks a durable B04 receipt"
            )
        if authority.effect_start_receipt != claim:
            raise ProviderRuntimeBindingError(
                "provider caller receipt differs from durable B04 authority"
            )
        if (
            claim.authority_ref != B05_PROVIDER_EFFECT_AUTHORITY_REF
            or claim.kind != "provider"
            or claim.task_execution_id != identity.execution_id
            or claim.idempotency_key != identity.attempt_id
        ):
            raise ProviderRuntimeBindingError(
                "provider Attempt received a foreign effect-start receipt"
            )
        self._assert_dependency_roots()
        items = self._effect_queue.list_enqueued(execution_ids=(identity.execution_id,))
        self._assert_dependency_roots()
        matches = tuple(
            item
            for item in items
            if item.sink_claim.sink_claim_ref == claim.sink_claim.sink_claim_ref
        )
        if len(matches) != 1:
            raise ProviderRuntimeCorruptionError(
                "provider effect-start receipt lacks one durable queue claim"
            )
        item: DurableEffectQueueItem = matches[0]
        request = item.claim_request.request
        if (
            item.sink_claim != claim.sink_claim
            or not isinstance(request, ProviderEffectStartRequest)
            or request.authority_ref != B05_PROVIDER_EFFECT_AUTHORITY_REF
            or request.task_execution_id != identity.execution_id
            or request.subject_ref != identity.step_id
            or request.intent_ref != identity.attempt_id
            or request.idempotency_key != identity.attempt_id
            or request.intent_sha256 != canonical_sha256(authority.provider_intent)
            or request.artifact_refs != prepared.projection.artifact_refs
            or claim.request_sha256 != canonical_sha256(request)
            or claim.authorization_payload_sha256
            != item.claim_request.authorization_payload_sha256
            or claim.authorized_head_transaction_sha256
            != item.claim_request.authorized_head_transaction_sha256
            or claim.authorized_sequence != item.claim_request.authorized_sequence
            or claim.authorized_generation != item.claim_request.authorized_generation
            or claim.artifact_refs != prepared.projection.artifact_refs
        ):
            raise ProviderRuntimeCorruptionError(
                "provider effect-start claim conflicts with durable B05 authority"
            )
        return request

    def _budget_governor(self):
        """Return the one root governor for a production executor."""

        kernel = self._production_kernel
        if kernel is None:
            return None
        try:
            governor = kernel.composition.budget_governor
            governor._bind_provider_accounting_authority(
                kernel=kernel,
                authority=self,
            )
        except Exception as exc:
            raise ProviderRuntimeBindingError(
                "provider runtime lacks its root B06 accounting authority"
            ) from exc
        return governor

    def _ensure_budget_dispatch(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        claim: EffectStartReceipt,
        allow_create: bool,
    ) -> object | None:
        governor = self._budget_governor()
        if governor is None:
            return None
        reservation_id = prepared.budget_grant.reservation_id
        if reservation_id is None:
            raise ProviderRuntimeCorruptionError(
                "provider Attempt lacks its frozen STEP reservation"
            )
        dispatch = governor._ensure_provider_dispatch(
            execution_id=identity.execution_id,
            reservation_id=reservation_id,
            effect_receipt_ref=_provider_effect_receipt_ref(claim),
            attempt_ref=identity.attempt_id,
            allow_create=allow_create,
        )
        verification = dispatch.binding_verification
        if (
            verification.attempt_ref != identity.attempt_id
            or verification.step_id != identity.step_id
            or verification.effect_receipt_ref
            != _provider_effect_receipt_ref(claim)
        ):
            raise ProviderRuntimeCorruptionError(
                "B06 provider dispatch belongs to another Attempt"
            )
        return dispatch

    def _decoded_provider_proposal(
        self,
        identity: ProviderAttemptIdentity,
    ) -> ProviderProposalDecodedEventData:
        authority = self._authority
        if type(authority) is not B05ProviderDispatchAuthority:
            raise ProviderRuntimeBindingError(
                "provider accounting requires the durable B05 authority"
            )
        state = authority._codec.read_fold(authority._reader, identity.execution_id)
        matches = tuple(
            item.body
            for item in state.decoded_events
            if isinstance(item.body, ProviderProposalDecodedEventData)
            and item.body.source_step_id == identity.step_id
            and item.body.source_attempt_id == identity.attempt_id
        )
        if len(matches) != 1:
            raise ProviderRuntimeConflictError(
                "provider accounting requires one durable decoded proposal"
            )
        return matches[0]

    def _progress_query_intent(self, prepared: PreparedStepSnapshot) -> str:
        authority = self._authority
        if type(authority) is not B05ProviderDispatchAuthority:
            raise ProviderRuntimeBindingError(
                "provider progress requires the durable B05 authority"
            )
        fold = authority._codec.read_fold(
            authority._reader,
            prepared.activation.execution_id,
        )
        plan = latest_plan_revision(fold)
        if (
            plan.plan_revision_id != prepared.activation.plan_revision_id
            or canonical_sha256(plan) != prepared.activation.plan_sha256
        ):
            raise ProviderRuntimeConflictError(
                "provider progress plan differs from the frozen prompt source"
            )
        matches = tuple(
            item
            for item in plan.items
            if item.item_id == prepared.activation.active_plan_item_id
        )
        if len(matches) != 1:
            raise ProviderRuntimeCorruptionError(
                "provider progress plan lacks its active PlanItem"
            )
        return matches[0].objective

    def _tool_budget_progress_failure(
        self,
        prepared: PreparedStepSnapshot,
    ) -> ProgressFailureClass | None:
        """Derive budget failure only from current typed B05 tool terminals."""

        authority = self._authority
        if type(authority) is not B05ProviderDispatchAuthority:
            raise ProviderRuntimeBindingError(
                "provider progress requires the durable B05 authority"
            )
        fold = authority._codec.read_fold(
            authority._reader,
            prepared.activation.execution_id,
        )
        current_by_attempt: dict[str, StepExecutionCursor] = {}
        for item in fold.decoded_events:
            if not isinstance(item.body, StepCursorEventData):
                continue
            cursor = item.body.cursor
            if (
                cursor.step_id == prepared.step.step_id
                and cursor.kind
                in {
                    CursorKind.TOOL_COMPLETED,
                    CursorKind.TOOL_OUTCOME_UNKNOWN,
                }
            ):
                current_by_attempt[cursor.attempt_id] = cursor

        refusals = []
        for cursor in current_by_attempt.values():
            binding = cursor.tool_terminal_binding
            refusal = None if binding is None else binding.reservation_refusal
            if refusal is None:
                continue
            unsigned = refusal.model_dump(
                mode="json",
                exclude={"refusal_sha256"},
            )
            if (
                cursor.kind is not CursorKind.TOOL_COMPLETED
                or not cursor.outcome_known
                or refusal.attempt_ref != cursor.attempt_id
                or canonical_sha256(unsigned) != refusal.refusal_sha256
                or refusal.retryable
                != (refusal.reason_code == "insufficient_soft_capacity")
            ):
                raise ProviderRuntimeCorruptionError(
                    "B05 tool budget refusal is not an exact terminal fact"
                )
            refusals.append(refusal)

        if not refusals:
            return None
        if all(
            item.reason_code == "insufficient_soft_capacity" and item.retryable
            for item in refusals
        ):
            return ProgressFailureClass.BUDGET_SOFT_EXHAUSTED
        return ProgressFailureClass.BUDGET_UNAVAILABLE

    @staticmethod
    def _progress_failure_class(
        *,
        state: _ProviderAttemptState,
        proposal: ProgressProposal | None,
    ) -> ProgressFailureClass:
        terminal = state.terminal
        if terminal is None:
            raise ProviderRuntimeConflictError("provider Attempt is not terminal")
        if terminal.outcome_kind is ProviderOutcomeKind.OUTCOME_UNKNOWN:
            return ProgressFailureClass.OUTCOME_UNKNOWN
        if terminal.outcome_kind is ProviderOutcomeKind.CANCELLED:
            return ProgressFailureClass.CANCELLED
        if terminal.outcome_kind is ProviderOutcomeKind.FAILED:
            failure = terminal.failure
            if failure is None:
                raise ProviderRuntimeCorruptionError(
                    "failed provider terminal lost its failure receipt"
                )
            return {
                ProviderFailureClass.ROUTE_UNAVAILABLE: (
                    ProgressFailureClass.PROVIDER_UNAVAILABLE
                ),
                ProviderFailureClass.PROVIDER_FAILURE: (
                    ProgressFailureClass.PROVIDER_UNAVAILABLE
                    if failure.retryable
                    else ProgressFailureClass.PERMANENT
                ),
                ProviderFailureClass.CANCELLATION: ProgressFailureClass.CANCELLED,
                ProviderFailureClass.PROMPT_INTEGRITY: ProgressFailureClass.PROTOCOL,
                ProviderFailureClass.RUNTIME_REJECTED: ProgressFailureClass.PROTOCOL,
                ProviderFailureClass.PROTOCOL_FAILURE: ProgressFailureClass.PROTOCOL,
                ProviderFailureClass.RESULT_REDACTED: ProgressFailureClass.PROTOCOL,
            }[failure.failure_class]
        if proposal is None:
            return ProgressFailureClass.NONE
        return {
            ProposalFailureClass.NONE: ProgressFailureClass.NONE,
            ProposalFailureClass.TRANSIENT: ProgressFailureClass.TRANSIENT_NETWORK,
            ProposalFailureClass.PROVIDER_UNAVAILABLE: (
                ProgressFailureClass.PROVIDER_UNAVAILABLE
            ),
            ProposalFailureClass.TOOL_UNAVAILABLE: (
                ProgressFailureClass.TOOL_UNAVAILABLE
            ),
            ProposalFailureClass.EVIDENCE_GAP: ProgressFailureClass.EMPTY_RESULT,
            ProposalFailureClass.POLICY_BLOCKED: ProgressFailureClass.POLICY_REJECTED,
            ProposalFailureClass.OUTCOME_UNKNOWN: ProgressFailureClass.PROTOCOL,
            ProposalFailureClass.ZERO_PROGRESS: ProgressFailureClass.EMPTY_RESULT,
        }[proposal.failure_class]

    def _progress_observation(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        proposal: ProgressProposal | None,
    ) -> ProgressObservation:
        terminal = state.terminal
        if terminal is None:
            raise ProviderRuntimeConflictError("provider Attempt is not terminal")
        failure_class = self._progress_failure_class(state=state, proposal=proposal)
        tool_budget_failure = self._tool_budget_progress_failure(prepared)
        if tool_budget_failure is not None:
            failure_class = tool_budget_failure
        outcome_known = terminal.state == "completed"
        executed = None if not outcome_known else state.physical_start is not None
        verified_evidence = (
            proposal.evidence_refs
            if proposal is not None and executed is not False
            else ()
        )
        unresolved_after = (
            proposal.unresolved_item_refs
            if proposal is not None and executed is not False
            else prepared.step.unresolved_item_refs
        )
        query_intent = self._progress_query_intent(prepared)
        return ProgressObservation(
            observation_id=(
                f"provider-progress-{canonical_sha256([identity.identity_sha256, canonical_sha256(proposal) if proposal is not None else terminal.receipt_sha256])[:48]}"
            ),
            execution_id=identity.execution_id,
            generation=prepared.step.generation,
            step_id=identity.step_id,
            plan_item_id=prepared.activation.active_plan_item_id,
            attempt_ref=identity.attempt_id,
            query_intent=query_intent,
            normalized_query_cluster=(
                f"provider-intent-{canonical_sha256(query_intent)[:48]}"
            ),
            source_digests=(),
            page_content_digests=(),
            evidence_coverage_refs=tuple(
                item.artifact_ref for item in verified_evidence
            ),
            conflict_refs=(),
            unresolved_before=prepared.step.unresolved_item_refs,
            unresolved_after=unresolved_after,
            verified_evidence_refs=verified_evidence,
            failure_class=failure_class,
            technical_success=bool(
                terminal.outcome_kind is ProviderOutcomeKind.SUCCEEDED
                and failure_class
                in {
                    ProgressFailureClass.NONE,
                    ProgressFailureClass.EMPTY_RESULT,
                    ProgressFailureClass.DUPLICATE_RESULT,
                }
            ),
            executed=executed,
            outcome_known=outcome_known,
            receipt_ref=terminal.receipt_ref,
            observed_at_unix_ms=terminal.terminal_at_unix_ms,
            verified_by_controller=True,
        )

    def _refused_tool_projection_usage(
        self, prepared: PreparedStepSnapshot
    ) -> dict[str, int]:
        from .tools.result_projection import tool_projection_artifact_logical_usage
        from .tools.execution_gateway import (
            B03DurableToolAttemptLedger,
            tool_terminal_cursor_binding,
        )

        execution_id = prepared.activation.execution_id
        fold = self._authority._codec.read_fold(self._authority._reader, execution_id)
        current = {
            item.body.cursor.attempt_id: item.body.cursor
            for item in fold.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind in {
                CursorKind.TOOL_COMPLETED, CursorKind.TOOL_OUTCOME_UNKNOWN
            }
        }
        artifacts: dict[str, list[ArtifactRef]] = {
            "canonical": [], "model": [], "ui": [], "ledger": []
        }
        ledger = B03DurableToolAttemptLedger(store=self._task_store, execution_id=execution_id)
        for cursor in current.values():
            binding = cursor.tool_terminal_binding
            if binding is None or binding.reservation_refusal is None:
                continue
            record = ledger.read(cursor.attempt_id)
            pair = record.call_result_pair if record is not None else None
            if (
                cursor.kind is not CursorKind.TOOL_COMPLETED
                or not cursor.outcome_known
                or record is None
                or record.invocation.step_id != prepared.step.step_id
                or pair is None
                or pair.reservation_refusal is None
                or pair.measurement_binding is not None
                or pair.settlement is not None
                or tool_terminal_cursor_binding(pair) != binding
            ):
                raise ProviderRuntimeCorruptionError(
                    "refused tool projection lacks its exact durable Step binding"
                )
            for group, artifact in (
                ("canonical", binding.canonical_artifact),
                ("model", binding.model_projection_artifact),
                ("ui", binding.ui_projection_artifact),
                ("ledger", binding.ledger_projection_artifact),
            ):
                self._task_store.read_artifact(execution_id, artifact)
                artifacts[group].append(artifact)
        return tool_projection_artifact_logical_usage(
            canonical_artifacts=tuple(artifacts["canonical"]),
            model_artifacts=tuple(artifacts["model"]),
            ui_artifacts=tuple(artifacts["ui"]),
            ledger_artifacts=tuple(artifacts["ledger"]),
        )

    def _measurement_evidence(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        reservation: object,
        dispatch: object | None,
        method_ref: str | None = None,
    ) -> tuple[
        MeasuredBudgetVector,
        UsageMeasurementBinding,
        object,
        str | None,
    ]:
        from .budget import SettlementDisposition

        legacy_method = (
            "b06.provider-final-projection-receipt-v1"
            if dispatch is not None else "b06.provider-local-no-execution-v1"
        )
        current_method = (
            "b06.provider-terminal-actual-usage-v3"
            if dispatch is not None else "b06.provider-local-no-execution-v2"
        )
        bundle = (
            state.result_durable.projection_bundle
            if state.result_durable is not None else None
        )
        bundle_method = "b06.provider-work-product-actual-usage-v4"
        if method_ref is None:
            previous = self._recorded_provider_measurement(identity, reservation)
            if previous is not None:
                method_ref = previous.provenance[0].method_ref
        method_ref = method_ref or (bundle_method if bundle is not None else current_method)
        if method_ref not in {legacy_method, current_method, bundle_method}:
            raise ProviderRuntimeCorruptionError("provider measurement method is not supported")
        legacy = method_ref == legacy_method
        measure_bundle = method_ref == bundle_method
        if measure_bundle:
            if bundle is None or dispatch is None:
                raise ProviderRuntimeCorruptionError(
                    "provider projection measurement lost its durable products"
                )
            _read_verified_provider_bundle(
                task_store=self._task_store, prepared=prepared, state=state,
            )

        terminal = state.terminal
        claimed = state.claimed
        if terminal is None or claimed is None:
            raise ProviderRuntimeConflictError(
                "provider accounting requires one terminal Attempt"
            )
        authority = self._read_exact_authority(
            prepared=prepared,
            identity=identity,
        )
        receipt = authority.effect_start_receipt
        if receipt is None:
            raise ProviderRuntimeCorruptionError(
                "provider accounting lost its B04 effect receipt"
            )
        envelope = (
            self._read_result_envelope(
                identity=identity,
                provider_request_sha256=claimed.provider_request_sha256,
                artifact=terminal.result_artifact,
            )
            if terminal.result_artifact is not None
            else None
        )
        provider_output = envelope.provider_output if envelope is not None else None
        elapsed_from = (
            state.physical_start.physical_started_at_unix_ms
            if state.physical_start is not None
            else claimed.claimed_at_unix_ms
        )
        elapsed_ms = max(0, terminal.terminal_at_unix_ms - elapsed_from)
        artifact_bytes = (
            terminal.result_artifact.size_bytes
            if terminal.result_artifact is not None
            else 0
        )
        projection_bytes = (
            len(canonical_json_bytes(provider_output.get("data")))
            if isinstance(provider_output, Mapping) and (legacy or "data" in provider_output)
            else 0
        )
        if measure_bundle:
            projection_bytes = bundle.model.artifact.size_bytes
        logical_fact_bytes = sum(
            len(canonical_json_bytes(item))
            for item in (
                state.claimed,
                state.physical_start,
                state.dispatch_accepted,
                *state.protocol_rejections,
                *state.correction_intents,
                *state.correction_physical_starts,
                *state.correction_dispatch_acceptances,
                state.result_durable,
                state.terminal,
            )
            if item is not None
        )
        known: dict[str, int] = {
            "wall_time_ms": elapsed_ms,
            "active_time_ms": elapsed_ms,
            "tool_cost_units": 0,
            "search_queries": 0,
            "page_reads": 0,
            "site_rate_units": 0,
            "model_retries": 0,
            "tool_retries": 0,
            "main_lease_ms": elapsed_ms,
            "child_lease_ms": 0,
            "artifact_bytes": artifact_bytes,
            "model_projection_bytes": projection_bytes,
            "ui_projection_bytes": (
                bundle.ui_diagnostic.artifact.size_bytes if measure_bundle else 0
            ),
            "step_working_set_bytes": (
                claimed.prompt_artifact.size_bytes + artifact_bytes
            ),
            "database_write_bytes": (
                bundle.ledger.artifact.size_bytes + logical_fact_bytes
                if measure_bundle else artifact_bytes + logical_fact_bytes
            ),
        }
        if not legacy:
            for dimension, value in self._refused_tool_projection_usage(prepared).items():
                known[dimension] += value
        known["protocol_corrections"] = len(state.correction_physical_starts)
        cumulative = MeasuredBudgetVector.from_framework_usage(**known)
        if terminal.outcome_kind is ProviderOutcomeKind.SUCCEEDED:
            disposition = SettlementDisposition.SUCCEEDED
        elif terminal.outcome_kind is ProviderOutcomeKind.CANCELLED:
            disposition = (
                SettlementDisposition.CANCELLED
                if dispatch is not None
                else SettlementDisposition.CANCELLED_NOT_EXECUTED
            )
        elif terminal.outcome_kind is ProviderOutcomeKind.FAILED:
            disposition = (
                SettlementDisposition.FAILED
                if dispatch is not None
                else SettlementDisposition.FAILED_NOT_EXECUTED
            )
        else:
            disposition = SettlementDisposition.OUTCOME_UNKNOWN
        responsibility = (
            terminal.receipt_ref
            if cumulative.unknown_dimensions()
            or disposition is SettlementDisposition.OUTCOME_UNKNOWN
            else None
        )
        source_kind = (
            MeasurementSourceKind.PROVIDER_RECEIPT
            if dispatch is not None
            else MeasurementSourceKind.LOCAL_NO_EXECUTION
        )
        provenance_values = {
            "schema_version": PROVIDER_ATTEMPT_SCHEMA_VERSION,
            "authority_ref": PROVIDER_ACCOUNTING_AUTHORITY_REF,
            "source_kind": source_kind,
            "source_receipt_ref": terminal.receipt_ref,
            "source_receipt_sha256": terminal.receipt_sha256,
            "attempt_ref": identity.attempt_id,
            "generation": prepared.step.generation,
            "method_ref": method_ref,
            "measured_at_unix_ms": terminal.terminal_at_unix_ms,
            "cumulative": True,
        }
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            **provenance_values,
        )
        result_ref = (
            terminal.result_artifact.artifact_ref
            if terminal.result_artifact is not None
            else terminal.receipt_ref
        )
        result_sha256 = (
            terminal.result_artifact.sha256
            if terminal.result_artifact is not None
            else terminal.receipt_sha256
        )
        values = {
            "schema_version": PROVIDER_ATTEMPT_SCHEMA_VERSION,
            "authority_ref": PROVIDER_ACCOUNTING_AUTHORITY_REF,
            "execution_id": identity.execution_id,
            "generation": prepared.step.generation,
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "dispatch_ref": getattr(dispatch, "dispatch_ref", None),
            "dispatch_sha256": getattr(dispatch, "dispatch_sha256", None),
            "effect_receipt_ref": _provider_effect_receipt_ref(receipt),
            "effect_receipt_sha256": canonical_sha256(receipt),
            "attempt_ref": identity.attempt_id,
            "result_ref": result_ref,
            "result_sha256": result_sha256,
            "cumulative_usage": cumulative,
            "provenance": (provenance,),
            "no_execution_evidence_ref": (
                terminal.receipt_ref if dispatch is None else None
            ),
            "no_execution_evidence_sha256": (
                terminal.receipt_sha256 if dispatch is None else None
            ),
            "responsibility_receipt_ref": responsibility,
        }
        measurement = create_with_digests(
            UsageMeasurementBinding, digest_fields=("binding_sha256",),
            **values,
        )
        return cumulative, measurement, disposition, responsibility

    def _recorded_provider_measurement(
        self, identity: ProviderAttemptIdentity, reservation: object
    ) -> UsageMeasurementBinding | None:
        from .budget import UsageRecordedEventData

        if self._production_kernel is None:
            return None
        # B06's read-only fold checks durable event digests, not this verifier.
        _view, fold, _state = (
            self._production_kernel.composition.budget_governor._read_projection(
                identity.execution_id
            )
        )
        for item in reversed(fold.decoded_events):
            if not isinstance(item.body, UsageRecordedEventData):
                continue
            binding = item.body.usage.measurement_binding
            if (
                binding is not None
                and binding.reservation_id == reservation.reservation_id
                and binding.reservation_sha256 == reservation.reservation_sha256
                and binding.attempt_ref == identity.attempt_id
                and binding.authority_ref == PROVIDER_ACCOUNTING_AUTHORITY_REF
            ):
                return binding
        return None

    def build_step_accounting_evidence(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        outcome: StepOutcome,
        proposal: ProgressProposal,
        verification: StepClosureVerification,
        reservation: object,
        dispatch: object | None,
    ):
        from .budget import ProviderStepAccountingEvidence

        identity = self._identity(prepared, provider_cursor.attempt_id)
        state = self._attempts.read(identity)
        decoded = self._decoded_provider_proposal(identity)
        if (
            state.terminal is None
            or provider_cursor.receipt_ref != state.terminal.receipt_ref
            or decoded.decoded.progress != proposal
            or decoded.decoded.step_outcome is not outcome
            or verification.proposal_sha256 != canonical_sha256(proposal)
            or verification.provider_receipt_ref != provider_cursor.receipt_ref
            or verification.verified_evidence_refs != proposal.evidence_refs
            or verification.verified_unresolved_item_refs
            != proposal.unresolved_item_refs
        ):
            raise ProviderRuntimeConflictError(
                "provider close facts differ from the durable decoded proposal"
            )
        observation = self._progress_observation(
            prepared=prepared,
            identity=identity,
            state=state,
            proposal=proposal,
        )
        cumulative, measurement, disposition, responsibility = (
            self._measurement_evidence(
                prepared=prepared,
                identity=identity,
                state=state,
                reservation=reservation,
                dispatch=dispatch,
            )
        )
        return ProviderStepAccountingEvidence(
            observation=observation,
            disposition=disposition,
            cumulative_usage=cumulative,
            usage_receipt_ref=state.terminal.receipt_ref,
            measurement_binding=measurement,
            responsibility_receipt_ref=responsibility,
        )

    def build_terminal_step_accounting_evidence(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        reservation: object,
        dispatch: object | None,
    ):
        from .budget import ProviderStepAccountingEvidence

        terminal = self.read_terminal_receipt(
            prepared=prepared, cursor=provider_cursor, allow_cancelled_intent=True
        )
        view = self._authority._reader.read_lifecycle_view(
            prepared.activation.execution_id
        )
        if (
            terminal.outcome_kind is ProviderOutcomeKind.SUCCEEDED
            and view.task_execution.lifecycle_state is not TaskLifecycleState.CANCELLING
        ):
            raise ProviderRuntimeConflictError(
                "successful provider progress requires its decoded proposal"
            )
        identity = self._identity(prepared, provider_cursor.attempt_id)
        state = self._attempts.read(identity)
        observation = self._progress_observation(
            prepared=prepared, identity=identity, state=state, proposal=None
        )
        cumulative, measurement, disposition, responsibility = self._measurement_evidence(
            prepared=prepared, identity=identity, state=state,
            reservation=reservation, dispatch=dispatch,
        )
        return ProviderStepAccountingEvidence(
            observation=observation,
            disposition=disposition,
            cumulative_usage=cumulative,
            usage_receipt_ref=terminal.receipt_ref,
            measurement_binding=measurement,
            responsibility_receipt_ref=responsibility,
        )

    def verify_dispatch_binding(
        self,
        *,
        effect_receipt_ref: str,
        reservation: object,
        view: object,
    ):
        from .budget import DispatchBindingVerification, ReservationKind

        if reservation.kind is not ReservationKind.STEP:
            return None
        self._assert_dependency_roots()
        if not isinstance(view, LifecycleView):
            return None
        authority = self._authority._read_open_dispatch_authority(
            execution_id=reservation.execution_id,
            plan_item_id=reservation.subject_ref,
            lifecycle=view,
        )
        if authority is None:
            return None
        prepared = authority.prepared
        intent = authority.provider_intent
        identity = self._identity(prepared, intent.attempt_id)
        state = self._attempts.read(identity)
        receipt = authority.effect_start_receipt
        self._routes.resolve(prepared.route)
        self._assert_dependency_roots()
        claimed = state.claimed
        if (
            claimed is None
            or receipt is None
            or effect_receipt_ref != _provider_effect_receipt_ref(receipt)
            or reservation.reservation_id != prepared.budget_grant.reservation_id
            or reservation.reservation_sha256
            != prepared.budget_grant.reservation_sha256
            or reservation.generation != prepared.step.generation
            or view.execution_id != identity.execution_id
            or view.generation != prepared.step.generation
        ):
            return None
        try:
            self._assert_claimed_prepared_binding(
                prepared=prepared,
                identity=identity,
                claimed=claimed,
            )
        except ProviderRuntimeError:
            return None
        if (
            claimed.effect_claim_sha256 != canonical_sha256(receipt)
            or claimed.effect_sink_claim_ref
            != receipt.sink_claim.sink_claim_ref
        ):
            return None
        values = {
            "authority_ref": PROVIDER_ACCOUNTING_AUTHORITY_REF,
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "effect_receipt_ref": effect_receipt_ref,
            "authorization_payload_sha256": receipt.authorization_payload_sha256,
            "effect_request_sha256": receipt.request_sha256,
            "effect_kind": "provider",
            "effect_owner_sha256": canonical_sha256(reservation.reserved_by),
            "effect_subject_ref": identity.step_id,
            "effect_intent_ref": identity.attempt_id,
            "effect_intent_sha256": canonical_sha256(intent),
            "step_id": identity.step_id,
            "plan_item_id": prepared.activation.active_plan_item_id,
            "attempt_ref": identity.attempt_id,
            "authorized_generation": receipt.authorized_generation,
            "effect_started_sequence": receipt.committed_sequence,
        }
        return DispatchBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )

    def verify_progress_observation(self, *, observation, view):
        try:
            identity = ProviderAttemptIdentity.create(
                execution_id=observation.execution_id,
                step_id=observation.step_id,
                attempt_id=observation.attempt_ref,
            )
            authority = self._read_exact_authority(
                prepared=self._authority.read_authority(
                    execution_id=identity.execution_id,
                    step_id=identity.step_id,
                    attempt_id=identity.attempt_id,
                ).prepared,
                identity=identity,
            )
            prepared = authority.prepared
            state = self._attempts.read(identity)
            terminal_observation = self._progress_observation(
                prepared=prepared, identity=identity, state=state, proposal=None
            )
            terminal_only = observation == terminal_observation and (
                state.terminal is not None
                and (
                    state.terminal.outcome_kind is not ProviderOutcomeKind.SUCCEEDED
                    or view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
                )
            )
            decoded = None if terminal_only else self._decoded_provider_proposal(identity)
            expected = self._progress_observation(
                prepared=prepared,
                identity=identity,
                state=state,
                proposal=None if decoded is None else decoded.decoded.progress,
            )
            for artifact in expected.verified_evidence_refs:
                self._task_store.read_artifact(identity.execution_id, artifact)
            session = view.current_session
            if expected != observation or session is None or session.lease_id is None:
                return None
        except (ProviderRuntimeError, KeyError, TypeError, ValueError):
            return None
        values = {
            "schema_version": PROVIDER_ATTEMPT_SCHEMA_VERSION,
            "authority_ref": PROVIDER_ACCOUNTING_AUTHORITY_REF,
            "observation_sha256": canonical_sha256(observation),
            "execution_id": identity.execution_id,
            "generation": observation.generation,
            "main_agent_owner_sha256": canonical_sha256(
                view.main_agent.identity.as_ref()
            ),
            "b04_head_sequence": view.head_sequence,
            "b04_head_transaction_sha256": view.head_transaction_sha256,
            "session_id": session.session_id,
            "lease_id": session.lease_id,
            "plan_revision_id": prepared.activation.plan_revision_id,
            "step_id": identity.step_id,
            "plan_item_id": prepared.activation.active_plan_item_id,
            "attempt_ref": identity.attempt_id,
            "receipt_ref": observation.receipt_ref,
            "artifact_lineage_sha256": canonical_sha256(
                [
                    item.model_dump(mode="json")
                    for item in observation.verified_evidence_refs
                ]
            ),
        }
        return ProgressObservationBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )

    def verify_usage_measurement(
        self,
        *,
        measurement_binding,
        cumulative_usage,
        usage_receipt_ref,
        responsibility_receipt_ref,
        disposition,
        reservation,
        dispatch,
        view,
    ):
        if measurement_binding is None:
            return None
        try:
            fold = self._authority._codec.read_fold(
                self._authority._reader,
                measurement_binding.execution_id,
            )
            prepared_matches = tuple(
                item
                for item in open_prepared_steps(fold)
                if item.activation.active_plan_item_id == reservation.subject_ref
            )
            intent_matches = tuple(
                item.body.cursor
                for item in fold.decoded_events
                if isinstance(item.body, StepCursorEventData)
                and item.body.cursor.kind is CursorKind.PROVIDER_INTENT
                and item.body.cursor.attempt_id == measurement_binding.attempt_ref
            )
            if len(prepared_matches) != 1 or len(intent_matches) != 1:
                return None
            identity = ProviderAttemptIdentity.create(
                execution_id=measurement_binding.execution_id,
                step_id=prepared_matches[0].step.step_id,
                attempt_id=measurement_binding.attempt_ref,
            )
            if (
                measurement_binding.provenance[0].method_ref in {
                    "b06.provider-final-projection-receipt-v1",
                    "b06.provider-local-no-execution-v1",
                }
                and self._recorded_provider_measurement(identity, reservation)
                != measurement_binding
            ):
                return None
            state = self._attempts.read(identity)
            authority = self._authority.read_authority(
                execution_id=identity.execution_id,
                step_id=identity.step_id,
                attempt_id=identity.attempt_id,
            )
            cumulative, expected, expected_disposition, expected_responsibility = (
                self._measurement_evidence(
                    prepared=authority.prepared,
                    identity=identity,
                    state=state,
                    reservation=reservation,
                    dispatch=dispatch,
                    method_ref=measurement_binding.provenance[0].method_ref,
                )
            )
            if (
                view.execution_id != identity.execution_id
                or reservation.reservation_id
                != authority.prepared.budget_grant.reservation_id
                or reservation.reservation_sha256
                != authority.prepared.budget_grant.reservation_sha256
                or reservation.generation != authority.prepared.step.generation
                or measurement_binding.generation != authority.prepared.step.generation
                or view.generation < measurement_binding.generation
                or (
                    view.generation != measurement_binding.generation
                    and (
                        dispatch is None
                        or dispatch.binding_verification.effect_kind != "provider"
                        or dispatch.binding_verification.authorized_generation
                        != measurement_binding.generation
                    )
                )
                or expected != measurement_binding
                or cumulative != cumulative_usage
                or usage_receipt_ref
                != expected.provenance[0].source_receipt_ref
                or (
                    disposition is not None
                    and (
                        disposition is not expected_disposition
                        or responsibility_receipt_ref
                        != expected_responsibility
                    )
                )
            ):
                return None
        except (ProviderRuntimeError, KeyError, TypeError, ValueError):
            return None
        values = {
            "schema_version": PROVIDER_ATTEMPT_SCHEMA_VERSION,
            "verifier_ref": PROVIDER_ACCOUNTING_AUTHORITY_REF,
            "binding_sha256": expected.binding_sha256,
            "execution_id": expected.execution_id,
            "generation": expected.generation,
            "reservation_id": expected.reservation_id,
            "reservation_sha256": expected.reservation_sha256,
            "dispatch_ref": expected.dispatch_ref,
            "dispatch_sha256": expected.dispatch_sha256,
            "effect_receipt_ref": expected.effect_receipt_ref,
            "attempt_ref": expected.attempt_ref,
            "result_ref": expected.result_ref,
            "result_sha256": expected.result_sha256,
            "cumulative_usage_sha256": canonical_sha256(cumulative_usage),
            "measurement_provenance_sha256": canonical_sha256(
                [item.model_dump(mode="json") for item in expected.provenance]
            ),
            "no_execution_evidence_ref": expected.no_execution_evidence_ref,
            "responsibility_receipt_ref": expected_responsibility,
        }
        return create_with_digests(
            UsageMeasurementBindingVerification, digest_fields=("verification_sha256",),
            **values,
        )

    def _resolve_runtime_route(
        self,
        route: FrozenRouteSnapshot,
    ) -> _RuntimeRoute:
        registration = self._routes.resolve(route)
        binding = registration.private_route_binding
        channels = self._runtime_route_definitions().channels
        channel_matches = tuple(
            channel for channel in channels if channel.channel_id == binding.channel_id
        )
        if len(channel_matches) != 1:
            raise ProviderRuntimeBindingError(
                "management route does not resolve to one runtime channel"
            )
        channel = channel_matches[0]
        model_matches = tuple(
            model for model in channel.models if model.model_id == binding.model_id
        )
        if len(model_matches) != 1:
            raise ProviderRuntimeBindingError(
                "management route does not resolve to one runtime model"
            )
        model = model_matches[0]
        definition_fingerprint = self._runtime_route_fingerprint(
            channel,
            model,
        )
        if (
            not channel.enabled
            or channel.provider_id != binding.provider_id
            or channel.adapter != binding.adapter_id
            or Operation.CHAT not in model.operations
            or definition_fingerprint != binding.definition_fingerprint
        ):
            raise ProviderRuntimeBindingError(
                "runtime channel/model differs from the management route binding"
            )
        if binding.credential_ref is None:
            if channel.auth_kind != "none" or channel.api_key:
                raise ProviderRuntimeBindingError(
                    "credentialless route resolved to an authenticated runtime channel"
                )
        elif channel.auth_kind != "bearer" or not channel.api_key:
            raise ProviderRuntimeBindingError(
                "credential-bound route lacks a runtime bearer credential"
            )
        return _RuntimeRoute(
            registration=registration,
            channel=channel,
            model=model,
        )

    def _assert_live_credential(self, resolved: _RuntimeRoute) -> None:
        binding = resolved.registration.private_route_binding
        credential_ref = binding.credential_ref
        if credential_ref is None:
            return
        if self._credentials is None:
            raise ProviderRuntimeBindingError(
                "credential-bound provider route has no credential authority"
            )
        try:
            projection = self._credentials.describe_ref(credential_ref)
            secret = self._credentials.resolve_for_provider(
                credential_ref,
                expected_generation=binding.credential_generation,
            ).get_secret_value()
        except Exception as exc:
            raise ProviderRuntimeBindingError(
                "provider credential generation is unavailable"
            ) from exc
        if (
            projection.credential_ref != credential_ref
            or not projection.credential_present
            or projection.generation != binding.credential_generation
            or not hmac.compare_digest(
                secret.encode("utf-8"),
                resolved.channel.api_key.encode("utf-8"),
            )
        ):
            raise ProviderRuntimeBindingError(
                "runtime credential differs from the frozen credential generation"
            )

    def _prompt_artifact(self, prepared: PreparedStepSnapshot) -> ArtifactRef:
        authority_prompt = (
            prepared.projection_prepared.prepared.canonical_prompt_artifact
        )
        projection = prepared.projection
        if (
            authority_prompt.artifact_ref != projection.immutable_serialized_prompt_ref
            or authority_prompt.sha256 != projection.exact_serialized_bytes_sha256
            or authority_prompt.size_bytes != projection.exact_serialized_size_bytes
            or authority_prompt.media_type != IMMUTABLE_PROMPT_MEDIA_TYPE
        ):
            raise _PromptIntegrityError("provider prompt authority metadata conflicts")
        return authority_prompt

    def _read_prompt(
        self,
        prepared: PreparedStepSnapshot,
    ) -> tuple[ArtifactRef, FrozenProviderPrompt]:
        from .context import _prompt_request, _read_frozen_prompt_artifact

        artifact = self._prompt_artifact(prepared)
        try:
            prompt = _read_frozen_prompt_artifact(
                artifact_store=self._task_store,
                request=_prompt_request(prepared.projection_request),
                artifact=artifact,
            )
        except Exception as exc:
            raise _PromptIntegrityError(
                "provider prompt artifact is missing or corrupt"
            ) from exc
        return artifact, prompt

    @staticmethod
    def _task_job_id(execution_id: str) -> str:
        return f"v2p-{hashlib.sha256(execution_id.encode()).hexdigest()[:48]}"

    @staticmethod
    def _job_ids(identity: ProviderAttemptIdentity) -> tuple[str, str]:
        return (
            WorkbenchRuntimeProviderAtomicExecutor._task_job_id(
                identity.execution_id
            ),
            f"v2a-{canonical_sha256([identity.step_id, identity.attempt_id])[:48]}",
        )

    def release_task_session(self, execution_id: str) -> dict[str, Any]:
        """Release the retained Main session after its Task is durably final."""

        if not isinstance(execution_id, str) or not execution_id:
            raise ProviderRuntimeBindingError(
                "provider task session release requires an execution identity"
            )
        job_id = self._task_job_id(execution_id)
        with self.__runtime_compaction_operation_scope(
            operation="release_session",
            job_id=job_id,
            step_id=job_id,
            scope_kind="task_session_release",
        ):
            return self._runtime_release_session(job_id)

    def retire_unknown_transport(
        self,
        *,
        prepared: PreparedStepSnapshot,
        attempt_id: str,
    ) -> bool:
        """Retain an unknown Attempt until its local transport is terminal or absent."""

        identity = self._identity(prepared, attempt_id)
        with self._attempts.dispatch_guard(identity):
            state = self._attempts._read_fenced(identity)
            if (
                state.terminal is None
                or state.terminal.outcome_kind
                is not ProviderOutcomeKind.OUTCOME_UNKNOWN
                or state.claimed is None
                or state.physical_start is None
            ):
                raise ProviderRuntimeConflictError(
                    "provider transport retirement requires an unknown terminal"
                )
            ordinal = len(state.correction_physical_starts)
            job_id, step_id = (
                self._correction_job_ids(identity, ordinal)
                if ordinal > 0
                else (state.claimed.job_id, state.claimed.job_step_id)
            )
            try:
                with self.__runtime_operation_scope(
                    operation="poll",
                    identity=identity,
                    job_id=job_id,
                    step_id=step_id,
                ):
                    terminal = self._runtime_poll(job_id, step_id)
            except KeyError as error:
                if error.args == ("llm.workbench.invocation_not_found",):
                    return True
                raise
            except Exception:
                return False
            if terminal.get("state") not in TERMINAL_STATES:
                return False
            with self.__runtime_operation_scope(
                operation="consume_terminal",
                identity=identity,
                job_id=job_id,
                step_id=step_id,
            ):
                self._runtime_consume_terminal(job_id, step_id)
            return True

    def _job_request(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        registration: ProviderRuntimeRouteRegistration,
        prompt: FrozenProviderPrompt,
        replay_request_sha256: str | None = None,
    ) -> JobRequest:
        self._assert_managed_internal_request_issuer()
        if (
            type(identity) is not ProviderAttemptIdentity
            or type(prepared) is not PreparedStepSnapshot
            or type(registration) is not ProviderRuntimeRouteRegistration
            or type(prompt) is not FrozenProviderPrompt
            or prompt.execution_id != identity.execution_id
            or self._identity(prepared, identity.attempt_id) != identity
            or self._routes.resolve(prepared.route) is not registration
            or prompt.execution_id != prepared.projection.execution_id
            or prompt.generation != prepared.projection.generation
            or prompt.b04_head_sequence != prepared.projection.b04_head_sequence
            or prompt.b04_head_transaction_sha256
            != prepared.projection.b04_head_transaction_sha256
            or prompt.plan_revision_id != prepared.projection.plan_revision_id
            or prompt.plan_sha256 != prepared.projection.plan_sha256
            or prompt.prompt_sha256
            != prepared.projection.exact_serialized_bytes_sha256
            or len(prompt.serialized_prompt_utf8.encode("utf-8"))
            != prepared.projection.exact_serialized_size_bytes
            or hashlib.sha256(prompt.serialized_prompt_utf8.encode("utf-8")).hexdigest()
            != prompt.prompt_sha256
        ):
            raise ProviderRuntimeBindingError(
                "managed provider request lacks its exact issued authority"
            )
        self._read_exact_authority(prepared=prepared, identity=identity)
        job_id, step_id = self._job_ids(identity)
        binding = registration.private_route_binding
        try:
            model_prompt = prompt.accepted_model_safe_payload()
            media = self._input_materializer.materialize_task_inputs(
                execution_id=identity.execution_id,
                task_files=tuple(
                    TaskFileBinding(
                        file_ref=item.file_ref,
                        sha256=item.sha256,
                        media_type=item.media_type,
                        size_bytes=item.size_bytes,
                        display_name=item.name,
                    )
                    for item in model_prompt.task_files
                ),
                asset_bindings=model_prompt.asset_bindings,
            )
            wire = _build_wire_from_accepted_prompt(
                model_prompt,
                media_asset_ids=media.asset_ids,
                managed_text_inputs=media.model_safe_text_inputs,
            )
        except (ManagedProviderWireError, ProviderInputMaterializationError) as error:
            raise ProviderRuntimeCorruptionError(
                "provider prompt cannot form the managed physical wire"
            ) from error
        wire_payload = wire.model_dump(mode="json")
        request_input = media.extend_input(
            {"messages": wire_payload["messages"]}
        )
        request = JobRequest.model_construct(
            job_id=job_id,
            step_id=step_id,
            channel_id=binding.channel_id,
            model_id=binding.model_id,
            definition_fingerprint=binding.definition_fingerprint,
            operation=Operation.CHAT,
            required_capabilities=list(media.required_capabilities),
            input=request_input,
            parameters=wire_payload["parameters"],
        )
        if replay_request_sha256 is not None:
            state = self._attempts._read_fenced(identity)
            if (
                state.claimed is None
                or state.physical_start is None
                or state.claimed.job_request_sha256 != replay_request_sha256
            ):
                raise ProviderRuntimeBindingError(
                    "legacy provider wire requires its durable physical request"
                )
            self._assert_claimed_prepared_binding(
                prepared=prepared, identity=identity, claimed=state.claimed,
            )
            # Same-version recovery reconstructs the one uncapped managed wire.
            if canonical_sha256(request.model_dump(mode="json")) == replay_request_sha256:
                return request
        if (
            type(request) is not JobRequest
            or request.key != f"{job_id}\0{step_id}"
            or request.input != request_input
            or request.parameters != wire_payload["parameters"]
        ):
            raise ProviderRuntimeBindingError(
                "managed provider request issuance changed its exact wire"
            )
        if (
            replay_request_sha256 is not None
            and canonical_sha256(request.model_dump(mode="json"))
            != replay_request_sha256
        ):
            raise _PromptIntegrityError("provider JobRequest changed after dispatch")
        return request

    def compact_context_inline(
        self,
        *,
        execution_id: str,
        generation: int,
        route: FrozenRouteSnapshot,
        source_context_utf8: bytes,
        checkpoint_revision: int,
    ) -> ContextCompactionResult:
        """Ask the task's current model to rewrite its rolling handoff note.

        This is a Workbench infrastructure CHAT, not a task Step: it cannot
        call tools or commit business effects, and its durable boundary is the
        B03 rolling-note checkpoint installed by the context authority.  A
        crash before that checkpoint may therefore repeat this call.
        """

        if (
            not isinstance(execution_id, str)
            or not execution_id
            or not isinstance(generation, int)
            or isinstance(generation, bool)
            or generation < 1
            or type(route) is not FrozenRouteSnapshot
            or not isinstance(source_context_utf8, bytes)
            or not source_context_utf8
            or not isinstance(checkpoint_revision, int)
            or isinstance(checkpoint_revision, bool)
            or checkpoint_revision < 1
        ):
            raise ProviderRuntimeBindingError(
                "context compaction request is incomplete"
            )
        try:
            source_context = source_context_utf8.decode("utf-8", errors="strict")
        except UnicodeDecodeError as error:
            raise ProviderRuntimeBindingError(
                "context compaction input is not UTF-8"
            ) from error

        self._assert_runtime_atomic()
        registration = self._routes.resolve(route)
        resolved = self._resolve_runtime_route(route)
        if resolved.registration is not registration:
            raise ProviderRuntimeBindingError(
                "context compaction route changed during resolution"
            )
        self._assert_live_credential(resolved)
        if self._runtime.health().get("running") is not True:
            raise ContextCompactionProviderError(
                "llm.workbench.runtime_not_started",
                "The Workbench provider runtime is not running.",
                retryable=True,
            )

        job_id, step_id = self._context_compaction_job_ids(
            execution_id=execution_id,
            generation=generation,
            checkpoint_revision=checkpoint_revision,
            source_context_utf8=source_context_utf8,
            physical_route_sha256=registration.physical_route_sha256,
        )
        binding = registration.private_route_binding
        request = JobRequest.model_construct(
            job_id=job_id,
            step_id=step_id,
            channel_id=binding.channel_id,
            model_id=binding.model_id,
            definition_fingerprint=binding.definition_fingerprint,
            operation=Operation.CHAT,
            required_capabilities=[],
            input={
                "messages": [
                    {
                        "role": "system",
                        "content": _ROLLING_COMPACTION_SYSTEM_INSTRUCTION,
                    },
                    {"role": "user", "content": source_context},
                ]
            },
            # Clear inherited native formatting and tool defaults. Token caps are
            # deliberately absent; CHAT parameter merging removes provider caps.
            parameters={
                "response_format": None,
                "tools": None,
                "tool_choice": None,
            },
        )
        request_sha256 = canonical_sha256(request.model_dump(mode="json"))
        _main_session_checkpoint(execution_id, generation=generation)
        if self._task_is_cancelling(execution_id):
            raise ContextCompactionProviderError(
                "llm.request_cancelled",
                "The Workbench context compaction request was cancelled.",
                retryable=False,
            )
        try:
            with self.__runtime_compaction_operation_scope(
                operation="submit",
                job_id=job_id,
                step_id=step_id,
                request_sha256=request_sha256,
            ):
                submitted = self._runtime_compaction_submit(request)
        except ContextCompactionProviderError:
            raise
        except Exception as error:
            raise ContextCompactionProviderError(
                "llm.provider_request_failed",
                "The Workbench could not submit the context compaction request.",
                retryable=True,
            ) from error
        if not self._submitted_route_matches(submitted, registration):
            self._cancel_context_compaction_transport(
                job_id=job_id,
                step_id=step_id,
            )
            raise ContextCompactionProviderError(
                "llm.provider_route_mismatch",
                "The provider accepted context compaction on a different route.",
                retryable=False,
            )

        deadline = self._monotonic() + self._policy.terminal_wait_seconds
        while True:
            _main_session_checkpoint(execution_id, generation=generation)
            if self._task_is_cancelling(execution_id):
                self._cancel_context_compaction_transport(
                    job_id=job_id,
                    step_id=step_id,
                )
                raise ContextCompactionProviderError(
                    "llm.request_cancelled",
                    "The Workbench context compaction request was cancelled.",
                    retryable=False,
                )
            try:
                with self.__runtime_compaction_operation_scope(
                    operation="poll", job_id=job_id, step_id=step_id,
                ):
                    terminal = self._runtime_poll(job_id, step_id)
            except Exception as error:
                self._cancel_context_compaction_transport(
                    job_id=job_id,
                    step_id=step_id,
                )
                raise ContextCompactionProviderError(
                    "llm.provider_request_failed",
                    "The Workbench could not read the context compaction result.",
                    retryable=True,
                ) from error
            state = terminal.get("state")
            if state in TERMINAL_STATES:
                break
            if self._monotonic() >= deadline:
                self._cancel_context_compaction_transport(
                    job_id=job_id,
                    step_id=step_id,
                )
                raise ContextCompactionProviderError(
                    "llm.provider_generation_timeout",
                    "The provider did not finish context compaction before the Workbench timeout.",
                    retryable=True,
                )
            self._sleep(self._policy.poll_interval_seconds)

        if state != "succeeded":
            error = terminal.get("error")
            code = (
                str(error.get("code"))
                if isinstance(error, Mapping) and error.get("code")
                else "llm.provider_request_failed"
            )
            message = (
                str(error.get("message"))
                if isinstance(error, Mapping) and error.get("message")
                else "The provider did not produce a context compaction note."
            )
            retryable = bool(
                isinstance(error, Mapping)
                and error.get("retryability") == "automatic"
            )
            self._consume_context_compaction_transport(
                job_id=job_id,
                step_id=step_id,
            )
            raise ContextCompactionProviderError(
                code, message, retryable=retryable,
            )
        output = terminal.get("output")
        data = output.get("data") if isinstance(output, Mapping) else None
        note = data.get("text") if isinstance(data, Mapping) else None
        if not isinstance(note, str) or not note.strip():
            self._consume_context_compaction_transport(
                job_id=job_id,
                step_id=step_id,
            )
            raise ContextCompactionProviderError(
                "llm.provider_response_invalid",
                "The provider returned an empty context compaction note.",
                retryable=False,
            )
        try:
            _main_session_checkpoint(execution_id, generation=generation)
        except Exception:
            self._consume_context_compaction_transport(
                job_id=job_id,
                step_id=step_id,
            )
            raise
        return ContextCompactionResult(
            rolling_note=note,
            transport_step_id=step_id,
        )

    @staticmethod
    def _context_compaction_job_ids(
        *,
        execution_id: str,
        generation: int,
        checkpoint_revision: int,
        source_context_utf8: bytes,
        physical_route_sha256: str,
    ) -> tuple[str, str]:
        return (
            f"v2k-{hashlib.sha256(execution_id.encode()).hexdigest()[:48]}",
            "v2k-"
            + canonical_sha256(
                [
                    execution_id,
                    generation,
                    checkpoint_revision,
                    hashlib.sha256(source_context_utf8).hexdigest(),
                    physical_route_sha256,
                ]
            )[:48],
        )

    def consume_context_compaction_terminal(
        self,
        *,
        execution_id: str,
        transport_step_id: str,
    ) -> None:
        """Release a compaction transport after B03 persisted its rolling note."""

        if not isinstance(transport_step_id, str) or not transport_step_id:
            raise ProviderRuntimeBindingError(
                "context compaction transport identity is incomplete"
            )
        job_id = f"v2k-{hashlib.sha256(execution_id.encode()).hexdigest()[:48]}"
        self._consume_context_compaction_transport(
            job_id=job_id,
            step_id=transport_step_id,
        )

    @staticmethod
    def _correction_job_ids(
        identity: ProviderAttemptIdentity,
        correction_ordinal: int,
    ) -> tuple[str, str]:
        job_id, _step_id = WorkbenchRuntimeProviderAtomicExecutor._job_ids(identity)
        return (
            job_id,
            "v2c-"
            + canonical_sha256(
                [identity.step_id, identity.attempt_id, correction_ordinal]
            )[:48],
        )

    def _correction_job_request(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        registration: ProviderRuntimeRouteRegistration,
        prompt: FrozenProviderPrompt,
        correction_ordinal: int,
        rejection: ProviderProtocolRejectedFact,
    ) -> JobRequest:
        if (
            correction_ordinal != rejection.physical_request_ordinal + 1
            or rejection.identity != identity
        ):
            raise ProviderRuntimeBindingError(
                "provider correction request lacks its exact rejection predecessor"
            )
        original = self._job_request(
            prepared=prepared,
            identity=identity,
            registration=registration,
            prompt=prompt,
        )
        messages = original.input.get("messages")
        if not isinstance(messages, list):
            raise ProviderRuntimeCorruptionError(
                "managed provider request lost its message sequence"
            )
        job_id, step_id = self._correction_job_ids(identity, correction_ordinal)
        correction_limit = self._protocol_correction_limit(prepared)
        syntax_detail = (
            _json_syntax_repair_detail(rejection.assistant_text)
            if rejection.failure_category == "json_syntax"
            else None
        )
        correction_message = {
            "role": "user",
            "content": (
                "The previous response was rejected by the Workbench. "
                f"Format error {correction_ordinal} of {correction_limit}. "
                f"correction_category={rejection.failure_category}. "
                f"{rejection.repair_instruction} "
                + (f"{syntax_detail} " if syntax_detail is not None else "")
                + (
                    "Exact schema corrections: "
                    + " ".join(rejection.field_hints)
                    + ". "
                    if rejection.field_hints
                    else ""
                )
                + "Return a complete replacement "
                "response for the same step. Do not discuss the correction."
            ),
        }
        rejected_message = {
            "role": "assistant",
            "content": rejection.assistant_text,
        }
        request = JobRequest.model_construct(
            job_id=job_id,
            step_id=step_id,
            channel_id=original.channel_id,
            model_id=original.model_id,
            definition_fingerprint=original.definition_fingerprint,
            operation=Operation.CHAT,
            required_capabilities=list(original.required_capabilities),
            input={
                **original.input,
                "messages": [*messages, rejected_message, correction_message],
            },
            parameters=dict(original.parameters),
        )
        if (
            request.key != f"{job_id}\0{step_id}"
            or request.input.get("messages")
            != [*messages, rejected_message, correction_message]
            or request.required_capabilities != original.required_capabilities
            or any(
                request.input.get(key) != value
                for key, value in original.input.items()
                if key != "messages"
            )
            or request.parameters != original.parameters
        ):
            raise ProviderRuntimeBindingError(
                "provider correction request issuance changed its exact wire"
            )
        return request

    def _assert_managed_internal_request_issuer(self) -> None:
        if (
            not _provider_executor_component_is_issued(self)
            or not _provider_executor_is_kernel_owned(self)
        ):
            raise ProviderRuntimeBindingError(
                "managed provider request requires the issued production executor"
            )

    def _terminal_result(
        self,
        receipt: ProviderAttemptTerminalReceipt,
    ) -> ProviderExecutionResult:
        if receipt.result_artifact is not None:
            envelope = self._read_result_envelope(
                identity=receipt.identity,
                provider_request_sha256=receipt.provider_request_sha256,
                artifact=receipt.result_artifact,
            )
            if (
                envelope.outcome_kind != receipt.outcome_kind.value
                or envelope.failure != receipt.failure
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider terminal receipt conflicts with its result artifact"
                )
        return self._execution_result_from_receipt(receipt)

    @staticmethod
    def _execution_result_from_receipt(
        receipt: ProviderAttemptTerminalReceipt,
    ) -> ProviderExecutionResult:
        return ProviderExecutionResult(
            attempt_id=receipt.identity.attempt_id,
            request_sha256=receipt.provider_request_sha256,
            state=receipt.state,
            receipt_ref=receipt.receipt_ref,
            result_sha256=(
                receipt.result_artifact.sha256
                if receipt.result_artifact is not None
                else None
            ),
        )

    def _read_result_envelope(
        self,
        *,
        identity: ProviderAttemptIdentity,
        provider_request_sha256: str,
        artifact: ArtifactRef,
    ) -> ProviderCanonicalResultEnvelope:
        if artifact.media_type != PROVIDER_RESULT_MEDIA_TYPE:
            raise ProviderRuntimeCorruptionError(
                "provider result artifact has a foreign media type"
            )
        try:
            encoded = self._task_store.read_artifact(
                identity.execution_id,
                artifact,
            )
            envelope = _accepted_result_envelope(self._task_store, identity.execution_id, artifact, encoded)
        except Exception as exc:
            raise ProviderRuntimeCorruptionError(
                "provider result artifact cannot be recovered"
            ) from exc
        if (
            envelope.identity != identity
            or envelope.provider_request_sha256 != provider_request_sha256
        ):
            raise ProviderRuntimeCorruptionError(
                "provider result artifact conflicts with its Attempt"
            )
        return envelope

    def reconcile(
        self,
        *,
        prepared: PreparedStepSnapshot,
        attempt_id: str,
    ) -> ProviderReconcileResult:
        identity = self._identity(prepared, attempt_id)
        with self._attempts.dispatch_guard(identity):
            authority = self._read_exact_authority(
                prepared=prepared,
                identity=identity,
            )
            state = self._attempts._read_fenced(identity)
            self._budget_governor()
            if state.claimed is not None:
                self._assert_claimed_prepared_binding(
                    prepared=prepared,
                    identity=identity,
                    claimed=state.claimed,
                )
            if state.phase is ProviderAttemptPhase.NOT_STARTED:
                return ProviderReconcileResult(state=ProviderReconcileState.NOT_STARTED)
            if authority.effect_start_receipt is None:
                raise ProviderRuntimeCorruptionError(
                    "claimed provider Attempt lacks its durable B04 receipt"
                )
            if state.phase is ProviderAttemptPhase.CLAIMED:
                if self._task_is_cancelling(identity.execution_id):
                    result = self._cancel_before_physical(
                        prepared=prepared,
                        identity=identity,
                        state=state,
                    )
                    return ProviderReconcileResult(
                        state=ProviderReconcileState(result.state),
                        result=result,
                    )
                return ProviderReconcileResult(state=ProviderReconcileState.NOT_STARTED)
            if (
                state.result_durable is None
                and self._task_is_cancelling(identity.execution_id)
            ):
                result = self._cancel_after_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
                return ProviderReconcileResult(
                    state=ProviderReconcileState(result.state),
                    result=result,
                )
            result = self._reconcile_started(
                prepared=prepared,
                identity=identity,
                state=state,
            )
            return ProviderReconcileResult(
                state=ProviderReconcileState(result.state),
                result=result,
            )

    @_provider_exact_dispatch_guard
    @timed("provider.dispatch-claimed")
    def dispatch_claimed(
        self,
        *,
        prepared: PreparedStepSnapshot,
        attempt_id: str,
        claim: EffectStartReceipt,
    ) -> ProviderExecutionResult:
        identity = self._identity(prepared, attempt_id)
        with self._attempts.dispatch_guard(identity):
            authority = self._read_exact_authority(
                prepared=prepared,
                identity=identity,
            )
            self._read_claim_request(
                prepared=prepared,
                identity=identity,
                authority=authority,
                claim=claim,
            )
            state = self._attempts._read_fenced(identity)
            if state.claimed is not None:
                self._assert_claimed_prepared_binding(
                    prepared=prepared,
                    identity=identity,
                    claimed=state.claimed,
                )
            if state.physical_start is not None:
                self._ensure_budget_dispatch(
                    prepared=prepared,
                    identity=identity,
                    claim=claim,
                    allow_create=False,
                )
            if state.terminal is not None:
                if state.result_durable is not None:
                    self._consume_attempt_terminal(identity=identity, state=state)
                return self._terminal_result(state.terminal)
            if state.phase in {
                ProviderAttemptPhase.PHYSICAL_STARTED,
                ProviderAttemptPhase.DISPATCH_ACCEPTED,
                ProviderAttemptPhase.RESULT_DURABLE,
            }:
                if (
                    state.result_durable is None
                    and self._task_is_cancelling(identity.execution_id)
                ):
                    return self._cancel_after_physical(
                        prepared=prepared,
                        identity=identity,
                        state=state,
                    )
                return self._reconcile_started(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )

            registration = self._routes.resolve(prepared.route)
            try:
                prompt_artifact, prompt = self._read_prompt(prepared)
            except _PromptIntegrityError:
                prompt_artifact = (
                    prepared.projection_prepared.prepared.canonical_prompt_artifact
                )
                job_id, job_step_id = self._job_ids(identity)
                job_request_sha256 = canonical_sha256(
                    {
                        "identity": identity.model_dump(mode="json"),
                        "prompt_sha256": prompt_artifact.sha256,
                        "route_sha256": canonical_sha256(prepared.route),
                    }
                )
                state = self._ensure_claimed(
                    prepared=prepared,
                    identity=identity,
                    claim=claim,
                    prompt_artifact=prompt_artifact,
                    job_id=job_id,
                    job_step_id=job_step_id,
                    job_request_sha256=job_request_sha256,
                )
                if self._task_is_cancelling(identity.execution_id):
                    return self._cancel_before_physical(
                        prepared=prepared,
                        identity=identity,
                        state=state,
                    )
                return self._known_failure(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    failure=_failure(
                        ProviderFailureClass.PROMPT_INTEGRITY,
                        "provider_prompt_integrity_failed",
                        retryable=False,
                    ),
                )

            try:
                job_request = self._job_request(
                    prepared=prepared,
                    identity=identity,
                    registration=registration,
                    prompt=prompt,
                )
            except (TypeError, ValueError):
                if state.claimed is not None:
                    return self._known_failure(
                        prepared=prepared,
                        identity=identity,
                        state=state,
                        failure=_failure(
                            ProviderFailureClass.RUNTIME_REJECTED,
                            "provider_runtime_rejected",
                            retryable=False,
                        ),
                    )
                job_id, job_step_id = self._job_ids(identity)
                state = self._ensure_claimed(
                    prepared=prepared,
                    identity=identity,
                    claim=claim,
                    prompt_artifact=prompt_artifact,
                    job_id=job_id,
                    job_step_id=job_step_id,
                    job_request_sha256=canonical_sha256(
                        {
                            "identity_sha256": identity.identity_sha256,
                            "provider_request_sha256": (
                                prepared.provider_request_sha256
                            ),
                            "prompt_sha256": prompt_artifact.sha256,
                            "route_sha256": canonical_sha256(prepared.route),
                            "status": "job_request_invalid",
                        }
                    ),
                )
                if self._task_is_cancelling(identity.execution_id):
                    return self._cancel_before_physical(
                        prepared=prepared,
                        identity=identity,
                        state=state,
                    )
                return self._known_failure(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    failure=_failure(
                        ProviderFailureClass.RUNTIME_REJECTED,
                        "provider_runtime_rejected",
                        retryable=False,
                    ),
                )

            state = self._ensure_claimed(
                prepared=prepared,
                identity=identity,
                claim=claim,
                prompt_artifact=prompt_artifact,
                job_id=job_request.job_id,
                job_step_id=job_request.step_id,
                job_request_sha256=canonical_sha256(
                    job_request.model_dump(mode="json")
                ),
            )
            if self._task_is_cancelling(identity.execution_id):
                return self._cancel_before_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            try:
                resolved = self._resolve_runtime_route(prepared.route)
                self._assert_live_credential(resolved)
                health = self._runtime.health()
                if health.get("running") is not True:
                    raise ProviderRuntimeBindingError(
                        "provider atomic WorkbenchRuntime is not running"
                    )
            except ProviderRuntimeBindingError:
                return self._known_failure(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    failure=_failure(
                        ProviderFailureClass.ROUTE_UNAVAILABLE,
                        "provider_route_unavailable",
                        retryable=True,
                    ),
                )

            # A local capability rejection is known-not-sent, not an uncertain
            # provider outcome. Use the runtime's own route policy before marking.
            try:
                self._preflight_runtime_request(job_request)
            except RuntimeError as error:
                if str(error) not in {
                    "llm.workbench.capability_unknown",
                    "llm.workbench.capability_unavailable",
                }:
                    raise
                return self._known_failure(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    failure=_failure(
                        ProviderFailureClass.RUNTIME_REJECTED,
                        "provider_runtime_rejected",
                        retryable=False,
                    ),
                )

            # Re-read both B05 facts and the sealed route after every fallible
            # preparation step, immediately before the may-have-sent marker.
            self._read_exact_authority(prepared=prepared, identity=identity)
            self._routes.resolve(prepared.route)
            self._ensure_budget_dispatch(
                prepared=prepared,
                identity=identity,
                claim=claim,
                allow_create=True,
            )
            _main_session_checkpoint(identity.execution_id)
            self._inject_fault("budget_dispatch_committed")
            # B06 is durable before the physical marker. Re-pin B05 and route
            # authority because accounting itself is a fallible durable write.
            self._read_exact_authority(prepared=prepared, identity=identity)
            self._routes.resolve(prepared.route)
            if self._task_is_cancelling(identity.execution_id):
                return self._cancel_before_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            now = self._wall_clock_ms()
            physical = ProviderPhysicalStartFact(
                identity=identity,
                claimed_fact_sha256=canonical_sha256(state.claimed),
                physical_start_ref=(
                    f"provider-physical-start-{identity.identity_sha256[:48]}"
                ),
                physical_started_at_unix_ms=now,
            )
            state = self._attempts.append(
                identity,
                event_type=_PHYSICAL_STARTED_EVENT,
                fact=physical,
                occurred_at_unix_ms=now,
            )
            self._inject_fault("physical_start_committed")
            try:
                # This is deliberately after the durable may-have-sent marker.
                # Any authority loss from here is terminally uncertain rather
                # than permission to try another physical submission.
                self._read_exact_authority(prepared=prepared, identity=identity)
                self._assert_runtime_atomic()
                resolved = self._resolve_runtime_route(prepared.route)
                self._assert_live_credential(resolved)
            except ProviderRuntimeError as error:
                return self._unknown_terminal(
                    identity=identity,
                    state=state,
                    source="post-physical-authority",
                    error=error,
                )
            return self._submit_and_wait(
                prepared=prepared,
                identity=identity,
                state=state,
                job_request=job_request,
                registration=registration,
            )

    def _ensure_claimed(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        claim: EffectStartReceipt,
        prompt_artifact: ArtifactRef,
        job_id: str,
        job_step_id: str,
        job_request_sha256: str,
    ) -> _ProviderAttemptState:
        state = self._attempts._read_fenced(identity)
        if state.claimed is not None:
            expected = state.claimed
            self._assert_claimed_prepared_binding(
                prepared=prepared,
                identity=identity,
                claimed=expected,
            )
            if (
                expected.effect_claim_sha256 != canonical_sha256(claim)
                or expected.effect_sink_claim_ref != claim.sink_claim.sink_claim_ref
                or expected.prompt_artifact != prompt_artifact
                or expected.job_request_sha256 != job_request_sha256
            ):
                raise ProviderRuntimeConflictError("provider Attempt claim was rebound")
            return state
        now = self._wall_clock_ms()
        fact = ProviderAttemptClaimedFact(
            identity=identity,
            provider_request_sha256=prepared.provider_request_sha256,
            frozen_snapshot_sha256=prepared.frozen_snapshot_sha256,
            route_sha256=canonical_sha256(prepared.route),
            private_route_fingerprint=prepared.route.private_route_fingerprint,
            credential_generation=prepared.route.credential_generation,
            prompt_artifact=prompt_artifact,
            effect_claim_sha256=canonical_sha256(claim),
            effect_sink_claim_ref=claim.sink_claim.sink_claim_ref,
            job_id=job_id,
            job_step_id=job_step_id,
            job_request_sha256=job_request_sha256,
            claimed_at_unix_ms=now,
        )
        state = self._attempts.append(
            identity,
            event_type=_ATTEMPT_CLAIMED_EVENT,
            fact=fact,
            occurred_at_unix_ms=now,
            artifact_refs=(prompt_artifact,),
        )
        self._inject_fault("attempt_claimed")
        return state

    def _ensure_claimed_for_startup_cancellation(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        claim: EffectStartReceipt,
    ) -> _ProviderAttemptState:
        prompt_artifact = self._prompt_artifact(prepared)
        job_id, job_step_id = self._job_ids(identity)
        try:
            _artifact, prompt = self._read_prompt(prepared)
            registration = self._routes.resolve(prepared.route)
            request = self._job_request(
                prepared=prepared,
                identity=identity,
                registration=registration,
                prompt=prompt,
            )
            request_sha256 = canonical_sha256(request.model_dump(mode="json"))
        except (ProviderRuntimeError, TypeError, ValueError):
            request_sha256 = canonical_sha256(
                {
                    "identity_sha256": identity.identity_sha256,
                    "provider_request_sha256": prepared.provider_request_sha256,
                    "prompt_sha256": prompt_artifact.sha256,
                    "route_sha256": canonical_sha256(prepared.route),
                    "status": "startup_cancelled_before_dispatch",
                }
            )
        return self._ensure_claimed(
            prepared=prepared,
            identity=identity,
            claim=claim,
            prompt_artifact=prompt_artifact,
            job_id=job_id,
            job_step_id=job_step_id,
            job_request_sha256=request_sha256,
        )

    @timed("provider.submit-and-wait")
    def _submit_and_wait(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        job_request: JobRequest,
        registration: ProviderRuntimeRouteRegistration,
    ) -> ProviderExecutionResult:
        _record_provider_attempt_probe(identity, "provider.submit.entered")
        record_timeline_event(
            "provider.submit",
            caller="main",
            outcome="started",
            critical=True,
        )
        try:
            with self.__runtime_operation_scope(
                operation="submit",
                identity=identity,
                job_id=job_request.job_id,
                step_id=job_request.step_id,
                request_sha256=canonical_sha256(
                    job_request.model_dump(mode="json")
                ),
            ):
                submitted = self._runtime_submit(job_request)
        except Exception as error:
            category = _safe_provider_exception_category(error)
            _record_provider_exception_probe(identity, "submit", error)
            _record_provider_attempt_probe(
                identity,
                f"provider.submit.raised.{category}",
            )
            record_timeline_event(
                "provider.submit",
                caller="main",
                outcome="failed",
                block_reason_code=f"exception-{category}",
                critical=True,
            )
            return self._recover_runtime_job(
                prepared=prepared,
                identity=identity,
                state=state,
                job_request=job_request,
            )
        _record_provider_attempt_probe(identity, "provider.submit.returned")
        record_timeline_event(
            "provider.submit",
            caller="main",
            outcome="completed",
            critical=True,
        )
        if not self._submitted_route_matches(submitted, registration):
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="submit-route-mismatch",
            )
        self._inject_fault("runtime_submit_returned")
        now = self._wall_clock_ms()
        if state.claimed is None or state.physical_start is None:
            raise ProviderRuntimeCorruptionError(
                "provider submit return lacks its durable predecessors"
            )
        accepted = ProviderDispatchAcceptedFact(
            identity=identity,
            claimed_fact_sha256=canonical_sha256(state.claimed),
            physical_start_fact_sha256=canonical_sha256(state.physical_start),
            route_definition_fingerprint=(
                registration.private_route_binding.definition_fingerprint or ""
            ),
            accepted_at_unix_ms=now,
        )
        state = self._attempts.append(
            identity,
            event_type=_DISPATCH_ACCEPTED_EVENT,
            fact=accepted,
            occurred_at_unix_ms=now,
        )
        self._inject_fault("runtime_submitted")
        return self._wait_for_terminal(
            prepared=prepared,
            identity=identity,
            state=state,
            job_request=job_request,
        )

    def _reconcile_started(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
    ) -> ProviderExecutionResult:
        if state.terminal is not None:
            if state.result_durable is not None:
                self._consume_attempt_terminal(identity=identity, state=state)
            return self._terminal_result(state.terminal)
        if state.result_durable is not None:
            return self._finalize_known(identity=identity, state=state)
        if state.claimed is None or state.physical_start is None:
            raise ProviderRuntimeCorruptionError(
                "started provider Attempt lacks its durable predecessor"
            )
        registration = self._routes.resolve(prepared.route)
        try:
            prompt_artifact, prompt = self._read_prompt(prepared)
            if prompt_artifact != state.claimed.prompt_artifact:
                raise _PromptIntegrityError("provider prompt changed after dispatch")
            job_request = self._job_request(
                prepared=prepared,
                identity=identity,
                registration=registration,
                prompt=prompt,
                replay_request_sha256=state.claimed.job_request_sha256,
            )
            if canonical_sha256(job_request.model_dump(mode="json")) != (
                state.claimed.job_request_sha256
            ):
                raise _PromptIntegrityError(
                    "provider JobRequest changed after dispatch"
                )
        except _PromptIntegrityError as error:
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="recovery-prompt-integrity",
                error=error,
            )
        if state.protocol_rejections:
            failure_code = (
                "provider_proposal_rejected"
                if state.protocol_rejections[-1].failure_category
                == "proposal_authority"
                else "provider_protocol_failed"
            )
            return self._continue_protocol_correction(
                prepared=prepared,
                identity=identity,
                state=state,
                exhausted_failure=_failure(
                    ProviderFailureClass.PROTOCOL_FAILURE,
                    failure_code,
                    retryable=False,
                ),
            )
        return self._recover_runtime_job(
            prepared=prepared,
            identity=identity,
            state=state,
            job_request=job_request,
        )

    def _recover_runtime_job(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        job_request: JobRequest,
    ) -> ProviderExecutionResult:
        try:
            self._assert_runtime_atomic()
        except ProviderRuntimeError as error:
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="recovery-runtime-atomic",
                error=error,
            )
        try:
            with self.__runtime_operation_scope(
                operation="poll",
                identity=identity,
                job_id=job_request.job_id,
                step_id=job_request.step_id,
            ):
                observed = self._runtime_poll(
                    job_request.job_id,
                    job_request.step_id,
                )
        except Exception as error:
            # The retained runtime has no durable job fact. Once the may-have-
            # sent marker exists, absence can never be treated as not_started.
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="recovery-poll-exception",
                error=error,
            )
        if state.dispatch_accepted is None:
            # poll() proves only that this in-memory runtime currently has the
            # deterministic key. It does not expose the frozen route and the
            # v1 job can disappear at its TTL boundary. Calling submit() here
            # could therefore create a second physical call. Stay conservative.
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="recovery-missing-acceptance",
            )
        _main_session_checkpoint(identity.execution_id)
        if observed.get("state") in TERMINAL_STATES:
            return self._materialize_terminal(
                prepared=prepared,
                identity=identity,
                state=state,
                terminal=observed,
            )
        return self._wait_for_terminal(
            prepared=prepared,
            identity=identity,
            state=state,
            job_request=job_request,
        )

    @staticmethod
    def _submitted_route_matches(
        submitted: Mapping[str, Any],
        registration: ProviderRuntimeRouteRegistration,
    ) -> bool:
        route = submitted.get("resolved_route")
        binding = registration.private_route_binding
        return bool(
            isinstance(route, Mapping)
            and route.get("channel_id") == binding.channel_id
            and route.get("model_id") == binding.model_id
            and route.get("definition_fingerprint") == binding.definition_fingerprint
        )

    @timed("provider.wait-terminal")
    def _wait_for_terminal(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        job_request: JobRequest,
    ) -> ProviderExecutionResult:
        deadline = self._monotonic() + self._policy.terminal_wait_seconds
        next_maintenance = None
        while True:
            # Idle polls only read transport state. Maintain the lease at its
            # existing cadence; mutation/terminal boundaries below stay forced.
            if next_maintenance is None or self._monotonic() >= next_maintenance:
                _main_session_checkpoint(identity.execution_id)
                next_maintenance = self._monotonic() + MAIN_SESSION_HEARTBEAT_CADENCE_MS / 1000
            if self._task_is_cancelling(identity.execution_id):
                return self._cancel_after_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            try:
                with self.__runtime_operation_scope(
                    operation="poll",
                    identity=identity,
                    job_id=job_request.job_id,
                    step_id=job_request.step_id,
                ):
                    terminal = self._runtime_poll(
                        job_request.job_id,
                        job_request.step_id,
                    )
            except Exception as error:
                _main_session_checkpoint(identity.execution_id)
                return self._unknown_terminal(
                    identity=identity,
                    state=state,
                    source="wait-poll-exception",
                    error=error,
                )
            terminal_state = terminal.get("state")
            if terminal_state in TERMINAL_STATES:
                _main_session_checkpoint(identity.execution_id)
                return self._materialize_terminal(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    terminal=terminal,
                )
            if self._monotonic() >= deadline:
                _main_session_checkpoint(identity.execution_id)
                if self._policy.cancel_on_timeout:
                    cancelled = self._cancel_and_drain_attempt_transport(
                        identity=identity,
                        job_id=job_request.job_id,
                        step_id=job_request.step_id,
                    )
                    if (
                        isinstance(cancelled, Mapping)
                        and cancelled.get("state") in TERMINAL_STATES
                    ):
                        _main_session_checkpoint(identity.execution_id)
                        return self._materialize_terminal(
                            prepared=prepared,
                            identity=identity,
                            state=state,
                            terminal=cancelled,
                        )
                return self._unknown_terminal(
                    identity=identity,
                    state=state,
                    source="wait-timeout",
                )
            self._sleep(self._policy.poll_interval_seconds)

    def _cancel_and_drain_attempt_transport(
        self,
        *,
        identity: ProviderAttemptIdentity,
        job_id: str,
        step_id: str,
    ) -> Mapping[str, Any] | None:
        """Request cancellation and wait a bounded time for an exact terminal."""

        try:
            with self.__runtime_operation_scope(
                operation="cancel",
                identity=identity,
                job_id=job_id,
                step_id=step_id,
            ):
                terminal = self._runtime_cancel(job_id, step_id)
        except Exception:
            return None
        deadline = self._monotonic() + self._policy.terminal_wait_seconds
        while terminal.get("state") not in TERMINAL_STATES:
            if self._monotonic() >= deadline:
                return None
            self._sleep(self._policy.poll_interval_seconds)
            try:
                with self.__runtime_operation_scope(
                    operation="poll",
                    identity=identity,
                    job_id=job_id,
                    step_id=step_id,
                ):
                    terminal = self._runtime_poll(job_id, step_id)
            except Exception:
                return None
        return terminal

    def _record_protocol_rejection(
        self,
        *,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        physical_request_ordinal: int,
        request_sha256: str,
        failure_category: str,
        field_hints: tuple[str, ...],
        assistant_text: str,
    ) -> _ProviderAttemptState:
        if failure_category not in _PROTOCOL_REPAIR_INSTRUCTIONS:
            raise ProviderRuntimeBindingError(
                "provider correction received a non-correctable failure category"
            )
        existing = next(
            (
                item
                for item in state.protocol_rejections
                if item.physical_request_ordinal == physical_request_ordinal
            ),
            None,
        )
        if existing is not None:
            if (
                existing.request_sha256 != request_sha256
                or existing.failure_category != failure_category
                or existing.field_hints != field_hints
                or existing.assistant_text != assistant_text
            ):
                raise ProviderRuntimeConflictError(
                    "provider protocol rejection was replayed differently"
                )
            return state
        now = self._wall_clock_ms()
        return self._attempts.append(
            identity,
            event_type=_PROTOCOL_REJECTED_EVENT,
            fact=ProviderProtocolRejectedFact(
                identity=identity,
                physical_request_ordinal=physical_request_ordinal,
                request_sha256=request_sha256,
                failure_category=failure_category,
                repair_instruction=_PROTOCOL_REPAIR_INSTRUCTIONS[failure_category],
                field_hints=field_hints,
                assistant_text=assistant_text,
                rejected_at_unix_ms=now,
            ),
            occurred_at_unix_ms=now,
        )

    @staticmethod
    def _protocol_correction_limit(prepared: PreparedStepSnapshot) -> int:
        limits = prepared.budget_grant.reservation_limits
        if limits is None:
            raise ProviderRuntimeCorruptionError(
                "provider correction lacks its frozen Step reservation"
            )
        return limits.protocol_corrections

    def _continue_protocol_correction(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        exhausted_failure: ProviderFailureReceipt,
    ) -> ProviderExecutionResult:
        if not state.protocol_rejections:
            raise ProviderRuntimeConflictError(
                "provider correction lacks a protocol rejection"
            )
        rejected_ordinal = state.protocol_rejections[-1].physical_request_ordinal
        self._consume_attempt_terminal(
            identity=identity,
            state=state,
            physical_request_ordinal=rejected_ordinal,
        )
        if self._task_is_cancelling(identity.execution_id):
            if len(state.correction_physical_starts) > rejected_ordinal:
                return self._cancel_after_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            return self._persist_known_result(
                prepared=prepared,
                identity=identity,
                state=state,
                outcome_kind=ProviderOutcomeKind.CANCELLED,
                provider_output=None,
                failure=_failure(
                    ProviderFailureClass.CANCELLATION,
                    "provider_cancelled_after_start",
                    retryable=False,
                ),
            )
        limit = self._protocol_correction_limit(prepared)
        registration = self._routes.resolve(prepared.route)
        _artifact, prompt = self._read_prompt(prepared)
        ordinal = len(state.correction_intents) + 1
        if len(state.correction_intents) == len(state.protocol_rejections) - 1:
            if len(state.correction_physical_starts) >= limit:
                return self._persist_known_result(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    outcome_kind=ProviderOutcomeKind.FAILED,
                    provider_output=None,
                    failure=exhausted_failure,
                )
            rejection = state.protocol_rejections[-1]
            request = self._correction_job_request(
                prepared=prepared,
                identity=identity,
                registration=registration,
                prompt=prompt,
                correction_ordinal=ordinal,
                rejection=rejection,
            )
            now = self._wall_clock_ms()
            intent = ProviderCorrectionIntentFact(
                identity=identity,
                correction_ordinal=ordinal,
                predecessor_rejection_sha256=canonical_sha256(rejection),
                job_id=request.job_id,
                job_step_id=request.step_id,
                job_request_sha256=canonical_sha256(
                    request.model_dump(mode="json")
                ),
                requested_at_unix_ms=now,
            )
            state = self._attempts.append(
                identity,
                event_type=_CORRECTION_INTENT_EVENT,
                fact=intent,
                occurred_at_unix_ms=now,
            )
            self._inject_fault("correction_intent_committed")
        else:
            intent = state.correction_intents[-1]
            rejection = state.protocol_rejections[intent.correction_ordinal - 1]
            request = self._correction_job_request(
                prepared=prepared,
                identity=identity,
                registration=registration,
                prompt=prompt,
                correction_ordinal=intent.correction_ordinal,
                rejection=rejection,
            )
            if canonical_sha256(request.model_dump(mode="json")) != (
                intent.job_request_sha256
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider correction request changed after persistence"
                )

        ordinal = intent.correction_ordinal
        start = next(
            (
                item
                for item in state.correction_physical_starts
                if item.correction_ordinal == ordinal
            ),
            None,
        )
        start_committed_here = start is None
        if start is None:
            _main_session_checkpoint(identity.execution_id)
            if self._task_is_cancelling(identity.execution_id):
                return self._persist_known_result(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    outcome_kind=ProviderOutcomeKind.CANCELLED,
                    provider_output=None,
                    failure=_failure(
                        ProviderFailureClass.CANCELLATION,
                        "provider_cancelled_after_start",
                        retryable=False,
                    ),
                )
            now = self._wall_clock_ms()
            start = ProviderCorrectionPhysicalStartFact(
                identity=identity,
                correction_ordinal=ordinal,
                correction_intent_sha256=canonical_sha256(intent),
                physical_start_ref=(
                    "provider-correction-start-"
                    + canonical_sha256([identity.identity_sha256, ordinal])[:48]
                ),
                physical_started_at_unix_ms=now,
            )
            state = self._attempts.append(
                identity,
                event_type=_CORRECTION_PHYSICAL_STARTED_EVENT,
                fact=start,
                occurred_at_unix_ms=now,
            )
            self._inject_fault("correction_physical_start_committed")

        accepted = next(
            (
                item
                for item in state.correction_dispatch_acceptances
                if item.correction_ordinal == ordinal
            ),
            None,
        )
        if accepted is None and not start_committed_here:
            # A previous process may have sent this request. Never turn missing
            # acknowledgement into permission for a duplicate physical call.
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="correction-prior-submit-unacknowledged",
            )
        if accepted is None:
            if self._task_is_cancelling(identity.execution_id):
                return self._cancel_after_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            self._read_exact_authority(prepared=prepared, identity=identity)
            self._assert_runtime_atomic()
            resolved = self._resolve_runtime_route(prepared.route)
            self._assert_live_credential(resolved)
            _record_provider_attempt_probe(
                identity,
                "provider.correction-submit.entered",
            )
            record_timeline_event(
                "provider.correction-submit",
                caller="main",
                outcome="started",
                attempt_ordinal=ordinal,
                critical=True,
            )
            try:
                with self.__runtime_operation_scope(
                    operation="submit",
                    identity=identity,
                    job_id=request.job_id,
                    step_id=request.step_id,
                    request_sha256=intent.job_request_sha256,
                ):
                    submitted = self._runtime_submit(request)
            except Exception as error:
                category = _safe_provider_exception_category(error)
                _record_provider_attempt_probe(
                    identity,
                    f"provider.correction-submit.raised.{category}",
                )
                record_timeline_event(
                    "provider.correction-submit",
                    caller="main",
                    outcome="failed",
                    attempt_ordinal=ordinal,
                    block_reason_code=f"exception-{category}",
                    critical=True,
                )
                return self._unknown_terminal(
                    identity=identity,
                    state=state,
                    source="correction-submit-exception",
                    error=error,
                )
            _record_provider_attempt_probe(
                identity,
                "provider.correction-submit.returned",
            )
            record_timeline_event(
                "provider.correction-submit",
                caller="main",
                outcome="completed",
                attempt_ordinal=ordinal,
                critical=True,
            )
            if not self._submitted_route_matches(submitted, registration):
                return self._unknown_terminal(
                    identity=identity,
                    state=state,
                    source="correction-route-mismatch",
                )
            now = self._wall_clock_ms()
            accepted = ProviderCorrectionDispatchAcceptedFact(
                identity=identity,
                correction_ordinal=ordinal,
                correction_intent_sha256=canonical_sha256(intent),
                physical_start_fact_sha256=canonical_sha256(start),
                route_definition_fingerprint=(
                    registration.private_route_binding.definition_fingerprint or ""
                ),
                accepted_at_unix_ms=now,
            )
            state = self._attempts.append(
                identity,
                event_type=_CORRECTION_DISPATCH_ACCEPTED_EVENT,
                fact=accepted,
                occurred_at_unix_ms=now,
            )
            self._inject_fault("correction_runtime_submitted")
        return self._wait_for_correction_terminal(
            prepared=prepared,
            identity=identity,
            state=state,
            request=request,
            correction_ordinal=ordinal,
        )

    def _wait_for_correction_terminal(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        request: JobRequest,
        correction_ordinal: int,
    ) -> ProviderExecutionResult:
        deadline = self._monotonic() + self._policy.terminal_wait_seconds
        next_maintenance = None
        while True:
            if next_maintenance is None or self._monotonic() >= next_maintenance:
                _main_session_checkpoint(identity.execution_id)
                next_maintenance = self._monotonic() + MAIN_SESSION_HEARTBEAT_CADENCE_MS / 1000
            if self._task_is_cancelling(identity.execution_id):
                return self._cancel_after_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            try:
                with self.__runtime_operation_scope(
                    operation="poll",
                    identity=identity,
                    job_id=request.job_id,
                    step_id=request.step_id,
                ):
                    terminal = self._runtime_poll(request.job_id, request.step_id)
            except Exception as error:
                _main_session_checkpoint(identity.execution_id)
                return self._unknown_terminal(
                    identity=identity,
                    state=state,
                    source="correction-poll-exception",
                    error=error,
                )
            if terminal.get("state") in TERMINAL_STATES:
                _main_session_checkpoint(identity.execution_id)
                return self._materialize_terminal(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    terminal=terminal,
                    physical_request_ordinal=correction_ordinal,
                )
            if self._monotonic() >= deadline:
                _main_session_checkpoint(identity.execution_id)
                return self._unknown_terminal(
                    identity=identity,
                    state=state,
                    source="correction-timeout",
                )
            self._sleep(self._policy.poll_interval_seconds)

    @timed("provider.materialize-terminal")
    def _materialize_terminal(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        terminal: Mapping[str, Any],
        physical_request_ordinal: int = 0,
    ) -> ProviderExecutionResult:
        try:
            self._read_exact_authority(prepared=prepared, identity=identity)
            self._assert_runtime_atomic()
            runtime_route = self._resolve_runtime_route(prepared.route)
            self._assert_live_credential(runtime_route)
        except ProviderRuntimeError as error:
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="terminal-authority",
                error=error,
            )
        terminal_state = terminal.get("state")
        if terminal_state == "succeeded":
            correction_feedback: list[
                tuple[str, str, tuple[str, ...]]
            ] = []
            provider_output, failure = self._normalize_provider_output(
                terminal.get("output"),
                route=runtime_route,
                identity=identity,
                prepared=prepared,
                _correction_feedback=correction_feedback,
            )
            if failure is None:
                if provider_output is None:
                    raise ProviderRuntimeCorruptionError(
                        "normalized provider output lost its mapping shape"
                    )
                return self._persist_known_result(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    outcome_kind=ProviderOutcomeKind.SUCCEEDED,
                    provider_output=provider_output,
                    failure=None,
                )
            if correction_feedback:
                category, _instruction, field_hints = correction_feedback[0]
                raw_output = terminal.get("output")
                raw_data = (
                    raw_output.get("data")
                    if isinstance(raw_output, Mapping)
                    else None
                )
                assistant_text = (
                    raw_data.get("text") if isinstance(raw_data, Mapping) else None
                )
                if not isinstance(assistant_text, str) or not assistant_text:
                    raise ProviderRuntimeCorruptionError(
                        "provider correction lost its rejected assistant text"
                    )
                request_sha256 = (
                    state.claimed.job_request_sha256
                    if physical_request_ordinal == 0 and state.claimed is not None
                    else state.correction_intents[
                        physical_request_ordinal - 1
                    ].job_request_sha256
                )
                state = self._record_protocol_rejection(
                    identity=identity,
                    state=state,
                    physical_request_ordinal=physical_request_ordinal,
                    request_sha256=request_sha256,
                    failure_category=category,
                    field_hints=field_hints,
                    assistant_text=assistant_text,
                )
                self._inject_fault("protocol_rejection_committed")
                self._consume_attempt_terminal(
                    identity=identity,
                    state=state,
                    physical_request_ordinal=physical_request_ordinal,
                )
                return self._continue_protocol_correction(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                    exhausted_failure=failure,
                )
            return self._persist_known_result(
                prepared=prepared,
                identity=identity,
                state=state,
                outcome_kind=ProviderOutcomeKind.FAILED,
                provider_output=provider_output,
                failure=failure,
            )
        if terminal_state == "cancelled":
            return self._persist_known_result(
                prepared=prepared,
                identity=identity,
                state=state,
                outcome_kind=ProviderOutcomeKind.CANCELLED,
                provider_output=None,
                failure=_failure(
                    ProviderFailureClass.CANCELLATION,
                    "provider_cancelled_after_start",
                    retryable=False,
                ),
            )
        error = terminal.get("error")
        error_code = error.get("code") if isinstance(error, Mapping) else None
        safe_error_code = (
            error_code
            if isinstance(error_code, str)
            and error_code in _RUNTIME_TERMINAL_DIAGNOSTIC_CODES
            else None
        )
        _LOGGER.warning(
            "Provider terminal failure code=%s",
            safe_error_code or "unclassified",
        )
        retryable = bool(
            isinstance(error, Mapping) and error.get("retryability") == "automatic"
        )
        context_length_unsupported = (
            isinstance(error_code, str)
            and error_code == "llm.provider_context_length_unsupported"
        )
        return self._persist_known_result(
            prepared=prepared,
            identity=identity,
            state=state,
            outcome_kind=ProviderOutcomeKind.FAILED,
            provider_output=None,
            failure=_failure(
                ProviderFailureClass.PROVIDER_FAILURE,
                (
                    "provider_context_length_unsupported"
                    if context_length_unsupported
                    else "provider_execution_failed"
                ),
                retryable=retryable,
                runtime_error_code=safe_error_code,
            ),
        )

    def _normalize_provider_output(
        self,
        value: Any,
        *,
        route: _RuntimeRoute,
        identity: ProviderAttemptIdentity,
        prepared: PreparedStepSnapshot | None = None,
        _correction_feedback: list[
            tuple[str, str, tuple[str, ...]]
        ] | None = None,
    ) -> tuple[_AcceptedManagedProviderOutput | None, ProviderFailureReceipt | None]:
        protocol_failure = _failure(
            ProviderFailureClass.PROTOCOL_FAILURE,
            "provider_protocol_failed",
            retryable=False,
        )

        def failed(
            category: str,
            failure: ProviderFailureReceipt = protocol_failure,
            *,
            validation_error: Exception | None = None,
        ) -> tuple[dict[str, JsonValue] | None, ProviderFailureReceipt]:
            if (
                _correction_feedback is not None
                and category in _CORRECTABLE_OUTPUT_FAILURE_CATEGORIES
            ):
                safe_category = _SAFE_CORRECTION_CATEGORY[category]
                _correction_feedback.append(
                    (
                        safe_category,
                        _PROTOCOL_REPAIR_INSTRUCTIONS[safe_category],
                        (
                            _provider_validation_field_hints(validation_error)
                            if validation_error is not None
                            else ()
                        ),
                    )
                )
            _LOGGER.warning(
                "workbench.provider.output_failure attempt_digest=%s category=%s diagnostic=%s",
                identity.identity_sha256,
                category,
                _provider_output_failure_diagnostic(
                    value,
                    max_text_bytes=self._policy.max_canonical_result_bytes,
                    validation_error=validation_error,
                ),
            )
            return None, failure

        if not isinstance(value, dict):
            return failed("transport")
        transport_output = {
            key: item for key, item in value.items() if key != "usage"
        }
        try:
            if (
                len(canonical_json_bytes(transport_output))
                > self._policy.max_canonical_result_bytes
            ):
                return failed("result_size")
        except ValueError:
            return failed("transport")
        binding = route.registration.private_route_binding
        private_values = {
            binding.channel_id,
            binding.provider_id,
            binding.model_id,
            binding.adapter_id,
            binding.credential_ref or "",
        }
        channel = route.channel
        if channel.api_key:
            private_values.add(channel.api_key)
        if _contains_private_result_material(
            transport_output,
            private_values,
            secret_values={channel.api_key} if channel.api_key else set(),
        ):
            return failed("private_material", _failure(
                ProviderFailureClass.RESULT_REDACTED,
                "provider_result_redacted",
                retryable=False,
            ))
        if "data" not in value or set(value) - _PROVIDER_OUTPUT_KEYS:
            return failed("transport")
        transport_data = transport_output.get("data")
        artifacts = transport_output.get("artifacts", [])
        if (
            not isinstance(transport_data, Mapping)
            or set(transport_data) - _MANAGED_PROVIDER_TRANSPORT_DATA_KEYS
            or not isinstance(transport_data.get("text"), str)
            or not isinstance(artifacts, list)
            or artifacts
        ):
            return failed("transport")
        for metadata_key in (
            "finish_reason",
            "provider_response_id",
            "status",
        ):
            metadata_value = transport_data.get(metadata_key)
            if metadata_value is not None and not isinstance(metadata_value, str):
                return failed("transport")
        reasoning = transport_data.get("reasoning")
        if reasoning is not None and not isinstance(reasoning, str):
            return failed("transport")
        if transport_data.get("finish_reason") == "length":
            return failed(
                "provider_length",
                _failure(
                    ProviderFailureClass.PROVIDER_FAILURE,
                    "provider_response_length_exceeded",
                    retryable=False,
                ),
            )
        prompt = None
        if prepared is not None:
            try:
                frozen_prompt = self._read_prompt(prepared)[1]
                prompt = frozen_prompt.accepted_model_safe_payload()
            except (ProviderRuntimeError, TypeError, ValueError) as error:
                raise ProviderRuntimeCorruptionError(
                    "provider result lost its frozen model-safe prompt"
                ) from error
        try:
            payload = accept_managed_provider_generation_text(
                transport_data["text"],
                prompt=prompt,
            )
        except (ManagedProviderWireError, TypeError, ValueError) as error:
            return failed(
                _provider_output_failure_category(error),
                validation_error=error,
            )
        try:
            _validate_managed_provider_step_proposal(
                payload,
                prepared,
                prompt,
                progress_semantic_authority=(
                    lambda progress: self._authority.validate_progress_semantics(
                        prepared=prepared,
                        proposal=progress,
                    )
                ),
                terminal_semantic_authority=(
                    lambda terminal: self._authority.validate_terminal_semantics(
                        prepared=prepared,
                        proposal=terminal,
                    )
                ),
            )
        except _ManagedProviderProposalRejected as error:
            return failed(
                (
                    "action_unavailable"
                    if isinstance(error, _ManagedProviderActionUnavailable)
                    else "proposal_authority"
                ),
                _failure(
                    ProviderFailureClass.PROTOCOL_FAILURE,
                    "provider_proposal_rejected",
                    retryable=False,
                ),
                validation_error=error,
            )
        try:
            normalized = _AcceptedManagedProviderOutput(payload=payload)
            if (
                len(canonical_json_bytes(normalized.canonical))
                > self._policy.max_canonical_result_bytes
            ):
                return failed("result_size")
        except (TypeError, ValueError):
            return failed("canonical_serialization")
        return normalized, None

    def _known_failure(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        failure: ProviderFailureReceipt,
    ) -> ProviderExecutionResult:
        return self._persist_known_result(
            prepared=prepared,
            identity=identity,
            state=state,
            outcome_kind=ProviderOutcomeKind.FAILED,
            provider_output=None,
            failure=failure,
        )

    def _cancel_before_physical(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
    ) -> ProviderExecutionResult:
        if state.physical_start is not None:
            raise ProviderRuntimeCorruptionError(
                "cancelled_not_started cannot follow a physical-start marker"
            )
        return self._persist_known_result(
            prepared=prepared,
            identity=identity,
            state=state,
            outcome_kind=ProviderOutcomeKind.CANCELLED,
            provider_output=None,
            failure=_failure(
                ProviderFailureClass.CANCELLATION,
                "provider_cancelled_not_started",
                retryable=False,
            ),
        )

    def _cancel_after_physical(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
    ) -> ProviderExecutionResult:
        if state.claimed is None or state.physical_start is None:
            raise ProviderRuntimeCorruptionError(
                "post-start cancellation lacks its may-have-sent marker"
            )
        _main_session_checkpoint(identity.execution_id)
        physical_request_ordinal = len(state.correction_physical_starts)
        if physical_request_ordinal:
            job_id, job_step_id = self._correction_job_ids(
                identity,
                physical_request_ordinal,
            )
        else:
            job_id = state.claimed.job_id
            job_step_id = state.claimed.job_step_id
        terminal = self._cancel_and_drain_attempt_transport(
            identity=identity,
            job_id=job_id,
            step_id=job_step_id,
        )
        _main_session_checkpoint(identity.execution_id)
        if isinstance(terminal, Mapping) and terminal.get("state") in TERMINAL_STATES:
            return self._materialize_terminal(
                prepared=prepared,
                identity=identity,
                state=state,
                terminal=terminal,
                physical_request_ordinal=physical_request_ordinal,
            )
        return self._unknown_terminal(
            identity=identity,
            state=state,
            source="cancel-drain-incomplete",
        )

    @timed("provider.persist-result")
    def _persist_known_result(
        self,
        *,
        prepared: PreparedStepSnapshot,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        outcome_kind: ProviderOutcomeKind,
        provider_output: Mapping[str, JsonValue] | _AcceptedManagedProviderOutput | None,
        failure: ProviderFailureReceipt | None,
    ) -> ProviderExecutionResult:
        if state.claimed is None:
            raise ProviderRuntimeCorruptionError(
                "provider result lacks its claimed Attempt fact"
            )
        now = self._wall_clock_ms()
        envelope = ProviderCanonicalResultEnvelope.create(
            identity=identity,
            provider_request_sha256=state.claimed.provider_request_sha256,
            prompt_sha256=state.claimed.prompt_artifact.sha256,
            private_route_fingerprint=state.claimed.private_route_fingerprint,
            outcome_kind=outcome_kind.value,
            provider_output=provider_output,
            failure=failure,
            completed_at_unix_ms=now,
        )
        prepared_payload = prepare_artifact_payload(envelope, encoding=ArtifactEncoding.CANONICAL_JSON)
        encoded = prepared_payload.encoded
        if len(encoded) > self._policy.max_canonical_result_bytes:
            envelope = ProviderCanonicalResultEnvelope.create(
                identity=identity,
                provider_request_sha256=state.claimed.provider_request_sha256,
                prompt_sha256=state.claimed.prompt_artifact.sha256,
                private_route_fingerprint=state.claimed.private_route_fingerprint,
                outcome_kind=ProviderOutcomeKind.FAILED.value,
                provider_output=None,
                failure=_failure(
                    ProviderFailureClass.PROTOCOL_FAILURE,
                    "provider_protocol_failed",
                    retryable=False,
                ),
                completed_at_unix_ms=now,
            )
            prepared_payload = prepare_artifact_payload(envelope, encoding=ArtifactEncoding.CANONICAL_JSON)
            encoded = prepared_payload.encoded
            outcome_kind = ProviderOutcomeKind.FAILED
            failure = envelope.failure
        if len(encoded) > self._policy.max_canonical_result_bytes:
            if state.physical_start is None:
                raise ProviderRuntimeCorruptionError(
                    "pre-dispatch provider failure exceeds the result bound"
                )
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="result-envelope-oversize",
            )
        projection_bundle = None
        descriptor = None
        service = None
        try:
            with self._result_artifact_write_fence(identity) as startup_write:
                artifact_port = _ProviderResultArtifactPort(
                    self._task_store, identity.execution_id, startup_write,
                )
                if outcome_kind is ProviderOutcomeKind.SUCCEEDED:
                    from .provider_work_products import (
                        PROVIDER_WORK_PRODUCT_PROJECTOR_REF,
                        PROVIDER_WORK_PRODUCT_PROJECTOR_REVISION,
                    )

                    ingress = ArtifactIngress(
                        execution_id=identity.execution_id,
                        owner=prepared.step.owner,
                        source_kind=ArtifactSourceKind.PROVIDER_RESULT,
                        generation=prepared.step.generation,
                        created_sequence=(
                            self._task_store.load_head(identity.execution_id).sequence + 1
                        ),
                        call_ref=identity.step_id,
                        attempt_ref=identity.attempt_id,
                        result_ref=f"provider-result-{identity.identity_sha256[:48]}",
                        terminal_state=ArtifactTerminalState.SUCCEEDED,
                        route_fingerprint_sha256=state.claimed.private_route_fingerprint,
                        media_type=PROVIDER_RESULT_MEDIA_TYPE,
                        encoding=ArtifactEncoding.CANONICAL_JSON,
                        size_bytes=len(encoded),
                        content_sha256=hashlib.sha256(encoded).hexdigest(),
                        provenance_ref=f"provider-origin-{identity.identity_sha256[:48]}",
                        projector_ref=PROVIDER_WORK_PRODUCT_PROJECTOR_REF,
                        projector_revision=PROVIDER_WORK_PRODUCT_PROJECTOR_REVISION,
                        acquired_at_unix_ms=now,
                    )
                    service = ArtifactIngressService(
                        artifact_store=artifact_port,
                        projector_registry=self._projector_registry,
                    )
                    with timing_span("provider.result-ingest"):
                        descriptor = service.ingest(ingress, prepared_payload)
                    artifact = descriptor.artifact
                    # Ingress already verified these exact bytes and ArtifactRef.
                    canonical_verified = True
                else:
                    with timing_span("provider.result-write-verify"):
                        artifact = artifact_port.put_artifact(
                            identity.execution_id, encoded,
                            media_type=PROVIDER_RESULT_MEDIA_TYPE,
                        )
                        recovered = artifact_port.read_artifact(
                            identity.execution_id,
                            artifact,
                        )
                        canonical_verified = (
                            recovered == encoded
                            and artifact.sha256 == hashlib.sha256(encoded).hexdigest()
                            and artifact.artifact_ref == f"artifact:{artifact.sha256}"
                            and artifact.media_type == PROVIDER_RESULT_MEDIA_TYPE
                            and artifact.size_bytes == len(encoded)
                        )
        except Exception as exc:
            if state.physical_start is None:
                raise ProviderRuntimeCorruptionError(
                    "pre-dispatch provider failure artifact could not be persisted"
                ) from exc
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="result-persist-exception",
                error=exc,
            )
        if not canonical_verified:
            if state.physical_start is None:
                raise ProviderRuntimeCorruptionError(
                    "pre-dispatch provider failure artifact did not verify"
                )
            return self._unknown_terminal(
                identity=identity,
                state=state,
                source="result-persist-verification",
            )
        if descriptor is not None and service is not None:
            try:
                with self._result_artifact_write_fence(identity):
                    with timing_span("provider.result-project"):
                        projection_bundle = service._project_prepared(descriptor, prepared_payload)
            except Exception:
                _LOGGER.warning(
                    "Provider result is durable but its derived model projection "
                    "could not be created execution_id=%s step_id=%s attempt_id=%s",
                    identity.execution_id,
                    identity.step_id,
                    identity.attempt_id,
                    exc_info=True,
                )
        self._task_store._cached_live_value(
            identity.execution_id, "provider.accepted-result-envelope.v1",
            (artifact.sha256, encoded), lambda: envelope,
            immutable=True, replace_namespace=True,
        )
        self._inject_fault("result_artifact_committed")
        result_fact = ProviderResultDurableFact(
            identity=identity,
            claimed_fact_sha256=canonical_sha256(state.claimed),
            physical_start_fact_sha256=(
                canonical_sha256(state.physical_start)
                if state.physical_start is not None
                else None
            ),
            dispatch_accepted_fact_sha256=(
                canonical_sha256(state.dispatch_accepted)
                if state.dispatch_accepted is not None
                else None
            ),
            result_artifact=artifact,
            outcome_kind=outcome_kind.value,
            failure=failure,
            result_durable_at_unix_ms=now,
            projection_bundle=projection_bundle,
        )
        state = self._attempts.append(
            identity,
            event_type=_RESULT_DURABLE_EVENT,
            fact=result_fact,
            occurred_at_unix_ms=now,
            artifact_refs=(
                projection_bundle.lineage_artifact_refs
                if projection_bundle is not None else (artifact,)
            ),
        )
        record_timeline_event(
            "provider.result-durable",
            caller="main",
            outcome=outcome_kind.value,
            critical=True,
        )
        self._inject_fault("result_durable")
        return self._finalize_known(identity=identity, state=state)

    @timed("provider.finalize-known")
    def _finalize_known(
        self,
        *,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
    ) -> ProviderExecutionResult:
        if state.result_durable is not None:
            self._consume_attempt_terminal(identity=identity, state=state)
        if state.terminal is not None:
            return self._terminal_result(state.terminal)
        if state.claimed is None or state.result_durable is None:
            raise ProviderRuntimeCorruptionError(
                "provider terminalization lacks a durable result"
            )
        result = state.result_durable
        envelope = self._read_result_envelope(
            identity=identity,
            provider_request_sha256=state.claimed.provider_request_sha256,
            artifact=result.result_artifact,
        )
        if (
            envelope.outcome_kind != result.outcome_kind
            or envelope.failure != result.failure
        ):
            raise ProviderRuntimeCorruptionError(
                "provider durable-result fact conflicts with its artifact"
            )
        now = self._wall_clock_ms()
        receipt = ProviderAttemptTerminalReceipt.create(
            receipt_ref=f"provider-receipt-{identity.identity_sha256[:48]}",
            identity=identity,
            provider_request_sha256=state.claimed.provider_request_sha256,
            effect_claim_sha256=state.claimed.effect_claim_sha256,
            state="completed",
            outcome_kind=ProviderOutcomeKind(result.outcome_kind),
            result_artifact=result.result_artifact,
            failure=result.failure,
            result_durable_fact_sha256=canonical_sha256(result),
            physical_start_fact_sha256=(
                canonical_sha256(state.physical_start)
                if state.physical_start is not None
                else None
            ),
            terminal_at_unix_ms=now,
        )
        state = self._attempts.append(
            identity,
            event_type=_TERMINAL_EVENT,
            fact=receipt,
            occurred_at_unix_ms=now,
            artifact_refs=(result.result_artifact,),
        )
        self._inject_fault("terminal_committed")
        if state.terminal is None:
            raise ProviderRuntimeCorruptionError(
                "provider known terminal commit was not readable"
            )
        return self._execution_result_from_receipt(state.terminal)

    def _unknown_terminal(
        self,
        *,
        identity: ProviderAttemptIdentity,
        state: _ProviderAttemptState,
        source: str,
        error: BaseException | None = None,
    ) -> ProviderExecutionResult:
        if source not in _PROVIDER_UNKNOWN_SOURCES:
            raise ProviderRuntimeCorruptionError(
                "provider outcome_unknown lacks a safe source category"
            )
        exception_category = _safe_provider_exception_category(error)
        _record_provider_exception_probe(identity, "unknown", error)
        acceptance = (
            "accepted" if state.dispatch_accepted is not None else "unaccepted"
        )
        _record_provider_attempt_probe(
            identity,
            f"provider.unknown.{source}.{exception_category}.{acceptance}",
        )
        record_timeline_event(
            "provider.outcome-unknown",
            caller="main",
            outcome="recorded",
            block_reason_code=source,
            critical=True,
        )
        if state.terminal is not None:
            return self._terminal_result(state.terminal)
        if state.claimed is None or state.physical_start is None:
            raise ProviderRuntimeCorruptionError(
                "outcome_unknown requires a durable physical-start fact"
            )
        now = self._wall_clock_ms()
        receipt = ProviderAttemptTerminalReceipt.create(
            receipt_ref=f"provider-receipt-{identity.identity_sha256[:48]}",
            identity=identity,
            provider_request_sha256=state.claimed.provider_request_sha256,
            effect_claim_sha256=state.claimed.effect_claim_sha256,
            state="outcome_unknown",
            outcome_kind=ProviderOutcomeKind.OUTCOME_UNKNOWN,
            result_artifact=None,
            failure=None,
            result_durable_fact_sha256=None,
            physical_start_fact_sha256=canonical_sha256(state.physical_start),
            terminal_at_unix_ms=now,
        )
        state = self._attempts.append(
            identity,
            event_type=_TERMINAL_EVENT,
            fact=receipt,
            occurred_at_unix_ms=now,
        )
        self._inject_fault("terminal_committed")
        if state.terminal is None:
            raise ProviderRuntimeCorruptionError(
                "provider unknown terminal commit was not readable"
            )
        return self._terminal_result(state.terminal)

    def provider_bindings(
        self,
        provider_ref: str,
    ) -> tuple[PrivateRouteBinding, ...]:
        """Expose immutable route bindings for controller revocation checks."""

        return tuple(
            registration.private_route_binding
            for registration in self._routes.registrations_for_provider(provider_ref)
        )

    def inspect_attempt(
        self,
        *,
        execution_id: str,
        step_id: str,
        attempt_id: str,
    ) -> ProviderAttemptInspection:
        identity = ProviderAttemptIdentity.create(
            execution_id=execution_id,
            step_id=step_id,
            attempt_id=attempt_id,
        )
        state = self._attempts.read(identity)
        if state.terminal is not None:
            self._terminal_result(state.terminal)
        elif state.result_durable is not None:
            if state.claimed is None:
                raise ProviderRuntimeCorruptionError(
                    "provider result inspection lacks its claimed fact"
                )
            envelope = self._read_result_envelope(
                identity=identity,
                provider_request_sha256=state.claimed.provider_request_sha256,
                artifact=state.result_durable.result_artifact,
            )
            if (
                envelope.outcome_kind != state.result_durable.outcome_kind
                or envelope.failure != state.result_durable.failure
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider Attempt inspection found a conflicting result"
                )
        return ProviderAttemptInspection(
            identity=identity,
            phase=state.phase,
            result_artifact=(
                state.result_durable.result_artifact
                if state.result_durable is not None
                else None
            ),
            terminal_receipt=state.terminal,
        )

    def read_terminal_receipt(
        self,
        *,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
        allow_cancelled_intent: bool = False,
    ) -> ProviderAttemptTerminalReceipt:
        """Read a bound terminal outcome without interpreting it as model success."""

        if (
            type(prepared) is not PreparedStepSnapshot
            or type(cursor) is not StepExecutionCursor
            or (
                cursor.kind not in {
                    CursorKind.PROVIDER_COMPLETED, CursorKind.PROVIDER_OUTCOME_UNKNOWN
                }
                and not (allow_cancelled_intent and cursor.kind is CursorKind.PROVIDER_INTENT)
            )
            or (cursor.kind is not CursorKind.PROVIDER_INTENT and cursor.receipt_ref is None)
            or cursor.step_id != prepared.step.step_id
        ):
            raise ProviderRuntimeBindingError(
                "provider terminal read requires one durable terminal cursor"
            )
        identity = self._identity(prepared, cursor.attempt_id)
        with self._attempts.dispatch_guard(identity):
            authority = self._read_exact_authority(
                prepared=prepared,
                identity=identity,
            )
            state = self._attempts._read_fenced(identity)
            terminal = state.terminal
            mismatches = []
            pending = cursor.kind is CursorKind.PROVIDER_INTENT
            if pending and (
                cursor != authority.provider_intent
                or self._authority._reader.read_lifecycle_view(identity.execution_id)
                .task_execution.lifecycle_state is not TaskLifecycleState.CANCELLING
            ):
                mismatches.append("unreconciled_intent_authority")
            if terminal is None:
                mismatches.append("terminal_missing")
            elif not pending:
                known = cursor.kind is CursorKind.PROVIDER_COMPLETED
                if (terminal.state == "completed") != known:
                    mismatches.append("terminal_state")
                if known and terminal.result_artifact is None:
                    mismatches.append("result_artifact_missing")
                elif terminal.result_artifact is not None:
                    if terminal.result_artifact.sha256 != cursor.result_sha256:
                        mismatches.append("result_sha256")
                elif cursor.result_sha256 is not None:
                    mismatches.append("unknown_result_sha256")
                if terminal.receipt_ref != cursor.receipt_ref:
                    mismatches.append("receipt_ref")
            if authority.provider_intent.attempt_id != cursor.attempt_id:
                mismatches.append("attempt_id")
            if cursor.request_sha256 != authority.provider_intent.request_sha256:
                mismatches.append("request_sha256")
            if cursor.frozen_step_sha256 != prepared.frozen_snapshot_sha256:
                mismatches.append("frozen_step_sha256")
            if mismatches:
                raise ProviderRuntimeCorruptionError(
                    "provider terminal cursor lacks its exact durable receipt: "
                    + ", ".join(mismatches)
                )
            assert terminal is not None
            self._terminal_result(terminal)
            return terminal

    def prove_canonical_result(
        self,
        *,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
    ) -> CanonicalProviderResultProof:
        """Re-read artifact-first success evidence; never trust model-supplied refs."""

        terminal = self.read_terminal_receipt(prepared=prepared, cursor=cursor)
        if (
            terminal.outcome_kind is not ProviderOutcomeKind.SUCCEEDED
            or terminal.result_artifact is None
        ):
            raise ProviderRuntimeCorruptionError(
                "provider completed cursor lacks its canonical success artifact: "
                f"outcome_kind={terminal.outcome_kind.value}"
            )
        identity = self._identity(prepared, cursor.attempt_id)
        with self._attempts.dispatch_guard(identity):
            envelope = self._read_result_envelope(
                identity=identity,
                provider_request_sha256=terminal.provider_request_sha256,
                artifact=terminal.result_artifact,
            )
            canonical_result = envelope.model_dump(mode="json")
            values = {
                "schema_version": PROVIDER_ATTEMPT_SCHEMA_VERSION,
                "execution_id": identity.execution_id,
                "step_id": identity.step_id,
                "provider_attempt_id": identity.attempt_id,
                "provider_receipt_ref": terminal.receipt_ref,
                "provider_terminal_receipt_sha256": terminal.receipt_sha256,
                "provider_result_artifact": terminal.result_artifact,
                "provider_result_sha256": terminal.result_artifact.sha256,
                "provider_result_envelope_sha256": envelope.envelope_sha256,
                "frozen_step_sha256": prepared.frozen_snapshot_sha256,
                "prompt_sha256": envelope.prompt_sha256,
                "canonical_result": canonical_result,
            }
            proof = CanonicalProviderResultProof(
                **values,
                proof_sha256=canonical_sha256(
                    {
                        key: (
                            value.model_dump(mode="json")
                            if isinstance(value, WorkbenchV2Contract)
                            else value
                        )
                        for key, value in values.items()
                    }
                ),
            )
            proof._bind_accepted_managed_payload(envelope.accepted_managed_payload())
            return proof


del _provider_exact_dispatch_guard
del _provider_submit_is_dispatch_authorized


def _read_verified_provider_bundle(
    *,
    task_store: TaskExecutionStore,
    prepared: PreparedStepSnapshot,
    state: _ProviderAttemptState,
) -> ProjectedArtifactBundle | None:
    claimed, result, terminal = state.claimed, state.result_durable, state.terminal
    if claimed is None or terminal is None:
        raise ProviderRuntimeCorruptionError("provider projection has no terminal authority")
    WorkbenchRuntimeProviderAtomicExecutor._assert_claimed_prepared_binding(
        prepared=prepared, identity=state.identity, claimed=claimed,
    )
    if result is None or result.projection_bundle is None:
        return None
    bundle = result.projection_bundle
    descriptor = bundle.descriptor
    if (
        terminal.result_durable_fact_sha256 != canonical_sha256(result)
        or terminal.result_artifact != descriptor.artifact
        or descriptor.owner != prepared.step.owner
        or descriptor.generation != prepared.step.generation
        or descriptor.route_fingerprint_sha256 != claimed.private_route_fingerprint
    ):
        raise ProviderRuntimeCorruptionError("provider projection binding conflicts")
    accepted = task_store._cached_live_value(
        state.identity.execution_id,
        f"provider-runtime-bundle:{state.identity.identity_sha256}",
        (id(claimed), id(result), id(terminal)),
        lambda: (state, _accept_provider_bundle_artifacts(task_store=task_store, state=state)),
        immutable=True,
        replace_namespace=True,
    )
    return accepted[1]


def _accepted_result_envelope(task_store, execution_id, artifact, encoded):
    def accept():
        envelope = ProviderCanonicalResultEnvelope.model_validate_json(encoded)
        if canonical_json_bytes(envelope) != encoded:
            raise ValueError("provider result artifact is not canonical")
        return envelope

    return task_store._cached_live_value(
        execution_id, "provider.accepted-result-envelope.v1",
        (artifact.sha256, encoded), accept,
        immutable=True, replace_namespace=True,
    )


def _accept_provider_bundle_artifacts(
    *, task_store: TaskExecutionStore, state: _ProviderAttemptState,
) -> ProjectedArtifactBundle:
    """Accept immutable bundle bytes once within the owning runtime epoch."""
    claimed, result = state.claimed, state.result_durable
    bundle = result.projection_bundle
    descriptor = bundle.descriptor
    try:
        with probe_operation("provider.bundle.canonical-read"):
            canonical = task_store.read_artifact(
                state.identity.execution_id, descriptor.artifact
            )
        with probe_operation("provider.bundle.canonical-parse"):
            envelope = _accepted_result_envelope(
                task_store, state.identity.execution_id, descriptor.artifact, canonical,
            )
        if (
            envelope.identity != state.identity
            or envelope.provider_request_sha256 != claimed.provider_request_sha256
            or envelope.prompt_sha256 != claimed.prompt_artifact.sha256
            or envelope.private_route_fingerprint != claimed.private_route_fingerprint
            or envelope.outcome_kind != result.outcome_kind
        ):
            raise ValueError("canonical provider output authority conflicts")
        for role, projection in (
            ("model", bundle.model),
            ("ledger", bundle.ledger),
            ("ui-diagnostic", bundle.ui_diagnostic),
        ):
            with probe_operation(f"provider.bundle.{role}-read"):
                observed = task_store.read_artifact(
                    state.identity.execution_id, projection.artifact,
                )
            with probe_operation(f"provider.bundle.{role}-compare"):
                expected = canonical_json_bytes(projection.payload)
            if observed != expected:
                raise ValueError("provider projection bytes conflict")
    except (StoreError, ValueError) as exc:
        raise ProviderRuntimeCorruptionError("provider projection artifact did not verify") from exc
    return bundle


def read_provider_projection_bundle(
    *,
    task_store: TaskExecutionStore,
    prepared: PreparedStepSnapshot,
    cursor: StepExecutionCursor,
) -> ProjectedArtifactBundle | None:
    """Read already-committed B07 products at a verified B05 terminal cursor."""
    if (
        cursor.kind not in {CursorKind.PROVIDER_COMPLETED, CursorKind.PROVIDER_OUTCOME_UNKNOWN}
        or cursor.step_id != prepared.step.step_id
        or cursor.request_sha256 != prepared.provider_request_sha256
        or cursor.frozen_step_sha256 != prepared.frozen_snapshot_sha256
    ):
        raise ProviderRuntimeBindingError("provider projection requires an exact terminal cursor")
    identity = ProviderAttemptIdentity.create(
        execution_id=prepared.activation.execution_id,
        step_id=prepared.step.step_id,
        attempt_id=cursor.attempt_id,
    )
    with probe_operation("provider.bundle.attempt-state-read"):
        state = _ProviderAttemptStore.read_existing(task_store, identity)
    terminal = state.terminal
    if terminal is None or (
        terminal.receipt_ref != cursor.receipt_ref
        or (terminal.state == "completed") != (cursor.kind is CursorKind.PROVIDER_COMPLETED)
        or (terminal.result_artifact.sha256 if terminal.result_artifact else None)
        != cursor.result_sha256
    ):
        raise ProviderRuntimeCorruptionError("provider projection terminal cursor conflicts")
    return _read_verified_provider_bundle(task_store=task_store, prepared=prepared, state=state)


def read_provider_attempt_transcript_facts(
    *,
    task_store: TaskExecutionStore,
    prepared: PreparedStepSnapshot,
    cursor: StepExecutionCursor,
) -> tuple[ProviderTranscriptFact, ...]:
    """Project safe metadata from one exact B05-bound provider Attempt.

    This deliberately does not read the prompt artifact or canonical provider
    result. Business-visible assistant content is obtained separately from the
    verified B07 work-product projection.
    """

    if (
        cursor.kind
        not in {
            CursorKind.PROVIDER_INTENT,
            CursorKind.PROVIDER_COMPLETED,
            CursorKind.PROVIDER_OUTCOME_UNKNOWN,
        }
        or cursor.step_id != prepared.step.step_id
        or cursor.request_sha256 != prepared.provider_request_sha256
        or cursor.frozen_step_sha256 != prepared.frozen_snapshot_sha256
    ):
        raise ProviderRuntimeBindingError(
            "provider transcript requires an exact B05 provider cursor"
        )
    identity = ProviderAttemptIdentity.create(
        execution_id=prepared.activation.execution_id,
        step_id=prepared.step.step_id,
        attempt_id=cursor.attempt_id,
    )
    transactions = _ProviderAttemptStore.read_known_transactions_readonly(
        task_store, identity
    )
    facts: list[ProviderTranscriptFact] = []
    timestamp_fields = {
        _ATTEMPT_CLAIMED_EVENT: ("claimed", "claimed_at_unix_ms", "claimed"),
        _PHYSICAL_STARTED_EVENT: (
            "physical_started", "physical_started_at_unix_ms", "running"
        ),
        _DISPATCH_ACCEPTED_EVENT: (
            "dispatch_accepted", "accepted_at_unix_ms", "accepted"
        ),
    }
    correction_fields = {
        _CORRECTION_INTENT_EVENT: (
            "correction_intent", "requested_at_unix_ms", "requested"
        ),
        _CORRECTION_PHYSICAL_STARTED_EVENT: (
            "correction_physical_started", "physical_started_at_unix_ms", "running"
        ),
        _CORRECTION_DISPATCH_ACCEPTED_EVENT: (
            "correction_dispatch_accepted", "accepted_at_unix_ms", "accepted"
        ),
    }

    def nonnegative_int(payload: Mapping[str, JsonValue], field: str) -> int:
        value = payload.get(field)
        if type(value) is not int or value < 0:
            raise ProviderRuntimeCorruptionError(
                f"provider transcript {field} is invalid"
            )
        return value

    def exact_identity(payload: Mapping[str, JsonValue]) -> None:
        value = payload.get("identity")
        if not isinstance(value, Mapping):
            raise ProviderRuntimeCorruptionError(
                "provider transcript identity is invalid"
            )
        try:
            payload_identity = ProviderAttemptIdentity.model_validate(
                dict(value)
            )
        except ValueError as error:
            raise ProviderRuntimeCorruptionError(
                "provider transcript identity is invalid"
            ) from error
        if payload_identity != identity:
            raise ProviderRuntimeCorruptionError(
                "provider transcript belongs to another Attempt"
            )

    def safe_failure(payload: Mapping[str, JsonValue]) -> ProviderFailureReceipt | None:
        value = payload.get("failure")
        if value is None:
            return None
        if not isinstance(value, Mapping):
            raise ProviderRuntimeCorruptionError(
                "provider transcript failure is invalid"
            )
        selected = {
            field: value.get(field)
            for field in ("schema_version", "failure_class", "failure_code", "retryable")
        }
        if "runtime_error_code" in value:
            selected["runtime_error_code"] = value["runtime_error_code"]
        try:
            return ProviderFailureReceipt.model_validate_json(
                canonical_json_bytes(selected)
            )
        except ValueError as error:
            raise ProviderRuntimeCorruptionError(
                "provider transcript failure is invalid"
            ) from error

    for transaction in transactions:
        if (
            transaction.ledger_kind != PROVIDER_ATTEMPT_LEDGER_KIND
            or len(transaction.events) != 1
        ):
            raise ProviderRuntimeCorruptionError(
                "provider transcript transaction shape is invalid"
            )
        event = transaction.events[0]
        event_type = event.event_type
        payload = event.payload
        if payload.get("schema_version") != PROVIDER_ATTEMPT_SCHEMA_VERSION:
            raise ProviderRuntimeCorruptionError(
                "provider transcript fact schema is invalid"
            )
        exact_identity(payload)
        if event_type in timestamp_fields:
            kind, timestamp_field, status = timestamp_fields[event_type]
            facts.append(ProviderTranscriptFact(
                kind=kind,
                source_sequence=transaction.sequence,
                occurred_at_unix_ms=nonnegative_int(payload, timestamp_field),
                status=status,
            ))
            continue
        if event_type == _PROTOCOL_REJECTED_EVENT:
            category = payload.get("failure_category")
            repair = payload.get("repair_instruction")
            raw_hints = payload.get("field_hints")
            if (
                not isinstance(category, str)
                or category not in _PROTOCOL_REPAIR_INSTRUCTIONS
                or repair != _PROTOCOL_REPAIR_INSTRUCTIONS[category]
                or not isinstance(raw_hints, Sequence)
                or isinstance(raw_hints, (str, bytes, bytearray))
                or len(raw_hints) > 8
                or len(set(raw_hints)) != len(raw_hints)
                or any(
                    not isinstance(hint, str)
                    or len(hint) > 512
                    or re.fullmatch(r"[A-Za-z0-9_.:@/+;,=\-]{1,512}", hint) is None
                    for hint in raw_hints
                )
            ):
                raise ProviderRuntimeCorruptionError(
                    "provider transcript protocol detail is invalid"
                )
            facts.append(ProviderTranscriptFact(
                kind="protocol_rejected",
                source_sequence=transaction.sequence,
                occurred_at_unix_ms=nonnegative_int(payload, "rejected_at_unix_ms"),
                status="rejected",
                failure_category=category,
                repair_instruction=repair,
                field_hints=tuple(raw_hints),
            ))
            continue
        if event_type in correction_fields:
            kind, timestamp_field, status = correction_fields[event_type]
            ordinal = nonnegative_int(payload, "correction_ordinal")
            if ordinal < 1:
                raise ProviderRuntimeCorruptionError(
                    "provider transcript correction ordinal is invalid"
                )
            facts.append(ProviderTranscriptFact(
                kind=kind,
                source_sequence=transaction.sequence,
                occurred_at_unix_ms=nonnegative_int(payload, timestamp_field),
                status=status,
                correction_ordinal=ordinal,
            ))
            continue
        if event_type in {_RESULT_DURABLE_EVENT, _TERMINAL_EVENT}:
            try:
                outcome = ProviderOutcomeKind(payload.get("outcome_kind"))
            except (TypeError, ValueError) as error:
                raise ProviderRuntimeCorruptionError(
                    "provider transcript outcome is invalid"
                ) from error
            failure = safe_failure(payload)
            timestamp_field = (
                "result_durable_at_unix_ms"
                if event_type == _RESULT_DURABLE_EVENT
                else "terminal_at_unix_ms"
            )
            facts.append(ProviderTranscriptFact(
                kind=("result_durable" if event_type == _RESULT_DURABLE_EVENT else "terminal"),
                source_sequence=transaction.sequence,
                occurred_at_unix_ms=nonnegative_int(payload, timestamp_field),
                status=outcome.value,
                outcome_kind=outcome,
                failure_class=None if failure is None else failure.failure_class,
                failure_code=None if failure is None else failure.failure_code,
                retryable=None if failure is None else failure.retryable,
            ))
            continue
        raise ProviderRuntimeCorruptionError(
            "provider transcript encountered an unsupported fact"
        )
    return tuple(facts)


class ProviderStartupRecoveryObligation(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROVIDER_ATTEMPT_SCHEMA_VERSION
    identity: ProviderAttemptIdentity
    prepared: PreparedStepSnapshot
    phase: ProviderAttemptPhase
    source_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    authority_sha256: str = Field(pattern=SHA256_PATTERN)


class ProviderStartupRecoveryPort:
    """Startup-only reconciliation; it can never create a physical submission."""

    __slots__ = ("_executor", "_sealed", "__weakref__")

    def __init__(
        self,
        executor: WorkbenchRuntimeProviderAtomicExecutor,
        *,
        _ticket: object | None,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        if (
            type(executor) is not WorkbenchRuntimeProviderAtomicExecutor
            or type(executor._authority) is not B05ProviderDispatchAuthority
        ):
            raise ProviderRuntimeBindingError(
                "provider startup recovery requires the canonical B05 authority"
            )
        kernel = getattr(executor, "_production_kernel", None)
        from .kernel import _kernel_can_issue_provider_components

        if not _kernel_can_issue_provider_components(
            kernel,
            task_store=executor._task_store,
            runtime=executor._runtime,
            effect_queue=executor._effect_queue,
            executor=executor,
        ):
            raise ProviderRuntimeBindingError(
                "provider startup port requires the activating unique kernel"
            )
        self._executor = executor
        object.__setattr__(self, "_sealed", True)
        if not _claim_provider_runtime_component(
            ticket=_ticket,
            kind="startup",
            value=self,
        ):
            raise ProviderRuntimeBindingError(
                "provider startup recovery port issuer is invalid"
            )

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProviderRuntimeBindingError("provider startup recovery port is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("provider startup recovery port cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("provider startup recovery port cannot be copied")

    def __reduce__(self):
        raise TypeError("provider startup recovery port cannot be serialized")

    def _assert_issued(self) -> WorkbenchRuntimeProviderAtomicExecutor:
        if not _provider_startup_component_is_issued(self):
            raise ProviderRuntimeBindingError(
                "provider startup recovery port was not issued"
            )
        return self._executor

    def read_obligations(
        self,
        execution_ids: tuple[str, ...],
    ) -> tuple[ProviderStartupRecoveryObligation, ...]:
        executor = self._assert_issued()
        authority = executor._authority
        assert type(authority) is B05ProviderDispatchAuthority
        obligations: list[ProviderStartupRecoveryObligation] = []
        for execution_id in execution_ids:
            state = authority._codec.read_fold(authority._reader, execution_id)
            head = executor._task_store.load_head(execution_id)
            if head.transaction_sha256 is None:
                raise ProviderRuntimeCorruptionError(
                    "provider startup Attempt lacks a canonical Task head"
                )
            cancelling = executor._task_is_cancelling(execution_id)
            for prepared in open_prepared_steps(state):
                provider_intents = tuple(
                    event.body.cursor
                    for event in state.decoded_events
                    if isinstance(event.body, StepCursorEventData)
                    and event.body.cursor.step_id == prepared.step.step_id
                    and event.body.cursor.kind is CursorKind.PROVIDER_INTENT
                )
                if not provider_intents:
                    continue
                if len(provider_intents) != 1:
                    raise ProviderRuntimeCorruptionError(
                        "provider startup found multiple intents for one Step"
                    )
                intent = provider_intents[0]
                terminal = any(
                    isinstance(event.body, StepCursorEventData)
                    and event.body.cursor.step_id == prepared.step.step_id
                    and event.body.cursor.attempt_id == intent.attempt_id
                    and event.body.cursor.kind
                    in {
                        CursorKind.PROVIDER_COMPLETED,
                        CursorKind.PROVIDER_OUTCOME_UNKNOWN,
                    }
                    for event in state.decoded_events
                )
                if terminal:
                    continue
                snapshot = authority.read_authority(
                    execution_id=execution_id,
                    step_id=prepared.step.step_id,
                    attempt_id=intent.attempt_id,
                )
                identity = ProviderAttemptIdentity.create(
                    execution_id=execution_id,
                    step_id=prepared.step.step_id,
                    attempt_id=intent.attempt_id,
                )
                attempt = executor._attempts.read_for_startup(identity)
                receipt = snapshot.effect_start_receipt
                needs_recovery = (
                    attempt.phase
                    in {
                        ProviderAttemptPhase.PHYSICAL_STARTED,
                        ProviderAttemptPhase.DISPATCH_ACCEPTED,
                        ProviderAttemptPhase.RESULT_DURABLE,
                    }
                    or (
                        cancelling
                        and receipt is not None
                        and attempt.phase
                        in {
                            ProviderAttemptPhase.NOT_STARTED,
                            ProviderAttemptPhase.CLAIMED,
                        }
                    )
                )
                if not needs_recovery:
                    continue
                if receipt is None:
                    raise ProviderRuntimeCorruptionError(
                        "provider startup Attempt lacks its protected B04 receipt"
                    )
                values = {
                    "identity": identity,
                    "prepared": prepared,
                    "phase": attempt.phase,
                    "source_head_transaction_sha256": head.transaction_sha256,
                }
                obligations.append(
                    ProviderStartupRecoveryObligation(
                        **values,
                        authority_sha256=canonical_sha256(
                            {
                                **values,
                                "prepared": prepared.model_dump(mode="json"),
                                "identity": identity.model_dump(mode="json"),
                                "phase": attempt.phase.value,
                                "effect_start_receipt_sha256": canonical_sha256(
                                    receipt
                                ),
                                "task_cancelling": cancelling,
                            }
                        ),
                    )
                )
        return tuple(
            sorted(
                obligations,
                key=lambda item: (
                    item.identity.execution_id,
                    item.identity.step_id,
                    item.identity.attempt_id,
                ),
            )
        )

    def recover_obligation(
        self,
        obligation: ProviderStartupRecoveryObligation,
    ) -> ProviderExecutionResult:
        executor = self._assert_issued()
        current = tuple(
            item
            for item in self.read_obligations((obligation.identity.execution_id,))
            if item.identity == obligation.identity
        )
        if len(current) != 1 or current[0] != obligation:
            raise ProviderRuntimeConflictError(
                "provider startup obligation changed before recovery"
            )
        identity = obligation.identity
        prepared = obligation.prepared
        with executor._attempts.startup_recovery_guard(
            identity,
            source_head_sha256=obligation.source_head_transaction_sha256,
        ):
            authority = executor._read_exact_authority(
                prepared=prepared,
                identity=identity,
            )
            receipt = authority.effect_start_receipt
            if receipt is None:
                raise ProviderRuntimeCorruptionError(
                    "provider startup recovery lost its protected B04 receipt"
                )
            state = executor._attempts._read_fenced(identity)
            if state.terminal is not None:
                return executor._terminal_result(state.terminal)
            cancelling = executor._task_is_cancelling(identity.execution_id)
            if state.phase is ProviderAttemptPhase.NOT_STARTED:
                if not cancelling:
                    raise ProviderRuntimeConflictError(
                        "startup recovery cannot dispatch a fresh provider Attempt"
                    )
                state = executor._ensure_claimed_for_startup_cancellation(
                    prepared=prepared,
                    identity=identity,
                    claim=receipt,
                )
            if state.phase is ProviderAttemptPhase.CLAIMED:
                if not cancelling:
                    raise ProviderRuntimeConflictError(
                        "claimed provider Attempt remains fresh-runtime work"
                    )
                return executor._cancel_before_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            if state.result_durable is not None:
                return executor._finalize_known(identity=identity, state=state)
            if cancelling:
                return executor._cancel_after_physical(
                    prepared=prepared,
                    identity=identity,
                    state=state,
                )
            return executor._reconcile_started(
                prepared=prepared,
                identity=identity,
                state=state,
            )


class ProviderRuntimeBinding:
    __slots__ = (
        "dormant_reason",
        "provider_executor",
        "startup_recovery_port",
        "_sealed",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        provider_executor: WorkbenchRuntimeProviderAtomicExecutor | None,
        startup_recovery_port: ProviderStartupRecoveryPort | None,
        dormant_reason: str | None,
        _ticket: object | None = None,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        dormant = provider_executor is None
        if (
            (
                provider_executor is None
                and (startup_recovery_port is not None or dormant_reason is None)
            )
            or (
                provider_executor is not None
                and (
                    type(provider_executor)
                    is not WorkbenchRuntimeProviderAtomicExecutor
                    or not _provider_executor_component_is_issued(
                        provider_executor,
                    )
                    or dormant_reason is not None
                )
            )
            or (
                startup_recovery_port is not None
                and (
                    type(startup_recovery_port) is not ProviderStartupRecoveryPort
                    or not _provider_startup_component_is_issued(
                        startup_recovery_port,
                    )
                    or startup_recovery_port._executor is not provider_executor
                )
            )
        ):
            raise ProviderRuntimeBindingError("provider runtime binding issuer is invalid")
        if provider_executor is not None:
            kernel = getattr(provider_executor, "_production_kernel", None)
            from .kernel import _kernel_can_issue_provider_components

            if not _kernel_can_issue_provider_components(
                kernel,
                task_store=provider_executor._task_store,
                runtime=provider_executor._runtime,
                effect_queue=provider_executor._effect_queue,
                executor=provider_executor,
                startup_port=startup_recovery_port,
            ):
                raise ProviderRuntimeBindingError(
                    "production provider binding requires the activating unique kernel"
                )
        self.provider_executor = provider_executor
        self.startup_recovery_port = startup_recovery_port
        self.dormant_reason = dormant_reason
        object.__setattr__(self, "_sealed", True)
        if not dormant and not _claim_provider_runtime_component(
            ticket=_ticket,
            kind="binding",
            value=self,
        ):
            raise ProviderRuntimeBindingError(
                "provider runtime binding issuer is invalid"
            )

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise ProviderRuntimeBindingError("provider runtime binding is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("provider runtime binding cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("provider runtime binding cannot be copied")

    def __reduce__(self):
        raise TypeError("provider runtime binding cannot be serialized")

    @property
    def active(self) -> bool:
        return bool(
            _provider_binding_component_is_issued(self)
            and self.provider_executor is not None
        )

    def require_executor(self) -> WorkbenchRuntimeProviderAtomicExecutor:
        if not self.active or self.provider_executor is None:
            raise ProviderRuntimeDormantError(
                self.dormant_reason or "provider runtime binding is dormant"
            )
        return self.provider_executor

    def require_startup_recovery_port(self) -> ProviderStartupRecoveryPort:
        if (
            not self.active
            or self.startup_recovery_port is None
            or not _provider_startup_component_is_issued(
                self.startup_recovery_port
            )
        ):
            raise ProviderRuntimeDormantError(
                self.dormant_reason
                or "provider startup recovery is not kernel-composed"
            )
        return self.startup_recovery_port


def _build_provider_runtime_component_broker():
    lock = threading.RLock()
    pending: dict[int, dict[str, object]] = {}
    executors: weakref.WeakSet[object] = weakref.WeakSet()
    startup_ports: weakref.WeakSet[object] = weakref.WeakSet()
    bindings: weakref.WeakSet[object] = weakref.WeakSet()

    def component_set(kind: str) -> weakref.WeakSet[object]:
        if kind == "executor":
            return executors
        if kind == "startup":
            return startup_ports
        if kind == "binding":
            return bindings
        raise ValueError("unknown provider runtime component kind")

    def claim(
        *,
        ticket: object | None,
        kind: Literal["executor", "startup", "binding"],
        value: object,
    ) -> bool:
        if ticket is None:
            return False
        with lock:
            record = pending.get(id(ticket))
            if (
                record is None
                or record["ticket"] is not ticket
                or record["thread_id"] != threading.get_ident()
            ):
                return False
            stages = record["stages"]
            index = record["index"]
            if not isinstance(stages, tuple) or not isinstance(index, int):
                return False
            if index >= len(stages) or stages[index] != kind:
                return False
            component_set(kind).add(value)
            components = record["components"]
            if not isinstance(components, list):
                return False
            components.append((kind, value))
            record["index"] = index + 1
            return True

    def issued(
        value: object,
        *,
        kind: Literal["executor", "startup", "binding"],
    ) -> bool:
        with lock:
            return value in component_set(kind)

    def abort(record: dict[str, object]) -> None:
        components = record.get("components")
        if not isinstance(components, list):
            return
        for kind, value in components:
            component_set(str(kind)).discard(value)

    def revoke_production(
        *,
        kernel: object,
        runtime: WorkbenchRuntime,
        binding: ProviderRuntimeBinding | None = None,
    ) -> None:
        """Revoke every component minted by one failed kernel activation."""

        with lock:
            candidates = tuple(
                value
                for value in executors
                if getattr(value, "_production_kernel", None) is kernel
                and getattr(value, "_runtime", None) is runtime
            )
            if len(candidates) > 1:
                raise ProviderRuntimeBindingError(
                    "provider activation minted duplicate executors"
                )
            executor = candidates[0] if candidates else None
            if binding is not None and (
                binding not in bindings
                or binding.provider_executor is not executor
            ):
                raise ProviderRuntimeBindingError(
                    "provider activation rollback binding is foreign"
                )
            owned_bindings = tuple(
                value
                for value in bindings
                if value.provider_executor is executor
                and getattr(executor, "_production_kernel", None) is kernel
            )
            owned_startup_ports = tuple(
                value
                for value in startup_ports
                if getattr(value, "_executor", None) is executor
            )
        # The retained runtime broker is the physical ownership truth.  Release
        # it without holding this broker's lock, then prove that the issuance
        # evidence is still the exact snapshot before retiring that evidence.
        runtime._release_v2_provider_execution(kernel, executor)
        with lock:
            current_candidates = tuple(
                value
                for value in executors
                if getattr(value, "_production_kernel", None) is kernel
                and getattr(value, "_runtime", None) is runtime
            )
            current_owned_bindings = tuple(
                value
                for value in bindings
                if value.provider_executor is executor
                and getattr(executor, "_production_kernel", None) is kernel
            )
            current_owned_startup_ports = tuple(
                value
                for value in startup_ports
                if getattr(value, "_executor", None) is executor
            )
            if (
                set(current_candidates) != set(candidates)
                or set(current_owned_bindings) != set(owned_bindings)
                or set(current_owned_startup_ports) != set(owned_startup_ports)
                or (
                    binding is not None
                    and (
                        binding not in bindings
                        or binding.provider_executor is not executor
                    )
                )
            ):
                raise ProviderRuntimeBindingError(
                    "provider activation evidence changed during physical release"
                )
            for value in owned_bindings:
                bindings.discard(value)
            for value in owned_startup_ports:
                startup_ports.discard(value)
            if executor is not None:
                executors.discard(executor)

    def terminal_components(
        *,
        kernel: object,
        runtime: WorkbenchRuntime,
        binding: ProviderRuntimeBinding,
        retirement_capability: object,
        runtime_retired: bool,
    ) -> tuple[
        WorkbenchRuntimeProviderAtomicExecutor,
        ProviderStartupRecoveryPort,
    ]:
        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise ProviderRuntimeBindingError(
                "provider terminal retirement lacks kernel authority"
            )
        validate(retirement_capability, component="provider")
        executor = getattr(binding, "provider_executor", None)
        startup_port = getattr(binding, "startup_recovery_port", None)
        runtime_ownership_is_exact = (
            _v2_owned_runtime_is_unclaimed(runtime)
            if runtime_retired
            else _v2_owned_runtime_owner_is_exact(
                runtime,
                kernel,
                executor,
                "provider",
            )
        )
        with lock:
            if (
                type(binding) is not ProviderRuntimeBinding
                or binding not in bindings
                or type(executor) is not WorkbenchRuntimeProviderAtomicExecutor
                or executor not in executors
                or getattr(executor, "_production_kernel", None) is not kernel
                or getattr(executor, "_runtime", None) is not runtime
                or type(startup_port) is not ProviderStartupRecoveryPort
                or startup_port not in startup_ports
                or getattr(startup_port, "_executor", None) is not executor
                or not runtime_ownership_is_exact
            ):
                raise ProviderRuntimeBindingError(
                    "provider terminal retirement graph is foreign or incomplete"
                )
        return executor, startup_port

    def preflight_terminal_retirement(
        *,
        kernel: object,
        runtime: WorkbenchRuntime,
        binding: ProviderRuntimeBinding,
        retirement_capability: object,
    ) -> None:
        terminal_components(
            kernel=kernel,
            runtime=runtime,
            binding=binding,
            retirement_capability=retirement_capability,
            runtime_retired=False,
        )

    def retire_terminal(
        *,
        kernel: object,
        runtime: WorkbenchRuntime,
        binding: ProviderRuntimeBinding,
        retirement_capability: object,
    ) -> None:
        """Withdraw issued provider objects after the shared runtime retired."""

        executor, startup_port = terminal_components(
            kernel=kernel,
            runtime=runtime,
            binding=binding,
            retirement_capability=retirement_capability,
            runtime_retired=True,
        )
        with lock:
            bindings.discard(binding)
            startup_ports.discard(startup_port)
            executors.discard(executor)
            if (
                binding in bindings
                or startup_port in startup_ports
                or executor in executors
            ):
                raise ProviderRuntimeBindingError(
                    "provider terminal retirement was incomplete"
                )

    def issue_production(
        *,
        kernel: object,
        task_store: TaskExecutionStore,
        runtime: WorkbenchRuntime,
        route_registrations: tuple[ProviderRuntimeRouteRegistration, ...],
        authority: ProviderDispatchAuthorityPort,
        effect_queue: DurableEffectClaimQueue,
        credential_authority: CredentialGenerationAuthority | None,
        policy: ProviderRuntimePolicy | None,
        projector_registry: OutputProjectorRegistry,
        wall_clock_ms: Callable[[], int] | None = None,
        monotonic: Callable[[], float] | None = None,
        sleep: Callable[[float], None] | None = None,
        fault_injector: Callable[[str], None] | None = None,
    ) -> ProviderRuntimeBinding:
        if (
            task_store is None
            or runtime is None
            or authority is None
            or effect_queue is None
            or not route_registrations
        ):
            raise ProviderRuntimeBindingError(
                "enabled provider runtime binding lacks required dependencies"
            )
        from .kernel import _kernel_can_issue_provider_components

        if not _kernel_can_issue_provider_components(
            kernel,
            task_store=task_store,
            runtime=runtime,
            effect_queue=effect_queue,
        ):
            raise ProviderRuntimeBindingError(
                "provider runtime issuer requires the activating unique kernel"
            )
        runtime._claim_v2_provider_execution(kernel)
        executor: WorkbenchRuntimeProviderAtomicExecutor | None = None
        ticket = object()
        stages = ("executor", "startup", "binding")
        record: dict[str, object] = {
            "ticket": ticket,
            "thread_id": threading.get_ident(),
            "stages": stages,
            "index": 0,
            "components": [],
        }
        with lock:
            pending[id(ticket)] = record
        retain_failed_release_evidence = False
        try:
            registry = ProviderRuntimeRouteRegistry(route_registrations)
            executor = WorkbenchRuntimeProviderAtomicExecutor(
                task_store=task_store,
                runtime=runtime,
                route_registry=registry,
                authority=authority,
                effect_queue=effect_queue,
                credential_authority=credential_authority,
                policy=policy or ProviderRuntimePolicy(),
                projector_registry=projector_registry,
                wall_clock_ms=wall_clock_ms,
                monotonic=monotonic,
                sleep=sleep,
                fault_injector=fault_injector,
                _kernel=kernel,
                _ticket=ticket,
            )
            startup_port = ProviderStartupRecoveryPort(executor, _ticket=ticket)
            binding = ProviderRuntimeBinding(
                provider_executor=executor,
                startup_recovery_port=startup_port,
                dormant_reason=None,
                _ticket=ticket,
            )
            with lock:
                if record["index"] != len(stages):
                    raise ProviderRuntimeBindingError(
                        "provider runtime component issuance is incomplete"
                    )
            return binding
        except Exception:
            try:
                runtime._release_v2_provider_execution(kernel, executor)
            except Exception:
                # Keep both the issued component markers and their ticket
                # record when physical ownership could not be released.
                retain_failed_release_evidence = True
                raise
            with lock:
                abort(record)
            raise
        finally:
            if not retain_failed_release_evidence:
                with lock:
                    pending.pop(id(ticket), None)

    def executor_is_issued(value: object) -> bool:
        return issued(value, kind="executor")

    def startup_is_issued(value: object) -> bool:
        return issued(value, kind="startup")

    def binding_is_issued(value: object) -> bool:
        return issued(value, kind="binding")

    return (
        issue_production,
        claim,
        executor_is_issued,
        startup_is_issued,
        binding_is_issued,
        revoke_production,
        preflight_terminal_retirement,
        retire_terminal,
    )


(
    _issue_production_provider_runtime_binding,
    _claim_provider_runtime_component,
    _provider_executor_component_is_issued,
    _provider_startup_component_is_issued,
    _provider_binding_component_is_issued,
    _revoke_production_provider_runtime_activation,
    _preflight_production_provider_runtime_retirement,
    _retire_production_provider_runtime_for_kernel,
) = _build_provider_runtime_component_broker()
del _build_provider_runtime_component_broker


def _dormant_provider_runtime_binding() -> ProviderRuntimeBinding:
    return ProviderRuntimeBinding(
        provider_executor=None,
        startup_recovery_port=None,
        dormant_reason=(
            "provider runtime is dormant until the canonical v2 kernel "
            "binds one same-root authority"
        ),
    )


def build_provider_runtime_binding(
    *,
    enabled: bool = False,
    task_store: TaskExecutionStore | None = None,
    runtime: WorkbenchRuntime | None = None,
    route_registrations: tuple[ProviderRuntimeRouteRegistration, ...] = (),
    authority: ProviderDispatchAuthorityPort | None = None,
    effect_queue: DurableEffectClaimQueue | None = None,
    credential_authority: CredentialGenerationAuthority | None = None,
    policy: ProviderRuntimePolicy | None = None,
    wall_clock_ms: Callable[[], int] | None = None,
    monotonic: Callable[[], float] | None = None,
    sleep: Callable[[float], None] | None = None,
    fault_injector: Callable[[str], None] | None = None,
) -> ProviderRuntimeBinding:
    """Compatibility probe. Production activation is kernel-only."""

    if not enabled:
        return _dormant_provider_runtime_binding()
    del (
        task_store,
        runtime,
        route_registrations,
        authority,
        effect_queue,
        credential_authority,
        policy,
        wall_clock_ms,
        monotonic,
        sleep,
        fault_injector,
    )
    raise ProviderRuntimeBindingError(
        "enabled provider runtime binding is reserved for the unique production kernel"
    )


def _provider_runtime_binding_is_production(value: object) -> bool:
    executor = getattr(value, "provider_executor", None)
    kernel = getattr(executor, "_production_kernel", None)
    return bool(
        type(value) is ProviderRuntimeBinding
        and _provider_binding_component_is_issued(value)
        and value.active
        and _provider_executor_component_is_issued(value.provider_executor)
        and _provider_startup_component_is_issued(value.startup_recovery_port)
        and _provider_executor_is_kernel_owned(executor)
        and getattr(kernel, "_provider_binding", None) is value
    )


def _provider_executor_is_kernel_owned(value: object) -> bool:
    kernel = getattr(value, "_production_kernel", None)
    binding = getattr(kernel, "_provider_binding", None)
    return bool(
        type(value) is WorkbenchRuntimeProviderAtomicExecutor
        and type(binding) is ProviderRuntimeBinding
        and binding.provider_executor is value
        and binding.startup_recovery_port is not None
        and getattr(kernel, "task_store", None) is value._task_store
        and getattr(kernel, "_provider_runtime", None) is value._runtime
        and getattr(kernel, "effect_queue", None) is value._effect_queue
        and getattr(getattr(kernel, "composition", None), "lifecycle", None)
        is getattr(value._authority, "_reader", None)
        and getattr(getattr(kernel, "composition", None), "b05_codec", None)
        is getattr(value._authority, "_codec", None)
        and getattr(kernel, "credential_store", None) is value._credentials
        and getattr(value._runtime, "_v2_provider_kernel_owner", None) is kernel
        and _v2_owned_runtime_owner_is_exact(
            value._runtime,
            kernel,
            value,
        )
    )


def _provider_startup_recovery_port_is_production(
    value: object,
    *,
    task_store: TaskExecutionStore,
) -> bool:
    executor = getattr(value, "_executor", None)
    kernel = getattr(executor, "_production_kernel", None)
    binding = getattr(kernel, "_provider_binding", None)
    return bool(
        type(value) is ProviderStartupRecoveryPort
        and _provider_startup_component_is_issued(value)
        and _provider_executor_is_kernel_owned(executor)
        and type(binding) is ProviderRuntimeBinding
        and binding.startup_recovery_port is value
        and executor._task_store is task_store
    )


def _failure(
    failure_class: ProviderFailureClass,
    failure_code: Literal[
        "provider_prompt_integrity_failed",
        "provider_route_unavailable",
        "provider_runtime_rejected",
        "provider_execution_failed",
        "provider_context_length_unsupported",
        "provider_response_length_exceeded",
        "provider_protocol_failed",
        "provider_proposal_rejected",
        "provider_result_redacted",
        "provider_cancelled_not_started",
        "provider_cancelled_after_start",
    ],
    *,
    retryable: bool,
    runtime_error_code: str | None = None,
) -> ProviderFailureReceipt:
    return ProviderFailureReceipt(
        failure_class=failure_class,
        failure_code=failure_code,
        retryable=retryable,
        runtime_error_code=runtime_error_code,
    )


def _normalized_key_parts(value: str) -> set[str]:
    snake = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", value)
    snake = re.sub(r"(?<=[A-Z])(?=[A-Z][a-z])", "_", snake)
    normalized = "".join(
        character if character.isalnum() else "_" for character in snake
    )
    parts = tuple(part for part in normalized.lower().split("_") if part)
    return {*parts, "_".join(parts)} if parts else set()


def _contains_private_result_material(
    value: object,
    private_values: set[str],
    *,
    secret_values: set[str],
) -> bool:
    non_empty_private_values = {item for item in private_values if item}
    non_empty_secret_values = {item for item in secret_values if item}

    def visit(item: object) -> bool:
        if isinstance(item, Mapping):
            for key, nested in item.items():
                if not isinstance(key, str):
                    return True
                if visit(key):
                    return True
                parts = _normalized_key_parts(key)
                if parts & _PRIVATE_RESULT_KEY_PARTS:
                    return True
                if visit(nested):
                    return True
            return False
        if isinstance(item, (list, tuple)):
            return any(visit(nested) for nested in item)
        if isinstance(item, str):
            return any(secret in item for secret in non_empty_secret_values) or any(
                private == item or (len(private) >= 8 and private in item)
                for private in non_empty_private_values
            )
        return False

    return visit(value)


__all__ = [
    "B05ProviderDispatchAuthority",
    "CredentialGenerationAuthority",
    "PROVIDER_RESULT_MEDIA_TYPE",
    "ProviderAttemptIdentity",
    "ProviderAttemptInspection",
    "ProviderAttemptPhase",
    "ProviderAttemptTerminalReceipt",
    "ProviderCanonicalResultEnvelope",
    "ProviderDispatchAuthorityPort",
    "ProviderDispatchAuthoritySnapshot",
    "ProviderFailureClass",
    "ProviderFailureReceipt",
    "ProviderOutcomeKind",
    "ProviderRuntimeBinding",
    "ProviderRuntimeBindingError",
    "ProviderRuntimeConflictError",
    "ProviderRuntimeCorruptionError",
    "ProviderRuntimeDormantError",
    "ProviderRuntimeError",
    "ProviderRuntimePolicy",
    "ProviderRuntimeRouteRegistration",
    "ProviderRuntimeRouteRegistry",
    "ProviderTranscriptFact",
    "ProviderStartupRecoveryObligation",
    "ProviderStartupRecoveryPort",
    "WorkbenchRuntimeProviderAtomicExecutor",
    "build_provider_runtime_binding",
    "read_provider_attempt_transcript_facts",
    "read_provider_projection_bundle",
]
