from __future__ import annotations

import json

from ...contracts import (
    AgentSafeBoundaryCheckpoint,
    InboundEvent,
    InvocationId,
    RunId,
)
from ...information_control.contracts import ModelVisibleInformation
from ...information_control.contracts import ProjectionStatus


def _group_prompt_line(information: ModelVisibleInformation) -> str:
    identity = information.identity
    governance = information.governance
    if identity.status == ProjectionStatus.UNRESOLVED:
        return "当前分组：陌生人组；尚未建立稳定社会关系。"
    if identity.status == ProjectionStatus.CONFLICT:
        return "当前分组：身份冲突；检测到多个身份候选，暂不采用任何分组。"
    if identity.status == ProjectionStatus.UNAVAILABLE:
        return "当前分组：身份服务不可用；暂时无法读取分组信息。"
    if identity.status == ProjectionStatus.NOT_REQUESTED:
        return "当前分组：未请求；本次信息未请求身份与分组投影。"
    if governance.status == ProjectionStatus.RESOLVED:
        if (
            governance.group_name is not None
            and governance.soft_prompt_description is not None
        ):
            return (
                f"当前分组：{governance.group_name}；"
                f"{governance.soft_prompt_description}"
            )
        return "当前分组：分组投影异常；已解析的分组缺少可显示说明。"
    if governance.status == ProjectionStatus.CONFLICT:
        return "当前分组：分组冲突；权限分组存在冲突，暂不采用任何分组。"
    if governance.status == ProjectionStatus.UNAVAILABLE:
        return "当前分组：分组服务不可用；暂时无法读取分组信息。"
    if governance.status == ProjectionStatus.UNRESOLVED:
        return "当前分组：分组未解析；尚未取得有效分组信息。"
    return "当前分组：分组未请求；身份尚未绑定权限分组。"


def _safe_boundary_prompt(
    checkpoint: AgentSafeBoundaryCheckpoint,
) -> dict[str, object]:
    if checkpoint.reason == "direct_user_interaction":
        meaning = (
            "后台任务曾为需要回复的直接交流暂时让位，现在请沿用已有工作上下文接续。"
            "让位前的候选尚未提交；请自行复查后继续，不要把任务拆成新的问答。"
        )
    elif checkpoint.reason == "later_same_path_input":
        meaning = (
            "同一路径的新输入到达时，上一段尚未提交的候选已暂停。"
            "请结合新输入自行复查后继续。"
        )
    elif checkpoint.reason == "formal_task_dependency":
        meaning = (
            "本轮已保存工具结果，并为已受权的正式子任务暂时让出执行位。"
            "现在沿用已有上下文接续；子模型步骤结束不代表宿主业务已提交。"
            "请查询已有正式 run_id 的真实状态，不要重复启动任务或假定写入成功。"
        )
    else:
        meaning = "运行环境切换后任务继续；请复查尚未提交的候选后继续。"
    return {
        "meaning": meaning,
        "uncommitted_candidate": checkpoint.candidate_text,
        "uncommitted_tools": list(checkpoint.proposed_tool_names),
        "uncommitted_action": checkpoint.requested_action,
    }


