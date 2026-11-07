from __future__ import annotations

import json
import threading
from pathlib import Path
from types import MappingProxyType
from typing import Any

import pytest

from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    JobRequest,
    ModelSpec,
    Operation,
)
from core.yichen_llm_workbench.providers import ProviderExecutionError
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.tool_package import (
    ToolArgumentValidationError,
    ToolPackageCompletionPredicate,
    ToolPackageManifest,
    ToolPackageRef,
    ToolPackageTool,
    package_tool_completion_satisfied,
    package_tool_declares_run_completion,
    tool_package_digest,
    validate_package_tool_arguments,
)
from core.yichen_llm_workbench.tool_package_resolver import (
    FileToolPackageResolver,
    HostToolPackageGateway,
)
from core.yichen_llm_workbench.toolchain import (
    TOOL_PROTOCOL_VERSION,
    TASK_COMPLETE_MARKER,
    TOOL_REQUEST_MARKER,
    BuiltinToolchain,
)


def _tool_request(call_id: str, tool: str, arguments: dict[str, Any]) -> dict[str, Any]:
    return {
        "data": {
            "text": (
                TOOL_REQUEST_MARKER
                + " "
                + json.dumps(
                    {
                        "protocol": TOOL_PROTOCOL_VERSION,
                        "type": "tool_request",
                        "call_id": call_id,
                        "tool": tool,
                        "arguments": arguments,
                    }
                )
            )
        },
        "artifacts": [],
        "usage": {"input_tokens": 1, "output_tokens": 2, "total_tokens": 3},
    }


def test_package_schema_accepts_nested_immutable_json_contract_views() -> None:
    tool = ToolPackageTool(
        name="managed_write",
        version="1.0",
        description="write one managed document",
        argument_schema={
            "type": "object",
            "properties": {
                "document": {
                    "type": "object",
                    "properties": {
                        "rows": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {"value": {"type": "integer"}},
                                "required": ["value"],
                                "additionalProperties": False,
                            },
                        }
                    },
                    "required": ["rows"],
                    "additionalProperties": False,
                }
            },
            "required": ["document"],
            "additionalProperties": False,
        },
        handler_ref="test.managed_write",
        host_operation="llm.workbench.tool_packages.call",
        max_calls_per_step=1,
        timeout_ms=1_000,
        max_result_bytes=1_024,
        required_capabilities=[],
    )
    arguments = MappingProxyType(
        {
            "document": MappingProxyType(
                {"rows": (MappingProxyType({"value": 13}),)}
            )
        }
    )

    normalized = validate_package_tool_arguments(tool, arguments)

    assert normalized == {"document": {"rows": [{"value": 13}]}}
    assert type(normalized) is dict
    assert type(normalized["document"]) is dict
    assert type(normalized["document"]["rows"]) is list


def _final(text: str) -> dict[str, Any]:
    return {
        "data": {
            "text": (
                TASK_COMPLETE_MARKER
                + " "
                + json.dumps(
                    {
                        "protocol": TOOL_PROTOCOL_VERSION,
                        "type": "task_complete",
                        "answer": text,
                    }
                )
            )
        },
        "artifacts": [],
        "usage": {"input_tokens": 2, "output_tokens": 3, "total_tokens": 5},
    }


class SequenceProvider:
    def __init__(self, outputs: list[dict[str, Any]]) -> None:
        self.outputs = list(outputs)
        self.requests: list[JobRequest] = []

    def execute(self, request: JobRequest, _model: ModelSpec) -> dict[str, Any]:
        self.requests.append(request)
        if not self.outputs:
            raise AssertionError("provider received too many calls")
        return self.outputs.pop(0)


class SearchService:
    def search(self, request: Any, *, cancelled: threading.Event) -> dict[str, Any]:
        assert not cancelled.is_set()
        return {
            "provider": "bing_rss",
            "query": request.query,
            "results": [],
            "truncated": False,
        }


def _model() -> ModelSpec:
    return ModelSpec(
        model_id="chat-model",
        provider_model="chat-model",
        operations={Operation.CHAT},
    )


def _ollama_channel() -> ChannelConfig:
    return ChannelConfig(
        channel_id="ollama",
        provider_id="ollama",
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:11434/api",
        auth_kind="none",
        models=[_model()],
    )


def _request(job_id: str = "package-run") -> JobRequest:
    return JobRequest(
        job_id=job_id,
        step_id="worker-1",
        channel_id="ollama",
        model_id="chat-model",
        operation=Operation.CHAT,
        required_capabilities=["resource_classification"],
        input={
            "messages": [{"role": "user", "content": "use the package tool"}],
        },
        parameters={
            "tool_budget": 4,
            "features": {"web_search": False},
        },
    )


class Stage1PackageGateway:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, dict[str, Any]]] = []

    def is_available(self, job_id: str) -> bool:
        return True

    def active_exposure_scopes(self, job_id: str) -> tuple[str, ...]:
        return ("resource.stage1.research",)

    def execute_package_tool(
        self,
        *,
        job_id: str,
        handler_ref: str,
        arguments: dict[str, Any],
        timeout_ms: int,
    ) -> dict[str, Any]:
        assert timeout_ms > 0
        self.calls.append((job_id, handler_ref, arguments))
        return {
            "tool": handler_ref,
            "disposition": "applied",
            "current_revision": 2,
            "receipt": None,
            "issues": [],
            "read_page": None,
        }


