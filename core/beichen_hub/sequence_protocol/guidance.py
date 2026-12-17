"""Release-owned standard guide definitions, independent of workspace services."""
from __future__ import annotations

from types import ModuleType

from ..contracts import AbilityProtocol, ProtocolDisclosure, ProtocolNode, ProtocolNodeType
from .guidance_materials import beichen, sequence, workbench, yichen
from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GUIDE_ID


SEQUENCE_AUTHORING_GUIDE_ID = "beichen.sequence.authoring_guide"
BEICHEN_OPERATING_GUIDE_ID = "beichen.hub.operating_guide"
YICHEN_OPERATING_GUIDE_ID = "yichen.framework.operating_guide"
# Kept as a reference identity, not a fourth registered protocol.
XINGSHI_OPERATING_GUIDE_ID = "beichen.xingshi.operating_guide"
STANDARD_GUIDE_IDS = (
    SEQUENCE_AUTHORING_GUIDE_ID,
    BEICHEN_OPERATING_GUIDE_ID,
    YICHEN_OPERATING_GUIDE_ID,
    WORKBENCH_CONTROL_GUIDE_ID,
)
GUIDANCE_FORMAT_VERSION = 1
GUIDANCE_VERSION = "2.0.1"
SEQUENCE_GUIDANCE_VERSION = "2.1.0"
WORKBENCH_GUIDANCE_VERSION = "2.2.9"
WORKBENCH_USE_PURPOSE = "use"

Purpose = tuple[str, str, tuple[str, ...]]


def _guide(
    identifier: str,
    name: str,
    description: str,
    materials: ModuleType,
    purposes: tuple[Purpose, ...],
    tags: list[str],
) -> AbilityProtocol:
    nodes = []
    for node_id, sections, title, instruction in materials.MATERIALS:
        if node_id == "index" and len(purposes) > 1:
            routes = "\n".join(
                f"| \x60{purpose}\x60 | {label} |"
                for purpose, label, _ in purposes
                if purpose != "index"
            )
            instruction += (
                "\n\n### 只读目的定位\n\n"
                f"本入口的 \x60guide_id\x60 为 \x60{identifier}\x60。已知目标可直接选择 \x60purpose\x60；"
                "未知目标或未识别的目的返回本短目录。阅读不授予执行或完整协议披露资格。"
                "章节显示号用于对照正文，实际选择器如下：\n\n"
                "| purpose | 完整阅读目的 |\n| --- | --- |\n" + routes
            )
        nodes.append(
            ProtocolNode(
                node_id=node_id,
                node_type=ProtocolNodeType.OUTPUT,
                title=title,
                description="、".join(sections),
                instruction=instruction,
                metadata={
                    "guidance_sections": list(sections),
                    "guidance_source_review": materials.SOURCE_REVIEW_FILE,
                },
            )
        )
    known = {node.node_id for node in nodes}
    purpose_ids = [purpose for purpose, _, _ in purposes]
    if len(purpose_ids) != len(set(purpose_ids)) or "index" not in purpose_ids:
        raise ValueError("Standard guidance requires a unique index purpose")
    for _, _, node_ids in purposes:
        if not node_ids or len(node_ids) != len(set(node_ids)) or not set(node_ids) <= known:
            raise ValueError("Standard guidance purposes require exact, unique material nodes")
    return AbilityProtocol(
        protocol_id=identifier,
        protocol_name=name,
        version={SEQUENCE_AUTHORING_GUIDE_ID: SEQUENCE_GUIDANCE_VERSION,
                 WORKBENCH_CONTROL_GUIDE_ID: WORKBENCH_GUIDANCE_VERSION}.get(identifier, GUIDANCE_VERSION),
        description=description,
        disclosure=ProtocolDisclosure.CORE,
        entry_node="index",
        nodes=nodes,
        # These are reading relationships, deliberately not execution bindings.
        bindings=[],
        allowed_node_types=(ProtocolNodeType.OUTPUT,),
        when_to_use="理解、使用、构建或排查所属功能时，按明确目的读取必要材料。",
        when_not_to_use="不能代替目标工具精读、授权、安装、登记或运行。",
        output_contract="Read-only guide material; not an execution or full-definition disclosure receipt.",
        metadata={
            "standard_guidance": {
                "format_version": GUIDANCE_FORMAT_VERSION,
                "purposes": [
                    {"purpose": purpose, "title": title, "node_ids": list(node_ids)}
                    for purpose, title, node_ids in purposes
                ],
            },
        },
        tags=tags,
    )


