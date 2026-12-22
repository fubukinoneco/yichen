import type { WorldImageBackend } from "../modules/pixel-room/world-assets.js";
import type { WorldRoomPersistence } from "../modules/pixel-room/world-ports.js";
import type { WorkspacePixelRoomMapBinding } from "../../../../.tmp/yichen-contracts/WorkspacePixelRoomMapBinding.js";
import { ServerPixelAiAppearance } from "./server-pixel-ai-appearance.js";
import { PersonalPixelAiAppearance } from "./personal-pixel-ai-appearance.js";
import { openServerPixelRoomAsset, invokeServerPixelRoomResourceWithRateLimit } from "./server-pixel-room-assets.js";
import { ServerWorldRuntimeCore } from "./server-pixel-room-core.js";
import { createServerConversationRuntime } from "./server-conversation-runtime.js";
import type { PixelViewAccess } from "./session-pixel-room-views.js";
import {
  remoteServerPixelRoomRuntimePorts,
  type ServerPixelRoomRuntimePorts,
} from "./server-pixel-room-ports.js";

export * from "./server-pixel-room-core.js";

export class ServerWorldRuntime extends ServerWorldRuntimeCore {
  readonly mapWriteAvailable: boolean;
  readonly #binding: WorkspacePixelRoomMapBinding | null;

  constructor(
    workspaceId: string,
    ports: ServerPixelRoomRuntimePorts = remoteServerPixelRoomRuntimePorts,
    binding: WorkspacePixelRoomMapBinding | null = null,
    access: PixelViewAccess = "edit",
  ) {
    const captured = binding === null ? null : structuredClone(binding);
    const boundMaps = ports.boundMaps;
    const conversation = createServerConversationRuntime(ports.capability);
    super(workspaceId, { ...ports, conversationThreads: conversation.threads.bind(conversation) }, (workspace, invoke) => ({
      appearances: new ServerPixelAiAppearance(workspace, invoke),
      personalAppearances: new PersonalPixelAiAppearance((operation, arguments_, signal) =>
        invokeServerPixelRoomResourceWithRateLimit(invoke, { operation, capability: "read", arguments: arguments_ }, signal)),
      openImage: (assetRef, signal) => openServerPixelRoomAsset(invoke, assetRef, "image", signal),
    }), captured === null || boundMaps === undefined || access === "inspect" ? undefined : {
      writePart: (part, signal) => boundMaps.writePart(captured, part, signal),
    });
    this.#binding = captured;
    this.mapWriteAvailable = captured !== null && boundMaps !== undefined && access === "edit";
  }

  override async loadSnapshot(signal: AbortSignal) {
    const snapshot = await super.loadSnapshot(signal);
    this.#assertBinding(snapshot);
    return snapshot;
  }

  override async loadPublishedSource(signal: AbortSignal) {
    const snapshot = await super.loadPublishedSource(signal);
    this.#assertBinding(snapshot);
    return snapshot;
  }

  #assertBinding(snapshot: Awaited<ReturnType<ServerWorldRuntimeCore["loadPublishedSource"]>>): void {
    if (this.#binding === null) return;
    const expected = this.#binding.publication;
    const source = expected.published_source;
    if (expected.schema_version !== 1 || expected.published_workspace_id !== this.workspaceId
      || snapshot.member.memberId !== expected.member_id || snapshot.source.ownerPersonId !== source.owner_person_id
      || snapshot.source.personalWorkspaceId !== source.personal_workspace_id || snapshot.source.ownerMemberId !== source.owner_member_id
      || snapshot.source.frameworkActorId !== source.framework_actor_id) throw new Error("remote.request_context_changed");
  }
}

export function createServerWorldRuntime(
  workspaceId: string,
  ports: ServerPixelRoomRuntimePorts = remoteServerPixelRoomRuntimePorts,
  binding: WorkspacePixelRoomMapBinding | null = null,
  access: PixelViewAccess = "edit",
): ServerWorldRuntime {
  return new ServerWorldRuntime(workspaceId, ports, binding, access);
}

export function createServerWorldPersistence(
  workspaceId: string,
  ports: ServerPixelRoomRuntimePorts = remoteServerPixelRoomRuntimePorts,
): WorldRoomPersistence {
  return createServerWorldRuntime(workspaceId, ports).persistence;
}

export function createServerWorldAssetBackend(
  workspaceId: string,
  ports: ServerPixelRoomRuntimePorts = remoteServerPixelRoomRuntimePorts,
): WorldImageBackend {
  return createServerWorldRuntime(workspaceId, ports).assetBackend;
}
