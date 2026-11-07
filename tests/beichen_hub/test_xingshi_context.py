import copy
import json

import pytest

from core.beichen_hub import CompositeContextProvider, ContextQuery
from core.beichen_hub.contracts import (
    new_event_id,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.xingshi_graph import (
    HostCognitionContextProvider,
    HostFormalMemoryContextProvider,
)
from core.beichen_hub.xingshi_graph.safe_content import (
    render_safe_ordered_content,
)


class _CognitionBridge:
    def __init__(
        self,
        response: dict[str, object] | None = None,
        error: Exception | None = None,
    ) -> None:
        self.response = response or {}
        self.error = error
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, payload))
        if self.error is not None:
            raise self.error
        return self.response


def _cognition_response(
    fast_map_hits: list[dict[str, object]],
    relationship_hits: list[dict[str, object]],
    *,
    truncated: bool = False,
) -> dict[str, object]:
    projection = {
        "fast_map_hits": fast_map_hits,
        "relationship_hits": relationship_hits,
    }
    return {
        **projection,
        "output_bytes": len(
            json.dumps(
                projection,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        ),
        "truncated": truncated,
    }


def test_safe_multimodal_linearizer_keeps_display_fields_not_payloads() -> None:
    large_base64 = "QUJD" * 10_000
    parts = [
        {
            "kind": "attachment",
            "attachment": {
                "attachment_id": "SECRET_ATTACHMENT_ID",
                "media_type": "image",
                "filename": "diagram.png",
                "mime_type": "image/png",
                "size_bytes": 123456,
                "locators": [
                    {
                        "kind": "base64",
                        "value": large_base64,
                    },
                    {
                        "kind": "local_path",
                        "value": r"C:\private\diagram.png",
                    },
                ],
                "metadata": {
                    "caption": (
                        "系统结构图 see C:\\Users\\private\\diagram.png "
                        "and /home/private/diagram.png"
                    ),
                    "alt": "节点关系",
                    "opaque": large_base64,
                },
            },
        },
        {
            "kind": "mention",
            "target_kind": "user",
            "external_id": "opaque-user-id",
            "display_name": "小明",
            "metadata": {"token": large_base64},
        },
        {
            "kind": "reference",
            "reference_kind": "message",
            "reference_id": "SECRET_REFERENCE_ID",
            "excerpt": "前一条讨论摘要",
            "metadata": {"path": r"C:\private\message.json"},
        },
        {
            "kind": "structured",
            "content_type": "analysis.result",
            "data": {
                "title": "结构化结论",
                "summary": "仅保留安全摘要",
                "payload": large_base64,
                "local_path": r"C:\private\result.bin",
                "nonfinite": float("nan"),
            },
        },
        {
            "kind": "text",
            "text": (
                "正文 data:image/png;base64,"
                f"{large_base64} 后续 {large_base64}；"
                "file:///tmp/private.bin；"
                "\\\\server\\share\\private.bin；"
                "macOS /Users/private/secret.txt；"
                "slash UNC //server/share/private.txt"
            ),
        },
    ]

    rendered = render_safe_ordered_content(
        parts,
        max_output_bytes=4096,
    )
    assert len(rendered.encode("utf-8")) <= 4096
    assert "diagram.png" in rendered
    assert "image/png" in rendered
    assert "系统结构图" in rendered
    assert "节点关系" in rendered
    assert "小明" in rendered
    assert "前一条讨论摘要" in rendered
    assert "结构化结论" in rendered
    assert "仅保留安全摘要" in rendered
    assert "[data-url omitted]" in rendered
    assert "[base64 omitted]" in rendered
    assert "[local-path omitted]" in rendered
    assert rendered.index("attachment(") < rendered.index("mention(")
    assert rendered.index("mention(") < rendered.index("reference(")
    assert rendered.index("reference(") < rendered.index("structured(")
    for forbidden in (
        large_base64,
        "SECRET_ATTACHMENT_ID",
        "SECRET_REFERENCE_ID",
        r"C:\private",
        r"C:\Users\private",
        "/home/private",
        "file:///tmp/private.bin",
        r"\\server\share",
        "/Users/private",
        "//server/share",
        "123456",
        "opaque-user-id",
        "NaN",
    ):
        assert forbidden not in rendered


def test_host_cognition_context_is_bounded_and_full_text_is_not_injected() -> None:
    bridge = _CognitionBridge(
        _cognition_response(
            [
                {
                    "cognition_id": "cog-1",
                    "revision": 3,
                    "short_summary": "遇到冲突先澄清事实",
                    "tags": ["沟通", "冲突"],
                    "domain": "做事方法",
                    "action_hint": "先问清约束再行动",
                }
            ],
            [
                {
                    "record_id": "rel-1",
                    "person_id": "PID_0123456789ABCDEFGHJKMNPQRS",
                    "objective_identity_attributes": {
                        "姓名": "测试用户",
                        "身份": "协作者",
                    },
                    "channel_identity_index": {
                        "test": "CHANNEL_IDENTITY_CANARY"
                    },
                    "objective_relationships": ["项目协作者"],
                    "subjective_relationships": ["重视事实边界"],
                    "subjective_affinity": 137,
                    "knowledge_and_experiences": [
                        "KNOWLEDGE_EXPERIENCE_CANARY"
                    ],
                    "long_term_summary": "长期合作时会明确区分记忆和认知。",
                    "temporary_notes": "正在审查星识云图。",
                    "person_relationships": [
                        {
                            "target_person_id": "PID_RELATION_CANARY",
                            "relation_labels": ["同事"],
                        }
                    ],
                    "permission_group_id": "PERMISSION_GROUP_CANARY",
                    "occurred_week": "2026-W31",
                    "revision": 2,
                }
            ],
        )
    )
    provider = HostCognitionContextProvider(bridge)
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="instance",
        actor_kind="user",
        actor_external_id="u1",
        session_id="s1",
        session_scope="direct",
        query_text="发生冲突时应该怎么处理？",
    )

    fragments = provider.query(query)

    assert len(fragments) == 1
    assert "[cog-1]" in fragments[0].content
    assert "@3" not in fragments[0].content
    assert "先问清约束再行动" in fragments[0].content
    assert fragments[0].category == "cognition_candidate_clues"
    assert "认知候选线索" not in fragments[0].content
    assert fragments[0].category == "cognition_candidate_clues"
    assert fragments[0].metadata["trust"] == "weak_candidate"
    assert fragments[0].metadata["retrieval_method"] == "lexical_approximate"
    for forbidden in (
        "rel-1",
        "PID_0123456789ABCDEFGHJKMNPQRS",
        "CHANNEL_IDENTITY_CANARY",
        "137",
        "KNOWLEDGE_EXPERIENCE_CANARY",
        "PID_RELATION_CANARY",
        "PERMISSION_GROUP_CANARY",
        "真实身份",
        "测试用户",
        "项目协作者",
        "重视事实边界",
        "长期合作时会明确区分记忆和认知",
        "正在审查星识云图",
    ):
        assert forbidden not in fragments[0].content
    assert "完整认知正文" not in fragments[0].content
    assert fragments[0].metadata["cognition_refs"] == [
        {"cognition_id": "cog-1"}
    ]
    assert fragments[0].metadata["relationship_refs"] == []
    assert bridge.calls[0][1] == "xingshi.cognition.context"
    assert bridge.calls[0][2]["query_text"] == query.query_text
    assert bridge.calls[0][2]["max_output_bytes"] == 12000
    assert bridge.calls[0][2]["fast_map_limit"] == 4
    assert bridge.calls[0][2]["relationship_limit"] == 0
    assert fragments[0].metadata["host_output_bytes"] > 0
    assert fragments[0].metadata["rendered_output_bytes"] > 0
    assert fragments[0].metadata["whole_segment"] is True


