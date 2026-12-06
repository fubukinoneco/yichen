"""Desktop-shaped subprocess smoke with a hermetic provider and real effect owners."""

import asyncio
import hashlib
import json
import os
import sys
from contextlib import asynccontextmanager
from pathlib import Path
from secrets import token_hex
from shutil import copytree
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import Operation
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.request_failure_diagnostics import REQUEST_FAILURES_OPERATION
from core.yichen_llm_workbench.v2.shared_channel_state import CHANNEL_CACHE_REFRESH, HOST_CHANNEL_STATE_OPERATION
from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF

from .test_furnace_private import _mock_openai_wire, _row, _setup
from .test_furnace_workbench_consumer import _Relay


_IDENTITY = dict(owner_person_id="person-id", subject_id="subject-id", workspace_id="workspace-id",
                 identity_epoch="epoch-1")
_TERMINAL = {"completed", "failed", "unknown", "interrupted"}
_CHART_TOOL = "wb_" + hashlib.sha256(DATA_CHART_DESCRIPTOR_REF.encode()).hexdigest()[:32]


class _StdioHost:
    def __init__(self, process, relay):
        self.process = process
        self.relay = relay
        self.pending = {}
        self.callbacks = set()

    async def send(self, **frame):
        self.process.stdin.write((json.dumps({"protocol_version": 3, **frame}) + "\n").encode())
        await self.process.stdin.drain()

    async def call(self, operation, payload, *, request_id=None, failure=None):
        request_id = request_id or uuid4().hex
        future = asyncio.get_running_loop().create_future()
        self.pending[request_id] = future
        try:
            await self.send(type="request", request_id=request_id, operation=operation, payload=payload,
                            trace={"trace_id": uuid4().hex, "span_id": token_hex(8)}, max_output_bytes=1_048_576)
            reply = await asyncio.wait_for(future, timeout=12)
        finally:
            self.pending.pop(request_id, None)
        if failure:
            assert (reply["type"], reply["code"]) == ("failure", failure), (operation, reply)
            return None
        assert reply["type"] == "result", (operation, reply)
        return reply["payload"]

    async def native(self, operation, /, *, failure=None, identity=_IDENTITY, **payload):
        return await self.call(NATIVE_INVOKE, {**identity, "operation": operation, "payload": payload}, failure=failure)

    async def management(self, operation, **payload):
        return await self.call(operation, {"operation": operation, "schema_version": "2.0", **payload})

    async def _callback(self, frame):
        reply = {"gateway_request_id": frame["gateway_request_id"]}
        operation = frame["operation"]
        if not operation.startswith("host.furnace."):
            await self.send(type="host_failure", code="sidecar.host_gateway_unavailable", **reply)
            return
        try:
            result = await asyncio.to_thread(self.relay.request, parent_request_id=frame["parent_request_id"],
                operation=operation, payload=frame["payload"], timeout_seconds=3)
        except SidecarHostGatewayError as exc:
            await self.send(type="host_failure", code=exc.code, **reply)
        else:
            await self.send(type="host_result", payload=result, **reply)

    async def read(self):
        try:
            while line := await self.process.stdout.readline():
                frame = json.loads(line)
                if frame["type"] == "host_request":
                    task = asyncio.create_task(self._callback(frame))
                    self.callbacks.add(task)
                elif frame["type"] in {"result", "failure"}:
                    pending = self.pending.get(frame["request_id"])
                    if pending is not None and not pending.done():
                        pending.set_result(frame)
                else:
                    raise AssertionError(frame)
                for task in tuple(self.callbacks):
                    if task.done():
                        self.callbacks.remove(task)
                        task.result()
        finally:
            for future in self.pending.values():
                if not future.done():
                    future.set_exception(AssertionError("sidecar closed without a terminal reply"))


