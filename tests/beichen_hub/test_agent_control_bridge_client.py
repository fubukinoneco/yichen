from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

import pytest


SCRIPT = (
    Path(__file__).resolve().parents[2]
    / "core"
    / "beichen_hub"
    / "tools"
    / "agent_control"
    / "bridge_client.py"
)
MANIFEST = SCRIPT.with_name("manifest.json")


def _load_client() -> ModuleType:
    spec = importlib.util.spec_from_file_location("agent_control_bridge_client", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _run(
    monkeypatch: Any,
    client: ModuleType,
    arguments: list[str],
) -> tuple[str, str, dict[str, Any] | None]:
    captured: list[tuple[str, str, dict[str, Any] | None]] = []
    monkeypatch.setattr(client, "_read_endpoint", lambda _path: {"port": 1, "token": "x"})

    def fake_request(
        _endpoint: dict[str, Any],
        method: str,
        path: str,
        body: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        captured.append((method, path, body))
        return {"ok": True, "data": {}}

    monkeypatch.setattr(client, "_request", fake_request)
    monkeypatch.setattr(
        sys,
        "argv",
        ["bridge_client.py", "--endpoint-file", "endpoint.json", *arguments],
    )
    assert client.main() == 0
    assert len(captured) == 1
    return captured[0]


@pytest.mark.parametrize("body, expected", [(None, b""), ({}, b"{}"), ({"x": 1}, b'{"x": 1}')])
def test_request_preserves_empty_json_body_on_the_wire(monkeypatch: Any, body, expected) -> None:
    client = _load_client()
    sent: list[bytes] = []

    class Socket:
        def __enter__(self):
            return self

        def __exit__(self, *_args):
            return False

        def sendall(self, value):
            sent.append(value)

        def recv(self, _limit):
            if hasattr(self, "returned"):
                return b""
            self.returned = True
            return b'HTTP/1.1 200 OK\r\n\r\n{"ok":true,"data":{}}'

    monkeypatch.setattr(client.socket, "create_connection", lambda *_args, **_kwargs: Socket())
    result = client._request({"port": 1, "token": "local-test"}, "POST", "/test", body)
    assert result == {"ok": True, "data": {}}
    assert len(sent) == 1
    headers, actual = sent[0].split(b"\r\n\r\n", 1)
    assert actual == expected
    assert f"Content-Length: {len(expected)}".encode() in headers


@pytest.mark.parametrize("failed_stage", ["connect", "send", "receive"])
def test_request_timeout_retains_safe_stage_without_endpoint_or_body(
    monkeypatch: Any, failed_stage: str,
) -> None:
    client = _load_client()

    class Socket:
        def __enter__(self):
            return self

        def __exit__(self, *_args):
            return False

        def sendall(self, _value):
            if failed_stage == "send":
                raise TimeoutError("private-token private-payload")

        def recv(self, _limit):
            raise TimeoutError("private-token private-payload")

    def connect(*_args, **kwargs):
        assert kwargs["timeout"] == 30
        if failed_stage == "connect":
            raise TimeoutError("private-token private-payload")
        return Socket()

    monkeypatch.setattr(client.socket, "create_connection", connect)
    with pytest.raises(client.BridgeRequestError, match="agent.request_timeout") as error:
        client._request({"port": 12345, "token": "private-token"}, "POST", "/private-path", {"text": "private-payload"})
    diagnostic = error.value.diagnostic
    assert diagnostic["stage"] == failed_stage
    assert diagnostic["exception_type"] == "TimeoutError"
    assert diagnostic["socket_timeout_ms"] == 30000
    assert diagnostic["response_bytes_received"] == 0
    assert diagnostic["elapsed_ms"] >= 0
    assert "private" not in json.dumps(diagnostic)


def test_cli_emits_json_failure_instead_of_raw_traceback(monkeypatch: Any, capsys: Any) -> None:
    client = _load_client()
    diagnostic = {"stage": "receive", "elapsed_ms": 30001, "exception_type": "TimeoutError"}

    def fail():
        raise client.BridgeRequestError("agent.request_timeout", diagnostic)

    monkeypatch.setattr(client, "_main", fail)
    assert client.main() == 1
    captured = capsys.readouterr()
    assert captured.err == ""
    assert json.loads(captured.out) == {
        "ok": False,
        "error": {"code": "agent.request_timeout", "diagnostic": diagnostic},
    }


def test_cli_setup_failure_does_not_disclose_local_path(monkeypatch: Any, capsys: Any) -> None:
    client = _load_client()

    def fail():
        raise FileNotFoundError(2, "missing", "C:/private-owner/endpoint.json")

    monkeypatch.setattr(client, "_main", fail)
    assert client.main() == 1
    captured = capsys.readouterr()
    value = json.loads(captured.out)
    assert value["error"]["code"] == "agent.client_failed"
    assert value["error"]["diagnostic"]["stage"] == "client_setup"
    assert value["error"]["diagnostic"]["errno"] == 2
    assert "private-owner" not in captured.out
    assert captured.err == ""


def test_network_timing_capture_and_exact_read_are_separate(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, ["network-timing-capture"]) == (
        "POST", "/api/agent/v1/interconnect/network-timing-capture", {},
    )
    assert _run(monkeypatch, client, ["network-timing", "--command-id", "test:network-01"]) == (
        "GET", "/api/agent/v1/interconnect/network-timing?command_id=test%3Anetwork-01", None,
    )
    assert client._network_timing_command_id("_native-id") == "_native-id"
    for arguments in [["network-timing"], ["network-timing", "--command-id", "../private"]]:
        with pytest.raises(SystemExit) as error:
            _run(monkeypatch, client, arguments)
        assert error.value.code == 2


def test_cli_registers_workbench_diagnostics_and_encodes_read_queries(monkeypatch: Any) -> None:
    client = _load_client()

    assert _run(monkeypatch, client, ["workbench-process-capture"]) == (
        "GET", "/api/agent/v1/workbench/process-capture", None,
    )

    assert _run(monkeypatch, client, ["workbench-diagnostics"]) == (
        "GET",
        "/api/agent/v1/workbench/diagnostics",
        None,
    )

    assert _run(
        monkeypatch,
        client,
        ["component-instances", "--instance-id", "instance-01"],
    ) == (
        "GET",
        "/api/agent/v1/components/instances?"
        "instance_id=instance-01",
        None,
    )

    method, path, body = _run(
        monkeypatch,
        client,
        [
            "diagnostics",
            "--limit",
            "25",
            "--cursor",
            "4096",
            "--code",
            "component.discovery_failed",
            "--severity",
            "error",
        ],
    )
    assert method == "GET" and body is None
    assert path == (
        "/api/agent/v1/diagnostics?limit=25&cursor=4096&"
        "code=component.discovery_failed&severity=error"
    )

    method, path, body = _run(monkeypatch, client, ["task", "--execution-ref", "task/中文 空格"])
    assert method == "GET" and body is None
    assert path == (
        "/api/agent/v1/workbench/task?"
        "execution_ref=task%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC"
    )


def test_cli_reads_v2_task_pages_and_rejects_retired_run_command(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, ["tasks", "--limit", "10", "--cursor", "page/+?"]) == (
        "GET", "/api/agent/v1/workbench/tasks?limit=10&cursor=page%2F%2B%3F", None,
    )
    with pytest.raises(SystemExit) as error:
        _run(monkeypatch, client, ["run", "--run-id", "old"])
    assert error.value.code == 2


def test_workbench_task_cancel_is_an_explicit_bounded_post(monkeypatch: Any) -> None:
    client = _load_client()
    task_ref = "task:" + "a" * 64
    assert _run(
        monkeypatch,
        client,
        [
            "workbench-task-cancel",
            "--execution-ref",
            task_ref,
            "--reason",
            "explicit test cleanup",
        ],
    ) == (
        "POST",
        "/api/agent/v1/workbench/task-cancel",
        {"execution_ref": task_ref, "reason": "explicit test cleanup"},
    )
    for arguments in [
        ["workbench-task-cancel", "--reason", "cleanup"],
        ["workbench-task-cancel", "--execution-ref", "task:ABC", "--reason", "cleanup"],
        ["workbench-task-cancel", "--execution-ref", task_ref],
        ["workbench-task-cancel", "--execution-ref", task_ref, "--reason", " padded "],
        ["workbench-task-cancel", "--execution-ref", task_ref, "--reason", "x" * 2_049],
    ]:
        with pytest.raises(SystemExit) as error:
            _run(monkeypatch, client, arguments)
        assert error.value.code == 2


def test_cli_reads_beichen_workbench_delivery_with_required_task_ref(monkeypatch: Any) -> None:
    client = _load_client()
    task_ref = "task:" + "d" * 64
    assert _run(
        monkeypatch,
        client,
        ["beichen-workbench-delivery", "--execution-ref", task_ref],
    ) == (
        "GET",
        "/api/agent/v1/beichen/workbench-delivery?execution_ref=task%3A" + "d" * 64,
        None,
    )
    for arguments in [["beichen-workbench-delivery"]]:
        with pytest.raises(SystemExit) as error:
            _run(monkeypatch, client, arguments)
        assert error.value.code == 2


def test_cli_reads_live_thread_release_and_capability_catalog(monkeypatch: Any) -> None:
    client = _load_client()
    task_ref = "task:" + "e" * 64
    assert _run(
        monkeypatch,
        client,
        ["workbench-thread-release", "--execution-ref", task_ref],
    ) == (
        "GET",
        "/api/agent/v1/workbench/thread-release?execution_ref=task%3A" + "e" * 64,
        None,
    )
    assert _run(monkeypatch, client, ["capability-registry-diagnostics"]) == (
        "GET",
        "/api/agent/v1/capability-registry/diagnostics",
        None,
    )
    for arguments in [
        ["workbench-thread-release"],
        ["workbench-thread-release", "--execution-ref", "task:ABC"],
    ]:
        with pytest.raises(SystemExit) as error:
            _run(monkeypatch, client, arguments)
        assert error.value.code == 2


def test_cli_personal_link_diagnostics_is_exact_read_only_get(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, ["personal-link-diagnostics", "--link-ref", "link:one"]) == (
        "GET", "/api/agent/v1/interconnect/personal-link-diagnostics?link_ref=link%3Aone", None,
    )
    for arguments in [
        ["personal-link-diagnostics"],
        ["personal-link-diagnostics", "--link-ref", "../foreign"],
        ["personal-link-diagnostics", "--link-ref", "a" * 129],
    ]:
        with pytest.raises(SystemExit) as error:
            _run(monkeypatch, client, arguments)
        assert error.value.code == 2


def test_cli_beichen_native_entry_uses_text_file_pull_ack_and_original_exit_plan(
    monkeypatch: Any, tmp_path: Path,
) -> None:
    client = _load_client()
    text = "真实入口测试内容，不放在命令行参数里。"
    text_file = tmp_path / "beichen-test.txt"
    text_file.write_text(text, encoding="utf-8")
    assert _run(
        monkeypatch,
        client,
        [
            "beichen-conversation-send",
            "--request-id", "conversation-bridge-test-01",
            "--session-id", "session-01",
            "--text-file", str(text_file),
        ],
    ) == (
        "POST",
        "/api/agent/v1/beichen/conversation/send",
        {"request_id": "conversation-bridge-test-01", "session_id": "session-01", "text": text},
    )
    assert _run(
        monkeypatch,
        client,
        ["beichen-runtime-status"],
    ) == ("GET", "/api/agent/v1/beichen/runtime-status", None)
    assert _run(
        monkeypatch,
        client,
        ["beichen-conversation-diagnostics", "--request-id", "bridge-test-01", "--flow", "message"],
    ) == (
        "GET",
        "/api/agent/v1/beichen/conversation-diagnostics?request_id=bridge-test-01&flow=message",
        None,
    )
    assert _run(monkeypatch, client,
        ["beichen-conversation-trace", "--request-id", "bridge-test-01", "--flow", "message",
            "--category", "tools", "--cursor", "signed.cursor"]
    ) == ("GET", "/api/agent/v1/beichen/conversation-trace?request_id=bridge-test-01&flow=message&category=tools&cursor=signed.cursor", None)
    assert _run(
        monkeypatch,
        client,
        ["beichen-conversation-terminal-pull", "--request-id", "bridge-test-01"],
    ) == (
        "POST",
        "/api/agent/v1/beichen/conversation/terminal-pull",
        {"request_id": "bridge-test-01"},
    )
    assert _run(
        monkeypatch,
        client,
        ["beichen-conversation-terminal-ack", "--delivery-id", "bridge-test-01"],
    ) == (
        "POST",
        "/api/agent/v1/beichen/conversation/terminal-ack",
        {"delivery_id": "bridge-test-01"},
    )
    assert _run(monkeypatch, client, ["desktop-exit-plan"]) == (
        "POST", "/api/agent/v1/desktop/exit-plan", None,
    )
    confirmation = {
        "confirmation": {
            "plan_id": "plan-01",
            "plan_version": 1,
            "target_type": "desktop.application",
            "target_id": "yichen-desktop",
            "expected_revision": None,
        }
    }
    assert _run(
        monkeypatch,
        client,
        ["desktop-exit-confirm", "--request-json", json.dumps(confirmation)],
    ) == (
        "POST", "/api/agent/v1/desktop/exit-confirm", confirmation,
    )

    confirmation["confirmation"]["person_id"] = "foreign"
    with pytest.raises(SystemExit) as error:
        _run(
            monkeypatch,
            client,
            ["desktop-exit-confirm", "--request-json", json.dumps(confirmation)],
        )
    assert error.value.code == 2


@pytest.mark.parametrize(
    "request_id",
    ["bridge-test-01", "r4-normal-author-20261011-a01-01", "Conversation-01"],
)
def test_cli_beichen_conversation_send_rejects_missing_prefix_before_io(
    monkeypatch: Any, capsys: Any, request_id: str,
) -> None:
    client = _load_client()

    def forbidden_endpoint_read(_path: Path) -> dict[str, Any]:
        pytest.fail("invalid send request ID must be rejected before endpoint or text-file reads")

    def forbidden_request(*_args: Any, **_kwargs: Any) -> dict[str, Any]:
        pytest.fail("invalid send request ID must not reach the bridge")

    monkeypatch.setattr(client, "_read_endpoint", forbidden_endpoint_read)
    monkeypatch.setattr(client, "_request", forbidden_request)
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "bridge_client.py", "--endpoint-file", "missing-endpoint.json",
            "beichen-conversation-send", "--request-id", request_id,
            "--session-id", "session-01", "--text-file", "missing-text.txt",
        ],
    )
    with pytest.raises(SystemExit) as error:
        client.main()
    assert error.value.code == 2
    assert "--request-id must start with conversation-" in capsys.readouterr().err


