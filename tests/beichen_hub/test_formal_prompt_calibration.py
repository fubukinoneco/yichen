from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalTaskKind,
    _build_formal_long_task_prompt,
    _formal_long_task_rules,
    formal_task_boundary_requirements,
)
from core.beichen_hub.xingshi_graph.design_store import (
    _current_formal_task_goal,
    _current_formal_task_prompt,
)


TASK_PERIODS = {
    XingshiFormalTaskKind.DAILY_EVENT: "2026-09-02",
    XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE: "2026-09-02",
    XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION: "2026-09-02",
    XingshiFormalTaskKind.WEEKLY_JOURNAL: "2026-W35",
    XingshiFormalTaskKind.MONTHLY_JOURNAL: "2026-09",
    XingshiFormalTaskKind.YEARLY_JOURNAL: "2026",
}


def _prompt(kind, *, with_source=False):
    payload = SimpleNamespace(task_kind=kind, period_key=TASK_PERIODS[kind],
                              business_source_bundle=SimpleNamespace(schema_version=3))
    view = {
        "source_kind": "prepared_formal_memory",
        "selected_evidence_batches": [],
        "allowed_source_refs": [],
    }
    if with_source:
        view["allowed_source_refs"] = ["direct-frozen-source"]
        view["selected_evidence_batches"] = [{
            "tier": "p0", "ordinal": 1,
            "records": [{"memory_ref": "direct-frozen-source", "fragment_index": 1,
                         "fragment_count": 1, "text": "MEANINGFUL_SOURCE_CANARY",
                         "allowed_source_refs": ["direct-frozen-source"]}],
        }]
    return _build_formal_long_task_prompt(payload, view)


@pytest.mark.parametrize("kind", TASK_PERIODS)
def test_runtime_prompt_prioritizes_value_targeted_questions_and_context_honesty(kind):
    prompt = _prompt(kind)
    assert prompt.index("判断候选为何值得保留") < prompt.index("围绕已知来源位置、人物、主题或时间定向查证")
    assert "不为填表、追踪每个测试结局或找回所谓丢失的上文而遍搜全库" in prompt
    assert "未被选中不代表原始记忆没有价值" in prompt
    assert "证据足以取舍候选时即可收束" in prompt
    assert "无关紧要的结局可以保持未知" in prompt
    assert "查无结果也不要求无止境重试" in prompt
    assert "标准人格和允许的动态上下文仍然可用" in prompt
    assert "若带入了整理任务之外的最近对话，可以不参考" in prompt
    assert "本次整理以提供的记忆正文为准" in prompt
    assert "不要为衔接普通对话而回查旧记录" in prompt
    assert "材料片段不保证一直留在每轮输入中" in prompt
    assert "先前文字不在当前输入不等于记忆丢失" in prompt
    assert "不要据此认定故障或遗忘" in prompt
    assert "冻结来源仍可按实际位置重读" in prompt
    assert "本任务工具实际返回的记忆或业务记录，不凭普通上文猜写事实" in prompt
    assert "候选为何重要、实际来源位置、未决问题或已有结论" in prompt
    assert "这些不是必填项目，也不要求复制整段原文" in prompt
    assert "是否使用和怎样清理，由你自主决定" in prompt
    assert "finish 不要求先记账、复查或清账" in prompt
    assert "它是复查工具，不是强制流程" in prompt
    for old_instruction in (
        "测试若形成了明确结果或经验，也可以成为事件",
        "完全没有上下文", "必须至少成功调用一次", "必须清空账本",
        "每读一页后", "最多调用", "查询失败后禁止重试",
    ):
        assert old_instruction not in prompt


def test_nonempty_prompt_keeps_actual_source_and_selected_fact_read_contract():
    prompt = _prompt(XingshiFormalTaskKind.DAILY_EVENT, with_source=True)
    assert "MEANINGFUL_SOURCE_CANARY" in prompt
    assert "有来源时第 0 页已直接提供" in prompt
    assert "page_count=N 时有效页是 0 到 N-1" in prompt
    assert "source_alias 都能用于后续 read/stage" in prompt
    assert "需要其中省略的内容时，使用更细分页或来源精读取得原文" in prompt
    assert "不必为舍弃的低价值候选补齐所有细节" in prompt
    assert "三类日整理不为每张表凑结果" in prompt
    assert "xingshi_formal_finish 形成合法无变更结果" in prompt


