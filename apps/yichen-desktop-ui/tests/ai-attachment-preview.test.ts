import assert from "node:assert/strict";
import test from "node:test";

import { validAttachmentPreview } from "../src/ai/ai-attachment-preview.js";
import { openNativeMessageAttachmentPreview } from "../src/platform/conversation-desktop-targets.js";

const attachment = {
  attachmentId: "att_0123456789abcdef0123456789abcdef",
  mediaKind: "image" as const,
  sizeBytes: 128,
};

test("native history preview always sends the original attachment, request, and session", async () => {
  const session = {authority: "native" as const, source_workspace_id: "a".repeat(32), conversation_id: "b".repeat(32)};
  const target = {kind: "native" as const, id: attachment.attachmentId, requestId: "c".repeat(32), name: "history.png"};
  const calls: unknown[] = [];
  await assert.rejects(openNativeMessageAttachmentPreview(session, target, async (native, command, payload) => {
    calls.push([native, command, payload]);
    throw new Error("rejected by the original message owner");
  }), /rejected by the original message owner/u);
  assert.deepEqual(calls, [["beichen_conversation_message_preview_open", "beichen.conversation_message_preview_open", {
    session, attachment_id: target.id, request_id: target.requestId,
  }]]);
});

test("attachment previews accept only the controlled local media origin", () => {
  assert.equal(
    validAttachmentPreview(
      {
        preview_id: "preview-0123456789abcdef0123456789abcdef",
        url: "http://yichen-attachment.localhost/preview-0123456789abcdef0123456789abcdef",
        mime_type: "image/png",
        size_bytes: 128,
      },
      attachment,
    ),
    true,
  );
  assert.equal(
    validAttachmentPreview(
      {
        preview_id: "preview-0123456789abcdef0123456789abcdef",
        url: "https://example.com/private/path.png",
        mime_type: "image/png",
        size_bytes: 128,
      },
      attachment,
    ),
    false,
  );
  assert.equal(
    validAttachmentPreview(
      {
        preview_id: "preview-0123456789abcdef0123456789abcdef",
        url: "http://yichen-attachment.localhost/preview-another-token",
        mime_type: "image/png",
        size_bytes: 128,
      },
      attachment,
    ),
    false,
  );
});

test("attachment previews reject MIME and integrity mismatches", () => {
  assert.equal(
    validAttachmentPreview(
      {
        preview_id: "preview-0123456789abcdef0123456789abcdef",
        url: "yichen-attachment://localhost/preview-0123456789abcdef0123456789abcdef",
        mime_type: "video/mp4",
        size_bytes: 128,
      },
      attachment,
    ),
    false,
  );
  assert.equal(
    validAttachmentPreview(
      {
        preview_id: "preview-0123456789abcdef0123456789abcdef",
        url: "yichen-attachment://localhost/preview-0123456789abcdef0123456789abcdef",
        mime_type: "image/png",
        size_bytes: 127,
      },
      attachment,
    ),
    false,
  );
});
