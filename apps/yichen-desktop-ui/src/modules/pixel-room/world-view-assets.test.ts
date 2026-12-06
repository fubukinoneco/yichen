import assert from "node:assert/strict";
import test from "node:test";
import type { WorldAssetPort } from "./world-assets.js";
import { WorldRoomSession } from "./world-session.js";
import {
  createWorldViewAssetPort,
  WORLD_VIEW_MAX_IMAGES,
  WORLD_VIEW_MAX_PIXELS,
} from "./world-view-assets.js";

function backend(
  options: Readonly<{
    dimensions?: (
      assetRef: string,
    ) => Readonly<{ width: number; height: number }>;
    read?: (assetRef: string) => Promise<boolean>;
    onRelease?: (assetRef: string) => void;
  }> = {},
) {
  let concurrent = 0;
  let peak = 0;
  let opens = 0;
  let releases = 0;
  let retainedImages = 0;
  let retainedPixels = 0;
  const base: WorldAssetPort = {
    async importImage() {
      throw new Error("unused");
    },
    async open(assetRef) {
      opens += 1;
      concurrent += 1;
      peak = Math.max(peak, concurrent);
      let found: boolean;
      try {
        found = (await options.read?.(assetRef)) ?? true;
      } finally {
        concurrent -= 1;
      }
      if (!found) return null;
      const { width, height } = options.dimensions?.(assetRef) ?? {
        width: 16,
        height: 16,
      };
      retainedImages += 1;
      retainedPixels += width * height;
      return {
        assetRef,
        kind: "image",
        mimeType: "image/png",
        displayName: assetRef,
        sizeBytes: 20,
        width,
        height,
        url: `blob:${assetRef}`,
        release() {
          releases += 1;
          retainedImages -= 1;
          retainedPixels -= width * height;
          options.onRelease?.(assetRef);
        },
      };
    },
    dispose() {
      throw new Error("view must not dispose another owner's backend");
    },
    snapshot: () => ({
      disposed: false,
      activeRequests: concurrent,
      objectUrls: retainedImages,
      imageLeases: retainedImages,
      pendingAttachments: 0,
      failures: 0,
    }),
  };
  return {
    base,
    counts: () => ({ peak, opens, releases }),
    retained: () => ({ images: retainedImages, pixels: retainedPixels }),
  };
}

test("static image loads serialize without skipping any healthy furniture", async () => {
  const source = backend();
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const leases = await Promise.all(
    Array.from({ length: 12 }, (_, index) => pool.open(`image${index}`)),
  );
  assert.equal(leases.filter(Boolean).length, 12);
  assert.deepEqual(source.counts(), { peak: 1, opens: 12, releases: 0 });
  for (const lease of leases) lease?.release();
  pool.dispose();
  session.dispose();
  assert.equal(source.counts().releases, 12);
});

test("animation frames reuse bounded leases, repeated release and dispose are harmless", async () => {
  const source = backend();
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const first = await pool.open("frame");
  first?.release();
  first?.release();
  const second = await pool.open("frame");
  second?.release();
  assert.equal(source.counts().opens, 1);
  pool.dispose();
  pool.dispose();
  session.dispose();
  assert.equal(source.counts().releases, 1);
  assert.equal(session.snapshot().activeTimers, 0);
  assert.equal(await pool.open("frame"), null);
});

test("unreferenced images beyond the view cache are evicted, active images survive", async () => {
  const source = backend();
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const held = await pool.open("held");
  for (let index = 0; index < 40; index += 1)
    (await pool.open(`old${index}`))?.release();
  assert.ok(source.counts().releases >= 9);
  const heldAgain = await pool.open("held");
  assert.equal(source.counts().opens, 41);
  heldAgain?.release();
  held?.release();
  pool.dispose();
  session.dispose();
  assert.equal(source.counts().releases, 41);
});

test("cancelled and hidden queued loads neither decode nor create a lease", async () => {
  const source = backend();
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const cancelled = new AbortController();
  cancelled.abort();
  assert.equal(await pool.open("cancelled", cancelled.signal), null);
  session.setVisible(false);
  assert.equal(await pool.open("hidden"), null);
  assert.equal(source.counts().opens, 0);
  pool.dispose();
  session.dispose();
});

