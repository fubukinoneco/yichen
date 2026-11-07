import { Bookmark, Folder, LoaderCircle, Plus, Trash2 } from "lucide-react";
import { useCallback, useEffect, useRef, useSyncExternalStore } from "react";
import type { WorkspacePageDeclaration } from "../../../../../.tmp/yichen-contracts/index.js";
import { localFilesSourceAvailable } from "./local-files-view.js";
import { localFilesShortcutErrorText, type LocalFilesShortcutState, type LocalFilesWindowSessions } from "./local-files-window-sessions.js";
import { RemoteMutationKeyLease } from "../../platform/remote-mutation-key-lease.js";

export type LocalFilesSidebarWindow = Readonly<{ id: string; title: string; desktopLabel: string; active: boolean }>;
const emptyShortcuts: LocalFilesShortcutState = { shortcuts: [], loading: false, busy: false, error: null };

export function LocalFilesSidebar({ workspace, personId, windows, sessions, onOpenWindow, onFocusWindow, onOpenShortcut }: Readonly<{
  workspace: WorkspacePageDeclaration;
  personId: string | null;
  windows: ReadonlyArray<LocalFilesSidebarWindow>;
  sessions: LocalFilesWindowSessions | null;
  onOpenWindow: () => void;
  onFocusWindow: (windowId: string) => void;
  onOpenShortcut: (shortcutId: string) => void;
}>) {
  const local = workspace.kind === "local_personal";
  const available = personId !== null && localFilesSourceAvailable(workspace);
  const limit = local ? 5 : 3;
  const subscribe = useCallback((listener: () => void) => sessions?.subscribe(listener) ?? (() => {}), [sessions]);
  const snapshot = useCallback(() => sessions?.snapshot() ?? 0, [sessions]);
  const shortcutSnapshot = useCallback(() => sessions?.shortcutSnapshot() ?? emptyShortcuts, [sessions]);
  useSyncExternalStore(subscribe, snapshot, snapshot);
  const shortcuts = useSyncExternalStore(subscribe, shortcutSnapshot, shortcutSnapshot);
  const deleteKey = useRef(new RemoteMutationKeyLease());
  useEffect(() => { if (available) void sessions?.loadShortcuts(); }, [sessions, available]);
  return <section className="sidebar-surface local-files-sidebar">
    <header className="sidebar-heading"><h2>{local ? "本机文件" : "共享文件"}</h2></header>
    {!available ? <p role="status">{personId === null ? "请先完成本机身份认证。" : "当前来源未开放文件浏览。"}</p> : null}
    <div className="local-files-sidebar__actions">
      <button type="button" className="secondary-button" disabled={!available || windows.length >= limit} onClick={() => onOpenWindow()}>
        <Plus size={17} aria-hidden="true" />新窗口</button>
    </div>
    <section className="local-files-sidebar__section" aria-label="打开的文件窗口">
      <header><h3>打开的窗口</h3><span>{windows.length} / {limit}</span></header>
      {windows.length >= limit ? <p role="status">{local ? "本机窗口已达上限，请先关闭一个。" : "本设备窗口已达上限，请先关闭一个。"}</p> : null}
      {windows.length === 0 ? <p>没有打开的文件窗口。</p> : <div className="local-files-sidebar__windows">{windows.map((window, index) => {
        const state = sessions?.find(window.id)?.controller.snapshot();
        const location = state?.trail.length ? state.trail.map(entry => entry.display_name).join(" / ") : (local ? "此电脑" : "共享入口");
        return <button type="button" key={window.id} aria-pressed={window.active} title={location}
          aria-label={`聚焦文件窗口 ${index + 1}：${location}`} onClick={() => onFocusWindow(window.id)}>
          <Folder size={16} aria-hidden="true" /><span><strong>{location}</strong><small>{window.desktopLabel} · 窗口 {index + 1}</small></span></button>;
      })}</div>}
    </section>
    <section className="local-files-sidebar__section" aria-label="快速导航">
      <header><h3>快速导航</h3><span>{shortcuts.shortcuts.length} / 5</span></header>
      {shortcuts.loading ? <p role="status"><LoaderCircle size={14} aria-hidden="true" />正在读取快捷路径</p> : null}
      {shortcuts.error === null ? null : <p className="surface-error" role="alert">{localFilesShortcutErrorText(shortcuts.error)}</p>}
      {!shortcuts.loading && shortcuts.shortcuts.length === 0 && available ? <p>尚无快捷路径。</p> : null}
      <div className="local-files-sidebar__shortcuts">{shortcuts.shortcuts.map(shortcut => <div key={shortcut.shortcut_id}>
        <button type="button" title={shortcut.display_name} disabled={!available} onClick={() => onOpenShortcut(shortcut.shortcut_id)}>
          <Bookmark size={16} aria-hidden="true" /><span>{shortcut.display_name}</span></button>
        <button type="button" aria-label={`移除快捷路径 ${shortcut.display_name}`} title="移除快捷路径" disabled={shortcuts.busy}
          onClick={() => void sessions?.deleteShortcut(shortcut.shortcut_id, deleteKey.current.keyFor(shortcut.shortcut_id))}><Trash2 size={15} aria-hidden="true" /></button>
      </div>)}</div>
    </section>
  </section>;
}
