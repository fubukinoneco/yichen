from __future__ import annotations

import importlib
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

from core.shared.local_llm.assets import LocalLlmAssetCatalog, LocalLlmAssetError
from core.shared.provider_observation import ProviderWireObservation, chat_items


PROJECT_ROOT = Path(__file__).resolve().parents[1]
LEGACY_LAYOUT = Path("core") / "yichen_llm_workbench" / "local_deploy"
SHARED_LAYOUT = Path("core") / "shared" / "local_llm"
SOURCE_MANIFEST = PROJECT_ROOT / LEGACY_LAYOUT / "local_llm_assets.json"


def _install_manifest(resource_root: Path, layout: Path) -> Path:
    deploy_root = resource_root / layout
    deploy_root.mkdir(parents=True, exist_ok=True)
    (deploy_root / "local_llm_assets.json").write_bytes(SOURCE_MANIFEST.read_bytes())
    return deploy_root


@pytest.mark.parametrize("prefer_shared", [False, True])
@pytest.mark.parametrize("reuse_models", [False, True])
def test_resource_root_selects_exact_manifest_and_preserves_model_root(
    tmp_path: Path, prefer_shared: bool, reuse_models: bool,
) -> None:
    legacy = _install_manifest(tmp_path, LEGACY_LAYOUT)
    shared = tmp_path / SHARED_LAYOUT
    shared.mkdir(parents=True, exist_ok=True)
    if prefer_shared:
        _install_manifest(tmp_path, SHARED_LAYOUT)
    else:
        # A directory or similarly named file is not the preferred manifest.
        (shared / "local_llm_assets.json.example").write_bytes(b"{}")
    selected = shared if prefer_shared else legacy
    model_root = tmp_path / "external-model-assets" if reuse_models else None

    catalog = LocalLlmAssetCatalog.from_resource_root(
        tmp_path, model_asset_root=model_root,
    )

    assert catalog.deploy_root == selected.resolve()
    assert catalog.model_asset_root == (model_root or selected).resolve()
    runtime = catalog.manifest.runtime
    assert catalog.runtime_executable == (
        selected / runtime.directory / runtime.executable
    ).resolve()
    model = catalog.manifest.models[0]
    assert catalog.model_path(model.model_id) == (
        (model_root or selected) / model.directory / model.file.path
    ).resolve()


@pytest.mark.parametrize(
    "invalid_kind", ["json", "schema", "directory", "dangling-symlink"],
)
def test_present_invalid_shared_manifest_never_falls_back(
    tmp_path: Path, invalid_kind: str,
) -> None:
    _install_manifest(tmp_path, LEGACY_LAYOUT)
    shared = tmp_path / SHARED_LAYOUT
    shared.mkdir(parents=True)
    manifest = shared / "local_llm_assets.json"
    if invalid_kind == "directory":
        manifest.mkdir()
    elif invalid_kind == "dangling-symlink":
        try:
            manifest.symlink_to(shared / "missing-manifest.json")
        except (OSError, NotImplementedError):
            pytest.skip("symlink creation is unavailable")
    else:
        manifest.write_bytes(b"{" if invalid_kind == "json" else b"{}")

    with pytest.raises(LocalLlmAssetError) as caught:
        LocalLlmAssetCatalog.from_resource_root(tmp_path)

    assert caught.value.code == "llm.local.manifest_invalid"


def test_explicit_deploy_root_is_not_reselected(tmp_path: Path) -> None:
    legacy = _install_manifest(tmp_path, LEGACY_LAYOUT)
    shared = _install_manifest(tmp_path, SHARED_LAYOUT)
    (shared / "local_llm_assets.json").write_bytes(b"{")

    catalog = LocalLlmAssetCatalog(legacy)

    assert catalog.deploy_root == legacy.resolve()
    assert catalog.model_asset_root == legacy.resolve()


@pytest.mark.parametrize(
    ("module_name", "required_exports"),
    [
        (
            "assets",
            {
                "SHA256_PATTERN", "AssetFile", "DownloadableAsset",
                "RuntimeArchive", "RuntimeAsset", "LocalModelAsset",
                "LocalLlmAssetsManifest", "LocalLlmAssetCatalog",
                "LocalLlmAssetError", "_sha256_stable", "_stat_identity",
                "_verify_content_with_cached_receipt",
                "_VERIFIED_CONTENT_LOCK", "_VERIFIED_CONTENT_RECEIPTS",
            },
        ),
        (
            "windows_process",
            {
                "ProcessMemory", "WindowsKillOnCloseJob", "process_memory",
                "available_physical_memory", "process_exists",
            },
        ),
        (
            "server",
            {
                "RESOURCE_CATEGORIES", "LocalLlamaServerError",
                "LocalLlamaServerSession", "LocalLlamaState", "_LOGGER",
                "_available_loopback_port", "_chat_rejection_kind",
                "_content_text", "_normalized_usage", "_text_only_messages",
                "_validate_classification",
            },
        ),
        (
            "supervisor",
            {
                "LocalLlamaSupervisor", "_ChannelSettings", "_RuntimeSettings",
                "_SessionResult", "_bounded_integer", "_native_diagnostics",
            },
        ),
    ],
)
def test_compatibility_modules_keep_symbol_identity(
    module_name: str, required_exports: set[str],
) -> None:
    shared = importlib.import_module(f"core.shared.local_llm.{module_name}")
    legacy = importlib.import_module(
        f"core.yichen_llm_workbench.local_deploy.{module_name}",
    )

    assert legacy is not shared
    assert required_exports <= set(legacy.__all__)
    for name in legacy.__all__:
        assert getattr(legacy, name) is getattr(shared, name), name