class StandardGuidanceProvider:
    provider_id = "release_standard_guidance"

    def load(self) -> tuple[AbilityProtocol, ...]:
        return (
            _guide(
                SEQUENCE_AUTHORING_GUIDE_ID,
                "序轨协议构建指南",
                "按目的读取北辰标准能力的选型、节点、材料、构建、调用和生命周期。",
                sequence,
                (
                    ("index", "入口短目录", ("index",)),
                    ("choose_extension", "定位、扩展选型与生命周期", ("orientation",)),
                    ("reuse_tool", "复用工具的完整闭环", ("orientation", "tool", "registration", "use")),
                    ("script", "脚本节点、组合结构与验收", ("orientation", "script", "composition", "registration", "use")),
                    ("mcp", "MCP 接入、组合结构与验收", ("orientation", "mcp", "composition", "registration", "use")),
                    ("skill", "Skill 材料、组合结构与续办", ("orientation", "skill", "composition", "registration", "use")),
                    ("compose", "组合、数据绑定与有界循环", ("orientation", "composition", "registration", "use")),
                    ("canvas", "节点与连线画布标准", ("orientation", "canvas")),
                    ("create_import", "创建、导入、补齐与材料检查", ("orientation", "candidate", "registration")),
                    ("validate_register", "分层验证、登记与结果检查", ("orientation", "registration", "use")),
                    ("run_repair", "调用、续办、结果核验与纠错", ("orientation", "use")),
                    ("evolve_export", "更新、停用、导出与接收端复核", ("orientation", "evolution")),
                    ("templates", "模板快捷索引", ("templates",)),
                    ("conversation_plugin", "组件与插件联合指南的旧导航", ("orientation", "conversation_plugin")),
                ),
                ["序轨", "构建", "指南"],
            ),
            _guide(
                BEICHEN_OPERATING_GUIDE_ID,
                "北辰中枢运行指南",
                "按目的理解北辰架构、人格、渠道、调度、诊断及星识记忆与认知。",
                beichen,
                (
                    ("index", "入口短目录", ("index",)),
                    ("framework", "北辰定位与扩展选择", ("position",)),
                    ("modules", "全模块介绍与快捷方案", ("position", "modules")),
                    ("conversation", "对话、上下文与能力发现", ("position", "conversation", "discovery")),
                    ("identity_persona", "身份、关系、人格与治理", ("position", "identity")),
                    ("models", "模型、多模态与视觉边界", ("position", "models")),
                    ("channels", "渠道配置、主动发送与来客北辰", ("position", "channels")),
                    ("channel_authoring", "新外部渠道的完整接入闭环", ("position", "channel_authoring", "diagnostics")),
                    ("memes", "北辰表情库使用、查询与整理", ("position", "memes")),
                    ("scheduling", "自动化与未来自由计划", ("position", "scheduling")),
                    ("workbench", "委托独立工作台", ("position", "workbench")),
                    ("diagnostics", "设置、故障、恢复与迁移", ("position", "diagnostics")),
                    ("xingshi", "首次进入星识：必读与总览", ("xingshi_boundary", "xingshi_overview")),
                    ("xingshi_notes", "主动笔记与线程账本", ("xingshi_overview", "xingshi_notes")),
                    ("xingshi_query", "来源、记忆查询与认识", ("xingshi_overview", "xingshi_query")),
                    ("xingshi_relations", "人物、组织、关系及内容修订", ("xingshi_overview", "xingshi_relations", "xingshi_revision")),
                    ("xingshi_formal", "正式写链与整理运行", ("xingshi_overview", "xingshi_chains")),
                    ("xingshi_revision", "日常直接业务修订", ("xingshi_overview", "xingshi_revision")),
                    ("xingshi_change", "逻辑、表结构与认知体系变更", ("xingshi_boundary", "xingshi_overview", "xingshi_change", "xingshi_recovery")),
                    ("xingshi_recovery", "星识备份、恢复、导出与诊断", ("xingshi_overview", "xingshi_recovery")),
                ),
                ["北辰", "星识", "运行", "指南"],
            ),
            _guide(
                YICHEN_OPERATING_GUIDE_ID,
                "易辰框架运行指南",
                "按目的使用个人工作区、模块、组件与插件、独立工作台和像素内容。",
                yichen,
                (
                    ("index", "入口短目录", ("index",)),
                    ("framework", "个人工作区、对象与持久工作", ("core",)),
                    ("modes_interconnect", "模式、身份、互联与数据迁移", ("core", "modes")),
                    ("startup_install", "启动升级、模组与内容安装", ("core", "installation")),
                    ("native_control", "原生能力调用与问题定位", ("core", "native_control")),
                    ("modules_resources", "模块、资源管理与本机文件", ("core", "modules", "installation")),
                    ("component", "标准组件的完整构建与发布", ("core", "component_boundary", "component_package", "component_tools", "component_lifecycle", "component_ui", "component_publication")),
                    ("component_plugin", "组件与插件联合指南：选型、插槽、构建与安装", ("component_boundary", "component_package", "component_publication")),
                    ("component_tools", "组件工具、数据、命令与失败", ("component_boundary", "component_package", "component_tools", "component_lifecycle")),
                    ("component_workbench", "组件工作台最小闭环", ("component_boundary", "component_workbench", "component_lifecycle")),
                    ("component_lifecycle", "组件实例、视图、权限与投影", ("core", "component_boundary", "component_lifecycle", "component_tools")),
                    ("component_publish", "组件安装、升级、导出与验收", ("component_boundary", "component_package", "component_ui", "component_publication")),
                    ("workbench_task", "工作台 Task 的完整输入与交付", ("workbench_overview", "workbench_task", "workbench_assets", "workbench_delivery", "workbench_integration")),
                    ("workbench_assets", "工作台文件、产物及交付", ("workbench_overview", "workbench_assets", "workbench_delivery")),
                    ("workbench_architecture", "工作台独立性、主子任务与预算", ("workbench_overview", "workbench_internal", "workbench_integration")),
                    ("workbench_diagnostics", "工作台管理、OCR、错误与重启", ("workbench_overview", "workbench_delivery", "workbench_management", "workbench_integration")),
                    ("pixel_room", "像素房间使用、权限与问题定位", ("core", "pixel_room")),
                    ("pixel_character", "人物制作与共通格式", ("pixel_common", "pixel_character", "pixel_room")),
                    ("pixel_furniture", "家具制作与共通格式", ("pixel_common", "pixel_furniture", "pixel_room")),
                    ("desktop_pet", "桌宠清单、图集、导入与修订", ("desktop_pet",)),
                ),
                ["易辰", "组件", "工作台", "像素房间", "运行", "指南"],
            ),
            _guide(WORKBENCH_CONTROL_GUIDE_ID, "对话工作台使用指南", "区分无头 Task、持续会话与计划；按委托处理卡片并核对回执。",
                workbench, (("index", "入口短目录", ("index",)),
                            (WORKBENCH_USE_PURPOSE, "完整使用说明", (WORKBENCH_USE_PURPOSE,))),
                ["易辰", "工作台", "计划", "指南"]),
        )