class PackageProvider:
    def __init__(self, manifests: tuple[ToolPackageManifest, ...]) -> None:
        self.manifests = manifests

    def resolve_tool_packages(
        self,
        job_id: str,
    ) -> tuple[ToolPackageManifest, ...]:
        return self.manifests


def _package_tool() -> ToolPackageTool:
    return ToolPackageTool(
        name="package_echo",
        version="1.0",
        description="Echo a package tool call.",
        argument_schema={
            "type": "object",
            "properties": {
                "base_revision": {"type": "integer", "minimum": 1},
                "action": {"type": "object"},
            },
            "required": ["base_revision", "action"],
            "additionalProperties": False,
        },
        handler_ref="resource.stage1.package_echo",
        host_operation="llm.workbench.tool_packages.call",
        max_calls_per_step=4,
        timeout_ms=5_000,
        max_result_bytes=4_096,
        required_capabilities=["resource_classification"],
        exposure_scope="resource.stage1.research",
    )


def _manifest() -> ToolPackageManifest:
    tool = _package_tool()
    manifest = ToolPackageManifest.model_construct(
        schema_id="yichen.llm_workbench.tool_package.v1",
        schema_version=1,
        package_id="resource_index.test",
        package_version=1,
        package_digest="0" * 64,
        owner_module="resource_index",
        tools=[tool],
    )
    return manifest.model_copy(
        update={"package_digest": tool_package_digest(manifest)}
    )


def test_tool_package_manifest_validates_digest_and_uniqueness() -> None:
    manifest = _manifest()
    assert manifest.package_digest == tool_package_digest(manifest)
    assert manifest.tools[0].completes_run_on_success is False

    terminal_unsigned = manifest.model_copy(
        update={
            "package_digest": "0" * 64,
            "tools": [
                manifest.tools[0].model_copy(
                    update={"completes_run_on_success": True}
                )
            ],
        }
    )
    terminal = terminal_unsigned.model_copy(
        update={"package_digest": tool_package_digest(terminal_unsigned)}
    )
    assert terminal.package_digest != manifest.package_digest
    assert ToolPackageManifest.model_validate(
        terminal.model_dump(mode="json")
    ).tools[0].completes_run_on_success is True

    invalid_marker = _package_tool().model_dump(mode="json")
    invalid_marker["completes_run_on_success"] = "true"
    with pytest.raises(ValueError):
        ToolPackageTool.model_validate(invalid_marker)

    bad_digest = _manifest().model_copy(update={"package_digest": "a" * 64})
    with pytest.raises(ValueError, match="digest"):
        ToolPackageManifest.model_validate(bad_digest.model_dump())

    duplicated = _manifest().model_copy(
        update={
            "tools": [
                _package_tool(),
                _package_tool().model_copy(update={"handler_ref": "resource.stage1.other"}),
            ]
        }
    )
    with pytest.raises(ValueError, match="unique names"):
        ToolPackageManifest.model_validate(
            duplicated.model_dump(),
        )


def test_completion_predicate_is_bounded_typed_and_uses_rfc6901() -> None:
    conditional = _package_tool().model_copy(
        update={
            "completes_run_on_success_when": ToolPackageCompletionPredicate(
                result_json_pointer="/receipts/0/final~1state",
                equals=True,
            )
        }
    )
    assert package_tool_declares_run_completion(conditional) is True
    assert package_tool_completion_satisfied(
        conditional,
        {"receipts": [{"final/state": True}]},
    ) is True
    assert package_tool_completion_satisfied(
        conditional,
        {"receipts": [{"final/state": False}]},
    ) is False
    assert package_tool_completion_satisfied(conditional, {"receipts": [{}]}) is False
    assert package_tool_completion_satisfied(
        conditional,
        {"receipts": [{"final/state": 1}]},
    ) is False

    for pointer in ["finalized", "/bad~2escape", "/" + "/".join(["x"] * 33)]:
        with pytest.raises(ValueError):
            ToolPackageCompletionPredicate(
                result_json_pointer=pointer,
                equals=True,
            )
    with pytest.raises(ValueError):
        ToolPackageCompletionPredicate(
            result_json_pointer="/" + ("x" * 257),
            equals=True,
        )
    with pytest.raises(ValueError, match="JSON scalar"):
        ToolPackageCompletionPredicate(
            result_json_pointer="/finalized",
            equals=[True],
        )
    with pytest.raises(ValueError, match="mutually exclusive"):
        ToolPackageTool.model_validate(
            _package_tool().model_dump(mode="json")
            | {
                "completes_run_on_success": True,
                "completes_run_on_success_when": {
                    "result_json_pointer": "/finalized",
                    "equals": True,
                },
            }
        )


def test_completion_metadata_is_absent_from_legacy_canonical_digests() -> None:
    root = Path(__file__).resolve().parents[2] / "tool_packages"
    expected = {
        root / "resource_index.stage1" / "versions" / "1" / "manifest.json": (
            1,
            "e7478392d20e42c0e1d333c2320469b14bf51390eb8b0ef7773418a9e2c5cfb6",
        ),
        root / "resource_index.stage2" / "versions" / "5" / "manifest.json": (
            5,
            "f2efd8932a2a3899ccfeb504d73f679fcce7ad7e8278efa4458fe6365a3d3d38",
        ),
    }
    for manifest_path, (version, digest) in expected.items():
        manifest = ToolPackageManifest.model_validate_json(
            manifest_path.read_text(encoding="utf-8")
        )
        assert manifest.package_version == version
        assert manifest.package_digest == digest == tool_package_digest(manifest)


