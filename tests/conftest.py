from __future__ import annotations

import json
import shutil
import time
from collections.abc import Iterable
from pathlib import Path
from typing import Literal

import pytest

from tests.yichen_llm_workbench.v2.verification_manifest import VERIFICATION_LAYERS

from core.llm_core.contracts import (
    ChatOutput,
    ChatOutputItem,
    ErrorInfo,
    LLMRequest,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    Operation,
    TextOutputItem,
    ToolCall,
    ToolCallOutputItem,
    UsageInfo,
)
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import (
    ProviderAdapter,
    ProviderError,
    ProviderEvent,
    ProviderResult,
)


def pytest_addoption(parser: pytest.Parser) -> None:
    group = parser.getgroup("yichen-workbench-v2-verification")
    group.addoption(
        "--v2-deselect-layer",
        action="append",
        choices=VERIFICATION_LAYERS,
        default=[],
        metavar="LAYER",
        help="Deselect a Workbench v2 primary verification layer; repeatable.",
    )
    group.addoption(
        "--v2-node-manifest",
        action="store",
        metavar="PATH",
        help="Write the current collected Workbench v2 node manifest as JSON.",
    )
    group.addoption(
        "--v2-progress-jsonl",
        action="store",
        metavar="PATH",
        help="Write node start/end, PID, temp root, and duration events as JSONL.",
    )
    group.addoption(
        "--v2-authority-matrix-only",
        action="store_true",
        default=False,
        help="Select only exact authority nodes for the core invariant matrix.",
    )
    group.addoption(
        "--v2-require-isolated-lane",
        action="store_true",
        default=False,
        help="Require lane id, explicit basetemp, TEMP, and TMP isolation metadata.",
    )
    group.addoption(
        "--v2-shard-count",
        action="store",
        type=int,
        metavar="N",
        help="Deterministically shard one isolated effective layer.",
    )
    group.addoption(
        "--v2-shard-index",
        action="store",
        type=int,
        metavar="I",
        help="Zero-based index for --v2-shard-count.",
    )


class TestPlaceholderAdapter(ProviderAdapter):
    """Deterministic test double; never registered by production code."""

    provider_id = "test_placeholder"

    def execute(
        self,
        request: LLMRequest,
        progress=None,
        resume_state=None,
    ) -> ProviderResult:
        del progress, resume_state
        time.sleep(float(request.metadata.get("placeholder_delay_seconds", 0)))
        if request.operation == Operation.CHAT:
            items: list[ChatOutputItem] = [
                TextOutputItem(text="local placeholder response")
            ]
            if request.tools and request.metadata.get("placeholder_tool_call"):
                value = request.metadata["placeholder_tool_call"]
                items.append(
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id=str(value.get("call_id", "local-call-1")),
                            name=str(value.get("name", request.tools[0].name)),
                            arguments=value.get("arguments", {}),
                        )
                    )
                )
            return ProviderResult(
                data=ChatOutput(
                    items=items,
                    finish_reason=(
                        "tool_calls"
                        if any(isinstance(item, ToolCallOutputItem) for item in items)
                        else "stop"
                    ),
                    provider_response_id="test-placeholder",
                ).to_event_data(),
                usage=UsageInfo(input_tokens=1, output_tokens=3, total_tokens=4),
            )
        if request.operation == Operation.EMBEDDING:
            return ProviderResult(data={"embeddings": [[0.1, 0.2, 0.3]]})
        if request.operation == Operation.RERANK:
            return ProviderResult(data={"results": [{"index": 0, "score": 1.0}]})
        if request.operation in {
            Operation.IMAGE_GENERATION,
            Operation.VIDEO_GENERATION,
        }:
            media_type: Literal["image", "video"] = (
                "image" if request.operation == Operation.IMAGE_GENERATION else "video"
            )
            return ProviderResult(
                artifacts=[
                    MediaAsset(
                        media_type=media_type,
                        sources=[
                            MediaSource(
                                kind=MediaSourceType.URL,
                                value=f"test-placeholder://{media_type}",
                            )
                        ],
                    )
                ]
            )
        raise ProviderError(
            ErrorInfo(
                code="TEST-PLACEHOLDER-001",
                module="TEST",
                message=f"unsupported test operation: {request.operation}",
            )
        )

    def stream(self, request: LLMRequest) -> Iterable[ProviderEvent]:
        time.sleep(float(request.metadata.get("placeholder_delay_seconds", 0)))
        for token in ["local ", "placeholder ", "response"]:
            yield ProviderEvent(kind="delta", data={"text": token})
        yield ProviderEvent(
            kind="completed",
            usage=UsageInfo(input_tokens=1, output_tokens=3, total_tokens=4),
        )

    def reconnect(self) -> None:
        return None

    def close(self) -> None:
        return None

    def health(self) -> dict:
        return {
            "provider_id": self.provider_id,
            "channel_id": self.channel.channel_id,
            "status": "ready",
        }