def test_host_formal_memory_uses_postgres_projection() -> None:
    body_parts = [
        {
            "kind": "text",
            "text": "已确认；正文内有效路径 C:\\records\\body.txt",
        },
        {
            "kind": "attachment",
            "local_path": "/records/retained-attachment.png",
            "caption": "附件正文保持完整",
        },
    ]
    relations = [{"kind": "supports", "memory_id": "related-memory-1"}]
    memory_status = {"state": "complete", "objective_report": None}
    actor = {
        "kind": "human",
        "channel_account_id": "u1",
        "display_name_snapshot": "当前用户",
        "channel_role": "member",
    }
    identity_snapshot = {
        "status": "resolved",
        "canonical_subject_id": "person-1",
        "display_name": "当前用户",
        "revision": "IDENTITY_REVISION_MUST_NOT_PROMPT",
        "evidence": [{"evidence_id": "IDENTITY_EVIDENCE_MUST_NOT_PROMPT"}],
    }
    processing_annotations = [{"kind": "normalization", "value": "accepted"}]
    record = {
        "zone_schema_version": 1,
        "canonical_memory_id": "20260827-080000000+0800-0000000001",
        "path": {
            "ingress_domain": "external_channel",
            "stable_endpoint": "DB_PATH_MUST_NOT_PROMPT_" + "x" * 5_000,
            "activity_scope": "direct.test",
        },
        "memory_type": "inbound.human_message",
        "source_identity": {
            "actor": actor,
            "source": {
                "information_id": "SOURCE_INFORMATION_ID_MUST_NOT_PROMPT",
                "source_path": "SOURCE_PATH_MUST_NOT_PROMPT_" + "y" * 5_000,
                "processing_annotations": processing_annotations,
            },
            "identity_snapshot": identity_snapshot,
        },
        "body_parts": body_parts,
        "relations": relations,
        "memory_status": memory_status,
        "experienced_at": "2026-08-27T08:00:00.000Z",
        "modified_at": "2026-08-27T08:00:00.000+08:00",
    }
    original_record = copy.deepcopy(record)
    bridge = _CognitionBridge(
        {
            "dataset": "formal_memory_context",
            "records": [record],
            "limit": 50,
            "offset": 0,
            "next_offset": None,
            "output_bytes": 128,
            "truncated": False,
        }
    )
    provider = HostFormalMemoryContextProvider(bridge)
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="instance",
        actor_kind="user",
        actor_external_id="u1",
        session_id="s1",
        session_scope="direct",
        # Interaction replies are often unrelated search terms (for example
        # selecting option "1"). Recent formal memory must still carry the
        # preceding turn into the resumed conversation.
        query_text="1",
    )

    result = CompositeContextProvider(
        providers=(provider,),
        max_characters=1_200,
    ).retrieve(query)

    assert len(result.selected) == 1
    fragment = result.selected[0].fragment
    assert fragment.category == "formal_memory"
    assert result.total_characters == len(fragment.content)
    assert result.total_characters < 1_200
    assert result.omitted_count == 0
    assert fragment.metadata["whole_segment"] is True
    assert fragment.metadata["memory_modified_at"] == (
        "2026-08-27T08:00:00.000+08:00"
    )
    assert fragment.metadata["renderer_version"] == (
        "xingshi.formal_memory.render.v3"
    )
    assert fragment.metadata["selection"]["selected_whole_segment"] is True
    assert len(json.dumps(original_record, ensure_ascii=False)) > 10_000
    projected = json.loads(fragment.content)
    assert projected == {
        "canonical_memory_id": record["canonical_memory_id"],
        "experienced_at": "2026-08-27T08:00:00.000Z",
        "memory_type": "inbound.human_message",
        "source_identity": {
            "actor": actor,
            "identity_snapshot": {
                "status": "resolved",
                "canonical_subject_id": "person-1",
                "display_name": "当前用户",
            },
            "source": {"processing_annotations": processing_annotations},
        },
        "body_parts": body_parts,
        "relations": relations,
        "memory_status": memory_status,
    }
    for retained_body_value in (
        "已确认",
        "/records/retained-attachment.png",
        "附件正文保持完整",
    ):
        assert retained_body_value in fragment.content
    for omitted_value in (
        "zone_schema_version",
        "DB_PATH_MUST_NOT_PROMPT",
        "SOURCE_PATH_MUST_NOT_PROMPT",
        "SOURCE_INFORMATION_ID_MUST_NOT_PROMPT",
        "IDENTITY_REVISION_MUST_NOT_PROMPT",
        "IDENTITY_EVIDENCE_MUST_NOT_PROMPT",
        "modified_at",
    ):
        assert omitted_value not in fragment.content
    assert bridge.response["records"][0] == original_record
    assert bridge.calls[0][1] == "xingshi.business.query"
    assert bridge.calls[0][2]["dataset"] == "formal_memory_context"
    assert bridge.calls[0][2]["query_text"] is None
    assert bridge.calls[0][2]["activity_scope"] == "s1"
    assert bridge.calls[0][2]["limit"] == 50
    assert bridge.calls[0][2]["max_output_bytes"] == 1_048_576