def test_legacy_package_catalog_exports_keep_identity() -> None:
    from core.yichen_llm_workbench.local_deploy import (
        LocalLlmAssetCatalog as LegacyCatalog,
        LocalLlmAssetError as LegacyError,
    )

    assert LegacyCatalog is LocalLlmAssetCatalog
    assert LegacyError is LocalLlmAssetError


def test_workbench_observation_and_chat_items_keep_shared_identity() -> None:
    from core.yichen_llm_workbench.providers import (
        ProviderWireObservation as LegacyObservation,
    )
    from core.yichen_llm_workbench.v2.agent_runtime.provider_items import (
        chat_items as legacy_chat_items,
    )

    assert LegacyObservation is ProviderWireObservation
    assert legacy_chat_items is chat_items


@pytest.mark.parametrize("interactive_timing", [False, True])
@pytest.mark.parametrize(
    ("content", "expected_body"),
    [
        (b"answer", {"encoding": "utf-8", "text": "answer"}),
        (bytes([255]), {"encoding": "base64", "data": "/w=="}),
    ],
)
def test_provider_wire_observation_preserves_transport_events(
    interactive_timing: bool, content: bytes, expected_body: dict[str, str],
) -> None:
    class Observer:
        def __init__(self) -> None:
            self.interactive_timing = interactive_timing
            self.events: list[tuple[str, dict]] = []

        def __call__(self, event: str, payload: dict) -> None:
            self.events.append((event, payload))

    observer = Observer()
    payload = {"messages": [{"role": "user", "content": "hello"}]}
    observation = ProviderWireObservation(
        observer,
        method="POST",
        path="https://example.invalid/v1/chat/completions?omit=1",
        payload=payload,
    )
    assert observation.call_id
    observation.received(200, content)
    observation.started_ns = 1_000_000
    observation.ended_ns = 5_000_000
    observation.timings = {"elapsed_ms": 4}
    usage = {"input_tokens": 2, "output_tokens": 3, "total_tokens": 5}
    observation.reported_usage = usage
    observation.finish()
    observation.finish()

    expected_request: dict[str, object] = {
        "transport_call_id": observation.call_id,
        "method": "POST",
        "path": "/v1/chat/completions",
    }
    if not interactive_timing:
        expected_request["body"] = payload
    expected_response: dict[str, object] = {
        "transport_call_id": observation.call_id,
        "status_code": 200,
        "body": None if interactive_timing else expected_body,
        "body_complete": True,
        "timings": {"elapsed_ms": 4},
    }
    if interactive_timing:
        expected_response.update({
            "physical_span_ns": (1_000_000, 5_000_000),
            "physical_outcome": "succeeded",
            "reported_usage": usage,
        })
    assert observer.events == [
        ("model_request", expected_request),
        ("model_response", expected_response),
    ]


@pytest.mark.parametrize(
    ("text", "reasoning", "expected"),
    [
        ("", "", []),
        (
            "answer", "",
            [{"index": 0, "item_type": "assistant_message", "text": "answer"}],
        ),
        (
            "", "reasoning-placeholder",
            [{"index": 1, "item_type": "reasoning"}],
        ),
        (
            "answer", "reasoning-placeholder",
            [
                {"index": 0, "item_type": "assistant_message", "text": "answer"},
                {"index": 1, "item_type": "reasoning"},
            ],
        ),
    ],
)
def test_shared_chat_items_preserves_projection(
    text: str, reasoning: str, expected: list[dict],
) -> None:
    items = chat_items(text, reasoning)

    assert items == expected
    assert all(
        "text" not in item for item in items if item["item_type"] == "reasoning"
    )