def test_cli_beichen_session_directory_posts_only_native_shapes(monkeypatch: Any) -> None:
    client = _load_client()
    command = "beichen-conversation-sessions-"
    path = "/api/agent/v1/beichen/conversation/sessions/"
    mutation = "--mutation-id", "a" * 32
    ref = {"authority": "native", "source_workspace_id": "qa-workspace", "conversation_id": "261213180102-2"}
    target = ("--session-id", ref["conversation_id"], "--source-workspace-id", ref["source_workspace_id"])
    title = "\u4f1a\u8bdd" + "\U0001f680" * 126

    assert _run(monkeypatch, client, [command + "list"]) == (
        "POST", path + "list", {"state": "open", "cursor": None},
    )
    assert _run(monkeypatch, client, [command + "list", "--cursor", "1765648862000:261213180102-2"]) == (
        "POST", path + "list", {"state": "open", "cursor": "1765648862000:261213180102-2"},
    )
    assert _run(monkeypatch, client, [command + "list", "--session-state", "closed"]) == (
        "POST", path + "list", {"state": "closed", "cursor": None},
    )
    assert _run(monkeypatch, client, [command + "create", *mutation, "--title", f"\u3000{title} "]) == (
        "POST", path + "create", {"mutation_id": mutation[1], "target": {"kind": "beichen"}, "title": title},
    )
    assert _run(monkeypatch, client, [
        command + "rename", *mutation, *target, "--expected-revision", "3", "--title", "New display name",
    ]) == ("POST", path + "rename", {
        "mutation_id": mutation[1], "session": ref, "expected_revision": 3, "title": "New display name",
    })
    assert _run(monkeypatch, client, [command + "close", *mutation, *target, "--expected-revision", "4"]) == (
        "POST", path + "close", {"mutation_id": mutation[1], "session": ref, "expected_revision": 4},
    )

    with pytest.raises(SystemExit) as error:
        _run(monkeypatch, client, ["status", *mutation])
    assert error.value.code == 2


