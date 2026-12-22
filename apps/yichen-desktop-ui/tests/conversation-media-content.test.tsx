import assert from "node:assert/strict";
import test from "node:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import {
  aiFloatingReducer,
  initialAiFloatingState,
  messageText,
} from "../src/ai/ai-floating-state.js";
import {
  ConversationContentBody,
  type ConversationMediaPreviewPort,
  conversationFileSize,
  validConversationMediaPreview,
  conversationFilePresentation,
} from "../src/ai/conversation-content.js";
import {
  conversationContentLegacyBody,
  isConversationContent,
  readConversationContent,
  type ConversationContentV1,
  type ConversationMediaRefV1,
  canonicalConversationJson,
  composeHumanConversationContent,
} from "../src/platform/conversation-content.js";
import { AiConversationSurface } from "../src/ui/ai-floating-layer.js";
import { presentFrameworkOutputs } from "../src/modules/conversation/framework-conversation-state.js";
import { ConversationThreadAuthority } from "../src/modules/conversation/conversation-authority.js";
import { discardPendingAiAttachment } from "../src/ai/ai-attachment-actions.js";
import { type AttachmentPreview, fromWireAttachment } from "../src/platform/beichen-runtime.js";
import {
  createPersonalConversationRuntime,
  reconcilePersonalContentPending,
} from "../src/platform/personal-conversation-runtime.js";
import { createServerConversationRuntime } from "../src/platform/server-conversation-runtime.js";
import { readFrameworkContentMessages } from "../src/platform/framework-conversation-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  conversationFileLegacyBody,
  conversationFileMessageText,
  selectConversationFiles,
  createConversationFilePreviewPort,
  createConversationMediaPreviewPort,
  downloadConversationFile,
  type ConversationFileAttachmentV1,
  type ConversationFileRefV1,
} from "../src/platform/conversation-media-runtime.js";
import { queueConversationImagePreview } from "../src/ai/conversation-preview-visibility.js";
import { ConversationMessageContent } from "../src/modules/conversation/conversation-message-content.js";
import { withConversationFileSelection } from "../src/platform/conversation-file-selection.js";
import {
  RemoteMutationKeyLease,
  type WorkspaceCapabilityRuntimePort,
} from "../src/platform/remote-capability-runtime.js";
import type { WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";

const media: ConversationMediaRefV1 = {
  version: 1,
  media_id: "a".repeat(32),
  sha256: "b".repeat(64),
  byte_length: 123,
  mime_type: "image/gif",
  width: 120,
  height: 100,
  animated: true,
};
const content: ConversationContentV1 = {
  version: 1,
  parts: [
    { kind: "text", part_id: "before", text: "Before image" },
    {
      kind: "attachment",
      part_id: "image",
      attachment: {
        media_ref: media,
        display_name: "happy.gif",
        metadata: {
          meme: {
            id: "m_1",
            category: "happy",
            tags: ["gentle"],
            variant: "small",
          },
        },
      },
    },
    { kind: "text", part_id: "after", text: "After image" },
  ],
};
const file: ConversationFileAttachmentV1 = {
  display_name: "report.txt",
  file_ref: { version: 1, file_id: "f".repeat(32), sha256: "e".repeat(64), byte_length: 0, mime_type: "text/plain" },
};

test("ordinary images and stickers use the same managed placeholder, without a network URL", () => {
  const image = content.parts[1]!;
  assert.equal(image.kind, "attachment");
  if (image.kind !== "attachment") throw new Error("fixture");
  const ordinary = [{ ...image, attachment: { ...image.attachment, metadata: {} } }];
  const previewPort = {
    open: async () => { throw new Error("rendering alone cannot acquire a lease"); },
    release: async () => {},
  };
  const render = (parts: typeof ordinary | (typeof image)[]) =>
    renderToStaticMarkup(<ConversationContentBody parts={parts} legacyText="fallback" visibleMedia previewPort={previewPort} />);
  const managed = render(ordinary);
  assert.match(managed, /conversation-content-image__media/u);
  assert.doesNotMatch(managed, /conversation-delivery-card|<img|fallback/u);
  assert.match(renderToStaticMarkup(<ConversationContentBody parts={ordinary} legacyText="fallback" />), /conversation-content-image/u);
  assert.equal(render([image]), managed);
});

test("file references render once without changing the image-only content contract", () => {
  const body = conversationFileLegacyBody("notes", [file]);
  assert.equal(body, "notes\n[文件：report.txt]");
  assert.equal(conversationFileMessageText(body, [file]), "notes");
  assert.equal(conversationFileMessageText("different source text", [file]), "different source text");
  assert.equal(conversationFileSize(0), "0 B");
  const messageId = "3".repeat(32);
  const legacyContent: ConversationContentV1 = {
    version: 1,
    parts: [{ kind: "text", part_id: `legacy-${messageId}`, text: body }],
  };
  const originalContent = canonicalConversationJson(legacyContent);
  for (const projected of [undefined, legacyContent]) {
    const html = renderToStaticMarkup(<ConversationMessageContent files={[file]} legacyText={body}
      {...(projected === undefined ? {} : { content: projected })}
      workspaceId={"1".repeat(32)} scope="personal" conversationId={"2".repeat(32)} messageId={messageId} />);
    assert.match(html, /<p>notes<\/p>/u);
    assert.doesNotMatch(html, /\[文件：/u);
    assert.match(html, /conversation-delivery-card/u);
  }
  assert.equal(canonicalConversationJson(legacyContent), originalContent);
  const writtenText = "notes\n[文件：report.txt]";
  const writtenBody = conversationFileLegacyBody(writtenText, [file]);
  const written = renderToStaticMarkup(<ConversationMessageContent files={[file]} legacyText={writtenBody}
    content={{ version: 1, parts: [{ kind: "text", part_id: `legacy-${messageId}`, text: writtenBody }] }}
    workspaceId={"1".repeat(32)} scope="personal" conversationId={"2".repeat(32)} messageId={messageId} />);
  assert.ok(written.includes(`<p>${writtenText}</p>`));
  assert.equal((written.match(/\[文件：report\.txt\]/gu) ?? []).length, 1);
  const ordered = renderToStaticMarkup(<ConversationMessageContent files={[file]} content={content}
    legacyText={conversationContentLegacyBody(content)} workspaceId={"1".repeat(32)} scope="personal"
    conversationId={"2".repeat(32)} messageId={messageId} />);
  assert.match(ordered, /conversation-content-image/u);
  assert.ok(ordered.indexOf("Before image") < ordered.indexOf("conversation-content-image"));
  assert.ok(ordered.indexOf("conversation-content-image") < ordered.indexOf("After image"));
  assert.ok(ordered.indexOf("After image") < ordered.indexOf("conversation-delivery-card"), "independent file references follow the message body");
  assert.equal(content.parts[1]?.kind,"attachment");
  assert.equal(isConversationContent({ version: 1, parts: [{ kind: "file", part_id: "file", attachment: file }] }), false);
});

test("Human opaque previews bind the original message and never save or grant AI input", async () => {
  assert.equal(conversationFilePresentation("image/svg+xml"),"file");
  assert.equal(conversationFilePresentation("image/png"),"image");
  assert.equal(conversationFilePresentation("audio/wav"),"audio");
  assert.equal(conversationFilePresentation("video/mp4"),"video");
  assert.equal(conversationFilePresentation("video/webm"),"video");
  assert.equal(conversationFilePresentation("video/quicktime"),"file");
  assert.equal(conversationFilePresentation("text/html"),"file");
  const context={workspace_id:"1".repeat(32),scope:"server" as const,conversation_id:"2".repeat(32),message_id:"3".repeat(32)};
  const calls:unknown[]=[];
  const port=createConversationFilePreviewPort(context,file.file_ref,async <TRequest,TResponse>(tauri:string,command:string,payload:TRequest) => {
    calls.push({tauri,command,payload});
    return {preview_id:"preview-test",url:"http://yichen-attachment.localhost/preview-test",mime_type:file.file_ref.mime_type,size_bytes:file.file_ref.byte_length} as TResponse;
  });
  await assert.rejects(port.openAttachmentPreview("different-file"));
  assert.deepEqual(calls,[]);
  await port.openAttachmentPreview(file.file_ref.file_id);
  assert.deepEqual(calls,[{tauri:"beichen_conversation_file_preview_open",command:"beichen.conversation_file_preview_open",
    payload:{...context,reference:{kind:"file",file_ref:file.file_ref}}}]);
  await port.releaseAttachmentPreview("preview-test");
  assert.equal(calls.length,2);
  assert(!JSON.stringify(calls).includes("download"));
});

test("framework original save keeps its 64-character source binding and never saves a file reference", async () => {
  const context = { workspace_id: "1".repeat(32), scope: "framework" as const,
    conversation_id: "2".repeat(64), message_id: "3".repeat(64) };
  const calls: unknown[] = [];
  const cancelled = { version: 1, status: "cancelled", file_name: null, byte_length: null } as const;
  const invoke = async <TRequest, TResponse>(name: string, command: string, payload: TRequest) => {
    calls.push({ name, command, payload });
    return cancelled as TResponse;
  };
  const port = createConversationMediaPreviewPort(context, invoke);
  assert.equal(calls.length, 0);
  await assert.rejects(port.download({ ...media, width: 0 }));
  await assert.rejects(downloadConversationFile(context, { kind: "file", file_ref: file.file_ref }, invoke));
  assert.equal(calls.length, 0);
  assert.deepEqual(await port.download(media), cancelled);
  assert.deepEqual(calls, [{ name: "beichen_conversation_file_download",
    command: "beichen.conversation_file_download", payload: { ...context, reference: { kind: "image", media_ref: media } } }]);
});

test("file drafts share the existing send lease and survive an unconfirmed publication", () => {
  const authority = new ConversationThreadAuthority();
  authority.setDraft("keep draft");
  authority.addFiles([file]);
  const originalFiles = authority.snapshot().files;
  const lease = authority.beginSend();
  assert.ok(lease);
  const mutation = lease.keyFor("original-file-message");
  authority.finishSend(false, "keep draft", null, undefined, originalFiles);
  assert.equal(authority.snapshot().draft, "keep draft");
  assert.deepEqual(authority.snapshot().files, [file]);
  const retry = authority.beginSend();
  assert.ok(retry);
  assert.equal(retry.keyFor("original-file-message"), mutation);
  authority.finishSend(true, "keep draft", null, undefined, originalFiles);
  assert.equal(authority.snapshot().draft, "");
  assert.deepEqual(authority.snapshot().files, []);
});

test("explicit file selection uses native preparation and releases picker references, including empty files", async () => {
  const released: string[][] = [];
  let prepared = 0;
  const files = await selectConversationFiles(4, async <TRequest, TResponse>(tauri: string, protocol: string, request: TRequest) => {
    prepared += 1;
    assert.equal(tauri, "beichen_conversation_file_prepare");
    assert.equal(protocol, "beichen.conversation_file_prepare");
    assert.deepEqual(request, { item_refs: ["picked-file"] });
    return { version: 1, files: [file] } as TResponse;
  }, {
    select: async (request) => {
      assert.equal(request.mode, "files");
      assert.equal(request.multiple, true);
      assert.deepEqual(request.filters, []);
      return { request_id: request.request_id, status: "selected", selection_id: "selection", expires_at_unix_ms: 1,
        items: [{ item_ref: "picked-file", display_name: file.display_name, kind: "file", size_bytes: 0 }] };
    },
    release: async (refs) => {
      released.push([...refs]);
      return { released_item_refs: [...refs] };
    },
  });
  assert.deepEqual(files, [file]);
  assert.equal(prepared, 1);
  assert.deepEqual(released, [["picked-file"]]);
});

test("shared native selection leaves large-file preparation to its owner and releases on failure", async () => {
  const request = { request_id: "fixture-pick", mode: "files" as const, multiple: false, recursive: false,
    title: "fixture", filters: [], purpose: "fixture" };
  let prepares = 0;
  const released: string[][] = [];
  const picker = {
    select: async () => ({ request_id: request.request_id, status: "selected" as const, selection_id: "fixture",
      expires_at_unix_ms: 1, items: [{ item_ref: "large-ref", display_name: "large.txt", kind: "file" as const, size_bytes: 50 * 1024 * 1024 }] }),
    release: async (refs: readonly string[]) => { released.push([...refs]); return { released_item_refs: [...refs] }; },
  };
  const prepare = async (refs: readonly string[]) => {
    prepares += 1;
    assert.deepEqual(refs, ["large-ref"]);
    throw new Error("owner-rejected");
  };
  await assert.rejects(withConversationFileSelection(request, { remaining: 1, invalidSelectionText: "invalid" }, prepare, picker), /owner-rejected/);
  await assert.rejects(withConversationFileSelection(request, { remaining: 1, maxFileBytes: 32 * 1024 * 1024, invalidSelectionText: "invalid" }, prepare, picker), /invalid/);
  assert.equal(prepares, 1);
  assert.deepEqual(released, [["large-ref"], ["large-ref"]]);
});

test("shared content accepts ordered and pure-image messages but never path or URI truth", () => {
  assert.equal(isConversationContent(content), true);
  const pure = { version: 1, parts: [content.parts[1]!] };
  assert.equal(isConversationContent(pure), true);
  assert.equal(
    conversationContentLegacyBody(content),
    "Before image[\u8868\u60c5\u5305\uff1ahappy\uff1bm_1]After image",
  );
  for (const field of ["path", "local_path", "url", "data_url", "library_id"]) {
    const invalid = structuredClone(content);
    const part = invalid.parts[1]!;
    assert.equal(part.kind, "attachment");
    if (part.kind !== "attachment") throw new Error("fixture");
    Object.assign(part.attachment.media_ref, {
      [field]: "file:///private/image.gif",
    });
    assert.equal(isConversationContent(invalid), false, field);
  }
  assert.throws(() => readConversationContent(content, "substituted body"));
});

test("the shared Unicode golden has the same canonical content fingerprint", () => {
  const golden = JSON.parse(
    readFileSync(
      "crates/yichen-contracts/tests/fixtures/conversation-content-v1.json",
      "utf8",
    ),
  ) as { content: unknown; content_sha256: string };
  const parsed = readConversationContent(golden.content);
  const digest = createHash("sha256")
    .update(
      canonicalConversationJson(["yichen.conversation.content.v1", parsed]),
    )
    .digest("hex");
  assert.equal(digest, golden.content_sha256);
});

test("shared image and metadata bounds are exact and AI content is not reduced to human 4k", () => {
  const long: ConversationContentV1 = {
    version: 1,
    parts: [{ kind: "text", part_id: "long", text: "x".repeat(10_000) }],
  };
  assert.equal(isConversationContent(long), true);
  const atLimit = { version: 1, parts: [{ kind: "text", part_id: "long", text: "原文" }] };
  const partText = atLimit.parts[0]!;
  partText.text += "x".repeat(160_000 - Buffer.byteLength(JSON.stringify(atLimit), "utf8"));
  assert.equal(isConversationContent(atLimit), true);
  partText.text += "x";
  assert.equal(isConversationContent(atLimit), false);
  assert.equal(
    isConversationContent({
      ...content,
      parts: [...content.parts, content.parts[0]],
    }),
    false,
  );
  const oversized = structuredClone(content);
  const part = oversized.parts[1]!;
  if (part.kind !== "attachment") throw new Error("fixture");
  part.attachment.media_ref.width = 321;
  assert.equal(isConversationContent(oversized), false);
  part.attachment.media_ref.width = 120;
  part.attachment.metadata.meme!.tags = ["same", "same"];
  assert.equal(isConversationContent(oversized), false);
});

test("display preserves ordered parts without changing frozen content or repeating its legacy body", () => {
  const original=canonicalConversationJson(content);
  const legacyText = conversationContentLegacyBody(content);
  const html = renderToStaticMarkup(
    <ConversationContentBody parts={content.parts} legacyText={legacyText} />,
  );
  assert.ok(html.indexOf("Before image") < html.indexOf("happy.gif"));
  assert.ok(html.indexOf("happy.gif") < html.indexOf("After image"));
  assert.equal(canonicalConversationJson(content),original);
  assert.equal(html.includes("m_1"), false);
  assert.equal((html.match(/Before image/gu) ?? []).length, 1);
  const pure = renderToStaticMarkup(
    <ConversationContentBody
      parts={[content.parts[1]!]}
      legacyText="legacy projection"
    />,
  );
  assert.match(pure, /conversation-content-image/u);
  assert.equal(pure.includes("legacy projection"), false);
  assert.equal(
    renderToStaticMarkup(<ConversationContentBody legacyText="old message" />),
    "<p>old message</p>",
  );
});

test("visible network images reuse exact native leases; other media open only on demand", async (t) => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>', { pretendToBeVisual: true });
  const doc: Document = dom.window.document;
  const calls: { name: string; command: string; payload: unknown }[] = [];
  const regular = { ...media, media_id: "c".repeat(32) };
  const sticker = { ...media, media_id: "d".repeat(32) };
  const imageFile = { display_name: "file.png", file_ref: { ...file.file_ref, file_id: "8".repeat(32), byte_length: 100, mime_type: "image/png" } };
  const audioFile = { display_name: "file.wav", file_ref: { ...file.file_ref, file_id: "9".repeat(32), byte_length: 200, mime_type: "audio/wav" } };
  const videoFile = { display_name: "file.mp4", file_ref: { ...file.file_ref, file_id: "0".repeat(32), byte_length: 300, mime_type: "video/mp4" } };
  const files = [file, imageFile, audioFile, videoFile];
  const remote: ConversationContentV1 = { version: 1, parts: [
    ...content.parts,
    { kind: "attachment", part_id: "ordinary", attachment: { media_ref: regular, display_name: "ordinary.gif", metadata: {} } },
    { kind: "attachment", part_id: "sticker", attachment: { media_ref: sticker, display_name: "sticker.gif", metadata: { sticker: { id: "sticker-1", tags: ["test"] } } } },
    { kind: "text", part_id: "untrusted", text: "![External](https://example.invalid/unmanaged.png)" },
  ] };
  const context = { workspace_id: "1".repeat(32), scope: "server" as const,
    conversation_id: "2".repeat(32), message_id: "3".repeat(32) };
  const observers = new Map<Element, IntersectionObserverCallback>();
  dom.window.IntersectionObserver = class {
    constructor(private readonly callback: IntersectionObserverCallback) {}
    observe(element: Element) { observers.set(element, this.callback); }
    unobserve(element: Element) { observers.delete(element); }
    takeRecords() { return []; }
    disconnect() {}
  };
  dom.window.HTMLElement.prototype.getClientRects = () => [new dom.window.DOMRect(0, 0, 240, 180)];
  dom.window.HTMLMediaElement.prototype.pause = () => {};
  let hidden = false;
  Object.defineProperty(doc, "visibilityState", { configurable: true, get: () => hidden ? "hidden" : "visible" });
  let completeSticker: (() => void) | undefined;
  let stickerPreviewId: string | undefined;
  dom.window.__TAURI_INTERNALS__ = { invoke: async (name: string, { request }: { request: {
    protocol_version: unknown; command_id: string; trace: unknown; command: string;
    payload: { media_ref?: ConversationMediaRefV1; reference?: { file_ref: ConversationFileRefV1 }; preview_id?: string };
  } }) => {
    const { protocol_version, command_id, trace, command, payload } = request;
    calls.push({ name, command, payload });
    const ref = payload.media_ref ?? (name === "beichen_conversation_file_preview_open" ? payload.reference?.file_ref : undefined);
    const previewId = `preview-test-${calls.length}`;
    if (payload.media_ref?.media_id === sticker.media_id) {
      stickerPreviewId = previewId;
      await new Promise<void>((resolve) => { completeSticker = resolve; });
    }
    const data = ref === undefined ? payload.preview_id === undefined
      ? { version: 1, status: "cancelled", file_name: null, byte_length: null } : { preview_id: payload.preview_id }
      : { preview_id: previewId,
        url: payload.media_ref?.media_id === media.media_id
          ? `https://example.invalid/${previewId}` : `http://yichen-attachment.localhost/${previewId}`,
        mime_type: ref.mime_type, size_bytes: ref.byte_length };
    return { protocol_version, command_id, trace, outcome: { status: "succeeded", data } };
  } };
  dom.window.HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  dom.window.HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) {
    if (this.open) {
      this.open = false;
      this.dispatchEvent(new dom.window.Event("close"));
    }
  };
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  });
  const click = (label: string) => act(async () => {
    const button = doc.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
    assert.ok(button, label);
    button.click();
  });
  const render = (sourceReady = true) => act(async () => root.render(<ConversationMessageContent content={structuredClone(remote)}
    legacyText={conversationContentLegacyBody(remote)} workspaceId={context.workspace_id} scope={context.scope}
    conversationId={context.conversation_id} messageId={context.message_id} files={structuredClone(files)} sourceReady={sourceReady} />));
  const intersect = (names: string[], visible = true) => act(async () => {
    for (const name of names) {
      const target = doc.querySelector(`figure[aria-label="${name}"]`);
      assert.ok(target, name);
      const callback = observers.get(target);
      assert.ok(callback, name);
      callback([{ target, isIntersecting: visible, intersectionRatio: visible ? 1 : 0 } as IntersectionObserverEntry],
        {} as IntersectionObserver);
    }
  });
  const setHidden = (value: boolean) => act(async () => {
    hidden = value;
    doc.dispatchEvent(new dom.window.Event("visibilitychange"));
  });
  const save = async (name: string, reference: unknown) => {
    const prior = calls.length;
    await click(`另存为${name}`);
    assert.deepEqual(calls.slice(prior), [{ name: "beichen_conversation_file_download",
      command: "beichen.conversation_file_download", payload: { ...context, reference } }]);
  };
  const names = ["ordinary.gif", imageFile.display_name];
  await render();
  assert.equal(calls.length, 0, "mounted history is not a fetch authorization");
  assert.equal(doc.querySelector("img, audio, video"), null, "external Markdown is not an attachment");
  assert.deepEqual([...doc.querySelectorAll("[data-attachment-group='file'] button")].map((button) => button.getAttribute("aria-label")),
    files.map((item) => `查看${item.display_name}`));
  await intersect(names);
  assert.deepEqual(calls, [
    { name: "beichen_conversation_media_preview_open", command: "beichen.conversation_media_preview_open", payload: { ...context, media_ref: regular } },
    { name: "beichen_conversation_file_preview_open", command: "beichen.conversation_file_preview_open",
      payload: { ...context, reference: { kind: "file", file_ref: imageFile.file_ref } } },
  ]);
  assert.deepEqual([...doc.images].map((image) => image.alt), names);
  const original = [...doc.images];
  await render();
  assert.deepEqual([...doc.images], original, "equivalent history refresh keeps both leases");
  assert.equal(calls.length, 2);
  for (const [index, reference] of [
    { kind: "image", media_ref: regular },
    { kind: "file", file_ref: imageFile.file_ref },
  ].entries()) {
    const name = names[index]!;
    const prior: number = calls.length;
    await click(`查看${name}`);
    assert.equal(doc.querySelector<HTMLImageElement>("dialog[open] img")?.src, original[index]?.src);
    assert.equal(calls.length, prior, "original-size view uses the existing lease");
    await save(name, reference);
    await click("关闭附件详情");
  }
  for (const [item, tag] of [[audioFile, "audio"], [videoFile, "video"], [file, null]] as const) {
    const prior: number = calls.length;
    await click(`查看${item.display_name}`);
    assert.ok(doc.querySelector("dialog[open]"));
    const reference = { kind: "file", file_ref: item.file_ref };
    if (tag === null) {
      assert.equal(doc.querySelector("dialog[open] audio, dialog[open] video"), null);
      assert.equal(calls.length, prior, "ordinary file details do not fetch bytes");
    } else {
      assert.ok(doc.querySelector(`dialog[open] ${tag}[controls]:not([autoplay])`));
      assert.deepEqual(calls.slice(prior), [{ name: "beichen_conversation_file_preview_open",
        command: "beichen.conversation_file_preview_open", payload: { ...context, reference } }]);
    }
    await save(item.display_name, reference);
    await click("关闭附件详情");
    if (tag !== null) assert.equal(calls.at(-1)?.name, "beichen_conversation_attachment_preview_release");
  }
  await setHidden(true);
  assert.equal(doc.querySelector("img"), null, "hidden document retires its ready previews");
  assert.equal(calls.filter((entry) => entry.name.endsWith("preview_release")).length, 4);
  const held = calls.length;
  assert.equal(observers.size, 0, "hidden history is no longer observed");
  await setHidden(false);
  assert.equal(calls.length, held, "restoring a document needs new viewport evidence");
  await intersect(["happy.gif"]);
  assert.ok(doc.querySelector('figure[aria-label="happy.gif"] .conversation-delivery-card'), "foreign URL leaves the original attachment card");
  assert.equal(doc.querySelector("img"), null);
  assert.equal(calls.at(-1)?.name, "beichen_conversation_attachment_preview_release");
  await intersect(["sticker.gif"]);
  assert.ok(completeSticker);
  await render(false);
  const retired = calls.length;
  await act(async () => completeSticker?.());
  assert.deepEqual(calls.slice(retired).map(({ payload }) => payload), [{ preview_id: stickerPreviewId }]);
  assert.equal(doc.querySelector("img"), null, "a late open cannot revive an offline source");
  await click("查看ordinary.gif");
  assert.ok(doc.querySelector('dialog[open] button[aria-label="另存为ordinary.gif"]:disabled'));
  assert.equal(calls.length, retired + 1, "cached metadata alone does not authorize reading or saving");
});

