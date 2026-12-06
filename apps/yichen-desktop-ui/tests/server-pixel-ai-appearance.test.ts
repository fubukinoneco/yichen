import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { CHARACTER_ACTION_IDS } from "../src/modules/pixel-room/world-model.js";
import {
  APPEARANCE_ASSET_READ,
  APPEARANCE_MANIFEST_READ,
  ServerPixelAiAppearance,
} from "../src/platform/server-pixel-ai-appearance.js";
import type { ServerPixelRoomResourceInvoke } from "../src/platform/server-pixel-room-assets.js";

const WORKSPACE = "a".repeat(32);
const MEMBER = "b".repeat(32);
const PERSON = "c".repeat(64);
const VERSION = "d".repeat(64);
const IMAGE = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO/aIuMAAAAASUVORK5CYII=",
  "base64",
);
const DIGEST = createHash("sha256").update(IMAGE).digest("hex");
const ASSET = DIGEST.slice(0, 32);
const signal = () => new AbortController().signal;

class Wire {
  member = MEMBER;
  version = VERSION;
  operations: string[] = [];
  manifestReads = 0;
  failRateLimitOnce = false;
  attack:
    | ((operation: string, data: Record<string, unknown>) => void)
    | undefined;
  document = {
    character: {
      id: "guest-selected-character",
      ownerId: PERSON,
      name: "\u{5317}\u{8fb0}",
      image: { kind: "asset", assetRef: ASSET, width: 1, height: 1 },
      characterAnimations: Object.fromEntries(
        CHARACTER_ACTION_IDS.map((action) => [
          action,
          {
            frames: Array.from({ length: 10 }, () => ({
              kind: "asset",
              assetRef: ASSET,
              width: 1,
              height: 1,
            })),
            frameDurationMs: 1000,
            loop: true,
            directions: Object.fromEntries(
              ["down", "up", "left", "right"].map((direction) => [
                direction,
                Array.from({ length: 10 }, () => ({
                  kind: "asset",
                  assetRef: ASSET,
                  width: 1,
                  height: 1,
                })),
              ]),
            ),
          },
        ]),
      ),
    },
    assets: [
      {
        asset_id: ASSET,
        owner_member_id: MEMBER,
        purpose: "material",
        asset_kind: "image",
        mime_type: "image/png",
        state: "ready",
        sha256: DIGEST,
        byte_length: IMAGE.length,
        display_name: "guest.png",
        created_at_unix_ms: 1,
        updated_at_unix_ms: 1,
      },
    ],
  };
  invoke: ServerPixelRoomResourceInvoke = async (request) => {
    this.operations.push(request.operation);
    assert.equal(request.capability, "read");
    assert.equal(request.arguments.member_id, this.member);
    assert.equal(request.arguments.content_version, this.version);
    if (this.failRateLimitOnce) {
      this.failRateLimitOnce = false;
      throw Object.assign(new Error("bounded media window"), {
        code: "remote.resource_rate_limited",
        retryAfterMs: 0,
      });
    }
    let data: Record<string, unknown>;
    const offset = Number(request.arguments.byte_offset);
    const max = Number(request.arguments.max_bytes);
    if (request.operation === APPEARANCE_MANIFEST_READ) {
      this.manifestReads++;
      const encoded = Buffer.from(JSON.stringify(this.document), "utf8");
      let end = Math.min(encoded.length, offset + max);
      while (end < encoded.length && (encoded[end]! & 0xc0) === 0x80) end--;
      data = {
        member_id: this.member,
        person_id: PERSON,
        content_version: this.version,
        total_byte_length: encoded.length,
        byte_offset: offset,
        next_byte_offset: end,
        eof: end === encoded.length,
        fragment: encoded.subarray(offset, end).toString("utf8"),
      };
    } else {
      assert.equal(request.operation, APPEARANCE_ASSET_READ);
      assert.equal(request.arguments.asset_id, ASSET);
      const end = Math.min(IMAGE.length, offset + max);
      data = {
        member_id: this.member,
        content_version: this.version,
        asset_id: ASSET,
        sha256: DIGEST,
        byte_length: IMAGE.length,
        range: {
          asset_id: ASSET,
          byte_offset: offset,
          next_byte_offset: end,
          eof: end === IMAGE.length,
          bytes_base64: IMAGE.subarray(offset, end).toString("base64url"),
        },
      };
    }
    this.attack?.(request.operation, data);
    return data;
  };
}