@pytest.mark.parametrize(
    ("action", "overrides", "message"),
    [
        ("create", {"--mutation-id": None}, "requires --mutation-id"),
        ("create", {"--mutation-id": "A" * 32}, "32 lowercase hexadecimal digits"),
        ("create", {"--title": "\u3000"}, "requires --title"),
        ("create", {"--title": "\U0001f680" * 129}, "1..128 characters"),
        ("create", {"--title": "invalid\0title"}, "no NUL"),
        ("create", {"--request-json": '{"target":{"kind":"workbench"}}'}, "does not accept --request-json"),
        ("create", {"--target-id": "foreign"}, "does not accept --target-id"),
        ("rename", {"--session-id": None}, "requires the returned native --session-id"),
        ("rename", {"--session-id": "invalid\nref"}, "requires the returned native --session-id"),
        ("rename", {"--source-workspace-id": None}, "requires the returned native --source-workspace-id"),
        ("rename", {"--source-workspace-id": "x" * 129}, "requires the returned native --source-workspace-id"),
        ("close", {"--expected-revision": None}, "requires --expected-revision"),
        ("close", {"--expected-revision": "0"}, "must be a positive integer"),
        ("close", {"--expected-revision": str(1 << 63)}, "requires --expected-revision"),
        ("close", {"--title": "not a rename"}, "does not accept --title"),
        ("close", {"--authority": "workbench", "--person-id": "foreign"}, "unrecognized arguments"),
    ],
)
def test_cli_rejects_invalid_beichen_session_mutations_before_io(
    monkeypatch: Any, capsys: Any, action: str, overrides: dict[str, str | None], message: str,
) -> None:
    client = _load_client()
    options: dict[str, str | None] = {"--mutation-id": "a" * 32}
    if action in {"create", "rename"}:
        options["--title"] = "QA session"
    if action != "create":
        options.update({
            "--session-id": "261213180102-2",
            "--source-workspace-id": "qa-workspace",
            "--expected-revision": "3",
        })
    options.update(overrides)
    arguments = [
        "bridge_client.py", "--endpoint-file", "unused-endpoint.json", f"beichen-conversation-sessions-{action}",
    ]
    for name, value in options.items():
        if value is not None:
            arguments.extend((name, value))

    def forbid_io(*_args: Any, **_kwargs: Any) -> None:
        pytest.fail("invalid session mutation must not read the endpoint or contact the bridge")

    monkeypatch.setattr(client, "_read_endpoint", forbid_io)
    monkeypatch.setattr(client, "_request", forbid_io)
    monkeypatch.setattr(sys, "argv", arguments)
    with pytest.raises(SystemExit) as error:
        client.main()
    assert error.value.code == 2
    assert message in capsys.readouterr().err


