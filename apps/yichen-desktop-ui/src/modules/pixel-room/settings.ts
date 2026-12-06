import {
  PIXEL_ROOM_SETTINGS_VERSION,
  type PixelRoomSettings,
} from "./contracts.js";

const STORAGE_PREFIX = `yichen.pixel_room.settings.v${PIXEL_ROOM_SETTINGS_VERSION}`;
export const PIXEL_ROOM_SETTINGS_EVENT = "yichen:pixel-room-settings";

export const defaultPixelRoomSettings: PixelRoomSettings = {
  enabled: false,
  showStatusBubbles: true,
  showRemoteMembers: true,
  animateActors: true,
};

export type PixelRoomSettingsEventDetail = Readonly<{
  personId: string;
  settings: PixelRoomSettings;
}>;

type PixelRoomStorage = Pick<Storage, "getItem" | "setItem">;

type PixelRoomSettingsEnvelope = Readonly<{
  schema_version: typeof PIXEL_ROOM_SETTINGS_VERSION;
  user_selected_enabled: true;
  settings: PixelRoomSettings;
}>;

function normalizedPersonId(personId: string): string | null {
  if (typeof personId !== "string") return null;
  const value = personId.trim();
  return value.length > 0 &&
    value.length <= 256 &&
    !Array.from(value).some((character) => {
      const code = character.charCodeAt(0);
      return code <= 31 || code === 127;
    })
    ? value
    : null;
}

export function pixelRoomSettingsKey(personId: string): string {
  const scope = normalizedPersonId(personId);
  if (scope === null) throw new Error("pixel_room.invalid_person_scope");
  return `${STORAGE_PREFIX}:${encodeURIComponent(scope)}`;
}

function booleanValue(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

export function normalizePixelRoomSettings(value: unknown): PixelRoomSettings {
  const source =
    typeof value === "object" && value !== null
      ? (value as Partial<Record<keyof PixelRoomSettings, unknown>>)
      : {};
  return {
    enabled: booleanValue(source.enabled, defaultPixelRoomSettings.enabled),
    showStatusBubbles: booleanValue(
      source.showStatusBubbles,
      defaultPixelRoomSettings.showStatusBubbles,
    ),
    showRemoteMembers: booleanValue(
      source.showRemoteMembers,
      defaultPixelRoomSettings.showRemoteMembers,
    ),
    animateActors: booleanValue(
      source.animateActors,
      defaultPixelRoomSettings.animateActors,
    ),
  };
}

function browserStorage(): PixelRoomStorage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

export function loadPixelRoomSettings(
  personId: string,
  storage: PixelRoomStorage | null = browserStorage(),
): PixelRoomSettings {
  if (storage === null || normalizedPersonId(personId) === null) {
    return defaultPixelRoomSettings;
  }
  try {
    const stored = storage.getItem(pixelRoomSettingsKey(personId));
    if (stored === null) return defaultPixelRoomSettings;
    const parsed = JSON.parse(stored) as unknown;
    if (
      typeof parsed === "object" &&
      parsed !== null &&
      "schema_version" in parsed
    ) {
      const envelope = parsed as Partial<PixelRoomSettingsEnvelope>;
      return envelope.schema_version === PIXEL_ROOM_SETTINGS_VERSION &&
        envelope.user_selected_enabled === true
        ? normalizePixelRoomSettings(envelope.settings)
        : defaultPixelRoomSettings;
    }
    return defaultPixelRoomSettings;
  } catch {
    return defaultPixelRoomSettings;
  }
}

export function savePixelRoomSettings(
  personId: string,
  value: PixelRoomSettings,
  storage: PixelRoomStorage | null = browserStorage(),
): PixelRoomSettings {
  const settings = normalizePixelRoomSettings(value);
  if (storage === null || normalizedPersonId(personId) === null) {
    return settings;
  }
  try {
    const envelope: PixelRoomSettingsEnvelope = {
      schema_version: PIXEL_ROOM_SETTINGS_VERSION,
      user_selected_enabled: true,
      settings,
    };
    storage.setItem(pixelRoomSettingsKey(personId), JSON.stringify(envelope));
  } catch {
    return settings;
  }
  if (typeof window !== "undefined") {
    window.dispatchEvent(
      new CustomEvent<PixelRoomSettingsEventDetail>(PIXEL_ROOM_SETTINGS_EVENT, {
        detail: { personId: personId.trim(), settings },
      }),
    );
  }
  return settings;
}
