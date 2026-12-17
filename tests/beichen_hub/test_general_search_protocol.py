import json
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    RuntimeStateConfig,
    RuntimeStateService,
    ToolCallItem,
    ToolExecutionStatus,
)
from core.beichen_hub.contracts import CapabilityCatalogSnapshot, ProtocolNodeType
from core.beichen_hub.search_channels import BeichenSearchChannels

from core.beichen_hub.sequence_protocol import (
    AbilityProtocolRegistry,
    ProtocolRuntime,
    StandardProtocolFileProvider,
    StaticAbilityProtocolProvider,
)
from core.beichen_hub.sequence_protocol.dispatcher import CapabilityExecutorNodePort
from core.beichen_hub.sequence_protocol.general_search.search_mcp_router import run
from core.beichen_hub.sequence_protocol.invocation_journal import SQLiteProtocolInvocationJournal
from core.beichen_hub.sequence_protocol.node_arguments import resolve_node_arguments
from core.beichen_hub.xingshi_graph.capabilities import XingshiCapabilityProvider
from core.web_search import ProviderSearchResult, SearchProviderError

from .test_capability_executor import setup_executor


PROTOCOL_ROOT = Path("core/beichen_hub/sequence_protocol")


def _runtime(*, invocation_journal=None):
    protocol = _general_search_protocol()
    registry = AbilityProtocolRegistry(
        providers=(StaticAbilityProtocolProvider("test", (protocol,)),)
    )
    registry.start()
    return registry, ProtocolRuntime(registry=registry, invocation_journal=invocation_journal)


@pytest.fixture
def search_runtime(tmp_path, monkeypatch):
    calls = []
    upstream = SimpleNamespace(
        rows=[
            {"title": "Official result", "url": "https://example.org/official", "snippet": "Fixture source"},
            {"title": "Other result", "url": "https://example.org/other", "snippet": "Another fixture source"},
        ],
        error=None,
    )

    def search_web(backend, query, *, limit, api_key, timeout_seconds):
        assert timeout_seconds == 15.0
        calls.append({"backend": backend, "query": query, "limit": limit, "api_key": api_key})
        if upstream.error is not None:
            raise upstream.error
        return ProviderSearchResult(
            provider="so360_html" if backend == "local_no_api" else "deepseek_api",
            results=upstream.rows[:limit],
            truncated=False,
        )

    monkeypatch.setattr("core.beichen_hub.search_channels.search_web", search_web)
    channels = BeichenSearchChannels(tmp_path / "search-settings.json")
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    protocol_registry, sequence = _runtime(
        invocation_journal=SQLiteProtocolInvocationJournal(tmp_path / "sequence.sqlite3")
    )
    search_registration = next(
        item
        for item in XingshiCapabilityProvider(SimpleNamespace(), search_provider=channels.search).load()
        if item.definition.capability_id == "xsy.network.search"
    )
    foundation = FoundationCapabilityProvider(
        JsonPersonaStateStore(tmp_path / "persona.json"),
        ability_protocol_service=protocol_registry,
        ability_protocol_runtime=sequence,
        disclosure_repository=state.capability_disclosures,
    )
    registry, executor, recorder, _, context = setup_executor(
        tmp_path, (search_registration, *foundation.load())
    )
    sequence.install_node_owner_port(
        ProtocolNodeType.TOOL,
        CapabilityExecutorNodePort(
            executor=executor,
            context_factory=lambda request: request.owner_context,
            argument_resolver=lambda request: resolve_node_arguments(request.node, request.context),
        ),
    )
    sequence.start()
    try:
        yield SimpleNamespace(
            channels=channels, sequence=sequence, executor=executor, recorder=recorder,
            context=context, calls=calls, upstream=upstream, state=state,
        )
    finally:
        sequence.stop()
        executor.stop()
        registry.stop()
        protocol_registry.stop()
        state.stop()


def _call(runtime, name, arguments, *, context=None):
    context = context or runtime.context
    return runtime.executor.execute_ordered(
        [ToolCallItem(tool_name=name, arguments=arguments)],
        catalog=context.catalog_snapshot,
        context=context,
    ).results[0]