@pytest.mark.parametrize("server_code", [
    "beichen.conversation_session_denied", "beichen.conversation_session_revision_conflict", None,
])
def test_cli_beichen_session_mutation_propagates_refusal_or_timeout_without_replay(
    monkeypatch: Any, capsys: Any, server_code: str | None,
) -> None:
    client = _load_client()
    connections: list[tuple[str, int]] = []
    sent: list[bytes] = []

    class Socket:
        returned = False

        def __enter__(self):
            return self

        def __exit__(self, *_args):
            return False

        def sendall(self, value):
            sent.append(value)

        def recv(self, _limit):
            if server_code is None:
                raise TimeoutError("private-payload")
            if self.returned:
                return b""
            self.returned = True
            return b"HTTP/1.1 400 Bad Request\r\n\r\n" + json.dumps({
                "ok": False, "error": {"code": server_code, "message": "private-payload"},
            }).encode("utf-8")

    def connect(address, **_kwargs):
        connections.append(address)
        return Socket()

    monkeypatch.setattr(client.socket, "create_connection", connect)
    monkeypatch.setattr(client, "_read_endpoint", lambda _path: {"port": 1, "token": "x"})
    monkeypatch.setattr(sys, "argv", [
        "bridge_client.py", "--endpoint-file", "unused-endpoint.json", "beichen-conversation-sessions-close",
        "--mutation-id", "b" * 32, "--session-id", "261213180102-2", "--source-workspace-id", "qa-workspace",
        "--expected-revision", "3",
    ])
    assert client.main() == 1
    assert connections == [("127.0.0.1", 1)]
    assert len(sent) == 1
    assert sent[0].startswith(b"POST /api/agent/v1/beichen/conversation/sessions/close HTTP/1.1\r\n")
    captured = capsys.readouterr()
    assert "private-payload" not in captured.out
    assert captured.err == ""
    error = json.loads(captured.out)["error"]
    assert error["code"] == (server_code or "agent.request_timeout")
    assert error["diagnostic"]["stage"] == ("server_rejection" if server_code else "receive")


def test_cli_cognition_chain_requires_explicit_arm_and_exact_request(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, ["cognition-chain-capture", "--request-id", "r17:planned"]) == (
        "POST", "/api/agent/v1/cognition/chain-capture", {"request_id": "r17:planned"},
    )
    assert _run(monkeypatch, client, ["cognition-chain", "--request-id", "r17:planned"]) == (
        "GET", "/api/agent/v1/cognition/chain?request_id=r17%3Aplanned", None,
    )
    for command in ["cognition-chain-capture", "cognition-chain"]:
        for arguments in [[command], [command, "--request-id", "../foreign"],
                          [command, "--request-id", "a" * 129]]:
            with pytest.raises(SystemExit) as error:
                _run(monkeypatch, client, arguments)
            assert error.value.code == 2


def test_cli_cognition_diagnostics_is_empty_read_only_get(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, ["cognition-diagnostics"]) == (
        "GET", "/api/agent/v1/cognition/diagnostics", None,
    )


def test_cli_xingshi_formal_control_is_typed_and_exact(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, [
        "xingshi-formal-business-query", "--dataset", "formal_memory_dialogue",
        "--limit", "20", "--offset", "20",
    ]) == ("POST", "/api/agent/v1/xingshi/formal/business-query", {
        "dataset": "formal_memory_dialogue", "query_text": None,
        "limit": 20, "offset": 20, "max_output_bytes": 40960,
    })
    assert _run(
        monkeypatch,
        client,
        [
            "xingshi-formal-run-once",
            "--request-id",
            "r21:xingshi-daily-event",
            "--task-kind",
            "daily_event",
            "--period-key",
            "2026-09-12",
        ],
    ) == (
        "POST",
        "/api/agent/v1/xingshi/formal/run-once",
        {
            "request_id": "r21:xingshi-daily-event",
            "task_kind": "daily_event",
            "period_key": "2026-09-12",
        },
    )
    assert _run(
        monkeypatch,
        client,
        ["xingshi-formal-get", "--run-id", "xrun:formal-01"],
    ) == (
        "GET",
        "/api/agent/v1/xingshi/formal/run?run_id=xrun%3Aformal-01",
        None,
    )
    assert _run(
        monkeypatch,
        client,
        ["xingshi-formal-failure-diagnostic", "--run-id", "xrun:formal-01"],
    ) == (
        "GET",
        "/api/agent/v1/xingshi/formal/failure-diagnostic?run_id=xrun%3Aformal-01",
        None,
    )
    assert _run(
        monkeypatch,
        client,
        ["xingshi-formal-integrity", "--run-id", "xrun:formal-01"],
    ) == (
        "GET",
        "/api/agent/v1/xingshi/formal/integrity?run_id=xrun%3Aformal-01",
        None,
    )
    assert _run(monkeypatch, client, ["xingshi-organizer-schedule-status"]) == (
        "GET",
        "/api/agent/v1/xingshi/organizer/schedule-status",
        None,
    )
    assert _run(monkeypatch, client, ["xingshi-m01-watermark"]) == (
        "GET",
        "/api/agent/v1/xingshi/formal/m01-watermark",
        None,
    )
    assert _run(
        monkeypatch,
        client,
        [
            "xingshi-formal-business-query",
            "--dataset",
            "cognition_records",
            "--query-text",
            "r21-continuity-marker",
            "--limit",
            "7",
            "--offset",
            "14",
            "--max-output-bytes",
            "8192",
        ],
    ) == (
        "POST",
        "/api/agent/v1/xingshi/formal/business-query",
        {
            "dataset": "cognition_records",
            "query_text": "r21-continuity-marker",
            "limit": 7,
            "offset": 14,
            "max_output_bytes": 8192,
        },
    )

    for arguments in [
        ["xingshi-formal-run-once", "--task-kind", "daily_event", "--period-key", "2026-09-12"],
        ["xingshi-formal-run-once", "--request-id", "r21:test", "--period-key", "2026-09-12"],
        ["xingshi-formal-run-once", "--request-id", "r21:test", "--task-kind", "daily_event"],
        ["xingshi-formal-run-once", "--request-id", "r21:test", "--task-kind", "retired", "--period-key", "2026-09-12"],
        ["xingshi-formal-get"],
        ["xingshi-formal-failure-diagnostic"],
        ["xingshi-formal-integrity", "--run-id", "../foreign"],
        ["xingshi-formal-business-query"],
        ["xingshi-formal-business-query", "--dataset", "business_mutation_receipts"],
        ["xingshi-formal-business-query", "--dataset", "formal_memory", "--limit", "21"],
        ["xingshi-formal-business-query", "--dataset", "formal_memory", "--limit", "20", "--offset", "1"],
        [
            "xingshi-formal-business-query",
            "--dataset",
            "formal_memory",
            "--max-output-bytes",
            "40961",
        ],
    ]:
        with pytest.raises(SystemExit) as error:
            _run(monkeypatch, client, arguments)
        assert error.value.code == 2


