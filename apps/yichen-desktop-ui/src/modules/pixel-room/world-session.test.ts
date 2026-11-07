import assert from "node:assert/strict";
import test from "node:test";
import type { PixelRoomActivityProjection } from "./contracts.js";
import {
  WORLD_ACTIVITY_READ_INTERVAL_MS,
  WorldRoomRequestTimeoutError,
  WorldRoomSession,
  WorldRoomUnavailableError,
  type WorldSessionClock,
} from "./world-session.js";

test("a static room has no timer, persistence task or model request", () => {
  const clock = new FakeClock();
  const room = new WorldRoomSession({ clock });
  assert.equal(clock.size, 0);
  assert.equal(room.snapshot().activeRequests, 0);
  assert.equal(room.snapshot().requestAttempts, 0);
  assert.equal(room.snapshot().modelRequests, 0);
  room.snapshot();
  assert.equal(clock.size, 0);
  room.dispose();
});

test("one-shot motion replaces its own timer and stops without an idle loop", () => {
  const clock = new FakeClock();
  const room = new WorldRoomSession({ clock });
  const positions: number[] = [];
  room.schedule("walk", 200, () => {
    positions.push(1);
  });
  room.schedule("walk", 200, () => {
    positions.push(2);
  });
  assert.equal(clock.size, 1);
  clock.advance(200);
  assert.deepEqual(positions, [2]);
  assert.equal(room.snapshot().activeTimers, 0);
  clock.advance(1_000_000);
  assert.deepEqual(positions, [2]);
});

test("activity reads are five-minute single-flight projections and skip idle work", async () => {
  const clock = new FakeClock();
  const firstRead = deferred<PixelRoomActivityProjection | null>();
  const activity = {
    updatedAtUnixMs: 123,
    user: null,
    beichen: { state: "working", statusText: null },
  } as const;
  let reads = 0;
  const received: Array<PixelRoomActivityProjection | null> = [];
  const room = new WorldRoomSession({
    clock,
    activityReader: async () => {
      reads += 1;
      return reads === 1 ? firstRead.promise : activity;
    },
  });
  const stop = room.startActivityPolling((value) => received.push(value));
  await flush();
  assert.equal(reads, 1);
  const sameRead = room.refreshActivity();
  await flush();
  assert.equal(reads, 1);
  firstRead.resolve(activity);
  assert.equal(await sameRead, activity);
  await flush();
  assert.deepEqual(received, [activity]);
  assert.equal(clock.size, 1);
  clock.advance(WORLD_ACTIVITY_READ_INTERVAL_MS - 1);
  await flush();
  assert.equal(reads, 1);
  clock.advance(1);
  await flush();
  assert.equal(reads, 2);
  stop();
  assert.equal(clock.size, 0);
  assert.equal(room.snapshot().modelRequests, 0);
});

test("the optional work lane fetches one asset or activity request at a time", async () => {
  const room = new WorldRoomSession();
  const image = deferred<string>();
  let otherStarts = 0;
  const first = room.request("first-image", () => image.promise, {
    optional: true,
  });
  const second = room.request(
    "extra-animation",
    async () => {
      otherStarts += 1;
      return "animation";
    },
    { optional: true },
  );
  assert.equal(await second, undefined);
  assert.equal(otherStarts, 0);
  assert.equal(room.snapshot().optionalRequests, 1);
  image.resolve("first");
  assert.equal(await first, "first");
  assert.equal(room.snapshot().activeTimers, 0);
  room.dispose();
});

test("two bounded timeouts enter static/manual mode without periodic retries", async () => {
  const clock = new FakeClock();
  const room = new WorldRoomSession({ clock });
  let reads = 0;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const request = room.request(
      "network",
      async () => {
        reads += 1;
        return new Promise<string>(() => undefined);
      },
      { timeoutMs: 25, optional: true },
    );
    const rejected = assert.rejects(request, WorldRoomRequestTimeoutError);
    await flush();
    clock.advance(25);
    await rejected;
  }
  assert.equal(room.staticOnly, true);
  assert.equal(room.snapshot().timeouts, 2);
  assert.equal(room.snapshot().activeTimers, 0);
  assert.equal(room.snapshot().activeRequests, 0);
  assert.equal(
    await room.request("animation", async () => "frame", { optional: true }),
    undefined,
  );
  clock.advance(5_000_000);
  assert.equal(reads, 2);
  room.setStaticOnly(false);
  assert.equal(await room.request("manual", async () => "ok"), "ok");
});

