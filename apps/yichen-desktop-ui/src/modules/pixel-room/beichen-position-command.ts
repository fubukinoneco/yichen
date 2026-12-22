import { definitionFor, furnitureAt, walkable, type ScenePathfinder } from "./scene/model.js";
import { planFurnitureUse } from "./scene/runtime.js";
import type { Actor, Point, RoomMap, SceneDocument } from "./scene/types.js";
import { pointToGrid } from "./scene-world.js";
import type { WorldRoomPresenceUpdate } from "./world-ports.js";

export function planOwnBeichenPosition(
  document: SceneDocument,
  map: RoomMap,
  actors: ReadonlyArray<Actor>,
  ownBeichenActorId: string,
  target: Point,
  entry: Point,
  visualPoint = target,
  pathfinder?: ScenePathfinder,
): WorldRoomPresenceUpdate {
  const current = actors.find((actor) => actor.id === ownBeichenActorId);
  if (ownBeichenActorId !== "beichen" && !ownBeichenActorId.startsWith("beichen:")) {
    throw new Error("目前没有你可以指挥的北辰中枢（AI）");
  }
  // A conflicted anchor can be hidden; this planning-only origin is never rendered or saved.
  const actor: Actor = { ...(current ?? { id: ownBeichenActorId, direction: "down", status: "" }), mapId: map.id,
    position: current?.mapId === map.id && walkable(document, map, current.position) ? current.position : entry,
    seatId: undefined, usePointId: undefined, usingFurnitureId: undefined, usingActionId: undefined };
  const furniture = furnitureAt(document, map, target);
  const definition = furniture === undefined ? undefined : definitionFor(document, furniture);
  const sit = definition?.actions.find((action) => action.characterAction === "sit" || action.characterAction === "work-seated");
  if (furniture !== undefined && sit !== undefined) {
    const plan = planFurnitureUse(document, map,
      [actor, ...actors.filter((other) => other.id !== ownBeichenActorId)], ownBeichenActorId,
      furniture, sit, visualPoint, () => 0, undefined, pathfinder);
    if (plan.pose !== "sitting" || plan.usePointId === undefined) throw new Error("这里没有可用的座位");
    return { mapId: map.id, position: pointToGrid(plan.position), pose: "sitting", direction: plan.direction ?? actor.direction,
      action: "sit", statusText: "", furnitureInstanceId: furniture.id, usePointId: plan.usePointId };
  }
  const grid = pointToGrid(target);
  if (!walkable(document, map, target)
    || map.portals.some((portal) => portal.x === grid.column && portal.y === grid.row)
    || actors.some((other) => other.id !== ownBeichenActorId && other.mapId === map.id
      && pointToGrid(other.position).column === grid.column && pointToGrid(other.position).row === grid.row)) {
    throw new Error("这里没有空余的可站立地块");
  }
  return { mapId: map.id, position: grid, pose: "standing", direction: actor.direction,
    action: "idle", statusText: "", furnitureInstanceId: null, usePointId: null };
}