test("network history can withdraw queued image opens before a native call starts", async () => {
  const started: string[] = [];
  const active: (() => void)[] = [];
  const slot = (name: string) => queueConversationImagePreview(async () => {
    started.push(name);
    await new Promise<void>((resolve) => { active.push(resolve); });
  });
  slot("first");
  slot("second");
  const withdraw = slot("no longer visible");
  slot("next visible");
  try {
    await new Promise<void>((resolve) => setImmediate(resolve));
    assert.deepEqual(started, ["first", "second"]);
    withdraw();
    active[0]!();
    await new Promise<void>((resolve) => setImmediate(resolve));
    assert.deepEqual(started, ["first", "second", "next visible"]);
  } finally {
    withdraw();
    active.forEach((finish) => finish());
  }
});

test("preview URLs must be exact local leases with matching bytes and MIME", () => {
  const preview = {
    preview_id: "preview-a",
    url: "http://yichen-attachment.localhost/preview-a",
    mime_type: "image/gif",
    size_bytes: 123,
  };
  assert.equal(validConversationMediaPreview(preview, media), true);
  assert.equal(
    validConversationMediaPreview(
      { ...preview, url: "yichen-attachment://localhost/preview-a" },
      media,
    ),
    true,
  );
  for (const url of [
    "data:image/gif;base64,AAAA",
    "file:///tmp/image.gif",
    "https://example.com/preview-a",
    `${preview.url}?path=private`,
    `${preview.url}/../other`,
    `${preview.url}#fragment`,
  ]) {
    assert.equal(
      validConversationMediaPreview({ ...preview, url }, media),
      false,
      url,
    );
  }
  assert.equal(
    validConversationMediaPreview(
      { ...preview, mime_type: "image/png" },
      media,
    ),
    false,
  );
  assert.equal(
    validConversationMediaPreview({ ...preview, size_bytes: 124 }, media),
    false,
  );
});

