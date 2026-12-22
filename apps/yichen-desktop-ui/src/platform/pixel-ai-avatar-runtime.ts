import { isTauri } from "@tauri-apps/api/core";
import type { CharacterDefinition } from "../modules/pixel-room/world-model.js";
import { parsePixelAiAvatarSnapshot, type PixelAiAvatarSnapshot } from "./pixel-ai-avatar-snapshot.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import type { RemoteCapabilityCommandInvoker } from "./remote-capability-runtime.js";

export { parsePixelAiAvatarSnapshot, type PixelAiAvatarSnapshot } from "./pixel-ai-avatar-snapshot.js";
export const PIXEL_AI_AVATAR_CHANGED_EVENT = "yichen:pixel-ai-avatar-changed";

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
