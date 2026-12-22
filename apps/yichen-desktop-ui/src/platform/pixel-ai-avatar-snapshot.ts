import { assertValidWorld, createDefaultWorld, type CharacterDefinition } from "../modules/pixel-room/world-model.js";

export type PixelAiAvatarSnapshot = Readonly<{
  sourceOwnerId: string;
  workspaceId: string;
  contentVersion: string;
  character: CharacterDefinition;
  defaultSelected: boolean;
}>;

export function parsePixelAiAvatarSnapshot(
  value: unknown,
  expectedOwnerId?: string,
  expectedWorkspaceId?: string,
): PixelAiAvatarSnapshot {
  if (value === null || typeof value !== "object" || Array.isArray(value))
    throw invalid();
  const row = value as Record<string, unknown>;
  if (
    typeof row.source_owner_id !== "string" ||
    !/^[a-f0-9]{64}$/.test(row.source_owner_id) ||
    typeof row.workspace_id !== "string" ||
    !/^[a-f0-9]{32}$/.test(row.workspace_id) ||
    typeof row.content_version !== "string" ||
    !/^[a-f0-9]{64}$/.test(row.content_version) ||
    typeof row.default_selected !== "boolean" ||
    (expectedOwnerId !== undefined &&
      row.source_owner_id !== expectedOwnerId) ||
    (expectedWorkspaceId !== undefined &&
      row.workspace_id !== expectedWorkspaceId)
  )
    throw invalid();
  const character = row.character_definition as CharacterDefinition;
  if (!character || character.ownerId !== row.source_owner_id) throw invalid();
  assertValidWorld({
    ...createDefaultWorld(row.source_owner_id),
    characterDefinitions: [character],
  });
  function checkImages(value: unknown): void {
    if (value === null || typeof value !== "object") return;
    if (Array.isArray(value)) {
      value.forEach(checkImages);
      return;
    }
    const image = value as Record<string, unknown>;
    if ("kind" in image) {
      if (
        image.kind !== "asset" ||
        typeof image.width !== "number" ||
        typeof image.height !== "number" ||
        image.width > 512 ||
        image.height > 512
      )
        throw invalid();
    }
    Object.values(image).forEach(checkImages);
  }
  checkImages(character);
  return {
    sourceOwnerId: row.source_owner_id,
    workspaceId: row.workspace_id,
    contentVersion: row.content_version,
    character,
    defaultSelected: row.default_selected,
  };
}

function invalid(): Error {
  return new Error("pixel_room.ai_avatar_invalid_source_payload");
}