test("a conversation image error can retire only its own preview lease", async (t) => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM('<div id="root"></div>');
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  t.after(() => {
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
    dom.window.close();
  });
  const { createRoot } = await import("react-dom/client");
  const host = (dom.window.document as Document).getElementById("root")!;
  const root = createRoot(host);
  const opened: { owner: string; resolve: (preview: AttachmentPreview) => void }[] = [];
  const released: string[] = [];
  const portFor = (owner: string): ConversationMediaPreviewPort => ({
    open: () => new Promise((resolve) => opened.push({ owner, resolve })),
    release: async (id) => { released.push(`${owner}:${id}`); },
  });
  const original = portFor("original");
  const replacement = portFor("replacement");
  const abandoned = portFor("abandoned");
  const render = (port: ConversationMediaPreviewPort, parts = content.parts) => act(async () => {
    root.render(<ConversationContentBody parts={parts} legacyText="" previewPort={port} />);
  });
  const resolvePreview = (index: number, id: string) => act(async () => {
    assert.ok(opened[index]);
    opened[index].resolve({ preview_id: id, url: `http://yichen-attachment.localhost/${id}`,
      mime_type: media.mime_type, size_bytes: media.byte_length });
  });
  const image = () => {
    const node = host.querySelector("img");
    assert.ok(node);
    return node;
  };
  const captureError = (node: HTMLImageElement) => {
    // Dispatching to detached DOM does not exercise the retired React callback.
    const key = Object.getOwnPropertyNames(node).find((name) => name.startsWith("__reactProps$"));
    assert.ok(key);
    const { onError } = Reflect.get(node, key) as { onError?: () => void };
    assert.ok(onError);
    return onError;
  };
  try {
    await render(original);
    await resolvePreview(0, "preview-original");
    const originalImage = image();
    const originalError = captureError(originalImage);
    await render(original, structuredClone(content.parts));
    assert.equal(image(), originalImage);
    assert.equal(opened.length, 1, "equivalent history rows must retain the active lease");
    assert.deepEqual(released, []);

    await render(replacement);
    await resolvePreview(1, "preview-replacement");
    const replacementImage = image();
    assert.notEqual(replacementImage, originalImage);
    const replacementError = captureError(replacementImage);
    await act(async () => originalError());
    assert.deepEqual(released, ["original:preview-original"]);
    assert.equal(image(), replacementImage);

    await act(async () => replacementImage.dispatchEvent(new dom.window.Event("error")));
    assert.equal(host.querySelector('[data-state="failed"] img'), null);
    const retry = host.querySelector<HTMLButtonElement>('button[aria-label="\u91cd\u8bd5\u8bfb\u53d6\u56fe\u7247"]');
    assert.ok(retry);
    assert.deepEqual(released, ["original:preview-original", "replacement:preview-replacement"]);
    await act(async () => retry.click());
    await resolvePreview(2, "preview-retry");
    const retryImage = image();
    await act(async () => replacementError());
    assert.equal(image(), retryImage);
    assert.equal(released.length, 2, "a retired callback on the same port must not revoke a retry");

    await render(abandoned);
    await render(original);
    await resolvePreview(4, "preview-current");
    const currentImage = image();
    const currentError = captureError(currentImage);
    await resolvePreview(3, "preview-abandoned");
    assert.equal(image(), currentImage);
    await act(async () => root.render(null));
    await act(async () => currentError());
    assert.deepEqual(opened.map(({ owner }) => owner), ["original", "replacement", "replacement", "abandoned", "original"]);
    assert.deepEqual(released, ["original:preview-original", "replacement:preview-replacement", "replacement:preview-retry",
      "abandoned:preview-abandoned", "original:preview-current"]);
  } finally {
    await act(async () => root.unmount());
  }
});