def _speaker_identity_block(information: ModelVisibleInformation) -> str:
    identity = information.identity
    profile = identity.person_profile
    profile_data: dict[str, object] = {
        "person_id": identity.canonical_subject_id,
        "当前渠道身份": information.actor.model_dump(mode="json"),
    }
    if profile is not None:
        profile_data.update(
            {
                "客观身份": profile.objective_identity_attributes,
                "已登记渠道身份": {key: {"account_ids": [account.account_id for account in group.account_ids], "nicknames": group.nicknames, "attributes": group.attributes}
                    for key, group in profile.channel_identities.items()},
                "客观关系": list(profile.objective_relationships),
                "主观关系": list(profile.subjective_relationships),
                "认知摘要": list(profile.knowledge_and_experiences),
                "长期认识摘要": profile.long_term_summary,
                "近期备注": profile.temporary_notes,
            }
        )
    lines = [
        "对话者身份：",
        json.dumps(
            {"speaker_profile_data": profile_data},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
    ]
    if profile is None:
        if identity.status == ProjectionStatus.UNRESOLVED:
            lines.append("真实身份：当前渠道账号尚未精确绑定人物资料。")
        elif identity.status == ProjectionStatus.CONFLICT:
            lines.append("真实身份：精确账号绑定冲突，暂不采用任何人物资料。")
        else:
            lines.append("真实身份：人物资料暂不可用；不能据此判断人物不存在。")
    lines.append(_group_prompt_line(information))
    return "\n".join(lines)


def render_task_context(
    *,
    root_event: InboundEvent,
    trigger_event: InboundEvent,
    run_id: RunId,
    invocation_id: InvocationId,
    work_mode_id: int,
    current_information: ModelVisibleInformation | None = None,
    auxiliary_attention: bool = False,
    safe_boundary_checkpoint: AgentSafeBoundaryCheckpoint | None = None,
) -> str:
    if current_information is not None:
        payload = current_information.model_dump(mode="json", exclude={"content"})
        identity_payload = payload.get("identity")
        if isinstance(identity_payload, dict):
            identity_payload.pop("permission_group_id", None)
            identity_payload.pop("person_profile", None)
        governance_payload = payload.get("governance")
        if isinstance(governance_payload, dict):
            for field in (
                "administrative_identity",
                "dynamic_groups",
                "allowed_scopes",
                "denied_scopes",
                "group_name",
                "soft_prompt_description",
            ):
                governance_payload.pop(field, None)
        payload["runtime_attention"] = {
            "role": "auxiliary" if auxiliary_attention else "primary",
            "business_priority": "equal",
            "core_governance_tools_available": not auxiliary_attention,
        }
        if safe_boundary_checkpoint is not None:
            payload["safe_boundary_checkpoint"] = _safe_boundary_prompt(
                safe_boundary_checkpoint
            )
        return "\n".join(
            (
                _speaker_identity_block(current_information),
                json.dumps(
                    payload,
                    ensure_ascii=False,
                    sort_keys=True,
                    separators=(",", ":"),
                ),
            )
        )
    execution = trigger_event.execution or root_event.execution
    facts = {
        "schema_name": "beichen.legacy_model_visible_information",
        "schema_version": "1.0",
        "event_type": trigger_event.event_type.value,
        "source": {
            "adapter": trigger_event.source.adapter,
            "instance_id": trigger_event.source.instance_id,
            "module_id": trigger_event.source.module_id,
        },
        "actor": {
            "kind": trigger_event.actor.kind.value,
            "external_id": trigger_event.actor.external_id,
            "display_name": trigger_event.actor.display_name,
            "authorization": trigger_event.source.metadata.get(
                "authorization"
            ),
        },
        "session": {
            "session_id": trigger_event.session.session_id,
            "scope": trigger_event.session.scope.value,
            "external_id": trigger_event.session.external_id,
            "thread_id": trigger_event.session.thread_id,
        },
        "control_mode": (
            execution.control_mode.value if execution is not None else None
        ),
        "work_mode_id": work_mode_id,
        "runtime_attention": {
            "role": "auxiliary" if auxiliary_attention else "primary",
            "business_priority": "equal",
            "core_governance_tools_available": not auxiliary_attention,
        },
        "safe_boundary_checkpoint": (
            _safe_boundary_prompt(safe_boundary_checkpoint)
            if safe_boundary_checkpoint is not None
            else None
        ),
        "limitations": [
            "legacy_event_without_final_standard_information",
            "source_evidence_excluded",
            "provider_selection_excluded",
        ],
    }
    del run_id, invocation_id
    return json.dumps(
        facts,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )
