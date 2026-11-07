from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import httpx
import pytest

from core.yichen_llm_workbench.local_deploy import assets as local_assets_module
from core.yichen_llm_workbench.config_store import WorkbenchConfigStore
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    JobRequest,
    ModelSpec,
    Operation,
    RuntimeConfig,
)
from core.yichen_llm_workbench.local_deploy.assets import (
    LocalLlmAssetCatalog,
    LocalLlmAssetError,
)
from core.yichen_llm_workbench.local_deploy.provider import LocalLlamaProviderClient
from core.yichen_llm_workbench.local_deploy.server import (
    LocalLlamaServerError,
    LocalLlamaServerSession,
    LocalLlamaState,
    _text_only_messages,
)
from core.yichen_llm_workbench.local_deploy.supervisor import LocalLlamaSupervisor
from core.yichen_llm_workbench.local_deploy.windows_process import (
    WindowsKillOnCloseJob,
    process_exists,
)


PROJECT_ROOT = Path(__file__).resolve().parents[2]
RESOURCE_CONFIG = PROJECT_ROOT / "core" / "yichen_llm_workbench" / "config"


def _local_channel_fixture() -> ChannelConfig:
    return ChannelConfig(
        channel_id="yichen_local", provider_id="yichen_local", adapter="llama_cpp",
        system_managed=True, enabled=True, base_url="local://llama.cpp", auth_kind="none",
        models=[ModelSpec(model_id=model_id, provider_model=model_id,
            operations={Operation.CHAT})
            for model_id in ("qwen3_5_0_8b_q8_0", "qwen3_5_2b_q8_0")],
        options={"context_size": 16384, "sleep_idle_seconds": 5, "threads": 4},
    )


def _model_asset_fixture() -> dict[str, Any]:
    return {
        "model_id": "qwen3_5_0_8b_q8_0", "display_name": "Fixture Qwen",
        "upstream_model": "fixture/model", "gguf_source": "fixture/model",
        "revision": "a" * 40, "license": "Apache-2.0", "license_path": "fixture.txt",
        "quantization": "Q8_0", "parameter_count": 1, "text_only": True,
        "directory": "models/fixture", "file": {
            "path": "fixture.gguf", "size": 4, "sha256": hashlib.sha256(b"GGUF").hexdigest(),
            "url": "https://example.invalid/fixture.gguf",
        },
    }


def _local_assets_fixture(root: Path) -> Path:
    deploy = root / "core" / "yichen_llm_workbench" / "local_deploy"
    deploy.mkdir(parents=True)
    payload = json.loads((PROJECT_ROOT / "core" / "yichen_llm_workbench"
        / "local_deploy" / "local_llm_assets.json").read_text(encoding="utf-8"))
    payload["models"] = []
    for model_id in ("qwen3_5_0_8b_q8_0", "qwen3_5_2b_q8_0"):
        model = _model_asset_fixture()
        model.update(model_id=model_id, directory="models/" + model_id)
        payload["models"].append(model)
        path = deploy / model["directory"] / model["file"]["path"]
        path.parent.mkdir(parents=True)
        path.write_bytes(b"GGUF")
    payload["runtime"]["files"] = [{"path": payload["runtime"]["executable"],
        "size": 4, "sha256": hashlib.sha256(b"FAKE").hexdigest()}]
    runtime = deploy / payload["runtime"]["directory"] / payload["runtime"]["executable"]
    runtime.parent.mkdir(parents=True)
    runtime.write_bytes(b"FAKE")
    (deploy / "local_llm_assets.json").write_text(json.dumps(payload), encoding="utf-8")
    return root


class _CapturingLocalSupervisor:
    def __init__(self) -> None:
        self.parameters: dict[str, Any] | None = None

    def chat(
        self,
        model_id: str,
        messages: Any,
        parameters: dict[str, Any],
        **kwargs: Any,
    ) -> dict[str, Any]:
        del model_id, messages, kwargs
        self.parameters = parameters
        return {"data": {"text": "ok"}, "artifacts": [], "usage": None}


