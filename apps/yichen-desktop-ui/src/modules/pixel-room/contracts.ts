export const PIXEL_ROOM_MODULE_ID = "system.pixel_room" as const;
export const PIXEL_ROOM_SETTINGS_VERSION = 3 as const;

export const pixelRoomModuleDefinition = {
  moduleId: PIXEL_ROOM_MODULE_ID,
  scope: "person",
  settingsVersion: PIXEL_ROOM_SETTINGS_VERSION,
  defaultEnabled: false,
} as const;

export type PixelRoomActivityState =
  | "idle"
  | "active"
  | "focusing"
  | "thinking"
  | "working"
  | "speaking"
  | "away"
  | "failed";

export type PixelRoomActorActivity = Readonly<{
  state: PixelRoomActivityState;
  statusText: string | null;
}>;

/**
 * A host-owned, redacted activity snapshot. The room intentionally accepts no
 * transcript, prompt, tool payload, path, or runtime output fields.
 */
export type PixelRoomActivityProjection = Readonly<{
  updatedAtUnixMs: number;
  user: PixelRoomActorActivity | null;
  beichen: PixelRoomActorActivity | null;
}>;

export type PixelRoomSettings = Readonly<{
  enabled: boolean;
  showStatusBubbles: boolean;
  showRemoteMembers: boolean;
  animateActors: boolean;
}>;
