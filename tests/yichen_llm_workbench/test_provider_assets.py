from __future__ import annotations

import base64
import hashlib
import json
from pathlib import Path

import httpx
import pytest

from core.yichen_llm_workbench import providers as providers_module
from core.yichen_llm_workbench.assets import WorkbenchAssetManager
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    JobRequest,
    ModelSpec,
    Operation,
    RuntimeConfig,
)
from core.yichen_llm_workbench.providers import ProviderClient, ProviderExecutionError


PNG_BYTES = b"\x89PNG\r\n\x1a\n" + b"provider-image"
PDF_BYTES = b"%PDF-1.7\nprovider-file"
MP4_BYTES = b"\x00\x00\x00\x18ftypisom" + b"provider-video"


def _binding(
    *,
    asset_id: str,
    kind: str,
    mime_type: str,
    display_name: str,
    data: bytes,
    path: Path,
) -> tuple[dict[str, object], dict[str, object]]:
    digest = hashlib.sha256(data).hexdigest()
    handle_id = f"handle-{asset_id}"
    return (
        {
            "asset_id": asset_id,
            "handle": {
                "handle_id": handle_id,
                "kind": kind,
                "mime_type": mime_type,
                "display_name": display_name,
                "size_bytes": len(data),
                "sha256": digest,
                "expires_at_unix_ms": 1_800_000_000_000,
            },
        },
        {
            "asset_id": asset_id,
            "handle_id": handle_id,
            "kind": kind,
            "mime_type": mime_type,
            "display_name": display_name,
            "size_bytes": len(data),
            "sha256": digest,
            "sandbox_path": str(path),
        },
    )


def _execute_image_generation(
    manager: WorkbenchAssetManager,
    handler: object,
) -> dict[str, object]:
    model = ModelSpec(
        model_id="generator",
        provider_model="generator-test",
        operations={Operation.IMAGE_GENERATION},
    )
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        channel_role="image_generation",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[model],
    )
    request = JobRequest.model_validate(
        {
            "job_id": "job-generate",
            "step_id": "step-generate",
            "channel_id": "openai",
            "model_id": "generator",
            "operation": "image_generation",
            "input": {"prompt": "generate a precise sample"},
            "parameters": {},
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),  # type: ignore[arg-type]
        asset_manager=manager,
    )
    try:
        return client.execute(request, model)
    finally:
        client.close()


def test_responses_adapter_resolves_image_and_file_refs_without_public_paths(
    tmp_path: Path,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    image_path = manager.input_root / "image.png"
    file_path = manager.input_root / "document.pdf"
    image_path.write_bytes(PNG_BYTES)
    file_path.write_bytes(PDF_BYTES)
    image_binding, image_resolved = _binding(
        asset_id="image-1",
        kind="image",
        mime_type="image/png",
        display_name="image.png",
        data=PNG_BYTES,
        path=image_path,
    )
    file_binding, file_resolved = _binding(
        asset_id="file-1",
        kind="file",
        mime_type="application/pdf",
        display_name="document.pdf",
        data=PDF_BYTES,
        path=file_path,
    )
    request = JobRequest.model_validate(
        {
            "job_id": "job-assets",
            "step_id": "step-assets",
            "channel_id": "openai",
            "model_id": "vision",
            "operation": "chat",
            "input": {
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "text", "text": "inspect"},
                            {"type": "asset_ref", "asset_id": "image-1"},
                            {"type": "asset_ref", "asset_id": "file-1"},
                        ],
                    }
                ],
                "asset_bindings": [image_binding, file_binding],
                "_resolved_asset_bindings": [image_resolved, file_resolved],
            },
            "parameters": {},
        },
        context={"allow_resolved_assets": True},
    )
    assert request.required_capabilities == ["file_input", "vision_input"]

    def handler(http_request: httpx.Request) -> httpx.Response:
        payload = json.loads(http_request.content)
        parts = payload["input"][0]["content"]
        assert parts[0] == {"type": "input_text", "text": "inspect"}
        assert parts[1]["type"] == "input_image"
        assert parts[1]["image_url"].startswith("data:image/png;base64,")
        assert parts[2]["type"] == "input_file"
        assert parts[2]["filename"] == "document.pdf"
        assert parts[2]["file_data"].startswith("data:application/pdf;base64,")
        assert "sandbox_path" not in json.dumps(payload)
        return httpx.Response(
            200,
            json={
                "id": "response-1",
                "status": "completed",
                "output_text": "done",
                "output": [],
            },
        )

    model = ModelSpec(
        model_id="vision",
        provider_model="gpt-test",
        operations={Operation.CHAT},
        capabilities={"vision_input", "file_input"},
    )
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[model],
        options={"api_variant": "responses"},
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
        asset_manager=manager,
    )
    client.bind_asset_context(request)
    try:
        result = client.execute(request, model)
    finally:
        client.close()
    assert result["data"]["text"] == "done"