test("a ten-minute save deadline is not clamped and cancellation settles immediately", async () => {
  const clock = new FakeClock();
  const room = new WorldRoomSession({ clock });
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
  await flush();
  clock.advance(120_001);
  assert.equal(room.snapshot().activeRequests, 1);
  assert.equal(room.snapshot().timeouts, 0);
  room.cancelRequest("save-world");
  assert.equal(await saving, undefined);
  assert.ok(saveSignal);
  assert.equal(saveSignal.aborted, true);
  assert.equal(clock.size, 0);
  stored.resolve("late saved");
  room.dispose();
});

test("hidden/disposed views release only their own resources and discard late results", async () => {
  const clock = new FakeClock();
  const room = new WorldRoomSession({ clock });
  let releases = 0;
  let discarded = 0;
  let observedSignal: AbortSignal | undefined;
  const late = deferred<{ release(): void }>();
  room.registerResource("lease", () => {
    releases += 1;
  });
  room.registerResource("object_url", () => {
    releases += 1;
  });
  room.schedule("animation", 1_000, () => undefined);
  const request = room.request(
    "late",
    (signal) => {
      observedSignal = signal;
      return late.promise;
    },
    { onDiscard: (value) => value.release() },
  );
  await flush();
  room.setVisible(false);
  assert.equal(observedSignal?.aborted, true);
  assert.equal(await request, undefined);
  assert.equal(releases, 2);
  assert.equal(clock.size, 0);
  assert.equal(room.snapshot().activeRequests, 0);
  assert.equal(room.snapshot().activeResources, 0);
  room.setVisible(true);
  late.resolve({
    release: () => {
      discarded += 1;
    },
  });
  await flush();
  assert.equal(discarded, 1);
  room.dispose();
  room.dispose();
  assert.equal(releases, 2);
  assert.equal(room.snapshot().activeTimers, 0);
});

test("old poll completion cannot restart timers after hide/show or dispose", async () => {
  const clock = new FakeClock();
  const oldRead = deferred<PixelRoomActivityProjection | null>();
  const newRead = deferred<PixelRoomActivityProjection | null>();
  let reads = 0;
  const received: Array<PixelRoomActivityProjection | null> = [];
  const room = new WorldRoomSession({
    clock,
    activityReader: () => (++reads === 1 ? oldRead.promise : newRead.promise),
  });
  room.startActivityPolling((value) => received.push(value));
  await flush();
  room.setVisible(false);
  room.setVisible(true);
  await flush();
  assert.equal(reads, 2);
  assert.equal(clock.size, 1);
  oldRead.resolve(null);
  await flush();
  assert.equal(clock.size, 1);
  assert.deepEqual(received, []);
  room.dispose();
  newRead.resolve(null);
  await flush();
  assert.equal(clock.size, 0);
  assert.deepEqual(received, []);
});

test("a missing activity reader never creates local fallback tasks", async () => {
  const room = new WorldRoomSession({ mode: "trusted_device", ownerId: "A" });
  assert.throws(
    () => room.startActivityPolling(() => undefined),
    WorldRoomUnavailableError,
  );
  await assert.rejects(room.refreshActivity(), WorldRoomUnavailableError);
  assert.equal(room.snapshot().requestAttempts, 0);
  assert.equal(room.snapshot().ownerId, "A");
  room.dispose();
});

test("one faulty cleanup cannot retain unrelated view resources", () => {
  const room = new WorldRoomSession();
  let released = false;
  room.registerResource("lease", () => {
    throw new Error("cleanup failed");
  });
  room.registerResource("subscription", () => {
    released = true;
  });
  room.dispose();
  assert.equal(released, true);
  assert.equal(room.snapshot().failures, 1);
  assert.equal(room.snapshot().activeResources, 0);
});

class FakeClock implements WorldSessionClock {
  #now = 0;
  #serial = 0;
  readonly #timers = new Map<number, { time: number; callback: () => void }>();

  get size(): number {
    return this.#timers.size;
  }

  setTimeout(callback: () => void, delayMs: number): number {
    const id = ++this.#serial;
    this.#timers.set(id, { time: this.#now + delayMs, callback });
    return id;
  }

  clearTimeout(handle: unknown): void {
    this.#timers.delete(handle as number);
  }

  advance(delayMs: number): void {
    const target = this.#now + delayMs;
    for (;;) {
      const next = [...this.#timers]
        .filter(([, timer]) => timer.time <= target)
        .sort((left, right) => left[1].time - right[1].time)[0];
      if (next === undefined) break;
      this.#now = next[1].time;
      this.#timers.delete(next[0]);
      next[1].callback();
    }
    this.#now = target;
  }
}

function deferred<T>(): { promise: Promise<T>; resolve(value: T): void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

async function flush(): Promise<void> {
  for (let step = 0; step < 8; step += 1) await Promise.resolve();
}