def test_event_selection_is_personally_meaningful_without_banning_technical_experience():
    rules = _formal_long_task_rules(XingshiFormalTaskKind.DAILY_EVENT)
    assert "有意义的兴趣和生活片段、重要经历、情绪触动或认知变化" in rules
    assert "技术工作和测试也可能有价值" in rules
    assert "单纯的测试成败、工具编号或未明结局，不足以构成值得留存的事件" in rules
    assert "有持久意义的经验或真实决定才值得深入" in rules
    assert "不必为每个测试补出结局" in rules
    assert "不要把不同群、不同会话或不相干的相邻话题拼成一条事件" in rules
    assert "每条 source_refs 只保留直接支持该事件叙述的证据" in rules


def test_cognition_value_filter_preserves_existing_four_way_retrieval_and_revision_authority():
    rules = _formal_long_task_rules(XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE)
    assert "先判断是否存在有意义的理解或有现实用途的知识候选" in rules
    assert "只在确有值得保留的候选时" in rules
    assert "同义、近义、反义或反向词和标签四组独立检索线索" in rules
    assert "四组非空检索词" in rules
    assert "fast map、普通上文或旧任务中看到的 ID 不能代替本轮可信行和版本绑定" in rules
    assert "本次根本没有稳定认知候选，可以不填写 cognitions 行" in rules
    assert "只有任务材料明确提供 self_reflection_reference 时" in rules


def test_relationship_selection_keeps_real_identity_and_source_boundaries():
    rules = _formal_long_task_rules(XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION)
    assert "先选择有意义的变化，不为材料中每个名字建立名册" in rules
    assert "A --[R]--> B" in rules
    assert "已有的人物使用宿主提供的 subject_alias" in rules
    assert "new_local_person=true" in rules
    assert "工具会返回本任务可复用的别名" in rules
    assert "人物可以没有任何沟通渠道" in rules
    assert "不能为了建档编造账号" in rules
    assert "不按同名或亲属称谓自行合并身份" in rules
    assert "没有人物选择器的被提及者不猜造账号或成员关系" not in rules
    assert "来源、群组、会话、说话者和被提及人物的边界" in rules
    assert "服务器owner或administrator角色不等于本机原生主人" in rules
    assert "不能为完整性而猜造" in rules


@pytest.mark.parametrize("kind,scale,required_result", [
    (XingshiFormalTaskKind.WEEKLY_JOURNAL, "写北辰自己这一周的想法、体会、兴趣、情绪和变化", "即使没有任何具体记忆也必须填写一条周记"),
    (XingshiFormalTaskKind.MONTHLY_JOURNAL, "写北辰自己一个月里在意的事、想法和体会怎样变化", "本任务必须填写一条月记"),
    (XingshiFormalTaskKind.YEARLY_JOURNAL, "写北辰自己的体会、理解变化以及对今年的感受、希望或愿望", "本任务必须填写一条年记"),
])
def test_empty_source_journals_keep_their_own_scale_and_required_honest_result(kind, scale, required_result):
    prompt = _prompt(kind)
    assert scale in prompt and required_result in prompt
    assert '"fillable_tables":["journals"]' in prompt
    assert "没有更多来源内容" in prompt
    assert "不得制造来源" in prompt
    assert "他人经历仍按原来源归因，不改写成北辰亲历" in prompt
    assert "任务提示和下级日记不是正文模板" in prompt
    assert "以已有基线和当前认识填写" in prompt
    assert "不要从记录缺口推断未被记录的过往心境及其原因" in prompt
    assert "读取失败、尚未完整核对、缺少下级日记与已确认时间窗为空是不同情况" in prompt
    assert "不能把其它期间的经历移到本期" in prompt
    assert "完成清理、压缩与复查" not in prompt
    assert "source_refs 可省略或填 []" in prompt
    assert "不自动累加旧日记的历史引用" in prompt
    if kind == XingshiFormalTaskKind.WEEKLY_JOURNAL:
        assert "不读取日事件、认知或关系表来替代本周来源" in prompt
    elif kind == XingshiFormalTaskKind.MONTHLY_JOURNAL:
        assert "以已有周记为主要线索" in prompt
        assert "不是遍读全部原始记忆的理由" in prompt
        assert "仅在材料和判断确有需要时回顾上月计划或形成下月计划" in prompt
    else:
        assert "以去年已有月记为主要线索" in prompt
        assert "不要求为了凑齐年度材料反复扫读" in prompt
        assert "本期年记归属2026年，回顾2025年，展望2026年" in prompt
        assert "不要求制定年度计划" in prompt


