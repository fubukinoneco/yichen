"""Ordinary search keeps the original owner and normal model disclosure gates."""
from __future__ import annotations

import json
from dataclasses import replace
from types import SimpleNamespace

import httpx
import pytest

from core.beichen_hub import (
    AgentConfig,
    AgentRunner,
    BeichenHubRuntime,
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityRegistry,
    FoundationCapabilityProvider,
    HubRunStatus,
    HubRuntimeConfig,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    PromptManager,
    RuntimeStateConfig,
    RuntimeStateService,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.capabilities.disclosure_directory import CapabilityDisclosureDirectory
from core.beichen_hub.agent.messages import tool_results_to_messages
from core.beichen_hub.capabilities.execution_evidence import (
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
)
from core.beichen_hub.contracts import (
    CapabilityAccessProfile,
    CapabilityExposureMode,
    CapabilitySideEffect,
    ModelInvocationBinding,
    new_execution_id,
    new_invocation_id,
    new_run_id,
    utc_now,
)
from core.beichen_hub.search_channels import BeichenSearchChannels
from core.beichen_hub.sequence_protocol import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.guidance import StandardGuidanceProvider
from core.beichen_hub.xingshi_graph.capabilities import XingshiCapabilityProvider
from core.llm_core import ChatOutput, ToolCall, ToolCallOutputItem
from core.web_search import DEEPSEEK_SEARCH_ENDPOINT, SO360_SEARCH_ENDPOINT, search_web
from core.web_search.research_policy import SEARCH_STRATEGY_GUIDANCE

from .runtime_factories import message_event
from .test_agent_runner import FakeGateway, RecordingRecorder as AgentRecorder, final_output, wait_until
from .test_capability_executor import RecordingRecorder


SEARCH_ID = "xsy.network.search"
SEARCH_NAME = "xsy_network_search"
PACKAGE_ID = "beichen.behavior.information.documents"
SYNTHETIC_KEY = "synthetic-owner-search-key"


@pytest.fixture
def ordinary_search(tmp_path, monkeypatch):
    requests = []
    owner_calls = []
    upstream = SimpleNamespace(status=200, empty=False, timeout=False, malformed=False, rows=[{
        "title": "Fixture source", "url": "https://example.org/source", "summary": "Source summary",
    }])

    def respond(request):
        requests.append(request)
        if upstream.timeout:
            raise httpx.ReadTimeout("synthetic timeout", request=request)
        if upstream.status != 200:
            return httpx.Response(upstream.status, text=f"raw upstream body {SYNTHETIC_KEY}")
        rows = [] if upstream.empty else upstream.rows
        if str(request.url) == DEEPSEEK_SEARCH_ENDPOINT:
            payload = {} if upstream.malformed else {"results": rows}
            return httpx.Response(200, json=payload)
        assert str(request.url).split("?", 1)[0] == SO360_SEARCH_ENDPOINT
        entries = "".join(
            '<li class="res-list"><h3>'
            f'<a data-mdurl="{row["url"]}">{row["title"]}</a></h3>'
            f'<p class="res-list-summary">{row["summary"]}</p></li>'
            for row in rows
        )
        page = f"<html><body>{entries}</body></html>" if rows else "<html>抱歉，没有找到</html>"
        return httpx.Response(200, text=page, headers={"content-type": "text/html"})

    def owner_search(backend, query, **kwargs):
        owner_calls.append((backend, query, kwargs))
        return search_web(backend, query, **kwargs, transport=httpx.MockTransport(respond))

    monkeypatch.setattr("core.beichen_hub.search_channels.search_web", owner_search)
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    channels = BeichenSearchChannels(tmp_path / "search_channels.json")
    protocols = AbilityProtocolRegistry(providers=(StandardGuidanceProvider(),))
    protocols.start()
    directory = CapabilityDisclosureDirectory(state.capability_directory)
    # Search is non-workspace capability even when the memory workspace is unavailable.
    provider = XingshiCapabilityProvider(
        SimpleNamespace(), search_provider=channels.search, workspace_availability_provider=lambda: False,
    )
    registry = CapabilityRegistry(
        providers=(FoundationCapabilityProvider(
            persona, disclosure_repository=state.capability_disclosures, ability_protocol_service=protocols,
        ), provider),
        persona_store=persona, config=CapabilitiesConfig(), disclosure_directory=directory,
    )
    recorder = RecordingRecorder()
    executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions)
    registry.start()
    executor.start()
    event = message_event("ordinary-search:synthetic")
    run_id, thread = new_run_id(), LogicalWorkThreadRef()
    manager = PromptManager(
        persona_store=persona, tool_navigation_provider=registry,
        disclosure_repository=state.capability_disclosures, sequence_protocol_provider=protocols,
    )

    def fresh(run=run_id, event=event):
        mode = persona.resolve_work_mode(work_mode_scope_key(event))
        invocation = new_invocation_id()
        frozen = manager.freeze(
            root_event=event, trigger_event=event, run_id=run,
            invocation_id=invocation, logical_work_thread=thread,
            model_binding=ModelInvocationBinding(
                channel_id="test-channel", model_id="test-model", configuration_revision=3,
            ),
            runtime_generation=11,
        )
        grants = {
            item.llm_name: grant for item in frozen.capability_catalog.capabilities
            if (grant := state.capability_disclosures.lookup_invocation_grant(
                invocation_id=invocation, llm_name=item.llm_name,
            )) is not None
        }
        return ToolExecutionContext(
            run_id=run, invocation_id=invocation, event_id=event.event_id,
            source=event.source, actor=event.actor, session=event.session, reply_target=event.reply_target,
            control_mode=event.execution.control_mode, work_mode=mode, work_mode_scope_key=work_mode_scope_key(event),
            catalog_snapshot=frozen.capability_catalog, root_event=event, logical_work_thread=thread,
            cancellation_check=lambda: False, execution_context=event.execution,
            runtime_generation=11, model_generation=11, model_configuration_revision=3,
            provider_invocation_admitted_at=utc_now(), invocation_grants=grants,
            caller_binding=ToolExecutionCallerBinding(
                origin_kind=ToolExecutionOriginKind.MODEL, run_id=run, invocation_id=invocation,
                source_adapter=event.source.adapter, source_instance_id=event.source.instance_id,
                logical_thread_id=thread.thread_id, logical_thread_generation=thread.generation, thread_bound=True,
            ),
        )

    def call(name, arguments, context=None):
        context = context or fresh()
        return executor.execute_ordered(
            [ToolCallItem(tool_name=name, arguments=arguments, provider_call_id=f"search:{new_invocation_id()}")],
            catalog=context.catalog_snapshot, context=context,
        ).results[0]

    def disclose(context=None):
        result = call("beichen_describe_capability", {"name": SEARCH_ID, "target_kind": "tool"}, context)
        assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message)
        return result

    def select(backend):
        if backend == "deepseek_api":
            channels.apply({
                "expected_revision": 0, "mutation_kind": "replace_policy", "backend": backend,
                "default_limit": 5, "request_timeout_seconds": 15.0,
            })
            channels.apply({
                "expected_revision": 1, "mutation_kind": "set_credential", "credential_value": SYNTHETIC_KEY,
            })

    try:
        yield SimpleNamespace(
            call=call, fresh=fresh, disclose=disclose, select=select, channels=channels,
            directory=directory, state=state, recorder=recorder, upstream=upstream,
            requests=requests, owner_calls=owner_calls, protocols=protocols,
            executor=executor, manager=manager,
        )
    finally:
        executor.stop()
        registry.stop()
        protocols.stop()
        state.stop()


