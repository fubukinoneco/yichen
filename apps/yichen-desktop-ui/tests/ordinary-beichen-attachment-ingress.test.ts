import assert from "node:assert/strict";
import test from "node:test";
import type {
  ActivityContextEnvelope,
  BeichenConversationAttachment,
  CommandEnvelope,
  SystemFilePickerRequest,
  SystemFilePickerSelection,
} from "../../../.tmp/yichen-contracts/index.js";
import { discardOwnedAiDraftAttachment } from "../src/ai/ai-attachment-actions.js";
import { aiFloatingReducer, initialAiFloatingState } from "../src/ai/ai-floating-state.js";
import { beichenRuntime } from "../src/platform/beichen-runtime.js";
import { clipboardImageFromPaste } from "../src/platform/conversation-attachment-ingress.js";
import { registerDroppedSystemFiles, selectSystemFiles } from "../src/tools/system-file-picker.js";

test("ordinary Beichen sends picker, drop, and clipboard handles, then discards only the next pasted draft", async (t) => {
  const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aUTcAAAAASUVORK5CYII=";
  const bytes = Buffer.from(png, "base64");
  const sessionId = "beichen-ordinary-fixture-session";
  const requestId = "fixture-ordinary-attachment-send";
  const pickPath = "C:\\fixture\\selected.jpg";
  const dropPath = "C:\\fixture\\dropped.png";
  const picker: SystemFilePickerRequest = {
    request_id: "fixture-select", mode: "files", multiple: true, recursive: false, title: null,
    filters: [], purpose: "ai.conversation_attachment",
  };
  const dropPicker = { ...picker, request_id: "fixture-drop" };
  const selected = (request: SystemFilePickerRequest, itemRef: string, displayName: string): SystemFilePickerSelection => ({
    request_id: request.request_id, status: "selected", selection_id: `selection-${itemRef}`,
    items: [{ item_ref: itemRef, kind: "file", display_name: displayName }], expires_at_unix_ms: null,
  });
  const pickSelection = selected(picker, "item-pick", "selected.jpg");
  const dropSelection = selected(dropPicker, "item-drop", "dropped.png");
  const receipt = (id: string, name: string, mime: string, size: number): BeichenConversationAttachment => ({
    attachment_id: `att_${id.repeat(32)}`, transfer_id: `transfer-${id}`,
    display_name: name, media_kind: "image", mime_type: mime,
    size_bytes: size, temporary: true, capabilities: [],
  });
  const picked = receipt("a", "selected.jpg", "image/jpeg", 669);
  const dropped = receipt("b", "dropped.png", "image/png", 77);
  const pasted = receipt("c", "clipboard.png", "image/png", bytes.length);
  const nextPaste = receipt("d", "clipboard.png", "image/png", bytes.length);
  const text = "Synthetic ordinary Beichen";
  const activityContext: ActivityContextEnvelope = {
    projection: { schema_version: 1, surface: { kind: "desktop", surface_id: "fixture-panel", title: "Fixture" },
                  workspace: null, selection: null, component: null, available_capabilities: [], fields: [] },
    authorized_objects: [],
  };

  const steps = [
    { native: "system_file_picker_register", command: "system_file_picker.register",
      payload: { request: picker, selected_paths: [pickPath], component_scope: null }, response: pickSelection },
    { native: "beichen_conversation_attachment_stage", command: "beichen.conversation_attachment_stage",
      payload: { item_refs: ["item-pick"], session_id: sessionId }, response: { attachments: [picked] } },
    { native: "system_file_picker_register", command: "system_file_picker.register",
      payload: { request: dropPicker, selected_paths: [dropPath], component_scope: null }, response: dropSelection },
    { native: "beichen_conversation_attachment_stage", command: "beichen.conversation_attachment_stage",
      payload: { item_refs: ["item-drop"], session_id: sessionId }, response: { attachments: [dropped] } },
    { native: "conversation_clipboard_image_prepare", command: "conversation.clipboard_image.prepare",
      payload: { destination: { kind: "beichen", session_id: sessionId },
                 image: { mime_type: "image/png", bytes_base64: png } }, response: { kind: "beichen", attachment: pasted } },
    { native: "beichen_conversation_send", command: "beichen.conversation_send",
      payload: { request_id: requestId, session_id: sessionId, text, attachments: [picked, dropped, pasted],
                 context_text: "", context_attachments: [], activity_context: activityContext,
                 speech_input: false, speech_output: false, speech_voice_id: null }, response: { request_id: requestId } },
    { native: "conversation_clipboard_image_prepare", command: "conversation.clipboard_image.prepare",
      payload: { destination: { kind: "beichen", session_id: sessionId },
                 image: { mime_type: "image/png", bytes_base64: png } }, response: { kind: "beichen", attachment: nextPaste } },
    { native: "beichen_conversation_attachment_discard", command: "beichen.conversation_attachment_discard",
      payload: { attachment_id: nextPaste.attachment_id }, response: { attachment_id: nextPaste.attachment_id } },
  ];
  let call = 0;
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  t.after(() => {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
  });
  Object.defineProperty(globalThis, "window", { configurable: true, value: {
    __TAURI_INTERNALS__: { invoke: async (native: string, { request }: { request: CommandEnvelope<unknown> }) => {
      const expected = steps[call++];
      assert.ok(expected, `unexpected native command ${native}`);
      assert.equal(native, expected.native);
      assert.equal(request.command, expected.command);
      assert.deepEqual(request.payload, expected.payload);
      return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
               outcome: { status: "succeeded", data: expected.response } };
    } },
  } });

  const selection = await selectSystemFiles(picker, async () => [pickPath]);
  const [first] = await beichenRuntime.stageAttachments(selection.items.map((item) => item.item_ref), sessionId);
  const drop = await registerDroppedSystemFiles(dropPicker, [dropPath]);
  const [second] = await beichenRuntime.stageAttachments(drop.items.map((item) => item.item_ref), sessionId);
  assert.ok(first && second);
  const clipboard = new File([bytes], "synthetic.png", { type: "image/png" });
  const paste = { isTrusted: true, clipboardData: { files: [clipboard], items: [] } } as unknown as ClipboardEvent;
  assert.equal(clipboardImageFromPaste({ ...paste, isTrusted: false } as ClipboardEvent), null);
  const image = clipboardImageFromPaste(paste);
  assert.ok(image);
  assert.equal(image, clipboard);
  const third = await beichenRuntime.stagePastedImage(image, sessionId);
  assert.deepEqual(await beichenRuntime.send(requestId, sessionId, text, [first, second, third], activityContext),
                   { request_id: requestId });
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started", requestId, sessionId, text, attachments: [first, second, third],
  });
  state = aiFloatingReducer(state, {
    type: "ai.conversation_update",
    update: { request_id: requestId, sidecar_sequence: 1, kind: "started", text: null, code: null, attachment: null, progress: null },
  });
  const nextAttachment = await beichenRuntime.stagePastedImage(image, sessionId);
  state = aiFloatingReducer(state, { type: "ai.attachments_staged", attachments: [nextAttachment] });
  assert.equal(await discardOwnedAiDraftAttachment(beichenRuntime, state, third), null);
  const discard = await discardOwnedAiDraftAttachment(beichenRuntime, state, nextAttachment);
  assert.ok(discard);
  state = aiFloatingReducer(state, discard);
  assert.equal(state.activeRequestId, requestId);
  assert.deepEqual(state.pendingAttachments, []);
  assert.deepEqual(state.messages[0]?.attachments, [first, second, third]);
  assert.equal(call, steps.length);
});
