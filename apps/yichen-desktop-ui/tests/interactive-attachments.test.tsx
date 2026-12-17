import assert from "node:assert/strict";
import { test } from "node:test";
import { createRequire } from "node:module";
import { createHash } from "node:crypto";
import { act } from "react";
import { classifyConversationPreview } from "../src/modules/conversation/conversation-bounded-preview.js";
import { interactiveAttachmentActions } from "../src/modules/conversation/interactive-attachment-actions.js";
import { InteractiveDeliveredAttachments, useInteractiveDeliveredAttachments, type readInteractiveDeliveries } from "../src/modules/conversation/interactive-original-outputs.js";
import { InteractiveSession as SessionView } from "../src/modules/conversation/interactive-session.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { interactiveTurnKey, type InteractiveTranscriptRow } from "../src/modules/conversation/interactive-transcript.js";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import {
  checkedConversationPreview, CONVERSATION_PREVIEW_BYTE_LIMIT, createInteractiveAttachmentRuntime, type InteractiveAttachment, type InteractiveAttachmentRuntime,
} from "../src/platform/interactive-attachment-runtime.js";
import {
  checkedInteractiveEventPage, checkedInteractiveReceipt, interactiveConversationRuntime, type InteractiveSession, type InteractiveTurnCommand,
} from "../src/platform/interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { conversationSessionKey } from "../src/platform/conversation-session-runtime.js";
import { checkedSidebarIntent, type SidebarDisposition, type SidebarIntent, type SidebarProjection } from "../src/platform/interactive-presentation-runtime.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const scope = { project_id: id(1), conversation_id: id(2) };
const item = (attachmentId: string): InteractiveAttachment => ({ id: attachmentId, name: "report.txt", size: 6, kind: "copy" });
const attach = (request_id: string) => ({ ...scope, request_id });
const selection = [{ selection_ref: id(8), name: "report.txt", size: 6 }];
const utf8 = (text: string) => new TextEncoder().encode(text);
const turnRef = { turn_id: id(17), turn_epoch: id(18) };
const receiptBase = { ...turnRef, request_sha256: "f".repeat(64), action: "start" as const, disposition: "accepted" as const, model_option_ref: "main" };
const { readHistory: _nativeHistory, ...eventFixtureRuntime } = interactiveConversationRuntime;

function required<T>(value: T | null | undefined): T { assert.ok(value !== null && value !== undefined); return value; }

test("attachment commands use exact scoped selectors, bounded content, and correlated receipts", async () => {
  const calls: unknown[] = [];
  let responses: unknown[] = [
    { request_id: id(3), status: "selected", items: selection },
    { request_id: id(4), attachment: { ...item(id(4)), path: "I:/private.txt" } },
    { attachments: [item(id(4))], next_cursor: null },
    { attachment_id: id(4), bytes_base64: "cmVwb3J0", truncated: false },
    { request_id: id(5), attachment_id: id(4), removed: true },
    { request_id: id(7), attachment: item(id(7)) },
  ];
  const port = createInteractiveAttachmentRuntime(async (native, operation, request) => {
    calls.push([native, operation, request]); return responses.shift();
  });
  const selected = await port.select({ ...attach(id(3)), limit: 1 });
  assert.deepEqual(selected.items, selection);
  const registered = await port.add({ ...attach(id(4)), selection_ref: id(8) });
  assert.deepEqual(registered, item(id(4)));
  assert.deepEqual((await port.list(scope)).attachments, [registered]);
  assert.equal(new TextDecoder().decode((await port.preview(scope, registered.id)).bytes), "report");
  assert.equal((await port.remove({ ...attach(id(5)), attachment_id: id(4) })).removed, true);
  await assert.rejects(port.add({ ...attach(id(6)), selection_ref: id(8) }), { code: "conversation.attachment_response_unconfirmed" });
  assert.deepEqual(calls.slice(0, 5), [
    ["conversation_framework_attachment_select", "conversation.framework.attachment.select", { ...attach(id(3)), limit: 1 }],
    ["conversation_framework_attachment_add", "conversation.framework.attachment.add", { ...attach(id(4)), selection_ref: id(8) }],
    ["conversation_framework_attachment_list", "conversation.framework.attachment.list", { ...scope, cursor: null, limit: 50 }],
    ["conversation_framework_attachment_preview", "conversation.framework.attachment.preview",
      { ...scope, attachment_id: id(4), max_bytes: CONVERSATION_PREVIEW_BYTE_LIMIT }],
    ["conversation_framework_attachment_remove", "conversation.framework.attachment.remove", { ...attach(id(5)), attachment_id: id(4) }],
  ]);
  assert.equal(JSON.stringify(calls).includes("I:/"), false);
  responses = [{ attachments: [item(id(4))], next_cursor: id(7) }];
  await assert.rejects(port.list(scope, null, 1));
  assert.throws(() => checkedConversationPreview("YQ==", true));
});

test("an uncertain durable attachment is retained and reconciled only with the original command", async () => {
  const state = createInteractiveSessionState();
  const requests: Array<Parameters<InteractiveAttachmentRuntime["add"]>[0]> = [];
  let pickerReads = 0;
  const base = createInteractiveAttachmentRuntime(async () => assert.fail("no native fallback"));
  const runtime: InteractiveAttachmentRuntime = { ...base,
    select: async (request) => { pickerReads += 1; return { request_id: request.request_id, status: "selected", items: selection }; },
    add: async (request) => {
      requests.push(request);
      if (requests.length === 1) throw new DesktopRuntimeError("validation.result_unknown", "");
      return item(request.request_id);
    },
    remove: async (request) => ({ request_id: request.request_id, attachment_id: request.attachment_id, removed: true }),
  };
  const actions = interactiveAttachmentActions(runtime, scope, state, true);
  await actions.choose();
  assert.equal(state.read().attachments.pending?.action, "add");
  assert.equal(state.read().attachments.items.length, 0);
  await actions.choose();
  assert.equal(pickerReads, 1);
  await actions.reconcile();
  assert.deepEqual(requests[0], requests[1]);
  const row = required(state.read().attachments.items[0]);
  await actions.remove(row.id);
  assert.deepEqual(state.read().attachments.items, []);
  assert.equal(state.read().attachments.known.has(row.id), false);
});

test("a busy or expired native picker never adds an attachment and can be retried", async () => {
  const state = createInteractiveSessionState();
  const pickerRequests: string[] = [];
  const recovery = [
    ["conversation.framework.attachment_selection_timed_out", "选择附件超时，本次未添加。请关闭选择窗口后重试。"],
    ["conversation.framework.attachment_selection_busy", "附件选择窗口仍打开，请关闭后重试。"],
  ] as const;
  const port = createInteractiveAttachmentRuntime(async (_native, operation, request) => {
    const command = request as { request_id: string; selection_ref?: string };
    if (operation === "conversation.framework.attachment.add") {
      assert.equal(command.selection_ref, selection[0]?.selection_ref);
      assert.equal(pickerRequests.length, 3);
      return { request_id: command.request_id, attachment: item(command.request_id) };
    }
    assert.equal(operation, "conversation.framework.attachment.select");
    pickerRequests.push(command.request_id);
    const error = recovery[pickerRequests.length - 1];
    if (error !== undefined) throw new DesktopRuntimeError(error[0], "");
    return { request_id: command.request_id, status: "selected", items: selection };
  });
  const actions = interactiveAttachmentActions(port, scope, state, true);
  for (const [, message] of recovery) {
    await actions.choose();
    const { phase, pending, items, error } = state.read().attachments;
    assert.deepEqual({ phase, pending, items, error }, { phase: "idle", pending: null, items: [], error: message });
  }
  await actions.choose();
  assert.equal(new Set(pickerRequests).size, 3);
  assert.equal(state.read().attachments.items.length, 1);
  assert.equal(state.read().attachments.error, null);
});