test("publication grouping retains each ordered source row for media authorization", () => {
  const rows = [2, 0, 1].map((ordinal) => ({
    message_id: `message-${ordinal}`,
    response_id: "publication",
    response_ordinal: ordinal,
    response_segment_count: 3,
    response_delivery_status: "delivered" as const,
    content: {
      version: 1,
      parts: [content.parts[ordinal]!],
    } as ConversationContentV1,
  }));
  const presented = presentFrameworkOutputs(
    rows,
    (row) => conversationContentLegacyBody(row.content),
    () => true,
  );
  assert.deepEqual(
    presented[0]!.segments.map((row) => row.message_id),
    ["message-0", "message-1", "message-2"],
  );
  assert.equal(presented[0]!.text, conversationContentLegacyBody(content));
  assert.equal(presented[0]!.contentComplete, true);
});

test("personal reattachment and renewed reply are not drafts owned by an older receipt", () => {
  const image = content.parts[1]!;
  assert.ok(image.kind === "attachment");
  const reply = { message_id: "d".repeat(32), author_display_name: "fixture", body_text: "old" };
  for (const kind of ["file", "image", "reply"]) {
    const authority = new ConversationThreadAuthority();
    const add = () => {
      if (kind === "file") authority.addFiles([file]);
      else if (kind === "image") authority.addAttachment(image.attachment);
      else authority.setReplyingTo(reply);
    };
    authority.setDraft("new");
    add();
    const rendered = authority.snapshot();
    assert.ok(authority.beginSend(rendered));
    const old = authority.keyForSubmittedDraft("same");
    authority.finishDraftAttempt(undefined);
    if (kind === "file") authority.removeFile(file.file_ref.file_id);
    else if (kind === "image") authority.removeAttachment(image.attachment.media_ref.media_id);
    else authority.setReplyingTo(null);
    add();
    assert.equal(authority.beginSend(rendered), null);
    const restored = authority.snapshot();
    authority.reconcileDraft(old);
    assert.equal(authority.snapshot(), restored);
    assert.ok(authority.beginSend(restored));
    const next = authority.keyForSubmittedDraft("same");
    assert.notEqual(next, old);
    authority.reconcileDraft(old);
    assert.ok(authority.snapshot().sending);
    authority.finishDraftAttempt(undefined);
    assert.ok(authority.beginSend());
    assert.equal(authority.keyForSubmittedDraft("same"), next);
    authority.finishDraftAttempt(next);
    assert.equal(authority.snapshot().draft, "");
    assert.equal(authority.snapshot().attachments.length + authority.snapshot().files.length, 0);
    assert.equal(authority.snapshot().replyingTo, null);
  }
});

