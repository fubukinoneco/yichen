import assert from "node:assert/strict";
import test from "node:test";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import {
  componentUserDataDocumentRelativePath,
  createComponentUserDataDocumentStore,
  collectUserDataDocumentOperationGarbage as facadeCollect,
  userDataDocumentSha256 as facadeSha256,
  resolveComponentUserDataDocumentOperation,
  withComponentUserDataDocumentOperation,
} from "../src/components/component-standard-tools/component-user-data.js";
import {
  collectUserDataDocumentOperationGarbage,
  createUserDataDocumentStore,
  runUserDataDocumentStoreOperation,
  type UserDataDocumentPort,
  type UserDataDocumentStore,
  userDataDocumentSha256,
} from "../src/tools/component-user-data/document-store.js";

const bytes = (value: string) => new TextEncoder().encode(value);
function must<T>(value: T | undefined): T {
  assert.ok(value !== undefined);
  return value;
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
function memoryFiles() {
  const files = new Map<string, Uint8Array>();
  const events: string[] = [];
  let beforeWrite: ((path: string, value: Uint8Array) => Promise<void>) | null =
    null;
  let afterWrite: ((path: string, value: Uint8Array) => Promise<void>) | null =
    null;
  const port = (
    label: string,
    gate: (operation: "read" | "list" | "write" | "delete") => void = () => {},
  ): UserDataDocumentPort => ({
    async read(path) {
      gate("read");
      events.push(`${label}:read:${path}`);
      return files.get(path)?.slice() ?? null;
    },
    async atomicReplace(path, value) {
      gate("write");
      events.push(`${label}:write:${path}`);
      const content = Uint8Array.from(value);
      await beforeWrite?.(path, content);
      files.set(path, content);
      await afterWrite?.(path, content);
    },
    async list(path) {
      gate("list");
      events.push(`${label}:list:${path}`);
      return [...files]
        .filter(
          ([key]) =>
            key.startsWith(`${path}/`) &&
            !key.slice(path.length + 1).includes("/"),
        )
        .map(([key, content]) => ({
          name: key.slice(path.length + 1),
          kind: "file" as const,
          size_bytes: content.byteLength,
        }));
    },
    async delete(path) {
      gate("delete");
      events.push(`${label}:delete:${path}`);
      files.delete(path);
    },
  });
  return {
    files,
    events,
    port,
    beforeWrite: (hook: typeof beforeWrite) => {
      beforeWrite = hook;
    },
    afterWrite: (hook: typeof afterWrite) => {
      afterWrite = hook;
    },
  };
}

test("sealed save/read/receipt holds the original queue until the complete owner operation returns", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  await store.save(0, bytes("original"));
  memory.events.length = 0;
  const readback = deferred<void>(),
    finishReceipt = deferred<void>();
  const granted = memory.port("owner");
  const held = runUserDataDocumentStoreOperation(
    store,
    granted,
    async (operation) => {
      const saved = await operation.save(1, bytes("accepted-with-ledger"));
      const actual = await operation.load();
      assert.equal(actual.revision, saved.revision);
      assert.deepEqual(actual.bytes, bytes("accepted-with-ledger"));
      readback.resolve();
      await finishReceipt.promise;
      await granted.atomicReplace(
        "handoff-fixture.json",
        Array.from(bytes("confirmed receipt")),
      );
      assert.deepEqual(
        await granted.read("handoff-fixture.json"),
        bytes("confirmed receipt"),
      );
      return actual;
    },
  );
  await readback.promise;
  let uiFinished = false;
  const uiSave = store.save(2, bytes("subsequent UI edit")).then((value) => {
    uiFinished = true;
    return value;
  });
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(uiFinished, false);
  assert.ok(memory.events.every((event) => event.startsWith("owner:")));
  finishReceipt.resolve();
  assert.equal((await held).revision, 2);
  assert.equal((await uiSave).revision, 3);
  const receipt = memory.events.indexOf("owner:read:handoff-fixture.json");
  const uiStart = memory.events.findIndex((event) => event.startsWith("ui:"));
  assert.ok(receipt >= 0 && uiStart > receipt);
  assert.deepEqual((await store.load()).bytes, bytes("subsequent UI edit"));
});

