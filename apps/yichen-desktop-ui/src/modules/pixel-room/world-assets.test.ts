import assert from "node:assert/strict";
import test from "node:test";
import {
  closePixelRoomAssetDatabase,
  reconcilePixelRoomAssets,
} from "./room-assets.js";
import type { PixelRoomEphemeralAsset } from "./runtime-contracts.js";
import {
  createWorldAssetPort,
  inspectWorldImageBytes,
  WorldAssetUnavailableError,
  type WorldImageBackend,
  type WorldImageDecoder,
  WorldImageImportError,
} from "./world-assets.js";
import { createDefaultWorld } from "./world-model.js";
import { saveWorld, worldStorageKey } from "./world-storage.js";

const PNG = new Uint8Array(
  Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aUTcAAAAASUVORK5CYII=",
    "base64",
  ),
);
const IMAGE = new Blob([PNG], { type: "image/png" });
const STATIC_DECODER: WorldImageDecoder = async () => ({ width: 1, height: 1 });

test("image import stores bytes once and retains the reference until confirmed", async () => {
  const backend = new FakeImageBackend();
  const assets = createWorldAssetPort("owner", {
    backend,
    decoder: STATIC_DECODER,
  });
  const image = await assets.importImage(IMAGE, "furniture.png");
  assert.equal(backend.saves, 1);
  assert.deepEqual(backend.lastSavedBytes, PNG);
  assert.equal(image.width, 1);
  assert.equal(image.height, 1);
  assert.equal(assets.snapshot().pendingAttachments, 1);
  assert.equal(backend.savedReleases, 0);
  await image.commit();
  await image.commit();
  image.release();
  assert.equal(backend.commits, 1);
  assert.equal(backend.savedReleases, 1);
  assert.equal(assets.snapshot().pendingAttachments, 0);
  assets.dispose();
});

test("object URL image leases share a cached static image and release exactly once", async () => {
  const backend = new FakeImageBackend();
  const urls = fakeUrls();
  const assets = createWorldAssetPort("owner", {
    backend,
    decoder: STATIC_DECODER,
    objectUrls: urls.port,
  });
  const first = await assets.open("asset-one");
  const second = await assets.open("asset-one");
  assert.ok(first);
  assert.equal(first?.url, second?.url);
  assert.equal("bytes" in first, false);
  assert.equal(backend.loads, 1);
  assert.equal(backend.loadedReleases, 1);
  assert.equal(assets.snapshot().imageLeases, 2);
  first?.release();
  first?.release();
  assert.equal(urls.revoked.length, 0);
  second?.release();
  assert.equal(urls.revoked.length, 1);
  assert.equal(assets.snapshot().objectUrls, 0);
  assets.dispose();
});

test("disposal releases URLs and attachments but never deletes confirmed data", async () => {
  const backend = new FakeImageBackend();
  const urls = fakeUrls();
  const assets = createWorldAssetPort("owner", {
    backend,
    decoder: STATIC_DECODER,
    objectUrls: urls.port,
  });
  const image = await assets.importImage(IMAGE, "avatar.png");
  const opened = await assets.open(image.assetRef);
  assets.dispose();
  assets.dispose();
  image.release();
  opened?.release();
  assert.equal(backend.savedReleases, 1);
  assert.equal(urls.revoked.length, 1);
  assert.equal(assets.snapshot().activeRequests, 0);
  assert.equal(assets.snapshot().objectUrls, 0);
  assert.equal(assets.snapshot().pendingAttachments, 0);
  await assert.rejects(assets.open("asset-one"), { name: "AbortError" });
});

test("a corrupt or disguised image is refused before storage or decode", async () => {
  const backend = new FakeImageBackend();
  let decodes = 0;
  const assets = createWorldAssetPort("owner", {
    backend,
    decoder: async () => {
      decodes += 1;
      return { width: 1, height: 1 };
    },
  });
  await assert.rejects(
    assets.importImage(
      new Blob(["not png"], { type: "image/png" }),
      "room.png",
    ),
    WorldImageImportError,
  );
  await assert.rejects(
    assets.importImage(IMAGE, "room.svg"),
    WorldImageImportError,
  );
  await assert.rejects(
    assets.importImage(new Blob([PNG], { type: "image/jpeg" }), "room.png"),
    WorldImageImportError,
  );
  await assert.rejects(
    assets.importImage(IMAGE, "../room.png"),
    WorldImageImportError,
  );
  assert.equal(backend.saves, 0);
  assert.equal(decodes, 0);
  assets.dispose();
});