def test_native_ollama_maps_image_asset_ref_to_images_array(
    tmp_path: Path,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    image_path = manager.input_root / "image.png"
    image_path.write_bytes(PNG_BYTES)
    binding, resolved_binding = _binding(
        asset_id="image-1",
        kind="image",
        mime_type="image/png",
        display_name="image.png",
        data=PNG_BYTES,
        path=image_path,
    )
    request = JobRequest.model_validate(
        {
            "job_id": "job-ollama-vision",
            "step_id": "step-ollama-vision",
            "channel_id": "ollama",
            "model_id": "vision",
            "operation": "chat",
            "input": {
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "text", "text": "inspect"},
                            {"type": "asset_ref", "asset_id": "image-1"},
                        ],
                    }
                ],
                "asset_bindings": [binding],
                "_resolved_asset_bindings": [resolved_binding],
            },
            "parameters": {},
        },
        context={"allow_resolved_assets": True},
    )
    model = ModelSpec(
        model_id="vision",
        provider_model="llava-test",
        operations={Operation.CHAT},
        capabilities={"vision_input"},
    )
    channel = ChannelConfig(
        channel_id="ollama",
        provider_id="ollama",
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:11434/api",
        auth_kind="none",
        models=[model],
        options={"api_variant": "native"},
    )

    def handler(http_request: httpx.Request) -> httpx.Response:
        if http_request.url.path == "/api/generate":
            return httpx.Response(200, json={}, request=http_request)
        assert http_request.url.path == "/api/chat"
        payload = json.loads(http_request.content)
        assert payload["messages"] == [
            {
                "role": "user",
                "content": "inspect",
                "images": [base64.b64encode(PNG_BYTES).decode("ascii")],
            }
        ]
        assert "image_url" not in json.dumps(payload)
        return httpx.Response(
            200,
            content=b'{"message":{"role":"assistant","content":"done"},"done":true}\n',
            headers={"content-type": "application/x-ndjson"},
            request=http_request,
        )

    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
        asset_manager=manager,
    )
    client.bind_asset_context(request)
    try:
        result = client.execute(request, model)
    finally:
        client.close()
    assert result["data"]["text"] == "done"


def test_native_ollama_stream_preserves_structured_provider_errors() -> None:
    channel = ChannelConfig(
        channel_id="ollama",
        provider_id="ollama",
        adapter="ollama",
        enabled=False,
        base_url="http://127.0.0.1:11434/api",
        auth_kind="none",
        options={"api_variant": "native"},
    )

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            400,
            json={"error": "invalid image"},
            request=request,
        )

    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderExecutionError) as captured:
            client._request_ollama_stream("chat", {})
    finally:
        client.close()
    assert captured.value.code == "llm.provider_request_failed"
    assert captured.value.message == "invalid image"


@pytest.mark.parametrize(
    ("operation", "channel_role", "path", "mime_type", "data"),
    [
        (Operation.IMAGE_GENERATION, "image_generation", "/v1/images/generations", "image/png", PNG_BYTES),
        (Operation.VIDEO_GENERATION, "video_generation", "/v1/videos/generations", "video/mp4", MP4_BYTES),
    ],
)
def test_media_generation_stages_private_artifacts_before_poll(
    tmp_path: Path,
    operation: Operation,
    channel_role: str,
    path: str,
    mime_type: str,
    data: bytes,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")

    def handler(http_request: httpx.Request) -> httpx.Response:
        assert http_request.url.path == path
        return httpx.Response(
            200,
            json={
                "id": "provider-result-1",
                "status": "completed",
                "data": [
                    {
                        "b64_json": base64.b64encode(data).decode("ascii"),
                        "mime_type": mime_type,
                        "display_name": "generated.png" if operation is Operation.IMAGE_GENERATION else "generated.mp4",
                    }
                ],
            },
        )

    model = ModelSpec(
        model_id="generator",
        provider_model="generator-test",
        operations={operation},
    )
    channel = ChannelConfig(
        channel_id="openai",
        provider_id="openai",
        adapter="openai",
        channel_role=channel_role,
        enabled=True,
        base_url="https://api.openai.com/v1",
        auth_kind="bearer",
        api_key="sk-test",
        models=[model],
    )
    request = JobRequest.model_validate(
        {
            "job_id": "job-generate",
            "step_id": "step-generate",
            "channel_id": "openai",
            "model_id": "generator",
            "operation": operation.value,
            "input": {"prompt": "generate a precise sample"},
            "parameters": {},
        }
    )
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
        asset_manager=manager,
    )
    try:
        result = client.execute(request, model)
    finally:
        client.close()

    assert result["artifacts"] == []
    assert "url" not in json.dumps(result)
    assert len(result["_resolved_artifacts"]) == 1
    artifact = result["_resolved_artifacts"][0]
    staged_path = Path(artifact["sandbox_path"])
    assert staged_path.is_relative_to(manager.output_root)
    assert staged_path.read_bytes() == data


