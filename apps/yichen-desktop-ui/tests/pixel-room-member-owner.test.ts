import assert from "node:assert/strict";
import test from "node:test";
import { parseMapOwnerKey, serverMemberRoomOwnerKey } from "../src/modules/pixel-room/map-owner-key.js";
import { canEditMap, createDefaultWorld, parseWorld } from "../src/modules/pixel-room/world-model.js";
import { personalSpace } from "../src/modules/pixel-room/space-links.js";
import { withMapTileDefinitionImage } from "../src/modules/pixel-room/scene-tiles.js";

test("schema3 renders exact member map keys without aliasing native persons or role authority", () => {
  const scope = { publishedWorkspaceId: "b".repeat(32), memberId: "c".repeat(32) };
  const key = serverMemberRoomOwnerKey(scope);
  assert.deepEqual(parseMapOwnerKey(key), { kind: "server_member", scope });
  assert.deepEqual(parseMapOwnerKey("a".repeat(64)), { kind: "native_person", personId: "a".repeat(64) });
  for (const invalid of ["owner", `${key}:extra`, "member:a:b", "C".repeat(64)]) assert.equal(parseMapOwnerKey(invalid), null);
  const base = createDefaultWorld("a".repeat(64));
  const world = parseWorld({ ...base, maps: base.maps.map((map, index) => index === 0
    ? { ...map, ownership: { kind: "personal", ownerId: key } }
    : index === 1 ? { ...map, ownership: { kind: "public" } } : map) });
  const member = { memberId: scope.memberId, role: "member" as const, roomScope: scope };
  assert.equal(personalSpace(world, member.memberId, scope)?.id, "home");
  assert.equal(canEditMap(world.maps[0]!, member), true);
  assert.equal(canEditMap(world.maps[1]!, member), true);
  assert.equal(canEditMap(world.maps[2]!, { ...member, role: "owner" }), false);
  assert.equal(canEditMap(world.maps[0]!, { ...member, roomScope: { ...scope, publishedWorkspaceId: "d".repeat(32) }, role: "admin" }), false);
  assert.equal(canEditMap(world.maps[0]!, { memberId: member.memberId, role: member.role }), false);
  assert.equal(canEditMap(world.maps[0]!, { memberId: base.ownerId, role: "owner", nativeCore: true }), true);
});

test("member tile redesign uses another immutable id on each edit and leaves every other map unchanged", () => {
  const world = createDefaultWorld("a".repeat(64));
  const image = { kind: "builtin" as const, color: "#ff0000", accentColor: "#ffffff", edgeColor: "#000000",
    pattern: "solid" as const, width: 24, height: 24 };
  const first = withMapTileDefinitionImage(world, "home", "wood", image, true);
  const second = withMapTileDefinitionImage(first, "home", "wood", { ...image, color: "#00ff00" }, true);
  assert.deepEqual(second.maps.slice(1), world.maps.slice(1));
  for (const definition of first.tileDefinitions)
    assert.deepEqual(second.tileDefinitions.find((item) => item.id === definition.id), definition);
  const firstId = first.maps[0]!.tiles.find((tile) => tile.definitionId.startsWith("scene.wood.map."))!.definitionId;
  const secondId = second.maps[0]!.tiles.find((tile) => tile.definitionId.startsWith("scene.wood.map."))!.definitionId;
  assert.notEqual(firstId, secondId);
});
