import type { LocalFileShortcutView, LocalFileWindowCloseAck } from "../../../../../.tmp/yichen-contracts/index.js";
import type { LocalFilesBrowsePort } from "../../platform/local-files-runtime.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import { LocalFilesController } from "./local-files-controller.js";
import type { LocalFilesCutReference } from "./local-files-cut-reference.js";
import { fileErrorText } from "./local-files-presentation.js";

export function isLocalFilesWindow(window: Readonly<{ kind: string; contextRef: string }>): boolean {
  return window.kind === "fixed_module" && ["system.local_file_manager", "server.local_files"].includes(window.contextRef);
}

export function localFilesShortcutErrorText(error: unknown): string {
  if (error instanceof DesktopRuntimeError && error.code === "local_files.limit_exceeded") return "快捷路径最多保存 5 条，请先移除一条。";
  if (error instanceof DesktopRuntimeError && ["local_files.browse_location_changed", "local_files.stale_reference"].includes(error.code)) {
    return "快捷路径已失效或位置已变化，请重新保存目录。";
  }
  return fileErrorText(error);
}

export class LocalFilesWindowSession {
  readonly controller: LocalFilesController;
  private started: Promise<void> | null = null;

  constructor(readonly runtime: LocalFilesBrowsePort, readonly windowId: string,
    cutReference?: LocalFilesCutReference, readonly initialShortcutId?: string) {
    this.controller = new LocalFilesController(runtime, cutReference, windowId);
  }

  start(): Promise<void> {
    this.started ??= this.controller.start().then(async () => {
      if (this.initialShortcutId !== undefined) await this.controller.openShortcut(this.initialShortcutId);
    });
    return this.started;
  }

  dispose(releaseWindow = true): void { this.controller.dispose(releaseWindow); }
}

export type LocalFilesShortcutState = Readonly<{
  shortcuts: ReadonlyArray<LocalFileShortcutView>;
  loading: boolean;
  busy: boolean;
  error: unknown;
}>;
export type LocalFilesWindowCloseState = Readonly<{ closing: boolean; error: unknown }>;

// This owner stores display sessions and shortcut metadata only. It does not
// create module instances, scan saved locations, or run transfer work.
export class LocalFilesWindowSessions {
  private sessions = new Map<string, LocalFilesWindowSession>();
  private initialShortcuts = new Map<string, string>();
  private listeners = new Set<() => void>();
  private revision = 0;
  private closeStates = new Map<string, LocalFilesWindowCloseState>();
  private pendingCloses = new Map<string, Promise<LocalFileWindowCloseAck | void>>();
  private connected = false;
  private generation = 0;
  private shortcutState: LocalFilesShortcutState = { shortcuts: [], loading: false, busy: false, error: null };
  private readonly metadataRuntime: LocalFilesBrowsePort;

  constructor(private readonly runtimeFactory: () => LocalFilesBrowsePort,
    private readonly cutReference?: LocalFilesCutReference) {
    this.metadataRuntime = runtimeFactory();
  }

