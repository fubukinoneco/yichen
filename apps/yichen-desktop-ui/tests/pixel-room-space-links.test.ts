import assert from "node:assert/strict";
import test from "node:test";
import {
  connectSpacePortal,
  personalSpace,
  unlinkRemovedPortals,
} from "../src/modules/pixel-room/space-links.js";
import {
  canEditMap,
  createDefaultWorld,
  type Portal,
  safePortalDestination,
  type World,
} from "../src/modules/pixel-room/world-model.js";

const admin = { memberId: "owner", role: "admin" as const };
function fixture() {
  const original = createDefaultWorld("owner");
  const world: World = {
    ...original,
    maps: original.maps.map((map, index) => ({
      ...map,
      ownership:
        index < 2
          ? { kind: "public" as const }
          : {
              kind: "personal" as const,
              ownerId: index === 2 ? "owner" : "friend",
            },
      portals: [],
    })),
  };
  const source = world.maps[0];
  const target = world.maps[1];
  assert.ok(source && target);
  const a: Portal = {
    id: "a",
    position: source.entry,
    targetMapId: target.id,
    targetPosition: target.entry,
    label: target.name,
  };
  const b: Portal = {
    id: "b",
    position: target.entry,
    targetMapId: source.id,
    targetPosition: source.entry,
    label: source.name,
  };
  return {
    world: {
      ...world,
      maps: world.maps.map((map) =>
        map.id === target.id ? { ...map, portals: [b] } : map,
      ),
    },
    source,
    target,
    a,
    b,
  };
}
test("own-room lookup never chooses another member's private room", () => {
  const { world } = fixture();
  assert.equal(personalSpace(world, "owner")?.id, "owner-room");
  assert.equal(personalSpace(world, "friend")?.id, "neighbor-room");
  assert.equal(personalSpace(world, "missing"), undefined);
});
test("manual pair atomically links existing entrances with safe off-portal landings", () => {
  const { world, source, target, a, b } = fixture();
  const linked = connectSpacePortal(world, source.id, a, admin, b.id);
  const from = linked.maps
    .find((map) => map.id === source.id)
    ?.portals.find((portal) => portal.id === a.id);
  const to = linked.maps
    .find((map) => map.id === target.id)
    ?.portals.find((portal) => portal.id === b.id);
  assert.ok(from && to);
  assert.equal(from.pairedPortalId, b.id);
  assert.equal(to.pairedPortalId, a.id);
  assert.equal(to.targetMapId, source.id);
  assert.notDeepEqual(from.targetPosition, b.position);
  assert.notDeepEqual(to.targetPosition, a.position);
  assert.ok(safePortalDestination(linked, from));
  assert.ok(safePortalDestination(linked, to));
  assert.equal(
    world.maps.find((map) => map.id === source.id)?.portals.length,
    0,
  );
});
test("unpair and delete never delete the other entrance or its independent route", () => {
  const { world, source, target, a, b } = fixture();
  const linked = connectSpacePortal(world, source.id, a, admin, b.id);
  const independent = connectSpacePortal(linked, source.id, a, admin);
  const other = independent.maps.find((map) => map.id === target.id)
    ?.portals[0];
  assert.equal(other?.id, b.id);
  assert.equal(other?.pairedPortalId, undefined);
  assert.equal(other?.targetMapId, source.id);
  const removed = unlinkRemovedPortals(
    linked,
    {
      ...linked,
      maps: linked.maps.map((map) =>
        map.id === source.id ? { ...map, portals: [] } : map,
      ),
    },
    source.id,
    admin,
  );
  assert.equal(
    removed.maps.find((map) => map.id === target.id)?.portals[0]?.id,
    b.id,
  );
  assert.equal(
    removed.maps.find((map) => map.id === target.id)?.portals[0]
      ?.pairedPortalId,
    undefined,
  );
});
test("any member can target another private space but cannot edit its return gate", () => {
  const { world, source, a } = fixture();
  const visitor = { memberId: "visitor", role: "member" as const };
  const privateMap = world.maps.find((map) => map.id === "neighbor-room");
  assert.ok(privateMap);
  const privateDoor = { ...a, id: "private-door", position: privateMap.entry };
  const input = {
    ...world,
    maps: world.maps.map((map) =>
      map.id === privateMap.id ? { ...map, portals: [privateDoor] } : map,
    ),
  };
  const portal = {
    ...a,
    targetMapId: privateMap.id,
    targetPosition: privateMap.entry,
  };
  assert.equal(canEditMap(privateMap, admin), false);
  assert.equal(canEditMap(privateMap, visitor), false);
  assert.equal(canEditMap(source, visitor), true);
  const single = connectSpacePortal(input, source.id, portal, visitor);
  const destination = single.maps
    .find((map) => map.id === source.id)
    ?.portals.find((entry) => entry.id === portal.id);
  assert.ok(destination);
  assert.equal(destination.targetMapId, privateMap.id);
  assert.ok(safePortalDestination(single, destination));
  assert.equal(
    single.maps.find((map) => map.id === privateMap.id),
    input.maps.find((map) => map.id === privateMap.id),
  );
  for (const member of [visitor, admin]) {
    assert.throws(
      () => connectSpacePortal(input, source.id, portal, member, privateDoor.id),
      /两端空间的编辑权/,
    );
    assert.throws(
      () => connectSpacePortal(input, privateMap.id, privateDoor, member),
      /不能编辑这个空间的入口/,
    );
  }
});