test("byte and decoded dimensions have explicit bounds", async () => {
  const backend = new FakeImageBackend();
  const assets = createWorldAssetPort("owner", {
    backend,
    decoder: async () => ({ width: 4_097, height: 1 }),
  });
  await assert.rejects(
    assets.importImage(new Blob([]), "empty.png"),
    (error: unknown) =>
      error instanceof WorldImageImportError && error.code === "asset_empty",
  );
  await assert.rejects(
    assets.importImage(
      new Blob([new Uint8Array(16 * 1024 * 1024 + 1)]),
      "large.png",
    ),
    (error: unknown) =>
      error instanceof WorldImageImportError &&
      error.code === "asset_too_large",
  );
  await assert.rejects(
    assets.importImage(IMAGE, "large-dimensions.png"),
    (error: unknown) =>
      error instanceof WorldImageImportError &&
      error.code === "invalid_dimensions",
  );
  const bytes = PNG.slice();
  new DataView(bytes.buffer).setUint32(16, 4_097, false);
  assert.throws(
    () => inspectWorldImageBytes(bytes),
    (error: unknown) =>
      error instanceof WorldImageImportError &&
      error.code === "invalid_dimensions",
  );
  assert.equal(backend.saves, 0);
  assets.dispose();
});

test("PNG, JPEG, WebP and GIF signatures provide bounded real-format dimensions", () => {
  assert.equal(inspectWorldImageBytes(PNG).mimeType, "image/png");
  const jpeg = new Uint8Array([
    255, 216, 255, 192, 0, 11, 8, 0, 2, 0, 3, 1, 1, 17, 0, 255, 217,
  ]);
  assert.deepEqual(
    [inspectWorldImageBytes(jpeg).width, inspectWorldImageBytes(jpeg).height],
    [3, 2],
  );
  const gif = new Uint8Array([71, 73, 70, 56, 57, 97, 2, 0, 3, 0, 0, 0, 0, 59]);
  assert.equal(inspectWorldImageBytes(gif).mimeType, "image/gif");
  const webp = new Uint8Array(30);
  webp.set([82, 73, 70, 70], 0);
  new DataView(webp.buffer).setUint32(4, 22, true);
  webp.set([87, 69, 66, 80, 86, 80, 56, 88], 8);
  new DataView(webp.buffer).setUint32(16, 10, true);
  webp[24] = 1;
  webp[27] = 2;
  assert.deepEqual(
    [inspectWorldImageBytes(webp).width, inspectWorldImageBytes(webp).height],
    [2, 3],
  );
  webp[20] = 2;
  assert.equal(inspectWorldImageBytes(webp).animated, true);
});

test("animated external imports become one static image, not an unbounded image animation", async () => {
  const backend = new FakeImageBackend();
  let flattened = false;
  const assets = createWorldAssetPort("owner", {
    backend,
    decoder: async (_blob, _signal, flatten) => {
      flattened = flatten;
      return { width: 1, height: 1, staticImage: IMAGE };
    },
  });
  const gif = new Blob(
    [new Uint8Array([71, 73, 70, 56, 57, 97, 1, 0, 1, 0, 0, 0, 0, 59])],
    { type: "image/gif" },
  );
  const saved = await assets.importImage(gif, "animated.gif");
  assert.equal(flattened, true);
  assert.equal(saved.displayName, "animated.png");
  assert.equal(saved.mimeType, "image/png");
  assert.deepEqual(backend.lastSavedBytes, PNG);
  assets.dispose();
});

