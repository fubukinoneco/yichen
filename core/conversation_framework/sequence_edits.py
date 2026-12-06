"""Private model adapter over the existing Interactive approval and native scope."""
from __future__ import annotations

from contextvars import ContextVar
from contextlib import contextmanager
from dataclasses import dataclass
import re
from threading import Lock
from time import monotonic_ns
from uuid import uuid4

from core.shared.sequence_edit_wire import EDIT_ARGUMENT_MODELS, EDIT_HOST_OPERATION, EDIT_HOST_ROUTE, EditApply, EditCheckpoint
from core.shared.sequence_mcp_wire import _interactive_history_owner
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
from core.yichen_llm_workbench.v2.contracts import _thaw_json_containers, canonical_sha256
from core.yichen_llm_workbench.v2.tools.descriptors import ToolEffectClass

from .contracts import FrameworkError
from .tools import _AgentBackend, _tool_bundle


_REFS = {f"workbench.common.sequence-edit-{action}.v1": action for action in EDIT_ARGUMENT_MODELS}
_DESCRIPTIONS = {
    "inspect": "Read the current exact editable Sequence package identity and revision, only where Workbench access is enabled.",
    "prepare": "Prepare one immutable revision from the exact installed base. This never publishes, runs code or grants rights. "
               "Use an explicit new version for ordinary packages; standard Agent Skills derive it from the replacement SKILL.md.",
    "apply": "Publish one previously prepared Sequence candidate only with its exact live core-administrator grant. "
             "A tool approval is not that grant. If the response is unknown, only read the original receipt.",
    "receipt": "Read the original Sequence publication receipt for this conversation and exact target, without retrying the edit.",
}


def sequence_edit_action(descriptor_ref):
    return _REFS.get(descriptor_ref)


@dataclass(frozen=True, slots=True)
class _Dispatch:
    binding: InteractiveBinding
    execution_id: str
    descriptor_ref: str
    arguments_sha256: str
    owner_sha256: str | None


_dispatch = ContextVar("workbench_sequence_edit_dispatch", default=None)


def run_sequence_edit_effect(effect, turn, call, *, record, authorize_dispatch, scope_provider):
    marker = _dispatch.set(None)
    issued = False

    def authorize():
        nonlocal issued
        if (issued or type(turn.binding) is not InteractiveBinding or call.descriptor_ref not in turn.binding.tool_refs
                or sequence_edit_action(call.descriptor_ref) is None or authorize_dispatch() is not True):
            return False
        issued = True
        owner_sha = (_interactive_history_owner(scope_provider(turn.binding))
                     if sequence_edit_action(call.descriptor_ref) == "apply" else None)
        _dispatch.set(_Dispatch(turn.binding, turn.spec.execution_id, call.descriptor_ref, canonical_sha256(call.arguments), owner_sha))
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _dispatch.reset(marker)


def bind_sequence_edit_history(payload, attempt_id):
    dispatch = _dispatch.get()
    if (dispatch is None or dispatch.owner_sha256 is None or payload.get("attempt_ref") != attempt_id
            or payload.get("execution_id") != dispatch.execution_id
            or payload.get("descriptor_ref") != dispatch.descriptor_ref
            or canonical_sha256(payload.get("arguments")) != dispatch.arguments_sha256):
        raise FrameworkError("sequence_edit_denied")
    locator = EditApply.model_validate(payload["arguments"]).model_dump()
    return {**locator, "owner_sha256": dispatch.owner_sha256}


def valid_sequence_edit_receipt(reference, value):
    prefix = "seqreg_" if reference["target"]["kind"] == "ability" else "toolreg_"
    return (isinstance(value, dict) and value.get("state") == "published"
            and value.get("target_id") == reference["target"]["package_id"]
            and value.get("candidate_sha256") == reference["candidate_sha256"]
            and re.fullmatch(prefix + r"[0-9a-f]{32}", str(value.get("registration_id"))) is not None
            and re.fullmatch(r"workbench-sequence:[0-9a-f]{64}", str(value.get("operation_id"))) is not None)


