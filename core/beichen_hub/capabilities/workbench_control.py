"""Model registration for the exact local Workbench owner bridge."""

from core.shared.workbench_control_wire import action_schema, workbench_control_package_id

from ..contracts import (
    CapabilityDefinition, CapabilityPolicyDecision, CapabilityPolicyOutcome, CapabilitySideEffect,
    canonical_json_hash,
)
from ..errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from ..governance.contracts import HardPermission
from ..sidecar_protocol import SidecarHostGatewayError
from .execution_evidence import ToolExecutionOriginKind
from .host_command_approval import has_native_host_confirmation, is_local_core_approver, local_host_command_scope
from .provider import CapabilityRegistration


_READS = frozenset({"targets", "projects", "status", "history", "agents", "receipt", "presentation_receipt",
                    "draft_read", "reload_receipt", "task_list", "task_get", "task_logs",
                    "schedule_list", "schedule_get", "schedule_receipt", "cards", "progress", "queue_list"})
_ADMIN = {"delete": HardPermission.WORKSPACE_WRITE, "reload": HardPermission.SYSTEM_MAINTENANCE,
          "task_cancel": HardPermission.WORKSPACE_WRITE}
_LOCAL_WRITES = frozenset({"decide", "answer", "queue_update", "queue_remove", "queue_reorder"})
_LOCAL_WRITE_FIELDS = {"send": ("attachment_ids",), "queue": ("attachment_ids",),
                       "resume_queue": ("expected_turn_id", "expected_turn_epoch")}
_APPROVAL_REQUIRED = "conversation.framework.beichen_control_core_approval_required"
_CONTROL_DENIED = "conversation.framework.beichen_control_denied"
_LOCAL_WRITE_REQUIRED = "This Workbench change requires the current authenticated owner in the main Beichen conversation."
_DESCRIPTIONS = {
    "targets": "查找本机主人获准的普通或项目工作台会话，返回可复制的同源会话链接。",
    "projects": "列出本机主人的工作台普通项目和项目插件，不返回目录路径。",
    "create": "在已有的精确项目内创建普通工作台会话，省略项目则建独立会话。",
    "status": "查看获准会话的当前轮、队列与最近真实终态。",
    "history": "分页阅读获准会话的用户和助理正文摘录；不返回隐藏推理、工具记录或附件内容。",
    "agents": "分页查看获准会话的主智能体和直属子智能体的身份、归属及状态。",
    "delete": "按会话修订请求删除明确授权的工作台会话；当前是否允许仍由原生所有者决定。",
    "send": "在获准工作台会话发起或继续一轮。本机主人可按 ID 附带该工作台会话中已授权的附件，不接收文件路径。",
    "queue": "给获准工作台会话排入一条消息。本机主人可按 ID 附带该工作台会话中已授权的附件。",
    "steer": "向精确当前轮递交安全点插话。",
    "resume_queue": "按当前队列修订启动已排队的消息。若要在活动轮插入，须同时指定队列条目、该轮 ID 和轮代。",
    "stop": "请求停止获准会话的精确当前轮。",
    "receipt": "按原操作号查消息、队列、审批或答卡回执，不重发。decide 可用上页 previous_before_sequence 作为 before_sequence 继续查。",
    "cards": "按用户要求读取精确项目会话的审批卡和问题卡、状态及当前可操作性；不作决定。",
    "decide": ("按用户明确委托批准或拒绝精确审批卡，可附简短理由。普通卡可由获准本机北辰处理；"
               "须核心的卡仅限经当前治理确认的北辰核心角色，不借用真人核心身份。"),
    "answer": "按用户明确委托回答精确问题卡；从卡选项中择一或填写文本。不把答复当审批。",
    "progress": "查看获准会话公开阶段、工具、用量和附件 ID。默认读末尾，向前给 before_sequence，向后给 after_sequence，不能同时给。",
    "queue_list": "查看获准工作台会话的排队条目、顺序和当前修订。",
    "queue_update": "按当前队列修订更新获准会话中指定条目的正文，保留原有附件。",
    "queue_remove": "按当前队列修订移除获准会话中的指定排队条目，不停止当前轮。",
    "queue_reorder": "按当前队列修订重排获准会话的全部排队条目，不删除条目。",
    "sidebar_show": "将获准会话的右侧栏设为指定视图。pending 仅表示已登记，applied 才表示已呈现。",
    "sidebar_hide": "请求隐藏获准工作台会话的右侧栏。pending 不代表已经呈现。",
    "sidebar_preview": "请求预览获准会话中按 ID 指定的本有附件，不读取任意本机路径。",
    "presentation_receipt": "观察已登记的右侧栏操作是否已呈现，不发起新操作。",
    "draft_read": "读取获准会话的后台草稿修订；有权时可明确请求草稿正文。",
    "draft_edit": "按草稿修订替换获准会话的后台草稿，不发消息或启动一轮。",
    "draft_patch": "按草稿修订替换一处唯一匹配的原文片段；可只删这一处，不返回整稿。",
    "draft_clear": "按现有修订清空获准会话的后台草稿，不停止会话。",
    "draft_send": "按现有修订提交获准会话的后台草稿。只以原工作台发送回执确认是否被接纳。",
    "reload": "请求本机所有者重载工作台运行时；可能中断进行中的工作。仅适用于获准北辰来源。",
    "reload_receipt": "观察原重载请求的真实回执，不发起新请求。",
    "task_list": "分页查看当前本机工作台的一次性无头 Task 智能体；不读北辰本地等待列表。",
    "task_get": "按工作台 execution_ref 或原北辰快捷回执的 local_task_id 查看无头 Task 的真实状态和子任务计数。",
    "task_cancel": "按工作台 execution_ref 或原北辰快捷回执的 local_task_id 请求获准的无头 Task 终止；请求不等于终态。",
    "task_logs": "按工作台 execution_ref 或原北辰快捷回执的 local_task_id 分页看日志事件类别和状态；不返回原文或工具数据。",
    "schedule_list": "列出本控制范围的工作台计划、当前状态和下一次时刻，不读取北辰内部调度。",
    "schedule_get": "按精确计划 ID 查看工作台计划、当前修订及最近保留的真实发生回执；无下次时间不等于已执行。",
    "schedule_create": ("按已获准的精确工作台项目和会话 ID 创建计划。相对单次用 timing.kind=after 和 delay_seconds，"
                        "由宿主从保存时刻计时；绝对单次用未来 UTC 毫秒。不提前执行提示或把链接当授权。"),
    "schedule_update": "按当前修订更新工作台计划。",
    "schedule_set_enabled": "按当前修订暂停或启用工作台计划。",
    "schedule_remove": "移除工作台计划，不停止已接纳的轮次。",
    "schedule_receipt": "查询原工作台计划变更回执，不重发。",
}


