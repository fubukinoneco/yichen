from __future__ import annotations

import json
import unicodedata
from collections import OrderedDict
from collections.abc import Callable, Mapping
from threading import Lock
from time import monotonic

from core.shared.windows_powershell import powershell_script

from ..capture_evidence import trusted_desktop_capture_scope
from ..contracts.capability import HostCommandPlan, ToolExecutionResult
from ..contracts.common import utc_now
from ..contracts.event import ActorKind, EventType, InboundEvent, InteractionDecision, InteractionResponsePayload, SessionScope
from ..contracts.run import InteractionKind
from ..errors import HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED
from .provider import ToolExecutionContext


TERMINAL_APPROVAL_SCOPE = "same_terminal_idle_300_seconds"
TERMINAL_IDLE_SECONDS = 300.0


class TerminalApprovalLeases:
    """Ephemeral bookkeeping for existing native core approvals, not an authority source."""

    def __init__(self, clock: Callable[[], float] = monotonic) -> None:
        self._clock = clock
        self._lock = Lock()
        self._epoch = 0
        self._entries: OrderedDict[tuple[object, ...], tuple[str, float]] = OrderedDict()

    def epoch(self) -> int:
        with self._lock:
            return self._epoch

    def clear(self) -> None:
        with self._lock:
            self._epoch += 1
            self._entries.clear()

    def active(self, key: tuple[object, ...]) -> str | None:
        with self._lock:
            entry = self._entries.get(key)
            if entry is None:
                return None
            if self._clock() - entry[1] >= TERMINAL_IDLE_SECONDS:
                self._entries.pop(key, None)
                return None
            return entry[0]

    def complete(self, key: tuple[object, ...], *, epoch: int, approval_id: str, first: bool) -> None:
        with self._lock:
            if epoch != self._epoch:
                return
            if not first:
                entry = self._entries.get(key)
                if entry is None or entry[0] != approval_id:
                    return
            self._entries[key] = (approval_id, self._clock())
            self._entries.move_to_end(key)
            if len(self._entries) > 128:
                self._entries.popitem(last=False)


def _desktop_scope(event: InboundEvent) -> tuple[str, str, str, str, int] | None:
    metadata = event.source.metadata
    scope = metadata.get("beichen_trusted_host_scope")
    trusted = trusted_desktop_capture_scope(scope)
    source = metadata.get("source")
    source_metadata = source.get("metadata") if isinstance(source, dict) else None
    if (
        trusted is None or not isinstance(scope, dict) or scope.get("host_command_operator") is not True
        or event.source.adapter != "native_frontend" or event.source.instance_id != "native-default"
        or event.source.module_id != "native.interaction.main"
        or event.actor.kind != ActorKind.USER or event.session.scope != SessionScope.DIRECT
        or not event.direct_user_interaction
        or not isinstance(source_metadata, dict) or source_metadata.get("workspace_id") != trusted[1]
        or scope["desktop_session_id"] != event.session.session_id
        or scope["principal_id"] != event.actor.external_id
    ):
        return None
    return trusted[0], scope["principal_id"], trusted[1], scope["desktop_session_id"], trusted[2]


def local_host_command_scope(context: ToolExecutionContext) -> tuple[str, str, str, str, int] | None:
    root = context.root_event
    if (root is None or root.event_type != EventType.MESSAGE or root.event_id != context.event_id
            or root.source != context.source or root.actor != context.actor or root.session != context.session):
        return None
    return _desktop_scope(root)


def has_native_host_confirmation(context: ToolExecutionContext) -> bool:
    grant, response = context.confirmation_grant, context.trigger_event
    scope = local_host_command_scope(context)
    if (grant is None or grant.expires_at is None or grant.expires_at <= utc_now()
            or response is None or scope is None or _desktop_scope(response) != scope):
        return False
    payload = response.payload
    return (isinstance(payload, InteractionResponsePayload)
            and payload.interaction_kind == InteractionKind.CONFIRMATION
            and payload.decision == InteractionDecision.ACCEPTED
            and payload.run_id == context.run_id == grant.run_id
            and payload.interaction_id == grant.interaction_id)


def is_local_core_approver(context: ToolExecutionContext, facts: Mapping[str, object]) -> bool:
    binding = context.governance_caller_binding
    revision = facts.get("governance_revision")
    return (local_host_command_scope(context) is not None
            and binding is not None and binding.run_id == context.run_id
            and type(facts.get("schema_version")) is int and facts["schema_version"] == 1
            and facts.get("local_core_approver") is True
            and facts.get("actor_person_id") == binding.principal_id
            and type(revision) is int and revision >= binding.governance_revision)


def has_full_host_approval(context: ToolExecutionContext, facts: Mapping[str, object]) -> bool:
    return is_local_core_approver(context, facts) and facts.get("automatic_approval_enabled") is True


def pending_host_command_plan(result: ToolExecutionResult) -> HostCommandPlan | None:
    if result.error_code != HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED:
        return None
    output = result.output
    if not isinstance(output, dict):
        raise ValueError("Missing frozen host command preview")
    return HostCommandPlan.model_validate(output.get("command_preview"))


def host_command_prompt(plan: HostCommandPlan) -> str:
    # Encode argv as structured data, not as a shell command users can copy or
    # model-supplied text that can obscure what is being authorized.
    commands = "\n".join(f"argv {index}: {_display_json(argv)}"
                         for index, argv in enumerate(plan.argv, 1))
    if plan.approval_scope == TERMINAL_APPROVAL_SCOPE and plan.argv[0][-2:-1] == ("-EncodedCommand",):
        script = powershell_script(plan.argv[0][-1])
        commands = f"PowerShell 7 命令：{_display_json(script)}"
    sandboxed = plan.execution == "sandboxed"
    context = (
        "是否在北辰私有沙盒中运行 PowerShell 7？该模式不访问网络，也不继承项目或 Skill 的目录授权。\n"
        f"私有目录权限：{'读写' if plan.sandbox_access == 'write' else '只读'}。\n" if sandboxed else
        "是否以当前 Windows 用户权限在非沙盒模式下执行？不会提升为管理员权限。"
        "命令可能运行项目代码、访问网络、读取或修改工作目录以外的文件。取消不会撤销已发生的操作。\n"
    )
    return (
        context
        + ("此批准同时允许当前会话在同一工作目录、使用同一 PowerShell 7 解释器执行其他命令。"
           "执行结果确认后按使用续期，闲置五分钟后须重新批准。"
           + ("此授权不适用于非沙盒命令。\n" if sandboxed else "工作目录不是安全隔离范围。\n")
           if plan.approval_scope == TERMINAL_APPROVAL_SCOPE else "")
        + f"命令配置：{plan.profile}\n工作目录：{_display_json(plan.cwd)}\n"
        + (f"首项失败后停止：{'是' if plan.stop_on_failure else '否'}\n" if len(plan.argv) > 1 else "")
        + commands
    )


def _display_json(value: str | tuple[str, ...]) -> str:
    # Keep ordinary Windows filenames legible without displaying direction or
    # line-break controls that could disguise the reviewed command.
    return "".join(json.dumps(char, ensure_ascii=True)[1:-1]
                   if unicodedata.category(char) in {"Cc", "Cf", "Cs", "Zl", "Zp"} else char
                   for char in json.dumps(value, ensure_ascii=False))
