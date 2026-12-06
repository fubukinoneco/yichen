import { invoke } from "@tauri-apps/api/core";
import type {
  LocalFileEntryView,
  LocalFileQualificationOutcome,
  LocalFileListPage,
  LocalFileListRequest,
  LocalFilePublishedEntriesPage,
  LocalFilePublishedEntrySelector,
  LocalFileRootView,
  LocalFileViewDirectory,
  LocalFileViewLease,
  LocalFileRootKind,
  ServerFileAction,
  LocalFileShortcutView,
  LocalFileShortcutSaveRequest,
  LocalFileShortcutDeleteRequest,
  LocalFileWindowCloseAck,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "./ipc-client.js";
import { remoteWorkspaceResourceRuntime, type WorkspaceResourceRuntimePort } from "./workspace-resource-runtime.js";
import { createRemoteLocalFilesActionsRuntime, type LocalFilesScopedActionsPort } from "./local-files-actions-runtime.js";

export type LocalFilesRoot = Readonly<{
  key: string;
  displayName: string;
  availability: string;
  selector: string | LocalFilePublishedEntrySelector;
  kind?: LocalFileRootKind;
  supportedActions?: ReadonlyArray<ServerFileAction>;
}>;
export type LocalFilesRootsPage = Readonly<{ roots: ReadonlyArray<LocalFilesRoot>; after: string | null }>;
export interface LocalFilesBrowsePort {
  readonly source: "native_owner" | "remote";
  actions?(): LocalFilesScopedActionsPort | null;
  fork?(view: LocalFileViewLease): Promise<LocalFileViewDirectory>;
  open(windowKey?: string): Promise<LocalFileViewLease>;
  home?(view: LocalFileViewLease): Promise<LocalFileViewLease>;
  closeWindow?(windowKey: string): Promise<LocalFileWindowCloseAck | void>;
  shortcuts?(): Promise<ReadonlyArray<LocalFileShortcutView>>;
  saveShortcut?(view: LocalFileViewLease, request: LocalFileShortcutSaveRequest): Promise<LocalFileShortcutView>;
  lookupShortcut?(view: LocalFileViewLease, request: LocalFileShortcutSaveRequest): Promise<LocalFileShortcutView | null>;
  deleteShortcut?(request: LocalFileShortcutDeleteRequest): Promise<void>;
  openShortcut?(view: LocalFileViewLease, shortcutId: string): Promise<LocalFileViewDirectory>;
  replace(view: LocalFileViewLease): Promise<LocalFileViewLease>;
  close(view: LocalFileViewLease): Promise<void>;
  roots(view: LocalFileViewLease, after: string | null): Promise<LocalFilesRootsPage>;
  enter(view: LocalFileViewLease, root: LocalFilesRoot): Promise<LocalFileEntryView>;
  list(view: LocalFileViewLease, request: LocalFileListRequest): Promise<LocalFileListPage>;
  qualify?(view: LocalFileViewLease, selectors: ReadonlyArray<string>): Promise<LocalFileQualificationOutcome[]>;
  navigateDisplay?(view: LocalFileViewLease, selector: string): Promise<LocalFileViewDirectory>;
  navigate(view: LocalFileViewLease, directoryRef: string): Promise<LocalFileViewDirectory>;
  refresh(view: LocalFileViewLease): Promise<LocalFileViewDirectory>;
  parent(view: LocalFileViewLease): Promise<LocalFileViewDirectory>;
}

type NativeInvoke = <T>(command: string, arguments_: Record<string, unknown>) => Promise<T>;
const CONTENT_ID = "server.local_files";
const REFERENCE = /^[a-f0-9]{64}$/;
const ACTIONS = ["list", "read_preview", "download", "create_file", "modify_existing", "mkdir", "delete", "move_rename"];
const MUTATIONS = ["create_file", "modify_existing", "mkdir", "delete", "move_rename"];

function invalid(): never { throw new DesktopRuntimeError("remote.response_binding_invalid", "local-files"); }
function shortcut(value: LocalFileShortcutView): LocalFileShortcutView {
  if (value === null || typeof value !== "object" || !REFERENCE.test(value.shortcut_id) ||
    typeof value.display_name !== "string" || value.display_name.trim().length === 0) invalid();
  return value;
}
function shortcuts(value: ReadonlyArray<LocalFileShortcutView>): ReadonlyArray<LocalFileShortcutView> {
  if (!Array.isArray(value) || value.length > 5 || new Set(value.map(item => shortcut(item).shortcut_id)).size !== value.length) invalid();
  return value;
}
function lease(value: LocalFileViewLease, previous?: LocalFileViewLease): LocalFileViewLease {
  if (value === null || typeof value !== "object" || typeof value.view_ref !== "string" || !REFERENCE.test(value.view_ref) || !Number.isSafeInteger(value.page_generation) || value.page_generation <= 0 ||
    (previous !== undefined && (value.view_ref !== previous.view_ref || value.page_generation !== previous.page_generation + 1))) invalid();
  return value;
}
function homeLease(value: LocalFileViewLease, previous: LocalFileViewLease): LocalFileViewLease {
  lease(value);
  if (value.view_ref !== previous.view_ref || value.page_generation <= previous.page_generation) invalid();
  return value;
}
function entry(value: LocalFileEntryView): LocalFileEntryView {
  if (!REFERENCE.test(value.entry_ref) || value.display_name.length === 0 || value.revision.length === 0 ||
    !["file", "directory"].includes(value.kind) || (value.byte_length !== null && (!Number.isSafeInteger(value.byte_length) || value.byte_length < 0)) ||
    !Array.isArray(value.allowed_actions) || value.allowed_actions.some(action => !ACTIONS.includes(action))) invalid();
  if (value.mutation_actions !== undefined && value.mutation_actions !== null &&
    (!Array.isArray(value.mutation_actions) || value.mutation_actions.some(action => !MUTATIONS.includes(action)) ||
      value.kind === "file" && value.mutation_actions.some(action => action === "mkdir" || action === "create_file") ||
      value.kind === "directory" && value.mutation_actions.includes("modify_existing"))) invalid();
  if (value.display_selector !== undefined && value.display_selector !== null &&
    (typeof value.display_selector !== "string" || value.display_selector.length === 0 ||
      value.display_selector.length > 8192 || !/^[a-f0-9]+\.[a-f0-9]{64}$/.test(value.display_selector))) invalid();
  return value;
}
function resolvedRoot(value: LocalFileRootView | null | undefined, directoryRef: string): void {
  if (value === undefined || value === null) return;
  if (!value.root_id || !value.label || !["local_volume", "connected_network"].includes(value.kind) ||
    value.availability !== "available" || !Number.isSafeInteger(value.security_generation) || value.security_generation <= 0 ||
    (value.entry_ref !== null && value.entry_ref !== directoryRef) || !Array.isArray(value.supported_actions) ||
    value.supported_actions.some(action => !ACTIONS.includes(action))) invalid();
}
function directory(value: LocalFileViewDirectory, previous: LocalFileViewLease): LocalFileViewDirectory {
  lease(value.view, previous);
  if (entry(value.directory).kind !== "directory") invalid();
  resolvedRoot(value.resolved_root, value.directory.entry_ref);
  return value;
}
function forkDirectory(value: LocalFileViewDirectory, previous: LocalFileViewLease): LocalFileViewDirectory {
  lease(value.view);
  if (value.view.view_ref === previous.view_ref || value.view.page_generation !== 1 || entry(value.directory).kind !== "directory") invalid();
  resolvedRoot(value.resolved_root, value.directory.entry_ref);
  return value;
}
function page(value: LocalFileListPage, request: LocalFileListRequest): LocalFileListPage {
  if (value.directory_ref !== request.directory_ref || value.entries.length > request.page_size || value.revision.length === 0 ||
    (value.next_cursor !== null && (!REFERENCE.test(value.next_cursor) || value.next_cursor === request.cursor))) invalid();
  value.entries.forEach(entry);
  resolvedRoot(value.resolved_root, value.directory_ref);
  return value;
}

// Actor/source/session ownership is resolved by the native command, never by
// a window ID or a renderer-supplied owner. The two ports are not interchangeable.
export function createNativeLocalFilesRuntime(call: NativeInvoke = invoke): LocalFilesBrowsePort {
  return Object.freeze<LocalFilesBrowsePort>({
    source: "native_owner" as const,
    async open(windowKey) { return lease(await call<LocalFileViewLease>("local_files_view_open", windowKey === undefined ? {} : { windowKey })); },
    async home(view) { return homeLease(await call<LocalFileViewLease>("local_files_view_home", { view }), view); },
    async closeWindow(windowKey) { await call<void>("local_files_window_close", { windowKey }); },
    async shortcuts() { return shortcuts(await call<LocalFileShortcutView[]>("local_files_shortcuts", {})); },
    async saveShortcut(view, request) { return shortcut(await call<LocalFileShortcutView>("local_files_shortcut_save", { view, request })); },
    async lookupShortcut(view, request) {
      const value = await call<LocalFileShortcutView | null>("local_files_shortcut_lookup", { view, request });
      return value === null ? null : shortcut(value);
    },
    async deleteShortcut(request) { await call<void>("local_files_shortcut_delete", { request }); },
    async openShortcut(view, shortcutId) {
      return directory(await call<LocalFileViewDirectory>("local_files_shortcut_open", { view, shortcutId }), view);
    },
    async replace(view) { return lease(await call<LocalFileViewLease>("local_files_view_replace", { view }), view); },
    async close(view) { await call<void>("local_files_view_close", { view }); },
    async roots(view, after) {
      if (after !== null) invalid();
      const result = await call<LocalFileRootView[]>("local_files_roots", { view });
      return { roots: result.map(root => ({ key: root.root_id, displayName: root.label,
        availability: root.availability, selector: root.root_id, kind: root.kind, supportedActions: root.supported_actions })), after: null };
    },
    async enter(view, root) {
      if (typeof root.selector !== "string") invalid();
      return entry(await call<LocalFileEntryView>("local_files_enter_root", { rootId: root.selector, view }));
    },
    async list(view, request) { return page(await call<LocalFileListPage>("local_files_list", { view, request }), request); },
    async qualify(view, selectors) {
      if (selectors.length === 0 || selectors.length > 64 || new Set(selectors).size !== selectors.length) invalid();
      const result = await call<LocalFileQualificationOutcome[]>("local_files_qualify", { view, request: { selectors: [...selectors] } });
      if (!Array.isArray(result) || result.length !== selectors.length ||
        result.some((value, index) => {
          if (value === null || typeof value !== "object") return true;
          if (value.status === "denied" || value.status === "changed") return value.display_selector !== selectors[index] ||
            Object.keys(value).some(key => key !== "status" && key !== "display_selector");
          return value.status !== "qualified" || Object.keys(value).some(key => key !== "status" && key !== "entry" && key !== "observed_revision") ||
            typeof value.observed_revision !== "string" || !/^[0-9a-f]{64}$/.test(value.observed_revision) ||
            value.entry === null || typeof value.entry !== "object" || entry(value.entry).display_selector !== selectors[index];
        })) invalid();
      return result;
    },
    async navigate(view, directoryRef) {
      return directory(await call<LocalFileViewDirectory>("local_files_view_navigate", { view, directoryRef }), view);
    },
    async navigateDisplay(view, selector) {
      if (typeof selector !== "string" || selector.length > 8192 || !/^[a-f0-9]+\.[a-f0-9]{64}$/.test(selector)) invalid();
      return directory(await call<LocalFileViewDirectory>("local_files_view_navigate_display", { view, selector }), view);
    },
    async refresh(view) { return directory(await call<LocalFileViewDirectory>("local_files_view_refresh", { view }), view); },
    async parent(view) { return directory(await call<LocalFileViewDirectory>("local_files_view_parent", { view }), view); },
    async fork(view) {
      return forkDirectory(await call<LocalFileViewDirectory>("local_files_view_fork", { view }), view);
    },
  });
}

export function createRemoteLocalFilesRuntime(workspaceId: string,
  resource: WorkspaceResourceRuntimePort = remoteWorkspaceResourceRuntime,
  call: NativeInvoke = invoke): LocalFilesBrowsePort {
  let actions: LocalFilesScopedActionsPort | null = null;
  let receiptScope: string | null = null;
  async function read<T>(operation: string, arguments_: Record<string, unknown>): Promise<T> {
    const result = await resource.invoke({ workspace_id: workspaceId, content_id: CONTENT_ID, operation,
      effect: "read_only", idempotency_key: null, arguments: arguments_ });
    if (result.content_id !== CONTENT_ID || result.operation !== operation) invalid();
    return result.data as T;
  }
  async function write<T>(operation: string, operationId: string, arguments_: Record<string, unknown>): Promise<T> {
    const result = await resource.invoke({ workspace_id: workspaceId, content_id: CONTENT_ID, operation,
      effect: "mutation", idempotency_key: operationId, arguments: arguments_ });
    if (result.content_id !== CONTENT_ID || result.operation !== operation) invalid();
    return result.data as T;
  }
  return Object.freeze<LocalFilesBrowsePort>({
    source: "remote" as const,
    actions: () => actions,
    async open(windowKey) {
      const result = await read<{ view: LocalFileViewLease; receipt_scope: string }>("local_files.view.open", {
        include_receipt_scope: true, ...(windowKey === undefined ? {} : { window_key: windowKey }),
      });
      if (result === null || typeof result !== "object" || typeof result.receipt_scope !== "string" || !REFERENCE.test(result.receipt_scope) || result.view === undefined) invalid();
      const view = lease(result.view);
      if (receiptScope !== null && result.receipt_scope !== receiptScope) {
        void read("local_files.view.close", { view }).catch(() => {});
        throw new DesktopRuntimeError("remote.request_context_changed", "local-files");
      }
      receiptScope = result.receipt_scope;
      actions ??= createRemoteLocalFilesActionsRuntime(workspaceId, receiptScope, resource);
      return view;
    },
    async home(view) { return homeLease(await read<LocalFileViewLease>("local_files.view.home", { view }), view); },
    async closeWindow(windowKey) {
      const result = await call<LocalFileWindowCloseAck>("workspace_local_files_window_close", { workspaceId, windowKey });
      if (result === null || typeof result !== "object" || typeof result.closed !== "boolean" ||
        typeof result.pending !== "boolean" || (!result.closed && !result.pending)) invalid();
      return result;
    },
    async shortcuts() { return shortcuts(await read<LocalFileShortcutView[]>("local_files.shortcuts.list", {})); },
    async saveShortcut(view, request) {
      return shortcut(await write<LocalFileShortcutView>("local_files.shortcuts.save", request.operation_id, { view, ...request }));
    },
    async lookupShortcut(view, request) {
      const value = await read<LocalFileShortcutView | null>("local_files.shortcuts.lookup", { view, ...request });
      return value === null ? null : shortcut(value);
    },
    async deleteShortcut(request) {
      const result = await write<{ deleted: boolean }>("local_files.shortcuts.delete", request.operation_id, { ...request });
      if (result.deleted !== true) invalid();
    },
    async openShortcut(view, shortcutId) {
      return directory(await read<LocalFileViewDirectory>("local_files.shortcuts.open", { view, shortcut_id: shortcutId }), view);
    },
    async replace(view) { return lease(await read<LocalFileViewLease>("local_files.view.replace", { view }), view); },
    async close(view) {
      const result = await read<{ closed: boolean }>("local_files.view.close", { view });
      if (result.closed !== true) invalid();
    },
    async roots(view, after) {
      const result = await read<LocalFilePublishedEntriesPage>("local_files.published_entries", { view, after, page_size: 64 });
      if (result.entries.length > 64 || (result.next_after !== null && result.next_after === after)) invalid();
      return { roots: result.entries.map(root => ({ key: JSON.stringify(root.selector), displayName: root.display_name,
        availability: root.availability, selector: root.selector })), after: result.next_after };
    },
    async enter(view, root) {
      if (typeof root.selector === "string") invalid();
      return entry(await read<LocalFileEntryView>("local_files.enter_published_entry", { view, selector: root.selector }));
    },
    async list(view, request) {
      if (request.page_size > 64) throw new DesktopRuntimeError("local_files.limit_exceeded", "local-files");
      return page(await read<LocalFileListPage>("local_files.list", { view, ...request }), request);
    },
    async navigate(view, directoryRef) {
      return directory(await read<LocalFileViewDirectory>("local_files.view.navigate", { view, directory_ref: directoryRef }), view);
    },
    async refresh(view) { return directory(await read<LocalFileViewDirectory>("local_files.view.refresh", { view }), view); },
    async parent(view) { return directory(await read<LocalFileViewDirectory>("local_files.view.parent", { view }), view); },
    async fork(view) { return forkDirectory(await read<LocalFileViewDirectory>("local_files.view.fork", { view }), view); },
  });
}