test("ordinary attachment drafts clear only after their accepted publication", () => {
  const image = content.parts[1]!;
  if (image.kind !== "attachment") throw new Error("fixture");
  const authority = new ConversationThreadAuthority();
  authority.addAttachment(image.attachment);
  authority.setDraft("human text");
  const selected = authority.snapshot().attachments;
  const message = composeHumanConversationContent("human text", selected);
  assert.deepEqual(
    message.parts.map((part) => part.kind),
    ["text", "attachment"],
  );
  assert.equal(authority.beginSend() !== null, true);
  authority.finishSend(false, "human text", null, selected);
  assert.equal(authority.snapshot().attachments.length, 1);
  assert.equal(authority.beginSend() !== null, true);
  authority.finishSend(true, "human text", null, selected);
  assert.equal(authority.snapshot().attachments.length, 0);
  assert.equal(authority.snapshot().draft, "");
  assert.equal(
    composeHumanConversationContent("", selected).parts[0]?.kind,
    "attachment",
  );
});

test("native attachment projection retains complete trusted AI meme metadata", async () => {
  const image = content.parts[1]!;
  if (image.kind !== "attachment") throw new Error("fixture");
  const attachment = fromWireAttachment({
    attachment_id: "attachment-image",
    transfer_id: "transfer-image",
    display_name: "happy.gif",
    media_kind: "image",
    mime_type: "image/gif",
    size_bytes: 123,
    temporary: false,
    capabilities: ["preview"],
    metadata: image.attachment.metadata,
  });
  assert.deepEqual(attachment.metadata, image.attachment.metadata);
  let discarded = false;
  const removed = await discardPendingAiAttachment(
    {
      discardAttachment: async () => {
        discarded = true;
      },
    },
    attachment,
  );
  assert.equal(removed.type, "ai.attachment_removed");
  assert.equal(discarded, false);
});

