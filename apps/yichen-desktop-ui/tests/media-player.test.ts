import assert from "node:assert/strict";
import test from "node:test";

import {
  MEDIA_PLAYER_MAX_CONCURRENT_LOADS,
  MEDIA_PLAYER_MAX_SOURCE_BYTES,
  MEDIA_PLAYER_MAX_TIME_SECONDS,
  type MediaPlayerSource,
  MediaPlayerToolError,
} from "../src/tools/media-player/index.js";
import { createMediaPlayerForElement } from "../src/tools/media-player/media-player.js";

class FakeMediaElement {
  src = "";
  preload = "";
  currentTime = 0;
  duration = Number.NaN;
  readyState = 0;
  volume = 1;
  muted = false;
  ended = false;
  error: { code: number } | null = null;
  loadCalls = 0;
  pauseCalls = 0;
  playCalls = 0;
  playFailure: unknown = null;
  playPromise: Promise<void> | null = null;

  private readonly listeners = new Map<string, Set<EventListener>>();

  addEventListener(name: string, listener: EventListener): void {
    const listeners = this.listeners.get(name) ?? new Set<EventListener>();
    listeners.add(listener);
    this.listeners.set(name, listeners);
  }

  removeEventListener(name: string, listener: EventListener): void {
    this.listeners.get(name)?.delete(listener);
  }

  dispatch(name: string): void {
    for (const listener of [...(this.listeners.get(name) ?? [])]) {
      listener.call(this, new Event(name));
    }
  }

  listenerCount(): number {
    return [...this.listeners.values()].reduce(
      (total, listeners) => total + listeners.size,
      0,
    );
  }

  load(): void {
    this.loadCalls += 1;
  }

  pause(): void {
    this.pauseCalls += 1;
  }

  play(): Promise<void> {
    this.playCalls += 1;
    if (this.playPromise !== null) return this.playPromise;
    return this.playFailure === null
      ? Promise.resolve()
      : Promise.reject(this.playFailure);
  }

  removeAttribute(name: string): void {
    if (name === "src") this.src = "";
  }
}

const bytesSource = (value: number): MediaPlayerSource => ({
  kind: "bytes",
  bytes: Uint8Array.of(value, value + 1),
  mimeType: "audio/mpeg",
  displayName: `track-${value}.mp3`,
});

async function withObjectUrls(
  run: (
    created: Blob[],
    revoked: string[],
    lifecycle: string[],
  ) => Promise<void>,
): Promise<void> {
  const createDescriptor = Object.getOwnPropertyDescriptor(
    URL,
    "createObjectURL",
  );
  const revokeDescriptor = Object.getOwnPropertyDescriptor(
    URL,
    "revokeObjectURL",
  );
  const created: Blob[] = [];
  const revoked: string[] = [];
  const lifecycle: string[] = [];
  Object.defineProperty(URL, "createObjectURL", {
    configurable: true,
    value: (blob: Blob) => {
      created.push(blob);
      lifecycle.push(`create:blob:test-${created.length}`);
      return `blob:test-${created.length}`;
    },
  });
  Object.defineProperty(URL, "revokeObjectURL", {
    configurable: true,
    value: (url: string) => {
      revoked.push(url);
      lifecycle.push(`revoke:${url}`);
    },
  });
  try {
    await run(created, revoked, lifecycle);
  } finally {
    if (createDescriptor === undefined) {
      Reflect.deleteProperty(URL, "createObjectURL");
    } else Object.defineProperty(URL, "createObjectURL", createDescriptor);
    if (revokeDescriptor === undefined) {
      Reflect.deleteProperty(URL, "revokeObjectURL");
    } else Object.defineProperty(URL, "revokeObjectURL", revokeDescriptor);
  }
}

type ControlledTimers = Readonly<{
  activeCount(): number;
  fireAll(): void;
}>;

async function withControlledTimers(
  run: (timers: ControlledTimers) => Promise<void>,
): Promise<void> {
  const setDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "setTimeout",
  );
  const clearDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "clearTimeout",
  );
  const callbacks = new Map<number, () => void>();
  let nextTimer = 0;
  Object.defineProperty(globalThis, "setTimeout", {
    configurable: true,
    value: ((callback: () => void) => {
      const timer = ++nextTimer;
      callbacks.set(timer, callback);
      return timer;
    }) as typeof setTimeout,
  });
  Object.defineProperty(globalThis, "clearTimeout", {
    configurable: true,
    value: ((timer: ReturnType<typeof setTimeout>) => {
      callbacks.delete(timer as unknown as number);
    }) as typeof clearTimeout,
  });
  try {
    await run({
      activeCount: () => callbacks.size,
      fireAll: () => {
        for (const callback of [...callbacks.values()]) callback();
      },
    });
  } finally {
    if (setDescriptor === undefined) {
      Reflect.deleteProperty(globalThis, "setTimeout");
    } else Object.defineProperty(globalThis, "setTimeout", setDescriptor);
    if (clearDescriptor === undefined) {
      Reflect.deleteProperty(globalThis, "clearTimeout");
    } else Object.defineProperty(globalThis, "clearTimeout", clearDescriptor);
  }
}

