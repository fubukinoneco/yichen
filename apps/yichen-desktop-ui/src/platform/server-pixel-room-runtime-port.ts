import type { CharacterDefinition } from "../modules/pixel-room/world-model.js";
import type { PixelRoomEphemeralAssetLease } from "../modules/pixel-room/runtime-contracts.js";
import type { WorkspaceCapabilityRuntimePort } from "./remote-capability-runtime.js";
import type { ServerConversationRuntimePort } from "./server-conversation-runtime.js";
import type { WorkspaceResourceRuntimePort } from "./workspace-resource-runtime.js";
import type { ServerPixelRoomMapWritePart as MapWritePart, ServerPixelRoomWorldWriteProgress } from "../../../../.tmp/yichen-contracts/index.js";
import type { WorkspacePixelRoomMapBinding } from "../../../../.tmp/yichen-contracts/WorkspacePixelRoomMapBinding.js";

export const SERVER_PIXEL_ROOM_CONTENT_ID = "server.pixel_room";

export type ServerPixelRoomMapWritePart = Readonly<MapWritePart>;
export type ServerPixelRoomMapWriteProgress = Readonly<ServerPixelRoomWorldWriteProgress>;
export type ServerPixelRoomMapWritePort = Readonly<{
  writePart(part: ServerPixelRoomMapWritePart, signal: AbortSignal): Promise<ServerPixelRoomMapWriteProgress>;
}>;
export type ServerPixelRoomBoundMapPort = Readonly<{
  capture(workspaceId: string, signal: AbortSignal): Promise<WorkspacePixelRoomMapBinding | null>;
  writePart(binding: WorkspacePixelRoomMapBinding, part: ServerPixelRoomMapWritePart, signal: AbortSignal): Promise<ServerPixelRoomMapWriteProgress>;
}>;

export type ServerPixelRoomRuntimePorts = Readonly<{
  runtimeKey: string;
  capability: Pick<WorkspaceCapabilityRuntimePort, "invoke">;
  resource: WorkspaceResourceRuntimePort;
  conversationThreads?: ServerConversationRuntimePort["threads"];
  boundMaps?: ServerPixelRoomBoundMapPort;
}>;

export function createServerPixelRoomRuntimePorts(
  runtimeKey: string,
  capability: ServerPixelRoomRuntimePorts["capability"],
  resource: ServerPixelRoomRuntimePorts["resource"],
  boundMaps?: ServerPixelRoomBoundMapPort,
): ServerPixelRoomRuntimePorts {
  return Object.freeze({ runtimeKey, capability, resource, ...(boundMaps === undefined ? {} : { boundMaps }) });
}

export type ServerPixelRoomResourceInvokeRequest = Readonly<{
  operation: string;
  capability: "read" | "write";
  arguments: Record<string, unknown>;
  idempotencyKey?: string;
}>;

export type ServerPixelRoomResourceInvoke = (
  request: ServerPixelRoomResourceInvokeRequest,
) => Promise<Record<string, unknown>>;

export type ServerPixelRoomAppearancePort = Readonly<{
  hasAsset(assetRef: string): boolean;
  assetIds(): Iterable<string>;
  clear(): void;
  retain(versions: ReadonlyMap<string, string>): void;
  character(memberId: string, version: string, signal: AbortSignal): Promise<CharacterDefinition>;
  open(assetRef: string, signal: AbortSignal): Promise<PixelRoomEphemeralAssetLease>;
}>;

export type ServerPixelRoomMediaFactory = (
  workspaceId: string,
  invoke: ServerPixelRoomResourceInvoke,
) => Readonly<{
  appearances: ServerPixelRoomAppearancePort;
  personalAppearances?: import("./personal-pixel-ai-appearance.js").PersonalPixelAiAppearance;
  openImage(assetRef: string, signal: AbortSignal): Promise<PixelRoomEphemeralAssetLease>;
}>;
