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
from ...capabilities.packages import (
    capability_operation_guide,
    package_operation_guide,
)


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
            + "\nUse beichen_describe_capability to read a definition first. Its receipt may "
            "supply the tool schema only on a later model invocation; this list is not execution authority."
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
    absent: dict[str, None] = {}
    for receipt in receipts:
        if receipt.target_kind != CapabilityTargetKind.TOOL or receipt.invocation_target is not None:
            continue
        item = definitions.get(receipt.target_id)
        if (item is not None and item.llm_name not in provided_names
                and item.llm_name not in absent and item.llm_name == receipt.llm_name
                and item.definition_hash == receipt.definition_hash):
            absent[item.llm_name] = None
            if len(absent) > 8:
                break
    if not provided and not absent:
        return ""

    def names(values: Sequence[str]) -> str:
        return "、".join(values[:8]) + ("（仅列前八项）" if len(values) > 8 else "")

    lines = []
    if provided:
        lines.append("本轮已提供的普通工具：" + names(provided) + "。按本轮tools使用，不重复精读。")
    if absent:
        lines.append("已精读但本轮未提供：" + names(list(absent)) + "。缺席原因未知，不等于定义失效。")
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
    package_lines = "\n".join(
        (
            f"- [tool_package] {package.display_name} "
            f"(package_id={package.package_id}): {package.description} "
            f"Guide: {_brief(package_operation_guide(package.package_id), limit=160)}"
        )
        for package in catalog.disclosure_packages
        if package.parent_package_id is None
    )
    parts = [capability_lines, package_lines]
    if package_lines:
        parts.append(
            "工具包内工具不在此列出；需要时调用 "
            "beichen_explore_package，并原样传入上面标出的 canonical package_id，"
            "不要传中文显示名。该调用会同时返回子包、工具和每个工具的操作指南；"
            "需要完整参数时，再调用 beichen_describe_capability。"
        )
    parts.append(
        "注册表边界：beichen_list_capabilities 在同一 D1 只读投影中搜索北辰工具与"
        "序轨能力协议，并在结果中标明 target_kind；beichen_explore_package 只展开"
        "北辰工具行为树；beichen_describe_capability 以 target_kind 精确描述相应的"
        "北辰工具或序轨能力协议。原生对话和外部渠道需要使用易辰宿主的浏览器、模块、"
        "组件或 LLM 工作台时，均使用已有的 yichen_current_capabilities 查询当前授权目录；"
        "browser.service 标准浏览器工具不在北辰/序轨注册表中。按查询回执披露的入口"
        "搜索目标、读取真实参数再调用；就绪的工作台快捷目标仍按回执直接调用。"
        "北辰 D1 的零结果只表示本注册表未匹配，不能据此断言易辰宿主工具缺失。"
        "不要把两个注册表混用；目录提示不是执行授权，真实权限与风险确认保持不变。"
    )
    parts.append(
        "For local filesystem tasks, discover Beichen's engineering tools first instead of cycling "
        "through the Yichen resource catalog, and handle an outside-root denial with engineering_request_root_access. "
        "Approval workflow: review_required explicitly means no effect was started. "
        "Discover review_tool_approval, use its host-issued review_reference, and record necessity, "
        "planned operations, risks/boundaries and your self-review. Then retry the unchanged original "
        "target as a new normal tool call; do not reuse a provider call ID or invent an approval. "
        "Automatic core approval only decides after this request/review, never bypasses DENY. "
        "For an outside directory, discover engineering_request_root_access. Request a concrete "
        "existing directory (including descendants), default read-only, or explicitly read_write. "
        "A necessary larger parent may be requested with its plan and boundaries. Only native "
        "core approval issues a caller/conversation/generation-bound 10-minute idle lease; confirmed "
        "successful use of that scope renews it. Unrelated, failed, cancelled or unknown calls do not. "
        "Expiry, a new caller/session/generation or restart requires a new reviewed request. "
        "Media roots, work states, model role claims and ordinary confirmation answers grant no directory authority."
    )
    if capability_lines:
        parts.append(
            "根目录工具引用带有简短操作指南；工具包节点中也会随工具返回指南。"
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
        "已在此列出的协议数量或清单，直接依据本目录回答；只有需要发现未在目录中"
        "列出的协议时，才调用 beichen_list_capabilities。"
    )
    parts.append(
        "能力协议是北辰自身的序轨协议。此目录按当前工作模式、运行状态和注册表 "
        "状态生成，不根据当前消息来源的分组裁剪；需要时再查看协议定义和运行结果。"
    )
    return "\n".join(parts)


def _compact_capability_line(item) -> str:
    return (
        f"- {item.llm_name} [{item.capability_id}; effect={item.side_effect.value}]: "
        f"{_brief(item.description)} "
        f"Guide: {_brief(capability_operation_guide(item.capability_id), limit=160)}"
    )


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


def _brief(text: str, *, limit: int = 96) -> str:
    value = " ".join(text.split())
    if len(value) <= limit:
        return value
    return value[: limit - 1].rstrip() + "..."