def test_shared_imports_start_and_mocked_chat_are_harness_free() -> None:
    script = textwrap.dedent(
        """
        import importlib
        import json
        import subprocess
        import sys
        from pathlib import Path
        from types import SimpleNamespace

        def unexpected_spawn(*args, **kwargs):
            raise AssertionError("shared code attempted eager startup or catalog access")

        subprocess.Popen = unexpected_spawn
        for name in (
            "core.shared.local_llm",
            "core.shared.local_llm.assets",
            "core.shared.local_llm.windows_process",
            "core.shared.local_llm.server",
            "core.shared.local_llm.supervisor",
            "core.shared.provider_observation",
        ):
            importlib.import_module(name)

        def assert_isolated():
            prefixes = ("core.yichen_llm_workbench", "core.llm_core")
            unexpected = [
                name for name in sys.modules
                if any(name == prefix or name.startswith(prefix + ".") for prefix in prefixes)
                or "beichen" in name.casefold()
            ]
            assert not unexpected, unexpected

        assert_isolated()

        import httpx

        from core.shared.local_llm.assets import LocalLlmAssetCatalog
        from core.shared.local_llm.server import LocalLlamaServerSession, LocalLlamaState
        from core.shared.local_llm.supervisor import LocalLlamaSupervisor

        LocalLlmAssetCatalog.from_resource_root = classmethod(unexpected_spawn)
        supervisor = LocalLlamaSupervisor(
            Path.cwd(), session_factory=unexpected_spawn,
        )
        supervisor.start()
        assert supervisor._accepting is True
        assert supervisor._catalog is None
        assert supervisor._session is None
        assert supervisor.pid is None
        assert supervisor.snapshot()["state"] == "stopped"
        assert supervisor.close() == {
            "stopped": True, "forced": False, "exit_code": None,
        }
        assert_isolated()

        class Observer:
            def __init__(self, *, timing=False, expose_items=None):
                self.interactive_timing = timing
                self.interactive = (
                    None if expose_items is None
                    else SimpleNamespace(expose_items=expose_items)
                )
                self.events = []

            def __call__(self, event, payload):
                self.events.append((event, payload))

        body = {
            "id": "mock-response",
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": "answer",
                    "reasoning_content": "reasoning-placeholder",
                },
            }],
            "usage": {"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5},
        }
        expected_usage = {
            "input_tokens": 2,
            "output_tokens": 3,
            "total_tokens": 5,
            "provider_usage": body["usage"],
        }
        expected_payload = {
            "model": "test-model",
            "messages": [{"role": "user", "content": "hello"}],
            "stream": False,
            "temperature": 0,
        }
        requests = []

        def handle(request):
            assert request.method == "POST"
            assert request.url.path == "/v1/chat/completions"
            assert json.loads(request.content) == expected_payload
            requests.append(request)
            return httpx.Response(200, json=body)

        observers = [
            None,
            Observer(),
            Observer(timing=True),
            Observer(expose_items=True),
            Observer(timing=True, expose_items=True),
            Observer(timing=True, expose_items=False),
        ]
        session = LocalLlamaServerSession(object(), "test-model", threads=1)
        session._process = SimpleNamespace(pid=12345, poll=lambda: None)
        session.state = LocalLlamaState.READY
        session._operation = "idle"
        with httpx.Client(
            base_url="http://127.0.0.1",
            transport=httpx.MockTransport(handle),
            trust_env=False,
        ) as client:
            session._client = client
            for observer in observers:
                result = session.chat(
                    [{"role": "user", "content": [{"type": "text", "text": "hello"}]}],
                    {"temperature": 0},
                    wire_observer=observer,
                )
                interactive = getattr(observer, "interactive", None)
                expected_data = {
                    "text": "answer",
                    "finish_reason": "stop",
                    "provider_response_id": "mock-response",
                }
                if interactive is None:
                    expected_data["reasoning"] = "reasoning-placeholder"
                elif interactive.expose_items:
                    expected_data["interactive_items"] = [
                        {"index": 0, "item_type": "assistant_message", "text": "answer"},
                        {"index": 1, "item_type": "reasoning"},
                    ]
                assert result == {
                    "data": expected_data, "artifacts": [], "usage": expected_usage,
                }
                assert session.state is LocalLlamaState.READY
                assert session._operation == "idle"

                if observer is not None:
                    assert [event for event, _ in observer.events] == [
                        "model_request", "model_response",
                    ]
                    request_event = observer.events[0][1]
                    response_event = observer.events[1][1]
                    assert request_event["method"] == "POST"
                    assert request_event["path"] == "/v1/chat/completions"
                    assert request_event["transport_call_id"]
                    assert response_event["transport_call_id"] == request_event["transport_call_id"]
                    assert response_event["status_code"] == 200
                    assert response_event["body_complete"] is (interactive is None)
                    if observer.interactive_timing or interactive is not None:
                        assert "body" not in request_event
                        assert response_event["body"] is None
                        assert set(response_event["timings"]) == {"elapsed_ms"}
                        assert type(response_event["timings"]["elapsed_ms"]) is int
                        assert response_event["timings"]["elapsed_ms"] >= 0
                    else:
                        assert request_event["body"] == expected_payload
                        assert response_event["body"]["encoding"] == "utf-8"
                        assert json.loads(response_event["body"]["text"]) == body
                        assert "timings" not in response_event
                    if observer.interactive_timing:
                        started, ended = response_event["physical_span_ns"]
                        assert type(started) is int and type(ended) is int
                        assert ended >= started
                        assert response_event["physical_outcome"] == "succeeded"
                        assert response_event["reported_usage"] == expected_usage
                    else:
                        assert "physical_span_ns" not in response_event
                        assert "physical_outcome" not in response_event
                        assert "reported_usage" not in response_event
                assert_isolated()
        assert len(requests) == len(observers)
        assert_isolated()
        """
    )
    completed = subprocess.run(
        [sys.executable, "-c", script],
        cwd=PROJECT_ROOT,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )

    assert completed.returncode == 0, completed.stdout + completed.stderr