def test_browser_manifest_accepts_tool_package_only_browser_capability() -> None:
    manifest_path = (
        Path(__file__).resolve().parents[2]
        / "tool_packages"
        / "browser.service"
        / "manifest.json"
    )
    manifest = ToolPackageManifest.model_validate_json(
        manifest_path.read_text(encoding="utf-8")
    )
    assert manifest.package_digest == (
        "04d3f1dfb4e48c86688438229d90d3fcc3751589bee16c5e605d31b9e504c80b"
    )
    assert len(manifest.tools) == 16
    assert all(
        tool.required_capabilities == ["browser_automation", "tool_calling"]
        for tool in manifest.tools
    )


def test_repository_stage1_manifest_is_v5_with_one_explicit_fact_sentinel() -> None:
    manifest_path = (
        Path(__file__).resolve().parents[2]
        / "tool_packages"
        / "resource_index.stage1"
        / "manifest.json"
    )
    manifest = ToolPackageManifest.model_validate_json(
        manifest_path.read_text(encoding="utf-8")
    )
    assert manifest.package_version == 5
    assert manifest.package_digest == (
        "a5abc394dbcd04fb5b6cc324e8be7661f812f4b953a7a2b5e56ff1434a6945b0"
    )
    submit = next(
        tool for tool in manifest.tools if tool.name == "resource_stage1_submit_fact_row"
    )
    hint = submit.exposure_planning_hint or ""
    assert "resource_stage1_submit_fact_row" in hint
    assert "缺失值和缺失来源都固定写“暂无”" in hint
    assert "仅修正所报错误格并重发完整行" in hint
    activation = submit.activation_instruction or ""
    assert '{"value":"暂无","dirty":2,"source":"暂无"}' in activation
    assert "不要写 JSON null" in activation
    assert all(
        tool.activation_instruction is None
        for tool in manifest.tools
        if tool.name != "resource_stage1_submit_fact_row"
    )
    cell_schema = submit.argument_schema["properties"]["cells"]["items"]
    assert "dirty=2（暂无）" in cell_schema["properties"]["value"]["description"]
    assert "0=确定，2=暂无，3=不确定" in (
        cell_schema["properties"]["dirty"]["description"]
    )
    assert "固定写字符串“暂无”" in cell_schema["properties"]["source"]["description"]


def test_stage1_current_and_frozen_v1_v2_v3_v4_manifests_resolve_by_exact_reference(
    tmp_path: Path,
) -> None:
    root = Path(__file__).resolve().parents[2] / "tool_packages"
    current = ToolPackageRef(
        package_id="resource_index.stage1",
        package_version=5,
        package_digest="a5abc394dbcd04fb5b6cc324e8be7661f812f4b953a7a2b5e56ff1434a6945b0",
    )
    legacy_v4 = ToolPackageRef(
        package_id="resource_index.stage1",
        package_version=4,
        package_digest="94b2e92b67525b2d512711d2f276d1432350c8ff1579456b2f3dbd83882cb636",
    )
    legacy_v3 = ToolPackageRef(
        package_id="resource_index.stage1",
        package_version=3,
        package_digest="f6f52c81010524d1886905dc96cc3384a09f7ce274a74920e4f9a4d446b2a1e5",
    )
    legacy_v2 = ToolPackageRef(
        package_id="resource_index.stage1",
        package_version=2,
        package_digest="ec9df8ad6815d98b4615b6d0024cfc548f32284a48ca7ec55c1de281d3fd6506",
    )
    legacy = ToolPackageRef(
        package_id="resource_index.stage1",
        package_version=1,
        package_digest="e7478392d20e42c0e1d333c2320469b14bf51390eb8b0ef7773418a9e2c5cfb6",
    )
    resolver = FileToolPackageResolver(root)
    resolved_current = resolver.resolve_tool_packages((current,))[0]
    resolved_legacy_v4 = resolver.resolve_tool_packages((legacy_v4,))[0]
    resolved_legacy_v3 = resolver.resolve_tool_packages((legacy_v3,))[0]
    resolved_legacy_v2 = resolver.resolve_tool_packages((legacy_v2,))[0]
    resolved_legacy = resolver.resolve_tool_packages((legacy,))[0]
    assert resolved_current.package_version == 5
    assert resolved_current.package_digest == current.package_digest
    assert resolved_legacy_v4.package_version == 4
    assert resolved_legacy_v4.package_digest == legacy_v4.package_digest
    assert resolved_legacy_v3.package_version == 3
    assert resolved_legacy_v3.package_digest == legacy_v3.package_digest
    assert resolved_legacy_v2.package_version == 2
    assert resolved_legacy_v2.package_digest == legacy_v2.package_digest
    assert resolved_legacy.package_version == 1
    assert resolved_legacy.package_digest == legacy.package_digest
    old_hint = next(
        tool.exposure_planning_hint
        for tool in resolved_legacy.tools
        if tool.name == "resource_stage1_submit_fact_row"
    )
    assert old_hint is not None and "合法格不要重复提交" in old_hint

    wrong = legacy.model_copy(update={"package_digest": "f" * 64})
    with pytest.raises(ValueError, match="frozen reference"):
        resolver.resolve_tool_packages((wrong,))

    isolated_package = tmp_path / "resource_index.stage1"
    isolated_legacy = isolated_package / "versions" / "1"
    isolated_legacy.mkdir(parents=True)
    (isolated_package / "manifest.json").write_text("{", encoding="utf-8")
    (isolated_legacy / "manifest.json").write_bytes(
        (root / "resource_index.stage1" / "versions" / "1" / "manifest.json")
        .read_bytes()
    )
    restored = FileToolPackageResolver(tmp_path).resolve_tool_packages((legacy,))[0]
    assert restored.package_digest == legacy.package_digest


