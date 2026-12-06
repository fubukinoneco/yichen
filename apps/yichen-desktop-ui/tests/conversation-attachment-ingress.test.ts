import assert from "node:assert/strict";
import { test } from "node:test";
import { clipboardImageFromPaste, encodeConversationClipboardImage, LOCAL_CLIPBOARD_IMAGE_LIMIT } from "../src/platform/conversation-attachment-ingress.js";
import { preparePastedConversationImage } from "../src/platform/conversation-media-runtime.js";
import { createInteractiveAttachmentRuntime } from "../src/platform/interactive-attachment-runtime.js";

const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aUTcAAAAASUVORK5CYII=";
const file = () => new File([Buffer.from(png, "base64")], "discard-original-name.png", { type: "image/png" });
const id = (value: string) => value.repeat(32);

function paste(files: readonly File[], items: readonly Pick<DataTransferItem, "kind" | "type" | "getAsFile">[] = [], trusted = true): ClipboardEvent {
  return { isTrusted: trusted, clipboardData: { files, items, getData: () => assert.fail("clipboard strings are not file capabilities") } } as unknown as ClipboardEvent;
}

test("paste uses only a trusted raster file, not text, links, SVG, or an artificial paste", () => {
  const image = file();
  assert.equal(clipboardImageFromPaste(paste([image])), image);
  assert.equal(clipboardImageFromPaste(paste([], [{ kind: "file", type: "image/png", getAsFile: () => image }])), image);
  assert.equal(clipboardImageFromPaste(paste([image], [], false)), null);
  assert.equal(clipboardImageFromPaste(paste([new File(["<svg/>"], "not-a-raster.svg", { type: "image/svg+xml" })])), null);
  assert.equal(clipboardImageFromPaste(paste([], [{ kind: "string", type: "text/plain", getAsFile: () => assert.fail() }])), null);
});

test("pasted image stages only explicit bytes and validates the ordinary media receipt", async () => {
  const image = file();
  const attachment = { display_name: "clipboard.png", metadata: {}, media_ref: {
    version: 1, media_id: id("a"), sha256: "e".repeat(64), byte_length: image.size, mime_type: image.type, width: 1, height: 1, animated: false,
  } };
  const invoke: Parameters<typeof preparePastedConversationImage>[1] = async (native, protocol, request) => {
    assert.equal(native, "conversation_clipboard_image_prepare");
    assert.equal(protocol, "conversation.clipboard_image.prepare");
    assert.deepEqual(request, { destination: { kind: "message" }, image: { mime_type: "image/png", bytes_base64: png } });
    return { kind: "message", attachment } as never;
  };
  assert.deepEqual(await preparePastedConversationImage(image, invoke), attachment);
  await assert.rejects(preparePastedConversationImage(image, async () => ({ kind: "message", attachment: {
    ...attachment, media_ref: { ...attachment.media_ref, byte_length: image.size + 1 },
  } }) as never));
  await assert.rejects(encodeConversationClipboardImage({ size: LOCAL_CLIPBOARD_IMAGE_LIMIT + 1, type: "image/png",
    arrayBuffer: () => assert.fail("must reject before reading large file") } as unknown as File, LOCAL_CLIPBOARD_IMAGE_LIMIT),
  { code: "beichen.attachment_too_large" });
});

test("workbench ingress sends only an opaque OS drop receipt or an explicit raster blob for the exact scope", async () => {
  const scope = { project_id: id("a"), conversation_id: id("b"), request_id: id("c"), limit: 2 };
  const requests: unknown[] = [];
  const runtime = createInteractiveAttachmentRuntime(async (native, protocol, payload) => {
    assert.equal(native, "conversation_framework_attachment_select");
    assert.equal(protocol, "conversation.framework.attachment.select");
    requests.push(payload);
    return { request_id: scope.request_id, status: "selected", items: [{ selection_ref: id("d"), name: "clipboard.png", size: 68 }] };
  });
  await runtime.select(scope, { kind: "clipboard", image: file() });
  await runtime.select(scope, { kind: "drop", drop_ref: id("e") });
  await assert.rejects(runtime.select(scope, { kind: "drop", drop_ref: "I:/private/report.txt" }), { code: "conversation.attachment_request_invalid" });
  assert.deepEqual(requests, [
    { ...scope, shortcut: { kind: "clipboard", image: { mime_type: "image/png", bytes_base64: png } } },
    { ...scope, shortcut: { kind: "drop", drop_ref: id("e") } },
  ]);
});