@pytest.mark.parametrize("customized_directory", [False, True])
def test_search_is_in_ordinary_package_d1_and_d2_without_a_historical_protocol(
    ordinary_search, customized_directory,
):
    runtime = ordinary_search
    assert "general_search.search" not in {
        item.protocol_id for item in runtime.protocols.snapshot(include_on_request=True).protocols
    }
    if customized_directory:
        runtime.directory.edit({
            "expected_revision": 0,
            "changes": [{"kind": "create_package", "package": {
                "package_id": "synthetic.existing_directory", "display_name": "Existing directory",
                "description": "Synthetic display-only group.",
            }}],
        }, replace(runtime.fresh(), current_execution_id=new_execution_id()))
    context = runtime.fresh()
    definition = next(item for item in context.catalog_snapshot.capabilities if item.capability_id == SEARCH_ID)
    assert definition.package_id == PACKAGE_ID
    assert definition.exposure_mode == CapabilityExposureMode.DISCOVERABLE
    assert definition.access_profile == CapabilityAccessProfile.ORDINARY
    assert definition.side_effect == CapabilitySideEffect.READ
    assert not definition.foundational
    assert "常规网络搜索" in definition.description
    assert SEARCH_ID in {
        item["capability_id"] for item in runtime.directory.inspect(context.catalog_snapshot.capabilities)["tools"]
    }
    assert SEARCH_NAME not in {item.name for item in context.catalog_snapshot.tools}
    for query in ("网络搜索", "普通搜索", SEARCH_ID):
        cards = runtime.call("beichen_list_capabilities", {"query": query}).output["cards"]
        assert any(item["target_kind"] == "tool" and item["target_id"] == SEARCH_ID for item in cards)
    package = runtime.call("beichen_explore_package", {"package_id": PACKAGE_ID}).output
    assert any(item["capability_id"] == SEARCH_ID for item in package["tools"])
    described = runtime.disclose().output
    assert described["target_id"] == SEARCH_ID
    assert "local_no_api不表示未配置其他渠道或凭据" in described["definition"]["description"]
    assert SEARCH_STRATEGY_GUIDANCE in described["definition"]["description"]
    assert set(described["definition"]["input_schema"]["properties"]) == {
        "query", "limit", "snapshot_id", "page", "after_miss",
    }
    next_context = runtime.fresh()
    assert SEARCH_NAME in {item.name for item in next_context.catalog_snapshot.tools}
    assert next_context.invocation_grants[SEARCH_NAME].definition_receipt_id
    assert runtime.owner_calls == runtime.requests == []