test("active image leases are admitted up to, but never beyond, the pixel budget", async () => {
  const source = backend({
    dimensions: () => ({ width: 2048, height: 2048 }),
  });
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const first = await pool.open("first");
  const second = await pool.open("second");
  assert.ok(first);
  assert.ok(second);
  assert.equal(source.retained().pixels, WORLD_VIEW_MAX_PIXELS);
  assert.equal(await pool.open("over-budget"), null);
  assert.equal(await pool.open("over-budget"), null);
  assert.equal(source.counts().opens, 2);
  const duplicate = await pool.open("first");
  assert.equal(duplicate?.url, first.url);
  assert.equal(source.retained().pixels, WORLD_VIEW_MAX_PIXELS);
  duplicate?.release();
  first.release();
  const replacement = await pool.open("replacement");
  assert.ok(replacement);
  assert.equal(source.retained().pixels, WORLD_VIEW_MAX_PIXELS);
  second.release();
  replacement.release();
  pool.dispose();
  session.dispose();
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
});

test("an incoming image that cannot fit alongside live leases is released and negatively cached", async () => {
  const source = backend({
    dimensions: (assetRef) =>
      assetRef === "too-large-for-active-budget"
        ? { width: 2304, height: 2304 }
        : { width: 1280, height: 1280 },
  });
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const held = await Promise.all([pool.open("held-a"), pool.open("held-b")]);
  assert.equal(held.filter(Boolean).length, 2);
  assert.equal(await pool.open("too-large-for-active-budget"), null);
  assert.equal(await pool.open("too-large-for-active-budget"), null);
  assert.deepEqual(source.counts(), { peak: 1, opens: 3, releases: 1 });
  assert.deepEqual(source.retained(), {
    images: 2,
    pixels: 2 * 1280 * 1280,
  });
  for (const image of held) image?.release();
  pool.dispose();
  session.dispose();
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
});

test("a single oversize decoded image cannot be retained or repeatedly decoded", async () => {
  const source = backend({
    dimensions: () => ({ width: 4096, height: 4096 }),
  });
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  assert.equal(await pool.open("oversize"), null);
  assert.equal(await pool.open("oversize"), null);
  assert.deepEqual(source.counts(), { peak: 1, opens: 1, releases: 1 });
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
  pool.dispose();
  session.dispose();
});

test("the hard entry budget includes referenced images and does not evict their leases", async () => {
  const source = backend();
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const held = await Promise.all(
    Array.from({ length: WORLD_VIEW_MAX_IMAGES }, (_, index) =>
      pool.open(`held-${index}`),
    ),
  );
  assert.equal(held.filter(Boolean).length, WORLD_VIEW_MAX_IMAGES);
  assert.equal(source.retained().images, WORLD_VIEW_MAX_IMAGES);
  assert.equal(await pool.open("over-entry-limit"), null);
  assert.equal(await pool.open("over-entry-limit"), null);
  assert.equal(source.counts().opens, WORLD_VIEW_MAX_IMAGES);
  const duplicate = await pool.open("held-0");
  assert.ok(duplicate);
  assert.equal(source.retained().images, WORLD_VIEW_MAX_IMAGES);
  held[1]?.release();
  const replacement = await pool.open("admitted-after-release");
  assert.ok(replacement);
  assert.equal(source.retained().images, WORLD_VIEW_MAX_IMAGES);
  duplicate.release();
  for (const image of held) image?.release();
  replacement.release();
  pool.dispose();
  session.dispose();
  assert.equal(source.counts().releases, WORLD_VIEW_MAX_IMAGES + 1);
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
});