@pytest.mark.parametrize(
    ("model_parameters", "request_parameters"),
    [
        ({}, {}),
        ({"max_output_tokens": 2048}, {}),
        ({"max_output_tokens": 2048}, {"max_tokens": 262_144}),
    ],
)
def test_local_provider_does_not_receive_output_token_caps(
    model_parameters: dict[str, int],
    request_parameters: dict[str, int],
) -> None:
    model = ModelSpec(
        model_id="qwen3_5_0_8b_q8_0",
        provider_model="qwen3_5_0_8b_q8_0",
        operations={Operation.CHAT},
        default_parameters=model_parameters,
    )
    channel = ChannelConfig(
        channel_id="yichen_local",
        provider_id="yichen_local",
        adapter="llama_cpp",
        system_managed=True,
        enabled=True,
        base_url="local://llama.cpp",
        auth_kind="none",
        models=[model],
    )
    request = JobRequest(
        job_id="local-output-budget",
        step_id="chat",
        channel_id="yichen_local",
        model_id=model.model_id,
        operation=Operation.CHAT,
        input={"messages": [{"role": "user", "content": "hello"}]},
        parameters=request_parameters,
    )
    supervisor = _CapturingLocalSupervisor()
    client = LocalLlamaProviderClient(
        channel,
        RuntimeConfig(),
        supervisor,  # type: ignore[arg-type]
    )

    client.execute(request, model)

    assert supervisor.parameters is not None
    assert "max_tokens" not in supervisor.parameters
    assert "max_output_tokens" not in supervisor.parameters


def test_local_chat_merges_leading_system_messages_for_qwen_template() -> None:
    messages = _text_only_messages(
        [
            {"role": "system", "content": "Workbench protocol"},
            {"role": "system", "content": "Resource indexing rules"},
            {"role": "user", "content": "Index this resource"},
        ]
    )

    assert messages == [
        {
            "role": "system",
            "content": "Workbench protocol\n\nResource indexing rules",
        },
        {"role": "user", "content": "Index this resource"},
    ]


class _RunningProcess:
    pid = 1

    @staticmethod
    def poll() -> None:
        return None


class _ChatTimeoutClient:
    def __init__(self) -> None:
        self.timeout: object | None = None

    def post(
        self,
        _path: str,
        *,
        json: dict[str, Any],
        timeout: object | None = None,
    ) -> httpx.Response:
        del json
        self.timeout = timeout
        return httpx.Response(
            200,
            json={
                "id": "local-timeout-test",
                "choices": [
                    {
                        "message": {"content": "ok"},
                        "finish_reason": "stop",
                    }
                ],
                "usage": None,
            },
        )


def test_local_chat_uses_generation_timeout_not_120_second_request_timeout() -> None:
    session = LocalLlamaServerSession(
        LocalLlmAssetCatalog.from_resource_root(PROJECT_ROOT),
        "qwen3_5_0_8b_q8_0",
        threads=1,
        request_timeout_seconds=120,
        generation_read_timeout_seconds=1800,
    )
    client = _ChatTimeoutClient()
    session._client = client  # type: ignore[assignment]
    session._process = _RunningProcess()  # type: ignore[assignment]

    result = session.chat([{"role": "user", "content": "hello"}], {})

    assert result["data"]["text"] == "ok"
    assert getattr(client.timeout, "read", None) == 1800
    assert getattr(client.timeout, "read", None) != 120