test("attachment receipt ordering and UTF-8/finite raster previews are fail-closed", () => {
  const command = { action: "start" as const, request: { ...attach(id(11)), text: "", model_option_ref: null, attachment_ids: [id(4), id(5)] } };
  const good = { ...receiptBase, request_id: id(11), text: "", attachment_ids: [id(4), id(5)] };
  assert.equal(checkedInteractiveReceipt(command, good).action, "start");
  assert.throws(() => checkedInteractiveReceipt(command, { ...good, attachment_ids: [id(5), id(4)] }));
  assert.throws(() => checkedInteractiveReceipt(command, { ...good, attachment_ids: undefined }));
  assert.deepEqual(classifyConversationPreview({ bytes: utf8("<script>plain text</script>"), truncated: false }),
    { kind: "text", text: "<script>plain text</script>", truncated: false });
  assert.equal(classifyConversationPreview({ bytes: Uint8Array.of(0, 42), truncated: false }).kind, "unsupported");
  const png = Uint8Array.from(Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aUTcAAAAASUVORK5CYII=", "base64"));
  assert.deepEqual(classifyConversationPreview({ bytes: png, truncated: false }), { kind: "image", mime: "image/png" });
  new DataView(png.buffer).setUint32(16, 10_000);
  assert.equal(classifyConversationPreview({ bytes: png, truncated: false }).kind, "unsupported");
  const dimensions = new DataView(png.buffer);
  dimensions.setUint32(16, 1000);
  dimensions.setUint32(20, 6000);
  assert.deepEqual(classifyConversationPreview({ bytes: png, truncated: false }),
    { kind: "long-image", width: 1000, height: 6000, mime: "image/png" });
  dimensions.setUint32(20, 9000);
  assert.deepEqual(classifyConversationPreview({ bytes: png, truncated: false }),
    { kind: "long-image", width: 1000, height: 9000 });
  dimensions.setUint32(16, 1);
  dimensions.setUint32(20, 17_000);
  assert.deepEqual(classifyConversationPreview({ bytes: png, truncated: false }),
    { kind: "long-image", width: 1, height: 17_000 });
});

test("a plain final reply gets its owning long image, and opens or saves the original after preview rejects decoding", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(required(doc.getElementById("root")));
  const attachment = { id: id(121), name: "chart.png", size: 80_000, kind: "copy", width: 2000, height: 7000 };
  const bytes = new Uint8Array(attachment.size);
  bytes.set([137, 80, 78, 71, 13, 10, 26, 10], 0);
  bytes.set(utf8("IHDR"), 12);
  new DataView(bytes.buffer).setUint32(16, attachment.width);
  new DataView(bytes.buffer).setUint32(20, attachment.height);
  bytes[attachment.size - 1] = 42;
  const terminalId = id(124);
  const earlier = id(122);
  const final = id(123);
  const listCalls: unknown[] = [];
  const openCalls: unknown[] = [];
  const saveCalls: unknown[] = [];
  let fullReads = 0;
  let previewReads = 0;
  Object.defineProperty(dom.window, "__TAURI_INTERNALS__", { value: {
    async invoke(command: string, { request }: { request: { payload: unknown } }) {
      let data: unknown;
      if (command === "conversation_framework_attachment_list") {
        listCalls.push(request.payload);
        data = { deliveries: [{ anchor: 0, attachments: [attachment] }] };
      } else if (command === "conversation_framework_attachment_desktop") {
        openCalls.push(request.payload);
        data = { performed: true };
      } else if (command === "system_file_picker_save_file") {
        saveCalls.push(request.payload);
        data = { status: "saved", display_name: attachment.name, size_bytes: attachment.size, failure: null, message_key: "saved" };
      } else assert.fail(`Unexpected desktop call: ${command}`);
      return { ...request, outcome: { status: "succeeded", data } };
    },
  } });
  const entry: InteractiveSession = {
    project_id: scope.project_id, logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: scope.conversation_id },
    target: { kind: "workbench" }, title: "Delivery fixture", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true },
  };
  const terminal = { ...turnRef, state: "completed" as const, final_item_id: final, code: null };
  const runtime: typeof interactiveConversationRuntime = {
    ...interactiveConversationRuntime,
    modelOptions: async () => ({ default_model_option_ref: null, settings_revision: 1, catalog_revision: 1, options: [] }),
    readEvents: async () => assert.fail("native history must read the verified tail"),
    readHistory: async (target, ownerEpoch, request) => {
      assert.deepEqual(target, scope);
      assert.equal(ownerEpoch, entry.owner_epoch);
      const startSequence = request.mode === "follow" ? request.sequence : 0;
      const page = checkedInteractiveEventPage({ events: startSequence !== 0 ? [] : [
        { version: 1, sequence: 1, event_id: earlier, kind: "message",
          payload: { ...turnRef, message_id: earlier, role: "assistant", channel: "commentary", text: "阶段消息", part_index: 0, complete: true } },
        { version: 1, sequence: 2, event_id: final, kind: "message",
          payload: { ...turnRef, message_id: final, item_id: final, role: "assistant", channel: "final_answer",
            text: "报告已完成。", part_index: 0, complete: true } },
        { version: 1, sequence: 3, event_id: terminalId, kind: "turn.state", payload: terminal },
      ], next_sequence: 3, has_more: false, tail_incomplete: false }, startSequence, 50);
      return { startSequence, page, ...(request.mode === "current" || request.mode === "follow" ? {
        state: { activeTurns: [], approvals: [], terminal, compacting: false, receipts: new Map() },
      } : {}) };
    },
  };
  const files: InteractiveAttachmentRuntime = {
    ...createInteractiveAttachmentRuntime(async () => assert.fail("Unexpected attachment read")),
    preview: async (target, id) => {
      assert.deepEqual([target, id], [scope, attachment.id]);
      previewReads += 1;
      return { bytes: bytes.slice(0, CONVERSATION_PREVIEW_BYTE_LIMIT), truncated: true };
    },
    previewVisual: async (target, id) => {
      assert.deepEqual([target, id], [scope, attachment.id]);
      fullReads += 1;
      return { bytes, truncated: false };
    },
  };
  const button = (label: string) => required([...doc.querySelectorAll<HTMLButtonElement>("button")]
    .find((node) => (node.getAttribute("aria-label") ?? node.textContent) === label));
  try {
    await act(async () => react.render(<SessionView active session={entry} state={createInteractiveSessionState()}
      runtime={runtime} attachmentRuntime={files} />));
    await act(async () => context.mock.timers.tick(100));
    assert.deepEqual(listCalls, [{ ...scope, delivery_anchors: [{ ...turnRef, item_id: final, terminal_event_id: terminalId }] }]);
    const card = required(doc.querySelector('[aria-label="交付附件"]'));
    assert.match(card.textContent ?? "", /长图 · 2000 × 7000/u);
    assert.ok(card.closest("article")?.textContent?.includes("报告已完成。"));
    assert.equal(doc.querySelector(".interactive-attachment-files"), null);
    assert.equal(doc.querySelector("dialog"), null);
    assert.equal(previewReads, 0);
    await act(async () => button("预览：chart.png").click());
    assert.match(doc.querySelector("dialog")?.textContent ?? "", /无法内嵌预览这张长图/u);
    assert.equal(doc.querySelector("dialog img"), null);
    assert.equal(previewReads, 1);
    assert.equal(fullReads, 0);
    await act(async () => button("打开原图").click());
    assert.deepEqual(openCalls, [{ ...scope, attachment_id: attachment.id, action: "open" }]);
    await act(async () => button("另存原图").click());
    assert.equal(fullReads, 1);
    assert.deepEqual(saveCalls, [{ component_scope: null, file: {
      suggested_name: attachment.name, format: "png", mime_type: "image/png", bytes: Array.from(bytes),
    } }]);
    await act(async () => button("关闭附件预览").click());
    assert.equal(doc.querySelector("dialog"), null);
    assert.equal(doc.querySelector('[aria-label="交付附件"]'), card);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [key, value] of previous) {
      if (value === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, value);
    }
  }
});