test("published appearance uses bounded UTF8 ranges and member/version-scoped render refs without changing identity", async () => {
  const wire = new Wire();
  const appearance = new ServerPixelAiAppearance(WORKSPACE, wire.invoke);
  const character = await appearance.character(MEMBER, VERSION, signal());
  assert.ok(
    wire.manifestReads > 1,
    "existing multi-action character packages cross manifest chunk boundaries",
  );
  assert.equal(character.ownerId, PERSON);
  assert.equal(character.name, wire.document.character.name);
  assert.equal(character.image.kind, "asset");
  if (character.image.kind !== "asset") throw new Error("asset shape");
  assert.notEqual(
    character.image.assetRef,
    ASSET,
    "guest PNG refs never route to an owner's unrelated native room asset",
  );
  const requests = wire.operations.length;
  assert.equal(
    await appearance.character(MEMBER, VERSION, signal()),
    character,
  );
  assert.equal(
    wire.operations.length,
    requests,
    "unchanged view descriptors are retained after authorized room presence reads",
  );
  const lease = await appearance.open(character.image.assetRef, signal());
  assert.deepEqual(lease.asset.bytes, new Uint8Array(IMAGE));
  lease.release();
  assert.ok(lease.asset.bytes?.every((byte) => byte === 0));
  const other = new Wire();
  other.member = "e".repeat(32);
  other.document.assets[0]!.owner_member_id = other.member;
  const otherCharacter = await new ServerPixelAiAppearance(
    WORKSPACE,
    other.invoke,
  ).character(other.member, VERSION, signal());
  assert.notDeepEqual(
    otherCharacter.image,
    character.image,
    "same image bytes do not merge member authority",
  );
  const otherSource = await new ServerPixelAiAppearance(
    "f".repeat(32),
    wire.invoke,
  ).character(MEMBER, VERSION, signal());
  assert.notDeepEqual(
    otherSource.image,
    character.image,
    "same member/image in another source does not reuse a room binding",
  );
});

test("appearance rejects wrong member/version/owner and an unreferenced private PNG before exposing render assets", async () => {
  for (const field of ["member_id", "content_version", "person_id"] as const) {
    const wire = new Wire();
    wire.attack = (_operation, data) => {
      data[field] = field === "member_id" ? "e".repeat(32) : "f".repeat(64);
    };
    const appearance = new ServerPixelAiAppearance(WORKSPACE, wire.invoke);
    await assert.rejects(appearance.character(MEMBER, VERSION, signal()));
    assert.equal([...appearance.assetIds()].length, 0);
  }
  const extra = new Wire();
  extra.document.assets.push({
    ...extra.document.assets[0]!,
    asset_id: "1".repeat(32),
  });
  const appearance = new ServerPixelAiAppearance(WORKSPACE, extra.invoke);
  await assert.rejects(appearance.character(MEMBER, VERSION, signal()));
  assert.equal([...appearance.assetIds()].length, 0);
});

test("appearance PNG reads validate exact version, byte cursor and digest; new versions release obsolete descriptor bindings", async () => {
  const wire = new Wire();
  const appearance = new ServerPixelAiAppearance(WORKSPACE, wire.invoke);
  const first = await appearance.character(MEMBER, VERSION, signal());
  if (first.image.kind !== "asset") throw new Error("asset shape");
  const oldId = first.image.assetRef;
  wire.attack = (operation, data) => {
    if (operation !== APPEARANCE_ASSET_READ) return;
    const range = data.range as Record<string, unknown>;
    const changed = Buffer.from(IMAGE);
    changed[0] = changed[0]! ^ 1;
    range.bytes_base64 = changed.toString("base64url");
  };
  await assert.rejects(
    appearance.open(oldId, signal()),
    "a valid header cannot hide changed PNG bytes",
  );
  wire.attack = undefined;
  wire.version = "2".repeat(64);
  wire.document.character.name = "Changed appearance";
  const changed = await appearance.character(MEMBER, wire.version, signal());
  assert.notDeepEqual(changed.image, first.image);
  assert.equal(appearance.hasAsset(oldId), false);
  await assert.rejects(appearance.open(oldId, signal()));
  appearance.retain(new Map());
  assert.equal(
    [...appearance.assetIds()].length,
    0,
    "disconnected/removed actors do not retain an ever-growing visual cache",
  );
});

test("appearance uses the existing abortable media rate limit instead of failing a valid larger character package", async () => {
  const wire = new Wire();
  wire.failRateLimitOnce = true;
  const appearance = new ServerPixelAiAppearance(WORKSPACE, wire.invoke);
  await appearance.character(MEMBER, VERSION, signal());
  assert.equal(wire.operations.length, wire.manifestReads + 1);
  const aborted = new AbortController();
  aborted.abort();
  const requests = wire.operations.length;
  await assert.rejects(
    appearance.character(MEMBER, "3".repeat(64), aborted.signal),
  );
  assert.equal(wire.operations.length, requests);
  appearance.clear();
  assert.equal([...appearance.assetIds()].length, 0);
});
