import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import type { PdiHostSourceRefV1, PdiSoftwareSourceRefV1 } from "../../../.tmp/yichen-contracts/index.js";
import { PersonalPixelAiAppearance, PERSONAL_APPEARANCE_DESCRIBE, PERSONAL_APPEARANCE_MANIFEST_READ, PERSONAL_APPEARANCE_ASSET_READ,
  personalPixelSourceKey, type PersonalAppearanceRead } from "../src/platform/personal-pixel-ai-appearance.js";
import { parsePersonalPixelProjection, PersonalPixelProjectionRenderer } from "../src/platform/personal-pixel-source-projection.js";

const HOST: PdiHostSourceRefV1 = { person_id: "a".repeat(64), device_id: "b".repeat(32), source_workspace_id: "c".repeat(32) };
const SOURCE: PdiSoftwareSourceRefV1 = { person_id: HOST.person_id, device_id: "d".repeat(32),
  source_workspace_id: `${"same-full-prefix".repeat(10)}-first`, software_id: "beichen" };
const SECOND = { ...SOURCE, source_workspace_id: `${"same-full-prefix".repeat(10)}-second` };
const VERSION = "e".repeat(64); const ACTOR = "f".repeat(32);
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO/aIuMAAAAASUVORK5CYII=", "base64");
const SHA = createHash("sha256").update(PNG).digest("hex"); const ASSET = SHA.slice(0, 32);
const signal = () => new AbortController().signal;

/** Simulates only the existing native IPC projection, not native authority or H2. */
class NativeResource {
  calls: string[] = []; pngBytes = 0; tasks = 0; receipts = 0; blob = false;
  attack: ((operation: string, value: Record<string, unknown>) => void) | undefined;
  content = JSON.stringify({ character: { id: "original-source", ownerId: HOST.person_id, name: "Source AI", image: { kind: "asset", assetRef: ASSET, width: 1, height: 1 } },
    assets: [{ asset_id: ASSET, sha256: SHA, byte_length: PNG.length, mime_type: "image/png" }] });
  read: PersonalAppearanceRead = async (operation, args) => {
    this.calls.push(operation);
    let value: Record<string, unknown>;
    const source = args.source_ref as PdiSoftwareSourceRefV1;
    if (operation === PERSONAL_APPEARANCE_DESCRIBE) value = { source_ref: source, host_source_ref: HOST, content_version: VERSION, selection_revision: VERSION,
      total_byte_length: Buffer.byteLength(this.content), unique_uploaded_asset_bytes: 0 };
    else if (operation === PERSONAL_APPEARANCE_MANIFEST_READ) {
      const offset = Number(args.byte_offset); const bytes = Buffer.from(this.content); let end = Math.min(bytes.length, offset + Number(args.max_bytes));
      while (end < bytes.length && (bytes[end]! & 0xc0) === 0x80) end--;
      value = { source_ref: source, content_version: VERSION, selection_revision: VERSION, total_byte_length: bytes.length,
        byte_offset: offset, next_byte_offset: end, eof: end === bytes.length, cached: false, fragment: bytes.subarray(offset, end).toString("utf8") };
    } else if (operation === PERSONAL_APPEARANCE_ASSET_READ) {
      if (!this.blob) { this.blob = true; this.pngBytes += PNG.length; this.tasks++; this.receipts += 2; }
      const offset = Number(args.byte_offset); const end = Math.min(PNG.length, offset + Number(args.max_bytes));
      value = { source_ref: source, content_version: VERSION, asset_id: ASSET, sha256: SHA, byte_length: PNG.length, cached: false,
        range: { asset_id: ASSET, byte_offset: offset, next_byte_offset: end, eof: end === PNG.length, bytes_base64: PNG.subarray(offset, end).toString("base64url") } };
    } else throw new Error("No unrelated resource");
    this.attack?.(operation, value); return value;
  };
}
function actor(source = SOURCE) {
  const id = `beichen:pdi-${createHash("sha256").update(JSON.stringify(["personal-pixel-source.v1", HOST, source, ACTOR])).digest("hex")}`;
  return { id, actor_id: ACTOR, source_ref: source, display_name: "Native source AI", workspace_display_name: "Source workspace", visible: true,
    connection: { connection_state: "connected", last_authenticated_contact_at_unix_ms: 100, connected_until_unix_ms: 1_200_100, source_now_unix_ms: 1000 },
    presence: { map_id: "home", position: { column: 2, row: 3 }, pose: "standing", direction: "down", action: "idle", status_text: "",
      furniture_instance_id: null, use_point_id: null, ttl_ms: 600_000 }, position_revision: 7, updated_at_unix_ms: 900, appearance_version: VERSION };
}
function page(rows = [actor()]) { return { version: 1, host_source_ref: HOST, world_revision: 4, source_now_unix_ms: 1000, actors: rows }; }