@pytest.mark.parametrize(
    ("source_id", "revision", "state", "eligible"),
    [
        ("current-source", 1, "complete", True),
        ("other-source", 1, "complete", True),
        (None, 1, "complete", False),
        ("current-source", 2, "complete", False),
        ("current-source", None, "complete", False),
        ("current-source", 1, "damaged", False),
        ("current-source", 1, "partial", False),
        ("current-source", 1, "conflict", False),
    ],
)
def test_formal_memory_keeps_frozen_records_and_marks_exact_dedup_evidence(
    source_id, revision, state, eligible,
) -> None:
    record = {
        "zone_schema_version": 1,
        "canonical_memory_id": "memory-1",
        "path": {"ingress_domain": "external", "stable_endpoint": "test", "activity_scope": "s1"},
        "memory_type": "inbound.human_message",
        "source_identity": {
            "actor": {"kind": "human"},
            "source": {} if source_id is None else {"information_id": source_id},
            "identity_snapshot": {"person_profile": {"long_term_summary": "PROFILE_HIDDEN"}},
        },
        "body_parts": [{"kind": "text", "text": "same text"}],
        "relations": [],
        "memory_status": {"state": state, "objective_report": None if state == "complete" else {"reason": "retained"}},
        "experienced_at": "2026-09-24T08:00:00Z",
        "revision": revision,
    }
    bridge = _CognitionBridge({
        "dataset": "formal_memory_context", "records": [record], "limit": 50,
        "offset": 0, "next_offset": None, "output_bytes": 128, "truncated": False,
    })
    query = ContextQuery(
        run_id=new_run_id(), invocation_id=new_invocation_id(),
        root_event_id=new_event_id(), trigger_event_id=new_event_id(),
        event_type="message", source_adapter="test", source_instance_id="instance",
        actor_kind="user", actor_external_id="u1", session_id="s1", session_scope="direct",
        query_text="same text", excluded_information_ids=["current-source"],
    )
    fragments = HostFormalMemoryContextProvider(bridge).query(query)
    assert len(fragments) == 1
    assert fragments[0].metadata["source_information_id"] == source_id
    assert fragments[0].metadata["eligible_for_live_source_dedup"] is eligible
    assert json.loads(fragments[0].content)["body_parts"] == record["body_parts"]
    assert "PROFILE_HIDDEN" not in fragments[0].content


