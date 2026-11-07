import assert from "node:assert/strict";
import test from "node:test";

import {
  createServerPixelRoomAssetPort,
  PIXEL_ROOM_ASSET_DELETE_OPERATION,
  PIXEL_ROOM_ASSET_DESCRIBE_OPERATION,
  PIXEL_ROOM_ASSET_READ_RANGE_OPERATION,
  PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION,
  PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION,
  PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION,
  type ServerPixelRoomResourceInvoke,
  uploadServerPixelRoomAsset,
} from "../src/platform/server-pixel-room-assets.js";

const ASSET_ID = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OWNER_ID = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const UPLOAD_ID = "cccccccccccccccccccccccccccccccc";
const NOW = 1_800_000_000_000;

test("server pixel room assets upload and read in bounded memory-only ranges", async () => {
  const source = Uint8Array.from(
    { length: 100_000 },
    (_, index) => (index * 17) % 251,
  );
  const fake = new FakeResourceWire();
  const traps = installPersistenceTraps();
  try {
    const attachment = await uploadServerPixelRoomAsset(fake.invoke, {
      kind: "video",
      mimeType: "video/mp4",
      displayName: "clip.mp4",
      bytes: source,
    });
    assert.equal(attachment.asset.assetRef, ASSET_ID);
    assert.equal(
      fake.operations.filter(
        (operation) => operation === PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION,
      ).length,
      3,
    );
    await attachment.adopt();
    attachment.release();

    const port = createServerPixelRoomAssetPort(
      fake.invoke,
      unexpectedPicker(),
    );
    const opened = await port.open(
      { kind: "server_resource", reference: ASSET_ID },
      "video",
    );
    assert.notEqual(opened, null);
    assert.deepEqual(opened?.asset.bytes, source);
    assert.equal(
      fake.operations.filter(
        (operation) => operation === PIXEL_ROOM_ASSET_READ_RANGE_OPERATION,
      ).length,
      2,
    );
    const leasedBytes = opened?.asset.bytes;
    opened?.release();
    assert.equal(
      leasedBytes?.every((byte) => byte === 0),
      true,
    );
  } finally {
    traps.restore();
    source.fill(0);
  }
});

test("unadopted server assets are deleted and picker references are released", async () => {
  const fake = new FakeResourceWire();
  const selectedBytes = new Uint8Array([1, 2, 3, 4]);
  const released: string[][] = [];
  const port = createServerPixelRoomAssetPort(fake.invoke, {
    async select() {
      return {
        request_id: "request",
        status: "selected",
        selection_id: "selection",
        items: [
          {
            item_ref: "picker-file-ref",
            display_name: "picture.png",
            kind: "file",
          },
        ],
        expires_at_unix_ms: NOW + 60_000,
      };
    },
    async readFile() {
      return selectedBytes;
    },
    async releaseReferences(references) {
      released.push([...references]);
      return { released_item_refs: [...references] };
    },
  });

  const selection = await port.selectForAttachment("image");
  assert.notEqual(selection, null);
  assert.deepEqual(released, [["picker-file-ref"]]);
  assert.equal(
    selectedBytes.every((byte) => byte === 0),
    true,
  );
  await selection?.abort();
  assert.equal(
    fake.operations.includes(PIXEL_ROOM_ASSET_DELETE_OPERATION),
    true,
  );
  selection?.release();
});

test("server pixel room assets reject URL and local persistence locators", async () => {
  let invokes = 0;
  const port = createServerPixelRoomAssetPort(async () => {
    invokes += 1;
    throw new Error("unexpected");
  }, unexpectedPicker());
  await assert.rejects(
    port.open({ kind: "url", url: "https://example.test/video.mp4" }, "video"),
    /server resource/u,
  );
  await assert.rejects(
    port.open({ kind: "local_reference", reference: "pra_local" }, "image"),
    /server resource/u,
  );
  assert.equal(invokes, 0);
});