def test_repository_stage2_manifest_exposes_only_current_node_business_tools() -> None:
    manifest_path = (
        Path(__file__).resolve().parents[2]
        / "tool_packages"
        / "resource_index.stage2"
        / "manifest.json"
    )
    manifest = ToolPackageManifest.model_validate_json(
        manifest_path.read_text(encoding="utf-8")
    )
    assert manifest.package_digest == (
        "3632df142cc0ea7d810041378e08bae332882da722dd81141feed49155337177"
    )
    assert manifest.package_version == 6
    assert [tool.name for tool in manifest.tools] == [
        "search_baidu_baike",
        "read_baidu_baike",
        "search_wikipedia",
        "read_wikipedia_page",
        "read_web_page_full",
        "submit_stage2_node_result",
    ]
    tools = {tool.name: tool for tool in manifest.tools}
    assert {
        name: tool.exposure_scope
        for name, tool in tools.items()
    } == {
        "search_baidu_baike": "resource.stage2.baidu_baike",
        "read_baidu_baike": "resource.stage2.baidu_baike",
        "search_wikipedia": "resource.stage2.encyclopedia",
        "read_wikipedia_page": "resource.stage2.encyclopedia",
        "read_web_page_full": "resource.stage2.full_page",
        "submit_stage2_node_result": "resource.stage2",
    }
    assert all(
        tool.required_capabilities == ["resource_classification"]
        and tool.host_operation == "llm.workbench.tool_packages.call"
        for tool in manifest.tools
    )
    full_page = tools["read_web_page_full"]
    assert full_page.argument_schema == {
        "type": "object",
        "properties": {
            "url": {
                "type": "string",
                "minLength": 8,
                "maxLength": 8192,
                "pattern": r"^https?://\S+$",
            }
        },
        "required": ["url"],
        "additionalProperties": False,
    }
    submit = manifest.tools[-1]
    assert submit.version == "2.0"
    assert submit.completes_run_on_success is False
    assert submit.completes_run_on_success_when == ToolPackageCompletionPredicate(
        result_json_pointer="/accepted", equals=True
    )
    values_schema = submit.argument_schema["properties"]["fields"]["items"]["properties"]["values"]
    assert values_schema["minItems"] == 1
    assert '["暂无"]' in (submit.activation_instruction or "")
    assert "issues.path" in (submit.exposure_planning_hint or "")
    assert "issues.message" in (submit.exposure_planning_hint or "")
    assert "issues 中的 field_id" not in (submit.exposure_planning_hint or "")
    assert "revision" not in json.dumps(submit.argument_schema, sort_keys=True)
    assert "finalize" not in (submit.exposure_planning_hint or "")


def test_repository_stage3_manifest_is_real_bounded_and_host_authorized() -> None:
    manifest_path = (
        Path(__file__).resolve().parents[2]
        / "tool_packages"
        / "resource_index.stage3"
        / "manifest.json"
    )
    manifest = ToolPackageManifest.model_validate_json(
        manifest_path.read_text(encoding="utf-8")
    )
    assert manifest.package_id == "resource_index.stage3"
    assert manifest.package_version == 3
    assert manifest.package_digest == (
        "772681cdb193cb27112686d40cbb4083197083b595ecf11922dfda856e2bb79f"
    )
    assert [tool.name for tool in manifest.tools] == [
        "resource_stage3_read",
        "resource_stage3_write",
    ]
    assert all(
        tool.required_capabilities == ["resource_stage3_knowledge"]
        and tool.host_operation == "llm.workbench.tool_packages.call"
        and tool.exposure_scope == "resource.stage3"
        for tool in manifest.tools
    )
    read_schema = json.dumps(manifest.tools[0].argument_schema, sort_keys=True)
    assert "read_bound_ocr_summary" in read_schema
    assert "read_bound_ocr_text_page" in read_schema
    assert "engine_id" not in read_schema
    assert "model_path" not in read_schema
    assert "absolute_path" not in read_schema
    for tool in manifest.tools:
        hint = tool.exposure_planning_hint or ""
        assert "upsert_semantic_records" in hint
        assert "upsert_verification_records" in hint
        assert "finalize" in hint
        assert "revision" not in hint
    write_schema = json.dumps(manifest.tools[1].argument_schema, sort_keys=True)
    for host_field in ["base_revision", "operation_id", "receipt"]:
        assert host_field not in read_schema
        assert host_field not in write_schema
    read, write = manifest.tools
    assert package_tool_declares_run_completion(read) is False
    assert write.completes_run_on_success is False
    assert write.completes_run_on_success_when == ToolPackageCompletionPredicate(
        result_json_pointer="/finalized",
        equals=True,
    )
    assert package_tool_completion_satisfied(write, {"finalized": False}) is False
    assert package_tool_completion_satisfied(write, {"finalized": True}) is True