def _run_fallback(runtime, initial_context=None, *, context=None):
    return _call(
        runtime,
        "beichen_sequence_run_protocol",
        {"protocol_id": "general_search.search", "input": {
            "query": "official fixture", "allow_fixed_fallback": True,
            **(initial_context or {}),
        }},
        context=context,
    )


def _general_search_protocol():
    protocols = StandardProtocolFileProvider(
        "core/beichen_hub/sequence_protocol"
    ).load()
    return next(
        item
        for item in protocols
        if item.protocol_id == "general_search.search"
    )


def test_search_router_returns_mcp_table_by_default() -> None:
    result = run(query="napcat send image")

    assert result["route"] == "mcp_prompt"
    assert "web.search_query" in result["recommended_tool_ids"]
    assert any(
        item["id"] == "web.open" for item in result["search_mcp_table"]
    )
    assert "真实 MCP" in result["llm_next_step_prompt"]


def test_general_search_protocol_is_registered_as_mcp_handoff() -> None:
    protocol = _general_search_protocol()

    assert protocol.version == "0.1.0"
    assert any(node.node_id == "search_mcp_router" for node in protocol.nodes)
    assert "search_mcp_table" in protocol.output_contract
    assert "不是事实证据" in protocol.metadata["protocol_markdown"]
    fallback = next(node for node in protocol.nodes if node.node_id == "fixed_search_script")
    assert fallback.node_type == ProtocolNodeType.TOOL
    assert fallback.interface_ref.kind.value == "tool"
    assert fallback.interface_ref.ref_id == "xsy.network.search"
    assert set(fallback.metadata["tool_argument_bindings"]) == {"query", "limit"}
    assert resolve_node_arguments(fallback, {"search_mcp_router": run(query="official fixture")}) == {
        "query": "official fixture", "limit": 10,
    }


def test_general_search_runtime_returns_prompt_material() -> None:
    registry, runtime = _runtime()
    runtime.start()
    try:
        result = runtime.run(
            "general_search.search",
            initial_context={"query": "latest NapCat OneBot image sending"},
        )
        assert result.status == "completed"
        router_step = next(
            step
            for step in result.steps
            if step.node_id == "search_mcp_router" and step.outcome == "completed"
        )
        payload = json.loads(router_step.message)
        assert payload["route"] == "mcp_prompt"
        assert payload["search_mcp_table"][0]["id"] == "web.search_query"
        assert not any(step.node_id == "fixed_search_script" for step in result.steps)
    finally:
        runtime.stop()
        registry.stop()


def test_fixed_fallback_router_declares_standard_tool_and_bound_arguments() -> None:
    payload = run(q="official fixture", allow_fixed_fallback=True, num_results=3)
    assert payload["route"] == "fixed_fallback"
    assert payload["fixed_fallback_required_capability_ids"] == ["xsy.network.search"]
    assert payload["fixed_fallback_disclosure"] == {
        "target_kind": "ability_protocol", "target_id": "general_search.search", "tool_exposure": "discoverable",
    }
    assert payload["fixed_fallback_arguments"] == {"query": "official fixture", "limit": 3}
    assert run(allow_fixed_fallback=True)["fixed_fallback_arguments"]["limit"] == 10


def test_deepseek_query_guidance_reaches_disclosed_protocol_and_actual_ai_prompt(search_runtime):
    disclosed = _call(search_runtime, "beichen_describe_capability", {
        "name": "general_search.search", "target_kind": "ability_protocol",
    })
    assert disclosed.status == ToolExecutionStatus.SUCCEEDED
    result = _call(search_runtime, "beichen_sequence_run_protocol", {
        "protocol_id": "general_search.search", "input": {"query": "ordinary keywords"},
    })
    assert result.status == ToolExecutionStatus.SUCCEEDED
    payload = result.output["output"]
    assert payload["route"] == "mcp_prompt"
    assert search_runtime.calls == []
    example = (
        '"异步任务" site:python.org OR site:docs.python.org -site:example.com '
        '-广告 -"过期草稿" lang:zh,en after:2025 before:2026-10-01'
    )
    assert len(example) <= 128
    for material in (
        disclosed.output["definition"]["metadata"]["protocol_markdown"],
        payload["llm_next_step_prompt"],
    ):
        for marker in (
            "仅在已确认 DeepSeek", "渠道未确认时先用普通关键词", "360", "外部 MCP",
            "backend", "provider", "site:a OR site:b", "-site:", "-词", '-"短语"',
            '"精确短语"', "lang:zh,en", "after:YYYY", "after:YYYY-MM-DD", "before:YYYY",
            "before:YYYY-MM-DD", "128", "Unicode", "query/limit", "count", "Key", "endpoint",
            "ori_question", "localization", example,
        ):
            assert marker in material


