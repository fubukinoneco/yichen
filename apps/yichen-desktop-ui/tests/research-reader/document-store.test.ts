import assert from "node:assert/strict";
import test from "node:test";
import { createUserDataDocumentStore, USER_DATA_DOCUMENT_CHUNK_BYTES, userDataDocumentSha256 } from "../../src/tools/component-user-data/document-store.js";
import { memoryFiles } from "./test-ports.js";

const bytes = (value: string) => new TextEncoder().encode(value);

test("raw UTF-8 chunks stay below native file and numeric-array IPC budgets and reopen exactly", async () => {
  const memory = memoryFiles(); const store = createUserDataDocumentStore(memory.port);
  const source = bytes("证据和进度\n".repeat(45_000));
  await store.save(0, source);
  assert.ok(memory.writes.filter(write => write.path.startsWith("chunks/")).length > 1);
  for (const [path, value] of memory.files) {
    assert.ok(value.byteLength <= 240 * 1024, path);
    assert.ok(bytes(JSON.stringify({ bytes: Array.from(value) })).byteLength < 1024 * 1024);
  }
  assert.deepEqual((await createUserDataDocumentStore(memory.port).load()).bytes, source);
});

test("head write failure preserves the prior committed bytes and a retry uses the same revision", async () => {
  const memory = memoryFiles(); const store = createUserDataDocumentStore(memory.port);
  await store.save(0, bytes("first"));
  memory.beforeWrite(async path => { if (path === "head-1.json") throw new Error("disk.full"); });
  await assert.rejects(store.save(1, bytes("second")), /disk.full/);
  assert.deepEqual((await createUserDataDocumentStore(memory.port).load()).bytes, bytes("first"));
  memory.beforeWrite(null); assert.equal((await store.save(1, bytes("second"))).revision, 2);
});

test("stale or concurrent writers fail instead of overwriting another accepted revision", async () => {
  const memory = memoryFiles(); const store = createUserDataDocumentStore(memory.port);
  const first = store.save(0, bytes("first")), second = store.save(0, bytes("different"));
  assert.equal((await first).revision, 1);
  await assert.rejects(second, /revision_conflict/);
  assert.equal((await store.save(0, bytes("first"))).revision, 1, "Lost-response reconciliation is idempotent");
});

test("corrupt heads recover read-only, unknown versions refuse, and reused corrupt chunks never get a new head", async () => {
  const memory = memoryFiles(); const store = createUserDataDocumentStore(memory.port);
  await store.save(0, bytes("first")); await store.save(1, bytes("second"));
  const head = memory.files.get("head-1.json")!;
  memory.files.set("head-1.json", bytes("partial"));
  const recovered = await store.load();
  assert.equal(recovered.recovered, true); assert.deepEqual(recovered.bytes, bytes("first"));
  await assert.rejects(store.save(1, bytes("third")), /recovery_required/);
  memory.files.set("head-1.json", bytes(JSON.stringify({ format: "yichen-user-data-document", version: 2 })));
  await assert.rejects(store.load(), /version_unsupported/);
  memory.files.set("head-1.json", head);
  const digest = await userDataDocumentSha256(bytes("second")); memory.files.set(`chunks/${digest}.bin`, bytes("damage"));
  await assert.rejects(store.save(2, bytes("second")), /chunk_corrupt/);
  assert.equal(JSON.parse(new TextDecoder().decode(memory.files.get("head-1.json"))).revision, 2);
});

test("bounded garbage collection retains both committed generations and leaves non-owned files untouched", async () => {
  const memory = memoryFiles(); const store = createUserDataDocumentStore(memory.port);
  const retained = bytes("B".repeat(USER_DATA_DOCUMENT_CHUNK_BYTES + 3));
  await store.save(0, bytes("A")); await store.save(1, retained);
  memory.files.set("chunks/do-not-delete.txt", bytes("unrelated"));
  memory.files.set("other-instance/head-0.json", bytes("unrelated"));
  await store.save(2, bytes("C"));
  assert.ok(memory.files.has(`chunks/${await userDataDocumentSha256(retained.slice(0, USER_DATA_DOCUMENT_CHUNK_BYTES))}.bin`));
  assert.ok(memory.files.has("chunks/do-not-delete.txt")); assert.ok(memory.files.has("other-instance/head-0.json"));
  assert.deepEqual((await store.load()).bytes, bytes("C"));
});