def test_stage3_current_and_frozen_v1_v2_manifests_resolve_by_exact_reference(
    tmp_path: Path,
) -> None:
    root = Path(__file__).resolve().parents[2] / "tool_packages"
    current = ToolPackageRef(
        package_id="resource_index.stage3",
        package_version=3,
        package_digest="772681cdb193cb27112686d40cbb4083197083b595ecf11922dfda856e2bb79f",
    )
    legacy_v2 = ToolPackageRef(
        package_id="resource_index.stage3",
        package_version=2,
        package_digest="7fa1e2128392337f7f8b63df0e3a616b00dafef7d61f514ee1a1cf939299a18c",
    )
    legacy = ToolPackageRef(
        package_id="resource_index.stage3",
        package_version=1,
        package_digest="164b2a126c481412f09211da32428990b8f19ae8fb34512afb5855a435f37fb6",
    )
    resolver = FileToolPackageResolver(root)
    resolved_current = resolver.resolve_tool_packages((current,))[0]
    resolved_legacy_v2 = resolver.resolve_tool_packages((legacy_v2,))[0]
    resolved_legacy = resolver.resolve_tool_packages((legacy,))[0]
    assert resolved_current.package_version == 3
    assert resolved_current.package_digest == current.package_digest
    assert resolved_legacy_v2.package_version == 2
    assert resolved_legacy_v2.package_digest == legacy_v2.package_digest
    assert resolved_legacy.package_version == 1
    assert resolved_legacy.package_digest == legacy.package_digest
    assert all(
        not package_tool_declares_run_completion(tool)
        for tool in resolved_legacy.tools
    )

    wrong = legacy.model_copy(update={"package_digest": "f" * 64})
    with pytest.raises(ValueError, match="frozen reference"):
        resolver.resolve_tool_packages((wrong,))

    isolated_package = tmp_path / "resource_index.stage3"
    isolated_legacy = isolated_package / "versions" / "1"
    isolated_legacy.mkdir(parents=True)
    (isolated_package / "manifest.json").write_text("{", encoding="utf-8")
    (isolated_legacy / "manifest.json").write_bytes(
        (root / "resource_index.stage3" / "versions" / "1" / "manifest.json")
        .read_bytes()
    )
    restored = FileToolPackageResolver(tmp_path).resolve_tool_packages((legacy,))[0]
    assert restored.package_digest == legacy.package_digest


def test_stage1_host_timeout_replays_only_the_exact_idempotent_call_once() -> None:
    class _TimeoutThenSuccessGateway:
        def __init__(self) -> None:
            self.calls: list[dict[str, Any]] = []

        def request(self, **request: Any) -> dict[str, Any]:
            self.calls.append(request)
            if len(self.calls) == 1:
                raise SidecarHostGatewayError("sidecar.host_request_timed_out")
            return {"disposition": "replayed", "current_revision": 4}

    host = _TimeoutThenSuccessGateway()
    gateway = HostToolPackageGateway(host)  # type: ignore[arg-type]
    assert gateway.bind_run_if_absent(
        job_id="stage1-exact-replay",
        parent_request_id="parent-1",
        protected_context={"binding": "opaque"},
        exposure_scopes=("resource.stage1.verification",),
    )

    result = gateway.execute_package_tool(
        job_id="stage1-exact-replay",
        handler_ref="resource.stage1.verification_write",
        arguments={"base_revision": 3, "action": {"kind": "finalize"}},
        timeout_ms=30_000,
    )

    assert result["disposition"] == "replayed"
    assert len(host.calls) == 2


def test_stage3_host_timeout_replays_the_exact_business_call_once() -> None:
    class _TimeoutThenSuccessGateway:
        def __init__(self) -> None:
            self.calls: list[dict[str, Any]] = []

        def request(self, **request: Any) -> dict[str, Any]:
            self.calls.append(request)
            if len(self.calls) == 1:
                raise SidecarHostGatewayError("sidecar.host_request_timed_out")
            return {"accepted": True, "disposition": "finalized", "finalized": True}

    host = _TimeoutThenSuccessGateway()
    gateway = HostToolPackageGateway(host)  # type: ignore[arg-type]
    assert gateway.bind_run_if_absent(
        job_id="stage3-exact-replay",
        parent_request_id="parent-1",
        protected_context={"binding": "opaque"},
        exposure_scopes=("resource.stage3",),
    )
    arguments = {"kind": "finalize"}
    result = gateway.execute_package_tool(
        job_id="stage3-exact-replay",
        handler_ref="resource.stage3.resource_stage3_write",
        arguments=arguments,
        timeout_ms=30_000,
    )
    assert result["finalized"] is True
    assert len(host.calls) == 2
    assert host.calls[0]["payload"]["arguments"] == arguments
    assert host.calls[1]["payload"]["arguments"] == arguments
    assert host.calls[0]["payload"] == host.calls[1]["payload"]
    assert host.calls[1]["timeout_seconds"] <= host.calls[0]["timeout_seconds"]