test("independent delivered media appears in place, only enlarges on request, and falls back to the original file", async (context) => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const node = required(doc.getElementById("root"));
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const waiting = new Set<(entries: readonly { isIntersecting: boolean }[]) => void>();
  Object.defineProperty(dom.window, "IntersectionObserver", { value: class {
    constructor(private readonly callback: (entries: readonly { isIntersecting: boolean }[]) => void) {}
    observe() { waiting.add(this.callback); }
    disconnect() { waiting.delete(this.callback); }
  } });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(node);
  const png = Uint8Array.from(Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aUTcAAAAASUVORK5CYII=", "base64"));
  const long = Uint8Array.from(png);
  new DataView(long.buffer).setUint32(16, 1000);
  new DataView(long.buffer).setUint32(20, 6000);
  const wave = utf8("RIFF1234WAVE");
  const movie = Uint8Array.of(0, 0, 0, 20, ...utf8("ftypisom"), 0, 0, 0, 1);
  const largeMovie = new Uint8Array(CONVERSATION_PREVIEW_BYTE_LIMIT + 257);
  largeMovie.set(movie);
  const assets = [
    ["photo.png", png], ["sound.wav", wave], ["clip.mp4", largeMovie], ["wrong.jpg", png],
    ["unsupported.webp", png], ["tall.png", long], ["bad-media.mp4", movie], ["wrong.m4a", movie],
  ] as const;
  const files = assets.map(([name, bytes], index) => ({ id: id(140 + index), name, size: bytes.length }));
  const bytesById = new Map(files.map((file, index) => [file.id, assets[index]![1]]));
  const reads: string[] = [];
  const fullReads: string[] = [];
  const saves: unknown[] = [];
  const mimeByUrl = new Map<string, string>();
  context.mock.method(URL, "createObjectURL", (blob: Blob) => {
    const url = `blob:https://validation.invalid/${mimeByUrl.size + 1}`;
    mimeByUrl.set(url, blob.type);
    return url;
  });
  const revoke = context.mock.method(URL, "revokeObjectURL", (_url: string) => {});
  Object.defineProperty(dom.window, "__TAURI_INTERNALS__", { value: {
    async invoke(command: string, { request }: { request: { payload: unknown } }) {
      assert.equal(command, "system_file_picker_save_file");
      saves.push(request.payload);
      return { ...request, outcome: { status: "succeeded", data: {
        status: "saved", display_name: assets[0][0], size_bytes: png.length,
      } } };
    },
  } });
  const runtime = {
    async preview(target: typeof scope, ref: string) {
      assert.deepEqual(target, scope);
      reads.push(ref);
      const bytes = required(bytesById.get(ref));
      return { bytes: bytes.slice(0, CONVERSATION_PREVIEW_BYTE_LIMIT), truncated: bytes.length > CONVERSATION_PREVIEW_BYTE_LIMIT };
    },
    async previewVisual(target: typeof scope, ref: string) {
      assert.deepEqual(target, scope);
      fullReads.push(ref);
      return { bytes: required(bytesById.get(ref)), truncated: false };
    },
  };
  const button = (label: string) => required([...doc.querySelectorAll<HTMLButtonElement>("button")]
    .find((element) => (element.getAttribute("aria-label") ?? element.textContent) === label));
  try {
    await act(async () => react.render(<InteractiveDeliveredAttachments files={files} scope={scope} runtime={runtime} />));
    assert.deepEqual(reads, []);
    assert.equal(waiting.size, files.length - 1); // WebP is not part of the bounded inline formats.
    await act(async () => { for (const callback of [...waiting]) callback([{ isIntersecting: false }]); });
    assert.deepEqual(reads, []);
    await act(async () => { for (const callback of [...waiting]) callback([{ isIntersecting: true }]); });
    assert.deepEqual(reads, files.filter(file => file.name !== "unsupported.webp").map(file => file.id));
    assert.deepEqual(fullReads, [files[2]?.id]);
    assert.equal(node.querySelector("dialog"), null);
    const image = required(node.querySelector<HTMLImageElement>('img[alt="photo.png"]'));
    const audio = required(node.querySelector<HTMLAudioElement>('audio[aria-label="sound.wav"]'));
    const video = required(node.querySelector<HTMLVideoElement>('video[aria-label="clip.mp4"]'));
    const bad = required(node.querySelector<HTMLVideoElement>('video[aria-label="bad-media.mp4"]'));
    assert.ok(image.closest("figure")?.hidden);
    assert.equal(node.querySelectorAll("figure").length, 4); // No guessed, unsupported, or long image becomes a media node.
    assert.deepEqual([image, audio, video].map(element => mimeByUrl.get(element.getAttribute("src") ?? "")),
      ["image/png", "audio/wav", "video/mp4"]);
    assert.ok(audio.controls && video.controls && video.playsInline && !audio.autoplay && !video.autoplay);
    Object.defineProperties(video, { videoWidth: { value: 640 }, videoHeight: { value: 360 } });
    const badUrl = required(bad.getAttribute("src"));
    await act(async () => {
      image.dispatchEvent(new dom.window.Event("load"));
      audio.dispatchEvent(new dom.window.Event("loadedmetadata"));
      video.dispatchEvent(new dom.window.Event("loadedmetadata"));
      bad.dispatchEvent(new dom.window.Event("loadedmetadata")); // Container has no video track.
    });
    assert.ok([image, audio, video].every(element => element.closest("figure")?.hidden === false));
    assert.equal(node.querySelector('[aria-label="交付附件"]')?.querySelectorAll(":scope > li").length, files.length);
    assert.deepEqual([...node.querySelectorAll(".conversation-delivery-card")].map(card => card.getAttribute("aria-label")),
      ["预览：wrong.jpg", "预览：unsupported.webp", "预览：tall.png", "预览：bad-media.mp4", "预览：wrong.m4a"]);
    assert.ok(revoke.mock.calls.some(call => call.arguments[0] === badUrl));

    for (const [name, element] of [["photo.png", image], ["sound.wav", audio], ["clip.mp4", video]] as const) {
      assert.equal(node.querySelector("dialog"), null);
      await act(async () => button(`放大：${name}`).click());
      assert.equal(node.querySelector("dialog")?.getAttribute("aria-label"), `放大：${name}`);
      assert.equal(node.querySelector(`dialog ${element.localName}`)?.getAttribute("src"), element.getAttribute("src"));
      await act(async () => button("关闭附件预览").click());
    }
    assert.equal(mimeByUrl.size, 4);
    assert.deepEqual(fullReads, [files[2]?.id]);
    await act(async () => { image.dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true })); });
    assert.equal(doc.querySelector('[role="menu"]')?.getAttribute("aria-label"), "photo.png");
    const save = required([...doc.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(item => item.textContent === "另存为"));
    await act(async () => save.click());
    assert.deepEqual(fullReads, [files[2]?.id, files[0]?.id]);
    assert.deepEqual(saves, [{ component_scope: null, file: {
      suggested_name: "photo.png", format: "png", mime_type: "image/png", bytes: Array.from(png),
    } }]);
    const audioUrl = required(audio.getAttribute("src"));
    await act(async () => { audio.dispatchEvent(new dom.window.Event("error")); });
    assert.equal(node.querySelector("audio"), null);
    assert.ok(button("预览：sound.wav"));
    assert.ok(revoke.mock.calls.some(call => call.arguments[0] === audioUrl));
    assert.equal(node.querySelector("dialog"), null);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [key, value] of previous) {
      if (value === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, value);
    }
  }
  assert.deepEqual(new Set(revoke.mock.calls.map(call => call.arguments[0])), new Set(mimeByUrl.keys()));
});