test("budget admission evicts only idle LRU images before rejecting a new image", async () => {
  const source = backend({
    dimensions: (assetRef) =>
      assetRef === "held"
        ? { width: 512, height: 512 }
        : assetRef === "idle"
          ? { width: 1024, height: 1024 }
          : { width: 2752, height: 2752 },
  });
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const held = await pool.open("held");
  (await pool.open("idle"))?.release();
  assert.equal(source.counts().releases, 0);
  const incoming = await pool.open("incoming");
  assert.ok(incoming);
  assert.equal(source.counts().releases, 1);
  assert.equal(source.retained().images, 2);
  assert.ok(source.retained().pixels <= WORLD_VIEW_MAX_PIXELS);
  const heldAgain = await pool.open("held");
  assert.equal(source.counts().opens, 3);
  assert.equal(heldAgain?.url, held?.url);
  heldAgain?.release();
  held?.release();
  incoming.release();
  pool.dispose();
  session.dispose();
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
});

test("missing and failed animation frames have a bounded, view-local negative cache", async () => {
  const source = backend({
    async read(assetRef) {
      if (assetRef === "failed") throw new Error("decode failed");
      return false;
    },
  });
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  await assert.rejects(pool.open("failed"), /decode failed/);
  assert.equal(await pool.open("failed"), null);
  assert.equal(await pool.open("missing"), null);
  assert.equal(await pool.open("missing"), null);
  assert.equal(source.counts().opens, 2);
  for (let index = 0; index < 256; index += 1)
    assert.equal(await pool.open(`missing-${index}`), null);
  assert.equal(await pool.open("missing-255"), null);
  assert.equal(source.counts().opens, 258);
  assert.equal(await pool.open("missing"), null);
  assert.equal(source.counts().opens, 259);
  pool.dispose();
  const freshView = createWorldViewAssetPort(source.base, session);
  assert.equal(await freshView.open("missing-255"), null);
  assert.equal(source.counts().opens, 260);
  freshView.dispose();
  session.dispose();
});

test("disposing the view releases an in-flight late image and skips queued decodes", async () => {
  let finish!: (found: boolean) => void;
  let started!: () => void;
  const startedRead = new Promise<void>((resolve) => {
    started = resolve;
  });
  const deferredRead = new Promise<boolean>((resolve) => {
    finish = resolve;
  });
  const source = backend({
    read: async () => {
      started();
      return deferredRead;
    },
  });
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const active = pool.open("late");
  const queued = pool.open("queued");
  await startedRead;
  pool.dispose();
  finish(true);
  assert.deepEqual(await Promise.all([active, queued]), [null, null]);
  assert.deepEqual(source.counts(), { peak: 1, opens: 1, releases: 1 });
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
  session.dispose();
  assert.equal(session.snapshot().activeRequests, 0);
  assert.equal(session.snapshot().activeTimers, 0);
});

test("hiding cancels queued loads, releases late results and does not negatively cache cancellation", async () => {
  let finish!: (found: boolean) => void;
  let started!: () => void;
  let discarded!: () => void;
  const startedRead = new Promise<void>((resolve) => {
    started = resolve;
  });
  const deferredRead = new Promise<boolean>((resolve) => {
    finish = resolve;
  });
  const discardedImage = new Promise<void>((resolve) => {
    discarded = resolve;
  });
  let firstRead = true;
  const source = backend({
    read: async () => {
      if (!firstRead) return true;
      firstRead = false;
      started();
      return deferredRead;
    },
    onRelease: () => discarded(),
  });
  const session = new WorldRoomSession();
  const pool = createWorldViewAssetPort(source.base, session);
  const active = pool.open("late");
  const queued = pool.open("queued");
  await startedRead;
  session.setVisible(false);
  assert.deepEqual(await Promise.all([active, queued]), [null, null]);
  finish(true);
  await discardedImage;
  assert.deepEqual(source.counts(), { peak: 1, opens: 1, releases: 1 });
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
  session.setVisible(true);
  const restored = await pool.open("late");
  assert.ok(restored);
  assert.equal(source.counts().opens, 2);
  restored.release();
  pool.dispose();
  session.dispose();
  assert.deepEqual(source.retained(), { images: 0, pixels: 0 });
  assert.equal(session.snapshot().activeRequests, 0);
  assert.equal(session.snapshot().activeTimers, 0);
});
