import { createWorldAssetPortCore } from "../modules/pixel-room/world-assets-core.js";
import type { RoomSessionComposition, RoomSessionViewState } from "../modules/pixel-room/use-room-session-core.js";
import type { WorldMapSaveProgress, WorldRoomPersistence } from "../modules/pixel-room/world-ports.js";
import type { World } from "../modules/pixel-room/world-model.js";
import { isConfirmedMapSaveConflict, ServerMapSaveError } from "./server-pixel-room-map-writer.js";
import type { ServerWorldRuntimeCore } from "./server-pixel-room-core.js";

const MAX_RETAINED_VIEWS = 8;
export type PixelViewStatus = "ready" | "saving" | "unknown" | "conflict" | "reloading";
export type PixelViewSnapshot = Readonly<{ status: PixelViewStatus; error: string | null; editorGeneration: number }>;
export type PixelViewAccess = "edit" | "inspect";
type Entry = {
  readonly key: string;
  readonly scope: string;
  readonly runtime: ServerWorldRuntimeCore;
  assets: ReturnType<typeof createWorldAssetPortCore>;
  state: RoomSessionViewState | null;
  snapshot: PixelViewSnapshot;
  editorGeneration: number;
  memberId: string | null;
  attachment: symbol | null;
  closingAttachment: symbol | null;
  opening: boolean;
  mediaSuspended: boolean;
};
export type PixelViewLease = Readonly<{
  runtime: ServerWorldRuntimeCore;
  persistence: WorldRoomPersistence;
  assets: Entry["assets"];
  composition: RoomSessionComposition;
  snapshot(): PixelViewSnapshot | null;
  subscribe(listener: () => void): () => void;
  retryOriginal(signal: AbortSignal): Promise<void>;
  discardConflict(signal: AbortSignal): Promise<void>;
  detach(): void;
}>;

/** Only session-local view drafts and original map intents survive a view unmount. */
export class SessionPixelRoomViews<Selection extends object> {
  readonly #entries = new Map<string, Entry>();
  readonly #listeners = new Map<string, Set<() => void>>();
  readonly #create: (selection: Selection, access: PixelViewAccess) => ServerWorldRuntimeCore;
  readonly #selectionKey: (selection: Selection) => string;
  readonly #verifySelection: (selection: Selection, signal: AbortSignal) => Promise<void>;
  readonly #connectionFailed?: (cause: unknown) => boolean;
  #scopes = new Set<string>();

  constructor(create: (selection: Selection, access: PixelViewAccess) => ServerWorldRuntimeCore, selectionKey: (selection: Selection) => string,
    verifySelection: (selection: Selection, signal: AbortSignal) => Promise<void>, connectionFailed?: (cause: unknown) => boolean) {
    this.#create = create;
    this.#selectionKey = selectionKey;
    this.#verifySelection = verifySelection;
    if (connectionFailed !== undefined) this.#connectionFailed = connectionFailed;
  }

