'''One interactive effect, one installed target, two ordered effect edges.

Private descriptor format: descriptor:sequence.shared.mcp.<name>, where name
matches [a-z0-9][a-z0-9_.-]{0,127}. This is not the legacy Sequence transport.

The dispatch scope is NOT permission. Only the owner's positive allow path or
successful original approval consumption can advance it. A lease additionally
requires the exact request/context/backend currently executing in the installed
CurrentToolRuntime, including non-observation control authority.

An installed backend supplies _InstalledSharedMcpOffer from its frozen accepted
HOST offer, not from tool arguments or a remote receipt. target, source_pin and
action_material are canonical JSON objects containing identity/configuration
material, not credentials. effect_revision is the ALREADY COMPUTED Workbench
policy revision for that material. call_material is canonical JSON
['tool', descriptor_ref, arguments] for the checked native request. Constructing
this adapter is not a grant. No existing host-offer interface is assumed here.

The optional dispatch target fingerprint is only an additional restriction.
The trusted target source is offer.target, supplied by the installed backend.
That backend must use and validate this exact target/action at its connection
and MCP-call edges. This module does not connect, discover, prompt or install.

For future short reverse RPCs, publish descriptor fields, retain the exact
descriptor reference in installed composition, and consume phases with that
reference. Neither an ID nor reconstructed descriptor fields authorize anything.
Native person/worker validation in a wrapped Rust transport is not wired here.
'''

from __future__ import annotations

from contextvars import ContextVar
from dataclasses import dataclass, fields
from hashlib import sha256
import json
import re
from secrets import token_hex
from threading import Lock, get_ident
from time import monotonic

from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding
from core.yichen_llm_workbench.v2.contracts import _thaw_json_containers, canonical_json_bytes

from .contracts import ToolCapability


_PREFIX = 'descriptor:sequence.shared.mcp.'
MCP_DESCRIPTOR_REF = _PREFIX + 'call'
_NAME = re.compile(r'[a-z0-9][a-z0-9_.-]{0,127}')
_HEX = re.compile(r'[a-f0-9]{64}')
_MAX_BYTES = 256 * 1024
_MAX_ACTIVE = 1024


class _LeaseDenied(RuntimeError):
    code = 'sequence_effect_lease_denied'


def _deny():
    raise _LeaseDenied('live shared Sequence effect lease required') from None


def _is_shared_ref(ref):
    return (type(ref) is str and ref.startswith(_PREFIX)
            and _NAME.fullmatch(ref[len(_PREFIX):]) is not None)


def _json(value):
    try:
        result = canonical_json_bytes(_thaw_json_containers(value))
    except (TypeError, ValueError, OverflowError, RecursionError, UnicodeError):
        _deny()
    if len(result) > _MAX_BYTES:
        _deny()
    return result


def _blob(value, expected_type):
    if type(value) is not bytes or not value or len(value) > _MAX_BYTES:
        _deny()
    try:
        decoded = json.loads(value)
    except (ValueError, UnicodeError, RecursionError):
        _deny()
    if type(decoded) is not expected_type or not decoded or _json(decoded) != value:
        _deny()
    return value


def _policy_material(policy):
    if type(policy) is not ToolCapability:
        _deny()
    return _json([policy.disposition, policy.custom, policy.effect_revision,
                  policy.requires_human_approval, policy.hard_deny_reason, policy.preview])


def _native_scope(owner, binding, context):
    reader = getattr(owner, 'native_sequence_scope', None)
    if reader is None:
        return None
    scope = reader(binding)  # Existing native host authority, never a gateway.
    names = {'owner_person_id', 'subject_id', 'workspace_id', 'identity_epoch',
             'project_id', 'conversation_id', 'owner_epoch'}
    if (type(scope) is not dict or scope.keys() != names
            or any(type(scope[name]) is not str or not scope[name]
                   for name in names - {'owner_epoch'})
            or type(scope['owner_epoch']) is not int
            or scope['subject_id'] != context.actor.subject_id
            or scope['workspace_id'] != context.actor.workspace_id
            or scope['project_id'] != context.scope.project_id
            or scope['conversation_id'] != context.scope.conversation_id
            or scope['owner_epoch'] != context.scope.owner_epoch):
        _deny()
    return _json(scope)