@asynccontextmanager
async def _host(tmp_path, resources, core, relay, checkpoint, frozen):
    repo = Path(__file__).resolve().parents[2]
    token = token_hex(32)
    root = Path("\\\\?\\" + str(tmp_path))
    search_path = root / "search" / "channels.json"
    search = BeichenSearchChannels(search_path)
    argv = [str(frozen)] if frozen else [sys.executable, "-B", "-m", "core.yichen_llm_workbench.sidecar"]
    process = await asyncio.create_subprocess_exec(
        *argv, "--staged-stdio",
        "--data-root", str(root / "workbench"), "--resource-root", "\\\\?\\" + str(resources),
        "--channel-config-root", str(core.config_store.channel_config_root),
        "--search-channel-config", str(search_path),
        "--channel-permit-root", str(root / "channel-permits"), cwd=repo,
        env={**os.environ, "YICHEN_LLM_WORKBENCH_SESSION_TOKEN": token}, limit=4_194_304,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
    )
    host = _StdioHost(process, relay)
    stderr = asyncio.create_task(process.stderr.read())
    reader = None
    loop = asyncio.get_running_loop()
    checks = []

    def check(*, payload, **_):
        future = asyncio.run_coroutine_threadsafe(host.call("host.workbench.furnace.check", payload,
            request_id="private-furnace-" + uuid4().hex), loop)
        proof = future.result(timeout=4)
        checks.append((payload["attempt_id"], proof))
        return proof

    checkpoint.request = check
    try:
        async with asyncio.timeout(30):
            await host.send(type="hello", session_token=token)
            assert json.loads(await process.stdout.readline())["type"] == "hello_accepted"
            reader = asyncio.create_task(host.read())
            while (health := await host.call("system.health", {}))["status"] == "starting":
                await asyncio.sleep(0.1)
            assert health["status"] == "ready", health
            assert await host.call(HOST_CHANNEL_STATE_OPERATION, {"state_revision": 1, "status": "ready",
                **channel_safety_projection(core.config_store.load_registered_channels()),
                **search.safety_projection(search.read_configuration())}) == {"state_revision": 1}
            await host.management(CHANNEL_CACHE_REFRESH)
        yield host, checks
        await host.send(type="shutdown")
        assert await asyncio.wait_for(process.wait(), timeout=8) == 0, await stderr
    finally:
        if process.returncode is None:
            try:
                process.kill()
            except ProcessLookupError:
                pass
            await asyncio.wait_for(process.wait(), timeout=5)
        if reader is not None:
            await reader
        if host.callbacks:
            await asyncio.gather(*host.callbacks)
        await stderr


async def _events(host, scope, *, turn_id=None):
    cursor, events = 0, []
    async with asyncio.timeout(45):
        while True:
            page = await host.native("llm.interactive.events.read", **scope, after_sequence=cursor,
                                     limit=50, wait_ms=500 if turn_id else 0)
            events.extend(page["events"])
            cursor = page["next_sequence"]
            states = [event["payload"] for event in events if event["kind"] == "turn.state"
                      and event["payload"].get("turn_id") == turn_id and event["payload"]["state"] in _TERMINAL]
            if states or (not turn_id and len(page["events"]) < 50):
                assert [event["sequence"] for event in events] == list(range(1, cursor + 1))
                if turn_id:
                    assert len(states) == 1 and states[0]["state"] == "completed", states
                return events