test("Personal source renderer keeps full source identity, original PNG bytes and zero image retransmission on cache hit", async (t) => {
  const started = performance.now(); const native = new NativeResource(); const appearances = new PersonalPixelAiAppearance(native.read);
  const first = await appearances.character(HOST, SOURCE, VERSION, signal());
  const second = await appearances.character(HOST, SECOND, VERSION, signal());
  assert.equal(first.image.kind, "asset"); assert.equal(second.image.kind, "asset");
  if (first.image.kind !== "asset" || second.image.kind !== "asset") throw new Error("Controlled asset expected");
  assert.notEqual(first.image.assetRef, second.image.assetRef); assert.notEqual(first.id, second.id);
  const metadataCalls = native.calls.length;
  assert.equal(await appearances.character(HOST, SOURCE, VERSION, signal()), first); assert.equal(native.calls.length, metadataCalls);
  const lease = await appearances.open(first.image.assetRef, signal()); assert.deepEqual(lease.asset.bytes, new Uint8Array(PNG)); lease.release();
  const before = native.pngBytes; const again = await appearances.open(second.image.assetRef, signal()); again.release();
  assert.equal(native.pngBytes - before, 0); assert.equal(native.tasks, 1); assert.equal(native.receipts, 2);
  appearances.retain(new Map([[personalPixelSourceKey(HOST, SECOND), VERSION]]));
  assert.equal(appearances.hasAsset(first.image.assetRef), true, "retired opaque ref stays routed here, never to an unrelated local asset");
  await assert.rejects(appearances.open(first.image.assetRef, signal()));
  assert.equal(second.ownerId, SOURCE.person_id);
  t.diagnostic(`UI IPC fixture metadata_calls=${metadataCalls} png_bytes=${native.pngBytes} cache_hit_png_bytes=0 tasks=${native.tasks} receipts=${native.receipts} retries=0 layers=2 elapsed_ms=${(performance.now() - started).toFixed(2)}; not native/H2 evidence`);
});

test("Personal source manifest and PNG assembler reject cross-source, host, version, offset and digest substitution", async () => {
  for (const attack of [
    (operation: string, data: Record<string, unknown>) => { if (operation === PERSONAL_APPEARANCE_DESCRIBE) data.source_ref = SECOND; },
    (operation: string, data: Record<string, unknown>) => { if (operation === PERSONAL_APPEARANCE_DESCRIBE) data.host_source_ref = { ...HOST, device_id: "1".repeat(32) }; },
    (operation: string, data: Record<string, unknown>) => { if (operation === PERSONAL_APPEARANCE_MANIFEST_READ) data.content_version = "2".repeat(64); },
    (operation: string, data: Record<string, unknown>) => { if (operation === PERSONAL_APPEARANCE_MANIFEST_READ) data.next_byte_offset = 1; },
    (operation: string, data: Record<string, unknown>) => { if (operation === PERSONAL_APPEARANCE_MANIFEST_READ) data.cached = true; },
  ]) {
    const wire = new NativeResource(); wire.attack = attack;
    await assert.rejects(new PersonalPixelAiAppearance(wire.read).character(HOST, SOURCE, VERSION, signal()));
  }
  const wire = new NativeResource(); const appearances = new PersonalPixelAiAppearance(wire.read);
  const shape = await appearances.character(HOST, SOURCE, VERSION, signal());
  if (shape.image.kind !== "asset") throw new Error("Controlled asset expected");
  wire.attack = (operation, data) => { if (operation === PERSONAL_APPEARANCE_ASSET_READ) (data.range as Record<string, unknown>).bytes_base64 = Buffer.alloc(PNG.length).toString("base64url"); };
  await assert.rejects(appearances.open(shape.image.assetRef, signal()));
});