@dataclass(frozen=True, slots=True)
class _OwnerPositive:
    owner: object
    binding: InteractiveBinding
    context: object
    ref: str
    arguments: bytes
    call_material: bytes
    policy: ToolCapability
    policy_material: bytes
    action_sha256: str
    mode: str
    permission_revision: str
    permission_mode: str
    effect_revision: str
    turn_id: str
    turn_epoch: str
    policy_stamp: str
    pending: object | None
    review: object | None
    model_ref: str | None
    review_escalation: str | None
    deadline: float | None
    expires_at_unix_ms: int | None
    native_scope: bytes | None


@dataclass(slots=True)
class _Capture:
    binding: InteractiveBinding
    execution_id: str
    ref: str
    arguments: bytes
    call_material: bytes
    target_restriction: str | None
    thread_id: int
    turn_id: str
    turn_epoch: str
    active: bool = True
    authorizing: bool = False
    attempted: bool = False
    allowed: bool = False
    bad: bool = False
    minted: bool = False
    positive: _OwnerPositive | None = None
    lease_id: str | None = None
    recovery: tuple[str, str] | None = None


_capture: ContextVar[_Capture | None] = ContextVar('shared_sequence_effect_capture', default=None)
_checkpoint_policy_offer: ContextVar[dict | None] = ContextVar('shared_sequence_checkpoint_offer', default=None)


def _bind_mcp_history_dispatch(request: dict, *, attempt_id: str):
    from core.shared.sequence_mcp_wire import _interactive_history_owner

    capture = _capture.get()
    if (capture is None or capture.ref != MCP_DESCRIPTOR_REF or not capture.active or not capture.allowed
            or capture.bad or capture.recovery is not None or capture.thread_id != get_ident()
            or capture.positive is None or capture.positive.native_scope is None
            or request.get("descriptor_ref") != MCP_DESCRIPTOR_REF or request.get("attempt_ref") != attempt_id
            or request.get("execution_id") != capture.execution_id
            or request.get("arguments") != json.loads(capture.arguments)):
        _deny()
    controller = request.get("request_sha256")
    if type(controller) is not str or _HEX.fullmatch(controller) is None:
        _deny()
    dispatch = token_hex(16)
    capture.recovery = (dispatch, controller)
    return {"dispatch_id": dispatch, "controller_request_sha256": controller,
            "owner_sha256": _interactive_history_owner(json.loads(capture.positive.native_scope))}


def _capture_owner_positive(owner, context, ref, arguments, policy, action_sha, mode, pending, stamp):
    capture = _capture.get()
    if (capture is None or not capture.active or not capture.authorizing
            or capture.thread_id != get_ident() or capture.ref != ref):
        return
    # These hooks are called only by the two original owner success edges.
    # No registry mutex, policy callback, Future wait, or approval creation here.
    try:
        from .owner import ACTIVE, AgentState, ConversationFramework, _PendingApproval, digest

        if (capture.positive is not None or not isinstance(owner, ConversationFramework)
                or owner._issued.get(capture.binding) is not context
                or not _is_shared_ref(ref) or _json(arguments) != capture.arguments
                or not policy.effect_revision):
            _deny()
        record = owner._agents.owner_record(context.agent_uid)
        if (record is None or record.turn_id is None or record.state not in ACTIVE
                or record.state is AgentState.CANCELLING):
            _deny()
        epochs = [epoch for turn, epoch, _ in owner._history.unresolved_turns(context.history_id)
                  if turn == record.turn_id]
        if len(epochs) != 1 or record.turn_id != capture.turn_id or epochs[0] != capture.turn_epoch:
            _deny()
        turn_epoch = epochs[0]
        model = None if pending is None else pending.model_ref
        expected_stamp = digest([context.approval_revision, owner._effect_approval_revision(policy),
                                 policy.requires_human_approval, mode, model,
                                 record.turn_id, turn_epoch])
        if pending is not None:
            if (type(pending) is not _PendingApproval or pending.context is not context
                    or pending.status != 'consumed' or monotonic() >= pending.deadline
                    or pending.turn_id != record.turn_id or pending.turn_epoch != turn_epoch
                    or pending.review.ref != ref or pending.review.action_sha256 != action_sha
                    or stamp != pending.review.permission_revision or stamp != expected_stamp):
                _deny()
        elif mode != 'allow' or stamp is not None:
            _deny()
        capture.positive = _OwnerPositive(
            owner, capture.binding, context, ref, capture.arguments, capture.call_material,
            policy, _policy_material(policy), action_sha, mode, context.permission_revision,
            context.scope.permission_mode, policy.effect_revision, record.turn_id,
            turn_epoch, expected_stamp, pending, None if pending is None else pending.review,
            model, None if pending is None else pending.review_escalation,
            None if pending is None else pending.deadline,
            None if pending is None else pending.expires_at_unix_ms,
            _native_scope(owner, capture.binding, context),
        )
    except Exception:
        # The original authorization/consumption result and historical receipt
        # are untouched. Failure merely leaves this effect without a lease.
        capture.bad = True


