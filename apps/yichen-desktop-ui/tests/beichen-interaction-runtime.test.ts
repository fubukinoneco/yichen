import assert from "node:assert/strict";
import test from "node:test";
import type {
  ActivityContextEnvelope,
  BeichenConversationSendRequest,
  CommandEnvelope,
} from "../../../.tmp/yichen-contracts/index.js";
import { beichenRuntime } from "../src/platform/beichen-runtime.js";

test("Beichen responses carry exact request identity and optional approval feedback into native IPC", async (t) => {
  const calls: BeichenConversationSendRequest[] = [];
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  t.after(() => {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
  });
  Object.defineProperty(globalThis, "window", { configurable: true, value: {
    __TAURI_INTERNALS__: { invoke: async (native: string, { request }: { request: CommandEnvelope<BeichenConversationSendRequest> }) => {
      assert.equal(native, "beichen_conversation_send");
      assert.equal(request.command, "beichen.conversation_send");
      calls.push(request.payload);
      return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
        outcome: { status: "succeeded", data: { request_id: request.payload.request_id } } };
    } },
  } });
  const activityContext: ActivityContextEnvelope = {
    projection: { schema_version: 1, surface: { kind: "desktop", surface_id: "fixture-panel", title: "Fixture" },
      workspace: null, component: null, selection: null, available_capabilities: [], fields: [] },
    authorized_objects: [],
  };
  const identity = { runId: "fixture-run", interactionId: "fixture-approval" };
  for (const decision of ["accepted", "rejected"] as const) {
    await beichenRuntime.respondInteraction(`conversation-${decision}`, "fixture-session", {
      ...identity, kind: "confirmation", decision, decisionFeedback: "请核对执行结果",
    }, "", [], activityContext);
  }
  await beichenRuntime.respondInteraction("conversation-cancelled", "fixture-session", {
    ...identity, kind: "confirmation", decision: "cancelled",
  }, "", [], activityContext);
  await beichenRuntime.respondInteraction("conversation-choice", "fixture-session", {
    runId: "fixture-run", interactionId: "fixture-question", kind: "input",
  }, "保留原格式", [], activityContext);

  assert.deepEqual(calls.map(({ session_id, text, attachments, interaction_response }) => ({ session_id, text, attachments, interaction_response })), [
    { session_id: "fixture-session", text: "", attachments: [], interaction_response: { run_id: "fixture-run", interaction_id: "fixture-approval",
      kind: "confirmation", decision: "accepted", decision_feedback: "请核对执行结果" } },
    { session_id: "fixture-session", text: "", attachments: [], interaction_response: { run_id: "fixture-run", interaction_id: "fixture-approval",
      kind: "confirmation", decision: "rejected", decision_feedback: "请核对执行结果" } },
    { session_id: "fixture-session", text: "", attachments: [], interaction_response: { run_id: "fixture-run", interaction_id: "fixture-approval",
      kind: "confirmation", decision: "cancelled" } },
    { session_id: "fixture-session", text: "保留原格式", attachments: [], interaction_response: { run_id: "fixture-run", interaction_id: "fixture-question", kind: "input" } },
  ]);
});