test("server asset rate-limit waits are bounded, retryable, and abortable", async () => {
  const bytes = new Uint8Array([7, 8, 9, 10]);
  const digest = await digestHex(bytes);
  let describeCalls = 0;
  const invoke: ServerPixelRoomResourceInvoke = async (request) => {
    if (request.operation === PIXEL_ROOM_ASSET_DESCRIBE_OPERATION) {
      describeCalls += 1;
      if (describeCalls === 1) {
        throw rateLimited(Date.now() + 5);
      }
      return {
        asset: metadata({
          state: "ready",
          kind: "image",
          mimeType: "image/png",
          displayName: "picture.png",
          byteLength: bytes.byteLength,
          sha256: digest,
        }),
      };
    }
    if (request.operation === PIXEL_ROOM_ASSET_READ_RANGE_OPERATION) {
      return {
        range: {
          asset_id: ASSET_ID,
          byte_offset: 0,
          bytes_base64: Buffer.from(bytes).toString("base64url"),
          next_byte_offset: bytes.byteLength,
          eof: true,
        },
      };
    }
    throw new Error(`unexpected operation: ${request.operation}`);
  };
  const port = createServerPixelRoomAssetPort(invoke, unexpectedPicker());
  const opened = await port.open(
    { kind: "server_resource", reference: ASSET_ID },
    "image",
  );
  assert.equal(describeCalls, 2);
  opened?.release();

  const controller = new AbortController();
  const blocked = createServerPixelRoomAssetPort(async () => {
    throw rateLimited(Date.now() + 60_000, 60_000);
  }, unexpectedPicker()).open(
    { kind: "server_resource", reference: ASSET_ID },
    "image",
    controller.signal,
  );
  const abortStartedAt = globalThis.performance.now();
  controller.abort();
  await assert.rejects(blocked, (error: unknown) => {
    return (
      error instanceof Error && "code" in error && error.code === "aborted"
    );
  });
  assert.ok(globalThis.performance.now() - abortStartedAt < 1_000);
});

test("legal 16 MiB and 32 MiB uploads ignore client clock skew", async () => {
  for (const clientClockSkewMs of [-10 * 60_000, 10 * 60_000]) {
    const clock = installAdvancingClock(NOW + clientClockSkewMs);
    try {
      for (const example of [
        {
          kind: "image" as const,
          mimeType: "image/png",
          displayName: "room.png",
          byteLength: 16 * 1024 * 1024,
          expectedRateLimits: 1,
        },
        {
          kind: "video" as const,
          mimeType: "video/mp4",
          displayName: "room.mp4",
          byteLength: 32 * 1024 * 1024,
          expectedRateLimits: 2,
        },
      ]) {
        const bytes = new Uint8Array(example.byteLength);
        const wire = createWindowLimitedUploadWire(NOW);
        const startedAt = clock.now();
        try {
          const selection = await uploadServerPixelRoomAsset(wire.invoke, {
            kind: example.kind,
            mimeType: example.mimeType,
            displayName: example.displayName,
            bytes,
          });
          await selection.adopt();
          assert.equal(wire.rateLimits(), example.expectedRateLimits);
          assert.equal(
            clock.now() - startedAt,
            example.expectedRateLimits * 60_000,
          );
        } finally {
          bytes.fill(0);
        }
      }
    } finally {
      clock.restore();
    }
  }
});

class FakeResourceWire {
  readonly operations: string[] = [];
  readonly chunks: Uint8Array<ArrayBuffer>[] = [];
  metadata: Record<string, unknown> | null = null;
  bytes = new Uint8Array();

