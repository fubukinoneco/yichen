import assert from "node:assert/strict";
import test from "node:test";
import { createHash, webcrypto } from "node:crypto";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

globalThis.crypto ??= webcrypto;
const built = await build({
  entryPoints: [fileURLToPath(new URL("../frontend/src/pixel-native-media-port.ts", import.meta.url))],
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true,
});
const { createPixelNativeMediaPort } = await import(
  `data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`,
);
const selection = { scope_epoch: "epoch-1", workspace_id: "a".repeat(32), source_revision: "source-1" };
const member = "b".repeat(32);
const person = "c".repeat(64);
const version = "d".repeat(64);
const view = "e".repeat(32);
const lease = "f".repeat(32);
const image = new Uint8Array([137, 80, 78, 71, 1, 2, 3]);
const sha = createHash("sha256").update(image).digest("hex");
const asset = sha.slice(0, 32);
const signal = () => new AbortController().signal;

function fixture(overrides = {}, reader) {
  const frame = () => ({ kind: "asset", assetRef: asset, width: 1, height: 1 });
  const document = {
    character: {
      id: "published-character", ownerId: person, name: "Native appearance", image: frame(),
      characterAnimations: Object.fromEntries(["idle", "walk", "sit", "lie", "work", "work-seated", "exercise"].map(action => [action, {
        frames: Array.from({ length: 10 }, frame), frameDurationMs: 1_000, loop: true,
        directions: Object.fromEntries(["down", "up", "left", "right"].map(direction => [direction, Array.from({ length: 10 }, frame)])),
      }])),
    },
    assets: [{ asset_id: asset, owner_member_id: member, purpose: "material", asset_kind: "image",
      mime_type: "image/png", state: "ready", sha256: sha, byte_length: image.length, display_name: "native.png",
      created_at_unix_ms: 1, updated_at_unix_ms: 1 }],
  };
  const encoded = Buffer.from(JSON.stringify(document), "utf8");
  const calls = [];
  const released = [];
  const close = [];
  const opened = () => ({ view_id: view, lease_id: lease, member_id: member, content_version: version, asset_id: asset,
    url: `http://yichen-media.localhost/pixel/${view}/${lease}`, mime_type: "image/png", size_bytes: image.length,
    sha256: sha, receive_resources_draining: null });
  const bridge = {
    async pixelAppearanceOpenView(selected) { assert.deepEqual(selected, selection); calls.push("view"); return { view_id: view }; },
    async pixelAppearanceDescribe(selected, viewId, memberId) {
      assert.deepEqual(selected, selection); assert.equal(viewId, view); assert.equal(memberId, member); calls.push("describe");
      return { member_id: member, person_id: person, content_version: version, total_byte_length: encoded.length };
    },
    async pixelAppearanceManifestPart(selected, viewId, memberId, contentVersion, offset) {
      assert.deepEqual(selected, selection); assert.equal(viewId, view); assert.equal(memberId, member); assert.equal(contentVersion, version);
      calls.push("manifest");
      let end = Math.min(offset + 16 * 1024, encoded.length);
      while (end < encoded.length && (encoded[end] & 0xc0) === 0x80) end--;
      return { member_id: member, person_id: person, content_version: version, total_byte_length: encoded.length,
        byte_offset: offset, next_byte_offset: end, eof: end === encoded.length, cached: false,
        fragment: encoded.subarray(offset, end).toString("utf8") };
    },
    async pixelAppearanceOpen(selected, viewId, request) {
      assert.deepEqual(selected, selection); assert.equal(viewId, view);
      assert.deepEqual(request, { member_id: member, content_version: version, asset_id: asset });
      calls.push("open"); return opened();
    },
    async pixelAppearanceRelease(selected, viewId, leaseId) { assert.deepEqual(selected, selection); released.push([viewId, leaseId]); },
    async pixelAppearanceClose(selected, viewId) { assert.deepEqual(selected, selection); close.push(viewId); },
    ...overrides,
  };
  const reads = [];
  const read = reader ?? (async (url, size) => {
    reads.push([url, size]); return new Uint8Array(image);
  });
  const media = createPixelNativeMediaPort(selection, bridge, read);
  return { ...media, bridge, calls, reads, released, close, opened, document, encoded };
}