@pytest.mark.skipif(os.name != "nt", reason="Windows desktop extended-path stdio smoke")
@pytest.mark.parametrize("mode", ["source", "frozen"] if os.environ.get("YICHEN_OFFLINE_SMOKE_FROZEN") else ["source"])
def test_staged_native_host_keeps_tool_chain_and_model_selection_across_restart(tmp_path, monkeypatch, mode):
    repo = Path(__file__).resolve().parents[2]
    frozen = None
    if mode == "frozen":
        frozen = Path(os.environ["YICHEN_OFFLINE_SMOKE_FROZEN"]).resolve(strict=True)
        assert frozen.name == "llm-workbench-sidecar.exe" and frozen.is_relative_to(repo / ".tmp" / "managed-runs")
    wires = []
    tools = 8

    def wire(request):
        assert request.url.host == "fixture.example" and request.url.path == "/v1/chat/completions"
        sample = json.loads(request.content)
        wires.append(sample)
        if sample["model"] == "short-physical":
            message, finish = {"content": "short terminal answer"}, "stop"
        else:
            assert sample["model"] == "tool-physical"
            assert any(tool["function"]["name"] == _CHART_TOOL for tool in sample["tools"])
            index = len(wires) - 2
            results = [row for row in sample["messages"] if row["role"] == "tool"]
            assert [row["tool_call_id"] for row in results] == [f"chart-{n}" for n in range(index)]
            assert all("fixed-document-v1" in row["content"] for row in results)
            if index == tools:
                message, finish = {"content": "long terminal answer"}, "stop"
            else:
                arguments = json.dumps({"action": "read_guide", "chart_type": "reading"})
                message, finish = {"tool_calls": [{"id": f"chart-{index}", "type": "function",
                    "function": {"name": _CHART_TOOL, "arguments": arguments}}]}, "tool_calls"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": finish}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110}})

    _mock_openai_wire(monkeypatch, wire)
    rows = []
    for model_id in ("short", "tool"):
        row = _row("offline-chat", model=model_id, endpoint="https://fixture.example/v1",
                   operations={Operation.CHAT}).model_copy(update={"channel_role": "chat", "provider_id": "openai",
                       "options": {"api_variant": "openai_chat_completions", "workbench_interactive_chat_sse": False,
                                   "model_context_window_tokens": {"short": 64000, "tool": 64000}}})
        row.models[0].provider_model = f"{model_id}-physical"
        rows.append(row)
    channel = rows[0].model_copy(update={"models": [row.models[0] for row in rows]})
    owner, core, gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    resources = frozen.parent / "_internal" if frozen else tmp_path / "resources"
    original = core.config_store.channel_config_root / "channels.json"
    original_bytes = original.read_bytes()

    async def verify():
        main_ref = provider_model_option_ref(channel.channel_id, "short")
        other_ref = provider_model_option_ref(channel.channel_id, "tool")
        async with _host(tmp_path, resources, core, relay, checkpoint, frozen) as (host, checks):
            settings = await host.management("llm.control.snapshot")
            assert settings["model_settings"]["default_main_model_ref"] is None
            try:
                result = await host.management("llm.control.apply", caller_idempotency_key="staged-native-selection",
                    expected_settings_revision=settings["settings"]["settings_revision"],
                    patch={"default_main_model_ref": main_ref, "default_approval_model_ref": other_ref})
            except AssertionError as error:
                raise AssertionError(await host.management(REQUEST_FAILURES_OPERATION, limit=4)) from error
            assert result["disposition"] == "applied", result
            session = (await host.native("conversation.framework.session.create", mutation_id=uuid4().hex,
                title="Offline staged native smoke", project_id=None, permission_mode="user_approval"))["session"]
            scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
            await host.native("llm.interactive.events.read", **scope, failure="conversation.framework.native_identity_changed",
                              identity={**_IDENTITY, "subject_id": "unbound-subject"})
            finals = []
            for text, selected, calls in (("short", {}, 1), ("long", {"model_option_ref": other_ref}, tools + 1)):
                payload = {**scope, **selected, "request_id": uuid4().hex, "text": text}
                turn = await host.native("llm.interactive.turn.start", **payload)
                events = await _events(host, scope, turn_id=turn["turn_id"])
                own_events = [event["payload"] for event in events if event["kind"] == "item.completed"
                              and event["payload"].get("turn_id") == turn["turn_id"]]
                replies = [event["text"] for event in own_events if event["item_type"] == "assistant_message"
                           and event.get("channel", "final_answer") == "final_answer"]
                assert replies == [f"{text} terminal answer"]
                assert [event["payload"]["total_tokens"] for event in events if event["kind"] == "model.usage"
                        and event["payload"].get("turn_id") == turn["turn_id"]] == [110] * calls
                finals += replies
                assert await host.native("llm.interactive.turn.start", **payload) == turn
            assert len([event for event in events if event["kind"] == "tool.state"
                        and event["payload"]["state"] == "completed"]) == tools
            submissions = [body for action, body in relay.requests if action == "submit"]
            assert len({body["attempt_id"] for body in submissions}) == len(wires) == len(submissions) == tools + 2
            assert checks == [(body["attempt_id"], {"allowed": True}) for body in submissions]
            before = await _events(host, scope)

        async with _host(tmp_path, resources, core, relay, checkpoint, frozen) as (host, checks):
            settings = (await host.management("llm.control.snapshot"))["model_settings"]
            assert (settings["default_main_model_ref"], settings["default_approval_model_ref"]) == (main_ref, other_ref)
            after = await _events(host, scope)
            assert after == before and not checks
            assert [event["payload"]["text"] for event in after if event["kind"] == "item.completed"
                    and event["payload"]["item_type"] == "assistant_message"
                    and event["payload"].get("channel", "final_answer") == "final_answer"] == finals
            assert len(wires) == tools + 2 and original.read_bytes() == original_bytes

    try:
        relay = _Relay(owner, checkpoint)
        if not frozen:
            for resource in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                             "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
                copytree(repo / resource, resources / resource)
        asyncio.run(verify())
    finally:
        owner.close()
        gateway.stop()
