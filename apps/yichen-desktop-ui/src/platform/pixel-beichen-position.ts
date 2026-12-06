import type { WorldRoomPresenceUpdate } from "../modules/pixel-room/world-ports.js";

export type PixelBeichenPositionSnapshot = Readonly<{
  presence: WorldRoomPresenceUpdate;
  updatedAtUnixMs: number;
}>;

export function parsePixelBeichenPosition(
  value: unknown,
  ownerId: string,
  workspaceId: string,
): PixelBeichenPositionSnapshot {
  const data = record(value);
  const presence = record(data.presence);
  const point = record(presence.position);
  if (data.source_owner_id !== ownerId || data.workspace_id !== workspaceId
    || !Number.isSafeInteger(data.updated_at_unix_ms) || Number(data.updated_at_unix_ms) < 0
    || !identifier(presence.map_id)
    || !Number.isInteger(point.column) || !Number.isInteger(point.row)
    || Number(point.column) < 0 || Number(point.column) >= 64 || Number(point.row) < 0 || Number(point.row) >= 64
    || (presence.pose !== "standing" && presence.pose !== "sitting")
    || typeof presence.status_text !== "string" || presence.status_text.length > 80
    || !nullableIdentifier(presence.furniture_instance_id) || !nullableIdentifier(presence.use_point_id)
    || (presence.furniture_instance_id === null) !== (presence.use_point_id === null)
    || (presence.direction !== undefined && !["down", "left", "up", "right"].includes(String(presence.direction)))
    || (presence.action !== undefined && !["idle", "sit", "work", "work-seated"].includes(String(presence.action)))) {
    throw new Error("pixel_room.beichen_position_invalid");
  }
  return {
    presence: {
      mapId: presence.map_id as string,
      position: { column: Number(point.column), row: Number(point.row) },
      pose: presence.pose,
      statusText: presence.status_text,
      furnitureInstanceId: presence.furniture_instance_id as string | null,
      usePointId: presence.use_point_id as string | null,
      ...(presence.direction === undefined ? {} : { direction: presence.direction as NonNullable<WorldRoomPresenceUpdate["direction"]> }),
      ...(presence.action === undefined ? {} : { action: presence.action as NonNullable<WorldRoomPresenceUpdate["action"]> }),
    },
    updatedAtUnixMs: Number(data.updated_at_unix_ms),
  };
}

export function beichenPositionArguments(input: WorldRoomPresenceUpdate): Readonly<Record<string, unknown>> {
  return {
    map_id: input.mapId, position: input.position, pose: input.pose,
    ...(input.direction === undefined ? {} : { direction: input.direction }),
    ...(input.action === undefined ? {} : { action: input.action }),
    status_text: "", furniture_instance_id: input.furnitureInstanceId,
    use_point_id: input.usePointId, ttl_ms: 600_000,
  };
}

function record(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new Error("pixel_room.beichen_position_invalid");
  return value as Record<string, unknown>;
}
function identifier(value: unknown): boolean {
  return typeof value === "string" && value.length > 0 && value.length <= 128 && /^[a-zA-Z0-9_.:-]+$/.test(value);
}
function nullableIdentifier(value: unknown): boolean { return value === null || identifier(value); }
