import {
  Check,
  Home,
  MapPin,
  MessageCircle,
  Play,
  Plus,
  Power,
  RefreshCw,
  Save,
  Trash2,
  Wrench,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { subscribeConversationLive } from "../../platform/conversation-live-runtime.js";
import { LocalConfirmationLayer } from "../../ui/confirmation-layer.js";
import type { ConversationProjectionTarget } from "../conversation/projection-target.js";
import { furnitureActionCommands } from "./action-commands.js";
import { planOwnBeichenPosition } from "./beichen-position-command.js";
import type {
  PixelRoomActivityProjection,
  PixelRoomSettings,
} from "./contracts.js";
import { applyPixelAiAppearance } from "./pixel-ai-appearance-view.js";
import { SceneAssetProvider } from "./scene/asset-provider.js";
import { getCharacterLibrary } from "./scene/characters.js";
import {
  definitionFor,
  furnitureAt,
  paintTile,
  placeFurniture,
  removeFurniture,
  safePortal,
} from "./scene/model.js";
import { WALK_STEP_MS } from "./scene/movement.js";
import { PortalEditor, RoomTools } from "./scene/panels.js";
import { createRoomPreset } from "./scene/preset.js";
import { type FurnitureUsePlan, planFurnitureUse } from "./scene/runtime.js";
import { getSceneDiagnostics, Scene } from "./scene/scene.js";
import type * as View from "./scene/types.js";
import { createSceneAssetPort } from "./scene-asset-port.js";
import {
  applySceneMap,
  DEFAULT_SCENE_SETTINGS,
  gridToPoint,
  pointToGrid,
  poseForAction,
  SCENE_STYLE_ID,
  scenePresetWorld,
  withMapTileImage,
  withSceneTiles,
  worldAvatar,
  worldCharacter,
  worldDefinition,
  worldToScene,
} from "./scene-world.js";
import {
  connectSpacePortal,
  personalSpace,
  unlinkRemovedPortals,
} from "./space-links.js";
import { roomError, useRoomSessionCore, type RoomSessionComposition } from "./use-room-session-core.js";
import { WorldEditHistory } from "./world-edit-history.js";
import { WorldSprite } from "./world-image.js";
import type { ContentEntry } from "./world-model.js";
import {
  addContentEntry,
  canEditMap,
  findPath,
  nearestSafePoint,
  removeContentEntry,
  switchCurrentContent,
  type World,
} from "./world-model.js";
import type { WorldRoomPresenceUpdate } from "./world-ports.js";
import type { WorldRoomCoreProps } from "./world-room-core.js";
import { RoomLiveSpeech, type RoomSpeechContext } from "./world-speech.js";

export type WorldRoomPresentationPorts = Readonly<{
  session: RoomSessionComposition;
  subscribeLive?: typeof subscribeConversationLive;
  characterGuide?: ReactNode;
}>;

export type WorldSceneCoreProps = WorldRoomCoreProps & {
  ownerId: string;
  settings: PixelRoomSettings;
  onDisable: () => void;
  readActivity: (
    signal: AbortSignal,
  ) => Promise<PixelRoomActivityProjection | null>;
};
const directions: View.Direction[] = ["down", "left", "up", "right"];
const blankEditor: View.EditorState = {
  enabled: false,
  mode: "select",
  tile: "wood",
  definitionId: "chair",
  selectedId: null,
  direction: "down",
};
const presenceFor = (actor: View.Actor): WorldRoomPresenceUpdate => ({
  mapId: actor.mapId,
  position: pointToGrid(actor.position),
  pose: poseForAction(actor.action ?? "idle"),
  statusText: actor.status,
  direction: actor.direction,
  action: actor.action ?? "idle",
  furnitureInstanceId: actor.seatId ?? null,
  usePointId: actor.usePointId ?? null,
});

export function WorldSceneViewCore(props: WorldSceneCoreProps) {
  const { host, ownerId, userDisplayName = "我" } = props;
  const state = useRoomSessionCore(
    ownerId,
    host,
    props.assetPort,
    props.readActivity,
    props.presentationPorts.session,
  );
  const { world, runtime } = state;
  const member = host?.member ?? { memberId: ownerId, role: "owner" as const };
  const viewerId =
    host?.viewerActorId ??
    (host?.mode === "server" ? `member:${member.memberId}` : "owner");
  const [actor, setActorState] = useState<View.Actor | null>(null);
  const actorRef = useRef(actor);
  actorRef.current = actor;
  const setActor = useCallback((next: View.Actor) => {
    actorRef.current = next;
    setActorState(next);
  }, []);
  const [editor, setEditor] = useState<View.EditorState>(blankEditor);
  const [tab, setTab] = useState<"chat" | "tools">("tools");
  const [highlighted, setHighlighted] = useState<View.Point | null>(null);
  const [menu, setMenu] = useState<{ id: string; point: View.Point; cell: View.Point } | null>(
    null,
  );
  const [beichenCommandMode, setBeichenCommandMode] = useState(false);
  const [managedBeichenId, setManagedBeichenId] = useState<string | null>(null);
  const [beichenCommandBusy, setBeichenCommandBusy] = useState(false);
  const beichenCommandPending = useRef(false);
  const [contentId, setContentId] = useState<string | null>(null);
  const [pendingPortal, setPendingPortal] = useState<View.Portal | null>(null);
  const [settings, setSettings] = useState<View.SceneSettings>(() => ({
    ...DEFAULT_SCENE_SETTINGS,
    animations: props.settings.animateActors,
    weakNetwork: false,
  }));
  const [library, setLibrary] = useState<View.SceneDocument["library"]>(() => {
    try {
      return (
        JSON.parse(
          localStorage.getItem(
            `pixel-room.library:${ownerId}:${member.memberId}`,
          ) ?? "null",
        ) ?? undefined
      );
    } catch {
      return undefined;
    }
  });
  const [path, setPath] = useState<View.Point[]>([]);
  const [triggers, setTriggers] = useState<
    Record<string, Record<string, number>>
  >({});
  const [furnitureStates, setFurnitureStates] = useState<
    Record<string, Record<string, string>>
  >({});
  const history = useRef(new WorldEditHistory());
  const actionGeneration = useRef(0);
  const returnPoint = useRef<View.Point | null>(null);
  const [conversationTarget, setConversationTarget] =
    useState<ConversationProjectionTarget | null>(null);
  const [speech, setSpeech] = useState<ReadonlyMap<string, string>>(
    () => new Map(),
  );
  const liveSpeech = useMemo(() => new RoomLiveSpeech(setSpeech), []);
  const onConversation = useCallback(
    (next: ConversationProjectionTarget | null) => {
      setConversationTarget((previous) => {
        if (
          previous?.kind === next?.kind &&
          previous?.workspaceId === next?.workspaceId &&
          (previous === null ||
            next === null ||
            ((previous.kind === "personal"
              ? undefined
              : previous.conversationId) ===
              (next.kind === "personal" ? undefined : next.conversationId) &&
              (previous.kind === "native" ? undefined : previous.runtime) ===
                (next.kind === "native" ? undefined : next.runtime)))
        )
          return previous;
        return next;
      });
    },
    [],
  );
  const mapId = actor?.mapId ?? world?.maps[0]?.id ?? "";
  const worldMap = world?.maps.find((map) => map.id === mapId);
  const canEdit =
    !host?.readOnlyLayout && worldMap ? canEditMap(worldMap, member) : false;
  const document = useMemo(() => {
    if (!world) return null;
    const next = worldToScene(world, mapId, settings);
    next.library = library;
    next.maps = next.maps.map((map) => ({
      ...map,
      furniture: map.furniture.map((item) => {
        const stateActionId = furnitureStates[map.id]?.[item.id];
        return stateActionId ? { ...item, stateActionId } : item;
      }),
    }));
    const identities = [
      {
        id: viewerId,
        name: userDisplayName,
        ownerLabel: `归属：${userDisplayName}`,
      },
      ...(host?.actorPresences ?? []).map((peer) => ({
        id: peer.id,
        name: peer.displayName,
        ownerLabel: peer.ownerLabel,
      })),
      ...(host?.mode === "server"
        ? []
        : [
            {
              id: "beichen",
              name: "北辰",
              ownerLabel: `归属：${userDisplayName}`,
            },
          ]),
    ];
    for (const identity of identities) {
      const existing = next.avatars.find((avatar) => avatar.id === identity.id);
      if (existing) Object.assign(existing, identity);
      else
        next.avatars.push({
          ...identity,
          sprite: identity.id,
          accent: "#5b9690",
          characterId: identity.id.startsWith("beichen")
            ? "builtin:campus-boy-hoodie"
            : "builtin:campus-boy-shirt",
        });
    }
    next.avatars = next.avatars.map((avatar) =>
      applyPixelAiAppearance(
        avatar,
        avatar.id === "beichen" && host?.mode !== "server"
          ? host?.beichenCharacterDefinition
          : host?.actorPresences?.find((peer) => peer.id === avatar.id)
              ?.characterDefinition,
        avatar.id === "beichen" && host?.mode !== "server"
          ? host?.beichenAppearanceVersion
          : host?.actorPresences?.find((peer) => peer.id === avatar.id)
              ?.appearanceVersion,
      ),
    );
    return next;
  }, [
    world,
    mapId,
    settings,
    library,
    furnitureStates,
    viewerId,
    userDisplayName,
    host?.actorPresences,
    host?.mode,
    host?.beichenCharacterDefinition,
    host?.beichenAppearanceVersion,
  ]);
  const documentRef = useRef(document);
  documentRef.current = document;
  const map = document?.maps.find((map) => map.id === mapId) ?? null;
  const assetPort = useMemo(
    () =>
      runtime
        ? createSceneAssetPort(
            `${ownerId}:${host?.workspaceId ?? "personal"}`,
            runtime.assets,
          )
        : null,
    [ownerId, host?.workspaceId, runtime],
  );
  const notify = state.setError;
  const stop = useCallback(
    (status = "在家") => {
      actionGeneration.current += 1;
      runtime?.session.cancelTimer("walk");
      setPath([]);
      const current = actorRef.current;
      if (current)
        setActor({
          id: current.id,
          mapId: current.mapId,
          position: returnPoint.current ?? current.position,
          direction: current.direction,
          status,
          action: "idle",
          pose: "standing",
        });
      returnPoint.current = null;
    },
    [runtime, setActor],
  );
  useEffect(() => {
    if (!world) return;
    const current = actorRef.current;
    const map =
      world.maps.find((map) => map.id === current?.mapId) ?? world.maps[0];
    if (!map) return;
    if (current && map.id === current.mapId) return;
    const point = nearestSafePoint(world, map.id, map.entry, true);
    if (point)
      setActor({
        id: viewerId,
        mapId: map.id,
        position: gridToPoint(point),
        direction: "down",
        status: "在家",
        action: "idle",
      });
  }, [world, viewerId, setActor]);
  useEffect(() => {
    if (!state.visible) {
      setBeichenCommandMode(false);
      stop();
      setMenu(null);
      liveSpeech.clear();
    }
  }, [state.visible, stop, liveSpeech]);

  const peers: View.Actor[] = (host?.actorPresences ?? [])
    .filter(
      (peer) =>
        peer.id !== viewerId &&
        (host?.mode === "server" || peer.id !== "beichen") &&
        (!peer.id.startsWith("beichen") ||
          peer.characterDefinition !== undefined) &&
        (peer.expiresAtUnixMs === null || Date.now() <= peer.expiresAtUnixMs),
    )
    .map((peer) => {
      const furniture = document?.maps
        .find((map) => map.id === peer.mapId)
        ?.furniture.find((item) => item.id === peer.furnitureInstanceId);
      const definition =
        document && furniture ? definitionFor(document, furniture) : undefined;
      return {
        id: peer.id,
        mapId: peer.mapId,
        position: gridToPoint(peer.position),
        direction: peer.direction ?? furniture?.direction ?? "down",
        action:
          peer.action ??
          (peer.pose === "sitting"
            ? "sit"
            : peer.pose === "lying"
              ? "lie"
              : "idle"),
        pose: peer.pose === "walking" ? "standing" : peer.pose,
        status: peer.statusText,
        seatId: peer.furnitureInstanceId ?? undefined,
        usePointId: peer.usePointId ?? undefined,
        usingFurnitureId: peer.furnitureInstanceId ?? undefined,
        usingActionId: definition?.actions.find(
          (action) => action.characterAction === peer.action,
        )?.id,
      };
    });
  if (
    world &&
    host?.mode !== "server" &&
    host?.beichenProjectionSuppressed !== true &&
    (host === undefined || (host.beichenCharacterDefinition !== undefined && host.beichenPosition !== undefined))
  ) {
    const home = world.maps[0];
    const placement = host?.beichenPosition;
    const point = placement?.position ?? (home &&
      nearestSafePoint(
        world,
        home.id,
        { column: Math.max(0, home.entry.column - 1), row: home.entry.row },
        true,
      ));
    if (home && point) {
      const furniture = document?.maps.find((item) => item.id === placement?.mapId)?.furniture
        .find((item) => item.id === placement?.furnitureInstanceId);
      const definition = document && furniture ? definitionFor(document, furniture) : undefined;
      const phase = state.activity?.beichen?.state ?? "idle";
      const working = [
        "active",
        "focusing",
        "thinking",
        "working",
        "speaking",
      ].includes(phase);
      peers.push({
        id: "beichen",
        mapId: placement?.mapId ?? home.id,
        position: gridToPoint(point),
        direction: placement?.direction ?? "down",
        pose: placement?.pose === "sitting" ? "sitting" : "standing",
        seatId: placement?.furnitureInstanceId ?? undefined,
        usePointId: placement?.usePointId ?? undefined,
        usingFurnitureId: placement?.furnitureInstanceId ?? undefined,
        usingActionId: definition?.actions.find((action) => action.characterAction === "sit")?.id,
        action: working ? placement?.pose === "sitting" ? "work-seated" : "work"
          : placement?.pose === "sitting" ? "sit" : "idle",
        status:
          state.activity?.beichen?.statusText ??
          (phase === "thinking"
            ? "思考中"
            : phase === "working"
              ? "使用工具中"
              : working
                ? "工作中"
                : ""),
      });
    }
  }
  const occupancyActors = actor ? [actor, ...peers] : peers;
  const actors =
    props.settings.showRemoteMembers || host?.mode !== "server"
      ? occupancyActors
      : actor
        ? [actor]
        : [];
  const actorsRef = useRef(occupancyActors);
  actorsRef.current = occupancyActors;
  const speechContext = useRef<RoomSpeechContext | null>(null);
  const sharedConversation =
    conversationTarget?.kind === "server" &&
    (host?.mode === "server" ||
      conversationTarget.workspaceId === host?.conversationWorkspaceId);
  const bubbleWorkspace = conversationTarget?.workspaceId ?? host?.workspaceId ?? "";
  const bubbleAuthors = host?.publicAuthorsByWorkspace?.[bubbleWorkspace] ?? (sharedConversation ? host?.publicAuthors : undefined);
  speechContext.current = {
    ownerId,
    workspaceId: conversationTarget?.workspaceId ?? host?.workspaceId ?? "",
    mode: sharedConversation ? "server" : (host?.mode ?? "personal"),
    selfActorId: viewerId,
    assistantActorId: "beichen",
    publicConversationIds: host?.publicConversationIds?.[conversationTarget?.workspaceId ?? host?.workspaceId ?? ""] ?? [],
    actors: [...new Set([viewerId, "beichen", ...(host?.actorPresences ?? []).map((peer) => peer.id)])]
      .flatMap((actorId) => {
        const authorId = bubbleAuthors?.[actorId];
        return authorId === undefined ? [] : [{ actorId, authorId }];
      }),
  };
  useEffect(() => {
    liveSpeech.clear();
    if (
      !state.visible ||
      !props.settings.showStatusBubbles ||
      props.presentationPorts.subscribeLive === undefined ||
      conversationTarget === null ||
      (conversationTarget.kind !== "server" && conversationTarget.kind !== "personal-thread") ||
      !host?.publicConversationIds?.[conversationTarget.workspaceId]?.includes(conversationTarget.conversationId) ||
      (host?.workspaceId !== conversationTarget.workspaceId &&
        host?.conversationWorkspaceId !== conversationTarget.workspaceId)
    )
      return;
    return props.presentationPorts.subscribeLive(
      conversationTarget,
      ownerId,
      (delivery) => {
        if (props.settings.showStatusBubbles && speechContext.current !== null)
          liveSpeech.receive(delivery, speechContext.current);
      },
      () => liveSpeech.clear(),
      undefined,
      host?.onLiveActivity,
    );
  }, [
    conversationTarget,
    host?.workspaceId,
    host?.conversationWorkspaceId,
    host?.onLiveActivity,
    JSON.stringify(host?.publicConversationIds ?? {}),
    ownerId,
    state.visible,
    props.settings.showStatusBubbles,
    liveSpeech,
    props.presentationPorts.subscribeLive,
  ]);
  const pendingPresence = useRef<WorldRoomPresenceUpdate | null>(null);
  const sending = useRef(false);
  useEffect(() => {
    if (
      !runtime ||
      !actor ||
      actor.moving ||
      state.editing ||
      !state.visible ||
      !host?.updatePresence
    )
      return;
    return runtime.session.schedule("presence-change", 400, () => {
      pendingPresence.current = presenceFor(actor);
      if (sending.current) return;
      sending.current = true;
      void (async () => {
        try {
          while (pendingPresence.current && runtime.session.visible) {
            const latest = pendingPresence.current;
            pendingPresence.current = null;
            await runtime.session.request("presence", (signal) =>
              host.updatePresence!(latest, signal),
            );
          }
        } catch (cause) {
          if (!runtime.session.disposed) {
            notify(roomError(cause));
            stop();
          }
        } finally {
          sending.current = false;
        }
      })();
    });
  }, [
    actor,
    runtime,
    state.editing,
    state.visible,
    host?.updatePresence,
    notify,
    stop,
  ]);

  const pathfinder = (
    _document: View.SceneDocument,
    sceneMap: View.RoomMap,
    start: View.Point,
    end: View.Point,
  ) => {
    const current = state.current.current;
    if (!current) return null;
    return (
      findPath(current, sceneMap.id, pointToGrid(start), pointToGrid(end))
        ?.slice(1)
        .map(gridToPoint) ?? null
    );
  };
  const move = (route: View.Point[], arrive?: () => void) => {
    if (!runtime || !actorRef.current) return;
    stop();
    const generation = actionGeneration.current;
    setPath(route);
    let index = 0;
    const step = () => {
      if (
        !runtime.session.visible ||
        generation !== actionGeneration.current ||
        !actorRef.current
      )
        return;
      const next = route[index++];
      const current = actorRef.current;
      if (!next) {
        setActor({
          ...current,
          moving: false,
          walkStep: undefined,
          action: "idle",
          status: "在家",
        });
        setPath([]);
        arrive?.();
        return;
      }
      const direction =
        next.x > current.position.x
          ? "right"
          : next.x < current.position.x
            ? "left"
            : next.y < current.position.y
              ? "up"
              : "down";
      setActor({
        ...current,
        position: next,
        moving: true,
        action: "walk",
        direction,
        status: "走动中",
        walkStep: { startedAt: performance.now(), durationMs: WALK_STEP_MS },
      });
      const doc = documentRef.current,
        currentMap = doc?.maps.find((map) => map.id === current.mapId);
      const portal =
        doc && currentMap ? safePortal(doc, currentMap, next) : null;
      if (portal) {
        setActor({
          id: current.id,
          mapId: portal.map.id,
          position: portal.position,
          direction,
          status: "在家",
          action: "idle",
        });
        setPath([]);
        setMenu(null);
        return;
      }
      runtime.session.schedule("walk", WALK_STEP_MS, step);
    };
    step();
  };
  const standing = (): View.Actor | null => {
    const current = actorRef.current;
    return current
      ? {
          ...current,
          position: returnPoint.current ?? current.position,
          seatId: undefined,
          usePointId: undefined,
          usingFurnitureId: undefined,
          usingActionId: undefined,
          moving: false,
        }
      : null;
  };
  const activateFurniture = (
    furniture: View.Furniture,
    action: View.FurnitureAction,
    clicked: View.Point,
  ) => {
    if (!document || !map || !runtime) return;
    try {
      const user = standing();
      if (!user) return;
      const plan = planFurnitureUse(
        document,
        map,
        [user, ...peers],
        viewerId,
        furniture,
        action,
        clicked,
        Math.random,
        undefined,
        pathfinder,
      );
      setMenu(null);
      move(plan.route, () => void finishUse(furniture, action, plan));
    } catch (cause) {
      notify(roomError(cause));
    }
  };
  const finishUse = async (
    furniture: View.Furniture,
    action: View.FurnitureAction,
    plan: FurnitureUsePlan,
  ) => {
    const doc = documentRef.current,
      user = actorRef.current;
    const currentMap = doc?.maps.find((map) => map.id === user?.mapId);
    const sourceWorld = state.current.current;
    if (!doc || !currentMap || !user || !runtime || !sourceWorld) return;
    const generation = actionGeneration.current;
    try {
      const checked = planFurnitureUse(
        doc,
        currentMap,
        actorsRef.current,
        viewerId,
        furniture,
        action,
        undefined,
        Math.random,
        plan,
        pathfinder,
      );
      const next: View.Actor = {
        ...user,
        ...checked,
        direction: checked.direction ?? user.direction,
        action: checked.characterAction ?? "idle",
        status: action.status ?? action.label,
        moving: false,
        walkStep: undefined,
      };
      if (host?.updatePresence && checked.usePointId) {
        await runtime.session.request("claim-use-point", (signal) =>
          host.updatePresence!(presenceFor(next), signal),
        );
        if (
          generation !== actionGeneration.current ||
          !runtime.session.visible
        ) {
          const current = actorRef.current;
          if (!runtime.session.disposed && current) {
            await runtime.session.request(
              "release-cancelled-use-point",
              (signal) => host.updatePresence!(presenceFor(current), signal),
            );
          }
          return;
        }
      }
      returnPoint.current = user.position;
      setActor(next);
      setFurnitureStates((states) => ({
        ...states,
        [currentMap.id]: {
          ...states[currentMap.id],
          [furniture.id]: action.id,
        },
      }));
      if (action.animation) {
        setTriggers((values) => ({
          ...values,
          [currentMap.id]: {
            ...values[currentMap.id],
            [furniture.id]: performance.now(),
          },
        }));
      }
      const commands = furnitureActionCommands(
        state.current.current ?? sourceWorld,
        currentMap.id,
        furniture.id,
        action.id,
      );
      if (commands.content) setContentId(furniture.id);
      for (const binding of commands.shortcuts) {
        const separator = binding.indexOf(":");
        const kind = separator < 0 ? "module" : binding.slice(0, separator);
        const id = binding.slice(separator + 1);
        const shortcut = host?.availableShortcuts?.find(
          (item) => item.id === id && item.kind === kind,
        );
        if (!shortcut || !host?.openShortcut)
          throw new Error("这个快捷入口在当前工作区不可用");
        await runtime.session.request(`shortcut:${shortcut.id}`, (signal) =>
          host.openShortcut!(shortcut, signal),
        );
      }
    } catch (cause) {
      if (!runtime.session.disposed) {
        notify(roomError(cause));
        stop();
      }
    }
  };

  const update = (next: World, persist = false) => {
    if (!world || state.busy) return;
    if (state.editing) history.current.push(world);
    state.edit(next, persist);
  };
  const editMap = (next: View.RoomMap) => {
    if (!world || !canEdit || !state.editing) return;
    update(
      unlinkRemovedPortals(
        world,
        applySceneMap(withSceneTiles(world), next),
        next.id,
        member,
      ),
    );
  };
  const connectPortal = (portal: View.Portal, targetPortalId?: string) => {
    if (!world || !state.editing || !canEdit || state.busy) return;
    try {
      update(
        connectSpacePortal(
          world,
          mapId,
          {
            id: portal.id,
            position: { column: portal.x, row: portal.y },
            targetMapId: portal.targetMapId,
            targetPosition: pointToGrid(portal.arrival),
            label: portal.name,
          },
          member,
          targetPortalId,
        ),
      );
      setPendingPortal(null);
    } catch (cause) {
      notify(roomError(cause));
    }
  };
  const changeEditor = async (patch: Partial<View.EditorState>) => {
    if (patch.enabled !== undefined && patch.enabled !== state.editing) {
      if (patch.enabled && !canEdit) {
        notify("只有此区域的房主或公共区域管理员可以装修");
        return;
      }
      stop();
      setMenu(null);
      setContentId(null);
      setPendingPortal(null);
      history.current.clear();
      if (!(await state.toggleEditing(patch.enabled))) return;
    }
    setEditor((current) => ({ ...current, ...patch }));
  };
  const commandOwnBeichen = async (target: View.Point, visualPoint?: View.Point) => {
    const selected = managedBeichenId !== null && host?.managedBeichenActors?.some((actor) => actor.id === managedBeichenId)
      ? managedBeichenId : host?.ownBeichenActorId;
    const command = selected === host?.ownBeichenActorId ? host?.commandBeichen
      : host?.commandManagedBeichen === undefined || selected === undefined ? undefined
        : (input: WorldRoomPresenceUpdate, signal: AbortSignal) => host.commandManagedBeichen!(selected, input, signal);
    if (!document || !map || !worldMap || !world || !runtime || state.editing
      || selected === undefined || command === undefined || beichenCommandPending.current) return;
    beichenCommandPending.current = true;
    setBeichenCommandBusy(true);
    setBeichenCommandMode(false);
    setMenu(null);
    try {
      const entry = nearestSafePoint(world, map.id, worldMap.entry, true);
      if (entry === null) throw new Error("这个空间暂时没有可以站立的位置");
      const input = planOwnBeichenPosition(document, map, actorsRef.current, selected,
        target, gridToPoint(entry), visualPoint, pathfinder);
      await runtime.session.request("beichen-position-command", (signal) => command(input, signal));
    } catch (cause) {
      if (!runtime.session.disposed) notify(roomError(cause));
    } finally {
      beichenCommandPending.current = false;
      setBeichenCommandBusy(false);
    }
  };
  const onCell = (
    point: View.Point,
    right?: boolean,
    visualPoint?: View.Point,
  ) => {
    if (!document || !map || !world || !actor) return;
    try {
      if (!state.editing && beichenCommandMode) {
        void commandOwnBeichen(point, visualPoint);
        return;
      }
      if (state.editing && canEdit) {
        if (state.busy) return;
        if (right) {
          const selected = map.furniture.find(
            (item) => item.id === editor.selectedId,
          );
          const direction =
            directions[
              (directions.indexOf(
                selected?.direction ?? editor.direction ?? "down",
              ) +
                1) %
                4
            ]!;
          if (selected)
            editMap({
              ...map,
              furniture: map.furniture.map((item) =>
                item.id === selected.id ? { ...item, direction } : item,
              ),
            });
          setEditor((value) => ({ ...value, direction }));
          return;
        }
        if (editor.mode === "select") {
          setEditor((value) => ({
            ...value,
            selectedId:
              furnitureAt(
                document,
                map,
                point,
                "footprint",
                editor.pickLayer === "all" ? undefined : editor.pickLayer,
              )?.id ?? null,
          }));
          return;
        }
        if (editor.mode === "paint" || editor.mode === "erase") {
          const next = paintTile(
            document,
            map.id,
            point,
            editor.mode === "erase"
              ? map.outdoor
                ? "grass"
                : "wood"
              : editor.tile,
          );
          editMap(next.maps.find((item) => item.id === map.id)!);
          return;
        }
        if (editor.mode === "place") {
          editMap(
            placeFurniture(
              document,
              map.id,
              editor.definitionId,
              point,
              editor.direction,
            ).maps.find((item) => item.id === map.id)!,
          );
          return;
        }
        if (editor.mode === "door") {
          const target =
            world.maps.find((item) => item.id !== map.id) ?? world.maps[0];
          if (!target) return;
          setPendingPortal(
            map.portals.find(
              (item) => item.x === point.x && item.y === point.y,
            ) ?? {
              id: `portal:${crypto.randomUUID()}`,
              ...point,
              targetMapId: target.id,
              arrival: gridToPoint(target.entry),
              name: target.name,
            },
          );
          return;
        }
      }
      if (!right) return;
      const furniture = furnitureAt(document, map, point);
      if (furniture) {
        setMenu({
          id: furniture.id,
          point: visualPoint ?? { x: point.x + 0.5, y: point.y + 0.5 },
          cell: point,
        });
        return;
      }
      setMenu(null);
      const user = standing();
      if (!user) return;
      const route = pathfinder(document, map, user.position, point);
      if (route) move(route);
      else notify("这里暂时无法到达");
    } catch (cause) {
      notify(roomError(cause));
    }
  };
  const setTabMode = (next: "chat" | "tools") => setTab(next);
  const saveAvatar = (avatar: View.Avatar) => {
    if (!world || !document || avatar.id !== viewerId) return;
    const next = worldAvatar(
      avatar,
      member.memberId,
      getCharacterLibrary(document),
      state.images,
      world.avatars.find((item) => item.id === viewerId),
    );
    update(
      {
        ...world,
        avatars: [
          ...world.avatars.filter((item) => item.id !== viewerId),
          next,
        ],
      },
      true,
    );
  };
  const closeConfirmation = state.closeConfirmation ? (
    <LocalConfirmationLayer
      model={{
        risk: "destructive",
        title: "关闭像素房间",
        summary:
          props.presentationPorts.session.viewState
            ? "关闭后保留此会话中的草稿及待确认结果；已保存的内容不会撤销。"
            : "放弃未保存的修改并关闭？已保存的内容会保留，正在保存的操作将取消。",
        details: [],
        confirmLabel: props.presentationPorts.session.viewState ? "保留草稿并关闭" : "放弃修改并关闭",
        cancelLabel: "取消",
      }}
      busy={false}
      error={null}
      onCancel={() => state.resolveCloseConfirmation(false)}
      onConfirm={() => state.resolveCloseConfirmation(true)}
    />
  ) : null;
  if (!world || !document || !map || !actor || !runtime || !assetPort)
    return (
      <>
        {closeConfirmation}
        <div className="world-empty">{state.error ?? "正在读取房间…"}</div>
      </>
    );
  const menuFurniture = map.furniture.find((item) => item.id === menu?.id);
  const menuDefinition = menuFurniture
    ? definitionFor(document, menuFurniture)
    : undefined;
  const selected =
    map.furniture.find((item) => item.id === editor.selectedId) ?? null;
  const contentFurniture = worldMap?.furniture.find(
    (item) => item.id === contentId,
  );
  const currentContent = contentFurniture?.content.find(
    (item) => item.id === contentFurniture.currentContentId,
  );
  const changeContent = (next: World) => update(next, true);
  const ownRoom = personalSpace(world, member.memberId, member.roomScope);
  const editableMapIds = world.maps
    .filter((item) => !host?.readOnlyLayout && canEditMap(item, member))
    .map((item) => item.id);
  const enterSpace = (targetId: string) => {
    const target = world.maps.find((item) => item.id === targetId);
    if (!target) return;
    const point = nearestSafePoint(world, target.id, target.entry, true);
    if (!point) {
      notify("这个空间暂时没有可以站立的位置");
      return;
    }
    stop();
    setActor({
      id: viewerId,
      mapId: target.id,
      position: gridToPoint(point),
      direction: "down",
      status: "在家",
      action: "idle",
    });
    setMenu(null);
    setContentId(null);
    setPendingPortal(null);
    setEditor((value) => ({ ...value, selectedId: null }));
  };
  return (
    <SceneAssetProvider port={assetPort}>
      {closeConfirmation}
      <header className="world-toolbar">
        <button
          type="button"
          title="回自己的房间"
          disabled={!ownRoom}
          onClick={() => ownRoom && enterSpace(ownRoom.id)}
        >
          <Home size={18} />
        </button>
        <select
          aria-label="进入空间"
          value={map.id}
          onChange={(event) => enterSpace(event.target.value)}
        >
          {world.maps.map((item) => (
            <option key={item.id} value={item.id}>
              {item.name}
            </option>
          ))}
        </select>
        <span className="room-mode">
          {host?.mode === "server"
            ? "服务器"
            : host?.mode === "trusted_device"
              ? "本人工作区"
              : "个人小屋"}
        </span>
        <span className="room-spacer" />
        {state.dirty && (
          <button
            title="保存变更"
            type="button"
            disabled={state.busy}
            onClick={() => void state.save(world)}
          >
            <Save size={16} />
          </button>
        )}
        <button title="停止当前动作" type="button" onClick={() => stop()}>
          <Check size={16} />
        </button>
        {host?.commandBeichen && host.ownBeichenActorId && (
          <>
          {host.mode === "personal" && host.commandManagedBeichen && (host.managedBeichenActors?.length ?? 0) > 0 && (
            <select aria-label="选择北辰中枢（AI）" title="选择北辰中枢（AI）" value={host.managedBeichenActors?.some((actor) => actor.id === managedBeichenId) ? managedBeichenId! : host.ownBeichenActorId}
              disabled={state.editing || beichenCommandBusy} style={{ maxWidth: 220, minWidth: 0 }}
              onChange={(event) => { setManagedBeichenId(event.currentTarget.value === host.ownBeichenActorId ? null : event.currentTarget.value); setBeichenCommandMode(false); }}>
              <option value={host.ownBeichenActorId}>本机的北辰中枢（AI）</option>
              {host.managedBeichenActors?.map((actor) => <option key={actor.id} value={actor.id}>{actor.label}</option>)}
            </select>
          )}
          <button type="button" title="让北辰中枢（AI）去这里" aria-label="让北辰中枢（AI）去这里"
            aria-pressed={beichenCommandMode}
            disabled={state.editing || beichenCommandBusy}
            onClick={() => { setMenu(null); setBeichenCommandMode((current) => !current); }}>
            <MapPin size={16} />
          </button>
          </>
        )}
        <button
          title="性能状态"
          type="button"
          onClick={() => {
            const snapshot = runtime.session.snapshot();
            const scene = getSceneDiagnostics();
            notify(
              `本窗请求 ${snapshot.activeRequests} · 本窗定时器 ${snapshot.activeTimers} · 场景动画定时器合计 ${scene.animationTimers} · 光场重绘合计 ${scene.lightingDraws} · 模型调用 ${snapshot.modelRequests}`,
            );
          }}
        >
          <RefreshCw size={16} />
        </button>
        <button
          title="关闭本机像素房间"
          type="button"
          onClick={async () => {
            if (await state.requestClose()) props.onDisable();
          }}
        >
          <Power size={16} />
        </button>
      </header>
      {state.error && (
        <div className="room-notice" role="status">
          {state.error}
          <button
            type="button"
            title="关闭提示"
            onClick={() => state.setError(null)}
          >
            <X size={14} />
          </button>
        </div>
      )}
      <div className="room-layout">
        <main className="room-scene-host">
          <Scene
            key={map.id}
            document={document}
            map={map}
            actors={actors.map((item) =>
              props.settings.showStatusBubbles ? item : { ...item, status: "" },
            )}
            viewerId={viewerId}
            speech={
              props.settings.showStatusBubbles
                ? [...speech].map(([actorId, text]) => ({ actorId, text }))
                : []
            }
            editor={{ ...editor, enabled: state.editing }}
            path={path}
            highlighted={highlighted}
            paused={!state.visible}
            activeFurnitureId={menu?.id ?? null}
            animationTriggers={triggers[map.id]}
            onCell={onCell}
            onActor={(id) => {
              if (!state.editing && !beichenCommandBusy && host && ((id === host.ownBeichenActorId && host.commandBeichen)
                || (host.mode === "personal" && host.commandManagedBeichen && host.managedBeichenActors?.some((actor) => actor.id === id)))) {
                setMenu(null);
                setManagedBeichenId(id === host.ownBeichenActorId ? null : id);
                setBeichenCommandMode((current) => !current);
              }
            }}
            onHover={setHighlighted}
            {...(host?.roomClock ? { clock: host.roomClock } : {})}
            onZoom={(zoom) => setSettings((value) => ({ ...value, zoom }))}
          />
          {menuFurniture && menuDefinition && (
            <div
              className="room-action-menu"
              role="dialog"
              aria-label={menuDefinition.name}
            >
              <header>
                <strong>{menuDefinition.name}</strong>
                <button
                  type="button"
                  title="关闭菜单"
                  onClick={() => setMenu(null)}
                >
                  <X size={15} />
                </button>
              </header>
              {menuDefinition.actions.map((action) => (
                <button
                  type="button"
                  key={action.id}
                  onClick={() =>
                    activateFurniture(menuFurniture, action, menu!.point)
                  }
                >
                  <Play size={14} />
                  {action.label}
                </button>
              ))}
              {!menuDefinition.actions.length && <span>暂无互动选项</span>}
              {host?.commandBeichen && host.ownBeichenActorId && (
                <button type="button" disabled={beichenCommandBusy}
                  onClick={() => void commandOwnBeichen(menu!.cell, menu!.point)}>
                  <MapPin size={14} />让北辰中枢（AI）去这里
                </button>
              )}
            </div>
          )}
        </main>
        <aside className="room-sidebar">
          <nav>
            <button
              type="button"
              aria-pressed={tab === "chat"}
              onClick={() => void setTabMode("chat")}
            >
              <MessageCircle size={16} />
              聊天
            </button>
            <button
              type="button"
              aria-pressed={tab === "tools"}
              onClick={() => void setTabMode("tools")}
            >
              <Wrench size={16} />
              工具
            </button>
          </nav>
          <div
            className="room-conversation"
            style={{ display: tab === "chat" ? undefined : "none" }}
          >
            {host?.renderConversation ? (
              host.renderConversation(
                onConversation,
                {
                  viewerOwnerId: host.viewerOwnerId ?? ownerId,
                  selfAuthorId:
                    host.publicAuthors?.[viewerId] ??
                    (host.mode === "server" ? member.memberId : "owner"),
                  assistantAuthorId: host.publicAuthors?.beichen ?? "beichen",
                },
                tab === "chat",
              )
            ) : (
              <div className="world-empty">当前工作区的对话窗口未连接</div>
            )}
          </div>
          {tab === "tools" && (
            <RoomTools
              paused={!state.visible}
              characterGuide={props.presentationPorts.characterGuide}
              document={document}
              map={map}
              actors={actors}
              viewerId={viewerId}
              admin={
                !host?.readOnlyLayout && host?.mode !== "server" &&
                (member.role === "admin" || member.role === "owner")
              }
              canEdit={canEdit}
              canCreateMap={
                !host?.readOnlyLayout && host?.mode !== "server"
              }
              editableMapIds={editableMapIds}
              onConnectPortal={connectPortal}
              availableShortcuts={host?.availableShortcuts}
              editor={{ ...editor, enabled: state.editing }}
              selected={selected}
              canUndo={history.current.canUndo}
              canRedo={history.current.canRedo}
              onMap={editMap}
              onEditor={(patch) => void changeEditor(patch)}
              onNotice={notify}
              importImage={state.importImage}
              adoptImage={state.adoptImage}
              onDefinition={(definition) => {
                if (!state.editing || !canEdit) return;
                try {
                  let value = worldDefinition(
                    definition,
                    world.furnitureDefinitions.find(
                      (item) => item.id === definition.id,
                    ),
                    state.images,
                  );
                  const sharedOutside = world.maps.some(
                    (item) =>
                      item.id !== map.id &&
                      item.furniture.some(
                        (item) => item.definitionId === definition.id,
                      ),
                  );
                  if (sharedOutside || host?.mode === "server") {
                    value = { ...value, id: `custom:${crypto.randomUUID()}` };
                    update({
                      ...world,
                      furnitureDefinitions: [
                        ...world.furnitureDefinitions,
                        value,
                      ],
                      maps: world.maps.map((item) =>
                        item.id === map.id
                          ? {
                              ...item,
                              furniture: item.furniture.map((item) =>
                                item.definitionId === definition.id
                                  ? {
                                      ...item,
                                      definitionId: value.id,
                                      definitionVersion: value.version,
                                    }
                                  : item,
                              ),
                            }
                          : item,
                      ),
                    });
                    setEditor((current) => ({
                      ...current,
                      definitionId: value.id,
                    }));
                  } else
                    update({
                      ...world,
                      furnitureDefinitions: [
                        ...world.furnitureDefinitions.filter(
                          (item) => item.id !== value.id,
                        ),
                        value,
                      ],
                    });
                } catch (cause) {
                  notify(roomError(cause));
                }
              }}
              onTileImage={(kind, source) => {
                if (!state.editing || !canEdit) return;
                try {
                  update(
                    withMapTileImage(world, map.id, kind, source, state.images, host?.mode === "server"),
                  );
                } catch (cause) {
                  notify(roomError(cause));
                }
              }}
              onWallHeight={(height) => editMap({ ...map, wallHeight: height })}
              onDirection={(direction) => {
                if (!state.editing || !canEdit) return;
                if (selected)
                  editMap({
                    ...map,
                    furniture: map.furniture.map((item) =>
                      item.id === selected.id ? { ...item, direction } : item,
                    ),
                  });
                setEditor((value) => ({ ...value, direction }));
              }}
              onActorAction={(action) => {
                stop();
                setActor({
                  ...actorRef.current!,
                  action,
                  pose:
                    poseForAction(action) === "walking"
                      ? "standing"
                      : (poseForAction(action) as View.Actor["pose"]),
                });
              }}
              onAvatar={saveAvatar}
              onCharacters={async (characters, selectedId) => {
                try {
                  const own = characters.filter(
                    (character) =>
                      !world.characterDefinitions?.some(
                        (item) =>
                          item.id === character.id &&
                          item.ownerId !== member.memberId,
                      ),
                  );
                  let next: World = {
                    ...world,
                    characterDefinitions: [
                      ...(world.characterDefinitions ?? []).filter(
                        (item) => item.ownerId !== member.memberId,
                      ),
                      ...own.map((character) =>
                        worldCharacter(
                          character,
                          member.memberId,
                          state.images,
                          world.characterDefinitions?.find(
                            (item) => item.id === character.id,
                          ),
                        ),
                      ),
                    ],
                  };
                  if (selectedId) {
                    const avatar = document.avatars.find(
                      (item) => item.id === viewerId,
                    )!;
                    next = {
                      ...next,
                      avatars: [
                        ...next.avatars.filter((item) => item.id !== viewerId),
                        worldAvatar(
                          { ...avatar, characterId: selectedId },
                          member.memberId,
                          getCharacterLibrary({ characters }),
                          state.images,
                          world.avatars.find((item) => item.id === viewerId),
                        ),
                      ],
                    };
                  }
                  return await state.save(next);
                } catch (cause) {
                  notify(roomError(cause));
                  return false;
                }
              }}
              onLibrary={(value) => {
                setLibrary(value);
                try {
                  localStorage.setItem(
                    `pixel-room.library:${ownerId}:${member.memberId}`,
                    JSON.stringify(value),
                  );
                } catch {
                  notify("收藏夹未能保存到本机");
                }
              }}
              onSettings={(value) => {
                setSettings(value);
                if (state.editing && canEdit && value.lighting)
                  update({
                    ...world,
                    maps: world.maps.map((item) =>
                      item.id === map.id
                        ? {
                            ...item,
                            lighting: {
                              ...value.lighting!,
                              weather: value.lighting!.weather ?? "sunny",
                              weatherEffects:
                                value.lighting!.weatherEffects ?? true,
                            },
                          }
                        : item,
                    ),
                  });
              }}
              onStatus={(status) => setActor({ ...actor, status })}
              onUndo={() => {
                const next = history.current.undo(world);
                if (next) state.edit(next);
              }}
              onRedo={() => {
                const next = history.current.redo(world);
                if (next) state.edit(next);
              }}
              onPublish={() =>
                void (async () => {
                  if (
                    (await state.save(world, true)) &&
                    (await state.toggleEditing(false))
                  )
                    setEditor((value) => ({
                      ...value,
                      enabled: false,
                      selectedId: null,
                    }));
                })()
              }
              onDelete={() => {
                if (selected)
                  editMap(
                    removeFurniture(document, map.id, selected.id).maps.find(
                      (item) => item.id === map.id,
                    )!,
                  );
              }}
              onAddMap={(name, outdoor) => {
                if (
                  !state.editing ||
                  host?.mode === "server"
                )
                  return;
                if (!state.editing || !canEdit) return;
                const id = `room:${crypto.randomUUID()}`;
                const next: View.RoomMap = {
                  id,
                  name,
                  width: 18,
                  height: 16,
                  ownerId: member.memberId,
                  outdoor,
                  wallHeight: 3,
                  tiles: Array.from({ length: 288 }, (_, index) =>
                    !outdoor &&
                    (index % 18 === 0 ||
                      index % 18 === 17 ||
                      index < 18 ||
                      index >= 270)
                      ? "wall"
                      : outdoor
                        ? "grass"
                        : "wood",
                  ),
                  furniture: [],
                  portals: [],
                };
                update(applySceneMap(withSceneTiles(world), next));
              }}
            />
          )}
          {tab === "tools" &&
            !host?.readOnlyLayout &&
            host?.mode !== "server" &&
            (member.role === "owner" || member.role === "admin") && (
              <button
                className="room-preset-button"
                type="button"
                disabled={state.busy}
                onClick={async () => {
                  if (
                    !window.confirm(
                      "使用新版整屋预设替换当前房间布局？已保存的房间不会自动替换，请先保留需要的自定义内容。",
                    )
                  )
                    return;
                  if (!state.editing && !(await state.toggleEditing(true)))
                    return;
                  const next = scenePresetWorld(
                    createRoomPreset(),
                    ownerId,
                    host?.mode === "server",
                    state.current.current ?? world,
                  );
                  update({
                    ...next,
                    revision: state.current.current?.revision ?? world.revision,
                  });
                  setEditor((value) => ({ ...value, enabled: true }));
                }}
              >
                <Home size={16} />
                使用新版整屋预设
                {world.stylePackId === SCENE_STYLE_ID ? "" : "（保留前请确认）"}
              </button>
            )}
        </aside>
      </div>
      {pendingPortal && (
        <div className="room-dialog-shade">
          <section
            className="room-content-dialog"
            role="dialog"
            aria-modal="true"
            aria-label="入口连接"
          >
            <header>
              <strong>入口连接</strong>
              <button
                type="button"
                title="取消入口设置"
                onClick={() => setPendingPortal(null)}
              >
                <X size={18} />
              </button>
            </header>
            <PortalEditor
              portal={pendingPortal}
              sourceMapId={map.id}
              document={document}
              disabled={state.busy}
              editableMapIds={editableMapIds}
              onChange={setPendingPortal}
              onNotice={notify}
              onConnect={(value, targetPortalId) => {
                const { pairedPortalId: _old, ...single } = value;
                setPendingPortal({
                  ...single,
                  ...(targetPortalId ? { pairedPortalId: targetPortalId } : {}),
                });
              }}
            />
            <button
              className="room-preset-button"
              type="button"
              disabled={state.busy}
              onClick={() =>
                connectPortal(pendingPortal, pendingPortal.pairedPortalId)
              }
            >
              <Check size={16} />
              保存入口
            </button>
          </section>
        </div>
      )}
      {contentFurniture && (
        <div className="room-dialog-shade">
          <section
            className="room-content-dialog"
            role="dialog"
            aria-modal="true"
            aria-label="共享内容"
          >
            <header>
              <strong>共享内容</strong>
              <button
                type="button"
                title="关闭"
                onClick={() => setContentId(null)}
              >
                <X size={18} />
              </button>
            </header>
            {currentContent && (
              <div className="room-content-current">
                <SharedContent entry={currentContent} runtime={runtime} />
                <small>
                  由{" "}
                  {contentFurniture.switchedBy?.displayName ??
                    currentContent.authorName}{" "}
                  切换
                </small>
              </div>
            )}
            <div className="room-content-list">
              {contentFurniture.content.map((entry) => (
                <div key={entry.id}>
                  <button
                    type="button"
                    disabled={host?.readOnlyLayout}
                    onClick={() =>
                      changeContent(
                        switchCurrentContent(
                          world,
                          map.id,
                          contentFurniture.id,
                          entry.id,
                          { ...member, displayName: userDisplayName },
                        ),
                      )
                    }
                  >
                    {entry.content.kind === "text"
                      ? entry.content.text.slice(0, 50)
                      : entry.content.kind === "web"
                        ? entry.content.title || entry.content.url
                        : entry.content.displayName}
                  </button>
                  <small>{entry.authorName}</small>
                  {!host?.readOnlyLayout &&
                    (entry.authorId === member.memberId ||
                      (host?.mode !== "server" && member.role !== "member")) && (
                      <button
                        type="button"
                        title="删除分享"
                        onClick={() =>
                          changeContent(
                            removeContentEntry(
                              world,
                              map.id,
                              contentFurniture.id,
                              entry.id,
                              member,
                            ),
                          )
                        }
                      >
                        <Trash2 size={14} />
                      </button>
                    )}
                </div>
              ))}
            </div>
            <ContentComposer
              disabled={state.busy || host?.readOnlyLayout === true}
              onAdd={async (kind, value) => {
                try {
                  const content =
                    kind === "image" && value instanceof File
                      ? {
                          kind: "image" as const,
                          assetRef: (await state.importImage(value)).slice(6),
                          mimeType: value.type,
                          displayName: value.name,
                        }
                      : kind === "web"
                        ? {
                            kind: "web" as const,
                            url: String(value),
                            title: String(value),
                          }
                        : { kind: "text" as const, text: String(value) };
                  const entry: ContentEntry = {
                    id: crypto.randomUUID(),
                    authorId: member.memberId,
                    authorName: userDisplayName,
                    createdAt: new Date().toISOString(),
                    content,
                  };
                  const next = addContentEntry(
                    world,
                    map.id,
                    contentFurniture.id,
                    entry,
                    member,
                  );
                  changeContent(
                    switchCurrentContent(
                      next,
                      map.id,
                      contentFurniture.id,
                      entry.id,
                      { ...member, displayName: userDisplayName },
                    ),
                  );
                } catch (cause) {
                  notify(roomError(cause));
                }
              }}
            />
          </section>
        </div>
      )}
    </SceneAssetProvider>
  );
}

function SharedContent({
  entry,
  runtime,
}: {
  entry: ContentEntry;
  runtime: NonNullable<ReturnType<typeof useRoomSessionCore>["runtime"]>;
}) {
  const content = entry.content;
  if (content.kind === "text") return <p>{content.text}</p>;
  if (content.kind === "web")
    return (
      <a href={content.url} target="_blank" rel="noopener noreferrer">
        {content.title || content.url}
      </a>
    );
  if (content.kind === "image")
    return (
      <WorldSprite
        image={{
          kind: "asset",
          assetRef: content.assetRef,
          width: 256,
          height: 256,
        }}
        assets={runtime.assets}
        session={runtime.session}
        label={content.displayName}
      />
    );
  return <span>{content.displayName}</span>;
}
function ContentComposer({
  disabled,
  onAdd,
}: {
  disabled: boolean;
  onAdd: (
    kind: "text" | "web" | "image",
    value: string | File,
  ) => Promise<void>;
}) {
  const [kind, setKind] = useState<"text" | "web" | "image">("text");
  const [value, setValue] = useState("");
  return (
    <form
      className="room-content-composer"
      onSubmit={(event) => {
        event.preventDefault();
        if (value.trim())
          void onAdd(kind, value.trim()).then(() => setValue(""));
      }}
    >
      <select
        aria-label="分享类型"
        value={kind}
        onChange={(event) => setKind(event.target.value as typeof kind)}
      >
        <option value="text">留言</option>
        <option value="web">网址</option>
        <option value="image">图片</option>
      </select>
      {kind === "image" ? (
        <input
          type="file"
          accept="image/png,image/jpeg,image/webp"
          disabled={disabled}
          onChange={(event) => {
            const file = event.target.files?.[0];
            if (file) void onAdd("image", file);
          }}
        />
      ) : (
        <>
          <input
            aria-label="分享内容"
            type={kind === "web" ? "url" : "text"}
            maxLength={4000}
            value={value}
            onChange={(event) => setValue(event.target.value)}
          />
          <button
            type="submit"
            title="添加分享"
            disabled={disabled || !value.trim()}
          >
            <Plus size={16} />
          </button>
        </>
      )}
    </form>
  );
}