@pytest.mark.parametrize("target", ["conversation", "formal_commit", "recovery_cache"])
def test_cli_cognition_chain_target_is_explicit_and_preserved(monkeypatch: Any, target: str) -> None:
    client = _load_client()
    arguments = ["--request-id", "r17:planned", "--capture-target", target]
    assert _run(monkeypatch, client, ["cognition-chain-capture", *arguments]) == (
        "POST", "/api/agent/v1/cognition/chain-capture",
        {"request_id": "r17:planned", "target": target},
    )
    assert _run(monkeypatch, client, ["cognition-chain", *arguments]) == (
        "GET", f"/api/agent/v1/cognition/chain?request_id=r17%3Aplanned&target={target}", None,
    )


def test_cli_cognition_chain_rejects_unknown_capture_target(monkeypatch: Any) -> None:
    client = _load_client()
    with pytest.raises(SystemExit) as error:
        _run(monkeypatch, client, ["cognition-chain", "--request-id", "r17:planned",
                                   "--capture-target", "repair_admin"])
    assert error.value.code == 2


def test_timing_capture_is_explicit_bounded_post_and_read_is_get(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, ["workbench-timing-capture", "--window-ms", "120000"]) == (
        "POST", "/api/agent/v1/workbench/timing-capture",
        {"action": "arm-next-task", "window_ms": 120000},
    )
    assert _run(monkeypatch, client, [
        "workbench-timing-capture", "--window-ms", "900000",
        "--profile-mode", "first-party-stacks",
    ]) == (
        "POST", "/api/agent/v1/workbench/timing-capture",
        {"action": "arm-next-task", "window_ms": 900000, "profile_mode": "first-party-stacks"},
    )
    task_ref = "task:" + "a" * 64
    assert _run(monkeypatch, client, [
        "workbench-timing-capture", "--window-ms", "1800000", "--execution-ref", task_ref,
    ]) == (
        "POST", "/api/agent/v1/workbench/timing-capture",
        {"action": "arm-task", "window_ms": 1800000, "execution_ref": task_ref},
    )
    assert _run(monkeypatch, client, ["workbench-timing", "--execution-ref", task_ref]) == (
        "GET", "/api/agent/v1/workbench/timing?execution_ref=task%3A" + "a" * 64, None,
    )
    for args in [
        ["workbench-timing-capture"],
        ["workbench-timing-capture", "--window-ms", "0"],
        ["workbench-timing-capture", "--window-ms", "1800001"],
        ["workbench-timing-capture", "--window-ms", "900001", "--profile-mode", "first-party-stacks"],
        ["workbench-timing"],
        ["workbench-timing-capture", "--window-ms", "100", "--profile-mode", "all-threads"],
    ]:
        with pytest.raises(SystemExit) as error:
            _run(monkeypatch, client, args)
        assert error.value.code == 2


def test_task_failures_is_task_bound_read_only_get(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, [
        "workbench-task-failures", "--execution-ref", "task:" + "c" * 64,
    ]) == (
        "GET", "/api/agent/v1/workbench/task-failures?execution_ref=task%3A" + "c" * 64, None,
    )
    with pytest.raises(SystemExit) as error:
        _run(monkeypatch, client, ["workbench-task-failures"])
    assert error.value.code == 2