function asMediaElement(fake: FakeMediaElement): HTMLMediaElement {
  return fake as unknown as HTMLMediaElement;
}

function assertToolError(error: unknown, code: string): boolean {
  assert.ok(error instanceof MediaPlayerToolError);
  assert.equal(error.code, code);
  return true;
}

test("playable readiness waits beyond metadata and retains the original load default", async () => {
  await withObjectUrls(async () => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));
    let completed = false;
    const pending = player.load(bytesSource(1), { readiness: "playable" }).then(() => { completed = true; });
    element.duration = 120; element.readyState = 1; element.dispatch("loadedmetadata");
    await Promise.resolve(); assert.equal(completed, false);
    element.readyState = 3; element.dispatch("canplay"); await pending; assert.equal(completed, true);
    const legacy = player.load(bytesSource(2)); element.readyState = 1; element.dispatch("loadedmetadata"); await legacy;
    player.dispose(); assert.equal(element.listenerCount(), 0);
  });
});

test("loads caller-owned bytes and exposes real media element state", async () => {
  await withObjectUrls(async (created) => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));
    assert.equal("element" in player, false);
    player.pause();
    assert.equal(element.pauseCalls, 0);
    const statuses: string[] = [];
    player.subscribe((snapshot) => statuses.push(snapshot.status));

    const loaded = player.load(bytesSource(7));
    assert.equal(element.src, "blob:test-1");
    assert.equal(element.loadCalls, 1);
    assert.equal(created[0]?.type, "audio/mpeg");
    assert.equal(created[0]?.size, 2);

    element.duration = 240;
    element.dispatch("loadedmetadata");
    await loaded;
    assert.equal(player.duration, 240);
    assert.equal(player.snapshot().status, "ready");

    player.seek(500);
    player.setVolume(0.35);
    player.setMuted(true);
    assert.equal(element.currentTime, 240);
    assert.equal(player.currentTime, 240);
    assert.equal(player.snapshot().volume, 0.35);
    assert.equal(player.snapshot().muted, true);

    element.ended = true;
    element.dispatch("ended");
    assert.equal(player.ended, true);
    assert.equal(player.snapshot().status, "ended");
    assert.ok(statuses.includes("loading"));
    assert.ok(statuses.includes("ready"));
    assert.ok(statuses.includes("ended"));

    element.duration = MEDIA_PLAYER_MAX_TIME_SECONDS + 500;
    element.currentTime = MEDIA_PLAYER_MAX_TIME_SECONDS + 250;
    assert.equal(player.duration, MEDIA_PLAYER_MAX_TIME_SECONDS);
    assert.equal(player.currentTime, MEDIA_PLAYER_MAX_TIME_SECONDS);
    player.seek(MEDIA_PLAYER_MAX_TIME_SECONDS);
    assert.equal(element.currentTime, MEDIA_PLAYER_MAX_TIME_SECONDS);
    assert.throws(
      () => player.seek(MEDIA_PLAYER_MAX_TIME_SECONDS + 1),
      (error) => assertToolError(error, "invalid_seek"),
    );
  });
});

test("repeated loads reject the old promise and release its complete lifecycle", async () => {
  await withObjectUrls(async (_created, revoked, lifecycle) => {
    assert.equal(MEDIA_PLAYER_MAX_CONCURRENT_LOADS, 1);
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element), {
      loadTimeoutMs: 1_000,
    });

    const first = player.load(bytesSource(1));
    assert.equal(element.listenerCount(), 10);
    const second = player.load(bytesSource(3));
    await assert.rejects(first, (error) =>
      assertToolError(error, "load_replaced"),
    );
    assert.deepEqual(revoked, ["blob:test-1"]);
    assert.deepEqual(lifecycle.slice(0, 3), [
      "create:blob:test-1",
      "revoke:blob:test-1",
      "create:blob:test-2",
    ]);
    assert.equal(element.src, "blob:test-2");
    assert.equal(element.listenerCount(), 10);

    element.duration = 42;
    element.dispatch("loadedmetadata");
    await second;
    player.dispose();
    player.dispose();

    assert.deepEqual(revoked, ["blob:test-1", "blob:test-2"]);
    assert.equal(element.src, "");
    assert.equal(element.listenerCount(), 0);
    assert.equal(player.snapshot().status, "disposed");
    assert.throws(
      () => player.pause(),
      (error) => assertToolError(error, "disposed"),
    );
  });
});