test("ordinary and sealed writes share revisions, conflicts and same-content lost-response reconciliation", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  const ordinary = store.save(0, bytes("first"));
  const stale = runUserDataDocumentStoreOperation(
    store,
    memory.port("owner"),
    (operation) => operation.save(0, bytes("other")),
  );
  assert.equal((await ordinary).revision, 1);
  await assert.rejects(stale, /revision_conflict/);
  const reconciled = await runUserDataDocumentStoreOperation(
    store,
    memory.port("owner"),
    async (operation) => {
      const saved = await operation.save(0, bytes("first"));
      assert.equal(saved.revision, 1);
      return operation.load();
    },
  );
  assert.equal(reconciled.revision, 1);
  assert.deepEqual(reconciled.bytes, bytes("first"));
});

test("per-operation ports do not replace the normal port or bleed into their queued sibling", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  await runUserDataDocumentStoreOperation(
    store,
    memory.port("execution"),
    (operation) => operation.save(0, bytes("execution result")),
  );
  assert.ok(memory.events.every((event) => event.startsWith("execution:")));
  memory.events.length = 0;
  await runUserDataDocumentStoreOperation(
    store,
    memory.port("delivery"),
    async (operation) => {
      assert.deepEqual(
        (await operation.load()).bytes,
        bytes("execution result"),
      );
      await operation.save(1, bytes("accepted result"));
    },
  );
  assert.ok(memory.events.every((event) => event.startsWith("delivery:")));
  memory.events.length = 0;
  assert.deepEqual((await store.load()).bytes, bytes("accepted result"));
  assert.ok(memory.events.every((event) => event.startsWith("ui:")));
});

test("one callback serializes concurrent local operations and snapshots save input immediately", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  await runUserDataDocumentStoreOperation(
    store,
    memory.port("owner"),
    async (operation) => {
      const input = bytes("original immutable input");
      const first = operation.save(0, input),
        loaded = operation.load(),
        second = operation.save(1, bytes("second"));
      input.fill(0);
      assert.equal((await first).revision, 1);
      assert.deepEqual((await loaded).bytes, bytes("original immutable input"));
      assert.equal((await second).revision, 2);
    },
  );
  assert.deepEqual((await store.load()).bytes, bytes("second"));
});

test("escaped operation is closed after the callback and cannot become another store runner", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  const escaped = await runUserDataDocumentStoreOperation(
    store,
    memory.port("owner"),
    async (operation) => operation,
  );
  await assert.rejects(escaped.load(), /operation_closed/);
  await assert.rejects(
    escaped.save(0, bytes("late mutation")),
    /operation_closed/,
  );
  await assert.rejects(
    runUserDataDocumentStoreOperation(
      escaped,
      memory.port("other"),
      async () => null,
    ),
    /owner_required/,
  );
  assert.equal(memory.files.size, 0);
  assert.equal((await store.save(0, bytes("normal"))).revision, 1);
});

test("unawaited started work drains before releasing the queue and escaped calls close while draining", async () => {
  const memory = memoryFiles();
  const entered = deferred<void>(),
    permit = deferred<void>();
  memory.beforeWrite(async (path) => {
    if (path === "head-0.json") {
      entered.resolve();
      await permit.promise;
    }
  });
  const store = createUserDataDocumentStore(memory.port("ui"));
  let escaped: UserDataDocumentStore | undefined;
  let completed = false;
  const held = runUserDataDocumentStoreOperation(
    store,
    memory.port("owner"),
    async (operation) => {
      escaped = operation;
      void operation.save(0, bytes("started but not awaited"));
    },
  ).then(() => {
    completed = true;
  });
  await entered.promise;
  await assert.rejects(must(escaped).load(), /operation_closed/);
  const next = store.save(1, bytes("after drain"));
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(completed, false);
  assert.ok(memory.events.every((event) => event.startsWith("owner:")));
  permit.resolve();
  await held;
  assert.equal((await next).revision, 2);
});

