import type {
  Direction,
  FurnitureAction,
  FurnitureDefinition,
  FurnitureUsePoint,
  Point,
} from "./types.js";

export const MAX_FURNITURE_USE_POINTS = 8;

export function furniturePointPosition(
  definition: Pick<FurnitureDefinition, "usePoints">,
  pointId: string,
  direction: Direction = "down",
): Point | undefined {
  const positions = definition.usePoints?.find(
    (point) => point.id === pointId,
  )?.positions;
  return positions?.[direction] ?? positions?.down;
}

export function actionUsePoints(
  definition: Pick<FurnitureDefinition, "usePoints">,
  action: FurnitureAction,
): FurnitureUsePoint[] {
  const points = definition.usePoints ?? [];
  if (action.usePointIds !== undefined)
    return points.filter((point) => action.usePointIds!.includes(point.id));
  return ["sit", "lie", "work-seated"].includes(action.characterAction ?? "")
    ? points
    : [];
}

export function actionBindsUsePoint(action: FurnitureAction): boolean {
  return (
    action.usePointIds !== undefined ||
    ["sit", "lie", "work-seated"].includes(action.characterAction ?? "")
  );
}