  select(selections: readonly Selection[]): void {
    this.#scopes = new Set(selections.map(this.#selectionKey));
    for (const entry of this.#entries.values())
      if (!this.#scopes.has(entry.scope)) this.#release(entry);
  }

  async open(selected: Selection, viewId: string, signal: AbortSignal, access: PixelViewAccess): Promise<PixelViewLease> {
    const selection = Object.freeze({ ...selected });
    const scope = this.#selectionKey(selection);
    if (!this.#scopes.has(scope) || !/^[A-Za-z0-9._:-]{1,128}$/.test(viewId))
      throw "remote.request_context_changed";
    const key = JSON.stringify([scope, viewId, access]);
    let entry = this.#entries.get(key);
    const created = entry === undefined;
    if (!entry) {
      if (this.#entries.size >= MAX_RETAINED_VIEWS) throw "client.pixel_room_pending_limit";
      const runtime = this.#create(selection, access);
      entry = { key, scope, runtime, assets: createWorldAssetPortCore({ mode: "server", backend: runtime.assetBackend }),
        state: null, snapshot: Object.freeze({ status: "ready", error: null, editorGeneration: 0 }),
        editorGeneration: 0, memberId: null,
        attachment: null, closingAttachment: null, opening: false, mediaSuspended: false };
      this.#entries.set(key, entry);
    }
    if (entry.opening || entry.attachment !== null) throw "remote.control_busy";
    const record = entry;
    record.closingAttachment = null;
    record.opening = true;
    try {
      await record.runtime.resumePresence(signal);
      if (record.mediaSuspended) {
        record.assets = createWorldAssetPortCore({ mode: "server", backend: record.runtime.assetBackend });
        record.mediaSuspended = false;
      }
      const snapshot = created ? await record.runtime.loadSnapshot(signal) : null;
      const current = snapshot ?? await record.runtime.loadPublishedSource(signal);
      this.#assertCurrent(record, signal);
      if (record.memberId !== null && record.memberId !== current.member.memberId)
        throw "remote.request_context_changed";
      record.memberId = current.member.memberId;
      if (snapshot) record.state = { world: snapshot.world, committedWorld: snapshot.world,
        publishedRevision: snapshot.world.revision, dirty: false, editing: false, error: null };
      const attachment = Symbol(viewId);
      record.attachment = attachment;
      const displayAssets = record.assets;
      const active = () => this.#current(record) && record.attachment === attachment;
      const createEditor = () => {
        const generation = record.editorGeneration;
        const currentEditor = () => record.editorGeneration === generation;
        const save: WorldRoomPersistence["save"] = (world, revision, requestSignal, onProgress) => {
          if (!active() || !currentEditor()) return Promise.reject("remote.request_context_changed");
          if (access === "inspect") return Promise.reject("pixel_room.published_projection_read_only");
          return this.#save(record, world, revision, requestSignal, onProgress);
        };
        return {
          persistence: Object.freeze({ ...record.runtime.persistence, save,
            ...(record.runtime.persistence.saveShared === undefined ? {} : { saveShared: save }) }),
          composition: Object.freeze({
            createAssets: () => displayAssets,
            viewState: Object.freeze({
              restore: () => active() && currentEditor() && record.state ? structuredClone(record.state) : null,
              store: (state: RoomSessionViewState) => {
                const closing = this.#current(record) && record.closingAttachment === attachment;
                if (!currentEditor() || (!active() && !closing) || record.snapshot.status !== "ready") return;
                if (record.state && state.committedWorld.revision !== record.state.committedWorld.revision) return;
                record.state = state;
              },
            }),
          }),
        };
      };
      let editor = createEditor();
      return Object.freeze({
        runtime: record.runtime, assets: displayAssets,
        get persistence() { return editor.persistence; },
        get composition() { return editor.composition; },
        snapshot: () => active() ? record.snapshot : null,
        subscribe: (listener: () => void) => this.#subscribe(key, listener),
        retryOriginal: async (requestSignal: AbortSignal) => {
          if (!active() || !record.state) throw "remote.request_context_changed";
          if (record.snapshot.status === "conflict") throw "remote.idempotency_conflict";
          if (record.snapshot.status !== "unknown") throw "remote.control_busy";
          await this.#save(record, record.state.world, record.state.committedWorld.revision, requestSignal);
        },
        discardConflict: async (requestSignal: AbortSignal) => {
          if (!active() || !record.state) throw "remote.request_context_changed";
          if (record.snapshot.status !== "conflict") throw "remote.control_busy";
          const draft = record.state;
          this.#assertCurrent(record, requestSignal);
          this.#publish(record, "reloading", null);
          try {
            const fresh = await record.runtime.loadSnapshot(requestSignal);
            await this.#verifySelection(selection, requestSignal);
            this.#assertCurrent(record, requestSignal);
            if (!active() || fresh.member.memberId !== record.memberId
              || fresh.world.id !== draft.committedWorld.id || fresh.world.ownerId !== draft.committedWorld.ownerId
              || fresh.world.revision < draft.committedWorld.revision) throw "remote.request_context_changed";
            record.runtime.retireConflictedMapIntent(requestSignal);
            record.state = { world: fresh.world, committedWorld: fresh.world, publishedRevision: fresh.world.revision,
              dirty: false, editing: false, error: null };
            // Even with an unchanged world revision, the previous editor has been retired.
            record.editorGeneration += 1;
            editor = createEditor();
          } catch (cause) {
            if (this.#current(record)) this.#publish(record, "conflict", this.#connectionFailed?.(cause)
              ? "连接已断开，原草稿仍保留。请先重新连接此工作区。"
              : "暂时无法重新读取同一房间，原草稿仍保留。");
            throw cause;
          }
          this.#publish(record, "ready", null);
        },
        detach: () => {
          if (record.attachment !== attachment) return;
          record.attachment = null;
          record.closingAttachment = attachment;
          record.runtime.suspendDisplayMedia();
          record.assets.dispose();
          record.mediaSuspended = true;
          void record.runtime.closePresence(AbortSignal.timeout(10_000)).catch(() => {});
          // Parent cleanup may precede the child hook's final draft capture in this turn.
          queueMicrotask(() => {
            if (!this.#current(record) || record.closingAttachment !== attachment) return;
            record.closingAttachment = null;
            if (!record.state?.dirty && record.snapshot.status === "ready") this.#release(record);
          });
        },
      });
    } catch (error) {
      if (created) this.#release(record);
      throw error;
    } finally {
      record.opening = false;
      if (this.#current(record) && record.attachment === null &&
        !record.state?.dirty && record.snapshot.status === "ready") this.#release(record);
    }
  }

  dispose(): void {
    this.#scopes.clear();
    for (const entry of this.#entries.values()) this.#release(entry);
    this.#listeners.clear();
  }

  async #save(entry: Entry, world: World, revision: number, signal: AbortSignal,
    onProgress?: (progress: WorldMapSaveProgress) => void): Promise<World> {
    this.#assertCurrent(entry, signal);
    if (entry.snapshot.status === "saving" || entry.snapshot.status === "reloading") throw "remote.control_busy";
    if (entry.snapshot.status === "conflict") throw "remote.idempotency_conflict";
    if (!entry.state) throw "remote.request_context_changed";
    if (entry.snapshot.status === "ready") entry.state = { ...entry.state, world, dirty: true, error: null };
    this.#publish(entry, "saving", null);
    try {
      const saved = await entry.runtime.persistence.save(world, revision, signal, (progress) => {
        if (!this.#current(entry) || !entry.state) return;
        entry.state = { ...entry.state, world: progress.pendingWorld, committedWorld: progress.committedWorld,
          publishedRevision: progress.committedWorld.revision, dirty: true };
        onProgress?.(progress);
      });
      this.#assertCurrent(entry, signal);
      entry.state = { ...entry.state, world: saved, committedWorld: saved, publishedRevision: saved.revision, dirty: false, error: null };
      this.#publish(entry, "ready", null);
      if (entry.attachment === null) this.#release(entry);
      return saved;
    } catch (error) {
      if (this.#current(entry) && entry.state) {
        const conflict = error instanceof ServerMapSaveError && isConfirmedMapSaveConflict(error.code);
        const preflight = error instanceof ServerMapSaveError && ["pixel_room.world_invalid", "pixel_room.map_identity_changed",
          "pixel_room.map_edit_denied", "pixel_room.definition_conflict", "pixel_room.definition_unreferenced",
          "pixel_room.canonical_media_unavailable", "pixel_room.member_scope_unavailable"].includes(error.code);
        if (preflight) {
          const message = "此修改超出当前空间或材料范围，尚未发送。请调整草稿。";
          entry.state = { ...entry.state, error: message };
          this.#publish(entry, "ready", message);
          throw new Error(message, { cause: error });
        }
        const message = conflict ? "房间已有变更，本次未保存的草稿仍保留。请查看当前房间后再决定。"
          : "保存结果待确认，原修改与已保存空间仍保留。请重试原保存或查看当前房间。";
        entry.state = { ...entry.state, error: message, dirty: true };
        this.#publish(entry, conflict ? "conflict" : "unknown", message);
        throw new Error(message, { cause: error });
      }
      throw error;
    }
  }

  #current(entry: Entry): boolean { return this.#scopes.has(entry.scope) && this.#entries.get(entry.key) === entry; }
  #assertCurrent(entry: Entry, signal: AbortSignal): void {
    signal.throwIfAborted();
    if (!this.#current(entry)) throw "remote.request_context_changed";
  }
  #release(entry: Entry): void {
    if (this.#entries.get(entry.key) !== entry) return;
    this.#entries.delete(entry.key);
    entry.attachment = null;
    entry.closingAttachment = null;
    entry.state = null;
    void entry.runtime.closePresence(AbortSignal.timeout(10_000)).catch(() => {});
    entry.runtime.dispose();
    entry.assets.dispose();
    this.#notify(entry.key);
  }
  #publish(entry: Entry, status: PixelViewStatus, error: string | null): void {
    entry.snapshot = Object.freeze({ status, error, editorGeneration: entry.editorGeneration });
    this.#notify(entry.key);
  }
  #subscribe(key: string, listener: () => void): () => void {
    const listeners = this.#listeners.get(key) ?? new Set();
    listeners.add(listener); this.#listeners.set(key, listeners);
    return () => { listeners.delete(listener); if (!listeners.size) this.#listeners.delete(key); };
  }
  #notify(key: string): void { for (const listener of this.#listeners.get(key) ?? []) listener(); }
}
