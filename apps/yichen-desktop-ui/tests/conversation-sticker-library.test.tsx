import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type {
  BeichenConversationAttachment,
  ServerConversationMessage,
  SystemFilePickerRequest,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  aiFloatingReducer,
  initialAiFloatingState,
  messageText,
} from "../src/ai/ai-floating-state.js";
import { ConversationThreadAuthority } from "../src/modules/conversation/conversation-authority.js";
import {
  ConversationStickerManager,
  ConversationStickerPicker,
} from "../src/modules/conversation/conversation-sticker-picker.js";
import {
  canonicalConversationJson,
  composeHumanConversationContent,
  conversationContentLegacyBody,
  isConversationAttachmentMetadata,
  isConversationContent,
  type ConversationContentAttachmentV1,
} from "../src/platform/conversation-content.js";
import {
  createConversationStickerRuntime,
  normalizeConversationStickerTags,
  readConversationStickerItem,
  readConversationStickerQuery,
  readConversationStickerStage,
} from "../src/platform/conversation-sticker-runtime.js";
import type { invokeDesktopCommand } from "../src/platform/ipc-client.js";

const item = {
  id: "sticker-internal-id",
  tags: ["\u8d5e\u540c", "hello"],
  small: {
    mime_type: "image/gif",
    size_bytes: 123,
    width: 120,
    height: 100,
    animated: true,
  },
  small_error: null,
};
const attachment: ConversationContentAttachmentV1 = {
  media_ref: {
    version: 1,
    media_id: "a".repeat(32),
    sha256: "b".repeat(64),
    byte_length: 123,
    mime_type: "image/gif",
    width: 120,
    height: 100,
    animated: true,
  },
  display_name: "sticker.gif",
  metadata: { sticker: { id: item.id, tags: [...item.tags] } },
};
const wire: BeichenConversationAttachment = {
  attachment_id: "attachment-sticker",
  transfer_id: "transfer-sticker",
  display_name: attachment.display_name,
  media_kind: "image",
  mime_type: "image/gif",
  size_bytes: 123,
  temporary: false,
  capabilities: ["preview"],
  metadata: attachment.metadata,
};
const staged = { attachment: wire, content_attachment: attachment };

test("Human sticker metadata is exclusive, trimmed and small; legacy text retains every meaning tag", () => {
  const content = composeHumanConversationContent("", [attachment]);
  assert.deepEqual(
    content.parts.map((part) => part.kind),
    ["attachment"],
  );
  assert.equal(
    conversationContentLegacyBody(content),
    "[\u8868\u60c5\u5305\uff1a\u8d5e\u540c\uff1bhello]",
  );
  const allTags = Array.from({ length: 64 }, (_, index) => `tag-${index}`);
  const full = composeHumanConversationContent("", [
    { ...attachment, metadata: { sticker: { id: item.id, tags: allTags } } },
  ]);
  assert.equal(
    conversationContentLegacyBody(full),
    `[\u8868\u60c5\u5305\uff1a${allTags.join("\uff1b")}]`,
  );
  assert.equal(
    isConversationAttachmentMetadata({
      sticker: { id: item.id, tags: allTags },
    }),
    true,
  );
  for (const tags of [
    [],
    ["duplicate", "duplicate"],
    [" untrimmed"],
    ["x".repeat(33)],
    [...allTags, "tag-64"],
  ])
    assert.equal(
      isConversationAttachmentMetadata({ sticker: { id: item.id, tags } }),
      false,
    );
  assert.equal(
    isConversationAttachmentMetadata({
      sticker: { ...attachment.metadata.sticker, name: "not-a-field" },
    }),
    false,
  );
  assert.equal(
    isConversationAttachmentMetadata({
      ...attachment.metadata,
      meme: { id: "ai", category: "happy", tags: [], variant: "small" },
    }),
    false,
  );
  assert.equal(
    isConversationContent({
      ...content,
      parts: [
        {
          ...content.parts[0],
          attachment: {
            ...attachment,
            media_ref: { ...attachment.media_ref, width: 321 },
          },
        },
      ],
    }),
    false,
  );
  assert.deepEqual(
    normalizeConversationStickerTags([" hello ", "\u8d5e\u540c", "hello"]),
    ["hello", "\u8d5e\u540c"],
  );
});