def _has_local_operator(bridge, context):
    try:
        if context.is_cancelled() or local_host_command_scope(context) is None:
            return False
        caller = context.execution_caller_binding()
        return (caller.origin_kind == ToolExecutionOriginKind.MODEL and caller.origin_operation_id is None
                and caller.parent_operation_id is None and context.monitoring_parent_invocation_id is None
                and bridge.verify_host_command_operator(context) is True and not context.is_cancelled())
    except SidecarHostGatewayError:
        return False


class _AdminGuard:
    def __init__(self, bridge, software_authorizer, action):
        self._bridge, self._software_authorizer, self._action = bridge, software_authorizer, action

    def _local(self, context):
        return _has_local_operator(self._bridge, context)

    def _software_core(self):
        try:
            return self._software_authorizer is not None and self._software_authorizer(_ADMIN[self._action]) is True
        except (SidecarHostGatewayError, ValueError, RuntimeError):
            return False

    def _human_core(self, context):
        try:
            facts = self._bridge.workbench_core_approver_facts(context)
            return (is_local_core_approver(context, facts) and facts.get("write_allowed") is True)
        except SidecarHostGatewayError:
            return False

    def evaluate(self, request, definition, context):
        if self._local(context):
            if self._software_core():
                return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
            if self._human_core(context):
                if self._action == "delete":
                    args = request.arguments
                    subject = (f"删除本机工作台会话 {args['conversation_id']}（项目 {args['project_id']}，"
                               f"会话代 {args['owner_epoch']}，修订 {args['expected_revision']}）")
                elif self._action == "task_cancel":
                    args = request.arguments
                    target = args["execution_ref"] if "execution_ref" in args else args["local_task_id"]
                    subject = f"终止本机工作台无头任务 {target}"
                else:
                    subject = "重启本机工作台；在途会话与任务可能中断"
                return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
                    code=_APPROVAL_REQUIRED, message="This operation needs exact approval from the verified local core administrator.",
                    confirmation_subject=subject)
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY, code=_APPROVAL_REQUIRED,
            message="Use the authenticated local core administrator in the main Beichen conversation.")

    def approval(self, arguments, context):
        if self._local(context):
            if self._software_core():
                return "beichen_core"
            grant, request = context.confirmation_grant, context.current_execution_request
            expected_capability = f"beichen.workbench.control.{self._action}"
            if (grant is not None and request is not None
                    and request.capability_id == grant.capability_id == expected_capability
                    and request.tool_call_id == grant.tool_call_id
                    and request.arguments_hash == grant.arguments_hash == canonical_json_hash(arguments)
                    and has_native_host_confirmation(context) and self._human_core(context)):
                return "human_core"
        raise HubRuntimeError(_APPROVAL_REQUIRED, "The exact local core approval is missing or no longer current.")