test("drops a listener that throws during its initial snapshot", () => {
  const element = new FakeMediaElement();
  const player = createMediaPlayerForElement(asMediaElement(element));
  let calls = 0;

  const unsubscribe = player.subscribe(() => {
    calls += 1;
    throw new Error("listener failed");
  });
  assert.equal(calls, 1);
  player.setMuted(true);
  player.setVolume(0.5);
  assert.equal(calls, 1);
  unsubscribe();
  player.dispose();
});

test("invalid replacement releases the old track before failing closed", async () => {
  await withObjectUrls(async (created, revoked, lifecycle) => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));
    const loaded = player.load(bytesSource(41));
    element.dispatch("loadedmetadata");
    await loaded;

    assert.throws(
      () =>
        player.load({
          kind: "bytes",
          bytes: Uint8Array.of(1),
          mimeType: "application/pdf",
        }),
      (error) => assertToolError(error, "invalid_source"),
    );

    assert.equal(created.length, 1);
    assert.deepEqual(revoked, ["blob:test-1"]);
    assert.deepEqual(lifecycle, ["create:blob:test-1", "revoke:blob:test-1"]);
    assert.equal(element.src, "");
    assert.equal(element.listenerCount(), 0);
    assert.equal(player.snapshot().status, "error");
    assert.equal(player.error?.code, "invalid_source");
    player.dispose();
  });
});

test("surfaces codec and decode failures from HTMLMediaElement.error", async () => {
  await withObjectUrls(async (_created, revoked) => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));

    const unsupported = player.load(bytesSource(11));
    element.error = { code: 4 };
    element.dispatch("error");
    await assert.rejects(unsupported, (error) =>
      assertToolError(error, "codec_unsupported"),
    );
    assert.equal(player.error?.code, "codec_unsupported");
    assert.equal(player.snapshot().status, "error");
    assert.deepEqual(revoked, ["blob:test-1"]);
    assert.equal(element.src, "");
    assert.equal(element.listenerCount(), 0);
    await assert.rejects(player.play(), (error) =>
      assertToolError(error, "invalid_source"),
    );

    const undecodable = player.load(bytesSource(13));
    element.error = { code: 3 };
    element.dispatch("error");
    await assert.rejects(undecodable, (error) =>
      assertToolError(error, "decode_failed"),
    );
    assert.equal(player.error?.code, "decode_failed");
    assert.equal(player.snapshot().status, "error");
    assert.deepEqual(revoked, ["blob:test-1", "blob:test-2"]);
    assert.equal(element.src, "");
    assert.equal(element.listenerCount(), 0);
    player.dispose();
  });
});

test("times out loading and releases the timer, listeners, and object URL", async () => {
  await withControlledTimers(async (timers) => {
    await withObjectUrls(async (_created, revoked) => {
      const element = new FakeMediaElement();
      const player = createMediaPlayerForElement(asMediaElement(element), {
        loadTimeoutMs: 1,
      });

      const loading = player.load(bytesSource(17));
      assert.equal(timers.activeCount(), 1);
      assert.equal(element.listenerCount(), 10);
      timers.fireAll();
      await assert.rejects(loading, (error) =>
        assertToolError(error, "load_timeout"),
      );

      assert.equal(timers.activeCount(), 0);
      assert.deepEqual(revoked, ["blob:test-1"]);
      assert.equal(element.src, "");
      assert.equal(element.listenerCount(), 0);
      assert.equal(player.snapshot().status, "error");
      assert.equal(player.error?.code, "load_timeout");
      player.dispose();
    });
  });
});

test("dispose rejects a pending load and makes every later operation disposed", async () => {
  await withControlledTimers(async (timers) => {
    await withObjectUrls(async (_created, revoked) => {
      const element = new FakeMediaElement();
      const player = createMediaPlayerForElement(asMediaElement(element), {
        loadTimeoutMs: 1_000,
      });

      const loading = player.load(bytesSource(19));
      assert.equal(timers.activeCount(), 1);
      assert.equal(element.listenerCount(), 10);
      player.dispose();
      player.dispose();
      await assert.rejects(loading, (error) =>
        assertToolError(error, "disposed"),
      );

      assert.equal(timers.activeCount(), 0);
      assert.deepEqual(revoked, ["blob:test-1"]);
      assert.equal(element.src, "");
      assert.equal(element.listenerCount(), 0);
      assert.equal(player.snapshot().status, "disposed");
      assert.throws(
        () => player.load(bytesSource(23)),
        (error) => assertToolError(error, "disposed"),
      );
      await assert.rejects(player.play(), (error) =>
        assertToolError(error, "disposed"),
      );
      assert.throws(
        () => player.pause(),
        (error) => assertToolError(error, "disposed"),
      );
      assert.throws(
        () => player.seek(0),
        (error) => assertToolError(error, "disposed"),
      );
      assert.throws(
        () => player.setVolume(0.5),
        (error) => assertToolError(error, "disposed"),
      );
      assert.throws(
        () => player.setMuted(true),
        (error) => assertToolError(error, "disposed"),
      );
    });
  });
});

