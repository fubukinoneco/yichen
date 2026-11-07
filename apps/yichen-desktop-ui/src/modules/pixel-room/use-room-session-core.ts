import { useCallback, useEffect, useRef, useState } from "react";
import type { PixelRoomActivityProjection } from "./contracts.js";
import { RoomCloseConfirmation } from "./room-close-confirmation.js";
import { saveRoomWorld } from "./save-room-world.js";
import {
  decodeWorldImageDataUrl,
  type WorldAssetPort,
  type WorldSavedImage,
} from "./world-assets-core.js";
import {
  collectAssetRefs,
  type ImageRef,
  validateWorld,
  type World,
} from "./world-model.js";
import type { WorldRoomHostPorts, WorldRoomMode } from "./world-ports.js";
import { WorldRoomSession } from "./world-session.js";
import { createWorldViewAssetPort } from "./world-view-assets.js";

export type RoomSessionViewState = Readonly<{
  world: World;
  committedWorld: World;
  publishedRevision: number;
  dirty: boolean;
  editing: boolean;
  error: string | null;
}>;

export type RoomSessionComposition = Readonly<{
  createAssets(ownerId: string, mode: WorldRoomMode): WorldAssetPort;
  viewState?: Readonly<{
    restore(): RoomSessionViewState | null;
    store(state: RoomSessionViewState): void;
  }>;
  local?: Readonly<{
    load(ownerId: string, channel: "draft" | "published"): World;
    publishedRevision(ownerId: string): number;
    save(ownerId: string, world: World,
      options: Readonly<{ editing: boolean; publish: boolean; revision: number; publishedRevision: number }>,
      onDraftSaved: (world: World) => void): Readonly<{ world: World; publishedRevision: number }>;
  }>;
}>;

