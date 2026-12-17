import assert from "node:assert/strict";
import test from "node:test";
import {
  cancelFrameworkRun,
  frameworkConversationError,
  frameworkConversationReadDeferred,
  readFrameworkMessages,
  readFrameworkProfile,
  readFrameworkRunPageFields,
  readFrameworkRunWindow,
  respondFrameworkInteraction,
} from "../src/platform/framework-conversation-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  RemoteMutationKeyLease,
  type WorkspaceCapabilityRuntimePort,
} from "../src/platform/remote-capability-runtime.js";
import { frameworkRun } from "./fixtures/framework-run.js";

test("framework profile reuses the bounded revision projection without sending avatar bytes", async () => {
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      assert.equal(request.content_id, "server.conversation");
      assert.equal(request.action, "conversation.framework_profile");
      assert.deepEqual(request.arguments, { known_revision: 17 });
      assert.equal(request.effect, "read_only");
      return {
        content_id: request.content_id,
        action: request.action,
        data: { enabled: true, not_modified: true, member_id: "b".repeat(32) },
      };
    },
  };
  const previous = {
    enabled: true,
    display_name: "Current",
    avatar_data_url: "data:image/png;base64,AA==",
    revision: 17,
  };
  const profile = await readFrameworkProfile(
    runtime,
    "a".repeat(32),
    true,
    previous,
  );
  assert.equal(profile.avatar_data_url, previous.avatar_data_url);
  assert.equal(profile.member_id, "b".repeat(32));
});

test("framework interaction mutations bind the exact handle, interaction kind and server thread", async () => {
  const calls: Array<Parameters<WorkspaceCapabilityRuntimePort["invoke"]>[0]> =
    [];
  const run = frameworkRun({
    status: "waiting_for_confirmation",
    interaction: {
      interaction_id: "confirmation-1",
      kind: "confirmation",
      prompt: "确认更新",
      subject: "指定文件",
      expected_format: null,
      expires_at: null,
    },
  });
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      calls.push(request);
      return {
        content_id: request.content_id,
        action: request.action,
        data: { accepted: true, run_id: run.run_id },
      };
    },
  };
  await respondFrameworkInteraction(
    runtime,
    "a".repeat(32),
    run,
    { kind: "confirmation", decision: "approve" },
    new RemoteMutationKeyLease(() => "1".repeat(32)),
  );
  assert.ok(run.interaction);
  const inputRun = {
    ...run,
    status: "waiting_for_input" as const,
    interaction: { ...run.interaction, kind: "input" as const, subject: null },
  };
  await respondFrameworkInteraction(
    runtime,
    "a".repeat(32),
    inputRun,
    { kind: "input", text: "补充参数" },
    new RemoteMutationKeyLease(() => "2".repeat(32)),
    "b".repeat(32),
  );
  await cancelFrameworkRun(
    runtime,
    "a".repeat(32),
    run,
    new RemoteMutationKeyLease(() => "3".repeat(32)),
    "b".repeat(32),
  );
  assert.equal(calls[0]?.action, "framework.respond");
  assert.deepEqual(calls[0]?.arguments, {
    mutation_id: "1".repeat(32),
    run_id: run.run_id,
    run_handle: run.run_handle,
    interaction_id: "confirmation-1",
    kind: "confirmation",
    decision: "approve",
  });
  assert.equal(calls[1]?.action, "conversation.framework_respond");
  assert.deepEqual(calls[1]?.arguments, {
    mutation_id: "2".repeat(32),
    run_id: run.run_id,
    run_handle: run.run_handle,
    interaction_id: "confirmation-1",
    kind: "input",
    text: "补充参数",
    thread_id: "b".repeat(32),
  });
  assert.equal(calls[2]?.action, "conversation.framework_cancel");
  assert.deepEqual(calls[2]?.arguments, {
    mutation_id: "3".repeat(32),
    run_id: run.run_id,
    run_handle: run.run_handle,
    thread_id: "b".repeat(32),
  });
  assert.ok(
    calls.every(
      (request) =>
        request.effect === "mutation" &&
        request.idempotency_key ===
          (request.arguments as { mutation_id: string }).mutation_id,
    ),
  );
  assert.ok(calls.every((request) => !request.action.endsWith("send")));
});

test("interaction retries preserve the mutation lease and unsupported operations never fall back to send", async () => {
  const run = frameworkRun({
    status: "waiting_for_input",
    interaction: {
      interaction_id: "input-1",
      kind: "input",
      prompt: "补充信息",
      subject: null,
      expected_format: null,
      expires_at: null,
    },
  });
  const keys: Array<string | null> = [];
  let fail = true;
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      assert.equal(request.action, "framework.respond");
      const key = request.idempotency_key;
      assert.ok(typeof key === "string");
      keys.push(key);
      if (fail) {
        fail = false;
        throw new DesktopRuntimeError(
          "remote.capability_operation_unsupported",
          "fixture",
        );
      }
      return {
        content_id: request.content_id,
        action: request.action,
        data: { accepted: true, run_id: run.run_id },
      };
    },
  };
  const lease = new RemoteMutationKeyLease(() => "4".repeat(32));
  await assert.rejects(
    respondFrameworkInteraction(
      runtime,
      "a".repeat(32),
      run,
      { kind: "input", text: "参数" },
      lease,
    ),
  );
  await respondFrameworkInteraction(
    runtime,
    "a".repeat(32),
    run,
    { kind: "input", text: "参数" },
    lease,
  );
  assert.deepEqual(keys, ["4".repeat(32), "4".repeat(32)]);
  await assert.rejects(
    respondFrameworkInteraction(
      runtime,
      "a".repeat(32),
      run,
      { kind: "confirmation", decision: "approve" },
      lease,
    ),
    /交互已结束或已更新/,
  );
  assert.equal(keys.length, 2);
});