test("missing remote image ports are unavailable and cannot touch B local storage", async () => {
  for (const mode of ["server", "trusted_device"] as const) {
    const assets = createWorldAssetPort("A", { mode });
    await assert.rejects(
      assets.importImage(IMAGE, "room.png"),
      WorldAssetUnavailableError,
    );
    await assert.rejects(assets.open("anything"), WorldAssetUnavailableError);
    assert.equal(assets.snapshot().activeRequests, 0);
    assets.dispose();
  }
});

test("cancelled/late backend results release their leases without producing URLs", async () => {
  const loaded = deferred<Awaited<ReturnType<WorldImageBackend["load"]>>>();
  const urls = fakeUrls();
  let releases = 0;
  const assets = createWorldAssetPort("A", {
    mode: "trusted_device",
    backend: {
      save: async () => {
        throw new Error("not used");
      },
      load: () => loaded.promise,
    },
    decoder: STATIC_DECODER,
    objectUrls: urls.port,
  });
  const opened = assets.open("late");
  const rejected = assert.rejects(opened, { name: "AbortError" });
  assets.dispose();
  await rejected;
  loaded.resolve({
    asset: imageAsset("late"),
    release: () => {
      releases += 1;
    },
  });
  await flush();
  assert.equal(releases, 1);
  assert.equal(urls.created.length, 0);
  assert.equal(assets.snapshot().activeRequests, 0);
});

test("disposing an in-progress import closes a late browser bitmap", async () => {
  const previous = Object.getOwnPropertyDescriptor(
    globalThis,
    "createImageBitmap",
  );
  const decoded = deferred<ImageBitmap>();
  let bitmapStarted = false;
  let closed = 0;
  Object.defineProperty(globalThis, "createImageBitmap", {
    configurable: true,
    value: () => {
      bitmapStarted = true;
      return decoded.promise;
    },
  });
  const assets = createWorldAssetPort("A", { backend: new FakeImageBackend() });
  try {
    const saved = assets.importImage(IMAGE, "furniture.png");
    const rejected = assert.rejects(saved, { name: "AbortError" });
    await flush();
    assert.equal(bitmapStarted, true);
    assets.dispose();
    await rejected;
    decoded.resolve({
      width: 1,
      height: 1,
      close: () => {
        closed += 1;
      },
    } as ImageBitmap);
    await flush();
    assert.equal(closed, 1);
    assert.equal(assets.snapshot().pendingAttachments, 0);
  } finally {
    assets.dispose();
    restoreGlobal("createImageBitmap", previous);
  }
});

test("legacy GC retains v2 definition/frame/avatar references, including unpublished drafts", async () => {
  const protectedRef = `pra_${"a".repeat(32)}`;
  const unusedRef = `pra_${"b".repeat(32)}`;
  const storage = memoryStorage();
  const base = createDefaultWorld("owner");
  const world = {
    ...base,
    tileDefinitions: base.tileDefinitions.map((definition, index) =>
      index === 0
        ? {
            ...definition,
            image: {
              kind: "asset" as const,
              assetRef: protectedRef,
              width: 1,
              height: 1,
            },
          }
        : definition,
    ),
  };
  saveWorld("owner", world, { storage, expectedRevision: 0 });
  const fake = installInventoryDatabase([protectedRef, unusedRef], storage);
  try {
    const result = await reconcilePixelRoomAssets("owner", []);
    assert.deepEqual(result.retainedAssetRefs, [protectedRef]);
    assert.deepEqual(result.removedAssetRefs, [unusedRef]);
    assert.equal(fake.metadata.has(protectedRef), true);
    assert.equal(fake.metadata.has(unusedRef), false);
  } finally {
    fake.restore();
  }
});

test("legacy GC fails closed when the new world cannot be read reliably", async () => {
  const ref = `pra_${"c".repeat(32)}`;
  const storage = memoryStorage();
  storage.setItem(worldStorageKey("owner"), "broken world JSON");
  const fake = installInventoryDatabase([ref], storage);
  try {
    const result = await reconcilePixelRoomAssets("owner", []);
    assert.deepEqual(result.removedAssetRefs, []);
    assert.deepEqual(result.retainedAssetRefs, [ref]);
    assert.equal(fake.metadata.has(ref), true);
  } finally {
    fake.restore();
  }
});

