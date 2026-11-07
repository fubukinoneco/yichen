from __future__ import annotations

import pytest

from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    OwnerRef,
    TaskOriginEnvelope,
    TaskOriginKind,
    TaskSubmitRequest,
)
from core.yichen_llm_workbench.v2.title_policy import (
    TITLE_CANONICALIZER_VERSION,
    ManagedTaskPortTitlePolicy,
    ManagedTaskPortTitleResolver,
    TitlePolicyError,
    TitleSourceKind,
    natural_title_excerpt,
)


def _origin(*, authenticated: bool = True) -> TaskOriginEnvelope:
    owner = OwnerRef(owner_namespace="person/workbench", owner_id="owner-1")
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.WORKBENCH_USER,
        owner=owner,
        caller_ref="caller-1",
        authenticated=authenticated,
        authentication_context_ref="auth-1",
        beichen_consultation_allowed=False,
    )


def _request(
    *,
    port: str = "port:direct-user",
    goal: str = "检查实现。确认恢复。然后给出结论。不要重复输入。",
    context=None,
    business_input=None,
) -> TaskSubmitRequest:
    return TaskSubmitRequest(
        schema_version="2.0",
        operation="llm.task.submit",
        caller_idempotency_key="title-policy-test",
        external_task_ref=None,
        task_port_ref=port,
        goal=goal,
        acceptance_contract=AcceptanceContract(
            summary="Return durable evidence.",
            criteria=("Commit the result.",),
        ),
        context=context or {},
        task_files=(),
        asset_bindings=(),
        business_input=business_input or {},
    )


def _goal_policy(**updates) -> ManagedTaskPortTitlePolicy:
    values = {
        "task_port_ref": "port:direct-user",
        "title_source_policy_ref": "title-policy:direct-user",
        "title_policy_version": "1",
        "source_kind": TitleSourceKind.GOAL,
        "max_graphemes": 16,
        "max_sentences": 2,
    }
    values.update(updates)
    return ManagedTaskPortTitlePolicy(**values)


def test_goal_policy_preserves_complete_opening_sentences_and_is_durable() -> None:
    resolver = ManagedTaskPortTitleResolver((_goal_policy(),))
    first = resolver.resolve_title(_request(), _origin())
    replay = resolver.resolve_title(_request(), _origin())

    assert first == replay
    assert first.title_excerpt == "检查实现。确认恢复。…"
    assert first.canonicalizer_version == TITLE_CANONICALIZER_VERSION
    assert not first.placeholder_used


def test_title_policy_redacts_secret_assignments_and_url_query() -> None:
    resolver = ManagedTaskPortTitleResolver(
        (_goal_policy(max_graphemes=160, max_sentences=3),)
    )
    snapshot = resolver.resolve_title(
        _request(
            goal=(
                "打开 https://example.com/report?token=secret#part。"
                "Authorization: Bearer abcdefghijklmnop。"
                "api_key=raw-secret-value 然后总结。"
            )
        ),
        _origin(),
    )

    assert "?" not in snapshot.title_excerpt
    assert "#part" not in snapshot.title_excerpt
    assert "/report" not in snapshot.title_excerpt
    assert "abcdefghijklmnop" not in snapshot.title_excerpt
    assert "raw-secret-value" not in snapshot.title_excerpt
    assert "[redacted" in snapshot.title_excerpt


def test_business_policy_uses_only_registered_scalar_fields() -> None:
    policy = ManagedTaskPortTitlePolicy(
        task_port_ref="port:module",
        title_source_policy_ref="title-policy:module-public",
        title_policy_version="2",
        source_kind=TitleSourceKind.BUSINESS_FIELDS,
        business_field_paths=("public.subject", "public.sequence"),
        max_graphemes=64,
        max_sentences=2,
    )
    resolver = ManagedTaskPortTitleResolver((policy,))
    snapshot = resolver.resolve_title(
        _request(
            port="port:module",
            goal="private goal must not become the title",
            context={"protected": "context-secret"},
            business_input={
                "public": {"subject": "公开主题。", "sequence": 7},
                "private": {"token": "business-secret"},
            },
        ),
        _origin(),
    )

    assert snapshot.title_excerpt == "公开主题。 7"
    assert "private" not in snapshot.title_excerpt
    assert "context-secret" not in snapshot.title_excerpt
    assert "business-secret" not in snapshot.title_excerpt


def test_non_scalar_or_missing_business_source_uses_stable_placeholder() -> None:
    policy = ManagedTaskPortTitlePolicy(
        task_port_ref="port:module",
        title_source_policy_ref="title-policy:module-public",
        title_policy_version="2",
        source_kind=TitleSourceKind.BUSINESS_FIELDS,
        business_field_paths=("public.object",),
        placeholder="暂无公开摘要",
    )
    snapshot = ManagedTaskPortTitleResolver((policy,)).resolve_title(
        _request(
            port="port:module",
            business_input={"public": {"object": {"nested": "not-approved"}}},
        ),
        _origin(),
    )

    assert snapshot.placeholder_used
    assert snapshot.title_excerpt == "暂无公开摘要"


def test_natural_truncation_does_not_split_combining_or_zwj_clusters() -> None:
    combining = "e\u0301" * 20
    family = "👩\u200d👩\u200d👧\u200d👦" * 20

    assert natural_title_excerpt(
        combining,
        max_graphemes=16,
        max_sentences=1,
    ) == ("é" * 15) + "…"
    family_excerpt = natural_title_excerpt(
        family,
        max_graphemes=16,
        max_sentences=1,
    )
    assert family_excerpt == ("👩\u200d👩\u200d👧\u200d👦" * 15) + "…"


def test_title_normalization_removes_bidi_controls_and_honors_wire_limit() -> None:
    excerpt = natural_title_excerpt(
        "safe\u202esecret。" + ("👩\u200d👩\u200d👧\u200d👦" * 100),
        max_graphemes=96,
        max_sentences=2,
    )

    assert "\u202e" not in excerpt
    assert len(excerpt) <= 512
    assert not excerpt.endswith("\u200d")


def test_management_registry_and_authentication_fail_closed() -> None:
    with pytest.raises(TitlePolicyError, match="multiple"):
        ManagedTaskPortTitleResolver((_goal_policy(), _goal_policy()))
    resolver = ManagedTaskPortTitleResolver((_goal_policy(),))
    origin_payload = _origin().model_dump(mode="python")
    origin_payload["authenticated"] = False
    forged_origin = TaskOriginEnvelope.model_construct(**origin_payload)
    with pytest.raises(TitlePolicyError, match="authenticated"):
        resolver.resolve_title(_request(), forged_origin)
    with pytest.raises(TitlePolicyError, match="no managed"):
        resolver.resolve_title(_request(port="port:unknown"), _origin())


def test_goal_policy_cannot_be_widened_to_business_fields() -> None:
    with pytest.raises(ValueError, match="cannot expose"):
        _goal_policy(business_field_paths=("private.token",))
    with pytest.raises(ValueError, match="requires approved"):
        ManagedTaskPortTitlePolicy(
            task_port_ref="port:module",
            title_source_policy_ref="title-policy:module",
            title_policy_version="1",
            source_kind=TitleSourceKind.BUSINESS_FIELDS,
        )
    with pytest.raises(ValueError, match="placeholder exceeds"):
        _goal_policy(placeholder="这是一段超过标题预算的占位摘要内容")
