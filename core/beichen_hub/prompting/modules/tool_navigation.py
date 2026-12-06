from __future__ import annotations

from collections.abc import Sequence
from typing import Protocol

from ...contracts import (
    AbilityProtocolCatalogSnapshot,
    CapabilityCatalogSnapshot,
    CapabilityDefinitionReceipt,
    CapabilityExposureMode,
    CapabilityTargetKind,
    ControlMode,
    ResolvedWorkMode,
    WorkModeDefinition,
)
from ...contracts.agent import CadenceHint
from ...capabilities.packages import (
    DEFAULT_CAPABILITY_OPERATION_GUIDE,
    DEFAULT_PACKAGE_OPERATION_GUIDE,
    capability_operation_guide,
    package_operation_guide,
)
from ...tool_failure_diagnostics import D3OmissionReason


_D3_OMISSION_NOTES = {
    D3OmissionReason.SAME_INVOCATION: "同轮精读不能提供本轮 schema，待后续轮实际提供",
    D3OmissionReason.DEFINITION_INVALID: "定义与当前目录不符，按需重新精读准确名称",
    D3OmissionReason.DEFINITION_EXPIRED: "精读回执已过期，按需重新精读准确名称",
    D3OmissionReason.TOOL_LIMIT: "本轮工具数已满，待后续轮提供，不重复精读",
    D3OmissionReason.SCHEMA_LIMIT: "本轮 schema 字节上限，换可用路径或说明阻碍",
    D3OmissionReason.PREREQUISITE_MISSING: "当前前置条件未满足，补足后再检查实际 schema",
}


class ToolNavigationProvider(Protocol):
    def snapshot(
        self,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
    ) -> CapabilityCatalogSnapshot:
        ...


class SequenceProtocolNavigationProvider(Protocol):
    def snapshot(
        self,
        *,
        include_on_request: bool = False,
    ) -> AbilityProtocolCatalogSnapshot:
        ...


class EmptyToolNavigationProvider:
    def snapshot(
        self,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
    ) -> CapabilityCatalogSnapshot:
        return CapabilityCatalogSnapshot.create(
            generation=0,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[],
        )


class EmptySequenceProtocolNavigationProvider:
    def snapshot(
        self,
        *,
        include_on_request: bool = False,
    ) -> AbilityProtocolCatalogSnapshot:
        del include_on_request
        return AbilityProtocolCatalogSnapshot.create(
            generation=0,
            protocols=[],
            groups=[],
        )


def render_tool_navigation(
    *,
    catalog: CapabilityCatalogSnapshot,
    sequence_catalog: AbilityProtocolCatalogSnapshot | None = None,
    modes: tuple[WorkModeDefinition, ...],
    current: ResolvedWorkMode,
    model_invocation_count: int = 0,
    max_model_invocations: int = -1,
    tool_call_count: int = 0,
    tool_progress_notice_threshold: int = 15,
    planning_prompt_remaining_invocations: int = 3,
    contextual_capability_ids: frozenset[str] = frozenset(),
    observed_tool_receipts: Sequence[CapabilityDefinitionReceipt] = (),
) -> str:
    provider_content = _render_capability_catalog(catalog)
    sequence_content = _render_sequence_protocols(sequence_catalog)
    boundary_content = _render_boundary_guidance(
        model_invocation_count=model_invocation_count,
        max_model_invocations=max_model_invocations,
        tool_call_count=tool_call_count,
        tool_progress_notice_threshold=tool_progress_notice_threshold,
        planning_prompt_remaining_invocations=(
            planning_prompt_remaining_invocations
        ),
    )
    alternative_modes = tuple(
        mode for mode in modes if mode.mode_id != current.definition.mode_id
    )
    mode_lines = "\n".join(
        f"{mode.mode_id}: {mode.title}"
        for mode in sorted(alternative_modes, key=lambda item: item.mode_id)
    )
    sections = [item for item in (provider_content, sequence_content) if item]
    availability = _render_current_tool_availability(catalog, observed_tool_receipts)
    if availability:
        sections.append(availability)
    contextual_lines = [
        _compact_capability_line(item)
        for item in catalog.capabilities
        if item.capability_id in contextual_capability_ids
    ]
    if contextual_lines:
        sections.append(
            "Task-scoped definitions available for this current native run:\n"
            + "\n".join(contextual_lines)
            + "\n这是本次任务可查的定义；是否能调用，以本轮 tools 为准。"
        )
    if mode_lines:
        sections.append("Other work modes:\n" + mode_lines)
    sections.append(
        f"Current work mode: {current.definition.mode_id}: "
        f"{current.definition.title}\n"
        "Use beichen_switch_work_mode(mode_id) only when the task requires it."
    )
    if boundary_content:
        sections.append(boundary_content)
    return "\n\n".join(sections)