class _Handler:
    def __init__(self, bridge, action, admin_guard=None):
        self._bridge, self._action, self._admin_guard = bridge, action, admin_guard

    def _needs_operator(self, arguments):
        return self._action in _LOCAL_WRITES or any(
            key in arguments for key in _LOCAL_WRITE_FIELDS.get(self._action, ()))

    def _autonomous_available(self, context):
        can_use = getattr(self._bridge, "can_use_autonomous_tool", None)
        return (self._admin_guard is None and callable(can_use)
                and can_use(context, workbench_control_package_id(self._action), self._action) is True)

    def evaluate(self, request, definition, context):
        if (not self._needs_operator(request.arguments) or _has_local_operator(self._bridge, context)
                or self._autonomous_available(context)):
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY, code=_CONTROL_DENIED,
                                        message=_LOCAL_WRITE_REQUIRED)

    def execute(self, arguments, context):
        if context.current_execution_id is None or context.is_cancelled():
            raise HubRuntimeError("HUB-WORKBENCH-CONTROL-DENIED", "No live local Workbench control invocation.")
        autonomous = self._autonomous_available(context)
        if self._needs_operator(arguments) and not autonomous and not _has_local_operator(self._bridge, context):
            raise HubRuntimeError(_CONTROL_DENIED, _LOCAL_WRITE_REQUIRED)
        operation_id = canonical_json_hash(["beichen.workbench.control.v1", str(context.current_execution_id)])[:32]
        approval = self._admin_guard.approval(arguments, context) if self._admin_guard is not None else None

        def uncertain():
            if self._action == "task_cancel":
                message = "Task cancellation outcome is unknown. Query this exact Workbench Task; do not repeat the cancellation blindly."
            elif self._action == "decide":
                message = "The approval result is unknown. Query workbench_receipt for the original decide operation; never repeat it."
            else:
                message = "The exact Workbench receipt is unknown. Observe the original operation; do not send it again."
            return HubRuntimeError(HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                message, details={"operation_id": operation_id, "status": "outcome_unknown"})

        try:
            packet = {"action": self._action, "arguments": arguments, "operation_id": operation_id}
            if approval is not None:
                packet["approval"] = approval
            if autonomous:
                result = self._bridge.request_autonomous_tool(context, workbench_control_package_id(self._action), packet)
            else:
                result = self._bridge.request_workbench_control(context.run_id, packet)
        except SidecarHostGatewayError as error:
            # Native pre-dispatch busy/denial remains distinct from lost receipts.
            exact = {"conversation.framework.beichen_control_busy", _CONTROL_DENIED,
                     "conversation.framework.beichen_headless_task_request_invalid", _APPROVAL_REQUIRED,
                     "beichen.workbench.binding_not_found", "beichen.workbench.delivery_storage_unavailable",
                     "beichen.workbench.task_not_admitted", "llm.workbench.task_interrupted_by_restart",
                     "sidecar.host_gateway_context_unavailable"}
            if error.code not in exact:
                raise uncertain() from None
            return {"status": "rejected", "operation_id": operation_id, "code": error.code}
        if type(result) is not dict or result.get("status") not in {"observed", "rejected", "outcome_unknown"}:
            raise uncertain()
        if result["status"] == "outcome_unknown":
            raise uncertain()
        return {**result, "operation_id": operation_id}


class WorkbenchControlCapabilityProvider:
    provider_id = "beichen.workbench.control"

    def __init__(self, bridge, software_authorizer=None):
        self._bridge = bridge
        self._software_authorizer = software_authorizer

    def load(self):
        entries = []
        for action, description in _DESCRIPTIONS.items():
            admin_guard = _AdminGuard(self._bridge, self._software_authorizer, action) if action in _ADMIN else None
            handler = _Handler(self._bridge, action, admin_guard)
            guard = handler if action in _LOCAL_WRITES or action in _LOCAL_WRITE_FIELDS else admin_guard
            entries.append(CapabilityRegistration(definition=CapabilityDefinition(
                capability_id=f"beichen.workbench.control.{action}", llm_name=f"workbench_{action}",
                description=description, input_schema=action_schema(action, beichen=True),
                package_id=workbench_control_package_id(action),
                strict=False, side_effect=CapabilitySideEffect.READ if action in _READS else CapabilitySideEffect.WRITE,
                timeout_seconds=15.0 if guard is not None else 10.0),
                handler=handler, guard=guard, manual_confirmation_only=admin_guard is not None))
        return tuple(entries)
