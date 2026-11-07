import assert from "node:assert/strict";
import test from "node:test";
import { ReadingChat } from "../../../../components/system/yichen.research_reader/frontend/reading-chat.js";
import type { ComponentLlmWorkbenchTool } from "../../src/components/component-standard-tools/llm-workbench.js";

function fixture(options: { submitError?: unknown; submitRejection?: { code?: string; message?: string }; delayed?: boolean; badResult?: boolean; image?: boolean; imageFail?: boolean } = {}) {
  const calls: string[] = [], acks: unknown[] = [];
  let resolveGet: (() => void) | undefined;
  const port = {
    async taskSubmit() { calls.push("submit"); if (options.submitError) throw options.submitError; if (options.submitRejection) return { admitted: false, execution_ref: null, error: options.submitRejection }; return { admitted: true, execution_ref: "exec:test" }; },
    async taskGet() { calls.push("get"); if (options.delayed) await new Promise<void>(resolve => { resolveGet = resolve; }); return { disposition: "final", task: { lifecycle_state: "terminal" } }; },
    async terminalReportPull() { calls.push("pull"); return { reports: [{ report_ref: "report:one", execution_ref: "exec:test", external_task_ref: "request.one", terminal_disposition: "completed", result_summary: options.badResult ? "" : "完整答复", errors: [],
      ...(options.image ? { artifacts: [{ artifact_ref: "artifact:public", sha256: "a".repeat(64), media_type: "image/png", size_bytes: 68 }] } : {}) }] }; },
    async terminalReportAck(request: unknown) { calls.push("ack"); acks.push(request); return { acknowledged: true }; },
    async taskCancel() { calls.push("cancel"); return {}; },
  } as unknown as ComponentLlmWorkbenchTool;
  const saved: unknown[] = [];
  return { chat: new ReadingChat(port, () => "request.one", async () => {}, async request => {
    calls.push("image"); assert.equal(calls.includes("ack"), false); assert.equal(request.artifact_ref, "artifact:public");
    if (options.imageFail) throw new Error("component_image.read_failed");
    const bytes = Uint8Array.from(Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64"));
    return { execution_ref: "exec:test", report_ref: "report:one", artifact_ref: "artifact:public", sha256: "a".repeat(64), media_type: "image/png", size_bytes: bytes.length, bytes };
  }, async image => { saved.push(image); }), calls, acks, saved, resolve: () => resolveGet?.() };
}

test("ordinary chat consumes plain result_summary with fixed ACK, no package or private tools", async () => {
  const f = fixture(); await f.chat.ask("为何？", { current_page: "本页材料" });
  assert.deepEqual(f.calls, ["submit", "get", "pull", "ack"]);
  assert.equal(f.chat.getSnapshot().messages[1]?.text, "完整答复");
  assert.equal((f.acks[0] as { disposition: string }).disposition, "accepted");
  assert.equal(f.chat.getSnapshot().busy, false);
});
test("unknown submit is not automatically repeated and leaves an actionable error", async () => {
  const f = fixture({ submitError: Error("unconfirmed") }); await f.chat.ask("问", {});
  assert.deepEqual(f.calls, ["submit"]); assert.equal(f.chat.getSnapshot().error, "unconfirmed");
  assert.equal(f.chat.getSnapshot().busy, false);
  f.chat.discard(); assert.deepEqual(f.chat.getSnapshot().messages, []); assert.equal(f.chat.getSnapshot().error, null);
});

test("NoChat throw and submit rejection explain the missing configuration without polling or retrying", async () => {
  const failures: Array<{ submitError?: unknown; submitRejection?: { code?: string; message?: string } }> = [
    { submitError: Object.assign(new Error("Desktop runtime command failed"), { code: "llm.workbench.chat_unconfigured" }) },
    { submitRejection: { code: "llm.workbench.chat_unconfigured", message: "Desktop runtime command failed" } },
  ];
  for (const failure of failures) {
    const f = fixture(failure); await f.chat.ask("问", {});
    assert.deepEqual(f.calls, ["submit"]);
    assert.equal(f.chat.getSnapshot().error, "工作台尚未配置可用的对话渠道或默认模型。");
    assert.equal(f.chat.getSnapshot().busy, false);
    f.chat.discard();
    assert.deepEqual(f.chat.getSnapshot().messages, []);
    assert.equal(f.chat.getSnapshot().error, null);
    assert.deepEqual(f.calls, ["submit"]);
    delete failure.submitError; delete failure.submitRejection;
    await f.chat.ask("重新提问", {});
    assert.deepEqual(f.calls, ["submit", "submit", "get", "pull", "ack"]);
    assert.equal(f.chat.getSnapshot().error, null);
    assert.equal(f.chat.getSnapshot().busy, false);
  }
});

test("other submit errors preserve their original message and unknown-value fallback", async () => {
  for (const error of [
    { code: "llm.workbench.request_failed", message: "原有拒绝消息" },
    { code: "llm.workbench.chat_unconfigured.extra", message: "非 NoChat 拒绝" },
    {},
  ]) {
    const f = fixture({ submitRejection: error }); await f.chat.ask("问", {});
    assert.deepEqual(f.calls, ["submit"]);
    assert.equal(f.chat.getSnapshot().error, "message" in error ? error.message : "工作台未受理本次提问。");
    assert.equal(f.chat.getSnapshot().busy, false);
  }
  const f = fixture({ submitError: "unknown" }); await f.chat.ask("问", {});
  assert.equal(f.chat.getSnapshot().error, "提问结果未确认，可丢弃后重新发送。");
  assert.deepEqual(f.calls, ["submit"]);
  assert.equal(f.chat.getSnapshot().busy, false);
});
test("discard during observation never accepts late answers", async () => {
  const f = fixture({ delayed: true }); const pending = f.chat.ask("问", {});
  await new Promise(resolve => setImmediate(resolve)); f.chat.discard(); f.resolve(); await pending;
  assert.deepEqual(f.chat.getSnapshot().messages, []);
  assert.equal((f.acks[0] as { disposition: string }).disposition, "dropped");
});
test("invalid terminal answers are dropped rather than persisted", async () => {
  const f = fixture({ badResult: true }); await f.chat.ask("问", {});
  assert.equal((f.acks[0] as { disposition: string }).disposition, "dropped");
  assert.equal(f.chat.getSnapshot().messages.length, 1); assert.ok(f.chat.getSnapshot().error);
});

test("ordinary answers copy actual terminal PNGs before ACK and save only on the explicit existing picker action", async () => {
  const f = fixture({ image: true }); await f.chat.ask("Show the diagram", {});
  assert.deepEqual(f.calls, ["submit", "get", "pull", "image", "ack"]);
  const message = f.chat.getSnapshot().messages[1]!;
  assert.equal(message.images?.length, 1); assert.equal(message.images[0]?.width, 1); assert.equal(f.saved.length, 0);
  await f.chat.saveImage(message.images![0]!); assert.equal(f.saved.length, 1);
  f.chat.discard(); await f.chat.saveImage(message.images![0]!); assert.equal(f.saved.length, 1);
});

test("ordinary missing image keeps its plain answer and a visible failure without a model retry", async () => {
  const f = fixture({ image: true, imageFail: true }); await f.chat.ask("Show the diagram", {});
  const message = f.chat.getSnapshot().messages[1]!;
  assert.equal(message.text, "完整答复"); assert.deepEqual(message.images, []); assert.equal(message.imageErrors?.length, 1);
  assert.deepEqual(f.calls, ["submit", "get", "pull", "image", "ack"]);
  assert.equal((f.acks[0] as { disposition: string }).disposition, "accepted");
});
