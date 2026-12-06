import type { ReactNode } from "react";
import type { ConversationProjectionObserver } from "../conversation/projection-target.js";
import type { ConversationVisibleOwnership } from "../conversation/visible-conversation.js";
import type { PixelRoomActivityProjection } from "./contracts.js";
import type {
  CharacterActionId,
  CharacterDefinition,
  Direction,
  GridPoint,
  Pose,
  World,
  WorldMember,
} from "./world-model.js";

export type WorldRoomActorPresence = Readonly<{
  id: string;
  memberId: string | null;
  displayName: string;
  ownerLabel: string;
  mapId: string;
  position: GridPoint;
  pose: Pose;
  direction?: Direction;
  action?: CharacterActionId;
  statusText: string;
  furnitureInstanceId?: string | null;
  usePointId?: string | null;
  updatedAtUnixMs: number;
  expiresAtUnixMs: number | null;
  appearanceVersion?: string;
  characterDefinition?: CharacterDefinition;
}>;

export type WorldRoomPresenceUpdate = Readonly<{
  mapId: string;
  position: GridPoint;
  pose: Pose;
  direction?: Direction;
  action?: CharacterActionId;
  statusText: string;
  furnitureInstanceId: string | null;
  usePointId: string | null;
}>;

/** All business operations belong to the existing host, never the room. */
export type RoomShortcut = Readonly<{
  kind: "component" | "module";
  id: string;
}>;

export type WorldRoomMode = "personal" | "server" | "trusted_device";

export type WorldMapSaveProgress = Readonly<{
  committedWorld: World;
  pendingWorld: World;
  savedMapIds: ReadonlyArray<string>;
}>;

export type WorldRoomPersistence = Readonly<{
  /** Network adapters can allow bounded low-priority quota waits. */
  saveTimeoutMs?: number;
  /** This adapter saves the live publication, not a separate native draft. */
  saveIsPublished?: true;
  load(signal: AbortSignal): Promise<World>;
  save(
    world: World,
    expectedRevision: number,
    signal: AbortSignal,
    onMapCommitted?: (progress: WorldMapSaveProgress) => void,
  ): Promise<World>;
  loadDraft?(signal: AbortSignal): Promise<World>;
  publish?(
    world: World,
    expectedRevision: number,
    signal: AbortSignal,
  ): Promise<World>;
  saveShared?(
    world: World,
    expectedRevision: number,
    signal: AbortSignal,
    onMapCommitted?: (progress: WorldMapSaveProgress) => void,
  ): Promise<World>;
  refresh?(world: World, signal: AbortSignal): Promise<World>;
}>;

export type WorldRoomHostPorts = Readonly<{
  mode: WorldRoomMode;
  /** The workspace owner. A trusted device entry must supply A, never B. */
  ownerId: string;
  viewerOwnerId?: string;
  workspaceId?: string;
  /** Additional authenticated channels of the same owner-local scene. */
  conversationWorkspaceId?: string | undefined;
  viewerActorId?: string;
  readOnlyLayout?: boolean;
  activityReadIntervalMs?: number;
  member: WorldMember;
  persistence?: WorldRoomPersistence;
  activityReader?: (
    signal: AbortSignal,
  ) => Promise<PixelRoomActivityProjection | null>;
  activityStore?:
    | import("../../platform/beichen-activity-store.js").BeichenActivityStore
    | undefined;
  subscribeActivity?:
    | ((
        listener: (activity: PixelRoomActivityProjection | null) => void,
      ) => () => void)
    | undefined;
  onLiveActivity?:
    | ((
        activity:
          | import("../../platform/conversation-live-runtime.js").ConversationLiveActivity
          | null,
      ) => void)
    | undefined;
  actorPresences?: ReadonlyArray<WorldRoomActorPresence>;
  beichenCharacterDefinition?: CharacterDefinition;
  beichenAppearanceVersion?: string;
  ownBeichenActorId?: string;
  beichenPosition?: WorldRoomPresenceUpdate;
  beichenProjectionSuppressed?: boolean;
  commandBeichen?: (input: WorldRoomPresenceUpdate, signal: AbortSignal) => Promise<void>;
  managedBeichenActors?: readonly Readonly<{ id: string; label: string }>[];
  commandManagedBeichen?: (id: string, input: WorldRoomPresenceUpdate, signal: AbortSignal) => Promise<void>;
  roomClock?: Readonly<{ now: () => Date; label?: string }>;
  updatePresence?: (
    input: WorldRoomPresenceUpdate,
    signal: AbortSignal,
  ) => Promise<void>;
  openShortcut?: (target: RoomShortcut, signal: AbortSignal) => Promise<void>;
  availableShortcuts?: ReadonlyArray<
    RoomShortcut & Readonly<{ label: string }>
  >;
  /** Stable channel authors for local avatar IDs, supplied by the channel owner. */
  publicAuthors?: Readonly<Record<string, string>>;
  publicAuthorsByWorkspace?: Readonly<Record<string, Readonly<Record<string, string>>>>;
  /** Exact public thread IDs from the original channel's typed directory. */
  publicConversationIds?: Readonly<Record<string, readonly string[]>>;
  registerCloseGuard?: (guard: () => boolean | Promise<boolean>) => () => void;
  renderConversation?: (
    onProjectionTarget: ConversationProjectionObserver,
    ownership?: ConversationVisibleOwnership,
    active?: boolean,
  ) => ReactNode;
}>;

export const WORLD_ROOM_CAPABILITIES = Object.freeze({
  moduleId: "system.pixel_room",
  aliases: ["server.pixel_room"],
  defaultEnabled: false,
  execution: "temporary_view",
  staticFirst: true,
  activityReadIntervalMs: 60_000,
  automaticSaveIntervalMs: null,
  requiresHost: [
    "conversation_view",
    "shortcut",
    "server_persistence",
    "trusted_owner",
  ],
} as const);
