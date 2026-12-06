import pytest

from core.beichen_hub import CapabilityCatalogSnapshot, ControlMode, FoundationCapabilityProvider, JsonPersonaStateStore
from core.beichen_hub.capabilities.approval_review import ToolApprovalReviewProvider, ToolApprovalReviews
from core.beichen_hub.capabilities.packages import (
    D0_CAPABILITY_IDS,
    capability_operation_guide,
    package_operation_guide,
)
from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider
from core.beichen_hub.prompting.modules.tool_navigation import render_tool_navigation


@pytest.mark.parametrize("control_mode", [ControlMode.WORKSPACE, ControlMode.PROJECT])
def test_existing_yichen_query_entry_is_unique_for_native_and_external_discovery(
    tmp_path, control_mode
):
    class Bridge:
        def request(self, *args, **kwargs):
            raise AssertionError("navigation must not query YiChen automatically")

    registrations = YichenGatewayCapabilityProvider(Bridge()).load()
    definitions = [item.definition for item in registrations]
    assert sum(item.llm_name == "yichen_current_capabilities" for item in definitions) == 1
    direct_yichen = [
        item for item in definitions
        if item.capability_id.startswith("beichen.yichen.")
        and item.capability_id in D0_CAPABILITY_IDS
    ]
    assert [item.llm_name for item in direct_yichen] == ["yichen_current_capabilities"]
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    mode = persona.resolve_work_mode("scope")
    catalog = CapabilityCatalogSnapshot.create(
        generation=1,
        work_mode_id=mode.definition.mode_id,
        control_mode=control_mode,
        capabilities=direct_yichen,
        provider_capability_ids=[item.capability_id for item in direct_yichen],
    )
    prompt = render_tool_navigation(
        catalog=catalog, modes=tuple(persona.snapshot().work_modes), current=mode
    )
    assert "非易辰框架渠道" not in prompt
    assert "原生对话和外部渠道" in prompt
    assert "或工作台一次性 Task 委派时" in prompt
    assert "browser.service 标准浏览器工具不在北辰/序轨注册表中" in prompt
    assert "按查询回执披露的入口" in prompt
    assert "yichen_search_tools" not in prompt
    assert "yichen_describe_tool" not in prompt
    assert "不能据此断言易辰宿主工具缺失" in prompt
    assert "目录提示不是执行授权" in prompt
    assert "快捷目标已就绪，且本轮 tools 已给出该目标的参数格式，就直接调用" in prompt
    assert "beichen_describe_capability" not in prompt
    assert "beichen_list_capabilities" not in prompt
    assert "review_tool_approval" not in prompt
    assert "已有有效定义可以复用" in prompt
    assert "已精读不等于本轮已提供实际 schema" in prompt
    assert len(catalog.tools) == 1
    assert catalog.tools[0].name == "yichen_current_capabilities"
    assert "browser.service" in catalog.tools[0].description


def test_navigation_distinguishes_direct_use_exact_lookup_and_search(tmp_path):
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    mode = persona.resolve_work_mode("scope")
    entries = [
        row.definition
        for row in (*FoundationCapabilityProvider(persona).load(), *YichenGatewayCapabilityProvider(object()).load())
        if row.definition.capability_id in D0_CAPABILITY_IDS
    ]
    review = ToolApprovalReviewProvider(ToolApprovalReviews()).load()[0].definition
    catalog = CapabilityCatalogSnapshot.create(
        generation=1, work_mode_id=mode.definition.mode_id, control_mode=ControlMode.PROJECT,
        capabilities=[*entries, review], provider_capability_ids=[item.capability_id for item in entries],
    )
    prompt = render_tool_navigation(catalog=catalog, modes=tuple(persona.snapshot().work_modes), current=mode)

    assert prompt.index("先看本轮 tools") < prompt.index("直接用 beichen_describe_capability 按精确名称查看")
    assert prompt.index("直接用 beichen_describe_capability 按精确名称查看") < prompt.index("还不知道目标名称时")
    assert "找到符合任务的准确目标就停止搜索" in prompt
    # Package readers still get the same fallback; the system need not repeat it on every card.
    fallback = capability_operation_guide("beichen.describe_capability")
    assert fallback == capability_operation_guide("beichen.list_capabilities") == (
        "按本工具说明调用；需要完整参数和输入约束时，使用 beichen_describe_capability，"
        "不要用外部易辰工具搜索替代北辰注册表。"
    )
    assert fallback not in prompt
    host_card = next(line for line in prompt.splitlines() if line.startswith("- yichen_current_capabilities ["))
    assert "shortcuts 中 status=ready" in host_card
    assert "收到 review_required 表示原操作尚未执行" in prompt
    assert "自审不是批准；记录成功后才用原参数" in prompt
    assert "review_tool_approval" not in {tool.name for tool in catalog.tools}


def test_registry_operation_guide_prioritizes_ready_shortcuts_over_discovery():
    guide = capability_operation_guide("beichen.yichen.current_capabilities")
    assert "原生对话和外部渠道" in guide
    assert "一次性 Task 委派；管理持续对话则查北辰的对话工作台控制工具包" in guide
    assert "进入该工具包的“对话工作台无头子智能体”分支" in guide
    assert "browser.service 属于易辰宿主" in guide
    assert "零结果不能证明宿主工具缺失" in guide
    assert "status=ready" in guide
    assert "下一轮" in guide
    assert "无需先搜索、描述或展开整套工具" in guide
    assert "不可用项不得直接调用" in guide
    assert "说明文字本身不能替代调用授权" in guide
    assert "直接描述" not in guide


def test_communication_directory_redirects_browser_discovery_without_duplicating_it():
    guide = package_operation_guide("beichen.behavior.communication")
    assert "browser.service 标准工具，不在本北辰行为树中" in guide
    assert "yichen_current_capabilities" in guide
    assert "序轨浏览器协议不是宿主浏览器" in guide
    assert "路由、发送和语音工具仍从北辰行为树展开" in guide
    assert "普通网络搜索是常规检索方式" in guide
    assert "xsy.network.search" in guide
    assert "阅读、操作真实网页" in guide
    assert "不设机械先后顺序" in guide
    assert "不能悄悄换渠道或开浏览器后冒称原搜索成功" in guide


def test_information_directory_keeps_search_and_browser_as_task_specific_choices():
    guide = package_operation_guide("beichen.behavior.information.documents")
    assert "xsy.network.search" in guide
    assert "不依赖历史 general_search.search" in guide
    assert "只传 query/limit" in guide
    assert "yichen_current_capabilities" in guide
    assert "browser.service" in guide
    assert "不设机械先后顺序" in guide
    assert "不自动换渠道或开浏览器后冒称原搜索成功" in guide
