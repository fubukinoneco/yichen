import json

import pytest

from core.beichen_hub import CompositeContextProvider, ContextQuery
from core.beichen_hub.contracts import (
    ContextFragment,
    new_event_id,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.xingshi_graph import (
    HostCognitionContextProvider,
    HostFormalMemoryContextProvider,
)


class _Bridge:
    def __init__(self, response: dict[str, object]) -> None:
        self.response = response
        self.error: Exception | None = RuntimeError("PRIVATE_BRIDGE_DETAIL")
        self.calls = 0

    def request(self, run_id, operation, payload) -> dict[str, object]:
        self.calls += 1
        if self.error is not None:
            raise self.error
        return self.response


class _AvailableContext:
    provider_id = "test.available_context"

    def query(self, query) -> list[ContextFragment]:
        return [
            ContextFragment(
                fragment_id="available",
                provider_id=self.provider_id,
                category="test",
                content="Available context remains usable.",
                provenance="test:available",
            )
        ]


def _query(text: str | None = "continue") -> ContextQuery:
    return ContextQuery(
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
        query_text=text,
    )


def _empty_response(provider_type) -> dict[str, object]:
    if provider_type is HostFormalMemoryContextProvider:
        return {
            "dataset": "formal_memory_context",
            "records": [],
            "limit": 50,
            "offset": 0,
            "next_offset": None,
            "output_bytes": 0,
            "truncated": False,
        }
    projection = {"fast_map_hits": [], "relationship_hits": []}
    return {
        **projection,
        "output_bytes": len(
            json.dumps(
                projection, ensure_ascii=False, sort_keys=True, separators=(",", ":")
            ).encode("utf-8")
        ),
        "truncated": False,
    }


@pytest.mark.parametrize(
    "provider_type", [HostCognitionContextProvider, HostFormalMemoryContextProvider]
)
def test_host_failure_is_visible_and_composite_continues_then_recovers(provider_type) -> None:
    bridge = _Bridge(_empty_response(provider_type))
    provider = provider_type(bridge)
    composite = CompositeContextProvider(providers=(provider, _AvailableContext()))
    query = _query()

    result = composite.retrieve(query)

    assert result.providers[0].status == "degraded"
    assert result.providers[0].failure_code == "RuntimeError"
    assert result.providers[1].status == "ready"
    assert [item.fragment.fragment_id for item in result.selected] == ["available"]
    assert provider.health()["last_error_code"] == "RuntimeError"
    assert composite.health()["provider_failures"] == {provider.provider_id: "RuntimeError"}
    assert "PRIVATE_BRIDGE_DETAIL" not in json.dumps(result.model_dump(mode="json"))
    assert "PRIVATE_BRIDGE_DETAIL" not in json.dumps(provider.health())
    assert bridge.calls == 1

    bridge.error = None
    recovered = composite.retrieve(query)

    assert recovered.providers[0].status == "ready"
    assert recovered.providers[0].failure_code is None
    assert [item.fragment.fragment_id for item in recovered.selected] == ["available"]
    assert provider.health()["last_error_code"] is None
    assert composite.health()["provider_failures"] == {}
    assert bridge.calls == 2


@pytest.mark.parametrize(
    "provider_type", [HostCognitionContextProvider, HostFormalMemoryContextProvider]
)
def test_recovery_skip_clears_old_failure_without_bridge_call(provider_type) -> None:
    recovery_active = False
    bridge = _Bridge(_empty_response(provider_type))
    provider = provider_type(bridge, recovery_active=lambda: recovery_active)
    composite = CompositeContextProvider(providers=(provider,))
    query = _query()
    assert composite.retrieve(query).providers[0].status == "degraded"

    recovery_active = True
    result = composite.retrieve(query)

    assert result.selected == []
    assert result.providers[0].status == "ready"
    assert provider.health()["last_error_code"] is None
    assert composite.health()["provider_failures"] == {}
    assert bridge.calls == 1


@pytest.mark.parametrize("query_text", [None, "", "  "])
def test_cognition_empty_query_clears_old_failure_without_bridge_call(query_text) -> None:
    bridge = _Bridge(_empty_response(HostCognitionContextProvider))
    provider = HostCognitionContextProvider(bridge)
    with pytest.raises(RuntimeError):
        provider.query(_query())

    assert provider.query(_query(query_text)) == []
    assert provider.health()["status"] == "ready"
    assert provider.health()["last_error_code"] is None
    assert bridge.calls == 1


def test_formal_render_failure_is_visible_until_true_empty_success() -> None:
    bridge = _Bridge(_empty_response(HostFormalMemoryContextProvider))
    bridge.error = None
    bridge.response["records"] = [{}]
    provider = HostFormalMemoryContextProvider(bridge)
    composite = CompositeContextProvider(providers=(provider,))
    query = _query()

    with pytest.raises(ValueError, match="formal_memory_current_closure_required"):
        provider.query(query)
    assert provider.health()["last_error_code"] == "ValueError"
    result = composite.retrieve(query)
    assert result.selected == []
    assert result.providers[0].status == "degraded"
    assert result.providers[0].failure_code == "ValueError"

    bridge.response["records"] = []
    assert composite.retrieve(query).providers[0].status == "ready"
    assert provider.health()["last_error_code"] is None