test("propagates play promise rejection and controls pause on the media element", async () => {
  await withObjectUrls(async () => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));
    const loaded = player.load(bytesSource(21));
    element.dispatch("loadedmetadata");
    await loaded;

    element.playFailure = new Error("autoplay denied");
    await assert.rejects(player.play(), (error) =>
      assertToolError(error, "play_rejected"),
    );
    assert.equal(player.snapshot().status, "ready");
    assert.equal(player.error?.code, "play_rejected");

    element.playFailure = null;
    await player.play();
    assert.equal(element.playCalls, 2);
    assert.equal(player.snapshot().status, "playing");
    player.pause();
    assert.equal(element.pauseCalls, 1);
    assert.equal(player.snapshot().status, "paused");
    player.dispose();
  });
});

test("stale play settlement cannot overwrite a replacement source", async () => {
  await withObjectUrls(async () => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));
    const firstLoad = player.load(bytesSource(31));
    element.dispatch("loadedmetadata");
    await firstLoad;

    const stalePlay = createDeferred();
    element.playPromise = stalePlay.promise;
    const playing = player.play();
    const replacementLoad = player.load(bytesSource(33));
    element.dispatch("loadedmetadata");
    await replacementLoad;
    stalePlay.resolve();
    await playing;

    assert.equal(player.snapshot().status, "ready");
    assert.equal(player.error, null);
    player.dispose();
  });
});

test("stale play rejection after dispose is ignored without reviving state", async () => {
  await withObjectUrls(async () => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));
    const loaded = player.load(bytesSource(35));
    element.dispatch("loadedmetadata");
    await loaded;

    const stalePlay = createDeferred();
    element.playPromise = stalePlay.promise;
    const playing = player.play();
    player.dispose();
    stalePlay.reject(new Error("late autoplay rejection"));
    await playing;

    assert.equal(player.snapshot().status, "disposed");
    assert.equal(player.error, null);
  });
});

test("rejects invalid or oversized controlled sources before assigning a URL", async () => {
  await withObjectUrls(async (created) => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));

    assert.throws(
      () =>
        player.load({
          kind: "bytes",
          bytes: Uint8Array.of(1),
          mimeType: "application/pdf",
        }),
      (error) => assertToolError(error, "invalid_source"),
    );

    assert.throws(
      () =>
        player.load({
          kind: "bytes",
          bytes: new Uint8Array(MEDIA_PLAYER_MAX_SOURCE_BYTES + 1),
          mimeType: "audio/wav",
        }),
      (error) => assertToolError(error, "source_too_large"),
    );
    for (const malformed of [
      null,
      { kind: "bytes", bytes: null, mimeType: "audio/wav" },
      { kind: "bytes", bytes: Uint8Array.of(1), mimeType: null },
    ]) {
      assert.throws(
        () => player.load(malformed as unknown as MediaPlayerSource),
        (error) => assertToolError(error, "invalid_source"),
      );
    }
    assert.equal(created.length, 0);
    player.dispose();
  });
});

function createDeferred() {
  let resolve: () => void = () => undefined;
  let reject: (error: unknown) => void = () => undefined;
  const promise = new Promise<void>((complete, fail) => {
    resolve = complete;
    reject = fail;
  });
  return { promise, reject, resolve };
}

test("display-name bounds count Unicode code points instead of UTF-16 units", async () => {
  await withObjectUrls(async () => {
    const element = new FakeMediaElement();
    const player = createMediaPlayerForElement(asMediaElement(element));
    const astralCharacter = "\u{1F3B5}";

    const accepted = player.load({
      kind: "bytes",
      bytes: Uint8Array.of(1),
      mimeType: "audio/wav",
      displayName: astralCharacter.repeat(256),
    });
    element.dispatch("loadedmetadata");
    await accepted;

    assert.throws(
      () =>
        player.load({
          kind: "bytes",
          bytes: Uint8Array.of(2),
          mimeType: "audio/wav",
          displayName: astralCharacter.repeat(257),
        }),
      (error) => assertToolError(error, "invalid_source"),
    );

    const withoutDisplayName = player.load({
      kind: "bytes",
      bytes: Uint8Array.of(3),
      mimeType: "audio/wav",
    });
    element.dispatch("loadedmetadata");
    await withoutDisplayName;
    assert.throws(
      () =>
        player.load({
          kind: "bytes",
          bytes: Uint8Array.of(4),
          mimeType: "audio/wav",
          displayName: null as unknown as string,
        }),
      (error) => assertToolError(error, "invalid_source"),
    );
    player.dispose();
  });
});