test("a dropped or swallowed operation failure cannot be reported as completed owner work", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  await assert.rejects(
    runUserDataDocumentStoreOperation(
      store,
      memory.port("owner"),
      async (operation) => {
        await operation.save(-1, bytes("invalid")).catch(() => undefined);
        return "not a completion proof";
      },
    ),
    /invalid_input/,
  );
  await assert.rejects(
    runUserDataDocumentStoreOperation(
      store,
      memory.port("owner"),
      async (operation) => {
        void operation.save(-1, bytes("also invalid"));
      },
    ),
    /invalid_input/,
  );
  assert.equal((await store.save(0, bytes("queue continues"))).revision, 1);
});

test("callback errors still drain accepted operations and leave the ordinary queue usable", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  let operation: UserDataDocumentStore | undefined;
  await assert.rejects(
    runUserDataDocumentStoreOperation(
      store,
      memory.port("owner"),
      async (selected) => {
        operation = selected;
        void selected.save(0, bytes("already started"));
        throw new Error("owner.callback_failed");
      },
    ),
    /owner.callback_failed/,
  );
  await assert.rejects(must(operation).load(), /operation_closed/);
  assert.deepEqual((await store.load()).bytes, bytes("already started"));
  assert.equal((await store.save(1, bytes("next"))).revision, 2);
});

test("write outcome Unknown is retained and reconciled by real same-content head readback", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("ui"));
  memory.afterWrite(async (path) => {
    if (path === "head-0.json")
      throw new Error("component.user_data_write_outcome_unknown");
  });
  await assert.rejects(
    runUserDataDocumentStoreOperation(
      store,
      memory.port("owner"),
      (operation) => operation.save(0, bytes("actually committed")),
    ),
    /component.user_data_write_outcome_unknown/,
  );
  memory.afterWrite(null);
  const actual = await store.load();
  assert.equal(actual.revision, 1);
  assert.deepEqual(actual.bytes, bytes("actually committed"));
  const restored = await runUserDataDocumentStoreOperation(
    store,
    memory.port("owner"),
    (operation) => operation.save(0, bytes("actually committed")),
  );
  assert.equal(restored.revision, 1);
});

test("ports without delete skip only post-commit garbage collection and never fabricate deletion", async () => {
  const memory = memoryFiles();
  const normal = memory.port("ui");
  const store = createUserDataDocumentStore(normal);
  await store.save(0, bytes("first"));
  await store.save(1, bytes("second"));
  const { delete: _delete, ...withoutDelete } = memory.port("owner");
  memory.events.length = 0;
  const saved = await runUserDataDocumentStoreOperation(
    store,
    withoutDelete,
    async (operation) => {
      const result = await operation.save(2, bytes("third"));
      assert.deepEqual((await operation.load()).bytes, bytes("third"));
      return result;
    },
  );
  assert.equal(saved.revision, 3);
  assert.ok(memory.events.every((event) => !event.includes(":delete:")));
  assert.ok(
    memory.files.has(
      `chunks/${await userDataDocumentSha256(bytes("first"))}.bin`,
    ),
  );
  await store.save(3, bytes("normal GC resumes"));
  assert.ok(memory.events.some((event) => event.startsWith("ui:delete:")));
});

test("ordinary port methods retain their receiver during post-commit cleanup", async () => {
  const memory = memoryFiles();
  const ordinary = memory.port("ui");
  const originalDelete = ordinary.delete;
  let deletions = 0;
  ordinary.delete = async function (path) {
    assert.equal(this, ordinary);
    deletions += 1;
    await originalDelete(path);
  };
  const store = createUserDataDocumentStore(ordinary);
  await store.save(0, bytes("first"));
  await store.save(1, bytes("second"));
  await store.save(2, bytes("third"));
  assert.ok(deletions > 0);
});

