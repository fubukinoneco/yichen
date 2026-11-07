import assert from "node:assert/strict";
import test from "node:test";

import { validAttachmentPreview } from "../src/ai/ai-attachment-preview.js";

const attachment = {
  attachmentId: "att_0123456789abcdef0123456789abcdef",
  mediaKind: "image" as const,
  sizeBytes: 128,
};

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