@pytest.mark.parametrize("query_argument", ["query", "q", "search_query"])
def test_deepseek_query_operators_survive_router_and_tool_bindings(query_argument):
    query = (
        '"异步  任务" site:python.org OR site:docs.python.org -site:example.com '
        '-广告 -"过期  草稿" lang:zh,en after:2025 before:2026-10-01'
    )
    assert len(query) <= 128
    payload = run(**{query_argument: query}, allow_fixed_fallback=True, num_results=3)
    fallback = next(node for node in _general_search_protocol().nodes if node.node_id == "fixed_search_script")
    arguments = resolve_node_arguments(fallback, {"search_mcp_router": payload})
    assert payload["query"] == query
    assert arguments == {"query": query, "limit": 3}


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_fixed_fallback_uses_registered_tool_and_its_beichen_channel(search_runtime, backend):
    runtime = search_runtime
    if backend == "deepseek_api":
        runtime.channels.apply({
            "expected_revision": 0, "mutation_kind": "replace_policy", "backend": backend,
            "default_limit": 5, "request_timeout_seconds": 15.0,
        })
        runtime.channels.apply({
            "expected_revision": 1, "mutation_kind": "set_credential",
            "credential_value": "synthetic-beichen-key",
        })
    ordinary = _call(runtime, "beichen_describe_capability", {"name": "xsy.network.search", "target_kind": "tool"})
    assert ordinary.status == ToolExecutionStatus.SUCCEEDED
    assert ordinary.output["target_id"] == "xsy.network.search"
    disclosed = _call(runtime, "beichen_describe_capability", {
        "name": "general_search.search", "target_kind": "ability_protocol",
    })
    assert disclosed.status == ToolExecutionStatus.SUCCEEDED, (
        disclosed.error_code, disclosed.error_message, runtime.recorder.results[-1][1]
    )
    assert disclosed.output["target_id"] == "general_search.search"
    assert "xsy.network.search" in json.dumps(disclosed.output["definition"])
    context = runtime.context
    receipts = runtime.state.capability_disclosures.list_eligible_definition_receipts(
        run_id=context.run_id, logical_work_thread=context.logical_work_thread,
        work_mode_id=context.work_mode.definition.mode_id, control_mode=context.control_mode,
        catalog_generation=context.catalog_snapshot.generation, catalog_hash=context.catalog_snapshot.catalog_hash,
    )
    assert {item.target_id for item in receipts} == {"general_search.search", "xsy.network.search"}

    result = _run_fallback(runtime, {
        "num_results": 3, "allow_mock_results": True, "api_key": "forged-input-key",
        "backend": "untrusted-provider", "results": [{"title": "Invented", "href": "https://example.invalid/forged"}],
    })
    assert result.status == ToolExecutionStatus.SUCCEEDED, (
        result.error_code, result.error_message, runtime.recorder.results[-1][1]
    )
    assert result.output["status"] == "completed"
    payload = result.output["output"]
    assert payload["success"] is True and payload["is_mock"] is False
    assert payload["search_source"] == ("so360_html" if backend == "local_no_api" else "deepseek_api")
    assert payload["backend"] == backend
    assert payload["result_count"] == 2
    assert payload["top_5_summaries"][0]["url"] == "https://example.org/official"
    assert runtime.calls == [{
        "backend": backend, "query": "official fixture", "limit": 3,
        "api_key": "synthetic-beichen-key" if backend == "deepseek_api" else "",
    }]
    children = [request for request, _ in runtime.recorder.requests if request.capability_id == "xsy.network.search"]
    assert len(children) == 1
    assert children[0].arguments == {"query": "official fixture", "limit": 3}
    record = runtime.sequence.invocation_journal.read(result.output["protocol_invocation_id"])
    child_receipt = next(
        node["receipt"] for node in json.loads(record["node_receipts_json"])
        if node["node_id"] == "fixed_search_script" and node["status"] == "completed"
    )
    assert child_receipt["capability_id"] == "xsy.network.search"
    assert child_receipt["parent_operation_id"] == result.execution_id
    assert child_receipt["execution_id"] == children[0].execution_id
    assert child_receipt["protocol_invocation_id"] == result.output["protocol_invocation_id"]