def test_transcript_diagnostics_is_task_bound_read_only_get(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(monkeypatch, client, [
        "workbench-transcript-diagnostics", "--execution-ref", "task:" + "b" * 64,
    ]) == (
        "GET", "/api/agent/v1/workbench/transcript-diagnostics?execution_ref=task%3A" + "b" * 64, None,
    )
    with pytest.raises(SystemExit) as error:
        _run(monkeypatch, client, ["workbench-transcript-diagnostics"])
    assert error.value.code == 2


def test_request_failures_is_bounded_read_only_get(monkeypatch: Any) -> None:
    client = _load_client()

    assert _run(monkeypatch, client, ["workbench-request-failures"]) == (
        "GET",
        "/api/agent/v1/workbench/request-failures?limit=8",
        None,
    )
    assert _run(
        monkeypatch,
        client,
        ["workbench-request-failures", "--limit", "1"],
    ) == (
        "GET",
        "/api/agent/v1/workbench/request-failures?limit=1",
        None,
    )
    for limit in ("0", "9"):
        with pytest.raises(SystemExit) as error:
            _run(
                monkeypatch,
                client,
                ["workbench-request-failures", "--limit", limit],
            )
        assert error.value.code == 2


def test_monitor_prints_v2_states_instead_of_missing_v1_titles(capsys: Any, monkeypatch: Any) -> None:
    monkeypatch.syspath_prepend(str(SCRIPT.parent))
    spec = importlib.util.spec_from_file_location("agent_control_build_monitor", SCRIPT.with_name("build_monitor.py"))
    assert spec is not None and spec.loader is not None
    monitor = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(monitor)
    monitor._print_workbench_tasks({"tasks": [{
        "execution_ref": "task:" + "a" * 64,
        "lifecycle_state": "terminal",
        "terminal_disposition": "failed",
        "created_at_unix_ms": 1,
        "finalized_at_unix_ms": 2,
    }], "next_cursor": "next"})
    output = capsys.readouterr().out
    assert "1 tasks (next_cursor=next)" in output
    assert " failed " in output


def test_cli_exposes_identity_bound_external_qr_login(monkeypatch: Any) -> None:
    client = _load_client()

    method, path, body = _run(
        monkeypatch,
        client,
        ["external-login-status", "--module-id", "netmusic_music", "--provider", "netease"],
    )
    assert method == "GET" and body is None
    assert path == (
        "/api/agent/v1/resource/external/login/status?"
        "module_id=netmusic_music&provider=netease"
    )

    method, path, body = _run(
        monkeypatch,
        client,
        ["external-login-start", "--module-id", "netmusic_music", "--provider", "netease"],
    )
    assert method == "POST"
    assert path == "/api/agent/v1/resource/external/login/start"
    assert body == {
        "module_id": "netmusic_music",
        "provider": "netease",
        "login_method": "qr",
    }

    method, path, body = _run(
        monkeypatch,
        client,
        [
            "external-login-poll",
            "--module-id",
            "netmusic_music",
            "--provider",
            "netease",
            "--login-session-id",
            "login-session-1",
        ],
    )
    assert method == "POST"
    assert path == "/api/agent/v1/resource/external/login/poll"
    assert body == {
        "module_id": "netmusic_music",
        "provider": "netease",
        "login_session_id": "login-session-1",
    }

    method, path, body = _run(
        monkeypatch,
        client,
        [
            "external-login-cancel",
            "--module-id",
            "netmusic_music",
            "--provider",
            "netease",
            "--login-session-id",
            "login-session-1",
        ],
    )
    assert method == "POST"
    assert path == "/api/agent/v1/resource/external/login/cancel"
    assert body == {
        "module_id": "netmusic_music",
        "provider": "netease",
        "login_session_id": "login-session-1",
    }


def test_cli_exposes_typed_resource_use_coordinator_routes(monkeypatch: Any) -> None:
    client = _load_client()

    assert _run(
        monkeypatch,
        client,
        ["resource-use-status", "--use-id", "resource-use-01"],
    ) == ("GET", "/api/agent/v1/resource/use/resource-use-01", None)

    prepare = {
        "target": {"kind": "local", "resource_id": 7, "item_id": None},
        "idempotency_key": "acceptance:resource-7",
        "instance_policy": "reuse_or_create",
    }
    assert _run(
        monkeypatch,
        client,
        ["resource-use-prepare", "--request-json", __import__("json").dumps(prepare)],
    ) == ("POST", "/api/agent/v1/resource/use/prepare", prepare)

    assert _run(
        monkeypatch,
        client,
        ["resource-use-commit", "--use-id", "resource-use-01"],
    ) == (
        "POST",
        "/api/agent/v1/resource/use/commit",
        {"use_id": "resource-use-01"},
    )
    assert _run(
        monkeypatch,
        client,
        ["resource-use-cancel", "--use-id", "resource-use-01"],
    ) == (
        "POST",
        "/api/agent/v1/resource/use/cancel",
        {"use_id": "resource-use-01"},
    )


def test_cli_imports_only_a_fenced_inbox_file(monkeypatch: Any) -> None:
    client = _load_client()
    assert _run(
        monkeypatch,
        client,
        [
            "file-import",
            "--inbox-file-name",
            "book.txt",
            "--expected-size-bytes",
            "123",
            "--expected-sha256",
            "a" * 64,
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/file/import",
        {
            "inbox_file_name": "book.txt",
            "expected_size_bytes": 123,
            "expected_sha256": "a" * 64,
        },
    )


def test_cli_imports_only_a_fully_fenced_test_directory(monkeypatch: Any) -> None:
    client = _load_client()
    manifest = {
        "expected_file_count": 2,
        "expected_total_size_bytes": 130,
        "files": [
            {
                "relative_path": "chapter.txt",
                "expected_size_bytes": 123,
                "expected_sha256": "a" * 64,
            },
            {
                "relative_path": "media/cover.png",
                "expected_size_bytes": 7,
                "expected_sha256": "b" * 64,
            },
        ],
    }
    assert _run(
        monkeypatch,
        client,
        [
            "test-directory-import",
            "--inbox-directory-name",
            "stage3-mixed-fixture",
            "--request-json",
            json.dumps(manifest),
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/test-directory/import",
        {"inbox_directory_name": "stage3-mixed-fixture", **manifest},
    )


def test_cli_exposes_bounded_identity_injected_resource_control_plane(monkeypatch: Any) -> None:
    client = _load_client()
    list_filter = {
        "resource_id": None,
        "complete": None,
        "action_required": True,
        "review_states": ["published"],
        "review_slots": [{"slot": "facts", "states": ["published"]}],
        "task_states": ["running"],
        "task_stages": ["stage2"],
        "page_size": 20,
        "before": {
            "updated_at_unix_ms": 10,
            "resource_id": 7,
            "projection_revision": 3,
        },
    }
    assert _run(
        monkeypatch,
        client,
        [
            "resource-control-plane-list",
            "--request-json",
            json.dumps(list_filter),
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/control-plane/list",
        list_filter,
    )

    assert _run(
        monkeypatch,
        client,
        ["resource-control-plane-detail", "--resource-id", "7"],
    ) == (
        "GET",
        "/api/agent/v1/resource/control-plane/detail?resource_id=7",
        None,
    )

    task_filter = {
        "resource_id": 7,
        "states": ["running"],
        "stages": ["stage3"],
        "attention": ["dependency"],
        "page_size": 200,
        "before": {
            "updated_at_unix_ms": 11,
            "resource_id": 7,
            "task_id": "stage3-session:1",
        },
    }
    assert _run(
        monkeypatch,
        client,
        [
            "resource-control-plane-task-list",
            "--request-json",
            json.dumps(task_filter),
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/control-plane/tasks",
        task_filter,
    )

    parser = __import__("argparse").ArgumentParser()
    with pytest.raises(SystemExit):
        client._reject_control_plane_authority(
            parser,
            "control-plane",
            {"before": {"owner_id": "caller-owned"}},
        )


def test_cli_exposes_stage1_formal_review_load_and_save_without_client_authority(
    monkeypatch: Any,
) -> None:
    client = _load_client()
    assert _run(
        monkeypatch,
        client,
        [
            "stage1-review-load",
            "--entry-id",
            "entry-1",
            "--unit-id",
            "unit-1",
            "--session-id",
            "session-1",
            "--target-id",
            "item-1",
            "--limit",
            "64",
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/stage1/review/load",
        {
            "entry_id": "entry-1",
            "unit_id": "unit-1",
            "session_id": "session-1",
            "target_id": "item-1",
            "limit": 64,
        },
    )

    save = {
        "units": [
            {
                "entry_id": "entry-1",
                "unit_id": "unit-1",
                "payload_sha256": "a" * 64,
                "decision": {
                    "kind": "fact",
                    "payload": {
                        "structure_action": None,
                        "field_overrides": [],
                        "classification_overrides": [],
                        "item_instruction_updates": [],
                    },
                },
            }
        ],
        "stage1_direct_decisions": [],
    }
    assert _run(
        monkeypatch,
        client,
        ["stage1-review-save", "--request-json", json.dumps(save)],
    ) == (
        "POST",
        "/api/agent/v1/resource/stage1/review/save",
        save,
    )

    parser = __import__("argparse").ArgumentParser()
    with pytest.raises(SystemExit):
        client._reject_stage1_review_authority(
            parser,
            "stage1-review-save",
            {"units": [{"decision": {"value": {"path": "C:/private"}}}]},
        )


def test_cli_exposes_current_stage3_routes_and_rejects_retired_execution(monkeypatch: Any) -> None:
    client = _load_client()

    assert _run(monkeypatch, client, ["stage3-settings"]) == (
        "GET",
        "/api/agent/v1/resource/stage3/settings",
        None,
    )
    assert _run(
        monkeypatch,
        client,
        ["stage3-targets", "--entry-id", "entry-01"],
    ) == (
        "GET",
        "/api/agent/v1/resource/stage3/targets?entry_id=entry-01",
        None,
    )
    for command, route in (
        ("stage3-classifications", "classifications"),
        ("stage3-bindings", "classification-bindings"),
    ):
        assert _run(monkeypatch, client, [command]) == (
            "GET", f"/api/agent/v1/resource/stage3/{route}", None,
        )
    for arguments, classification_id in (
        (["--classification-id", "classification-01"], "classification-01"),
        (["--clear-classification"], None),
    ):
        assert _run(
            monkeypatch, client,
            ["stage3-binding-set", "--entry-id", "entry-01", "--item-id", "item-01", *arguments],
        ) == (
            "POST", "/api/agent/v1/resource/stage3/classification-bindings",
            {"entry_id": "entry-01", "item_id": "item-01", "classification_id": classification_id},
        )
    batch = {
        "selections": [{"source_kind": "local", "entry_id": "entry-01", "selected_item_ids": ["item-01"]}],
        "reindex": False,
    }
    assert _run(monkeypatch, client, ["stage3-knowledge-start", "--request-json", json.dumps(batch)]) == (
        "POST", "/api/agent/v1/resource/stage3/knowledge-batch/start", batch,
    )
    for command in ("stage3-start", "stage3-status", "stage3-cancel", "stage3-review-detail", "stage3-test-query"):
        with pytest.raises(SystemExit):
            _run(monkeypatch, client, [command])
    assert _run(monkeypatch, client, ["stage3-ocr-capabilities"]) == (
        "GET",
        "/api/agent/v1/resource/stage3/ocr-capabilities",
        None,
    )


def test_cli_exposes_bounded_stage2_native_routes(monkeypatch: Any) -> None:
    client = _load_client()
    start_request = {
        "selections": [
            {
                "entry_id": "entry-01",
                "expected_revision": 7,
                "target_item_ids": ["item-01"],
            },
            {
                "entry_id": "entry-02",
                "expected_revision": 9,
                "target_item_ids": [],
            },
        ]
    }

    assert _run(
        monkeypatch,
        client,
        [
            "stage2-start",
            "--request-json",
            json.dumps(start_request),
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/stage2/start",
        start_request,
    )
    with pytest.raises(SystemExit):
        _run(
            monkeypatch,
            client,
            [
                "stage2-start",
                "--entry-id",
                "entry-01",
                "--item-id",
                "item-01",
                "--no-force",
            ],
        )
    missing_revision = {
        "selections": [
            {"entry_id": "entry-01", "target_item_ids": ["item-01"]},
        ]
    }
    with pytest.raises(SystemExit):
        _run(
            monkeypatch,
            client,
            ["stage2-start", "--request-json", json.dumps(missing_revision)],
        )
    assert _run(
        monkeypatch,
        client,
        ["stage2-status", "--session-id", "42"],
    ) == (
        "GET",
        "/api/agent/v1/resource/stage2/status?session_id=42",
        None,
    )
    assert _run(
        monkeypatch,
        client,
        ["stage2-cancel", "--session-id", "42"],
    ) == (
        "POST",
        "/api/agent/v1/resource/stage2/cancel",
        {"session_id": 42},
    )
    for operation in ("stage2-pause", "stage2-resume"):
        action = operation.removeprefix("stage2-")
        assert _run(
            monkeypatch,
            client,
            [operation, "--session-id", "42", "--expected-revision", "7"],
        ) == (
            "POST",
            f"/api/agent/v1/resource/stage2/{action}",
            {"session_id": 42, "expected_revision": 7},
        )
    assert _run(
        monkeypatch,
        client,
        [
            "stage2-retry",
            "--session-id",
            "42",
            "--expected-revision",
            "7",
            "--node-id",
            "comment",
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/stage2/retry",
        {"session_id": 42, "expected_revision": 7, "node_id": "comment"},
    )


def test_cli_exposes_typed_unified_review_routes_with_full_cas(monkeypatch: Any) -> None:
    client = _load_client()
    json_module = __import__("json")

    list_filter = {"stages": ["stage2"], "states": ["pending"], "page_size": 20}
    assert _run(
        monkeypatch,
        client,
        ["review-list", "--request-json", json_module.dumps(list_filter)],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/list",
        list_filter,
    )
    batch_plan = {
        "query_sha256": "a" * 64,
        "action": {"kind": "claim", "lease_duration_ms": 300_000},
        "review_ids": ["12", "20"],
    }
    assert _run(
        monkeypatch,
        client,
        ["review-batch-plan", "--request-json", json_module.dumps(batch_plan)],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/batch/plan",
        batch_plan,
    )
    assert _run(
        monkeypatch,
        client,
        ["review-batch-execute", "--plan-sha256", "b" * 64],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/batch/execute",
        {"plan_sha256": "b" * 64},
    )
    parser = __import__("argparse").ArgumentParser()
    with pytest.raises(SystemExit):
        client._reject_batch_authority(
            parser,
            "review-batch-plan",
            {
                "owner_id": "forged-owner",
                "nested": {"actor_id": "forged-actor", "now_unix_ms": 1},
            },
        )
    assert _run(
        monkeypatch,
        client,
        ["review-detail", "--review-id", "12"],
    ) == (
        "GET",
        "/api/agent/v1/resource/review/detail?review_id=12",
        None,
    )
    event_filter = {"review_id": "12", "page_size": 50, "after": None}
    assert _run(
        monkeypatch,
        client,
        ["review-events", "--request-json", json_module.dumps(event_filter)],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/events",
        event_filter,
    )
    assert _run(
        monkeypatch,
        client,
        [
            "review-claim",
            "--review-id",
            "12",
            "--expected-revision",
            "3",
            "--lease-duration-ms",
            "300000",
        ],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/claim",
        {"review_id": "12", "expected_revision": 3, "lease_duration_ms": 300000},
    )
    assert _run(
        monkeypatch,
        client,
        ["review-release", "--review-id", "12", "--expected-revision", "4"],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/release",
        {"review_id": "12", "expected_revision": 4},
    )
    draft = {
        "review_id": "12",
        "candidate_sha256": "a" * 64,
        "expected_draft_revision": 0,
        "draft_revision": 1,
        "payload": {
            "kind": "stage3_corpus",
            "payload": {
                "pending_id": "stage3-pending-01",
                "candidate_manifest_sha256": "b" * 64,
                "decision": "publish_test_corpus",
                "reason_code": "accepted",
                "note": "",
            },
        },
    }
    assert _run(
        monkeypatch,
        client,
        ["review-draft-save", "--request-json", json_module.dumps(draft)],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/draft-save",
        draft,
    )
    full_fence_args = [
        "--review-id",
        "12",
        "--expected-revision",
        "7",
        "--expected-draft-revision",
        "2",
        "--expected-decision-revision",
        "1",
        "--expected-publication-revision",
        "0",
    ]
    fence = {
        "review_id": "12",
        "expected_revision": 7,
        "expected_draft_revision": 2,
        "expected_decision_revision": 1,
        "expected_publication_revision": 0,
    }
    for operation in ["review-return", "review-reject"]:
        action = "return" if operation == "review-return" else "reject"
        assert _run(
            monkeypatch,
            client,
            [
                operation,
                *full_fence_args,
                "--reason-code",
                "needs_revision",
                "--note",
                "bounded note",
            ],
        ) == (
            "POST",
            f"/api/agent/v1/resource/review/{action}",
            {**fence, "reason_code": "needs_revision", "note": "bounded note"},
        )
    for operation in ["review-publish", "review-reconcile"]:
        action = "publish" if operation == "review-publish" else "reconcile"
        assert _run(
            monkeypatch,
            client,
            [operation, *full_fence_args],
        ) == (
            "POST",
            f"/api/agent/v1/resource/review/{action}",
            fence,
        )
    quarantine = {
        "source": "unified",
        "invalid_id": "invalid_review_12_" + "b" * 40,
        "record_label": "12",
        "expected_revision": 7,
        "record_fingerprint_sha256": "b" * 64,
    }
    assert _run(
        monkeypatch,
        client,
        ["review-quarantine", "--request-json", json_module.dumps(quarantine)],
    ) == (
        "POST",
        "/api/agent/v1/resource/review/quarantine",
        quarantine,
    )


def test_cli_exposes_digest_only_resource_mutation_routes(monkeypatch: Any) -> None:
    client = _load_client()
    plan_request = {
        "expected_catalog_revision": 7,
        "targets": [
            {"resource_id": 12, "expected_resource_revision": 3},
        ],
        "operation": {
            "kind": "split",
            "outputs": [
                {"container_name": "second-volume", "item_ids": ["chapter-2"]},
            ],
        },
    }
    assert _run(
        monkeypatch,
        client,
        ["resource-mutation-plan", "--request-json", json.dumps(plan_request)],
    ) == (
        "POST",
        "/api/agent/v1/resource/mutation/plan",
        plan_request,
    )
    assert _run(
        monkeypatch,
        client,
        ["resource-mutation-execute", "--plan-sha256", "c" * 64],
    ) == (
        "POST",
        "/api/agent/v1/resource/mutation/execute",
        {"plan_sha256": "c" * 64},
    )

    parser = __import__("argparse").ArgumentParser()
    with pytest.raises(SystemExit):
        client._reject_mutation_authority(
            parser,
            "resource-mutation-plan",
            {
                "targets": [
                    {
                        "resource_id": 12,
                        "expected_source_fence_sha256": "a" * 64,
                    },
                ],
                "operation": {
                    "kind": "split",
                    "outputs": [
                        {
                            "credential_file_name": "forged.ycr",
                            "requested_at_unix_ms": 1,
                        },
                    ],
                },
            },
        )


def test_script_manifest_tracks_review_stage2_and_stage3_client() -> None:
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    assert manifest["version"] == "0.20.0"
    names = {entry["name"] for entry in manifest["scripts"]}
    assert {
        "network-timing-capture",
        "network-timing",
        "review-list",
        "workbench-transcript-diagnostics",
        "workbench-task-failures",
        "workbench-task-cancel",
        "review-batch-plan",
        "review-batch-execute",
        "resource-mutation-plan",
        "resource-mutation-execute",
        "review-detail",
        "review-events",
        "review-claim",
        "review-release",
        "review-draft-save",
        "review-return",
        "review-reject",
        "review-publish",
        "review-quarantine",
        "review-reconcile",
        "stage1-review-load",
        "stage1-review-save",
        "stage2-start",
        "stage2-status",
        "stage2-cancel",
        "stage2-pause",
        "stage2-resume",
        "stage2-retry",
        "stage3-settings",
        "stage3-targets",
        "tasks",
        "task",
        "beichen-workbench-delivery",
        "workbench-thread-release",
        "capability-registry-diagnostics",
        "cognition-diagnostics",
        "cognition-chain-capture",
        "cognition-chain",
        "personal-link-diagnostics",
        "stage3-classifications",
        "stage3-bindings",
        "stage3-binding-set",
        "stage3-knowledge-start",
        "stage3-ocr-capabilities",
        "resource-control-plane-detail",
        "resource-control-plane-list",
        "resource-control-plane-task-list",
        "file-import",
        "workbench-request-failures",
    } <= names
    stage2_start = next(
        entry for entry in manifest["scripts"] if entry["name"] == "stage2-start"
    )
    assert stage2_start["arguments"] == ["request_json"]
