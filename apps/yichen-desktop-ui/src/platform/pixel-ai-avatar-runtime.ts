import { isTauri } from "@tauri-apps/api/core";
import {
  assertValidWorld,
  type CharacterDefinition,
  createDefaultWorld,
} from "../modules/pixel-room/world-model.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import type { RemoteCapabilityCommandInvoker } from "./remote-capability-runtime.js";

export const PIXEL_AI_AVATAR_CHANGED_EVENT = "yichen:pixel-ai-avatar-changed";

export type PixelAiAvatarSnapshot = Readonly<{
  sourceOwnerId: string;
  workspaceId: string;
  contentVersion: string;
  character: CharacterDefinition;
  defaultSelected: boolean;
}>;

export function hasNativePixelAiAvatarRuntime(): boolean {
  return isTauri();
}

export async function readNativePixelAiAvatar(
  personId: string,
  invoke: RemoteCapabilityCommandInvoker = invokeDesktopCommand,
): Promise<PixelAiAvatarSnapshot> {
  const result = await invoke<{ person_id: string }, unknown>(
    "pixel_ai_avatar_read",
    "personal.pixel_room.ai_avatar.read",
    { person_id: personId },
  );
  return parsePixelAiAvatarSnapshot(result, personId);
}

export async function selectNativePixelAiAvatar(
  current: PixelAiAvatarSnapshot,
  character: CharacterDefinition,
  invoke: RemoteCapabilityCommandInvoker = invokeDesktopCommand,
): Promise<PixelAiAvatarSnapshot> {
  const result = await invoke<Record<string, unknown>, unknown>(
    "pixel_ai_avatar_select",
    "personal.pixel_room.ai_avatar.select",
    {
      person_id: current.sourceOwnerId,
      expected_content_version: current.contentVersion,
      character_definition: character,
      mutation_id: crypto.randomUUID().replaceAll("-", ""),
    },
  );
  const next = parsePixelAiAvatarSnapshot(
    result,
    current.sourceOwnerId,
    current.workspaceId,
  );
  globalThis.dispatchEvent?.(
    new CustomEvent(PIXEL_AI_AVATAR_CHANGED_EVENT, {
      detail: {
        personId: next.sourceOwnerId,
        contentVersion: next.contentVersion,
      },
    }),
  );
  return next;
}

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
