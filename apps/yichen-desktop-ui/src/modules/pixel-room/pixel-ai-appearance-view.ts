import { applyCharacter, selectCharacter } from "./scene/characters.js";
import type { Avatar } from "./scene/types.js";
import { sceneCharacter } from "./scene-world.js";
import type { CharacterDefinition } from "./world-model.js";

/** A render-only overlay cannot collide with the owner's saved character library. */
export function applyPixelAiAppearance(
  avatar: Avatar,
  character: CharacterDefinition | undefined,
  appearanceVersion?: string,
): Avatar {
  if (
    !character ||
    (avatar.id !== "beichen" && !avatar.id.startsWith("beichen:"))
  )
    return avatar;
  const rendered = applyCharacter(
    selectCharacter(avatar, character.id),
    sceneCharacter(character),
  );
  const { characterId: _libraryId, ...independentAppearance } = rendered;
  return {
    ...independentAppearance,
    ...(appearanceVersion === undefined ? {} : { appearanceVersion }),
  };
}