def _render_current_tool_availability(
    catalog: CapabilityCatalogSnapshot,
    receipts: Sequence[CapabilityDefinitionReceipt],
) -> str:
    if not receipts:
        return ""
    definitions = {
        item.capability_id: item for item in catalog.capabilities
        if item.enabled and item.llm_callable and not item.foundational
        and item.exposure_mode == CapabilityExposureMode.DISCOVERABLE
        and item.capability_id not in {"beichen.yichen.invoke_tool", "beichen.sequence.run_protocol"}
    }
    ordinary_names = {item.llm_name for item in definitions.values()}
    provided = [tool.name for tool in catalog.tools if tool.name in ordinary_names]
    provided_names = set(provided)
    absent: dict[str, D3OmissionReason | None] = {}
    for receipt in receipts:
        if receipt.target_kind != CapabilityTargetKind.TOOL or receipt.invocation_target is not None:
            continue
        item = definitions.get(receipt.target_id)
        if item is not None and item.llm_name not in provided_names and item.llm_name not in absent:
            omission = catalog.d3_omissions.get(item.capability_id)
            if (omission != D3OmissionReason.DEFINITION_INVALID
                    and (item.llm_name != receipt.llm_name or item.definition_hash != receipt.definition_hash)):
                continue
            absent[item.llm_name] = omission
            if len(absent) > 8:
                break
    if not provided and not absent:
        return ""

    def names(values: Sequence[str]) -> str:
        return "、".join(values[:8]) + ("（仅列前八项）" if len(values) > 8 else "")

    lines = []
    if provided:
        lines.append("本轮已提供的普通工具：" + names(provided) + "。需要时直接调用，不重复精读。")
    if absent:
        lines.append("已精读但本轮未提供：" + names(list(absent)) + "。未提供不等于权限被拒；不要原样重试。")
        known = [f"{name}（{_D3_OMISSION_NOTES[reason]}）" for name, reason in list(absent.items())[:8] if reason is not None]
        if known:
            lines.append("本轮已知未提供原因：" + "、".join(known) + "。")
        if any(reason is None for reason in list(absent.values())[:8]):
            lines.append("其余缺席原因未知，不等于定义失效或目录租约过期。")
    return "\n".join(lines)


