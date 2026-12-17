import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { InteractiveOriginalOutputs, interactiveOriginalFileRead, useInteractiveOriginalOutputs } from "../src/modules/conversation/interactive-original-outputs.js";
import { InteractiveMessages } from "../src/modules/conversation/interactive-messages.js";
import { interactiveCompletedRounds } from "../src/modules/conversation/interactive-rounds.js";
import { type InteractiveTranscriptRow } from "../src/modules/conversation/interactive-transcript.js";
import type { ConversationPreviewBytes } from "../src/platform/interactive-attachment-runtime.js";
import type { InteractiveTurn } from "../src/platform/interactive-conversation-runtime.js";
import { createInteractiveOriginalOutputRuntime, type InteractiveOriginalOutputRuntime } from "../src/platform/interactive-original-output-runtime.js";

const scope = { project_id: "a".repeat(32), conversation_id: "b".repeat(32) };
const id = "c".repeat(32);
const turn = { turn_id: "d".repeat(32), turn_epoch: "e".repeat(32) };
const key = turn.turn_id + "/" + turn.turn_epoch;
const laterTurn = { ...turn, turn_id: "f".repeat(32) };
const final = "1".repeat(32), progress = "2".repeat(32), tool = "3".repeat(32), follow = "4".repeat(32);
function message(ref: string, channel: "final_answer" | "commentary", text: string, owner = turn): InteractiveTranscriptRow {
  return { kind: "message", key: "message/" + owner.turn_id + "/" + owner.turn_epoch + "/" + ref, message: { ...owner, message_id: ref, item_id: ref,
    role: "assistant", channel, text, complete: true, nextPart: 1, attachmentIds: [] } };
}
const rows: InteractiveTranscriptRow[] = [
  { kind: "tool", key: "tool/" + key + "/" + tool, tool: { ...turn, effect_id: tool, descriptor_ref: "workbench.common.conversation-engineering.write-text.v1", state: "completed" } },
  message(progress, "commentary", "[途中](draft.txt)"), message(final, "final_answer", "[交付](result.txt)"),
  message(follow, "final_answer", "另一条消息", laterTurn),
];
const turns = new Map([[key, { ...turn, state: "completed" as const, code: null, final_item_id: final, working_ms: 2000 }]]);

function View({ runtime, visibleRows, visibleTurns = turns, read }: {
  runtime: InteractiveOriginalOutputRuntime; visibleRows: InteractiveTranscriptRow[];
  visibleTurns?: ReadonlyMap<string, InteractiveTurn>; read?: typeof interactiveOriginalFileRead;
}) {
  const originals = useInteractiveOriginalOutputs(runtime, scope, visibleRows, visibleTurns, "revision", read === undefined ? undefined : { read });
  return <InteractiveMessages rows={visibleRows} turns={visibleTurns} rounds={interactiveCompletedRounds(visibleRows, visibleTurns)} {...originals} />;
}

test("original-output transport rejects path metadata and raw reveal targets", async () => {
  const calls: unknown[] = [];
  const anchors = [{ kind: "message" as const, ...turn, item_id: final }];
  const runtime = createInteractiveOriginalOutputRuntime(async (_name, _op, request) => {
    calls.push(request);
    return { outputs: [{ anchor: 0, delivery: true, output_ref: id, display_name: "C:/outside.txt", size_bytes: 8 }] };
  });
  await assert.rejects(runtime.list(scope, anchors), /engineering_original_list_invalid/u);
  await assert.rejects(runtime.reveal(scope, "C:/outside.txt"), /engineering_original_request_invalid/u);
  assert.deepEqual(calls, [{ ...scope, anchors }]);
});