def test_search_discovery_does_not_bypass_same_round_or_missing_grant_checks(ordinary_search):
    runtime = ordinary_search
    context = runtime.fresh()
    before = runtime.call(SEARCH_NAME, {"query": "fixture"}, context)
    assert before.status == ToolExecutionStatus.FAILED
    assert before.error_code == "HUB-CAPABILITY-UNKNOWN"
    described = runtime.call("beichen_describe_capability", {"name": SEARCH_ID}, context)
    assert described.status == ToolExecutionStatus.SUCCEEDED
    same_round = runtime.call(SEARCH_NAME, {"query": "fixture"}, context)
    assert same_round.status == ToolExecutionStatus.FAILED
    assert same_round.error_code == "HUB-CAPABILITY-UNKNOWN"
    context = runtime.fresh()
    missing_grant = runtime.call(SEARCH_NAME, {"query": "fixture"}, replace(context, invocation_grants={}))
    assert missing_grant.status == ToolExecutionStatus.DENIED
    assert runtime.owner_calls == runtime.requests == []


def test_b17_reader_discloses_search_and_browser_as_task_specific_choices(ordinary_search):
    result = ordinary_search.call("beichen_sequence_read_guide", {
        "guide_id": "beichen.hub.operating_guide", "purpose": "models",
    })
    assert result.status == ToolExecutionStatus.SUCCEEDED
    content = result.output["content"]
    for marker in (
        "xsy.network.search", "xsy_network_search", "不依赖历史 `general_search.search`",
        "并列方式", "不设机械先后顺序", "不必为了开浏览器先试搜索",
        "yichen_current_capabilities", "browser.service", "不能悄悄换渠道",
        "浏览器结果冒称为DeepSeek", "原渠道和真实错误",
        "`local_no_api` 不表示未配置其他渠道或凭据",
    ):
        assert marker in content