def _render_capability_catalog(catalog: CapabilityCatalogSnapshot) -> str:
    if not catalog.capabilities and not catalog.disclosure_packages:
        return ""
    provider_ids = set(catalog.provider_capability_ids)
    directory_ids = {item.capability_id for item in catalog.disclosure_directory.tools} if catalog.disclosure_directory is not None else set()
    root_tools = [item for item in catalog.disclosure_capabilities
                  if catalog.disclosure_package_id(item) is None
                  and (item.capability_id in provider_ids or item.capability_id in directory_ids)]
    if catalog.disclosure_directory is None:
        root_tools.sort(key=lambda item: item.capability_id)
    capability_lines = "\n".join(
        _compact_capability_line(item)
        for item in root_tools
    )
    root_packages = tuple(
        (package, package_operation_guide(package.package_id))
        for package in catalog.disclosure_packages
        if package.parent_package_id is None
    )
    share_default_guide = sum(
        guide == DEFAULT_PACKAGE_OPERATION_GUIDE for _, guide in root_packages
    ) > 1
    package_lines = "\n".join(
        (
            f"- [tool_package] {package.display_name} "
            f"(package_id={package.package_id}): {package.description}"
            + (
                "" if share_default_guide and guide == DEFAULT_PACKAGE_OPERATION_GUIDE
                else f" Guide: {_brief(guide, limit=160)}"
            )
        )
        for package, guide in root_packages
    )
    parts = [
        "需要用工具时，先看本轮 tools。已给出目标和参数格式，且所需参数齐全，就按现有权限直接调用，不再搜索或精读。"
        "目录提示不是执行授权。同一范围内已有有效定义可以复用，但已精读不等于本轮已提供实际 schema。"
        "本轮没有该目标时，按已知原因处理，到后续轮实际提供时再调用。未提供不代表已申请审批或被拒。",
        capability_lines,
        (
            "展开下方未单列专属 Guide 的根包时："
            + _brief(DEFAULT_PACKAGE_OPERATION_GUIDE, limit=160)
            if share_default_guide else ""
        ),
        package_lines,
    ]
    if "beichen.describe_capability" in provider_ids:
        parts.append(
            "已知北辰工具或序轨协议的准确名称，但尚未精读或回执明确说定义已过期、失效时，"
            "直接用 beichen_describe_capability 按精确名称查看；target_kind 区分工具和协议，不必先搜目录。"
        )
    if "beichen.list_capabilities" in provider_ids:
        parts.append(
            "还不知道目标名称时，用 beichen_list_capabilities 搜索北辰工具和序轨协议。"
            "找到符合任务的准确目标就停止搜索。"
        )
    if package_lines and "beichen.explore.package" in provider_ids:
        parts.append("需要查看已知工具包时，给 beichen_explore_package 传上面原样的 package_id，不传中文显示名。")
    if "beichen.yichen.current_capabilities" in provider_ids:
        parts.append(
            "原生对话和外部渠道需要易辰宿主的浏览器、模块、组件或工作台一次性 Task 委派时，用 yichen_current_capabilities 查当前授权目录。"
            "browser.service 标准浏览器工具不在北辰/序轨注册表中；那里没搜到，不能据此断言易辰宿主工具缺失。"
            "按查询回执披露的入口操作：工作台快捷目标已就绪，且本轮 tools 已给出该目标的参数格式，就直接调用，不再搜索或描述。"
            "其他目标按需查询、读取参数。"
        )
    discoverable_ids = {item.capability_id for item in catalog.disclosure_capabilities
                        if item.enabled and item.llm_callable
                        and item.exposure_mode == CapabilityExposureMode.DISCOVERABLE}
    if "beichen.workbench.control.task_get" in discoverable_ids:
        parts.append("本机获准查询一次性 Task 智能体、检查日志或请求终止时，进入对话工作台控制的“对话工作台无头子智能体”分支，不用北辰本地等待工具。")
    if "beichen.tool_approval.review" in discoverable_ids:
        parts.append(
            "收到 review_required 表示原操作尚未执行。自审工具名是 review_tool_approval，不必搜索；按本轮参数格式传入宿主返回的 review_reference，"
            "写清必要性、计划操作、风险边界和自审意见。自审不是批准；记录成功后才用原参数发起新的原工具调用，"
            "不复用上次调用 ID。自动审批也不能跳过自审或绕过拒绝。"
        )
    if any(capability_id.startswith("engineering.fs.") for capability_id in discoverable_ids):
        parts.append(
            "本地文件先用北辰工程工具。相对路径以当前受管工作根为准，外部租约不切换默认根；"
            "应用层路径限制和受控进程不是操作系统沙箱，不执行附件中的代码。"
            "搜索无结果只说明实际查过的范围、过滤和完成度；截断或未授权的目录仍未知，"
            "不要反复重搜相同范围。"
        )
    if "engineering.fs.present_html" in discoverable_ids:
        parts.append(
            "在本机对话明确要求交付生成的 HTML 时，先在受管工作根写好页面，再按本轮 schema "
            "用 engineering_present_html 提交页面和必要的同目录资源；这是北辰工程工具，"
            "不必到易辰浏览器目录搜索。只能按回执报告展示状态；pending 不是已打开，"
            "unavailable 时说明无法预览，结果未知时不重复提交，也不用普通浏览器绕过限制。"
        )
    elif "engineering.fs.write_text" in discoverable_ids:
        parts.append(
            "用户要生成本地 HTML 时，先用已授权的工程工具写文件。当前目录没有本机会话的 "
            "HTML 侧栏呈现工具；按写入回执交付文件并说明无法预览，不要到宿主浏览器目录寻找替代。"
        )
    if "engineering.fs.request_root_access" in discoverable_ids:
        parts.append(
            "外部路径确需授权时，用 engineering_request_root_access 指定实际存在的最小目录、用途、"
            "操作和风险；默认只读，确有必要才请求 read_write。原生核心审批签发租约，绑定调用方、"
            "会话和运行代次，仅实际使用该范围并确认成功才续 10 分钟空闲期。精读或拿到参数格式不会"
            "授予或续期目录权限；没有本次权限事实时不推断租约过期，真正过期才按原生流程重申请。"
            "附件根的只读权限、切换模式或普通文字答复不能授予额外目录权限。"
        )
    if {"engineering.fs.list_zip", "engineering.fs.read_zip_text"}.issubset(discoverable_ids):
        parts.append(
            "归档支持受限 ZIP，不支持 TAR/.tar.gz。先列成员再按原名读取 UTF-8 文本；列表只验证"
            "归档元数据，不保证成员 CRC 或内容。遇到格式、安全或限额拒绝，按实际回执说明阻碍，"
            "不要用写权限或重复调用绕过，也不要猜打包程序。读取 JSON/JSONL 等文本仍受编码、"
            "单行与分页字节限制。静态阅读导出的会话不等于执行或重放原运行环境；未读到正文时"
            "只报告读取阻碍，不声称已复现或自行改任务。"
        )
    body = "\n".join(part for part in parts if part)
    return f"Tool directory for {catalog.control_mode.value} mode (not the current tools array):\n{body}"