@pytest.mark.parametrize("poll_error", [False, True])
def test_glm_async_video_uses_one_submit_and_only_polls_that_job(tmp_path, poll_error):
    model = ModelSpec(model_id="video", provider_model="glm-video-fixture", operations={Operation.VIDEO_GENERATION},
                      default_parameters={"duration": 5, "quality": "quality"})
    channel = ChannelConfig(channel_id="glm-video", provider_id="glm", adapter="glm",
        channel_role="video_generation", enabled=True, auth_kind="bearer", api_key="fixture-only-key",
        base_url="http://127.0.0.1:31999/api/paas/v4", models=[model],
        options={"video_poll_interval_seconds": 0.05, "video_poll_timeout_seconds": 2.0})
    manager = WorkbenchAssetManager(tmp_path / "assets")
    requests = []

    def handler(request):
        requests.append((request.method, request.url.path))
        if request.method == "POST":
            assert request.url.path == "/api/paas/v4/videos/generations"
            assert json.loads(request.content) == {
                "model": "glm-video-fixture", "prompt": "test frame", "duration": 7, "quality": "quality",
            }
            return httpx.Response(200, json={"id": "issued-task-1", "task_status": "PROCESSING"})
        assert request.url.path == "/api/paas/v4/async-result/issued-task-1" and not request.content
        if poll_error:
            return httpx.Response(503, json={"error": {"message": "test status unavailable"}})
        return httpx.Response(200, json={"task_status": "SUCCESS",
            "video_result": [{"b64_json": base64.b64encode(MP4_BYTES).decode("ascii")}]})

    request = JobRequest(job_id="glm-video-job", step_id="submit", channel_id="glm-video", model_id="video",
        operation=Operation.VIDEO_GENERATION, input={"prompt": "test frame"}, parameters={"duration": 7})
    client = ProviderClient(channel, RuntimeConfig(), transport=httpx.MockTransport(handler), asset_manager=manager)
    try:
        if poll_error:
            with pytest.raises(ProviderExecutionError) as captured:
                client.execute(request, model)
            assert captured.value.code == "llm.provider_result_unknown" and not captured.value.retryable
        else:
            output = client.execute(request, model)
            assert output["data"]["provider_response_id"] == "issued-task-1"
            assert Path(output["_resolved_artifacts"][0]["sandbox_path"]).read_bytes() == MP4_BYTES
        assert [method for method, _path in requests] == ["POST", "GET"]
    finally:
        client.close()


class _ChunkedArtifactStream(httpx.SyncByteStream):
    def __iter__(self):  # type: ignore[no-untyped-def]
        yield PNG_BYTES[:8]
        yield PNG_BYTES[8:]


def test_media_generation_streams_url_artifact_to_private_output(
    tmp_path: Path,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/v1/images/generations":
            return httpx.Response(
                200,
                json={
                    "data": [
                        {
                            "url": "https://api.openai.com/v1/generated/image.png",
                            "mime_type": "image/png",
                            "display_name": "generated.png",
                        }
                    ]
                },
            )
        assert request.url.path == "/v1/generated/image.png"
        return httpx.Response(
            200,
            headers={"content-type": "image/png"},
            stream=_ChunkedArtifactStream(),
        )

    result = _execute_image_generation(manager, handler)
    artifact = result["_resolved_artifacts"][0]  # type: ignore[index]
    staged_path = Path(str(artifact["sandbox_path"]))
    assert staged_path.read_bytes() == PNG_BYTES


def test_media_generation_bounds_json_before_parsing(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    monkeypatch.setattr(providers_module, "_MEDIA_JSON_RESPONSE_LIMIT_BYTES", 64)

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, content=b'{"padding":"' + b"x" * 128 + b'"}')

    with pytest.raises(ProviderExecutionError) as captured:
        _execute_image_generation(manager, handler)
    assert captured.value.code == "llm.provider_response_too_large"
    assert list(manager.output_root.iterdir()) == []


def test_media_generation_enforces_total_budget_and_rolls_back(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    monkeypatch.setattr(
        providers_module,
        "MAX_TOTAL_OUTPUT_ARTIFACT_BYTES",
        len(PNG_BYTES),
    )
    encoded = base64.b64encode(PNG_BYTES).decode("ascii")

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "data": [
                    {
                        "b64_json": encoded,
                        "mime_type": "image/png",
                        "display_name": "first.png",
                    },
                    {
                        "b64_json": encoded,
                        "mime_type": "image/png",
                        "display_name": "second.png",
                    },
                ]
            },
        )

    with pytest.raises(ProviderExecutionError) as captured:
        _execute_image_generation(manager, handler)
    assert captured.value.code == "llm.provider_artifact_too_large"
    assert list(manager.output_root.iterdir()) == []