const capabilities = {
  version: 1,
  capability: "conversation.media.v1",
  mime_types: ["image/gif", "image/jpeg", "image/png", "image/webp"],
  max_media_bytes: 32 * 1024 * 1024,
  max_images: 4,
  max_parts: 40,
};

test("Personal content reads and unknown reconciliation retain the exact native intent without publishing", async () => {
  const workspace = "1".repeat(32),
    conversation = "2".repeat(32),
    mutation = "3".repeat(32),
    fingerprint = "4".repeat(64);
  const author = {
    actor_id: "a".repeat(64),
    actor_kind: "human",
    display_name: "Human",
    source_device_id: "b".repeat(32),
    source_workspace_id: workspace,
    avatar_data_url: null,
  };
  const published = {
    message_id: "5".repeat(32),
    mutation_id: mutation,
    conversation_id: conversation,
    body: conversationContentLegacyBody(content),
    created_at_ms: 100,
    author,
  };
  const frozen = {
    request: {
      version: 1,
      request: {
        conversation_id: conversation,
        mutation_id: mutation,
        body: published.body,
        author,
      },
      content,
    },
    request_fingerprint: fingerprint,
    created_at_ms: 100,
  };
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  let receiptAvailable = false;
  const runtime = createPersonalConversationRuntime(
    async <Request, Response>(
      _command: string,
      _protocol: string,
      raw: Request,
    ) => {
      const request = raw as WorkspaceRemoteCapabilityInvokeRequest;
      calls.push(request);
      let data: unknown;
      if (request.action === "personal.context")
        data = {
          workspace_id: workspace,
          binding_fence: "9".repeat(64),
          native_author: author,
          can_manage_groups: true,
        };
      else if (request.action === "pdi.content_capabilities")
        data = capabilities;
      else if (request.action === "pdi.content_history_v1")
        data = {
          version: 1,
          messages: [{ message: published, content }],
          next_cursor: null,
        };
      else if (request.action === "personal.pending")
        data = { intents: [], content_intents: [frozen] };
      else if (request.action === "pdi.content_receipt_v1") {
        assert.equal(request.arguments.mutation_id, mutation);
        assert.equal(request.arguments.request_fingerprint, fingerprint);
        if (!receiptAvailable)
          throw new DesktopRuntimeError("remote.connection_timed_out", "test");
        data = {
          version: 1,
          status: "published",
          mutation_id: mutation,
          request_fingerprint: fingerprint,
          message: { message: published, content },
        };
      } else throw new Error(`Unexpected operation ${request.action}`);
      return {
        content_id: "conversation.personal",
        action: request.action,
        data,
      } as Response;
    },
  );
  assert.equal(
    (await runtime.contentCapabilities!(workspace))?.capability,
    "conversation.media.v1",
  );
  const history = await runtime.contentHistory!(workspace, conversation);
  assert.deepEqual(history.messages[0]?.content, content);
  const unknown = await reconcilePersonalContentPending(runtime, workspace);
  assert.equal(unknown.unresolved[0]?.request_fingerprint, fingerprint);
  assert.equal(unknown.published.length, 0);
  receiptAvailable = true;
  const resolved = await reconcilePersonalContentPending(runtime, workspace);
  assert.equal(resolved.unresolved.length, 0);
  assert.deepEqual(resolved.published[0]?.content, content);
  assert.equal(
    calls.some((call) => call.action.includes("publish")),
    false,
  );
});