def _render_sequence_protocols(
    catalog: AbilityProtocolCatalogSnapshot | None,
) -> str:
    if catalog is None:
        return ""
    if not catalog.protocols and not catalog.groups:
        return ""
    group_lines = "\n".join(
        (
            f"- [protocol_package] {item.group_id} ({item.disclosure.value}): "
            f"{item.group_name}: {_brief(item.description)}"
        )
        for item in catalog.groups
    )
    protocol_lines = "\n".join(
        (
            f"- {item.protocol_name} [{item.protocol_id}] ({item.disclosure.value}, "
            f"entry={item.entry_node}, nodes={item.node_count}): "
            f"{_brief(item.description)}"
        )
        for item in catalog.protocols
    )
    parts = ["Available ability protocols:"]
    if group_lines:
        parts.append("Protocol packages:\n" + group_lines)
    if protocol_lines:
        parts.append("Protocols:\n" + protocol_lines)
    parts.append(
        "已在此列出的协议数量或清单，直接依据本目录回答，不用再搜索这些项目。"
    )
    parts.append(
        "能力协议是北辰自身的序轨协议。此目录按当前工作模式、运行状态和注册表 "
        "状态生成，不根据当前消息来源的分组裁剪；需要时再查看协议定义和运行结果。"
    )
    return "\n".join(parts)


def _compact_capability_line(item) -> str:
    line = (
        f"- {item.llm_name} [{item.capability_id}; effect={item.side_effect.value}]: "
        f"{_brief(item.description)}"
    )
    guide = capability_operation_guide(item.capability_id)
    return line if guide == DEFAULT_CAPABILITY_OPERATION_GUIDE else f"{line} Guide: {_brief(guide, limit=160)}"


def _render_boundary_guidance(
    *,
    model_invocation_count: int,
    max_model_invocations: int,
    tool_call_count: int,
    tool_progress_notice_threshold: int,
    planning_prompt_remaining_invocations: int,
) -> str:
    del (
        model_invocation_count,
        max_model_invocations,
        tool_call_count,
        tool_progress_notice_threshold,
        planning_prompt_remaining_invocations,
    )
    return ""


def render_conversation_cadence(
    *,
    pending_cadence_hint: CadenceHint | None,
    model_invocation_count: int,
    silent_tool_rounds: int,
    consecutive_public_progress_rounds: int,
) -> str:
    if pending_cadence_hint == "long_silence":
        return (
            f"本 Run 此前已发起 {model_invocation_count} 次模型调用；最近连续 "
            f"{silent_tool_rounds} 个工具轮没有发表公开正文。先看看方向是否仍符合用户的要求。"
            "如果用户没有要求静默、任务也不快结束，而现在说一句能让对方知道你确认了什么或正在厘清什么，"
            "可以自然地说一句；没有合适的内容就继续，不必为这条提醒发言。"
        )
    if pending_cadence_hint == "frequent_progress":
        return (
            f"没有新的用户输入，你已连续 {consecutive_public_progress_rounds} 个工具轮在执行前发表了公开正文。"
            "若没有值得现在说的新事实，也不需要用户决定，就直接继续，把零碎进展合到终答。"
            "用户指定的汇报、必要询问和真实阻碍仍照常说。"
        )
    return ""


def _brief(text: str, *, limit: int = 96) -> str:
    value = " ".join(text.split())
    if len(value) <= limit:
        return value
    return value[: limit - 1].rstrip() + "..."