test("native role rejection stays a rejection; a distinct owner port does not revive execution writes", async () => {
  const memory = memoryFiles();
  let suspended = false,
    retired = false,
    ownerRevoked = false;
  const ordinary = memory.port("ui", () => {
    if (suspended) throw new Error("native.instance_not_active");
  });
  const execution = memory.port("execution", (operation) => {
    if (retired && operation === "write")
      throw new Error("native.execution_retired");
  });
  const owner = memory.port("owner", () => {
    if (ownerRevoked) throw new Error("native.owner_epoch_changed");
  });
  const store = createUserDataDocumentStore(ordinary);
  await store.save(0, bytes("before suspend"));
  suspended = true;
  retired = true;
  await assert.rejects(store.load(), /instance_not_active/);
  await assert.rejects(
    runUserDataDocumentStoreOperation(store, execution, (operation) =>
      operation.save(1, bytes("model write")),
    ),
    /execution_retired/,
  );
  const accepted = await runUserDataDocumentStoreOperation(
    store,
    owner,
    async (operation) => {
      await operation.save(1, bytes("owner final consumption"));
      return operation.load();
    },
  );
  assert.equal(accepted.revision, 2);
  assert.deepEqual(accepted.bytes, bytes("owner final consumption"));
  await assert.rejects(
    runUserDataDocumentStoreOperation(store, execution, (operation) =>
      operation.save(2, bytes("must remain rejected")),
    ),
    /execution_retired/,
  );
  ownerRevoked = true;
  await assert.rejects(
    runUserDataDocumentStoreOperation(store, owner, (operation) =>
      operation.load(),
    ),
    /owner_epoch_changed/,
  );
});

function componentRuntime(instanceId = "instance.fixture") {
  return bindComponentStandardToolRequirements(
    {
      componentId: "component.fixture",
      instanceId,
      acquireInstanceService: () => {
        throw new Error("not used to create a second service");
      },
    } as unknown as ComponentAuthorRuntimePort,
    "component.fixture",
    [
      {
        packageId: "yichen.component_user_data",
        featureSlices: [
          "user_data.atomic_replace",
          "user_data.delete",
          "user_data.list",
          "user_data.read",
        ],
      },
    ],
  );
}

test("component helper uses the exact cached store and original hashed namespace without creating another owner", async () => {
  const memory = memoryFiles();
  const runtime = componentRuntime();
  const store = createComponentUserDataDocumentStore(
    runtime,
    "reading-session-v1",
  );
  assert.equal(
    createComponentUserDataDocumentStore(runtime, "reading-session-v1"),
    store,
  );
  const granted = memory.port("owner");
  const accepted = await withComponentUserDataDocumentOperation(
    runtime,
    "reading-session-v1",
    granted,
    async (operation) => {
      await operation.save(0, bytes("persistent domain state and ledger"));
      return operation.load();
    },
  );
  assert.equal(accepted.revision, 1);
  const prefix = `instances/i-${await userDataDocumentSha256(bytes(runtime.instanceId))}/reading-session-v1/`;
  assert.equal(
    await componentUserDataDocumentRelativePath(runtime, "reading-session-v1"),
    prefix.slice(0, -1),
  );
  assert.ok([...memory.files.keys()].every((path) => path.startsWith(prefix)));
  assert.ok(memory.files.has(`${prefix}head-0.json`));
  const observed = await withComponentUserDataDocumentOperation(
    runtime,
    "reading-session-v1",
    granted,
    (operation) => operation.load(),
  );
  assert.deepEqual(observed.bytes, accepted.bytes);
  const binding = await resolveComponentUserDataDocumentOperation(
    runtime,
    "reading-session-v1",
  );
  assert.equal(binding.relativePath, prefix.slice(0, -1));
  const resourceRootPort = {
    read: (path: string) => granted.read(prefix + path),
    list: (path: string) => granted.list(prefix + path),
    atomicReplace: (path: string, content: readonly number[]) =>
      granted.atomicReplace(prefix + path, content),
  };
  assert.deepEqual(
    (await binding.operation(resourceRootPort, (operation) => operation.load()))
      .bytes,
    accepted.bytes,
  );
  await assert.rejects(
    componentUserDataDocumentRelativePath(
      componentRuntime(),
      "reading-session-v1",
    ),
    /document_owner_required/,
  );
  await assert.rejects(
    withComponentUserDataDocumentOperation(
      componentRuntime(),
      "reading-session-v1",
      granted,
      async () => null,
    ),
    /document_owner_required/,
  );
  await assert.rejects(
    withComponentUserDataDocumentOperation(
      runtime,
      "other-namespace",
      granted,
      async () => null,
    ),
    /document_owner_required/,
  );
  const other = createComponentUserDataDocumentStore(
    runtime,
    "other-namespace",
  );
  assert.notEqual(other, store);
  const empty = await withComponentUserDataDocumentOperation(
    runtime,
    "other-namespace",
    granted,
    (operation) => operation.load(),
  );
  assert.equal(empty.revision, 0);
});