test("Server content wrappers keep the original sender, mutation lease and exact content", async () => {
  const workspace = "1".repeat(32),
    threadId = "2".repeat(32),
    peer = "3".repeat(32);
  const message = {
    message_id: "4".repeat(32),
    thread_id: threadId,
    author_member_id: peer,
    author_display_name: "Human",
    author_role_id: "member",
    author_role_label: "Member",
    author_role_kind: "member",
    reply_to_message_id: null,
    body_text: conversationContentLegacyBody(content),
    thread_sequence: 3,
    workspace_event_sequence: 7,
    created_at_unix_ms: 100,
  };
  const thread = {
    thread_id: threadId,
    kind: "direct",
    display_name: "Human",
    peer_member_id: peer,
    peer_role_id: "member",
    peer_role_label: "Member",
    latest_thread_sequence: 3,
    latest_workspace_event_sequence: 7,
    last_read_thread_sequence: 2,
    unread_count: 1,
    last_message_preview: message.body_text,
    updated_at_unix_ms: 100,
  };
  const calls: WorkspaceRemoteCapabilityInvokeRequest[] = [];
  let failed = false;
  const runtime = createServerConversationRuntime({
    invoke: async (request) => {
      calls.push(request);
      let data: unknown;
      if (request.action === "conversation.content_capabilities")
        data = { capabilities };
      else if (request.action === "conversation.content_messages_list_v1")
        data = {
          content_message_page: {
            version: 1,
            thread_id: threadId,
            messages: [{ message, content }],
            next_before_thread_sequence: null,
          },
        };
      else if (request.action === "conversation.content_message_send_v1") {
        assert.deepEqual(request.arguments.content, content);
        assert.equal(request.arguments.body_text, message.body_text);
        if (!failed) {
          failed = true;
          throw new DesktopRuntimeError("remote.connection_timed_out", "test");
        }
        data = {
          result: { version: 1, thread, message: { message, content } },
        };
      } else throw new Error(`Unexpected operation ${request.action}`);
      return {
        content_id: "server.conversation",
        action: request.action,
        data,
      };
    },
  });
  const page = await runtime.contentMessages!(workspace, threadId);
  assert.deepEqual(page.messages[0]?.content, content);
  const lease = new RemoteMutationKeyLease(() => "6".repeat(32));
  const input = {
    target: { kind: "direct_member" as const, member_id: peer },
    content,
  };
  await assert.rejects(runtime.sendContentMessage!(workspace, input, lease));
  assert.equal(calls.filter((call) => call.effect === "mutation").length, 1);
  const accepted = await runtime.sendContentMessage!(workspace, input, lease);
  assert.deepEqual(accepted.message.content, content);
  const sends = calls.filter((call) => call.effect === "mutation");
  assert.equal(sends[0]?.idempotency_key, sends[1]?.idempotency_key);
  assert.equal(
    calls.some((call) => call.action === "conversation.message_send"),
    false,
  );
});