test("structured history retains complete segments and follows run continuations only when supplied", async () => {
  const calls: Array<Record<string, unknown>> = [];
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      calls.push(request.arguments as Record<string, unknown>);
      const continuation =
        (request.arguments as { run_cursor?: number }).run_cursor !== undefined;
      return {
        content_id: request.content_id,
        action: request.action,
        data: {
          messages: continuation
            ? []
            : [
                {
                  message_id: "response-1:0",
                  role: "assistant",
                  text: "x".repeat(9000),
                  created_at_unix_ms: 1,
                  response_id: "response-1",
                  response_ordinal: 0,
                  response_segment_count: 1,
                },
              ],
          next_cursor: null,
          framework_runs: [
            frameworkRun({
              run_id: continuation ? "older-active" : "visible-terminal",
            }),
          ],
          runs_next_cursor: continuation ? null : 20,
          run_request_ids: ["visible-request"],
        },
      };
    },
  };
  const first = await readFrameworkMessages(runtime, "a".repeat(32));
  assert.equal(first.messages[0]?.text.length, 9000);
  const window = await readFrameworkRunWindow(
    first,
    (cursor, requestIds) =>
      readFrameworkMessages(runtime, "a".repeat(32), null, cursor, requestIds),
    () => true,
  );
  assert.deepEqual(
    window?.runs?.map((run) => run.run_id),
    ["visible-terminal", "older-active"],
  );
  assert.deepEqual(calls, [
    { cursor: null },
    { cursor: null, run_cursor: 20, run_request_ids: ["visible-request"] },
  ]);
  let extraReads = 0;
  await readFrameworkRunWindow(
    { framework_runs: [frameworkRun()], runs_next_cursor: null },
    async () => {
      extraReads += 1;
      return {};
    },
    () => true,
  );
  assert.equal(extraReads, 0);
});

test("run observation distinguishes a deferred read from missing capability or an invalid response", async () => {
  const deferred = await readFrameworkRunWindow(
    { framework_state_error: "beichen.conversation_history_busy" },
    async () => ({}),
    () => true,
  );
  assert.equal(deferred?.stateError, "beichen.conversation_history_busy");
  assert.equal(deferred?.runs, undefined);
  assert.equal(
    frameworkConversationReadDeferred(
      new DesktopRuntimeError("beichen.conversation_history_busy", "fixture"),
    ),
    true,
  );
  assert.equal(
    frameworkConversationReadDeferred(
      new DesktopRuntimeError("beichen.operation_busy", "fixture"),
    ),
    false,
  );
  assert.equal(
    frameworkConversationReadDeferred(
      new Error("beichen.conversation_history_busy"),
    ),
    false,
  );
  assert.match(
    frameworkConversationError(
      new DesktopRuntimeError("beichen.conversation_history_busy", "fixture"),
      "unavailable",
    ),
    /稍后更新/,
  );
  for (const code of ["beichen.request_timed_out", "beichen.protocol_timed_out", "beichen.ordinary_request_slots_exhausted"]) {
    const message = frameworkConversationError(new DesktopRuntimeError(code, "fixture"), "发送失败");
    assert.match(message, /先刷新/);
    assert.doesNotMatch(message, /请稍后重试|发送失败/);
  }
  assert.throws(
    () => readFrameworkRunPageFields({ runs_next_cursor: 10 }),
    /分页无效/,
  );
  assert.equal(
    readFrameworkRunPageFields({ framework_runs: [], runs_next_cursor: 10 })
      .runs_next_cursor,
    10,
  );
  assert.throws(
    () =>
      readFrameworkRunPageFields({
        framework_runs: [{ ...frameworkRun(), run_handle: null }],
      }),
    /状态无效/,
  );
  await assert.rejects(
    readFrameworkRunWindow(
      { framework_runs: [frameworkRun()], runs_next_cursor: 10 },
      async () => ({ framework_runs: [frameworkRun()], runs_next_cursor: 10 }),
      () => true,
    ),
    /未推进/,
  );
});

test("personal history sends only a cursor; account and conversation are host-authenticated", async () => {
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      assert.equal(request.content_id, "framework.beichen");
      assert.equal(request.action, "framework.messages");
      assert.deepEqual(request.arguments, { cursor: 14 });
      return {
        content_id: request.content_id,
        action: request.action,
        data: { messages: [], next_cursor: null },
      };
    },
  };
  assert.deepEqual(await readFrameworkMessages(runtime, "a".repeat(32), 14), {
    messages: [],
    next_cursor: null,
  });
});