test("the operation runner rejects caller-constructed store facades without touching a port", async () => {
  const memory = memoryFiles();
  const fake: UserDataDocumentStore = {
    load: async () => ({ revision: 0, bytes: null, recovered: false }),
    save: async () => {
      throw new Error("fake store");
    },
  };
  await assert.rejects(
    runUserDataDocumentStoreOperation(
      fake,
      memory.port("owner"),
      async () => null,
    ),
    /owner_required/,
  );
  assert.deepEqual(memory.events, []);
});

test("the component facade exports the original pure byte digest without a writer or another implementation", async () => {
  assert.equal(facadeSha256, userDataDocumentSha256);
  assert.equal(
    await facadeSha256(bytes("abc")),
    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
  );
});

test("owner-granted GC supports more than 512 cumulative saves while retaining both readable committed heads", async () => {
  const memory = memoryFiles();
  const original = memory.port("ordinary-unused");
  const grantedOwner = memory.port("owner");
  const store = createUserDataDocumentStore(original);
  memory.files.set("chunks/not-an-owned-hash.txt", bytes("unrelated"));
  memory.files.set("other-instance/head-0.json", bytes("other owner"));
  for (let index = 0; index < 600; index += 1) {
    const result = await runUserDataDocumentStoreOperation(
      store,
      grantedOwner,
      (operation) => operation.save(index, bytes(`revision-${index}`)),
    );
    assert.equal(result.revision, index + 1);
    assert.ok(
      memory.files.size <= 6,
      "confirmed owner GC must not accumulate every prior chunk",
    );
  }
  assert.equal(
    memory.events.filter((event) => event.startsWith("owner:write:chunks/"))
      .length,
    600,
  );
  const deleted = memory.events.filter((event) =>
    event.startsWith("owner:delete:"),
  );
  assert.equal(deleted.length, 598);
  assert.ok(
    deleted.every((event) =>
      /^owner:delete:chunks\/[0-9a-f]{64}\.bin$/u.test(event),
    ),
  );
  assert.ok(
    memory.events.every((event) => !event.startsWith("ordinary-unused:")),
  );
  assert.deepEqual(
    memory.files.get("chunks/not-an-owned-hash.txt"),
    bytes("unrelated"),
  );
  assert.deepEqual(
    memory.files.get("other-instance/head-0.json"),
    bytes("other owner"),
  );
  const headBytes = [
    must(memory.files.get("head-0.json")),
    must(memory.files.get("head-1.json")),
  ];
  const heads = headBytes.map(
    (value) =>
      JSON.parse(new TextDecoder().decode(value)) as {
        revision: number;
        chunks: { sha256: string }[];
      },
  );
  assert.deepEqual(
    heads.map((head) => head.revision).sort((a, b) => a - b),
    [599, 600],
  );
  for (const head of heads) {
    for (const chunk of head.chunks)
      assert.ok(memory.files.has(`chunks/${chunk.sha256}.bin`));
  }
  // Reopen only after the original queue has drained; this is not a second writer.
  const reopened = createUserDataDocumentStore(memory.port("cold-read"));
  assert.deepEqual((await reopened.load()).bytes, bytes("revision-599"));
  const current = heads.findIndex((head) => head.revision === 600);
  memory.files.set(`head-${current}.json`, bytes("interrupted latest head"));
  const previous = await reopened.load();
  assert.equal(previous.revision, 599);
  assert.equal(previous.recovered, true);
  assert.deepEqual(previous.bytes, bytes("revision-598"));
  memory.files.set(`head-${current}.json`, must(headBytes[current]));
  assert.equal((await reopened.load()).revision, 600);
});

