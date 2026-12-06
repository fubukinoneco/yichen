import assert from "node:assert/strict";
import test from "node:test";

import {
  discardPendingAiAttachment,
  saveReceivedAiAttachment,
} from "../src/ai/ai-attachment-actions.js";
import type { AiConversationAttachment } from "../src/ai/ai-floating-state.js";

const attachment: AiConversationAttachment = {
  attachmentId: "attachment-01",
  transferId: "transfer-01",
  displayName: "report.pdf",
  mediaKind: "file",
  mimeType: "application/pdf",
  sizeBytes: 4096,
  temporary: true,
  capabilities: ["save_as"],
};

test("pending attachment removal discards the cached file before removing UI state", async () => {
  const discarded: string[] = [];
  const action = await discardPendingAiAttachment(
    {
      discardAttachment: async (attachmentId) => {
        discarded.push(attachmentId);
      },
    },
    attachment,
  );

  assert.deepEqual(discarded, ["attachment-01"]);
  assert.deepEqual(action, {
    type: "ai.attachment_removed",
    attachmentId: "attachment-01",
  });
});

test("failed cache discard keeps the attachment visible and reports its own error", async () => {
  const action = await discardPendingAiAttachment(
    {
      discardAttachment: async () => {
        throw new Error("cache is busy");
      },
    },
    attachment,
  );

  assert.deepEqual(action, {
    type: "ai.attachment_discard_failed",
    code: "beichen.attachment_discard_failed",
  });
});

test("save-as failure uses the dedicated save error channel", async () => {
  const action = await saveReceivedAiAttachment(
    {
      saveAttachmentAs: async () => {
        throw new Error("dialog failed");
      },
    },
    attachment,
  );

  assert.deepEqual(action, {
    type: "ai.attachment_save_failed",
    code: "beichen.attachment_save_failed",
  });
});