test("delivery projection drops old readers and lists before confirming new attachments, and skips incomplete messages", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const doc = dom.window.document as Document;
  const node = required(doc.getElementById("root"));
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(node);
  const terminal = { ...turnRef, state: "completed" as const, code: null, final_item_id: id(188) };
  const turns = new Map([[interactiveTurnKey(terminal), terminal]]);
  const eventIds = new WeakMap([[terminal, id(189)]]);
  const runtime = createInteractiveAttachmentRuntime(async () => assert.fail("No file read requested"));
  const nextRuntime = { ...runtime };
  const project = (name: string) => [{ anchor: 0, attachments: [{ id: id(190), name, size: 3 }] }];
  const list: typeof readInteractiveDeliveries = async (owner, anchors) => {
    assert.deepEqual(owner, scope);
    assert.deepEqual(anchors, [{ ...turnRef, item_id: terminal.final_item_id, terminal_event_id: id(189) }]);
    return project("first.txt");
  };
  const pending: ((value: ReturnType<typeof project>) => void)[] = [];
  const nextList: typeof readInteractiveDeliveries = () => new Promise(resolve => { pending.push(resolve); });
  function View({ read, listDeliveries, missingStart = false }: { read: InteractiveAttachmentRuntime;
    listDeliveries: typeof readInteractiveDeliveries; missingStart?: boolean }) {
    const row: InteractiveTranscriptRow = { kind: "message", key: "final", message: { ...turnRef,
      role: "assistant", text: "Final", complete: true, nextPart: 2, attachmentIds: [], ...(missingStart ? { missingStart: true as const } : {}),
      message_id: terminal.final_item_id, item_id: terminal.final_item_id,
    } };
    return useInteractiveDeliveredAttachments(read, scope, [row], turns, eventIds, "revision", listDeliveries)(row.key);
  }
  try {
    await act(async () => react.render(<View listDeliveries={list} read={runtime} />));
    assert.match(node.textContent ?? "", /first\.txt/u);
    await act(async () => react.render(<View listDeliveries={nextList} read={runtime} />));
    assert.equal(node.textContent, "");
    await act(async () => react.render(<View listDeliveries={nextList} read={nextRuntime} />));
    assert.equal(pending.length, 2);
    await act(async () => { pending[0]!(project("stale.txt")); });
    assert.equal(node.textContent, "");
    await act(async () => { pending[1]!(project("current.txt")); });
    assert.match(node.textContent ?? "", /current\.txt/u);
    await act(async () => react.render(<View listDeliveries={nextList} read={nextRuntime} missingStart />));
    assert.equal(node.textContent, "");
    assert.equal(pending.length, 2);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [key, value] of previous) {
      if (value === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, value);
    }
  }
});

test("an open conversation unlocks its attachment picker after an unchanged readiness recovery read", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(required(doc.getElementById("root")));
  const entry: InteractiveSession = { project_id: scope.project_id, logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: scope.conversation_id },
    target: { kind: "workbench" }, title: "Readiness fixture", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true } };
  const state = createInteractiveSessionState();
  const existing = { version: 1, sequence: 1, event_id: id(43), kind: "item.completed",
    payload: { ...turnRef, item_id: id(44), item_type: "assistant_message", text: "original reply", part_index: 0, complete: true } };
  const readCursors: number[] = [];
  const effects: string[] = [];
  const runtime: typeof interactiveConversationRuntime = { ...eventFixtureRuntime,
    modelOptions: async () => ({ default_model_option_ref: null, settings_revision: 1, catalog_revision: 1, options: [] }),
    turn: async () => assert.fail("a recovery read must not replay work"),
    readEvents: async (target, cursor) => {
      assert.deepEqual(target, scope);
      readCursors.push(cursor);
      if (readCursors.length === 2) throw new DesktopRuntimeError("llm.workbench.not_ready", "");
      return checkedInteractiveEventPage({ events: cursor === 0 ? [existing] : [], next_sequence: 1,
        has_more: false, tail_incomplete: false }, cursor, 50);
    },
  };
  const files = { ...createInteractiveAttachmentRuntime(async () => assert.fail("unexpected attachment effect")),
    select: async (request: Parameters<InteractiveAttachmentRuntime["select"]>[0]) => {
      effects.push("select");
      return { request_id: request.request_id, status: "cancelled" as const, items: [] };
    },
  };
  const picker = () => required(doc.querySelector<HTMLButtonElement>('button[aria-label="添加附件"]'));
  try {
    await act(async () => react.render(<SessionView active session={entry} state={state} runtime={runtime} attachmentRuntime={files} />));
    assert.equal(picker().disabled, false);
    await act(async () => context.mock.timers.tick(2_000));
    assert.equal(picker().disabled, true);
    assert.match(doc.body.textContent ?? "", /记录暂时无法读取/u);
    await act(async () => context.mock.timers.tick(500));
    assert.equal(picker().disabled, false);
    assert.doesNotMatch(doc.body.textContent ?? "", /记录暂时无法读取/u);
    assert.deepEqual(readCursors, [0, 1, 1]);
    assert.equal((doc.body.textContent ?? "").match(/original reply/gu)?.length, 1);
    assert.deepEqual(effects, []);
    await act(async () => picker().click());
    assert.deepEqual(effects, ["select"]);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
});

