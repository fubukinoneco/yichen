import assert from "node:assert/strict";
import test from "node:test";
import { RoomCloseConfirmation } from "./room-close-confirmation.js";
import { saveRoomWorld } from "./save-room-world.js";
import { createDefaultWorld, type World } from "./world-model.js";
import type { WorldRoomPersistence } from "./world-ports.js";
import { WorldRoomSession } from "./world-session.js";

test("a clean room closes without a prompt or a save request", async (t) => {
  const room = new WorldRoomSession();
  t.after(() => room.dispose());
  const shown: boolean[] = [];
  const close = new RoomCloseConfirmation(room, (value) => shown.push(value));
  assert.equal(await close.request(false), true);
  assert.deepEqual(shown, []);
  assert.equal(room.snapshot().requestAttempts, 0);
});

test("dirty room close requests share one prompt and never start a network save", async (t) => {
  const room = new WorldRoomSession();
  t.after(() => room.dispose());
  const shown: boolean[] = [];
  const close = new RoomCloseConfirmation(room, (value) => shown.push(value));
  const first = close.request(true);
  assert.equal(close.request(true), first);
  assert.deepEqual(shown, [true]);
  assert.equal(room.snapshot().requestAttempts, 0);
  close.respond(false);
  assert.equal(await first, false);
  assert.deepEqual(shown, [true, false]);
});

test("canceling the close prompt leaves an in-progress save running", async (t) => {
  const room = new WorldRoomSession();
  t.after(() => room.dispose());
  const stored = deferred<string>();
  let saveSignal: AbortSignal | undefined;
  const saving = room.request(
    "save-world",
    (signal) => {
      saveSignal = signal;
      return stored.promise;
    },
    { timeoutMs: 600_000 },
  );
  await Promise.resolve();
  const close = new RoomCloseConfirmation(room, () => {});
  const closing = close.request(true);
  close.respond(false);
  assert.equal(await closing, false);
  assert.ok(saveSignal);
  assert.equal(saveSignal.aborted, false);
  assert.equal(room.snapshot().activeRequests, 1);
  stored.resolve("saved");
  assert.equal(await saving, "saved");
});

test("confirming discard immediately cancels a long save and autosave but not other room requests", async (t) => {
  const room = new WorldRoomSession();
  t.after(() => room.dispose());
  const stored = deferred<string>();
  const other = deferred<string>();
  let saveSignal: AbortSignal | undefined;
  const saving = room.request(
    "save-world",
    (signal) => {
      saveSignal = signal;
      return stored.promise;
    },
    { timeoutMs: 600_000 },
  );
  const activity = room.request("presence", () => other.promise);
  room.schedule("save-changed-draft", 650, () =>
    assert.fail("discarded autosave must not restart"),
  );
  await Promise.resolve();
  const close = new RoomCloseConfirmation(room, () => {});
  const closing = close.request(true);
  close.respond(true);
  assert.equal(await closing, true);
  assert.equal(await saving, undefined);
  assert.ok(saveSignal);
  assert.equal(saveSignal.aborted, true);
  assert.equal(room.snapshot().activeRequests, 1);
  assert.equal(room.snapshot().activeTimers, 1);
  other.resolve("present");
  assert.equal(await activity, "present");
  assert.equal(room.snapshot().activeTimers, 0);
  stored.resolve("late saved");
});

test("source disposal settles a pending close prompt and ignores a late draft result", async (t) => {
  const room = new WorldRoomSession({ ownerId: "old-owner" });
  t.after(() => room.dispose());
  const stored = deferred<World>();
  const entered = deferred<void>();
  const completed = deferred<void>();
  let baseline = createDefaultWorld("old-owner");
  let callbacks = 0;
  let publishedRevision = 8;
  const port: WorldRoomPersistence = {
    load: async () => baseline,
    save: async () => {
      entered.resolve(undefined);
      return stored.promise;
    },
    publish: async () => assert.fail("a disposed source must not publish"),
  };
  const saving = room.request(
    "save-world",
    async (signal) => {
      try {
        const saved = await saveRoomWorld(
          port,
          baseline,
          { editing: true, publish: true, revision: 2, publishedRevision },
          signal,
          (draft) => {
            callbacks += 1;
            baseline = draft;
          },
        );
        if (!signal.aborted && !room.disposed)
          publishedRevision = saved.publishedRevision;
        return saved.world;
      } finally {
        completed.resolve(undefined);
      }
    },
    { timeoutMs: 600_000 },
  );
  await entered.promise;
  const shown: boolean[] = [];
  const close = new RoomCloseConfirmation(room, (value) => shown.push(value));
  const closing = close.request(true);
  close.dispose();
  room.dispose();
  assert.equal(await closing, false);
  assert.equal(await saving, undefined);
  baseline = createDefaultWorld("new-owner");
  publishedRevision = 30;
  stored.resolve({ ...createDefaultWorld("old-owner"), revision: 3 });
  await completed.promise;
  assert.equal(baseline.ownerId, "new-owner");
  assert.equal(publishedRevision, 30);
  assert.equal(callbacks, 0);
  assert.deepEqual(shown, [true, false]);
  assert.equal(await close.request(true), false);
});

function deferred<T>(): { promise: Promise<T>; resolve(value: T): void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}
