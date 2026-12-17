from __future__ import annotations

import base64
import json
import re
import socket
import subprocess
import time
from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import pytest

from core.beichen_hub import (
    BeichenApplication,
    LLMCoreMaintenanceConfig,
)
from core.beichen_hub.connectors import NapCatSettingsStore
from core.beichen_hub.contracts import (
    AbilityProtocol,
    ProtocolDisclosure,
    ProtocolInterfaceKind,
    ProtocolInterfaceRef,
    ProtocolNode,
    ProtocolNodeType,
    WorkModeDefinition,
    WorkModeSelectionSource,
)
from core.beichen_hub.settings_projection import desktop_work_mode_scope, read_desktop_work_mode
from core.llm_core import MediaAsset, MediaSource, MediaSourceType


TEST_ACCESS_TOKEN = "a" * 64


def request_json(
    url: str,
    *,
    method: str = "GET",
    payload: dict | None = None,
    headers: dict[str, str] | None = None,
) -> tuple[int, dict]:
    data = None
    request_headers = dict(headers or {})
    request_headers.setdefault("X-Yichen-Embed-Token", TEST_ACCESS_TOKEN)
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        request_headers["Content-Type"] = "application/json"
    request = Request(url, data=data, headers=request_headers, method=method)
    try:
        with urlopen(request, timeout=5) as response:
            return response.status, json.loads(response.read())
    except HTTPError as error:
        # Keep the public error body readable after attaching it to the original exception.
        body = error.fp.read()
        error.fp.close()
        HTTPError.__init__(error, error.url, error.code, error.msg, error.headers, BytesIO(body))
        error.add_note("HTTP response body: " + body.decode("utf-8", errors="replace"))
        raise


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def test_external_cli_settings_require_the_authenticated_local_embedded_frontend(tmp_path, monkeypatch):
    from core.shared import official_cli_agents as cli

    data = tmp_path / "data"
    app = BeichenApplication(
        project_root=data / "sidecars" / "beichen" / "person",
        project_skill_owner_person="person",
        project_skill_catalog=data / "sidecars" / "llm-workbench" / "person" / "conversation_framework",
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(embedded=True, access_token=TEST_ACCESS_TOKEN)
    assert frontend._official_cli_agents is app.official_cli_agents
    calls = []
    monkeypatch.setattr(cli.OfficialCliAgents, "launch_login", lambda _, cli_id: calls.append(cli_id))
    endpoint = "/api/llm/external-cli"

    def dispatch(path, payload=None, *, token=TEST_ACCESS_TOKEN, source="127.0.0.1", **headers):
        encoded = b"" if payload is None else json.dumps(payload).encode()
        received = []
        handler = SimpleNamespace(path=path, client_address=(source, 10), rfile=BytesIO(encoded), wfile=BytesIO(),
                                  headers={"X-Yichen-Embed-Token": token, "Content-Type": "application/json",
                                           "Content-Length": str(len(encoded)), **headers},
                                  send_response=received.append, send_header=lambda *_: None,
                                  end_headers=lambda: None)
        frontend._dispatch(handler, "GET" if payload is None else "POST")
        return received[0], json.loads(handler.wfile.getvalue())

    assert dispatch(endpoint, token="different")[0] == 401
    assert dispatch(endpoint, source="192.0.2.1")[0] == 403
    assert dispatch(endpoint, **{"X-Forwarded-For": "192.0.2.1"})[0] == 403
    assert dispatch(endpoint + "/login", {"cli_id": "codex"}, **{"Sec-Fetch-Site": "cross-site"})[0] == 403
    assert dispatch(endpoint + "/login", {"cli_id": "codex", "token": "no"})[0] == 400
    assert dispatch(endpoint + "/login?path=untrusted", {"cli_id": "codex"})[0] == 400
    assert not calls
    status, snapshot = dispatch(endpoint)
    assert status == 200 and snapshot["revision"] == 0
    assert {row["id"] for row in snapshot["agents"]} == {"codex", "antigravity", "claude_code"}
    assert not any(row["enabled"] for row in snapshot["agents"])
    monkeypatch.setattr(cli, "_REPO_ROOT", tmp_path / "source")
    monkeypatch.setattr(cli, "_local_path", lambda _: data)
    monkeypatch.setattr(cli, "_resolve_executable", lambda *args: tmp_path / "fixture.exe")
    enable = {"cli_id": "codex", "expected_revision": 0,
              "settings": {"enabled": True, "model": "", "effort": ""}}
    assert dispatch(endpoint, enable) == (400, {"error": "external_cli_isolation_unavailable"})
    assert dispatch(endpoint)[1]["revision"] == 0
    monkeypatch.setattr(cli, "_local_path", lambda _: tmp_path / "app-local")
    assert dispatch(endpoint, enable)[1]["revision"] == 1
    assert dispatch(endpoint + "/login", {"cli_id": "antigravity"}) == (200, {"login_window_started": True})
    assert dispatch(endpoint + "/run", {"cli_id": "codex", "prompt": "private"})[0] == 404
    frontend.embedded = False
    assert dispatch(endpoint)[0] == 403
    assert dispatch(endpoint + "/login", {"cli_id": "codex"})[0] == 403
    assert calls == ["antigravity"]


def test_sequence_native_compatibility_route_cannot_execute_uploaded_script(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    app.start()
    frontend.start()
    try:
        content = b"def run(**_):\n    return {'success': True}\n"
        for route in ("uploads", "interfaces", "interfaces/delete"):
            with pytest.raises(HTTPError) as denied:
                request_json(
                    frontend.url + "/api/sequence/" + route,
                    method="POST",
                    payload={
                        "file_name": "candidate.py",
                        "content_base64": base64.b64encode(content).decode("ascii"),
                    },
                )
            assert denied.value.code == 403
            assert json.loads(denied.value.read())["error"] == "sequence_human_write_disabled"

        candidate_file = (
            tmp_path
            / "runtime_state"
            / "beichen_hub"
            / "sequence_protocol_uploads"
            / "uncreated-candidate.bin"
        )
        assert not candidate_file.parent.exists()
        protocol = AbilityProtocol(
            protocol_id="test.native_candidate",
            protocol_name="Native candidate",
            description="Candidate execution must remain blocked.",
            disclosure=ProtocolDisclosure.CORE,
            entry_node="candidate",
            nodes=[
                ProtocolNode(
                    node_id="candidate",
                    node_type=ProtocolNodeType.SCRIPT,
                    title="Candidate",
                    interface_ref=ProtocolInterfaceRef(
                        kind=ProtocolInterfaceKind.SCRIPT,
                        ref_id=str(candidate_file),
                    ),
                )
            ],
        )
        app.sequence_runtime_protocols.register(protocol)
        app.sequence_protocols.reload()

        with pytest.raises(HTTPError) as retired_run:
            request_json(
                frontend.url + "/api/sequence/protocols/run",
                method="POST",
                payload={"protocol_id": protocol.protocol_id},
            )
        assert retired_run.value.code == 410
        run = json.loads(retired_run.value.read().decode("utf-8"))
        assert run["error"] == "sequence_direct_run_retired"
        assert run["execution_allowed"] is False
    finally:
        frontend.stop()
        app.stop()


def assert_standalone_hub_context_is_ready(health: dict) -> None:
    assert health["status"] == "healthy"
    prompt_context = health["component_health"]["prompt_context"]
    assert prompt_context["fail_open_for_conversation"] is True
    assert prompt_context["provider_failures"] == {}


def test_native_chat_rejects_caller_owned_actor_and_model_authority(tmp_path) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    chat_route = {"channel_id": "host-selected", "model_id": "primary-chat"}
    frontend.settings.get = (  # type: ignore[method-assign]
        lambda: {"selected": chat_route}
    )
    submissions: list[dict] = []
    frontend.adapter.submit_message = (  # type: ignore[method-assign]
        lambda **payload: submissions.append(payload) or {"run_id": "run-fixed"}
    )
    frontend.start()
    try:
        with pytest.raises(HTTPError) as spoofed:
            request_json(
                frontend.url + "/api/chat",
                method="POST",
                payload={
                    "text": "spoof attempt",
                    "session_id": "native-test",
                    "actor_id": "PID_FAKE",
                    "channel_id": "attacker-channel",
                    "model_id": "attacker-model",
                },
            )
        assert spoofed.value.code == 400
        assert json.loads(spoofed.value.read())["message"] == (
            "chat_authority_fields_are_host_owned"
        )
        assert submissions == []

        status, accepted = request_json(
            frontend.url + "/api/chat",
            method="POST",
            payload={"text": "normal", "session_id": "native-test"},
        )
        assert status == 202
        assert accepted == {"run_id": "run-fixed"}
        assert submissions == [
            {
                "text": "normal",
                "channel_id": chat_route["channel_id"],
                "model_id": chat_route["model_id"],
                "session_id": "native-test",
                "actor_id": "local-user",
                "actor_name": "Local User",
                "page_context": {},
                "control_mode": submissions[0]["control_mode"],
                "work_mode_id": 1,
            }
        ]
    finally:
        frontend.stop()
        app.stop()


def test_native_chat_resumes_typed_interactions_instead_of_starting_new_runs(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    frontend.settings.get = (  # type: ignore[method-assign]
        lambda: {
            "selected": {
                "channel_id": "host-selected",
                "model_id": "primary-chat",
            }
        }
    )
    message_submissions: list[dict] = []
    interaction_submissions: list[dict] = []
    frontend.adapter.submit_message = (  # type: ignore[method-assign]
        lambda **payload: message_submissions.append(payload)
        or {"run_id": "unexpected-new-run"}
    )
    frontend.adapter.submit_interaction = (  # type: ignore[method-assign]
        lambda **payload: interaction_submissions.append(payload)
        or {"run_id": payload["run_id"]}
    )
    frontend.start()
    try:
        status, resumed_input = request_json(
            frontend.url + "/api/chat",
            method="POST",
            payload={
                "text": "报告.txt",
                "session_id": "native-interaction",
                "interaction_response": {
                    "run_id": "run-input",
                    "interaction_id": "wait-input",
                    "kind": "input",
                },
            },
        )
        assert status == 202
        assert resumed_input == {"run_id": "run-input"}

        for decision in ("accepted", "rejected", "cancelled"):
            status, resumed_confirmation = request_json(
                frontend.url + "/api/chat",
                method="POST",
                payload={
                    "text": "",
                    "session_id": "native-interaction",
                    "interaction_response": {
                        "run_id": f"run-{decision}",
                        "interaction_id": f"wait-{decision}",
                        "kind": "confirmation",
                        "decision": decision,
                    },
                },
            )
            assert status == 202
            assert resumed_confirmation == {"run_id": f"run-{decision}"}

        assert message_submissions == []
        assert interaction_submissions[0]["text"] == "报告.txt"
        assert interaction_submissions[0]["interaction_kind"].value == "input"
        assert interaction_submissions[0]["decision"] is None
        assert [item["decision"].value for item in interaction_submissions[1:]] == [
            "accepted",
            "rejected",
            "cancelled",
        ]
        assert all(
            item["session_id"] == "native-interaction"
            for item in interaction_submissions
        )

        with pytest.raises(HTTPError) as mixed_confirmation:
            request_json(
                frontend.url + "/api/chat",
                method="POST",
                payload={
                    "text": "请同意",
                    "session_id": "native-interaction",
                    "interaction_response": {
                        "run_id": "run-mixed",
                        "interaction_id": "wait-mixed",
                        "kind": "confirmation",
                        "decision": "accepted",
                    },
                },
            )
        assert mixed_confirmation.value.code == 400
        assert json.loads(mixed_confirmation.value.read())["message"] == (
            "chat_interaction_response_invalid"
        )

        chat_html = frontend._page("/chat")  # noqa: SLF001
        assert "pendingInteraction" in chat_html
        assert "interaction_response" in chat_html
        assert "interactionAccept" in chat_html
        assert "interactionReject" in chat_html
        assert "interactionCancel" in chat_html
        assert "&run_id=" in chat_html
    finally:
        frontend.stop()
        app.stop()


def test_native_test_page_uploads_managed_multimodal_attachments(tmp_path) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    frontend._test_attachment_directory = TemporaryDirectory(  # noqa: SLF001
        prefix="beichen-native-test-", dir=tmp_path,
    )
    frontend.settings.get = (  # type: ignore[method-assign]
        lambda: {
            "selected": {
                "channel_id": "host-selected",
                "model_id": "primary-chat",
            }
        }
    )
    submissions: list[dict] = []
    frontend.adapter.submit_message = (  # type: ignore[method-assign]
        lambda **payload: submissions.append(payload) or {"run_id": "run-media"}
    )
    uploaded_path: Path | None = None
    frontend.start()
    try:
        content = b"small image test payload"
        status, uploaded = request_json(
            frontend.url + "/api/test/attachments",
            method="POST",
            payload={
                "file_name": "sample.png",
                "mime_type": "image/png",
                "media_type": "image",
                "content_base64": base64.b64encode(content).decode("ascii"),
            },
        )
        assert status == 201
        assert uploaded["file_name"] == "sample.png"
        assert uploaded["media_type"] == "image"
        assert "path" not in json.dumps(uploaded).lower()

        status, accepted = request_json(
            frontend.url + "/api/chat",
            method="POST",
            payload={
                "text": "",
                "session_id": "native-media-test",
                "attachment_ids": [uploaded["attachment_id"]],
            },
        )
        assert status == 202
        assert accepted == {"run_id": "run-media"}
        attachment = submissions[0]["attachments"][0]
        assert attachment.media_type.value == "image"
        assert attachment.filename == "sample.png"
        assert attachment.size_bytes == len(content)
        assert attachment.locators[0].kind.value == "local_path"
        assert attachment.locators[0].temporary is True
        uploaded_path = Path(attachment.locators[0].value)
        assert uploaded_path.read_bytes() == content
    finally:
        frontend.stop()
        app.stop()
    assert uploaded_path is not None
    assert not uploaded_path.exists()


def test_native_test_page_transcribes_only_server_managed_audio(tmp_path) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    frontend._test_attachment_directory = TemporaryDirectory(  # noqa: SLF001
        prefix="beichen-native-test-", dir=tmp_path,
    )
    transcribed: list[tuple[Path, dict]] = []

    def fake_transcribe(source: str | Path, **kwargs) -> str:
        transcribed.append((Path(source), kwargs))
        return "测试转写"

    frontend.application.speech.transcribe_file = fake_transcribe  # type: ignore[method-assign]
    frontend.start()
    try:
        status, audio = request_json(
            frontend.url + "/api/test/attachments",
            method="POST",
            payload={
                "file_name": "sample.wav",
                "mime_type": "audio/wav",
                "media_type": "audio",
                "content_base64": base64.b64encode(b"audio test payload").decode(
                    "ascii"
                ),
            },
        )
        assert status == 201

        status, result = request_json(
            frontend.url + "/api/test/speech/transcribe",
            method="POST",
            payload={"attachment_id": audio["attachment_id"]},
        )
        assert status == 200
        assert result == {
            "text": "测试转写",
            "attachment_id": audio["attachment_id"],
        }
        assert len(transcribed) == 1
        assert transcribed[0][0].name.endswith("-sample.wav")
        assert transcribed[0][1] == {"trusted_inside_data_root": False}
        assert str(tmp_path) not in json.dumps(result)

        with pytest.raises(HTTPError) as path_input:
            request_json(
                frontend.url + "/api/test/speech/transcribe",
                method="POST",
                payload={"attachment_id": str(tmp_path / "sample.wav")},
            )
        assert path_input.value.code == 400
        assert len(transcribed) == 1

        status, image = request_json(
            frontend.url + "/api/test/attachments",
            method="POST",
            payload={
                "file_name": "sample.png",
                "mime_type": "image/png",
                "media_type": "image",
                "content_base64": base64.b64encode(b"image test payload").decode(
                    "ascii"
                ),
            },
        )
        assert status == 201
        with pytest.raises(HTTPError) as non_audio:
            request_json(
                frontend.url + "/api/test/speech/transcribe",
                method="POST",
                payload={"attachment_id": image["attachment_id"]},
            )
        assert non_audio.value.code == 400
        assert len(transcribed) == 1
    finally:
        frontend.stop()
        app.stop()


def test_native_test_page_synthesizes_managed_audio_without_path_disclosure(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    generated_path = tmp_path / "generated.wav"
    generated_content = b"generated audio payload"
    generated_path.write_bytes(generated_content)
    synthesized: list[tuple[str, dict]] = []

    def fake_synthesize(text: str, **kwargs) -> MediaAsset:
        synthesized.append((text, kwargs))
        return MediaAsset(
            media_type="audio",
            filename="generated.wav",
            sources=[
                MediaSource(
                    kind=MediaSourceType.LOCAL_PATH,
                    value=str(generated_path),
                    mime_type="audio/wav",
                    temporary=True,
                )
            ],
        )

    frontend.application.speech.synthesize = fake_synthesize  # type: ignore[method-assign]
    frontend.start()
    try:
        status, result = request_json(
            frontend.url + "/api/test/speech/synthesize",
            method="POST",
            payload={
                "text": "请生成一段测试语音",
                "path": str(generated_path),
            },
        )
        assert status == 201
        assert result["media_type"] == "audio"
        assert result["file_name"] == "generated.wav"
        assert result["content_url"].endswith(result["attachment_id"])
        assert str(generated_path) not in json.dumps(result)
        assert synthesized == [("请生成一段测试语音", {})]

        request = Request(
            frontend.url + result["content_url"],
            headers={"X-Yichen-Embed-Token": TEST_ACCESS_TOKEN},
        )
        with urlopen(request, timeout=5) as response:
            assert response.status == 200
            assert response.headers["Content-Type"] == "audio/wav"
            assert response.read() == generated_content

        with pytest.raises(HTTPError) as unknown:
            urlopen(
                Request(
                    frontend.url + "/api/test/attachments/att_" + "0" * 32,
                    headers={"X-Yichen-Embed-Token": TEST_ACCESS_TOKEN},
                ),
                timeout=5,
            )
        assert unknown.value.code == 404
    finally:
        frontend.stop()
        app.stop()


def test_native_frontend_xingshi_module2_read_surface_is_versioned_and_fail_closed(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    app.start()
    graph_data = (
        tmp_path / "runtime_state" / "beichen_hub" / "xingshi_graph"
    )
    assert not (graph_data / "memory.sqlite3").exists()
    assert not (graph_data / "memory_replay.sqlite3").exists()
    assert not (graph_data / "memory_archive.sqlite3").exists()
    frontend.start()
    try:
        _, catalog = request_json(frontend.url + "/api/xingshi/data/catalog")
        assert catalog == {
            "schema_version": "xingshi.module2.native_read_view.v1",
            "read_only": True,
            "datasets": [
                {
                    "dataset": dataset,
                    "title": title,
                    "description": description,
                    "group": group,
                    "read_only": True,
                }
                for dataset, title, description, group in (
                    (
                        "formal_memory_dialogue",
                        "对话记忆",
                        "正式记忆中的真实对话，只读且由数据库先筛选再分页。",
                        "memory",
                    ),
                    (
                        "formal_memory",
                        "正式记忆",
                        "由模块二正式 PostgreSQL 记忆库提供的只读投影。",
                        "memory",
                    ),
                    (
                        "system_log",
                        "共享系统诊断",
                        "由共享系统事件日志提供的运行、维护与故障事实；不是模块二数据库表。",
                        "operations",
                    ),
                    (
                        "daily_events",
                        "每日事件",
                        "按日期截止的事件整理投影；不建立独立日记表。",
                        "journals",
                    ),
                    ("weekly_journals", "周记", "按完整周边界整理的周记。", "journals"),
                    (
                        "monthly_journals",
                        "月记",
                        "按完整月边界整理的月记。",
                        "journals",
                    ),
                    (
                        "yearly_journals",
                        "年记",
                        "按完整年边界整理的年记。",
                        "journals",
                    ),
                    ("cognition", "认知", "北辰当前认知及其修订来源。", "cognition"),
                    (
                        "temporary_knowledge",
                        "临时知识",
                        "仅按确认顺序追加的临时知识条目。",
                        "cognition",
                    ),
                    (
                        "social_relationships",
                        "社会关系",
                        "以人物为单位的关系记录与关系图投影。",
                        "social",
                    ),
                    (
                        "social_organizations",
                        "社会组织",
                        "组织、成员与组织关系的被动查询投影。",
                        "social",
                    ),
                    (
                        "notebook",
                        "主动笔记",
                        "北辰 Notebook V3 主动笔记的只读投影。",
                        "notebook",
                    ),
                    (
                        "governance_votes",
                        "治理投票",
                        "核心管理员投票任务及其公开状态。",
                        "governance",
                    ),
                    (
                        "schedule_status",
                        "调度状态",
                        "模块二整理、补写、冻结与等待状态。",
                        "operations",
                    ),
                )
            ],
        }

        original_reader = app.xingshi_module2_read_view
        app.xingshi_module2_read_view = None  # type: ignore[method-assign]
        _, unavailable = request_json(
            frontend.url + "/api/xingshi/data?dataset=formal_memory"
        )
        assert unavailable == {
            "schema_version": "xingshi.module2.native_read_view.v1",
            "dataset": "formal_memory",
            "title": "正式记忆",
            "description": "由模块二正式 PostgreSQL 记忆库提供的只读投影。",
            "group": "memory",
            "read_only": True,
            "state": "unavailable",
            "reason_code": "xingshi.module2.read_port_unavailable",
            "entries": [],
            "next_cursor": None,
            "metadata": {},
        }
        app.xingshi_module2_read_view = original_reader  # type: ignore[method-assign]

        _, shared_system_log = request_json(
            frontend.url + "/api/xingshi/data?dataset=system_log"
        )
        assert shared_system_log["dataset"] == "system_log"
        assert shared_system_log["state"] == "available"
        assert shared_system_log["metadata"] == {
            "storage_backend": "shared_system_event_journal",
            "provider": "beichen_hub.system_event_journal",
            "diagnostic_endpoint": "/api/system_events",
            "module2_table": False,
        }
        assert isinstance(shared_system_log["entries"], list)
        original_system_event_reader = app.runtime_evidence.latest_system_events
        app.runtime_evidence.latest_system_events = (  # type: ignore[method-assign]
            lambda **_kwargs: (_ for _ in ()).throw(
                RuntimeError("shared provider failed")
            )
        )
        _, unavailable_system_log = request_json(
            frontend.url + "/api/xingshi/data?dataset=system_log"
        )
        assert unavailable_system_log["state"] == "unavailable"
        assert unavailable_system_log["reason_code"] == (
            "xingshi.shared_system_log.provider_unavailable"
        )
        assert unavailable_system_log["entries"] == []
        assert unavailable_system_log["metadata"]["diagnostic_endpoint"] == (
            "/api/system_events"
        )
        assert unavailable_system_log["metadata"]["module2_table"] is False
        app.runtime_evidence.latest_system_events = (  # type: ignore[method-assign]
            original_system_event_reader
        )

        app.xingshi_module2_read_view = (  # type: ignore[method-assign]
            lambda dataset, *, limit, cursor: (_ for _ in ()).throw(
                RuntimeError("reader failed")
            )
        )
        _, failed_reader = request_json(
            frontend.url + "/api/xingshi/data?dataset=formal_memory"
        )
        assert failed_reader["state"] == "unavailable"
        assert failed_reader["reason_code"] == "xingshi.module2.read_port_failed"
        assert failed_reader["entries"] == []
        app.xingshi_module2_read_view = original_reader  # type: ignore[method-assign]

        _, notebook = request_json(
            frontend.url + "/api/xingshi/data?dataset=notebook"
        )
        assert notebook["schema_version"] == "xingshi.module2.native_read_view.v1"
        assert notebook["dataset"] == "notebook"
        assert notebook["state"] == "available"
        assert notebook["read_only"] is True
        assert notebook["metadata"]["storage_backend"] == "sqlite_notebook_only"
        assert {
            entry["field_key"] for entry in notebook["entries"]
        } == {
            "current_inner_state",
            "ideas_and_wishes",
            "temporary_memo",
            "self_reflection_reference",
            "interests_and_arrangements",
            "emotion_calibration",
        }
        assert all(
            set(entry)
            == {
                "field_key",
                "display_name",
                "guidance",
                "content",
                "reason",
                "expression_scope",
                "revision",
                "modified_at",
                "modified_by",
            }
            for entry in notebook["entries"]
        )
        assert set(notebook["metadata"]["notebook_sections"]) == {
            "current_inner_state",
            "ideas_and_wishes",
            "temporary_memo",
            "self_reflection_reference",
            "interests_and_arrangements",
            "emotion_calibration",
        }
        _, schedule = request_json(
            frontend.url + "/api/xingshi/data?dataset=schedule_status"
        )
        assert schedule["schema_version"] == "xingshi.module2.native_read_view.v1"
        assert schedule["state"] == "unavailable"
        assert schedule["read_only"] is True
        assert schedule["reason_code"] == (
            "xingshi.organizer.schedule.desktop_host_required"
        )
        assert schedule["metadata"]["provider"] == (
            "xingshi_organizer_schedule_status"
        )
        with pytest.raises(HTTPError) as read_only_write:
            request_json(
                frontend.url + "/api/xingshi/data",
                method="POST",
                payload={"dataset": "formal_memory", "entries": [{"content": "x"}]},
            )
        assert read_only_write.value.code == 404
    finally:
        frontend.stop()
        app.stop()


def test_xingshi_formal_host_waits_for_verified_ready_before_posting(tmp_path) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
        embedded=True,
    )
    try:
        html = frontend._page("/xingshi/data")  # noqa: SLF001
        start = html.index("<script>") + len("<script>")
        end = html.index("</script>", start)
        script = html[start:end]
        helper_start = script.index("const XINGSHI_FORMAL_REQUEST_SOURCE")
        helper_end = script.index(
            "const XINGSHI_ORGANIZER_SCHEDULE_STATUS_VERSION", helper_start
        )
        helper = script[helper_start:helper_end]
        harness = f"""
const vm = require('vm');
const source = {json.dumps(helper)};
const posts = [];
const handlers = [];
const parent = {{
  postMessage(message, targetOrigin) {{ posts.push({{message, targetOrigin}}); }}
}};
const window = {{
  parent,
  addEventListener(_kind, handler) {{ handlers.push(handler); }}
}};
const context = {{
  window,
  embedded: true,
  crypto: {{ randomUUID: () => 'formal-request-1' }},
  setTimeout,
  clearTimeout
}};
vm.runInNewContext(source + "\\nglobalThis.request = xingshiFormalHostRequest;", context);
const dispatch = (data, origin) => handlers.forEach(handler => handler({{
  source: parent,
  origin,
  data
}}));
(async () => {{
  const pending = context.request('settings_get', {{}});
  await Promise.resolve();
  if (posts.length !== 0) throw new Error('request posted before Ready');
  dispatch({{
    source: 'yichen.desktop.xingshi_formal', version: 1, ready: true
  }}, 'null');
  await Promise.resolve();
  if (posts.length !== 0) throw new Error('untrusted Ready released request');
  dispatch({{
    source: 'yichen.desktop.xingshi_formal', version: 1, ready: true
  }}, 'https://tauri.localhost');
  await Promise.resolve();
  if (posts.length !== 1) throw new Error('request was not posted after Ready');
  if (posts[0].targetOrigin !== 'https://tauri.localhost') throw new Error('unsafe target origin');
  const request = posts[0].message;
  let settled = false;
  pending.then(() => {{ settled = true; }});
  dispatch({{
    source: 'yichen.desktop.xingshi_formal', version: 1,
    request_id: request.request_id, ok: true, result: ['untrusted']
  }}, 'https://attacker.invalid');
  await new Promise(resolve => setTimeout(resolve, 0));
  if (settled) throw new Error('untrusted response resolved request');
  dispatch({{
    source: 'yichen.desktop.xingshi_formal', version: 1,
    request_id: request.request_id, ok: true, result: ['ready']
  }}, 'https://tauri.localhost');
  const result = await pending;
  if (JSON.stringify(result) !== '["ready"]') throw new Error('response mismatch');
  console.log('xingshi-formal-ready-ok');
}})().catch(error => {{ console.error(error.stack || error); process.exitCode = 1; }});
"""
        script_path = tmp_path / "xingshi_formal_ready_harness.cjs"
        script_path.write_text(harness, encoding="utf-8")
        completed = subprocess.run(
            ["node", str(script_path)],
            check=True,
            capture_output=True,
            text=True,
        )
        assert "xingshi-formal-ready-ok" in completed.stdout
    finally:
        app.stop()


def test_governance_host_waits_for_verified_ready_before_posting(tmp_path) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    _frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
        embedded=True,
    )
    try:
        script = (
            Path(__file__).parents[2]
            / "core"
            / "beichen_hub"
            / "native_ui"
            / "bridges.js"
        ).read_text(encoding="utf-8")
        helper_start = script.index("const BEICHEN_GOVERNANCE_REQUEST_SOURCE")
        helper_end = script.index("const BEICHEN_SETTINGS_REQUEST_SOURCE", helper_start)
        helper = script[helper_start:helper_end]
        harness = f"""
const vm = require('vm');
const source = {json.dumps(helper)};
const posts = [];
const handlers = [];
const parent = {{
  postMessage(message, targetOrigin) {{ posts.push({{message, targetOrigin}}); }}
}};
const window = {{
  parent,
  addEventListener(_kind, handler) {{ handlers.push(handler); }}
}};
const context = {{
  window,
  embedded: true,
  crypto: {{ randomUUID: () => 'governance-request-1' }},
  setTimeout,
  clearTimeout
}};
vm.runInNewContext(source + "\\nglobalThis.request = beichenGovernanceHostRequest;", context);
const dispatch = (data, origin) => handlers.forEach(handler => handler({{
  source: parent,
  origin,
  data
}}));
(async () => {{
  const pending = context.request('group_list', {{}});
  await Promise.resolve();
  if (posts.length !== 0) throw new Error('request posted before Ready');
  dispatch({{
    source: 'yichen.desktop.governance',
    version: 1,
    ready: true
  }}, 'null');
  await Promise.resolve();
  if (posts.length !== 0) throw new Error('untrusted Ready released request');
  dispatch({{
    source: 'yichen.desktop.governance',
    version: 1,
    ready: true
  }}, 'https://tauri.localhost');
  await Promise.resolve();
  if (posts.length !== 1) throw new Error('request was not posted after Ready');
  if (posts[0].targetOrigin !== 'https://tauri.localhost') throw new Error('unsafe target origin');
  const request = posts[0].message;
  if (request.source !== 'yichen.beichen.governance' || request.request_id !== 'governance-request-1')
    throw new Error('request envelope mismatch');
  let settled = false;
  pending.then(() => {{ settled = true; }});
  dispatch({{
    source: 'yichen.desktop.governance',
    version: 1,
    request_id: request.request_id,
    ok: true,
    result: ['untrusted']
  }}, 'https://attacker.invalid');
  await new Promise(resolve => setTimeout(resolve, 0));
  if (settled) throw new Error('untrusted response resolved request');
  dispatch({{
    source: 'yichen.desktop.governance',
    version: 1,
    request_id: request.request_id,
    ok: true,
    result: ['ready']
  }}, 'https://tauri.localhost');
  const result = await pending;
  if (JSON.stringify(result) !== '["ready"]') throw new Error('response mismatch');
  console.log('governance-ready-ok');
}})().catch(error => {{ console.error(error.stack || error); process.exitCode = 1; }});
"""
        script_path = tmp_path / "governance_ready_harness.cjs"
        script_path.write_text(harness, encoding="utf-8")
        completed = subprocess.run(
            ["node", str(script_path)],
            check=True,
            capture_output=True,
            text=True,
        )
        assert "governance-ready-ok" in completed.stdout
    finally:
        app.stop()


def test_module01_pages_expose_versioned_runtime_settings(
    tmp_path,
) -> None:
    from core.beichen_hub import native_frontend

    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    app.start()
    try:
        html = frontend._page("/settings")  # noqa: SLF001
        ui_root = Path(native_frontend.__file__).with_name("native_ui")
        activity_script = (ui_root / "status.js").read_text(encoding="utf-8")
        runtime_script = (ui_root / "persona-runtime.js").read_text(encoding="utf-8")
        assert activity_script in html
        assert runtime_script in html
        assert "loadModule01Activity(body, isCurrent)" in activity_script
        assert "loadModule01RuntimeSettings(body, isCurrent)" in activity_script
        module01_script = activity_script + "\n" + runtime_script

        for token in (
            'data-section="activity">内部活动',
            'data-section="runtime">运行设置',
            "/api/module01/activity",
            "/api/module01/settings",
            "排队不等于北辰已经接收",
            "标准化 / M01",
            "可靠发送",
            "逻辑 Run 并发",
            "因逻辑问题暂时关闭；当前固定为 1。",
            "并发状态",
            "暂时关闭",
            "最终生效",
            "上下文上限",
            "软预算与续批",
            "紧急硬边界",
            "saveModule01Runtime",
            "runtimeMaxContext",
            "runtimeNoProgressWindows",
            "runtimeCrashFuse",
            "下一安全边界生效",
        ):
            assert token in module01_script
        assert "personalityModelSaveRevision(" in module01_script
        assert re.search(r"expected_revision\s*:\s*Number\(value\.revision\s*\?\?\s*0\)", module01_script)
        assert 'data-section="terminal"' not in module01_script
        assert 'data-section="records"' not in module01_script
        assert "fallback_chat" not in module01_script
        assert "maxTools" not in module01_script
        assert "maxInvocations" not in module01_script
        assert "/api/hub/settings" not in module01_script
        assert "只读设置接口 TODO" not in module01_script
        assert "revision_api_unavailable" not in module01_script
        assert re.search(
            r'id="module01Concurrency"[^>]*value="1"[^>]*readonly[^>]*disabled',
            module01_script,
        )
        assert "max=\"32\"" not in module01_script
        assert "concurrency > 64" not in module01_script
        assert "const concurrency = 1;" in module01_script

        activity = frontend._module01_activity_payload()  # noqa: SLF001
        assert activity["projection_source"]["ui_is_fact_source"] is False
        assert [item["id"] for item in activity["stages"]] == [
            "queued",
            "received",
            "standardized_m01",
            "model",
            "tool",
            "waiting_recovery",
            "output",
            "reliable_delivery",
        ]
        assert {
            item["id"]: item["count_scope"] for item in activity["stages"]
        } == {
            "queued": "global",
            "received": "recent_sample",
            "standardized_m01": "recent_sample",
            "model": "recent_sample",
            "tool": "recent_sample",
            "waiting_recovery": "global",
            "output": "global",
            "reliable_delivery": "global",
        }
        assert activity["coverage"]["correlated_run_limit"] == 32
        assert activity["limitations"][0]["code"] == (
            "module01.activity.position_list_api_unavailable"
        )

        runtime_settings = frontend._module01_settings_payload()  # noqa: SLF001
        assert runtime_settings["personality_model"]["user_max_concurrency"] == 1
        assert runtime_settings["personality_model"]["revision"] == 0
        assert runtime_settings["revision"] == 0
        assert runtime_settings["context_limits"]["max_context_tokens"] > 0
        assert runtime_settings["soft_budget"]["initial"]["model_invocations"] > 0
        assert runtime_settings["controls"]["personality_model"]["writable"] is True
        assert runtime_settings["controls"]["context_limits"]["writable"] is True
        assert runtime_settings["controls"]["soft_budget"]["writable"] is True
        assert runtime_settings["controls"]["emergency_boundaries"][
            "writable"
        ] is True
        assert runtime_settings["compatibility"][
            "hidden_from_module01_primary_settings"
        ] == [
            "fallback_chat",
            "qq_reply_model",
            "max_model_invocations",
            "max_tool_calls",
        ]
    finally:
        app.stop()


def test_settings_edits_persona_and_work_modes_before_password_save(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    try:
        html = frontend._page("/settings")  # noqa: SLF001
        settings_start = html.index("async function loadSettings(")
        settings_end = html.index(
            "async function loadModule01RuntimeSettings(", settings_start
        )
        settings_script = html[settings_start:settings_end]
        assert 'data-section="persona">人格与工作状态' in settings_script
        assert re.search(r"if\s*\(section\s*===\s*['\"]persona['\"]\)\s*await loadHub\(body,\s*isCurrent\)", settings_script)

        persona_start = html.index("async function loadHub(")
        persona_end = html.index("async function loadAutomation(", persona_start)
        persona_script = html[persona_start:persona_end]
        assert re.search(r'id="personality"[^>]*aria-label="主人格提示词"[^>]*maxlength="32768"', persona_script)
        assert 'class="modeTitle" maxlength="128" readonly' not in persona_script
        assert 'class="modePrompt" readonly' not in persona_script
        assert 'id="addMode"' in persona_script
        assert "dialog.showModal()" in persona_script
        assert re.search(r"hostRequest\(\s*['\"]credential_override_adopt['\"]", persona_script)
        assert re.search(r"hostRequest\(\s*['\"]proposal_create['\"]\s*,\s*candidate\s*\)", persona_script)
        assert "work_modes: modes" in persona_script
        assert 'id="saveBasicPersona"' in persona_script
        assert "work_mode_selection:" in persona_script
        assert 'id="savePersonality"' not in persona_script
        assert 'id="saveAppearance"' not in persona_script
    finally:
        app.stop()


def test_persona_settings_password_save_preserves_drafts_and_targets_mode(tmp_path) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    try:
        frontend = app.create_native_frontend(
            port=0, access_token=TEST_ACCESS_TOKEN, embedded=True
        )
        html = frontend._page("/hub")  # noqa: SLF001
        source = html[
            html.index("function avatarImageHeader(") : html.index("async function loadModule01RuntimeSettings(")
        ]
        # Execute the actual settings controller against a small DOM and native bridge.
        harness = "const source = " + json.dumps(source) + ";\n" + r"""
const assert = require('node:assert/strict');
const vm = require('node:vm');
const elements = new Map();
const decode = value => String(value).replaceAll('&quot;', '"').replaceAll('&lt;', '<')
  .replaceAll('&gt;', '>').replaceAll('&#39;', "'").replaceAll('&amp;', '&');
class Element {
  constructor(id='') { this.id=id; this.value=''; this.children=[]; this.isConnected=true; this.attributes={}; }
  set innerHTML(html) {
    this.html=html;
    for (const child of this.children) child.isConnected=false;
    this.children=[];
    for (const match of html.matchAll(/<([a-z]+)\b([^>]*\bid="([^"]+)"[^>]*)>/g)) {
      const element=new Element(match[3]);
      element.value=decode(match[2].match(/\bvalue="([^"]*)"/)?.[1]||'');
      element.readOnly=/\breadonly\b/.test(match[2]);
      element.disabled=/\bdisabled\b/.test(match[2]);
      if(match[1]==='textarea')element.value=decode(html.slice(match.index+match[0].length).split('</textarea>')[0]);
      elements.set(element.id,element);this.children.push(element);
    }
    if(this.id==='workModes')this.rows=this.parseRows(html);
    if(this.id==='personaSaveVoter')this.value=decode(html.match(/<option value="([^"]*)"/)?.[1]||'');
  }
  parseRows(html) {
    return Array.from(html.matchAll(/<div class="workModeRow">([\s\S]*?)<\/div>/g),match=>{
      const row=new Element(),fields={};
      for(const name of ['modeId','modeTitle','modePrompt']) {
        const field=new Element(),tag=match[1].match(new RegExp('<(input|textarea|button)\\b[^>]*class="'+name+'"[^>]*>'));
        field.value=decode(name==='modePrompt'?match[1].slice(tag.index+tag[0].length).split('</textarea>')[0]:tag[0].match(/value="([^"]*)"/)?.[1]||'');
        field.readOnly=/\breadonly\b/.test(tag[0]);
        field.closest=selector=>selector==='.workModeRow'?row:selector==='.'+name?field:null;
        fields[name]=field;
      }
      row.querySelector=selector=>fields[selector.slice(1)];return row;
    });
  }
  insertAdjacentHTML(_position,html) { this.rows.push(...this.parseRows(html)); }
  querySelectorAll(selector) {
    if(selector==='[aria-invalid="true"]')return [...elements.values(),...(elements.get('workModes')?.rows||[]).flatMap(row=>['.modeId','.modeTitle','.modePrompt'].map(name=>row.querySelector(name)))].filter(item=>item.attributes['aria-invalid']==='true');
    return selector==='.workModeRow'?this.rows:this.rows.map(row=>row.querySelector(selector));
  }
  setAttribute(key,value) { this.attributes[key]=value; }
  removeAttribute(key) { delete this.attributes[key]; }
  showModal() { this.open=true; }
  close() { this.open=false; }
  focus() { this.focused=true; }
}
const byId=id=>elements.get(id),calls=[],proposals=new Map();
const revisionFor = value => require('node:crypto').createHash('sha256').update(String(value)).digest('hex');
let revisionSequence=0;
const avatarDataUrl='data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a3ioAAAAASUVORK5CYII=';
const avatarBytes=Buffer.from(avatarDataUrl.split(',')[1],'base64');
const avatarFile={type:'image/png',size:avatarBytes.length,data:avatarDataUrl,
  slice:(start,end)=>({arrayBuffer:async()=>Uint8Array.from(avatarBytes.subarray(start,end)).buffer})};
const invalidRevisions=[0,undefined,null,'','a'.repeat(63),'a'.repeat(65),'A'.repeat(64),'g'.repeat(64),'a'.repeat(64)+'\n'];
const settings={basic_persona_revision:revisionFor(revisionSequence),appearance:{ai_name:'Original name',avatar_data_url:null},persona:{personality:'Original personality',work_modes:[{mode_id:1,title:'Default',prompt:''}],active_work_modes:{'native:self':1}}};
let allowPassword=false, readbackFails=false, adoptionError='', adoptionTimeout=false, createTimeout=false, receiptFailure=null, settingsReads=0, promptReads=0, scopeFails=false;
const context={app:new Element('app'),byId,jsonBody:JSON.stringify,
  updateAssistantAppearance:appearance=>{assert.equal(appearance.ai_name,'Draft name');},
  embedded:true,window:Object.assign(new EventTarget(),{parent:{}}),
  FileReader:class { readAsDataURL(file) {this.result=file.data;this.onload();} },
  createImageBitmap:async file=>{assert.equal(file,avatarFile);return {width:1,height:1,close(){}};},
  escapeHtml:value=>String(value).replaceAll('&','&amp;').replaceAll('"','&quot;').replaceAll('<','&lt;'),
  api:async(path,body)=>{assert.equal(path,'/api/hub/settings?include_prompt_preview=false');assert.equal(body,undefined);settingsReads++;if(readbackFails)throw new Error('readback_unavailable');return structuredClone(settings)},
  beichenSettingsHostRequest:async(action,payload)=>{
    if(action==='work_mode_read'){if(scopeFails)throw new Error('scope_unavailable');return {scope_key:'native:self',target_work_mode_id:1};}
    assert.equal(action,'prompt_read');promptReads++;return {state:'available',source:payload.source,content:'Readonly '+payload.work_mode_id};
  },
  beichenGovernanceHostRequest:async(action,payload)=>{
    if(action==='beichen_core_status')return {enabled:false,governance_revision:1};
    calls.push({action,payload:JSON.parse(JSON.stringify(payload))});
    if(action==='core_list')return [{person_id:'self',status:'active'}];
        if(action==='proposal_create'){
          if(createTimeout)throw new Error('beichen.governance_desktop_host_timeout');
          const proposal={proposal_id:'proposal-'+proposals.size,state:'pending',candidate:structuredClone(payload)};
      proposals.set(proposal.proposal_id,proposal);return proposal;
    }
    if(action==='proposal_get'){
      const proposal=proposals.get(payload.proposal_id);
      return {proposal,failure_code:proposal.failure_code||null};
    }
        if(action==='credential_override_adopt'){
          assert.equal(payload.voter_person_id,'self');assert.ok(payload.password);
          if(!allowPassword)throw new Error('governance_credential.authentication_failed');
          if(adoptionError)throw new Error(adoptionError);
          const proposal=proposals.get(payload.proposal_id),candidate=proposal.candidate.basic_persona;
          if(receiptFailure){
            if(receiptFailure==='beichen.governance.content_apply_unavailable'){
              proposal.state='applying';throw new Error(receiptFailure);
            }
            proposal.state='apply_failed';proposal.failure_code=receiptFailure==='missing'?null:receiptFailure;return proposal;
          }
          assert.equal(candidate.expected_base_revision,settings.basic_persona_revision);
          settings.persona.personality=candidate.personality;
          settings.persona.work_modes=structuredClone(candidate.work_modes);
          settings.appearance=structuredClone(candidate.appearance);
          settings.persona.active_work_modes[candidate.work_mode_selection.scope_key]=candidate.work_mode_selection.mode_id;
          settings.basic_persona_revision=revisionFor(++revisionSequence);
          proposal.state='applied';
          if(adoptionTimeout)throw new Error('beichen.governance_desktop_host_timeout');
          return proposal;
    }
    throw new Error('Unexpected action '+action);
  }
};
vm.runInNewContext(source+'\nglobalThis.load = loadHub;',context);
(async()=>{
  await context.load();
  assert.equal(byId('personality').readOnly,false);
  assert.equal(byId('personaPromptContent').readOnly,true);
  byId('personality').value='Draft personality';
  byId('aiName').value='Draft name';
  byId('avatarFile').files=[avatarFile];
  await byId('avatarFile').onchange();
  assert.equal(byId('avatarPreview').src,avatarDataUrl);
  byId('avatarFile').files=[{type:'image/png',size:30,
    slice:()=>({arrayBuffer:async()=>new ArrayBuffer(30)})}];
  await byId('avatarFile').onchange();
  assert.match(byId('state').textContent,/头像图片头无效/);
  assert.equal(byId('avatarPreview').src,avatarDataUrl);
  byId('avatarFile').files=[avatarFile];
  await byId('avatarFile').onchange();
  byId('addMode').onclick();
  const modes=byId('workModes'),row=modes.rows[1];
  row.querySelector('.modeId').value='7';
  row.querySelector('.modeTitle').value='Research';
  row.querySelector('.modePrompt').value='Investigate first';
  modes.oninput();byId('activeWorkModeTarget').value='7';
  const assertDraft=()=>{
    assert.equal(byId('personality').value,'Draft personality');
    assert.equal(byId('aiName').value,'Draft name');
    assert.equal(byId('avatarPreview').src,avatarDataUrl);
    assert.equal(row.querySelector('.modeTitle').value,'Research');
    assert.equal(row.querySelector('.modePrompt').value,'Investigate first');
    assert.equal(byId('activeWorkModeTarget').value,'7');
  };
  byId('promptSource').value='latest';await byId('promptSource').onchange();
  byId('promptSource').value='configuration';await byId('promptSource').onchange();
  assert.equal(settingsReads,1);assert.equal(promptReads,2);assertDraft();
  await byId('saveBasicPersona').onclick();
  assert.equal(byId('personaSaveDialog').open,true);
  assert.deepEqual(calls.map(call=>call.action),['core_list']);
  byId('personaSavePassword').value='cancelled-secret';
  byId('cancelPersonaSave').onclick();
  assert.equal(byId('personaSavePassword').value,'');
  assert.equal(byId('personality').value,'Draft personality');
  assert.equal(calls.length,1);
  await byId('saveBasicPersona').onclick();
  byId('personaSavePassword').value='wrong-secret';
  await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/密码不正确.*未保存/);
  assert.equal(byId('personaSaveDialog').open,true);
  assert.equal(byId('personality').value,'Draft personality');
  assert.equal(byId('personaSavePassword').value,'');
  assertDraft();assert.equal(settingsReads,1);
  allowPassword=true;
  adoptionError='governance_credential.forbidden';
  byId('personaSavePassword').value='secret';await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/核心管理员无权保存.*未保存/);
  assertDraft();assert.equal(settingsReads,1);
  adoptionError='';
  readbackFails=true;
  byId('personaSavePassword').value='right-secret';
  await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/已提交但回读验证失败.*proposal-0/);
  assertDraft();assert.equal(byId('personaSavePassword').value,'');
  const adopted=calls.filter(call=>call.action==='credential_override_adopt').length;
  readbackFails=false;
  await byId('confirmPersonaSave').onclick();
  assert.equal(calls.filter(call=>call.action==='credential_override_adopt').length,adopted);
  assert.equal(calls.filter(call=>call.action==='proposal_create').length,1);
  assert.ok(calls.some(call=>call.action==='proposal_get'));
  assert.equal(byId('personaSaveDialog').open,false);
  const created=calls.filter(call=>call.action==='proposal_create');
  assert.equal(created.length,1);
  assert.equal(created[0].payload.kind,'persona_update');
  const basic=created[0].payload.basic_persona;
  assert.equal(basic.personality,'Draft personality');assert.equal(basic.appearance.ai_name,'Draft name');
  assert.equal(basic.appearance.avatar_data_url,avatarDataUrl);
  assert.equal(basic.work_modes[0].prompt,'');
  assert.equal(basic.work_modes[1].mode_id,7);assert.equal(basic.work_mode_selection.mode_id,7);
  assert.equal(basic.work_mode_selection.scope_key,'native:self');
  assert.equal(row.querySelector('.modeId').readOnly,true);
  assertDraft();
  // CAS and precise backend validation never reload or overwrite any draft.
  await byId('saveBasicPersona').onclick();
  adoptionError='beichen.governance.base_revision_mismatch';
  byId('personaSavePassword').value='secret';
  const readsBefore=settingsReads;
  await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/当前配置已被其他操作修改.*未保存/);
  assert.equal(settingsReads,readsBefore);assertDraft();
  const previousRevision=settings.basic_persona_revision;
  const callsBeforeReview=calls.length;
  for(const invalid of invalidRevisions){
    settings.basic_persona_revision=invalid;
    await byId('reviewPersonaConflict').onclick();
    assert.match(byId('personaSaveError').textContent,/读取冲突详情失败/);
    assert.equal(byId('acceptPersonaRevision').hidden,true);
    byId('acceptPersonaRevision').onclick();
    assertDraft();assert.equal(calls.length,callsBeforeReview);
  }
  settings.basic_persona_revision=revisionFor(++revisionSequence);settings.appearance.ai_name='Concurrent name';
  const reviewedRevision=settings.basic_persona_revision;
  assert.notEqual(reviewedRevision,previousRevision);
  await byId('reviewPersonaConflict').onclick();
  assert.match(byId('personaConflictDetails').value,/AI 名称.*\n最新配置：Concurrent name\n当前草稿：Draft name/);
  assertDraft();assert.equal(calls.length,callsBeforeReview);
  byId('acceptPersonaRevision').onclick();
  assertDraft();assert.equal(calls.length,callsBeforeReview);
  adoptionError='beichen.governance.candidate_input_invalid.work_modes.1.prompt.string_too_long';
  byId('personaSavePassword').value='secret';await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/工作状态第 2 行的提示词：内容过长/);
  assert.equal(calls.filter(call=>call.action==='proposal_create').at(-1).payload.basic_persona.expected_base_revision,reviewedRevision);
  assert.equal(row.querySelector('.modePrompt').attributes['aria-invalid'],'true');assertDraft();
  adoptionError='';adoptionTimeout=true;
  byId('personaSavePassword').value='secret';await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/提交结果尚未确认.*proposal-2/);assertDraft();
  const beforeQuery=calls.filter(call=>call.action==='credential_override_adopt').length;
  adoptionTimeout=false;await byId('confirmPersonaSave').onclick();
  assert.equal(calls.filter(call=>call.action==='credential_override_adopt').length,beforeQuery);
  assert.equal(byId('personaSaveDialog').open,false);
  byId('addMode').onclick();
  const duplicate=modes.rows[2];
  duplicate.querySelector('.modeId').value='7';
  duplicate.querySelector('.modePrompt').value='Duplicate';
  await byId('saveBasicPersona').onclick();
  assert.equal(byId('personaSaveHost').children.length,0);
  assert.equal(calls.filter(call=>call.action==='proposal_create').length,3);
  assert.match(byId('state').textContent,/第 3 行的编号/);assert.equal(duplicate.querySelector('.modeId').focused,true);
  assertDraft();
  // Trusted scope is mandatory; a failed read cannot silently omit current selection.
  scopeFails=true;await context.load();
  await byId('saveBasicPersona').onclick();
  assert.match(byId('state').textContent,/当前工作状态.*未能确认/);
  assert.equal(calls.filter(call=>call.action==='proposal_create').length,3);
  byId('aiName').value='Scope retry draft';
  scopeFails=false;await byId('saveBasicPersona').onclick();
  assert.equal(byId('personaSaveDialog').open,true);
  assert.equal(byId('aiName').value,'Scope retry draft');
  byId('cancelPersonaSave').onclick();
  await context.load();
  byId('personality').value='Unconfirmed draft';
  createTimeout=true;await byId('saveBasicPersona').onclick();
  byId('personaSavePassword').value='secret';await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/提交结果尚未确认.*创建候选/);
  await byId('confirmPersonaSave').onclick();
  assert.match(byId('personaSaveError').textContent,/未获得提案编号.*不会重复创建/);
  assert.equal(calls.filter(call=>call.action==='proposal_create').length,4);
  assert.equal(byId('personality').value,'Unconfirmed draft');
  byId('cancelPersonaSave').onclick();
  assert.match(byId('state').textContent,/提交结果尚未确认/);
  await byId('saveBasicPersona').onclick();
  byId('personaSavePassword').value='not-resent';await byId('confirmPersonaSave').onclick();
  assert.equal(byId('personaSavePassword').value,'');
  byId('cancelPersonaSave').onclick();
  assert.match(byId('state').textContent,/提交结果尚未确认/);
  assert.equal(calls.filter(call=>call.action==='proposal_create').length,4);
  createTimeout=false;
  for(const [failure,expected] of [
    ['beichen.governance.persona.base_revision_mismatch',/当前配置已被其他操作修改/],
    ['beichen.governance.content_apply_failed',/配置应用/],
    ['beichen.governance.content_apply_unavailable',/配置应用或持久化步骤中断.*保存结果尚未确认/],
    ['missing',/历史回执未记录具体失败原因/],
  ]){
    receiptFailure=failure;await context.load();
    byId('personality').value='Receipt failure draft';
    const readsBefore=settingsReads;
    await byId('saveBasicPersona').onclick();
    byId('personaSavePassword').value='secret';await byId('confirmPersonaSave').onclick();
    assert.match(byId('personaSaveError').textContent,expected);
    assert.equal(byId('personality').value,'Receipt failure draft');
    assert.equal(settingsReads,readsBefore);
    const adoptedBeforeQuery=calls.filter(call=>call.action==='credential_override_adopt').length;
    await byId('confirmPersonaSave').onclick();
    assert.match(byId('personaSaveError').textContent,expected);
    assert.equal(calls.filter(call=>call.action==='credential_override_adopt').length,adoptedBeforeQuery);
    byId('cancelPersonaSave').onclick();
  }
  for(const invalid of invalidRevisions){
    settings.basic_persona_revision=invalid;await context.load();
    byId('personality').value='Invalid revision draft';
    byId('aiName').value='Invalid revision name';
    const callsBefore=calls.length;
    await byId('saveBasicPersona').onclick();
    assert.equal(byId('personaSaveHost').children.length,0);
    assert.equal(calls.length,callsBefore);
    assert.equal(byId('personality').value,'Invalid revision draft');
    assert.equal(byId('aiName').value,'Invalid revision name');
  }
  console.log('persona-save-contract-ok');
})().catch(error=>{console.error(error.stack||error);process.exitCode=1});
"""
        script_path = tmp_path / "persona_save_harness.cjs"
        script_path.write_text(harness, encoding="utf-8")
        completed = subprocess.run(
            ["node", str(script_path)], capture_output=True, text=True, check=False
        )
        assert completed.returncode == 0, completed.stderr
        assert "persona-save-contract-ok" in completed.stdout
    finally:
        app.stop()


def test_napcat_settings_ui_exposes_paged_v3_routing_and_exact_readback(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    try:
        html = frontend._page("/napcat")  # noqa: SLF001
        for token in (
            "async function loadQQV3()",
            'id="qqOutboundRows"',
            'id="qqOutboundPager"',
            'id="addQQOutbound"',
            'class="qqOutboundKind"',
            'class="qqOutboundId"',
            'class="qqOutboundLabel"',
            "verifyCandidate",
            "/api/napcat/settings",
        ):
            assert token in html
    finally:
        frontend.stop()
        app.stop()


def test_napcat_settings_page_round_trips_all_visible_fields_and_hidden_defaults(
    tmp_path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    hidden_media_root = tmp_path / "images"
    hidden_media_root.mkdir()
    hidden_settings = {
        "reply": {"forward_text_threshold": 321},
        "speech": {"tts_voice_id": "speaker-21"},
        "media": {
            "image_allowed_roots": [str(hidden_media_root)],
            "max_inline_bytes": 123456,
        },
        "forward": {
            "max_images": 7,
            "rich_text_parse_depth": 4,
            "nested_parse_depth": 3,
            "recursive_fetch_limit": 17,
        },
        "whitelist": {"log_rejected": False},
        "segmentation": {"only_llm_result": False, "mode": "paragraph"},
        "agent_output": {"merge_intermediate_messages": False},
    }
    app.napcat_settings.update(hidden_settings)
    payload = {
        "bot_qq": "30003",
        "work_mode_id": 2,
        "control_mode": "full_system",
        "outbound_targets": [
            {
                "target_kind": "private",
                "target_id": "20001",
                "label": "管理员私聊",
                "enabled": True,
                "revision": 2,
            },
            {
                "target_kind": "group",
                "target_id": "10001",
                "label": "测试群",
                "enabled": False,
                "revision": 3,
            },
        ],
        "reply": {
            "private_always_reply": False,
            "group_reply_on_mention": True,
            "group_random_reply_rate": 0.25,
            "group_regex_triggers": ["@北辰", "唤醒"],
            "wake_words": ["北辰", "助手"],
            "refused_qq_ids": ["20002"],
            "ignore_self_messages": False,
            "ignore_at_all": False,
            "at_sender_on_reply": True,
            "quote_sender_on_reply": True,
            "text_prefix": "[QQ] ",
        },
        "speech": {
            "stt_enabled": True,
            "stt_provider_id": "local",
            "stt_language": "zh-CN",
            "record_allowed_roots": [str(tmp_path)],
            "tts_enabled": True,
            "tts_provider_id": "local",
            "tts_audio_format": "wav",
            "tts_dual_output": False,
        },
        "whitelist": {"enabled": True, "allowed_ids": ["10001"]},
        "rate_limit": {
            "enabled": True,
            "window_seconds": 20,
            "max_events": 3,
            "cooldown_seconds": 5,
        },
        "content_safety": {
            "enabled": True,
            "keyword_patterns": ["badword"],
        },
        "segmentation": {
            "enabled": True,
            "interval_method": "log",
            "interval_seconds": 0.4,
            "log_base": 2.5,
            "min_interval_seconds": 0.2,
            "text_threshold": 20,
        },
        "work_mode_overrides": [
            {"target_id": "10001", "work_mode_id": 3, "label": "测试状态"}
        ],
    }

    frontend.start()
    try:
        status, saved = request_json(
            frontend.url + "/api/napcat/settings",
            method="POST",
            payload=payload,
        )
        assert status == 200
        assert saved["revision"]
        _, reread = request_json(frontend.url + "/api/napcat/settings")
        assert reread["revision"] == saved["revision"]
        assert reread["settings"]["bot_qq"] == payload["bot_qq"]
        assert reread["settings"]["work_mode_id"] == payload["work_mode_id"]
        assert reread["settings"]["control_mode"] == payload["control_mode"]
        assert reread["settings"]["outbound_targets"] == [
            {
                "schema_version": "1.0",
                **target,
            }
            for target in payload["outbound_targets"]
        ]
        for section in (
            "reply",
            "speech",
            "whitelist",
            "rate_limit",
            "content_safety",
            "segmentation",
        ):
            for field, expected in payload[section].items():
                if section == "reply" and field == "ignore_self_messages":
                    assert field not in reread["settings"][section]
                    continue
                assert reread["settings"][section][field] == expected
        assert [
            {key: item[key] for key in payload["work_mode_overrides"][0]}
            for item in reread["settings"]["work_mode_overrides"]
        ] == payload["work_mode_overrides"]

        settings = reread["settings"]
        assert settings["reply"]["forward_text_threshold"] == 321
        assert settings["speech"]["tts_voice_id"] == "speaker-21"
        for section in ("media", "forward", "agent_output"):
            for field, expected in hidden_settings[section].items():
                assert settings[section][field] == expected
        assert settings["media"]["schema_version"] == "1.0"
        assert settings["forward"]["schema_version"] == "1.0"
        assert settings["agent_output"]["schema_version"] == "1.0"
        assert settings["whitelist"]["log_rejected"] is False
        assert settings["segmentation"]["only_llm_result"] is False
        assert settings["segmentation"]["mode"] == "paragraph"
        assert app.napcat_connector.settings.outbound_targets[0].target_id == "20001"
        assert app.napcat_connector.settings.speech.tts_voice_id == "speaker-21"
    finally:
        frontend.stop()
        app.stop()

    reopened = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    try:
        reloaded = reopened.napcat_settings.load()
        assert reloaded.bot_qq == "30003"
        assert reloaded.outbound_targets[0].target_id == "20001"
        assert reloaded.outbound_targets[1].target_id == "10001"
        assert reloaded.speech.stt_enabled is True
        assert reloaded.speech.tts_enabled is True
        assert reloaded.speech.tts_voice_id == "speaker-21"
        assert reloaded.reply.forward_text_threshold == 321
        assert reloaded.media.max_inline_bytes == 123456
        assert reloaded.forward.recursive_fetch_limit == 17
        assert reloaded.whitelist.log_rejected is False
        assert reloaded.segmentation.mode == "paragraph"
        assert reloaded.agent_output.merge_intermediate_messages is False
        assert (
            reopened.napcat_connector.settings.outbound_targets
            == reloaded.outbound_targets
        )
    finally:
        reopened.stop()


def test_onebot_settings_redact_token_and_roll_back_failed_listener_change(
    tmp_path,
) -> None:
    settings_path = (
        tmp_path / "runtime_state" / "beichen_hub" / "napcat_qq_settings.json"
    )
    original_port = free_port()
    NapCatSettingsStore(settings_path, route_provider=lambda: []).update(
        {
            "reverse_websocket": {
                "host": "127.0.0.1",
                "port": original_port,
                "path": "/ws",
                "token": "private-onebot-token",
            }
        }
    )
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    occupied = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    occupied.bind(("127.0.0.1", 0))
    occupied.listen(1)
    blocked_port = int(occupied.getsockname()[1])
    app.start()
    frontend.start()
    try:
        _, before = request_json(frontend.url + "/api/onebot/settings")
        reverse = before["settings"]["reverse_websocket"]
        assert "token" not in reverse
        assert reverse["token_configured"] is True

        with pytest.raises(HTTPError) as failed:
            request_json(
                frontend.url + "/api/onebot/settings",
                method="POST",
                payload={
                    "reverse_websocket": {
                        "host": "127.0.0.1",
                        "port": blocked_port,
                        "path": "/ws",
                    }
                },
            )
        assert failed.value.code == 409
        error = json.loads(failed.value.read())
        assert error["error"] == "HUB-ONEBOT-SETTINGS-ACTIVATION-FAILED"

        restored = app.napcat_settings.load().reverse_websocket
        assert restored.port == original_port
        assert restored.token == "private-onebot-token"
        health = app.onebot_server.health()
        assert health["status"] in {"healthy", "degraded"}
        assert health["bound_port"] == original_port
    finally:
        occupied.close()
        frontend.stop()
        app.stop()


def test_corrupt_qq_settings_do_not_block_native_runtime(tmp_path) -> None:
    settings_path = (
        tmp_path / "runtime_state" / "beichen_hub" / "napcat_qq_settings.json"
    )
    settings_path.parent.mkdir(parents=True, exist_ok=True)
    damaged = b'{"reverse_websocket":'
    settings_path.write_bytes(damaged)
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    app.start()
    frontend.start()
    try:
        assert app.health()["accepting_events"] is True
        onebot_health = app.onebot_server.health()
        assert onebot_health["status"] == "failed"
        assert onebot_health["settings_error"] == {
            "code": "beichen.napcat_settings.corrupt",
            "reason": "invalid_json",
        }
        with pytest.raises(HTTPError) as failed:
            request_json(frontend.url + "/api/napcat/settings")
        assert failed.value.code == 409
        error = json.loads(failed.value.read())
        assert error["error"] == "beichen.napcat_settings.corrupt"
        assert error["reason"] == "invalid_json"
        assert settings_path.read_bytes() == damaged
    finally:
        frontend.stop()
        app.stop()


def test_embedded_frontend_requires_launch_token_and_has_no_global_chat(
    tmp_path,
) -> None:
    token = TEST_ACCESS_TOKEN
    NapCatSettingsStore(
        tmp_path / "runtime_state" / "beichen_hub" / "napcat_qq_settings.json",
        route_provider=lambda: [],
    ).update(
        {
            "reverse_websocket": {
                "host": "127.0.0.1",
                "port": free_port(),
                "path": "/ws",
                "token": None,
                "heartbeat_interval_ms": 1000,
                "reconnect_interval_ms": 1000,
            }
        }
        )
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=token,
        embedded=True,
    )
    app.start()
    frontend.start()
    try:
        with urlopen(frontend.url + "/", timeout=5) as response:
            html = response.read().decode("utf-8")
        assert re.search(r"\blet\s+path\s*=\s*['\"]/['\"]\s*;", html)
        assert re.search(r"\bconst\s+embedded\s*=\s*true\b", html)
        assert 'id="floatChat"' not in html
        assert frontend.embed_url == (f"{frontend.url}/settings#access_token={token}")

        with urlopen(frontend.url + "/channels", timeout=5) as response:
            channels_html = response.read().decode("utf-8")
            policy = response.headers["Content-Security-Policy"]
            assert response.headers["Referrer-Policy"] == "no-referrer"
            assert response.headers["X-Content-Type-Options"] == "nosniff"
        assert "default-src 'none'" in policy
        assert "connect-src 'self'" in policy
        assert "frame-ancestors tauri://localhost" in policy
        assert "北辰中枢" in channels_html
        assert not re.search(
            r"(?:\bhref|\bsrc|\bpath)\s*(?:=|===)\s*['\"]/workbench(?=[/?#'\"])",
            channels_html,
            re.IGNORECASE,
        )
        assert re.search(r"path\s*===\s*['\"]/channels['\"]", channels_html)
        assert "loadForgeChannels" in channels_html
        assert "channelIdentifierPattern" in channels_html
        assert "[!-~]{1,128}" in channels_html
        assert "渠道标识（ASCII）" in channels_html
        assert 'id="newChannelName" maxlength="128"' in channels_html
        assert 'pattern="[!-~]{1,128}"' in channels_html
        assert re.search(r"if\s*\(\s*!channelIdentifierPattern\.test\(channelId\)\s*\)", channels_html)

        with pytest.raises(HTTPError) as removed_workbench:
            urlopen(frontend.url + "/workbench", timeout=5)
        assert removed_workbench.value.code == 404

        with pytest.raises(HTTPError) as unauthorized:
            request_json(
                frontend.url + "/api/health",
                headers={"X-Yichen-Embed-Token": ""},
            )
        assert unauthorized.value.code == 401

        status, health = request_json(
            frontend.url + "/api/health",
            headers={"X-Yichen-Embed-Token": token},
        )
        assert status == 200
        assert health["hub"]["status"] == "healthy"
        assert "desktop_work_mode" not in health

        mode_url = frontend.url + "/api/health?include_desktop_work_mode=true"
        with pytest.raises(HTTPError) as unauthorized_mode:
            request_json(mode_url, headers={"X-Yichen-Embed-Token": ""})
        assert unauthorized_mode.value.code == 401
        with pytest.raises(HTTPError) as forwarded_mode:
            request_json(mode_url, headers={"X-Forwarded-For": "127.0.0.1"})
        assert forwarded_mode.value.code == 403

        desktop_scope = desktop_work_mode_scope()
        app.persona_store.upsert_work_mode(WorkModeDefinition(mode_id=2, title="Focus", prompt="private prompt"))
        app.persona_store.switch_work_mode("other-session", 1, source=WorkModeSelectionSource.USER_ACTION)
        app.persona_store.switch_work_mode(desktop_scope, 2, source=WorkModeSelectionSource.USER_ACTION)
        before_read = app.persona_store.snapshot()
        _, health = request_json(mode_url)
        assert health["desktop_work_mode"] == {"mode_id": 2, "title": "Focus"}
        assert health["desktop_work_mode"]["mode_id"] == read_desktop_work_mode(app)["target_work_mode_id"]
        assert app.persona_store.snapshot() == before_read

        standalone = app.create_native_frontend(port=0, access_token=token)
        standalone.start()
        try:
            _, standalone_health = request_json(standalone.url + "/api/health?include_desktop_work_mode=true")
            assert "desktop_work_mode" not in standalone_health
        finally:
            standalone.stop()

        request = Request(
            frontend.url + "/chat",
            headers={"X-Yichen-Embed-Token": token},
        )
        with pytest.raises(HTTPError) as hidden_chat:
            urlopen(request, timeout=5)
        assert hidden_chat.value.code == 401
    finally:
        frontend.stop()
        app.stop()


def test_frontend_default_token_and_write_request_guards(
    tmp_path,
    config_dir: Path,
) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(port=0)
    frontend.start()
    channels_path = config_dir / "channels.json"
    before = channels_path.read_bytes()
    try:
        assert len(frontend.access_token) == 64
        assert frontend.access_url == (
            f"{frontend.url}/settings#access_token={frontend.access_token}"
        )
        with pytest.raises(HTTPError) as unauthorized:
            urlopen(frontend.url + "/api/llm/channels", timeout=5)
        assert unauthorized.value.code == 401

        status, _ = request_json(
            frontend.url + "/api/llm/channels",
            headers={"X-Yichen-Embed-Token": frontend.access_token},
        )
        assert status == 200

        plaintext = Request(
            frontend.url + "/api/llm/channels",
            data=b"{}",
            method="POST",
            headers={
                "Content-Type": "text/plain",
                "X-Yichen-Embed-Token": frontend.access_token,
            },
        )
        with pytest.raises(HTTPError) as wrong_content_type:
            urlopen(plaintext, timeout=5)
        assert wrong_content_type.value.code == 415

        cross_origin = Request(
            frontend.url + "/api/llm/channels",
            data=b"{}",
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Origin": "https://attacker.example",
                "Sec-Fetch-Site": "cross-site",
                "X-Yichen-Embed-Token": frontend.access_token,
            },
        )
        with pytest.raises(HTTPError) as rejected_origin:
            urlopen(cross_origin, timeout=5)
        assert rejected_origin.value.code == 403
        assert channels_path.read_bytes() == before
    finally:
        frontend.stop()
        app.stop()


def test_native_frontend_http_workflow(tmp_path, config_dir: Path) -> None:
    NapCatSettingsStore(
        tmp_path / "runtime_state" / "beichen_hub" / "napcat_qq_settings.json",
        route_provider=lambda: [],
    ).update(
        {
            "reverse_websocket": {
                "host": "127.0.0.1",
                "port": free_port(),
                "path": "/ws",
                "token": None,
                "heartbeat_interval_ms": 1000,
                "reconnect_interval_ms": 1000,
            }
        }
        )
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    role_path = tmp_path / "runtime_state" / "beichen_hub" / "native_frontend.json"
    role_path.parent.mkdir(parents=True, exist_ok=True)
    role_path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "roles": {
                        "primary_chat": {
                            "enabled": True,
                            "channel_id": "local_a",
                            "model_id": "local_all",
                        }
                },
            }
        ),
        encoding="utf-8",
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    app.start()
    frontend.start()
    try:
        for path in (
            "/",
            "/channels",
            "/chat",
            "/trace",
            "/sequence",
            "/napcat",
            "/onebot",
            "/terminal",
            "/hub",
            "/automation",
            "/xingshi",
            "/xingshi/data",
        ):
            with urlopen(frontend.url + path, timeout=5) as response:
                assert response.status == 200
                assert "北辰中枢" in response.read().decode("utf-8")

        _, settings = request_json(frontend.url + "/api/settings")
        assert settings["routes"]
        assert settings["selected"] == {
            "channel_id": "local_a",
            "model_id": "local_all",
        }
        _, module01_activity = request_json(
            frontend.url + "/api/module01/activity"
        )
        assert module01_activity["projection_source"]["ui_is_fact_source"] is False
        assert {item["id"] for item in module01_activity["stages"]} == {
            "queued",
            "received",
            "standardized_m01",
            "model",
            "tool",
            "waiting_recovery",
            "output",
            "reliable_delivery",
        }
        _, module01_settings = request_json(
            frontend.url + "/api/module01/settings"
        )
        model_settings = module01_settings["personality_model"]
        status, module01_saved = request_json(
            frontend.url + "/api/module01/settings",
            method="POST",
            payload={
                "action": "update_personality_runtime",
                "expected_revision": model_settings["revision"],
                "personality_model": {
                    "channel_id": "local_a",
                    "model_id": "local_all",
                    "user_max_concurrency": 1,
                },
            },
        )
        assert status == 200
        assert module01_saved["receipt"]["accepted"] is True
        assert module01_saved["settings"]["personality_model"][
            "effective_concurrency"
        ] == 1
        assert app._primary_personality_route() == {  # noqa: SLF001
            "enabled": True,
            "channel_id": "local_a",
            "model_id": "local_all",
            "personality_generation": module01_saved["settings"][
                "personality_model"
            ]["generation"],
            "configuration_revision": module01_saved["settings"][
                "personality_model"
            ]["revision"],
        }
        runtime_revision = module01_saved["settings"]["revision"]
        assert module01_saved["settings"]["context_limits"]["max_model_output_tokens"] == 32_000
        with pytest.raises(HTTPError) as invalid_output_limit:
            request_json(
                frontend.url + "/api/module01/settings", method="POST",
                payload={"action": "update_runtime_policy", "expected_revision": runtime_revision,
                         "context_limits": {"max_model_output_tokens": 32_001}},
            )
        assert invalid_output_limit.value.code == 400
        assert app.agent_runner.config.max_model_output_tokens == 32_000
        status, runtime_saved = request_json(
            frontend.url + "/api/module01/settings",
            method="POST",
            payload={
                "action": "update_runtime_policy",
                "expected_revision": runtime_revision,
                "context_limits": {
                    "max_context_tokens": 32_000,
                    "max_model_output_tokens": 16_000,
                    "reserved_output_tokens": 2_000,
                    "max_transcript_bytes": 2_000_000,
                    "compaction_target_ratio": 0.7,
                },
                "soft_budget": {
                    "initial": {"tool_calls": 40},
                    "renewal": {"tool_calls": 12},
                    "no_progress_review_windows": 4,
                },
                "emergency_boundaries": {
                    "max_active_seconds": 45,
                    "interaction_timeout_seconds": 120,
                    "max_consecutive_failed_tool_batches": 5,
                    "crash_loop_fuse_count": 6,
                    "default_hard_limits": {"tool_calls": 100},
                    "default_wait_review_milliseconds": 120_000,
                },
            },
        )
        assert status == 200
        assert runtime_saved["receipt"]["actual_revision"] == runtime_revision + 1
        assert runtime_saved["settings"]["revision"] == runtime_revision + 1
        assert app.agent_runner.config.max_context_tokens == 32_000
        assert app.agent_runner.config.max_model_output_tokens == 16_000
        assert runtime_saved["settings"]["context_limits"]["max_model_output_tokens"] == 16_000
        assert app.agent_runner.config.reserved_output_tokens == 2_000
        assert app.agent_runner.config.max_model_invocations == -1
        assert app.agent_runner.config.max_tool_calls == -1
        assert app.runtime_state.responsibility_config.initial_tool_calls == 40
        assert app.runtime_state.responsibility_config.renewal_tool_calls == 12
        assert app.runtime_state.responsibilities.config.crash_loop_fuse_count == 6
        assert app.runtime_state.run_repository._crash_recovery_limit == 6  # noqa: SLF001
        assert set(settings["roles"]) == {
            "primary_chat",
            "vision",
            "tts",
            "stt",
            "embedding",
            "rerank",
        }
        _, llm_channels = request_json(frontend.url + "/api/llm/channels")
        assert llm_channels["channels"]
        assert {template["provider_id"] for template in llm_channels["templates"]} >= {
            "openai",
            "deepseek",
            "glm",
        }
        assert all("api_key" not in item for item in llm_channels["channels"])
        assert "chat" in llm_channels["operations"]
        status, updated = request_json(
            frontend.url + "/api/settings",
            method="POST",
            payload={
                "channel_id": "local_a",
                "model_id": "local_all",
            },
        )
        assert status == 200
        assert updated["selected"] == {
            "channel_id": "local_a",
            "model_id": "local_all",
        }
        status, role_update = request_json(
            frontend.url + "/api/settings",
            method="POST",
            payload={
                "roles": {
                    "embedding": {
                        "enabled": True,
                        "channel_id": "local_a",
                        "model_id": "local_all",
                    },
                    "tts": {
                        "enabled": False,
                        "channel_id": "local_a",
                        "model_id": "vits_aishell3_zh_int8",
                    },
                }
            },
        )
        assert status == 200
        assert "fallback_chat" not in role_update["roles"]
        assert role_update["roles"]["embedding"]["model_id"] == "local_all"
        assert role_update["roles"]["tts"]["enabled"] is False
        assert (
            json.loads(
                (
                    tmp_path / "runtime_state" / "beichen_hub" / "native_frontend.json"
                ).read_text(encoding="utf-8")
            )["channel_id"]
            == "local_a"
        )

        status, submission = request_json(
            frontend.url + "/api/chat",
            method="POST",
            payload={
                "text": "frontend integration",
                "session_id": "frontend-http",
            },
        )
        assert status == 202
        deliveries = []
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline and not deliveries:
            _, response = request_json(
                frontend.url
                + "/api/responses?consumer_id=http-test&limit=10"
                + f"&run_id={submission['run_id']}"
            )
            deliveries = response["deliveries"]
            if not deliveries:
                time.sleep(0.02)
        assert deliveries
        delivery = deliveries[0]
        assert delivery["response"]["run_id"] == submission["run_id"]
        assert delivery["response"]["items"][0]["text"] == "local placeholder response"
        _, ack = request_json(
            frontend.url + "/api/responses/ack",
            method="POST",
            payload={
                "response_id": delivery["response"]["response_id"],
                "consumer_id": "http-test",
                "lease_id": delivery["lease_id"],
            },
        )
        assert ack["status"] == "delivered"

        _, traces = request_json(
            frontend.url + f"/api/trace?run_id={submission['run_id']}&limit=100"
        )
        assert traces["records"]
        _, detail = request_json(
            frontend.url
            + "/api/trace?trace_record_id="
            + traces["records"][0]["trace_record_id"]
        )
        assert detail["record"]["trace_record_id"]

        _, system_events = request_json(
            frontend.url + "/api/system_events?limit=20&offset=0"
        )
        assert system_events["records"]
        assert system_events["limit"] == 20
        assert any(
            item.get("record_kind") in {"trace", "memory"}
            for item in system_events["records"]
        )
        _, terminal = request_json(frontend.url + "/api/terminal?limit=100")
        hub_health = terminal["health"]["hub"]
        assert_standalone_hub_context_is_ready(hub_health)
        assert any(
            item["category"] == "inbound_event" for item in terminal["trace_records"]
        )
        assert terminal["memory_entries"] == []
        assert all(" USER " not in item["line"] for item in terminal["terminal_lines"])
        _, hub_settings = request_json(frontend.url + "/api/hub/settings")
        assert isinstance(hub_settings["basic_persona_revision"], str)
        assert re.fullmatch(r"[0-9a-f]{64}", hub_settings["basic_persona_revision"])
        assert hub_settings["basic_persona_revision"] == app.persona_store.static_revision()
        assert "beichen_list_capabilities" in hub_settings["prompt_preview"]
        assert hub_settings["agent"]["max_model_invocations"] == -1
        with pytest.raises(HTTPError) as legacy_agent_write:
            request_json(
                frontend.url + "/api/hub/settings",
                method="POST",
                payload={"agent": {"max_active_seconds": 90}},
            )
        assert legacy_agent_write.value.code == 400
        assert app.agent_runner.config.max_active_seconds == 45
        persona_before = hub_settings["persona"]
        with pytest.raises(HTTPError) as direct_personality_write:
            request_json(
                frontend.url + "/api/hub/settings",
                method="POST",
                payload={
                    "personality": "test personality",
                    "work_modes": [
                        {"mode_id": 1, "title": "默认", "prompt": ""},
                        {
                            "mode_id": 2,
                            "title": "编程",
                            "prompt": "prefer concise code changes",
                        },
                    ]
                },
        )
        assert direct_personality_write.value.code == 400
        _, hub_after_rejected_save = request_json(frontend.url + "/api/hub/settings")
        assert (
            hub_after_rejected_save["persona"]["personality"]
            == persona_before["personality"]
        )
        assert (
            hub_after_rejected_save["persona"]["work_modes"]
            == persona_before["work_modes"]
        )
        assert app.agent_runner.config.max_active_seconds == 45
        _, automation = request_json(frontend.url + "/api/automation")
        assert {item["task_id"] for item in automation["system_tasks"]} >= {
            "schedule_event_source",
            "llm_core_health_maintenance",
            "system_event_journal_maintenance",
            "notebook_active_note_revision_maintenance",
            "module_health_maintenance",
            "agent_task_maintenance",
            "xingshi.organizer.daily_event",
            "xingshi.organizer.daily_cognition_and_temporary_knowledge",
            "xingshi.organizer.daily_relationship_and_organization",
            "xingshi.organizer.weekly",
            "xingshi.organizer.monthly",
            "xingshi.organizer.yearly",
            "xingshi.organizer.monthly_backup",
        }
        formal_tasks = [
            item
            for item in automation["system_tasks"]
            if item.get("task_type") == "xingshi_formal_task"
        ]
        assert {
            (item["task_id"], item["formal_task_kind"]) for item in formal_tasks
        } == {
            ("xingshi.organizer.daily_event", "daily_event"),
            (
                "xingshi.organizer.daily_cognition_and_temporary_knowledge",
                "daily_cognition_and_temporary_knowledge",
            ),
            (
                "xingshi.organizer.daily_relationship_and_organization",
                "daily_relationship_and_organization",
            ),
            ("xingshi.organizer.weekly", "weekly_journal"),
            ("xingshi.organizer.monthly", "monthly_journal"),
            ("xingshi.organizer.yearly", "yearly_journal"),
            ("xingshi.organizer.monthly_backup", "monthly_backup"),
        }
        assert {item["task_group_id"] for item in formal_tasks} == {"xingshi_graph"}
        assert {item["task_group_title"] for item in formal_tasks} == {"星识云图"}
        assert all(item["manual_run_supported"] for item in formal_tasks)
        assert all(
            item["health"]["completion_semantics"] == "formal_business_receipt"
            for item in formal_tasks
        )
        assert all(
            item["trigger"]["user_quiet_period_seconds"] == 900
            for item in formal_tasks
            if item["formal_task_kind"] != "monthly_backup"
        )
        assert next(
            item
            for item in formal_tasks
            if item["formal_task_kind"] == "monthly_backup"
        )["trigger"]["user_quiet_period_seconds"] == 0
        status, automation_saved = request_json(
            frontend.url + "/api/automation/tasks",
            method="POST",
            payload={
                "task_id": "module_health_maintenance",
                "settings": {
                    "enabled": True,
                    "heartbeat_interval_seconds": 1800,
                    "repair_enabled": True,
                },
            },
        )
        assert status == 200
        assert automation_saved["module_health"]["heartbeat_interval_seconds"] == 1800
        _, sequence = request_json(frontend.url + "/api/sequence")
        assert sequence["catalog"]["generation"] >= 1
        assert "condition" in sequence["node_types"]
        assert "skill" in sequence["interface_kinds"]
        assert "interface_catalog" in sequence
        assert "protocol_docs" in sequence
        # No host bridge: omit the YiChen query entry, but retain notebook tools.
        assert sequence["tool_system"]["registry"]["d0_capability_ids"] == [
            "beichen.describe_capability",
            "beichen.explore.package",
            "beichen.list_capabilities",
            "beichen.request_input",
            "beichen.sequence.read_guide",
            "xsy.notebook.active_note_clear",
            "xsy.notebook.active_note_history",
            "xsy.notebook.active_note_read",
            "xsy.notebook.active_note_set",
            "xsy.notebook.ledger_clear",
            "xsy.notebook.ledger_query",
            "xsy.notebook.ledger_write",
        ]
        assert sequence["tool_system"]["registry"]["packages"]
        assert sequence["tool_system"]["registry"]["tools"]
        assert "d2" in sequence["tool_system"]["disclosure"]
        assert "invocation_journal" in sequence["tool_system"]["sequence_runtime"]
        protocol_names = {
            item["protocol_id"]: item["protocol_name"] for item in sequence["protocols"]
        }
        assert protocol_names["beichen.sequence.authoring_guide"] == "序轨协议构建指南"
        assert protocol_names["beichen.hub.operating_guide"] == "北辰中枢运行指南"
        assert protocol_names["yichen.framework.operating_guide"] == "易辰框架运行指南"
        assert "beichen.xingshi.operating_guide" not in protocol_names
        assert not {
            "sd_image_generation.generate",
            "browser_automation.execute",
            "general_search.search",
        } & protocol_names.keys()
        assert any(item.get("content") for item in sequence["protocol_docs"].values())
        assert "tools" in sequence["interface_tables"]
        assert any(
            item["capability_id"] == "beichen.list_capabilities"
            for item in sequence["interface_tables"]["tools"]
        )
        assert any(
            item["kind"] == "tool" and item["ref_id"] == "beichen.list_capabilities"
            for item in sequence["interface_catalog"]["interfaces"]
        )
        _, xingshi = request_json(frontend.url + "/api/xingshi")
        assert xingshi["routes"]
        assert xingshi["memory_interface"]["status"] == "formal_memory_direct"
        assert xingshi["memory_interface"]["intermediate_table"] is None
        assert "field_select" in xingshi["node_types"]
        assert any(
            item["table_name"] == "formal_memory_records"
            for item in xingshi["table_summaries"]
        )
        assert xingshi["selected_draft"]["title"] == "模块二当前正式运行图"
        assert len(xingshi["draft_summaries"]) == 1
        assert len(xingshi["state"]["drafts"]) == 1
        assert any(
            item["node_id"] == "weekly_archive_trigger"
            for item in xingshi["selected_draft"]["nodes"]
        )
        assert any(
            item["node_id"] == "daily_event_trigger"
            for item in xingshi["selected_draft"]["nodes"]
        )
        assert xingshi["source_table_summaries"] == []
        for path in (
            "/api/xingshi/tables",
            "/api/xingshi/records",
            "/api/xingshi/drafts/replace",
            "/api/xingshi/nodes",
            "/api/xingshi/node_build_preview",
            "/api/xingshi/node_test_run",
            "/api/xingshi/edges/build_preview",
            "/api/xingshi/assist_request",
            "/api/xingshi/publish",
        ):
            with pytest.raises(HTTPError) as governed:
                request_json(
                    frontend.url + path,
                    method="POST",
                    payload={"draft_id": xingshi["selected_draft"]["draft_id"]},
                )
            assert governed.value.code == 423
            body = json.loads(governed.value.read())
            assert body["error"] == (
                "xingshi.formal_governance_adapter_unavailable"
            )
            assert body["formal_mutation_applied"] is False
        _, xsy_validation = request_json(
            frontend.url + "/api/xingshi/validate",
            method="POST",
            payload={"draft_id": xingshi["selected_draft"]["draft_id"]},
        )
        assert "valid" in xsy_validation["validation"]
        _, napcat = request_json(frontend.url + "/api/napcat/settings")
        assert napcat["settings"]["reply"]["private_always_reply"] is True
        assert napcat["settings"]["reply"]["group_random_reply_rate"] == 0
        publish_progress_before = app.agent_runner.config.publish_progress_candidates
        status, napcat_saved = request_json(
            frontend.url + "/api/napcat/settings",
            method="POST",
            payload={
                "channel_id": "local_a",
                "model_id": "local_all",
                "bot_qq": "30003",
                "outbound_targets": [
                    {
                        "target_kind": "private",
                        "target_id": "20001",
                        "label": "管理员私聊",
                        "enabled": True,
                        "revision": 2,
                    },
                    {
                        "target_kind": "group",
                        "target_id": "10001",
                        "label": "测试群",
                        "enabled": False,
                        "revision": 3,
                    },
                ],
                "work_mode_overrides": [{"target_id": "10001", "work_mode_id": 2}],
                "reply": {
                    "private_always_reply": True,
                    "group_reply_on_mention": True,
                    "group_random_reply_rate": 0,
                    "group_regex_triggers": ["@机器人"],
                    "ignore_self_messages": True,
                    "wake_words": ["北辰"],
                    "at_sender_on_reply": True,
                    "quote_sender_on_reply": True,
                    "text_prefix": "[BOT] ",
                },
                "speech": {
                    "stt_enabled": True,
                    "stt_channel_id": "local_a",
                    "stt_model_id": "sensevoice_zh_int8",
                    "record_allowed_roots": [str(tmp_path)],
                    "tts_enabled": True,
                    "tts_channel_id": "local_a",
                    "tts_model_id": "vits_aishell3_zh_int8",
                    "tts_dual_output": False,
                },
                "forward": {
                    "max_images": 4,
                    "rich_text_parse_depth": 2,
                    "nested_parse_depth": 1,
                    "recursive_fetch_limit": 8,
                },
                "whitelist": {
                    "enabled": True,
                    "allowed_ids": ["10001"],
                    "log_rejected": True,
                },
                "rate_limit": {
                    "enabled": True,
                    "window_seconds": 20,
                    "max_events": 3,
                    "cooldown_seconds": 5,
                },
                "content_safety": {
                    "enabled": True,
                    "keyword_patterns": ["badword"],
                },
                "segmentation": {
                    "enabled": True,
                    "only_llm_result": True,
                    "interval_method": "fixed",
                    "interval_seconds": 0,
                    "log_base": 2,
                    "min_interval_seconds": 0,
                    "text_threshold": 20,
                    "mode": "newline",
                },
            },
        )
        assert status == 200
        assert napcat_saved["settings"]["bot_qq"] == "30003"
        assert napcat_saved["settings"]["speech"]["stt_operation_profile_id"] == "stt"
        assert napcat_saved["settings"]["speech"]["tts_operation_profile_id"] == "tts"
        assert "stt_channel_id" not in napcat_saved["settings"]["speech"]
        assert "stt_model_id" not in napcat_saved["settings"]["speech"]
        assert "tts_channel_id" not in napcat_saved["settings"]["speech"]
        assert "tts_model_id" not in napcat_saved["settings"]["speech"]
        assert napcat_saved["settings"]["speech"]["record_allowed_roots"] == [
            str(tmp_path)
        ]
        assert napcat_saved["settings"]["forward"]["max_images"] == 4
        assert napcat_saved["settings"]["whitelist"]["allowed_ids"] == ["10001"]
        assert napcat_saved["settings"]["segmentation"]["enabled"] is True
        assert "identity" not in napcat_saved["settings"]
        assert "admin_group_bypass" not in napcat_saved["settings"]["whitelist"]
        assert "admin_private_bypass" not in napcat_saved["settings"]["whitelist"]
        assert napcat_saved["settings"]["outbound_targets"] == [
            {
                "schema_version": "1.0",
                "target_kind": "private",
                "target_id": "20001",
                "label": "管理员私聊",
                "enabled": True,
                "revision": 2,
            },
            {
                "schema_version": "1.0",
                "target_kind": "group",
                "target_id": "10001",
                "label": "测试群",
                "enabled": False,
                "revision": 3,
            },
        ]
        assert "admin_ids" not in napcat_saved["settings"]
        assert napcat_saved["settings"]["work_mode_overrides"][0]["work_mode_id"] == 2
        assert app.napcat_connector.settings.bot_qq == "30003"
        assert (
            app.agent_runner.config.publish_progress_candidates
            is publish_progress_before
        )
        _, napcat_reloaded = request_json(frontend.url + "/api/napcat/settings")
        assert napcat_reloaded["settings"]["speech"]["stt_enabled"] is True
        assert napcat_reloaded["settings"]["speech"]["tts_enabled"] is True
        assert napcat_reloaded["settings"]["speech"]["record_allowed_roots"] == [
            str(tmp_path)
        ]

        status, tts_only = request_json(
            frontend.url + "/api/napcat/settings",
            method="POST",
            payload={
                "speech": {
                    "stt_enabled": False,
                    "record_allowed_roots": [],
                    "tts_enabled": True,
                }
            },
        )
        assert status == 200
        assert tts_only["settings"]["speech"]["stt_enabled"] is False
        assert tts_only["settings"]["speech"]["tts_enabled"] is True
        _, tts_only_reloaded = request_json(frontend.url + "/api/napcat/settings")
        assert tts_only_reloaded["settings"]["speech"]["record_allowed_roots"] == []

        status, stt_without_local_root = request_json(
            frontend.url + "/api/napcat/settings",
            method="POST",
            payload={
                "speech": {
                    "stt_enabled": True,
                    "record_allowed_roots": [],
                }
            },
        )
        assert status == 200
        assert stt_without_local_root["settings"]["speech"]["stt_enabled"] is True
        assert stt_without_local_root["settings"]["speech"]["tts_enabled"] is True
        assert stt_without_local_root["settings"]["speech"]["record_allowed_roots"] == []

        _, onebot_before_save = request_json(frontend.url + "/api/onebot/settings")
        assert onebot_before_save["onebot_server"]["status"] in {
            "healthy",
            "degraded",
        }
        restarted_onebot_port = free_port()
        status, onebot_saved = request_json(
            frontend.url + "/api/onebot/settings",
            method="POST",
            payload={
                "reverse_websocket": {
                    "host": "0.0.0.0",
                    "port": restarted_onebot_port,
                    "path": "/ws",
                    "token": None,
                    "heartbeat_interval_ms": 1000,
                    "reconnect_interval_ms": 1000,
                }
            },
        )
        assert status == 200
        assert onebot_saved["settings"]["reverse_websocket"]["path"] == "/ws"
        assert onebot_saved["onebot_server"]["status"] in {
            "healthy",
            "degraded",
        }
        assert "workbench" not in sequence
        registry_before = sequence["tool_system"]["registry"]
        for endpoint, payload in (
            (
                "/api/sequence/interfaces",
                {
                    "kind": "skill",
                    "ref_id": "skills/frontend_answer_style/SKILL.md",
                    "display_name": "Frontend answer style",
                    "description": "Guide final answer style.",
                    "source": "test",
                },
            ),
            (
                "/api/sequence/interfaces",
                {
                    "kind": "mcp",
                    "ref_id": "mcp.frontend.dictionary",
                    "display_name": "Frontend dictionary MCP",
                    "description": "Temporary MCP material.",
                    "source": "test",
                },
            ),
            (
                "/api/sequence/interfaces/delete",
                {"kind": "mcp", "ref_id": "mcp.frontend.dictionary"},
            ),
        ):
            with pytest.raises(HTTPError) as governed_sequence_write:
                request_json(
                    frontend.url + endpoint,
                    method="POST",
                    payload=payload,
                )
            assert governed_sequence_write.value.code == 403

        _, refreshed_sequence = request_json(frontend.url + "/api/sequence")
        assert "workbench" not in refreshed_sequence
        assert refreshed_sequence["tool_system"]["registry"] == registry_before
        _, health = request_json(frontend.url + "/api/health")
        assert health["frontend"]["status"] == "healthy"
        assert_standalone_hub_context_is_ready(health["hub"])
    finally:
        frontend.stop()
        app.stop()


def test_native_frontend_llm_channel_crud(
    tmp_path,
    config_dir: Path,
) -> None:
    NapCatSettingsStore(
        tmp_path / "runtime_state" / "beichen_hub" / "napcat_qq_settings.json",
        route_provider=lambda: [],
    ).update(
        {
            "reverse_websocket": {
                "host": "127.0.0.1",
                "port": free_port(),
                "path": "/ws",
                "token": None,
                "heartbeat_interval_ms": 1000,
                "reconnect_interval_ms": 1000,
            }
        }
    )
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    app.start()
    frontend.start()
    try:
        with urlopen(frontend.url + "/channels", timeout=5) as response:
            channel_page = response.read().decode("utf-8")
        assert 'id="authKind"' not in channel_page
        assert 'id="credentialRef"' not in channel_page
        assert 'id="apiKey"' in channel_page
        assert re.search(r"auth_kind\s*:\s*channel\.auth_kind\s*\|\|\s*['\"]bearer['\"]", channel_page)
        assert re.search(r"api_key\s*:\s*byId\(\s*['\"]apiKey['\"]\s*\)\.disabled\s*\?\s*['\"]['\"]\s*:", channel_page)

        _, before = request_json(frontend.url + "/api/llm/channels")
        assert all("api_key" not in item for item in before["channels"])
        payload = {
            "original_channel_id": None,
            "channel_id": "frontend_test_channel",
            "provider_id": "openai",
            "adapter": "openai",
            "enabled": False,
            "base_url": "https://example.test/v1",
            "auth_kind": "bearer",
            "api_key": "direct-frontend-secret",
            "max_concurrent": 1,
            "headers": {},
            "options": {},
            "models": [
                {
                    "model_id": "frontend_test_chat",
                    "provider_model": "test-chat",
                    "operations": ["chat"],
                    "capabilities": ["test"],
                    "default_parameters": {},
                }
            ],
        }
        invalid_payload = {
            **payload,
            "channel_id": "invalid_direct_key_channel",
            "auth_kind": "none",
            "api_key": "direct-validation-secret",
        }
        with pytest.raises(ValueError) as invalid_error:
            app.save_llm_channel(invalid_payload)
        assert "direct-validation-secret" not in str(invalid_error.value)

        status, created = request_json(
            frontend.url + "/api/llm/channels",
            method="POST",
            payload=payload,
        )
        assert status == 200
        assert "direct-frontend-secret" not in json.dumps(created, ensure_ascii=False)
        assert any(
            item["channel_id"] == "frontend_test_channel" and item["api_key_present"]
            for item in created["channels"]
        )
        assert app.llm_core_runtime.channels_config.channels[-1].channel_id == (
            "frontend_test_channel"
        )
        created_route = next(
            route
            for route in created["routes"]
            if route["channel_id"] == "frontend_test_channel"
        )
        assert created_route["credential_ready"] is True
        assert created_route["selectable"] is False
        stored_channels = (config_dir / "channels.json").read_text(encoding="utf-8")
        assert "direct-frontend-secret" in stored_channels
        assert "credential_ref" not in json.dumps(
            next(
                item
                for item in json.loads(stored_channels)["channels"]
                if item["channel_id"] == "frontend_test_channel"
            )
        )

        payload["original_channel_id"] = "frontend_test_channel"
        payload["api_key"] = ""
        payload["enabled"] = False
        payload["models"][0]["operations"] = ["chat", "embedding"]
        status, updated = request_json(
            frontend.url + "/api/llm/channels",
            method="POST",
            payload=payload,
        )
        assert status == 200
        saved = next(
            item
            for item in updated["channels"]
            if item["channel_id"] == "frontend_test_channel"
        )
        assert saved["enabled"] is False
        assert saved["api_key_present"] is True
        assert set(saved["models"][0]["operations"]) == {"chat", "embedding"}
        assert "direct-frontend-secret" in (config_dir / "channels.json").read_text(
            encoding="utf-8"
        )

        _, candidates = request_json(frontend.url + "/api/settings")
        disabled_candidate = next(
            route
            for route in candidates["role_routes"]["primary_chat"]
            if route["channel_id"] == "frontend_test_channel"
        )
        assert disabled_candidate["enabled"] is False
        assert disabled_candidate["credential_ready"] is True
        assert disabled_candidate["unavailable_reason"] == "channel_disabled"
        generation_before_activation = app.llm_core_runtime.health_snapshot()[
            "generation"
        ]

        status, selected = request_json(
            frontend.url + "/api/settings",
            method="POST",
            payload={
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": "frontend_test_channel",
                        "model_id": "frontend_test_chat",
                    }
                }
            },
        )
        assert status == 200
        assert selected["selected"] == {
            "channel_id": "frontend_test_channel",
            "model_id": "frontend_test_chat",
        }
        assert app.llm_core_runtime.health_snapshot()["generation"] == (
            generation_before_activation + 1
        )
        assert any(
            route["channel_id"] == "frontend_test_channel"
            and route["selectable"] is True
            for route in selected["routes"]
        )
        assert (
            next(
                channel
                for channel in app.llm_core_runtime.channels_config.channels
                if channel.channel_id == "frontend_test_channel"
            ).enabled
            is True
        )
        _, persisted = request_json(frontend.url + "/api/settings")
        assert persisted["selected"] == selected["selected"]
        configured = persisted["selected"]
        owner_before = app.personality_model.path.read_bytes()
        revision_before = persisted["personality_model"]["revision"]
        generation_before = persisted["personality_model"]["generation"]

        payload["enabled"] = True
        payload["models"] = [{
            **payload["models"][0],
            "model_id": "frontend_replacement_chat",
            "provider_model": "test-replacement-chat",
        }]
        status, model_removed = request_json(
            frontend.url + "/api/llm/channels",
            method="POST",
            payload=payload,
        )
        assert status == 200
        retained_channel = next(
            item for item in model_removed["channels"]
            if item["channel_id"] == "frontend_test_channel"
        )
        assert [item["model_id"] for item in retained_channel["models"]] == [
            "frontend_replacement_chat"
        ]
        assert app.personality_model.snapshot().status.value == "unavailable"
        assert app.personality_model.path.read_bytes() == owner_before
        _, unresolved = request_json(frontend.url + "/api/settings")
        assert unresolved["roles"]["primary_chat"] is None
        assert unresolved["selected"] is None
        assert unresolved["configured_selected"] == configured
        assert "configuration_error" not in unresolved
        assert unresolved["personality_model"]["status"] == "unavailable"
        assert unresolved["personality_model"]["failure_reason"] == "route_unavailable"
        assert unresolved["personality_model"]["revision"] == revision_before
        assert unresolved["personality_model"]["generation"] == generation_before
        assert app.model_role_settings.binding("primary_chat") == {
            "enabled": True, **configured,
        }
        assert app.model_role_settings.runnable_binding("primary_chat") is None
        assert app._primary_personality_route() is None

        _, module01_unresolved = request_json(frontend.url + "/api/module01/settings")
        model = module01_unresolved["personality_model"]
        assert model["status"] == "unavailable"
        assert model["failure_reason"] == "route_unavailable"
        assert model["binding"] == configured
        assert model["revision"] == revision_before
        assert model["generation"] == generation_before
        rebind = {
            "action": "update_personality_runtime",
            "expected_revision": revision_before,
            "personality_model": {
                "channel_id": "frontend_test_channel",
                "model_id": "frontend_replacement_chat",
                "user_max_concurrency": 1,
            },
        }
        status, rebound = request_json(
            frontend.url + "/api/module01/settings",
            method="POST",
            payload=rebind,
        )
        assert status == 200
        assert rebound["receipt"]["accepted"] is True
        rebound_model = rebound["settings"]["personality_model"]
        assert rebound_model["status"] == "ready"
        assert rebound_model["revision"] == revision_before + 1
        assert rebound_model["generation"] == generation_before + 1
        assert rebound_model["binding"] == {
            "channel_id": "frontend_test_channel", "model_id": "frontend_replacement_chat",
        }
        with pytest.raises(HTTPError) as stale_rebind:
            request_json(
                frontend.url + "/api/module01/settings", method="POST", payload=rebind,
            )
        assert stale_rebind.value.code == 400
        owner_before_delete = app.personality_model.path.read_bytes()

        status, deleted = request_json(
            frontend.url + "/api/llm/channels/delete",
            method="POST",
            payload={"channel_id": "frontend_test_channel"},
        )
        assert status == 200
        assert all(
            item["channel_id"] != "frontend_test_channel"
            for item in deleted["channels"]
        )
        _, cleared_roles = request_json(frontend.url + "/api/settings")
        assert cleared_roles["roles"]["primary_chat"] is None
        assert cleared_roles["selected"] is None
        assert cleared_roles["configured_selected"] == rebound_model["binding"]
        assert "configuration_error" not in cleared_roles
        assert cleared_roles["personality_model"]["status"] == "unavailable"
        assert cleared_roles["personality_model"]["failure_reason"] == "route_unavailable"
        assert cleared_roles["personality_model"]["revision"] == revision_before + 1
        assert cleared_roles["personality_model"]["generation"] == generation_before + 1
        assert app.personality_model.read().binding is None
        assert app.personality_model.path.read_bytes() == owner_before_delete
    finally:
        frontend.stop()
        app.stop()