def _capture_owner_allow(owner, context, ref, arguments, policy, action_sha):
    _capture_owner_positive(owner, context, ref, arguments, policy, action_sha, 'allow', None, None)


def _capture_owner_consumed(owner, pending, arguments, policy, action_sha, stamp):
    _capture_owner_positive(owner, pending.context, pending.review.ref, arguments,
                            policy, action_sha, pending.mode, pending, stamp)


@dataclass(frozen=True, slots=True, eq=False)
class _InstalledSharedMcpOffer:
    descriptor_ref: str
    effect_revision: str
    target: bytes
    source_pin: bytes
    action_material: bytes
    call_material: bytes


def _offer_material(offer):
    if (type(offer) is not _InstalledSharedMcpOffer or not _is_shared_ref(offer.descriptor_ref)
            or type(offer.effect_revision) is not str or not offer.effect_revision
            or len(offer.effect_revision) > 256):
        _deny()
    return (offer.descriptor_ref, offer.effect_revision, _blob(offer.target, dict),
            _blob(offer.source_pin, dict), _blob(offer.action_material, dict),
            _blob(offer.call_material, list))


@dataclass(frozen=True, slots=True, eq=False)
class _LeaseDescriptor:
    lease_id: str
    subject_id: str
    project_id: str
    conversation_id: str
    agent_uid: str
    agent_owner_epoch: int
    turn_id: str
    turn_epoch: str
    descriptor_ref: str
    descriptor_sha256: str
    arguments_sha256: str
    action_sha256: str
    permission_revision: str
    permission_mode: str
    effect_revision: str
    policy_stamp: str
    execution_id: str
    current_owner_epoch: str
    generation: int
    step_id: str
    attempt_ref: str
    call_ref: str
    request_sha256: str
    deadline_monotonic_ns: int
    native_scope_sha256: str
    target_sha256: str
    source_pin_sha256: str
    action_material_sha256: str
    approval_id: str | None
    approval_expires_at_unix_ms: int | None


def _descriptor_envelope(reference):
    return tuple(getattr(reference, item.name) for item in fields(_LeaseDescriptor))


def _control_envelope(control):
    return (control.execution_id, control.current_owner_epoch, control.generation,
            control.step_id, control.attempt_ref, control.request_sha256,
            control.deadline_monotonic_ns)


