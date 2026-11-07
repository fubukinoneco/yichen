import { actorActionFor } from "./animation.js";
import { avatarAnimationClip, avatarCanvasSize } from "./characters.js";
import { furniturePointWorldPosition } from "./spatial.js";
import type {
  Actor,
  ActorActionId,
  Avatar,
  Direction,
  FurnitureDefinition,
  Point,
  RoomMap,
} from "./types.js";

export function characterContactPoint(
  avatar: Avatar,
  action: ActorActionId,
  direction: Direction,
): Point {
  const actualAction = avatarAnimationClip(avatar, action, direction)
    ? action
    : "idle";
  const authored = avatar.contactPoints?.[actualAction]?.[direction];
  if (authored) return authored;
  if (actualAction === "sit" || actualAction === "work-seated") {
    return avatar.contactPoints?.sit?.[direction] ?? { x: 0.5, y: 0.82 };
  }
  if (actualAction === "lie") return { x: 0.5, y: 0.7 };
  return avatar.contactPoints?.idle?.[direction] ?? { x: 0.5, y: 1 };
}

export function characterContactOffset(
  avatar: Avatar,
  action: ActorActionId,
  direction: Direction,
  size: number,
): Point {
  const contact = characterContactPoint(avatar, action, direction);
  const canvas = avatarCanvasSize(avatar);
  const scale = Math.min(size / canvas.width, size / canvas.height);
  const width = canvas.width * scale,
    height = canvas.height * scale;
  return {
    x: (size - width) / 2 + contact.x * width,
    y: size - height + contact.y * height,
  };
}

export function alignedAvatarTopLeft(
  target: Point,
  avatar: Avatar,
  action: ActorActionId,
  direction: Direction,
  size: number,
): Point {
  const offset = characterContactOffset(avatar, action, direction, size);
  return { x: target.x - offset.x, y: target.y - offset.y };
}

export function actorVisualPosition(
  actor: Actor,
  avatar: Avatar,
  map: RoomMap,
  definitions: Map<string, FurnitureDefinition>,
  size: number,
  tileSize: number,
): Point {
  if (!actor.moving && actor.seatId && actor.usePointId) {
    const furniture = map.furniture.find((item) => item.id === actor.seatId);
    const definition = furniture && definitions.get(furniture.definitionId);
    const target =
      furniture &&
      definition &&
      furniturePointWorldPosition(furniture, definition, actor.usePointId);
    if (target)
      return alignedAvatarTopLeft(
        { x: target.x * tileSize, y: target.y * tileSize },
        avatar,
        actorActionFor(actor),
        actor.direction,
        size,
      );
  }
  return {
    x: (actor.position.x + 0.5) * tileSize - size / 2,
    y: (actor.position.y + 1) * tileSize - size,
  };
}