class FakeImageBackend implements WorldImageBackend {
  saves = 0;
  loads = 0;
  commits = 0;
  savedReleases = 0;
  loadedReleases = 0;
  lastSavedBytes: Uint8Array | null = null;

  async save(
    request: Readonly<{
      bytes: Uint8Array;
      displayName: string;
      mimeType: string;
    }>,
  ) {
    this.saves += 1;
    this.lastSavedBytes = request.bytes;
    return {
      asset: {
        ...imageAsset(`asset-${this.saves}`),
        displayName: request.displayName,
        mimeType: request.mimeType,
      },
      commit: async () => {
        this.commits += 1;
      },
      release: () => {
        this.savedReleases += 1;
      },
    };
  }

  async load(assetRef: string) {
    this.loads += 1;
    return {
      asset: imageAsset(assetRef),
      release: () => {
        this.loadedReleases += 1;
      },
    };
  }
}

function imageAsset(assetRef: string): PixelRoomEphemeralAsset {
  return {
    assetRef,
    kind: "image",
    mimeType: "image/png",
    displayName: "image.png",
    sizeBytes: PNG.byteLength,
    bytes: PNG.slice(),
  };
}

function fakeUrls() {
  const created: string[] = [];
  const revoked: string[] = [];
  return {
    created,
    revoked,
    port: {
      createObjectURL: () => {
        const url = `blob:pixel-${created.length}`;
        created.push(url);
        return url;
      },
      revokeObjectURL: (url: string) => {
        revoked.push(url);
      },
    },
  };
}

function memoryStorage(): Pick<Storage, "getItem" | "setItem"> {
  const values = new Map<string, string>();
  return {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => {
      values.set(key, value);
    },
  };
}

function installInventoryDatabase(
  refs: ReadonlyArray<string>,
  storage: Pick<Storage, "getItem" | "setItem">,
) {
  const previousDb = Object.getOwnPropertyDescriptor(globalThis, "indexedDB");
  const previousStorage = Object.getOwnPropertyDescriptor(
    globalThis,
    "localStorage",
  );
  const metadata = new Map(
    refs.map((ref) => [
      ref,
      {
        ...imageAsset(ref),
        bytes: undefined,
        personId: "owner",
        createdAtUnixMs: 0,
      },
    ]),
  );
  const data = new Set(refs);
  const database = {
    objectStoreNames: { contains: () => true },
    close: () => undefined,
    transaction: () => {
      const transaction = {
        oncomplete: null as null | (() => void),
        objectStore: (name: string) => ({
          index: () => ({
            getAllKeys: () =>
              fakeRequest(
                [...(name === "asset_metadata" ? metadata.keys() : data)].map(
                  (ref) => ["owner", ref],
                ),
              ),
            getAll: () => fakeRequest([...metadata.values()]),
          }),
          delete: (key: unknown) => {
            const ref = (key as string[])[1];
            if (ref === undefined)
              throw new Error("Missing inventory reference");
            if (name === "asset_metadata") metadata.delete(ref);
            else data.delete(ref);
          },
        }),
      };
      queueMicrotask(() => transaction.oncomplete?.());
      return transaction;
    },
  };
  closePixelRoomAssetDatabase();
  Object.defineProperty(globalThis, "indexedDB", {
    configurable: true,
    value: { open: () => fakeRequest(database) },
  });
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  return {
    metadata,
    restore: () => {
      closePixelRoomAssetDatabase();
      restoreGlobal("indexedDB", previousDb);
      restoreGlobal("localStorage", previousStorage);
    },
  };
}

function fakeRequest<T>(result: T) {
  const request = { result, onsuccess: null as null | (() => void) };
  queueMicrotask(() => request.onsuccess?.());
  return request;
}

function restoreGlobal(
  name: string,
  descriptor: PropertyDescriptor | undefined,
): void {
  if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
  else Object.defineProperty(globalThis, name, descriptor);
}

function deferred<T>(): { promise: Promise<T>; resolve(value: T): void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

async function flush(): Promise<void> {
  for (let step = 0; step < 12; step += 1) await Promise.resolve();
}