def _installed_backend(backend, request, context):
    # All directory snapshots are released before invoking an identity owner.
    from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentTaskToolRuntime
    from core.yichen_llm_workbench.v2.tools.execution_context import ToolBackendExecutionContext

    try:
        if type(context) is not ToolBackendExecutionContext:
            _deny()
        context.assert_request(request)
        context.raise_if_cancelled()
        control = context.execution_control()
        control.assert_request(request)
        control.assert_current_authority(allow_observation=False)
        runtime = context._current_runtime
        if (type(runtime) is not CurrentTaskToolRuntime or control._current_context is not context
                or control._monotonic_ns() >= control.deadline_monotonic_ns):
            _deny()
        with runtime._lock:
            active = runtime._active.get((control.execution_id, control.attempt_ref))
            scope = runtime._scopes.get(control.execution_id)
            if (active is None or active[0] is not backend or active[1] is not request
                    or active[2] is not context or scope is None or not scope.interactive):
                _deny()
            descriptor = scope.envelope.descriptor(request.descriptor_ref)
            if (descriptor is None or scope.envelope.generation != request.generation
                    or descriptor.descriptor_sha256 != request.descriptor_sha256):
                _deny()
            bundle = runtime._task_bundles.get(control.execution_id)
            private = bundle is not None and request.descriptor_ref in bundle.backends
            installed = bundle.backends if private else runtime._backends
            authorities = bundle.backend_identity_authorities if private else runtime._authorities
            authority = authorities.get(descriptor.origin.execution_authority_ref)
            if (installed.get(request.descriptor_ref) is not backend
                    or backend.descriptor_ref != request.descriptor_ref):
                _deny()
        if authority is not None and authority.verify_backend_identity(
                descriptor=descriptor, backend=backend) is not True:
            _deny()
        control.assert_current_authority(allow_observation=False)
        context.raise_if_cancelled()
        return control, descriptor, authority
    except Exception:
        _deny()


@dataclass(slots=True)
class _Entry:
    reference: _LeaseDescriptor
    envelope: tuple
    capture: _Capture
    positive: _OwnerPositive
    backend: object
    request: object
    context: object
    control: object
    descriptor: object
    authority: object | None
    offer: _InstalledSharedMcpOffer
    offer_material: tuple
    phase: str = 'new'
    policy_offer: dict | None = None


_lock = Lock()
_leases: dict[str, _Entry] = {}


def _lookup(reference):
    # Caller holds _lock. ID lookup is only an index, never authorization.
    if type(reference) is not _LeaseDescriptor:
        _deny()
    entry = _leases.get(reference.lease_id)
    if (entry is None or entry.reference is not reference
            or _descriptor_envelope(reference) != entry.envelope
            or not entry.capture.active or not entry.capture.allowed or entry.capture.bad
            or entry.capture.positive is not entry.positive
            or entry.positive.binding is not entry.capture.binding):
        _deny()
    return entry


def _check_live(entry, *, backend, request, context, offer):
    if (backend is not entry.backend or request is not entry.request
            or context is not entry.context or offer is not entry.offer):
        _deny()
    positive = entry.positive
    control, descriptor, authority = _installed_backend(backend, request, context)
    if (descriptor is not entry.descriptor or authority is not entry.authority
            or _control_envelope(control) != _control_envelope(entry.control)
            or control.cancellation is not entry.control.cancellation
            or not _is_shared_ref(request.descriptor_ref)
            or request.descriptor_ref != positive.ref
            or request.execution_id != entry.capture.execution_id
            or _json(request.arguments) != positive.arguments
            or _offer_material(offer) != entry.offer_material
            or offer.effect_revision != positive.effect_revision
            or offer.call_material != positive.call_material
            or positive.native_scope is None):
        _deny()
    if positive.owner._sequence_effect_lease_current(positive.binding, positive) is not True:
        _deny()
    if _native_scope(positive.owner, positive.binding, positive.context) != positive.native_scope:
        _deny()
    # Recheck current installation/generation/control after the owner policy
    # projection. No registry mutex is held across any of those calls.
    control, descriptor, authority = _installed_backend(backend, request, context)
    if (descriptor is not entry.descriptor or authority is not entry.authority
            or _control_envelope(control) != _control_envelope(entry.control)
            or control.cancellation is not entry.control.cancellation):
        _deny()


