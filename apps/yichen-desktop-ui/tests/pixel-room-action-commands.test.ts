import assert from "node:assert/strict";
import test from "node:test";
import { furnitureActionCommands } from "../src/modules/pixel-room/action-commands.js";
import {
  createDefaultWorld,
  type RoomAction,
  type World,
} from "../src/modules/pixel-room/world-model.js";

const action: RoomAction = {
  id: "combined",
  name: "Combined action",
  usePointId: null,
  duration: "using",
  effects: [
    { kind: "state", text: "Working", pose: "standing" },
    { kind: "content_view" },
    { kind: "shortcut", bindingId: "module:inspiration" },
    { kind: "shortcut", bindingId: "component:notes" },
    { kind: "shortcut", bindingId: "module:inspiration" },
  ],
};

function fixture(): World {
  const original = createDefaultWorld("owner-a");
  return {
    ...original,
    maps: original.maps.map((map) => ({
      ...map,
      furniture: map.furniture.map((item, index) => ({
        ...item,
        actions: index === 0 ? [action] : item.actions,
      })),
    })),
  };
}

test("an instance's compound action retains content and all distinct host shortcuts", () => {
  const world = fixture();
  const map = world.maps[0];
  assert.ok(map);
  const first = map.furniture[0];
  assert.ok(first);
  assert.deepEqual(
    furnitureActionCommands(world, map.id, first.id, action.id),
    {
      content: true,
      shortcuts: ["module:inspiration", "component:notes"],
    },
  );
  assert.deepEqual(
    furnitureActionCommands(world, map.id, first.id, "missing"),
    {
      content: false,
      shortcuts: [],
    },
  );
});

test("explicit empty instance actions cannot inherit or invoke a template command", () => {
  const original = fixture();
  const map = original.maps[0];
  assert.ok(map);
  const first = map.furniture[0];
  assert.ok(first);
  const world: World = {
    ...original,
    furnitureDefinitions: original.furnitureDefinitions.map((item) =>
      item.id === first.definitionId ? { ...item, actions: [action] } : item,
    ),
    maps: [{ ...map, furniture: [{ ...first, actions: [] }] }],
  };
  assert.deepEqual(
    furnitureActionCommands(world, map.id, first.id, action.id),
    {
      content: false,
      shortcuts: [],
    },
  );
});