test("only the owning final message displays a card; originals stay inline on their tool or commentary even across page changes", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>');
  const globals = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    globals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const node = (dom.window.document as Document).getElementById("root")!;
  const root = createRoot(node);
  const calls: unknown[] = [];
  let reply: (value: unknown) => void = () => { assert.fail("no pending reveal"); };
  const runtime = createInteractiveOriginalOutputRuntime(async (name, _op, request) => {
    calls.push([name, request]);
    if (name === "conversation_framework_engineering_original_reveal") return new Promise((resolve) => { reply = resolve; });
    const { anchors } = request as { anchors: { item_id: string }[] };
    return { outputs: anchors.map(({ item_id }, anchor) => ({ output_ref: item_id === progress ? "5".repeat(32) : id,
      display_name: item_id === progress ? "draft.txt" : "result.txt", anchor, delivery: item_id === final, size_bytes: 8 })) };
  });
  try {
    await act(async () => root.render(<View runtime={runtime} visibleRows={rows} />));
    assert.deepEqual(calls, [["conversation_framework_engineering_originals_list", { ...scope, anchors:
      [tool, progress, final].map((item_id, index) => ({ kind: index === 0 ? "tool" : "message", ...turn, item_id })) }]]);
    const card = node.querySelector<HTMLButtonElement>("button.conversation-delivery-card");
    assert.ok(card);
    assert.equal(node.querySelectorAll(".conversation-delivery-card").length, 1);
    assert.equal(card.closest("[data-interactive-record]")?.getAttribute("data-interactive-record"), "message/" + key + "/" + final);
    assert.equal(node.querySelectorAll("details button.interactive-original-link").length, 2);
    assert.match(card.textContent ?? "", /result\.txt/u);
    assert.equal(node.querySelector("a"), null);
    await act(async () => { card.click(); card.click(); });
    assert.equal(card.disabled, true);
    assert.deepEqual(calls[1], ["conversation_framework_engineering_original_reveal", { ...scope, output_ref: id }]);
    assert.equal(calls.length, 2);
    await act(async () => reply({ status: "dispatched" }));
    assert.equal(card.disabled, false);
    assert.equal(calls.length, 2);
    await act(async () => root.render(<View runtime={runtime} visibleRows={[rows[3]!]} />));
    assert.equal(node.querySelector(".conversation-delivery-card"), null);
    await act(async () => root.render(<View runtime={runtime} visibleRows={[rows[2]!]} />));
    assert.equal(node.querySelector(".conversation-delivery-card")?.closest("[data-interactive-record]")?.getAttribute("data-interactive-record"),
      "message/" + key + "/" + final);
  } finally {
    await act(async () => root.unmount());
    for (const [key, descriptor] of globals) {
      if (descriptor !== undefined) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});

test("original cards keep bounded preview separate from viewing and saving the entire verified original", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>');
  const doc = dom.window.document as Document;
  const globals = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    globals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const excerpt = Buffer.alloc(64 * 1024, 65);
  const tail = "\nOriginal ending";
  const bytes = Buffer.concat([excerpt, Buffer.from(tail)]);
  const output = { id, name: "result.txt", size: bytes.length, delivery: true, anchor: 0 };
  const requests: unknown[] = [];
  let saved: unknown;
  let fullRead: Promise<ConversationPreviewBytes> | undefined;
  const read: typeof interactiveOriginalFileRead = {
    ...interactiveOriginalFileRead,
    previewVisual(...args) {
      return fullRead = interactiveOriginalFileRead.previewVisual!(...args);
    },
  };
  Object.defineProperty(dom.window, "__TAURI_INTERNALS__", { value: {
    async invoke(command: string, { request }: { request: { payload: unknown } }) {
      let data: unknown;
      if (command === "conversation_framework_attachment_preview") {
        requests.push(request.payload);
        data = { attachment_id: id, bytes_base64: excerpt.toString("base64"), truncated: true };
      } else if (command === "conversation_framework_attachment_visual_preview") {
        requests.push(request.payload);
        data = { attachment_id: id, offset: 0, size_bytes: output.size, bytes_base64: bytes.toString("base64"),
          sha256: createHash("sha256").update(bytes).digest("hex") };
      } else if (command === "system_file_picker_save_file") {
        saved = request.payload;
        data = { status: "saved", display_name: output.name, size_bytes: output.size };
      } else assert.fail(`Unexpected desktop call: ${command}`);
      return { ...request, outcome: { status: "succeeded", data } };
    },
  } });
  const click = (label: string) => act(async () => {
    const button = [...doc.querySelectorAll<HTMLButtonElement>("button")]
      .find((item) => (item.getAttribute("aria-label") ?? item.textContent) === label);
    assert.ok(button);
    button.click();
  });
  try {
    const runtime = { list: async () => assert.fail("No list requested"), reveal: async () => assert.fail("No reveal requested") };
    const render = (port: typeof read) => act(async () => root.render(<InteractiveOriginalOutputs runtime={runtime} scope={scope}
      outputs={[output]} allowDelivery originalAccess={{ read: port }} />));
    await render(read);
    const card = doc.querySelector<HTMLButtonElement>("button.conversation-delivery-card")!;
    assert.deepEqual([...card.closest("li")!.querySelectorAll("button")], [card]);
    await click("预览：result.txt");
    assert.equal(doc.querySelector("pre")?.textContent?.length, excerpt.length);
    assert.deepEqual(requests, [{ ...scope, attachment_id: id, max_bytes: excerpt.length, original: true }]);
    await click("查看完整原件");
    await act(async () => { await fullRead; });
    assert.ok(doc.querySelector("pre")?.textContent?.endsWith(tail));
    await click("另存为");
    await act(async () => { await fullRead; });
    const fullRequest = { ...scope, attachment_id: id, offset: 0, expected_sha256: null, original: true };
    assert.deepEqual(requests.slice(1), [fullRequest, fullRequest]);
    assert.deepEqual(saved, { component_scope: null, file: {
      suggested_name: output.name, format: "txt", mime_type: "application/octet-stream", bytes: Array.from(bytes),
    } });
    await click("关闭附件预览");
    const menuLabels = () => [...doc.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent);
    const openMenu = () => act(async () => {
      card.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true, cancelable: true }));
    });
    await openMenu();
    assert.deepEqual(menuLabels(), ["预览", "查看完整原件", "另存为", "在资源管理器中显示"]);
    await click("查看完整原件");
    await act(async () => { await fullRead; });
    assert.ok(doc.querySelector("pre")?.textContent?.endsWith(tail));
    assert.deepEqual(requests.slice(1), [fullRequest, fullRequest, fullRequest]);
    await click("关闭附件预览");
    await openMenu();
    await render({ preview: read.preview });
    assert.deepEqual(menuLabels(), [], "the open menu must not retain a revoked capability");
    await openMenu();
    assert.deepEqual(menuLabels(), ["预览", "在资源管理器中显示"]);
    await click("预览");
    assert.deepEqual([...doc.querySelectorAll<HTMLButtonElement>("dialog button:disabled")].map(item => item.textContent),
      ["查看完整原件", "另存为"]);
  } finally {
    await act(async () => root.unmount());
    for (const [key, descriptor] of globals) {
      if (descriptor !== undefined) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});

