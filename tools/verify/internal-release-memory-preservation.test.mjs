import assert from "node:assert/strict";
import test from "node:test";
import { assertFormalMemoryPreserved } from "./internal-release-owner-readback.mjs";

const before = { record_id: "owned-fixture", content_preview: "Original memory", modified_at: "2026-11-03T00:00:00Z" };
const readOnly = { allowed_actions: [], denied_actions: {}, schema_version: 1 };

test("memory preservation permits only the exact new read-only projection metadata", () => {
  const after = { ...before, mutation_capabilities: structuredClone(readOnly) };
  assert.deepEqual(assertFormalMemoryPreserved(before, before), { read_only_capabilities_added: false });
  assert.deepEqual(assertFormalMemoryPreserved(before, after), { read_only_capabilities_added: true });
  assert.deepEqual(assertFormalMemoryPreserved(after, structuredClone(after)), { read_only_capabilities_added: false });
  assert.deepEqual(after.mutation_capabilities, readOnly);
  assert.equal(Object.hasOwn(before, "mutation_capabilities"), false);
});

test("memory content, identity, missing fields and unknown additions remain strict", () => {
  for (const after of [
    { ...before, content_preview: "Changed" },
    { ...before, record_id: "other" },
    { record_id: before.record_id, content_preview: before.content_preview },
    { ...before, unknown_metadata: {} },
    { ...before, mutation_capabilities: readOnly, content_preview: "Changed" },
  ]) assert.throws(() => assertFormalMemoryPreserved(before, after), /formal_memory_projection_changed/);
  assert.throws(() => assertFormalMemoryPreserved({ ...before, mutation_capabilities: readOnly }, before),
    /formal_memory_projection_changed/);
});

test("writable or unrecognized permission metadata never passes preservation", () => {
  for (const capabilities of [null, [], {}, { ...readOnly, allowed_actions: ["delete"] },
    { ...readOnly, schema_version: 2 }, { ...readOnly, denied_actions: { update: "denied" } },
    { ...readOnly, extra: true }]) {
    const altered = { ...before, mutation_capabilities: capabilities };
    assert.throws(() => assertFormalMemoryPreserved(before, altered), /formal_memory_read_only_capabilities_changed/);
    assert.throws(() => assertFormalMemoryPreserved(altered, altered), /formal_memory_read_only_capabilities_changed/);
  }
  for (const invalid of [null, [], "memory"]) assert.throws(() => assertFormalMemoryPreserved(before, invalid),
    /formal_memory_projection_invalid/);
});