def test_non_stage1_host_timeout_is_not_implicitly_replayed() -> None:
    class _TimeoutGateway:
        def __init__(self) -> None:
            self.calls = 0

        def request(self, **request: Any) -> dict[str, Any]:
            del request
            self.calls += 1
            raise SidecarHostGatewayError("sidecar.host_request_timed_out")

    host = _TimeoutGateway()
    gateway = HostToolPackageGateway(host)  # type: ignore[arg-type]
    assert gateway.bind_run_if_absent(
        job_id="generic-no-replay",
        parent_request_id="parent-2",
        protected_context={},
        exposure_scopes=("test",),
    )

    with pytest.raises(ProviderExecutionError) as raised:
        gateway.execute_package_tool(
            job_id="generic-no-replay",
            handler_ref="test.non_idempotent_write",
            arguments={"value": "x"},
            timeout_ms=30_000,
        )

    assert raised.value.code == "llm.tool_package_host_timeout"
    assert host.calls == 1


def test_non_resource_package_correctable_failure_continues_same_session(
    tmp_path: Path,
) -> None:
    tool = ToolPackageTool(
        name="correctable_package_tool",
        version="1.0",
        description="Apply one value through a correctable package contract.",
        argument_schema={
            "type": "object",
            "properties": {"value": {"type": "string"}},
            "required": ["value"],
            "additionalProperties": False,
        },
        handler_ref="example.correctable.apply",
        host_operation="llm.workbench.tool_packages.call",
        max_calls_per_step=2,
        timeout_ms=5_000,
        max_result_bytes=4_096,
        required_capabilities=[],
        exposure_scope="example.correctable",
        completes_run_on_success=True,
    )
    unsigned = ToolPackageManifest.model_construct(
        schema_id="yichen.llm_workbench.tool_package.v1",
        schema_version=1,
        package_id="example.correctable",
        package_version=1,
        package_digest="0" * 64,
        owner_module="example",
        tools=[tool],
    )
    manifest = unsigned.model_copy(
        update={"package_digest": tool_package_digest(unsigned)}
    )
    package_root = tmp_path / manifest.package_id
    package_root.mkdir(parents=True)
    (package_root / "manifest.json").write_text(
        json.dumps(manifest.model_dump(mode="json")), encoding="utf-8"
    )

    class _CorrectableGateway:
        def __init__(self) -> None:
            self.calls = 0

        def is_available(self, job_id: str) -> bool:
            del job_id
            return True

        def active_exposure_scopes(self, job_id: str) -> tuple[str, ...]:
            del job_id
            return ("example.correctable",)

        def execute_package_tool(self, **call: Any) -> dict[str, Any]:
            del call
            self.calls += 1
            if self.calls == 1:
                return {
                    "disposition": "validation_failed",
                    "current_revision": 1,
                    "issues": [
                        {
                            "code": "value_mismatch",
                            "message": "use fixed",
                            "path": "value",
                            "blocking_component": "value",
                            "expected_value": "fixed",
                            "repair_hint_code": "use_expected_value",
                        }
                    ],
                }
            return {
                "disposition": "applied",
                "current_revision": 2,
                "issues": [],
            }

    gateway = _CorrectableGateway()
    toolchain = BuiltinToolchain(
        SearchService(),  # type: ignore[arg-type]
        tool_package_resolver=FileToolPackageResolver(tmp_path),
        package_host_gateways={"llm.workbench.tool_packages.call": gateway},
    )
    provider = SequenceProvider(
        [
            _tool_request(
                "wrong", "correctable_package_tool", {"value": "wrong"}
            ),
            _tool_request(
                "fixed", "correctable_package_tool", {"value": "fixed"}
            ),
        ]
    )
    request = _request("generic-package-recovery").model_copy(
        update={
            "required_capabilities": [],
            "input": {
                **_request().input,
                "tool_packages": [
                    ToolPackageRef(
                        package_id=manifest.package_id,
                        package_version=manifest.package_version,
                        package_digest=manifest.package_digest,
                    ).model_dump(mode="json")
                ],
            },
            "parameters": {
                **_request().parameters,
                "protocol": TOOL_PROTOCOL_VERSION,
            },
        }
    )

    output = toolchain.execute(
        provider,
        request,
        _model(),
        _ollama_channel(),
        threading.Event(),
    )

    assert output["data"]["tool_result"] == {
        "disposition": "applied",
        "current_revision": 2,
        "issues": [],
    }
    assert output["protocol"]["terminal_reason"] == "tool_success"
    assert output["protocol"]["terminal_tool"] == "correctable_package_tool"
    assert gateway.calls == 2
    assert len(provider.requests) == 2
    correction = next(
        str(message["content"])
        for message in provider.requests[1].input["messages"]
        if str(message.get("content", "")).startswith(
            "TOOL_EXECUTION_CORRECTION "
        )
    )
    assert '"tool":"correctable_package_tool"' in correction