def install_test_placeholder_adapter(monkeypatch):
    production_factory = LLMManager._create_adapter

    def create_adapter(self, channel):
        if channel.adapter == "test_placeholder":
            return TestPlaceholderAdapter(channel, self.runtime_config, self.artifacts)
        return production_factory(self, channel)

    monkeypatch.setattr(LLMManager, "_create_adapter", create_adapter)


@pytest.fixture(autouse=True)
def test_placeholder_adapter(monkeypatch):
    install_test_placeholder_adapter(monkeypatch)


@pytest.fixture
def config_dir(tmp_path: Path) -> Path:
    source = Path(__file__).parents[1] / "core" / "llm_core" / "config"
    target = tmp_path / "config"
    shutil.copytree(source, target)

    runtime_path = target / "runtime.json"
    runtime = json.loads(runtime_path.read_text(encoding="utf-8"))
    runtime["worker_threads"] = 2
    runtime["coordinator_interval_seconds"] = 0.005
    runtime["retry"]["retry_interval_seconds"] = 0.01
    runtime["retry"]["timeout_seconds"] = 2
    runtime["recovery_snapshot_path"] = str(tmp_path / "recovery.json")
    runtime["media"]["artifact_dir"] = str(tmp_path / "artifacts")
    runtime["media"]["allowed_local_roots"] = [
        str(tmp_path),
        str(tmp_path / "artifacts"),
    ]
    runtime_path.write_text(
        json.dumps(runtime, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )

    debug_path = target / "debug.json"
    debug = json.loads(debug_path.read_text(encoding="utf-8"))
    debug["jsonl_path"] = str(tmp_path / "llm_core.jsonl")
    debug_path.write_text(
        json.dumps(debug, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )

    channels_path = target / "channels.json"
    local = {
        "channel_id": "local_a",
        "provider_id": "local",
        "adapter": "test_placeholder",
        "channel_role": "chat",
        "enabled": True,
        "base_url": "",
        "credential_ref": "",
        "max_concurrent": 1,
        "headers": {},
        "models": [
            {
                "model_id": "local_all",
                "provider_model": "test-placeholder",
                "operations": [
                    "chat",
                    "embedding",
                    "rerank",
                    "image_generation",
                    "video_generation",
                ],
                "capabilities": [
                    "streaming",
                    "reasoning",
                    "tool_calling",
                ],
                "default_parameters": {},
            },
            {
                "model_id": "sensevoice_zh_int8",
                "provider_model": "SenseVoiceSmall-int8-2024-07-17",
                "operations": ["speech_to_text"],
                "capabilities": ["audio_input", "offline", "zh-CN"],
                "default_parameters": {},
            },
            {
                "model_id": "vits_aishell3_zh_int8",
                "provider_model": "vits-icefall-zh-aishell3-int8",
                "operations": ["text_to_speech"],
                "capabilities": ["audio_output", "offline", "zh-CN"],
                "default_parameters": {"voice": "speaker-66"},
            },
        ],
        "options": {"num_threads": 1, "idle_unload_seconds": 300},
    }
    local_b = json.loads(json.dumps(local))
    local_b["channel_id"] = "local_b"
    channels = {"schema_version": "1.0", "channels": [local, local_b]}
    channels_path.write_text(
        json.dumps(channels, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    return target
