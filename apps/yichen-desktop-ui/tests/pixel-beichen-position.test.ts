import assert from "node:assert/strict";
import test from "node:test";
import { planOwnBeichenPosition } from "../src/modules/pixel-room/beichen-position-command.js";
import { definitionFor, type ScenePathfinder } from "../src/modules/pixel-room/scene/model.js";
import type { Actor } from "../src/modules/pixel-room/scene/types.js";
import { gridToPoint, pointToGrid, worldToScene } from "../src/modules/pixel-room/scene-world.js";
import { createDefaultWorld, findPath, isWalkable } from "../src/modules/pixel-room/world-model.js";
import { createPersonalWorldRuntime } from "../src/platform/personal-pixel-room-world-runtime.js";
import { beichenPositionArguments, parsePixelBeichenPosition } from "../src/platform/pixel-beichen-position.js";
import type { WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";

const owner = "a".repeat(64);
const workspace = "b".repeat(32);
function sample() {
  const world = createDefaultWorld(owner);
  const document = worldToScene(world, world.maps[0]!.id);
  const map = document.maps[0]!;
  const home = world.maps[0]!;
  const own: Actor = { id: "beichen", mapId: map.id, position: gridToPoint(home.entry), direction: "down", status: "" };
  const human: Actor = { ...own, id: "owner", position: { x: 1, y: 1 } };
  const actors = [own, human];
  const pathfinder: ScenePathfinder = (_document, selectedMap, start, end) =>
    findPath(world, selectedMap.id, pointToGrid(start), pointToGrid(end))?.slice(1).map(gridToPoint) ?? null;
  const chair = map.furniture.find((item) => {
    const definition = definitionFor(document, item);
    return definition?.capacity === 1 && definition.actions.some((action) => action.characterAction === "sit");
  })!;
  assert.ok(chair);
  return { world, document, map, home, actors, own, human, pathfinder, chair };
}
function rawPosition() {
  return { source_owner_id: owner, workspace_id: workspace, updated_at_unix_ms: 0,
    presence: { map_id: "home", position: { column: 2, row: 3 }, pose: "standing", direction: "down",
      action: "idle", status_text: "", furniture_instance_id: null, use_point_id: null, ttl_ms: 600_000 } };
}

test("native position parser binds source and rejects inconsistent targets", () => {
  const raw = rawPosition();
  assert.equal(parsePixelBeichenPosition(raw, owner, workspace).presence.position.column, 2);
  assert.throws(() => parsePixelBeichenPosition(raw, "f".repeat(64), workspace), /position_invalid/);
  assert.throws(() => parsePixelBeichenPosition(raw, owner, "f".repeat(32)), /position_invalid/);
  assert.throws(() => parsePixelBeichenPosition({ ...raw, presence: { ...raw.presence, use_point_id: "seat" } }, owner, workspace), /position_invalid/);
  assert.throws(() => parsePixelBeichenPosition({ ...raw, presence: { ...raw.presence, position: { column: 64, row: 0 } } }, owner, workspace), /position_invalid/);
  assert.throws(() => parsePixelBeichenPosition({ ...raw, updated_at_unix_ms: -1 }, owner, workspace), /position_invalid/);
});

test("command serialization carries target only, never authority or output content", () => {
  const input = parsePixelBeichenPosition(rawPosition(), owner, workspace).presence;
  const payload = beichenPositionArguments({ ...input, statusText: "not a conversation" });
  assert.equal(payload.status_text, "");
  assert.equal(payload.ttl_ms, 600_000);
  assert.doesNotMatch(JSON.stringify(payload), /owner_id|member_id|actor_id|workspace_id|not a conversation/);
});

test("an own standing command preserves the human and original scene", () => {
  const { world, document, map, home, actors } = sample();
  const before = JSON.stringify({ world, document, actors });
  const target = world.maps[0]!.tiles.findIndex((_tile, index) => {
    const point = { column: index % home.columns, row: Math.floor(index / home.columns) };
    return isWalkable(world, home.id, point) && !actors.some((actor) => actor.position.x === point.column && actor.position.y === point.row);
  });
  assert.ok(target >= 0);
  const point = { x: target % home.columns, y: Math.floor(target / home.columns) };
  const result = planOwnBeichenPosition(document, map, actors, "beichen", point, gridToPoint(home.entry));
  assert.equal(result.pose, "standing");
  assert.deepEqual(result.position, pointToGrid(point));
  assert.equal(JSON.stringify({ world, document, actors }), before);
  assert.throws(() => planOwnBeichenPosition(document, map, actors, "owner", point, gridToPoint(home.entry)), /本人北辰/);
  assert.throws(() => planOwnBeichenPosition(document, map, actors, "beichen", actors[1]!.position, gridToPoint(home.entry)), /空余/);
});

test("sitting uses the real furniture planner, capacity and instance overrides", () => {
  const { document, map, home, actors, chair, pathfinder } = sample();
  const target = { x: chair.x, y: chair.y };
  const before = JSON.stringify(actors);
  const seated = planOwnBeichenPosition(document, map, actors, "beichen", target, gridToPoint(home.entry), target, pathfinder);
  assert.equal(seated.pose, "sitting");
  assert.equal(seated.furnitureInstanceId, chair.id);
  assert.ok(seated.usePointId);
  assert.equal(JSON.stringify(actors), before);
  const occupied: Actor = { id: "beichen:other", mapId: map.id, position: gridToPoint(seated.position),
    direction: "down", status: "", pose: "sitting", seatId: chair.id,
    usePointId: seated.usePointId!, usingFurnitureId: chair.id };
  assert.throws(() => planOwnBeichenPosition(document, map, [...actors, occupied], "beichen", target,
    gridToPoint(home.entry), target, pathfinder), /空间/);
  chair.actions = [];
  assert.throws(() => planOwnBeichenPosition(document, map, actors, "beichen", target,
    gridToPoint(home.entry), target, pathfinder), /空余/);
});

test("a hidden conflicted companion can receive a new command without a rendered placeholder", () => {
  const { document, map, home, human, chair, pathfinder } = sample();
  const actors = [human];
  const before = JSON.stringify(actors);
  const target = { x: chair.x, y: chair.y };
  const result = planOwnBeichenPosition(document, map, actors, "beichen", target,
    gridToPoint(home.entry), target, pathfinder);
  assert.equal(result.pose, "sitting");
  assert.equal(JSON.stringify(actors), before);
  assert.equal(actors.length, 1);
});

test("native and trusted projections use one scoped mutation without retrying unknown outcome", async () => {
  for (const mode of ["personal", "trusted_device"] as const) {
    const requests: WorkspaceRemoteCapabilityInvokeRequest[] = [];
    let unknown = false;
    const invoke = async (request: WorkspaceRemoteCapabilityInvokeRequest) => {
      requests.push(request);
      if (request.action === "pixel_room.source") return { content_id: request.content_id, action: request.action,
        data: { source_owner_id: owner, workspace_id: workspace, source_owner_display_name: "A", has_world: false } };
      if (unknown && request.action === "pixel_room.beichen_position_command") throw new Error("pixel_room.beichen_command_outcome_unknown");
      const position = rawPosition();
      if (request.action === "pixel_room.beichen_position_command") {
        assert.equal(request.idempotency_key, request.arguments.mutation_id);
        assert.equal(request.effect, "mutation");
        position.updated_at_unix_ms = 12;
      } else assert.equal(request.action, "pixel_room.beichen_position_read");
      return { content_id: request.content_id, action: request.action, data: { position } };
    };
    const runtime = createPersonalWorldRuntime(workspace, mode === "trusted_device"
      ? { mode, capability: { invoke } }
      : { mode, invokeCommand: async <TRequest,TResponse>(_tauri: string, _protocol: string, payload: TRequest) =>
          await invoke(payload as WorkspaceRemoteCapabilityInvokeRequest) as TResponse });
    const first = await runtime.readBeichenPosition(new AbortController().signal);
    const changed = await runtime.commandBeichenPosition(first.presence, new AbortController().signal);
    assert.equal(changed.updatedAtUnixMs, 12);
    unknown = true;
    await assert.rejects(runtime.commandBeichenPosition(first.presence, new AbortController().signal), /outcome_unknown/);
    assert.equal(requests.filter((request) => request.action === "pixel_room.beichen_position_command").length, 2);
    assert.ok(requests.every((request) => request.workspace_id === workspace && request.content_id === "system.pixel_room"));
    assert.ok(requests.every((request) => !request.action.includes("world_write")));
    runtime.dispose();
  }
});
