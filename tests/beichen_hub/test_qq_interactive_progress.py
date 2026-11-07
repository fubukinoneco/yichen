from __future__ import annotations

import asyncio
from contextlib import suppress
import json
import threading

from core.beichen_hub import HubRunStatus
from core.beichen_hub.connectors import (
    NapCatQQConnector, NapCatQQSettings, NapCatSettingsStore,
    OneBotReverseWebSocketServer,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.llm_core import ChatOutput, ReasoningOutputItem, TextOutputItem, ToolCall, ToolCallOutputItem

from .test_agent_runner import CountingHandler, build_runtime, capability, core_admin_message_event, final_output


def test_qq_consumer_sends_public_stage_before_tool_finishes_and_final_separately(tmp_path):
    entered, release = threading.Event(), threading.Event()

    class SlowTool(CountingHandler):
        def execute(self, arguments, context):
            entered.set()
            assert release.wait(timeout=5)
            return super().execute(arguments, context)

    tool = SlowTool("private-tool-result")
    runtime, gateway, _, _, _ = build_runtime(
        tmp_path,
        [ChatOutput(items=[
            ReasoningOutputItem(text="PRIVATE_REASONING_DO_NOT_SEND"),
            TextOutputItem(text="Public stage before the tool"),
            ToolCallOutputItem(tool_call=ToolCall(call_id="PRIVATE_CALL_ID", name="test_echo", arguments={"value": 908172635})),
        ]), final_output("Public final after the tool")],
        registrations=(capability("test.echo", "test_echo", tool),),
    )
    connector = NapCatQQConnector(settings=NapCatQQSettings(bot_qq="30003"))

    def incoming(user_id):
        information = connector.information_from_onebot_event({
            "post_type": "message", "message_type": "group", "self_id": 30003,
            "group_id": 10001, "user_id": user_id, "message_id": user_id,
            "sender": {"user_id": user_id, "nickname": "member"},
            "message": [{"type": "at", "data": {"qq": "30003"}}, {"type": "text", "data": {"text": "Do the task"}}],
        })
        return connector.bridge.to_inbound_event(information)

    first, other_member = incoming(20002), incoming(20003)
    assert first.source.metadata["reply_policy"] == "should_reply"
    assert first.actor.external_id != other_member.actor.external_id
    assert scheduling_key_for_event(first) == scheduling_key_for_event(other_member)
    # Reuse the isolated fake-provider route and test capability authorization;
    # all QQ source, session and reply-target conversion remains real.
    template = core_admin_message_event("qq-test-route")
    first = first.model_copy(update={
        "execution": template.execution,
        "source": first.source.model_copy(update={"metadata": {
            **first.source.metadata,
            "authorization": {"role": "core_admin", "principal_id": first.actor.external_id},
        }}),
    })
    sent, statuses, acked, nacked = [], [], [], []
    runtime.start()
    submission = runtime.submit_event(first)

    async def run_case():
        async def wait_for(predicate):
            try:
                async with asyncio.timeout(4):
                    while not predicate():
                        await asyncio.sleep(0.005)
            except TimeoutError:
                raise AssertionError((runtime.get_run(submission.run_id), len(gateway.requests), entered.is_set(), sent, acked, nacked)) from None

        def acknowledge(response_id, **kwargs):
            acked.append(response_id)
            return runtime.ack_response(response_id, **kwargs)

        def reject(response_id, **kwargs):
            nacked.append((response_id, kwargs))
            return runtime.nack_response(response_id, **kwargs)

        server = OneBotReverseWebSocketServer(
            connector=connector,
            settings_store=NapCatSettingsStore(tmp_path / "qq-settings.json", route_provider=lambda: []),
            claim_responses=runtime.claim_responses, ack_response=acknowledge,
            nack_response=reject, poll_interval_seconds=0.005,
            mark_response_publication_started=runtime._response_delivery.mark_publication_started,
            mark_response_publication_uncertain=runtime._response_delivery.mark_publication_uncertain,
        )
        server._loop = asyncio.get_running_loop()

        class FakeQQConnection:
            async def send(self, serialized):
                payload = json.loads(serialized)
                sent.append(payload)
                statuses.append(runtime.get_run(submission.run_id).status)
                server._pending_echo[payload["echo"]].set_result({
                    "status": "ok", "retcode": 0,
                    "data": {"message_id": 9000 + len(sent)}, "echo": payload["echo"],
                })

        consumer = asyncio.create_task(server._send_pending_loop(FakeQQConnection()))
        try:
            await wait_for(lambda: entered.is_set() and len(acked) == 1)
            assert statuses == [HubRunStatus.RUNNING]
            assert len(gateway.requests) == 1
            assert sent[0]["action"] == "send_group_msg"
            assert sent[0]["params"]["group_id"] == 10001
            assert sent[0]["params"]["message"] == [{"type": "text", "data": {"text": "Public stage before the tool"}}]
            release.set()
            await wait_for(lambda: len(acked) == 2 and runtime.get_run(submission.run_id).status == HubRunStatus.COMPLETED)
            assert sent[1]["params"]["message"] == [{"type": "text", "data": {"text": "Public final after the tool"}}]
            assert len(sent) == 2 and len(set(acked)) == 2
            assert tool.calls == 1 and len(gateway.requests) == 2
            assert nacked == []
            wire = json.dumps(sent)
            for private in ("PRIVATE_REASONING_DO_NOT_SEND", "PRIVATE_CALL_ID", "test_echo", "908172635", "private-tool-result"):
                assert private not in wire
        finally:
            release.set()
            consumer.cancel()
            with suppress(asyncio.CancelledError):
                await consumer
            server.stop()

    try:
        asyncio.run(run_case())
    finally:
        release.set()
        runtime.stop()
