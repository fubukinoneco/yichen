"""Model descriptors over the already authenticated conversation owner."""

from contextvars import ContextVar
from dataclasses import dataclass
from time import monotonic_ns

from core.shared.workbench_control_wire import (
    WORKBENCH_CONVERSATION_RESOURCE, WORKBENCH_CONTROL_GROUP, WORKBENCH_CONTROL_GUIDE_ID,
    WORKBENCH_SCHEDULE_GROUP, action_schema,
)
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveBinding, InteractiveError
from core.yichen_llm_workbench.v2.contracts import _thaw_json_containers, canonical_sha256
from core.yichen_llm_workbench.v2.tools.descriptors import ToolEffectClass

from .contracts import FrameworkError
from .schedule_control import MODEL_SCHEDULE_DENIALS, TIMER_MODELS
from .tools import _AgentBackend, _tool_bundle
from .workbench_conversation_control import (
    CONTROL_REFS, KNOWN_CONTROL_REJECTIONS, READ_ACTIONS, SELECT_REF, WRITE_ACTIONS, descriptor_material,
)


GUIDE_DESCRIPTOR_REF = "workbench.common.workbench-use-guide.v1"
_TIMER = {f"workbench.common.{action.replace('_', '-')}.v1": action for action in TIMER_MODELS}
_SCHEDULE_GROUP_VERSION = canonical_sha256([[ref, action, action_schema(action)] for ref, action in sorted(_TIMER.items())])
_CONVERSATION_GROUP_VERSION = canonical_sha256([[ref, *descriptor_material(action)]
    for ref, action in sorted(CONTROL_REFS.items())])
_DESCRIPTIONS = {
    "guide": (
        "Read the standard Workbench use Skill. In local main chat, cite this turn's successful "
        "public HTTPS body reads inline as [[cite:web-source:HASH]]. Copy the exact source_identity_ref "
        "including prefix; never cite snippets or page-supplied IDs."
    ),
    "schedule_list": (
        "Schedule list: list this conversation's planned Workbench runs. Even when schedules is empty, "
        "current_target is the authenticated target for this conversation, and now_unix_ms is the host clock "
        "in UTC Unix milliseconds. Use current_target for this conversation; use Schedule get for the latest occurrence."
    ),
    "schedule_get": (
        "Read an authorized Workbench schedule, current revision, and latest observed occurrence for this exact ID. "
        "No next due time does not mean the run completed. Only an occurrence outcome confirms execution status."
    ),
    "schedule_create": (
        "Schedule create: arrange a future Workbench turn, rather than doing the task now. For this conversation "
        "(the default if no other target was requested), copy current_target from Schedule list into definition.target. "
        "For a one-time delay, use timing.kind=after and timing.delay_seconds; the host counts from the approved save. "
        "Use timing.kind=once with future UTC at_unix_ms only for an absolute time. Do not look up target IDs or time "
        "in files, shell, or agent tools. Put the requested action (including any requested child-agent work) in "
        "definition.prompt; do not run it early. "
        "Only report a pending run after a successful create receipt with a schedule_id and non-null next_due_unix_ms. "
        "If the outcome is uncertain, check Schedule receipt when operation_id is known, or Schedule list; "
        "do not blindly create another schedule."
    ),
    "schedule_update": "Replace an authorized schedule definition at an exact revision.",
    "schedule_set_enabled": "Pause or enable an authorized schedule at its current revision.",
    "schedule_remove": "Remove an authorized schedule without interrupting accepted turns.",
    "schedule_receipt": "Read an exact previous schedule operation receipt without repeating it.",
}
READS = frozenset({"schedule_list", "schedule_get", "schedule_receipt", "guide"})


def workbench_control_action(ref):
    return "guide" if ref == GUIDE_DESCRIPTOR_REF else _TIMER.get(ref, CONTROL_REFS.get(ref))


def workbench_control_resource(ref):
    if ref == GUIDE_DESCRIPTOR_REF:
        return "guide"
    if ref in _TIMER:
        return "schedule"
    if ref in CONTROL_REFS:
        return WORKBENCH_CONVERSATION_RESOURCE
    return None


@dataclass(frozen=True, slots=True)
class _Dispatch:
    binding: InteractiveBinding
    execution_id: str
    descriptor_ref: str
    arguments_sha256: str
    revision: int
    turn_id: str
    launch: object
    history_delivery: object | None


_dispatch = ContextVar("workbench_control_dispatch", default=None)


def run_workbench_control_effect(effect, turn, call, *, record, authorize_dispatch, launch=None, history_delivery=None):
    resource = workbench_control_resource(call.descriptor_ref)
    if resource is None:
        raise FrameworkError("schedule_source_denied")
    pin = turn.workbench_control_revisions.get(resource)
    issued = False
    marker = _dispatch.set(None)

    def authorize():
        nonlocal issued
        if (issued or type(pin) is not int or type(turn.binding) is not InteractiveBinding
                or call.descriptor_ref not in turn.binding.tool_refs):
            return False
        if history_delivery is None:
            allowed = authorize_dispatch()
        else:
            from .local_history import capture_history_dispatch

            with capture_history_dispatch(history_delivery):
                allowed = authorize_dispatch()
        if allowed is not True:
            return False
        issued = True
        _dispatch.set(_Dispatch(turn.binding, turn.spec.execution_id, call.descriptor_ref,
                                canonical_sha256(call.arguments), pin,
                                turn.turn_id if resource == WORKBENCH_CONVERSATION_RESOURCE else "", launch, history_delivery))
        return True

    try:
        return effect(turn, call, record=record, authorize_dispatch=authorize)
    finally:
        _dispatch.reset(marker)