test("the independent library accepts no name/category/variant and exposes a missing small explicitly", () => {
  assert.deepEqual(
    readConversationStickerQuery({ total: 1, items: [item] }).items,
    [item],
  );
  assert.equal(
    readConversationStickerItem({
      ...item,
      small: null,
      small_error: "conversation.sticker.small_unavailable",
    }).small,
    null,
  );
  for (const extra of [
    { name: "name" },
    { category: "category" },
    { variant: "original" },
  ])
    assert.throws(() => readConversationStickerItem({ ...item, ...extra }));
  assert.throws(() =>
    readConversationStickerQuery({ total: 2, items: [item, item] }),
  );
  assert.throws(() =>
    readConversationStickerItem({
      ...item,
      small: { ...item.small, width: 321 },
    }),
  );
  assert.throws(() =>
    readConversationStickerItem({
      ...item,
      small: { ...item.small, local_path: "I:/private.gif" },
    }),
  );
});

test("stage binds the selected ID, exact trusted metadata and standard attachment descriptor", () => {
  const result = readConversationStickerStage(staged, item.id);
  assert.deepEqual(result.contentAttachment, attachment);
  assert.deepEqual(result.attachment.metadata, attachment.metadata);
  assert.throws(() => readConversationStickerStage(staged, "another-id"));
  for (const changed of [
    { size_bytes: 124 },
    { mime_type: "image/png" },
    { temporary: true },
    { metadata: {} },
    { display_name: "changed.gif" },
    { capabilities: [] },
  ])
    assert.throws(() =>
      readConversationStickerStage(
        { ...staged, attachment: { ...wire, ...changed } },
        item.id,
      ),
    );
  assert.throws(() =>
    readConversationStickerStage(
      {
        ...staged,
        content_attachment: { ...attachment, local_path: "I:/private.gif" },
      },
      item.id,
    ),
  );
});

type Call = Readonly<{ command: string; protocol: string; payload: unknown }>;
function invoker(
  handler: (call: Call) => unknown | Promise<unknown>,
): typeof invokeDesktopCommand {
  return async <Request, Response>(
    command: string,
    protocol: string,
    payload: Request,
  ) => (await handler({ command, protocol, payload })) as Response;
}

test("query/update/delete/stage/preview use only the six frozen local sticker IPCs", async () => {
  const calls: Call[] = [];
  const preview = {
    preview_id: "preview-sticker",
    url: "http://yichen-attachment.localhost/preview-sticker",
    mime_type: "image/gif",
    size_bytes: 123,
    attachment_id: wire.attachment_id,
  };
  const runtime = createConversationStickerRuntime(
    invoker((call) => {
      calls.push(call);
      if (call.command === "conversation_sticker_query")
        return { total: 1, items: [item] };
      if (call.command === "conversation_sticker_update") return item;
      if (call.command === "conversation_sticker_delete")
        return { deleted: true };
      if (call.command === "conversation_sticker_preview_open") return preview;
      if (call.command === "conversation_sticker_stage") return staged;
      if (call.command === "beichen_conversation_attachment_preview_release")
        return {};
      throw new Error("Unexpected native command");
    }),
  );
  await runtime.query("hello", 30);
  await runtime.update(item.id, [" hello ", "hello"]);
  await runtime.delete(item.id);
  assert.deepEqual(await runtime.preview(item.id), preview);
  assert.deepEqual(
    (await runtime.stage(item.id)).contentAttachment,
    attachment,
  );
  await runtime.release(preview);
  assert.deepEqual(
    calls.map((call) => call.protocol),
    [
      "conversation.sticker_query",
      "conversation.sticker_update",
      "conversation.sticker_delete",
      "conversation.sticker_preview_open",
      "conversation.sticker_stage",
      "beichen.conversation_attachment_preview_release",
    ],
  );
  assert.deepEqual(calls[0]?.payload, {
    query: "hello",
    limit: 30,
    offset: 30,
  });
  assert.deepEqual(calls[1]?.payload, { id: item.id, tags: ["hello"] });
  assert.deepEqual(calls[3]?.payload, { id: item.id });
  assert.deepEqual(calls[4]?.payload, { id: item.id });
  assert.deepEqual(calls[5]?.payload, { preview_id: preview.preview_id });
});