test("draft capacity, known attachment rejection, and lost replies preserve admission and receipt boundaries", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(required(doc.getElementById("root")));
  const entry: InteractiveSession = { project_id: scope.project_id, logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: scope.conversation_id },
    target: { kind: "workbench" }, title: "Attachment fixture", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true } };
  const staged = { ...item(id(63)), name: "selected.png" };
  const commands: InteractiveTurnCommand[] = [];
  const files = { ...createInteractiveAttachmentRuntime(async () => assert.fail("unexpected file operation")),
    remove: async (request: Parameters<InteractiveAttachmentRuntime["remove"]>[0]) =>
      ({ request_id: request.request_id, attachment_id: request.attachment_id, removed: true as const }) };
  let failure: string | null = null;
  let holdReply = false;
  let rejectReply: () => void = () => assert.fail("turn reply was not held");
  const events: object[] = [];
  const runtime: typeof interactiveConversationRuntime = { ...eventFixtureRuntime,
    modelOptions: async () => ({ default_model_option_ref: "main", settings_revision: 1, catalog_revision: 1, options: [
      { model_option_ref: "main", display_name: "Model", operations: ["chat"], capabilities: [], health: "healthy", selectable: true, enabled: true }] }),
    turn: async (command: InteractiveTurnCommand) => {
      commands.push(command);
      assert.equal(command.action, "start");
      if (holdReply) await new Promise<never>((_resolve, reject) => {
        rejectReply = () => reject(new DesktopRuntimeError("llm.workbench.protocol_timed_out", ""));
      });
      if (failure !== null) throw new DesktopRuntimeError(failure, "");
      return { ...receiptBase, request_id: command.request.request_id, text: command.request.text, attachment_ids: command.request.attachment_ids ?? [] };
    },
    readEvents: async (target: typeof scope, after: number) => {
      assert.deepEqual(target, scope);
      return checkedInteractiveEventPage({ events: events.slice(after), next_sequence: events.length, has_more: false, tail_incomplete: false }, after, 50);
    },
  };
  const button = (label: string) => required(doc.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`));
  const click = (label: string) => act(async () => button(label).click());
  const render = (state: ReturnType<typeof createInteractiveSessionState>, key: string, active = true) => act(async () =>
    react.render(<SessionView key={key} active={active} session={entry} state={state} runtime={runtime} attachmentRuntime={files} />));
  const draft = () => {
    const state = createInteractiveSessionState();
    state.update((current) => ({ ...current, text: "original draft", revision: 1,
      attachments: { ...current.attachments, items: [staged], known: new Map([[staged.id, staged]]) } }));
    return state;
  };
  try {
    let releaseSave: () => void = () => assert.fail("save did not start");
    let releaseDraftSave: () => void = () => assert.fail("draft save did not start");
    let draftSaveStarted = false;
    const login = "a".repeat(64);
    let saveRevision = 170;
    let savedDraft: { login: string; revision: string; record: string | null } = {
      login, revision: id(saveRevision), record: JSON.stringify({ text: "draft before switching", revision: 1, pending: null }),
    };
    const leaving = createInteractiveSessionState({
      read: async () => savedDraft,
      replace: async (identity, revision, record) => {
        assert.deepEqual([identity, revision], [login, savedDraft.revision]);
        if (record && JSON.parse(record).pending) await new Promise<void>((done) => { releaseSave = done; });
        else if (!draftSaveStarted) {
          draftSaveStarted = true;
          await new Promise<void>((done) => { releaseDraftSave = done; });
        }
        savedDraft = { login, revision: id(++saveRevision), record };
        return { revision: savedDraft.revision };
      },
    });
    await render(leaving, "before-switch");
    await act(async () => leaving.update((current) => ({ ...current, attachments: { ...current.attachments, items: [staged] } })));
    const editor = required(doc.querySelector<HTMLTextAreaElement>('.conversation-interactive-compose textarea'));
    const changeDraft = (text: string) => act(async () => {
      required(Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set).call(editor, text);
      editor.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    const oversized = "a".repeat(256 * 1024 + 1);
    await changeDraft(oversized);
    assert.equal(editor.value, oversized);
    assert.match(doc.body.textContent ?? "", /当前修改尚未保存/u);
    assert.equal(button("发送消息").disabled, true);
    assert.equal(draftSaveStarted, false);
    await changeDraft("draft before");
    await changeDraft("draft before switching");
    assert.equal(draftSaveStarted, true);
    assert.doesNotMatch(doc.body.textContent ?? "", /当前修改尚未保存/u);
    assert.equal(button("发送消息").disabled, false, "the shortened draft is ready while its background save is still waiting");
    await click("发送消息");
    assert.equal(leaving.read().pending?.state, "preparing");
    assert.equal(commands.length, 0, "ready controls do not bypass the persist-before-send gate");
    await act(async () => releaseDraftSave());
    await render(draft(), "after-switch");
    await act(async () => releaseSave());
    assert.ok(commands.length === 0, "switching before admission must not dispatch");
    assert.equal(leaving.read().pending, null);
    assert.equal(leaving.read().text, "draft before switching");
    assert.deepEqual(leaving.read().attachments.items, [staged]);
    await render(leaving, "returned");
    assert.match(doc.body.textContent ?? "", /消息未发送；草稿已保留/u);
    await click("发送消息");
    assert.equal(commands.length, 0);
    await act(async () => releaseSave());
    assert.equal(commands.length, 1);
    const shortened = required(commands.at(-1));
    assert.equal(shortened.action, "start");
    assert.equal(shortened.request.text, "draft before switching");
    assert.deepEqual(shortened.request.attachment_ids, [staged.id]);

    let pendingSaves = 0;
    const unsaved = createInteractiveSessionState({
      read: async () => ({ login, revision: id(180), record: JSON.stringify({ text: "unsent draft", revision: 1, pending: null }) }),
      replace: async (identity, revision, record) => {
        assert.deepEqual([identity, revision], [login, id(180)]);
        assert.ok(record);
        assert.equal(JSON.parse(record).pending.state, "unknown");
        pendingSaves++;
        throw new Error("fixture private draft write failed");
      },
    });
    await render(unsaved, "save-rejected");
    await act(async () => unsaved.update((current) => ({ ...current, attachments: { ...current.attachments, items: [staged] } })));
    await click("发送消息");
    assert.equal(pendingSaves, 1);
    assert.equal(commands.length, 1, "a failed preparing save must not dispatch");
    assert.equal(unsaved.read().pending, null);
    assert.equal(unsaved.read().text, "unsent draft");
    assert.deepEqual(unsaved.read().attachments.items, [staged]);
    assert.match(doc.body.textContent ?? "", /无法保存本机草稿，消息未发送/u);

    for (const code of ["model_unsupported", "media_unsupported", "too_large", "unavailable"]) {
      const state = draft(), before: number = commands.length;
      failure = "llm.interactive.attachment_" + code;
      await render(state, code);
      await click("发送消息");
      assert.equal(commands.length, before + 1);
      assert.equal(state.read().pending, null);
      assert.match(state.read().error ?? "", /消息未发送/u);
      assert.deepEqual(state.read().attachments.items, [staged]);
      assert.equal(state.read().text, "original draft");
      assert.equal(button("移除selected.png").disabled, false);
      await click("移除selected.png");
      assert.equal(commands.length, before + 1);
      failure = null;
      await click("发送消息");
      const next = required(commands.at(-1));
      assert.equal(next.action, "start");
      assert.equal(next.request.attachment_ids, undefined);
      assert.notEqual(next.request.request_id, commands[before]?.request.request_id);
      assert.equal(state.read().pending?.state, "accepted");
      assert.equal(commands.length, before + 2);
    }
    for (const code of ["llm.interactive.attachment_future_unsupported", "llm.workbench.request_failed",
      "llm.workbench.protocol_timed_out", "llm.interactive.result_unknown"]) {
      const state = draft(), before: number = commands.length;
      failure = code;
      await render(state, code);
      await click("发送消息");
      assert.equal(state.read().pending?.state, "unknown");
      assert.equal(button("移除selected.png").disabled, true);
      assert.equal(button("发送消息").disabled, true);
      await render(state, code, false);
      await render(state, code);
      assert.equal(state.read().pending?.state, "unknown");
      assert.equal(commands.length, before + 1);
      if (code !== "llm.interactive.result_unknown") continue;
      const command: InteractiveTurnCommand = required(commands[before]);
      assert.equal(command.action, "start");
      const receipt = { ...receiptBase, text: command.request.text, attachment_ids: [staged.id], request_id: command.request.request_id };
      events.push({ version: 1, sequence: 1, event_id: id(65), kind: "turn.command",
        payload: { ...receipt, request_id: id(69), turn_id: id(70) } },
        { version: 1, sequence: 2, event_id: id(66), kind: "turn.state",
          payload: { ...turnRef, turn_id: id(70), state: "failed", code: "llm.interactive.attachment_media_unsupported" } });
      await render(state, code, false);
      await render(state, code);
      assert.equal(state.read().pending?.state, "unknown", "another turn's receipt or terminal error cannot settle the original");
      assert.deepEqual(state.read().attachments.items, [staged]);
      events.push({ version: 1, sequence: 3, event_id: id(67), kind: "turn.command", payload: receipt },
        { version: 1, sequence: 4, event_id: id(68), kind: "turn.state",
          payload: { ...turnRef, state: "failed", code: "llm.interactive.context_media_unverified" } });
      await render(state, code, false);
      await render(state, code);
      assert.equal(state.read().pending, null);
      assert.equal(state.read().error, null);
      assert.deepEqual(state.read().attachments.items, []);
      assert.equal(state.read().text, "");
      assert.equal(commands.length, before + 1, "recovering the original receipt never submits a second turn");
    }
    events.length = 0;
    failure = null;
    holdReply = true;
    const sending = draft(), before = commands.length;
    await render(sending, "held-reply");
    await click("发送消息");
    const submitted = required(commands[before]);
    assert.equal(submitted.action, "start");
    assert.equal(sending.read().pending?.state, "submitting");
    assert.equal(button("发送消息").disabled, true);

    const readTail = () => act(async () => {
      doc.dispatchEvent(new dom.window.Event("visibilitychange"));
      await new Promise<void>((done) => dom.window.setTimeout(done, 0));
    });
    const receipt = { ...receiptBase, request_id: submitted.request.request_id, text: submitted.request.text,
      attachment_ids: [staged.id] };
    events.push({ version: 1, sequence: 1, event_id: id(71), kind: "turn.command",
      payload: { ...receipt, request_id: id(73), turn_id: id(74) } });
    await readTail();
    assert.equal(sending.read().pending?.state, "submitting", "an unrelated receipt must not unlock the original send");
    assert.equal(sending.read().text, "original draft");
    assert.deepEqual(sending.read().attachments.items, [staged]);

    events.push({ version: 1, sequence: 2, event_id: id(72), kind: "turn.command", payload: receipt });
    await readTail();
    assert.equal(sending.read().pending, null, "the original readback confirms the send while IPC is still pending");
    assert.equal(sending.read().text, "");
    assert.deepEqual(sending.read().attachments.items, []);

    await act(async () => {
      sending.update((current) => ({ ...current, text: "next draft", revision: current.revision + 1 }));
      rejectReply();
    });
    assert.equal(sending.read().pending, null);
    assert.equal(sending.read().text, "next draft");
    assert.equal(sending.read().error, null);
    assert.equal(commands.length, before + 1);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test("attachment media decode is inert and requires a full correlated visual response", async () => {
  const audio = utf8("RIFF\0\0\0\0WAVEfmt ");
  const video = utf8("\0\0\0\x1cftypmp42\0\0\0\0");
  assert.deepEqual(classifyConversationPreview({ bytes: audio, truncated: false }), { kind: "audio", mime: "audio/wav" });
  assert.deepEqual(classifyConversationPreview({ bytes: video, truncated: false }), { kind: "video", mime: "video/mp4" });
  assert.deepEqual(classifyConversationPreview({ bytes: video, truncated: true }), { kind: "unsupported" });
  assert.equal(classifyConversationPreview({ bytes: utf8("<!DOCTYPE html><script>test</script>"), truncated: false }, "bad.mp4").kind, "text");

  const length = 1024 * 1024 + 12;
  const input = new Uint8Array(length);
  input.set(video);
  const sha256 = createHash("sha256").update(input).digest("hex");
  const calls: unknown[] = [];
  let corrupt = false;
  const port = createInteractiveAttachmentRuntime(async (native, command, request) => {
    assert.equal(native, "conversation_framework_attachment_visual_preview");
    assert.equal(command, "conversation.framework.attachment.visual_preview");
    calls.push(request);
    const { offset } = request as { offset: number };
    const bytes = input.slice(offset, offset + 1024 * 1024);
    if (corrupt && offset > 0) bytes[0] = 1;
    return { attachment_id: id(41), offset, size_bytes: length, sha256, bytes_base64: Buffer.from(bytes).toString("base64") };
  });
  const visual = required(port.previewVisual);
  assert.deepEqual(await visual(scope, id(41), new AbortController().signal), { bytes: input, truncated: false });
  assert.deepEqual(calls, [
    { ...scope, attachment_id: id(41), offset: 0, expected_sha256: null },
    { ...scope, attachment_id: id(41), offset: 1024 * 1024, expected_sha256: sha256 },
  ]);
  corrupt = true;
  await assert.rejects(visual(scope, id(41), new AbortController().signal), { code: "conversation.attachment_response_unconfirmed" });
});

test("sidebar IPC rejects a different projection, arbitrary URLs, and filesystem paths", () => {
  const projection_id = id(51);
  const intent_id = id(52);
  assert.deepEqual(checkedSidebarIntent({ projection_id, intent: { intent_id, action: "sidebar_show", view: "browser" } }, projection_id),
    { intent_id, action: "sidebar_show", view: "browser" });
  for (const invalid of [
    { projection_id: id(53), intent: null },
    { projection_id, intent: { intent_id, action: "sidebar_show", view: "browser", url: "https://example.com" } },
    { projection_id, intent: { intent_id, action: "sidebar_preview", attachment_id: "I:/private.mp4" } },
    { projection_id, intent: { intent_id, action: "input", text: "do not write" } },
  ]) assert.throws(() => checkedSidebarIntent(invalid, projection_id));
});

test("Workbench opens persisted files and links in its inspector with exact desktop scope", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, isTauri: true, IS_REACT_ACT_ENVIRONMENT: true,
    requestAnimationFrame: dom.window.requestAnimationFrame.bind(dom.window) })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  type DropHandler = (event: { payload: { drop_ref: string; x: number; y: number } }) => void;
  const callbacks = new Map<number, DropHandler>();
  const dropHandlers = new Map<number, DropHandler>();
  const fileActions: unknown[] = [];
  const browserCreates: unknown[] = [];
  const view = { authority: "workbench" as const, source_workspace_id: "workspace", conversation_id: scope.conversation_id };
  let nextCallback = 0;
  Object.defineProperty(dom.window, "__TAURI_INTERNALS__", { value: {
    transformCallback(handler: DropHandler) { callbacks.set(++nextCallback, handler); return nextCallback; },
    async invoke(command: string, payload: { event?: string; target?: unknown; handler?: number; request?: { payload: unknown } }) {
      if (command === "plugin:event|listen" && payload.event === "yichen://conversation-file-drop") {
        assert.deepEqual(payload.target, { kind: "Webview", label: "main" });
        const handler = required(payload.handler);
        dropHandlers.set(handler, required(callbacks.get(handler)));
        return handler;
      }
      if (command === "plugin:event|listen") return required(payload.handler);
      if (command === "plugin:event|unlisten") return;
      if (command === "conversation_framework_attachment_desktop") {
        const request = required(payload.request);
        fileActions.push(request.payload);
        return { ...request, outcome: { status: "succeeded", data: { performed: true } } };
      }
      if (command === "chat_browser_action") {
        const request = required(payload.request);
        const wire = request.payload as { action: string; payload?: { action: { action: string; payload?: unknown } } };
        const action = wire.payload?.action.action ?? wire.action;
        if (action === "create") browserCreates.push(wire.payload?.action.payload);
        const data = action === "open" ? { kind: "opened", page_id: "workbench-page" }
          : action === "close_page" ? { kind: "closed" } : action === "document_offers" || action === "public_page_offers"
            ? { kind: action, offers: [] }
          : { kind: "projection", used: 0, capacity: 5, created_id: action === "create" ? "tab" : null,
            view_keys: { tab: conversationSessionKey(view) },
            snapshot: { schema_version: 1, scope: "local_personal", instances: [], blocked_popups: [] } };
        return { ...request, outcome: { status: "succeeded", data } };
      }
      throw new Error(`Unmocked native call: ${command}`);
    },
  } });
  Object.defineProperty(dom.window, "__TAURI_EVENT_PLUGIN_INTERNALS__", { value: {
    unregisterListener(_event: string, handler: number) { dropHandlers.delete(handler); callbacks.delete(handler); },
  } });
  let dropHit: Element | null = null;
  Object.defineProperty(doc, "elementFromPoint", { value: () => dropHit });
  const drop = async (target: Element) => {
    dropHit = target;
    assert.equal(dropHandlers.size, 1);
    await act(async () => {
      required([...dropHandlers.values()][0])({ payload: { drop_ref: id(27), x: 180, y: 240 } });
    });
  };
  const { createRoot } = await import("react-dom/client");
  const react = createRoot(required(doc.getElementById("root")));
  const entry: InteractiveSession = {
    project_id: scope.project_id, logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
    session: view,
    target: { kind: "workbench" }, title: "附件会话", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true },
  };
  let staged: InteractiveAttachment | null = null;
  const commands: InteractiveTurnCommand[] = [];
  const previews: unknown[] = [];
  const sidebarAcks: Array<readonly [string, SidebarDisposition]> = [];
  let sidebarIntent: SidebarIntent | Promise<SidebarIntent> | null = null;
  let visibility: DocumentVisibilityState = "visible";
  Object.defineProperty(doc, "visibilityState", { configurable: true, get: () => visibility });
  const setVisibility = (value: DocumentVisibilityState) => {
    visibility = value;
    doc.dispatchEvent(new dom.window.Event("visibilitychange"));
  };
  const checkProjection = ({ projection_id, ...target }: SidebarProjection) => {
    assert.match(projection_id, /^[a-f0-9]{32}$/u);
    assert.deepEqual(target, { ...scope, owner_epoch: entry.owner_epoch });
  };
  let selects = 0;
  let listBarrier: Promise<void> | null = null;
  const attachmentRuntime: InteractiveAttachmentRuntime = {
    ...createInteractiveAttachmentRuntime(async () => assert.fail("unexpected native fallback")),
    select: async (request, source) => {
      selects += 1;
      assert.equal(request.conversation_id, scope.conversation_id);
      assert.equal(request.project_id, scope.project_id);
      assert.deepEqual(source, { kind: "drop", drop_ref: id(27) });
      return { request_id: request.request_id, status: "selected", items: selection };
    },
    add: async (request) => {
      assert.equal(request.selection_ref, id(8));
      assert.equal(request.project_id, scope.project_id);
      return staged = item(request.request_id);
    },
    remove: async (request) => {
      assert.equal(request.attachment_id, staged?.id);
      staged = null;
      return { request_id: request.request_id, attachment_id: request.attachment_id, removed: true };
    },
    list: async (target) => {
      assert.deepEqual(target, scope);
      if (listBarrier !== null) await listBarrier;
      return { attachments: staged && !commands.length ? [staged] : [], nextCursor: null };
    },
    preview: async (target, attachmentId) => {
      previews.push({ ...target, attachmentId });
      if (attachmentId !== staged?.id) throw new DesktopRuntimeError("llm.workbench.request_failed", "");
      return { bytes: utf8("report"), truncated: false };
    },
  };
  const runtime: typeof interactiveConversationRuntime = {
    ...eventFixtureRuntime,
    presentation: {
      async read(projection) { checkProjection(projection); const intent = sidebarIntent; sidebarIntent = null; return intent; },
      async ack(projection, intent, state) { checkProjection(projection); sidebarAcks.push([intent, state]); },
      async close(projection) { checkProjection(projection); },
    },
    listProjects: async () => ({ projects: [], nextCursor: null }),
    listSessions: async () => ({ sessions: [entry], nextCursor: null }),
    modelOptions: async () => ({ default_model_option_ref: "main", settings_revision: 1, catalog_revision: 1, options: [
      { model_option_ref: "main", display_name: "实际模型", operations: ["chat"], capabilities: [], health: "healthy", selectable: true, enabled: true },
    ] }),
    readAgents: async () => ({ self: { agent_uid: id(20), role: "general", state: "idle", turn_id: null }, managerUid: null,
      children: [], peers: [], remaining: 0, nextCursor: null }),
    turn: async (command) => {
      commands.push(command);
      assert.equal(command.action, "start");
      return { ...receiptBase, request_id: command.request.request_id, text: command.request.text, attachment_ids: command.request.attachment_ids ?? [] };
    },
    readEvents: async (_target, after) => {
      if (commands.length === 0 || after > 0) return { events: [], nextSequence: after, hasMore: false, tailIncomplete: false, retryAfterMs: null };
      const done = required(staged);
      const sent = required(commands[0]);
      assert.equal(sent.action, "start");
      return checkedInteractiveEventPage({ events: [
        { version: 1, sequence: 1, event_id: id(21), kind: "turn.command",
          payload: { ...receiptBase, request_id: sent.request.request_id, text: "", attachment_ids: [done.id] } },
        { version: 1, sequence: 2, event_id: id(22), kind: "message",
          payload: { ...turnRef, message_id: id(22), role: "user", text: "", part_index: 0, complete: true, attachment_ids: [done.id] } },
        { version: 1, sequence: 3, event_id: id(24), kind: "message",
          payload: { ...turnRef, message_id: id(24), role: "assistant", text: "资料 https://example.com/report", part_index: 0, complete: true } },
        { version: 1, sequence: 4, event_id: id(23), kind: "turn.state", payload: { ...turnRef, state: "completed" } },
      ], next_sequence: 4, has_more: false, tail_incomplete: false }, after, 50);
    },
  };
  const button = (name: string, region: ParentNode = doc) => required([...region.querySelectorAll<HTMLButtonElement>("button")].find(
    (candidate) => (candidate.getAttribute("aria-label") ?? candidate.textContent?.trim()) === name));
  const click = (target: HTMLButtonElement) => act(async () => target.click());
  try {
    await act(async () => react.render(<InteractiveConversationProvider active nativeBrowserAvailable workspaceId="workspace" runtime={runtime} attachmentRuntime={attachmentRuntime}>
      <InteractiveWorkbenchSidebar /><InteractiveWorkbenchPage localAvailable />
    </InteractiveConversationProvider>));
    await drop(required(doc.querySelector(".next-workbench-body")));
    assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /选择会话.*新对话.*创建会话/u);
    assert.equal(selects, 0);
    await click(button(entry.title));
    await drop(doc.body);
    assert.equal(selects, 0);
    await drop(required(doc.querySelector(".interactive-session__messages")));
    assert.equal(selects, 1);
    assert.ok(doc.querySelector('button[aria-label="移除report.txt"]'));
    const removedId = required(staged as InteractiveAttachment | null).id;
    sidebarIntent = { intent_id: id(57), action: "sidebar_preview", attachment_id: removedId };
    await act(async () => { setVisibility("hidden"); setVisibility("visible"); });
    assert.equal(doc.querySelector(".conversation-file-preview pre")?.textContent, "report");
    let releaseList!: () => void;
    listBarrier = new Promise<void>((resolve) => { releaseList = resolve; });
    await click(button("移除report.txt"));
    assert.equal(doc.querySelector(".interactive-attachment-files li"), null);
    assert.equal(doc.querySelector(".conversation-file-preview"), null);
    await act(async () => { listBarrier = null; releaseList(); });
    assert.match(doc.querySelector(".interactive-attachment-files")?.textContent ?? "", /暂无附件/u);
    assert.equal(doc.querySelector(".conversation-file-preview"), null);
    assert.deepEqual(previews, [{ ...scope, attachmentId: removedId }]);
    assert.deepEqual(sidebarAcks, [[id(57), "applied"]]);
    previews.length = sidebarAcks.length = 0;
    await drop(required(doc.querySelector(".interactive-session__messages")));
    const editor = required(doc.querySelector<HTMLTextAreaElement>('.conversation-interactive-compose textarea'));
    const setDraft = (value: string) => act(async () => {
      required(Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set).call(editor, value);
      editor.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    const oversized = "图文\u{1f4ac}".repeat(2500);
    await setDraft(oversized);
    assert.equal(editor.value, oversized);
    assert.equal(button("发送消息").disabled, true);
    await act(async () => required(editor.form).requestSubmit());
    assert.equal(Number(commands.length), 0, "a file cannot trigger a send while its accompanying text is oversized");
    assert.ok(doc.querySelector('button[aria-label="移除report.txt"]'));
    await setDraft("");
    assert.equal(button("发送消息").disabled, false);
    await click(button("发送消息"));
    assert.equal(doc.querySelector('button[aria-label="移除report.txt"]'), null);
    assert.equal(commands.length, 1);
    const command = required(commands[0]);
    assert.equal(command.action, "start");
    assert.deepEqual(command.request.attachment_ids, [required(staged as InteractiveAttachment | null).id]);
    assert.equal(command.request.text, "");
    const message = required(doc.querySelector('[aria-label="消息附件"]'));
    await click(button("report.txt", message));
    assert.match(doc.querySelector(".conversation-file-preview pre")?.textContent ?? "", /^report$/u);
    assert.deepEqual(previews, [{ ...scope, attachmentId: required(staged as InteractiveAttachment | null).id }]);
    await act(async () => {
      button("report.txt", message).dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2 }));
    });
    assert.deepEqual([...doc.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent), [
      "复制文件", "用系统默认应用打开", "在资源管理器中显示",
    ]);
    await click(button("在资源管理器中显示"));
    assert.deepEqual(fileActions, [{ ...scope, attachment_id: required(staged as InteractiveAttachment | null).id, action: "reveal" }]);
    await click(required(doc.querySelector<HTMLButtonElement>('[role="link"]')));
    assert.ok(doc.querySelector('[data-view="browser"]'));
    assert.deepEqual(browserCreates, [{ view_key: conversationSessionKey(view), initial_url: "https://example.com/report" }]);
    const request = id(54);
    sidebarIntent = { intent_id: request, action: "sidebar_preview", attachment_id: required(staged as InteractiveAttachment | null).id };
    await act(async () => { setVisibility("hidden"); setVisibility("visible"); });
    assert.match(doc.querySelector(".conversation-file-preview pre")?.textContent ?? "", /^report$/u);
    assert.deepEqual(sidebarAcks, [[request, "applied"]]);

    sidebarIntent = { intent_id: id(55), action: "sidebar_hide" };
    await act(async () => { setVisibility("hidden"); setVisibility("visible"); });
    await act(async () => { await new Promise<void>((resolve) => dom.window.requestAnimationFrame(() => resolve())); });
    assert.equal(doc.querySelector(".unified-conversation__inspect-body"), null);
    assert.deepEqual(sidebarAcks, [[request, "applied"], [id(55), "applied"]]);

    let deliver: (intent: SidebarIntent) => void = () => assert.fail("Sidebar delivery was not initialized");
    sidebarIntent = new Promise<SidebarIntent>((resolve) => { deliver = resolve; });
    await act(async () => { setVisibility("hidden"); setVisibility("visible"); setVisibility("hidden"); });
    await act(async () => { deliver({ intent_id: id(56), action: "sidebar_show", view: "browser" }); });
    assert.equal(doc.querySelector(".unified-conversation__inspect-body"), null);
    assert.equal(sidebarAcks.length, 2);
    assert.equal(commands.length, 1);
    sidebarIntent = { intent_id: id(58), action: "sidebar_preview", attachment_id: removedId };
    await act(async () => { setVisibility("visible"); });
    assert.match(doc.querySelector('.conversation-file-preview [role="alert"]')?.textContent ?? "", /llm\.workbench\.request_failed/u);
    assert.deepEqual(sidebarAcks.at(-1), [id(58), "blocked"]);
  } finally {
    await act(async () => react.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
