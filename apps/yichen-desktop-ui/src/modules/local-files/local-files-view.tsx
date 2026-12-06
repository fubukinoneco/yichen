import { ArchiveRestore, ArrowDownAZ, ArrowUp, Bookmark, BookmarkPlus, ChevronDown, ChevronLeft, ChevronRight, Download, Home, LayoutGrid, List, LoaderCircle, Maximize2, Network, PanelLeft, PanelRight, RefreshCw, Search, X } from "lucide-react";
import { Fragment, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type MouseEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import type { LocalFileEntryView, WorkspacePageDeclaration, WorkspaceTransferTaskView } from "../../../../../.tmp/yichen-contracts/index.js";
import { createNativeLocalFilesRuntime, createRemoteLocalFilesRuntime, type LocalFilesBrowsePort } from "../../platform/local-files-runtime.js";
import { RemoteMutationKeyLease } from "../../platform/remote-mutation-key-lease.js";
import { workspaceTransferRuntime } from "../../platform/workspace-transfer-runtime.js";
import { createNativeLocalFilesActionsRuntime } from "../../platform/local-files-actions-runtime.js";
import { releaseSystemFileReferences, selectSystemFiles } from "../../tools/system-file-picker.js";
import { byteSize, transferErrorText } from "../../components/transfers/transfer-center-model.js";
import { LocalFilesController, localFilesRootAvailable, type LocalFilesBrowseState } from "./local-files-controller.js";
import { prepareFileAction, retainedLocalFilesActionsController, type LocalFileActionIntent } from "./local-files-actions-controller.js";
import { fileCommands, fileEffectText, fileErrorText, fileGridWindow, fileListShortcut, fileRowWindow, nativeFileTransferReadiness, type LocalFileCommand } from "./local-files-presentation.js";
import { fileCommandLabels, LocalFileNameEditor, LocalFilesToolbar } from "./local-files-toolbar.js";
import { ContextMenuLayer, type ContextMenuCommand, type ContextMenuState } from "../../ui/context-menu-layer.js";
import { LocalConfirmationLayer } from "../../ui/confirmation-layer.js";
import { LocalFilesDirectoryAuthorization } from "./local-files-directory-authorization.js";
import type { OpenLocalFileMedia } from "../../platform/local-file-media.js";
import { localFileMediaCandidates, localFileMediaSeed, type LocalFileMediaCandidate } from "./local-file-media-launch.js";
import { scopedLocalFilesCutReference, type LocalFilesCutReference } from "./local-files-cut-reference.js";
import { currentFileDownload, downloadReplacementConfirmation, fileDownloadMenu,
  selectFileDownload, type LocalFileDownloadChoice } from "./local-files-download.js";
import "./local-files.css";
import "./local-files-explorer.css";
import { localFilesShortcutErrorText, type LocalFilesShortcutState, type LocalFilesWindowSession, type LocalFilesWindowSessions } from "./local-files-window-sessions.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import { createNativeLocalFilesRecycleRuntime } from "../../platform/local-files-recycle-runtime.js";
import { retainedLocalFilesRecycleController } from "./local-files-recycle-controller.js";
import { LocalFilesRecycle } from "./local-files-recycle.js";
import { retainedLocalFilesTransferReference, type FileTransferReferenceState } from "./local-files-transfer-reference.js";
import { WorkspaceItemIcon } from "../../components/workspace-item-icon.js";
import { localFileDisplay, localFilesDisplayEntries, type LocalFilesSort } from "./local-files-display.js";

const emptyShortcuts: LocalFilesShortcutState = { shortcuts: [], loading: false, busy: false, error: null };
const emptyTransferReference: FileTransferReferenceState = { pending: null, phase: "idle", confirmed: null, error: null };

export function localFilesSourceAvailable(workspace: WorkspacePageDeclaration): boolean {
  return workspace.kind === "local_personal" || workspace.kind === "server" && workspace.fixed_modules.some(module =>
    module.module_id === "server.local_files" && module.kind === "local_files" &&
    module.service_mode === "workspace_service" && module.availability === "available");
}

export function LocalFilesView({ workspace, personId, runtimeScope, displayClosed = false, onOpenTransfers, onOpenLocalFileMedia,
  windowSession, windowSessions, onExpand }: Readonly<{
  workspace: WorkspacePageDeclaration;
  personId: string | null;
  runtimeScope: string;
  displayClosed?: boolean;
  onOpenTransfers?: (() => void) | undefined;
  onOpenLocalFileMedia?: OpenLocalFileMedia | undefined;
  windowSession?: LocalFilesWindowSession | undefined;
  windowSessions?: LocalFilesWindowSessions | undefined;
  onExpand?: (() => void) | undefined;
}>) {
  const runtime = useMemo(() => windowSession?.runtime ?? (workspace.kind === "local_personal" ? createNativeLocalFilesRuntime() :
    workspace.kind === "server" ? createRemoteLocalFilesRuntime(workspace.workspace_id) : null
  ), [workspace.kind, workspace.workspace_id, runtimeScope, personId, windowSession]);
  if (displayClosed) return null;
  const source = workspace.kind === "local_personal" ? "native_owner" : "remote";
  return personId === null || !localFilesSourceAvailable(workspace) || runtime?.source !== source ?
    <section className="local-files"><header><h1>{workspace.kind === "local_personal" ? "本机文件" : "共享文件"}</h1><span>{workspace.display_name}</span></header>
      <p role="status">{personId === null ? "请先完成本机身份认证。" : "当前来源未开放文件浏览。"}</p></section> :
    <LocalFilesSource key={`${runtimeScope}:${personId}:${workspace.kind}:${workspace.workspace_id}`} workspace={workspace}
      personId={personId} runtime={runtime} onOpenTransfers={onOpenTransfers} onOpenLocalFileMedia={onOpenLocalFileMedia}
      windowSession={windowSession} windowSessions={windowSessions} onExpand={onExpand} />;
}

function LocalFilesTreeNode({ label, icon, depth, generation, current, disabled, onOpen, children }: Readonly<{
  label: string; icon: ReactNode; depth: number; generation: number;
  current?: boolean; disabled: boolean; onOpen: () => void; children?: ReactNode;
}>) {
  const [collapsedAt, setCollapsedAt] = useState<number | null>(null);
  const expanded = children != null && collapsedAt !== generation;
  const disclosure = `${expanded ? "收起" : "展开"} ${label}`;
  return <li>
    <div className="local-files__tree-row" style={{ paddingInlineStart: Math.min(depth, 6) * 10 }}>
      {children == null ? <span className="local-files__tree-spacer" aria-hidden="true" /> :
        <button type="button" className="local-files__tree-disclosure" title={disclosure} aria-label={disclosure}
          aria-expanded={expanded} onClick={() => setCollapsedAt(expanded ? generation : null)}>
          {expanded ? <ChevronDown size={15} /> : <ChevronRight size={15} />}</button>}
      <button type="button" className="local-files__tree-label" title={label} aria-current={current ? "location" : undefined}
        disabled={disabled} onClick={onOpen}>{icon}<span>{label}</span></button>
    </div>
    {expanded ? <ul className="local-files__tree">{children}</ul> : null}
  </li>;
}

const TREE_FOLDER_BATCH = 64;

function LocalFilesTreeFolders({ controller, folders, depth, generation, busy, open }: Readonly<{
  controller: LocalFilesController; folders: ReadonlyArray<LocalFileEntryView>; depth: number; generation: number;
  busy: boolean; open: (work: () => Promise<void>) => void;
}>) {
  const [batch, setBatch] = useState(0);
  const batchCount = Math.ceil(folders.length / TREE_FOLDER_BATCH);
  const current = Math.min(batch, batchCount - 1);
  return <>
    {folders.slice(current * TREE_FOLDER_BATCH, (current + 1) * TREE_FOLDER_BATCH).map(folder => (
      <LocalFilesTreeNode key={folder.entry_ref} depth={depth} generation={generation} label={folder.display_name}
        icon={<WorkspaceItemIcon kind="folder" size={18} />}
        disabled={busy || !controller.entryFor(folder.entry_ref)?.allowed_actions.includes("list")}
        onOpen={() => open(() => controller.navigate(folder))} />
    ))}
    {batchCount > 1 ? <li className="local-files__tree-paging">
      <button type="button" title="上一批文件夹" aria-label="上一批文件夹" disabled={current === 0}
        onClick={() => setBatch(current - 1)}><ChevronLeft size={15} /></button>
      <span>{current + 1} / {batchCount}</span>
      <button type="button" title="下一批文件夹" aria-label="下一批文件夹" disabled={current + 1 === batchCount}
        onClick={() => setBatch(current + 1)}><ChevronRight size={15} /></button>
    </li> : null}
  </>;
}

function LocalFilesNativeNavigation({ state, controller, busy, closing, open }: Readonly<{
  state: LocalFilesBrowseState; controller: LocalFilesController; busy: boolean; closing: boolean;
  open: (work: () => Promise<void>) => void;
}>) {
  const { navigationRoots, driveKey, directory, page, trail, generation, locationKind, error } = state;
  const folders = useMemo(() => page?.entries.filter(entry => entry.kind === "directory" && entry.allowed_actions.includes("list")) ?? [], [page]);
  // Only the current lease has live child selectors. Earlier trail nodes
  // navigate with native parent, never by reopening their old labels or refs.
  const showTrail = error === null && directory !== null && page?.directory_ref === directory.entry_ref;
  let branch: ReactNode = showTrail && folders.length > 0 ? <LocalFilesTreeFolders key={directory.entry_ref}
    controller={controller} folders={folders} depth={trail.length + 1} generation={generation} busy={busy} open={open} /> : null;
  if (showTrail) for (let index = trail.length - 1; index > 0; index--) {
    const entry = trail[index]!;
    branch = <LocalFilesTreeNode key={entry.entry_ref} depth={index + 1} generation={generation} label={entry.display_name}
      icon={<WorkspaceItemIcon kind="folder" size={18} />} current={index === trail.length - 1} disabled={busy}
      onOpen={() => open(() => controller.openAncestor(index))}>{branch}</LocalFilesTreeNode>;
  }
  return <ul className="local-files__tree" aria-label="目录导航">
    <LocalFilesTreeNode label="此电脑" icon={<Home size={18} />} depth={0} generation={generation} disabled={closing}
      current={locationKind === "roots" && error === null} onOpen={() => open(() => controller.home())}>
      {navigationRoots.length === 0 ? null : navigationRoots.map(root => (
        <LocalFilesTreeNode key={root.key} label={root.displayName} depth={1} generation={generation}
          icon={root.kind === "connected_network" ? <Network size={18} /> : <WorkspaceItemIcon kind="drive" size={18} />}
          current={showTrail && root.key === driveKey && trail.length === 1} disabled={busy || !localFilesRootAvailable(root)}
          onOpen={() => open(() => controller.openNativeDrive(root.key))}>{showTrail && root.key === driveKey ? branch : null}</LocalFilesTreeNode>
      ))}
    </LocalFilesTreeNode>
  </ul>;
}

function LocalFilesSource({ workspace, personId, runtime, onOpenTransfers, onOpenLocalFileMedia, windowSession, windowSessions, onExpand }: Readonly<{
  workspace: WorkspacePageDeclaration;
  personId: string;
  runtime: LocalFilesBrowsePort;
  onOpenTransfers?: (() => void) | undefined;
  onOpenLocalFileMedia?: OpenLocalFileMedia | undefined;
  windowSession?: LocalFilesWindowSession | undefined;
  windowSessions?: LocalFilesWindowSessions | undefined;
  onExpand?: (() => void) | undefined;
}>) {
  const nativeScope = JSON.stringify([runtime.source, personId, workspace.workspace_id]);
  const remoteActions = runtime.actions?.() ?? null;
  const cutScope = runtime.source === "native_owner" ? nativeScope : remoteActions?.contextKey ?? null;
  const cutAccess = useMemo(() => {
    if (cutScope === null) return { reference: null, error: null };
    try { return { reference: scopedLocalFilesCutReference(cutScope), error: null }; }
    catch (error) { return { reference: null, error }; }
  }, [cutScope]);
  const controller = useMemo(() => windowSession?.controller ?? new LocalFilesController(runtime, cutAccess.reference ?? undefined),
    [runtime, cutAccess.reference, windowSession]);
  const shortcutSnapshot = useCallback(() => windowSessions?.shortcutSnapshot() ?? emptyShortcuts, [windowSessions]);
  const shortcutSubscribe = useCallback((listener: () => void) => windowSessions?.subscribe(listener) ?? (() => {}), [windowSessions]);
  const shortcuts = useSyncExternalStore(shortcutSubscribe, shortcutSnapshot, shortcutSnapshot);
  const sessionSnapshot = useCallback(() => windowSessions?.snapshot() ?? 0, [windowSessions]);
  useSyncExternalStore(shortcutSubscribe, sessionSnapshot, sessionSnapshot);
  const closeState = windowSession === undefined ? undefined : windowSessions?.closeState(windowSession.windowId);
  const shortcutSaveKey = useRef(new RemoteMutationKeyLease());
  const cutSnapshot = useCallback(() => cutAccess.reference?.snapshot() ?? null, [cutAccess.reference]);
  const cutSubscribe = useCallback((listener: () => void) => cutAccess.reference?.subscribe(listener) ?? (() => {}), [cutAccess.reference]);
  const cut = useSyncExternalStore(cutSubscribe, cutSnapshot, cutSnapshot);
  const actionsRuntime = useMemo(() => runtime.source === "native_owner" ? createNativeLocalFilesActionsRuntime() : null, [runtime]);
  const recycleAccess = useMemo(() => {
    if (runtime.source !== "native_owner") return { controller: null, error: null };
    try { return { controller: retainedLocalFilesRecycleController(`${nativeScope}:recycle`, createNativeLocalFilesRecycleRuntime()), error: null }; }
    catch (error) { return { controller: null, error }; }
  }, [runtime.source, nativeScope]);
  const [recycleOpen, setRecycleOpen] = useState(false);
  const state = useSyncExternalStore(controller.subscribe, controller.snapshot, controller.snapshot);
  const pendingShortcut = controller.pendingShortcut();
  const actionScope = remoteActions?.contextKey ?? nativeScope;
  const actionAccess = useMemo(() => {
    const port = actionsRuntime ?? remoteActions;
    if (port === null) return { controller: null, error: null };
    try { return { controller: retainedLocalFilesActionsController(actionScope, port), error: null }; }
    catch (error) { return { controller: null, error }; }
  }, [actionsRuntime, remoteActions, actionScope]);
  const transferAccess = useMemo(() => {
    if (actionsRuntime === null && remoteActions === null) return { controller: null, error: null };
    try { return { controller: retainedLocalFilesTransferReference(actionScope, workspace.workspace_id, workspaceTransferRuntime), error: null }; }
    catch (error) { return { controller: null, error }; }
  }, [actionsRuntime, remoteActions, actionScope, workspace.workspace_id]);
  const transferSnapshot = useCallback(() => transferAccess.controller?.snapshot() ?? emptyTransferReference, [transferAccess.controller]);
  const transferSubscribe = useCallback((listener: () => void) => transferAccess.controller?.subscribe(listener) ?? (() => {}), [transferAccess.controller]);
  const transferState = useSyncExternalStore(transferSubscribe, transferSnapshot, transferSnapshot);
  const { roots, rootsAfter, navigationRoots, locationKind, directory, page, phase, error, trail, presentation } = state;
  const [notice, setNotice] = useState<string | null>(null);
  const unconfirmedOperation = transferState.pending?.operationId ?? null;
  const [selectingTransfer, setTransferBusy] = useState(false);
  const transferBusy = selectingTransfer || transferState.phase !== "idle" || transferAccess.controller === null;
  const transferActive = useRef(false);
  const [replacement, setReplacement] = useState<ReturnType<typeof downloadReplacementConfirmation> | null>(null);
  const replacementDecision = useRef<((confirmed: boolean) => void) | null>(null);
  const mediaLaunchActive = useRef(false);
  const commandAdmission = useRef(false);
  const [mediaLaunchBusy, setMediaLaunchBusy] = useState(false);
  const mounted = useRef(false);
  const settleReplacement = useCallback((confirmed: boolean) => {
    const resolve = replacementDecision.current;
    replacementDecision.current = null;
    if (mounted.current) setReplacement(null);
    resolve?.(confirmed);
  }, []);
  const [nameEditor, setNameEditor] = useState<Readonly<{ kind: "create_file" | "mkdir" | "rename"; entryRef: string | null; generation: number; initialName: string }> | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<LocalFileEntryView | null>(null);
  const [authorizationTarget, setAuthorizationTarget] = useState<LocalFileEntryView | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const closeContextMenu = useCallback(() => setContextMenu(null), []);
  const scroll = useRef<HTMLDivElement>(null);
  const surface = useRef<HTMLElement>(null);
  const [viewport, setViewport] = useState({ width: 640, height: 600, surfaceWidth: 1200 });
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<LocalFilesSort>("name");
  const [descending, setDescending] = useState(false);
  const [navigationOpen, setNavigationOpen] = useState(false);
  const [navigationCollapsed, setNavigationCollapsed] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const navigationAdmission = useRef<Readonly<{ owner: LocalFilesController; token: symbol }> | null>(null);
  const displayedController = useRef(controller);
  displayedController.current = controller;
  const remote = runtime.source === "remote";
  const busy = phase !== "idle" || closeState?.closing === true;
  const atRoots = locationKind === "roots" && error === null;
  const selected = state.selectedRef === null ? null : controller.entryFor(state.selectedRef);
  const mediaCandidates = (item: LocalFileEntryView | null) => localFileMediaCandidates(item, workspace,
    runtime.source === "native_owner" && onOpenLocalFileMedia !== undefined);
  const selectedMedia = mediaCandidates(selected)[0];
  const location = trail.length > 0 ? trail.map(entry => entry.display_name).join(" / ") : error !== null ? "位置不可用" :
    locationKind === "directory" ? "正在读取位置" : remote ? "共享入口" : "此电脑";
  const displayEntries = useMemo(() => localFilesDisplayEntries(page?.entries ?? [], query, sort, descending), [page?.entries, query, sort, descending]);
  const rowWindow = fileRowWindow(displayEntries.length, state.scrollTop);
  const gridWindow = fileGridWindow(displayEntries.length, state.scrollTop, viewport.width, viewport.height);
  const entryWindow = presentation === "grid" ? gridWindow : rowWindow;
  const visibleEntries = displayEntries.slice(entryWindow.start, entryWindow.end);
  const visibleRefsKey = visibleEntries.map(entry => entry.entry_ref).join("|");
  const narrow = viewport.surfaceWidth <= 700;
  const closeNavigation = () => { setNavigationOpen(false); if (!narrow) setNavigationCollapsed(true); };
  const toggleNavigation = () => { if (narrow) { setNavigationOpen(value => !value); setDetailsOpen(false); } else setNavigationCollapsed(value => !value); };
  function openLocation(work: () => Promise<void>) { setNavigationOpen(false); void work(); }
  async function enterRemoteNavigationRoot(key: string) {
    if (busy || navigationAdmission.current?.owner === controller) return;
    const token = Symbol("root-navigation");
    navigationAdmission.current = { owner: controller, token }; setNavigationOpen(false);
    try {
      const expectedGeneration = controller.snapshot().generation + 1;
      await controller.home();
      const current = controller.snapshot();
      if (!mounted.current || displayedController.current !== controller || current.generation !== expectedGeneration || current.directory !== null || current.phase !== "idle" || current.error !== null) return;
      const root = current.roots.find(candidate => candidate.key === key);
      if (root === undefined) { setNotice("当前入口列表已更新，请重新选择入口。"); return; }
      if (!localFilesRootAvailable(root)) { setNotice("当前入口不可用。"); return; }
      await controller.enter(root);
    } finally { if (navigationAdmission.current?.token === token) navigationAdmission.current = null; }
  }
  function commandsFor(current: LocalFilesBrowseState, item: LocalFileEntryView | null) {
    const source = cutAccess.reference?.snapshot() ?? null;
    const qualified = current.generation === controller.snapshot().generation ? controller.operationSnapshot() : current;
    const ref = item === null ? null : controller.displayRef(item);
    if (ref !== null && controller.isDenied(ref)) return [];
    return fileCommands(qualified.directory, item, runtime.source, actionAccess.controller !== null, {
      cut: ref !== null && controller.canCut(ref),
      paste: source !== null && prepareFileAction(qualified, { kind: "move", source }) !== null,
      cancel: source !== null,
    }, nativeFileTransferReadiness(current.resolvedRoot, controller.hasCurrentDirectoryView()));
  }

  useEffect(() => {
    mounted.current = true;
    if (windowSession === undefined) void controller.start(); else void windowSession.start();
    void windowSessions?.loadShortcuts();
    return () => { mounted.current = false; settleReplacement(false); if (windowSession === undefined) controller.dispose(); };
  }, [controller, settleReplacement, windowSession, windowSessions]);
  useLayoutEffect(() => {
    if (scroll.current) scroll.current.scrollTop = controller.snapshot().scrollTop;
  }, [controller, directory?.entry_ref, presentation, query, sort, descending]);
  useLayoutEffect(() => {
    const element = scroll.current;
    if (element === null) return;
    const measure = () => setViewport(previous => previous.width === element.clientWidth && previous.height === element.clientHeight && previous.surfaceWidth === surface.current?.clientWidth
      ? previous : { width: element.clientWidth, height: element.clientHeight, surfaceWidth: surface.current?.clientWidth ?? element.clientWidth });
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    if (surface.current) observer.observe(surface.current);
    return () => observer.disconnect();
  }, [atRoots, error === null, directory !== null, presentation]);
  useLayoutEffect(() => { setNavigationOpen(false); setQuery(""); }, [controller]);
  useEffect(() => { setQuery(""); }, [directory?.entry_ref]);
  useEffect(() => {
    void controller.qualifyVisible(visibleEntries.map(entry => entry.entry_ref));
  }, [controller, state.generation, state.selectedRef, phase, entryWindow.start, entryWindow.end, visibleRefsKey]);
  useEffect(() => {
    if (!remote || phase !== "idle" || error !== null || state.enumerationIssue !== null) return;
    const element = scroll.current;
    if (directory === null ? rootsAfter !== null && element !== null && element.scrollHeight <= element.clientHeight + 96
      : page?.next_cursor != null && entryWindow.end >= page.entries.length) void controller.more();
  }, [controller, remote, phase, error, state.enumerationIssue, directory, rootsAfter, roots.length, page, entryWindow.end, viewport]);
  useEffect(() => { setNameEditor(null); setDeleteTarget(null); setAuthorizationTarget(null); setContextMenu(null); settleReplacement(false); }, [state.generation, settleReplacement]);

  async function transfer(target: LocalFileEntryView | null, choice: LocalFileDownloadChoice = "create_new") {
    const association = transferAccess.controller;
    if (association === null || busy || error !== null || transferBusy || transferActive.current || unconfirmedOperation !== null || directory === null) return;
    const targetRef = target === null ? null : controller.displayRef(target);
    if (target !== null && targetRef === null || !commandsFor(controller.snapshot(), target).includes(target === null ? "upload" : "download")) return;
    transferActive.current = true;
    setTransferBusy(true);
    const generation = controller.snapshot().generation;
    const operationId = new RemoteMutationKeyLease().keyFor("file-transfer");
    let itemRef: string | null = null;
    let submitted = false;
    try {
      let task: WorkspaceTransferTaskView | null;
      if (target === null) {
        const selected = await selectSystemFiles({ request_id: operationId, purpose: "local_files.upload", mode: "files",
          multiple: false, recursive: false, filters: [], title: "选择要上传的文件" });
        const item = selected.items[0];
        itemRef = item?.item_ref ?? null;
        if (selected.status !== "selected" || item === undefined || !mounted.current || controller.snapshot().generation !== generation ||
          !commandsFor(controller.snapshot(), null).includes("upload")) return;
        setNotice(null);
        const current = await controller.qualifyForOperation();
        if (current === null || current.directory === null || !mounted.current || current.generation !== generation ||
          !commandsFor(current, null).includes("upload")) return;
        const parentRef = current.directory.entry_ref;
        task = await association.submit("upload", operationId, () => {
          submitted = true;
          return workspaceTransferRuntime.upload({ workspace_id: workspace.workspace_id,
            operation_id: operationId, picker_item_ref: item.item_ref, parent_ref: parentRef, name: item.display_name });
        });
      } else {
        task = await selectFileDownload(workspace.workspace_id, operationId, target, choice, {
          select: selectSystemFiles, release: releaseSystemFileReferences,
          isCurrent: () => mounted.current && controller.snapshot().generation === generation &&
            controller.displayRef(target) === targetRef && controller.snapshot().error === null,
          confirmReplacement: (sourceName, targetName) => new Promise<boolean>(resolve => {
            replacementDecision.current = resolve;
            setReplacement(downloadReplacementConfirmation(sourceName, targetName));
          }),
          submit: async request => {
            const current = await controller.qualifyForOperation(targetRef);
            const entry = targetRef === null ? null : controller.entryFor(targetRef);
            const download = current === null || entry === null ? null : currentFileDownload(current, entry);
            if (current === null || entry === null || !mounted.current || current.generation !== generation ||
              download === null || !commandsFor(current, entry).includes("download")) {
              throw new DesktopRuntimeError("local_files.stale_reference", "local-files");
            }
            setNotice(null);
            return association.submit("download", operationId, () => {
              submitted = true;
              return workspaceTransferRuntime.download({ ...request, entry_ref: entry.entry_ref, expected_revision: entry.revision,
                expected_total_bytes: download.byte_length });
            });
          },
        });
      }
      if (mounted.current && task !== null) setNotice(task.task.state === "completed" ? "传输已完成。" : "已加入下载中心。");
    } catch (cause) {
      if (mounted.current) setNotice(submitted
        ? `${transferErrorText(cause, "受理结果尚未确认。")} 请保留原操作编号核对任务，不要重复提交。`
        : association.snapshot().error !== null ? "无法保存原操作记录，尚未提交传输。请检查本机存储后重试。"
          : transferErrorText(cause, "所选文件或文件夹无法作为传输目标，请重新选择。"));
    } finally {
      // Durable transfers, not picker references or mounted views, own accepted work.
      if (itemRef !== null) void releaseSystemFileReferences([itemRef]).catch(() => {});
      transferActive.current = false;
      if (mounted.current) setTransferBusy(false);
    }
  }

  function showDownloadOptions(event: MouseEvent<HTMLButtonElement>) {
    if (selected === null || !commandsFor(controller.snapshot(), selected).includes("download") || transferBusy ||
      unconfirmedOperation !== null || busy || error !== null) return;
    const bounds = event.currentTarget.getBoundingClientRect();
    setContextMenu({ x: Math.max(8, Math.min(bounds.left, window.innerWidth - 240)),
      y: Math.max(8, Math.min(bounds.bottom, window.innerHeight - 84)), label: `下载 ${selected.display_name}`,
      commands: fileDownloadMenu(choice => { void transfer(selected, choice); }) });
  }

  async function openFile(entryRef: string, kind?: LocalFileMediaCandidate["kind"]) {
    if (onOpenLocalFileMedia === undefined || runtime.source !== "native_owner" || mediaLaunchActive.current) return;
    mediaLaunchActive.current = true;
    setMediaLaunchBusy(true);
    setNotice(null);
    try {
      const selection = await controller.captureCurrentFile(entryRef);
      const candidate = mediaCandidates(selection?.entry ?? null).find(value => kind === undefined || value.kind === kind);
      if (selection === null || candidate === undefined || !mounted.current) return;
      await onOpenLocalFileMedia(localFileMediaSeed(selection, candidate));
    } catch (cause) {
      if (mounted.current) setNotice(transferErrorText(cause, "未能打开文件，请刷新后重新选择。"));
    } finally {
      mediaLaunchActive.current = false;
      if (mounted.current) setMediaLaunchBusy(false);
    }
  }

  async function startCommand(command: LocalFileCommand) {
    if (command === "cancel_cut") { cutAccess.reference?.clear(); return; }
    const initial = controller.snapshot();
    if (commandAdmission.current || initial.phase !== "idle" || initial.error !== null || initial.directory === null) return;
    const existing = actionAccess.controller?.snapshot();
    if (transferBusy || mediaLaunchBusy || unconfirmedOperation !== null || existing !== undefined && (existing.pending !== null || existing.phase !== "idle")) return;
    commandAdmission.current = true;
    try {
      const selectedCommand = ["rename", "delete", "cut", "download", "authorization"].includes(command);
      const current = await controller.qualifyForOperation(selectedCommand ? initial.selectedRef : null);
      if (current === null || !mounted.current || controller.snapshot().generation !== initial.generation) return;
      const item = initial.selectedRef === null ? null : controller.entryFor(initial.selectedRef);
      if (current.phase !== "idle" || current.error !== null || current.directory === null) return;
      const actionState = actionAccess.controller?.snapshot();
      if (actionState !== undefined && (actionState.pending !== null || actionState.phase !== "idle")) return;
      if (!commandsFor(current, item).includes(command)) return;
      if (command === "upload") { void transfer(null); return; }
      if (command === "download") { if (item !== null) void transfer(item); return; }
      if (command === "authorization") { setAuthorizationTarget(item ?? current.directory); return; }
      if (command === "delete") { setDeleteTarget(item); return; }
      if (command === "cut") { if (initial.selectedRef !== null) void controller.cut(initial.selectedRef); return; }
      if (command === "paste") {
        const selection = cutAccess.reference?.snapshot();
        const actions = actionAccess.controller;
        if (selection === null || selection === undefined || actions === null) return;
        const source = await controller.qualifyCutSource(selection);
        if (!mounted.current || !controller.hasCurrentDirectoryView() || controller.snapshot().generation !== current.generation || cutAccess.reference?.snapshot() !== selection) return;
        const submitting = actions.submit(current, { kind: "move", source });
        const operationId = actions.snapshot().pending?.operationId;
        if (operationId !== undefined) cutAccess.reference?.associate(selection, operationId);
        void submitting.then(applied => { if (applied) void controller.refresh(); });
        return;
      }
      setNameEditor({ kind: command, entryRef: command === "rename" ? initial.selectedRef : null,
        generation: current.generation, initialName: command === "rename" ? item?.display_name ?? "" : "" });
    } catch (cause) {
      if (mounted.current) setNotice(fileErrorText(cause));
    } finally { commandAdmission.current = false; }
  }

  function showContextMenu(event: MouseEvent, item: LocalFileEntryView | null) {
    event.preventDefault();
    event.stopPropagation();
    if (busy || error !== null || transferBusy || mediaLaunchBusy || unconfirmedOperation !== null ||
      actionAccess.controller !== null && (actionAccess.controller.snapshot().phase !== "idle" || actionAccess.controller.snapshot().pending !== null)) return;
    const ref = item === null ? null : controller.displayRef(item);
    controller.select(ref);
    const commands = commandsFor(controller.snapshot(), item);
    const opens = mediaCandidates(item);
    if (commands.length === 0 && opens.length === 0) return;
    const menuCommands = [...opens.map(candidate => ({ commandId: `open:${candidate.kind}`, label: `用${candidate.displayName}打开`,
        run: () => { if (ref !== null) void openFile(ref, candidate.kind); } })),
        ...commands.flatMap<ContextMenuCommand>(command => command === "download" && item !== null
          ? fileDownloadMenu(choice => { void transfer(item, choice); })
          : [{ commandId: command, label: fileCommandLabels[command], tone: command === "delete" ? "danger" as const : "default" as const,
            run: () => startCommand(command) }])];
    setContextMenu({ x: Math.max(8, Math.min(event.clientX, window.innerWidth - 240)),
      y: Math.max(8, Math.min(event.clientY, window.innerHeight - menuCommands.length * 32 - 20)), label: item?.display_name ?? location,
      commands: menuCommands });
  }

  return <section ref={surface} className="local-files" aria-busy={busy} data-presentation={presentation}>
    <header><WorkspaceItemIcon kind="folder" size={20} /><h1>{remote ? "共享文件" : "本机文件"}</h1><span title={workspace.display_name}>{workspace.display_name}</span></header>
    <LocalFilesActions controller={actionAccess.controller} browse={controller}
      commands={commandsFor(state, selected)} cutReference={cutAccess.reference}
      transferBusy={closeState?.closing === true || transferBusy || mediaLaunchBusy || unconfirmedOperation !== null} location={location}
      onOpenFile={state.selectedRef === null || selectedMedia === undefined ? undefined : () => { void openFile(state.selectedRef!, selectedMedia.kind); }}
      openFileLabel={selectedMedia === undefined ? undefined : `用${selectedMedia.displayName}打开`}
      onDownloadOptions={commandsFor(state, selected).includes("download") ? showDownloadOptions : undefined}
      nameEditor={nameEditor} onCloseName={() => setNameEditor(null)} onCommand={startCommand}
      deleteTarget={deleteTarget} onCloseDelete={() => setDeleteTarget(null)} navigation={<>
        <button type="button" title="位置导航" aria-label="位置导航" aria-expanded={narrow ? navigationOpen : !navigationCollapsed}
          onClick={toggleNavigation}><PanelLeft size={17} /></button>
        <button type="button" title={remote ? "共享入口" : "此电脑"} aria-label={remote ? "共享入口" : "此电脑"}
          disabled={closeState?.closing === true}
          onClick={() => void controller.home()}><Home size={17} /></button>
        <button type="button" title="刷新" aria-label="刷新" disabled={busy || locationKind === "directory" && directory === null}
          onClick={() => void controller.refresh()}><RefreshCw size={17} /></button>
        <button type="button" title="上级目录" aria-label="上级目录" disabled={busy || trail.length < 2}
          onClick={() => void controller.parent()}><ArrowUp size={17} /></button>
      </>} more={<>
        {recycleAccess.controller === null ? null : <button type="button" title="应用回收区" aria-label="应用回收区"
          disabled={closeState?.closing === true} onClick={() => setRecycleOpen(true)}><ArchiveRestore size={17} /><span>应用回收区</span></button>}
        {windowSessions === undefined || windowSession === undefined ? null : <button type="button"
          title={pendingShortcut !== null ? "查询原快捷路径" : shortcuts.shortcuts.length >= 5 ? "快捷路径已达 5 条上限" : "保存当前目录为快捷路径"}
          aria-label={pendingShortcut !== null ? "查询原快捷路径" : "保存当前目录为快捷路径"} disabled={busy || shortcuts.loading || shortcuts.busy ||
            pendingShortcut === null && (error !== null || directory === null || shortcuts.shortcuts.length >= 5)}
          onClick={() => {
            if (pendingShortcut !== null) void windowSessions.saveShortcut(windowSession.windowId, pendingShortcut.operationId, pendingShortcut.displayName);
            else if (directory !== null) void windowSessions.saveShortcut(windowSession.windowId,
              shortcutSaveKey.current.keyFor(JSON.stringify([directory.entry_ref, directory.revision])), directory.display_name);
          }}>{pendingShortcut === null ? <BookmarkPlus size={17} /> : <RefreshCw size={17} />}<span>{pendingShortcut === null ? "保存快捷路径" : "查询原快捷路径"}</span></button>}
        {onExpand === undefined ? null : <button type="button" title="放大为全窗口页面" aria-label="放大为全窗口页面"
          disabled={closeState?.closing === true || transferBusy || mediaLaunchBusy || unconfirmedOperation !== null} onClick={onExpand}><Maximize2 size={17} /><span>放大为全窗口页面</span></button>}
      </>} toolbarLocation={<div className="local-files__location" aria-label="当前位置"><WorkspaceItemIcon kind="folder" size={18} />
        <span title={location}>{trail.length === 0 ? location : trail.map((entry, index) => <Fragment key={`${index}:${entry.display_name}`}>
          {index > 0 ? <ChevronRight size={13} aria-hidden="true" /> : null}<span>{entry.display_name}</span></Fragment>)}</span>
        {busy || state.enumerating ? <LoaderCircle size={15} className="local-files__loading" aria-label="正在读取目录" /> : null}</div>}
      search={<label className="local-files__search"><Search size={16} aria-hidden="true" /><input type="search" value={query}
        aria-label="筛选当前列表" placeholder="筛选当前列表" disabled={directory === null} onChange={event => {
          controller.select(null); controller.setScrollTop(0); setQuery(event.currentTarget.value);
        }} /></label>}
      presentation={<><details className="local-files__menu local-files__sort"><summary title="当前列表排序" aria-label="当前列表排序"><ArrowDownAZ size={17} /><span>排序</span></summary>
        <div className="local-files__popup"><label>依据<select aria-label="当前列表排序依据" value={sort} onChange={event => { controller.setScrollTop(0); setSort(event.currentTarget.value as LocalFilesSort); }}>
          <option value="name">名称</option><option value="type">类型</option><option value="size">大小</option></select></label>
          <label>顺序<select aria-label="当前列表排序方向" value={descending ? "desc" : "asc"} onChange={event => { controller.setScrollTop(0); setDescending(event.currentTarget.value === "desc"); }}>
            <option value="asc">升序</option><option value="desc">降序</option></select></label></div></details>
        <button type="button" title={presentation === "list" ? "网格视图" : "列表视图"} aria-label={presentation === "list" ? "网格视图" : "列表视图"}
          disabled={closeState?.closing === true} onClick={() => controller.setPresentation(presentation === "list" ? "grid" : "list")}>{presentation === "list" ? <LayoutGrid size={17} /> : <List size={17} />}</button>
        <button type="button" title="详情" aria-label="详情" aria-expanded={detailsOpen} onClick={() => { setDetailsOpen(value => !value); setNavigationOpen(false); }}><PanelRight size={17} /></button></>} />
    <div className="local-files__feedback">
    {error !== null ? <p className="surface-error" role="alert">{error instanceof DesktopRuntimeError && error.code === "local_files.limit_exceeded" &&
      directory === null && windowSession !== undefined ? (remote ? "同一服务器成员最多打开 3 个文件窗口，请关闭一个窗口后重试。" :
      "本机最多打开 5 个文件窗口，请关闭一个窗口后重试。") : windowSession?.initialShortcutId !== undefined ? localFilesShortcutErrorText(error) : fileErrorText(error)}</p> : null}
    {shortcuts.error === null ? null : <p className="surface-error" role="alert">{localFilesShortcutErrorText(shortcuts.error)}</p>}
    {pendingShortcut === null ? null : <p className="local-files__notice" role="status">快捷路径保存待核对：{pendingShortcut.displayName} · 原操作编号：<code>{pendingShortcut.operationId}</code></p>}
    {closeState?.error == null ? null : <p className="surface-error" role="alert">关闭文件窗口未完成，请重试关闭。{fileErrorText(closeState.error)}</p>}
    {actionAccess.error !== null ? <p className="surface-error" role="alert">{fileErrorText(actionAccess.error)}</p> : null}
    {cutAccess.error === null ? null : <p className="surface-error" role="alert">{fileErrorText(cutAccess.error)}</p>}
    {recycleAccess.error === null ? null : <p className="surface-error" role="alert">{fileErrorText(recycleAccess.error)}</p>}
    {state.notice === null ? null : <p className="local-files__notice" role="status">{state.notice}</p>}
    {state.enumerationIssue === null ? null : <p className="local-files__notice" role="alert">{fileErrorText(state.enumerationIssue)} 已保留已读取内容，目录尚未完整读取。</p>}
    {cut === null ? null : <p className="local-files__notice" role="status">待移动：{cut.entry.display_name}</p>}
    {notice ? <p className="local-files__notice" role="status">{notice}</p> : null}
    {transferAccess.error !== null || transferState.error !== null ? <p className="local-files__notice" role="alert">
      {transferState.confirmed !== null ? "原任务已确认，待确认记录暂未清除。" : transferState.pending !== null
        ? "原任务状态暂未确认，请查询原任务；不要重复提交。" : "原操作记录暂不可用，未提交新的传输。"}</p> : null}
    {unconfirmedOperation !== null ? <p className="local-files__notice">{transferState.pending?.label} · 原操作编号：<code>{unconfirmedOperation}</code>
      <button type="button" className="local-files__queue" disabled={busy || error !== null || transferBusy}
        onClick={() => { void transferAccess.controller?.recover(); }}><RefreshCw size={15} />查询原任务</button></p> : null}
    {(notice || unconfirmedOperation !== null) && onOpenTransfers ? <button type="button" className="local-files__queue" onClick={onOpenTransfers}>
      <Download size={15} />上传与下载</button> : null}
    </div>
    <div className="local-files__workspace" data-navigation-open={navigationOpen} data-navigation-collapsed={navigationCollapsed} data-details-open={detailsOpen}>
      <aside className="local-files__navigation" aria-label="位置导航" onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); closeNavigation(); } }}>
        <div className="local-files__panel-heading"><strong>位置</strong><button type="button" title="关闭位置导航" aria-label="关闭位置导航" onClick={closeNavigation}><X size={16} /></button></div>
        {remote ? <button type="button" aria-current={atRoots ? "location" : undefined} disabled={closeState?.closing === true}
          onClick={() => openLocation(() => controller.home())}><Home size={18} /><span>共享入口</span></button> :
          <LocalFilesNativeNavigation state={state} controller={controller} busy={busy} closing={closeState?.closing === true} open={openLocation} />}
        {shortcuts.shortcuts.length === 0 ? null : <><h2>快捷位置</h2>{shortcuts.shortcuts.map(shortcut => <button type="button" key={shortcut.shortcut_id} title={shortcut.display_name}
          disabled={busy} onClick={() => { setNavigationOpen(false); void controller.openShortcut(shortcut.shortcut_id); }}><WorkspaceItemIcon kind="folder" size={19} /><span>{shortcut.display_name}</span><Bookmark size={12} /></button>)}</>}
        {!remote || navigationRoots.length === 0 ? null : <><h2>位置</h2>{navigationRoots.map(root => <button type="button" key={root.key} title={root.displayName}
          disabled={busy} onClick={() => void enterRemoteNavigationRoot(root.key)}>
          {root.kind === "connected_network" ? <Network size={19} /> : <WorkspaceItemIcon kind="drive" size={19} />}<span>{root.displayName}</span></button>)}</>}
        {recycleAccess.controller === null ? null : <button type="button" disabled={closeState?.closing === true} onClick={() => { setNavigationOpen(false); setRecycleOpen(true); }}><ArchiveRestore size={18} /><span>应用回收区</span></button>}
      </aside>
      {navigationOpen && narrow ? <button type="button" className="local-files__panel-backdrop" aria-label="收起位置导航" onClick={() => setNavigationOpen(false)} /> : null}
      <main className="local-files__content">
    {error !== null ? null : atRoots ? <div className="local-files__roots" ref={scroll} onScroll={event => {
      if (remote && rootsAfter !== null && event.currentTarget.scrollTop + event.currentTarget.clientHeight >= event.currentTarget.scrollHeight - 96) void controller.more();
    }}>{roots.map(root => <button type="button" key={root.key}
      disabled={busy || !localFilesRootAvailable(root)} onClick={() => void controller.enter(root)}>
      {root.kind === "connected_network" ? <Network size={22} /> : <WorkspaceItemIcon kind="drive" size={22} />}<span>{root.displayName}</span>
      {!localFilesRootAvailable(root) ? <small>当前不可用</small> : null}</button>)}</div> : directory !== null ?
      <div className="local-files__scroll" ref={scroll} tabIndex={0} aria-label={presentation === "grid" ? "文件网格" : "文件列表"} onScroll={event => controller.setScrollTop(event.currentTarget.scrollTop)}
        onContextMenu={event => showContextMenu(event, null)} onKeyDown={event => {
          const target = event.target as Element;
          if (["ArrowUp", "ArrowDown"].includes(event.key) && !event.altKey && !event.shiftKey && !event.ctrlKey && !event.metaKey &&
            target.closest("input,textarea,select,button,[contenteditable=true]") === null && displayEntries.length > 0) {
            event.preventDefault();
            const current = displayEntries.findIndex(entry => entry.entry_ref === state.selectedRef);
            const nextIndex = Math.max(0, Math.min(displayEntries.length - 1, current + (event.key === "ArrowDown" ? 1 : -1)));
            const next = displayEntries[nextIndex]!; controller.select(next.entry_ref);
            const top = presentation === "list" ? nextIndex * 36 : Math.floor(nextIndex / gridWindow.columns) * 104;
            if (scroll.current && (top < scroll.current.scrollTop || top > scroll.current.scrollTop + scroll.current.clientHeight - 36)) scroll.current.scrollTop = top;
            requestAnimationFrame(() => { if (mounted.current) scroll.current?.querySelector<HTMLElement>(`[data-file-ref="${next.entry_ref}"]`)?.focus({ preventScroll: true }); });
            return;
          }
          const command = fileListShortcut(event.key, target.closest("input:not([type=checkbox]), textarea, select, [contenteditable]:not([contenteditable=false])") !== null,
            event.altKey || event.shiftKey || event.ctrlKey && event.metaKey, event.ctrlKey || event.metaKey);
          if (command !== null) { event.preventDefault(); void startCommand(command); }
        }}>
        {presentation === "grid" ? <div role="list" aria-label="当前目录">
          {gridWindow.before > 0 ? <div aria-hidden="true" style={{ height: gridWindow.before }} /> : null}
          <div className="local-files__grid" style={{ gridTemplateColumns: `repeat(${gridWindow.columns}, minmax(0, 1fr))` }}>
            {visibleEntries.map((display, index) => {
              const item = controller.entryFor(display.entry_ref) ?? display;
              return <article key={display.entry_ref} role="listitem" aria-posinset={gridWindow.start + index + 1} aria-setsize={displayEntries.length}
                tabIndex={busy ? -1 : 0} data-file-ref={display.entry_ref}
                className="local-files__tile" data-selected={state.selectedRef === display.entry_ref}
                onKeyDown={event => { if (event.key === " " && event.target === event.currentTarget) { event.preventDefault(); controller.select(display.entry_ref); } }}
                onClick={() => controller.select(display.entry_ref)} onContextMenu={event => showContextMenu(event, item)}>
                <WorkspaceItemIcon kind={localFileDisplay(item).kind} size={32} />
                {item.kind === "directory" ? <button className="local-files__tile-name" type="button" disabled={busy || !item.allowed_actions.includes("list")}
                  title={item.display_name} onClick={() => void controller.navigate(item)}>{item.display_name}</button> : mediaCandidates(item).length > 0 ?
                  <button className="local-files__tile-name" type="button" disabled={busy || mediaLaunchBusy} title={item.display_name}
                    onClick={() => void openFile(display.entry_ref)}>{item.display_name}</button> : <span className="local-files__tile-name" title={item.display_name}>{item.display_name}</span>}
                <small>{localFileDisplay(item).label}</small>
                {commandsFor(state, item).includes("download") ? <button type="button" className="local-files__tile-download" title="下载" aria-label={`下载 ${item.display_name}`}
                  disabled={busy || transferBusy || unconfirmedOperation !== null} onClick={() => void transfer(item)}><Download size={15} /></button> : null}
              </article>;
            })}</div>
          {gridWindow.after > 0 ? <div aria-hidden="true" style={{ height: gridWindow.after }} /> : null}
        </div> : <table aria-label="当前目录" aria-rowcount={displayEntries.length + 1}><thead><tr><th>名称</th><th className="local-files__type">类型</th><th className="local-files__size">大小</th><th><span className="visually-hidden">操作</span></th></tr></thead>
          <tbody>{rowWindow.before > 0 ? <tr aria-hidden="true" className="local-files__spacer"><td colSpan={4} style={{ height: rowWindow.before }} /></tr> : null}
            {visibleEntries.map((display, index) => { const item = controller.entryFor(display.entry_ref) ?? display; return <tr key={display.entry_ref} aria-rowindex={rowWindow.start + index + 2}
              tabIndex={busy ? -1 : 0} data-file-ref={display.entry_ref}
              aria-selected={state.selectedRef === display.entry_ref} onClick={() => controller.select(display.entry_ref)}
              onKeyDown={event => { if (event.key === " " && event.target === event.currentTarget) { event.preventDefault(); controller.select(display.entry_ref); } }}
              onContextMenu={event => { event.stopPropagation(); showContextMenu(event, item); }}><td><div className="local-files__name">
              <WorkspaceItemIcon kind={localFileDisplay(item).kind} size={21} />
              {item.kind === "directory" ? <button type="button" disabled={busy || !item.allowed_actions.includes("list")} title={item.display_name}
                onClick={() => void controller.navigate(item)}>{item.display_name}</button> : mediaCandidates(item).length > 0 ?
                <button type="button" disabled={busy || mediaLaunchBusy} title={item.display_name}
                  onClick={() => void openFile(display.entry_ref)}>{item.display_name}</button> : <span title={item.display_name}>{item.display_name}</span>}</div></td>
              <td className="local-files__type">{localFileDisplay(item).label}</td><td className="local-files__size">{item.byte_length === null ? "" : byteSize(item.byte_length)}</td><td>{commandsFor(state, item).includes("download") ?
                <button type="button" title="下载" aria-label={`下载 ${item.display_name}`} disabled={busy || transferBusy || unconfirmedOperation !== null}
                  onClick={() => void transfer(item)}><Download size={16} /></button> : null}</td></tr>; })}
            {rowWindow.after > 0 ? <tr aria-hidden="true" className="local-files__spacer"><td colSpan={4} style={{ height: rowWindow.after }} /></tr> : null}
          </tbody></table>}</div> : null}
    {!busy && !state.enumerating && state.enumerationIssue === null && error === null && (atRoots ? roots.length === 0 : page?.entries.length === 0) ?
      <p className="local-files__empty">{atRoots ? "当前没有可访问的入口。" : "此目录为空。"}</p> : null}
      {error === null && directory !== null && query !== "" && displayEntries.length === 0 ? <p className="local-files__empty" role="status">当前列表没有匹配项目。</p> : null}
      {remote && directory !== null && page?.next_cursor != null ? <button className="local-files__load-more" type="button" disabled={busy} onClick={() => void controller.more()}>读取下一批</button> : null}
      </main>
      {detailsOpen ? <aside className="local-files__details" aria-label="文件详情" onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); setDetailsOpen(false); } }}>
        <div className="local-files__panel-heading"><strong>详情</strong><button type="button" title="关闭详情" aria-label="关闭详情" onClick={() => setDetailsOpen(false)}><X size={16} /></button></div>
        {selected === null ? <p className="local-files__empty">未选择项目</p> : <><WorkspaceItemIcon kind={localFileDisplay(selected).kind} size={52} />
          <h2>{selected.display_name}</h2><dl><dt>类型</dt><dd>{localFileDisplay(selected).label}</dd><dt>位置</dt><dd>{location}</dd>
            {selected.byte_length === null ? null : <><dt>大小</dt><dd>{byteSize(selected.byte_length)}</dd></>}</dl></>}
      </aside> : null}
    </div>
    <footer className="local-files__status"><span>{error !== null ? "未能读取位置" : busy ? "正在读取位置" : atRoots ? `${roots.length} 个入口` : state.enumerating ? `已显示 ${page?.entries.length ?? 0} 项，后台读取中`
      : state.enumerationIssue !== null || page?.next_cursor ? `已显示 ${page?.entries.length ?? 0} 项` : `共 ${page?.entries.length ?? 0} 项`}</span>
      <span>{selected === null ? "未选择" : `已选择 ${selected.display_name}`}</span>{query === "" ? null : <span>筛选显示 {displayEntries.length} 项</span>}</footer>
    {contextMenu === null ? null : createPortal(<ContextMenuLayer state={contextMenu} onClose={closeContextMenu} />, document.body)}
    {replacement === null ? null : <LocalConfirmationLayer model={replacement} busy={false} error={null}
      onCancel={() => settleReplacement(false)} onConfirm={() => settleReplacement(true)} />}
    {!recycleOpen || recycleAccess.controller === null ? null : <LocalFilesRecycle controller={recycleAccess.controller}
      destination={directory} resolveDestination={async () => {
        const fresh = await controller.qualifyForOperation();
        return fresh?.directory ?? null;
      }} location={location} onClose={() => setRecycleOpen(false)} onRestored={() => void controller.refresh()} />}
    {authorizationTarget === null || actionsRuntime === null ? null : <LocalFilesDirectoryAuthorization folder={authorizationTarget}
      location={authorizationTarget.entry_ref === controller.operationSnapshot().directory?.entry_ref ? location : `${location} / ${authorizationTarget.display_name}`}
      referenceScope={JSON.stringify([runtime.source, personId, workspace.workspace_id, "directory-binding"])}
      binding={actionsRuntime} isCurrent={() => {
        const current = controller.operationSnapshot();
        return current.error === null && current.phase === "idle" && (current.directory?.entry_ref === authorizationTarget.entry_ref && current.directory.revision === authorizationTarget.revision ||
          current.page?.entries.some(value => value.entry_ref === authorizationTarget.entry_ref && value.revision === authorizationTarget.revision) === true);
      }} onClose={() => setAuthorizationTarget(null)} />}
  </section>;
}

