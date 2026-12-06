import { getCharacterLibrary } from "./characters.js";
import { createFurniturePresets } from "./furniture-presets.js";
import { createHouseMaps } from "./house-preset.js";
import { defaultLightingSettings } from "./lighting-config.js";
import type { ActorId, SceneDocument } from "./types.js";

/** A new-room template only. Identity, conversation, ownership and saving remain host-owned. */
export function createRoomPreset(ownerId: ActorId = "owner"): SceneDocument {
  const definitions = createFurniturePresets().filter(
    (definition) => definition.id !== "door",
  );
  const chair = definitions.find((definition) => definition.id === "chair")!;
  definitions.push({
    ...chair,
    id: "chair-back",
    name: "木椅·背向坐",
    actions: chair.actions.map((action) => ({
      ...action,
      furnitureInFront: true,
    })),
  });
  return {
    version: 1,
    maps: createHouseMaps(ownerId),
    definitions,
    avatars: [],
    characters: getCharacterLibrary({}).map((character) =>
      structuredClone(character),
    ),
    settings: {
      animations: true,
      weakNetwork: false,
      spriteScale: 1,
      zoom: 1,
      lighting: defaultLightingSettings(),
    },
  };
}
