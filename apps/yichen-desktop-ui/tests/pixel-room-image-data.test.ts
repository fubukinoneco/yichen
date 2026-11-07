import assert from "node:assert/strict";
import test from "node:test";
import { PIXEL_ROOM_IMAGE_MAX_BYTES } from "../src/modules/pixel-room/runtime-contracts.js";
import {
  decodeWorldImageDataUrl,
  inspectWorldImageBytes,
} from "../src/modules/pixel-room/world-assets-core.js";

const PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aUTcAAAAASUVORK5CYII=";

test("inline material decoding is local and retains the image bytes and MIME type", async (context) => {
  context.mock.method(globalThis, "fetch", () => {
    throw new Error("inline images must not use network transport");
  });
  const blob = decodeWorldImageDataUrl(`data:image/png;base64,${PNG}`);
  const bytes = new Uint8Array(await blob.arrayBuffer());
  assert.deepEqual(bytes, new Uint8Array(Buffer.from(PNG, "base64")));
  assert.equal(blob.type, "image/png");
  assert.equal(inspectWorldImageBytes(bytes).mimeType, "image/png");
  for (const mime of ["image/jpeg", "image/webp"]) {
    assert.equal(decodeWorldImageDataUrl(`data:${mime};base64,YQ==`).type, mime);
  }
});

test("inline decoding refuses remote URLs, executable formats, and malformed Base64", () => {
  for (const value of [
    "https://example.invalid/image.png",
    "blob:http://localhost/image",
    "data:image/svg+xml;base64,YQ==",
    "data:text/html;base64,YQ==",
    "data:image/png;base64,Y===",
    "data:image/png;base64,Y",
    "data:image/png;base64,%59Q==",
  ]) {
    assert.throws(() => decodeWorldImageDataUrl(value), { code: "unsupported_image" });
  }
  assert.throws(() => decodeWorldImageDataUrl("data:image/png;base64,"), { code: "asset_empty" });
});

test("inline decoding bounds encoded input before allocation and decoded bytes afterward", () => {
  const encodedLimit = Math.ceil(PIXEL_ROOM_IMAGE_MAX_BYTES / 3) * 4;
  assert.throws(
    () => decodeWorldImageDataUrl(`data:image/png;base64,${"A".repeat(encodedLimit + 64)}`),
    { code: "asset_too_large" },
  );
  assert.throws(
    () => decodeWorldImageDataUrl(`data:image/png;base64,${"A".repeat(encodedLimit)}`),
    { code: "asset_too_large" },
  );
});