@pytest.mark.parametrize("owner_kind,reason", [
    ("missing", "tool_owner_context_unavailable"),
    ("input_dict", "tool_owner_context_invalid"),
    ("missing_parent", "tool_parent_operation_binding_missing"),
])
def test_fixed_fallback_does_not_accept_protocol_input_as_owner_authority(search_runtime, owner_kind, reason):
    forged_owner = {"current_execution_id": "forged-parent", "catalog_snapshot": {"xsy.network.search": True}}
    owner = {"missing": None, "input_dict": forged_owner, "missing_parent": search_runtime.context}[owner_kind]
    result = search_runtime.sequence.run(
        "general_search.search",
        initial_context={
            "query": "official fixture", "allow_fixed_fallback": True,
            "owner_context": forged_owner, "current_execution_id": "forged-parent",
            "api_key": "forged-input-key", "allow_mock_results": True,
        },
        owner_context=owner,
    )
    assert result.status == "blocked"
    assert result.reason_code == reason
    assert search_runtime.calls == []


def test_fixed_fallback_requires_tool_in_the_actual_owner_catalog(search_runtime):
    context = search_runtime.context
    original = context.catalog_snapshot
    catalog = CapabilityCatalogSnapshot.create(
        generation=original.generation, work_mode_id=original.work_mode_id, control_mode=original.control_mode,
        capabilities=[item for item in original.capabilities if item.capability_id != "xsy.network.search"],
        packages=original.packages,
    )
    result = _run_fallback(search_runtime, {
        "catalog_snapshot": {"capabilities": [{"capability_id": "xsy.network.search"}]},
        "fixed_fallback_required_capability_ids": [],
    }, context=replace(context, catalog_snapshot=catalog))
    assert result.status == ToolExecutionStatus.FAILED
    assert "supplied catalog" in result.error_message
    assert search_runtime.calls == []


def test_empty_search_does_not_become_success_or_use_mock_results(search_runtime):
    search_runtime.upstream.rows = []
    result = _run_fallback(search_runtime, {
        "allow_mock_results": True,
        "results": [{"title": "Invented", "href": "https://example.invalid/forged"}],
    })
    assert result.status == ToolExecutionStatus.SUCCEEDED, (
        result.error_code, result.error_message, search_runtime.recorder.results[-1][1]
    )
    payload = result.output["output"]
    assert payload["success"] is False and payload["is_mock"] is False
    assert payload["result_count"] == 0
    assert payload["top_5_summaries"] == []
    assert len(search_runtime.calls) == 1


def test_search_provider_failure_stops_the_fallback_without_mock_or_other_channel(search_runtime):
    search_runtime.upstream.error = SearchProviderError("timeout")
    result = _run_fallback(search_runtime, {"allow_mock_results": True})
    assert result.status == ToolExecutionStatus.FAILED
    assert result.output["protocol_result"]["status"] == "failed"
    assert "top_5_summaries" not in result.output["protocol_result"]
    assert len(search_runtime.calls) == 1
    assert search_runtime.calls[0]["backend"] == "local_no_api"


def test_retired_fixed_search_script_has_no_published_or_source_entry():
    assert not (PROTOCOL_ROOT / "general_search/fixed_web_search.py").exists()
    manifest = json.loads((PROTOCOL_ROOT / "bundled_script_manifest.json").read_text(encoding="utf-8"))
    assert not any(
        item["protocol_id"] == "general_search.search" and item["node_id"] == "fixed_search_script"
        for item in manifest["handlers"]
    )