test("GC preserves valid-hash foreign chunks and chunks from an unconfirmed head write", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("owner"));
  const foreign = bytes("foreign but valid hash");
  const foreignPath = `chunks/${await userDataDocumentSha256(foreign)}.bin`;
  memory.files.set(foreignPath, foreign);
  const unknown = bytes("unconfirmed write must retain responsibility");
  const unknownPath = `chunks/${await userDataDocumentSha256(unknown)}.bin`;
  memory.beforeWrite(async (path) => {
    if (path.startsWith("head-"))
      throw new Error("component.user_data_write_outcome_unknown");
  });
  await assert.rejects(store.save(0, unknown), /write_outcome_unknown/);
  assert.ok(memory.files.has(unknownPath));
  memory.beforeWrite(null);
  for (let revision = 0; revision < 4; revision += 1)
    await store.save(revision, bytes(`confirmed-${revision}`));
  assert.deepEqual(memory.files.get(foreignPath), foreign);
  assert.deepEqual(memory.files.get(unknownPath), unknown);
  assert.ok(!memory.events.includes(`owner:delete:${foreignPath}`));
  assert.ok(!memory.events.includes(`owner:delete:${unknownPath}`));
});

test("cold-store GC learns complete committed old heads, but rechecks actual bytes before deletion", async () => {
  const memory = memoryFiles();
  const ordinary = memory.port("initial");
  const noDelete = {
    read: ordinary.read,
    list: ordinary.list,
    atomicReplace: ordinary.atomicReplace,
  };
  const initial = createUserDataDocumentStore(ordinary);
  await runUserDataDocumentStoreOperation(
    initial,
    noDelete,
    async (operation) => {
      await operation.save(0, bytes("oldest"));
      await operation.save(1, bytes("previous"));
    },
  );
  const oldest = `chunks/${await userDataDocumentSha256(bytes("oldest"))}.bin`;
  const cold = createUserDataDocumentStore(memory.port("cold"));
  await cold.save(2, bytes("current"));
  assert.equal(memory.files.has(oldest), false);
  const previous = `chunks/${await userDataDocumentSha256(bytes("previous"))}.bin`;
  memory.afterWrite(async (path) => {
    if (path.startsWith("head-"))
      memory.files.set(
        previous,
        bytes("external replacement not matching hash"),
      );
  });
  await cold.save(3, bytes("next"));
  assert.ok(memory.files.has(previous));
  assert.ok(!memory.events.includes(`cold:delete:${previous}`));
});

test("candidate-head GC does not let a later equal digest clear a different unconfirmed revision", async () => {
  const memory = memoryFiles();
  const store = createUserDataDocumentStore(memory.port("owner"));
  const value = bytes("a known historical body");
  const path = `chunks/${await userDataDocumentSha256(value)}.bin`;
  await store.save(0, value);
  await store.save(1, bytes("second"));
  memory.beforeWrite(async (target) => {
    if (target.startsWith("head-"))
      throw new Error("component.user_data_write_outcome_unknown");
  });
  await assert.rejects(store.save(2, value), /write_outcome_unknown/);
  memory.beforeWrite(null);
  await store.save(2, bytes("third differs from the unknown candidate"));
  assert.ok(
    memory.files.has(path),
    "confirmed old history is still held by the unknown revision-3 candidate",
  );
  await store.save(3, value);
  await store.load();
  await store.save(4, bytes("fifth"));
  await store.save(5, bytes("sixth"));
  assert.ok(
    memory.files.has(path),
    "revision 4 with the same body cannot settle revision 3's candidate",
  );
  assert.ok(!memory.events.includes(`owner:delete:${path}`));
});

test("candidate-head GC clears only an exact saved candidate reconciliation, never a readonly load", async () => {
  for (const reconcile of [false, true]) {
    const memory = memoryFiles();
    const store = createUserDataDocumentStore(memory.port("owner"));
    const value = bytes("unknown candidate with a real written head");
    const path = `chunks/${await userDataDocumentSha256(value)}.bin`;
    await store.save(0, bytes("first"));
    await store.save(1, bytes("second"));
    memory.afterWrite(async (target) => {
      if (target.startsWith("head-"))
        throw new Error("component.user_data_write_outcome_unknown");
    });
    await assert.rejects(store.save(2, value), /write_outcome_unknown/);
    memory.afterWrite(null);
    assert.equal((await store.load()).revision, 3);
    if (reconcile) assert.equal((await store.save(2, value)).revision, 3);
    await store.save(3, bytes("fourth"));
    await store.save(4, bytes("fifth"));
    assert.equal(memory.files.has(path), !reconcile);
  }
});