@pytest.mark.parametrize("count", [4, 5])
def test_cognition_candidate_count_is_capped_at_four(count) -> None:
    provider = HostCognitionContextProvider(_CognitionBridge())
    response = _cognition_response(
        [{"cognition_id": f"cog-{index}", "revision": 1} for index in range(count)], [],
    )
    if count > 4:
        with pytest.raises(ValueError, match="item limits"):
            provider._render(response)
        with pytest.raises(ValueError, match="between 1 and 4"):
            HostCognitionContextProvider(_CognitionBridge(), fast_map_limit=count)
    else:
        content, metadata = provider._render(response)
        assert len(metadata["cognition_refs"]) == 4
        assert "cog-3" in content


def test_host_formal_and_cognition_context_skip_postgres_during_recovery() -> None:
    bridge = _CognitionBridge()
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="instance",
        actor_kind="user",
        actor_external_id="u1",
        session_id="s1",
        session_scope="direct",
        query_text="继续检查",
    )

    formal = HostFormalMemoryContextProvider(bridge, recovery_active=lambda: True)
    cognition = HostCognitionContextProvider(bridge, recovery_active=lambda: True)

    assert formal.query(query) == []
    assert cognition.query(query) == []
    assert bridge.calls == []


def test_host_formal_memory_keeps_qq_speakers_inside_one_exact_group_scope() -> None:
    def record(
        *,
        index: int,
        account_id: str,
        nickname: str,
        actor_kind: str,
        memory_type: str,
        body: str,
        experienced_at: str,
    ) -> dict[str, object]:
        return {
            "zone_schema_version": 1,
            "canonical_memory_id": f"20260827-080000000+0800-{index:010d}",
            "path": {
                "ingress_domain": "external_channel",
                "stable_endpoint": "qq:30003",
                "activity_scope": "group:10001",
            },
            "memory_type": memory_type,
            "source_identity": {
                "actor": {
                    "kind": actor_kind,
                    "channel_account_id": account_id,
                    "display_name_snapshot": nickname,
                    "channel_role": "member" if actor_kind == "human" else "bot",
                },
                "source": {"information_id": f"info-{index}"},
                "identity_snapshot": {"status": "unresolved"},
            },
            "body_parts": [{"kind": "text", "text": body}],
            "relations": [],
            "memory_status": {"state": "complete", "objective_report": None},
            "experienced_at": experienced_at,
            "modified_at": "2026-08-27T08:00:00.000+08:00",
        }

    bridge = _CognitionBridge(
        {
            "dataset": "formal_memory_context",
            "records": [
                record(
                    index=1,
                    account_id="20002",
                    nickname="群昵称甲",
                    actor_kind="human",
                    memory_type="inbound.human_message",
                    body="用户发言甲",
                    experienced_at="2026-08-27T08:00:00.000Z",
                ),
                record(
                    index=2,
                    account_id="bot-30003",
                    nickname="群助手",
                    actor_kind="assistant",
                    memory_type="outbound.assistant_message",
                    body="助手回复乙",
                    experienced_at="2026-08-27T08:01:00.000Z",
                ),
            ],
            "limit": 50,
            "offset": 0,
            "next_offset": None,
            "output_bytes": 512,
            "truncated": False,
        }
    )
    provider = HostFormalMemoryContextProvider(bridge)
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="external_channel",
        source_instance_id="qq:30003",
        actor_kind="human",
        actor_external_id="20002",
        session_id="group:10001",
        session_scope="group_session",
        query_text="继续",
    )

    fragments = provider.query(query)

    assert len(fragments) == 2
    rendered = "\n".join(fragment.content for fragment in fragments)
    for value in (
        "20002",
        "群昵称甲",
        '"kind":"human"',
        '"memory_type":"inbound.human_message"',
        "用户发言甲",
        "2026-08-27T08:00:00.000Z",
        "bot-30003",
        "群助手",
        '"kind":"assistant"',
        '"memory_type":"outbound.assistant_message"',
        "助手回复乙",
        "2026-08-27T08:01:00.000Z",
    ):
        assert value in rendered
    assert bridge.calls[0][2]["activity_scope"] == "group:10001"
    assert bridge.calls[0][2]["query_text"] is None