test("verified DOCX opens directly and saves its original bytes, including an already committed file on a failed round", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>', { pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    globals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const failedKey = laterTurn.turn_id + "/" + laterTurn.turn_epoch;
  const failedTool = "a".repeat(32), failedProgress = "6".repeat(32), failedFile = "7".repeat(32);
  const successfulDoc = { output_ref: id, display_name: "清稿.docx", bytes: Uint8Array.of(80, 75, 3, 4, 120) };
  const committedDoc = { output_ref: failedFile, display_name: "审阅单.docx", bytes: Uint8Array.of(80, 75, 3, 4, 88, 89) };
  const noteReceipt = (owner: typeof turn, ownerKey: string, effect_id: string): InteractiveTranscriptRow => ({
    kind: "tool", key: `tool/${ownerKey}/${effect_id}`, tool: { ...owner, effect_id,
      descriptor_ref: "workbench.common.conversation-engineering.notes-export.v1", state: "completed" },
  });
  const visibleRows: InteractiveTranscriptRow[] = [noteReceipt(turn, key, tool), message(final, "final_answer", "已整理。"),
    message(failedProgress, "commentary", "过程说明", laterTurn), noteReceipt(laterTurn, failedKey, failedTool)];
  const visibleTurns = new Map<string, InteractiveTurn>(turns);
  visibleTurns.set(failedKey, { ...laterTurn, state: "failed", code: "fixture.failed", working_ms: 1700 });
  const requests: unknown[] = [];
  const fullReads: unknown[] = [];
  const saves: unknown[] = [];
  let fullRead: Promise<ConversationPreviewBytes> | undefined;
  const read: typeof interactiveOriginalFileRead = {
    ...interactiveOriginalFileRead,
    previewVisual(...args) { return fullRead = interactiveOriginalFileRead.previewVisual!(...args); },
  };
  const runtime = createInteractiveOriginalOutputRuntime(async (command, operation, request) => {
    requests.push([command, operation, request]);
    if (command === "conversation_framework_engineering_original_open") return { status: "dispatched" };
    assert.equal(command, "conversation_framework_engineering_originals_list");
    const { anchors } = request as { anchors: { item_id: string }[] };
    return { outputs: anchors.map(({ item_id }, anchor) => {
      const { bytes, ...metadata } = item_id === failedTool ? committedDoc : successfulDoc;
      return { ...metadata, anchor, delivery: item_id === final, size_bytes: bytes.length };
    }) };
  });
  Object.defineProperty(dom.window, "__TAURI_INTERNALS__", { value: {
    async invoke(command: string, { request }: { request: { payload: { attachment_id?: string } } }) {
      let data: unknown;
      if (command === "conversation_framework_attachment_visual_preview") {
        const file = request.payload.attachment_id === id ? successfulDoc : committedDoc;
        assert.equal(request.payload.attachment_id, file.output_ref);
        fullReads.push(request.payload);
        data = { attachment_id: file.output_ref, offset: 0, size_bytes: file.bytes.length,
          bytes_base64: Buffer.from(file.bytes).toString("base64"), sha256: createHash("sha256").update(file.bytes).digest("hex") };
      } else if (command === "system_file_picker_save_file") {
        const file = saves.length === 0 ? successfulDoc : committedDoc;
        saves.push(request.payload);
        data = { status: "saved", display_name: file.display_name, size_bytes: file.bytes.length };
      } else assert.fail(`Unexpected desktop call: ${command}`);
      return { ...request, outcome: { status: "succeeded", data } };
    },
  } });
  try {
    await act(async () => root.render(<View runtime={runtime} visibleRows={visibleRows} visibleTurns={visibleTurns} read={read} />));
    const cards = [...doc.querySelectorAll<HTMLButtonElement>("button.conversation-delivery-card")];
    assert.equal(cards.length, 2); // The successful receipt and final delivery name the same file.
    assert.equal(cards[0]?.closest("[data-interactive-record]")?.getAttribute("data-interactive-record"), visibleRows[1]?.key);
    assert.equal(cards[1]?.closest("[data-interactive-record]")?.getAttribute("data-interactive-record"), visibleRows[3]?.key);
    assert.equal(cards[1]?.closest("details"), null);
    assert.ok([...doc.querySelectorAll("details:not([open])")].some(details => details.textContent?.includes("过程说明")));
    assert.deepEqual(fullReads, []);
    for (const [index, file] of [successfulDoc, committedDoc].entries()) {
      const card = cards[index]!;
      assert.deepEqual([...card.closest("li")!.querySelectorAll("button")], [card]);
      assert.equal(card.getAttribute("aria-label"), `打开原件：${file.display_name}`);
      await act(async () => card.click());
      assert.deepEqual(requests[index + 1], ["conversation_framework_engineering_original_open",
        "conversation.framework.engineering.original.open", { ...scope, output_ref: file.output_ref }]);
      assert.equal(doc.querySelector("dialog"), null);
      assert.equal(fullReads.length, index);
      await act(async () => { card.dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true })); });
      const menu = doc.querySelector('[role="menu"]');
      assert.equal(menu?.getAttribute("aria-label"), file.display_name);
      assert.deepEqual([...menu!.querySelectorAll('[role="menuitem"]')].map(item => item.textContent),
        ["用系统默认应用打开", "预览", "另存为", "在资源管理器中显示"]);
      const save = [...menu!.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(button => button.textContent === "另存为");
      assert.ok(save);
      fullRead = undefined;
      await act(async () => {
        save.click();
        assert.ok(fullRead);
        await fullRead;
      });
      assert.deepEqual(fullReads[index], { ...scope, attachment_id: file.output_ref, offset: 0, expected_sha256: null, original: true });
      assert.deepEqual(saves[index], { component_scope: null, file: {
        suggested_name: file.display_name, format: "docx", mime_type: "application/octet-stream", bytes: Array.from(file.bytes),
      } });
    }
    assert.equal(requests.length, 3);
  } finally {
    await act(async () => root.unmount());
    for (const [key, descriptor] of globals) {
      if (descriptor !== undefined) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});