def test_no_key_backend_does_not_reveal_saved_other_channel_credentials(ordinary_search):
    runtime = ordinary_search
    runtime.select("deepseek_api")
    snapshot = runtime.channels.apply({
        "expected_revision": 2, "mutation_kind": "replace_policy", "backend": "local_no_api",
        "default_limit": 5, "request_timeout_seconds": 15.0,
    })
    assert snapshot["credential_present"] is True
    runtime.disclose()
    result = runtime.call(SEARCH_NAME, {"query": "fixture source"})
    assert result.status == ToolExecutionStatus.SUCCEEDED
    assert result.output["backend"] == "local_no_api"
    assert result.output["search_source"] == "so360_html"
    assert "credential_present" not in result.output
    assert runtime.owner_calls[0][2]["api_key"] == ""
    assert len(runtime.requests) == 1
    assert "authorization" not in runtime.requests[0].headers
    assert SYNTHETIC_KEY not in json.dumps(result.output)
    assert runtime.channels.snapshot()["credential_present"] is True


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
@pytest.mark.parametrize("empty", [False, True])
def test_disclosed_search_uses_original_owner_once_and_labels_real_or_empty_results(
    ordinary_search, backend, empty,
):
    runtime = ordinary_search
    runtime.select(backend)
    runtime.upstream.empty = empty
    runtime.disclose()
    result = runtime.call(SEARCH_NAME, {"query": "fixture source", "limit": 3})
    assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message)
    assert result.output["backend"] == backend
    assert result.output["search_source"] == ("deepseek_api" if backend == "deepseek_api" else "so360_html")
    assert result.output["is_mock"] is False
    assert result.output["success"] is not empty
    assert result.output["result_count"] == (0 if empty else 1)
    assert result.output["top_5"] == ([] if empty else [{
        "title": "Fixture source", "href": "https://example.org/source", "body": "Source summary",
    }])
    assert runtime.owner_calls == [(backend, "fixture source", {
        "limit": 3, "api_key": SYNTHETIC_KEY if backend == "deepseek_api" else "", "timeout_seconds": 15.0,
    })]
    assert len(runtime.requests) == 1
    request = runtime.requests[0]
    if backend == "deepseek_api":
        assert request.method == "POST" and str(request.url) == DEEPSEEK_SEARCH_ENDPOINT
        assert request.headers["authorization"] == f"Bearer {SYNTHETIC_KEY}"
        assert json.loads(request.content) == {"query": "fixture source", "count": 3, "need_content": False}
    else:
        assert request.method == "GET" and str(request.url).split("?", 1)[0] == SO360_SEARCH_ENDPOINT
        assert request.url.params["q"] == "fixture source"
        assert "authorization" not in request.headers
    assert SYNTHETIC_KEY not in json.dumps(result.output)
    assert sum(request.capability_id == SEARCH_ID for request, _ in runtime.recorder.requests) == 1


@pytest.mark.parametrize("backend,status,timeout,malformed,error_code", [
    ("deepseek_api", 401, False, False, "authentication_failed"),
    ("deepseek_api", 402, False, False, "insufficient_balance"),
    ("deepseek_api", 429, False, False, "rate_limited"),
    ("deepseek_api", 200, True, False, "timeout"),
    ("deepseek_api", 200, False, True, "response_invalid"),
    ("local_no_api", 200, True, False, "timeout"),
])
def test_search_failure_keeps_error_and_never_changes_channel_retries_or_opens_browser(
    ordinary_search, backend, status, timeout, malformed, error_code,
):
    runtime = ordinary_search
    runtime.select(backend)
    runtime.upstream.status, runtime.upstream.timeout, runtime.upstream.malformed = status, timeout, malformed
    runtime.disclose()
    result = runtime.call(SEARCH_NAME, {"query": "fixture source"})
    assert result.status == ToolExecutionStatus.FAILED
    assert result.error_code == f"hub.search.{error_code}"
    assert result.output is None
    assert len(runtime.owner_calls) == len(runtime.requests) == 1
    assert runtime.owner_calls[0][0] == backend
    assert SYNTHETIC_KEY not in str(result.model_dump())
    assert "raw upstream body" not in str(result.model_dump())
    assert [request.capability_id for request, _ in runtime.recorder.requests] == [
        "beichen.describe_capability", SEARCH_ID,
    ]


@pytest.mark.parametrize("extra", [
    {"provider": "forged-provider"}, {"api_key": "forged-key"}, {"endpoint": "https://example.invalid"},
])
def test_discovered_search_still_rejects_caller_channel_or_credential_overrides(ordinary_search, extra):
    runtime = ordinary_search
    runtime.disclose()
    result = runtime.call(SEARCH_NAME, {"query": "fixture source", **extra})
    assert result.status == ToolExecutionStatus.FAILED
    assert result.error_code == "HUB-CAPABILITY-ARGUMENTS-INVALID"
    assert runtime.owner_calls == runtime.requests == []


