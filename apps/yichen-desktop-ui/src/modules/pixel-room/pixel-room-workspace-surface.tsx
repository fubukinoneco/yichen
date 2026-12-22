import { Eye, Power, RotateCw, Trash2, Undo2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";

import type { WorkspacePageDeclaration } from "../../../../../.tmp/yichen-contracts/index.js";
import type { AiFloatingState } from "../../ai/ai-floating-state.js";
import type { AuthenticatedServerRuntimeBundle } from "../../platform/authenticated-server-runtime-bundle.js";
import { remoteBeichenActivityStore } from "../../platform/beichen-activity-store.js";
import {
  createPersonalWorldRuntime,
  type PersonalWorldSource,
} from "../../platform/personal-pixel-room-world-runtime.js";
import { PIXEL_AI_AVATAR_CHANGED_EVENT } from "../../platform/pixel-ai-avatar-runtime.js";
import type { ServerPixelRoomRuntimePorts } from "../../platform/server-pixel-room-ports.js";
import {
  type PublishedRoomSource,
  type ServerWorldRuntimeCore,
} from "../../platform/server-pixel-room-world-runtime.js";
import { serverPixelRoomViews } from "../../platform/server-pixel-room-view-sessions.js";
import type { PixelViewLease } from "../../platform/session-pixel-room-views.js";
import {
  SHARED_ROOM_VISUAL_REFRESH_MS,
  useOwnerSharedRoomProjection,
} from "./owner-shared-room-projection.js";
import { projectBeichenActivitySnapshot } from "./passive-activity.js";
import { initialOwnBeichenPresence, subscribeOwnBeichenPresence } from "./server-beichen-presence.js";
import {
  loadPixelRoomSettings,
  PIXEL_ROOM_SETTINGS_EVENT,
  savePixelRoomSettings,
} from "./settings.js";
import { createWorldAssetPort, type WorldAssetPort } from "./world-assets.js";
import { cleanupRetiredPersonalRoomBrowserData } from "./world-browser-cleanup.js";
import type { CharacterDefinition, WorldMember } from "./world-model.js";
import type {
  WorldRoomActorPresence,
  WorldRoomHostPorts,
  WorldRoomMode,
  WorldRoomPresenceUpdate,
} from "./world-ports.js";
import { WorldRoom } from "./world-room.js";
import { WorldRoomSession } from "./world-session.js";

export type WorldRoomPresentationPorts = Pick<
  WorldRoomHostPorts,
  | "openShortcut"
  | "availableShortcuts"
  | "registerCloseGuard"
  | "renderConversation"
  | "activityStore"
>;

type PixelRoomWorkspaceSurfaceProps = Readonly<{
  aiState: AiFloatingState;
  personId: string;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  userDisplayName: string;
  personalBeichenEnabled?: boolean;
  workspacePage: WorkspacePageDeclaration;
  active?: boolean;
  viewId?: string;
  presentationPorts?: WorldRoomPresentationPorts;
}>;

export function PixelRoomWorkspaceSurface(
  props: PixelRoomWorkspaceSurfaceProps,
) {
  if (props.active === false) return null;
  return (
    <PixelRoomWorkspaceSession
      key={`${props.serverRuntimes.runtimeScope}:${props.personId}:${props.workspacePage.workspace_id}`}
      {...props}
    />
  );
}

function PixelRoomWorkspaceSession(props: PixelRoomWorkspaceSurfaceProps) {
  const mode = pixelRoomWorkspaceMode(props.workspacePage);
  if (mode === "server") {
    return (
      <ServerPixelRoomWorkspaceSession
        {...props}
        runtimePorts={props.serverRuntimes.remotePixelRoom}
      />
    );
  }
  if (mode === "trusted_device") {
    return <TrustedPixelRoomEntryView {...props} />;
  }
  return <LocalPersonalPixelRoomWorkspaceSession {...props} />;
}

export function pixelRoomWorkspaceMode(
  page: WorkspacePageDeclaration,
): WorldRoomMode {
  return page.kind === "server"
    ? "server"
    : page.kind === "trusted_device"
      ? "trusted_device"
      : "personal";
}

export function trustedPixelRoomEntryPreferenceId(workspaceId: string): string {
  return `view:trusted:${workspaceId}`;
}

function TrustedPixelRoomEntryView(props: PixelRoomWorkspaceSurfaceProps) {
  const preferenceId = trustedPixelRoomEntryPreferenceId(
    props.workspacePage.workspace_id,
  );
  const enabled = useRoomEnabled(preferenceId);
  if (!enabled) return <RoomActivation personId={preferenceId} />;
  return <PersonalPixelRoomSourceSession {...props} mode="trusted_device" />;
}

function LocalPersonalPixelRoomWorkspaceSession(
  props: PixelRoomWorkspaceSurfaceProps,
) {
  const enabled = useRoomEnabled(props.personId);
  if (!enabled) return <RoomActivation personId={props.personId} />;
  return <PersonalPixelRoomSourceSession {...props} mode="personal" />;
}

function PersonalPixelRoomSourceSession(
  props: PixelRoomWorkspaceSurfaceProps &
    Readonly<{ mode: "personal" | "trusted_device" }>,
) {
  const [retryRevision, setRetryRevision] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [connection, setConnection] = useState<Readonly<{
    runtime: ReturnType<typeof createPersonalWorldRuntime>;
    source: PersonalWorldSource;
  }> | null>(null);
  const capability =
    props.mode === "trusted_device"
      ? props.serverRuntimes.remoteCapability
      : undefined;
  // biome-ignore lint/correctness/useExhaustiveDependencies: Manual retry replaces only this temporary source view.
  useEffect(() => {
    const runtime = createPersonalWorldRuntime(
      props.workspacePage.workspace_id,
      {
        mode: props.mode,
        ...(capability === undefined ? {} : { capability }),
      },
    );
    const session = new WorldRoomSession({ mode: props.mode });
    session.registerResource("lease", () => runtime.dispose());
    let active = true;
    setConnection(null);
    setError(null);
    void session
      .request("personal-source", (signal) => runtime.loadSource(signal))
      .then((source) => {
        if (!active || source === undefined) return;
        if (props.mode === "personal" && source.ownerId !== props.personId)
          throw new Error("pixel_room.source_owner_mismatch");
        if (props.mode === "trusted_device") {
          const preferenceId = trustedPixelRoomEntryPreferenceId(
            source.workspaceId,
          );
          const settings = loadPixelRoomSettings(source.ownerId);
          if (!settings.enabled)
            savePixelRoomSettings(source.ownerId, {
              ...settings,
              enabled: true,
            });
          const closeDisabledEntry = () => {
            if (loadPixelRoomSettings(source.ownerId).enabled) return;
            const entry = loadPixelRoomSettings(preferenceId);
            if (entry.enabled)
              savePixelRoomSettings(preferenceId, { ...entry, enabled: false });
          };
          globalThis.addEventListener?.(
            PIXEL_ROOM_SETTINGS_EVENT,
            closeDisabledEntry,
          );
          session.registerResource("subscription", () =>
            globalThis.removeEventListener?.(
              PIXEL_ROOM_SETTINGS_EVENT,
              closeDisabledEntry,
            ),
          );
        }
        setConnection({ runtime, source });
      })
      .catch((cause: unknown) => {
        if (active)
          setError(
            cause instanceof Error ? cause.message : "主人房间暂时无法读取。",
          );
      });
    return () => {
      active = false;
      session.dispose();
    };
  }, [
    capability,
    props.mode,
    props.personId,
    props.workspacePage.workspace_id,
    retryRevision,
  ]);
  if (connection === null)
    return (
      <ServerRoomState
        code={
          error === null
            ? "pixel_room.source_loading"
            : "pixel_room.source_unavailable"
        }
        message={error ?? "正在读取主人房间..."}
        {...(error === null
          ? {}
          : { retry: () => setRetryRevision((revision) => revision + 1) })}
      />
    );
  return (
    <PersonalPixelRoomOwnerView
      {...props}
      runtime={connection.runtime}
      source={connection.source}
    />
  );
}

function PersonalPixelRoomOwnerView(
  props: PixelRoomWorkspaceSurfaceProps &
    Readonly<{
      runtime: ReturnType<typeof createPersonalWorldRuntime>;
      source: PersonalWorldSource;
      mode: "personal" | "trusted_device";
    }>,
) {
  const enabled = useRoomEnabled(props.source.ownerId);
  if (!enabled) return <RoomActivation personId={props.source.ownerId} />;
  return <PersonalPixelRoomView {...props} />;
}

function PersonalPixelRoomView(
  props: PixelRoomWorkspaceSurfaceProps &
    Readonly<{
      runtime: ReturnType<typeof createPersonalWorldRuntime>;
      source: PersonalWorldSource;
      mode: "personal" | "trusted_device";
    }>,
) {
  const [beichenPosition, setBeichenPosition] = useState<WorldRoomPresenceUpdate | undefined>();
  const shared = useOwnerSharedRoomProjection(
    props.mode,
    props.source,
    props.serverRuntimes,
    props.runtime.assetBackend,
    props.runtime,
  );
  const viewerActive = useRef(props.aiState.open);
  viewerActive.current = props.aiState.open;
  const remoteActivity = useMemo(
    () =>
      props.mode === "trusted_device"
        ? remoteBeichenActivityStore(
            props.serverRuntimes.remoteCapability,
            props.source.ownerId,
            props.source.workspaceId,
          )
        : null,
    [
      props.mode,
      props.serverRuntimes.remoteCapability,
      props.source.ownerId,
      props.source.workspaceId,
    ],
  );
  const [retryRevision, setRetryRevision] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [cleanupWarning, setCleanupWarning] = useState(false);
  const [assets, setAssets] = useState<WorldAssetPort | null>(null);
  const [beichenCharacter, setBeichenCharacter] =
    useState<CharacterDefinition>();
  const beichenAppearanceVersion = useRef<string | null>(null);
  useEffect(() => {
    let active = true;
    let appearanceGeneration = 0;
    const controller = new AbortController();
    const load = () => {
      const requestGeneration = ++appearanceGeneration;
      void props.runtime.readAiAvatar(controller.signal).then(
        (snapshot) => {
          if (active && requestGeneration === appearanceGeneration) {
            beichenAppearanceVersion.current = snapshot.contentVersion;
            setBeichenCharacter(snapshot.character);
          }
        },
        () => {
          if (active && requestGeneration === appearanceGeneration) {
            beichenAppearanceVersion.current = null;
            setBeichenCharacter(undefined);
          }
        },
      );
    };
    setBeichenCharacter(undefined);
    beichenAppearanceVersion.current = null;
    load();
    const changed = (event: Event) => {
      const detail = (event as CustomEvent<{ personId: string }>).detail;
      if (detail?.personId === props.source.ownerId) load();
    };
    globalThis.addEventListener(PIXEL_AI_AVATAR_CHANGED_EVENT, changed);
    return () => {
      active = false;
      controller.abort();
      globalThis.removeEventListener(PIXEL_AI_AVATAR_CHANGED_EVENT, changed);
    };
  }, [props.runtime, props.source.ownerId]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Manual retry restarts the bounded room bootstrap.
  useEffect(() => {
    const session = new WorldRoomSession({
      mode: props.mode,
      ownerId: props.source.ownerId,
    });
    const assets = createWorldAssetPort(props.source.ownerId, {
      mode: props.mode,
      backend: shared.assetBackend,
    });
    session.registerResource("lease", () => assets.dispose());
    let active = true;
    setAssets(null);
    setError(null);
    setCleanupWarning(false);
    void (async () => {
      if (props.mode === "personal") {
        try {
          await cleanupRetiredPersonalRoomBrowserData(
            props.source.ownerId,
            props.mode,
          );
        } catch {
          if (active) setCleanupWarning(true);
        }
      }
      if (!active || session.disposed) return;
      await session.request("personal-world", (signal) =>
        props.runtime.loadSnapshot(signal),
      );
      if (active && !session.disposed) setAssets(assets);
    })().catch((cause: unknown) => {
      if (active)
        setError(
          cause instanceof Error ? cause.message : "主人房间暂时无法读取。",
        );
    });
    return () => {
      active = false;
      session.dispose();
    };
  }, [
    props.mode,
    props.runtime,
    props.source.ownerId,
    shared.assetBackend,
    retryRevision,
  ]);
  const readActivity = useCallback<
    NonNullable<WorldRoomHostPorts["activityReader"]>
  >(
    async (signal) => {
      const position = await props.runtime.readBeichenPosition(signal);
      signal.throwIfAborted();
      setBeichenPosition(position.presence);
      if (props.mode === "trusted_device") {
        try {
          const appearance = await props.runtime.readAiAvatar(signal);
          if (appearance.contentVersion !== beichenAppearanceVersion.current) {
            beichenAppearanceVersion.current = appearance.contentVersion;
            setBeichenCharacter(appearance.character);
          }
        } catch {
          signal.throwIfAborted();
          beichenAppearanceVersion.current = null;
          setBeichenCharacter(undefined);
        }
      }
      const store =
        props.mode === "personal"
          ? props.presentationPorts?.activityStore
          : undefined;
      if (store === undefined) {
        const snapshot = remoteActivity?.snapshot();
        return snapshot == null
          ? props.runtime.readActivity(signal)
          : projectBeichenActivitySnapshot(snapshot);
      }
      signal.throwIfAborted();
      return projectBeichenActivitySnapshot(
        store.snapshot(),
        viewerActive.current,
      );
    },
    [
      props.mode,
      props.runtime,
      props.presentationPorts?.activityStore,
      remoteActivity,
    ],
  );
  const subscribeActivity = useCallback<
    NonNullable<WorldRoomHostPorts["subscribeActivity"]>
  >(
    (listener) => {
      const store =
        props.mode === "personal"
          ? props.presentationPorts?.activityStore
          : remoteActivity;
      if (store == null) return () => undefined;
      const update = () =>
        listener(
          projectBeichenActivitySnapshot(
            store.snapshot(),
            props.mode === "personal" && viewerActive.current,
          ),
        );
      const stop = store.subscribe(update);
      update();
      return stop;
    },
    [props.mode, props.presentationPorts?.activityStore, remoteActivity],
  );
  const commandBeichen = useCallback<NonNullable<WorldRoomHostPorts["commandBeichen"]>>(
    async (input, signal) => {
      const snapshot = await props.runtime.commandBeichenPosition(input, signal);
      signal.throwIfAborted();
      setBeichenPosition(snapshot.presence);
    }, [props.runtime],
  );
  const host = useMemo<WorldRoomHostPorts>(
    () => ({
      ...props.presentationPorts,
      activityStore:
        props.mode === "personal"
          ? props.presentationPorts?.activityStore
          : undefined,
      mode: props.mode,
      ownerId: props.source.ownerId,
      viewerOwnerId: props.source.ownerId,
      workspaceId: props.source.workspaceId,
      member: { memberId: props.source.ownerId, role: "owner" },
      publicAuthors: shared.projection?.publicAuthors ?? {
        owner: "owner",
        beichen: "beichen",
      },
      publicConversationIds: shared.projection?.publicConversationIds ?? {},
      publicAuthorsByWorkspace: shared.projection?.publicAuthorsByWorkspace ?? {},
      conversationWorkspaceId: shared.projection?.workspaceId,
      actorPresences: shared.projection?.actors ?? [],
      ownBeichenActorId: "beichen",
      ...(beichenPosition === undefined ? {} : { beichenPosition }),
      beichenProjectionSuppressed: shared.projection?.serverAvailable === true && !shared.projection.actors.some((actor) => actor.id === "beichen"),
      commandBeichen,
      ...(props.mode === "personal" ? { managedBeichenActors: shared.projection?.managedActors ?? [],
        commandManagedBeichen: (id: string, input: WorldRoomPresenceUpdate, signal: AbortSignal) => props.runtime.commandPersonalSourcePosition(id, input, signal) } : {}),
      activityReadIntervalMs: SHARED_ROOM_VISUAL_REFRESH_MS,
      ...(beichenCharacter?.ownerId !== props.source.ownerId
        ? {}
        : {
            beichenCharacterDefinition: beichenCharacter,
            ...(beichenAppearanceVersion.current === null
              ? {}
              : {
                  beichenAppearanceVersion: beichenAppearanceVersion.current,
                }),
          }),
      ...(props.mode === "personal"
        ? { updatePresence: shared.updatePresence }
        : {}),
      persistence: props.runtime.persistence,
      activityReader: readActivity,
      subscribeActivity,
      onLiveActivity: remoteActivity?.receive,
    }),
    [
      props.mode,
      props.presentationPorts,
      props.runtime,
      props.source.ownerId,
      props.source.workspaceId,
      readActivity,
      subscribeActivity,
      remoteActivity,
      shared.projection,
      shared.updatePresence,
      beichenCharacter,
      beichenPosition,
      commandBeichen,
    ],
  );
  if (assets === null)
    return (
      <ServerRoomState
        code={
          error === null
            ? "pixel_room.loading"
            : "pixel_room.source_unavailable"
        }
        message={error ?? "正在读取主人房间..."}
        {...(error === null
          ? {}
          : { retry: () => setRetryRevision((revision) => revision + 1) })}
      />
    );
  return (
    <div
      style={{
        display: "flex",
        flexDirection: "column",
        height: "100%",
        minHeight: 0,
      }}
    >
      {cleanupWarning && (
        <div
          role="status"
          style={{
            padding: "6px 12px",
            background: "#fff4ce",
            color: "#614e14",
            fontSize: 12,
          }}
        >
          浏览器房间缓存未清理，已保留原数据。
        </div>
      )}
      <div style={{ flex: 1, minHeight: 0 }}>
        <WorldRoom
          personId={props.source.ownerId}
          userDisplayName={props.source.displayName}
          host={host}
          assetPort={assets}
        />
      </div>
    </div>
  );
}

function ServerPixelRoomWorkspaceSession(
  props: PixelRoomWorkspaceSurfaceProps &
    Readonly<{ runtimePorts: ServerPixelRoomRuntimePorts }>,
) {
  // Preserve the existing local viewer-preference key; it is not the world owner.
  const preferenceId = `server:${props.workspacePage.workspace_id}`;
  const enabled = useRoomEnabled(preferenceId);
  const serverAvailable = workspacePixelRoomAvailable(props.workspacePage);
  if (!serverAvailable)
    return (
      <ServerRoomState
        code="pixel_room.not_published"
        message="服务器尚未开启像素房间。"
      />
    );
  if (!enabled) return <RoomActivation personId={preferenceId} />;
  return <ServerPixelRoomView {...props} preferenceId={preferenceId} />;
}

function ServerPixelRoomView(
  props: PixelRoomWorkspaceSurfaceProps &
    Readonly<{
      runtimePorts: ServerPixelRoomRuntimePorts;
      preferenceId: string;
    }>,
) {
  const [refreshRevision, setRefreshRevision] = useState(0);
  const [inspect, setInspect] = useState(false);
  const [restoredRevision, setRestoredRevision] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [actorPresences, setActorPresences] = useState<
    ReadonlyArray<WorldRoomActorPresence>
  >([]);
  const [roomClock, setRoomClock] = useState<NonNullable<
    WorldRoomHostPorts["roomClock"]
  > | null>(null);
  const memberPresence = useRef<WorldRoomPresenceUpdate | null>(null);
  const lastPresenceRenewal = useRef(0);
  const ownBeichenPresence = useRef<ReturnType<
    typeof subscribeOwnBeichenPresence
  > | null>(null);
  const [connection, setConnection] = useState<Readonly<{
    runtime: ServerWorldRuntimeCore;
    lease: PixelViewLease;
    signal: AbortSignal;
    assets: WorldAssetPort;
    member: WorldMember;
    displayName: string;
    source: PublishedRoomSource;
    initialMap: Readonly<{
      id: string;
      entry: Readonly<{ column: number; row: number }>;
    }>;
  }> | null>(null);
  const views = useMemo(() => serverPixelRoomViews(props.runtimePorts), [props.runtimePorts]);
  const subscribeView = useCallback((listener: () => void) => connection?.lease.subscribe(listener) ?? (() => undefined), [connection]);
  const snapshotView = useCallback(() => connection?.lease.snapshot() ?? null, [connection]);
  const view = useSyncExternalStore(subscribeView, snapshotView, snapshotView);
  const sourceOwnerId = connection?.source.ownerPersonId ?? null;
  const remoteActivity = useMemo(
    () =>
      sourceOwnerId === null
        ? null
        : remoteBeichenActivityStore(
            props.runtimePorts.capability,
            sourceOwnerId,
            props.workspacePage.workspace_id,
          ),
    [
      sourceOwnerId,
      props.runtimePorts.capability,
      props.workspacePage.workspace_id,
    ],
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: An explicit manual retry replaces only this viewer connection.
  useEffect(() => {
    const controller = new AbortController();
    let lease: PixelViewLease | undefined;
    let active = true;
    setError(null);
    setConnection(null);
    setActorPresences([]);
    setRoomClock(null);
    memberPresence.current = null;
    void views.open(props.workspacePage.workspace_id,
      props.viewId ?? "primary-room", controller.signal, inspect ? "inspect" : "edit")
      .then((opened) => {
        if (!active) { opened.detach(); return; }
        lease = opened;
        const runtime = opened.runtime;
        const source = runtime.source;
        const member = runtime.member;
        const firstMap = opened.composition.viewState?.restore()?.world.maps[0];
        if (firstMap === undefined || source === null || member === null)
          throw new Error("pixel_room.world_map_missing");
        setConnection({
          runtime,
          lease: opened,
          signal: controller.signal,
          assets: opened.assets,
          member,
          displayName: runtime.memberDisplayName,
          source,
          initialMap: { id: firstMap.id, entry: firstMap.entry },
        });
      })
      .catch((cause: unknown) => {
        if (active)
          setError(
            cause instanceof Error ? cause.message : "房间暂时无法读取。",
          );
      });
    return () => {
      active = false;
      controller.abort();
      lease?.detach();
    };
  }, [views, props.workspacePage.workspace_id, props.viewId, inspect, refreshRevision]);
  useEffect(() => {
    const store = props.presentationPorts?.activityStore;
    if (
      connection === null ||
      props.personalBeichenEnabled !== true ||
      connection.source.ownerMemberId === connection.member.memberId
    )
      return;
    const initialization = new AbortController();
    const position = { mapId: connection.initialMap.id, position: connection.initialMap.entry };
    let subscription: ReturnType<typeof subscribeOwnBeichenPresence> | null = null;
    void connection.runtime.updatePresence(initialOwnBeichenPresence(position), initialization.signal)
      .then(() => {
        if (initialization.signal.aborted || store == null) return;
        subscription = subscribeOwnBeichenPresence({ store, position: () => position,
          publish: (presence, signal) => connection.runtime.updatePresence(presence, signal) });
        ownBeichenPresence.current = subscription;
      }).catch(() => undefined);
    return () => {
      initialization.abort();
      if (ownBeichenPresence.current === subscription)
        ownBeichenPresence.current = null;
      subscription?.dispose();
    };
  }, [
    connection,
    props.personalBeichenEnabled,
    props.presentationPorts?.activityStore,
  ]);
  const readActivity = useCallback<
    NonNullable<WorldRoomHostPorts["activityReader"]>
  >(
    async (signal) => {
      if (connection === null) throw new Error("pixel_room.server_unavailable");
      let snapshot: Awaited<ReturnType<ServerWorldRuntimeCore["readPresence"]>>;
      try {
        snapshot = await connection.runtime.readPresence(signal);
      } catch (cause) {
        setActorPresences([]);
        setRoomClock(null);
        throw cause;
      }
      signal.throwIfAborted();
      setActorPresences(snapshot.actors);
      if (snapshot.serverNowUnixMs !== undefined) {
        const receivedAt = Date.now();
        const sampledAt = snapshot.serverNowUnixMs;
        const offset = snapshot.serverUtcOffsetMinutes;
        setRoomClock({
          label: offset === undefined ? "服务器时刻 · 本地时区" : "服务器",
          now: () => {
            const instant = new Date(sampledAt + Date.now() - receivedAt);
            return offset === undefined
              ? instant
              : new Date(
                  instant.getTime() +
                    (offset + instant.getTimezoneOffset()) * 60_000,
                );
          },
        });
      }
      const current = memberPresence.current;
      if (
        current !== null &&
        Date.now() - lastPresenceRenewal.current >= 60_000
      ) {
        try {
          await connection.runtime.updatePresence(
            { ...current, actorKind: "member" },
            signal,
          );
          lastPresenceRenewal.current = Date.now();
          ownBeichenPresence.current?.refresh();
        } catch {
          signal.throwIfAborted();
        }
      }
      return snapshot.activity;
    },
    [connection],
  );
  const updatePresence = useCallback<
    NonNullable<WorldRoomHostPorts["updatePresence"]>
  >(
    async (input, signal) => {
      if (connection === null) throw new Error("pixel_room.server_unavailable");
      await connection.runtime.updatePresence(
        { ...input, actorKind: "member" },
        signal,
      );
      memberPresence.current = input;
      lastPresenceRenewal.current = Date.now();
    },
    [connection],
  );
  const subscribeActivity = useCallback<
    NonNullable<WorldRoomHostPorts["subscribeActivity"]>
  >(
    (listener) => {
      if (remoteActivity === null) return () => undefined;
      return remoteActivity.subscribe(() => {
        const snapshot = remoteActivity.snapshot();
        if (snapshot === null) {
          listener(null);
          return;
        }
        const projection = projectBeichenActivitySnapshot(snapshot);
        listener(projection);
        const activity = projection.beichen;
        setActorPresences((actors) =>
          actors.map((actor) =>
            actor.id === "beichen"
              ? {
                  ...actor,
                  statusText: activity?.statusText ?? "",
                  action: actor.pose === "sitting"
                    ? (activity?.state === "idle" || activity == null ? "sit" : "work-seated")
                    : (activity?.state === "idle" || activity == null ? "idle" : "work"),
                }
              : actor,
          ),
        );
      });
    },
    [remoteActivity],
  );
  const commandBeichen = useCallback<NonNullable<WorldRoomHostPorts["commandBeichen"]>>(
    async (input, signal) => {
      if (connection === null) throw new Error("pixel_room.server_unavailable");
      if (connection.source.ownerMemberId === connection.member.memberId) {
        if (props.personId !== connection.source.ownerPersonId) throw new Error("pixel_room.content_forbidden");
        const native = createPersonalWorldRuntime(connection.source.personalWorkspaceId, { mode: "personal" });
        try { await native.commandBeichenPosition(input, signal); } finally { native.dispose(); }
      } else {
        await connection.runtime.updatePresence({ ...input, actorKind: "beichen", beichenPlacementIntent: "command" }, signal);
      }
      const snapshot = await connection.runtime.readPresence(signal);
      signal.throwIfAborted();
      setActorPresences(snapshot.actors);
    }, [connection, props.personId],
  );
  const host = useMemo<WorldRoomHostPorts | null>(() => {
    if (connection === null) return null;
    const publicAuthors = connection.runtime.publicAuthors();
    return {
      ...props.presentationPorts,
      mode: "server",
      ownerId: connection.source.ownerPersonId,
      viewerOwnerId: connection.member.memberId,
      workspaceId: props.workspacePage.workspace_id,
      member: connection.member,
      viewerActorId:
        connection.source.ownerMemberId === connection.member.memberId
          ? "owner"
          : `member:${connection.member.memberId}`,
      readOnlyLayout: inspect || view?.status !== "ready" || connection.lease.persistence.saveShared === undefined,
      activityReadIntervalMs: SHARED_ROOM_VISUAL_REFRESH_MS,
      publicAuthors,
      publicConversationIds: { [connection.runtime.workspaceId]: connection.runtime.publicConversationIds() },
      publicAuthorsByWorkspace: { [connection.runtime.workspaceId]: publicAuthors },
      persistence: connection.lease.persistence,
      activityReader: readActivity,
      subscribeActivity,
      onLiveActivity: remoteActivity?.receive,
      actorPresences,
      ...(props.personalBeichenEnabled === true || (connection.source.ownerMemberId === connection.member.memberId && props.personId === connection.source.ownerPersonId)
        ? { ownBeichenActorId: connection.source.ownerMemberId === connection.member.memberId ? "beichen" : `beichen:${connection.member.memberId}`, commandBeichen }
        : {}),
      ...(roomClock === null ? {} : { roomClock }),
      updatePresence,
    };
  }, [
    connection,
    actorPresences,
    roomClock,
    readActivity,
    subscribeActivity,
    remoteActivity,
    updatePresence,
    props.presentationPorts,
    props.workspacePage.workspace_id,
    props.personId,
    props.personalBeichenEnabled,
    commandBeichen,
    inspect,
    view?.status,
  ]);
  const inspectButton = (disabled = false) => (
    <button type="button" title={inspect ? "返回草稿" : "查看当前房间"} aria-label={inspect ? "返回草稿" : "查看当前房间"}
      disabled={disabled} onClick={() => setInspect((current) => !current)}>
      {inspect ? <Undo2 size={16} aria-hidden="true" /> : <Eye size={16} aria-hidden="true" />}
    </button>
  );
  if (connection === null || host === null) {
    const state = (
      <ServerRoomState
        code={
          error === null
            ? "pixel_room.loading"
            : "pixel_room.server_unavailable"
        }
        message={error ?? "正在读取服务器房间..."}
        {...(error === null
          ? {}
          : { retry: () => setRefreshRevision((revision) => revision + 1) })}
      />
    );
    return inspect ? <div className="pixel-room-scene">
      <div className="world-toolbar">{inspectButton()}</div>{state}
    </div> : state;
  }
  const retryOriginal = async () => {
    setError(null);
    const signal = AbortSignal.any([connection.signal, AbortSignal.timeout(120_000)]);
    try {
      await connection.lease.retryOriginal(signal);
      if (!connection.signal.aborted) setRestoredRevision((revision) => revision + 1);
    } catch (cause) {
      if (!connection.signal.aborted) setError(cause instanceof Error ? cause.message : "原保存暂时无法确认。");
    }
  };
  const discardConflict = async () => {
    if (inspect || connection.signal.aborted || connection.lease.snapshot()?.status !== "conflict") return;
    if (!window.confirm("放弃未保存的房间草稿，并从当前发布的房间重新开始？已保存的内容不会被撤回。")) return;
    try {
      await connection.lease.discardConflict(AbortSignal.any([connection.signal, AbortSignal.timeout(30_000)]));
      if (!connection.signal.aborted) setError(null);
    } catch {
      // The lease retains the draft and exposes the recovery error while attached.
    }
  };
  return (
    <div className="pixel-room-scene" style={{ display: "flex", flexDirection: "column", height: "100%", minHeight: 0 }}>
      <div className="world-toolbar">
        {inspectButton(view?.status === "saving" || view?.status === "reloading")}
        {view?.status === "unknown" && <button type="button" title="重试原保存" aria-label="重试原保存"
          onClick={() => void retryOriginal()}><RotateCw size={16} aria-hidden="true" /></button>}
        {!inspect && view?.status === "conflict" && <button type="button" title="放弃草稿并重新编辑" aria-label="放弃草稿并重新编辑"
          onClick={() => void discardConflict()}><Trash2 size={16} aria-hidden="true" /></button>}
        {(view?.error ?? error) && <span role="status">{view?.error ?? error}</span>}
        {view?.status === "saving" && <span role="status">正在保存房间</span>}
        {view?.status === "reloading" && <span role="status">正在重新读取房间</span>}
      </div>
      <div style={{ flex: 1, minHeight: 0 }}>
        <WorldRoom key={`${view?.editorGeneration ?? 0}:${restoredRevision}`}
          personId={connection.source.ownerPersonId}
          preferenceId={props.preferenceId}
          userDisplayName={connection.displayName}
          host={host}
          assetPort={connection.assets}
          sessionComposition={connection.lease.composition}
        />
      </div>
    </div>
  );
}

function useRoomEnabled(personId: string): boolean {
  const [enabled, setEnabled] = useState(
    () => loadPixelRoomSettings(personId).enabled,
  );
  useEffect(() => {
    const refresh = () => setEnabled(loadPixelRoomSettings(personId).enabled);
    refresh();
    globalThis.addEventListener?.(PIXEL_ROOM_SETTINGS_EVENT, refresh);
    return () =>
      globalThis.removeEventListener?.(PIXEL_ROOM_SETTINGS_EVENT, refresh);
  }, [personId]);
  return enabled;
}

function RoomActivation({ personId }: Readonly<{ personId: string }>) {
  return (
    <div className="pixel-room-server-state">
      <button
        type="button"
        onClick={() =>
          savePixelRoomSettings(personId, {
            ...loadPixelRoomSettings(personId),
            enabled: true,
          })
        }
      >
        <Power size={16} aria-hidden="true" /> 开启像素房间
      </button>
    </div>
  );
}

function workspacePixelRoomAvailable(page: WorkspacePageDeclaration): boolean {
  return page.fixed_modules.some(
    (module) =>
      module.module_id === "server.pixel_room" &&
      module.kind === "pixel_room" &&
      module.availability === "available" &&
      module.service_mode === "workspace_service",
  );
}

function ServerRoomState({
  code,
  message,
  retry,
}: Readonly<{ code: string; message: string; retry?: () => void }>) {
  return (
    <div
      className="pixel-room-server-state"
      role="status"
      data-pixel-room-error={code}
    >
      <p>{message}</p>
      {retry === undefined ? null : (
        <button
          type="button"
          onClick={retry}
          aria-label="重新读取房间"
          title="重新读取"
        >
          <RotateCw size={16} aria-hidden="true" />
        </button>
      )}
    </div>
  );
}
