import assert from "node:assert/strict";
import test from "node:test";
import { saveRoomWorld } from "../src/modules/pixel-room/save-room-world.js";
import { createDefaultWorld } from "../src/modules/pixel-room/world-model.js";
import type { WorldRoomPersistence } from "../src/modules/pixel-room/world-ports.js";

function fixture() {
  const world = createDefaultWorld("owner");
  const calls: string[] = [];
  const port: WorldRoomPersistence = {
    load: async () => world,
    save: async (value, revision) => {
      calls.push(`draft:${revision}`);
      return { ...value, revision: revision + 1 };
    },
    saveShared: async (value, revision) => {
      calls.push(`shared:${revision}`);
      return { ...value, revision: revision + 1 };
    },
    publish: async (value, revision) => {
      calls.push(`publish:${revision}`);
      return { ...value, revision: revision + 1 };
    },
  };
  return { world, port, calls };
}
const options = {
  editing: false,
  publish: false,
  revision: 12,
  publishedRevision: 4,
};
const signal = () => new AbortController().signal;

test("non-editing appearance and content save to live in every host mode", async () => {
  for (const mode of ["personal", "trusted_device", "server"]) {
    const { world, port, calls } = fixture();
    const saved = await saveRoomWorld(
      port,
      { ...world, name: mode },
      options,
      signal(),
      () => assert.fail("must not replace draft revision"),
    );
    assert.deepEqual(calls, ["shared:4"]);
    assert.equal(saved.world.revision, 5);
    assert.equal(saved.publishedRevision, 5);
  }
});
test("editing content and appearance stay in draft without changing live revision", async () => {
  const { world, port, calls } = fixture();
  let revision = 12;
  const saved = await saveRoomWorld(
    port,
    world,
    { ...options, editing: true },
    signal(),
    (draft) => {
      revision = draft.revision;
    },
  );
  assert.deepEqual(calls, ["draft:12"]);
  assert.equal(revision, 13);
  assert.equal(saved.world.revision, 13);
  assert.equal(saved.publishedRevision, 4);
});
test("explicit publish uses independent revisions and retains committed draft on publish failure", async () => {
  const { world, port, calls } = fixture();
  let revision = 12;
  await assert.rejects(
    saveRoomWorld(
      {
        ...port,
        publish: async (_world, expected) => {
          assert.equal(expected, 4);
          throw new Error("offline");
        },
      },
      world,
      { ...options, editing: true, publish: true },
      signal(),
      (draft) => {
        revision = draft.revision;
      },
    ),
    /offline/,
  );
  assert.deepEqual(calls, ["draft:12"]);
  assert.equal(revision, 13);
  const saved = await saveRoomWorld(
    port,
    world,
    { ...options, revision, editing: true, publish: true },
    signal(),
    () => {},
  );
  assert.deepEqual(calls, ["draft:12", "draft:13", "publish:4"]);
  assert.equal(saved.world.revision, 14);
  assert.equal(saved.publishedRevision, 5);
});
test("missing live-save port fails rather than silently writing an invisible draft", async () => {
  const { world, port, calls } = fixture();
  const { saveShared: _unused, ...withoutLive } = port;
  await assert.rejects(
    saveRoomWorld(withoutLive, world, options, signal(), () => {}),
    /保存接口/,
  );
  assert.deepEqual(calls, []);
});

test("a pre-cancelled save never starts a persistence mutation", async () => {
  const { world, port, calls } = fixture();
  const controller = new AbortController();
  controller.abort();
  await assert.rejects(
    saveRoomWorld(port, world, options, controller.signal, () => {}),
    { name: "AbortError" },
  );
  assert.deepEqual(calls, []);
});

test("a cancelled draft completion cannot update a callback or start publish", async () => {
  const { world, port, calls } = fixture();
  const controller = new AbortController();
  const stored = deferred<typeof world>();
  let callbacks = 0;
  const saving = saveRoomWorld(
    {
      ...port,
      save: async (_world, _revision, signal) => {
        assert.equal(signal, controller.signal);
        return stored.promise;
      },
    },
    world,
    { ...options, editing: true, publish: true },
    controller.signal,
    () => {
      callbacks += 1;
    },
  );
  const rejected = assert.rejects(saving, { name: "AbortError" });
  controller.abort();
  stored.resolve({ ...world, revision: 13 });
  await rejected;
  assert.equal(callbacks, 0);
  assert.deepEqual(calls, []);
});

test("a cancelled shared completion cannot be returned as a successful save", async () => {
  const { world, port } = fixture();
  const controller = new AbortController();
  const stored = deferred<typeof world>();
  const saving = saveRoomWorld(
    {
      ...port,
      saveShared: async (_world, _revision, signal) => {
        assert.equal(signal, controller.signal);
        return stored.promise;
      },
    },
    world,
    options,
    controller.signal,
    () => assert.fail("shared save must not replace draft revision"),
  );
  const rejected = assert.rejects(saving, { name: "AbortError" });
  controller.abort();
  stored.resolve({ ...world, revision: 5 });
  await rejected;
});

test("cancellation during publish retains the confirmed draft and rejects a late publish result", async () => {
  const { world, port, calls } = fixture();
  const controller = new AbortController();
  const stored = deferred<typeof world>();
  const entered = deferred<void>();
  let draftRevision = 12;
  const saving = saveRoomWorld(
    {
      ...port,
      publish: async (_world, revision, signal) => {
        assert.equal(revision, 4);
        assert.equal(signal, controller.signal);
        entered.resolve(undefined);
        return stored.promise;
      },
    },
    world,
    { ...options, editing: true, publish: true },
    controller.signal,
    (draft) => {
      draftRevision = draft.revision;
    },
  );
  const rejected = assert.rejects(saving, { name: "AbortError" });
  await entered.promise;
  assert.equal(draftRevision, 13);
  controller.abort();
  stored.resolve({ ...world, revision: 5 });
  await rejected;
  assert.equal(draftRevision, 13);
  assert.deepEqual(calls, ["draft:12"]);
});

function deferred<T>(): { promise: Promise<T>; resolve(value: T): void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}
