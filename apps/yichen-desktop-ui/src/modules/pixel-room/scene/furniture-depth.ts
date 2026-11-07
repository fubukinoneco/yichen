import { wallAttachmentDepth } from "./autotile.js";
import { effectiveFurnitureDefinition } from "./furniture-actions.js";
import { orientedDefinition, visualBounds } from "./spatial.js";
import type {
  Actor,
  Furniture,
  FurnitureDefinition,
  RoomMap,
} from "./types.js";

export function furnitureDepth(
  map: RoomMap,
  item: Furniture,
  definition: FurnitureDefinition,
): number {
  const layout = orientedDefinition(definition, item.direction);
  if (layout.layer === "floor") return 1;
  const depth =
    layout.layer === "wall"
      ? wallAttachmentDepth(
          map,
          { ...item, width: layout.width, height: layout.height },
          visualBounds(item, definition),
        )
      : item.y + layout.height;
  return Math.round(depth * 10) + (layout.layer === "wall" ? 1 : 2);
}

export function actorPointFurnitureId(actor: Actor): string | undefined {
  return !actor.moving && actor.seatId && actor.usePointId
    ? actor.seatId
    : undefined;
}

export function actorTriggersAutoOcclusion(actor: Actor): boolean {
  return actorPointFurnitureId(actor) === undefined;
}

export function actorUsesFurniture(actor: Actor, furnitureId: string): boolean {
  if (actor.moving) return false;
  const pointFurnitureId = actorPointFurnitureId(actor);
  return pointFurnitureId !== undefined
    ? pointFurnitureId === furnitureId
    : actor.usingFurnitureId === furnitureId || actor.seatId === furnitureId;
}

export function actorArtDepth(
  actor: Actor,
  map: RoomMap,
  definitions: Map<string, FurnitureDefinition>,
): number {
  const ordinaryDepth = (actor.position.y + 1) * 10 + 4;
  if (actor.moving) return ordinaryDepth;
  const pointFurnitureId = actorPointFurnitureId(actor);
  // Point-bound poses only inherit their owner's layering, never a linked work surface's.
  const furnitureIds =
    pointFurnitureId !== undefined
      ? [pointFurnitureId]
      : [actor.usingFurnitureId, actor.seatId];
  const inFront: number[] = [],
    behind: number[] = [];
  for (const id of new Set(furnitureIds)) {
    if (!id) continue;
    const item = map.furniture.find((furniture) => furniture.id === id);
    const original = item && definitions.get(item.definitionId);
    if (!item || !original || original.layer === "floor") continue;
    const definition = effectiveFurnitureDefinition(item, original);
    // Linked desk work inherits the chair's seated layering, not its inactive animation.
    const action =
      id === actor.usingFurnitureId && actor.usingActionId
        ? definition.actions.find(
            (candidate) => candidate.id === actor.usingActionId,
          )
        : (definition.actions.find(
            (candidate) => candidate.characterAction === actor.action,
          ) ??
          definition.actions.find(
            (candidate) =>
              candidate.characterAction === "sit" ||
              candidate.characterAction === "work-seated",
          ));
    (action?.furnitureInFront ? inFront : behind).push(
      furnitureDepth(map, item, definition),
    );
  }
  if (inFront.length) return Math.min(...inFront) - 1;
  return Math.max(ordinaryDepth, ...behind.map((depth) => depth + 1));
}
