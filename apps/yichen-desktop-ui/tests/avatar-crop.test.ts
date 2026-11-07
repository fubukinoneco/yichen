import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { CommandEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import {
  selectProfileAvatar,
  type ProfileAvatarAssetPorts,
} from "../src/components/profile/profile-avatar-assets.js";
import { importVisualImageAsset, type AvatarCrop } from "../src/platform/visual-image-assets.js";

const personId = "a".repeat(64);
const crop: AvatarCrop = { source_width: 800, source_height: 400, x: 200, y: 0, size: 400 };
const descriptor = { asset_id: `visual-${"b".repeat(32)}`, mime_type: "image/png", size_bytes: 512, display_name: "avatar.png" };

function ports(overrides: Partial<ProfileAvatarAssetPorts> = {}): ProfileAvatarAssetPorts {
  return {
    select: async (request) => ({ request_id: request.request_id, status: "selected", selection_id: "selection-1",
      items: [{ item_ref: "item-1", display_name: "avatar.png", kind: "file", size_bytes: 3 }], expires_at_unix_ms: Date.now() + 60_000 }),
    source: (_item, sizeBytes) => ({ sizeBytes, maxRangeBytes: 1_048_576, readRange: async (_offset, length) => new Uint8Array(length) }),
    crop: async () => ({ crop, staticFrame: false }),
    release: async (itemRefs) => ({ released_item_refs: [...itemRefs] }),
    import: async () => descriptor,
    remove: async () => {},
    ...overrides,
  };
}

test("shared square crop clamps integer coordinates within oriented source dimensions", () => {
  for (const [width, height] of [[800, 400], [400, 800], [1, 1], [8192, 3906]] as const) {
    for (const zoom of [1, 1.01, 2, 8, 100]) {
      for (const center of [-100_000, 0, 100_000]) {
        const value = globalThis.YichenAvatarCrop.squareCrop(width, height, zoom, center, center);
        assert.equal(value.source_width, width);
        assert.equal(value.source_height, height);
        assert.ok(Object.values(value).every(Number.isSafeInteger));
        assert.ok(value.size >= 1 && value.x >= 0 && value.y >= 0);
        assert.ok(value.x + value.size <= width && value.y + value.size <= height);
      }
    }
  }
  assert.throws(() => globalThis.YichenAvatarCrop.squareCrop(8193, 1), /无效/);
  assert.throws(() => globalThis.YichenAvatarCrop.squareCrop(8192, 4001), /无效/);
});

test("profile reads a bounded source in one MiB ranges before confirmation and imports only the crop", async () => {
  const reads: Array<[number, number]> = [], effects: string[] = [];
  const total = 3 * 1_048_576 + 7;
  const selected = await selectProfileAvatar(personId, ports({
    select: async (request) => ({ request_id: request.request_id, status: "selected", selection_id: "selection-1",
      items: [{ item_ref: "item-1", display_name: "large.png", kind: "file", size_bytes: total }], expires_at_unix_ms: Date.now() + 60_000 }),
    source: (_item, sizeBytes, options) => {
      assert.equal(sizeBytes, total);
      assert.equal(options?.maxBytes, 64 * 1024 * 1024);
      return { sizeBytes, maxRangeBytes: 1_048_576, readRange: async (offset, length) => {
        reads.push([offset, length]); return new Uint8Array(length);
      } };
    },
    crop: async (blob) => { assert.equal(blob.size, total); effects.push("confirmed"); return { crop, staticFrame: false }; },
    import: async (owner, item, value) => {
      assert.equal(owner.id, `profile.avatar:${personId}`); assert.equal(item, "item-1");
      assert.deepEqual(value, crop); effects.push("import"); return descriptor;
    },
  }));
  assert.equal(selected?.descriptor, descriptor);
  assert.deepEqual(reads, [[0, 1_048_576], [1_048_576, 1_048_576], [2 * 1_048_576, 1_048_576], [3 * 1_048_576, 7]]);
  assert.deepEqual(effects, ["confirmed", "import"]);
});

test("profile cancellation, stale identity, failed decode and aborted read never import", async () => {
  let imports = 0;
  const importing = async () => { imports++; return descriptor; };
  assert.equal(await selectProfileAvatar(personId, ports({ crop: async () => null, import: importing })), null);
  let active = true;
  assert.equal(await selectProfileAvatar(personId, ports({
    crop: async () => { active = false; return { crop, staticFrame: false }; }, import: importing,
  }), { isCurrent: () => active }), null);
  await assert.rejects(selectProfileAvatar(personId, ports({ crop: async () => { throw new Error("decode failed"); }, import: importing })), /decode failed/);
  const controller = new AbortController();
  let reads = 0;
  assert.equal(await selectProfileAvatar(personId, ports({
    source: (_item, sizeBytes) => ({ sizeBytes, maxRangeBytes: 1_048_576, readRange: async (_offset, length) => {
      reads++; controller.abort(); return new Uint8Array(length);
    } }), import: importing,
  }), { signal: controller.signal }), null);
  assert.equal(reads, 1);
  assert.equal(imports, 0);
});

test("profile preserves imported descriptor for the existing stale-result cleanup boundary", async () => {
  let active = true;
  const result = await selectProfileAvatar(personId, ports({ import: async () => { active = false; return descriptor; } }), { isCurrent: () => active });
  assert.equal(result?.descriptor, descriptor);
  assert.equal(result?.owner.id, `profile.avatar:${personId}`);
});

test("profile releases selected opaque references after cancel, stale selection, errors and success", async () => {
  const released: string[][] = [];
  const releasing = async (items: readonly string[]) => { released.push([...items]); return { released_item_refs: [...items] }; };
  await selectProfileAvatar(personId, ports({ crop: async () => null, release: releasing }));
  let current = true;
  const stalePorts = ports({ release: releasing });
  const select = stalePorts.select;
  await selectProfileAvatar(personId, { ...stalePorts, select: async (...args) => {
    const selection = await select(...args); current = false; return selection;
  } }, { isCurrent: () => current });
  await assert.rejects(selectProfileAvatar(personId, ports({ crop: async () => { throw new Error("decode failed"); }, release: releasing })), /decode failed/);
  await selectProfileAvatar(personId, ports({ release: releasing }));
  assert.deepEqual(released, [["item-1"], ["item-1"], ["item-1"], ["item-1"]]);
  const result = await selectProfileAvatar(personId, ports({ release: async () => { throw new Error("release unavailable"); } }));
  assert.equal(result?.descriptor, descriptor);
});

test("visual asset crop wire is opt-in, profile-only and rejects invalid bounds before IPC", async () => {
  const before = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: { crypto: globalThis.crypto } });
  const calls: Record<string, unknown>[] = [];
  try {
    mockIPC((command, payload) => {
      const request = (payload as { request: CommandEnvelope<Record<string, unknown>> }).request;
      assert.equal(command, "visual_asset_import");
      calls.push(request.payload);
      return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
        outcome: { status: "succeeded", data: descriptor } };
    });
    const owner = { kind: "global", id: `profile.avatar:${personId}` } as const;
    await importVisualImageAsset(owner, "item-1");
    assert.equal(Object.hasOwn(calls[0]!, "avatar_crop"), false);
    await importVisualImageAsset(owner, "item-1", crop);
    assert.deepEqual(calls[1]?.avatar_crop, crop);
    await assert.rejects(importVisualImageAsset({ kind: "instance", id: owner.id }, "item-1", crop), /owner_invalid/);
    await assert.rejects(importVisualImageAsset({ kind: "global", id: "background" }, "item-1", crop), /owner_invalid/);
    for (const invalid of [{ ...crop, x: 401 }, { ...crop, size: 0 }, { ...crop, y: -1 }, { ...crop, size: 1.5 }, { ...crop, source_height: 8193 }]) {
      await assert.rejects(importVisualImageAsset(owner, "item-1", invalid), /crop_invalid/);
    }
    assert.equal(calls.length, 2);
  } finally {
    clearMocks();
    if (before) Object.defineProperty(globalThis, "window", before);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