def test_non_resource_finalize_validation_failure_does_not_finalize_session(
    tmp_path: Path,
) -> None:
    tool = ToolPackageTool(
        name="generic_finalize_tool",
        version="1.0",
        description="Finalize one generic package transaction.",
        argument_schema={
            "type": "object",
            "properties": {
                "action": {
                    "type": "object",
                    "properties": {"kind": {"const": "finalize"}},
                    "required": ["kind"],
                    "additionalProperties": False,
                }
            },
            "required": ["action"],
            "additionalProperties": False,
        },
        handler_ref="example.finalize.apply",
        host_operation="llm.workbench.tool_packages.call",
        max_calls_per_step=2,
        timeout_ms=5_000,
        max_result_bytes=4_096,
        required_capabilities=[],
        exposure_scope="example.finalize",
    )
    unsigned = ToolPackageManifest.model_construct(
        schema_id="yichen.llm_workbench.tool_package.v1",
        schema_version=1,
        package_id="example.finalize",
        package_version=1,
        package_digest="0" * 64,
        owner_module="example",
        tools=[tool],
    )
    manifest = unsigned.model_copy(
        update={"package_digest": tool_package_digest(unsigned)}
    )
    package_root = tmp_path / manifest.package_id
    package_root.mkdir(parents=True)
    (package_root / "manifest.json").write_text(
        json.dumps(manifest.model_dump(mode="json")), encoding="utf-8"
    )

    class _FinalizeGateway:
        def __init__(self) -> None:
            self.calls = 0

        def is_available(self, job_id: str) -> bool:
            del job_id
            return True

        def active_exposure_scopes(self, job_id: str) -> tuple[str, ...]:
            del job_id
            return ("example.finalize",)

        def execute_package_tool(self, **call: Any) -> dict[str, Any]:
            del call
            self.calls += 1
            if self.calls == 1:
                return {
                    "disposition": "validation_failed",
                    "current_revision": 1,
                    "issues": [{"code": "finalize_not_ready"}],
                }
            return {
                "disposition": "applied",
                "current_revision": 2,
                "issues": [],
            }

    gateway = _FinalizeGateway()
    provider = SequenceProvider(
        [
            _tool_request(
                "generic-finalize-1",
                "generic_finalize_tool",
                {"action": {"kind": "finalize"}},
            ),
            _final("premature"),
            _tool_request(
                "generic-finalize-2",
                "generic_finalize_tool",
                {"action": {"kind": "finalize"}},
            ),
            _final("done"),
        ]
    )
    request = _request("generic-finalize-recovery").model_copy(
        update={
            "required_capabilities": [],
            "input": {
                **_request().input,
                "tool_packages": [
                    ToolPackageRef(
                        package_id=manifest.package_id,
                        package_version=manifest.package_version,
                        package_digest=manifest.package_digest,
                    ).model_dump(mode="json")
                ],
            },
            "parameters": {
                **_request().parameters,
                "protocol": TOOL_PROTOCOL_VERSION,
            },
        }
    )

    output = BuiltinToolchain(
        SearchService(),  # type: ignore[arg-type]
        tool_package_resolver=FileToolPackageResolver(tmp_path),
        package_host_gateways={"llm.workbench.tool_packages.call": gateway},
    ).execute(
        provider,
        request,
        _model(),
        _ollama_channel(),
        threading.Event(),
    )

    assert output["data"]["text"] == "done"
    assert gateway.calls == 2
    assert any(
        "action.kind=finalize" in str(message.get("content", ""))
        for message in provider.requests[2].input["messages"]
    )


def test_toolchain_injects_package_tools_and_routes_through_host_gateway() -> None:
    manifest = _manifest()
    gateway = Stage1PackageGateway()
    package_root = Path(manifest.package_id)
    package_root.mkdir(parents=True, exist_ok=True)
    (package_root / "manifest.json").write_text(
        json.dumps(manifest.model_dump(mode="json"), ensure_ascii=False),
        encoding="utf-8",
    )
    provider = SequenceProvider(
        [
            _tool_request(
                "package-call-1",
                "package_echo",
                {"base_revision": 1, "action": {"kind": "context"}},
            ),
            _final("done"),
        ]
    )
    toolchain = BuiltinToolchain(
        SearchService(),  # type: ignore[arg-type]
        tool_package_resolver=FileToolPackageResolver("."),
        package_host_gateways={"llm.workbench.tool_packages.call": gateway},
    )
    request = _request().model_copy(
        update={
            "required_capabilities": ["resource_classification"],
            "input": {
                **_request().input,
                "tool_packages": [
                    ToolPackageRef(
                        package_id=manifest.package_id,
                        package_version=manifest.package_version,
                        package_digest=manifest.package_digest,
                    ).model_dump(mode="json")
                ],
            },
        }
    )

    output = toolchain.execute(
        provider,
        request,
        _model(),
        _ollama_channel(),
        threading.Event(),
    )

    assert output["data"]["text"] == "done"
    assert gateway.calls == [
        (
            "package-run",
            "resource.stage1.package_echo",
            {"base_revision": 1, "action": {"kind": "context"}},
        )
    ]
    prompt = "\n".join(
        str(message["content"])
        for message in provider.requests[0].input["messages"]
    )
    assert "PACKAGE_TOOLS" in prompt
    assert "package_echo" in prompt
    assert "resource.stage1.package_echo" in prompt