@pytest.mark.parametrize("status_code,server_message,failure_kind", [
    (400, "unknown response", "unclassified"),
    (500, "unknown response", "unclassified"),
    (400, "JSON schema conversion failed: Unsupported ref: private-ref", "schema_reference"),
    (400, "JSON schema conversion failed: Unsupported pattern syntax", "schema_pattern"),
    (400, "JSON schema conversion failed: Unrecognized schema: {}", "schema_shape"),
    (400, "JSON schema conversion failed: other", "schema_conversion"),
    (400, "failed to parse grammar", "grammar_parse"),
    (400, "Cannot use both json_schema and grammar", "conflicting_constraints"),
    (400, "response_format type must be one of text or json_object", "response_format"),
    (400, "[json.exception.type_error.302] type must be string", "request_json_type"),
])
def test_local_chat_rejection_logs_status_without_private_content(
    status_code: int,
    server_message: str,
    failure_kind: str,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    session = LocalLlamaServerSession(
        LocalLlmAssetCatalog.from_resource_root(PROJECT_ROOT),
        "qwen3_5_0_8b_q8_0",
        threads=1,
    )
    client = _ChatTimeoutClient()
    monkeypatch.setattr(client, "post", lambda *_args, **_kwargs: httpx.Response(
        status_code,
        json={"error": {
            "message": server_message + " private-response-canary /private/path Authorization: private-key",
            "type": "private-error-type",
        }},
    ))
    session._client = client  # type: ignore[assignment]
    session._process = _RunningProcess()  # type: ignore[assignment]

    with pytest.raises(LocalLlamaServerError) as caught:
        session.chat([{"role": "user", "content": "private-prompt-canary"}], {})

    assert caught.value.code == "llm.local.request_failed"
    assert caught.value.status_code == status_code
    assert caught.value.retryable is (status_code == 500)
    assert caplog.messages[0] == (
        f"Local chat request rejected http_status={status_code} "
        f"failure_kind={failure_kind}"
    )
    assert caplog.messages[1].startswith(
        "Local native request failed observation="
    )
    observation = json.loads(caplog.messages[1].split("=", 1)[1])
    assert observation["endpoint"] == "/v1/chat/completions"
    assert observation["stage"] == "generation_failed"
    assert observation["exception_type"] == "LocalLlamaServerError"
    assert len(caplog.messages) == 2
    assert "private" not in caplog.text


@pytest.mark.parametrize("body", [
    "private malformed response",
    '{"error": "private response"}',
    '["private response"]',
    "x" * 65_537,
], ids=["non-json", "non-object-error", "non-object-body", "oversized"])
def test_local_chat_rejection_diagnostic_does_not_parse_unknown_shapes(body: str) -> None:
    from core.yichen_llm_workbench.local_deploy.server import _chat_rejection_kind

    assert _chat_rejection_kind(body) == "unclassified"


def test_local_context_length_rejection_returns_adjustable_workbench_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    session = LocalLlamaServerSession(
        LocalLlmAssetCatalog.from_resource_root(PROJECT_ROOT),
        "qwen3_5_0_8b_q8_0",
        threads=1,
    )
    client = _ChatTimeoutClient()
    monkeypatch.setattr(client, "post", lambda *_args, **_kwargs: httpx.Response(
        400,
        json={"error": {
            "message": "input tokens exceed the model context length",
        }},
    ))
    session._client = client  # type: ignore[assignment]
    session._process = _RunningProcess()  # type: ignore[assignment]

    with pytest.raises(LocalLlamaServerError) as caught:
        session.chat([{"role": "user", "content": "hello"}], {})

    assert caught.value.code == "llm.provider_context_length_unsupported"
    assert "Lower the Workbench context width" in caught.value.detail


class _TokenCountClient:
    def __init__(self, body: dict[str, Any]) -> None:
        self.body = body
        self.path: str | None = None
        self.payload: dict[str, Any] | None = None
        self.timeout: object | None = None

    def post(
        self,
        path: str,
        *,
        json: dict[str, Any],
        timeout: object | None = None,
    ) -> SimpleNamespace:
        self.path = path
        self.payload = json
        self.timeout = timeout
        return SimpleNamespace(
            is_success=True,
            json=lambda: self.body,
        )


def test_local_exact_token_count_uses_chat_template_endpoint_without_generation() -> None:
    session = LocalLlamaServerSession(
        LocalLlmAssetCatalog.from_resource_root(PROJECT_ROOT),
        "qwen3_5_0_8b_q8_0",
        threads=1,
        request_timeout_seconds=120,
        generation_read_timeout_seconds=1800,
    )
    client = _TokenCountClient(
        {"object": "response.input_tokens", "input_tokens": 37}
    )
    session._client = client  # type: ignore[assignment]
    session._process = _RunningProcess()  # type: ignore[assignment]

    count = session.count_chat_input_tokens(
        [{"role": "user", "content": "canonical prompt"}]
    )

    assert count == 37
    assert client.path == "/v1/chat/completions/input_tokens"
    assert client.payload == {
        "model": "qwen3_5_0_8b_q8_0",
        "messages": [{"role": "user", "content": "canonical prompt"}],
    }
    assert getattr(client.timeout, "read", None) == 120


@pytest.mark.parametrize(
    "body",
    [
        {"object": "response.input_tokens", "input_tokens": True},
        {"object": "response.input_tokens", "input_tokens": -1},
        {"input_tokens": 5},
    ],
)
def test_local_exact_token_count_rejects_non_exact_response(
    body: dict[str, Any],
) -> None:
    session = LocalLlamaServerSession(
        LocalLlmAssetCatalog.from_resource_root(PROJECT_ROOT),
        "qwen3_5_0_8b_q8_0",
        threads=1,
    )
    session._client = _TokenCountClient(body)  # type: ignore[assignment]
    session._process = _RunningProcess()  # type: ignore[assignment]

    with pytest.raises(LocalLlamaServerError) as captured:
        session.count_chat_input_tokens(
            [{"role": "user", "content": "canonical prompt"}]
        )

    assert captured.value.code == "llm.local.tokenization_response_invalid"


def test_bundled_chat_weights_are_retired_but_runtime_metadata_is_retained() -> None:
    catalog = LocalLlmAssetCatalog.from_resource_root(PROJECT_ROOT)
    assert catalog.manifest.models == []
    assert catalog.manifest.runtime.version == "b10082"
    assert {item.path for item in catalog.manifest.notices} == {
        "THIRD_PARTY_NOTICES.md", "licenses/llama.cpp-MIT.txt",
    }
    for model_id in ("qwen3_5_0_8b_q8_0", "qwen3_5_2b_q8_0"):
        with pytest.raises(LocalLlmAssetError) as error:
            catalog.model(model_id)
        assert error.value.code == "llm.local.model_unknown"


def test_catalog_rejects_asset_path_escape(tmp_path: Path) -> None:
    source = (
        PROJECT_ROOT
        / "core"
        / "yichen_llm_workbench"
        / "local_deploy"
        / "local_llm_assets.json"
    )
    payload = json.loads(source.read_text(encoding="utf-8"))
    payload["models"] = [_model_asset_fixture()]
    payload["models"][0]["directory"] = "../escaped"
    (tmp_path / "local_llm_assets.json").write_text(
        json.dumps(payload),
        encoding="utf-8",
    )
    catalog = LocalLlmAssetCatalog(tmp_path)

    with pytest.raises(LocalLlmAssetError, match="escaped"):
        catalog.model_path("qwen3_5_0_8b_q8_0")


def test_catalog_can_resolve_models_from_reused_asset_root(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    deploy = tmp_path / "deploy"
    assets = tmp_path / "assets"
    deploy.mkdir()
    source = (
        PROJECT_ROOT
        / "core"
        / "yichen_llm_workbench"
        / "local_deploy"
        / "local_llm_assets.json"
    )
    payload = json.loads(source.read_text(encoding="utf-8"))
    payload["models"] = [_model_asset_fixture()]
    model = payload["models"][0]
    model["file"]["size"] = 4
    model["file"]["sha256"] = hashlib.sha256(b"GGUF").hexdigest()
    (deploy / "local_llm_assets.json").write_text(
        json.dumps(payload),
        encoding="utf-8",
    )
    model_path = assets / model["directory"] / model["file"]["path"]
    model_path.parent.mkdir(parents=True)
    model_path.write_bytes(b"GGUF")

    catalog = LocalLlmAssetCatalog(deploy, model_asset_root=assets)
    hash_calls = 0
    stable_hash = local_assets_module._sha256_stable

    def counted_hash(*args: Any, **kwargs: Any) -> Any:
        nonlocal hash_calls
        hash_calls += 1
        return stable_hash(*args, **kwargs)

    monkeypatch.setattr(local_assets_module, "_sha256_stable", counted_hash)

    assert catalog.model_path(model["model_id"]) == model_path.resolve()
    assert catalog.verify_model(model["model_id"], strict_hash=False)["size"] == 4
    assert catalog.verify_model(model["model_id"], strict_hash=True)[
        "strict_hash"
    ] is True
    assert catalog.verify_model(model["model_id"], strict_hash=True)[
        "strict_hash"
    ] is True
    assert hash_calls == 1

    before = model_path.stat()
    model_path.write_bytes(b"GGUX")
    os.utime(
        model_path,
        ns=(before.st_atime_ns, max(before.st_mtime_ns + 1_000_000, time.time_ns())),
    )
    with pytest.raises(LocalLlmAssetError) as captured:
        catalog.verify_model(model["model_id"], strict_hash=True)
    assert captured.value.code == "llm.local.model_integrity_failed"
    assert hash_calls == 2


@pytest.mark.skipif(os.name != "nt", reason="Windows Job Object contract")
def test_windows_job_object_kills_assigned_process_on_close() -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(30)"],
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    job = WindowsKillOnCloseJob()
    try:
        job.assign(process)
        started_at = time.perf_counter()
        job.close()
        process.wait(timeout=5)
        assert time.perf_counter() - started_at < 5
        assert not process_exists(process.pid)
    finally:
        job.close()
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)






def test_supervisor_preserves_asset_startup_error_code(tmp_path: Path) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    runtime = store.load_runtime()
    channel = _local_channel_fixture()
    supervisor = LocalLlamaSupervisor(tmp_path / "missing-resource-root")
    supervisor.start()

    with pytest.raises(LocalLlamaServerError) as captured:
        supervisor.chat(
            "qwen3_5_0_8b_q8_0",
            [{"role": "user", "content": "classify"}],
            {},
            invocation_key="startup-error\0classify",
            channel=channel,
            runtime=runtime,
        )

    assert captured.value.code == "llm.local.manifest_invalid"
    supervisor.close()


def test_supervisor_reuses_one_session_reports_soft_sleep_switches_and_closes(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    runtime = store.load_runtime()
    channel = _local_channel_fixture()
    sessions: list[_LifecycleFakeSession] = []
    factory_options: list[dict[str, Any]] = []

    def session_factory(
        _catalog: LocalLlmAssetCatalog,
        model_id: str,
        **options: Any,
    ) -> _LifecycleFakeSession:
        factory_options.append(options)
        session = _LifecycleFakeSession(
            model_id=model_id,
            ordinal=len(sessions),
        )
        sessions.append(session)
        return session

    supervisor = LocalLlamaSupervisor(
        _local_assets_fixture(tmp_path / "fixture-resources"),
        session_factory=session_factory,
    )
    supervisor.start()
    try:
        for invocation in ("first", "second"):
            result = supervisor.chat(
                "qwen3_5_0_8b_q8_0",
                [{"role": "user", "content": "classify"}],
                {},
                invocation_key=invocation,
                channel=channel,
                runtime=runtime,
            )
            assert result["data"]["text"] == "qwen3_5_0_8b_q8_0"

        exact_count = supervisor.count_chat_input_tokens(
            "qwen3_5_0_8b_q8_0",
            [{"role": "user", "content": "canonical prompt"}],
            invocation_key="token-count",
            channel=channel,
            runtime=runtime,
        )
        assert exact_count == 19

        assert len(sessions) == 1
        assert factory_options[0]["sleep_idle_seconds"] == 5
        assert factory_options[0]["request_timeout_seconds"] == 120
        assert factory_options[0]["generation_read_timeout_seconds"] == 1800
        first_pid = supervisor.pid
        assert first_pid is not None

        sessions[0].sleeping = True
        sleeping = supervisor.snapshot()
        assert sleeping["state"] == "sleeping"
        assert sleeping["active_model_id"] == "qwen3_5_0_8b_q8_0"
        assert supervisor.pid == first_pid

        switched = supervisor.chat(
            "qwen3_5_2b_q8_0",
            [{"role": "user", "content": "classify"}],
            {},
            invocation_key="switch",
            channel=channel,
            runtime=runtime,
        )
        assert switched["data"]["text"] == "qwen3_5_2b_q8_0"
        assert len(sessions) == 2
        assert sessions[0].pid is None
        assert supervisor.pid is not None
        assert supervisor.pid != first_pid
    finally:
        supervisor.close()

    assert all(session.pid is None for session in sessions)
    assert supervisor.pid is None
    assert supervisor.snapshot()["state"] == "stopped"


def test_supervisor_cancellation_before_registration_skips_session_factory(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    runtime = store.load_runtime()
    channel = _local_channel_fixture()
    factory_calls = 0

    def session_factory(*args: Any, **kwargs: Any) -> _BlockingFakeSession:
        nonlocal factory_calls
        del args, kwargs
        factory_calls += 1
        raise AssertionError("cancelled invocation must not construct a session")

    supervisor = LocalLlamaSupervisor(
        PROJECT_ROOT,
        session_factory=session_factory,
    )
    supervisor.start()
    cancellation = threading.Event()
    worker_entered = threading.Event()
    captured: list[LocalLlamaServerError] = []

    def invoke() -> None:
        worker_entered.set()
        try:
            supervisor.chat(
                "qwen3_5_0_8b_q8_0",
                [{"role": "user", "content": "classify"}],
                {},
                invocation_key="unique-task-id",
                cancellation=cancellation,
                channel=channel,
                runtime=runtime,
            )
        except LocalLlamaServerError as error:
            captured.append(error)

    supervisor._execution_lock.acquire()
    worker = threading.Thread(target=invoke)
    try:
        worker.start()
        assert worker_entered.wait(timeout=0.5)
        cancellation.set()
    finally:
        supervisor._execution_lock.release()
    worker.join(timeout=1)

    assert not worker.is_alive()
    assert [error.code for error in captured] == ["llm.local.request_cancelled"]
    assert factory_calls == 0
    assert supervisor.pid is None
    supervisor.close()






def _local_chat_request(job_id: str) -> dict[str, Any]:
    return {
        "job_id": job_id,
        "step_id": "classify",
        "channel_id": "yichen_local",
        "model_id": "qwen3_5_0_8b_q8_0",
        "operation": "chat",
        "input": {"messages": [{"role": "user", "content": "classify"}]},
        "parameters": {},
    }


def _job_reference(submitted: dict[str, Any]) -> dict[str, Any]:
    return {
        "job_id": submitted["job_id"],
        "step_id": submitted["step_id"],
    }


class _BlockingFakeSession:
    def __init__(
        self,
        *,
        ordinal: int,
        entered: threading.Event,
        released: threading.Event,
    ) -> None:
        self.ordinal = ordinal
        self.entered = entered
        self.released = released
        self.state = LocalLlamaState.STOPPED
        self._pid: int | None = 4100 + ordinal

    @property
    def pid(self) -> int | None:
        return self._pid

    def start(self) -> float:
        self.state = LocalLlamaState.READY
        return 0.001

    def chat(self, messages: Any, parameters: dict[str, Any]) -> dict[str, Any]:
        del messages, parameters
        self.state = LocalLlamaState.BUSY
        if self.ordinal == 0:
            self.entered.set()
            if not self.released.wait(timeout=5):
                raise AssertionError("test local call was not interrupted")
            raise LocalLlamaServerError(
                "llm.local.request_cancelled",
                "local request was cancelled",
                retryable=True,
            )
        self.state = LocalLlamaState.READY
        return {
            "data": {"text": '{"category":"application"}'},
            "artifacts": [],
            "usage": None,
        }

    def properties(self, *, timeout_seconds: float | None = None) -> dict[str, Any]:
        del timeout_seconds
        return {"is_sleeping": False}

    def memory(self) -> SimpleNamespace:
        return SimpleNamespace(working_set_bytes=1024, private_bytes=512)

    def close(self) -> dict[str, Any]:
        self.released.set()
        self._pid = None
        self.state = LocalLlamaState.STOPPED
        return {"stopped": True, "forced": False, "exit_code": 0}


class _LifecycleFakeSession:
    def __init__(self, *, model_id: str, ordinal: int) -> None:
        self.model_id = model_id
        self.state = LocalLlamaState.STOPPED
        self.sleeping = False
        self._pid: int | None = 5100 + ordinal

    @property
    def pid(self) -> int | None:
        return self._pid

    def start(self) -> float:
        self.state = LocalLlamaState.READY
        return 0.001

    def chat(self, messages: Any, parameters: dict[str, Any]) -> dict[str, Any]:
        del messages, parameters
        self.sleeping = False
        self.state = LocalLlamaState.READY
        return {
            "data": {"text": self.model_id},
            "artifacts": [],
            "usage": None,
        }

    def count_chat_input_tokens(self, messages: Any) -> int:
        assert messages == [{"role": "user", "content": "canonical prompt"}]
        self.sleeping = False
        self.state = LocalLlamaState.READY
        return 19

    def properties(self, *, timeout_seconds: float | None = None) -> dict[str, Any]:
        del timeout_seconds
        self.state = (
            LocalLlamaState.SLEEPING if self.sleeping else LocalLlamaState.READY
        )
        return {"is_sleeping": self.sleeping}

    def memory(self) -> SimpleNamespace:
        return SimpleNamespace(working_set_bytes=1024, private_bytes=512)

    def close(self) -> dict[str, Any]:
        self._pid = None
        self.state = LocalLlamaState.STOPPED
        return {"stopped": True, "forced": False, "exit_code": 0}