@pytest.mark.parametrize("kind", TASK_PERIODS)
def test_boundary_requirements_share_selection_context_and_optional_note_guidance(kind):
    text = formal_task_boundary_requirements(kind.value)
    assert _formal_long_task_rules(kind) in text
    assert "判断候选为何值得保留" in text
    assert "围绕已知来源位置、人物、主题或时间定向查证" in text
    assert "标准人格和允许的动态上下文仍然可用" in text
    assert "若带入了整理任务之外的最近对话，可以不参考" in text
    assert "本次整理以提供的记忆正文为准" in text
    assert "不要为衔接普通对话而回查旧记录" in text
    assert "先前文字不在当前输入不等于记忆丢失" in text
    assert "不要据此认定故障或遗忘" in text
    assert "当前任务账可选" in text and "这些不是必填项目" in text
    assert "finish 不要求先记账、复查或清账" in text
    assert "不等于正式表已提交" in text
    assert "不能通过跳过未读取来源来推进水位" not in text


@pytest.mark.parametrize("kind,node_id", [
    (XingshiFormalTaskKind.DAILY_EVENT, "daily_event_write"),
    (XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE, "daily_cognition_write"),
    (XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION, "daily_relationship_write"),
    (XingshiFormalTaskKind.WEEKLY_JOURNAL, "weekly_journal_write"),
    (XingshiFormalTaskKind.MONTHLY_JOURNAL, "monthly_journal_write"),
    (XingshiFormalTaskKind.YEARLY_JOURNAL, "yearly_journal_write"),
])
def test_readable_design_and_runtime_share_current_goal(kind, node_id):
    goal = _formal_long_task_rules(kind)
    assert _current_formal_task_goal(node_id) == goal
    assert goal in _current_formal_task_prompt(node_id)
    assert goal in _prompt(kind)


def test_cognition_and_knowledge_are_distinguished_by_meaning_not_lifetime():
    rules = _formal_long_task_rules(XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE)
    assert "不按是否已经验证或保留时长区分" in rules
    assert "价值与伦理判断、感受" in rules
    assert "概念、事实、机制、方法" in rules
    assert "不等于短期安排、待办或未决状态" in rules
    assert "不同作者、学派或证据范围的观点可并存" in rules
    assert "撤回草案不等于删除已保存的知识" in rules
    assert "source_refs 可省略" in rules
    assert "每个具体规格、转述或估算都必须" not in rules


@pytest.mark.parametrize("kind", TASK_PERIODS)
def test_prompt_contains_only_relevant_specialized_instructions(kind):
    prompt = _prompt(kind)
    cognition = kind == XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE
    assert ("xingshi_formal_cognition" in prompt) == cognition
    assert ("xingshi_formal_reflection" in prompt) == cognition
    assert ("last_month_plan_review" in prompt) == (kind == XingshiFormalTaskKind.MONTHLY_JOURNAL)
    assert ("person_subject_alias" in prompt) == (kind == XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION)
    assert "source_refs 字段始终必须提供" not in prompt
    assert "由提交阶段自动保留" not in prompt
    assert "effect" not in prompt and "幂等回执" not in prompt