@pytest.mark.parametrize("missing_key", [False, True])
def test_deepseek_preflight_errors_never_reach_http_or_trigger_other_search(ordinary_search, missing_key):
    runtime = ordinary_search
    runtime.select("deepseek_api")
    if missing_key:
        runtime.channels.apply({"expected_revision": 2, "mutation_kind": "clear_credential"})
    runtime.disclose()
    result = runtime.call(SEARCH_NAME, {"query": "fixture" if missing_key else "x" * 129})
    assert result.status == ToolExecutionStatus.FAILED
    assert result.error_code == ("hub.search.api_key_missing" if missing_key else "hub.search.query_too_long")
    assert len(runtime.owner_calls) == 1
    assert runtime.requests == []


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_search_pages_are_bounded_to_one_authenticated_snapshot(ordinary_search, backend):
    runtime = ordinary_search
    runtime.select(backend)
    runtime.upstream.rows = [{
        "title": f"Fixture result {i}", "url": f"https://example.org/source-{i}", "summary": "资料片段" * 100,
    } for i in range(1, 24)]
    runtime.disclose()

    first = runtime.call(SEARCH_NAME, {"query": "fixture snapshot"})
    assert first.status == ToolExecutionStatus.SUCCEEDED
    pagination = first.output["pagination"]
    snapshot_id = pagination["snapshot_id"]
    assert pagination["page"] == 1
    assert pagination["total_results"] == first.output["result_count"] == 20
    assert pagination["total_pages"] == 4
    assert pagination["has_next"] is True
    assert first.output["backend"] == backend

    titles = []
    result = first
    for page in range(1, 5):
        output = result.output
        assert output["pagination"]["snapshot_id"] == snapshot_id
        assert output["pagination"]["page"] == page
        assert output["pagination"]["has_next"] is (page < 4)
        assert output["backend"] == backend and output["query"] == "fixture snapshot"
        assert "_full_results" not in output
        assert len(output["top_5"]) == 5
        assert all(100 <= len(row["body"]) <= 200 for row in output["top_5"])
        titles.extend(row["title"] for row in output["top_5"])
        if page < 4:
            result = runtime.call(SEARCH_NAME, {"snapshot_id": snapshot_id, "page": page + 1})
            assert result.status == ToolExecutionStatus.SUCCEEDED
    assert titles == [f"Fixture result {i}" for i in range(1, 21)]
    assert len(runtime.owner_calls) == len(runtime.requests) == 1
    assert runtime.owner_calls[0][2]["limit"] == 20
    if backend == "deepseek_api":
        assert json.loads(runtime.requests[0].content)["count"] == 20

    second_run = new_run_id()
    second_event = message_event("ordinary-search:other-session", session_id="other-session")
    runtime.disclose(runtime.fresh(run=second_run, event=second_event))
    denied = runtime.call(
        SEARCH_NAME, {"snapshot_id": snapshot_id, "page": 2}, runtime.fresh(run=second_run, event=second_event),
    )
    assert denied.status == ToolExecutionStatus.FAILED
    assert denied.error_code == "hub.search.snapshot_unavailable"
    assert denied.output is None
    assert len(runtime.owner_calls) == len(runtime.requests) == 1


def test_three_explicit_misses_stop_only_the_linked_search(ordinary_search):
    runtime = ordinary_search
    runtime.upstream.empty = True
    runtime.disclose()
    after_miss = {}
    for attempt, query in enumerate(("fixture one", "fixture two", "fixture three"), 1):
        result = runtime.call(SEARCH_NAME, {"query": query, **after_miss})
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.output["success"] is False
        pagination = result.output["pagination"]
        assert pagination["attempt"] == attempt
        assert pagination["has_next"] is False
        after_miss = {"after_miss": pagination["snapshot_id"]}
    stopped = runtime.call(SEARCH_NAME, {"query": "fixture four", **after_miss})
    assert stopped.status == ToolExecutionStatus.FAILED
    assert stopped.error_code == "hub.search.no_match"
    assert stopped.output is None and stopped.error_message
    assert len(runtime.owner_calls) == len(runtime.requests) == 3

    runtime.upstream.empty = False
    new_search = runtime.call(SEARCH_NAME, {"query": "different research objective"})
    assert new_search.status == ToolExecutionStatus.SUCCEEDED
    assert new_search.output["success"] is True
    assert new_search.output["pagination"]["attempt"] == 1


