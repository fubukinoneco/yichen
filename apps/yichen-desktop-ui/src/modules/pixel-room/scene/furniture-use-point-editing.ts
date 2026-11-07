import type {
  Direction,
  FurnitureDefinition,
  FurnitureUsePoint,
  Point,
} from "./types.js";

function unit(value: number) {
  return Math.round(Math.max(0, Math.min(1, value)) * 1_000_000) / 1_000_000;
}

export function furniturePointPercentage(value: number): string {
  return String(Math.round(unit(value) * 1_000_000) / 10_000);
}

export function editedUsePointCoordinate(
  position: Point,
  axis: "x" | "y",
  input: string,
): Point | undefined {
  const raw = input.trim();
  if (!raw || raw === furniturePointPercentage(position[axis]))
    return undefined;
  const value = Number(raw);
  if (!Number.isFinite(value)) return undefined;
  const next = unit(value / 100);
  if (next === unit(position[axis])) return undefined;
  return { ...position, [axis]: next };
}

export function normalizedImagePosition(
  client: Point,
  bounds: { left: number; top: number; width: number; height: number },
): Point {
  return {
    x: unit((client.x - bounds.left) / Math.max(1, bounds.width)),
    y: unit((client.y - bounds.top) / Math.max(1, bounds.height)),
  };
}

export function withUsePointPosition(
  points: FurnitureUsePoint[],
  pointId: string,
  direction: Direction,
  position: Point,
): FurnitureUsePoint[] {
  return points.map((point) =>
    point.id === pointId
      ? {
          ...point,
          positions: {
            ...point.positions,
            [direction]: { x: unit(position.x), y: unit(position.y) },
          },
        }
      : point,
  );
}

export function withoutUsePoint(
  definition: FurnitureDefinition,
  pointId: string,
): Partial<FurnitureDefinition> {
  return {
    usePoints:
      definition.usePoints?.filter((point) => point.id !== pointId) ?? [],
    actions: definition.actions.map((action) =>
      action.usePointIds === undefined
        ? action
        : {
            ...action,
            usePointIds: action.usePointIds.filter((id) => id !== pointId),
          },
    ),
  };
}
