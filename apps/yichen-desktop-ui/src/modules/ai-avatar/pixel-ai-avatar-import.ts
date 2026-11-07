import {
  type PixelAiAvatarSnapshot,
  selectNativePixelAiAvatar,
} from "../../platform/pixel-ai-avatar-runtime.js";
import { mapCharacterImages } from "../pixel-room/scene/character-assets.js";
import type { CharacterDefinition } from "../pixel-room/scene/types.js";
import { worldCharacter } from "../pixel-room/scene-world.js";
import type {
  WorldAssetPort,
  WorldSavedImage,
} from "../pixel-room/world-assets.js";
import type { ImageRef } from "../pixel-room/world-model.js";

/** Imported PNGs use the native room asset store; only the independent selection is committed. */
export async function storePixelAiAvatarCharacter(
  current: PixelAiAvatarSnapshot,
  character: CharacterDefinition,
  assets: Pick<WorldAssetPort, "importImage">,
  signal: AbortSignal,
  select: typeof selectNativePixelAiAvatar = selectNativePixelAiAvatar,
): Promise<PixelAiAvatarSnapshot> {
  const attachments: WorldSavedImage[] = [];
  try {
    signal.throwIfAborted();
    const images = new Map<string, ImageRef>();
    const stored = await mapCharacterImages(character, async (source) => {
      if (!source.startsWith("data:image/png;base64,"))
        throw new Error("pixel_room.ai_avatar_invalid_image");
      const raw = atob(source.slice("data:image/png;base64,".length));
      const bytes = Uint8Array.from(raw, (character) =>
        character.charCodeAt(0),
      );
      const saved = await assets.importImage(
        new Blob([bytes], { type: "image/png" }),
        `pixel-ai-${attachments.length + 1}.png`,
        signal,
      );
      attachments.push(saved);
      const reference = `asset:${saved.assetRef}`;
      images.set(reference, {
        kind: "asset",
        assetRef: saved.assetRef,
        width: saved.width,
        height: saved.height,
      });
      return reference;
    });
    signal.throwIfAborted();
    const definition = worldCharacter(stored, current.sourceOwnerId, images);
    const next = await select(current, definition);
    for (const attachment of attachments) await attachment.commit();
    return next;
  } finally {
    for (const attachment of attachments) attachment.release();
  }
}