class _ControlBackend:
    def __init__(self, ref, owner):
        self.descriptor_ref, self._owner = ref, owner
        self.authority = f"conversation.framework.{workbench_control_action(ref)}.execution"

    def query(self, request, *, context):
        context.assert_request(request)
        return None

    reconcile = query

    def execute(self, request, *, context):
        context.assert_request(request)
        control = context.execution_control()
        control.assert_current_authority(allow_observation=False)
        started = monotonic_ns()
        dispatch = _dispatch.get()
        _dispatch.set(None)

        def outcome(**fields):
            return _AgentBackend._outcome(request, started, prefix="conversation-workbench-control",
                                          authority_ref=self.authority, **fields)

        if (dispatch is None or request.source_artifacts or request.descriptor_ref != self.descriptor_ref
                or (dispatch.execution_id, dispatch.descriptor_ref, dispatch.arguments_sha256) != (
                    request.execution_id, request.descriptor_ref, canonical_sha256(request.arguments))):
            return outcome(code="conversation.framework.schedule_source_denied")
        if context.is_cancelled():
            return outcome(code="conversation.framework.workbench_control_cancelled", cancelled=True)
        action = workbench_control_action(self.descriptor_ref)
        conversation = self.descriptor_ref in CONTROL_REFS
        group = (WORKBENCH_CONTROL_GROUP if conversation else
                 WORKBENCH_CONTROL_GUIDE_ID if action == 'guide' else WORKBENCH_SCHEDULE_GROUP)
        version = _CONVERSATION_GROUP_VERSION if conversation else _SCHEDULE_GROUP_VERSION
        denials = KNOWN_CONTROL_REJECTIONS if conversation else MODEL_SCHEDULE_DENIALS
        operation_id = canonical_sha256([request.execution_id, request.idempotency_key, self.descriptor_ref])[:32]
        observer = getattr(getattr(self._owner, '__self__', None), 'observe_workbench_control_sequence', None)
        admission_ns = None

        def admitted():
            # This only captures the original fenced edge under the owner's lock.
            nonlocal admission_ns
            admission_ns = monotonic_ns()

        def observe(version, measured):
            if observer is not None and admission_ns is not None:
                span = None if action == 'guide' else (monotonic_ns() - admission_ns) // 1_000_000
                observation = {'package_id': group,
                    'version_sha256': version, 'execution_id': request.execution_id,
                    'attempt_ref': operation_id, 'execution_harness': 'workbench'}
                try:
                    observer(dispatch.binding, {**observation, 'phase': 'start'})
                    observer(dispatch.binding, {**observation, 'phase': 'terminal', 'outcome': measured, 'elapsed_ms': span})
                except Exception:
                    pass

        def current():
            control.checkpoint_deadline()
            return not context.is_cancelled()

        def disclose(current):
            dispatch.history_delivery.current = current

        try:
            result = self._owner(dispatch.binding, action, _thaw_json_containers(request.arguments),
                expected_revision=dispatch.revision, operation_id=operation_id, current=current, on_admitted=admitted,
                **({'descriptor_ref': self.descriptor_ref, 'turn_id': dispatch.turn_id, 'launch': dispatch.launch,
                    **({'on_disclosure': disclose} if dispatch.history_delivery is not None else {})}
                   if conversation else {}))
        except InteractiveError as error:
            if action != 'guide':
                measured = ('denied' if error.code.endswith('_denied') else 'failed') if error.code in denials else 'unknown'
                observe(version, measured)
            if error.code not in denials:
                raise
            return outcome(code=error.code)
        except Exception:
            if action != 'guide':
                observe(version, 'unknown')
            raise
        if action == 'guide':
            version = result.pop('definition_hash', None)
            if type(version) is str and len(version) == 64 and all(ch in '0123456789abcdef' for ch in version):
                # The original pure read has completed by the time its exact pin is known.
                observe(version, 'succeeded')
        else:
            observe(version, 'succeeded')
        if conversation:
            effect = f"workbench-conversation-control:{operation_id}" if action in WRITE_ACTIONS else None
            return outcome(payload=result, effect_ref=effect)
        receipt = result.get("result", {})
        effect = f"workbench-schedule:{receipt['schedule_id']}" if receipt.get("changed") is True else None
        return outcome(payload=result, effect_ref=effect)


def create_workbench_control_bundle(*, execute, checked_at_unix_ms):
    from core.yichen_llm_workbench.v2.production_config import _merge_managed_non_web_tool_bundles

    bundle = None
    for ref in (*_TIMER, GUIDE_DESCRIPTOR_REF, *CONTROL_REFS):
        action = workbench_control_action(ref)
        read = action in READS
        name = "Read Workbench use Skill" if action == "guide" else action.replace("_", " ").capitalize()
        description = _DESCRIPTIONS.get(action, "Read the standard Workbench use Skill.")
        if ref in CONTROL_REFS:
            read = ref == SELECT_REF or action in READ_ACTIONS
            name = "Select Workbench conversation tools" if ref == SELECT_REF else f"Workbench conversation {name.lower()}"
            description, schema = descriptor_material(action)
        else:
            schema = {"type": "object", "additionalProperties": False, "properties": {}} if action == "guide" else action_schema(action)
        backend = _ControlBackend(ref, execute)
        item = _tool_bundle(checked_at_unix_ms=checked_at_unix_ms, backend=backend,
            name=name, description=description, schema=schema,
            permission=f"conversation.framework.{action}", authority_ref=backend.authority,
            sandbox_ref="conversation.framework.workbench-control.v1", reservation_bytes=32768,
            effect_class=ToolEffectClass.READ_ONLY if read else ToolEffectClass.WORKBENCH_STATE)
        bundle = item if bundle is None else _merge_managed_non_web_tool_bundles(bundle, item)
    return bundle