  readonly invoke: ServerPixelRoomResourceInvoke = async (request) => {
    this.operations.push(request.operation);
    if (request.capability === "write") {
      assert.equal(request.idempotencyKey, request.arguments.mutation_id);
    } else {
      assert.equal(request.idempotencyKey, undefined);
    }
    if (request.operation === PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION) {
      this.metadata = metadata({
        state: "pending",
        kind: request.arguments.asset_kind,
        mimeType: request.arguments.mime_type,
        displayName: request.arguments.display_name,
        byteLength: request.arguments.byte_length,
        sha256: request.arguments.sha256,
      });
      return {
        upload_session: {
          upload_id: UPLOAD_ID,
          asset: this.metadata,
          received_byte_length: 0,
          expires_at_unix_ms: NOW + 60_000,
        },
      };
    }
    if (request.operation === PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION) {
      assert.equal(request.arguments.upload_id, UPLOAD_ID);
      const decoded = Buffer.from(
        String(request.arguments.chunk_base64),
        "base64url",
      );
      const bytes = new Uint8Array(decoded.byteLength);
      bytes.set(decoded);
      this.chunks.push(bytes);
      const received = this.chunks.reduce(
        (total, chunk) => total + chunk.byteLength,
        0,
      );
      return {
        progress: {
          upload_id: UPLOAD_ID,
          received_byte_length: received,
          expected_byte_length: this.metadata?.byte_length,
        },
      };
    }
    if (request.operation === PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION) {
      this.bytes = concatenate(this.chunks);
      this.metadata = { ...this.metadata, state: "ready" };
      return { asset: this.metadata };
    }
    if (request.operation === PIXEL_ROOM_ASSET_DESCRIBE_OPERATION) {
      return { asset: this.metadata };
    }
    if (request.operation === PIXEL_ROOM_ASSET_READ_RANGE_OPERATION) {
      const offset = Number(request.arguments.byte_offset);
      const maximum = Number(request.arguments.max_bytes);
      const chunk = this.bytes.subarray(offset, offset + maximum);
      const next = offset + chunk.byteLength;
      return {
        range: {
          asset_id: ASSET_ID,
          byte_offset: offset,
          bytes_base64: Buffer.from(chunk).toString("base64url"),
          next_byte_offset: next,
          eof: next === this.bytes.byteLength,
        },
      };
    }
    if (request.operation === PIXEL_ROOM_ASSET_DELETE_OPERATION) {
      this.metadata = { ...this.metadata, state: "removed" };
      return { asset: this.metadata };
    }
    throw new Error(`unexpected operation: ${request.operation}`);
  };
}

function metadata(input: {
  state: unknown;
  kind: unknown;
  mimeType: unknown;
  displayName: unknown;
  byteLength: unknown;
  sha256: unknown;
}) {
  return {
    asset_id: ASSET_ID,
    owner_member_id: OWNER_ID,
    purpose: "content",
    asset_kind: input.kind,
    mime_type: input.mimeType,
    display_name: input.displayName,
    byte_length: input.byteLength,
    sha256: input.sha256,
    state: input.state,
    created_at_unix_ms: NOW,
    updated_at_unix_ms: NOW,
  };
}

