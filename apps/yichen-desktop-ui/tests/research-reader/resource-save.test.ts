import assert from "node:assert/strict";
import test from "node:test";
import { createHash } from "node:crypto";
import { saveReadingPackage } from "../../../../components/system/yichen.research_reader/frontend/host-ports.js";
import { MAX_PACKAGE_BYTES } from "../../../../components/system/yichen.research_reader/frontend/limits.js";

test("explicit education export uses the shared resource save method and exact UTF-8 bytes", async () => {
  const text = JSON.stringify({ evidence: "原文与进度" }); let calls = 0;
  const saved = await saveReadingPackage({ saveResourceFile: async request => {
    calls++; assert.equal(request.suggested_name, "reading-session.json"); assert.equal(request.format, "json"); assert.equal(request.mime_type, "application/json");
    const bytes = Uint8Array.from(request.bytes); assert.equal(new TextDecoder().decode(bytes), text);
    const sha256 = createHash("sha256").update(bytes).digest("hex");
    return { file: { status: "saved", display_name: "reading-session.json", size_bytes: bytes.byteLength, failure: null, message_key: "system_file_picker.resource_file.saved" }, relative_path: `resource-data/test-person/yichen.research_reader/${sha256}/reading-session.json`, sha256 };
  } }, text);
  assert.equal(calls, 1); assert.ok(saved); assert.match(saved.relativePath, /^resource-data\/test-person\/yichen\.research_reader\/[0-9a-f]{64}\/reading-session\.json$/u);
});

test("resource save failures and effect-unknown outcomes propagate once, without choosing another destination or retrying", async () => {
  for (const message of ["file_picker.resource_file_conflict", "file_picker.resource_save_effect_uncertain"]) {
    let calls = 0; await assert.rejects(saveReadingPackage({ saveResourceFile: async () => { calls++; throw new Error(message); } }, "{}"), error => error instanceof Error && error.message === message);
    assert.equal(calls, 1);
  }
});

test("oversized export is rejected before native save and malformed saved results never become success", async () => {
  let calls = 0;
  const picker = { saveResourceFile: async () => { calls++; return { file: { status: "saved" as const, display_name: "reading-session.json", size_bytes: 999, failure: null, message_key: "synthetic" }, relative_path: "resource-data/synthetic", sha256: "a".repeat(64) }; } };
  await assert.rejects(saveReadingPackage(picker, "x".repeat(MAX_PACKAGE_BYTES + 1)), /too_large/); assert.equal(calls, 0);
  await assert.rejects(saveReadingPackage(picker, "{}"), /invalid_receipt/); assert.equal(calls, 1);
});