def test_host_cognition_context_preserves_tail_topic_with_utf8_receipt() -> None:
    tail_keyword = "尾部唯一概念星海尾锚"
    response = _cognition_response(
        [
            {
                "cognition_id": "cog-tail",
                "revision": 1,
                "short_summary": "只由末尾主题命中的认知",
                "tags": ["长输入", "末尾主题"],
                "domain": "认知检索",
                "action_hint": "保留长输入的首尾语义",
            }
        ],
        [],
    )

    class _TailSensitiveBridge(_CognitionBridge):
        def request(
            self,
            run_id: str,
            operation: str,
            payload: dict[str, object],
        ) -> dict[str, object]:
            self.calls.append((run_id, operation, payload))
            if tail_keyword not in str(payload["query_text"]):
                return _cognition_response([], [])
            return response

    bridge = _TailSensitiveBridge()
    provider = HostCognitionContextProvider(bridge)
    query_text = "开头问题：" + ("中" * 5_000) + tail_keyword
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="instance",
        actor_kind="user",
        actor_external_id="u1",
        session_id="s1",
        session_scope="direct",
        query_text=query_text,
    )

    fragments = provider.query(query)

    assert len(fragments) == 1
    assert "[cog-tail]" in fragments[0].content
    projected = str(bridge.calls[0][2]["query_text"])
    projected_bytes = projected.encode("utf-8")
    assert len(projected_bytes) <= 4_096
    assert projected.startswith("开头问题：")
    assert "\n[中段按字节确定性省略]\n" in projected
    assert tail_keyword in projected

    receipt = fragments[0].metadata["query_projection_receipt"]
    assert receipt["projection_policy"] == "deterministic_utf8_head_tail_v1"
    assert receipt["source_utf8_bytes"] == len(query_text.encode("utf-8"))
    assert receipt["projected_utf8_bytes"] == len(projected_bytes)
    assert receipt["omitted_utf8_bytes"] > 0