class _EditBackend:
    def __init__(self, descriptor_ref, execute):
        self.descriptor_ref = descriptor_ref
        self.authority_ref = descriptor_ref + ".execution"
        self.dispatch = execute
        self._responsibility = {}
        self._guard = Lock()

    def query(self, request, *, context):
        context.assert_request(request)
        key = (request.attempt_ref, request.request_sha256)
        with self._guard:
            original = self._responsibility.get(key)
        if original is None:
            return None
        binding, reference = original
        result = self._receipt(binding, reference)
        if result is None:
            return None
        with self._guard:
            self._responsibility.pop(key, None)
        return self._published(request, monotonic_ns(), result)

    reconcile = query

    def _receipt(self, binding, arguments):
        try:
            value = self.dispatch(binding, "receipt", arguments, current=lambda: True)
            return value if valid_sequence_edit_receipt(arguments, value) else None
        except (RuntimeError, OSError, ValueError):
            return None

    def _published(self, request, started, value):
        return _AgentBackend._outcome(request, started, prefix="conversation-sequence-edit",
            authority_ref=self.authority_ref, payload=value, effect_ref="sequence-revision:" + value["registration_id"])

    def execute(self, request, *, context):
        context.assert_request(request)
        control = context.execution_control()
        control.assert_current_authority(allow_observation=False)
        dispatch = _dispatch.get()
        _dispatch.set(None)
        started = monotonic_ns()

        def outcome(**fields):
            return _AgentBackend._outcome(request, started, prefix="conversation-sequence-edit",
                                          authority_ref=self.authority_ref, **fields)

        def current():
            control.checkpoint_deadline()
            control.assert_current_authority(allow_observation=False)
            return not context.is_cancelled()

        if (dispatch is None or request.source_artifacts
                or self.descriptor_ref != request.descriptor_ref
                or (dispatch.execution_id, dispatch.descriptor_ref, dispatch.arguments_sha256) != (
                    request.execution_id, request.descriptor_ref, canonical_sha256(request.arguments))
                or not current()):
            return outcome(code="conversation.framework.sequence_edit_denied")
        action = sequence_edit_action(self.descriptor_ref)
        arguments = _thaw_json_containers(request.arguments)
        key = (request.attempt_ref, request.request_sha256)
        if action == "apply":
            with self._guard:
                if key in self._responsibility or len(self._responsibility) >= 32:
                    return outcome(code="conversation.framework.sequence_edit_denied")
                self._responsibility[key] = dispatch.binding, arguments
        value = self.dispatch(dispatch.binding, action, arguments, current=current)
        if type(value) is not dict:
            raise FrameworkError("sequence_edit_outcome_unknown")
        if value.get("state") == "outcome_unknown":
            reconciled = self._receipt(dispatch.binding, arguments) if action == "apply" else None
            if reconciled is None:
                raise FrameworkError("sequence_edit_outcome_unknown")
            value = reconciled
        if value.get("state") in {"unavailable", "busy", "rejected"}:
            with self._guard:
                self._responsibility.pop(key, None)
            code = value.get("code")
            return outcome(code=code if code in {
                "beichen.sequence.edit_denied", "beichen.sequence.edit_busy",
                "beichen.sequence.edit_changed", "beichen.sequence.edit_original_owner_required",
            } else "conversation.framework.sequence_edit_denied")
        state = value.get("state")
        if state not in {"inspect": {"current"}, "prepare": {"awaiting_authority", "granted"},
                         "apply": {"published"}, "receipt": {"published", "unconfirmed"}}[action]:
            raise FrameworkError("sequence_edit_outcome_unknown")
        if action == "apply":
            if not valid_sequence_edit_receipt(arguments, value):
                raise FrameworkError("sequence_edit_outcome_unknown")
            with self._guard:
                self._responsibility.pop(key, None)
        return self._published(request, started, value) if action == "apply" else outcome(payload=value)


def create_sequence_edit_bundle(*, execute, checked_at_unix_ms):
    from core.yichen_llm_workbench.v2.production_config import _merge_managed_non_web_tool_bundles

    bundle = None
    for ref, action in _REFS.items():
        backend = _EditBackend(ref, execute)
        item = _tool_bundle(checked_at_unix_ms=checked_at_unix_ms, backend=backend,
            name=f"Sequence edit: {action}", description=_DESCRIPTIONS[action],
            schema=EDIT_ARGUMENT_MODELS[action].model_json_schema(),
            permission=f"conversation.framework.sequence_edit_{action}", authority_ref=backend.authority_ref,
            sandbox_ref="conversation.framework.sequence-edit.v1", reservation_bytes=12 * 1024, timeout_ms=8_000,
            effect_class=ToolEffectClass.WORKBENCH_STATE if action in {"prepare", "apply"} else ToolEffectClass.READ_ONLY)
        bundle = item if bundle is None else _merge_managed_non_web_tool_bundles(bundle, item)
    return bundle


@dataclass(slots=True)
class _LiveLease:
    digest: str
    current: object
    phase: str = "stage"


_lease_lock = Lock()
_leases = {}


@contextmanager
def sequence_preference_edit_fence():
    with _lease_lock:
        if any(lease.phase == "publishing" for lease in _leases.values()):
            raise FrameworkError("sequence_preference_publication_busy")
        yield


@contextmanager
def live_sequence_edit_lease(scope, arguments, preference_revision, current):
    # Only the already-admitted Interactive backend participates. A tool
    # argument, historical approval or copied request cannot open this scope.
    key = uuid4().hex
    lease = _LiveLease(canonical_sha256([key, scope, arguments, preference_revision]), current)
    with _lease_lock:
        if len(_leases) >= 8:
            raise FrameworkError("sequence_edit_busy")
        _leases[key] = lease
    try:
        yield {"lease_id": key, "binding_sha256": lease.digest}
    finally:
        with _lease_lock:
            _leases.pop(key, None)


def check_supervised_sequence_edit(payload):
    check = EditCheckpoint.model_validate(payload)
    with _lease_lock:
        lease = _leases.get(check.lease_id)
        if lease is None or lease.digest != check.binding_sha256 or lease.phase != check.phase:
            raise FrameworkError("sequence_edit_denied")
        lease.phase = "checking"
        if lease.current() is not True:
            raise FrameworkError("sequence_edit_denied")
        if _leases.get(check.lease_id) is not lease or lease.phase != "checking":
            raise FrameworkError("sequence_edit_denied")
        lease.phase = "publish" if check.phase == "stage" else "publishing"
    return {"state": "admitted", "challenge_id": check.challenge_id, "binding_sha256": check.binding_sha256}


def request_sequence_edit(gateway, *, scope, action, arguments, preference_revision, lease=None):
    return gateway.request(parent_request_id=EDIT_HOST_ROUTE, operation=EDIT_HOST_OPERATION,
        payload={"scope": scope, "action": action, "arguments": arguments, "preference_revision": preference_revision,
                 **({"lease": lease} if lease is not None else {})}, timeout_seconds=7.0)