function concatenate(
  chunks: Uint8Array<ArrayBuffer>[],
): Uint8Array<ArrayBuffer> {
  const result = new Uint8Array(
    chunks.reduce((total, chunk) => total + chunk.byteLength, 0),
  );
  let offset = 0;
  for (const chunk of chunks) {
    result.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return result;
}

function unexpectedPicker() {
  return {
    async select(): Promise<never> {
      throw new Error("unexpected picker select");
    },
    async readFile(): Promise<never> {
      throw new Error("unexpected picker read");
    },
    async releaseReferences(): Promise<never> {
      throw new Error("unexpected picker release");
    },
  };
}

function installPersistenceTraps() {
  const names = ["localStorage", "indexedDB", "caches"] as const;
  const descriptors = names.map(
    (name) =>
      [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const,
  );
  for (const name of names) {
    Object.defineProperty(globalThis, name, {
      configurable: true,
      get() {
        throw new Error(`server asset path touched ${name}`);
      },
    });
  }
  return {
    restore() {
      for (const [name, descriptor] of descriptors) {
        if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
        else Object.defineProperty(globalThis, name, descriptor);
      }
    },
  };
}

function rateLimited(retryAfterUnixMs: number, retryAfterMs?: number): Error {
  return Object.assign(new Error("rate limited"), {
    code: "remote.resource_rate_limited",
    retryAfterUnixMs,
    ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
  });
}

function createWindowLimitedUploadWire(serverStartedAtUnixMs: number) {
  let requestsInWindow = 0;
  let rateLimitCount = 0;
  let serverNowUnixMs = serverStartedAtUnixMs;
  let receivedByteLength = 0;
  let asset: Record<string, unknown> | null = null;
  let rejectedRequest: Parameters<ServerPixelRoomResourceInvoke>[0] | null =
    null;
  const invoke: ServerPixelRoomResourceInvoke = async (request) => {
    if (requestsInWindow === 256) {
      requestsInWindow = 0;
      rateLimitCount += 1;
      rejectedRequest = request;
      serverNowUnixMs += 60_000;
      throw rateLimited(serverNowUnixMs, 60_000);
    }
    if (rejectedRequest !== null) {
      assert.equal(request, rejectedRequest);
      rejectedRequest = null;
    }
    requestsInWindow += 1;
    if (request.operation === PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION) {
      asset = metadata({
        state: "pending",
        kind: request.arguments.asset_kind,
        mimeType: request.arguments.mime_type,
        displayName: request.arguments.display_name,
        byteLength: request.arguments.byte_length,
        sha256: request.arguments.sha256,
      });
      return {
        upload_session: {
          upload_id: UPLOAD_ID,
          asset,
          received_byte_length: 0,
          expires_at_unix_ms: NOW + 24 * 60 * 60 * 1_000,
        },
      };
    }
    if (request.operation === PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION) {
      assert.equal(request.arguments.byte_offset, receivedByteLength);
      const encoded = String(request.arguments.chunk_base64);
      receivedByteLength += Math.floor((encoded.length * 3) / 4);
      return {
        progress: {
          upload_id: UPLOAD_ID,
          received_byte_length: receivedByteLength,
          expected_byte_length: asset?.byte_length,
        },
      };
    }
    if (request.operation === PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION) {
      assert.equal(receivedByteLength, asset?.byte_length);
      asset = { ...asset, state: "ready" };
      return { asset };
    }
    throw new Error(`unexpected operation: ${request.operation}`);
  };
  return {
    invoke,
    rateLimits: () => rateLimitCount,
  };
}

function installAdvancingClock(startedAt: number) {
  const originalDateNow = Date.now;
  const originalSetTimeout = globalThis.setTimeout;
  const originalClearTimeout = globalThis.clearTimeout;
  const cancelled = new Set<unknown>();
  let now = startedAt;
  Date.now = () => now;
  globalThis.setTimeout = ((
    callback: (...args: unknown[]) => void,
    delay?: number,
    ...args: unknown[]
  ) => {
    const handle = Symbol("advancing-clock-timeout");
    now += Math.max(0, Number(delay ?? 0));
    globalThis.queueMicrotask(() => {
      if (!cancelled.has(handle)) callback(...args);
    });
    return handle;
  }) as unknown as typeof globalThis.setTimeout;
  globalThis.clearTimeout = ((handle: unknown) => {
    cancelled.add(handle);
  }) as typeof globalThis.clearTimeout;
  return {
    now: () => now,
    restore() {
      Date.now = originalDateNow;
      globalThis.setTimeout = originalSetTimeout;
      globalThis.clearTimeout = originalClearTimeout;
    },
  };
}

async function digestHex(bytes: Uint8Array): Promise<string> {
  const owned = new Uint8Array(bytes.byteLength);
  owned.set(bytes);
  const digest = new Uint8Array(
    await globalThis.crypto.subtle.digest("SHA-256", owned),
  );
  owned.fill(0);
  return Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}