test("import forwards only a managed item_ref and normalized tags then releases picker references", async () => {
  const calls: Call[] = [];
  const released: string[][] = [];
  const runtime = createConversationStickerRuntime(
    invoker((call) => {
      calls.push(call);
      return item;
    }),
    {
      select: async (request: SystemFilePickerRequest) => {
        assert.equal(request.mode, "files");
        assert.equal(request.multiple, false);
        assert.equal(request.purpose, "conversation.sticker_import");
        assert.deepEqual(request.filters[0]?.extensions, [
          "gif",
          "jpeg",
          "jpg",
          "png",
          "webp",
        ]);
        return {
          request_id: request.request_id,
          status: "selected",
          selection_id: "selection",
          items: [
            {
              item_ref: "managed-ref",
              display_name: "source.gif",
              kind: "file",
              size_bytes: 1000,
            },
          ],
          expires_at_unix_ms: 100,
        };
      },
      release: async (refs) => {
        released.push([...refs]);
        return { released_item_refs: [...refs] };
      },
    },
  );
  await runtime.import([" \u8d5e\u540c ", "hello", "hello"]);
  assert.deepEqual(calls, [
    {
      command: "conversation_sticker_import",
      protocol: "conversation.sticker_import",
      payload: { item_ref: "managed-ref", tags: item.tags },
    },
  ]);
  assert.deepEqual(released, [["managed-ref"]]);
});

test("cancelled imports do not call native import; failed imports still release their exact picker reference", async () => {
  let nativeCalls = 0;
  const released: string[][] = [];
  const invoke = invoker(() => {
    nativeCalls += 1;
    throw new Error("codec unavailable");
  });
  const cancelled = createConversationStickerRuntime(invoke, {
    select: async (request) => ({
      request_id: request.request_id,
      status: "cancelled",
      selection_id: null,
      items: [],
      expires_at_unix_ms: null,
    }),
    release: async (refs) => ({ released_item_refs: [...refs] }),
  });
  assert.equal(await cancelled.import(item.tags), null);
  assert.equal(nativeCalls, 0);
  const failed = createConversationStickerRuntime(invoke, {
    select: async (request) => ({
      request_id: request.request_id,
      status: "selected",
      selection_id: "selection",
      items: [{ item_ref: "managed-ref", display_name: "x.gif", kind: "file" }],
      expires_at_unix_ms: 100,
    }),
    release: async (refs) => {
      released.push([...refs]);
      return { released_item_refs: [...refs] };
    },
  });
  await assert.rejects(failed.import(item.tags));
  assert.equal(nativeCalls, 1);
  assert.deepEqual(released, [["managed-ref"]]);
});

test("an uncorrelated or directory picker result cannot become a sticker import", async () => {
  let invoked = false;
  const released: string[][] = [];
  for (const kind of ["file", "directory"] as const) {
    const runtime = createConversationStickerRuntime(
      invoker(() => {
        invoked = true;
        return item;
      }),
      {
        select: async () => ({
          request_id: "different-request",
          status: "selected",
          selection_id: "selection",
          items: [{ item_ref: `ref-${kind}`, display_name: "x", kind }],
          expires_at_unix_ms: 100,
        }),
        release: async (refs) => {
          released.push([...refs]);
          return { released_item_refs: [...refs] };
        },
      },
    );
    await assert.rejects(runtime.import(item.tags));
  }
  assert.equal(invoked, false);
  assert.deepEqual(released, [["ref-file"], ["ref-directory"]]);
});

test("a sticker publication uses the original composer lease without consuming text, reply or ordinary attachments", () => {
  const authority = new ConversationThreadAuthority();
  const reply = { message_id: "reply-original" } as ServerConversationMessage;
  authority.setDraft("Unsent text");
  authority.setReplyingTo(reply);
  authority.addAttachment({ ...attachment, metadata: {} });
  const before = authority.snapshot();
  const content = composeHumanConversationContent("", [attachment]);
  const signature = canonicalConversationJson([
    "workspace",
    "current-target",
    content,
  ]);
  const first = authority.beginSend()!;
  const key = first.keyFor(signature);
  authority.finishMutation(false);
  authority.setDraft("Newer unsent text");
  const retry = authority.beginSend()!;
  assert.equal(retry.keyFor(signature), key);
  authority.finishMutation(true);
  assert.equal(authority.snapshot().draft, "Newer unsent text");
  assert.equal(authority.snapshot().replyingTo, reply);
  assert.deepEqual(authority.snapshot().attachments, before.attachments);
  assert.equal(authority.snapshot().sending, false);
  assert.equal(
    conversationContentLegacyBody(content).includes("Unsent text"),
    false,
  );
});