def _run_shared_sequence_effect(effect, turn, call, *, record, authorize_dispatch,
                                expected_target_fingerprint=None):
    if (not _is_shared_ref(call.descriptor_ref) or type(turn.binding) is not InteractiveBinding
            or call.descriptor_ref not in turn.binding.tool_refs or type(call.arguments) is not dict
            or type(turn.spec.execution_id) is not str or not turn.spec.execution_id
            or _capture.get() is not None):
        _deny()
    if expected_target_fingerprint is not None and (
            type(expected_target_fingerprint) is not str
            or _HEX.fullmatch(expected_target_fingerprint) is None):
        _deny()
    capture = _Capture(turn.binding, turn.spec.execution_id, call.descriptor_ref,
                       _json(call.arguments), _json(['tool', call.descriptor_ref, call.arguments]),
                       expected_target_fingerprint, get_ident(), turn.turn_id, turn.turn_epoch)
    marker = _capture.set(capture)

    def authorize():
        if not capture.active or capture.attempted or capture.thread_id != get_ident():
            capture.bad = True
            return False
        capture.attempted = True
        capture.authorizing = True
        try:
            allowed = authorize_dispatch() is True
        finally:
            capture.authorizing = False
        capture.allowed = allowed and capture.positive is not None and not capture.bad
        return capture.allowed

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        # Revocation needs no current authority. Never undo an original receipt
        # if cancellation or callback cleanup has lost that authority.
        with _lock:
            capture.active = False
            entry = _leases.get(capture.lease_id)
            if entry is not None and entry.capture is capture:
                del _leases[capture.lease_id]
        _capture.reset(marker)


def _compose_shared_sequence_lease(*, backend, request, context, offer, policy_offer=None):
    '''Installed backend entry, after genuine native mark_dispatched/_active.

    offer is the trusted-source adapter described at the top of this module;
    it is not a receipt, a target restriction, or renderer/model input.
    '''
    capture = _capture.get()
    with _lock:
        if (capture is None or not capture.active or not capture.allowed or capture.bad
                or capture.authorizing or capture.thread_id != get_ident() or capture.minted
                or capture.positive is None):
            _deny()
        capture.minted = True
    try:
        positive = capture.positive
        material = _offer_material(offer)
        if (offer.descriptor_ref != capture.ref or offer.effect_revision != positive.effect_revision
                or offer.call_material != capture.call_material or positive.native_scope is None
                or (capture.target_restriction is not None
                    and sha256(offer.target).hexdigest() != capture.target_restriction)):
            _deny()
        control, descriptor, authority = _installed_backend(backend, request, context)
        binding = capture.binding
        reference = _LeaseDescriptor(
            token_hex(32), binding.subject_id, binding.project_id, binding.conversation_id,
            binding.agent_uid, binding.owner_epoch, positive.turn_id, positive.turn_epoch,
            capture.ref, request.descriptor_sha256, sha256(capture.arguments).hexdigest(),
            positive.action_sha256, positive.permission_revision, positive.permission_mode,
            positive.effect_revision, positive.policy_stamp, control.execution_id,
            control.current_owner_epoch, control.generation, control.step_id, control.attempt_ref,
            request.call_ref, control.request_sha256, control.deadline_monotonic_ns,
            sha256(positive.native_scope).hexdigest(), sha256(offer.target).hexdigest(),
            sha256(offer.source_pin).hexdigest(), sha256(offer.action_material).hexdigest(),
            None if positive.review is None else positive.review.approval_id,
            positive.expires_at_unix_ms,
        )
        entry = _Entry(reference, _descriptor_envelope(reference), capture, positive,
                       backend, request, context, control, descriptor, authority, offer, material)
        entry.policy_offer = policy_offer
        _check_live(entry, backend=backend, request=request, context=context, offer=offer)
        with _lock:
            if (not capture.active or capture.bad or len(_leases) >= _MAX_ACTIVE
                    or reference.lease_id in _leases):
                _deny()
            _leases[reference.lease_id] = entry
            capture.lease_id = reference.lease_id
        return reference
    except Exception:
        with _lock:
            capture.bad = True
        _deny()


