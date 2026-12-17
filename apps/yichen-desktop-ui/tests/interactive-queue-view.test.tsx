import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { InteractiveQueuePanel } from "../src/modules/conversation/interactive-queue.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import type { InteractiveQueue, InteractiveQueueRuntime, QueueMutation } from "../src/platform/interactive-queue-runtime.js";

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}

test("compact queue exposes an exact authorized original on hover and focus without using the mutation path", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const document = dom.window.document as Document;
  const globals = { window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = new Map(Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  for (const [key, value] of Object.entries(globals)) {
    Object.defineProperty(globalThis, key, { value, writable: true, configurable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(document.getElementById("root")));
  const state = createInteractiveSessionState();
  const scope = { project_id: "d".repeat(32), conversation_id: "e".repeat(32) };
  const text = "First line\n\n  Second line\t" + "\u{1F539}".repeat(260) + "\nFull tail";
  const item = { entry_id: "a".repeat(32), turn_id: "b".repeat(32), turn_epoch: "c".repeat(32), text,
    model_option_ref: null, attachment_ids: ["f".repeat(32)] };
  const original = { revision: 3, paused: true, entries: [item] };
  const projection = { ...original, entries: [{ ...item, text: [...text].slice(0, 256).join("") }] };
  let readable = original;
  let changes = 0;
  let reads = 0;
  const writeIds: string[] = [];
  const receiptIds: string[] = [];
  const updates: Extract<QueueMutation, { action: "update" }>[] = [];
  const runtime: InteractiveQueueRuntime = {
    read: async (ref) => { assert.deepEqual(ref, scope); reads += 1; return readable; },
    mutate: async (operation) => {
      const { request } = operation;
      writeIds.push(request.request_id);
      if (operation.action !== "update") throw new Error("response lost");
      updates.push(operation);
      return { action: "queue.update", request_id: request.request_id, request_sha256: "a".repeat(64),
        revision: request.expected_revision + 1, disposition: "applied" };
    },
    readReceipt: async (_scope, requestId) => { receiptIds.push(requestId); return null; },
  };
  const onChanged = () => { changes += 1; };
  const render = (next?: InteractiveQueue) => act(async () => root.render(<InteractiveQueuePanel
    runtime={runtime} scope={scope} state={state} canManage canReadReceipt onChanged={onChanged}
    sendTarget={{ kind: "blocked", reason: "尚未确认可接收插话的轮次" }}
    {...(next === undefined ? {} : { projection: next })} />));
  const queue = () => document.querySelector(".interactive-queue");
  const excerpt = () => required(document.querySelector<HTMLElement>(".interactive-queue__excerpt"));
  const message = () => required(excerpt().parentElement);
  const tooltip = () => document.querySelector<HTMLElement>('[role="tooltip"]');
  const dismiss = () => act(async () => dom.window.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape" })));
  const changeDraft = (editor: HTMLTextAreaElement, value: string) => act(async () => {
    required(Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set).call(editor, value);
    editor.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  try {
    await render(projection);
    required(document.querySelector(".interactive-queue__list")).getBoundingClientRect = () => new dom.window.DOMRect(40, 400, 300, 90);
    message().getBoundingClientRect = () => new dom.window.DOMRect(40, 420, 180, 24);
    assert.ok(queue());
    assert.equal(excerpt().tabIndex, 0);
    assert.match(required(excerpt().textContent), /^First line Second line /u);
    assert.doesNotMatch(required(excerpt().textContent), /[\r\n\t]|Full tail/u);
    assert.equal(reads, 0, "A clipped projection does not eagerly read the original");
    assert.equal(tooltip(), null);
    assert.equal(document.querySelector<HTMLButtonElement>('button[aria-label="发送此项"]')?.disabled, true);
    assert.equal(document.querySelectorAll(".interactive-queue__actions svg").length, 5);

    await act(async () => message().dispatchEvent(new dom.window.MouseEvent("pointerover", { bubbles: true })));
    assert.equal(required(tooltip()?.querySelector(".interactive-queue__original")).textContent, text);
    assert.match(required(tooltip()?.textContent), /默认模型 · 1 个附件/u);
    assert.equal(required(tooltip()).style.width, "180px", "the tooltip must not widen a narrow message column into the row controls");
    assert.equal(reads, 1);
    await act(async () => {
      message().dispatchEvent(new dom.window.MouseEvent("pointerout", { bubbles: true, relatedTarget: document.body }));
      await new Promise((resolve) => setTimeout(resolve, 200));
    });
    assert.equal(tooltip(), null);
    await act(async () => excerpt().focus());
    assert.equal(document.activeElement, excerpt());
    assert.equal(required(tooltip()).id, excerpt().getAttribute("aria-describedby"));
    assert.equal(required(tooltip()?.querySelector(".interactive-queue__original")).textContent, text);
    assert.equal(reads, 1, "The revision-bound queue cache covers both activators");
    await dismiss();
    assert.equal(tooltip(), null);
    await act(async () => excerpt().click());
    assert.equal(excerpt().getAttribute("aria-expanded"), "true");
    await act(async () => document.body.dispatchEvent(new dom.window.MouseEvent("pointerdown", { bubbles: true })));
    assert.equal(tooltip(), null, "an outside pointer press closes the preview without writing");
    assert.equal(excerpt().getAttribute("aria-expanded"), "false");

    readable = { ...original, revision: 5, entries: [{ ...item, text: "Newer private body" }] };
    await render({ ...projection, revision: 4 });
    await act(async () => { excerpt().blur(); excerpt().focus(); });
    assert.match(required(tooltip()?.textContent), /暂未取得队列原文/u);
    assert.doesNotMatch(required(tooltip()?.textContent), /Newer private body|Full tail/u);
    assert.equal(reads, 2);
    assert.equal(changes, 1, "A later snapshot requests a refresh instead of applying its contents to an older row");
    await render();
    assert.equal(queue(), null, "Revocation of the projection hides any cached original");
    assert.equal(tooltip(), null);
    assert.equal(state.read().queueMutation, null);
    assert.equal(state.read().queueReceiptRevision, 0);
    readable = { ...original, revision: 6, paused: true, entries: [] };
    await render(readable);
    const refresh = required([...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      (b.getAttribute("aria-label") ?? b.textContent?.trim()) === "刷新队列状态"));
    const readsBefore = reads;
    await act(async () => refresh.click());
    assert.ok(reads > readsBefore, "an empty paused queue refreshes through a read, never queue.start");
    assert.match(queue()?.textContent ?? "", /发送/u);
    assert.deepEqual(writeIds, []);
    assert.deepEqual(receiptIds, []);
    readable = { ...original, revision: 7 };
    await render(readable);
    await act(async () => required(document.querySelector<HTMLButtonElement>('button[aria-label="编辑待发送消息"]')).click());
    const editForm = required(document.querySelector("textarea")?.closest("form"));
    assert.match(editForm.textContent ?? "", /保存后将按当前模型、工具与插件设置重新准备发送。/u);
    const editor = required(editForm.querySelector("textarea"));
    const oversizedEdit = "字".repeat(8192) + " ";
    await changeDraft(editor, oversizedEdit);
    assert.equal(editor.value, oversizedEdit);
    assert.equal(editor.getAttribute("aria-invalid"), "true");
    assert.match(editForm.querySelector('[role="alert"]')?.textContent ?? "", /24,576 字节/u);
    assert.equal(editForm.querySelector<HTMLButtonElement>('button[type="submit"]')?.disabled, true);
    await act(async () => editForm.requestSubmit());
    assert.deepEqual(writeIds, [], "an oversized edit does not replace the queued original");
    await act(async () => required(editForm.querySelector<HTMLButtonElement>('button[type="button"]')).click());
    await act(async () => required(document.querySelector<HTMLButtonElement>('button[aria-label="删除待发送消息"]')).click());
    assert.equal(state.read().queueMutation?.state, "unknown");
    const control = (label: string) => required([...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      (b.getAttribute("aria-label") ?? b.textContent?.trim()) === label));
    readable = { ...original, revision: 6 };
    await act(async () => control("核对原队列操作").click());
    assert.equal(state.read().queueMutation?.state, "unknown");
    assert.doesNotMatch(queue()?.textContent ?? "", /已核对，解除等待/u);
    readable = { ...original, revision: 7 };
    await act(async () => control("核对原队列操作").click());
    assert.deepEqual(receiptIds, [writeIds[0], writeIds[0]]);
    await act(async () => control("已核对，解除等待").click());
    assert.equal(state.read().queueMutation, null);
    assert.equal(writeIds.length, 1, "release never repeats the uncertain remove");

    await act(async () => control("编辑待发送消息").click());
    const retry = required(document.querySelector<HTMLTextAreaElement>('textarea[aria-label="待发送消息正文"]'));
    await changeDraft(retry, " \n ");
    assert.equal(control("保存").disabled, true, "a whitespace-only edit with an attachment is not the empty attachment-only message");
    await act(async () => required(retry.form).requestSubmit());
    assert.equal(updates.length, 0);
    const exact = " \t" + "字".repeat(8191) + "\n";
    await changeDraft(retry, exact);
    assert.equal(control("保存").disabled, false);
    await act(async () => control("保存").click());
    const updated = required(updates[0]);
    assert.equal(updates.length, 1);
    assert.equal(updated.request.text, exact, "queued edits preserve both leading and trailing whitespace in the byte budget");
    assert.equal("attachment_ids" in updated.request, false, "the existing attachment selection is not replaced");
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});