test("Framework reads keep 64-character source IDs and only unsupported reads fall back", async () => {
  const calls: string[] = [];
  const sourceMessage = {
    message_id: "a".repeat(64),
    session_id: "b".repeat(64),
    role: "assistant",
    text: conversationContentLegacyBody(content),
    content,
    created_at_unix_ms: 100,
  };
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      calls.push(request.action);
      return {
        content_id: request.content_id,
        action: request.action,
        data: { messages: [sourceMessage], next_cursor: null },
      };
    },
  };
  const page = await readFrameworkContentMessages(runtime, "workspace");
  assert.deepEqual(calls, ["framework.content_messages_v1"]);
  assert.equal(page.messages[0]?.message_id, sourceMessage.message_id);
  assert.deepEqual(page.messages[0]?.content, content);
  const oldCalls: string[] = [];
  const legacy: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      oldCalls.push(request.action);
      if (request.action === "framework.content_messages_v1")
        throw new DesktopRuntimeError(
          "remote.capability_operation_unsupported",
          "test",
        );
      return {
        content_id: request.content_id,
        action: request.action,
        data: { messages: [], next_cursor: null },
      };
    },
  };
  await readFrameworkContentMessages(legacy, "workspace");
  await readFrameworkContentMessages(legacy, "workspace");
  assert.deepEqual(oldCalls, [
    "framework.content_messages_v1",
    "framework.messages",
    "framework.messages",
  ]);
  const denied: WorkspaceCapabilityRuntimePort = {
    invoke: async () => {
      throw new DesktopRuntimeError("identity.authentication_required", "test");
    },
  };
  await assert.rejects(readFrameworkContentMessages(denied, "workspace"));
});

function event(
  kind: BeichenConversationUpdate["kind"],
  sequence: number,
  text: string | null = null,
): BeichenConversationUpdate {
  return {
    request_id: "reply",
    kind,
    sidecar_sequence: sequence,
    text,
    code: null,
    progress: null,
    attachment:
      kind === "attachment"
        ? {
            attachment_id: "attachment-image",
            transfer_id: "transfer-image",
            display_name: "native.gif",
            media_kind: "image",
            mime_type: "image/gif",
            size_bytes: 123,
            temporary: false,
            capabilities: ["preview"],
          }
        : null,
  };
}

const noopProps = {
  activityContext: {
    projection: {
      schema_version: 1 as const,
      surface: {
        kind: "full_page" as const,
        surface_id: "subpage:settings",
        title: "Settings",
      },
      workspace: null,
      component: null,
      selection: null,
      available_capabilities: [],
      fields: [],
    },
    authorized_objects: [],
  },
  dispatch: () => {},
  onSend: async () => {},
  onVoiceCaptured: async () => {},
  onRespondInteraction: async () => {},
  onLoadOlderMessages: async () => {},
  onRefreshAppearance: () => {},
  onCancel: async () => {},
  onPickAttachments: async () => {},
  onDropPaths: async () => {},
  onRemoveAttachment: async () => {},
  onSaveAttachment: async () => {},
};

test("native updates retain text/image/text in truth while grouping display and replaying idempotently", () => {
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started",
    requestId: "reply",
    sessionId: "session",
    text: "question",
    attachments: [],
  });
  for (const update of [
    event("delta", 1, "Native before"),
    event("attachment", 2),
    event("attachment", 2),
    event("delta", 3, "Native after"),
    event("completed", 4),
  ]) {
    state = aiFloatingReducer(state, {
      type: "ai.conversation_update",
      update,
    });
  }
  const replies = state.messages.filter(
    (message) => message.role === "assistant",
  );
  assert.equal(replies.length, 1);
  assert.deepEqual(
    replies[0]!.blocks.map((block) => block.kind),
    ["text", "attachment", "text"],
  );
  assert.equal(messageText(replies[0]!), "Native beforeNative after");
  const html = renderToStaticMarkup(
    <AiConversationSurface {...noopProps} state={state} />,
  );
  assert.ok(html.indexOf("Native before") < html.indexOf("native.gif"));
  assert.ok(html.indexOf("Native before") < html.indexOf("Native after"));
  assert.ok(html.indexOf("Native after") < html.indexOf("native.gif"));
  assert.equal((html.match(/class="conversation-native-attachment"/gu) ?? []).length, 1);
  const replay = aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received",
    delivery: {
      delivery_id: "reply",
      session_id: "session",
      user_text: "question",
      attachments: [],
      created_at_unix_ms: 1,
      updates: [
        event("delta", 1, "Native before"),
        event("attachment", 2),
        event("delta", 3, "Native after"),
        event("completed", 4),
      ],
    },
  });
  assert.deepEqual(
    replay.messages
      .filter((message) => message.role === "assistant")
      .flatMap((message) => message.blocks),
    replies[0]!.blocks,
  );
});