function LocalFilesActions({ controller, browse, commands, cutReference, transferBusy, location, nameEditor,
  onCloseName, onCommand, deleteTarget, onCloseDelete, onOpenFile, openFileLabel, onDownloadOptions,
  navigation, toolbarLocation, presentation, search, more }: Readonly<{
  controller: ReturnType<typeof retainedLocalFilesActionsController> | null;
  browse: LocalFilesController;
  commands: ReadonlyArray<LocalFileCommand>;
  cutReference: LocalFilesCutReference | null;
  transferBusy: boolean;
  location: string;
  nameEditor: Readonly<{ kind: "create_file" | "mkdir" | "rename"; entryRef: string | null; generation: number; initialName: string }> | null;
  onCloseName: () => void;
  onCommand: (command: LocalFileCommand) => void;
  deleteTarget: LocalFileEntryView | null;
  onCloseDelete: () => void;
  onOpenFile?: (() => void) | undefined;
  openFileLabel?: string | undefined;
  onDownloadOptions?: ((event: MouseEvent<HTMLButtonElement>) => void) | undefined;
  navigation: ReactNode;
  toolbarLocation: ReactNode;
  presentation: ReactNode;
  search: ReactNode;
  more: ReactNode;
}>) {
  const empty = useMemo(() => ({ phase: "idle" as const, pending: null, receipt: null, error: null }), []);
  const snapshot = useCallback(() => controller?.snapshot() ?? empty, [controller, empty]);
  const subscribe = useCallback((listener: () => void) => controller?.subscribe(listener) ?? (() => {}), [controller]);
  const actions = useSyncExternalStore(subscribe, snapshot, snapshot);
  const busy = browse.snapshot().phase !== "idle" || actions.phase !== "idle";
  const disabled = busy || browse.snapshot().error !== null || transferBusy || actions.pending !== null;
  const admission = useRef(false);
  useEffect(() => {
    if (actions.pending !== null) { onCloseName(); onCloseDelete(); }
    if (actions.receipt !== null && (actions.receipt.accepted_transfer != null ||
      ["applied", "partial", "rejected", "restored"].includes(actions.receipt.state))) cutReference?.finish(actions.receipt.operation_id);
  }, [actions.pending, actions.receipt, cutReference, onCloseName, onCloseDelete]);
  async function submitName(name: string) {
    if (admission.current || disabled || controller === null || nameEditor === null || nameEditor.generation !== browse.snapshot().generation) return;
    admission.current = true;
    try {
      const current = await browse.qualifyForOperation(nameEditor.entryRef);
      if (current === null || current.generation !== nameEditor.generation) return;
      const entry = nameEditor.entryRef === null ? null : browse.entryFor(nameEditor.entryRef);
      const intent: LocalFileActionIntent | null = nameEditor.kind === "rename"
        ? entry === null ? null : { kind: "rename", entryRef: entry.entry_ref, name }
        : nameEditor.kind === "mkdir" ? { kind: "mkdir", name } : { kind: "create_file", name };
      if (intent === null) return;
      onCloseName();
      if (await controller.submit(current, intent)) await browse.refresh();
    } finally { admission.current = false; }
  }
  return <>
    <LocalFilesToolbar commands={commands} disabled={disabled} onCommand={onCommand}
      onOpenFile={onOpenFile} openFileLabel={openFileLabel} onDownloadOptions={onDownloadOptions}
      navigation={navigation} location={toolbarLocation} presentation={presentation} search={search} more={more} />
    <div className="local-files__action-feedback">
    {actions.error === null ? null : <p className="surface-error" role="alert">{fileErrorText(actions.error)}</p>}
    {actions.receipt === null ? null : <p className="local-files__notice" role="status">{fileEffectText(actions.receipt)}</p>}
    {actions.pending === null ? null : <div className="local-files__pending" role="status"><span>{actions.pending.label}待核对</span>
      <code>{actions.pending.operationId}</code><button type="button" disabled={actions.phase !== "idle"} onClick={() => {
        void controller?.recover().then(applied => { if (applied) void browse.refresh(); });
      }}><RefreshCw size={15} />查询原操作</button></div>}
    </div>
    {nameEditor === null ? null : <LocalFileNameEditor key={`${nameEditor.generation}:${nameEditor.kind}:${nameEditor.entryRef}`} kind={nameEditor.kind}
      initialName={nameEditor.initialName} location={location} busy={disabled} onCancel={onCloseName} onSubmit={name => void submitName(name)} />}
    {deleteTarget === null ? null : <LocalConfirmationLayer model={{ title: "移入应用回收区", summary: deleteTarget.display_name,
      details: [location, deleteTarget.kind === "directory" ? "此文件夹及其内容将移入应用回收区。" : "此文件将移入应用回收区。"],
      risk: "destructive", confirmLabel: "移入回收区", cancelLabel: "取消" }} busy={disabled} error={null} onCancel={onCloseDelete}
      onConfirm={async () => {
        if (admission.current || controller === null || disabled) return;
        const ref = browse.displayRef(deleteTarget);
        if (ref === null) return;
        admission.current = true;
        try {
          const current = await browse.qualifyForOperation(ref);
          const entry = browse.entryFor(ref);
          if (current === null || entry === null) return;
          onCloseDelete();
          if (await controller.submit(current, { kind: "delete", entryRef: entry.entry_ref })) await browse.refresh();
        } finally { admission.current = false; }
      }} />}
  </>;
}