test("owner-collect GC uses only the same operation queue after the native confirmation gate", async () => {
  const memory = memoryFiles();
  const ordinary = memory.port("ordinary", (operation) => {
    if (operation === "delete")
      throw new Error("native.gc_confirmation_required");
  });
  const store = createUserDataDocumentStore(ordinary);
  const first = bytes("first confirmed body");
  const retired = `chunks/${await userDataDocumentSha256(first)}.bin`;
  await store.save(0, first);
  await store.save(1, bytes("second"));
  await store.save(2, bytes("third"));
  let confirmed = false;
  const owner = memory.port("owner", (operation) => {
    if (operation === "delete" && !confirmed)
      throw new Error("native.gc_confirmation_required");
  });
  await assert.rejects(
    runUserDataDocumentStoreOperation(store, owner, (operation) =>
      collectUserDataDocumentOperationGarbage(operation),
    ),
    /gc_confirmation_required/,
  );
  assert.ok(memory.files.has(retired));
  const started = deferred<void>(),
    release = deferred<void>();
  memory.events.length = 0;
  const held = runUserDataDocumentStoreOperation(
    store,
    {
      ...owner,
      delete: async (path) => {
        started.resolve();
        await release.promise;
        return owner.delete(path);
      },
    },
    async (operation) => {
      assert.equal((await operation.load()).revision, 3);
      // Native-seal fixture only: production sets this by its real consume/readback proof.
      confirmed = true;
      return collectUserDataDocumentOperationGarbage(operation);
    },
  );
  await started.promise;
  const ordinarySave = store.save(3, bytes("later UI edit"));
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.ok(memory.events.every((event) => event.startsWith("owner:")));
  release.resolve();
  assert.deepEqual(await held, { status: "completed", deleted: 1 });
  assert.equal((await ordinarySave).revision, 4);
  assert.equal(memory.files.has(retired), false);
});

test("owner-collect GC does not delete a chunk still held by an unknown candidate", async () => {
  const memory = memoryFiles();
  const initial = memory.port("initial", (operation) => {
    if (operation === "delete")
      throw new Error("native.gc_confirmation_required");
  });
  const store = createUserDataDocumentStore(initial);
  const first = bytes("known but held by an unknown candidate");
  const path = `chunks/${await userDataDocumentSha256(first)}.bin`;
  await store.save(0, first);
  await store.save(1, bytes("second"));
  memory.beforeWrite(async (target) => {
    if (target.startsWith("head-"))
      throw new Error("component.user_data_write_outcome_unknown");
  });
  await assert.rejects(store.save(2, first), /write_outcome_unknown/);
  memory.beforeWrite(null);
  await store.save(2, bytes("third"));
  const collected = await runUserDataDocumentStoreOperation(
    store,
    memory.port("owner"),
    (operation) => collectUserDataDocumentOperationGarbage(operation),
  );
  assert.deepEqual(collected, { status: "completed", deleted: 0 });
  assert.ok(memory.files.has(path));
  assert.ok(!memory.events.includes(`owner:delete:${path}`));
});

test("owner-collect GC reports no-delete deferral and rejects normal, fake and escaped operations", async () => {
  assert.equal(facadeCollect, collectUserDataDocumentOperationGarbage);
  const memory = memoryFiles();
  const ordinary = memory.port("ordinary");
  const store = createUserDataDocumentStore(ordinary);
  await assert.rejects(
    collectUserDataDocumentOperationGarbage(store),
    /operation_required/,
  );
  let escaped: UserDataDocumentStore | undefined;
  const result = await runUserDataDocumentStoreOperation(
    store,
    {
      read: ordinary.read,
      list: ordinary.list,
      atomicReplace: ordinary.atomicReplace,
    },
    async (operation) => {
      escaped = operation;
      return collectUserDataDocumentOperationGarbage(operation);
    },
  );
  assert.deepEqual(result, { status: "deferred", deleted: 0 });
  assert.deepEqual(memory.events, []);
  await assert.rejects(
    collectUserDataDocumentOperationGarbage(must(escaped)),
    /operation_closed/,
  );
  await assert.rejects(
    collectUserDataDocumentOperationGarbage({
      load: store.load,
      save: store.save,
    }),
    /operation_required/,
  );
});