def _authorized_offer_for_backend(*, backend, request, context, resource, arguments):
    capture = _capture.get()
    if capture is None or capture.positive is None:
        _deny()
    if (capture.ref != MCP_DESCRIPTOR_REF or capture.positive.effect_revision != resource["resource_sha256"]
            or json.loads(capture.arguments) != arguments):
        _deny()
    offer = _InstalledSharedMcpOffer(
        capture.ref, capture.positive.effect_revision,
        _json({"resource_sha256": resource["resource_sha256"]}),
        _json({"package_id": resource["package_id"], "version": resource["version"]}),
        _json({"operation": "external_mcp_call", "tool_name": resource["tool_name"]}),
        capture.call_material,
    )
    return _compose_shared_sequence_lease(backend=backend, request=request, context=context, offer=offer,
                                         policy_offer=json.loads(_json(resource)))


def _publish_shared_sequence_lease(reference):
    '''Data-only projection, NOT phase validation or a portable permit.'''
    with _lock:
        _lookup(reference)
        return {item.name: getattr(reference, item.name) for item in fields(_LeaseDescriptor)}


def _release_mcp_lease_for_supervisor(reference):
    """The only transferable values are an exact reference and binding digest."""
    with _lock:
        entry = _lookup(reference)
        binding_sha256 = sha256(_json(list(_descriptor_envelope(reference)))).hexdigest()
        resource = json.loads(entry.offer.target).get('resource_sha256')
        if type(resource) is not str or _HEX.fullmatch(resource) is None:
            _deny()
        arguments = json.loads(entry.positive.arguments)
        arguments = arguments['arguments'] if reference.descriptor_ref == MCP_DESCRIPTOR_REF else arguments
        return {'lease_id': reference.lease_id, 'binding_sha256': binding_sha256,
                'resource_sha256': resource, 'arguments_sha256': sha256(_json(arguments)).hexdigest(),
                'controller_request_sha256': reference.request_sha256}


def check_supervised_mcp_lease(payload):
    """Installed private reverse mailbox handler, not a framework command."""
    if type(payload) is not dict or set(payload) != {
        'lease_id', 'binding_sha256', 'resource_sha256', 'arguments_sha256',
        'controller_request_sha256', 'phase', 'challenge_id',
    }:
        _deny()
    lease_id = payload['lease_id']
    challenge = payload['challenge_id']
    if (type(lease_id) is not str or _HEX.fullmatch(lease_id) is None
            or type(challenge) is not str or re.fullmatch(r'[a-f0-9]{32}', challenge) is None):
        _deny()
    with _lock:
        entry = _leases.get(lease_id)
    if entry is None:
        _deny()
    expected = _release_mcp_lease_for_supervisor(entry.reference)
    if any(payload[key] != item for key, item in expected.items()):
        _deny()
    _consume_shared_sequence_phase(entry.reference, phase=payload['phase'], backend=entry.backend,
                                   request=entry.request, context=entry.context, offer=entry.offer)
    return {'state': 'admitted', 'challenge_id': challenge, 'binding_sha256': expected['binding_sha256']}


def _consume_shared_sequence_phase(reference, *, phase, backend, request, context, offer):
    '''Consume immediately before the exact connect or actual MCP call.

    Returns no reusable permit. Installed composition must retain the original
    reference, request, context, backend and accepted offer, including for a
    future short reverse RPC. No lookup-by-ID authorization is exposed.
    '''
    if phase not in ('pre_connect', 'business_call'):
        _deny()
    expected = 'new' if phase == 'pre_connect' else 'connected'
    checking = 'checking_' + phase
    with _lock:
        entry = _lookup(reference)
        if entry.phase != expected:
            if entry.phase != 'spent':
                entry.phase = 'denied'
            _deny()
        entry.phase = checking
    try:
        # The originating Beichen request is already rechecking its own live
        # exact head; never recursively ask that same pipe for the offer.
        marker = _checkpoint_policy_offer.set(entry.policy_offer)
        try:
            _check_live(entry, backend=backend, request=request, context=context, offer=offer)
        finally:
            _checkpoint_policy_offer.reset(marker)
    except Exception:
        with _lock:
            if _leases.get(reference.lease_id) is entry and entry.phase == checking:
                entry.phase = 'denied'
        _deny()
    with _lock:
        if _lookup(reference) is not entry or entry.phase != checking:
            _deny()
        entry.phase = 'connected' if phase == 'pre_connect' else 'spent'