test("Personal source same-world projection is independent and expires at actual contact without moving or view-close disconnect", async (t) => {
  let now = 1000; t.mock.method(Date, "now", () => now);
  const wire = new NativeResource(); const appearances = new PersonalPixelAiAppearance(wire.read); const renderer = new PersonalPixelProjectionRenderer(appearances);
  const snapshot = parsePersonalPixelProjection(page([actor(), actor(SECOND)]), HOST.person_id, HOST.source_workspace_id);
  const visible = await renderer.project(snapshot, now, signal()); assert.equal(visible.length, 2); assert.notEqual(visible[0]!.id, visible[1]!.id);
  assert.deepEqual(visible[0]!.position, { column: 2, row: 3 });
  const calls = wire.calls.length; now = 1_200_101;
  assert.deepEqual(await renderer.project(snapshot, now, signal()), []); assert.equal(wire.calls.length, calls, "same contact cannot renew by reread or load images");
  assert.equal(snapshot.rows[0]!.revision, 7); assert.deepEqual(snapshot.rows[0]!.presence.position, { column: 2, row: 3 });
  renderer.clear(); assert.equal(wire.calls.length, calls, "closing display performs no connectivity mutation");
  for (const value of [
    { ...page(), host_source_ref: { ...HOST, person_id: "1".repeat(64) } },
    page([{ ...actor(), source_ref: { ...SOURCE, device_id: HOST.device_id, source_workspace_id: HOST.source_workspace_id } }]),
    { ...page(), actors: [{ ...actor(), connection: null }] },
  ]) assert.throws(() => parsePersonalPixelProjection(value, HOST.person_id, HOST.source_workspace_id));
});

test("Personal renderer consumes original producer UTF8 and serde float vector without creating another version hash", async () => {
  const fixture = JSON.parse(readFileSync("crates/yichen-interconnect/tests/fixtures/personal_appearance_metadata_v1.json", "utf8")) as {
    source_ref: PdiSoftwareSourceRefV1; content_version: string; content_encoded: string; describe: Record<string, unknown>;
    reads: Array<{ response: Record<string, unknown> }>;
  };
  assert.match(fixture.content_encoded, /1\.0,-0\.0/);
  assert.notEqual(JSON.stringify(JSON.parse(fixture.content_encoded)), fixture.content_encoded);
  assert.equal(fixture.reads[0]!.response.cached, true); assert.equal(fixture.reads[0]!.response.eof, false);
  let calls = 0;
  const read: PersonalAppearanceRead = async (operation, args) => {
    calls++;
    if (operation === PERSONAL_APPEARANCE_DESCRIBE) return fixture.describe;
    assert.equal(operation, PERSONAL_APPEARANCE_MANIFEST_READ); assert.equal(args.byte_offset, 0); assert.equal(args.known_version, null);
    return { source_ref: fixture.source_ref, content_version: fixture.content_version, selection_revision: fixture.content_version,
      byte_offset: 0, next_byte_offset: Buffer.byteLength(fixture.content_encoded), total_byte_length: Buffer.byteLength(fixture.content_encoded),
      cached: false, eof: true, fragment: fixture.content_encoded };
  };
  const appearance = new PersonalPixelAiAppearance(read);
  const shape = await appearance.character(HOST, fixture.source_ref, fixture.content_version, signal());
  assert.equal(shape.name, "\u754c"); assert.equal(calls, 2);
});