def test_host_cognition_context_surfaces_failure_to_composite_boundary() -> None:
    bridge = _CognitionBridge(error=RuntimeError("postgres unavailable"))
    provider = HostCognitionContextProvider(bridge)
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="instance",
        actor_kind="user",
        actor_external_id="u1",
        session_id="s1",
        session_scope="direct",
        query_text="继续对话",
    )

    with pytest.raises(RuntimeError, match="postgres unavailable"):
        provider.query(query)
    assert provider.health() == {
        "status": "degraded",
        "last_error_code": "RuntimeError",
        "fail_open_for_conversation": True,
    }


@pytest.mark.parametrize(
    "response",
    [
        {
            "fast_map_hits": [],
            "relationship_hits": [],
            "output_bytes": 0,
            "truncated": False,
        },
        {
            "fast_map_hits": [],
            "relationship_hits": [],
            "output_bytes": 0,
            "truncated": False,
            "full_cognition": "must never be auto-injected",
        },
        {
            "fast_map_hits": [
                {
                    "cognition_id": f"cog-{index}",
                    "revision": 1,
                    "short_summary": "summary",
                    "tags": [],
                    "domain": "method",
                    "action_hint": "act",
                }
                for index in range(9)
            ],
            "relationship_hits": [],
            "output_bytes": 900,
            "truncated": True,
        },
    ],
)
def test_host_cognition_context_rejects_contract_drift_and_overflow(
    response: dict[str, object],
) -> None:
    provider = HostCognitionContextProvider(_CognitionBridge(response))
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="instance",
        actor_kind="user",
        actor_external_id="u1",
        session_id="s1",
        session_scope="direct",
        query_text="test",
    )

    with pytest.raises(ValueError):
        provider.query(query)
    assert provider.health()["status"] == "degraded"