test("appearance keeps original namespace/validator but consumes native canonical image capability, never legacy body IPC", async () => {
  const wire = fixture();
  const character = await wire.appearances.character(member, version, signal());
  assert.equal(character.ownerId, person);
  assert.equal(character.id, `appearance:${member}:${version.slice(0, 32)}`);
  const expectedRef = createHash("sha256").update(`appearance:${selection.workspace_id}:${member}:${version}:${asset}`).digest("hex").slice(0, 32);
  assert.equal(character.image.assetRef, expectedRef);
  assert.ok(wire.calls.filter(call => call === "manifest").length > 1);
  const manifests = wire.calls.filter(call => call === "manifest").length;
  assert.equal(await wire.appearances.character(member, version, signal()), character);
  assert.equal(wire.calls.filter(call => call === "describe").length, 2, "retained descriptors still require current native authorization");
  assert.equal(wire.calls.filter(call => call === "manifest").length, manifests);
  const opened = await wire.appearances.open(expectedRef, signal());
  assert.deepEqual(opened.asset.bytes, image);
  assert.equal(wire.reads.length, 1);
  assert.equal(wire.calls.filter(call => call === "open").length, 1);
  opened.release(); opened.release();
  assert.deepEqual(Array.from(opened.asset.bytes), Array(image.length).fill(0));
  assert.deepEqual(wire.released, [[view, lease]]);
  for (const input of Object.keys(built.metafile.inputs)) assert.doesNotMatch(input, /(?:native\.ts|@tauri|ipc-client|server-pixel-room-assets|file-picker)/u);
  assert.doesNotMatch(built.outputFiles[0].text, /appearance\.asset\.read|bytes_base64|atob\(/u);
  await assert.rejects(wire.openImage(asset, signal()), /canonical_world_image_unavailable/u);
  wire.appearances.clear();
});

test("native reply must bind exact view/member/version/object/digest/length and managed URL before display read", async () => {
  for (const attack of [
    { url: "https://host.invalid/private.png" },
    { url: `http://yichen-media.localhost/pixel/${view}/${lease}?path=private` },
    { mime_type: "image/jpeg" }, { sha256: "0".repeat(64) },
    { size_bytes: image.length + 1 }, { member_id: "0".repeat(32) },
    { content_version: "0".repeat(64) }, { asset_id: "0".repeat(32) },
  ]) {
    const wire = fixture();
    wire.bridge.pixelAppearanceOpen = async () => ({ ...wire.opened(), ...attack });
    const character = await wire.appearances.character(member, version, signal());
    await assert.rejects(wire.appearances.open(character.image.assetRef, signal()), /appearance_invalid_source_payload/u);
    assert.equal(wire.reads.length, 0);
    assert.deepEqual(wire.released, [[view, lease]]);
    wire.appearances.clear();
  }
});

test("late canonical open after display abort releases the capability without issuing cancel or new transfer", async () => {
  let complete;
  let started;
  const entered = new Promise(resolve => { started = resolve; });
  const wire = fixture({ pixelAppearanceOpen: () => new Promise(resolve => { complete = resolve; started(); }) });
  const character = await wire.appearances.character(member, version, signal());
  const controller = new AbortController();
  const opening = wire.appearances.open(character.image.assetRef, controller.signal);
  await entered;
  controller.abort();
  complete(wire.opened());
  await assert.rejects(opening, error => error.name === "AbortError");
  assert.equal(wire.reads.length, 0);
  assert.deepEqual(wire.released, [[view, lease]]);
  assert.ok(Object.keys(wire.bridge).every(name => !/cancel|transfer|enqueue/u.test(name)));
  wire.appearances.clear();
});

test("retention/close retire display bytes and late metadata but do not claim old data under new appearance version", async () => {
  const wire = fixture();
  wire.appearances.retain(new Map([[member, version]]));
  const character = await wire.appearances.character(member, version, signal());
  const opened = await wire.appearances.open(character.image.assetRef, signal());
  wire.appearances.retain(new Map([[member, "0".repeat(64)]]));
  assert.equal(wire.appearances.hasAsset(character.image.assetRef), false);
  assert.deepEqual(Array.from(opened.asset.bytes), Array(image.length).fill(0));
  await assert.rejects(wire.appearances.open(character.image.assetRef, signal()), /appearance_invalid_source_payload/u);
  wire.appearances.clear();
  await Promise.resolve(); await Promise.resolve();
  assert.deepEqual(wire.close, [view]);
  await assert.rejects(wire.appearances.character(member, version, signal()), /disposed/u);
  assert.deepEqual(wire.released, [[view, lease]]);
});

test("production managed-image reader is bounded and never accepts an overlong or non-image response", async () => {
  const originalFetch = globalThis.fetch;
  try {
    for (const [overlong, mime] of [[false, "image/png"], [true, "image/png"], [false, "image/jpeg"]]) {
      const wire = fixture();
      const media = createPixelNativeMediaPort(selection, wire.bridge);
      const character = await media.appearances.character(member, version, signal());
      const calls = [];
      globalThis.fetch = async (url, options) => {
        calls.push([url, options]);
        return new Response(new Uint8Array(overlong ? [...image, 9] : image), {
          status: 200, headers: { "Content-Type": mime, "Content-Length": String(image.length) },
        });
      };
      if (overlong || mime !== "image/png") await assert.rejects(media.appearances.open(character.image.assetRef, signal()), /appearance_invalid_source_payload/u);
      else {
        const opened = await media.appearances.open(character.image.assetRef, signal());
        assert.deepEqual(opened.asset.bytes, image); opened.release();
      }
      assert.equal(calls.length, 1);
      assert.equal(calls[0][0], wire.opened().url);
      assert.equal(calls[0][1].credentials, "omit");
      assert.equal(calls[0][1].redirect, "error");
      media.appearances.clear();
    }
  } finally { globalThis.fetch = originalFetch; }
});

test("a rejected display registration can be retried by the next explicit refresh, without automatic replay", async () => {
  let attempts = 0;
  const wire = fixture({
    async pixelAppearanceOpenView() {
      if (++attempts === 1) throw "remote.control_busy";
      return { view_id: view };
    },
  });
  await assert.rejects(wire.appearances.character(member, version, signal()), error => error === "remote.control_busy");
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(attempts, 1);
  const character = await wire.appearances.character(member, version, signal());
  assert.equal(character.ownerId, person);
  assert.equal(attempts, 2);
  assert.equal(wire.calls.filter(call => call === "open").length, 0);
  wire.appearances.clear();
});