export function useRoomSessionCore(
  ownerId: string,
  host: WorldRoomHostPorts | undefined,
  assetPort: WorldAssetPort | undefined,
  fallbackActivity: (
    signal: AbortSignal,
  ) => Promise<PixelRoomActivityProjection | null>,
  composition: RoomSessionComposition,
) {
  const [world, setWorld] = useState<World | null>(null);
  const current = useRef(world);
  current.current = world;
  const committed = useRef<World | null>(null);
  const publishedRevision = useRef(0);
  const [runtime, setRuntime] = useState<{
    session: WorldRoomSession;
    assets: WorldAssetPort;
  } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const activeSession = useRef<WorldRoomSession | null>(null);
  const closePrompt = useRef<RoomCloseConfirmation | null>(null);
  const [closeConfirmation, setCloseConfirmation] = useState(false);
  const [dirty, setDirtyState] = useState(false);
  const dirtyRef = useRef(false);
  const [editing, setEditing] = useState(false);
  const editingRef = useRef(false);
  editingRef.current = editing;
  const errorRef = useRef(error);
  errorRef.current = error;
  const [visible, setVisible] = useState(!globalThis.document?.hidden);
  const [activity, setActivity] = useState<PixelRoomActivityProjection | null>(
    null,
  );
  const pendingImages = useRef<WorldSavedImage[]>([]);
  const images = useRef(new Map<string, ImageRef>());
  const mode = host?.mode ?? "personal";
  const persistence = host?.persistence;
  const reader = host?.activityReader ?? fallbackActivity;
  const setDirty = useCallback((value: boolean) => {
    dirtyRef.current = value;
    setDirtyState(value);
  }, []);
  const accept = useCallback((next: World) => {
    current.current = next;
    setWorld(next);
  }, []);
  const retainView = useCallback(() => {
    if (!current.current || !committed.current) return;
    composition.viewState?.store({ world: current.current,
      committedWorld: committed.current, publishedRevision: publishedRevision.current,
      dirty: dirtyRef.current, editing: editingRef.current, error: errorRef.current });
  }, [composition]);
  useEffect(retainView, [world, dirty, editing, error, retainView]);

  useEffect(() => {
    busyRef.current = false;
    setBusy(false);
    setCloseConfirmation(false);
    if (mode !== "personal" && !persistence) {
      setError("源工作区房间接口未连接，不能使用本机房间替代。");
      return;
    }
    if (!persistence && !composition.local) {
      setError("房间数据接口未连接。");
      return;
    }
    const session = new WorldRoomSession({
      ownerId,
      mode,
      activityReader: reader,
    });
    activeSession.current = session;
    const confirmation = new RoomCloseConfirmation(
      session,
      setCloseConfirmation,
    );
    closePrompt.current = confirmation;
    const base = assetPort ?? composition.createAssets(ownerId, mode);
    const assets = createWorldViewAssetPort(base, session);
    const owned = assetPort === undefined;
    let active = true;
    const validate = (loaded: World) => {
      if (loaded.ownerId !== ownerId)
        throw new Error("房间归属与源工作区不一致");
      const result = validateWorld(loaded);
      if (!result.valid)
        throw new Error(
          `房间数据不完整：${result.issues[0]?.message ?? "未知格式"}`,
        );
      return loaded;
    };
    const load = async () => {
      try {
        const retained = composition.viewState?.restore();
        if (retained) {
          validate(retained.world);
          validate(retained.committedWorld);
          committed.current = retained.committedWorld;
          publishedRevision.current = retained.publishedRevision;
          accept(retained.world);
          setDirty(retained.dirty);
          editingRef.current = retained.editing;
          setEditing(retained.editing);
          setError(retained.error);
          return;
        }
        const loaded = await session.request("load-world", async (signal) =>
          validate(
            persistence
              ? await persistence.load(signal)
              : composition.local!.load(ownerId, "published"),
          ),
        );
        if (!loaded || !active) return;
        committed.current = loaded;
        publishedRevision.current = persistence
          ? loaded.revision
          : composition.local!.publishedRevision(ownerId);
        accept(loaded);
        setDirty(false);
        setError(null);
      } catch (cause) {
        if (active) setError(roomError(cause));
      }
    };
    setRuntime({ session, assets });
    void load();
    const refresh = async () => {
      if (
        editingRef.current ||
        dirtyRef.current ||
        busyRef.current ||
        !persistence?.refresh
      )
        return;
      const before = current.current;
      try {
        if (!before) return;
        const next = await session.request(
          "refresh-world",
          (signal) => persistence.refresh!(before, signal),
          { optional: true },
        );
        if (
          !next ||
          !active ||
          current.current !== before ||
          editingRef.current ||
          dirtyRef.current ||
          busyRef.current
        )
          return;
        validate(next);
        if (next.revision !== before?.revision) {
          committed.current = next;
          publishedRevision.current = next.revision;
          accept(next);
        }
      } catch (cause) {
        if (active) setError(roomError(cause));
      }
    };
    const visibility = () => {
      const next = !globalThis.document.hidden;
      session.setVisible(next);
      setVisible(next);
      if (next && current.current === null) void load();
    };
    visibility();
    const stopActivity = session.startActivityPolling(
      (value) => {
        if (active) setActivity(value);
        void refresh();
      },
      host?.activityReadIntervalMs === undefined
        ? {}
        : { intervalMs: host.activityReadIntervalMs },
    );
    const stopActivityEvents = host?.subscribeActivity?.((value) => {
      if (!active || !session.visible) return;
      setActivity(value);
      session.wakeActivityPolling();
    });
    globalThis.document?.addEventListener("visibilitychange", visibility);
    return () => {
      retainView();
      active = false;
      confirmation.dispose();
      if (closePrompt.current === confirmation) closePrompt.current = null;
      if (activeSession.current === session) activeSession.current = null;
      stopActivity();
      stopActivityEvents?.();
      session.dispose();
      assets.dispose();
      for (const image of pendingImages.current) image.release();
      pendingImages.current = [];
      images.current.clear();
      if (owned) base.dispose();
      globalThis.document?.removeEventListener("visibilitychange", visibility);
    };
  }, [
    ownerId,
    mode,
    persistence,
    reader,
    assetPort,
    accept,
    setDirty,
    host?.subscribeActivity,
    host?.activityReadIntervalMs,
    composition,
    retainView,
  ]);

  const save = async (next: World, publish = false): Promise<boolean> => {
    if (host?.readOnlyLayout) return false;
    if (
      !runtime ||
      !committed.current ||
      busyRef.current ||
      runtime.session.disposed ||
      activeSession.current !== runtime.session
    )
      return false;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    const materialRefs = collectAssetRefs(next);
    const captured = pendingImages.current.filter((image) =>
      materialRefs.has(image.assetRef),
    );
    const session = runtime.session;
    const revision = committed.current.revision;
    const liveRevision = publishedRevision.current;
    const isCurrent = () =>
      activeSession.current === session && !session.disposed;
    let savedMapCount = 0;
    try {
      const editing = editingRef.current;
      const checked = validateWorld(next, { forPublish: publish || !editing });
      if (!checked.valid)
        throw new Error(
          checked.issues
            .slice(0, 3)
            .map((issue) => issue.message)
            .join("；"),
        );
      const result = await session.request(
        "save-world",
        async (signal) => {
          let savedWorld: World;
          if (persistence) {
            const saved = await saveRoomWorld(
              persistence,
              next,
              {
                editing,
                publish,
                revision,
                publishedRevision: liveRevision,
              },
              signal,
              (draft) => {
                if (!signal.aborted && isCurrent()) committed.current = draft;
              },
              (progress) => {
                if (signal.aborted || !isCurrent()) return;
                committed.current = progress.committedWorld;
                publishedRevision.current = progress.committedWorld.revision;
                savedMapCount = progress.savedMapIds.length;
                accept(progress.pendingWorld);
              },
            );
            if (signal.aborted || !isCurrent()) return;
            publishedRevision.current = saved.publishedRevision;
            savedWorld = saved.world;
          } else {
            const saved = composition.local!.save(ownerId, next,
              { editing, publish, revision, publishedRevision: liveRevision },
              (draft) => { committed.current = draft; });
            publishedRevision.current = saved.publishedRevision;
            savedWorld = saved.world;
          }
          // Retention confirmation belongs to the same cancellable save request.
          for (const image of captured) {
            if (signal.aborted || !isCurrent()) return;
            await image.commit();
            if (signal.aborted || !isCurrent()) return;
            pendingImages.current = pendingImages.current.filter(
              (item) => item !== image,
            );
          }
          return savedWorld;
        },
        { timeoutMs: persistence?.saveTimeoutMs ?? 120_000 },
      );
      if (!result || !isCurrent()) return false;
      committed.current = result;
      accept(result);
      setDirty(false);
      return true;
    } catch (cause) {
      if (isCurrent()) {
        setError(savedMapCount === 0 ? roomError(cause)
          : `${roomError(cause)} 已保存 ${savedMapCount} 个空间，其余修改仍保留在草稿中。`);
        setDirty(true);
      }
      return false;
    } finally {
      if (isCurrent()) {
        busyRef.current = false;
        setBusy(false);
      }
    }
  };
  const saveRef = useRef(save);
  saveRef.current = save;
  const requestClose = useCallback(
    () =>
      closePrompt.current?.request(dirtyRef.current || busyRef.current) ??
      Promise.resolve(true),
    [],
  );
  const resolveCloseConfirmation = useCallback((discard: boolean) => {
    closePrompt.current?.respond(discard);
  }, []);
  useEffect(
    () => host?.registerCloseGuard?.(requestClose),
    [host?.registerCloseGuard, requestClose],
  );

  const edit = (next: World, persist = false) => {
    if (host?.readOnlyLayout) return;
    if (busyRef.current || next === current.current) return;
    accept(next);
    setDirty(true);
    if (persist) void saveRef.current(next);
    else if (editingRef.current && runtime) {
      runtime.session.schedule("save-changed-draft", 650, () => {
        if (current.current && dirtyRef.current && !busyRef.current)
          void saveRef.current(current.current);
      });
    }
  };
  const toggleEditing = async (enabled: boolean) => {
    if (enabled && host?.readOnlyLayout) return false;
    if (
      busyRef.current ||
      !current.current ||
      !runtime ||
      runtime.session.disposed ||
      activeSession.current !== runtime.session
    )
      return false;
    if (dirtyRef.current && !(await saveRef.current(current.current)))
      return false;
    const load = persistence
      ? enabled
        ? persistence.loadDraft
        : persistence.load
      : async () =>
          composition.local!.load(ownerId, enabled ? "draft" : "published");
    if (load) {
      busyRef.current = true;
      setBusy(true);
      try {
        const next = await runtime.session.request("edit-world", load);
        if (
          !next ||
          runtime.session.disposed ||
          activeSession.current !== runtime.session
        )
          return false;
        if (next.ownerId !== ownerId) throw new Error("房间归属不一致");
        committed.current = next;
        accept(next);
        setDirty(false);
        if (!enabled) publishedRevision.current = next.revision;
      } catch (cause) {
        if (
          !runtime.session.disposed &&
          activeSession.current === runtime.session
        )
          setError(roomError(cause));
        return false;
      } finally {
        if (
          !runtime.session.disposed &&
          activeSession.current === runtime.session
        ) {
          busyRef.current = false;
          setBusy(false);
        }
      }
    }
    editingRef.current = enabled;
    setEditing(enabled);
    return true;
  };

  const importImage = useCallback(
    async (file: File): Promise<string> => {
      if (!runtime) throw new Error("房间尚未就绪");
      const image = await runtime.session.request(
        "import-image",
        (signal) => runtime.assets.importImage(file, file.name, signal),
        { timeoutMs: 120_000, onDiscard: (result) => result.release() },
      );
      if (!image) throw new Error("图片导入已取消");
      pendingImages.current.push(image);
      const key = `asset:${image.assetRef}`;
      images.current.set(key, {
        kind: "asset",
        assetRef: image.assetRef,
        width: image.width,
        height: image.height,
      });
      return key;
    },
    [runtime],
  );
  const adoptImage = useCallback(
    async (source: string) => {
      const blob = decodeWorldImageDataUrl(source);
      return importImage(
        new File([blob], "pixel-material.png", { type: blob.type }),
      );
    },
    [importImage],
  );
  return {
    world,
    current,
    runtime,
    activity,
    visible,
    busy,
    dirty,
    closeConfirmation,
    editing,
    error,
    setError,
    edit,
    save,
    requestClose,
    resolveCloseConfirmation,
    toggleEditing,
    importImage,
    adoptImage,
    images: images.current,
  };
}

export function roomError(cause: unknown): string {
  return cause instanceof Error ? cause.message : "房间操作暂时不可用";
}