def test_package_tool_argument_error_reports_the_most_specific_field() -> None:
    tool = ToolPackageTool(
        name="wrapped_write",
        version="1.0",
        description="write wrapped rows",
        argument_schema={
            "type": "object",
            "properties": {
                "action": {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": {
                                "kind": {"const": "upsert"},
                                "candidates": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "local_key": {"type": "string"},
                                            "candidate_value": {"type": "object"},
                                        },
                                        "required": ["local_key", "candidate_value"],
                                        "additionalProperties": False,
                                    },
                                },
                            },
                            "required": ["kind", "candidates"],
                            "additionalProperties": False,
                        }
                    ]
                }
            },
            "required": ["action"],
            "additionalProperties": False,
        },
        handler_ref="test.wrapped_write",
        host_operation="llm.workbench.tool_packages.call",
        max_calls_per_step=1,
        timeout_ms=1_000,
        max_result_bytes=1_024,
        required_capabilities=["resource_classification"],
        exposure_scope="test",
    )

    with pytest.raises(ToolArgumentValidationError) as raised:
        validate_package_tool_arguments(
            tool,
            {
                "action": {
                    "kind": "upsert",
                    "candidates": [{"candidate_value": {"target_kind": "package"}}],
                }
            },
        )

    message = str(raised.value)
    assert "'local_key' is a required property" in message
    assert "$.action.candidates.0" in message
    assert raised.value.reason_code == "schema.required"
    assert raised.value.validator == "required"
    assert raised.value.schema_path.startswith("$/")


def test_package_tool_argument_error_uses_matching_kind_branch() -> None:
    tool = ToolPackageTool(
        name="verification_write",
        version="1.0",
        description="write verification",
        argument_schema={
            "type": "object",
            "properties": {
                "action": {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": {
                                "kind": {"const": "upsert_identity_verification"}
                            },
                            "required": ["kind"],
                            "additionalProperties": False,
                        },
                        {
                            "type": "object",
                            "properties": {
                                "kind": {"const": "upsert_classification_verification"},
                                "state": {"enum": ["confirmed", "needs_review"]},
                                "suggested_classification_id": {
                                    "type": ["string", "null"]
                                },
                            },
                            "required": [
                                "kind",
                                "state",
                                "suggested_classification_id",
                            ],
                            "additionalProperties": False,
                            "allOf": [
                                {
                                    "if": {
                                        "properties": {"state": {"const": "confirmed"}}
                                    },
                                    "then": {
                                        "properties": {
                                            "suggested_classification_id": {"type": "null"}
                                        }
                                    },
                                }
                            ],
                        },
                    ]
                }
            },
            "required": ["action"],
            "additionalProperties": False,
        },
        handler_ref="test.verification_write",
        host_operation="llm.workbench.tool_packages.call",
        max_calls_per_step=1,
        timeout_ms=1_000,
        max_result_bytes=1_024,
        required_capabilities=["resource_classification"],
        exposure_scope="test",
    )

    with pytest.raises(ToolArgumentValidationError) as raised:
        validate_package_tool_arguments(
            tool,
            {
                "action": {
                    "kind": "upsert_classification_verification",
                    "state": "confirmed",
                    "suggested_classification_id": "resource.image",
                }
            },
        )

    message = str(raised.value)
    assert "$.action.suggested_classification_id" in message
    assert "upsert_identity_verification" not in message
    assert raised.value.reason_code == "schema.type"
    assert raised.value.validator == "type"
    assert raised.value.schema_path.endswith(
        "/then/properties/suggested_classification_id/type"
    )


def test_stage1_union_error_prefers_array_min_items_over_sentinel_branch() -> None:
    manifest_path = (
        Path(__file__).resolve().parents[2]
        / "tool_packages"
        / "resource_index.stage1"
        / "manifest.json"
    )
    manifest = ToolPackageManifest.model_validate_json(
        manifest_path.read_text(encoding="utf-8")
    )
    tool = next(
        item
        for item in manifest.tools
        if item.name == "resource_stage1_submit_fact_row"
    )

    with pytest.raises(ToolArgumentValidationError) as raised:
        validate_package_tool_arguments(
            tool,
            {
                "cells": [
                    {
                        "field_id": "identity.edition_or_version",
                        "value": "暂无",
                        "dirty": 2,
                        "source": [],
                    }
                ],
                "classification": {
                    "value": "resource.document",
                    "dirty": 3,
                    "source": "LLM",
                },
            },
        )

    assert raised.value.validator == "min_items"
    assert raised.value.reason_code == "schema.min_items"
    assert raised.value.instance_path == "$.cells.0.source"
    assert raised.value.actual_type == "array"
    assert raised.value.expected_rule == "array must contain at least 1 item(s)"
    assert raised.value.schema_path.endswith("/anyOf/2/minItems")


def test_stage3_cursor_error_reports_the_current_string_contract() -> None:
    manifest_path = (
        Path(__file__).resolve().parents[2]
        / "tool_packages"
        / "resource_index.stage3"
        / "manifest.json"
    )
    manifest = ToolPackageManifest.model_validate_json(
        manifest_path.read_text(encoding="utf-8")
    )
    tool = next(item for item in manifest.tools if item.name == "resource_stage3_read")

    with pytest.raises(ToolArgumentValidationError) as raised:
        validate_package_tool_arguments(
            tool,
            {
                "kind": "read_artifact_page",
                "cursor": 1,
                "page_size": 8,
            },
        )

    assert raised.value.validator == "type"
    assert raised.value.reason_code == "schema.type"
    assert raised.value.instance_path == "$.cursor"
    assert raised.value.actual_type == "integer"
    assert raised.value.expected_rule == "must be a string"
    assert raised.value.schema_path.endswith("/properties/cursor/type")