  readonly snapshot = (): number => this.revision;
  readonly shortcutSnapshot = (): LocalFilesShortcutState => this.shortcutState;
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };

  private notify(): void { this.revision += 1; this.listeners.forEach(listener => listener()); }
  private updateShortcuts(patch: Partial<LocalFilesShortcutState>): void {
    this.shortcutState = { ...this.shortcutState, ...patch };
    this.notify();
  }

  prepareShortcut(windowId: string, shortcutId: string): void { this.initialShortcuts.set(windowId, shortcutId); }

  session(windowId: string): LocalFilesWindowSession {
    let session = this.sessions.get(windowId);
    if (session === undefined) {
      session = new LocalFilesWindowSession(this.runtimeFactory(), windowId, this.cutReference, this.initialShortcuts.get(windowId));
      this.initialShortcuts.delete(windowId);
      this.sessions.set(windowId, session);
      session.controller.subscribe(() => this.notify());
    }
    return session;
  }

  find(windowId: string): LocalFilesWindowSession | undefined { return this.sessions.get(windowId); }
  closeState(windowId: string): LocalFilesWindowCloseState | undefined { return this.closeStates.get(windowId); }

  closeWindow(windowId: string): Promise<LocalFileWindowCloseAck | void> {
    const pending = this.pendingCloses.get(windowId);
    if (pending !== undefined) return pending;
    const session = this.sessions.get(windowId);
    const runtime = session?.runtime ?? this.metadataRuntime;
    this.closeStates.set(windowId, { closing: true, error: null });
    this.notify();
    const closing = Promise.resolve().then(async () => {
      try {
        if (runtime.closeWindow === undefined) throw new DesktopRuntimeError("local_files.unavailable", "local-files-close");
        const acknowledgement = await runtime.closeWindow(windowId);
        if (runtime.source === "remote" && (acknowledgement === undefined ||
          (!acknowledgement.closed && !acknowledgement.pending))) {
          throw new DesktopRuntimeError("remote.response_binding_invalid", "local-files-close");
        }
        session?.controller.dispose(false);
        this.sessions.delete(windowId);
        this.initialShortcuts.delete(windowId);
        this.closeStates.delete(windowId);
        return acknowledgement;
      } catch (error) {
        this.closeStates.set(windowId, { closing: false, error });
        throw error;
      } finally {
        this.pendingCloses.delete(windowId);
        this.notify();
      }
    });
    this.pendingCloses.set(windowId, closing);
    return closing;
  }

  reconcile(openWindowIds: ReadonlyArray<string>): void {
    const open = new Set(openWindowIds);
    for (const [id, session] of this.sessions) {
      if (!open.has(id)) { session.dispose(); this.sessions.delete(id); }
    }
    for (const id of this.initialShortcuts.keys()) if (!open.has(id)) this.initialShortcuts.delete(id);
  }

  connect(releaseWindow: () => boolean = () => true): () => void {
    this.connected = true;
    return () => {
      this.connected = false;
      // React effect replay must not close an unchanged window family.
      void Promise.resolve().then(() => { if (!this.connected) this.dispose(releaseWindow()); });
    };
  }

  dispose(releaseWindow = true): void {
    this.generation += 1;
    for (const session of this.sessions.values()) session.dispose(releaseWindow);
    this.sessions.clear();
    this.initialShortcuts.clear();
    this.closeStates.clear();
    this.shortcutState = { shortcuts: [], loading: false, busy: false, error: null };
  }

  async loadShortcuts(): Promise<void> {
    if (this.metadataRuntime.shortcuts === undefined || this.shortcutState.loading) return;
    const ticket = this.generation;
    this.updateShortcuts({ loading: true });
    try {
      const shortcuts = await this.metadataRuntime.shortcuts();
      if (ticket === this.generation) this.updateShortcuts({ shortcuts, error: null });
    } catch (error) {
      if (ticket === this.generation) this.updateShortcuts({ shortcuts: [], error });
    } finally {
      if (ticket === this.generation) this.updateShortcuts({ loading: false });
    }
  }

  async saveCurrentShortcut(windowId: string): Promise<void> {
    const session = this.sessions.get(windowId);
    if (!session || this.shortcutState.busy) return;
    const pending = session.controller.pendingShortcut();
    if (pending) return this.saveShortcut(windowId, pending.operationId, pending.displayName);
    const directory = session.controller.snapshot().directory;
    if (directory) return this.saveShortcut(windowId, crypto.randomUUID().replaceAll("-", ""), directory.display_name);
  }

  async saveShortcut(windowId: string, operationId: string, displayName: string): Promise<void> {
    if (this.shortcutState.busy) return;
    const session = this.sessions.get(windowId);
    if (session === undefined) return;
    if (this.shortcutState.shortcuts.length >= 5 && session.controller.pendingShortcut()?.operationId !== operationId) {
      this.updateShortcuts({ error: new DesktopRuntimeError("local_files.limit_exceeded", "local-files-shortcuts") });
      return;
    }
    const ticket = this.generation;
    this.updateShortcuts({ busy: true, error: null });
    try {
      const saved = await session.controller.saveShortcut(operationId, displayName);
      if (ticket === this.generation && saved !== null) await this.loadShortcuts();
    } catch (error) {
      if (ticket === this.generation) this.updateShortcuts({ error });
    } finally {
      if (ticket === this.generation) this.updateShortcuts({ busy: false });
    }
  }

  async deleteShortcut(shortcutId: string, operationId: string): Promise<void> {
    if (this.shortcutState.busy || this.metadataRuntime.deleteShortcut === undefined ||
      !this.shortcutState.shortcuts.some(item => item.shortcut_id === shortcutId)) return;
    const ticket = this.generation;
    this.updateShortcuts({ busy: true, error: null });
    try {
      await this.metadataRuntime.deleteShortcut({ operation_id: operationId, shortcut_id: shortcutId });
      if (ticket === this.generation) await this.loadShortcuts();
    } catch (error) {
      if (ticket === this.generation) this.updateShortcuts({ error });
    } finally {
      if (ticket === this.generation) this.updateShortcuts({ busy: false });
    }
  }
}

// A workspace selection changes the display source, not the lifetime of that
// identity's file windows. Only their existing window records own sessions.
export class LocalFilesWindowSessionScopes {
  private scopes = new Map<string, LocalFilesWindowSessions>();
  private connected = false;

  scope(key: string, create: () => LocalFilesWindowSessions): LocalFilesWindowSessions {
    let sessions = this.scopes.get(key);
    if (sessions === undefined) { sessions = create(); this.scopes.set(key, sessions); }
    return sessions;
  }

  connect(): () => void {
    this.connected = true;
    return () => {
      this.connected = false;
      void Promise.resolve().then(() => { if (!this.connected) this.dispose(); });
    };
  }

  dispose(): void {
    for (const sessions of this.scopes.values()) sessions.dispose(false);
    this.scopes.clear();
  }
}