test("native standalone sticker submission preserves the composer on admission, rejection and newer edits", () => {
  const selected = readConversationStickerStage(staged, item.id);
  const original = {
    ...initialAiFloatingState,
    draft: "Unsent text",
    pendingAttachments: [selected.attachment],
  };
  let state = aiFloatingReducer(original, {
    type: "ai.request_started",
    requestId: "sticker",
    sessionId: "session",
    text: conversationContentLegacyBody(
      composeHumanConversationContent("", [attachment]),
    ),
    attachments: [selected.attachment],
    preserveComposer: true,
  });
  assert.equal(state.draft, original.draft);
  assert.deepEqual(state.pendingAttachments, original.pendingAttachments);
  assert.equal(
    messageText(state.messages[0]!),
    "[\u8868\u60c5\u5305\uff1a\u8d5e\u540c\uff1bhello]",
  );
  state = aiFloatingReducer(state, {
    type: "ai.draft_changed",
    value: "Newer unsent text",
  });
  state = aiFloatingReducer(state, {
    type: "ai.request_submit_failed",
    requestId: "sticker",
    code: "beichen.request_failed",
    preserveComposer: true,
  });
  assert.equal(state.draft, "Newer unsent text");
  assert.deepEqual(state.pendingAttachments, original.pendingAttachments);
  const ordinary = aiFloatingReducer(original, {
    type: "ai.request_started",
    requestId: "text",
    sessionId: "session",
    text: original.draft,
    attachments: original.pendingAttachments,
  });
  assert.equal(ordinary.draft, "");
  assert.deepEqual(ordinary.pendingAttachments, []);
});

test("the framework sticker manager mounts inline with only library management capabilities", () => {
  const html = renderToStaticMarkup(
    <ConversationStickerManager
      scopeKey="settings:person"
      runtime={{
        query: async () => ({ total: 1, items: [item] }),
        import: async () => item,
        update: async () => item,
        delete: async () => {},
        preview: async () => {
          throw new Error("No preview is opened during static rendering");
        },
        release: async () => {},
      }}
    />,
  );
  assert.match(
    html,
    /class="conversation-sticker-picker conversation-sticker-picker--manager(?: [^"]*)?"/u,
  );
  assert.match(
    html,
    /role="region" aria-label="\u5bf9\u8bdd\u7528\u8868\u60c5\u5e93"/u,
  );
  assert.match(html, /aria-label="\u5bfc\u5165\u8868\u60c5\u5305"/u);
  assert.match(html, /aria-label="\u641c\u7d22\u542b\u4e49\u6807\u7b7e"/u);
  assert.doesNotMatch(
    html,
    /aria-haspopup|role="dialog"|\u53d1\u9001\u8868\u60c5\u5305|\u7ba1\u7406\u8868\u60c5\u5305|\u5173\u95ed\u8868\u60c5\u5305/u,
  );
});

test("the independent library stays reachable for management when the current receiver cannot send media", () => {
  const html = renderToStaticMarkup(
    <ConversationStickerPicker
      scopeKey="workspace:current-target"
      disabled
      onSelect={() => {
        throw new Error("should not send");
      }}
    />,
  );
  assert.match(html, /aria-label="\u8868\u60c5\u5305"/u);
  assert.equal(html.includes("disabled="), false);
  const runtimeSource = readFileSync(
    "apps/yichen-desktop-ui/src/platform/conversation-sticker-runtime.ts",
    "utf8",
  );
  const pickerSource = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-sticker-picker.tsx",
    "utf8",
  );
  assert.doesNotMatch(
    runtimeSource + pickerSource,
    /beichen_conversation_meme_|meme_library\.|variant:|item\.name|item\.category/u,
  );
  const framework = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/remote-beichen-conversation.tsx",
    "utf8",
  );
  assert.doesNotMatch(framework, /ConversationStickerPicker/u);
});
