import { ArrowUp, ChevronLeft, ChevronRight, File, Folder, Home, RefreshCw, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { createNativeLocalFilesRuntime, type LocalFilesBrowsePort } from "../../platform/local-files-runtime.js";
import { readNativeLocalFilePreview } from "../../platform/local-file-preview-runtime.js";
import { LocalFilesController, localFilesRootAvailable, type LocalFilesFileSelection } from "../local-files/local-files-controller.js";
import { ConversationBoundedPreview } from "./conversation-bounded-preview.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

type ConversationLocalFilesProps = Readonly<{ runtime?: LocalFilesBrowsePort; initialProjectPath?: string }>;

export function ConversationLocalFiles(props: ConversationLocalFilesProps) {
  return <ConversationLocalFilesBrowser key={props.initialProjectPath} {...props} />;
}

function ConversationLocalFilesBrowser({ runtime: supplied, initialProjectPath }: ConversationLocalFilesProps) {
  const runtime = useMemo(() => supplied ?? createNativeLocalFilesRuntime(), [supplied]);
  const controller = useMemo(() => new LocalFilesController(runtime), [runtime]);
  const state = useSyncExternalStore(controller.subscribe, controller.snapshot, controller.snapshot);
  const [selection, setSelection] = useState<LocalFilesFileSelection | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [reading, setReading] = useState(false);
  const [batch, setBatch] = useState(0);
  const epoch = useRef(0);
  useEffect(() => {
    void controller.start(initialProjectPath);
    return () => { epoch.current += 1; controller.dispose(); };
  }, [controller, initialProjectPath]);
  const busy = state.phase !== "idle" || reading;
  const files = state.page?.entries ?? [];
  const batches = Math.max(1, Math.ceil(files.length / 64));
  const currentBatch = Math.min(batch, batches - 1);
  async function navigate(work: () => Promise<void>) {
    const current = ++epoch.current;
    setSelection(null); setFailure(null); setBatch(0);
    try { await work(); } catch (cause) { if (current === epoch.current) setFailure(interactiveErrorCode(cause)); }
  }
  async function openFile(ref: string) {
    const current = ++epoch.current;
    setReading(true); setFailure(null); setSelection(null);
    try {
      const file = await controller.captureCurrentPreview(ref);
      if (current !== epoch.current) return;
      if (file === null) throw new Error("local_files.preview_unavailable");
      setSelection(file);
    } catch (cause) { if (current === epoch.current) setFailure(interactiveErrorCode(cause)); }
    finally { if (current === epoch.current) setReading(false); }
  }
  const read = useCallback(() => selection === null ? Promise.reject(new Error("local_files.preview_unavailable"))
    : readNativeLocalFilePreview(selection), [selection]);
  return <div className="interactive-attachment-files conversation-local-files">
    <header><strong title={state.directory?.display_name}>{state.directory?.display_name ?? "本机文件"}</strong>
      <div className="conversation-inspector__commands">
        <button type="button" className="interactive-session__control" aria-label="此电脑" title="此电脑" disabled={busy}
          onClick={() => void navigate(() => controller.home())}><Home size={15} /></button>
        <button type="button" className="interactive-session__control" aria-label="上一级目录" title="上一级目录" disabled={busy || state.directory === null}
          onClick={() => void navigate(() => controller.parent())}><ArrowUp size={15} /></button>
        <button type="button" className="interactive-session__control" aria-label="刷新文件" title="刷新文件" disabled={busy}
          onClick={() => void navigate(() => state.directory === null ? controller.home() : controller.refresh())}><RefreshCw size={15} /></button>
      </div>
    </header>
    {failure !== null || state.error !== null ? <p role="alert">无法读取文件（{failure ?? interactiveErrorCode(state.error)}）。</p> : null}
    {busy ? <p role="status">正在读取文件</p> : null}
    {selection === null ? <ul aria-label="本机文件预览目录">
      {state.locationKind === "roots" ? state.roots.map(root => <li key={root.key}>
        <button type="button" className="interactive-session__control" disabled={busy || !localFilesRootAvailable(root)}
          onClick={() => void navigate(() => controller.enter(root))}><Folder size={15} /><span>{root.displayName}</span></button>
      </li>) : files.slice(currentBatch * 64, (currentBatch + 1) * 64).map(entry => <li key={entry.entry_ref}>
        <button type="button" className="interactive-session__control" title={entry.display_name} disabled={busy}
          onClick={() => entry.kind === "directory" ? void navigate(() => controller.navigate(entry)) : void openFile(entry.entry_ref)}>
          {entry.kind === "directory" ? <Folder size={15} /> : <File size={15} />}<span>{entry.display_name}</span>
        </button>
      </li>)}
    </ul> : <>
      <button type="button" className="interactive-session__control" title="关闭文件预览" aria-label="关闭文件预览" onClick={() => setSelection(null)}><X size={15} /></button>
      <ConversationBoundedPreview title={selection.entry.display_name} read={read} />
    </>}
    {selection === null && batches > 1 ? <div className="conversation-inspector__commands" aria-label="文件列表分页">
      <button type="button" className="interactive-session__control" aria-label="上一批文件" title="上一批文件" disabled={currentBatch === 0}
        onClick={() => setBatch(currentBatch - 1)}><ChevronLeft size={15} /></button>
      <span>{currentBatch + 1} / {batches}</span>
      <button type="button" className="interactive-session__control" aria-label="下一批文件" title="下一批文件" disabled={currentBatch + 1 === batches}
        onClick={() => setBatch(currentBatch + 1)}><ChevronRight size={15} /></button>
    </div> : null}
    {selection !== null || state.page?.next_cursor == null && state.rootsAfter === null ? null :
      <button type="button" className="interactive-session__control" disabled={busy} onClick={() => void controller.more()}>更多文件</button>}
  </div>;
}