def test_long_search_links_do_not_hide_structured_pagination_from_the_model(ordinary_search):
    runtime = ordinary_search
    runtime.select("deepseek_api")
    runtime.upstream.rows = [{
        "title": f"Fixture long result {i}", "url": f"https://example.org/source-{i}/" + "研" * 7800,
        "summary": "来源摘要" * 100,
    } for i in range(1, 6)] + [{
        "title": "Next page result", "url": "https://example.org/next-page", "summary": "Next document excerpt",
    }]
    runtime.disclose()
    arguments = {"query": "fixture long paths"}
    result = runtime.call(SEARCH_NAME, arguments)
    assert result.status == ToolExecutionStatus.SUCCEEDED
    call = ToolCallItem(
        tool_name=SEARCH_NAME, arguments=arguments, provider_call_id=result.provider_call_id,
        tool_call_id=result.tool_call_id,
    )
    message, = tool_results_to_messages([call], [result])
    output = json.loads(message.content[0].text)["output"]
    pagination = output["pagination"]
    assert pagination["page"] == 1 and pagination["has_next"] is True
    rows = output["top_5"]
    assert len(rows) == 5 and any(row.get("url_omitted") for row in rows)
    for row, upstream_row in zip(rows, runtime.upstream.rows[:5], strict=True):
        assert row["title"] == upstream_row["title"]
        assert 100 <= len(row["body"]) <= 200
        assert row["href"] == (None if row.get("url_omitted") else upstream_row["url"])
    next_page = runtime.call(SEARCH_NAME, {"snapshot_id": pagination["snapshot_id"], "page": 2})
    assert next_page.status == ToolExecutionStatus.SUCCEEDED
    assert next_page.output["top_5"][0]["href"] == "https://example.org/next-page"
    assert len(runtime.owner_calls) == len(runtime.requests) == 1


def test_repeated_provider_failures_reach_the_agent_and_do_not_end_the_run(ordinary_search):
    search = ordinary_search
    search.select("deepseek_api")
    search.upstream.timeout = True

    def tool_step(call_id, tool_name, arguments):
        return ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(
            call_id=call_id, name=tool_name, arguments=arguments,
        ))])

    class CorrectingGateway(FakeGateway):
        def invoke(self, request, **kwargs):
            if len(self.requests) == 4:
                search.upstream.timeout = False
            return super().invoke(request, **kwargs)

    gateway = CorrectingGateway([
        tool_step("describe", "beichen_describe_capability", {"name": SEARCH_ID, "target_kind": "tool"}),
        tool_step("long", SEARCH_NAME, {"query": "x" * 129}),
        tool_step("timeout-a", SEARCH_NAME, {"query": "fixture timeout a"}),
        tool_step("timeout-b", SEARCH_NAME, {"query": "fixture timeout b"}),
        tool_step("corrected", SEARCH_NAME, {"query": "corrected source search"}),
        final_output("The main task completed after correcting the search."),
    ])
    recorder = AgentRecorder()
    runner = AgentRunner(
        prompt_manager=search.manager, gateway=gateway, recorder=recorder, capability_executor=search.executor,
        config=AgentConfig(max_consecutive_failed_tool_batches=3),
        allow_legacy_unprojected_input=True, allow_legacy_event_model_route=True,
    )
    runtime = BeichenHubRuntime(
        processor=runner, recorder=recorder, config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
    )
    runtime.start()
    try:
        submitted = runtime.submit_event(message_event("ordinary-search:runner-correction"))
        wait_until(lambda: runtime.get_run(submitted.run_id).status in {
            HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT,
        })
        run = runtime.get_run(submitted.run_id)
        assert run.status == HubRunStatus.COMPLETED, (run, recorder.errors)
        assert runtime.get_response(timeout=1).items[0].text == "The main task completed after correcting the search."
        assert len(gateway.requests) == 6
        for index, call_id, error_code in [
            (2, "long", "query_too_long"), (3, "timeout-a", "timeout"), (4, "timeout-b", "timeout"),
        ]:
            message = next(msg for msg in gateway.requests[index].input.messages if msg.tool_call_id == call_id)
            payload = json.loads(message.content[0].text)
            assert payload["status"] == "failed" and payload["output"] is None and payload["error"]
            assert payload["error_code"] == f"hub.search.{error_code}"
        repaired_message = next(
            msg for msg in gateway.requests[5].input.messages if msg.tool_call_id == "corrected"
        )
        assert json.loads(repaired_message.content[0].text)["output"]["success"] is True
        assert len(search.owner_calls) == 4
        assert len(search.requests) == 3
    finally:
        runtime.stop()
