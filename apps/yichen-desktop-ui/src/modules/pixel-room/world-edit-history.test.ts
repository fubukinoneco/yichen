import assert from "node:assert/strict";
import test from "node:test";
import { WorldEditHistory } from "./world-edit-history.js";
import { createDefaultWorld } from "./world-model.js";

test("room edit undo preserves the confirmed revision rather than replaying old saves", () => {
  const world = createDefaultWorld("owner");
  const history = new WorldEditHistory();
  history.push(world);
  const current = { ...world, name: "new", revision: 12 };
  const previous = history.undo(current);
  assert.ok(previous);
  assert.equal(previous.name, world.name);
  assert.equal(previous.revision, 12);
  assert.equal(history.redo(previous)?.name, "new");
  assert.equal(history.canRedo, false);
});

test("room history is bounded, branch edits clear redo, close clears all references", () => {
  const world = createDefaultWorld("owner");
  const history = new WorldEditHistory(2);
  for (let index = 0; index < 3; index += 1)
    history.push({ ...world, name: String(index) });
  assert.equal(history.undo(world)?.name, "2");
  assert.equal(history.undo(world)?.name, "1");
  assert.equal(history.undo(world), null);
  history.push(world);
  assert.equal(history.canRedo, false);
  history.clear();
  assert.equal(history.canUndo, false);
  assert.equal(history.canRedo, false);
});
